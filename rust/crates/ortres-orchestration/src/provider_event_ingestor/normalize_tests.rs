#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! `apps/server/src/orchestration-v2/ProviderEventIngestor.test.ts`. The router
//! (`routeProviderEvent`) belongs to `RunExecutionService`, so lines 857 and 971 send the ingestor
//! what the router accepts there.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::StreamExt;
use ortres_provider::tool_output::tool_output_images;
use ortres_shared::agent_scope::{AgentScope, AgentScopeCommand};
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::event_sink::sql_context::{self, EventSinkOptions};
use crate::event_sink::write_effect::WriteCause;
use crate::thread_command_executor;

const NOW_MS: i64 = 1_791_295_200_000;
const NOW: &str = "2026-10-06T14:00:00.000Z";
const THREAD: &str = "thread:ingestor";
const SESSION: &str = "provider-session:ingestor";

struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

/// The schema and rows Node's migrations leave behind.
fn database() -> Connection {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    let connection = Connection::open_in_memory().unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        connection
            .execute_batch(statement.as_str().unwrap())
            .unwrap();
    }
    for (table, rows) in schema["rows"].as_object().unwrap() {
        if table.starts_with("orchestration_v2_message_search") {
            continue;
        }
        for cells in rows.as_object().unwrap().values() {
            let cells: Vec<_> = (cells.as_array().unwrap().iter())
                .map(|cell| cell.as_str().unwrap())
                .collect();
            let insert = format!("INSERT INTO \"{table}\" VALUES ({})", cells.join(", "));
            connection.execute_batch(&insert).unwrap();
        }
    }
    connection
}

type BeforeWrite =
    Arc<dyn Fn(Vec<Value>) -> BoxFuture<Result<(), EventSinkWriteError>> + Send + Sync>;

/// The ingestor's sink: `before` sees each write's events first, and can hold or fail the write.
struct HookedSink {
    inner: Arc<SqlEventSink>,
    before: BeforeWrite,
}

impl ProviderEventSink for HookedSink {
    fn write(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        Box::pin(async move {
            (self.before)(input.events.clone()).await?;
            self.inner.write(input).await
        })
    }

    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(async move {
            (self.before)(input.events.clone()).await?;
            self.inner.write_if_run_current(input).await
        })
    }

    fn write_if_provider_thread_owner(
        &self,
        input: WriteIfProviderThreadOwnerInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(async move {
            (self.before)(input.events.clone()).await?;
            self.inner.write_if_provider_thread_owner(input).await
        })
    }
}

fn reason(tag: &str) -> EventSinkWriteError {
    EventSinkWriteError {
        event_count: 1,
        command_id: None,
        cause: Some(json!({ "reason": { "_tag": tag } })),
    }
}

fn lock_timeout() -> EventSinkWriteError {
    reason("LockTimeoutError")
}

fn has_type(events: &[Value], event_type: &str) -> bool {
    events.iter().any(|event| event["type"] == event_type)
}

/// `layerFailingWrites`.
fn failing_writes(
    errors: Vec<EventSinkWriteError>,
    matches: impl Fn(&[Value]) -> bool + Send + Sync + 'static,
) -> BeforeWrite {
    let pending = Mutex::new(VecDeque::from(errors));
    Arc::new(move |events| {
        let failure = (matches(&events))
            .then(|| pending.lock().unwrap().pop_front())
            .flatten();
        Box::pin(async move { failure.map_or(Ok(()), Err) })
    })
}

struct World {
    sink: Arc<SqlEventSink>,
    services: ProviderEventIngestorServices,
}

fn world() -> World {
    let projections = SqlClient::new(database());
    let now: Clock = Arc::new(|| NOW_MS);
    let sink = Arc::new(sql_context::layer(
        projections.clone(),
        EventSinkOptions {
            hosts: Arc::new(NoHosts),
            now: now.clone(),
            batch_provider_commits: true,
            is_viewed: Arc::new(|_| false),
        },
    ));
    let services = ProviderEventIngestorServices {
        event_sink: sink.clone(),
        projections,
        resolve_branch_name: Arc::new(|_, _| Box::pin(async { Ok(None) })),
        thread_commands: Arc::new(thread_command_executor::layer()),
        agent_scope: Arc::new(AgentScope),
        get_instance: Arc::new(|_| Box::pin(async { None })),
        usage_limit_reset_at: no_usage_limit_reset(),
        now,
    };
    World { sink, services }
}

impl World {
    fn before_write(mut self, before: BeforeWrite) -> Self {
        self.services.event_sink = Arc::new(HookedSink {
            inner: self.sink.clone(),
            before,
        });
        self
    }

    fn ingestor(&self) -> ProviderEventIngestorV2 {
        layer(self.services.clone())
    }

    async fn write(&self, events: Vec<Value>) {
        let input = WriteWithEffectsInput {
            events,
            ..Default::default()
        };
        SqlEventSink::write(&self.sink, input).await.unwrap();
    }

    async fn created(self) -> Self {
        self.write(vec![event("thread.created", THREAD, thread(THREAD))])
            .await;
        self
    }

    async fn projection(&self) -> Value {
        let read = (self.services.projections)
            .run(|connection| read_thread_projection(connection, THREAD))
            .await
            .unwrap();
        match read {
            ThreadProjectionRead::Projection(projection) => projection,
            ThreadProjectionRead::ThreadNotFound(id) | ThreadProjectionRead::ReadError(id) => {
                panic!("no projection of {id}")
            }
            ThreadProjectionRead::HandBack => panic!("handed back {THREAD}"),
        }
    }

    async fn thread(&self, id: &str) -> Value {
        (self.services.projections)
            .run(|connection| get_thread(connection, id))
            .await
            .unwrap()
    }

    async fn turn_item(&self, id: &str) -> Value {
        (self.services.projections)
            .run(|connection| get_turn_item(connection, THREAD, id))
            .await
            .unwrap()
            .unwrap()
    }

    async fn stored(&self, after: Option<f64>, event_type: Option<&str>) -> Vec<Value> {
        let event_type = event_type.map(str::to_owned);
        (self.sink.writes.event_store)
            .read(after, None, Some(THREAD.to_owned()), event_type, None)
            .map(Result::unwrap)
            .collect()
            .await
    }
}

fn event(event_type: &str, thread_id: &str, payload: Value) -> Value {
    json!({
        "id": allocate::event(allocate::EventInput {
            thread_id: Some(thread_id),
            ..Default::default()
        }),
        "type": event_type,
        "threadId": thread_id,
        "occurredAt": NOW,
        "payload": payload,
    })
}

/// The payload of `threadCreatedEvent`, as the projection stores it.
fn thread(id: &str) -> Value {
    canonical(json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": id,
        "projectId": "project:ingestor",
        "title": "Provider event ingestor",
        "providerInstanceId": "codex",
        "modelSelection": selection("gpt-5.4"),
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "branchPullRequest": null,
        "activeOrderKey": null,
        "activeProviderThreadId": provider_thread_id("native-thread"),
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    }))
}

fn canonical(thread: Value) -> Value {
    let id = thread["id"].as_str().unwrap().to_owned();
    normalize_domain_event(&event("thread.created", &id, thread)).unwrap()["payload"].clone()
}

fn child(id: &str, fields: Value) -> Value {
    let mut child = patched(
        thread(id),
        json!({
            "activeProviderThreadId": null,
            "lineage": {
                "parentThreadId": THREAD,
                "relationshipToParent": "subagent",
                "rootThreadId": THREAD,
            },
        }),
    );
    child = patched(child, fields);
    canonical(child)
}

