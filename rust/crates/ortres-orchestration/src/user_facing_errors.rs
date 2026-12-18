//! User-facing error messages, ported from
//! `apps/server/src/orchestration-v2/UserFacingErrors.ts`.
//!
//! Errors cross the Rust orchestration boundary as JSON-shaped error graphs: objects may carry
//! `_tag`, `message`, `detail`, `cause`, `error`, `errors` and SQLError `reason`/`cause` chains.

use std::collections::HashSet;

use serde_json::Value;

pub const GENERIC_ERROR_PREFIXES: [&str; 3] = [
    "Failed to dispatch orchestration V2 command",
    "Failed to dispatch orchestration command ",
    "Provider adapter failed while dispatching orchestration command ",
];

pub const SQLITE_RECOVERY_MESSAGES: [(u8, &str); 8] = [
    (
        5,
        "The Ortres server database is busy (SQLITE_BUSY). Wait a moment, then retry. If this keeps happening, check for another Ortres process using the same data directory on the server.",
    ),
    (
        6,
        "The Ortres server database is locked (SQLITE_LOCKED). Wait a moment, then retry. If this keeps happening, check the server logs for the process holding the database lock.",
    ),
    (
        8,
        "The Ortres server database is read-only (SQLITE_READONLY). On the machine running the server, check that its data directory is writable and its disk is mounted read-write, then retry.",
    ),
    (
        10,
        "The Ortres server could not read or write its database (SQLITE_IOERR). On the machine running the server, check free disk space and disk health, then retry. If it still fails, check the server logs.",
    ),
    (
        11,
        "The Ortres server database appears damaged (SQLITE_CORRUPT). Preserve the server data directory and check the server logs before restoring a database backup.",
    ),
    (
        13,
        "The Ortres server could not save this change because its database or disk is full (SQLITE_FULL). Free space on the machine running the server, then retry. If space is available, check the server logs for a database size limit.",
    ),
    (
        14,
        "The Ortres server could not open a database file (SQLITE_CANTOPEN). On the machine running the server, check free disk space and that its data and temporary directories exist and are writable, then retry. If it still fails, check the server logs.",
    ),
    (
        26,
        "The Ortres server could not read its database file (SQLITE_NOTADB). Preserve the server data directory and check the configured database path and server logs before restoring a database backup.",
    ),
];

pub const CAPABILITY_REJECTION_MESSAGES: [(&str, &str); 10] = [
    (
        "queued_messages",
        " cannot queue messages behind an active run.",
    ),
    (
        "active_steering",
        " cannot redirect an active run. Stop it first, then send the message.",
    ),
    (
        "interrupt_restart_steering",
        " cannot redirect an active run. Stop it first, then send the message.",
    ),
    ("interrupt", " cannot stop a run once it has started."),
    ("native_fork", " cannot fork this thread natively."),
    (
        "fork_from_turn",
        " cannot fork from an earlier point in this thread.",
    ),
    (
        "rollback",
        " cannot rewind its conversation, so this checkpoint cannot be restored on this thread.",
    ),
    (
        "rollback_snapshot",
        " did not report its rewound conversation state, so the checkpoint was not restored.",
    ),
    (
        "context_handoff",
        " cannot receive the context handoff needed for this switch.",
    ),
    (
        "strong_terminal_status",
        " cannot confirm when its runs finish reliably enough for this.",
    ),
];

const UNKNOWN_DATABASE_MESSAGE: &str = "The Ortres server could not complete this database request. Retry once; if it still fails, check the server logs for the database error.";

