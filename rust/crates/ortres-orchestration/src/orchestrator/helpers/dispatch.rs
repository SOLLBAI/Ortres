//! Reading a command, and the commands and effects it brings with it.

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::values::{spread, text};
use crate::effect_outbox::{OrchestrationEffectRequestV2, PendingOrchestrationEffectV2};
use crate::placeholder_thread_title::is_placeholder_thread_title;

/// `OrchestratorV2DispatchResult`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrchestratorV2DispatchResult {
    pub sequence: i64,
    pub stored_events: Vec<Value>,
    /// The command id was already accepted.
    pub replayed: bool,
}

pub const WORKSPACE_PREPARATION_INPUT: &str = "Preparing workspace";
/// How long automatic settlement waits for a queued turn to start.
pub const QUEUED_TURN_START_GRACE_MS: i64 = 2 * 60 * 1_000;
pub const RUNTIME_REQUEST_DELIVERY_FAILED_MESSAGE: &str = "Ortres could not confirm that your answer reached the agent. If the run stays stuck, stop it and try again.";
pub const FRESH_CONTEXT_DETACH_REASON: &str = "Started a fresh session.";

fn string(command: &Value, key: &str) -> String {
    text(command, key).unwrap_or_default().to_owned()
}

/// `commandThreadId`: the thread whose lock and receipt a command takes. `None` for a type that is
/// not a command.
pub fn command_thread_id(command: &Value) -> Option<&str> {
    let key = match text(command, "type")? {
        "delegated_task.request"
        | "delegated_task.remote.request"
        | "delegated_task.remote.complete"
        | "delegated_task.remote.stop"
        | "delegated_task.wake-policy"
        | "delegated_task.completion-delivery.acknowledge"
        | "delegated_task.completion-delivery.dispose"
        | "thread.created.record" => "parentThreadId",
        "thread.fork" | "thread.merge_back" => "targetThreadId",
        _ => "threadId",
    };
    text(command, key)
}

/// `isMessageQuestionAnswer`: non-blank text, or a list of them that is not empty.
pub fn is_message_question_answer(answer: &Value) -> bool {
    let filled = |value: &Value| value.as_str().is_some_and(|text| !js_trim(text).is_empty());
    match answer {
        Value::Array(answers) => !answers.is_empty() && answers.iter().all(filled),
        answer => filled(answer),
    }
}

fn array_index(key: &str) -> Option<u32> {
    let index = key.parse::<u32>().ok().filter(|index| *index != u32::MAX)?;
    (index.to_string() == key).then_some(index)
}

/// `Object.entries(object)`: JavaScript lists integer-like keys first, in rising order.
pub fn object_entries(object: Option<&Value>) -> Vec<(&String, &Value)> {
    let entries = object.and_then(Value::as_object).into_iter().flatten();
    let mut entries: Vec<_> = entries.collect();
    entries.sort_by_key(|(key, _)| {
        let index = array_index(key);
        (index.is_none(), index)
    });
    entries
}

/// `decodeUserInputAnswers`: validated before the request resolves, as adapters may otherwise
/// coerce unusable answers. `None` when a value is not an answer.
pub fn decode_user_input_answers(answers: &Value) -> Option<Value> {
    let strings = |value: &Value| {
        value
            .as_array()?
            .iter()
            .all(Value::is_string)
            .then(|| value.clone())
    };
    answers.as_object()?;
    let decoded = object_entries(Some(answers))
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                Value::String(_) => Some(value.clone()),
                Value::Array(_) => strings(value),
                Value::Object(object) => object
                    .get("answers")
                    .and_then(strings)
                    .map(|answers| json!({ "answers": answers })),
                _ => None,
            };
            value.map(|value| (key.clone(), value))
        })
        .collect::<Option<Map<_, _>>>()?;
    Some(Value::Object(decoded))
}

fn effect(
    command_id: &str,
    thread_id: &str,
    name: &str,
    request: OrchestrationEffectRequestV2,
) -> PendingOrchestrationEffectV2 {
    PendingOrchestrationEffectV2 {
        id: format!("effect:{command_id}:{name}"),
        command_id: command_id.to_owned(),
        thread_id: thread_id.to_owned(),
        request,
        available_at: None,
    }
}

