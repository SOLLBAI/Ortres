#![allow(dead_code)]

//! Port of `packages/shared/src/commandOutput.ts`.

use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub type CommandExecutionItem = Value;

// Only nightlies 20261003.2610 to 20261004.2644 stored raw Claude Bash envelopes; rows carry no
// build stamp, so start time is the only discriminator. The cutoff leaves nightly laggards four days.
pub const CLAUDE_RAW_BASH_RESULT_CUTOFF: &str = "2026-10-08T00:00:00Z";

fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

/// `decodeClaudeBashResult`: a JSON string carrying `{stdout, stderr, interrupted}`.
pub fn decode_claude_bash_result(text: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    let object = parsed.as_object()?;
    object.get("stdout")?.as_str()?;
    object.get("stderr")?.as_str()?;
    object.get("interrupted")?.as_bool()?;
    Some(parsed)
}

/// `storesRawClaudeBashResult`.
pub fn stores_raw_claude_bash_result(item: &CommandExecutionItem) -> bool {
    let driver = item
        .get("nativeItemRef")
        .and_then(|native| native.get("driver"))
        .and_then(Value::as_str);
    if driver != Some("claudeAgent") {
        return false;
    }
    let timestamp = item
        .get("startedAt")
        .filter(|value| !value.is_null())
        .or_else(|| item.get("updatedAt"))
        .and_then(Value::as_str);
    let Some(timestamp) = timestamp else {
        return false;
    };
    let (Ok(started_at), Ok(cutoff)) = (
        OffsetDateTime::parse(timestamp, &Rfc3339),
        OffsetDateTime::parse(CLAUDE_RAW_BASH_RESULT_CUTOFF, &Rfc3339),
    ) else {
        return false;
    };
    started_at < cutoff
}

/// `commandItemOutput`: the output a command row shows, unwrapping early Claude raw Bash envelopes.
pub fn command_item_output(item: &CommandExecutionItem) -> Option<String> {
    let output = item.get("output").and_then(Value::as_str)?;
    if !stores_raw_claude_bash_result(item) {
        return Some(output.to_string());
    }
    if !js_trim_start(output).starts_with("{\"stdout\"") {
        return Some(output.to_string());
    }
    let Some(parsed) = decode_claude_bash_result(output) else {
        return Some(output.to_string());
    };
    let stdout = parsed.get("stdout").and_then(Value::as_str).unwrap_or("");
    let stderr = parsed.get("stderr").and_then(Value::as_str).unwrap_or("");
    let out = if js_trim(stdout).is_empty() {
        ""
    } else {
        stdout
    };
    let err = if js_trim(stderr).is_empty() {
        ""
    } else {
        stderr
    };
    if !out.is_empty() && !err.is_empty() && !out.ends_with('\n') {
        Some(format!("{out}\n{err}"))
    } else {
        Some(format!("{out}{err}"))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const ENVELOPE: &str = "{\"stdout\":\"line 1\\n行 2 🚀\",\"stderr\":\"é warning\",\"interrupted\":false,\"requestId\":\"keep-me\"}\n";

    fn command_item(driver: &str, started_at: &str) -> CommandExecutionItem {
        json!({
            "id": "command",
            "threadId": "thread",
            "runId": null,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": {
                "driver": driver,
                "nativeId": "tool-1",
                "strength": "strong"
            },
            "parentItemId": null,
            "ordinal": 1,
            "status": "completed",
            "title": null,
            "startedAt": started_at,
            "completedAt": null,
            "updatedAt": started_at,
            "type": "command_execution",
            "input": "node print-json.js",
            "output": ENVELOPE
        })
    }

    #[test]
    fn unwraps_an_early_claude_rows_raw_bash_result_into_stdout_and_stderr() {
        assert_eq!(
            command_item_output(&command_item("claudeAgent", "2026-10-03T12:00:00Z")),
            Some("line 1\n行 2 🚀\né warning".to_string())
        );
    }

    #[test]
    fn keeps_literal_json_for_other_drivers_and_later_claude_rows() {
        assert_eq!(
            command_item_output(&command_item("codex", "2026-10-03T12:00:00Z")),
            Some(ENVELOPE.to_string())
        );
        assert_eq!(
            command_item_output(&command_item("claudeAgent", "2026-11-01T12:00:00Z")),
            Some(ENVELOPE.to_string())
        );
    }

    #[test]
    fn covers_missing_output_invalid_json_and_empty_halves() {
        let mut item = command_item("claudeAgent", "2026-10-03T12:00:00Z");
        item.as_object_mut().expect("object").remove("output");
        assert_eq!(command_item_output(&item), None);

        let mut invalid = command_item("claudeAgent", "2026-10-03T12:00:00Z");
        invalid["output"] = json!("{\"stdout\" not json");
        assert_eq!(
            command_item_output(&invalid),
            Some("{\"stdout\" not json".to_string())
        );

        let mut empty_err = command_item("claudeAgent", "2026-10-03T12:00:00Z");
        empty_err["output"] = json!("{\"stdout\":\"a\\n\",\"stderr\":\"  \",\"interrupted\":true}");
        assert_eq!(command_item_output(&empty_err), Some("a\n".to_string()));

        let mut both = command_item("claudeAgent", "2026-10-03T12:00:00Z");
        both["output"] = json!("{\"stdout\":\"a\\n\",\"stderr\":\"b\",\"interrupted\":false}");
        assert_eq!(command_item_output(&both), Some("a\nb".to_string()));
    }
}
