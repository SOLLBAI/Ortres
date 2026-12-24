#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

//! Replays what `rust/fixtures/golden/orchestration_writes/record.mts` recorded from Node's event
//! sink and effect outbox, and compares every row after every operation. It lives here for the
//! source control registry; ortresd itself must not write these tables while Node owns them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use futures::StreamExt;
use futures::future::LocalBoxFuture;
use ortres_orchestration::command_receipt_store::{
    CommandReceiptV2, CommandReceiptV2Status, ProjectCommandReceiptV2,
};
use ortres_orchestration::effect_outbox::{EffectOutboxV2Shape, PendingOrchestrationEffectV2};
use ortres_orchestration::event_sink::sql_context::{EventSinkOptions, SqlEventSink, layer};
use ortres_orchestration::event_sink::write_effect::{
    CancelUnsettledEffects, CommitCommandInput, CommitNoopCommandInput, CommitProjectCommandInput,
    CommitRejectedCommandInput, CommitRejectedProjectCommandInput, ConditionalWriteResult,
    NativeThreadRef, UnlessInterruptRequested, UnlessNativeThreadOwned, WriteCause,
    WriteIfProviderThreadOwnerInput, WriteIfRunCurrentInput, WriteIfUnchangedInput,
    WriteWithEffectsInput,
};
use ortres_orchestration::sql_client::SqlClient;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;

struct Hosts(SourceControlDefinitionRegistry);

impl ChangeRequestHosts for Hosts {
    fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let link = self.0.parse_change_request_url(url)?.link;
        Some(ChangeRequestLink {
            host: link.host,
            repository: link.repository,
            number: link.number,
            authority: link.authority,
        })
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        self.0.canonical_repository_key(key)
    }

    fn has_repository_key(&self, key: &str) -> bool {
        self.0.find_by_repository_key(key).is_some()
    }
}

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/orchestration_writes")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

type Rows = BTreeMap<String, Value>;
type Dump = BTreeMap<String, Rows>;

fn quoted(name: &str) -> String {
    format!("quote(\"{name}\")")
}

/// Reads every compared table the way the recorder does.
struct Dumper {
    queries: Vec<(String, String)>,
}