fn patched(mut value: Value, fields: Value) -> Value {
    let object = value.as_object_mut().unwrap();
    for (key, field) in fields.as_object().unwrap() {
        object.insert(key.clone(), field.clone());
    }
    value
}

fn selection(model: &str) -> Value {
    json!({ "instanceId": "codex", "model": model })
}

fn provider_thread_id(native: &str) -> String {
    derive::provider_thread("codex", None, native)
}

fn native_ref(id: &str, strength: &str) -> Value {
    json!({ "driver": "codex", "nativeId": id, "strength": strength })
}

fn provider_thread(native: &str) -> Value {
    json!({
        "id": provider_thread_id(native),
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerSessionId": SESSION,
        "appThreadId": THREAD,
        "ownerNodeId": null,
        "nativeThreadRef": native_ref(native, "strong"),
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
    })
}

fn node(id: &str, fields: Value) -> Value {
    patched(
        json!({
            "id": id,
            "threadId": THREAD,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": id,
            "kind": "approval_request",
            "status": "waiting",
            "countsForRun": false,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": NOW,
            "completedAt": null,
        }),
        fields,
    )
}

fn turn_item(id: &str, ordinal: u64, fields: Value) -> Value {
    patched(
        json!({
            "id": id,
            "threadId": THREAD,
            "runId": null,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": null,
            "startedAt": NOW,
            "completedAt": NOW,
            "updatedAt": NOW,
        }),
        fields,
    )
}

fn provider_turn(id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "providerThreadId": provider_thread_id("native-thread"),
        "nodeId": "node:turn",
        "runAttemptId": null,
        "nativeTurnRef": null,
        "ordinal": 1,
        "status": status,
        "startedAt": NOW,
        "completedAt": NOW,
    })
}

fn input(event: Value) -> ProviderEventIngestInput {
    ProviderEventIngestInput {
        provider_session_id: SESSION.to_owned(),
        provider_instance_id: "codex".to_owned(),
        command_id: None,
        thread_id: THREAD.to_owned(),
        run_id: None,
        node_id: None,
        raw_event_id: None,
        event: patched(json!({ "driver": "codex" }), event),
        write_if_run_current: None,
        write_if_provider_thread_owner: None,
    }
}

fn app_thread_created(app_thread: &Value) -> ProviderEventIngestInput {
    input(json!({ "type": "app_thread.created", "appThread": app_thread }))
}

fn item_updated(item: &Value) -> ProviderEventIngestInput {
    input(json!({ "type": "turn_item.updated", "turnItem": item }))
}

async fn ingest(ingestor: &ProviderEventIngestorV2, input: ProviderEventIngestInput) -> Vec<Value> {
    ingestor.ingest_normalized(&input).await.unwrap()
}

fn types(stored: &[Value]) -> Vec<&str> {
    (stored.iter())
        .map(|stored| stored["event"]["type"].as_str().unwrap())
        .collect()
}

fn by_id<'a>(rows: &'a Value, id: &str) -> &'a Value {
    (rows.as_array().unwrap().iter())
        .find(|row| row["id"] == id)
        .unwrap()
}

fn failed_terminal(class: &str) -> Value {
    json!({
        "type": "turn.terminal",
        "driver": "codex",
        "providerThreadId": provider_thread_id("limited"),
        "providerTurnId": derive::provider_turn("codex", class),
        "runOrdinal": 1,
        "failureItemOrdinal": 1,
        "status": "failed",
        "failure": {
            "class": class,
            "message": "Provider rejected turn.",
            "code": null,
            "retryable": null,
        },
        "threadDisposition": "reusable",
    })
}

/// `ProviderEventIngestor.test.ts` line 237.
#[tokio::test]
async fn takes_a_hubs_reset_for_an_unreset_usage_limit_then_refreshes_the_snapshot() {
    let mut world = world().created().await;
    let refreshed = Arc::new(Notify::new());
    let lookups: Arc<Mutex<Vec<String>>> = Arc::default();
    let hub_lookups: Arc<Mutex<Vec<(String, String, Option<String>)>>> = Arc::default();
    let refresh = refreshed.clone();
    let snapshot = ProviderInstanceSnapshot {
        get_snapshot: Arc::new(|| {
            Box::pin(async {
                json!({ "auth": { "status": "authenticated", "endpoint": "http://hub.test:8317" } })
            })
        }),
        refresh_usage: Some(Arc::new(move || {
            let refresh = refresh.clone();
            Box::pin(async move {
                refresh.notify_one();
                Ok(())
            })
        })),
    };
    let seen = lookups.clone();
    world.services.get_instance = Arc::new(move |id| {
        let found = (id == "cursor-work").then(|| snapshot.clone());
        seen.lock().unwrap().push(id);
        Box::pin(async move { found })
    });
    let seen = hub_lookups.clone();
    world.services.usage_limit_reset_at = Arc::new(move |driver, endpoint, model| {
        seen.lock().unwrap().push((driver, endpoint, model));
        Box::pin(async { Some("2026-11-13T18:00:00.000Z".to_owned()) })
    });
    let ingestor = world.ingestor();
    let terminal = |class: &str| {
        let event = patched(failed_terminal(class), json!({ "driver": "cursor" }));
        ProviderEventIngestInput {
            provider_instance_id: "cursor-work".to_owned(),
            ..input(event)
        }
    };
    let stored = ingest(&ingestor, terminal("validation_error")).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(*lookups.lock().unwrap(), Vec::<String>::new());
    let stored = ingest(&ingestor, terminal("usage_limit")).await;
    assert_eq!(types(&stored), ["turn-item.updated"]);
    let payload = &stored[0]["event"]["payload"];
    assert_eq!(payload["type"], "error");
    assert_eq!(payload["failure"]["resetAt"], "2026-11-13T18:00:00.000Z");
    assert_eq!(*lookups.lock().unwrap(), ["cursor-work", "cursor-work"]);
    assert_eq!(
        *hub_lookups.lock().unwrap(),
        [(
            "cursor".to_owned(),
            "http://hub.test:8317".to_owned(),
            Some("gpt-5.4".to_owned())
        )]
    );
    refreshed.notified().await;
}

/// `ProviderEventIngestor.test.ts` line 353.
#[tokio::test]
async fn reports_invalid_provider_questions_as_typed_errors_and_still_ingests_valid_questions() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let item = |question: &str| {
        turn_item(
            "thread:ingestor:question",
            1,
            json!({
                "status": "waiting",
                "title": "Enter a value",
                "completedAt": null,
                "type": "user_input_request",
                "requestId": "thread:ingestor:question",
                "questions": [{
                    "id": "input",
                    "header": "Enter a value",
                    "question": question,
                    "options": [],
                }],
            }),
        )
    };
    let error = (ingestor.ingest_normalized(&item_updated(&item(""))).await).unwrap_err();
    let ProviderEventIngestorV2Error::Normalize(error) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        error.message(),
        "Failed to normalize provider event turn_item.updated for thread thread:ingestor."
    );
    assert_eq!(error.cause.unwrap()["_tag"], "SchemaError");
    let latest = world.sink.latest_sequence(Some(THREAD.to_owned())).await;
    assert_eq!(latest, Ok(1.0));
    assert_eq!(world.projection().await["turnItems"], json!([]));

    let valid = item("Enter a value");
    let stored = ingest(&ingestor, item_updated(&valid)).await;
    assert_eq!(types(&stored), ["turn-item.updated"]);
    assert_eq!(world.projection().await["turnItems"], json!([valid]));
}

