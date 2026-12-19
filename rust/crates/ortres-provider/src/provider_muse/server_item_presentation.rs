#![allow(dead_code)]
//! `itemPresentation.ts` from `packages/provider-muse/src/server/itemPresentation.ts`.
//!
//! `MuseItem` and the `OrchestrationV2TurnItem` fields in `MuseToolPresentation` are
//! taken as `serde_json::Value` because the generated contract types are not in
//! `ortres-types` yet (see QUESTIONS in the port report).

use serde_json::{Map, Value, json};

/// JavaScript whitespace for `String.prototype.trim`.
fn js_is_space(character: char) -> bool {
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

fn js_trim(value: &str) -> &str {
    value.trim_matches(js_is_space)
}

fn matches_any_case_insensitive(value: &str, needles: &[&str]) -> bool {
    let lower = value.to_lowercase();
    needles.iter().any(|needle| lower.contains(needle))
}

/// `decodeToolArgs`: `Schema.decodeUnknownSync(fromJsonString(Record(String, Unknown)))`.
fn decode_tool_args(args: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(args) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

struct WebSearchResult {
    url: Option<String>,
    title: Option<String>,
    snippet: Option<String>,
}

fn optional_string(record: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match record.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

/// `decodeWebSearchOutput`: `Schema.decodeUnknownOption(fromJsonString(Struct(...)))`.
fn decode_web_search_output(text: &str) -> Option<Vec<WebSearchResult>> {
    let parsed = serde_json::from_str::<Value>(text).ok()?;
    let record = parsed.as_object()?;
    let results = record.get("results")?.as_array()?;
    let mut decoded = Vec::with_capacity(results.len());
    for result in results {
        let result = result.as_object()?;
        decoded.push(WebSearchResult {
            url: optional_string(result, "url")?,
            title: optional_string(result, "title")?,
            snippet: optional_string(result, "snippet")?,
        });
    }
    Some(decoded)
}

/// `MuseToolPresentation`: a turn-item object whose keys depend on `type`.
pub type MuseToolPresentation = Value;

fn nullish_item_string<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key)
        .filter(|value| !value.is_null())
        .and_then(Value::as_str)
}

fn non_empty_item_string<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn string_arg(args: Option<&Map<String, Value>>, keys: &[&str]) -> Option<String> {
    let args = args?;
    for key in keys {
        if let Some(Value::String(value)) = args.get(*key) {
            return Some(value.clone());
        }
    }
    None
}

/// JavaScript string coercion for template literals and string fallbacks.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

fn js_value_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => js_string(Some(other)),
    }
}