impl Dumper {
    fn new(connection: &Connection, uncompared: &[&str]) -> Self {
        connection
            .execute_batch(
                "CREATE VIRTUAL TABLE temp.message_search_vocabulary
                 USING fts5vocab(main, orchestration_v2_message_search, instance)",
            )
            .unwrap();
        let tables: Vec<String> = connection
            .prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type = 'table' AND sql NOT LIKE 'CREATE VIRTUAL%'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let queries = tables
            .into_iter()
            .filter(|table| !uncompared.contains(&table.as_str()))
            .map(|table| {
                let columns: Vec<(String, i64)> = connection
                    .prepare("SELECT name, pk FROM pragma_table_info(?1) ORDER BY cid")
                    .unwrap()
                    .query_map([&table], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                let without_rowid: bool = connection
                    .query_row("SELECT wr FROM pragma_table_list(?1)", [&table], |row| {
                        row.get(0)
                    })
                    .unwrap();
                let key = if without_rowid {
                    let keys: Vec<String> = columns
                        .iter()
                        .filter(|(_, key)| *key > 0)
                        .map(|(name, _)| quoted(name))
                        .collect();
                    keys.join(" || ',' || ")
                } else {
                    "rowid".to_owned()
                };
                let cells: Vec<String> = columns.iter().map(|(name, _)| quoted(name)).collect();
                let query = format!(
                    "SELECT CAST({key} AS TEXT), json_array({}) FROM \"{table}\"",
                    cells.join(", ")
                );
                (table, query)
            })
            .collect();
        Self { queries }
    }

    fn dump(&self, connection: &Connection) -> Dump {
        let mut dump = Dump::new();
        for (table, query) in &self.queries {
            let rows = connection
                .prepare_cached(query)
                .unwrap()
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .unwrap()
                .map(|row| {
                    let (key, cells) = row.unwrap();
                    (key, serde_json::from_str(&cells).unwrap())
                })
                .collect();
            dump.insert(table.clone(), rows);
        }
        let mut documents: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut terms = connection
            .prepare_cached(
                "SELECT CAST(doc AS TEXT), term FROM temp.message_search_vocabulary
                 ORDER BY doc, offset",
            )
            .unwrap();
        for row in terms
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
        {
            let (document, term) = row.unwrap();
            documents.entry(document).or_default().push(term);
        }
        dump.insert(
            "message_search_index".to_owned(),
            documents
                .into_iter()
                .map(|(document, terms)| (document, json!([terms.join("|")])))
                .collect(),
        );
        dump
    }
}

/// A cell as the recorder writes it: `sha256:` for text over 80 UTF-16 units.
fn cell(value: &str) -> String {
    if value.encode_utf16().count() <= 80 {
        return value.to_owned();
    }
    format!("sha256:{}", hex::encode(Sha256::digest(value.as_bytes())))
}

fn changes(before: &Dump, after: &Dump) -> Dump {
    let empty = Rows::new();
    let mut changes = Dump::new();
    for (table, rows) in after {
        let previous = before.get(table).unwrap_or(&empty);
        let mut changed: Rows = rows
            .iter()
            .filter(|(key, cells)| previous.get(*key) != Some(cells))
            .map(|(key, cells)| (key.clone(), cells.clone()))
            .collect();
        changed.extend(
            previous
                .keys()
                .filter(|key| !rows.contains_key(*key))
                .map(|key| (key.clone(), Value::Null)),
        );
        if !changed.is_empty() {
            changes.insert(table.clone(), changed);
        }
    }
    changes
}

/// Every cell that differs, with this side's text in full.
fn differences(expected: &Value, actual: &Dump) -> Vec<String> {
    let mut found = Vec::new();
    let expected = expected.as_object().unwrap();
    for table in expected.keys().filter(|table| !actual.contains_key(*table)) {
        found.push(format!("{table}: Node changed it, Rust did not"));
    }
    for (table, rows) in actual {
        let Some(wanted) = expected.get(table).and_then(Value::as_object) else {
            found.push(format!("{table}: only Rust changed it: {rows:?}"));
            continue;
        };
        for key in wanted.keys().filter(|key| !rows.contains_key(*key)) {
            found.push(format!("{table}[{key}]: Node changed it, Rust did not"));
        }
        for (key, cells) in rows {
            match (cells.as_array(), wanted.get(key).and_then(Value::as_array)) {
                (Some(cells), Some(wanted)) => {
                    for (column, (cell_text, wanted)) in cells.iter().zip(wanted).enumerate() {
                        let text = cell_text.as_str().unwrap();
                        if Some(cell(text).as_str()) != wanted.as_str() {
                            found.push(format!(
                                "{table}[{key}] column {column}:\n  Node {wanted}\n  Rust {text}"
                            ));
                        }
                    }
                }
                (None, None) if wanted.contains_key(key) => {}
                _ => found.push(format!("{table}[{key}]: Rust has {cells}")),
            }
        }
    }
    found
}

/// A database with the schema and rows Node's migrations leave behind.
fn migrated(schema: &Value) -> (Connection, Dumper) {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        let statement = statement.as_str().unwrap();
        connection
            .execute_batch(statement)
            .unwrap_or_else(|error| panic!("{error}: {statement}"));
    }
    for (table, rows) in schema["rows"].as_object().unwrap() {
        if table.starts_with("orchestration_v2_message_search") {
            continue;
        }
        for (key, cells) in rows.as_object().unwrap() {
            let cells: Vec<&str> = cells
                .as_array()
                .unwrap()
                .iter()
                .map(|cell| cell.as_str().unwrap())
                .collect();
            connection
                .execute_batch(&format!(
                    "INSERT INTO \"{table}\" VALUES ({})",
                    cells.join(", ")
                ))
                .unwrap_or_else(|error| panic!("{table} {key}: {error}"));
        }
    }
    let uncompared: Vec<&str> = schema["uncompared"]
        .as_array()
        .unwrap()
        .iter()
        .map(|table| table.as_str().unwrap())
        .collect();
    let dumper = Dumper::new(&connection, &uncompared);
    let rows = changes(&Dump::new(), &dumper.dump(&connection));
    assert_eq!(serde_json::to_value(rows).unwrap(), schema["rows"]);
    (connection, dumper)
}

fn string(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(string).collect()
}

fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn effects(value: &Value) -> Vec<PendingOrchestrationEffectV2> {
    list(value)
        .into_iter()
        .map(|effect| serde_json::from_value(effect).unwrap())
        .collect()
}

fn sequences(stored: &[Value]) -> Value {
    stored
        .iter()
        .map(|stored| stored["sequence"].clone())
        .collect()
}

fn conditional(result: ConditionalWriteResult) -> Value {
    json!({ "committed": result.committed, "sequences": sequences(&result.stored_events) })
}