/// `ProviderEventIngestor.test.ts` line 424.
#[tokio::test]
async fn normalizes_provider_events_through_the_real_event_log_and_projection_store() {
    let world = world().created().await;
    let provider_thread = provider_thread("native-thread");
    let updated = input(json!({
        "type": "provider_thread.updated",
        "providerThread": provider_thread,
    }));
    let stored = ingest(&world.ingestor(), updated).await;
    assert_eq!(types(&stored), ["provider-thread.updated"]);
    let projection = world.projection().await;
    let ids: Vec<_> = (projection["providerThreads"].as_array().unwrap().iter())
        .map(|thread| &thread["id"])
        .collect();
    assert_eq!(ids, [&provider_thread["id"]]);
    let events = world.stored(None, None).await;
    assert_eq!(
        types(&events),
        ["thread.created", "provider-thread.updated"]
    );
    let sequences: Vec<_> = (events.iter())
        .map(|event| event["sequence"].as_f64().unwrap())
        .collect();
    assert_eq!(sequences, [1.0, 2.0]);
    let after_first = world.stored(Some(1.0), None).await;
    assert_eq!(types(&after_first), ["provider-thread.updated"]);
    let latest = world.sink.latest_sequence(Some(THREAD.to_owned())).await;
    assert_eq!(latest, Ok(2.0));
}

/// `ProviderEventIngestor.test.ts` line 505.
#[tokio::test]
async fn skips_a_node_update_only_when_it_matches_the_stored_node() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let waiting = node("thread:ingestor:approval", json!({}));
    let updated = || input(json!({ "type": "node.updated", "node": waiting }));
    let batch = world.sink.with_provider_batch(async {
        let first = ingest(&ingestor, updated()).await;
        let second = ingest(&ingestor, updated()).await;
        Ok::<_, WriteCause>((first.len(), second.len()))
    });
    assert_eq!(batch.await.unwrap(), (1, 0));
    let completed = patched(
        waiting.clone(),
        json!({ "status": "completed", "completedAt": NOW }),
    );
    world
        .write(vec![event("node.updated", THREAD, completed)])
        .await;
    assert_eq!(ingest(&ingestor, updated()).await.len(), 1);
    let projection = world.projection().await;
    let stored = by_id(&projection["nodes"], "thread:ingestor:approval");
    assert_eq!(stored["status"], "waiting");
}

fn seed_run(
    ordinal: u64,
    native_thread: &str,
    status: &str,
    native_turn: Option<&str>,
) -> Vec<Value> {
    let id = |kind: &str| format!("{kind}:rewound:{ordinal}");
    let provider_thread = provider_thread_id(native_thread);
    let completed_at = (status != "running").then_some(NOW);
    let turn_ref = match native_turn {
        Some(turn) => native_ref(turn, "strong"),
        None => native_ref(&format!("synthetic:{ordinal}"), "weak"),
    };
    let mut events = vec![
        event(
            "run.created",
            THREAD,
            json!({
                "id": id("run"),
                "threadId": THREAD,
                "ordinal": ordinal,
                "providerInstanceId": "codex",
                "modelSelection": selection("gpt-5.4"),
                "providerThreadId": provider_thread,
                "userMessageId": id("message"),
                "rootNodeId": id("node"),
                "activeAttemptId": id("attempt"),
                "status": status,
                "requestedAt": NOW,
                "startedAt": NOW,
                "completedAt": completed_at,
                "checkpointId": null,
                "contextHandoffId": null,
            }),
        ),
        event(
            "run-attempt.created",
            THREAD,
            json!({
                "id": id("attempt"),
                "runId": id("run"),
                "attemptOrdinal": 1,
                "rootNodeId": id("node"),
                "providerInstanceId": "codex",
                "providerThreadId": provider_thread,
                "providerTurnId": id("provider-turn"),
                "reason": "initial",
                "status": status,
                "startedAt": NOW,
                "completedAt": completed_at,
            }),
        ),
        event(
            "provider-turn.updated",
            THREAD,
            json!({
                "id": id("provider-turn"),
                "providerThreadId": provider_thread,
                "nodeId": id("node"),
                "runAttemptId": id("attempt"),
                "nativeTurnRef": turn_ref,
                "ordinal": ordinal,
                "status": status,
                "startedAt": NOW,
                "completedAt": completed_at,
            }),
        ),
        event(
            "node.updated",
            THREAD,
            node(
                &id("node"),
                json!({
                    "runId": id("run"),
                    "kind": "root_turn",
                    "status": status,
                    "countsForRun": true,
                    "providerThreadId": provider_thread,
                    "providerTurnId": id("provider-turn"),
                    "checkpointScopeId": "checkpoint-scope:rewound",
                    "completedAt": completed_at,
                }),
            ),
        ),
    ];
    if status == "completed" {
        events.push(event(
            "checkpoint.captured",
            THREAD,
            json!({
                "id": id("checkpoint"),
                "threadId": THREAD,
                "scopeId": "checkpoint-scope:rewound",
                "runId": id("run"),
                "nodeId": id("node"),
                "parentCheckpointId": null,
                "ordinalWithinScope": ordinal,
                "appRunOrdinal": ordinal,
                "ref": format!("refs/t3/checkpoints/rewound/{ordinal}"),
                "status": "ready",
                "files": [],
                "capturedAt": NOW,
            }),
        ));
    }
    events
}

/// `ProviderEventIngestor.test.ts` line 568.
#[tokio::test]
async fn rolls_back_runs_a_provider_rewound_off_its_active_branch() {
    let world = world().created().await;
    for (ordinal, thread, status, turn) in [
        (1, "other-thread", "completed", Some("other-turn")),
        (2, "rewound-thread", "completed", Some("kept-turn")),
        (3, "rewound-thread", "completed", Some("abandoned-turn")),
        (4, "rewound-thread", "interrupted", None),
        (5, "rewound-thread", "running", None),
    ] {
        world.write(seed_run(ordinal, thread, status, turn)).await;
    }
    let rewound = patched(
        provider_thread("rewound-thread"),
        json!({
            "nativeConversationHeadRef": native_ref("kept-turn-reply", "strong"),
            "firstRunOrdinal": 2,
            "lastRunOrdinal": 5,
        }),
    );
    let updated = ProviderEventIngestInput {
        run_id: Some("run:rewound:5".to_owned()),
        ..input(json!({
            "type": "provider_thread.updated",
            "providerThread": rewound,
            "retainedNativeTurnIds": ["turn-started-outside-t3", "kept-turn"],
        }))
    };
    ingest(&world.ingestor(), updated).await;

    let projection = world.projection().await;
    let statuses = |field: &str, kind: &str, count: usize| -> Vec<Value> {
        (1..=count)
            .map(|ordinal| {
                by_id(&projection[field], &format!("{kind}:rewound:{ordinal}"))["status"].clone()
            })
            .collect()
    };
    let expected = [
        "completed",
        "completed",
        "rolled_back",
        "rolled_back",
        "running",
    ];
    assert_eq!(statuses("runs", "run", 5), expected);
    assert_eq!(statuses("nodes", "node", 5), expected);
    assert_eq!(
        statuses("checkpoints", "checkpoint", 3),
        ["ready", "ready", "stale"]
    );
    let stored = by_id(
        &projection["providerThreads"],
        &provider_thread_id("rewound-thread"),
    );
    assert_eq!(stored["lastRunOrdinal"], 5);
}

