#![allow(dead_code)]

//! Port of `packages/shared/src/assistantInsights.ts`.

use std::sync::LazyLock;

use regex::Regex;

static INSIGHT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("(?m)^★ Insight(?:\\s|─)").ok());

/// `shouldPreserveAssistantLineBreaks`: `/^★ Insight(?:\s|─)/mu`.
pub fn should_preserve_assistant_line_breaks(text: &str) -> bool {
    INSIGHT
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn matches_insight_at_the_start_of_any_line_with_space_or_box_drawing() {
        assert!(should_preserve_assistant_line_breaks("★ Insight here"));
        assert!(should_preserve_assistant_line_breaks("★ Insight\tindented"));
        assert!(should_preserve_assistant_line_breaks("★ Insight─heading"));
        assert!(should_preserve_assistant_line_breaks(
            "first line\n★ Insight on line two"
        ));
        assert!(!should_preserve_assistant_line_breaks("x ★ Insight"));
        assert!(!should_preserve_assistant_line_breaks("★ Insight"));
        assert!(!should_preserve_assistant_line_breaks("★ Insights"));
        assert!(!should_preserve_assistant_line_breaks(""));
    }
}