fn status(status: CommandReceiptV2Status) -> &'static str {
    match status {
        CommandReceiptV2Status::Accepted => "accepted",
        CommandReceiptV2Status::Rejected => "rejected",
    }
}

fn receipt(receipt: CommandReceiptV2) -> Value {
    json!({
        "commandId": receipt.command_id,
        "threadId": receipt.thread_id,
        "commandType": receipt.command_type,
        "acceptedAt": receipt.accepted_at,
        "resultSequence": receipt.result_sequence,
        "status": status(receipt.status),
        "error": receipt.error,
    })
}

fn project_receipt(receipt: ProjectCommandReceiptV2) -> Value {
    json!({
        "commandId": receipt.command_id,
        "projectId": receipt.project_id,
        "commandType": receipt.command_type,
        "acceptedAt": receipt.accepted_at,
        "resultSequence": receipt.result_sequence,
        "status": status(receipt.status),
        "error": receipt.error,
    })
}

fn write_input(input: &Value) -> WriteWithEffectsInput {
    let imported = &input["unlessNativeThreadOwned"];
    WriteWithEffectsInput {
        update_delegated_completion_only: input["updateDelegatedCompletionOnly"] == true,
        unless_native_thread_owned: imported.is_object().then(|| UnlessNativeThreadOwned {
            driver: string(&imported["driver"]),
            provider_instance_id: string(&imported["providerInstanceId"]),
            app_thread_id: optional(&imported["appThreadId"]),
            native_thread_ref: imported["nativeThreadRef"]
                .is_object()
                .then(|| NativeThreadRef {
                    native_id: optional(&imported["nativeThreadRef"]["nativeId"]),
                }),
        }),
        guard_pending_user_input_cancellations: input["guardPendingUserInputCancellations"] == true,
        command_id: optional(&input["commandId"]),
        events: list(&input["events"]),
        effects: effects(&input["effects"]),
    }
}

fn to_json<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).unwrap()
}

fn unchanged_input(input: &Value) -> WriteIfUnchangedInput {
    WriteIfUnchangedInput {
        expected: input["expected"].clone(),
        events: list(&input["events"]),
    }
}

struct Replay {
    sink: Arc<SqlEventSink>,
    now: Arc<AtomicI64>,
}