fn is_object(value: &Value) -> bool {
    matches!(value, Value::Object(_))
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn is_sql_error(value: &Value) -> bool {
    is_object(value) && value.get("_tag").and_then(Value::as_str) == Some("SqlError")
}

fn integer_errcode(value: &Value) -> Option<i64> {
    let number = value.get("errcode")?;
    if let Some(integer) = number.as_i64() {
        return (integer > 0).then_some(integer);
    }
    if let Some(integer) = number.as_u64() {
        return i64::try_from(integer).ok().filter(|integer| *integer > 0);
    }
    let float = number.as_f64()?;
    if float.is_finite() && float.fract() == 0.0 && float > 0.0 && float <= i64::MAX as f64 {
        Some(float as i64)
    } else {
        None
    }
}

/// `databaseErrorMessage`.
pub fn database_error_message(value: &Value) -> Option<String> {
    if !is_sql_error(value) {
        return None;
    }
    let mut cause = value.get("cause").or_else(|| value.get("reason"));
    let mut seen = HashSet::new();
    while let Some(current) = cause {
        if !is_object(current) {
            break;
        }
        if !seen.insert(current as *const Value as usize) {
            break;
        }
        if let Some(errcode) = integer_errcode(current) {
            let low_byte = errcode.rem_euclid(256) as u8;
            if let Some((_, message)) = SQLITE_RECOVERY_MESSAGES
                .iter()
                .find(|(code, _)| *code == low_byte)
            {
                return Some((*message).to_string());
            }
        }
        cause = current.get("cause");
    }
    Some(UNKNOWN_DATABASE_MESSAGE.to_string())
}

/// `userFacingDatabaseErrorMessage`.
pub fn user_facing_database_error_message(cause: &Value) -> Option<String> {
    let mut seen = HashSet::new();
    let mut value = cause;
    loop {
        if !is_object(value) || !seen.insert(value as *const Value as usize) {
            break;
        }
        if let Some(message) = database_error_message(value) {
            return Some(message);
        }
        match value.get("cause") {
            Some(next) => value = next,
            None => break,
        }
    }
    None
}

/// `providerDisplayName`.
pub fn provider_display_name(instance_id: &str) -> String {
    let known = match instance_id {
        "antigravity" => Some("Antigravity"),
        "codex" => Some("Codex"),
        "claudeAgent" => Some("Claude"),
        "cursor" => Some("Cursor"),
        "grok" => Some("Grok"),
        "fx" => Some("fx"),
        "kiro" => Some("Kiro"),
        "muse" => Some("Muse Code"),
        "acpRegistry" => Some("ACP Registry"),
        "pi" => Some("Pi"),
        "omp" => Some("OMP"),
        "opencode" => Some("OpenCode"),
        _ => None,
    };
    if let Some(known) = known {
        return known.to_string();
    }
    let without_agent = if instance_id.len() >= "Agent".len()
        && instance_id.as_bytes()[instance_id.len() - "Agent".len()..]
            .eq_ignore_ascii_case(b"Agent")
    {
        &instance_id[..instance_id.len() - "Agent".len()]
    } else {
        instance_id
    };
    let trimmed = without_agent.trim_matches(is_js_whitespace);
    if trimmed.is_empty() {
        return instance_id.to_string();
    }
    let mut characters = trimmed.chars();
    match characters.next() {
        Some(first) => {
            let mut display: String = first.to_uppercase().collect();
            display.push_str(characters.as_str());
            display
        }
        None => instance_id.to_string(),
    }
}

/// `policyRejectionMessage`.
pub fn policy_rejection_message(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    let instance_id = object.get("providerInstanceId")?.as_str()?;
    let provider = provider_display_name(instance_id);
    if object.get("_tag").and_then(Value::as_str) != Some("CommandPolicyCapabilityUnsupportedError")
    {
        return None;
    }
    let capability = object
        .get("capability")
        .and_then(Value::as_str)
        .unwrap_or("");
    CAPABILITY_REJECTION_MESSAGES
        .iter()
        .find(|(key, _)| *key == capability)
        .map(|(_, suffix)| format!("{provider}{suffix}"))
}

/// `textValue`.
pub fn text_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim_matches(is_js_whitespace);
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        _ => None,
    }
}

/// `messageFrom`.
pub fn message_from(value: &Value) -> Option<String> {
    if matches!(value, Value::String(_)) {
        return text_value(value);
    }
    if let Some(friendly) = policy_rejection_message(value) {
        return Some(friendly);
    }
    if !is_object(value) {
        return None;
    }
    text_value(value.get("detail").unwrap_or(&Value::Null))
        .or_else(|| text_value(value.get("message").unwrap_or(&Value::Null)))
}

