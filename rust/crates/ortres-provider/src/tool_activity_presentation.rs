use crate::tool_activity::{
    as_trimmed_string, collect_tool_file_paths, extract_tool_command, is_js_whitespace, js_trim,
    strip_trailing_exit_code,
};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolActivityAction {
    Command,
    Read,
    FileChange,
    Search,
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct ClassifyToolActivityInput<'a> {
    /// A `ToolLifecycleItemType` string such as "command_execution", or any other string.
    pub item_type: Option<&'a str>,
    pub request_kind: Option<&'a str>,
    /// Accepted like the TS input, but not read.
    pub title: Option<&'a str>,
    pub data: Option<&'a Map<String, Value>>,
}

fn trimmed_str(value: Option<&str>) -> Option<String> {
    let value = value?;
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn trimmed_lower(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_lowercase())
    }
}

fn tool_name_token(value: Option<&str>) -> Option<String> {
    let trimmed = trimmed_str(value)?;
    if trimmed.contains("__") || trimmed.contains('.') || trimmed.contains('/') {
        return None;
    }
    Some(
        trimmed
            .chars()
            .filter(|ch| *ch != '_' && *ch != '-' && !is_js_whitespace(*ch))
            .collect::<String>()
            .to_lowercase(),
    )
}

pub fn classify_tool_activity(input: &ClassifyToolActivityInput) -> ToolActivityAction {
    let request_kind = input.request_kind.and_then(trimmed_lower);
    let kind = input
        .data
        .and_then(|data| data.get("kind"))
        .and_then(Value::as_str)
        .and_then(trimmed_lower);
    let tool_value =
        as_trimmed_string(input.data.and_then(|data| data.get("toolName"))).or_else(|| {
            let item = input.data.and_then(|data| data.get("item"))?.as_object()?;
            as_trimmed_string(item.get("tool"))
        });
    let tool_name = tool_name_token(tool_value.as_deref());

    if matches!(input.item_type, Some("command_execution")) {
        return ToolActivityAction::Command;
    }
    if matches!(input.item_type, Some("image_view")) {
        return ToolActivityAction::Read;
    }
    if matches!(input.item_type, Some("file_change")) {
        return ToolActivityAction::FileChange;
    }
    if matches!(input.item_type, Some("web_search")) {
        return ToolActivityAction::Search;
    }
    if request_kind.as_deref() == Some("command") || kind.as_deref() == Some("execute") {
        return ToolActivityAction::Command;
    }
    if request_kind.as_deref() == Some("file-change")
        || matches!(kind.as_deref(), Some("edit" | "move" | "delete" | "write"))
    {
        return ToolActivityAction::FileChange;
    }
    if kind.as_deref() == Some("search")
        || matches!(
            tool_name.as_deref(),
            Some("find" | "grep" | "glob" | "rg" | "ls")
        )
    {
        return ToolActivityAction::Search;
    }
    if request_kind.as_deref() == Some("file-read") || kind.as_deref() == Some("read") {
        return ToolActivityAction::Read;
    }
    if matches!(tool_name.as_deref(), Some("terminal" | "bash" | "shell")) {
        return ToolActivityAction::Command;
    }
    if matches!(tool_name.as_deref(), Some("read" | "readfile")) {
        return ToolActivityAction::Read;
    }
    ToolActivityAction::Other
}

pub const SEARCH_QUERY_KEYS: [&str; 6] =
    ["pattern", "query", "searchTerm", "regex", "grep", "needle"];
