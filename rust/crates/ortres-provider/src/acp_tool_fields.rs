use serde_json::{Map, Value};

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// One of "pending", "inProgress", "completed", "cancelled".
pub fn normalize_plan_step_status(raw: &Value) -> &'static str {
    match raw.as_str() {
        Some("completed") => "completed",
        Some("cancelled") => "cancelled",
        Some("in_progress") | Some("inProgress") => "inProgress",
        _ => "pending",
    }
}

/// One of "pending", "inProgress", "completed", "failed", or `fallback`.
pub fn normalize_tool_call_status(
    raw: &Value,
    fallback: Option<&'static str>,
) -> Option<&'static str> {
    match raw.as_str() {
        Some("pending") => Some("pending"),
        Some("in_progress") | Some("inProgress") => Some("inProgress"),
        Some("completed") => Some("completed"),
        Some("failed") | Some("cancelled") => Some("failed"),
        _ => fallback,
    }
}

pub fn normalize_command_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = js_trim(text);
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Array(items) => {
            let parts: Vec<&str> = items
                .iter()
                .filter_map(Value::as_str)
                .map(js_trim)
                .filter(|part| !part.is_empty())
                .collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        _ => None,
    }
}

pub fn extract_command_from_title(title: Option<&str>) -> Option<String> {
    let title = title.filter(|text| !text.is_empty())?;
    let bytes = title.as_bytes();
    let mut search_from = 0usize;
    loop {
        let relative = bytes
            .get(search_from..)?
            .iter()
            .position(|byte| *byte == b'`')?;
        let open = search_from + relative;
        let after_open = open + 1;
        if bytes.get(after_open) == Some(&b'`') {
            search_from = after_open;
            continue;
        }
        let close_relative = bytes
            .get(after_open..)?
            .iter()
            .position(|byte| *byte == b'`')?;
        let inner = title.get(after_open..after_open + close_relative)?;
        let trimmed = js_trim(inner);
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
}

pub fn extract_tool_call_command(
    raw_input: Option<&Value>,
    title: Option<&str>,
    kind: Option<&str>,
) -> Option<String> {
    if let Some(Value::Object(input)) = raw_input {
        if let Some(command) = input.get("command").and_then(normalize_command_value) {
            return Some(command);
        }
        let executable = input
            .get("executable")
            .and_then(Value::as_str)
            .map_or("", js_trim);
        let args = input.get("args").and_then(normalize_command_value);
        if !executable.is_empty() {
            if let Some(args) = args {
                return Some(format!("{executable} {args}"));
            }
            return Some(executable.to_owned());
        }
    }
    // Only execute tools may treat titles as commands.
    if kind != Some("execute") {
        return None;
    }
    extract_command_from_title(title)
}

pub fn file_path_from_tool_value(value: &Value) -> Option<String> {
    let trimmed = js_trim(value.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn push_path(seen: &mut std::collections::HashSet<String>, out: &mut Vec<Value>, value: &Value) {
    let Some(path) = file_path_from_tool_value(value) else {
        return;
    };
    if !seen.insert(path.clone()) {
        return;
    }
    let mut location = Map::new();
    location.insert("path".to_owned(), Value::String(path));
    out.push(Value::Object(location));
}

fn push_location(
    seen: &mut std::collections::HashSet<String>,
    out: &mut Vec<Value>,
    value: &Value,
) {
    let Value::Object(location) = value else {
        return;
    };
    let Some(path) = location.get("path").and_then(file_path_from_tool_value) else {
        return;
    };
    if !seen.insert(path.clone()) {
        return;
    }
    let mut cloned = location.clone();
    cloned.insert("path".to_owned(), Value::String(path));
    out.push(Value::Object(cloned));
}

/// Each argument is the field as sent: `None` when the key is absent, `Some(&Value::Null)` when it is null.
pub fn locations_from_tool_call_input(
    locations: Option<&Value>,
    content: Option<&Value>,
    raw_input: Option<&Value>,
    raw_output: Option<&Value>,
) -> Option<Vec<Value>> {
    if matches!(locations, Some(Value::Null))
        || matches!(locations, Some(Value::Array(items)) if items.is_empty())
    {
        return Some(Vec::new());
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    if let Some(Value::Array(entries)) = locations {
        for entry in entries {
            push_location(&mut seen, &mut out, entry);
        }
    }
    if let Some(Value::Array(entries)) = content {
        for entry in entries {
            if let Value::Object(entry_object) = entry
                && entry_object.get("type").and_then(Value::as_str) == Some("diff")
                && let Some(path) = entry_object.get("path")
            {
                push_path(&mut seen, &mut out, path);
            }
        }
    }
    for source in [raw_input, raw_output].into_iter().flatten() {
        if let Value::Object(object) = source {
            for key in ["path", "filePath", "file_path"] {
                if let Some(path) = object.get(key) {
                    push_path(&mut seen, &mut out, path);
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

pub fn normalize_tool_kind(kind: &Value) -> Option<String> {
    let trimmed = js_trim(kind.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn canonical_item_type_from_acp_tool_kind(kind: Option<&str>) -> &'static str {
    match kind {
        Some("read") => "dynamic_tool_call",
        Some("execute") => "command_execution",
        Some("edit") | Some("delete") | Some("move") => "file_change",
        Some("search") | Some("fetch") => "web_search",
        _ => "dynamic_tool_call",
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn normalizes_plan_step_status() {
        assert_eq!(
            normalize_plan_step_status(&json!("in_progress")),
            "inProgress"
        );
        assert_eq!(
            normalize_plan_step_status(&json!("inProgress")),
            "inProgress"
        );
        assert_eq!(normalize_plan_step_status(&json!("cancelled")), "cancelled");
        assert_eq!(normalize_plan_step_status(&json!("done")), "pending");
        assert_eq!(normalize_plan_step_status(&json!(3)), "pending");
    }

    #[test]
    fn normalizes_tool_call_status() {
        assert_eq!(
            normalize_tool_call_status(&json!("cancelled"), None),
            Some("failed")
        );
        assert_eq!(
            normalize_tool_call_status(&json!("in_progress"), None),
            Some("inProgress")
        );
        assert_eq!(
            normalize_tool_call_status(&json!("weird"), Some("completed")),
            Some("completed")
        );
        assert_eq!(normalize_tool_call_status(&Value::Null, None), None);
    }

    #[test]
    fn normalizes_command_values() {
        assert_eq!(
            normalize_command_value(&json!("  ls -la ")),
            Some("ls -la".to_owned())
        );
        assert_eq!(
            normalize_command_value(&json!(["git", " status ", "", 3])),
            Some("git status".to_owned())
        );
        assert_eq!(normalize_command_value(&json!(["  "])), None);
        assert_eq!(normalize_command_value(&json!({"a": 1})), None);
    }

    #[test]
    fn extracts_commands_from_titles() {
        assert_eq!(
            extract_command_from_title(Some("Run `pnpm test` now")),
            Some("pnpm test".to_owned())
        );
        assert_eq!(
            extract_command_from_title(Some("`` then `npm ci`")),
            Some("then".to_owned())
        );
        assert_eq!(
            extract_command_from_title(Some("a ``b``")),
            Some("b".to_owned())
        );
        assert_eq!(extract_command_from_title(Some("` `")), None);
        assert_eq!(extract_command_from_title(Some("no command")), None);
        assert_eq!(extract_command_from_title(None), None);
    }

    #[test]
    fn extracts_tool_call_commands() {
        assert_eq!(
            extract_tool_call_command(
                Some(&json!({"command": ["npm", "test"]})),
                None,
                Some("read")
            ),
            Some("npm test".to_owned())
        );
        assert_eq!(
            extract_tool_call_command(
                Some(&json!({"executable": " cargo ", "args": ["build", "--release"]})),
                None,
                None
            ),
            Some("cargo build --release".to_owned())
        );
        assert_eq!(
            extract_tool_call_command(Some(&json!({"executable": "make"})), None, None),
            Some("make".to_owned())
        );
        let raw = json!({"path": "a"});
        assert_eq!(
            extract_tool_call_command(Some(&raw), Some("Running `ls`"), Some("execute")),
            Some("ls".to_owned())
        );
        assert_eq!(
            extract_tool_call_command(Some(&raw), Some("Running `ls`"), Some("edit")),
            None
        );
    }

    #[test]
    fn collects_locations() {
        assert_eq!(
            locations_from_tool_call_input(Some(&Value::Null), None, None, None),
            Some(vec![])
        );
        assert_eq!(
            locations_from_tool_call_input(Some(&json!([])), None, None, None),
            Some(vec![])
        );
        let result = locations_from_tool_call_input(
            Some(&json!([
                {"path": " src/a.ts ", "line": 3},
                {"path": "src/a.ts"},
                {"path": ""}
            ])),
            Some(&json!([
                {"type": "diff", "path": "src/b.ts", "oldText": null, "newText": "x"},
                {"type": "content", "content": {"type": "text", "text": "hi"}}
            ])),
            Some(&json!({"file_path": "src/c.ts", "path": "src/b.ts"})),
            Some(&json!({"filePath": " src/d.ts "})),
        );
        assert_eq!(
            result,
            Some(vec![
                json!({"path": "src/a.ts", "line": 3}),
                json!({"path": "src/b.ts"}),
                json!({"path": "src/c.ts"}),
                json!({"path": "src/d.ts"}),
            ])
        );
        assert_eq!(
            serde_json::to_string(&result.unwrap()[0]).unwrap(),
            "{\"path\":\"src/a.ts\",\"line\":3}"
        );
        assert_eq!(locations_from_tool_call_input(None, None, None, None), None);
    }

    #[test]
    fn normalizes_kinds_and_canonical_item_types() {
        assert_eq!(
            normalize_tool_kind(&json!(" execute ")),
            Some("execute".to_owned())
        );
        assert_eq!(normalize_tool_kind(&json!("")), None);
        assert_eq!(
            canonical_item_type_from_acp_tool_kind(Some("move")),
            "file_change"
        );
        assert_eq!(
            canonical_item_type_from_acp_tool_kind(Some("fetch")),
            "web_search"
        );
        assert_eq!(
            canonical_item_type_from_acp_tool_kind(Some("think")),
            "dynamic_tool_call"
        );
        assert_eq!(
            canonical_item_type_from_acp_tool_kind(None),
            "dynamic_tool_call"
        );
    }
}
