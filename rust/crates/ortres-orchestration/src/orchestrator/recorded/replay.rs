//! One recorded sequence against one service.

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::fixture::{Operation, Recording, Sequence, read};
use super::tables::{self, Tables, difference, first_difference, own_rows_difference};
use crate::effect_outbox::{EffectOutboxError, EffectOutboxV2Shape};
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{CommitProjectCommandInput, WriteWithEffectsInput};
use crate::orchestrator::closure::Reached;

/// `START` of `world.mts`.
pub const START: i64 = 1_777_593_600_000;

/// An orchestrator on a new database, with what a sequence sets around it. Results and errors are
/// the JSON that `recording.mts` describes: a tagged error as `{_tag, message, …fields, cause?}`,
/// and a cause from another service as text.
pub trait Service: Sync {
    /// The sink the orchestrator commits through.
    fn sink(&self) -> &SqlEventSink;
    /// Stops the clock of the orchestrator and its stores at this time.
    fn set_now(&self, millis: i64);
    /// What the live sessions answer for `provider_session_id` from here on, null when not alive.
    fn set_session(&self, provider_session_id: &str, state: &Value);
    /// The requests offered to `ProviderContinuationRequests` since the last call.
    fn take_continuations(&self) -> Vec<Value>;
    /// `{sequence, events, replayed?}`, where `events` are the sequences of the stored events.
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
        limit: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<Value, Value>>;
    /// Another method of the service.
    fn call<'a>(
        &'a self,
        method: &'a str,
        args: &'a [Value],
    ) -> BoxFuture<'a, Result<Value, Value>>;
    /// `step` of the recovery: `prepare`, `shutdown` or `startup`.
    fn recover<'a>(&'a self, step: &'a str) -> BoxFuture<'a, Result<Value, Value>> {
        panic!("this service has no recovery for {step}")
    }
    /// Resolves once every reaction to what is stored has run.
    fn settled(&self) -> BoxFuture<'_, ()>;
    /// The functions without a port that were reached since the last call.
    fn take_reached(&self) -> Option<Reached>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every operation did what Node did.
    Same,
    /// The same up to an operation that reached a function without a port.
    Waits(Waits),
    /// The operation's number, what it was, and the first difference.
    Differs(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Waits {
    /// How many operations did all that Node did.
    pub compared: usize,
    /// The operation after them.
    pub operation: String,
    /// The first function without a port that it reached.
    pub function: &'static str,
}

pub fn sequences() -> Recording {
    read(include_str!(
        "../../../../../fixtures/golden/orchestrator/sequences.jsonl"
    ))
}

/// What Node's recovery did with the threads of a server that ended.
pub fn recoveries() -> Recording {
    read(include_str!(
        "../../../../../fixtures/golden/crash_recovery/sequences.jsonl"
    ))
}

fn dump(service: &dyn Service) -> Tables {
    let connection = &service.sink().writes.connection;
    tables::read(&connection.lock().unwrap())
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

async fn perform(service: &dyn Service, operation: &Operation) -> Result<Value, Value> {
    let line = &operation.line;
    let sink = service.sink();
    let outbox = &sink.effect_outbox;
    let (effect_id, worker_id) = (|| text(&line["effectId"]), || text(&line["workerId"]));
    let failed = |error: EffectOutboxError| json!(error.to_string());
    match line["op"].as_str().unwrap() {
        "dispatch" => {
            let limit = Some(&line["limit"]).filter(|limit| !limit.is_null());
            service.dispatch(&line["command"], limit).await
        }
        "call" => {
            let args = line["args"].as_array().unwrap();
            service.call(&text(&line["method"]), args).await
        }
        "recover" => service.recover(line["step"].as_str().unwrap()).await,
        "write" => {
            let input = WriteWithEffectsInput {
                command_id: line["commandId"].as_str().map(str::to_owned),
                events: operation.written(),
                ..Default::default()
            };
            let stored = sink.writes.write_effect(input).await;
            stored
                .map(|stored| {
                    stored
                        .iter()
                        .map(|event| event["sequence"].clone())
                        .collect()
                })
                .map_err(|error| json!(error.to_string()))
        }
        "project" => {
            let input = CommitProjectCommandInput {
                command_id: text(&line["commandId"]),
                project_id: text(&line["projectId"]),
                command_type: text(&line["commandType"]),
                accepted_at: text(&line["event"]["occurredAt"]),
                event: line["event"].clone(),
            };
            let result = sink.writes.commit_project_command_effect(input).await;
            result
                .map(|result| json!(result.committed))
                .map_err(|error| json!(error.to_string()))
        }
        "claim" => {
            let claimed = outbox.claim_next(worker_id(), None, None).await;
            claimed
                .map(|effect| json!(effect.map(|effect| effect.id)))
                .map_err(failed)
        }
        "succeed" => {
            let settled = outbox.succeed(effect_id(), worker_id()).await;
            settled.map(Value::from).map_err(failed)
        }
        "fail" => {
            let error = text(&line["error"]);
            let settled = outbox.fail(effect_id(), worker_id(), error).await;
            settled.map(Value::from).map_err(failed)
        }
        "retry" => {
            let (error, delay) = (text(&line["error"]), line["delayMs"].as_i64().unwrap());
            let settled = outbox.retry(effect_id(), worker_id(), error, delay).await;
            settled.map(Value::from).map_err(failed)
        }
        operation => panic!("unknown operation {operation}"),
    }
}

/// `dispatchUnsupported`: Node ends no command it knows with a dispatch error without a cause.
fn is_unsupported(outcome: &Result<Value, Value>) -> bool {
    let Err(error) = outcome else {
        return false;
    };
    error["_tag"] == "OrchestratorDispatchError" && error.get("cause").is_none()
}

/// What the operation was, for a reader who looks it up in the recording.
fn describe(operation: &Operation) -> String {
    let line = &operation.line;
    match line["op"].as_str().unwrap() {
        "dispatch" => format!(
            "{} {}",
            text(&line["command"]["type"]),
            text(&line["command"]["commandId"])
        ),
        "call" => text(&line["method"]),
        "recover" => format!("recover {}", text(&line["step"])),
        operation => operation.to_owned(),
    }
}

/// The id of the command that the operation sends, also through another method of the service.
fn sent_command_id(line: &Value) -> Option<&str> {
    let argument = &line["args"][0];
    [&line["command"], line, &argument["command"], argument]
        .into_iter()
        .find_map(|command| command["commandId"].as_str())
}

/// The first difference in what the operation itself answered and stored, whatever the reactions to
/// it did.
fn own_difference(
    operation: &Operation,
    outcome: &Result<Value, Value>,
    node: &Tables,
    rust: &Tables,
) -> Option<String> {
    let line = &operation.line;
    let own = line["result"].get("events").unwrap_or(&line["result"]);
    let events = own.as_array().map_or(&[][..], Vec::as_slice);
    // Beside a result, `error` is what the operation was given and not what it ended with.
    let error = line.get("error").filter(|_| line.get("result").is_none());
    difference("error", error, outcome.as_ref().err())
        .or_else(|| difference("result", line.get("result"), outcome.as_ref().ok()))
        .or_else(|| own_rows_difference(node, rust, events, sent_command_id(line)))
}

/// Replays `sequence` on `service`, whose database is new. The first operation that reaches a
/// function without a port is the last one: what it did itself still counts, unless it reached the
/// function itself, and what the reactions left behind does not.
///
/// In the lot `several` a pass over several threads is compared without the order of its events:
/// Rust stops the sessions after all threads, and Node after each.
pub async fn replay(sequence: &Sequence, service: &dyn Service) -> Outcome {
    let mut node = dump(service);
    let mut compared = 0;
    for (index, operation) in sequence.operations.iter().enumerate() {
        let line = &operation.line;
        if line["op"] == "session" {
            service.set_session(line["providerSessionId"].as_str().unwrap(), &line["state"]);
            continue;
        }
        service.set_now(START + line["at"].as_i64().unwrap());
        service.take_reached();
        let outcome = perform(service, operation).await;
        service.settled().await;
        let reached = service.take_reached();
        tables::apply(&mut node, &operation.changes);
        let mut rust = dump(service);
        let mut expected = node.clone();
        if sequence.lot == "several" && line["op"] == "recover" {
            tables::forget_order(&mut expected);
            tables::forget_order(&mut rust);
        }
        let continuations = json!(service.take_continuations());
        let found = match reached {
            // A dispatch that answers committed its plan, and only what it starts then is missing.
            Some(reached)
                if is_unsupported(&outcome) || (reached.by_call && line["op"] == "call") =>
            {
                None
            }
            Some(_) => own_difference(operation, &outcome, &expected, &rust),
            None => own_difference(operation, &outcome, &expected, &rust)
                .or_else(|| first_difference(&expected, &rust))
                .or_else(|| {
                    let offered = line.get("continuations").cloned();
                    let offered = offered.unwrap_or_else(|| json!([]));
                    difference("continuations", Some(&offered), Some(&continuations))
                }),
        };
        if let Some(found) = found {
            let (name, number) = (&sequence.name, index + 1);
            let what = describe(operation);
            return Outcome::Differs(format!("{name}: operation {number} ({what})\n  {found}"));
        }
        if let Some(reached) = reached {
            return Outcome::Waits(Waits {
                compared,
                operation: describe(operation),
                function: reached.function,
            });
        }
        compared += 1;
    }
    Outcome::Same
}
