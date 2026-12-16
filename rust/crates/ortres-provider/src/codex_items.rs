#![allow(dead_code)]
//! Pure helpers from `CodexAdapterV2.ts` that turn Codex app-server items into
//! Ortres turn items.

use serde::Serialize;
use serde_json::{Value, json};

pub const BACKGROUND_COMMAND_DETAIL_COMMAND_MAX_LENGTH: usize = 200;
pub const BACKGROUND_COMMAND_DETAIL_OUTPUT_TAIL_MAX_LENGTH: usize = 1_000;

/// `content`: the `content` array of a Codex `userMessage` item.
pub fn codex_user_message_text(content: &[Value]) -> String {
    let joined = content
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    js_trim(&joined).to_string()
}

/// Codex `TurnStatus` (`completed|interrupted|failed|inProgress`) → provider turn status. `None` for other input.
pub fn map_codex_turn_status(status: &str) -> Option<&'static str> {
    match status {
        "completed" => Some("completed"),
        "interrupted" => Some("interrupted"),
        "failed" => Some("failed"),
        "inProgress" => Some("running"),
        _ => None,
    }
}

/// Provider turn status (`completed|interrupted|failed|cancelled|pending|running`) → terminal status. `None` for other input.
pub fn provider_turn_status_to_terminal(status: &str) -> Option<&'static str> {
    match status {
        "completed" => Some("completed"),
        "interrupted" => Some("interrupted"),
        "failed" => Some("failed"),
        "cancelled" => Some("cancelled"),
        "pending" | "running" => Some("failed"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexItemStatus {
    pub node: &'static str,
    pub turn_item: &'static str,
    pub completed: bool,
}

/// `inProgress|completed|failed|declined`; `None` for other input.
pub fn codex_item_status(status: &str) -> Option<CodexItemStatus> {
    match status {
        "inProgress" => Some(CodexItemStatus {
            node: "running",
            turn_item: "running",
            completed: false,
        }),
        "completed" => Some(CodexItemStatus {
            node: "completed",
            turn_item: "completed",
            completed: true,
        }),
        "failed" => Some(CodexItemStatus {
            node: "failed",
            turn_item: "failed",
            completed: true,
        }),
        "declined" => Some(CodexItemStatus {
            node: "cancelled",
            turn_item: "cancelled",
            completed: true,
        }),
        _ => None,
    }
}

/// `completed|inProgress|pending` → `completed|running|pending`; `None` for other input.
pub fn codex_plan_step_status(status: &str) -> Option<&'static str> {
    match status {
        "completed" => Some("completed"),
        "inProgress" => Some("running"),
        "pending" => Some("pending"),
        _ => None,
    }
}

pub fn codex_background_command_detail(
    command: &str,
    exit_code: Option<i64>,
    aggregated_output: Option<&str>,
) -> String {
    let command_units: Vec<u16> = command.encode_utf16().collect();
    let command_text = if command_units.len() > BACKGROUND_COMMAND_DETAIL_COMMAND_MAX_LENGTH {
        let mut end = BACKGROUND_COMMAND_DETAIL_COMMAND_MAX_LENGTH;
        if command_units
            .get(end - 1)
            .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
        {
            end -= 1;
        }
        format!("{}...", String::from_utf16_lossy(&command_units[..end]))
    } else {
        command.to_string()
    };
    let exit = match exit_code {
        Some(code) => format!(" (exit {code})"),
        None => String::new(),
    };
    let output = js_trim_end(aggregated_output.unwrap_or(""));
    let output_units: Vec<u16> = output.encode_utf16().collect();
    let len = output_units.len();
    let mut output_start = len as i64 - BACKGROUND_COMMAND_DETAIL_OUTPUT_TAIL_MAX_LENGTH as i64;
    if output_start >= 0 {
        let index = output_start as usize;
        if index < len && (0xdc00..=0xdfff).contains(&output_units[index]) {
            output_start += 1;
        }
    }
    let output_tail = if output_start > 0 {
        let index = (output_start as usize).min(len);
        format!("...{}", String::from_utf16_lossy(&output_units[index..]))
    } else {
        output.to_string()
    };
    let header = format!("Background command completed{exit}: {command_text}");
    if output_tail.is_empty() {
        header
    } else {
        format!("{header}\n\nOutput tail:\n{output_tail}")
    }
}

pub struct CodexSubagentText<'a> {
    pub id: &'a str,
    /// `OrchestrationV2Subagent.status` as its wire string.
    pub status: &'a str,
    pub title: Option<&'a str>,
    pub prompt: &'a str,
    pub result: Option<&'a str>,
}