fn item_text(item: &Value) -> String {
    if let Some(value) = nullish_item_string(item, "visibleOutput") {
        return value.to_string();
    }
    if let Some(value) = item
        .get("result")
        .and_then(Value::as_object)
        .and_then(|result| result.get("summary"))
        .filter(|value| !value.is_null())
        .and_then(Value::as_str)
    {
        return value.to_string();
    }
    if let Some(value) = nullish_item_string(item, "text") {
        return value.to_string();
    }
    if let Some(values) = item.get("summary").and_then(Value::as_array) {
        return values
            .iter()
            .map(|value| match value {
                Value::Null => String::new(),
                other => js_value_string(other),
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(value) = nullish_item_string(item, "finalSummary") {
        return value.to_string();
    }
    if let Some(value) = nullish_item_string(item, "fallbackText") {
        return value.to_string();
    }
    if let Some(value) = nullish_item_string(item, "objective") {
        return value.to_string();
    }
    String::new()
}

fn base_presentation(status: &str, title: &str) -> Map<String, Value> {
    let mut presentation = Map::new();
    presentation.insert("status".to_string(), Value::String(status.to_string()));
    presentation.insert("title".to_string(), Value::String(title.to_string()));
    presentation
}

/// `museItemStatus`: native Muse item status to `OrchestrationV2TurnItemStatus`.
pub fn muse_item_status(item: &Value) -> &'static str {
    let status = item.get("status").and_then(Value::as_str);
    if status == Some("inProgress") {
        return "running";
    }
    if status == Some("cancelled") {
        return "cancelled";
    }
    if status == Some("completed") {
        let compaction_failed = item.get("kind").and_then(Value::as_str) == Some("compaction")
            && item
                .get("outcome")
                .and_then(Value::as_str)
                .is_some_and(|outcome| !outcome.is_empty() && outcome != "compacted");
        if !compaction_failed {
            return "completed";
        }
    }
    "failed"
}

/// `museToolPresentation`: the shared UI item for a Muse item. `status` defaults to
/// `muse_item_status(item)`.
pub fn muse_tool_presentation(item: &Value, status: Option<&str>) -> MuseToolPresentation {
    let computed_status;
    let status = match status {
        Some(status) => status,
        None => {
            computed_status = muse_item_status(item);
            computed_status
        }
    };
    let args = item
        .get("args")
        .and_then(Value::as_str)
        .filter(|args| !args.is_empty())
        .and_then(decode_tool_args);
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
    let tool = item
        .get("tool")
        .filter(|value| !value.is_null())
        .and_then(Value::as_str);
    let tool_name = tool
        .or_else(|| item.get("kind").and_then(Value::as_str))
        .unwrap_or("");
    let title = if kind == "subagent" {
        non_empty_item_string(item, "objective")
            .or_else(|| non_empty_item_string(item, "role"))
            .unwrap_or("Muse agent")
            .to_string()
    } else if kind == "workflow" {
        non_empty_item_string(item, "entryId")
            .unwrap_or("Workflow")
            .to_string()
    } else {
        tool_name.to_string()
    };
    let detail = if status == "failed" {
        Some(
            non_empty_item_string(item, "failureReason")
                .map(str::to_string)
                .unwrap_or_else(|| format!("Muse reported {}.", js_string(item.get("status")))),
        )
    } else {
        None
    };
    let shared_title = match &detail {
        Some(detail) => format!("{title}: {detail}"),
        None => title,
    };
    let text = item_text(item);
    let output = match &detail {
        Some(detail) => {
            let mut parts = Vec::new();
            if !detail.is_empty() {
                parts.push(detail.clone());
            }
            if !text.is_empty() {
                parts.push(text.clone());
            }
            parts.join("\n")
        }
        None => text.clone(),
    };

    if kind == "userShell"
        || matches_any_case_insensitive(tool.unwrap_or(""), &["shell", "bash", "exec_command"])
    {
        let mut presentation = base_presentation(status, &shared_title);
        presentation.insert(
            "type".to_string(),
            Value::String("command_execution".to_string()),
        );
        let input = if let Some(value) = item.get("commandText").filter(|value| !value.is_null()) {
            js_value_string(value)
        } else if let Some(value) = string_arg(args.as_ref(), &["command", "cmd"]) {
            value
        } else if let Some(value) = item.get("args").filter(|value| !value.is_null()) {
            js_value_string(value)
        } else {
            String::new()
        };
        presentation.insert("input".to_string(), Value::String(input));
        presentation.insert("output".to_string(), Value::String(output));
        if let Some(exit_code) = item.get("exitCode") {
            presentation.insert("exitCode".to_string(), exit_code.clone());
        }
        return Value::Object(presentation);
    }

    if kind == "toolCall" && matches_any_case_insensitive(tool_name, &["write", "edit", "patch"]) {
        let file_name = string_arg(args.as_ref(), &["file_path", "path", "filePath"])
            .map(|value| js_trim(&value).to_string())
            .unwrap_or_default();
        if !file_name.is_empty() {
            let old_str = string_arg(
                args.as_ref(),
                &["old_string", "old_str", "oldStr", "oldText"],
            );
            let new_str = string_arg(
                args.as_ref(),
                &["new_string", "new_str", "newStr", "newText", "content"],
            );
            let diff_str = string_arg(args.as_ref(), &["diff", "patch", "diffStr"]);
            let mut presentation = base_presentation(status, &shared_title);
            presentation.insert("type".to_string(), Value::String("file_change".to_string()));
            presentation.insert("fileName".to_string(), Value::String(file_name));
            if let Some(old_str) = old_str {
                presentation.insert("oldStr".to_string(), Value::String(old_str));
            }
            if let Some(new_str) = new_str {
                presentation.insert("newStr".to_string(), Value::String(new_str));
            }
            if let Some(diff_str) = diff_str {
                presentation.insert("diffStr".to_string(), Value::String(diff_str));
            }
            return Value::Object(presentation);
        }
    }

    if kind == "toolCall" && matches_any_case_insensitive(tool_name, &["web", "browse", "fetch"]) {
        let query = string_arg(args.as_ref(), &["query", "url", "pattern"])
            .map(|value| js_trim(&value).to_string());
        let page_url = string_arg(args.as_ref(), &["url"]).map(|value| js_trim(&value).to_string());
        let hits = if tool == Some("web_search") && detail.is_none() {
            decode_web_search_output(&text).map(|results| {
                results
                    .into_iter()
                    .map(|result| {
                        let mut hit = Map::new();
                        if let Some(url) = result.url {
                            let url = js_trim(&url);
                            if !url.is_empty() {
                                hit.insert("url".to_string(), Value::String(url.to_string()));
                            }
                        }
                        if let Some(title) = result.title {
                            let title = js_trim(&title);
                            if !title.is_empty() {
                                hit.insert("title".to_string(), Value::String(title.to_string()));
                            }
                        }
                        if let Some(snippet) = result.snippet
                            && !snippet.is_empty()
                        {
                            hit.insert("snippet".to_string(), Value::String(snippet));
                        }
                        Value::Object(hit)
                    })
                    .collect::<Vec<_>>()
            })
        } else {
            None
        };
        let results = match hits {
            Some(hits) => hits,
            None => {
                if output.is_empty() {
                    Vec::new()
                } else {
                    let mut hit = Map::new();
                    if let Some(page_url) = page_url.filter(|url| !url.is_empty()) {
                        hit.insert("url".to_string(), Value::String(page_url));
                    }
                    hit.insert("snippet".to_string(), Value::String(output.clone()));
                    vec![Value::Object(hit)]
                }
            }
        };
        let mut presentation = base_presentation(status, &shared_title);
        presentation.insert("type".to_string(), Value::String("web_search".to_string()));
        if let Some(query) = query.filter(|query| !query.is_empty()) {
            presentation.insert("patterns".to_string(), json!([query]));
        }
        if !results.is_empty() {
            presentation.insert("results".to_string(), Value::Array(results));
        }
        return Value::Object(presentation);
    }

    let mut presentation = base_presentation(status, &shared_title);
    presentation.insert(
        "type".to_string(),
        Value::String("dynamic_tool".to_string()),
    );
    presentation.insert("toolName".to_string(), Value::String(tool_name.to_string()));
    let input = if let Some(args) = &args {
        Value::Object(args.clone())
    } else if let Some(value) = item.get("args").filter(|value| !value.is_null()) {
        value.clone()
    } else {
        Value::String(String::new())
    };
    presentation.insert("input".to_string(), input);
    presentation.insert("output".to_string(), Value::String(output));
    Value::Object(presentation)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(fields: Value) -> Value {
        let mut map = Map::new();
        map.insert("itemId".to_string(), json!("native-item"));
        map.insert("kind".to_string(), json!("toolCall"));
        map.insert("status".to_string(), json!("completed"));
        map.insert("revision".to_string(), json!(1));
        if let Value::Object(fields) = fields {
            for (key, value) in fields {
                map.insert(key, value);
            }
        }
        Value::Object(map)
    }

    /// Jest `toMatchObject` for the JSON shapes these tests expect.
    fn assert_match_object(actual: &Value, expected: &Value) {
        match (actual, expected) {
            (Value::Object(actual), Value::Object(expected)) => {
                for (key, expected_value) in expected {
                    let actual_value = actual.get(key);
                    assert!(actual_value.is_some(), "missing key {key} in {actual:?}");
                    if let Some(actual_value) = actual_value {
                        assert_match_object(actual_value, expected_value);
                    }
                }
            }
            (Value::Array(actual), Value::Array(expected)) => {
                assert_eq!(actual.len(), expected.len());
                for (actual_value, expected_value) in actual.iter().zip(expected) {
                    assert_match_object(actual_value, expected_value);
                }
            }
            _ => assert_eq!(actual, expected),
        }
    }

    #[test]
    fn preserves_an_edits_file_and_exact_old_new_text_for_the_shared_diff_ui() {
        let result = muse_tool_presentation(
            &item(json!({
                "tool": "edit_file",
                "args": json!({
                    "file_path": "src/index.ts",
                    "old_string": "old\n",
                    "new_string": "",
                })
                .to_string(),
            })),
            None,
        );
        assert_match_object(
            &result,
            &json!({
                "type": "file_change",
                "status": "completed",
                "fileName": "src/index.ts",
                "oldStr": "old\n",
                "newStr": "",
            }),
        );
    }

    #[test]
    fn preserves_write_content_and_provider_supplied_patches() {
        let write = muse_tool_presentation(
            &item(json!({
                "tool": "write_file",
                "args": json!({
                    "path": "README.md",
                    "content": "Hello\n",
                })
                .to_string(),
            })),
            None,
        );
        assert_match_object(&write, &json!({"type": "file_change", "newStr": "Hello\n"}));
        let patch = muse_tool_presentation(
            &item(json!({
                "tool": "apply_patch",
                "args": json!({
                    "path": "README.md",
                    "patch": "@@ -1 +1 @@\n-old\n+new",
                })
                .to_string(),
            })),
            None,
        );
        assert_match_object(
            &patch,
            &json!({"type": "file_change", "diffStr": "@@ -1 +1 @@\n-old\n+new"}),
        );
    }

    #[test]
    fn does_not_report_native_rejected_timed_out_or_handed_off_activity_as_successful() {
        for status in ["rejected", "timedOut", "handedOff"] {
            let native = item(json!({
                "tool": "search_files",
                "status": status,
                "fallbackText": "Native explanation",
            }));
            assert_eq!(muse_item_status(&native), "failed");
            let result = muse_tool_presentation(&native, None);
            assert_match_object(
                &result,
                &json!({
                    "status": "failed",
                    "output": format!("Muse reported {status}.\nNative explanation"),
                }),
            );
        }
    }

    #[test]
    fn lists_each_web_search_hit_and_links_a_fetched_page() {
        let search = item(json!({
            "tool": "web_search",
            "args": json!({"query": "node lts"}).to_string(),
            "visibleOutput": json!({
                "query": "node lts",
                "results": [
                    {
                        "url": "https://nodejs.org/",
                        "title": "Node.js",
                        "snippet": "Node 24 is LTS",
                        "extra": 1,
                    },
                    {"url": "", "title": "", "snippet": "No link"},
                ],
            })
            .to_string(),
        }));
        assert_eq!(
            muse_tool_presentation(&search, None),
            json!({
                "status": "completed",
                "title": "web_search",
                "type": "web_search",
                "patterns": ["node lts"],
                "results": [
                    {
                        "url": "https://nodejs.org/",
                        "title": "Node.js",
                        "snippet": "Node 24 is LTS",
                    },
                    {"snippet": "No link"},
                ],
            })
        );
        let fetch = item(json!({
            "tool": "web_fetch",
            "args": json!({"url": "https://nodejs.org/en/about"}).to_string(),
            "visibleOutput": "About Node.js",
        }));
        assert_match_object(
            &muse_tool_presentation(&fetch, None),
            &json!({
                "type": "web_search",
                "results": [{
                    "url": "https://nodejs.org/en/about",
                    "snippet": "About Node.js",
                }],
            }),
        );
    }

    #[test]
    fn maps_muse_item_statuses_and_compaction_outcomes() {
        assert_eq!(
            muse_item_status(&item(json!({"status": "inProgress"}))),
            "running"
        );
        assert_eq!(
            muse_item_status(&item(json!({"status": "cancelled"}))),
            "cancelled"
        );
        assert_eq!(
            muse_item_status(&item(json!({"status": "completed"}))),
            "completed"
        );
        assert_eq!(
            muse_item_status(&item(json!({
                "kind": "compaction",
                "status": "completed",
                "outcome": "compacted",
            }))),
            "completed"
        );
        assert_eq!(
            muse_item_status(&item(json!({
                "kind": "compaction",
                "status": "completed",
                "outcome": "failed",
            }))),
            "failed"
        );
        assert_eq!(
            muse_item_status(&item(json!({"status": "completed", "outcome": "x"}))),
            "completed"
        );
    }

    #[test]
    fn presents_shell_commands_with_failure_details_and_exit_codes() {
        let shell = item(json!({
            "kind": "userShell",
            "commandText": "ls -la",
            "args": json!({"command": "ignored"}).to_string(),
            "visibleOutput": "README.md",
            "exitCode": 0,
        }));
        assert_eq!(
            muse_tool_presentation(&shell, None),
            json!({
                "status": "completed",
                "title": "userShell",
                "type": "command_execution",
                "input": "ls -la",
                "output": "README.md",
                "exitCode": 0,
            })
        );
        let failed = item(json!({
            "kind": "toolCall",
            "tool": "Bash",
            "args": json!({"cmd": "false"}).to_string(),
            "status": "failed",
            "failureReason": "exit 1",
            "text": "boom",
            "exitCode": null,
        }));
        assert_eq!(
            muse_tool_presentation(&failed, None),
            json!({
                "status": "failed",
                "title": "Bash: exit 1",
                "type": "command_execution",
                "input": "false",
                "output": "exit 1\nboom",
                "exitCode": null,
            })
        );
        let fallback = item(json!({
            "kind": "userShell",
            "status": "rejected",
            "args": json!({"command": "echo hi"}).to_string(),
        }));
        assert_match_object(
            &muse_tool_presentation(&fallback, None),
            &json!({
                "status": "failed",
                "title": "userShell: Muse reported rejected.",
                "input": "echo hi",
                "output": "Muse reported rejected.",
            }),
        );
    }

    #[test]
    fn presents_subagent_and_workflow_titles_and_dynamic_tools() {
        let subagent = item(json!({
            "kind": "subagent",
            "role": "Researcher",
            "args": json!({"q": "x"}).to_string(),
            "result": {"summary": "done"},
        }));
        assert_eq!(
            muse_tool_presentation(&subagent, None),
            json!({
                "status": "completed",
                "title": "Researcher",
                "type": "dynamic_tool",
                "toolName": "subagent",
                "input": {"q": "x"},
                "output": "done",
            })
        );
        let workflow = item(json!({
            "kind": "workflow",
            "entryId": "entry-1",
            "args": "not json",
        }));
        assert_eq!(
            muse_tool_presentation(&workflow, None),
            json!({
                "status": "completed",
                "title": "entry-1",
                "type": "dynamic_tool",
                "toolName": "workflow",
                "input": "not json",
                "output": "",
            })
        );
        let empty = item(json!({"kind": "workflow"}));
        assert_eq!(
            muse_tool_presentation(&empty, None),
            json!({
                "status": "completed",
                "title": "Workflow",
                "type": "dynamic_tool",
                "toolName": "workflow",
                "input": "",
                "output": "",
            })
        );
        let objective = item(json!({"kind": "subagent", "objective": "Plan"}));
        assert_eq!(
            muse_tool_presentation(&objective, None)["output"],
            json!("Plan")
        );
        assert_eq!(
            muse_tool_presentation(&objective, None)["title"],
            json!("Plan")
        );
    }

    #[test]
    fn web_search_falls_back_when_output_is_not_the_search_schema() {
        let invalid = item(json!({
            "tool": "web_search",
            "args": json!({"query": "x"}).to_string(),
            "visibleOutput": "plain output",
        }));
        assert_eq!(
            muse_tool_presentation(&invalid, None),
            json!({
                "status": "completed",
                "title": "web_search",
                "type": "web_search",
                "patterns": ["x"],
                "results": [{"snippet": "plain output"}],
            })
        );
        let bad_results = item(json!({
            "tool": "web_search",
            "args": json!({"url": "https://example.com"}).to_string(),
            "visibleOutput": json!({"results": [{"url": null}]}).to_string(),
        }));
        assert_eq!(
            muse_tool_presentation(&bad_results, None),
            json!({
                "status": "completed",
                "title": "web_search",
                "type": "web_search",
                "patterns": ["https://example.com"],
                "results": [{
                    "url": "https://example.com",
                    "snippet": json!({"results": [{"url": null}]}).to_string(),
                }],
            })
        );
        let empty_hits = item(json!({
            "tool": "web_search",
            "args": json!({"query": " "}).to_string(),
            "visibleOutput": json!({"results": [
                {"url": " u ", "title": " t ", "snippet": ""},
            ]})
            .to_string(),
        }));
        assert_eq!(
            muse_tool_presentation(&empty_hits, None),
            json!({
                "status": "completed",
                "title": "web_search",
                "type": "web_search",
                "results": [{"url": "u", "title": "t"}],
            })
        );
        let no_output = item(json!({
            "tool": "web_search",
            "args": json!({"url": " https://x.test "}).to_string(),
        }));
        assert_eq!(
            muse_tool_presentation(&no_output, None)["results"],
            Value::Null
        );
    }
}
