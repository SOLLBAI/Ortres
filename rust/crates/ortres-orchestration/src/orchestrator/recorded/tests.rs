use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_provider::provider_core::server_id_allocator::derive;
use serde_json::{Value, json};

use super::fixture::{Cells, Operation};
use super::replay::START;
use super::{Outcome, Sequence, Service, Waits, replay, sequences};
use crate::effect_outbox::PendingOrchestrationEffectV2;
use crate::event_sink::sql_context::{EventSinkOptions, SqlEventSink, layer};
use crate::event_sink::test_fixture::{NoHosts, database};
use crate::event_sink::write_effect::{
    CancelUnsettledEffects, CommitCommandInput, CommitNoopCommandInput, CommitRejectedCommandInput,
    WriteWithEffectsInput,
};
use crate::orchestrator::closure::Reached;
use crate::sql_client::SqlClient;

/// The effects that a stop cancels before they ran.
const STARTS: [&str; 2] = ["provider-turn.start", "provider-turn.restart"];

/// Commits what Node's orchestrator committed for each command and in reaction to each write, so
/// that a replay of it proves the reader, the comparison and the store below the orchestrator.
struct Stored {
    sink: SqlEventSink,
    now: Arc<AtomicI64>,
    operations: Vec<Operation>,
    done: AtomicUsize,
    continuations: Mutex<Vec<Value>>,
    /// The number of an operation, and the function without a port that it reaches.
    reaches: Option<(usize, Reached)>,
    reached: Mutex<Option<Reached>>,
}

impl Stored {
    fn new(sequence: &Sequence) -> Self {
        let now = Arc::new(AtomicI64::new(START));
        let clock = Arc::clone(&now);
        let sink = layer(
            SqlClient::new(database()),
            EventSinkOptions {
                hosts: Arc::new(NoHosts),
                now: Arc::new(move || clock.load(Ordering::SeqCst)),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        );
        let operations = sequence.operations.iter();
        Self {
            sink,
            now,
            operations: operations
                .filter(|operation| operation.line["op"] != "session")
                .cloned()
                .collect(),
            done: AtomicUsize::new(0),
            continuations: Mutex::default(),
            reaches: None,
            reached: Mutex::default(),
        }
    }

    fn operation(&self) -> &Operation {
        &self.operations[self.done.load(Ordering::SeqCst)]
    }

    async fn perform(&self) -> Result<Value, Value> {
        let operation = self.operation();
        let line = &operation.line;
        self.commit(operation).await;
        match line.get("error") {
            Some(error) => Err(error.clone()),
            None => Ok(line["result"].clone()),
        }
    }

    /// Commits the operation's rows, except the events that a `write` stored itself.
    async fn commit(&self, operation: &Operation) {
        let Operation { line, changes, .. } = operation;
        let offered = line["continuations"].as_array().cloned();
        *self.continuations.lock().unwrap() = offered.unwrap_or_default();
        let written = line["result"].as_array();
        let rows = |table: &str| -> Vec<&Cells> {
            let rows = changes.get(table).map(BTreeMap::values);
            let mut rows: Vec<_> = rows.into_iter().flatten().flatten().collect();
            rows.sort_by_key(|row| row.get("sequence").and_then(Value::as_u64));
            rows
        };
        let text = |cell: &Value| cell.as_str().unwrap().to_owned();
        let receipts = rows("orchestration_command_receipts");
        let mut events = rows("orchestration_events");
        events.retain(|row| written.is_none_or(|written| !written.contains(&row["sequence"])));
        let command_of = |row: &Cells| row.get("command_id").map(text);
        // Effects of a side chat or of a queued run's start have a command id that no event has.
        let named = |id: &Option<String>| events.iter().any(|row| command_of(row) == *id);
        let (new_effects, old_effects): (Vec<_>, Vec<_>) = rows("orchestration_v2_effect_outbox")
            .into_iter()
            .partition(|row| row.contains_key("command_id"));
        // The reason names a run, whose id says which thread's starts were cancelled.
        let cancelled = |thread_id: &str| {
            let runs = derive::run(thread_id, 0);
            let mut reasons = old_effects.iter().filter_map(|row| row.get("last_error"));
            let reason = reasons.find(|reason| text(reason).contains(runs.trim_end_matches('0')));
            reason.map(|reason| CancelUnsettledEffects {
                effect_types: STARTS.map(str::to_owned).to_vec(),
                reason: text(reason),
            })
        };
        let has_reaction = named(&None);
        for group in events.chunk_by(|left, right| command_of(left) == command_of(right)) {
            let command_id = command_of(group[0]);
            let effects = new_effects.iter().filter(|row| {
                let id = command_of(row);
                id == command_id || (!named(&id) && command_id.is_none() == has_reaction)
            });
            let effects = effects.map(|row| PendingOrchestrationEffectV2 {
                id: text(&row["effect_id"]),
                command_id: text(&row["command_id"]),
                thread_id: text(&row["thread_id"]),
                request: serde_json::from_value(row["payload_json"].clone()).unwrap(),
                available_at: Some(text(&row["available_at"])),
            });
            let events = group
                .iter()
                .map(|row| operation.domain_event(row))
                .collect();
            let effects = effects.collect();
            let receipt = receipts.iter().find(|row| command_of(row) == command_id);
            let writes = &self.sink.writes;
            let Some(receipt) = receipt else {
                let input = WriteWithEffectsInput {
                    command_id,
                    events,
                    effects,
                    ..Default::default()
                };
                writes.write_effect(input).await.unwrap();
                continue;
            };
            let input = CommitCommandInput {
                command_id: text(&receipt["command_id"]),
                thread_id: text(&receipt["aggregate_id"]),
                command_type: text(&receipt["command_type"]),
                accepted_at: text(&receipt["accepted_at"]),
                events,
                effects,
                cancel_unsettled_effects: cancelled(&text(&receipt["aggregate_id"])),
                ..Default::default()
            };
            writes.commit_command_effect(input).await.unwrap();
        }
        let without_events = receipts.iter().filter(|receipt| {
            let mut events = events.iter();
            events.all(|event| command_of(event) != command_of(receipt))
        });
        for receipt in without_events {
            let writes = &self.sink.writes;
            let command_id = text(&receipt["command_id"]);
            let thread_id = text(&receipt["aggregate_id"]);
            let command_type = text(&receipt["command_type"]);
            let accepted_at = text(&receipt["accepted_at"]);
            if receipt["status"] == "rejected" {
                let input = CommitRejectedCommandInput {
                    command_id,
                    thread_id,
                    command_type,
                    rejected_at: accepted_at,
                    error: text(&receipt["error"]),
                };
                writes.commit_rejected_command_effect(input).await.unwrap();
            } else {
                let input = CommitNoopCommandInput {
                    command_id,
                    thread_id,
                    command_type,
                    accepted_at,
                };
                writes.commit_noop_command_effect(input).await.unwrap();
            }
        }
    }
}

impl Service for Stored {
    fn sink(&self) -> &SqlEventSink {
        &self.sink
    }

