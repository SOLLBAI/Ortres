use std::collections::HashSet;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub model: String,
    #[serde(default)]
    pub options: Option<Vec<ProviderOptionSelection>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOptionSelection {
    pub id: String,
    pub value: ProviderOptionValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderOptionValue {
    String(String),
    Bool(bool),
}

fn canonical_options(selection: &ModelSelection) -> Vec<(String, String)> {
    let mut opts: Vec<(String, String)> = selection
        .options
        .as_ref()
        .map(|o| {
            o.iter()
                .map(|s| {
                    let v = match &s.value {
                        ProviderOptionValue::String(st) => st.clone(),
                        ProviderOptionValue::Bool(b) => b.to_string(),
                    };
                    (s.id.clone(), v)
                })
                .collect()
        })
        .unwrap_or_default();
    opts.sort_by(|a, b| {
        let ord = a.0.cmp(&b.0);
        if ord != std::cmp::Ordering::Equal {
            ord
        } else {
            a.1.cmp(&b.1)
        }
    });
    opts
}

pub fn model_selections_equal(left: &ModelSelection, right: &ModelSelection) -> bool {
    if left.instance_id != right.instance_id || left.model != right.model {
        return false;
    }
    canonical_options(left) == canonical_options(right)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnItem {
    #[serde(rename = "type")]
    pub item_type: String,
    #[serde(rename = "messageId")]
    pub message_id: String,
    #[serde(rename = "inputIntent")]
    pub input_intent: Option<String>,
    pub status: String,
    pub text: Option<String>,
    pub attachments: Option<Vec<serde_json::Value>>,
    #[serde(rename = "modelSwitch")]
    pub model_switch: Option<ModelSwitchInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSwitchInfo {
    pub from: ModelSelection,
    pub to: ModelSelection,
}

#[derive(Debug, Clone)]
pub struct Run {
    pub id: String,
    pub ordinal: i64,
    pub status: String,
    pub completed_at: Option<String>,
    pub context_handoff_id: Option<String>,
    pub user_message_id: String,
    pub model_selection: ModelSelection,
    pub started_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ThreadProjection {
    pub runs: Vec<Run>,
    pub turn_items: Vec<TurnItem>,
}

const IDLE_COMPACTION_TEXT: &str = "/compact";

fn is_compaction_message(
    text: &Option<String>,
    attachments: &Option<Vec<serde_json::Value>>,
) -> bool {
    let Some(t) = text else { return false };
    if t.trim().to_lowercase() != IDLE_COMPACTION_TEXT {
        return false;
    }
    let len = attachments.as_ref().map(|a| a.len()).unwrap_or(0);
    len == 0
}

pub fn is_shown_user_message_item(item: &TurnItem) -> bool {
    if item.item_type != "user_message" {
        return false;
    }
    if let Some(intent) = &item.input_intent
        && intent == "queued_turn"
        && item.status == "pending"
    {
        return false;
    }
    if item.message_id.starts_with("async-answer:") {
        return false;
    }
    if is_compaction_message(&item.text, &item.attachments) {
        return false;
    }
    true
}

pub fn is_model_switch_candidate(run: &Run) -> bool {
    run.status != "rolled_back" && run.status != "queued"
}

pub fn anchors_model_switch(run: &Run, shown_message_ids: &HashSet<String>) -> bool {
    if !is_model_switch_candidate(run) {
        return false;
    }
    shown_message_ids.contains(&run.user_message_id) || run.context_handoff_id.is_some()
}

fn run_ran_after(a: &Run, b: &Run) -> bool {
    match (&a.completed_at, &b.completed_at) {
        (None, None) => a.ordinal > b.ordinal,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(a_str), Some(b_str)) => {
            // Simplified: compare lexical, then ordinal
            if a_str == b_str {
                a.ordinal > b.ordinal
            } else {
                a_str > b_str
            }
        }
    }
}

pub fn model_switch_since(
    projection: &ThreadProjection,
    to: &ModelSelection,
    baseline: Option<&ModelSelection>,
) -> Option<ModelSwitchInfo> {
    let shown: HashSet<String> = projection
        .turn_items
        .iter()
        .filter(|item| item.item_type == "user_message" && is_shown_user_message_item(item))
        .map(|item| item.message_id.clone())
        .collect();

    let mut previous: Option<&Run> = None;
    for run in &projection.runs {
        if !anchors_model_switch(run, &shown) {
            continue;
        }
        match previous {
            None => previous = Some(run),
            Some(prev) => {
                if run_ran_after(run, prev) {
                    previous = Some(run);
                }
            }
        }
    }

    let from = previous.map(|r| &r.model_selection).or(baseline);

    match from {
        None => None,
        Some(f) => {
            if model_selections_equal(f, to) {
                None
            } else {
                Some(ModelSwitchInfo {
                    from: f.clone(),
                    to: to.clone(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance_id() -> String {
        "codex".to_string()
    }
    fn selection(model: &str) -> ModelSelection {
        ModelSelection {
            instance_id: instance_id(),
            model: model.to_string(),
            options: None,
        }
    }
    fn run(message: &str, ordinal: i64, model: &str, status: &str) -> Run {
        Run {
            id: format!("run-{}", ordinal),
            ordinal,
            status: status.to_string(),
            completed_at: None,
            context_handoff_id: None,
            user_message_id: message.to_string(),
            model_selection: selection(model),
            started_at: None,
        }
    }
    fn shown(messages: &[&str]) -> Vec<TurnItem> {
        messages
            .iter()
            .map(|m| TurnItem {
                item_type: "user_message".to_string(),
                message_id: m.to_string(),
                input_intent: Some("turn_start".to_string()),
                status: "completed".to_string(),
                text: Some(m.to_string()),
                attachments: Some(vec![]),
                model_switch: None,
            })
            .collect()
    }

    #[test]
    fn measures_from_latest_run_whose_message_is_in_timeline() {
        let projection = ThreadProjection {
            runs: vec![
                run("first", 1, "a", "completed"),
                run("failed", 2, "b", "failed"),
                run("queued", 3, "c", "queued"),
                run("undone", 4, "d", "rolled_back"),
            ],
            turn_items: shown(&["first", "failed", "queued", "undone"]),
        };
        let result = model_switch_since(&projection, &selection("a"), None);
        assert_eq!(
            result,
            Some(ModelSwitchInfo {
                from: selection("b"),
                to: selection("a")
            })
        );
    }

    #[test]
    fn skips_messages_clients_hide() {
        let pending = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "pending".to_string(),
            input_intent: Some("queued_turn".to_string()),
            status: "pending".to_string(),
            text: Some("pending".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let compact = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "/compact".to_string(),
            input_intent: Some("turn_start".to_string()),
            status: "completed".to_string(),
            text: Some("/compact".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let answer = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "async-answer:question".to_string(),
            input_intent: Some("turn_start".to_string()),
            status: "completed".to_string(),
            text: Some("async-answer:question".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let first = TurnItem {
            item_type: "user_message".to_string(),
            message_id: "first".to_string(),
            input_intent: Some("turn_start".to_string()),
            status: "completed".to_string(),
            text: Some("first".to_string()),
            attachments: Some(vec![]),
            model_switch: None,
        };
        let projection = ThreadProjection {
            runs: vec![
                run("first", 1, "a", "completed"),
                run("pending", 2, "b", "cancelled"),
                run("/compact", 3, "c", "completed"),
                run("async-answer:question", 4, "d", "completed"),
            ],
            turn_items: vec![first, pending, compact, answer],
        };
        let result = model_switch_since(&projection, &selection("c"), None);
        assert_eq!(
            result,
            Some(ModelSwitchInfo {
                from: selection("a"),
                to: selection("c")
            })
        );
    }

    #[test]
    fn counts_wake_whose_handoff_row_shows_swap() {
        let mut wake = run("wake", 2, "other", "completed");
        wake.context_handoff_id = Some("handoff".to_string());
        let projection = ThreadProjection {
            runs: vec![run("first", 1, "a", "completed"), wake],
            turn_items: shown(&["first"]),
        };
        let result = model_switch_since(&projection, &selection("other"), None);
        assert_eq!(result, None);
    }

    #[test]
    fn records_nothing_for_first_run_or_unchanged_selection() {
        let projection = ThreadProjection {
            runs: vec![],
            turn_items: vec![],
        };
        assert_eq!(model_switch_since(&projection, &selection("a"), None), None);
        assert_eq!(
            model_switch_since(&projection, &selection("a"), Some(&selection("b"))),
            Some(ModelSwitchInfo {
                from: selection("b"),
                to: selection("a")
            })
        );
        let projection2 = ThreadProjection {
            runs: vec![run("first", 1, "a", "completed")],
            turn_items: shown(&["first"]),
        };
        assert_eq!(
            model_switch_since(&projection2, &selection("a"), None),
            None
        );
    }
}