/// `pendingThreadTitleGenerationEffect`. `kind` is `{ type: "initial", messageId }` or
/// `{ type: "regenerate" }`.
pub fn pending_thread_title_generation_effect(
    command_id: &str,
    thread_id: &str,
    kind: Value,
) -> PendingOrchestrationEffectV2 {
    effect(
        command_id,
        thread_id,
        "thread-title.generate",
        OrchestrationEffectRequestV2::ThreadTitleGenerate { kind },
    )
}

/// `delegatedTasksStopEffect`.
pub fn delegated_tasks_stop_effect(command: &Value) -> PendingOrchestrationEffectV2 {
    effect(
        &string(command, "commandId"),
        &string(command, "threadId"),
        "delegated-tasks.stop",
        OrchestrationEffectRequestV2::DelegatedTasksStop {
            reason: text(command, "reason").map(str::to_owned),
        },
    )
}

/// `hasTitleSetBeforeFirstMessage`: a title a thread without messages was given on purpose. A fork
/// or side chat starts with one its first message replaces, so only a rename keeps it.
pub fn has_title_set_before_first_message(thread: &Value, title_seed: Option<&str>) -> bool {
    if thread["titleRenamed"] == true {
        return true;
    }
    let title = js_trim(text(thread, "title").unwrap_or_default());
    thread["forkedFrom"].is_null()
        && thread["lineage"]["sideChat"] != true
        && !title.is_empty()
        && title != "New thread"
        && !is_placeholder_thread_title(title)
        && Some(title) != title_seed.map(js_trim)
}

/// `metadataUpdateContinuation`: the follow-up a workspace change carries. Queuing it in a later
/// command would let a delegated task report its result before that exists.
pub fn metadata_update_continuation(command: &Value) -> Option<Value> {
    let continuation = command.get("continuation")?;
    Some(json!({
        "type": "message.dispatch",
        "commandId": command["commandId"],
        "threadId": command["threadId"],
        "messageId": continuation["messageId"],
        "text": continuation["text"],
        "attachments": [],
        "dispatchMode": { "type": "queue_after_active" },
        "createdBy": "agent",
        "creationSource": "mcp",
    }))
}

/// `threadCreateInitialMessage`: a later command for the first message would leave the new thread
/// committed with no run.
pub fn thread_create_initial_message(command: &Value) -> Option<Value> {
    let mut message = command.get("initialMessage")?.clone();
    let strategy = message.as_object_mut()?.shift_remove("workspaceStrategy");
    Some(spread(
        &message,
        json!({
            "type": "message.dispatch",
            "commandId": command["commandId"],
            "threadId": command["threadId"],
            "modelSelection": command["modelSelection"],
            "dispatchMode": match strategy {
                None => json!({ "type": "start_immediately" }),
                Some(strategy) => json!({ "type": "defer_start", "workspaceStrategy": strategy }),
            },
            "createdBy": command["createdBy"],
            "creationSource": command["creationSource"],
        }),
    ))
}