pub const SEARCH_GLOB_KEYS: [&str; 6] = [
    "glob",
    "globPattern",
    "glob_pattern",
    "include",
    "filePattern",
    "file_pattern",
];
pub const SEARCH_TARGET_KEYS: [&str; 6] = [
    "path",
    "target_directory",
    "targetDirectory",
    "directory",
    "cwd",
    "root",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchToolLabelParts {
    pub query: Option<String>,
    pub glob: Option<String>,
    pub target: Option<String>,
}

fn first_input_string(record: Option<&Map<String, Value>>, keys: &[&str]) -> Option<String> {
    let record = record?;
    for key in keys {
        if let Some(value) = as_trimmed_string(record.get(*key)) {
            return Some(value);
        }
    }
    None
}

fn search_input_record(data: Option<&Map<String, Value>>) -> Option<&Map<String, Value>> {
    let data = data?;
    let item = data.get("item").and_then(Value::as_object);
    let candidates = [
        data.get("rawInput"),
        data.get("input"),
        item.and_then(|item| item.get("input")),
    ];
    for candidate in candidates {
        if let Some(record) = candidate.and_then(Value::as_object)
            && !record.is_empty()
        {
            return Some(record);
        }
    }
    Some(data)
}

fn search_target_name(value: &str) -> Option<String> {
    value
        .split(['\\', '/'])
        .rev()
        .find(|part| !part.is_empty() && *part != ".")
        .map(str::to_owned)
}

pub fn search_tool_label_parts(data: Option<&Map<String, Value>>) -> SearchToolLabelParts {
    let input = search_input_record(data);
    SearchToolLabelParts {
        query: first_input_string(input, &SEARCH_QUERY_KEYS),
        glob: first_input_string(input, &SEARCH_GLOB_KEYS),
        target: first_input_string(input, &SEARCH_TARGET_KEYS)
            .and_then(|value| search_target_name(&value)),
    }
}

pub fn format_search_tool_label(data: Option<&Map<String, Value>>) -> Option<String> {
    let parts = search_tool_label_parts(data);
    match (&parts.query, &parts.glob, &parts.target) {
        (Some(query), _, Some(target)) => Some(format!("Searched {query} in {target}")),
        (_, Some(glob), Some(target)) => Some(format!("Searched files {glob} in {target}")),
        (_, Some(glob), None) => Some(format!("Searched files {glob}")),
        (Some(query), None, None) => Some(format!("Searched {query}")),
        (None, None, Some(target)) => Some(format!("Searched in {target}")),
        _ => None,
    }
}

pub fn format_read_tool_label(path: &str, extra_count: usize) -> String {
    let trimmed = js_trim(path);
    let suffix = if extra_count > 0 {
        format!(" +{extra_count} more")
    } else {
        String::new()
    };
    if trimmed.is_empty() {
        format!("Read file{suffix}")
    } else {
        format!("Read {trimmed}{suffix}")
    }
}

#[derive(Debug, Clone, Default)]
pub struct ToolActivityPresentationInput<'a> {
    pub item_type: Option<&'a str>,
    pub title: Option<&'a str>,
    pub detail: Option<&'a str>,
    /// Any JSON value; only an object is read.
    pub data: Option<&'a Value>,
    pub fallback_summary: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivityPresentation {
    pub summary: String,
    pub detail: Option<String>,
}

fn normalize_equivalent_value(value: Option<&str>) -> Option<String> {
    let trimmed = trimmed_str(value)?;
    let mut collapsed = String::with_capacity(trimmed.len());
    let mut in_space = false;
    for ch in trimmed.chars() {
        if is_js_whitespace(ch) {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    let lower = collapsed.to_ascii_lowercase();
    for suffix in [" complete", " completed", " started"] {
        if lower.ends_with(suffix) {
            let new_len = collapsed.len() - suffix.len();
            collapsed.truncate(new_len);
            break;
        }
    }
    let trimmed = js_trim(&collapsed);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn is_equivalent(left: Option<&str>, right: Option<&str>) -> bool {
    match (
        normalize_equivalent_value(left),
        normalize_equivalent_value(right),
    ) {
        (Some(left), Some(right)) => left.to_lowercase() == right.to_lowercase(),
        _ => false,
    }
}

fn extract_primary_path(data: Option<&Map<String, Value>>) -> Option<String> {
    let value = match data {
        Some(map) => Value::Object(map.clone()),
        None => Value::Null,
    };
    collect_tool_file_paths(&value).into_iter().next()
}

pub fn derive_tool_activity_presentation(
    input: &ToolActivityPresentationInput,
) -> ToolActivityPresentation {
    let title = trimmed_str(input.title);
    let detail_raw = trimmed_str(input.detail);
    let detail = strip_trailing_exit_code(detail_raw.as_deref());
    let fallback = trimmed_str(input.fallback_summary).unwrap_or_else(|| "Tool".to_owned());
    let data = input.data.and_then(Value::as_object);
    let command = extract_tool_command(data, title.as_deref());
    let primary_path = extract_primary_path(data);
    let action = classify_tool_activity(&ClassifyToolActivityInput {
        item_type: input.item_type,
        request_kind: None,
        title: title.as_deref(),
        data,
    });

    match action {
        ToolActivityAction::Command => ToolActivityPresentation {
            summary: "Ran command".to_owned(),
            detail: command,
        },
        ToolActivityAction::Read => match primary_path {
            Some(path) => ToolActivityPresentation {
                summary: format_read_tool_label(&path, 0),
                detail: None,
            },
            None => ToolActivityPresentation {
                summary: "Read file".to_owned(),
                detail: None,
            },
        },
        ToolActivityAction::FileChange => ToolActivityPresentation {
            summary: "Changed files".to_owned(),
            detail: primary_path,
        },
        ToolActivityAction::Search => ToolActivityPresentation {
            summary: format_search_tool_label(data).unwrap_or_else(|| "Searched files".to_owned()),
            detail: None,
        },
        ToolActivityAction::Other => {
            let summary = title.clone().unwrap_or_else(|| fallback.clone());
            match detail {
                Some(detail)
                    if !is_equivalent(Some(&detail), title.as_deref())
                        && !is_equivalent(Some(&detail), Some(&fallback)) =>
                {
                    ToolActivityPresentation {
                        summary,
                        detail: Some(detail),
                    }
                }
                _ => ToolActivityPresentation {
                    summary,
                    detail: None,
                },
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn classify_action(
        item_type: Option<&str>,
        request_kind: Option<&str>,
        title: Option<&str>,
        data: Option<&Value>,
    ) -> ToolActivityAction {
        classify_tool_activity(&ClassifyToolActivityInput {
            item_type,
            request_kind,
            title,
            data: data.and_then(Value::as_object),
        })
    }

    #[test]
    fn classify_cases() {
        use ToolActivityAction::*;

        assert_eq!(
            classify_action(None, None, None, Some(&json!({"kind": "read"}))),
            Read
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"toolName": "Grep"}))),
            Search
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"toolName": "Read"}))),
            Read
        );
        for tool_name in ["github.read_file", "mongodb.find", "mcp__github__read_file"] {
            assert_eq!(
                classify_action(None, None, None, Some(&json!({"toolName": tool_name}))),
                Other,
                "{tool_name}"
            );
        }
        assert_eq!(
            classify_action(None, None, Some("Find"), Some(&json!({}))),
            Other
        );
        for tool_name in ["Glob", "LS"] {
            assert_eq!(
                classify_action(
                    None,
                    Some("file-read"),
                    None,
                    Some(&json!({"toolName": tool_name}))
                ),
                Search,
                "{tool_name}"
            );
        }
        assert_eq!(
            classify_action(
                None,
                Some("file-read"),
                None,
                Some(&json!({"toolName": "Read"}))
            ),
            Read
        );
        assert_eq!(
            classify_action(
                Some("command_execution"),
                None,
                None,
                Some(&json!({"kind": "read"}))
            ),
            Command
        );
        assert_eq!(classify_action(Some("image_view"), None, None, None), Read);
        assert_eq!(
            classify_action(Some("file_change"), None, None, None),
            FileChange
        );
        assert_eq!(
            classify_action(Some("web_search"), None, None, None),
            Search
        );
        assert_eq!(
            classify_action(
                Some("dynamic_tool_call"),
                None,
                None,
                Some(&json!({"kind": " EXECUTE "}))
            ),
            Command
        );
        assert_eq!(
            classify_action(None, Some(" Command "), None, None),
            Command
        );
        assert_eq!(
            classify_action(None, Some("file-change"), None, None),
            FileChange
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"kind": "write"}))),
            FileChange
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"kind": "search"}))),
            Search
        );
        for tool_name in ["read_file", "Read File"] {
            assert_eq!(
                classify_action(None, None, None, Some(&json!({"toolName": tool_name}))),
                Read,
                "{tool_name}"
            );
        }
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"toolName": "run-shell"}))),
            Other
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"toolName": "Bash"}))),
            Command
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"item": {"tool": "rg"}}))),
            Search
        );
        assert_eq!(
            classify_action(
                None,
                None,
                None,
                Some(&json!({"toolName": "  ", "item": {"tool": "terminal"}}))
            ),
            Command
        );
        assert_eq!(
            classify_action(None, None, None, Some(&json!({"toolName": "a/b"}))),
            Other
        );
        assert_eq!(classify_action(None, None, None, None), Other);
    }

    #[test]
    fn search_labels() {
        let cases: [(&str, Option<&str>); 8] = [
            (
                r#"{"rawInput":{"pattern":"foo","path":"src/lib/"}}"#,
                Some("Searched foo in lib"),
            ),
            (
                r#"{"input":{"glob":"*.ts","cwd":"C:\\repo\\app"}}"#,
                Some("Searched files *.ts in app"),
            ),
            (
                r#"{"item":{"input":{"include":"*.md"}}}"#,
                Some("Searched files *.md"),
            ),
            (r#"{"rawInput":{},"query":"bar"}"#, Some("Searched bar")),
            (r#"{"rawInput":{"directory":"./"}}"#, None),
            (r#"{"rawInput":{"root":"a/./b/."}}"#, Some("Searched in b")),
            ("{}", None),
            (
                r#"{"rawInput":{"query":" ","regex":"x+","target_directory":"/"}}"#,
                Some("Searched x+"),
            ),
        ];
        for (json_text, expected) in cases {
            let data: Value = serde_json::from_str(json_text).unwrap();
            assert_eq!(
                format_search_tool_label(data.as_object()).as_deref(),
                expected,
                "{json_text}"
            );
        }
        assert_eq!(format_search_tool_label(None), None);

        let data: Value =
            serde_json::from_str(r#"{"rawInput":{"pattern":"p","glob":"g","path":"a/b"}}"#)
                .unwrap();
        assert_eq!(
            search_tool_label_parts(data.as_object()),
            SearchToolLabelParts {
                query: Some("p".to_owned()),
                glob: Some("g".to_owned()),
                target: Some("b".to_owned()),
            }
        );
    }

    #[test]
    fn read_labels() {
        assert_eq!(format_read_tool_label("  ", 2), "Read file +2 more");
        assert_eq!(format_read_tool_label(" a.ts ", 0), "Read a.ts");
    }

    #[test]
    fn presentation_cases() {
        let cases = [
            (
                Some("command_execution"),
                Some("Terminal"),
                Some("bun test"),
                Some(json!({"rawInput": {"executable": "bun", "args": ["run", "typecheck"]}})),
                None,
                "Ran command",
                Some("bun run typecheck"),
            ),
            (
                Some("command_execution"),
                None,
                None,
                Some(json!({})),
                None,
                "Ran command",
                None,
            ),
            (
                Some("dynamic_tool_call"),
                Some("Run `ls -la`"),
                None,
                Some(json!({"kind": "execute"})),
                None,
                "Ran command",
                Some("ls -la"),
            ),
            (
                Some("dynamic_tool_call"),
                None,
                None,
                Some(json!({"kind": "read", "locations": [{"path": "src/a.ts"}]})),
                None,
                "Read src/a.ts",
                None,
            ),
            (
                Some("dynamic_tool_call"),
                None,
                None,
                Some(json!({"kind": "read"})),
                None,
                "Read file",
                None,
            ),
            (
                Some("file_change"),
                None,
                None,
                Some(json!({"rawInput": {"file_path": "x.ts"}})),
                None,
                "Changed files",
                Some("x.ts"),
            ),
            (
                Some("file_change"),
                None,
                None,
                None,
                None,
                "Changed files",
                None,
            ),
            (
                Some("web_search"),
                None,
                None,
                Some(json!({"rawInput": {"pattern": "foo"}})),
                None,
                "Searched foo",
                None,
            ),
            (
                Some("web_search"),
                None,
                None,
                Some(json!({})),
                None,
                "Searched files",
                None,
            ),
            (
                Some("dynamic_tool_call"),
                Some("Fetch docs"),
                Some("https://x  <exited with exit code 0>"),
                Some(json!({})),
                None,
                "Fetch docs",
                Some("https://x"),
            ),
            (
                Some("dynamic_tool_call"),
                Some("Fetch docs"),
                Some("fetch   docs  Completed"),
                Some(json!({})),
                None,
                "Fetch docs",
                None,
            ),
            (
                Some("dynamic_tool_call"),
                None,
                Some("Tool started"),
                Some(json!({})),
                Some("Tool"),
                "Tool",
                None,
            ),
            (
                Some("dynamic_tool_call"),
                None,
                Some("<EXITED WITH EXIT CODE 12>"),
                Some(json!({})),
                None,
                "Tool",
                None,
            ),
            (
                Some("dynamic_tool_call"),
                Some("  "),
                Some("out\n\n<exited with exit code 1>\n"),
                None,
                Some("  "),
                "Tool",
                Some("out"),
            ),
            (
                None,
                None,
                Some("a <exited with exit code 1> <exited with exit code 2>"),
                None,
                None,
                "Tool",
                Some("a <exited with exit code 1>"),
            ),
            (None, Some("T"), Some("t"), None, None, "T", None),
            (
                None,
                Some("Build"),
                Some("build  started"),
                None,
                None,
                "Build",
                None,
            ),
            (
                None,
                Some("Build"),
                Some("rebuild"),
                None,
                None,
                "Build",
                Some("rebuild"),
            ),
            (
                Some("dynamic_tool_call"),
                Some("x"),
                None,
                Some(json!({"command": ["git", "status"], "item": {"command": "  "}})),
                None,
                "x",
                None,
            ),
            (
                Some("command_execution"),
                None,
                None,
                Some(json!({"item": {"result": {"command": "r"}, "input": {"command": "i"}}})),
                None,
                "Ran command",
                Some("i"),
            ),
        ];
        for (item_type, title, detail, data, fallback, expected_summary, expected_detail) in cases {
            let input = ToolActivityPresentationInput {
                item_type,
                title,
                detail,
                data: data.as_ref(),
                fallback_summary: fallback,
            };
            assert_eq!(
                derive_tool_activity_presentation(&input),
                ToolActivityPresentation {
                    summary: expected_summary.to_owned(),
                    detail: expected_detail.map(str::to_owned),
                },
                "{item_type:?} {title:?} {detail:?}"
            );
        }
    }
}
