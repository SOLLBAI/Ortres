use std::collections::HashSet;

use serde_json::Value;

use crate::payload_scalars::js_trim as payload_js_trim;
use crate::shell_turn_item::{ShellTurnItem, ShellTurnItemDetail};

pub const T3_MCP_TOOL_NAMES: &[&str] = &[
    "link_pull_request",
    "link_pull_requests",
    "unlink_pull_request",
    "unlink_pull_requests",
    "list_thread_pull_requests",
    "watch_pull_request",
    "unwatch_pull_request",
    "write_pull_request_guides",
    "read_pull_request_guide",
    "list_issues",
    "read_issue",
    "create_issue",
    "comment_on_issue",
    "set_issue_state",
    "link_issue",
    "unlink_issue",
    "list_thread_issues",
    "pull_request_read",
    "pull_request_list",
    "pull_request_create",
    "pull_request_update",
    "pull_request_respond",
    "pull_request_review",
    "ci_logs",
    "ci_rerun",
    "pull_request_merge",
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    "task_cancel",
    "schedule_task",
    "list_scheduled_tasks",
    "update_scheduled_task",
    "delete_scheduled_task",
    "request_secret",
    "create_threads",
    "t3_thread_start",
    "t3_thread_list",
    "t3_thread_read",
    "t3_thread_send",
    "t3_thread_wait",
    "t3_workflow_stop",
    "t3_background_wait",
    "t3_thread_interrupt",
    "t3_worktree_handoff",
    "t3_worktree_status",
    "preview_status",
    "preview_open",
    "preview_navigate",
    "preview_dialog",
    "preview_snapshot",
    "preview_act",
    "preview_click",
    "preview_press",
    "preview_type",
    "preview_hover",
    "preview_select",
    "preview_drag",
    "preview_upload",
    "preview_scroll",
    "preview_resize",
    "preview_evaluate",
    "preview_wait_for",
    "preview_set_appearance",
    "preview_recording_start",
    "preview_recording_stop",
    "device_list",
    "device_open",
    "device_screenshot",
    "device_close",
    "run_scheduled_task_now",
    "t3_queue",
    "t3_pending_request",
    "t3_workflow",
    "t3_submit_output",
    "t3_queue_list",
    "t3_queue_read",
    "t3_queue_edit",
    "t3_queue_cancel",
    "t3_queue_reorder",
    "t3_queue_promote_to_steer",
    "t3_pending_request_list",
    "t3_pending_request_read",
    "t3_pending_request_respond",
    "t3_thread_configuration",
    "t3_thread_configure",
    "t3_thread_transfer",
    "t3_thread_fork",
    "t3_thread_merge_back",
    "t3_thread_search",
    "t3_thread_transfers",
    "t3_thread_organize",
    "t3_thread_update",
    "t3_worktree_list",
    "t3_preview_list",
    "t3_preview_close",
    "t3_environment_read",
    "t3_environment_links",
    "t3_environment_link",
    "t3_environment_unlink",
    "t3_environment_preferences_update",
    "t3_theme_read",
    "t3_theme_set",
    "t3_thread_launch",
    "t3_project_list",
    "t3_project_read",
    "t3_project_create",
    "t3_project_update",
    "t3_project_delete",
    "t3_project_clone",
    "t3_attachment_prepare_upload",
    "t3_attachment_discard",
    "t3_thread_send_attachments",
    "html_preview",
    "html_render",
    "send_to_user",
];

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' |
        '\u{20}' |
        '\u{a0}' |
        '\u{1680}' |
        '\u{2000}'..='\u{200a}' |
        '\u{2028}' |
        '\u{2029}' |
        '\u{202f}' |
        '\u{205f}' |
        '\u{3000}' |
        '\u{feff}'
    )
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn contains_line_terminator(s: &str) -> bool {
    s.chars().any(is_line_terminator)
}

fn trim_end_js(s: &str) -> &str {
    s.trim_end_matches(is_js_space)
}

fn js_trim(s: &str) -> &str {
    // Use payload scalars' js_trim semantics (same set)
    payload_js_trim(s)
    // fallback if crate function not available: s.trim_matches(is_js_space)
}

