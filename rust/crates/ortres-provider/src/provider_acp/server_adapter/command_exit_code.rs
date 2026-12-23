#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 1443–1716.

use ortres_shared::js_json;
use ortres_shared::js_text::{is_js_space, js_trim, js_trim_start};
use serde_json::{Map, Value, json};

use super::acp_mcp_call_launcher::text_from_unknown;
use super::node_status::AcpProjectedToolStatus;
use crate::acp_tool_call::AcpToolCallState;
use crate::antigravity_edit_patch::{format_patch, structured_patch_hunks};
use crate::claude_tool_input::ProviderRequestKind;
use crate::server_client_policy::unknown_record;

/// `commandExitCode`.
pub fn command_exit_code(value: Option<&Value>) -> Option<i64> {
    let record = value.and_then(unknown_record)?;
    ["exitCode", "exit_code", "code"]
        .into_iter()
        .find_map(|key| {
            record
                .get(key)?
                .as_f64()
                .filter(|number| number.fract() == 0.0)
                .map(|number| number as i64)
        })
}

/// Mid-stream Grok Bash re-reports carry exit_code 0 while still in progress; interrupted tools
/// must not retain that stale success code.
pub fn acp_projected_command_exit_code(
    status: AcpProjectedToolStatus,
    raw_output: Option<&Value>,
) -> Option<i64> {
    if !matches!(
        status,
        AcpProjectedToolStatus::Completed | AcpProjectedToolStatus::Failed
    ) {
        return None;
    }
    command_exit_code(raw_output)
}

fn trimmed_field<'a>(record: &'a Map<String, Value>, key: &str) -> &'a str {
    record.get(key).and_then(Value::as_str).map_or("", js_trim)
}

/// `structuredFileChanges`.
pub fn structured_file_changes(tool_call: &AcpToolCallState) -> Vec<Value> {
    let Some(content) = tool_call.data.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    content
        .iter()
        .filter_map(|entry| {
            let diff = unknown_record(entry)?;
            (diff.get("type")? == "diff").then_some(())?;
            diff.get("changes")?.as_array()
        })
        .flatten()
        .filter_map(|candidate| {
            let change = unknown_record(candidate)?;
            let operation = trimmed_field(change, "operation");
            let path = trimmed_field(change, "path");
            if operation.is_empty() || path.is_empty() {
                return None;
            }
            let mut result = Map::new();
            result.insert("operation".to_owned(), operation.into());
            result.insert("path".to_owned(), path.into());
            for key in ["oldPath", "fileType", "mimeType"] {
                let value = trimmed_field(change, key);
                if !value.is_empty() {
                    result.insert(key.to_owned(), value.into());
                }
            }
            Some(Value::Object(result))
        })
        .collect()
}

/// Bounds the diff search to protect the event loop; empty-sided diffs need no search.
pub const ACP_V1_DIFF_MAX_EDITS: usize = 1_000;

fn diff_records(content: &[Value]) -> impl Iterator<Item = &Map<String, Value>> {
    content
        .iter()
        .filter_map(unknown_record)
        .filter(|diff| diff.get("type").is_some_and(|kind| kind == "diff"))
}

fn patch_format(diff: &Map<String, Value>) -> Option<&str> {
    diff.get("patch")
        .and_then(unknown_record)?
        .get("format")?
        .as_str()
}

/// A `snippet` patch has no known location. Keep its recorded text, so no view numbers it from
/// line 1. Returns `{oldStr, newStr}`.
pub fn acp_tool_call_snippet_edit(content: Option<&Value>) -> Option<Value> {
    let mut diffs = diff_records(content?.as_array()?);
    let diff = diffs.next()?;
    if diffs.next().is_some() || patch_format(diff) != Some("snippet") {
        return None;
    }
    let old = diff.get("oldText")?.as_str()?;
    let new = diff.get("newText")?.as_str()?;
    Some(json!({"oldStr": old, "newStr": new}))
}