/// `mayStartSubagentFollowup`: provider wakes can start follow-up work; monitor updates only
/// report progress.
pub fn may_start_subagent_followup(command: &Value) -> bool {
    if command.get("scheduledTaskId").is_some()
        || command.get("restartContinuationOfRunId").is_some()
        || super::is_compaction_command_message(command)
    {
        return false;
    }
    if let Some(notification) = command.get("notification") {
        return notification["source"]["kind"] != "monitor" || notification["outcome"] != "updated";
    }
    command["createdBy"] == "user"
        || command["creationSource"] == "mcp"
        || command.get("usageLimitContinuationOfRunId").is_some()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_locked_on_the_thread_it_changes() {
        let command = |kind: &str| {
            json!({ "type": kind, "threadId": "own", "parentThreadId": "parent",
                "targetThreadId": "target" })
        };
        for (kind, expected) in [
            ("message.dispatch", "own"),
            ("secret_request.record", "own"),
            ("thread.created.record", "parent"),
            ("delegated_task.remote.stop", "parent"),
            ("thread.fork", "target"),
            ("thread.merge_back", "target"),
        ] {
            assert_eq!(command_thread_id(&command(kind)), Some(expected), "{kind}");
        }
    }

    #[test]
    fn a_new_threads_first_message_takes_the_commands_settings() {
        let command = json!({
            "commandId": "command", "threadId": "thread", "modelSelection": { "model": "m" },
            "createdBy": "user", "creationSource": "web",
            "initialMessage": { "messageId": "message", "text": "hi",
                "workspaceStrategy": { "type": "worktree" } },
        });
        assert_eq!(
            thread_create_initial_message(&command),
            Some(json!({
                "messageId": "message", "text": "hi", "type": "message.dispatch",
                "commandId": "command", "threadId": "thread",
                "modelSelection": { "model": "m" },
                "dispatchMode": { "type": "defer_start",
                    "workspaceStrategy": { "type": "worktree" } },
                "createdBy": "user", "creationSource": "web",
            }))
        );
        assert_eq!(thread_create_initial_message(&json!({})), None);
        assert_eq!(metadata_update_continuation(&json!({})), None);
    }

    #[test]
    fn only_messages_that_start_work_start_a_followup() {
        let user = json!({ "createdBy": "user", "text": "go" });
        assert!(may_start_subagent_followup(&user));
        for stopped in [
            json!({ "createdBy": "user", "text": "go", "scheduledTaskId": "task" }),
            json!({ "createdBy": "user", "text": "/compact" }),
            json!({ "createdBy": "agent", "creationSource": "server", "text": "go" }),
            json!({ "createdBy": "system", "text": "go",
                "notification": { "source": { "kind": "monitor" }, "outcome": "updated" } }),
        ] {
            assert!(!may_start_subagent_followup(&stopped), "{stopped}");
        }
        let finished = json!({ "text": "go",
            "notification": { "source": { "kind": "monitor" }, "outcome": "completed" } });
        assert!(may_start_subagent_followup(&finished));
    }

    #[test]
    fn keeps_only_usable_answers() {
        let answers = json!({ "a": "x", "b": ["y"], "c": { "answers": [], "extra": 1 } });
        assert_eq!(
            decode_user_input_answers(&answers),
            Some(json!({ "a": "x", "b": ["y"], "c": { "answers": [] } }))
        );
        assert_eq!(decode_user_input_answers(&json!({ "a": 1 })), None);
        assert!(is_message_question_answer(&json!(["x"])));
        assert!(!is_message_question_answer(&json!([])));
        assert!(!is_message_question_answer(&json!("  ")));
    }

    #[test]
    fn lists_integer_like_answer_keys_first_in_rising_order() {
        let answers =
            json!({ "b": "1", "10": "2", "01": "3", "2": "4", "4294967295": "5", "0": "6" });
        let keys: Vec<String> = decode_user_input_answers(&answers)
            .and_then(|decoded| Some(decoded.as_object()?.keys().cloned().collect()))
            .unwrap_or_default();
        assert_eq!(keys, ["0", "2", "10", "b", "01", "4294967295"]);
    }

    #[test]
    fn keeps_a_title_chosen_before_the_first_message() {
        let thread = |title: &str| json!({ "title": title, "forkedFrom": null, "lineage": {} });
        assert!(has_title_set_before_first_message(
            &thread("Fix login"),
            Some("hi")
        ));
        assert!(!has_title_set_before_first_message(
            &thread("New thread"),
            None
        ));
        assert!(!has_title_set_before_first_message(
            &thread("hi "),
            Some(" hi")
        ));
        let mut forked = thread("Fix login");
        forked["forkedFrom"] = json!({});
        assert!(!has_title_set_before_first_message(&forked, None));
        forked["titleRenamed"] = json!(true);
        assert!(has_title_set_before_first_message(&forked, None));
    }

    #[test]
    fn names_an_effect_after_its_command() {
        let stop = delegated_tasks_stop_effect(&json!({ "commandId": "c", "threadId": "t" }));
        assert_eq!(stop.id, "effect:c:delegated-tasks.stop");
        assert_eq!(
            stop.request,
            OrchestrationEffectRequestV2::DelegatedTasksStop { reason: None }
        );
    }
}
