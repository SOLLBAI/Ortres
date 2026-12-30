//! `orchestration.getTurnItem`, ported from `ThreadManagementService.getTurnItem`
//! and `getTurnItem` in `apps/server/src/orchestration-v2/ProjectionStore.ts`.
//!
//! Node decodes the stored payload with `OrchestrationV2TurnItemJson`, applies
//! `projectTurnItemForDetail` and encodes it with `OrchestrationV2TurnItem`. Rust
//! answers only `command_execution` items whose every field it can check and
//! rebuild in the schema's key order; any other item goes to Node. Without a Node the
//! thread service answers every item, and none of this is used.

use crate::iso;
use crate::methods::is_untrimmed;
use rusqlite::Connection;
use serde_json::{Map, Value, json};

/// `MAX_ON_DEMAND_BYTES` in apps/server/src/orchestration-v2/WireProjection.ts.
/// Longer text Node truncates; those items go to Node.
const MAX_ON_DEMAND_BYTES: usize = 256 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
/// `PROVIDER_SLUG_MAX_CHARS` in packages/contracts/src/providerInstance.ts.
const SLUG_MAX_CHARS: usize = 64;

#[derive(Clone, Copy)]
enum Kind {
    String,
    NullOrString,
    Id,
    NullOrId,
    Slug,
    Bool,
    NonNegativeInt,
    Int,
    Date,
    NullOrDate,
    Literal(&'static [&'static str]),
    NullOrProviderRef,
    Detail,
}

struct Field {
    key: &'static str,
    kind: Kind,
    required: bool,
}

const fn required(key: &'static str, kind: Kind) -> Field {
    Field {
        key,
        kind,
        required: true,
    }
}

const fn optional(key: &'static str, kind: Kind) -> Field {
    Field {
        key,
        kind,
        required: false,
    }
}

/// The `command_execution` member of `OrchestrationV2TurnItem`, in its key order.
/// `deferredWork`, `toolIcon` and `toolSource` are left out, so items with them go to Node.
const COMMAND_EXECUTION: &[Field] = &[
    optional("toolNonExecutionKind", Kind::String),
    optional("toolSurface", Kind::Literal(&["browser", "computer"])),
    required("id", Kind::Id),
    required("threadId", Kind::Id),
    required("runId", Kind::NullOrId),
    required("nodeId", Kind::NullOrId),
    required("providerThreadId", Kind::NullOrId),
    required("providerTurnId", Kind::NullOrId),
    required("nativeItemRef", Kind::NullOrProviderRef),
    required("parentItemId", Kind::NullOrId),
    required("ordinal", Kind::NonNegativeInt),
    required(
        "status",
        Kind::Literal(&[
            "idle",
            "pending",
            "running",
            "waiting",
            "completed",
            "failed",
            "cancelled",
            "interrupted",
        ]),
    ),
    required("title", Kind::NullOrString),
    required("startedAt", Kind::NullOrDate),
    required("completedAt", Kind::NullOrDate),
    required("updatedAt", Kind::Date),
    required("type", Kind::Literal(&["command_execution"])),
    required("input", Kind::Detail),
    optional("output", Kind::Detail),
    optional("outputOmitted", Kind::Bool),
    optional("outputIndicatesFailure", Kind::Bool),
    optional("exitCode", Kind::Int),
    optional("monitor", Kind::Bool),
    optional("completionWake", Kind::Literal(&["always"])),
];

/// `OrchestrationV2ProviderRef`, in its key order.
const PROVIDER_REF: &[Field] = &[
    required("driver", Kind::Slug),
    required("nativeId", Kind::NullOrId),
    required("strength", Kind::Literal(&["strong", "weak", "none"])),
    optional("fingerprint", Kind::Id),
    optional("ordinal", Kind::NonNegativeInt),
];

