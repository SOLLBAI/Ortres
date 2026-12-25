#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/legacy/LegacyV1ThreadImporter.ts`: the V1 rows and
//! the V2 thread and events made from them. The importer itself is in [`chunks`].

pub mod chunks;
#[cfg(test)]
mod importer_tests;

use ortres_shared::js_json;
use ortres_shared::server_settings::DEFAULT_MODEL;
use ortres_store::legacy_message_payload::{decode_attachments, decode_message_context};
use ortres_store::model_selection::normalize_model_selection;
use ortres_store::payload_scalars::{format_iso_millis, iso_millis, js_trim};
use ortres_store::pull_request_links::{
    normalize_linked_pull_request, normalize_pull_request_link,
};
use ortres_store::thread_pull_requests::{
    ChangeRequestHosts, thread_pull_request_keys_equal, thread_pull_requests_of,
};
use rusqlite::Row;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const IMPORT_EVENT_PREFIX: &str = "migration:v1";
const TRANSCRIPT_EVENT_BATCH_SIZE: usize = 100;

#[derive(Debug, Clone, Default)]
struct LegacyThreadRow {
    thread_id: String,
    project_id: String,
    title: String,
    model_selection_json: Option<String>,
    runtime_mode: String,
    interaction_mode: String,
    branch: Option<String>,
    worktree_path: Option<String>,
    created_at: String,
    updated_at: String,
    archived_at: Option<String>,
    settled_override: Option<String>,
    settled_at: Option<String>,
    unsettled_at: Option<String>,
    snoozed_until: Option<String>,
    snoozed_at: Option<String>,
    pinned_at: Option<String>,
    auto_settle_disabled_at: Option<String>,
    pin_order_key: Option<String>,
    pull_requests_json: String,
    linked_pull_request_json: Option<String>,
    branch_pull_request_json: Option<String>,
    active_order_key: Option<String>,
    deleted_at: Option<String>,
}

impl LegacyThreadRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            thread_id: row.get("thread_id")?,
            project_id: row.get("project_id")?,
            title: row.get("title")?,
            model_selection_json: row.get("model_selection_json")?,
            runtime_mode: row.get("runtime_mode")?,
            interaction_mode: row.get("interaction_mode")?,
            branch: row.get("branch")?,
            worktree_path: row.get("worktree_path")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            archived_at: row.get("archived_at")?,
            settled_override: row.get("settled_override")?,
            settled_at: row.get("settled_at")?,
            unsettled_at: row.get("unsettled_at")?,
            snoozed_until: row.get("snoozed_until")?,
            snoozed_at: row.get("snoozed_at")?,
            pinned_at: row.get("pinned_at")?,
            auto_settle_disabled_at: row.get("auto_settle_disabled_at")?,
            pin_order_key: row.get("pin_order_key")?,
            pull_requests_json: row.get("pull_requests_json")?,
            linked_pull_request_json: row.get("linked_pull_request_json")?,
            branch_pull_request_json: row.get("branch_pull_request_json")?,
            active_order_key: row.get("active_order_key")?,
            deleted_at: row.get("deleted_at")?,
        })
    }
}

#[derive(Debug, Clone)]
struct LegacyRepairRow {
    thread: LegacyThreadRow,
    payload_json: String,
}

impl LegacyRepairRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            thread: LegacyThreadRow::from_row(row)?,
            payload_json: row.get("payload_json")?,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct LegacyMessageRow {
    message_id: String,
    thread_id: String,
    role: String,
    text: String,
    attachments_json: Option<String>,
    context_json: Option<String>,
    is_streaming: i64,
    created_at: String,
    updated_at: String,
    ordinal: i64,
}

impl LegacyMessageRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            message_id: row.get("message_id")?,
            thread_id: row.get("thread_id")?,
            role: row.get("role")?,
            text: row.get("text")?,
            attachments_json: row.get("attachments_json")?,
            context_json: row.get("context_json")?,
            is_streaming: row.get("is_streaming")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            ordinal: row.get("ordinal")?,
        })
    }
}

#[derive(Debug, Clone)]
struct LegacyImportRow {
    thread_id: String,
    transcript_imported_at: Option<String>,
}