/// `ProviderEventIngestor.test.ts` line 814.
#[tokio::test]
async fn treats_successful_provider_terminal_markers_as_non_persisted_control_signals() {
    let world = world();
    let terminal = input(json!({
        "type": "turn.terminal",
        "providerThreadId": provider_thread_id("native-thread"),
        "providerTurnId": derive::provider_turn("codex", "native-turn"),
        "runOrdinal": 1,
        "status": "completed",
        "failure": null,
        "threadDisposition": "reusable",
    }));
    let normalized = world.ingestor().normalize(&terminal).await.unwrap();
    assert_eq!(normalized, Vec::<Value>::new());
}

fn background_command(id: &str, run_id: &str, status: &str) -> Value {
    turn_item(
        id,
        101,
        json!({
            "runId": run_id,
            "nodeId": "node:background",
            "providerThreadId": provider_thread_id("native-thread"),
            "providerTurnId": derive::provider_turn("codex", "native-turn"),
            "status": status,
            "title": "Inherited background command",
            "completedAt": (status != "running").then_some(NOW),
            "type": "command_execution",
            "input": "sleep 60",
        }),
    )
}

/// `ProviderEventIngestor.test.ts` line 857, without the router.
#[tokio::test]
async fn persists_an_interrupted_runs_inherited_terminal_under_its_own_run() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    for (run, status) in [("run:prior", "running"), ("run:current", "completed")] {
        let item = background_command("turn-item:inherited", "run:prior", status);
        let updated = ProviderEventIngestInput {
            run_id: Some(run.to_owned()),
            ..item_updated(&item)
        };
        let stored = ingest(&ingestor, updated).await;
        assert_eq!(types(&stored), ["turn-item.updated"]);
        assert_eq!(stored[0]["event"]["runId"], "run:prior");
    }
    let persisted = world.turn_item("turn-item:inherited").await;
    assert_eq!(persisted["runId"], "run:prior");
    assert_eq!(persisted["threadId"], THREAD);
    assert_eq!(persisted["status"], "completed");
}

/// `ProviderEventIngestor.test.ts` line 971, without the router.
#[tokio::test]
async fn persists_a_completed_runs_late_background_terminal_exactly_once() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    for status in ["running", "completed"] {
        let item = background_command("turn-item:late", "run:prior", status);
        let updated = ProviderEventIngestInput {
            run_id: Some("run:prior".to_owned()),
            ..item_updated(&item)
        };
        ingest(&ingestor, updated).await;
    }
    let events = world.stored(None, Some("turn-item.updated")).await;
    let terminals = (events.iter())
        .filter(|stored| stored["event"]["payload"]["status"] == "completed")
        .count();
    assert_eq!(terminals, 1);
}

struct Question {
    key: &'static str,
    request: Value,
    node: Value,
    item: Value,
}

fn question(key: &'static str, ordinal: u64, turn_id: &str, capability: Value) -> Question {
    let id = format!("{THREAD}:{key}");
    let resolved = key == "answered";
    let approval = key == "approval";
    let resolved_at = resolved.then_some(NOW);
    let item_status = if resolved { "completed" } else { "waiting" };
    let request = json!({
        "id": id,
        "nodeId": id,
        "providerTurnId": turn_id,
        "nativeRequestRef": null,
        "kind": if approval { "command" } else { "user_input" },
        "status": if resolved { "resolved" } else { "pending" },
        "responseCapability": capability,
        "createdAt": NOW,
        "resolvedAt": resolved_at,
    });
    let node = node(
        &id,
        json!({
            "kind": if approval { "approval_request" } else { "user_input_request" },
            "status": item_status,
            "providerThreadId": provider_thread_id("questions"),
            "providerTurnId": turn_id,
            "runtimeRequestId": id,
            "completedAt": resolved_at,
        }),
    );
    let mut item = turn_item(
        &id,
        ordinal,
        json!({
            "nodeId": id,
            "providerThreadId": provider_thread_id("questions"),
            "providerTurnId": turn_id,
            "status": item_status,
            "title": "Which option?",
            "completedAt": resolved_at,
            "requestId": id,
        }),
    );
    let fields = match key {
        "approval" => json!({ "type": "approval_request", "requestKind": "command" }),
        "message" => {
            json!({ "type": "user_input_request", "questions": [], "responseMode": "message" })
        }
        _ => json!({ "type": "user_input_request", "questions": [] }),
    };
    item = patched(item, fields);
    Question {
        key,
        request,
        node,
        item,
    }
}

impl Question {
    fn events(&self) -> Vec<Value> {
        vec![
            event("runtime-request.updated", THREAD, self.request.clone()),
            event("node.updated", THREAD, self.node.clone()),
            event("turn-item.updated", THREAD, self.item.clone()),
        ]
    }
}

async fn dismisses_only_native_questions(control: bool) {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let turn_id = derive::provider_turn("codex", "questions");
    let other_turn_id = derive::provider_turn("codex", "other-turn");
    let live = json!({ "type": "live", "providerSessionId": SESSION });
    let fixtures = [
        question("native", 0, &turn_id, live.clone()),
        question(
            "unavailable",
            1,
            &turn_id,
            json!({ "type": "not_resumable", "reason": "Turn ended" }),
        ),
        question("message", 2, &turn_id, json!({ "type": "message" })),
        question("answered", 3, &turn_id, live.clone()),
        question("other-turn", 4, &other_turn_id, live.clone()),
        question("approval", 5, &turn_id, live.clone()),
        question("retained", 6, &turn_id, live),
    ];
    world
        .write(fixtures.iter().flat_map(Question::events).collect())
        .await;
    let retained = format!("{THREAD}:retained");
    let terminal = if control {
        json!({
            "type": "turn.terminal",
            "providerThreadId": provider_thread_id("questions"),
            "providerTurnId": turn_id,
            "runOrdinal": 1,
            "status": "completed",
            "failure": null,
            "threadDisposition": "reusable",
            "retainedRuntimeRequestIds": [retained],
        })
    } else {
        json!({
            "type": "provider_turn.updated",
            "retainedRuntimeRequestIds": [retained],
            "providerTurn": provider_turn(&turn_id, "interrupted"),
        })
    };
    let stored = ingest(&ingestor, input(terminal.clone())).await;
    let projection = world.projection().await;
    for fixture in &fixtures {
        let id = fixture.request["id"].as_str().unwrap();
        let request = by_id(&projection["runtimeRequests"], id);
        let node = by_id(&projection["nodes"], id);
        let item = by_id(&projection["turnItems"], id);
        if matches!(fixture.key, "native" | "unavailable") {
            assert_eq!(request["status"], "cancelled");
            assert!(request["resolvedAt"].is_string());
            assert_eq!(node["status"], "cancelled");
            assert!(node["completedAt"].is_string());
            assert_eq!(item["status"], "cancelled");
            assert!(item["completedAt"].is_string());
        } else {
            assert_eq!(request["status"], fixture.request["status"]);
            assert_eq!(node["status"], fixture.node["status"]);
            assert_eq!(item["status"], fixture.item["status"]);
        }
    }
    let requests = |stored: &[Value]| {
        (types(stored).into_iter())
            .filter(|event_type| *event_type == "runtime-request.updated")
            .count()
    };
    assert_eq!(requests(&stored), 2);
    let pending = (world.services.projections)
        .run(|connection| get_pending_native_user_inputs(connection, THREAD, &turn_id))
        .await
        .unwrap();
    let pending: Vec<_> = (pending.runtime_requests.iter())
        .map(|request| request["id"].as_str().unwrap())
        .collect();
    assert_eq!(pending, [retained.as_str()]);
    let replayed = world.stored(None, Some("runtime-request.updated")).await;
    let cancelled = (replayed.iter())
        .filter(|stored| stored["event"]["payload"]["status"] == "cancelled")
        .count();
    assert_eq!(cancelled, 2);
    let repeated = ingest(&ingestor, input(terminal)).await;
    assert_eq!(requests(&repeated), 0);
}

