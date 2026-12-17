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

pub const T3_MCP_SERVER_ALIASES: &[&str] = &[
    "t3-code",
    "t3_code",
    "t3code",
    "t3-code-direct",
    "t3_code_direct",
];

pub fn is_t3_mcp_tool_name(name: &str) -> bool {
    T3_MCP_TOOL_NAMES.contains(&name)
}

fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn has_line_terminator(s: &str) -> bool {
    s.chars()
        .any(|c| c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}')
}

fn normalize_t3_mcp_tool_label(value: &str) -> String {
    let mut t = value.trim_end_matches(js_space).to_owned();
    let lower = t.to_ascii_lowercase();
    let mut cut_pos: Option<usize> = None;
    if lower.ends_with("completed") {
        let start = lower.len() - "completed".len();
        if start > 0 && t[..start].chars().last().is_some_and(js_space) {
            cut_pos = Some(start);
        }
    } else if lower.ends_with("complete")
        && let Some(start) = lower.len().checked_sub("complete".len())
        && start > 0
        && t[..start].chars().last().is_some_and(js_space)
    {
        cut_pos = Some(start);
    }
    if let Some(pos) = cut_pos {
        t.truncate(pos);
        while t.chars().last().is_some_and(js_space) {
            t.pop();
        }
    }
    t.trim_matches(js_space).to_owned()
}

pub fn parse_t3_mcp_tool_name(value: &str) -> Option<String> {
    let label = normalize_t3_mcp_tool_label(value);
    if label.is_empty() {
        return None;
    }

    if label.len() >= 5 && label[..5].eq_ignore_ascii_case("mcp__") {
        let rest = &label[5..];
        if !has_line_terminator(rest) {
            for i in 1..rest.len() {
                if rest.len() > i + 1 && &rest[i..i + 2] == "__" && !rest[i + 2..].is_empty() {
                    let server = &rest[..i];
                    let tool = &rest[i + 2..];
                    if T3_MCP_SERVER_ALIASES
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(server))
                    {
                        return Some(tool.to_owned());
                    } else {
                        return None;
                    }
                }
            }
        }
    }

    for direct in &[
        "t3-code-direct",
        "t3_code_direct",
        "t3-code_direct",
        "t3_code-direct",
    ] {
        if label.len() >= direct.len() && label[..direct.len()].eq_ignore_ascii_case(direct) {
            let rest = &label[direct.len()..];
            if let Some(tool) = parse_step2_separator(rest)
                && !tool.is_empty()
                && !has_line_terminator(&tool)
            {
                return Some(tool);
            }
        }
    }
    for spelling in &["t3-code", "t3_code", "t3code"] {
        if label.len() >= spelling.len() && label[..spelling.len()].eq_ignore_ascii_case(spelling) {
            let rest = &label[spelling.len()..];
            if let Some(tool) = parse_step2_separator(rest)
                && !tool.is_empty()
                && !has_line_terminator(&tool)
            {
                return Some(tool);
            }
        }
    }

    let candidate = if let Some(tool) = parse_step3(&label) {
        tool
    } else {
        label.clone()
    };

    if is_t3_mcp_tool_name(&candidate) {
        return Some(candidate);
    }

    if !label.to_ascii_lowercase().starts_with("t3-code-") {
        return None;
    }

    let mut best: Option<String> = None;
    let mut best_len = 0usize;
    for &name in T3_MCP_TOOL_NAMES {
        let suffix = format!("_{name}");
        if label.ends_with(&suffix) && name.len() > best_len {
            best_len = name.len();
            best = Some(name.to_owned());
        }
    }
    best
}

fn parse_step2_separator(rest: &str) -> Option<String> {
    if rest.is_empty() {
        return None;
    }
    let mut chars = rest.chars();
    let first = chars.next()?;
    if first == '.' || first == ':' || first == '/' {
        let tool = &rest[first.len_utf8()..];
        if tool.is_empty() {
            return None;
        }
        return Some(tool.to_owned());
    }
    let chars_vec: Vec<char> = rest.chars().collect();
    let mut idx = 0;
    while idx < chars_vec.len() && js_space(chars_vec[idx]) {
        idx += 1;
    }
    if idx < chars_vec.len() && chars_vec[idx] == '·' {
        idx += 1;
        let mut last_space_char: Option<char> = None;
        while idx < chars_vec.len() && js_space(chars_vec[idx]) {
            last_space_char = Some(chars_vec[idx]);
            idx += 1;
        }
        let tool = chars_vec[idx..].iter().collect::<String>();
        if tool.is_empty() {
            {
                let last = last_space_char?;
                return Some(last.to_string());
            }
        }
        return Some(tool);
    }
    None
}