impl LegacyImportRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            thread_id: row.get("thread_id")?,
            transcript_imported_at: row.get("transcript_imported_at")?,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyV1ImportSummary {
    pub imported_thread_count: usize,
    pub imported_message_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyV1ThreadImportError {
    pub operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl LegacyV1ThreadImportError {
    pub fn message(&self) -> String {
        match &self.thread_id {
            None => format!("Failed to {} legacy v1 threads.", self.operation),
            Some(thread_id) => {
                format!("Failed to {} legacy v1 thread {thread_id}.", self.operation)
            }
        }
    }
}

impl std::fmt::Display for LegacyV1ThreadImportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for LegacyV1ThreadImportError {}

fn parse_json(json: &str) -> Option<Value> {
    js_json::parse(json)
}

fn model_selection_for(row: &LegacyThreadRow) -> Value {
    row.model_selection_json
        .as_deref()
        .and_then(parse_json)
        .and_then(|selection| normalize_model_selection(&selection))
        .unwrap_or_else(|| json!({ "instanceId": "codex", "model": DEFAULT_MODEL }))
}

fn attachments_for(row: &LegacyMessageRow) -> Vec<Value> {
    row.attachments_json
        .as_deref()
        .and_then(parse_json)
        .and_then(|attachments| decode_attachments(&attachments))
        .unwrap_or_default()
}

fn context_for(row: &LegacyMessageRow) -> Option<Value> {
    decode_message_context(&parse_json(row.context_json.as_deref()?)?)
}

fn linked_pull_request_from(json: Option<&str>) -> Value {
    json.and_then(parse_json)
        .and_then(|linked| normalize_linked_pull_request(&linked))
        .unwrap_or(Value::Null)
}

fn linked_pull_request_for(row: &LegacyThreadRow) -> Value {
    linked_pull_request_from(row.linked_pull_request_json.as_deref())
}

fn branch_pull_request_for(row: &LegacyThreadRow) -> Value {
    linked_pull_request_from(row.branch_pull_request_json.as_deref())
}

/// `decodePullRequests`: one link that does not decode rejects the list.
fn decode_pull_requests(value: &Value) -> Option<Vec<Value>> {
    let links = value.as_array()?;
    links.iter().map(normalize_pull_request_link).collect()
}

fn runtime_mode_for(value: &str) -> &str {
    match value {
        "approval-required" | "auto-accept-edits" | "auto" | "full-access" => value,
        _ => "full-access",
    }
}

fn interaction_mode_for(value: &str) -> &'static str {
    if value == "plan" { "plan" } else { "default" }
}

fn settled_override_for(value: Option<&str>) -> Option<&str> {
    value.filter(|value| matches!(*value, "settled" | "active"))
}

/// V1 rows can hold unparseable timestamps; fall back to another time rather than fail the import.
fn date_time_or(value: Option<&str>, fallback: i64) -> i64 {
    value
        // `iso_millis` slices by byte, so it must not see other text.
        .filter(|value| value.is_ascii())
        .and_then(iso_millis)
        .unwrap_or(fallback)
}

/// A malformed marker stays set so archived or deleted threads keep that state.
fn nullable_date_time(value: Option<&str>, fallback: i64) -> Option<String> {
    value.map(|value| format_iso_millis(date_time_or(Some(value), fallback)))
}

/// `value?.trim() || null`.
fn trimmed_or_null(value: Option<&str>) -> Option<&str> {
    value.map(js_trim).filter(|value| !value.is_empty())
}

fn imported_thread(
    row: &LegacyThreadRow,
    imported_at: i64,
    hosts: &dyn ChangeRequestHosts,
) -> Value {
    let created_at = date_time_or(
        Some(&row.created_at),
        date_time_or(Some(&row.updated_at), imported_at),
    );
    let updated_at = date_time_or(Some(&row.updated_at), created_at);
    let model_selection = model_selection_for(row);
    let mut pull_requests = parse_json(&row.pull_requests_json)
        .and_then(|links| decode_pull_requests(&links))
        .unwrap_or_default();
    let linked_pull_request = linked_pull_request_for(row);
    let legacy_link =
        thread_pull_requests_of(hosts, &json!({ "linkedPullRequest": linked_pull_request }))
            .into_iter()
            .next();
    if let Some(legacy_link) = legacy_link
        && !pull_requests
            .iter()
            .any(|link| thread_pull_request_keys_equal(hosts, link, &legacy_link))
    {
        pull_requests.push(legacy_link);
    }
    let marker = |value: &Option<String>| nullable_date_time(value.as_deref(), updated_at);
    json!({
        "createdBy": "system",
        "creationSource": "server",
        "id": row.thread_id,
        "projectId": row.project_id,
        "title": if js_trim(&row.title).is_empty() { "Untitled thread" } else { &row.title },
        "providerInstanceId": model_selection["instanceId"],
        "modelSelection": model_selection,
        "runtimeMode": runtime_mode_for(&row.runtime_mode),
        "interactionMode": interaction_mode_for(&row.interaction_mode),
        "branch": trimmed_or_null(row.branch.as_deref()),
        "worktreePath": trimmed_or_null(row.worktree_path.as_deref()),
        "linkedPullRequest": linked_pull_request,
        "pullRequests": pull_requests,
        "branchPullRequest": branch_pull_request_for(row),
        "activeOrderKey": trimmed_or_null(row.active_order_key.as_deref()),
        "activeProviderThreadId": null,
        "historyOrigin": "v1_import",
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": row.thread_id,
        },
        "forkedFrom": null,
        "createdAt": format_iso_millis(created_at),
        "updatedAt": format_iso_millis(updated_at),
        "archivedAt": marker(&row.archived_at),
        "settledOverride": settled_override_for(row.settled_override.as_deref()),
        "settledAt": marker(&row.settled_at),
        "unsettledAt": marker(&row.unsettled_at),
        "snoozedUntil": marker(&row.snoozed_until),
        "snoozedAt": marker(&row.snoozed_at),
        "pinnedAt": marker(&row.pinned_at),
        "autoSettleDisabledAt": marker(&row.auto_settle_disabled_at),
        "pinOrderKey": trimmed_or_null(row.pin_order_key.as_deref()),
        "lastVisitedAt": null,
        "deletedAt": marker(&row.deleted_at),
    })
}