    fn set_now(&self, millis: i64) {
        self.now.store(millis, Ordering::SeqCst);
    }

    fn set_session(&self, _provider_session_id: &str, _state: &Value) {}

    fn take_continuations(&self) -> Vec<Value> {
        std::mem::take(&mut self.continuations.lock().unwrap())
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
        _limit: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        async move {
            assert_eq!(&self.operation().line["command"], command);
            self.perform().await
        }
        .boxed()
    }

    fn call<'a>(
        &'a self,
        method: &'a str,
        _args: &'a [Value],
    ) -> BoxFuture<'a, Result<Value, Value>> {
        assert_eq!(self.operation().line["method"], method);
        self.perform().boxed()
    }

    fn settled(&self) -> BoxFuture<'_, ()> {
        async {
            let operation = self.operation();
            if operation.line["op"] == "write" {
                self.commit(operation).await;
            }
            let done = self.done.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some((number, reached)) = self.reaches
                && number == done
            {
                *self.reached.lock().unwrap() = Some(reached);
            }
        }
        .boxed()
    }

    fn take_reached(&self) -> Option<Reached> {
        self.reached.lock().unwrap().take()
    }
}

#[tokio::test]
async fn the_store_keeps_what_the_orchestrator_commits_as_node_does() {
    let recording = sequences();
    let mut different = Vec::new();
    for sequence in &recording.sequences {
        match replay(sequence, &Stored::new(sequence)).await {
            Outcome::Same => {}
            outcome => different.push(format!("{outcome:?}")),
        }
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
}

fn named(name: &str) -> Sequence {
    let sequences = sequences().sequences.into_iter();
    let mut found = sequences.filter(|sequence| sequence.name == name);
    found.next().unwrap()
}

#[tokio::test]
async fn a_difference_names_the_operation_and_the_path() {
    let mut sequence = named("creates a thread");
    let service = Stored::new(&sequence);
    let events = sequence.operations[1]
        .changes
        .get_mut("orchestration_events");
    let event = events.unwrap().values_mut().next().unwrap().as_mut();
    event.unwrap()["payload_json"]["branch"] = "main".into();
    assert_eq!(
        replay(&sequence, &service).await,
        Outcome::Differs(
            "creates a thread: operation 2 (thread.create create:a)\n  \
             orchestration_events[2].payload_json.branch\n  Node: \"main\"\n  Rust: null"
                .to_owned()
        )
    );
}

/// An operation ends with a result or an error, never with both.
fn ends_with(line: &mut Value, field: &str, node: Value) {
    if field == "error" {
        line.as_object_mut().unwrap().remove("result");
    }
    line[field] = node;
}

#[tokio::test]
async fn an_answer_that_differs_is_found_although_the_rows_agree() {
    for (field, node, path) in [
        ("result", json!({ "sequence": 9 }), "result.events"),
        ("error", json!({ "_tag": "X" }), "error"),
        (
            "continuations",
            json!([{ "threadId": "a" }]),
            "continuations[0]",
        ),
    ] {
        let mut sequence = named("creates a thread");
        let service = Stored::new(&sequence);
        ends_with(&mut sequence.operations[1].line, field, node);
        let Outcome::Differs(found) = replay(&sequence, &service).await else {
            panic!("a different {field} was not found");
        };
        assert_eq!(found.lines().nth(1), Some(format!("  {path}").as_str()));
    }
}

const BY_THE_CALL: Reached = Reached {
    function: "dispatchX",
    by_call: true,
};
const BY_A_REACTION: Reached = Reached {
    function: "reactionX",
    by_call: false,
};

fn waits(compared: usize, operation: &str, function: &'static str) -> Outcome {
    Outcome::Waits(Waits {
        compared,
        operation: operation.to_owned(),
        function,
    })
}

#[tokio::test]
async fn a_command_without_a_port_makes_its_sequence_wait() {
    let sequence = named("creates a thread");
    let mut service = Stored::new(&sequence);
    service.reaches = Some((2, BY_THE_CALL));
    service.operations[1].line["error"] =
        json!({ "_tag": "OrchestratorDispatchError", "message": "", "commandType": "x" });
    let expected = waits(1, "thread.create create:a", "dispatchX");
    assert_eq!(replay(&sequence, &service).await, expected);
}

/// The function was reached before the sequence began, so it explains nothing in it.
#[tokio::test]
async fn what_an_earlier_operation_reached_excuses_nothing() {
    let sequence = named("creates a thread");
    let service = Stored::new(&sequence);
    *service.reached.lock().unwrap() = Some(BY_THE_CALL);
    assert_eq!(replay(&sequence, &service).await, Outcome::Same);
}

#[tokio::test]
async fn a_difference_before_the_first_open_function_is_found() {
    let mut sequence = named("creates a thread");
    let mut service = Stored::new(&sequence);
    service.reaches = Some((3, BY_THE_CALL));
    let tables = &mut sequence.operations[1].changes;
    let threads = tables.get_mut("orchestration_v2_projection_threads");
    let thread = threads.unwrap().values_mut().next().unwrap().as_mut();
    thread.unwrap()["payload_json"]["title"] = "Other".into();
    let Outcome::Differs(found) = replay(&sequence, &service).await else {
        panic!("the difference was not found");
    };
    assert!(found.starts_with("creates a thread: operation 2 "));
}

/// Replays a plain message whose reaction reaches a function without a port, after Node's row of
/// `table` got another `column`.
async fn with_other_row(table: &str, column: &str) -> Outcome {
    let mut sequence = named("starts a plain message");
    let mut service = Stored::new(&sequence);
    service.reaches = Some((3, BY_A_REACTION));
    let rows = sequence.operations[2].changes.get_mut(table).unwrap();
    let row = rows.values_mut().next().unwrap().as_mut().unwrap();
    row[column] = json!({ "other": true });
    replay(&sequence, &service).await
}

/// A reaction without a port leaves rows out, but the command it follows did its own part.
#[tokio::test]
async fn a_reaction_without_a_port_excuses_only_what_the_command_did_not_do() {
    let excused = with_other_row("orchestration_v2_projection_runs", "payload_json").await;
    assert_eq!(excused, waits(2, "message.dispatch send:1", "reactionX"));
    for (table, column) in [
        ("orchestration_events", "payload_json"),
        ("orchestration_v2_effect_outbox", "payload_json"),
        ("orchestration_command_receipts", "accepted_at"),
    ] {
        let Outcome::Differs(found) = with_other_row(table, column).await else {
            panic!("the command's own row of {table} was not compared");
        };
        assert!(found.contains(table), "{found}");
    }
    for (field, node) in [
        ("result", json!({ "sequence": 9, "events": [2] })),
        ("error", json!({ "_tag": "X" })),
    ] {
        let mut sequence = named("creates a thread");
        let mut service = Stored::new(&sequence);
        service.reaches = Some((2, BY_A_REACTION));
        ends_with(&mut sequence.operations[1].line, field, node);
        let outcome = replay(&sequence, &service).await;
        assert!(matches!(outcome, Outcome::Differs(_)), "{outcome:?}");
    }
}