/// No preview when a flavor marked a diff `omitted` (too large) or `snippet` (line unknown); the
/// checkpoint diff shows it.
pub fn acp_tool_call_diff_unpreviewable(content: &[Value]) -> bool {
    content
        .iter()
        .filter_map(unknown_record)
        .any(|entry| matches!(patch_format(entry), Some("omitted" | "snippet")))
}

fn quoted(prefix: &str, path: &str) -> String {
    Value::String(format!("{prefix}/{path}")).to_string()
}

struct SectionPatch {
    text: String,
    path: Option<String>,
}

fn section_patch(diff: &Map<String, Value>) -> Option<SectionPatch> {
    let patch = diff.get("patch").and_then(unknown_record);
    if let Some(text) = patch.and_then(|patch| patch.get("text")?.as_str()) {
        let change = diff
            .get("changes")
            .and_then(Value::as_array)
            .filter(|changes| changes.len() == 1)
            .and_then(|changes| unknown_record(&changes[0]));
        let git_patch = patch
            .and_then(|patch| patch.get("format"))
            .is_some_and(|format| format == "git_patch");
        let field = |key: &str| change.and_then(|change| change.get(key)?.as_str());
        if git_patch
            && js_trim_start(text).starts_with("@@ ")
            && let Some(path) = field("path")
        {
            let old_path = field("oldPath").unwrap_or(path);
            let operation = field("operation");
            let before = if operation == Some("add") {
                "/dev/null".to_owned()
            } else {
                quoted("a", old_path)
            };
            let after = if operation == Some("delete") {
                "/dev/null".to_owned()
            } else {
                quoted("b", path)
            };
            return Some(SectionPatch {
                text: format!(
                    "diff --git {} {}\n--- {before}\n+++ {after}\n{}",
                    quoted("a", old_path),
                    quoted("b", path),
                    js_trim_start(text)
                ),
                path: None,
            });
        }
        return Some(SectionPatch {
            text: text.to_owned(),
            path: None,
        });
    }
    let path = diff.get("path")?.as_str()?;
    let new_text = diff.get("newText")?.as_str()?;
    let old_text = diff.get("oldText").and_then(Value::as_str);
    let max_edit_length = (old_text.is_some_and(|old| !old.is_empty()) && !new_text.is_empty())
        .then_some(ACP_V1_DIFF_MAX_EDITS);
    let hunks = structured_patch_hunks(old_text.unwrap_or(""), new_text, 3, max_edit_length)?;
    if hunks.is_empty() {
        return None;
    }
    let mut text = format_patch(path, &hunks);
    if old_text.is_none()
        && let Some((_, rest)) = text.split_once('\n')
    {
        text = format!("--- /dev/null\n{rest}");
    }
    Some(SectionPatch {
        text,
        path: Some(path.to_owned()),
    })
}

/// `/^diff --git /m`.
fn has_git_header_line(text: &str) -> bool {
    text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .any(|line| line.starts_with("diff --git "))
}

/// `acpToolCallDiffPatch`.
pub fn acp_tool_call_diff_patch(content: Option<&Value>) -> Option<String> {
    let content = content?.as_array()?;
    if acp_tool_call_diff_unpreviewable(content) {
        return None;
    }
    let patches: Vec<SectionPatch> = diff_records(content).filter_map(section_patch).collect();
    // Diff parsers split at Git headers once one exists, so every section then needs its own.
    let has_git_header = patches.iter().any(|patch| has_git_header_line(&patch.text));
    if patches.is_empty() {
        return None;
    }
    let sections: Vec<String> = patches
        .into_iter()
        .map(|SectionPatch { text, path }| match path {
            Some(path) if has_git_header => {
                format!(
                    "diff --git {} {}\n{text}",
                    quoted("a", &path),
                    quoted("b", &path)
                )
            }
            _ => text,
        })
        .collect();
    Some(sections.join("\n"))
}

/// `resolvedPathInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpResolvedPath {
    pub path: String,
    pub from_query: bool,
}

