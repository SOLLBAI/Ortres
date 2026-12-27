//! The `scheduledTasks.*` changes and list of `apps/server/src/ws.ts`, over
//! `ScheduledTaskService`. A task's `webhook` holds its URL token: never log an answer. They
//! write these tables, so they can be answered here only once Node stops writing them.

use futures::future;
use futures::stream::{BoxStream, StreamExt};
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Value, json};

use super::{ScheduledTaskError, ScheduledTaskService, ScheduledTaskUpsertInput};

fn id_of(payload: &Value) -> Option<String> {
    let id = js_trim(payload.get("id")?.as_str()?);
    (!id.is_empty()).then(|| id.to_owned())
}

/// `ScheduledTaskDeleteInput`, `ScheduledTaskRunNowInput` and
/// `ScheduledTaskRotateWebhookTokenInput`, as their `id`. `None` is a payload Node refuses.
pub fn read_id(payload: &Value) -> Option<String> {
    id_of(payload)
}

/// `ScheduledTaskSetEnabledInput`, as `(id, enabled)`.
pub fn read_set_enabled(payload: &Value) -> Option<(String, bool)> {
    Some((id_of(payload)?, payload.get("enabled")?.as_bool()?))
}

/// `ScheduledTaskUpsertInput`.
pub fn read_upsert(payload: &Value) -> Option<ScheduledTaskUpsertInput> {
    ScheduledTaskUpsertInput::from_value(payload)
}

fn failure(error: &ScheduledTaskError) -> Failure {
    let mut encoded = json!({"_tag": "ScheduledTaskError", "message": error.message});
    if let Some(task_id) = &error.task_id {
        encoded["taskId"] = json!(task_id);
    }
    if let Some(cause) = &error.cause {
        encoded["cause"] = crate::nested_defect::defect(&json!(cause));
    }
    Failure::Fail(encoded)
}

fn encode(value: &impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value)
        .map_err(|error| Failure::Die(crate::nested_defect::defect(&json!(error.to_string()))))
}

/// `ScheduledTaskMutationResult` and `ScheduledTaskRunNowResult`.
fn task_result<T: Serialize>(result: Result<T, ScheduledTaskError>) -> Result<Value, Failure> {
    match result {
        Ok(task) => Ok(json!({"task": encode(&task)?})),
        Err(error) => Err(failure(&error)),
    }
}

/// `scheduledTasks.delete`.
pub async fn delete(service: &ScheduledTaskService, id: String) -> Result<Value, Failure> {
    match service.delete(&id).await {
        Ok(()) => Ok(json!({"id": id})),
        Err(error) => Err(failure(&error)),
    }
}

/// `scheduledTasks.rotateWebhookToken`.
pub async fn rotate_webhook_token(
    service: &ScheduledTaskService,
    id: String,
) -> Result<Value, Failure> {
    task_result(service.rotate_webhook_token(&id).await)
}

/// `scheduledTasks.runNow`.
pub async fn run_now(service: &ScheduledTaskService, id: String) -> Result<Value, Failure> {
    task_result(service.run_now(&id).await.map(|result| result.task))
}

/// `scheduledTasks.setEnabled`.
pub async fn set_enabled(
    service: &ScheduledTaskService,
    id: String,
    enabled: bool,
) -> Result<Value, Failure> {
    task_result(service.set_enabled(&id, enabled).await)
}

/// `scheduledTasks.upsert`.
pub async fn upsert(
    service: &ScheduledTaskService,
    input: ScheduledTaskUpsertInput,
) -> Result<Value, Failure> {
    task_result(service.upsert(input).await)
}

/// `scheduledTasks.subscribe`. Webhook URLs start agents, so only a session that may operate
/// sees them.
pub fn subscribe(
    service: &ScheduledTaskService,
    can_operate: bool,
) -> BoxStream<'static, Result<Value, Failure>> {
    service
        .subscribe_list()
        .map(move |list| {
            let mut list = encode(&list.map_err(|error| failure(&error))?)?;
            if !can_operate && let Some(tasks) = list["tasks"].as_array_mut() {
                for task in tasks.iter_mut().filter_map(Value::as_object_mut) {
                    task.shift_remove("webhook");
                }
            }
            Ok(list)
        })
        // A failed read ends the stream, as it does in TypeScript.
        .scan(false, |failed, item| {
            let next = (!*failed).then_some(item);
            *failed = matches!(next, None | Some(Err(_)));
            future::ready(next)
        })
        .boxed()
}
