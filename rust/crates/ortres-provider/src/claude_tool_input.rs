//! Claude Code tool classification, tool input fields and request summaries,
//! ported from `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`.

use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeToolItemType {
    CommandExecution,
    FileChange,
    DynamicTool,
    WebSearch,
}

impl ClaudeToolItemType {
    /// "command_execution", "file_change", "dynamic_tool", "web_search".
    pub fn as_str(self) -> &'static str {
        match self {
            ClaudeToolItemType::CommandExecution => "command_execution",
            ClaudeToolItemType::FileChange => "file_change",
            ClaudeToolItemType::DynamicTool => "dynamic_tool",
            ClaudeToolItemType::WebSearch => "web_search",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRequestKind {
    Command,
    FileRead,
    FileChange,
    McpElicitation,
    Permission,
}

impl ProviderRequestKind {
    /// "command", "file-read", "file-change", "mcp-elicitation", "permission".
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderRequestKind::Command => "command",
            ProviderRequestKind::FileRead => "file-read",
            ProviderRequestKind::FileChange => "file-change",
            ProviderRequestKind::McpElicitation => "mcp-elicitation",
            ProviderRequestKind::Permission => "permission",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeToolClassification {
    pub normalized_name: String,
    pub item_type: ClaudeToolItemType,
    pub request_kind: ProviderRequestKind,
}

/// `ClaudeNativeToolInput`: a JSON object (`Record`) or anything else.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeNativeToolInput {
    Record(Map<String, Value>),
    NonRecord(Value),
}

impl ClaudeNativeToolInput {
    /// `claudeNativeToolInputFromUnknown`.
    pub fn from_value(input: &Value) -> Self {
        match input {
            Value::Object(record) => ClaudeNativeToolInput::Record(record.clone()),
            other => ClaudeNativeToolInput::NonRecord(other.clone()),
        }
    }

    /// `claudeNativeToolInputValue`.
    pub fn value(&self) -> Value {
        match self {
            ClaudeNativeToolInput::Record(record) => Value::Object(record.clone()),
            ClaudeNativeToolInput::NonRecord(value) => value.clone(),
        }
    }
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

fn trim_js(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

pub fn normalized_claude_tool_name(tool_name: &str) -> String {
    tool_name
        .to_lowercase()
        .chars()
        .filter(|character| *character != '_' && *character != '-' && !is_js_whitespace(*character))
        .collect()
}

const CLAUDE_KNOWN_TOOL_CLASSIFICATIONS: &[(&str, ClaudeToolItemType, ProviderRequestKind)] = &[
    (
        "agent",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "bash",
        ClaudeToolItemType::CommandExecution,
        ProviderRequestKind::Command,
    ),
    (
        "edit",
        ClaudeToolItemType::FileChange,
        ProviderRequestKind::FileChange,
    ),
    (
        "glob",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::FileRead,
    ),
    (
        "grep",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::FileRead,
    ),
    (
        "ls",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::FileRead,
    ),
    (
        "monitor",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "multiedit",
        ClaudeToolItemType::FileChange,
        ProviderRequestKind::FileChange,
    ),
    (
        "notebookedit",
        ClaudeToolItemType::FileChange,
        ProviderRequestKind::FileChange,
    ),
    (
        "powershell",
        ClaudeToolItemType::CommandExecution,
        ProviderRequestKind::Command,
    ),
    (
        "read",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::FileRead,
    ),
    (
        "sendmessage",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "task",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "taskstop",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "todowrite",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "toolsearch",
        ClaudeToolItemType::DynamicTool,
        ProviderRequestKind::Command,
    ),
    (
        "webfetch",
        ClaudeToolItemType::WebSearch,
        ProviderRequestKind::Command,
    ),
    (
        "websearch",
        ClaudeToolItemType::WebSearch,
        ProviderRequestKind::Command,
    ),
    (
        "write",
        ClaudeToolItemType::FileChange,
        ProviderRequestKind::FileChange,
    ),
];

pub fn classify_claude_native_tool(tool_name: &str) -> ClaudeToolClassification {
    let normalized_name = normalized_claude_tool_name(tool_name);
    let known = CLAUDE_KNOWN_TOOL_CLASSIFICATIONS
        .iter()
        .find(|(name, _, _)| *name == normalized_name);
    let (item_type, request_kind) = match known {
        Some((_, item_type, request_kind)) => (*item_type, *request_kind),
        None => (
            ClaudeToolItemType::DynamicTool,
            ProviderRequestKind::Command,
        ),
    };
    ClaudeToolClassification {
        normalized_name,
        item_type,
        request_kind,
    }
}

pub fn provider_request_kind_from_claude_tool(tool_name: &str) -> ProviderRequestKind {
    classify_claude_native_tool(tool_name).request_kind
}

pub fn first_string_input_field(input: &ClaudeNativeToolInput, keys: &[&str]) -> Option<String> {
    let ClaudeNativeToolInput::Record(record) = input else {
        return None;
    };
    for key in keys {
        if let Some(Value::String(value)) = record.get(*key) {
            let trimmed = trim_js(value);
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn json_stringify_for_tool(value: &Value) -> String {
    if let Value::String(text) = value {
        return text.clone();
    }
    serde_json::to_string(value).unwrap_or_default()
}

pub fn command_input_from_claude_tool(tool_name: &str, input: &ClaudeNativeToolInput) -> String {
    match first_string_input_field(input, &["command", "cmd", "script"]) {
        Some(command) => command,
        None => format!("{tool_name}: {}", json_stringify_for_tool(&input.value())),
    }
}

pub fn file_name_from_claude_tool(tool_name: &str, input: &ClaudeNativeToolInput) -> String {
    match first_string_input_field(
        input,
        &["file_path", "notebook_path", "path", "filename", "fileName"],
    ) {
        Some(file_name) => file_name,
        None => format!("{tool_name} result"),
    }
}

pub fn without_trailing_high_surrogate(text: &str) -> &str {
    text
}

fn slice_utf16(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        end = index + character.len_utf8();
    }
    &text[..end]
}

fn slice400(text: &str, max_units: usize) -> &str {
    without_trailing_high_surrogate(slice_utf16(text, max_units))
}

pub fn summarize_claude_tool_request(tool_name: &str, input: &ClaudeNativeToolInput) -> String {
    if let Some(command) = first_string_input_field(input, &["command", "cmd", "script"]) {
        return format!("{tool_name}: {}", slice400(&command, 400));
    }
    if let Some(path) =
        first_string_input_field(input, &["file_path", "path", "filename", "fileName"])
    {
        return format!("{tool_name}: {}", slice400(&path, 400));
    }
    let serialized = json_stringify_for_tool(&input.value());
    if serialized.encode_utf16().count() <= 400 {
        format!("{tool_name}: {serialized}")
    } else {
        format!("{tool_name}: {}...", slice400(&serialized, 397))
    }
}

pub fn is_claude_prompt_uuid(value: &str) -> bool {
    let mut count = 0;
    for part in value.split('-') {
        if part.is_empty() {
            return false;
        }
        count += 1;
    }
    count == 5
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn input(value: Value) -> ClaudeNativeToolInput {
        ClaudeNativeToolInput::from_value(&value)
    }

    #[test]
    fn classifies_known_and_unknown_tools() {
        let cases = [
            (
                "Bash",
                "bash",
                ClaudeToolItemType::CommandExecution,
                ProviderRequestKind::Command,
            ),
            (
                "PowerShell",
                "powershell",
                ClaudeToolItemType::CommandExecution,
                ProviderRequestKind::Command,
            ),
            (
                "Multi_Edit",
                "multiedit",
                ClaudeToolItemType::FileChange,
                ProviderRequestKind::FileChange,
            ),
            (
                "Notebook-Edit",
                "notebookedit",
                ClaudeToolItemType::FileChange,
                ProviderRequestKind::FileChange,
            ),
            (
                "Web Fetch",
                "webfetch",
                ClaudeToolItemType::WebSearch,
                ProviderRequestKind::Command,
            ),
            (
                "TodoWrite",
                "todowrite",
                ClaudeToolItemType::DynamicTool,
                ProviderRequestKind::Command,
            ),
            (
                "mcp__t3-code__thread_list",
                "mcpt3codethreadlist",
                ClaudeToolItemType::DynamicTool,
                ProviderRequestKind::Command,
            ),
            (
                "Glob",
                "glob",
                ClaudeToolItemType::DynamicTool,
                ProviderRequestKind::FileRead,
            ),
            (
                "LS",
                "ls",
                ClaudeToolItemType::DynamicTool,
                ProviderRequestKind::FileRead,
            ),
            (
                "Write",
                "write",
                ClaudeToolItemType::FileChange,
                ProviderRequestKind::FileChange,
            ),
            (
                "Skill",
                "skill",
                ClaudeToolItemType::DynamicTool,
                ProviderRequestKind::Command,
            ),
            (
                "",
                "",
                ClaudeToolItemType::DynamicTool,
                ProviderRequestKind::Command,
            ),
        ];
        for (name, normalized, item_type, request_kind) in cases {
            assert_eq!(normalized_claude_tool_name(name), normalized);
            assert_eq!(
                classify_claude_native_tool(name),
                ClaudeToolClassification {
                    normalized_name: normalized.to_string(),
                    item_type,
                    request_kind,
                }
            );
            assert_eq!(provider_request_kind_from_claude_tool(name), request_kind);
        }
    }

    #[test]
    fn keeps_json_objects_as_records_and_everything_else_as_non_records() {
        let record = input(json!({ "a": 1 }));
        assert!(matches!(record, ClaudeNativeToolInput::Record(_)));
        assert_eq!(record.value(), json!({ "a": 1 }));
        for value in [json!([1, 2]), json!(null), json!("s"), json!(3)] {
            let parsed = input(value.clone());
            assert!(matches!(parsed, ClaudeNativeToolInput::NonRecord(_)));
            assert_eq!(parsed.value(), value);
        }
    }

    #[test]
    fn extracts_command_input_or_falls_back_to_the_serialized_input() {
        assert_eq!(
            command_input_from_claude_tool("Bash", &input(json!({ "command": "  ls -la  " }))),
            "ls -la"
        );
        assert_eq!(
            command_input_from_claude_tool(
                "Bash",
                &input(json!({ "command": "  ", "cmd": "pwd" }))
            ),
            "pwd"
        );
        assert_eq!(
            command_input_from_claude_tool(
                "Run",
                &input(json!({ "script": "echo hi", "command": 5 }))
            ),
            "echo hi"
        );
        assert_eq!(
            command_input_from_claude_tool("Mystery", &input(json!({ "a": 1, "b": [true, null] }))),
            r#"Mystery: {"a":1,"b":[true,null]}"#
        );
        assert_eq!(
            command_input_from_claude_tool("Mystery", &input(json!("raw text"))),
            "Mystery: raw text"
        );
        assert_eq!(
            command_input_from_claude_tool("Mystery", &input(json!([1, "x"]))),
            r#"Mystery: [1,"x"]"#
        );
        assert_eq!(
            command_input_from_claude_tool("Mystery", &input(json!(null))),
            "Mystery: null"
        );
    }

    #[test]
    fn extracts_file_names_or_falls_back_to_a_result_label() {
        assert_eq!(
            file_name_from_claude_tool("Edit", &input(json!({ "file_path": " /a/b.ts " }))),
            "/a/b.ts"
        );
        assert_eq!(
            file_name_from_claude_tool(
                "NotebookEdit",
                &input(json!({ "notebook_path": "n.ipynb", "path": "p" }))
            ),
            "n.ipynb"
        );
        assert_eq!(
            file_name_from_claude_tool("Write", &input(json!({ "fileName": "f.txt" }))),
            "f.txt"
        );
        assert_eq!(
            file_name_from_claude_tool("Write", &input(json!({}))),
            "Write result"
        );
        assert_eq!(
            file_name_from_claude_tool("Write", &input(json!([{ "file_path": "x" }]))),
            "Write result"
        );
    }

    #[test]
    fn summarizes_requests_and_truncates_by_utf16_units() {
        assert_eq!(
            summarize_claude_tool_request("Bash", &input(json!({ "command": "npm test" }))),
            "Bash: npm test"
        );
        let long_command = format!("{}😀tail", "a".repeat(399));
        assert_eq!(
            summarize_claude_tool_request("Bash", &input(json!({ "command": long_command }))),
            format!("Bash: {}", "a".repeat(399))
        );
        let long_path = format!("{}😀😀", "p".repeat(398));
        assert_eq!(
            summarize_claude_tool_request("Read", &input(json!({ "file_path": long_path }))),
            format!("Read: {}😀", "p".repeat(398))
        );
        assert_eq!(
            summarize_claude_tool_request(
                "Read",
                &input(json!({ "path": "src/x.ts", "command": "  " }))
            ),
            "Read: src/x.ts"
        );
        assert_eq!(
            summarize_claude_tool_request("Tool", &input(json!({ "k": "v".repeat(500) }))),
            format!("Tool: {{\"k\":\"{}...", "v".repeat(391))
        );
        assert_eq!(
            summarize_claude_tool_request(
                "Tool",
                &input(json!({ "k": format!("{}😀zz", "v".repeat(386)) }))
            ),
            format!("Tool: {{\"k\":\"{}😀zz\"}}", "v".repeat(386))
        );
        assert_eq!(
            summarize_claude_tool_request("Tool", &input(json!({ "k": "w".repeat(392) }))),
            format!("Tool: {{\"k\":\"{}\"}}", "w".repeat(392))
        );
        assert_eq!(
            summarize_claude_tool_request("Tool", &input(json!("str"))),
            "Tool: str"
        );
        assert_eq!(
            summarize_claude_tool_request("Tool", &input(json!(null))),
            "Tool: null"
        );
    }

    #[test]
    fn recognizes_prompt_uuids() {
        assert!(is_claude_prompt_uuid("a-b-c-d-e"));
        assert!(is_claude_prompt_uuid(
            "123e4567-e89b-12d3-a456-426614174000"
        ));
        for value in ["a-b-c-d", "a--b-c-d-e", "a-b-c-d-e-f", "-a-b-c-d"] {
            assert!(!is_claude_prompt_uuid(value));
        }
    }
}