pub fn resolved_path_info(tool_call: &AcpToolCallState) -> Option<AcpResolvedPath> {
    let non_blank = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let found = |path, from_query| Some(AcpResolvedPath { path, from_query });
    if let Some(locations) = tool_call.data.get("locations").and_then(Value::as_array) {
        for location in locations {
            if let Some(path) = non_blank(location.get("path")) {
                return found(path, false);
            }
        }
    }
    let raw_input = tool_call.data.get("rawInput").and_then(unknown_record)?;
    for (keys, from_query) in [
        (&["path", "filePath", "file_path", "url"][..], false),
        (&["query", "pattern"][..], true),
    ] {
        if let Some(path) = keys.iter().find_map(|key| non_blank(raw_input.get(*key))) {
            return found(path, from_query);
        }
    }
    None
}

/// `pathFromToolCall`.
pub fn path_from_tool_call(tool_call: &AcpToolCallState) -> Option<String> {
    resolved_path_info(tool_call).map(|info| info.path)
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpBackendWebSearch {
    pub query: Option<String>,
    /// `OrchestrationV2WebSearchResult` values.
    pub results: Vec<Value>,
}

fn skip_space(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

/// The title pattern of `acpBackendWebSearch`, on a lowercased title.
fn is_web_search_title(title: &str) -> bool {
    let title = skip_space(title);
    if title.starts_with("web search") || title.starts_with("search the web") {
        return true;
    }
    let is_call = |text: &str| {
        ["web_search", "search_web"].into_iter().any(|name| {
            text.strip_prefix(name)
                .is_some_and(|rest| skip_space(rest).is_empty())
        })
    };
    let after_run = ["running", "run"].into_iter().any(|verb| {
        title
            .strip_prefix(verb)
            .is_some_and(|rest| rest.starts_with(is_js_space) && is_call(skip_space(rest)))
    });
    after_run || is_call(title)
}

/// The integer-like keys a JS object lists first.
fn array_index(key: &str) -> Option<u32> {
    key.parse::<u32>()
        .ok()
        .filter(|index| *index != u32::MAX && index.to_string() == key)
}

fn args_text(args: &Map<String, Value>) -> String {
    let mut entries: Vec<(&String, &Value)> = args.iter().collect();
    entries.sort_by_key(|(key, _)| array_index(key).map_or((true, 0), |index| (false, index)));
    entries
        .into_iter()
        .filter_map(|(key, value)| match value {
            Value::String(text) => Some(format!("{key}: {text}")),
            Value::Number(number) => {
                Some(format!("{key}: {}", js_json::number_text(number.as_f64()?)))
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The matches of `/https?:\/\/[^\s<>"]+/g`.
fn urls_in(text: &str) -> Vec<&str> {
    let mut urls = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("http") {
        let tail = &rest[start..];
        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|scheme| tail.starts_with(scheme));
        let end = tail
            .find(|c: char| is_js_space(c) || matches!(c, '<' | '>' | '"'))
            .unwrap_or(tail.len());
        match scheme {
            Some(scheme) if end > scheme.len() => {
                urls.push(&tail[..end]);
                rest = &tail[end..];
            }
            _ => rest = &tail[4..],
        }
    }
    urls
}

/// `acpBackendWebSearch`.
pub fn acp_backend_web_search(
    raw_input: Option<&Map<String, Value>>,
    raw_output: Option<&Value>,
    title: Option<&str>,
) -> Option<AcpBackendWebSearch> {
    let input_field = |key: &str| raw_input.and_then(|input| input.get(key));
    let variant = input_field("variant")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .unwrap_or_default();
    let output_record = raw_output.and_then(unknown_record);
    let action = output_record
        .and_then(|record| record.get("action"))
        .and_then(unknown_record);
    let is_web_search_variant = [
        "xsearch",
        "websearch",
        "web_search",
        "search_web",
        "web-search",
    ]
    .contains(&variant.as_str());
    if !is_web_search_variant
        && action
            .and_then(|action| action.get("type"))
            .is_none_or(|kind| kind != "search")
        && !is_web_search_title(&title.unwrap_or_default().to_lowercase())
    {
        return None;
    }
    let args = output_record
        .and_then(|record| record.get("input")?.as_str())
        .and_then(js_json::parse)
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        });
    let joined = Value::String(args.as_ref().map(args_text).unwrap_or_default());
    let query = [
        action.and_then(|action| action.get("query")),
        args.as_ref().and_then(|args| args.get("query")),
        input_field("query"),
        input_field("search_query"),
        input_field("q"),
        Some(&joined),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .map(js_trim)
    .find(|value| !value.is_empty())
    .map(str::to_owned);
    let mut urls: Vec<String> = Vec::new();
    let mut add = |url: String| {
        if !urls.contains(&url) {
            urls.push(url);
        }
    };
    let mut found = false;
    for source in action
        .and_then(|action| action.get("sources")?.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(url) = source.get("url").and_then(Value::as_str) {
            let url = js_trim(url);
            if !url.is_empty() {
                found = true;
                add(url.to_owned());
            }
        }
    }
    if !found && let Some(text) = raw_output.and_then(text_from_unknown) {
        for url in urls_in(&text) {
            add(trim_citation_url(url));
        }
    }
    Some(AcpBackendWebSearch {
        query,
        results: urls.into_iter().map(|url| json!({"url": url})).collect(),
    })
}

/// Prose citations end in punctuation or a closing bracket that is not part of the URL.
pub fn trim_citation_url(raw: &str) -> String {
    let mut url = raw;
    loop {
        let trimmed = url.trim_end_matches(['.', ',', ';', ':']);
        let pair = match trimmed.chars().next_back() {
            Some(')') => Some(('(', ')')),
            Some(']') => Some(('[', ']')),
            _ => None,
        };
        let count = |wanted: char| trimmed.chars().filter(|c| *c == wanted).count();
        match pair {
            Some((open, close)) if count(open) < count(close) => {
                url = &trimmed[..trimmed.len() - 1];
            }
            _ if trimmed == url => return url.to_owned(),
            _ => url = trimmed,
        }
    }
}

/// `providerRequestKind`.
pub fn provider_request_kind(kind: &str) -> ProviderRequestKind {
    match kind {
        "execute" => ProviderRequestKind::Command,
        "read" | "search" | "fetch" => ProviderRequestKind::FileRead,
        "edit" | "delete" | "move" => ProviderRequestKind::FileChange,
        _ => ProviderRequestKind::Command,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn patch(content: &Value) -> Option<String> {
        acp_tool_call_diff_patch(Some(content))
    }

    #[test]
    fn keeps_an_unplaced_snippet_as_recorded_text() {
        let snippet = json!({
            "type": "diff",
            "path": "/repo/a.ts",
            "oldText": "const target = 10;",
            "newText": "const target = 100;",
            "patch": {"format": "snippet", "text": "@@ -1,1 +1,1 @@ snippet, line unknown\n"},
        });
        let content = json!([snippet]);
        assert_eq!(patch(&content), None);
        // An omitted preview is not re-diffed from the bare snippets either.
        let mut omitted = snippet.clone();
        omitted["patch"] = json!({"format": "omitted"});
        assert_eq!(patch(&json!([omitted])), None);
        // A status block beside the snippet must not hide it.
        let status = json!({"type": "content", "content": {"type": "text", "text": "Edited."}});
        for blocks in [content, json!([status, snippet])] {
            assert_eq!(patch(&blocks), None);
            assert_eq!(
                acp_tool_call_snippet_edit(Some(&blocks)),
                Some(json!({"oldStr": "const target = 10;", "newStr": "const target = 100;"}))
            );
        }
        // Beside another diff, the snippet is neither a patch nor a placed edit.
        let other = json!({
            "type": "diff", "path": "/repo/b.ts", "oldText": "b\n", "newText": "B\n",
            "patch": {"text": "@@ -1 +1 @@\n-b\n+B\n"},
        });
        let two = json!([snippet, other]);
        assert_eq!(patch(&two), None);
        assert_eq!(acp_tool_call_snippet_edit(Some(&two)), None);
    }

    fn git_change(operation: &str, path: &str, text: &str) -> Value {
        json!({
            "type": "diff",
            "changes": [{"operation": operation, "path": path}],
            "patch": {"format": "git_patch", "text": text},
        })
    }

    #[test]
    fn builds_per_file_patches_from_hunks_and_recorded_text() {
        for operation in ["add", "delete"] {
            let text = if operation == "add" {
                "@@ -0,0 +1 @@\n+content\n"
            } else {
                "@@ -1 +0,0 @@\n-content\n"
            };
            let expected = [
                "diff --git \"a//repo/a.ts\" \"b//repo/a.ts\"",
                if operation == "add" {
                    "--- /dev/null"
                } else {
                    "--- \"a//repo/a.ts\""
                },
                if operation == "delete" {
                    "+++ /dev/null"
                } else {
                    "+++ \"b//repo/a.ts\""
                },
                text,
            ]
            .join("\n");
            assert_eq!(
                patch(&json!([git_change(operation, "/repo/a.ts", text)])),
                Some(expected)
            );
        }
        let recorded = json!([
            {"type": "diff", "path": "/repo/new.txt", "oldText": null, "newText": "hello\n"},
            {"type": "diff", "path": "/repo/a.ts", "oldText": "a\nb\nc\n", "newText": "a\nB\nc\n"},
            {"type": "diff", "path": "/repo/same.ts", "oldText": "x\n", "newText": "x\n"},
        ]);
        assert_eq!(
            patch(&recorded),
            Some(
                "--- /dev/null\n+++ /repo/new.txt\n@@ -0,0 +1,1 @@\n+hello\n\n--- /repo/a.ts\n+++ /repo/a.ts\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
                    .to_owned()
            )
        );
        let headed = json!([
            git_change("modify", "/repo/a.ts", "diff --git a/repo/a.ts b/repo/a.ts\n@@ -1 +1 @@\n-a\n+A\n"),
            git_change("modify", "/repo/b.ts", "diff --git a/repo/b.ts b/repo/b.ts\n@@ -1 +1 @@\n-b\n+B\n"),
            {"type": "diff", "path": "/repo/c.ts", "oldText": "c\n", "newText": "C\n"},
        ]);
        assert_eq!(
            patch(&headed),
            Some(
                [
                    "diff --git a/repo/a.ts b/repo/a.ts",
                    "@@ -1 +1 @@",
                    "-a",
                    "+A",
                    "",
                    "diff --git a/repo/b.ts b/repo/b.ts",
                    "@@ -1 +1 @@",
                    "-b",
                    "+B",
                    "",
                    "diff --git \"a//repo/c.ts\" \"b//repo/c.ts\"",
                    "--- /repo/c.ts",
                    "+++ /repo/c.ts",
                    "@@ -1,1 +1,1 @@",
                    "-c",
                    "+C",
                    "",
                ]
                .join("\n")
            )
        );
        let mixed = json!([
            {"type": "diff", "path": "/repo/new.txt", "oldText": null, "newText": "hello\n"},
            git_change("modify", "/repo/a.ts", "@@ -1 +1 @@\n-a\n+A\n"),
        ]);
        assert_eq!(
            patch(&mixed),
            Some(
                [
                    "diff --git \"a//repo/new.txt\" \"b//repo/new.txt\"",
                    "--- /dev/null",
                    "+++ /repo/new.txt",
                    "@@ -0,0 +1,1 @@",
                    "+hello",
                    "",
                    "diff --git \"a//repo/a.ts\" \"b//repo/a.ts\"",
                    "--- \"a//repo/a.ts\"",
                    "+++ \"b//repo/a.ts\"",
                    "@@ -1 +1 @@",
                    "-a",
                    "+A",
                    "",
                ]
                .join("\n")
            )
        );
    }

    #[test]
    fn offers_no_hunk_for_an_omitted_antigravity_preview() {
        let path_only = json!([{"type": "diff", "patch": {"format": "omitted"}}]);
        assert_eq!(patch(&path_only), None);
        let cut = json!([{"type": "diff", "path": "/repo/a.ts", "patch": {"format": "omitted"}}]);
        assert_eq!(patch(&cut), None);
        // A placed edit's hunk passes through as recorded.
        let hunk = "--- /repo/a.ts\n+++ /repo/a.ts\n@@ -10,1 +10,1 @@\n-const target = 10;\n+const target = 100;\n";
        let placed = json!([{"type": "diff", "path": "/repo/a.ts", "patch": {"text": hunk}}]);
        assert_eq!(patch(&placed).as_deref(), Some(hunk));
    }

    fn tool(data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "t".to_owned(),
            kind: None,
            title: None,
            status: None,
            command: None,
            detail: None,
            data: data.as_object().cloned().unwrap(),
        }
    }

    #[test]
    fn reads_exit_codes_and_file_changes() {
        let output = json!({"exit_code": 2});
        assert_eq!(
            command_exit_code(Some(&json!({"exitCode": 1.5, "code": 3}))),
            Some(3)
        );
        assert_eq!(command_exit_code(None), None);
        let projected = |status| acp_projected_command_exit_code(status, Some(&output));
        assert_eq!(projected(AcpProjectedToolStatus::Failed), Some(2));
        assert_eq!(projected(AcpProjectedToolStatus::Interrupted), None);
        let call = tool(json!({"content": [{"type": "diff", "changes": [
            {"operation": " add ", "path": "/a", "oldPath": " ", "mimeType": "text/x"},
            {"operation": "add"},
        ]}]}));
        assert_eq!(
            structured_file_changes(&call),
            vec![json!({"operation": "add", "path": "/a", "mimeType": "text/x"})]
        );
    }

    #[test]
    fn resolves_the_path_from_locations_then_input() {
        let located = tool(json!({"locations": [{"path": " "}, {"path": " /a "}]}));
        assert_eq!(path_from_tool_call(&located), Some("/a".to_owned()));
        let queried = tool(json!({"rawInput": {"pattern": "x"}}));
        assert_eq!(
            resolved_path_info(&queried),
            Some(AcpResolvedPath {
                path: "x".to_owned(),
                from_query: true
            })
        );
        assert_eq!(resolved_path_info(&tool(json!({}))), None);
    }

    #[test]
    fn recognizes_backend_web_searches() {
        let search = |title: &str| acp_backend_web_search(None, None, Some(title)).is_some();
        assert!(search("Web search: cats"));
        assert!(search(" Running web_search "));
        assert!(search("search_web"));
        assert!(!search("web_search the repo"));
        assert!(!search("Read file"));
        let input = json!({"variant": "XSearch"});
        let output = json!({
            "input": "{\"limit\":5,\"site\":\"x\"}",
            "text": "see https://a.test/x_(y)). and https://a.test/x_(y) http://",
        });
        assert_eq!(
            acp_backend_web_search(input.as_object(), Some(&output), None),
            Some(AcpBackendWebSearch {
                query: Some("limit: 5, site: x".to_owned()),
                results: vec![json!({"url": "https://a.test/x_(y)"})],
            })
        );
        let sourced = json!({"action": {"type": "search", "query": " q ", "sources": [
            {"url": "https://b.test"}, {"url": "https://b.test"},
        ]}});
        assert_eq!(
            acp_backend_web_search(None, Some(&sourced), None),
            Some(AcpBackendWebSearch {
                query: Some("q".to_owned()),
                results: vec![json!({"url": "https://b.test"})],
            })
        );
    }

    #[test]
    fn maps_tool_kinds_to_request_kinds() {
        assert_eq!(
            provider_request_kind("fetch"),
            ProviderRequestKind::FileRead
        );
        assert_eq!(
            provider_request_kind("move"),
            ProviderRequestKind::FileChange
        );
        assert_eq!(
            provider_request_kind("unknown"),
            ProviderRequestKind::Command
        );
    }
}
