//! The `Orchestrator.dispatchThreadCreate` decision. The event sink owns the transaction.

use ortres_provider::provider_failure::encode_uri_component;
use serde_json::{Value, json};

use crate::command_receipt_store::CommandReceiptV2Status;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{CommitCommandInput, CommitCommandResult, WriteCause};

/// Commits a validated creation command with no initial message through the owner's event sink.
pub async fn dispatch(
    sink: &SqlEventSink,
    command: &Value,
    now: &str,
    event_id: impl FnMut() -> Result<String, WriteCause>,
) -> Result<CommitCommandResult, WriteCause> {
    if command.get("initialMessage").is_some() {
        return Err("thread.create with an initial message needs a message dispatch plan.".into());
    }
    let thread_id = required_text(command, "threadId")?;
    let result = sink
        .writes
        .commit_command_effect(plan(command, now, event_id)?)
        .await?;
    let receipt = &result.receipt;
    if receipt.status == CommandReceiptV2Status::Rejected {
        return Err(receipt
            .error
            .as_deref()
            .unwrap_or("Previously rejected.")
            .into());
    }
    if receipt.thread_id != thread_id {
        return Err(format!(
            "Command {} was already handled for thread {} and cannot be replayed for {thread_id}.",
            receipt.command_id, receipt.thread_id
        )
        .into());
    }
    Ok(result)
}

/// The fields of a `thread.create` command.
const FIELDS: [&str; 19] = [
    "type",
    "createdBy",
    "creationSource",
    "commandId",
    "threadId",
    "projectId",
    "title",
    "titleRenamed",
    "modelSelection",
    "runtimeMode",
    "interactionMode",
    "branch",
    "worktreePath",
    "linkOrigin",
    "delegatedFrom",
    "workflowRun",
    "agentProfileId",
    "importedNativeThread",
    "initialMessage",
];

/// Plans the creation events. The caller prepends these to the initial-message plan, if any,
/// and commits both plans with the same receipt.
pub fn plan(
    command: &Value,
    now: &str,
    mut event_id: impl FnMut() -> Result<String, WriteCause>,
) -> Result<CommitCommandInput, WriteCause> {
    if command["type"] != "thread.create" {
        return Err("Expected a thread.create command.".into());
    }
    // A field added to the command in TypeScript must reach the event, so Node plans that one.
    if let Some(unknown) = command.as_object().and_then(|fields| {
        fields
            .keys()
            .find(|field| !FIELDS.contains(&field.as_str()))
    }) {
        return Err(format!("Unknown {unknown} in thread.create.").into());
    }
    let thread_id = required_text(command, "threadId")?;
    let command_id = required_text(command, "commandId")?;
    let instance = required_text(&command["modelSelection"], "instanceId")?;
    required_text(&command["modelSelection"], "model")?;
    let mut thread = json!({
        "createdBy": required_text(command, "createdBy")?,
        "creationSource": required_text(command, "creationSource")?,
        "id": thread_id,
        "projectId": required_text(command, "projectId")?,
        "title": required_text(command, "title")?,
        "providerInstanceId": instance,
        "modelSelection": command["modelSelection"],
        "runtimeMode": required_text(command, "runtimeMode")?,
        "interactionMode": required_text(command, "interactionMode")?,
        "branch": command["branch"],
        "worktreePath": command["worktreePath"],
        "activeProviderThreadId": null,
        "pullRequests": [],
        "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": thread_id},
        "forkedFrom": null,
        "createdAt": now,
        "updatedAt": now,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "snoozedUntil": null,
        "snoozedAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    });
    if command["titleRenamed"] == true {
        thread["titleRenamed"] = Value::Bool(true);
    }
    for field in ["linkOrigin", "workflowRun", "agentProfileId"] {
        if let Some(value) = command.get(field) {
            thread[field] = value.clone();
        }
    }
    if let (Some(_), Some(parent)) = (command.get("linkOrigin"), command.get("delegatedFrom")) {
        thread["delegatedFrom"] = parent.clone();
    }
    if command.get("workflowRun").is_some() {
        thread["lineage"]["workflowStep"] = Value::Bool(true);
    }

    let mut events = vec![json!({
        "type": "thread.created", "id": event_id()?, "threadId": thread_id,
        "providerInstanceId": instance, "occurredAt": now, "payload": thread,
    })];
    if let Some(imported) = command.get("importedNativeThread") {
        let driver = required_text(&imported["ref"], "driver")?;
        let native_id = required_text(&imported["ref"], "nativeId")?;
        let provider_thread_id = format!(
            "provider-thread:provider:{}:provider-instance:{}:native-thread:{}",
            encode_uri_component(driver),
            encode_uri_component(instance),
            encode_uri_component(native_id),
        );
        events.push(json!({
            "type": "provider-thread.updated", "id": event_id()?, "threadId": thread_id,
            "driver": driver, "providerInstanceId": instance, "occurredAt": now,
            "payload": {
                "id": provider_thread_id,
                "driver": driver,
                "providerInstanceId": instance,
                "providerSessionId": null,
                "appThreadId": thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": imported["ref"],
                "nativeConversationHeadRef": null,
                "status": "not_loaded",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "contextUsage": null,
                "nativeMetadata": imported["metadata"],
                "createdAt": now,
                "updatedAt": now,
            },
        }));
    }
    Ok(CommitCommandInput {
        command_id: command_id.to_owned(),
        thread_id: thread_id.to_owned(),
        command_type: "thread.create".to_owned(),
        accepted_at: now.to_owned(),
        events,
        ..CommitCommandInput::default()
    })
}

fn required_text<'a>(value: &'a Value, field: &str) -> Result<&'a str, WriteCause> {
    value[field]
        .as_str()
        .ok_or_else(|| format!("Missing or invalid {field} in thread.create.").into())
}