fn normalize_label(raw: &str) -> String {
    // Step 2
    let rtrimmed = trim_end_js(raw);
    // check for completed / complete
    let lower = rtrimmed.to_ascii_lowercase();
    let word_len = if lower.ends_with("completed") {
        9
    } else if lower.ends_with("complete") {
        8
    } else {
        0
    };
    let result = if word_len > 0 {
        let idx = rtrimmed.len() - word_len;
        // need at least one whitespace right before word
        if idx > 0 {
            // char before word
            let before = &rtrimmed[..idx];
            // last char of before must be whitespace
            if let Some(last) = before.chars().last() {
                if is_js_space(last) {
                    // remove word and all whitespace right before it
                    let trimmed_before = before.trim_end_matches(is_js_space);
                    trimmed_before.to_owned()
                } else {
                    raw.to_owned()
                }
            } else {
                raw.to_owned()
            }
        } else {
            raw.to_owned()
        }
    } else {
        raw.to_owned()
    };
    js_trim(&result).to_owned()
}

fn server_alias_set() -> HashSet<&'static str> {
    // Use lowercase comparison
    let mut s = HashSet::new();
    s.insert("t3-code");
    s.insert("t3_code");
    s.insert("t3code");
    s.insert("t3-code-direct");
    s.insert("t3_code_direct");
    s
}

fn is_tool_name_valid(name: &str) -> bool {
    T3_MCP_TOOL_NAMES.contains(&name)
}