/// `ProviderEventIngestor.test.ts` line 1114, `interrupted`.
#[tokio::test]
async fn dismisses_only_native_questions_when_a_provider_turn_is_interrupted() {
    dismisses_only_native_questions(false).await;
}

/// `ProviderEventIngestor.test.ts` line 1114, `control`.
#[tokio::test]
async fn dismisses_only_native_questions_when_a_provider_turn_ends_with_a_control_signal() {
    dismisses_only_native_questions(true).await;
}

/// `ProviderEventIngestor.test.ts` line 1309.
#[tokio::test]
async fn preserves_an_answer_committed_after_terminal_normalization_reads_a_pending_question() {
    let normalized = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (reached, released) = (normalized.clone(), release.clone());
    let world = world().created().await.before_write(Arc::new(move |_| {
        let (reached, released) = (reached.clone(), released.clone());
        Box::pin(async move {
            reached.notify_one();
            released.notified().await;
            Ok(())
        })
    }));
    let turn_id = derive::provider_turn("codex", "race");
    let live = json!({ "type": "live", "providerSessionId": SESSION });
    let pending = question("question", 1, &turn_id, live);
    world.write(pending.events()).await;
    let terminal = world.ingestor().ingest_normalized(&input(json!({
        "type": "provider_turn.updated",
        "providerTurn": provider_turn(&turn_id, "completed"),
    })));
    let terminal = tokio::spawn(terminal);
    normalized.notified().await;
    let answers = json!({ "decision": "Use the existing workspace" });
    let done = json!({ "status": "completed", "completedAt": NOW });
    let answered = Question {
        key: pending.key,
        request: patched(
            pending.request,
            json!({ "status": "resolved", "answers": answers, "resolvedAt": NOW }),
        ),
        node: patched(pending.node, done.clone()),
        item: patched(pending.item, done),
    };
    world.write(answered.events()).await;
    release.notify_one();
    let committed = terminal.await.unwrap().unwrap();
    assert_eq!(types(&committed), ["provider-turn.updated"]);
    let projection = world.projection().await;
    let id = format!("{THREAD}:question");
    let request = by_id(&projection["runtimeRequests"], &id);
    assert_eq!(request["status"], "resolved");
    assert_eq!(request["answers"], answers);
    assert_eq!(by_id(&projection["nodes"], &id)["status"], "completed");
    assert_eq!(by_id(&projection["turnItems"], &id)["status"], "completed");
    let history = world.stored(None, Some("runtime-request.updated")).await;
    assert!((history.iter()).all(|stored| stored["event"]["payload"]["status"] != "cancelled"));
}

/// `ProviderEventIngestor.test.ts` line 1479.
#[tokio::test]
async fn persists_a_failed_provider_terminal_as_one_expected_error_item() {
    let world = world().created().await;
    let retry_started_at = format_iso_millis(NOW_MS - 5_000);
    let retry = json!({ "attempt": 3, "maxAttempts": 3, "retryDelayMs": 2_000 });
    let turn_id = derive::provider_turn("codex", "native-turn-failed");
    let terminal = patched(
        failed_terminal("validation_error"),
        json!({
            "providerThreadId": provider_thread_id("native-thread-failed"),
            "providerTurnId": turn_id,
            "failureItemOrdinal": 102,
            "failure": {
                "class": "validation_error",
                "message": "Invalid reasoning effort.",
                "code": "invalid_request",
                "retryable": null,
            },
            "retry": retry,
            "retryStartedAt": retry_started_at,
        }),
    );
    let stored = ingest(&world.ingestor(), input(terminal)).await;
    assert_eq!(types(&stored), ["turn-item.updated"]);
    let projection = world.projection().await;
    let errors: Vec<_> = (projection["visibleTurnItems"].as_array().unwrap().iter())
        .map(|visible| &visible["item"])
        .filter(|item| item["type"] == "error")
        .collect();
    let [error] = errors[..] else {
        panic!("{errors:?}");
    };
    assert_eq!(error["failure"]["message"], "Invalid reasoning effort.");
    assert_eq!(error["failure"]["code"], "invalid_request");
    assert_eq!(error["retry"], retry);
    assert_eq!(error["startedAt"], retry_started_at);
    assert_eq!(
        error["providerThreadId"],
        provider_thread_id("native-thread-failed")
    );
    assert_eq!(error["providerTurnId"], turn_id);
}

/// `ProviderEventIngestor.test.ts` line 1555.
#[tokio::test]
async fn stores_tool_image_bytes_only_where_a_tool_output_image_asset_serves_them() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    // `Buffer.alloc(30_000, 7)` and `Buffer.alloc(20_000, 9)` in base64.
    let read_base64 = "BwcH".repeat(10_000);
    let screenshot_base64 = format!("{}CQk=", "CQkJ".repeat(6_666));
    let tool = |id: &str, ordinal, name: &str, output: Value| {
        turn_item(
            id,
            ordinal,
            json!({
                "title": name,
                "type": "dynamic_tool",
                "toolName": name,
                "input": {},
                "output": output,
            }),
        )
    };
    let read = tool(
        "turn-item:read-image",
        1,
        "Read",
        json!({
            "type": "image",
            "file": { "base64": read_base64, "type": "image/png", "originalSize": 30_000 },
        }),
    );
    let screenshot = tool(
        "turn-item:screenshot",
        2,
        "mcp__t3-code__device_screenshot",
        json!({
            "content": [{
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": "image/png",
                    "data": screenshot_base64,
                },
            }],
        }),
    );
    for item in [&read, &screenshot] {
        ingest(&ingestor, item_updated(item)).await;
    }
    let stored = world.stored(None, Some("turn-item.updated")).await;
    let stored = serde_json::to_string(&stored).unwrap();
    assert!(!stored.contains(&read_base64));
    assert!(stored.contains(&screenshot_base64));
    assert_eq!(
        world.turn_item("turn-item:read-image").await["output"],
        json!({
            "type": "image",
            "file": { "type": "image/png", "originalSize": 30_000, "sizeBytes": 30_000 },
        })
    );
    let images = tool_output_images(&world.turn_item("turn-item:screenshot").await["output"]);
    let [image] = &images[..] else {
        panic!("{} images", images.len());
    };
    assert_eq!(image.mime_type, "image/png");
    assert_eq!(image.data.as_deref(), Some(screenshot_base64.as_str()));
}

/// `ProviderEventIngestor.test.ts` line 1646.
#[tokio::test]
async fn keeps_a_steered_message_pending_until_the_provider_reports_it_read() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let id = derive::user_turn_item("message:steer-read");
    let steer = turn_item(
        &id,
        1,
        json!({
            "runId": "run:steer-read",
            "type": "user_message",
            "createdBy": "user",
            "creationSource": "web",
            "messageId": "message:steer-read",
            "inputIntent": "steer",
            "text": "Steer behind a command",
            "attachments": [],
        }),
    );
    let updated = |status: &str| {
        input(json!({
            "type": "steer.updated",
            "threadId": THREAD,
            "runId": "run:steer-read",
            "messageId": "message:steer-read",
            "status": status,
        }))
    };
    ingest(&ingestor, item_updated(&steer)).await;
    ingest(&ingestor, updated("pending")).await;
    let pending = world.turn_item(&id).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["completedAt"], Value::Null);
    ingest(&ingestor, updated("completed")).await;
    assert_eq!(world.turn_item(&id).await["status"], "completed");
}