impl Replay {
    fn new(connection: Connection, hosts: Arc<Hosts>, start: i64) -> Self {
        let now = Arc::new(AtomicI64::new(start));
        let clock = Arc::clone(&now);
        let sink = layer(
            SqlClient::new(connection),
            EventSinkOptions {
                hosts,
                now: Arc::new(move || clock.load(Ordering::SeqCst)),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        );
        Self {
            sink: Arc::new(sink),
            now,
        }
    }

    async fn consume(&self, input: &Value) -> Result<Value, WriteCause> {
        let items: Vec<_> = list(&input["events"])
            .into_iter()
            .map(|event| {
                let kind = string(&event["type"]);
                let entity = kind.split('.').next().unwrap().to_owned();
                Ok(json!({ "type": kind, entity: event["payload"], "event": event }))
            })
            .collect();
        let sink = Arc::clone(&self.sink);
        let failing = optional(&input["failAfterEvent"]);
        self.sink
            .writes
            .context
            .coordinator()
            .consume(
                futures::stream::iter(items).boxed(),
                Arc::new(move |item: Value| {
                    let sink = Arc::clone(&sink);
                    let fails = item["event"]["id"].as_str() == failing.as_deref();
                    Box::pin(async move {
                        let input = json!({ "events": [item["event"]] });
                        sink.writes
                            .write_effect(write_input(&input))
                            .await
                            .map_err(Arc::<dyn std::error::Error + Send + Sync>::from)?;
                        if fails {
                            return Err(Arc::from(WriteCause::from("the snapshot fails")));
                        }
                        Ok(())
                    })
                }),
                Arc::new(|| Box::pin(async { Ok(true) })),
                Arc::new(|| Box::pin(async { Ok(true) })),
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
        Ok(Value::Null)
    }

    fn perform<'a>(
        &'a self,
        operation: &'a Value,
    ) -> LocalBoxFuture<'a, Result<Value, WriteCause>> {
        Box::pin(async move {
            let input = &operation["input"];
            let writes = &self.sink.writes;
            let outbox = &self.sink.effect_outbox;
            let effect_id = || string(&input["effectId"]);
            let worker_id = || string(&input["workerId"]);
            let max_titles = input["maxRunningTitleGenerations"]
                .as_u64()
                .map(|max| u32::try_from(max).unwrap());
            Ok(match operation["op"].as_str().unwrap() {
                "write" | "writeWithEffects" => {
                    sequences(&writes.write_effect(write_input(input)).await?)
                }
                "writeIfRunCurrent" => {
                    let unless = &input["unlessInterruptRequested"];
                    let result = writes
                        .write_if_run_current_effect(WriteIfRunCurrentInput {
                            guard_pending_user_input_cancellations: input
                                ["guardPendingUserInputCancellations"]
                                == true,
                            command_id: optional(&input["commandId"]),
                            thread_id: string(&input["threadId"]),
                            run_id: string(&input["runId"]),
                            active_attempt_id: string(&input["activeAttemptId"]),
                            expected_status: string(&input["expectedStatus"]),
                            unless_interrupt_requested: unless.is_object().then(|| {
                                UnlessInterruptRequested {
                                    request_id: string(&unless["requestId"]),
                                    result_id: string(&unless["resultId"]),
                                }
                            }),
                            events: list(&input["events"]),
                            effects: effects(&input["effects"]),
                        })
                        .await?;
                    conditional(result)
                }
                "writeIfProviderThreadOwner" => conditional(
                    writes
                        .write_if_provider_thread_owner_effect(WriteIfProviderThreadOwnerInput {
                            guard_pending_user_input_cancellations: false,
                            command_id: None,
                            provider_thread_id: string(&input["providerThreadId"]),
                            run_id: string(&input["runId"]),
                            active_attempt_id: string(&input["activeAttemptId"]),
                            expected_last_run_ordinal: input["expectedLastRunOrdinal"]
                                .as_i64()
                                .unwrap(),
                            events: list(&input["events"]),
                        })
                        .await?,
                ),
                "writeIfProviderThreadUnchanged" => conditional(
                    writes
                        .write_if_provider_thread_unchanged_effect(unchanged_input(input))
                        .await?,
                ),
                "writeIfTurnItemUnchanged" => conditional(
                    writes
                        .write_if_turn_item_unchanged_effect(unchanged_input(input))
                        .await?,
                ),
                "writeIfSubagentUnchanged" => conditional(
                    writes
                        .write_if_subagent_unchanged_effect(unchanged_input(input))
                        .await?,
                ),
                "commitCommand" => {
                    let cancel = &input["cancelUnsettledEffects"];
                    let result = writes
                        .commit_command_effect(CommitCommandInput {
                            command_id: string(&input["commandId"]),
                            thread_id: string(&input["threadId"]),
                            command_type: string(&input["commandType"]),
                            accepted_at: string(&input["acceptedAt"]),
                            events: list(&input["events"]),
                            effects: effects(&input["effects"]),
                            cancel_unsettled_effects: cancel.is_object().then(|| {
                                CancelUnsettledEffects {
                                    effect_types: strings(&cancel["effectTypes"]),
                                    reason: string(&cancel["reason"]),
                                }
                            }),
                            update_delegated_completion_only_run_id: optional(
                                &input["updateDelegatedCompletionOnlyRunId"],
                            ),
                        })
                        .await?;
                    json!({
                        "receipt": receipt(result.receipt),
                        "committed": result.committed,
                        "cancelledEffectCount": result.cancelled_effect_count,
                        "sequences": sequences(&result.stored_events),
                    })
                }
                "commitRejectedCommand" => receipt(
                    writes
                        .commit_rejected_command_effect(CommitRejectedCommandInput {
                            command_id: string(&input["commandId"]),
                            thread_id: string(&input["threadId"]),
                            command_type: string(&input["commandType"]),
                            rejected_at: string(&input["rejectedAt"]),
                            error: string(&input["error"]),
                        })
                        .await?,
                ),
                "commitProjectCommand" => {
                    let result = writes
                        .commit_project_command_effect(CommitProjectCommandInput {
                            command_id: string(&input["commandId"]),
                            project_id: string(&input["projectId"]),
                            command_type: string(&input["commandType"]),
                            accepted_at: string(&input["acceptedAt"]),
                            event: input["event"].clone(),
                        })
                        .await?;
                    json!({
                        "receipt": project_receipt(result.receipt),
                        "committed": result.committed,
                    })
                }
                "commitRejectedProjectCommand" => project_receipt(
                    writes
                        .commit_rejected_project_command_effect(CommitRejectedProjectCommandInput {
                            command_id: string(&input["commandId"]),
                            project_id: string(&input["projectId"]),
                            command_type: string(&input["commandType"]),
                            rejected_at: string(&input["rejectedAt"]),
                            error: string(&input["error"]),
                        })
                        .await?,
                ),
                "providerBatch" => {
                    writes
                        .context
                        .with_provider_batch(async {
                            let mut results = Vec::new();
                            for inner in input["operations"].as_array().unwrap() {
                                results.push(self.perform(inner).await?);
                            }
                            if input["fail"] == true {
                                return Err("the batch fails".into());
                            }
                            Ok(Value::Array(results))
                        })
                        .await?
                }
                "consume" => self.consume(input).await?,
                "advanceClock" => {
                    self.now
                        .fetch_add(input["millis"].as_i64().unwrap(), Ordering::SeqCst);
                    Value::Null
                }
                "enqueue" => to_json(outbox.enqueue(effects(&input["effects"])).await?),
                "get" => to_json(outbox.get(effect_id()).await?),
                "listByCommandId" => to_json(
                    outbox
                        .list_by_command_id(string(&input["commandId"]))
                        .await?,
                ),
                "firstSteer" => to_json(
                    outbox
                        .first_steer(string(&input["threadId"]), string(&input["messageId"]))
                        .await?,
                ),
                "claimNext" => to_json(
                    outbox
                        .claim_next(
                            worker_id(),
                            input["excludeRestartContinuations"].as_bool(),
                            max_titles,
                        )
                        .await?,
                ),
                "nextClaimableAt" => to_json(outbox.next_claimable_at(max_titles).await?),
                "succeed" => to_json(outbox.succeed(effect_id(), worker_id()).await?),
                "retry" => to_json(
                    outbox
                        .retry(
                            effect_id(),
                            worker_id(),
                            string(&input["error"]),
                            input["delayMs"].as_i64().unwrap(),
                        )
                        .await?,
                ),
                "fail" => to_json(
                    outbox
                        .fail(effect_id(), worker_id(), string(&input["error"]))
                        .await?,
                ),
                "cancelUnsettled" => to_json(
                    outbox
                        .cancel_unsettled(
                            string(&input["threadId"]),
                            strings(&input["effectTypes"]),
                            string(&input["reason"]),
                        )
                        .await?,
                ),
                "reconcileAfterProcessLoss" => {
                    let (requeued, cancelled) = outbox.reconcile_after_process_loss().await?;
                    json!({ "requeued": requeued, "cancelled": cancelled })
                }
                "pruneSettled" => to_json(outbox.prune_settled().await?),
                operation => panic!("unknown operation {operation}"),
            })
        })
    }
}