/// Implementation of resolve_t3_mcp_tool_id following spec steps.
fn resolve_inner(label: &str) -> Option<String> {
    // label is already normalized (js_trimmed after step2)
    if label.is_empty() {
        return None;
    }

    // Step 3: mcp__server__tool
    if label.to_ascii_lowercase().starts_with("mcp__") {
        // Find first __ starting at least one char after "mcp__"
        // "mcp__" len 5
        let search_start = 5 + 1; // at least one char after
        if search_start <= label.len() {
            // we need to find "__" in label[search_start..]
            // but need at least one char after that __
            if let Some(rel_pos) = label[search_start..].find("__") {
                let abs_pos = search_start + rel_pos;
                // ensure at least one char after
                if abs_pos + 2 < label.len() {
                    // Check nothing after "mcp__" contains line terminator
                    let after_mcp = &label[5..];
                    if !contains_line_terminator(after_mcp) {
                        let server = &label[5..abs_pos];
                        let tool = &label[abs_pos + 2..];
                        // server check lowercase in alias
                        let alias_set = server_alias_set();
                        if alias_set.contains(&server.to_ascii_lowercase().as_str()) {
                            return Some(tool.to_owned());
                        } else {
                            return None;
                        }
                    }
                    // else fallthrough to next steps
                }
            }
        }
        // If we started with mcp__ but didn't satisfy (no __ or line terminator), should we continue?
        // Spec says if found and nothing after mcp__ contains line terminator -> return tool or None and stop.
        // If not found or contains line terminator, we skip this rule and continue.
        // So if we didn't return above, continue.
    }

    // Step 4: Namespace prefixes in order
    let prefixes = [
        "t3-code-direct",
        "t3_code-direct",
        "t3-code_direct",
        "t3_code_direct",
        "t3-code",
        "t3_code",
        "t3code",
    ];
    let lower_label = label.to_ascii_lowercase();
    for pref in prefixes {
        if lower_label.starts_with(&pref.to_ascii_lowercase()) {
            let pref_len = pref.len();
            if pref_len >= label.len() {
                continue;
            }
            let rest = &label[pref_len..];
            // Need separator: either ., :, / as first char, or \s* · \s* then tool
            // Check first char
            if rest.is_empty() {
                continue;
            }
            let Some(first) = rest.chars().next() else {
                continue;
            };
            if matches!(first, '.' | ':' | '/') {
                let tool = &rest[first.len_utf8()..];
                if !tool.is_empty() && !contains_line_terminator(tool) {
                    return Some(tool.to_owned());
                } else {
                    continue;
                }
            } else {
                // Try \s* · \s*
                // We need to parse: optional whitespace, then ·, then optional whitespace, then tool
                // Find · char
                // We should attempt to find middle dot after optional whitespace prefix
                // Implementation: skip leading whitespace (js space) from rest start
                let chars: Vec<char> = rest.chars().collect();
                let mut i = 0;
                while i < chars.len() && is_js_space(chars[i]) {
                    i += 1;
                }
                if i < chars.len() && chars[i] == '\u{00b7}' {
                    i += 1;
                    // Now take as much whitespace after · as possible but leave at least one char
                    // So we need to consume whitespace greedily but leave >=1 char
                    // Find end: we need at least one char after whitespace
                    // We'll consume all trailing whitespace up to last char? Actually spec says take as much whitespace after · as possible but leave at least one char for tool.
                    // That means if remainder after · is all whitespace except last char, tool = last char.
                    // Simpler: skip whitespace after · as much as possible but ensure at least one char left.
                    // We'll skip whitespace while remaining chars >1? Actually if we have "  \n" etc.
                    // Implementation: count total remaining chars after dot. If only whitespace, we cannot leave tool? Need at least one char, even if whitespace? But tool must be at least one char with no line terminator. Could whitespace be tool char? The tool names don't contain whitespace, but we follow spec.
                    // So we will trim leading whitespace after dot in greedy way: consume all whitespace that are not the last char? Better: consume all whitespace characters after dot until next non-whitespace, but if all remaining are whitespace, we leave last whitespace char as tool? That matches "take as much whitespace after · as possible but leave at least one character".
                    // Let's implement: after dot, we have substring rem = chars[i..]
                    // If rem is empty -> fail
                    // We want tool = rem after skipping whitespace, but if rem is all whitespace, we should take last char as tool? However tool of single whitespace would be invalid later anyway.
                    // To satisfy spec, we can: if rem contains only whitespace, then tool = last char of rem (single whitespace) -> but that would be invalid (not in tool list) -> returns None eventually, but still we'd have returned something that then fails step7 -> None. That's okay.
                    // So we will skip whitespace but if all whitespace, keep last char.
                    // Let's implement: if there is at least one non-whitespace char, tool = from first non-whitespace to end. If all whitespace, tool = last char.
                    let remaining: String = chars[i..].iter().collect();
                    if remaining.is_empty() {
                        continue;
                    }
                    // Check if remaining contains line terminator -> fail? Actually tool rest must have no line terminator, but separator could have line terminator? The rest after separator's whitespace includes tool, so if tool contains line terminator, it's invalid (since .+ excludes). So we must ensure tool has no line terminator.
                    // For namespace, we already ensure tool has no line terminator, but separator whitespace may contain line terminator? The regex \s* can match line terminator, so separator could include \n. Then tool may still be free of line terminator. Our is_js_space includes line terminator chars (\n \r \u2028 \u2029) since they are in \s set (0xA etc). So whitespace includes line terminators. So we allow line terminator in separator whitespace.
                    // Now determine tool string.
                    let tool_candidate = if remaining.chars().all(is_js_space) {
                        // all whitespace, take last char as tool per spec (leave one char)
                        if let Some(c) = remaining.chars().last() {
                            c.to_string()
                        } else {
                            String::new()
                        }
                    } else {
                        // skip leading whitespace
                        let first_non_ws = remaining
                            .char_indices()
                            .find(|(_, c)| !is_js_space(*c))
                            .map(|(idx, _)| idx)
                            .unwrap_or(0);
                        remaining[first_non_ws..].to_owned()
                    };
                    if !tool_candidate.is_empty() && !contains_line_terminator(&tool_candidate) {
                        return Some(tool_candidate);
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
            }
        }
    }

    // Step 5: Prefixed pattern
    // (?:mcp[-_]{1,2})? t3 [-_ ]? code (?:__|[-_.:/ ]) tool
    // Apply to whole label
    let pref_match = parse_prefixed(label);
    let candidate: String = if let Some(tool) = pref_match {
        tool
    } else {
        label.to_owned()
    };
    if is_tool_name_valid(&candidate) {
        return Some(candidate);
    }

    // Step 6: longest suffix _ + tool
    if !lower_label.starts_with("t3-code-") {
        return None;
    }
    let mut longest: Option<String> = None;
    for &tool in T3_MCP_TOOL_NAMES {
        let suffix = format!("_{}", tool);
        if label.ends_with(&suffix) && longest.as_ref().is_none_or(|l| tool.len() > l.len()) {
            longest = Some(tool.to_owned());
        }
    }
    longest
}

fn parse_prefixed(label: &str) -> Option<String> {
    // returns tool if pattern matches whole string
    // Pattern case-insensitive, but we need to preserve tool case as original substring.
    // Steps:
    // Optional mcp + 1-2 chars from -_
    let lower = label.to_ascii_lowercase();
    let chars: Vec<char> = label.chars().collect();
    let lower_chars: Vec<char> = lower.chars().collect();
    let n = chars.len();

    // Helper to check substring case-insensitive at pos
    // Try optional mcp prefix
    let mut i = 0;
    if lower_chars.len() >= 3 && lower_chars[0..3] == ['m', 'c', 'p'] {
        // need 1-2 chars of -_
        let mut cnt = 0;
        let mut j = 3;
        while j < n && cnt < 2 && matches!(lower_chars[j], '-' | '_') {
            cnt += 1;
            j += 1;
        }
        if cnt >= 1 {
            i = j;
        } else {
            // if we saw mcp but not enough -_ chars, then this optional part should be considered not taken,
            // and we should try matching without it (so i stays 0)
            // But if we started with mcp and it doesn't have -_, then the pattern without optional part would require t3 at start, not mcp.
            // However regex (?:mcp[-_]{1,2})? is optional, so we have two possibilities: with mcp prefix or without.
            // So we should try both. For simplicity, attempt to match with mcp prefix if possible, otherwise try without.
            // We'll first attempt with mcp prefix if we have cnt>=1, else attempt without.
            if cnt >= 1 {
                i = j;
            } else {
                i = 0;
            }
        }
    }
    // If we didn't have mcp prefix, i may be 0, try matching t3...
    // To handle optional correctly, we can try two starting positions: with and without mcp prefix.
    // We'll attempt function try_match_from(pos) and if fails try from 0.
    fn try_match(chars: &[char], lower_chars: &[char], start: usize) -> Option<String> {
        let n = chars.len();
        let mut idx = start;
        // need t3
        if idx + 2 > n {
            return None;
        }
        if !(lower_chars[idx] == 't' && lower_chars[idx + 1] == '3') {
            return None;
        }
        idx += 2;
        // optional [-_ ] one char
        if idx < n && matches!(lower_chars[idx], '-' | '_' | ' ') {
            idx += 1;
        }
        // need code
        if idx + 4 > n {
            return None;
        }
        if lower_chars[idx..idx + 4] != ['c', 'o', 'd', 'e'] {
            return None;
        }
        idx += 4;
        if idx >= n {
            return None;
        }
        let tool_start = if idx + 2 <= n && chars[idx] == '_' && chars[idx + 1] == '_' {
            idx + 2
        } else if matches!(lower_chars[idx], '-' | '_' | '.' | ':' | '/' | ' ') {
            idx + 1
        } else {
            return None;
        };
        if tool_start >= n {
            return None;
        }
        let tool: String = chars[tool_start..].iter().collect();
        if tool.is_empty() {
            return None;
        }
        if tool
            .chars()
            .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
        {
            return None;
        }
        Some(tool)
    }

    // Try from i (which may include mcp prefix) and also from 0 without it
    if let Some(t) = try_match(&chars, &lower_chars, i) {
        // Need to ensure whole string matched (our try_match consumes from start to end via tool = rest, so whole string matched by construction)
        return Some(t);
    }
    if i != 0
        && let Some(t) = try_match(&chars, &lower_chars, 0)
    {
        return Some(t);
    }
    None
}

pub fn resolve_t3_mcp_tool_id(tool_name: Option<&str>) -> Option<String> {
    let raw = tool_name?;
    let label = normalize_label(raw);
    if label.is_empty() {
        return None;
    }
    let inner = resolve_inner(&label)?;
    if is_tool_name_valid(&inner) {
        Some(inner)
    } else {
        None
    }
}

pub fn derive_blocked_on_thread_wait(
    active_run: Option<(&str, &str)>,
    turn_items: &[ShellTurnItem],
) -> bool {
    let Some((active_id, active_status)) = active_run else {
        return false;
    };
    if active_status != "running" {
        return false;
    }
    let allowed_types: HashSet<&str> = [
        "command_execution",
        "dynamic_tool",
        "subagent",
        "file_change",
        "file_search",
        "web_search",
        "compaction",
    ]
    .into_iter()
    .collect();

    let mut has_wait = false;
    for item in turn_items {
        // run_id check
        match &item.run_id {
            Some(rid) if rid == active_id => {}
            _ => continue,
        }
        if !allowed_types.contains(item.item_type.as_str()) {
            continue;
        }
        if item.status != "running" && item.status != "waiting" {
            continue;
        }
        if item.item_type == "subagent" {
            if let ShellTurnItemDetail::Subagent { origin, .. } = &item.detail {
                if origin == "app_owned" {
                    continue;
                }
            } else {
                continue;
            }
        }
        if item.item_type != "dynamic_tool" {
            return false;
        }
        // dynamic_tool
        let (tool_name_opt, input) = match &item.detail {
            ShellTurnItemDetail::DynamicTool { tool_name, input } => {
                (tool_name.clone(), input.clone())
            }
            _ => return false,
        };
        let resolved = resolve_t3_mcp_tool_id(tool_name_opt.as_deref());
        if let Some(ref tid) = resolved {
            if tid == "t3_thread_wait" {
                has_wait = true;
                continue;
            }
            if tid == "delegate_task" {
                // input must be JSON object whose mode == "wait"
                if let Value::Object(map) = &input
                    && let Some(Value::String(mode)) = map.get("mode")
                    && mode == "wait"
                {
                    has_wait = true;
                    continue;
                }
                return false;
            } else {
                return false;
            }
        } else {
            return false;
        }
    }
    has_wait
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::shell_turn_item::decode_shell_turn_item;

    #[test]
    fn resolve_cases() {
        let cases: Vec<(Option<&str>, Option<&str>)> = vec![
            (Some("t3_thread_wait"), Some("t3_thread_wait")),
            (Some("mcp__t3-code__t3_thread_wait"), Some("t3_thread_wait")),
            (Some("mcp__T3_Code__delegate_task"), Some("delegate_task")),
            (Some("mcp__t3__t3_thread_wait"), None),
            (Some("mcp__other__t3_thread_wait"), None),
            (Some("mcp__t3-code__nope"), None),
            (Some("t3-code.t3_thread_wait"), Some("t3_thread_wait")),
            (Some("T3CODE: delegate_task"), None),
            (
                Some("t3code \u{00b7} t3_thread_wait"),
                Some("t3_thread_wait"),
            ),
            (Some("t3-code-direct/html_render"), Some("html_render")),
            (Some("mcp_t3code_t3_thread_wait"), Some("t3_thread_wait")),
            (Some("mcp--t3-code__t3_thread_wait"), Some("t3_thread_wait")),
            (Some("t3 code t3_thread_wait"), Some("t3_thread_wait")),
            (Some("t3_thread_wait completed"), Some("t3_thread_wait")),
            (Some("t3_thread_wait  Complete "), Some("t3_thread_wait")),
            (
                Some("t3-code-abc_def_t3_thread_wait"),
                Some("t3_thread_wait"),
            ),
            (Some("t3-code-x_wait"), None),
            (Some("T3_THREAD_WAIT"), None),
            (Some("  t3_thread_wait  "), Some("t3_thread_wait")),
            (Some(""), None),
            (None, None),
            (Some("toString"), None),
            (Some("__proto__"), None),
            (
                Some("t3-code-direct:t3_thread_wait"),
                Some("t3_thread_wait"),
            ),
            (Some("t3code/unknown_tool"), None),
            (Some("mcp__t3-code__x\ny"), None),
            (
                Some("mcp__t3_code_direct__html_render"),
                Some("html_render"),
            ),
            (Some("mcp____t3_thread_wait"), None),
            (Some("mcp__t3-code____t3_thread_wait"), None),
            (Some("MCP__T3CODE__T3_THREAD_WAIT"), None),
            (Some("t3-code-a\nb_t3_thread_wait"), Some("t3_thread_wait")),
            (Some("t3-code-direct-t3_thread_wait"), None),
            (Some("t3-code-t3_thread_wait"), Some("t3_thread_wait")),
            (Some("t3code\u{00b7}t3_thread_wait"), Some("t3_thread_wait")),
            (
                Some("t3code  \u{00b7}  delegate_task"),
                Some("delegate_task"),
            ),
            (Some("t3_code:html_render"), Some("html_render")),
            (Some("t3-code-directx"), None),
            (Some("mcp-t3-code/t3_thread_wait"), Some("t3_thread_wait")),
            (Some("mcp-_t3 code:t3_thread_wait"), Some("t3_thread_wait")),
            (Some("t3code__t3_thread_wait"), Some("t3_thread_wait")),
            (Some("t3code__"), None),
            (Some("html_render complete"), Some("html_render")),
            (
                Some("html_render\u{00a0}Completed\u{00a0}"),
                Some("html_render"),
            ),
            (Some("html_rendercomplete"), None),
            (Some("  complete"), None),
            (Some("t3-code-x_preview_open"), Some("preview_open")),
            (
                Some("t3-code-x_task_status_t3_thread_wait"),
                Some("t3_thread_wait"),
            ),
            (
                Some("t3code\u{00b7}t3_thread_wait\n"),
                Some("t3_thread_wait"),
            ),
            (Some("t3_thread_wait\u{2028}"), Some("t3_thread_wait")),
        ];
        for (input, expected) in cases {
            let result = resolve_t3_mcp_tool_id(input);
            assert_eq!(
                result.as_deref(),
                expected,
                "input {:?} -> expected {:?} got {:?}",
                input,
                expected,
                result
            );
        }
    }

    fn base_json() -> String {
        r#"{"threadId":"t1","nodeId":"n1","providerThreadId":null,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":1,"title":null,"startedAt":null,"completedAt":null,"updatedAt":"2026-01-01T00:10:00.000Z"}"#.to_owned()
    }

    fn make_item(extra: &str) -> ShellTurnItem {
        let mut base: serde_json::Value = serde_json::from_str(&base_json()).unwrap();
        let extra_val: serde_json::Value = serde_json::from_str(extra).unwrap();
        let base_obj = base.as_object_mut().unwrap();
        let extra_obj = extra_val.as_object().unwrap();
        for (k, v) in extra_obj {
            base_obj.insert(k.clone(), v.clone());
        }
        let s = serde_json::to_string(&base).unwrap();
        decode_shell_turn_item(&s).unwrap()
    }

    #[test]
    fn blocked_on_thread_wait_cases() {
        // helper to run case
        let b = base_json();
        let _ = b;
        let cases = vec![
            // 1 no active run
            (
                None,
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                ],
                false,
            ),
            // 2 waiting run
            (
                Some(("r", "waiting")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                ],
                false,
            ),
            // 3 one wait
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"mcp__t3-code__t3_thread_wait","input":{}}"#,
                ],
                true,
            ),
            // 4 no items
            (Some(("r", "running")), vec![], false),
            // 5 wait + command
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                    r#"{"id":"c","runId":"r","status":"running","type":"command_execution","input":"ls"}"#,
                ],
                false,
            ),
            // 6 wait + other run command
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"waiting","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                    r#"{"id":"c","runId":"r2","status":"running","type":"command_execution","input":"ls"}"#,
                ],
                true,
            ),
            // 7 wait + pending command
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                    r#"{"id":"c","runId":"r","status":"pending","type":"command_execution","input":"ls"}"#,
                ],
                true,
            ),
            // 8 wait + app_owned subagent
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                    r#"{"id":"s","runId":"r","status":"running","type":"subagent","subagentId":"sa","origin":"app_owned","driver":"codex","providerInstanceId":"codex","childThreadId":null,"prompt":"p","result":null}"#,
                ],
                true,
            ),
            // 9 wait + native subagent
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                    r#"{"id":"s","runId":"r","status":"running","type":"subagent","subagentId":"sa","origin":"provider_native","driver":"codex","providerInstanceId":"codex","childThreadId":null,"prompt":"p","result":null}"#,
                ],
                false,
            ),
            // 10 delegate wait
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"delegate_task","input":{"mode":"wait"}}"#,
                ],
                true,
            ),
            // 11 delegate background
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"delegate_task","input":{"mode":"background"}}"#,
                ],
                false,
            ),
            // 12 delegate array input
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"delegate_task","input":["wait"]}"#,
                ],
                false,
            ),
            // 13 wait + web_search
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                    r#"{"id":"w","runId":"r","status":"running","type":"web_search"}"#,
                ],
                false,
            ),
            // 14 other tool
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"running","type":"dynamic_tool","toolName":"html_render","input":{}}"#,
                ],
                false,
            ),
            // 15 pending wait only
            (
                Some(("r", "running")),
                vec![
                    r#"{"id":"i","runId":"r","status":"pending","type":"dynamic_tool","toolName":"t3_thread_wait","input":{}}"#,
                ],
                false,
            ),
        ];

        for (idx, (active, items_json, expected)) in cases.into_iter().enumerate() {
            let items: Vec<ShellTurnItem> = items_json.into_iter().map(make_item).collect();
            let result = derive_blocked_on_thread_wait(active, &items);
            assert_eq!(result, expected, "case {} failed", idx + 1);
        }
    }
}
