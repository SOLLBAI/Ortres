//! What a workflow's code in Node reads and writes of this process's store, key values and engine.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::wire::{
    address_of, address_value, outcome_text, run_filter, signal_options, start_options, text,
    written,
};
use crate::workflows::run_references::ReferenceInput;
use crate::workflows::step_services::EveryoneAt;
use crate::workflows::workflow::ask_kinds::DefinitionServices;
use crate::workflows::workflow::{Cause, text as cause_text};
use crate::workflows::workflow_store::waits::WaitOpened;
use crate::workflows::workflow_store::{MailDeliverOutcome, RunStarted, WaitRow};
use crate::workflows::workflows::WorkflowInputError;

pub fn reference(value: &Value) -> Option<ReferenceInput> {
    Some(ReferenceInput {
        kind: text(value, "kind")?,
        key: text(value, "key")?,
        address: value.get("address")?.clone(),
        title: text(value, "title")?,
        url: text(value, "url"),
        state: text(value, "state"),
    })
}

fn wait_value(wait: WaitRow) -> Value {
    json!({
        "run_id": wait.run_id,
        "name": wait.name,
        "token": wait.token,
        "schema_json": wait.schema_json,
        "request_json": wait.request_json,
        "watch_json": wait.watch_json,
        "deadline": wait.deadline,
        "opened_at": wait.opened_at,
        "woke_json": wait.woke_json,
    })
}

/// A key may be written as a number, which a text column keeps in its own way.
async fn store(
    services: &DefinitionServices,
    method: &str,
    args: &Value,
) -> Option<rusqlite::Result<Value>> {
    let store = &services.store;
    let string = |key: &str| text(args, key);
    let run_id = string("runId").unwrap_or_default();
    let name = || string("name");
    let value = || args.get("value").cloned().unwrap_or(Value::Null);
    let done = |written: rusqlite::Result<()>| Some(written.map(|()| Value::Null));
    match method {
        "runStarted" => {
            let run = RunStarted {
                run_id,
                workflow: string("workflow")?,
                version: args["version"].as_f64()?,
                engine_tag: string("engineTag")?,
                idempotency_key: string("idempotencyKey")?,
                input: args.get("input")?.clone(),
                parent: super::wire::parent_of(args),
            };
            done(store.run_started(&run).await)
        }
        "runStatus" => {
            let detail = string("detail");
            done((store.run_status(&run_id, &string("status")?, detail.as_deref())).await)
        }
        "runResumed" => done(store.run_resumed(&run_id).await),
        "runPaused" => {
            let held = args["held"].as_bool();
            done(store.run_paused(&run_id, &string("detail")?, held).await)
        }
        "runEnded" => {
            let (status, detail) = (string("status")?, string("detail"));
            let ended = store
                .run_ended(&run_id, &status, detail.as_deref(), &value())
                .await;
            Some(ended.map(|ended| json!(ended)))
        }
        "runTitle" => done(store.run_title(&run_id, &string("title")?).await),
        "runTags" => {
            let tags: Vec<String> = serde_json::from_value(args.get("tags")?.clone()).ok()?;
            done(store.run_tags(&run_id, &tags).await)
        }
        "stepStarted" => {
            let started = store
                .step_started(&run_id, &name()?, &string("kind")?)
                .await;
            Some(started.map(|attempts| json!(attempts)))
        }
        "stepEnded" => {
            let (status, detail) = (string("status")?, string("detail"));
            let ended = store
                .step_ended(&run_id, &name()?, &status, detail.as_deref())
                .await;
            done(ended)
        }
        "stepResult" => {
            let said = string("said");
            let kept = store
                .step_result(&run_id, &name()?, &value(), said.as_deref())
                .await;
            done(kept)
        }
        "stepDetail" => done((store.step_detail(&run_id, &name()?, &string("detail")?)).await),
        "stepThread" => {
            let (thread, turn) = (string("threadId")?, string("turnId")?);
            let environment = string("environment");
            let kept = store
                .step_thread(&run_id, &name()?, &thread, environment.as_deref(), &turn)
                .await;
            done(kept)
        }
        "waitOpened" => {
            let wait = WaitOpened {
                run_id,
                name: name()?,
                workflow: string("workflow")?,
                key: args.get("key").and_then(written),
                token: string("token")?,
                schema_json: string("schemaJson")?,
                request_json: string("requestJson"),
                watch_json: string("watchJson"),
                deadline: string("deadline"),
            };
            done(store.wait_opened(&wait).await)
        }
        "waitClosed" => done(store.wait_closed(&run_id, &name()?).await),
        "waitReopened" => done((store.wait_reopened(&run_id, &name()?, &string("token")?)).await),
        "waitAt" => {
            let wait = store.wait_at(&address_of(args.get("address")?)?).await;
            Some(wait.map(|wait| wait.map_or(Value::Null, wait_value)))
        }
        "mark" => Some((store.mark(&run_id, &name()?).await).map(|arrivals| json!(arrivals))),
        "mailNext" => {
            let addresses = args.get("addresses")?.as_array()?;
            let addresses: Option<Vec<_>> = addresses.iter().map(address_of).collect();
            let passed: HashSet<String> = match args.get("passed") {
                Some(passed) => serde_json::from_value(passed.clone()).ok()?,
                None => HashSet::new(),
            };
            let mail = store.mail_next(&addresses?, &passed).await;
            Some(mail.map(|mail| {
                mail.map_or(Value::Null, |mail| {
                    json!({
                        "signalId": mail.signal_id,
                        "valueJson": mail.value_json,
                        "address": address_value(&mail.address),
                    })
                })
            }))
        }
        "mailDelete" => done(store.mail_delete(&string("signalId")?).await),
        "mailDeliver" => {
            let woke = args.get("woke")?;
            let delivered = store
                .mail_deliver(&string("signalId")?, &run_id, &name()?, woke)
                .await;
            Some(delivered.map(|outcome| {
                json!(match outcome {
                    MailDeliverOutcome::Delivered => "delivered",
                    MailDeliverOutcome::Gone => "gone",
                    MailDeliverOutcome::Claimed => "claimed",
                })
            }))
        }
        "referenceNoted" => {
            let step = string("step");
            let reference = reference(args.get("reference")?)?;
            done((store.reference_noted(&run_id, step.as_deref(), &reference)).await)
        }
        "keyGet" => Some((services.key_values.get(&string("key")?).await).map(|kept| json!(kept))),
        "keyList" => {
            let listed = services.key_values.list(&string("prefix")?).await;
            Some(listed.map(|entries| {
                (entries.into_iter())
                    .map(|(key, value)| json!({ "key": key, "valueJson": value }))
                    .collect()
            }))
        }
        "keyCommit" => Some(commit(services, args).await),
        _ => None,
    }
}

