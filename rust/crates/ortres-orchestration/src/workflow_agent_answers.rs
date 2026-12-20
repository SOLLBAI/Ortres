#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/workflowAgentAnswers.ts`.

use serde_json::Value;

/// The metadata read from a Claude workflow's assistant lines: `effort` and `speed` come from
/// `OrchestrationV2WorkflowAgent`; `messageId` is added here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowAgentMetadata {
    pub effort: Option<String>,
    pub speed: Option<String>,
    pub message_id: Option<String>,
}

/// `field` from `unknownField.ts`: property access on objects, `None` otherwise.
fn field<'a>(source: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    source
        .and_then(Value::as_object)
        .and_then(|object| object.get(key))
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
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

/// `text` from `unknownField.ts`: a trimmed non-empty string, else `None`.
fn text(value: Option<&Value>) -> Option<String> {
    let Value::String(value) = value? else {
        return None;
    };
    let trimmed = value.trim_matches(is_js_space);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `mergeWorkflowAgentMetadata`. `None` in `previous` fields = omitted keys in TS.
pub fn merge_workflow_agent_metadata(
    lines: &[Value],
    previous: WorkflowAgentMetadata,
) -> WorkflowAgentMetadata {
    let mut metadata = previous;
    for entry in lines {
        if field(Some(entry), "type").and_then(Value::as_str) != Some("assistant")
            || field(Some(entry), "isMeta") == Some(&Value::Bool(true))
            || field(Some(entry), "isApiErrorMessage") == Some(&Value::Bool(true))
        {
            continue;
        }
        let message = field(Some(entry), "message");
        let message_id = text(field(message, "id"));
        let effort = text(field(Some(entry), "effort"));
        let speed = text(field(field(message, "usage"), "speed"));
        // A split message keeps the metadata an earlier read already found; a new response
        // (another id, or none) starts clean, and omitted keys are cleared.
        let mut next = if message_id.is_some() && message_id == metadata.message_id {
            metadata
        } else {
            WorkflowAgentMetadata {
                effort: None,
                speed: None,
                message_id: None,
            }
        };
        if message_id.is_some() {
            next.message_id = message_id;
        }
        if effort.is_some() {
            next.effort = effort;
        }
        if speed.is_some() {
            next.speed = speed;
        }
        metadata = next;
    }
    metadata
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::{WorkflowAgentMetadata, merge_workflow_agent_metadata};

    fn metadata(
        message_id: Option<&str>,
        effort: Option<&str>,
        speed: Option<&str>,
    ) -> WorkflowAgentMetadata {
        WorkflowAgentMetadata {
            effort: effort.map(str::to_string),
            speed: speed.map(str::to_string),
            message_id: message_id.map(str::to_string),
        }
    }

    fn lines(text: &str) -> Vec<Value> {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn keeps_effort_and_speed_across_reads_of_a_split_assistant_message() {
        let first = merge_workflow_agent_metadata(
            &lines(
                r#"[{"type":"assistant","effort":"xhigh","message":{"id":"a","content":[],"usage":{"speed":"standard"}}}]"#,
            ),
            metadata(None, None, None),
        );
        assert_eq!(first, metadata(Some("a"), Some("xhigh"), Some("standard")));

        let second = merge_workflow_agent_metadata(
            &lines(
                r#"[{"type":"assistant","message":{"id":"a","content":[{"type":"text","text":"Done"}]}}]"#,
            ),
            first.clone(),
        );
        assert_eq!(second, first);

        assert_eq!(merge_workflow_agent_metadata(&[], first.clone()), first);
    }

    #[test]
    fn ignores_bookkeeping_and_api_errors_without_clearing_prior_metadata() {
        let prior = metadata(Some("a"), Some("max"), Some("standard"));
        let merged = merge_workflow_agent_metadata(
            &lines(
                r#"[
                    {"type":"user","effort":"high","message":{"usage":{"speed":"fast"}}},
                    {"type":"assistant","isMeta":true,"effort":"high"},
                    {"type":"assistant","isApiErrorMessage":true,"message":{"id":"error"}},
                    {"type":"assistant","effort":1,"message":{"id":"a","usage":{"speed":false}}}
                ]"#,
            ),
            prior.clone(),
        );
        assert_eq!(merged, prior);
    }

    #[test]
    fn clears_omitted_metadata_for_a_new_response_with_a_new_id() {
        let prior = metadata(Some("a"), Some("max"), Some("standard"));
        let merged = merge_workflow_agent_metadata(
            &lines(r#"[{"type":"assistant","message":{"id":"b","content":[]}}]"#),
            prior,
        );
        assert_eq!(merged, metadata(Some("b"), None, None));
    }

    #[test]
    fn clears_omitted_metadata_for_a_new_response_without_an_id() {
        let prior = metadata(Some("a"), Some("max"), Some("standard"));
        let merged = merge_workflow_agent_metadata(
            &lines(r#"[{"type":"assistant","message":{"content":[]}}]"#),
            prior,
        );
        assert_eq!(merged, metadata(None, None, None));
    }
}