pub fn codex_native_subagent_label(task: &CodexSubagentText<'_>) -> Option<String> {
    if let Some(title) = task.title {
        let trimmed = js_trim(title);
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let prompt = js_trim(task.prompt);
    if prompt.is_empty() {
        None
    } else {
        Some(prompt.to_string())
    }
}

pub fn codex_native_subagent_detail(task: &CodexSubagentText<'_>) -> String {
    let label = codex_native_subagent_label(task);
    let header = format!(
        "Subagent {}: {}",
        task.status,
        label.as_deref().unwrap_or(task.id)
    );
    match task.result {
        Some(result) if !result.is_empty() => format!("{header}\n\nResult:\n{result}"),
        _ => header,
    }
}

/// `{"driver":"codex","nativeId":<id>,"strength":"strong"}`
pub fn codex_native_item_ref(native_item_id: &str) -> Value {
    json!({
        "driver": "codex",
        "nativeId": native_item_id,
        "strength": "strong",
    })
}

pub fn trim_text(value: Option<&str>) -> Option<String> {
    let value = value?;
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn non_empty_text(value: Option<&str>, fallback: &str) -> String {
    trim_text(value).unwrap_or_else(|| fallback.to_string())
}

pub fn compact_strings(values: &[Option<&str>]) -> Vec<String> {
    let mut compacted: Vec<String> = Vec::new();
    for value in values {
        if let Some(trimmed) = trim_text(*value)
            && !compacted.contains(&trimmed)
        {
            compacted.push(trimmed);
        }
    }
    compacted
}

/// `item`: a Codex `webSearch` item.
pub fn web_search_patterns(item: &Value) -> Vec<String> {
    let query = item.get("query").and_then(Value::as_str);
    let Some(action) = item.get("action").filter(|action| !action.is_null()) else {
        return compact_strings(&[query]);
    };

    match action.get("type").and_then(Value::as_str) {
        Some("search") => {
            let mut values: Vec<Option<&str>> = Vec::new();
            if let Some(queries) = action.get("queries").and_then(Value::as_array) {
                values.extend(queries.iter().map(Value::as_str));
            }
            values.push(action.get("query").and_then(Value::as_str));
            values.push(query);
            compact_strings(&values)
        }
        Some("openPage") => compact_strings(&[action.get("url").and_then(Value::as_str), query]),
        Some("findInPage") => compact_strings(&[
            action.get("pattern").and_then(Value::as_str),
            action.get("url").and_then(Value::as_str),
            query,
        ]),
        _ => compact_strings(&[query]),
    }
}

/// `item`: a Codex `dynamicToolCall` or `mcpToolCall` item.
pub fn is_persistent_codex_dynamic_tool(item: &Value) -> bool {
    item.get("arguments")
        .and_then(Value::as_object)
        .and_then(|arguments| arguments.get("persistent"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

fn js_trim_end(value: &str) -> &str {
    value.trim_end_matches(is_js_whitespace)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn user_message_text_joins_text_items_and_trims() {
        let content = vec![
            json!({"type": "text", "text": "  hello", "text_elements": []}),
            json!({"type": "image", "url": "x"}),
            json!({"type": "text", "text": "world  \n"}),
        ];
        assert_eq!(codex_user_message_text(&content), "hello\nworld");
        assert_eq!(codex_user_message_text(&[]), "");
    }

    #[test]
    fn status_maps() {
        let turn_cases = [
            ("completed", "completed"),
            ("interrupted", "interrupted"),
            ("failed", "failed"),
            ("inProgress", "running"),
        ];
        for (input, expected) in turn_cases {
            assert_eq!(map_codex_turn_status(input), Some(expected));
        }
        assert_eq!(map_codex_turn_status("bogus"), None);

        let terminal_cases = [
            ("completed", "completed"),
            ("interrupted", "interrupted"),
            ("failed", "failed"),
            ("cancelled", "cancelled"),
            ("pending", "failed"),
            ("running", "failed"),
        ];
        for (input, expected) in terminal_cases {
            assert_eq!(provider_turn_status_to_terminal(input), Some(expected));
        }
        assert_eq!(provider_turn_status_to_terminal("bogus"), None);

        let item_cases = [
            (
                "inProgress",
                r#"{"node":"running","turnItem":"running","completed":false}"#,
            ),
            (
                "completed",
                r#"{"node":"completed","turnItem":"completed","completed":true}"#,
            ),
            (
                "failed",
                r#"{"node":"failed","turnItem":"failed","completed":true}"#,
            ),
            (
                "declined",
                r#"{"node":"cancelled","turnItem":"cancelled","completed":true}"#,
            ),
        ];
        for (input, expected) in item_cases {
            let status = codex_item_status(input).unwrap();
            assert_eq!(serde_json::to_string(&status).unwrap(), expected);
        }
        assert_eq!(codex_item_status("bogus"), None);

        let plan_cases = [
            ("completed", "completed"),
            ("inProgress", "running"),
            ("pending", "pending"),
        ];
        for (input, expected) in plan_cases {
            assert_eq!(codex_plan_step_status(input), Some(expected));
        }
        assert_eq!(codex_plan_step_status("bogus"), None);
    }

    #[test]
    fn background_command_detail_matches_node_utf16_slicing() {
        assert_eq!(
            codex_background_command_detail("npm test", Some(0), Some("ok\n\n")),
            "Background command completed (exit 0): npm test\n\nOutput tail:\nok"
        );
        assert_eq!(
            codex_background_command_detail("npm test", None, Some("   ")),
            "Background command completed: npm test"
        );
        assert_eq!(
            codex_background_command_detail("sleep 1", None, None),
            "Background command completed: sleep 1"
        );

        let long = "x".repeat(201);
        assert_eq!(
            codex_background_command_detail(&long, Some(-1), None),
            format!(
                "Background command completed (exit -1): {}...",
                "x".repeat(200)
            )
        );
        let exact = "x".repeat(200);
        assert_eq!(
            codex_background_command_detail(&exact, None, None),
            format!("Background command completed: {exact}")
        );

        let emoji_command = format!("{}😀tail", "a".repeat(199));
        let emoji_result = codex_background_command_detail(&emoji_command, None, None);
        assert_eq!(
            emoji_result,
            format!("Background command completed: {}...", "a".repeat(199))
        );
        assert_eq!(emoji_result.encode_utf16().count(), 232);

        let output = format!("😀{}  \n", "b".repeat(999));
        let first = codex_background_command_detail("c", None, Some(&output));
        assert_eq!(
            first,
            format!(
                "Background command completed: c\n\nOutput tail:\n...{}",
                "b".repeat(999)
            )
        );
        assert_eq!(first.encode_utf16().count(), 1048);
        let shifted_output = format!("z😀{}", "b".repeat(999));
        let second = codex_background_command_detail("c", None, Some(&shifted_output));
        assert_eq!(second, first);

        let kept_emoji = format!("y😀{}", "b".repeat(998));
        let result = codex_background_command_detail("c", None, Some(&kept_emoji));
        assert_eq!(
            result,
            format!(
                "Background command completed: c\n\nOutput tail:\n...😀{}",
                "b".repeat(998)
            )
        );
        assert_eq!(result.encode_utf16().count(), 1049);
        assert!(result.contains("...😀b"));
    }

    #[test]
    fn subagent_label_and_detail() {
        let titled = CodexSubagentText {
            id: "sub-1",
            status: "completed",
            title: Some("  T  "),
            prompt: "P",
            result: None,
        };
        assert_eq!(codex_native_subagent_label(&titled), Some("T".to_string()));

        let prompt_only = CodexSubagentText {
            id: "sub-1",
            status: "completed",
            title: Some("  "),
            prompt: " P ",
            result: None,
        };
        assert_eq!(
            codex_native_subagent_label(&prompt_only),
            Some("P".to_string())
        );

        let empty = CodexSubagentText {
            id: "sub-1",
            status: "completed",
            title: None,
            prompt: "",
            result: None,
        };
        assert_eq!(codex_native_subagent_label(&empty), None);

        let with_result = CodexSubagentText {
            id: "sub-1",
            status: "completed",
            title: Some("Review"),
            prompt: "",
            result: Some("LGTM"),
        };
        assert_eq!(
            codex_native_subagent_detail(&with_result),
            "Subagent completed: Review\n\nResult:\nLGTM"
        );

        let failed = CodexSubagentText {
            id: "sub-1",
            status: "failed",
            title: None,
            prompt: "",
            result: Some(""),
        };
        assert_eq!(
            codex_native_subagent_detail(&failed),
            "Subagent failed: sub-1"
        );

        let running = CodexSubagentText {
            id: "sub-1",
            status: "running",
            title: None,
            prompt: "Do x",
            result: None,
        };
        assert_eq!(
            codex_native_subagent_detail(&running),
            "Subagent running: Do x"
        );
    }

    #[test]
    fn text_helpers() {
        assert_eq!(trim_text(Some("  a ")), Some("a".to_string()));
        assert_eq!(trim_text(Some("   ")), None);
        assert_eq!(trim_text(None), None);
        assert_eq!(non_empty_text(Some(" "), "fb"), "fb");
        assert_eq!(non_empty_text(Some(" v "), "fb"), "v");
        assert_eq!(
            compact_strings(&[
                Some(" a "),
                Some("a"),
                None,
                Some(""),
                Some("b"),
                None,
                Some("  "),
                Some("b "),
            ]),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn web_search_pattern_cases() {
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w",
                "query": " q ", "action": null
            })),
            vec!["q".to_string()]
        );
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w", "query": "q"
            })),
            vec!["q".to_string()]
        );
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w", "query": "q",
                "action": {"type": "search", "query": "q", "queries": ["r", " q", "s"]}
            })),
            vec!["r".to_string(), "q".to_string(), "s".to_string()]
        );
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w", "query": "",
                "action": {"type": "search", "query": null, "queries": null}
            })),
            Vec::<String>::new()
        );
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w", "query": "q",
                "action": {"type": "openPage", "url": "https://a.b"}
            })),
            vec!["https://a.b".to_string(), "q".to_string()]
        );
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w", "query": "q",
                "action": {"type": "findInPage", "pattern": "p", "url": "https://a.b"}
            })),
            vec!["p".to_string(), "https://a.b".to_string(), "q".to_string()]
        );
        assert_eq!(
            web_search_patterns(&json!({
                "type": "webSearch", "id": "w", "query": "q",
                "action": {"type": "other"}
            })),
            vec!["q".to_string()]
        );
    }

    #[test]
    fn persistent_dynamic_tool() {
        assert!(is_persistent_codex_dynamic_tool(&json!({
            "arguments": {"persistent": true}
        })));
        for arguments in [
            json!({"persistent": "true"}),
            json!([true]),
            json!(null),
            json!({}),
        ] {
            assert!(!is_persistent_codex_dynamic_tool(&json!({
                "arguments": arguments
            })));
        }
    }

    #[test]
    fn native_item_ref() {
        assert_eq!(
            serde_json::to_string(&codex_native_item_ref("item_1")).unwrap(),
            r#"{"driver":"codex","nativeId":"item_1","strength":"strong"}"#
        );
    }
}