/// Writes, unless a value that the change was worked out from is no longer the one there.
async fn commit(services: &DefinitionServices, args: &Value) -> rusqlite::Result<Value> {
    let key_values = &services.key_values;
    let pairs = |key: &str| -> Vec<(String, Option<String>)> {
        let pairs = args[key].as_array().into_iter().flatten();
        pairs
            .filter_map(|pair| Some((text(pair, "key")?, text(pair, "valueJson"))))
            .collect()
    };
    let (reads, writes) = (pairs("reads"), pairs("writes"));
    let committed: rusqlite::Result<bool> = key_values
        .transaction(async {
            for (key, seen) in &reads {
                if key_values.get(key).await? != *seen {
                    return Ok(false);
                }
            }
            for (key, value) in &writes {
                match value {
                    Some(value) => key_values.set(key, value).await?,
                    None => key_values.delete(key).await?,
                }
            }
            Ok(true)
        })
        .await;
    committed.map(|committed| json!(committed))
}

async fn link(
    services: &DefinitionServices,
    method: &str,
    args: &Value,
) -> Option<Result<Value, Cause>> {
    let Some(engine) = services.link.current() else {
        return Some(Err(Cause::die("The workflow engine is not up.")));
    };
    let string = |key: &str| text(args, key);
    let value = || args.get("value").cloned().unwrap_or(Value::Null);
    Some(match method {
        "signal" => {
            let address = address_of(args.get("address")?)?;
            let options = signal_options(args.get("options")?)?;
            let sent = (engine.signal)(address, value(), options).await;
            sent.map(|outcome| json!(outcome_text(outcome)))
        }
        "signalAll" => {
            let address = args.get("address")?;
            let everyone = EveryoneAt {
                channel: written(address.get("channel")?)?,
                workflow: text(address, "workflow"),
            };
            let sent = (engine.signal_all)(everyone, value()).await;
            sent.map(|count| json!(count))
        }
        "start" => {
            let input = match string("refused") {
                Some(problem) => Err(WorkflowInputError { problem }),
                None => Ok(args.get("input").cloned().unwrap_or(Value::Null)),
            };
            let options = start_options(args.get("options")?)?;
            let started = (engine.start)(string("workflow")?, input, options).await;
            started.map(|started| json!({ "runId": started.run_id }))
        }
        "cancel" => {
            let cancelled = (engine.cancel)(string("runId")?, string("reason")?).await;
            cancelled.map(|()| Value::Null)
        }
        "list" => {
            let runs = (engine.list)(run_filter(args)).await;
            runs.map(|runs| json!(runs))
        }
        "ended" => (engine.ended)(string("runId")?).await.map(|()| Value::Null),
        "watchTurn" => {
            let watched = (engine.watch_turn)(string("runId")?, string("wait")?).await;
            watched.map(|()| Value::Null)
        }
        _ => return None,
    })
}

/// `{value}` or `{error}`: the error of a link call as its own fields where it has them.
pub async fn serve(services: &DefinitionServices, method: &str, args: &Value) -> Option<Value> {
    if let Some(method) = method.strip_prefix("link.") {
        return Some(match link(services, method, args).await? {
            Ok(value) => json!({ "value": value }),
            Err(Cause::Fail(error)) => json!({ "error": error }),
            Err(cause) => json!({ "defect": cause_text(&cause) }),
        });
    }
    Some(match store(services, method, args).await? {
        Ok(value) => json!({ "value": value }),
        Err(error) => json!({ "defect": error.to_string() }),
    })
}