/// `isGenericErrorMessage`.
pub fn is_generic_error_message(message: &str) -> bool {
    GENERIC_ERROR_PREFIXES
        .iter()
        .any(|prefix| message.starts_with(prefix))
}

/// `collectErrorMessages`; `seen` tracks visited error values by identity like the JS `Set`.
pub fn collect_error_messages(value: &Value, seen: &mut HashSet<usize>) -> Vec<String> {
    if value.is_null() || !seen.insert(value as *const Value as usize) {
        return Vec::new();
    }
    if let Value::Array(items) = value {
        let mut messages = Vec::new();
        for item in items {
            messages.extend(collect_error_messages(item, seen));
        }
        return messages;
    }
    if let Some(database_message) = database_error_message(value) {
        return vec![database_message];
    }
    let message = message_from(value);
    if !is_object(value) {
        return message.into_iter().collect();
    }
    let mut nested = Vec::new();
    for key in ["cause", "error", "errors"] {
        if let Some(child) = value.get(key) {
            nested.extend(collect_error_messages(child, seen));
        }
    }
    match message {
        Some(message) => {
            let mut messages = vec![message];
            messages.extend(nested);
            messages
        }
        None => nested,
    }
}

/// `userFacingDispatchErrorMessage`.
pub fn user_facing_dispatch_error_message(cause: &Value) -> Option<String> {
    let mut messages: Vec<String> = Vec::new();
    for message in collect_error_messages(cause, &mut HashSet::new()) {
        if !is_generic_error_message(&message) && !messages.contains(&message) {
            messages.push(message);
        }
    }
    messages.last().cloned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn explains_a_real_database_open_failure_through_dispatch_and_persistence_wrappers() {
        let input = json!({
            "message": "Failed to dispatch orchestration command message.dispatch (command-1).",
            "cause": {
                "_tag": "PersistenceSqlError",
                "operation": "OrchestrationEventStore.append:query",
                "cause": {
                    "_tag": "SqlError",
                    "reason": {"cause": {"errcode": 14, "message": "private-query-data"}},
                },
            },
        });
        let message = user_facing_dispatch_error_message(&input).expect("message");

        assert!(message.contains("server could not open a database file (SQLITE_CANTOPEN)"));
        assert!(message.contains("machine running the server"));
        assert!(message.contains("free disk space"));
        assert!(message.contains("data and temporary directories exist and are writable"));
        assert!(message.contains("then retry"));
        assert!(!message.contains("private-query-data"));
        assert!(!message.contains("t3-database-error-"));
    }

    #[test]
    fn explains_a_full_database_and_allows_a_retry_after_capacity_is_restored() {
        let input = json!({
            "cause": {
                "_tag": "SqlError",
                "reason": {"cause": {"errcode": 13}},
            },
        });
        let message = user_facing_dispatch_error_message(&input).expect("message");

        assert!(message.contains("database or disk is full (SQLITE_FULL)"));
        assert!(message.contains("Free space on the machine running the server, then retry"));
        assert!(message.contains("database size limit"));
    }

    #[test]
    fn gives_server_permission_guidance_for_a_real_read_only_failure() {
        let input = json!({
            "_tag": "SqlError",
            "reason": {"cause": {"errcode": 8, "message": "private-message"}},
        });
        let message = user_facing_dispatch_error_message(&input).expect("message");

        assert!(message.contains("server database is read-only (SQLITE_READONLY)"));
        assert!(message.contains("data directory is writable"));
        assert!(!message.contains("private-message"));
    }

    #[test]
    fn keeps_unknown_sql_failures_contextual_without_exposing_driver_text_or_parameters() {
        let input = json!({
            "cause": {
                "_tag": "PersistenceSqlError",
                "operation": "OrchestrationEventStore.append:query",
                "cause": {
                    "_tag": "SqlError",
                    "reason": {
                        "cause": {
                            "errcode": 1,
                            "message": "private-query-data",
                        },
                    },
                },
            },
        });
        let message = user_facing_dispatch_error_message(&input).expect("message");

        assert!(message.contains("server could not complete this database request"));
        assert!(message.contains("server logs"));
        assert!(!message.contains("private-query-data"));
    }
}
