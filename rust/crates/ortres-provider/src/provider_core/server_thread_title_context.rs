#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/threadTitleContext.ts`.
//!
//! `formatThreadTitleContext` is NOT DONE here: it calls
//! `isAttachmentOnlyBootstrapPrompt` from `packages/shared/src/composerContextReferences.ts`,
//! which is not ported to Rust yet (listed under NOT DONE / QUESTIONS in the issue).

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadTitleMessageRole {
    User,
    Assistant,
    System,
    Reasoning,
}

impl ThreadTitleMessageRole {
    pub fn as_upper(self) -> &'static str {
        match self {
            Self::User => "USER",
            Self::Assistant => "ASSISTANT",
            Self::System => "SYSTEM",
            Self::Reasoning => "REASONING",
        }
    }
}

/// `ThreadTitleMessage`. `attachments` uses `Value` because `ChatAttachment`
/// is not generated as a standalone type in `ortres-types`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadTitleMessage {
    pub role: ThreadTitleMessageRole,
    pub text: String,
    pub attachments: Option<Vec<Value>>,
}

pub const MAX_CONTEXT: usize = 8_000;
pub const MAX_MESSAGE: usize = 2_000;
pub const OMITTED: &str = "[Earlier content truncated]\n\n";
pub const TRUNCATED: &str = "\n[Content truncated]\n";

const TRUNCATED_LENGTH: usize = 21;

/// `limitTitleMessage`. Lengths and slicing follow JavaScript UTF-16 code
/// units, and surrogate halves are never split.
pub fn limit_title_message(text: &str, budget: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= budget {
        return text.to_owned();
    }
    if budget <= TRUNCATED_LENGTH {
        return String::new();
    }
    let available = budget - TRUNCATED_LENGTH;
    let mut head = available.div_ceil(2);
    let mut tail = available - head;
    // Half an emoji serializes to a lone surrogate escape, which provider JSON parsers reject.
    if head > 0 {
        let last = units[head - 1];
        if (0xd800..=0xdbff).contains(&last) {
            head -= 1;
        }
    }
    if tail > 0 {
        let first = units[units.len() - tail];
        if (0xdc00..=0xdfff).contains(&first) {
            tail -= 1;
        }
    }
    let head_text = String::from_utf16(&units[..head]).unwrap_or_default();
    let tail_text = if tail > 0 {
        String::from_utf16(&units[units.len() - tail..]).unwrap_or_default()
    } else {
        String::new()
    };
    format!("{head_text}{TRUNCATED}{tail_text}")
}

// `formatThreadTitleContext` is NOT DONE: it depends on unported
// `isAttachmentOnlyBootstrapPrompt` (composerContextReferences.ts).

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn cuts_both_ends_of_a_long_message_without_splitting_an_emoji() {
        let text = format!("{}🚀{}🚀{}", "a".repeat(9), "b".repeat(20), "c".repeat(9));
        let result = limit_title_message(&text, 41);
        assert_eq!(
            result,
            format!("{}\n[Content truncated]\n{}", "a".repeat(9), "c".repeat(9))
        );
    }

    #[test]
    fn returns_text_when_it_fits_budget() {
        assert_eq!(limit_title_message("short", 5), "short");
        assert_eq!(limit_title_message("short", 10), "short");
    }

    #[test]
    fn returns_empty_when_budget_fits_only_truncation_marker() {
        assert_eq!(limit_title_message(&"a".repeat(100), TRUNCATED.len()), "");
        assert_eq!(limit_title_message(&"a".repeat(100), 0), "");
    }

    #[test]
    fn keeps_high_surrogate_adjacent_to_head_boundary_intact() {
        let text = format!("{}🚀{}", "b".repeat(6), "b".repeat(30));
        let result = limit_title_message(&text, 35);
        assert_eq!(
            result,
            format!("{}{}{}", "b".repeat(6), TRUNCATED, "b".repeat(7))
        );
    }

    #[test]
    fn role_upper_labels_match_ts_to_upper_case() {
        assert_eq!(ThreadTitleMessageRole::User.as_upper(), "USER");
        assert_eq!(ThreadTitleMessageRole::Assistant.as_upper(), "ASSISTANT");
        assert_eq!(ThreadTitleMessageRole::System.as_upper(), "SYSTEM");
        assert_eq!(ThreadTitleMessageRole::Reasoning.as_upper(), "REASONING");
    }
}