/// The `getTurnItem` result, or `None` for Node to answer.
pub fn answer(connection: &Connection, thread_id: &str, item_id: &str) -> Option<Value> {
    // Node imports a migrated v1 transcript first, which writes.
    if pending_legacy_transcript(connection, thread_id)? {
        return None;
    }
    let item = match stored_payload(connection, thread_id, item_id)? {
        None => Value::Null,
        Some(payload) => detail(&serde_json::from_str(&payload).ok()?)?,
    };
    Some(json!({ "item": item }))
}

fn pending_legacy_transcript(connection: &Connection, thread_id: &str) -> Option<bool> {
    let mut statement = connection
        .prepare(
            "SELECT 1 FROM orchestration_v2_legacy_imports
             WHERE thread_id = ?1 AND transcript_imported_at IS NULL",
        )
        .ok()?;
    statement.exists([thread_id]).ok()
}

/// `Some(None)` when the thread has no such item.
fn stored_payload(
    connection: &Connection,
    thread_id: &str,
    item_id: &str,
) -> Option<Option<String>> {
    let mut statement = connection
        .prepare(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
             WHERE turn_item_id = ?1 AND thread_id = ?2",
        )
        .ok()?;
    let mut rows = statement.query([item_id, thread_id]).ok()?;
    match rows.next().ok()? {
        None => Some(None),
        Some(row) => row.get::<_, String>(0).ok().map(Some),
    }
}

/// The stored item as `projectTurnItemForDetail` sends it.
fn detail(stored: &Value) -> Option<Value> {
    let rebuilt = rebuild(stored, COMMAND_EXECUTION)?;
    if rebuilt.contains_key("output") {
        return Some(Value::Object(rebuilt));
    }
    // Node sets `output` in any case, and an undefined one is encoded as null.
    let mut item = Map::new();
    for (key, value) in rebuilt {
        let is_input = key == "input";
        item.insert(key, value);
        if is_input {
            item.insert("output".to_owned(), Value::Null);
        }
    }
    Some(Value::Object(item))
}

/// The object with its keys in `fields` order, as Effect Schema encodes a struct.
/// `None` for any key, missing field or value the schema would reject or rewrite.
fn rebuild(value: &Value, fields: &[Field]) -> Option<Map<String, Value>> {
    let object = value.as_object()?;
    let mut rebuilt = Map::new();
    for field in fields {
        match object.get(field.key) {
            Some(value) if accepts(field.kind, value) => {
                let value = match field.kind {
                    Kind::NullOrProviderRef if !value.is_null() => {
                        Value::Object(rebuild(value, PROVIDER_REF)?)
                    }
                    _ => value.clone(),
                };
                rebuilt.insert(field.key.to_string(), value);
            }
            None if !field.required => {}
            _ => return None,
        }
    }
    (rebuilt.len() == object.len()).then_some(rebuilt)
}

fn accepts(kind: Kind, value: &Value) -> bool {
    match kind {
        Kind::String => value.is_string(),
        Kind::NullOrString => value.is_null() || value.is_string(),
        Kind::Id => value.as_str().is_some_and(is_id),
        Kind::NullOrId => value.is_null() || value.as_str().is_some_and(is_id),
        Kind::Slug => value.as_str().is_some_and(is_slug),
        Kind::Bool => value.is_boolean(),
        Kind::NonNegativeInt => value.as_u64().is_some_and(|n| n <= MAX_SAFE_INTEGER),
        Kind::Int => value
            .as_i64()
            .is_some_and(|n| n.unsigned_abs() <= MAX_SAFE_INTEGER),
        Kind::Date => value.as_str().and_then(iso::parse).is_some(),
        Kind::NullOrDate => value.is_null() || value.as_str().and_then(iso::parse).is_some(),
        Kind::Literal(allowed) => value.as_str().is_some_and(|text| allowed.contains(&text)),
        Kind::NullOrProviderRef => value.is_null() || value.is_object(),
        Kind::Detail => value
            .as_str()
            .is_some_and(|text| text.len() <= MAX_ON_DEMAND_BYTES),
    }
}

/// `TrimmedNonEmptyString`, kept as is.
fn is_id(text: &str) -> bool {
    !text.is_empty() && is_untrimmed(text)
}