fn parse_step3(label: &str) -> Option<String> {
    let chars: Vec<char> = label.chars().collect();
    let mut idx = 0;

    if chars.len() >= 3
        && chars[0].eq_ignore_ascii_case(&'m')
        && chars[1].eq_ignore_ascii_case(&'c')
        && chars[2].eq_ignore_ascii_case(&'p')
    {
        let mut dash_count = 0;
        let mut j = 3;
        while j < chars.len() && (chars[j] == '-' || chars[j] == '_') && dash_count < 2 {
            dash_count += 1;
            j += 1;
        }
        if dash_count >= 1 {
            if j < chars.len() && chars[j].eq_ignore_ascii_case(&'t') {
                idx = j;
            } else {
                return None;
            }
        }
    }

    if chars.len() < idx + 2 {
        return None;
    }
    if !chars[idx].eq_ignore_ascii_case(&'t') || chars[idx + 1] != '3' {
        return None;
    }
    idx += 2;
    if idx < chars.len() && (chars[idx] == '-' || chars[idx] == '_' || chars[idx] == ' ') {
        idx += 1;
    }
    if chars.len() < idx + 4 {
        return None;
    }
    if chars[idx..idx + 4]
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect::<String>()
        != "code"
    {
        return None;
    }
    idx += 4;
    if idx >= chars.len() {
        return None;
    }
    let tool_start;
    if idx + 1 < chars.len() && chars[idx] == '_' && chars[idx + 1] == '_' {
        if idx + 2 >= chars.len() {
            return None;
        }
        tool_start = idx + 2;
    } else {
        let sep = chars[idx];
        if sep == '-' || sep == '_' || sep == '.' || sep == ':' || sep == '/' || sep == ' ' {
            tool_start = idx + 1;
        } else {
            return None;
        }
    }
    if tool_start >= chars.len() {
        return None;
    }
    let tool: String = chars[tool_start..].iter().collect();
    if tool.is_empty() || has_line_terminator(&tool) {
        return None;
    }
    Some(tool)
}

pub fn resolve_t3_mcp_tool_id(tool_name: Option<&str>) -> Option<String> {
    let name = tool_name?;
    let parsed = parse_t3_mcp_tool_name(name)?;
    if is_t3_mcp_tool_name(&parsed) {
        Some(parsed)
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(T3_MCP_TOOL_NAMES.len(), 116);
        assert_eq!(T3_MCP_TOOL_NAMES[0], "link_pull_request");
        assert_eq!(T3_MCP_TOOL_NAMES[115], "send_to_user");
        assert!(is_t3_mcp_tool_name("delegate_task"));
        assert!(!is_t3_mcp_tool_name("Delegate_task"));
    }

    #[test]
    fn resolve() {
        let cases: Vec<(Option<&str>, Option<&str>)> = vec![
            (Some("mcp__t3-code__delegate_task"), Some("delegate_task")),
            (Some("mcp__T3_CODE_DIRECT__t3_queue"), Some("t3_queue")),
            (Some("mcp__other__delegate_task"), None),
            (Some("t3-code.delegate_task"), Some("delegate_task")),
            (Some("T3Code: send_to_user"), None),
            (Some("t3code · html_preview"), Some("html_preview")),
            (Some("mcp-t3code_t3_queue"), Some("t3_queue")),
            (Some("t3 code/html_render"), Some("html_render")),
            (Some("delegate_task"), Some("delegate_task")),
            (Some("delegate_task completed"), Some("delegate_task")),
            (Some("t3-code-thread_9_send_to_user"), Some("send_to_user")),
            (Some("t3-code-x_unknown"), None),
            (Some("nope"), None),
            (Some("mcp__t3-code__nope"), None),
            (None, None),
            (Some("t3_code__delegate_task"), Some("delegate_task")),
            (Some("  delegate_task Complete  "), Some("delegate_task")),
            (Some("t3-code.nope"), None),
        ];
        for (input, expected) in cases {
            let got = resolve_t3_mcp_tool_id(input);
            assert_eq!(got.as_deref(), expected, "input {:?}", input);
        }
    }
}
