//! Commands, as `rust/fixtures/golden/orchestrator/sequences/helpers.mts` writes them. `fields` is
//! an object whose fields replace the defaults.

use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;

/// The project that [`create`] puts threads in.
pub const PROJECT: &str = "p";

pub fn codex() -> Value {
    json!({"instanceId": "codex", "model": "gpt-5.4"})
}

pub fn claude() -> Value {
    json!({"instanceId": "claude", "model": "claude-sonnet-5"})
}

/// `create:<thread>`.
pub fn create(thread_id: &str, fields: Value) -> Value {
    let command = json!({
        "type": "thread.create",
        "createdBy": "user",
        "creationSource": "web",
        "commandId": format!("create:{thread_id}"),
        "threadId": thread_id,
        "projectId": PROJECT,
        "title": format!("Thread {thread_id}"),
        "modelSelection": codex(),
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
    });
    spread(&command, fields)
}

/// `send:<id>`: a user's message `message:<id>` that starts a run.
pub fn message(thread_id: &str, id: &str, fields: Value) -> Value {
    let command = json!({
        "type": "message.dispatch",
        "createdBy": "user",
        "creationSource": "web",
        "commandId": format!("send:{id}"),
        "threadId": thread_id,
        "messageId": format!("message:{id}"),
        "text": format!("Text of {id}"),
        "attachments": [],
        "dispatchMode": {"type": "start_immediately"},
    });
    spread(&command, fields)
}

/// [`message`] behind the active run.
pub fn queue(thread_id: &str, id: &str, fields: Value) -> Value {
    let command = message(
        thread_id,
        id,
        json!({"dispatchMode": {"type": "queue_after_active"}}),
    );
    spread(&command, fields)
}

/// Any other command of a thread, `<type>:<thread>`.
pub fn on(thread_id: &str, command_type: &str, fields: Value) -> Value {
    let command = json!({
        "type": command_type,
        "commandId": format!("{command_type}:{thread_id}"),
        "threadId": thread_id,
    });
    spread(&command, fields)
}
