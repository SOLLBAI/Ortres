//! One recorded sequence against one service.

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::fixture::{Operation, Recording, Sequence, read};
use super::tables::{self, Tables, difference, first_difference};
use crate::effect_outbox::{EffectOutboxError, EffectOutboxV2Shape};
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{CommitProjectCommandInput, WriteWithEffectsInput};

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
    /// Resolves once every reaction to what is stored has run.
    fn settled(&self) -> BoxFuture<'_, ()>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every operation did what Node did.
    Same,
    /// The same up to a command that is not ported: its number and type.
    Waits(usize, String),
    /// The operation's number, what it was, and the first difference.
    Differs(String),
}

pub fn sequences() -> Recording {
    read(include_str!(
        "../../../../../fixtures/golden/orchestrator/sequences.jsonl"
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
        operation => operation.to_owned(),
    }
}

/// Replays `sequence` on `service`, whose database is new.
pub async fn replay(sequence: &Sequence, service: &dyn Service) -> Outcome {
    let mut node = dump(service);
    for (index, operation) in sequence.operations.iter().enumerate() {
        let line = &operation.line;
        let number = index + 1;
        if line["op"] == "session" {
            service.set_session(line["providerSessionId"].as_str().unwrap(), &line["state"]);
            continue;
        }
        service.set_now(START + line["at"].as_i64().unwrap());
        let outcome = perform(service, operation).await;
        service.settled().await;
        if is_unsupported(&outcome) {
            return Outcome::Waits(number, describe(operation));
        }
        tables::apply(&mut node, &operation.changes);
        let (result, error) = match &outcome {
            Ok(result) => (Some(result), None),
            Err(error) => (None, Some(error)),
        };
        let continuations = json!(service.take_continuations());
        let offered = line.get("continuations").cloned();
        let found = difference("error", line.get("error"), error)
            .or_else(|| difference("result", line.get("result"), result))
            .or_else(|| first_difference(&node, &dump(service)))
            .or_else(|| {
                let offered = offered.unwrap_or_else(|| json!([]));
                difference("continuations", Some(&offered), Some(&continuations))
            });
        if let Some(found) = found {
            let name = &sequence.name;
            let what = describe(operation);
            return Outcome::Differs(format!("{name}: operation {number} ({what})\n  {found}"));
        }
    }
    Outcome::Same
}
