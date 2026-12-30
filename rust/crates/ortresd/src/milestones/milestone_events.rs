//! `MilestoneEvents.ts`: each milestone type as an MCP event type (SEP-3415).

use std::sync::LazyLock;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, hidden_from_threads, hidden_unless_workflow_events,
};
use crate::terminal_wire::base64url as base64url_encode;

/// Matches the hub's buffer, so a poll can drain everything it keeps at once.
pub const MAX_EVENTS: u64 = 1_000;
pub const DEFAULT_EVENTS: u64 = 100;

/// What `events/list` says of each type, as Node's library writes it.
static TYPES: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("event_types.json")).unwrap_or_default());

fn is_visible(name: &str, scope: &McpInvocationScope) -> bool {
    if name.starts_with("workflow.") {
        hidden_unless_workflow_events(Some(scope))
    } else {
        hidden_from_threads(Some(scope))
    }
}

/// The types this caller may see.
pub fn listed(scope: &McpInvocationScope) -> Vec<&'static Value> {
    TYPES
        .iter()
        .filter(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| is_visible(name, scope))
        })
        .collect()
}

/// The name of the type `name`, when this caller may see it.
pub fn find(name: &str, scope: &McpInvocationScope) -> Option<&'static str> {
    listed(scope)
        .into_iter()
        .filter_map(|entry| entry["name"].as_str())
        .find(|known| *known == name)
}

fn refused(expected: &str, key: &str, index: Option<usize>) -> String {
    let index = index.map(|index| format!("[{index}]")).unwrap_or_default();
    format!("{expected}\n  at [\"{key}\"]{index}")
}

/// The filter of a subscription to `name`, from its arguments as their codec decodes them: what
/// the codec does not know is dropped. The error is the codec's first refusal.
pub fn filter_of(name: &str, arguments: &Map<String, Value>) -> Result<Value, String> {
    let lists: &[&str] = if name.starts_with("workflow.") {
        &["workflows", "workflowRunIds"]
    } else {
        &["projectIds", "threadIds", "workflowRunIds"]
    };
    let mut filter = Map::new();
    for key in lists {
        let items = match arguments.get(*key) {
            None | Some(Value::Null) => continue,
            Some(Value::Array(items)) => items,
            Some(_) => return Err(refused("Expected array | null", key, None)),
        };
        let mut kept = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let Some(text) = item.as_str() else {
                return Err(refused("Expected string", key, Some(index)));
            };
            let text = js_trim(text);
            if text.is_empty() {
                return Err(refused("Expected a non-blank string", key, Some(index)));
            }
            kept.push(Value::from(text));
        }
        filter.insert((*key).to_owned(), Value::Array(kept));
    }
    let key = "includeSubagentChildren";
    match arguments.get(key) {
        None | Some(Value::Null) => {}
        Some(Value::Bool(include)) => {
            filter.insert(key.to_owned(), Value::Bool(*include));
        }
        Some(_) => return Err(refused("Expected boolean | null", key, None)),
    }
    filter.insert("types".to_owned(), json!([name]));
    Ok(Value::Object(filter))
}

/// `eventId`, `timestamp` and `data` of one milestone, the same in every delivery mode. The id is
/// a hash, so that it can be a `webhook-id`.
pub fn occurrence(event: Value) -> Map<String, Value> {
    let id = event["id"].as_str().unwrap_or_default();
    let mut event_id = base64url_encode(&Sha256::digest(id.as_bytes()));
    event_id.truncate(22);
    let mut occurrence = Map::new();
    occurrence.insert("eventId".to_owned(), Value::from(format!("evt_{event_id}")));
    occurrence.insert("timestamp".to_owned(), event["occurredAt"].clone());
    occurrence.insert("data".to_owned(), event);
    occurrence
}