fn turn_item_id(message_id: &str) -> String {
    format!("{IMPORT_EVENT_PREFIX}:turn-item:{message_id}")
}

fn message_event_id(message_id: &str) -> String {
    format!("{IMPORT_EVENT_PREFIX}:message:{message_id}")
}

fn message_events(row: &LegacyMessageRow, imported_at: i64) -> [Value; 2] {
    let created_at = date_time_or(
        Some(&row.created_at),
        date_time_or(Some(&row.updated_at), imported_at),
    );
    let updated_at = format_iso_millis(date_time_or(Some(&row.updated_at), created_at));
    let created_at = format_iso_millis(created_at);
    let is_user = row.role == "user";
    let attachments = attachments_for(row);
    let mut message = json!({
        "createdBy": if is_user { "user" } else { "agent" },
        "creationSource": "server",
        "id": row.message_id,
        "threadId": row.thread_id,
        "runId": null,
        "nodeId": null,
        "role": row.role,
        "text": row.text,
        "attachments": attachments,
        "streaming": false,
        "createdAt": created_at,
        "updatedAt": updated_at,
    });
    let mut turn_item = json!({
        "id": turn_item_id(&row.message_id),
        "threadId": row.thread_id,
        "runId": null,
        "nodeId": null,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": row.ordinal,
        "status": if row.is_streaming == 1 { "interrupted" } else { "completed" },
        "title": null,
        "startedAt": created_at,
        "completedAt": updated_at,
        "updatedAt": updated_at,
        "messageId": row.message_id,
        "text": row.text,
    });
    if is_user {
        turn_item["createdBy"] = json!("user");
        turn_item["creationSource"] = json!("server");
        turn_item["type"] = json!("user_message");
        turn_item["inputIntent"] = json!("turn_start");
        turn_item["attachments"] = json!(attachments);
    } else {
        turn_item["type"] = json!("assistant_message");
        turn_item["streaming"] = json!(false);
    }
    if let Some(context) = context_for(row) {
        message["context"] = context.clone();
        turn_item["context"] = context;
    }
    [
        json!({
            "id": message_event_id(&row.message_id),
            "type": "message.updated",
            "threadId": row.thread_id,
            "occurredAt": updated_at,
            "payload": message,
        }),
        json!({
            "id": turn_item_id(&row.message_id),
            "type": "turn-item.updated",
            "threadId": row.thread_id,
            "occurredAt": updated_at,
            "payload": turn_item,
        }),
    ]
}