/// `ProviderDriverKind`: `^[a-zA-Z][a-zA-Z0-9_-]*$`, at most 64 characters.
fn is_slug(text: &str) -> bool {
    let mut chars = text.chars();
    text.len() <= SLUG_MAX_CHARS
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_turn_items (
                   turn_item_id TEXT PRIMARY KEY,
                   thread_id TEXT NOT NULL,
                   run_id TEXT,
                   node_id TEXT,
                   provider_thread_id TEXT,
                   provider_turn_id TEXT,
                   parent_item_id TEXT,
                   ordinal INTEGER NOT NULL,
                   type TEXT NOT NULL,
                   status TEXT NOT NULL,
                   updated_at TEXT NOT NULL,
                   payload_json TEXT NOT NULL,
                   inline_work_output INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE orchestration_v2_legacy_imports (
                   thread_id TEXT PRIMARY KEY,
                   source_updated_at TEXT NOT NULL,
                   shell_imported_at TEXT NOT NULL,
                   transcript_imported_at TEXT,
                   imported_message_count INTEGER NOT NULL DEFAULT 0,
                   last_error TEXT
                 );",
            )
            .expect("create tables");
        connection
    }

    fn insert(connection: &Connection, thread_id: &str, item_id: &str, payload: &str) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id, thread_id, ordinal, type, status, updated_at, payload_json)
                 VALUES (?1, ?2, 0, 'command_execution', 'completed', 'x', ?3)",
                [item_id, thread_id, payload],
            )
            .expect("insert turn item");
    }

    /// A stored item as `encodeTurnItemPayload` writes it, keys in schema order.
    const STORED: &str = r#"{"toolNonExecutionKind":"shell","id":"item-1","threadId":"t-1","runId":"run-1","nodeId":"node-1","providerThreadId":"pt-1","providerTurnId":null,"nativeItemRef":{"driver":"codex","nativeId":"call_1","strength":"strong","ordinal":3},"parentItemId":null,"ordinal":7,"status":"completed","title":"Run tests","startedAt":"2026-01-02T03:04:05.006Z","completedAt":"2026-01-02T03:04:06.000Z","updatedAt":"2026-01-02T03:04:06.000Z","type":"command_execution","input":"cargo test","output":"ok\n\u001b[32mpassed\u001b[0m \"quoted\" é","outputIndicatesFailure":false,"exitCode":-1,"monitor":true,"completionWake":"always"}"#;

    fn answer_text(connection: &Connection, thread_id: &str, item_id: &str) -> Option<String> {
        answer(connection, thread_id, item_id).map(|value| value.to_string())
    }

    #[test]
    fn answers_a_command_execution_as_stored() {
        let connection = connection();
        insert(&connection, "t-1", "item-1", STORED);
        assert_eq!(
            answer_text(&connection, "t-1", "item-1"),
            Some(format!(r#"{{"item":{STORED}}}"#))
        );
    }

    #[test]
    fn rebuilds_keys_in_schema_order() {
        let connection = connection();
        insert(
            &connection,
            "t-1",
            "item-1",
            r#"{"type":"command_execution","input":"ls","updatedAt":"2026-01-02T03:04:06.000Z","completedAt":null,"startedAt":null,"title":null,"status":"running","ordinal":0,"parentItemId":null,"nativeItemRef":{"strength":"weak","nativeId":null,"driver":"acpRegistry"},"providerTurnId":null,"providerThreadId":null,"nodeId":null,"runId":null,"threadId":"t-1","id":"item-1"}"#,
        );
        assert_eq!(
            answer_text(&connection, "t-1", "item-1"),
            Some(
                r#"{"item":{"id":"item-1","threadId":"t-1","runId":null,"nodeId":null,"providerThreadId":null,"providerTurnId":null,"nativeItemRef":{"driver":"acpRegistry","nativeId":null,"strength":"weak"},"parentItemId":null,"ordinal":0,"status":"running","title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-02T03:04:06.000Z","type":"command_execution","input":"ls","output":null}}"#
                    .to_owned()
            )
        );
    }

    #[test]
    fn a_missing_item_or_another_threads_item_is_null() {
        let connection = connection();
        insert(&connection, "t-1", "item-1", STORED);
        assert_eq!(
            answer_text(&connection, "t-1", "missing"),
            Some(r#"{"item":null}"#.to_owned())
        );
        assert_eq!(
            answer_text(&connection, "t-2", "item-1"),
            Some(r#"{"item":null}"#.to_owned())
        );
    }

    #[test]
    fn a_pending_legacy_transcript_goes_to_node() {
        let connection = connection();
        insert(&connection, "t-1", "item-1", STORED);
        connection
            .execute(
                "INSERT INTO orchestration_v2_legacy_imports
                 (thread_id, source_updated_at, shell_imported_at, transcript_imported_at)
                 VALUES ('t-1', 'x', 'x', NULL), ('t-2', 'x', 'x', 'x')",
                [],
            )
            .expect("insert legacy imports");
        assert_eq!(answer(&connection, "t-1", "item-1"), None);
        assert_eq!(answer(&connection, "t-1", "missing"), None);
        assert_eq!(
            answer_text(&connection, "t-2", "missing"),
            Some(r#"{"item":null}"#.to_owned())
        );
    }

    #[test]
    fn items_node_would_rewrite_go_to_node() {
        let stored: Value = serde_json::from_str(STORED).expect("parse stored item");
        let changed = |key: &str, value: Option<Value>| {
            let mut item = stored.clone();
            let object = item.as_object_mut().expect("object");
            match value {
                Some(value) => object.insert(key.to_string(), value),
                None => object.remove(key),
            };
            item
        };
        let long = "a".repeat(MAX_ON_DEMAND_BYTES + 1);
        for item in [
            changed("type", Some(json!("reasoning"))),
            changed("output", Some(json!(long))),
            changed("input", Some(json!(long))),
            changed("input", None),
            changed("title", None),
            changed("extra", Some(json!(1))),
            changed("deferredWork", Some(json!({}))),
            changed(
                "toolIcon",
                Some(json!({ "_tag": "website", "pageUrl": "x" })),
            ),
            changed("toolSource", Some(json!({}))),
            changed("toolSurface", Some(json!("desk"))),
            changed("id", Some(json!(" item-1"))),
            changed("runId", Some(json!(""))),
            changed("ordinal", Some(json!(1.0))),
            changed("ordinal", Some(json!(-1))),
            changed("ordinal", Some(json!(MAX_SAFE_INTEGER + 1))),
            changed("exitCode", Some(json!(0.5))),
            changed("output", Some(Value::Null)),
            changed("status", Some(json!("done"))),
            changed("updatedAt", Some(json!("2026-01-02T03:04:06Z"))),
            changed("startedAt", Some(json!("2026-02-30T00:00:00.000Z"))),
            changed("completionWake", Some(json!("never"))),
            changed(
                "nativeItemRef",
                Some(json!({ "driver": "1x", "nativeId": null, "strength": "weak" })),
            ),
            changed(
                "nativeItemRef",
                Some(json!({ "driver": "x", "nativeId": null, "strength": "weak", "more": 1 })),
            ),
            changed(
                "nativeItemRef",
                Some(json!({ "driver": "x", "strength": "weak" })),
            ),
            json!([]),
        ] {
            assert_eq!(detail(&item), None, "{item}");
        }
        assert!(
            detail(&changed(
                "output",
                Some(json!("a".repeat(MAX_ON_DEMAND_BYTES)))
            ))
            .is_some()
        );
    }

    #[test]
    fn unreadable_payloads_and_tables_go_to_node() {
        let connection = connection();
        insert(&connection, "t-1", "item-1", "{not json");
        assert_eq!(answer(&connection, "t-1", "item-1"), None);
        connection
            .execute_batch("DROP TABLE orchestration_v2_legacy_imports;")
            .expect("drop legacy imports");
        assert_eq!(answer(&connection, "t-1", "missing"), None);
    }
}