/// `ProviderEventIngestor.test.ts` line 1713.
#[tokio::test]
async fn stores_a_bounded_copy_of_a_large_file_change_diff_in_both_sqlite_tables() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let large_diff = format!("@@ -0,0 +1 @@\n{}", "+generated line\n".repeat(150_000));
    let change = |id: &str, ordinal, diff: &str| {
        turn_item(
            id,
            ordinal,
            json!({ "type": "file_change", "fileName": "src/generated.ts", "diffStr": diff }),
        )
    };
    let large = change("turn-item:large-diff", 1, &large_diff);
    let small = change("turn-item:small-diff", 2, "@@ -1 +1 @@\n-old\n+new\n");
    for item in [&large, &small] {
        ingest(&ingestor, item_updated(item)).await;
    }
    let (events, projection): (i64, i64) = (world.services.projections)
        .run(|connection| {
            connection.query_row(
                "SELECT
                  (SELECT SUM(LENGTH(payload_json)) FROM orchestration_events
                    WHERE stream_id = ?1 AND event_type = 'turn-item.updated'),
                  (SELECT SUM(LENGTH(payload_json)) FROM orchestration_v2_projection_turn_items
                    WHERE thread_id = ?1)",
                [THREAD],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .await
        .unwrap();
    assert!(large_diff.len() > 2_000_000);
    assert!(events < 100_000);
    assert!(projection < 100_000);
    let stored = world.turn_item("turn-item:large-diff").await;
    assert_eq!(stored["type"], "file_change");
    assert_eq!(stored["fileName"], "src/generated.ts");
    let diff = stored["diffStr"].as_str().unwrap();
    assert!(diff.len() < 40_000);
    assert!(large_diff.starts_with(diff.split("\n…").next().unwrap()));
    assert_eq!(world.turn_item("turn-item:small-diff").await, small);
}

/// `ProviderEventIngestor.test.ts` line 1791. Its check of Effect's trace spans has no counterpart.
#[tokio::test]
async fn routes_provider_owned_child_artifacts_to_their_child_app_thread() {
    let world = world();
    let ingestor = world.ingestor();
    let child_id = derive::thread_from_provider_thread("codex", None, "native-subagent-thread");
    let offered = child(
        &child_id,
        json!({
            "title": "inspect package",
            "forkedFrom": { "type": "node", "nodeId": "node:parent-subagent" },
        }),
    );
    let created = ingestor.normalize(&app_thread_created(&offered)).await;
    let created = created.unwrap();
    let message = input(json!({
        "type": "message.updated",
        "message": {
            "createdBy": "agent",
            "creationSource": "provider",
            "id": "message:subagent-response",
            "threadId": child_id,
            "runId": null,
            "nodeId": "node:subagent-root",
            "role": "assistant",
            "text": "Subagent result",
            "attachments": [],
            "streaming": false,
            "createdAt": NOW,
            "updatedAt": NOW,
        },
    }));
    let message = ingestor.normalize(&message).await.unwrap();
    assert_eq!(created[0]["type"], "thread.created");
    assert_eq!(created[0]["threadId"], child_id);
    assert_eq!(message[0]["type"], "message.updated");
    assert_eq!(message[0]["threadId"], child_id);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    None,
    Write,
    Git,
}

async fn rechecks_a_pending_native_childs_branch(
    parent_moved: bool,
    failure: Failure,
    temporary_branch: &str,
) {
    const WORKTREE: &str = "/worktrees/shared";
    let child_id = derive::thread_from_provider_thread("codex", None, "child-created-in-rename");
    let before_commit = Arc::new(Notify::new());
    let allow_commit = Arc::new(Notify::new());
    let corrections = Arc::new(AtomicUsize::new(0));
    let (reached, allowed) = (before_commit.clone(), allow_commit.clone());
    let (counted, id) = (corrections.clone(), child_id.clone());
    let mut world = world().before_write(Arc::new(move |events| {
        let of_child = |event_type: &str| {
            (events.iter()).any(|event| event["type"] == event_type && event["threadId"] == *id)
        };
        let creates = of_child("thread.created");
        let fails = of_child("thread.metadata-updated")
            && counted.fetch_add(1, Ordering::SeqCst) == 0
            && failure == Failure::Write;
        let (reached, allowed) = (reached.clone(), allowed.clone());
        Box::pin(async move {
            if fails {
                return Err(EventSinkWriteError {
                    event_count: 1,
                    command_id: None,
                    cause: None,
                });
            }
            if creates {
                reached.notify_one();
                allowed.notified().await;
            }
            Ok(())
        })
    }));
    let head = Arc::new(Mutex::new(temporary_branch.to_owned()));
    let checked_out = head.clone();
    world.services.resolve_branch_name = Arc::new(move |cwd, reference| {
        assert_eq!((cwd.as_str(), reference.as_str()), (WORKTREE, "HEAD"));
        let branch = match failure {
            Failure::Git => Err("Read failed".to_owned()),
            _ => Ok(Some(checked_out.lock().unwrap().clone())),
        };
        Box::pin(async move { branch })
    });
    let parent = patched(
        thread(THREAD),
        json!({ "branch": temporary_branch, "worktreePath": WORKTREE }),
    );
    world
        .write(vec![event("thread.created", THREAD, parent.clone())])
        .await;
    let ingestor = world.ingestor();
    let offered = child(
        &child_id,
        json!({ "branch": temporary_branch, "worktreePath": WORKTREE }),
    );
    let creation = app_thread_created(&offered);
    let created = tokio::spawn(ingestor.ingest_normalized(&creation));
    before_commit.notified().await;
    "generated-branch".clone_into(&mut head.lock().unwrap());
    let moved = if parent_moved {
        json!({ "branch": "user/checkout", "worktreePath": "/worktrees/shared-moved" })
    } else {
        json!({ "branch": "generated-branch" })
    };
    let moved = patched(parent, moved);
    world
        .write(vec![event("thread.metadata-updated", THREAD, moved)])
        .await;
    let on_old_branch: i64 = (world.services.projections)
        .run(|connection| {
            connection.query_row(
                "SELECT COUNT(*) FROM orchestration_v2_projection_threads
                WHERE json_extract(payload_json, '$.worktreePath') = ?1
                  AND json_extract(payload_json, '$.branch') = ?2",
                [WORKTREE, temporary_branch],
                |row| row.get(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(on_old_branch, 0);
    allow_commit.notify_one();
    let stored = created.await.unwrap().unwrap();
    assert_eq!(stored[0]["event"]["type"], "thread.created");
    let child = world.thread(&child_id).await;
    let expected = if failure == Failure::None {
        "generated-branch"
    } else {
        temporary_branch
    };
    assert_eq!(child["branch"], expected);
    assert_eq!(child["worktreePath"], WORKTREE);
    let expected = usize::from(failure != Failure::Git);
    assert_eq!(corrections.load(Ordering::SeqCst), expected);
    assert_eq!(ingest(&ingestor, creation).await, Vec::<Value>::new());
}

/// `ProviderEventIngestor.test.ts` line 1882, row 1.
#[tokio::test]
async fn rechecks_a_pending_native_childs_branch_after_the_rename_scan() {
    rechecks_a_pending_native_childs_branch(false, Failure::None, "t3/abcd1234").await;
}

/// `ProviderEventIngestor.test.ts` line 1882, row 2.
#[tokio::test]
async fn rechecks_a_pending_native_childs_branch_when_the_parent_moved() {
    rechecks_a_pending_native_childs_branch(true, Failure::None, "t3/abcd1234").await;
}

/// `ProviderEventIngestor.test.ts` line 1882, row 3.
#[tokio::test]
async fn keeps_a_native_child_whose_branch_correction_cannot_be_written() {
    rechecks_a_pending_native_childs_branch(false, Failure::Write, "t3/abcd1234").await;
}

/// `ProviderEventIngestor.test.ts` line 1882, row 4.
#[tokio::test]
async fn keeps_a_native_child_whose_branch_git_cannot_read() {
    rechecks_a_pending_native_childs_branch(false, Failure::Git, "t3/abcd1234").await;
}

/// `ProviderEventIngestor.test.ts` line 1882, row 5.
#[tokio::test]
async fn rechecks_a_pending_native_childs_branch_with_a_custom_prefix() {
    rechecks_a_pending_native_childs_branch(false, Failure::None, "my-prefix/abcd1234").await;
}

/// `ProviderEventIngestor.test.ts` line 2019, `explicit` and `detached`.
#[tokio::test]
async fn preserves_a_native_childs_branch_when_the_checkout_needs_no_correction() {
    for (branch, head) in [
        ("child-feature", Some("child-feature")),
        ("t3/abcd1234", None),
    ] {
        let mut world = world();
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        world.services.resolve_branch_name = Arc::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(head.map(str::to_owned)) })
        });
        let fields =
            |branch: &str| json!({ "branch": branch, "worktreePath": "/worktrees/shared" });
        let parent = patched(thread(THREAD), fields("parent-feature"));
        world
            .write(vec![event("thread.created", THREAD, parent)])
            .await;
        let offered = child("thread:no-correction", fields(branch));
        let stored = ingest(&world.ingestor(), app_thread_created(&offered)).await;
        assert_eq!(world.thread("thread:no-correction").await["branch"], branch);
        assert_eq!(stored.len(), 1);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }
}

/// `ProviderEventIngestor.test.ts` line 2083.
#[tokio::test]
async fn updates_provider_child_metadata_without_recreating_its_saved_thread() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let id = "thread:workflow-member";
    let offered = child(id, json!({ "title": "Inspect checkout" }));
    let (first, second) = tokio::join!(
        ingest(&ingestor, app_thread_created(&offered)),
        ingest(&ingestor, app_thread_created(&offered)),
    );
    assert_eq!(types(&[first, second].concat()), ["thread.created"]);
    let saved = canonical(patched(
        offered.clone(),
        json!({
            "archivedAt": NOW,
            "deletedAt": NOW,
            "activeProviderThreadId": provider_thread_id("native-thread"),
            "branch": "user/checkout",
        }),
    ));
    world
        .write(vec![event("thread.deleted", id, saved.clone())])
        .await;
    let mut metadata = Value::Null;
    for model in ["gpt-5.4", "gpt-6.1-sol"] {
        metadata = json!({ "title": "Review checkout", "modelSelection": selection(model) });
        let update = app_thread_created(&patched(offered.clone(), metadata.clone()));
        let updated = ingest(&ingestor, update).await;
        assert_eq!(types(&updated), ["thread.metadata-updated"]);
        let stored = world.thread(id).await;
        let mut expected = patched(saved.clone(), metadata.clone());
        expected["updatedAt"] = stored["updatedAt"].clone();
        assert_eq!(stored, expected);
    }
    let repeated = app_thread_created(&patched(offered, metadata));
    assert_eq!(ingest(&ingestor, repeated).await, Vec::<Value>::new());
}

/// `ProviderEventIngestor.test.ts` line 2167.
#[tokio::test]
async fn applies_an_agents_mode_change_without_undoing_newer_thread_settings() {
    let world = world();
    let ingestor = world.ingestor();
    let saved = |mode: &str| {
        json!({
            "instanceId": "codex",
            "model": "gpt-6.1-sol",
            "options": [{ "id": "effort", "value": "high" }, { "id": "mode", "value": mode }],
        })
    };
    let root = patched(thread(THREAD), json!({ "modelSelection": saved("plan") }));
    world
        .write(vec![event("thread.created", THREAD, root)])
        .await;
    let change = |instance: &str, from: &str| {
        input(json!({
            "type": "thread_model_selection.updated",
            "threadId": THREAD,
            "instanceId": instance,
            "changes": [{ "id": "mode", "from": from, "to": "default" }],
        }))
    };
    let changed = ingest(&ingestor, change("codex", "plan")).await;
    assert_eq!(types(&changed), ["thread.model-selection-updated"]);
    assert_eq!(
        world.thread(THREAD).await["modelSelection"],
        saved("default")
    );
    let none = Vec::<Value>::new();
    assert_eq!(ingest(&ingestor, change("codex", "plan")).await, none);
    let other = change("other-instance", "default");
    assert_eq!(ingest(&ingestor, other).await, none);
}

/// `ProviderEventIngestor.test.ts` line 2221.
#[tokio::test]
async fn recovers_a_missing_claude_child_once_and_preserves_saved_metadata_on_later_recovery() {
    let world = world().created().await;
    let ingestor = world.ingestor();
    let id = "thread:recovered-claude-child";
    let claude = |model: &str| json!({ "instanceId": "claude", "model": model });
    let recovered = child(
        id,
        json!({
            "title": "Recovered subagent",
            "providerInstanceId": "claude",
            "modelSelection": claude("claude-sonnet-4-6"),
            "createdBy": "agent",
            "creationSource": "provider",
        }),
    );
    let offer = |app_thread: &Value, create_only: bool| {
        input(json!({
            "type": "app_thread.created",
            "driver": "claude",
            "appThread": app_thread,
            "createOnly": create_only,
        }))
    };
    let (first, second) = tokio::join!(
        ingest(&ingestor, offer(&recovered, true)),
        ingest(&ingestor, offer(&recovered, true)),
    );
    assert_eq!(types(&[first, second].concat()), ["thread.created"]);
    assert_eq!(world.thread(id).await, recovered);

    let renamed = patched(
        recovered.clone(),
        json!({
            "title": "Review authentication",
            "modelSelection": claude("claude-opus-4-6"),
        }),
    );
    ingest(&ingestor, offer(&renamed, false)).await;
    let saved = world.thread(id).await;
    assert_eq!(saved["title"], "Review authentication");
    assert_eq!(saved["modelSelection"]["model"], "claude-opus-4-6");
    let repeated = ingest(&ingestor, offer(&recovered, true)).await;
    assert_eq!(repeated, Vec::<Value>::new());
    assert_eq!(world.thread(id).await, saved);
}

/// `ProviderEventIngestor.test.ts` line 2290.
#[tokio::test]
async fn moves_a_native_subagents_thread_to_its_later_model_through_a_database_lock() {
    let failing = failing_writes(vec![lock_timeout(), lock_timeout()], |events| {
        has_type(events, "thread.model-selection-updated")
    });
    let world = world().created().await.before_write(failing);
    let ingestor = world.ingestor();
    let id = "thread:late-model-subagent";
    let with_effort = |model: &str, effort: &str| {
        json!({
            "instanceId": "codex",
            "model": model,
            "options": [{ "id": "reasoningEffort", "value": effort }],
        })
    };
    let offered = child(
        id,
        json!({ "title": "review design", "modelSelection": with_effort("gpt-5.4", "xhigh") }),
    );
    ingest(&ingestor, app_thread_created(&offered)).await;
    let subagent = json!({
        "id": "node:late-model-subagent",
        "threadId": THREAD,
        "runId": null,
        "parentNodeId": "node:root",
        "origin": "provider_native",
        "createdBy": "agent",
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerThreadId": null,
        "childThreadId": id,
        "nativeTaskRef": null,
        "prompt": "Review the design",
        "title": "review design",
        "model": "gpt-6.1-sol",
        "status": "running",
        "result": null,
        "startedAt": NOW,
        "completedAt": null,
        "updatedAt": NOW,
    });
    let updated =
        |subagent: &Value| input(json!({ "type": "subagent.updated", "subagent": subagent }));
    let first = ingest(&ingestor, updated(&subagent)).await;
    let repeated = ingest(&ingestor, updated(&subagent)).await;
    assert_eq!(
        types(&first),
        ["subagent.updated", "thread.model-selection-updated"]
    );
    assert_eq!(first[0]["event"]["threadId"], THREAD);
    assert_eq!(first[1]["event"]["threadId"], id);
    assert_eq!(types(&repeated), ["subagent.updated"]);
    assert_eq!(
        world.thread(id).await["modelSelection"],
        selection("gpt-6.1-sol")
    );

    let low = with_effort("gpt-6.1-sol", "low");
    let reported = patched(subagent.clone(), json!({ "modelSelection": low }));
    let reported = ingest(&ingestor, updated(&reported)).await;
    assert_eq!(
        types(&reported),
        ["subagent.updated", "thread.model-selection-updated"]
    );
    assert_eq!(world.thread(id).await["modelSelection"], low);
    let recovered = ingest(&ingestor, updated(&subagent)).await;
    assert_eq!(types(&recovered), ["subagent.updated"]);
    assert_eq!(world.thread(id).await["modelSelection"], low);
}

fn completed_provider_turn() -> ProviderEventIngestInput {
    input(json!({
        "type": "provider_turn.updated",
        "providerTurn": provider_turn("provider-turn:locked", "completed"),
    }))
}

async fn provider_turn_ids(world: &World) -> Vec<Value> {
    let projection = world.projection().await;
    (projection["providerTurns"].as_array().unwrap().iter())
        .map(|turn| turn["id"].clone())
        .collect()
}

/// `ProviderEventIngestor.test.ts` line 2470. Neither guard matches a stored run, so a guarded
/// write correctly commits nothing.
#[tokio::test]
async fn a_provider_event_write_outlasts_a_brief_database_lock() {
    let run = json!({
        "runId": "run:locked",
        "activeAttemptId": "attempt:locked",
        "expectedStatus": "running",
    });
    let owner = json!({
        "providerThreadId": "provider-thread:locked",
        "runId": "run:locked",
        "activeAttemptId": "attempt:locked",
        "expectedLastRunOrdinal": 1,
    });
    for (run_current, thread_owner, persisted) in [
        (None, None, vec![json!("provider-turn:locked")]),
        (Some(run), None, Vec::new()),
        (None, Some(owner), Vec::new()),
    ] {
        let failing = failing_writes(vec![lock_timeout(), lock_timeout()], |_| true);
        let world = world().created().await.before_write(failing);
        let guarded = ProviderEventIngestInput {
            write_if_run_current: run_current,
            write_if_provider_thread_owner: thread_owner,
            ..completed_provider_turn()
        };
        ingest(&world.ingestor(), guarded).await;
        assert_eq!(provider_turn_ids(&world).await, persisted);
    }
}

/// `ProviderEventIngestor.test.ts` line 2496. The write after the queued errors would succeed, so
/// failing proves the retries stopped.
#[tokio::test]
async fn fails_a_provider_event_write_that_stays_locked_or_fails_for_another_reason() {
    for errors in [
        vec![lock_timeout(), lock_timeout(), lock_timeout()],
        vec![reason("ConstraintError")],
    ] {
        let failing = failing_writes(errors, |_| true);
        let world = world().created().await.before_write(failing);
        let failed = world
            .ingestor()
            .ingest_normalized(&completed_provider_turn())
            .await;
        let error = failed.unwrap_err();
        assert_eq!(error.tag(), "ProviderEventPublishError");
        assert_eq!(provider_turn_ids(&world).await, Vec::<Value>::new());
    }
}

/// The sink reports a lock with SQLite's own code, not with Effect's reason.
#[test]
fn recognises_the_lock_error_of_the_real_sink() {
    let error = |errcode: i64| EventSinkWriteError {
        event_count: 1,
        command_id: Some("command:1".to_owned()),
        cause: Some(json!({ "message": "failed", "errcode": errcode, "errstr": "failed" })),
    };
    for (errcode, locked) in [(5, true), (6, true), (261, true), (19, false), (787, false)] {
        let error = write_error(error(errcode));
        assert_eq!(super::super::is_lock_timeout(&error), locked, "{errcode}");
        assert_eq!(error["commandId"], "command:1");
        assert_eq!(error["cause"]["errcode"], errcode);
    }
}

struct OutOfMemory;

impl AgentScopeShape for OutOfMemory {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        _name: String,
        _thread_id: Option<String>,
        _env: Option<std::collections::HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        Box::pin(async move {
            AgentScopeCommand {
                command,
                args,
                unit: None,
            }
        })
    }

    fn oom_killed(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async move { thread_id == THREAD })
    }

    fn stop(&self, _unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn kill(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn clear(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }
}

#[tokio::test]
async fn reports_a_turn_the_kernel_killed_as_out_of_memory() {
    let mut world = world().created().await;
    world.services.agent_scope = Arc::new(OutOfMemory);
    let stored = ingest(&world.ingestor(), input(failed_terminal("unknown"))).await;
    let failure = &stored[0]["event"]["payload"]["failure"];
    assert_eq!(failure["message"], "Killed: out of memory.");
    assert_eq!(failure["code"], "oom_kill");
    assert_eq!(failure["class"], "unknown");
}

#[tokio::test]
async fn stores_step_durations_from_the_previous_plan() {
    let mut world = world().created().await;
    let later = Arc::new(AtomicBool::new(false));
    let clock = later.clone();
    world.services.now = Arc::new(move || {
        if clock.load(Ordering::SeqCst) {
            NOW_MS + 120_000
        } else {
            NOW_MS
        }
    });
    let ingestor = world.ingestor();
    let plan = |status: &str| {
        input(json!({
            "type": "plan.updated",
            "plan": {
                "id": "plan:1",
                "threadId": THREAD,
                "runId": null,
                "nodeId": "node:plan",
                "kind": "todo_list",
                "status": "active",
                "steps": [{ "id": "one", "text": "First task", "status": status }],
            },
        }))
    };
    let started = ingest(&ingestor, plan("running")).await;
    assert_eq!(types(&started), ["plan.updated"]);
    let step = &started[0]["event"]["payload"]["steps"][0];
    assert_eq!(step["durationAnchorAt"], NOW);
    later.store(true, Ordering::SeqCst);
    let done = ingest(&ingestor, plan("completed")).await;
    let step = &done[0]["event"]["payload"]["steps"][0];
    assert_eq!(step["durationMs"].as_f64(), Some(120_000.0));
    assert_eq!(step.get("durationAnchorAt"), None);
    let stored: String = (world.services.projections)
        .run(|connection| {
            connection.query_row(
                "SELECT payload_json FROM orchestration_v2_projection_plans",
                [],
                |row| row.get(0),
            )
        })
        .await
        .unwrap();
    assert!(stored.contains(r#""durationMs":120000"#), "{stored}");
    assert!(!stored.contains("120000.0"), "{stored}");
}

#[tokio::test]
async fn persists_nothing_for_events_the_session_manager_handles() {
    let ingestor = world().ingestor();
    for event_type in [
        "background_work.updated",
        "background_work.lost",
        "command_output.delta",
        "prompt_suggestion.updated",
    ] {
        let normalized = ingestor
            .normalize(&input(json!({ "type": event_type })))
            .await;
        assert_eq!(normalized, Ok(Vec::new()));
    }
}
