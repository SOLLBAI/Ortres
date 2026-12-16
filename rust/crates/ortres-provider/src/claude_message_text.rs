#![allow(dead_code)]
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CLAUDE_GOAL_SET_PREFIX: &str = "Goal set: ";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderGoal {
    pub objective: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_used_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalChange {
    Unchanged,
    Cleared,
    Set(ProviderGoal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeText {
    pub native_item_id: String,
    pub text: String,
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn js_trim(s: &str) -> String {
    s.trim_matches(is_js_space).to_owned()
}

pub fn text_from_claude_content(content: &Value) -> String {
    let arr = match content.as_array() {
        Some(a) => a,
        None => return String::new(),
    };
    let mut out = String::new();
    for el in arr {
        if el.get("type").and_then(|t| t.as_str()) == Some("text")
            && let Some(txt) = el.get("text").and_then(|t| t.as_str())
        {
            out.push_str(txt);
        }
    }
    out
}

pub fn claude_writes_updates_as_thinking(model: &str) -> bool {
    let bytes = model.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if &bytes[i..i + 7] == b"claude-" {
            let mut j = i + 7;
            let start_letters = j;
            while j < bytes.len() && bytes[j].is_ascii_lowercase() {
                j += 1;
            }
            if j == start_letters || j >= bytes.len() || bytes[j] != b'-' {
                i += 1;
                continue;
            }
            j += 1;
            let major_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if major_start == j {
                i += 1;
                continue;
            }
            let major_str = &model[major_start..j];
            let major: i64 = match major_str.parse() {
                Ok(v) => v,
                Err(_) => {
                    i += 1;
                    continue;
                }
            };
            let mut minor_val: Option<i64> = None;
            if j < bytes.len() && bytes[j] == b'-' {
                let after = j + 1;
                if after < bytes.len() && bytes[after].is_ascii_digit() {
                    if after + 1 < bytes.len()
                        && bytes[after + 1].is_ascii_digit()
                        && (after + 2 >= bytes.len() || !bytes[after + 2].is_ascii_digit())
                    {
                        if let Ok(v) = model[after..after + 2].parse::<i64>() {
                            minor_val = Some(v);
                        }
                    } else if (after + 1 >= bytes.len() || !bytes[after + 1].is_ascii_digit())
                        && let Ok(v) = model[after..after + 1].parse::<i64>()
                    {
                        minor_val = Some(v);
                    }
                }
            }
            return major > 5 || (major == 5 && minor_val.unwrap_or(0) >= 1);
        }
        i += 1;
    }
    false
}

pub fn is_claude_goal_acknowledgement(message: &Value) -> bool {
    if message.get("type").and_then(|v| v.as_str()) != Some("assistant") {
        return false;
    }
    if !message
        .get("parent_tool_use_id")
        .is_some_and(|v| v.is_null())
    {
        return false;
    }
    let model = message
        .get("message")
        .and_then(|m| m.get("model"))
        .and_then(|v| v.as_str());
    if model != Some("<synthetic>") {
        return false;
    }
    let content = match message.get("message").and_then(|m| m.get("content")) {
        Some(c) => c,
        None => return false,
    };
    let text = text_from_claude_content(content);
    let trimmed = js_trim(&text);
    trimmed.starts_with("Goal set: ") || trimmed.starts_with("Goal cleared: ")
}

fn empty_goal() -> ProviderGoal {
    ProviderGoal {
        objective: String::new(),
        status: String::new(),
        tokens_used: None,
        token_budget: None,
        time_used_seconds: None,
        checks: None,
        last_check: None,
    }
}

pub fn next_claude_goal(current: Option<&ProviderGoal>, message: &Value) -> GoalChange {
    if message.get("type").and_then(|v| v.as_str()) == Some("system")
        && message.get("subtype").and_then(|v| v.as_str()) == Some("informational")
        && let Some(content) = message.get("content").and_then(|v| v.as_str())
        && content.starts_with("Goal cleared after an unrecoverable error (")
    {
        return GoalChange::Cleared;
    }

    if message.get("type").and_then(|v| v.as_str()) == Some("assistant") {
        let parent_null = message
            .get("parent_tool_use_id")
            .is_some_and(|v| v.is_null());
        let model = message
            .get("message")
            .and_then(|m| m.get("model"))
            .and_then(|v| v.as_str());
        if !parent_null || model != Some("<synthetic>") {
            return GoalChange::Unchanged;
        }
        let content = match message.get("message").and_then(|m| m.get("content")) {
            Some(c) => c,
            None => return GoalChange::Unchanged,
        };
        let text_raw = text_from_claude_content(content);
        let text = js_trim(&text_raw);

        if let Some(stripped) = text.strip_prefix("Goal set: ") {
            let objective = js_trim(stripped);
            if objective.is_empty() {
                return GoalChange::Unchanged;
            }
            return GoalChange::Set(ProviderGoal {
                objective,
                status: "active".to_owned(),
                tokens_used: None,
                token_budget: None,
                time_used_seconds: None,
                checks: Some(0),
                last_check: None,
            });
        }
        if text.starts_with("Goal cleared: ") || text == "No goal set" {
            return GoalChange::Cleared;
        }
        if let Some(after_prefix) = text.strip_prefix("Goal active: ") {
            let mut best: Option<(String, Option<u64>)> = None;
            let mut search_start = 0;
            while let Some(idx) = after_prefix[search_start..].find(" (") {
                let obj_end = search_start + idx;
                let objective_candidate = &after_prefix[..obj_end];
                if objective_candidate.is_empty() {
                    search_start = obj_end + 2;
                    continue;
                }
                let rest = &after_prefix[obj_end + 2..];
                if rest.starts_with("not yet evaluated)") {
                    best = Some((objective_candidate.to_owned(), None));
                    break;
                } else {
                    let mut digit_end = 0;
                    for (i, ch) in rest.chars().enumerate() {
                        if ch.is_ascii_digit() {
                            digit_end = i + 1;
                        } else {
                            break;
                        }
                    }
                    if digit_end > 0 {
                        let after_digits = &rest[digit_end..];
                        if after_digits.starts_with(" turn)") || after_digits.starts_with(" turns)")
                        {
                            let num: u64 = rest[..digit_end].parse().unwrap_or(0);
                            best = Some((objective_candidate.to_owned(), Some(num)));
                            break;
                        }
                    }
                }
                search_start = obj_end + 2;
            }
            if let Some((objective, checks_opt)) = best {
                let mut base = if let Some(cur) = current {
                    if cur.objective == objective {
                        cur.clone()
                    } else {
                        empty_goal()
                    }
                } else {
                    empty_goal()
                };
                base.objective = objective;
                base.status = "active".to_owned();
                base.checks = Some(checks_opt.unwrap_or(0));
                return GoalChange::Set(base);
            } else {
                return GoalChange::Unchanged;
            }
        }
        return GoalChange::Unchanged;
    }

    if message.get("type").and_then(|v| v.as_str()) != Some("user") {
        return GoalChange::Unchanged;
    }
    if !message
        .get("parent_tool_use_id")
        .is_some_and(|v| v.is_null())
    {
        return GoalChange::Unchanged;
    }
    if message.get("isSynthetic").and_then(|v| v.as_bool()) != Some(true) {
        return GoalChange::Unchanged;
    }
    let cur = match current {
        Some(c) => c,
        None => return GoalChange::Unchanged,
    };
    let prefix = format!("Stop hook feedback:\n[{}]: ", cur.objective);
    let content_val = match message.get("message").and_then(|m| m.get("content")) {
        Some(v) => v,
        None => return GoalChange::Unchanged,
    };
    let text = if let Some(s) = content_val.as_str() {
        s.to_owned()
    } else {
        text_from_claude_content(content_val)
    };
    if !text.starts_with(&prefix) {
        return GoalChange::Unchanged;
    }
    let after = &text[prefix.len()..];
    let last_check = js_trim(after);
    let mut new_goal = cur.clone();
    new_goal.status = "active".to_owned();
    new_goal.checks = Some(cur.checks.unwrap_or(0) + 1);
    new_goal.last_check = Some(last_check);
    GoalChange::Set(new_goal)
}

pub fn normalize_claude_result_text(text: &str) -> String {
    let mut out = String::new();
    let mut in_ws = false;
    for ch in text.chars() {
        if is_js_space(ch) {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    js_trim(&out)
}

pub fn assistant_text_from_sdk_message(message: &Value) -> Option<NativeText> {
    if message.get("type").and_then(|v| v.as_str()) != Some("assistant") {
        return None;
    }
    let uuid = message
        .get("uuid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let content = message.get("message").and_then(|m| m.get("content"))?;
    let text = text_from_claude_content(content);
    Some(NativeText {
        native_item_id: uuid,
        text,
    })
}

pub fn result_text_from_sdk_message(message: &Value) -> Option<NativeText> {
    if message.get("type").and_then(|v| v.as_str()) != Some("result") {
        return None;
    }
    if message.get("subtype").and_then(|v| v.as_str()) != Some("success") {
        return None;
    }
    let uuid = message
        .get("uuid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_owned();
    let result = message.get("result").and_then(|v| v.as_str())?.to_owned();
    Some(NativeText {
        native_item_id: uuid,
        text: result,
    })
}

pub fn normalize_claude_session_title(title: Option<&str>) -> Option<String> {
    let t = title?;
    let trimmed = js_trim(t);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn syn(text: &str) -> Value {
        json!({"type":"assistant","parent_tool_use_id":null,"uuid":"u1","message":{"model":"<synthetic>","content":[{"type":"text","text":text}]}})
    }

    fn cur_goal() -> ProviderGoal {
        ProviderGoal {
            objective: "Ship it".to_owned(),
            status: "active".to_owned(),
            tokens_used: Some(10),
            token_budget: None,
            time_used_seconds: None,
            checks: Some(2),
            last_check: None,
        }
    }

    #[test]
    fn thinking_models() {
        let trues = vec![
            "claude-opus-5-1",
            "claude-opus-6",
            "claude-haiku-45",
            "us.anthropic.claude-opus-5-1-v1:0",
            "x-claude-3-opus claude-fable-5-2",
            "claude-opus-5-01",
        ];
        for m in trues {
            assert!(
                claude_writes_updates_as_thinking(m),
                "expected true for {}",
                m
            );
        }
        let falses = vec![
            "claude-opus-5",
            "claude-sonnet-4-5-20250929",
            "claude-opus-5-20251101",
            "claude-opus-5-123",
            "claude-3-5-sonnet",
            "claude-Opus-5-1",
            "",
        ];
        for m in falses {
            assert!(
                !claude_writes_updates_as_thinking(m),
                "expected false for {}",
                m
            );
        }
    }

    #[test]
    fn goals() {
        assert_eq!(
            next_claude_goal(None, &syn("  Goal set:   Ship it  ")),
            GoalChange::Set(ProviderGoal {
                objective: "Ship it".to_owned(),
                status: "active".to_owned(),
                tokens_used: None,
                token_budget: None,
                time_used_seconds: None,
                checks: Some(0),
                last_check: None
            })
        );
        assert_eq!(
            next_claude_goal(None, &syn("Goal set: ")),
            GoalChange::Unchanged
        );
        let cur = cur_goal();
        assert_eq!(
            next_claude_goal(Some(&cur), &syn("Goal cleared: done")),
            GoalChange::Cleared
        );
        assert_eq!(
            next_claude_goal(Some(&cur), &syn("No goal set")),
            GoalChange::Cleared
        );
        assert_eq!(
            next_claude_goal(Some(&cur), &syn("Goal active: Ship it (3 turns) more")),
            GoalChange::Set(ProviderGoal {
                objective: "Ship it".to_owned(),
                status: "active".to_owned(),
                tokens_used: Some(10),
                checks: Some(3),
                ..cur_goal()
            })
        );
        let set = next_claude_goal(Some(&cur), &syn("Goal active: Ship it (3 turns) more"));
        if let GoalChange::Set(g) = set {
            assert_eq!(
                serde_json::to_string(&g).unwrap(),
                r#"{"objective":"Ship it","status":"active","tokensUsed":10,"checks":3}"#
            );
        } else {
            panic!("expected Set");
        }

        assert_eq!(
            next_claude_goal(
                Some(&cur),
                &syn("Goal active: Other thing (not yet evaluated)")
            ),
            GoalChange::Set(ProviderGoal {
                objective: "Other thing".to_owned(),
                status: "active".to_owned(),
                tokens_used: None,
                token_budget: None,
                time_used_seconds: None,
                checks: Some(0),
                last_check: None
            })
        );
        assert_eq!(
            next_claude_goal(None, &syn("Goal active: Multi\nline (1 turn)")),
            GoalChange::Set(ProviderGoal {
                objective: "Multi\nline".to_owned(),
                status: "active".to_owned(),
                checks: Some(1),
                ..ProviderGoal {
                    objective: String::new(),
                    status: String::new(),
                    tokens_used: None,
                    token_budget: None,
                    time_used_seconds: None,
                    checks: None,
                    last_check: None
                }
            })
        );
        assert_eq!(
            next_claude_goal(Some(&cur), &syn("Goal active: Ship it (x turns)")),
            GoalChange::Unchanged
        );
        assert_eq!(
            next_claude_goal(
                None,
                &json!({"type":"assistant","parent_tool_use_id":"p","uuid":"u1","message":{"model":"<synthetic>","content":[{"type":"text","text":"Goal set: X"}]}})
            ),
            GoalChange::Unchanged
        );
        assert_eq!(
            next_claude_goal(
                None,
                &json!({"type":"assistant","parent_tool_use_id":null,"uuid":"u1","message":{"model":"claude-opus-5","content":[{"type":"text","text":"Goal set: X"}]}})
            ),
            GoalChange::Unchanged
        );
        assert_eq!(
            next_claude_goal(
                Some(&cur),
                &json!({"type":"system","subtype":"informational","content":"Goal cleared after an unrecoverable error (billing)"})
            ),
            GoalChange::Cleared
        );
        assert_eq!(
            next_claude_goal(
                Some(&cur),
                &json!({"type":"user","parent_tool_use_id":null,"isSynthetic":true,"message":{"role":"user","content":"Stop hook feedback:\n[Ship it]:   tests still fail  "}})
            ),
            GoalChange::Set(ProviderGoal {
                objective: "Ship it".to_owned(),
                status: "active".to_owned(),
                tokens_used: Some(10),
                checks: Some(3),
                last_check: Some("tests still fail".to_owned()),
                ..cur_goal()
            })
        );
        assert_eq!(
            next_claude_goal(
                Some(&ProviderGoal {
                    objective: "Ship it".to_owned(),
                    status: "active".to_owned(),
                    ..ProviderGoal {
                        objective: String::new(),
                        status: String::new(),
                        tokens_used: None,
                        token_budget: None,
                        time_used_seconds: None,
                        checks: None,
                        last_check: None
                    }
                }),
                &json!({"type":"user","parent_tool_use_id":null,"isSynthetic":true,"message":{"role":"user","content":[{"type":"text","text":"Stop hook feedback:\n[Ship it]: "},{"type":"text","text":"x"}]}})
            ),
            GoalChange::Set(ProviderGoal {
                objective: "Ship it".to_owned(),
                status: "active".to_owned(),
                checks: Some(1),
                last_check: Some("x".to_owned()),
                ..ProviderGoal {
                    objective: String::new(),
                    status: String::new(),
                    tokens_used: None,
                    token_budget: None,
                    time_used_seconds: None,
                    checks: None,
                    last_check: None
                }
            })
        );
        assert_eq!(
            next_claude_goal(
                Some(&cur),
                &json!({"type":"user","parent_tool_use_id":null,"isSynthetic":false,"message":{"role":"user","content":"Stop hook feedback:\n[Ship it]: x"}})
            ),
            GoalChange::Unchanged
        );
        assert_eq!(
            next_claude_goal(
                None,
                &json!({"type":"user","parent_tool_use_id":null,"isSynthetic":true,"message":{"role":"user","content":"Stop hook feedback:\n[Ship it]: x"}})
            ),
            GoalChange::Unchanged
        );
        assert_eq!(
            next_claude_goal(
                Some(&cur),
                &json!({"type":"user","parent_tool_use_id":null,"isSynthetic":true,"message":{"role":"user","content":"Stop hook feedback:\n[Other]: x"}})
            ),
            GoalChange::Unchanged
        );
    }

    #[test]
    fn acknowledgement() {
        assert!(is_claude_goal_acknowledgement(&syn("Goal set: X")));
        assert!(is_claude_goal_acknowledgement(&syn(" Goal cleared: y")));
        assert!(!is_claude_goal_acknowledgement(&syn("No goal set")));
        assert!(!is_claude_goal_acknowledgement(
            &json!({"type":"assistant","parent_tool_use_id":"p","uuid":"u1","message":{"model":"<synthetic>","content":[{"type":"text","text":"Goal set: X"}]}})
        ));
    }

    #[test]
    fn text_helpers() {
        let content = json!([{"type":"text","text":"a"},{"type":"thinking","thinking":"t"},{"type":"tool_use","id":"x","name":"n","input":{}},{"type":"text","text":"b"}]);
        assert_eq!(text_from_claude_content(&content), "ab");
        assert_eq!(normalize_claude_result_text("  a \n\t b  "), "a b");
        assert_eq!(normalize_claude_result_text("x\u{a0}\u{2028}y"), "x y");
        assert_eq!(normalize_claude_result_text(""), "");
    }

    #[test]
    fn native_text() {
        assert_eq!(
            assistant_text_from_sdk_message(&syn("hi")),
            Some(NativeText {
                native_item_id: "u1".to_owned(),
                text: "hi".to_owned()
            })
        );
        assert_eq!(
            assistant_text_from_sdk_message(&json!({"type":"user"})),
            None
        );
        assert_eq!(
            result_text_from_sdk_message(
                &json!({"type":"result","subtype":"success","uuid":"r1","result":"final"})
            ),
            Some(NativeText {
                native_item_id: "r1".to_owned(),
                text: "final".to_owned()
            })
        );
        assert_eq!(
            result_text_from_sdk_message(
                &json!({"type":"result","subtype":"error_during_execution","uuid":"r2"})
            ),
            None
        );
    }

    #[test]
    fn title() {
        assert_eq!(
            normalize_claude_session_title(Some("  Fix bug ")),
            Some("Fix bug".to_owned())
        );
        assert_eq!(normalize_claude_session_title(Some("   ")), None);
        assert_eq!(normalize_claude_session_title(None), None);
    }

    fn empty_goal() -> ProviderGoal {
        ProviderGoal {
            objective: String::new(),
            status: String::new(),
            tokens_used: None,
            token_budget: None,
            time_used_seconds: None,
            checks: None,
            last_check: None,
        }
    }
}