/// Puts back the payloads the recorder shortened to what differs from another one.
fn expand(value: &mut Value, bases: &[Map<String, Value>]) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| expand(item, bases)),
        Value::Object(fields) => {
            if fields.contains_key("occurredAt")
                && let Some(payload) = fields.get_mut("payload")
            {
                let mut full =
                    bases[usize::try_from(payload["base"].as_u64().unwrap()).unwrap()].clone();
                for (key, field) in payload["changed"].as_object().unwrap() {
                    full.insert(key.clone(), field.clone());
                }
                *payload = Value::Object(full);
                return;
            }
            fields.values_mut().for_each(|field| expand(field, bases));
        }
        _ => {}
    }
}

#[tokio::test]
async fn dispatch_thread_creation_commits_and_replays_one_receipt() -> Result<(), WriteCause> {
    let schema: Value = serde_json::from_str(&fixture("schema.json"))?;
    let (connection, _) = migrated(&schema);
    let hosts = Arc::new(Hosts(built_in_source_control_definitions()?));
    let replay = Replay::new(connection, hosts, 1_777_593_600_000);
    let recorded: Value = serde_json::from_str(&fixture("thread-create-acp.json"))?;
    let command = &recorded["command"];
    let expected = &recorded["event"];
    let now = expected["occurredAt"]
        .as_str()
        .ok_or("missing event time")?;
    let id = expected["id"].as_str().ok_or("missing event ID")?;
    let first = ortres_orchestration::thread_create::dispatch(&replay.sink, command, now, || {
        Ok(id.to_owned())
    })
    .await?;
    assert!(first.committed);
    assert_eq!(first.receipt.status, CommandReceiptV2Status::Accepted);
    assert_eq!(first.stored_events.len(), 1);
    assert_eq!(&first.stored_events[0]["event"], expected);
    let repeated =
        ortres_orchestration::thread_create::dispatch(&replay.sink, command, now, || {
            Ok("event:unused-repeat".to_owned())
        })
        .await?;
    assert!(!repeated.committed);
    assert_eq!(repeated.receipt, first.receipt);
    assert_eq!(repeated.stored_events, first.stored_events);
    let no_op = CommitNoopCommandInput {
        command_id: "close-unused-share".to_owned(),
        thread_id: "thread:acp".to_owned(),
        command_type: "thread.guest-share.close".to_owned(),
        accepted_at: now.to_owned(),
    };
    let closed = replay
        .sink
        .writes
        .commit_noop_command_effect(no_op.clone())
        .await?;
    assert!(closed.committed);
    assert_eq!(
        closed.receipt.result_sequence,
        first.receipt.result_sequence
    );
    assert!(closed.stored_events.is_empty());
    let replayed_close = replay.sink.writes.commit_noop_command_effect(no_op).await?;
    assert!(!replayed_close.committed);
    assert_eq!(replayed_close.receipt, closed.receipt);
    assert!(replayed_close.stored_events.is_empty());
    let mut conflicting = command.clone();
    conflicting["threadId"] = json!("thread:different");
    let conflict =
        ortres_orchestration::thread_create::dispatch(&replay.sink, &conflicting, now, || {
            Ok("event:unused-conflict".to_owned())
        })
        .await
        .expect_err("a receipt cannot be replayed against a different thread");
    assert_eq!(
        conflict.to_string(),
        "Command create-acp was already handled for thread thread:acp and cannot be replayed for thread:different."
    );
    let connection = replay.sink.writes.connection.lock().unwrap();
    assert_eq!(
        connection.query_row(
            "SELECT count(*) FROM orchestration_events WHERE stream_id = 'thread:acp'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        1
    );
    assert_eq!(connection.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_threads WHERE thread_id = 'thread:acp'",
        [],
        |row| row.get::<_, i64>(0),
    )?, 1);
    assert_eq!(
        connection.query_row(
            "SELECT count(*) FROM orchestration_command_receipts WHERE aggregate_id = 'thread:acp'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        2
    );
    Ok(())
}

#[tokio::test]
async fn writes_the_rows_node_writes() {
    let schema: Value = serde_json::from_str(&fixture("schema.json")).unwrap();
    let hosts = Arc::new(Hosts(built_in_source_control_definitions().unwrap()));
    let start = 1_777_593_600_000; // 2026-05-01T00:00:00.000Z, the recorder's START.
    let mut bases = Vec::new();
    let mut scenario = String::new();
    let mut state: Option<(Replay, Dumper, Dump)> = None;
    let mut failures = Vec::new();
    for (index, line) in fixture("operations.jsonl").lines().enumerate() {
        let mut operation: Value = serde_json::from_str(line).unwrap();
        if let Value::Object(fields) = &mut operation
            && fields.contains_key("base")
        {
            let Some(Value::Object(payload)) = fields.remove("payload") else {
                panic!("line {index} has no payload");
            };
            bases.push(payload);
            continue;
        }
        if let Some(name) = operation["scenario"].as_str() {
            name.clone_into(&mut scenario);
            let (connection, dumper) = migrated(&schema);
            let before = dumper.dump(&connection);
            state = Some((
                Replay::new(connection, Arc::clone(&hosts), start),
                dumper,
                before,
            ));
            continue;
        }
        expand(&mut operation["input"], &bases);
        let (replay, dumper, before) = state.as_mut().unwrap();
        let outcome = replay.perform(&operation).await;
        let after = {
            let connection = replay.sink.writes.connection.lock().unwrap();
            dumper.dump(&connection)
        };
        let mut found = differences(&operation["changes"], &changes(before, &after));
        *before = after;
        match outcome {
            Ok(_) if operation["failed"] == true => found.push("Node fails, Rust does not".into()),
            Err(error) if operation["failed"] != true => found.push(format!("Rust fails: {error}")),
            Ok(result) if result != operation["result"] => found.push(format!(
                "result:\n  Node {}\n  Rust {result}",
                operation["result"]
            )),
            _ => {}
        }
        if !found.is_empty() {
            let event = &operation["input"]["events"][0];
            failures.push(format!(
                "line {} {scenario} {} {} {}:\n{}",
                index + 1,
                operation["op"],
                event["type"],
                event["id"],
                found.join("\n")
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} operations differ\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}
