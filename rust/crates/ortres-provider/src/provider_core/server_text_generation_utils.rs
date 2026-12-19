#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/textGenerationUtils.ts`.

use serde::Deserialize;
use unicode_general_category::{GeneralCategory, get_general_category};

const DEFAULT_COMMIT_SUBJECT: &str = "Update project files";
const DEFAULT_PR_TITLE: &str = "Update project changes";
const DEFAULT_THREAD_TITLE: &str = "New thread";
const COMMIT_SUBJECT_LIMIT: usize = 72;

/// `MAX_THREAD_TITLE_CHARS`.
pub const MAX_THREAD_TITLE_CHARS: usize = 120;

/// `TextGenerationError` from `@ortres/contracts`: `_tag: "TextGenerationError"`,
/// `operation`, `detail`, optional `cause`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextGenerationError {
    pub operation: String,
    pub detail: String,
    /// The thrown error's message (`cause` in TS); `None` when the thrown value is not an Error.
    pub cause: Option<String>,
}

impl TextGenerationError {
    /// The contract's `message` getter.
    pub fn message(&self) -> String {
        format!(
            "Text generation failed in {}: {}",
            self.operation, self.detail
        )
    }
}

impl std::fmt::Display for TextGenerationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for TextGenerationError {}

/// `isTextGenerationError` (`Schema.is(TextGenerationError)`): whether a thrown error is a
/// `TextGenerationError`.
pub fn is_text_generation_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<TextGenerationError>().is_some()
}

/// `decodeJsonThreadTitle` (`Schema.decodeOption(Schema.fromJsonString(Schema.Struct({ title: Schema.String })))`).
pub fn decode_json_thread_title(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct JsonThreadTitle {
        title: String,
    }
    serde_json::from_str::<JsonThreadTitle>(raw)
        .ok()
        .map(|decoded| decoded.title)
}

// NOT DONE: `toJsonSchemaObject(schema)` converts an Effect Schema value to a JSON schema document
// with `Schema.toJsonSchemaDocument`/`Schema.toType`. There is no Effect Schema runtime in Rust
// and no schema-object converter in this crate; the `Schema.Top` argument cannot be typed here.
// Listed under NOT DONE in the report.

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

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn js_trim_end(value: &str) -> &str {
    value.trim_end_matches(is_js_space)
}

/// `raw.trim().split(/\r?\n/g)[0]?.trim() ?? ""`.
fn first_trimmed_line(raw: &str) -> &str {
    let trimmed = js_trim(raw);
    match trimmed.find('\n') {
        Some(newline) => {
            let mut end = newline;
            if end > 0 && trimmed.as_bytes()[end - 1] == b'\r' {
                end -= 1;
            }
            js_trim(&trimmed[..end])
        }
        None => trimmed,
    }
}

fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `limitSection`: truncates at `maxChars` UTF-16 code units, backing off one unit when the cut
/// would split a surrogate pair (half an emoji serializes to a lone surrogate escape).
pub fn limit_section(value: &str, max_chars: usize) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() <= max_chars {
        return value.to_string();
    }
    let last = max_chars
        .checked_sub(1)
        .and_then(|index| units.get(index).copied());
    let truncated_units = match last {
        Some(last) if (0xd800..=0xdbff).contains(&last) => max_chars - 1,
        _ => max_chars,
    };
    let truncated = String::from_utf16_lossy(&units[..truncated_units]);
    format!("{truncated}\n\n[truncated]")
}

fn is_extend(ch: char) -> bool {
    let code_point = ch as u32;
    matches!(
        get_general_category(ch),
        GeneralCategory::NonspacingMark
            | GeneralCategory::EnclosingMark
            | GeneralCategory::SpacingMark
    ) || (0xfe00..=0xfe0f).contains(&code_point)
        || (0xe0100..=0xe01ef).contains(&code_point)
        || (0x1f3fb..=0x1f3ff).contains(&code_point)
        || (0xe0020..=0xe007f).contains(&code_point)
}

fn is_regional_indicator(ch: char) -> bool {
    (0x1f1e6..=0x1f1ff).contains(&(ch as u32))
}

fn is_grapheme_control(ch: char) -> bool {
    matches!(
        get_general_category(ch),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
            | GeneralCategory::Surrogate
    )
}

fn hangul_joins(previous: char, next: char) -> bool {
    let previous = previous as u32;
    let next = next as u32;
    let leading = (0x1100..=0x115f).contains(&previous) || (0xa960..=0xa97c).contains(&previous);
    let vowel = (0x1160..=0x11a7).contains(&next) || (0xd7b0..=0xd7c6).contains(&next);
    let trailing = (0x11a8..=0x11ff).contains(&next) || (0xd7cb..=0xd7fb).contains(&next);
    let syllable = (0xac00..=0xd7a3).contains(&previous);
    let previous_vowel =
        (0x1160..=0x11a7).contains(&previous) || (0xd7b0..=0xd7c6).contains(&previous);
    (leading && (vowel || trailing))
        || (previous_vowel && (vowel || trailing))
        || (syllable && (previous - 0xac00).is_multiple_of(28) && trailing)
}

/// Extended grapheme clusters (UAX #29 approximation of `Intl.Segmenter` grapheme granularity):
/// combining marks, emoji modifiers, variation selectors, tags, ZWJ joins, regional indicator
/// pairs, CRLF and Hangul jamo.
fn graphemes(value: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = value.char_indices().collect();
    let mut segments = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let start_byte = chars[index].0;
        let base = chars[index].1;
        index += 1;
        if base == '\r' && index < chars.len() && chars[index].1 == '\n' {
            index += 1;
        } else if base == '\u{200d}' || !is_grapheme_control(base) {
            let mut regional_count = if is_regional_indicator(base) {
                1u8
            } else {
                0u8
            };
            let mut after_zwj = false;
            while index < chars.len() {
                let next = chars[index].1;
                if next == '\u{200d}' {
                    after_zwj = true;
                    index += 1;
                    continue;
                }
                if next == '\n' || next == '\r' {
                    break;
                }
                if is_extend(next) {
                    index += 1;
                    continue;
                }
                if after_zwj {
                    after_zwj = false;
                    index += 1;
                    continue;
                }
                if is_grapheme_control(next) {
                    break;
                }
                if regional_count == 1 && is_regional_indicator(next) {
                    regional_count = 2;
                    index += 1;
                    continue;
                }
                if hangul_joins(chars[index - 1].1, next) {
                    index += 1;
                    continue;
                }
                break;
            }
        }
        let end_byte = chars.get(index).map_or(value.len(), |(byte, _)| *byte);
        segments.push(&value[start_byte..end_byte]);
    }
    segments
}

/// `sanitizeCommitSubject`: first non-empty-looking line, trailing periods removed, then
/// truncated at 72 UTF-16 code units without splitting a grapheme cluster.
pub fn sanitize_commit_subject(raw: &str) -> String {
    let single_line = first_trimmed_line(raw);
    let without_trailing_period = js_trim(single_line.trim_end_matches('.'));
    if without_trailing_period.is_empty() {
        return DEFAULT_COMMIT_SUBJECT.to_string();
    }
    if utf16_len(without_trailing_period) <= COMMIT_SUBJECT_LIMIT {
        return without_trailing_period.to_string();
    }
    let mut subject = String::new();
    let mut subject_units = 0usize;
    for segment in graphemes(without_trailing_period) {
        let segment_units = utf16_len(segment);
        if subject_units + segment_units > COMMIT_SUBJECT_LIMIT {
            break;
        }
        subject.push_str(segment);
        subject_units += segment_units;
    }
    let subject = js_trim_end(&subject);
    if subject.is_empty() {
        DEFAULT_COMMIT_SUBJECT.to_string()
    } else {
        subject.to_string()
    }
}

/// `sanitizePrTitle`.
pub fn sanitize_pr_title(raw: &str) -> String {
    let single_line = first_trimmed_line(raw);
    if !single_line.is_empty() {
        return single_line.to_string();
    }
    DEFAULT_PR_TITLE.to_string()
}

fn unwrap_whole_quote_pair(value: &str) -> &str {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return value;
    };
    if !matches!(first, '\'' | '"' | '`') {
        return value;
    }
    let quote_len = first.len_utf8();
    if value.len() < quote_len * 2 || !value.ends_with(first) {
        return value;
    }
    let inner = &value[quote_len..value.len() - quote_len];
    // `.` in `^(['"`])((?:(?!\1).)*)\1$` does not match line terminators and the inner text
    // cannot contain the opening quote.
    if inner.contains(first)
        || inner
            .chars()
            .any(|ch| matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    {
        return value;
    }
    inner
}

fn collapse_js_whitespace(value: &str) -> String {
    let mut collapsed = String::with_capacity(value.len());
    let mut in_space = false;
    for ch in value.chars() {
        if is_js_space(ch) {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            collapsed.push(ch);
        }
    }
    collapsed
}

/// `sanitizeThreadTitle`: decodes a JSON `{title}` wrapper, keeps the first line, unwraps one
/// matching quote pair around the whole title, collapses whitespace, then truncates at 120
/// UTF-16 code units without splitting a surrogate pair.
pub fn sanitize_thread_title(raw: &str) -> String {
    let decoded = decode_json_thread_title(raw);
    let title = decoded.as_deref().unwrap_or(raw);
    let normalized =
        collapse_js_whitespace(js_trim(unwrap_whole_quote_pair(first_trimmed_line(title))));
    if normalized.is_empty() || js_trim(&normalized).is_empty() {
        return DEFAULT_THREAD_TITLE.to_string();
    }
    let units: Vec<u16> = normalized.encode_utf16().collect();
    if units.len() <= MAX_THREAD_TITLE_CHARS {
        return normalized;
    }
    let mut end = MAX_THREAD_TITLE_CHARS - 3;
    let previous = units[end - 1];
    let next = units[end];
    if (0xd800..=0xdbff).contains(&previous) && (0xdc00..=0xdfff).contains(&next) {
        end -= 1;
    }
    let truncated = String::from_utf16_lossy(&units[..end]);
    format!("{}...", js_trim_end(&truncated))
}

fn cli_label(cli_name: &str) -> String {
    let mut chars = cli_name.chars();
    let capitalized = match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    };
    format!("{capitalized} CLI (`{cli_name}`)")
}

/// `normalizeCliError`: a thrown `TextGenerationError` passes through; other `Error`s whose
/// message names a missing CLI become the PATH hint; everything else keeps `fallback`.
/// `error = None` models a thrown value that is not an `Error`.
pub fn normalize_cli_error(
    cli_name: &str,
    operation: &str,
    error: Option<&(dyn std::error::Error + 'static)>,
    fallback: &str,
) -> TextGenerationError {
    let Some(error) = error else {
        return TextGenerationError {
            operation: operation.to_string(),
            detail: fallback.to_string(),
            cause: None,
        };
    };
    if is_text_generation_error(error)
        && let Some(existing) = error.downcast_ref::<TextGenerationError>()
    {
        return existing.clone();
    }
    let message = error.to_string();
    let lower = message.to_lowercase();
    if message.contains(&format!("Command not found: {cli_name}"))
        || lower.contains(&format!("spawn {cli_name}"))
        || lower.contains("enoent")
    {
        return TextGenerationError {
            operation: operation.to_string(),
            detail: format!(
                "{} is required but not available on PATH.",
                cli_label(cli_name)
            ),
            cause: Some(message),
        };
    }
    TextGenerationError {
        operation: operation.to_string(),
        detail: fallback.to_string(),
        cause: Some(message),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[derive(Debug)]
    struct MessageError(String);

    impl std::fmt::Display for MessageError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(&self.0)
        }
    }

    impl std::error::Error for MessageError {}

    // ---- limitSection ----

    #[test]
    fn limit_section_cuts_a_long_section_without_splitting_an_emoji() {
        assert_eq!(
            limit_section(&format!("{}🚀 more", "a".repeat(9)), 10),
            format!("{}\n\n[truncated]", "a".repeat(9))
        );
    }

    #[test]
    fn limit_section_keeps_short_values_and_cuts_at_exact_boundaries() {
        assert_eq!(limit_section("short", 10), "short");
        assert_eq!(limit_section("abcdefghij", 10), "abcdefghij");
        assert_eq!(
            limit_section("abcdefghijk", 10),
            "abcdefghij\n\n[truncated]"
        );
        assert_eq!(limit_section("🚀🚀", 3), "🚀\n\n[truncated]");
        assert_eq!(limit_section("🚀🚀", 2), "🚀\n\n[truncated]");
        assert_eq!(limit_section("abc", 0), "\n\n[truncated]");
    }

    // ---- sanitizeCommitSubject: ported TS cases ----

    #[test]
    fn sanitize_commit_subject_keeps_an_emoji_intact_at_the_subject_limit() {
        let prefix = "a".repeat(71);
        assert_eq!(sanitize_commit_subject(&format!("{prefix}🚀 more")), prefix);
    }

    #[test]
    fn sanitize_commit_subject_keeps_an_accented_character_intact_at_the_subject_limit() {
        let prefix = "a".repeat(71);
        assert_eq!(
            sanitize_commit_subject(&format!("{prefix}e\u{301} more")),
            prefix
        );
    }

    #[test]
    fn sanitize_commit_subject_keeps_a_joined_emoji_intact_at_the_subject_limit() {
        let prefix = "a".repeat(65);
        assert_eq!(sanitize_commit_subject(&format!("{prefix}👨‍👩‍👧‍👦 more")), prefix);
    }

    #[test]
    fn sanitize_commit_subject_trims_takes_the_first_line_and_drops_trailing_periods() {
        assert_eq!(
            sanitize_commit_subject("  Fix login redirect.  \n\nBody text"),
            "Fix login redirect"
        );
        assert_eq!(
            sanitize_commit_subject("  Fix login redirect...\r\nBody"),
            "Fix login redirect"
        );
        assert_eq!(sanitize_commit_subject("Add feature"), "Add feature");
        assert_eq!(sanitize_commit_subject("..."), "Update project files");
        assert_eq!(sanitize_commit_subject("   \n "), "Update project files");
    }

    #[test]
    fn sanitize_commit_subject_keeps_exactly_72_units_and_trims_end_of_longer() {
        let exact = "a".repeat(72);
        assert_eq!(sanitize_commit_subject(&exact), exact);
        let with_spaces = format!("{} bbb", "a".repeat(70));
        assert_eq!(
            sanitize_commit_subject(&with_spaces),
            format!("{} b", "a".repeat(70))
        );
    }

    // ---- sanitizeThreadTitle: ported TS cases ----

    #[test]
    fn sanitize_thread_title_unwraps_a_double_quote_pair_around_the_whole_title() {
        assert_eq!(
            sanitize_thread_title("\"Fix login redirect\""),
            "Fix login redirect"
        );
    }

    #[test]
    fn sanitize_thread_title_unwraps_a_double_quote_pair_around_a_title_with_an_apostrophe() {
        assert_eq!(
            sanitize_thread_title("\"Fix user's login\""),
            "Fix user's login"
        );
    }

    #[test]
    fn sanitize_thread_title_keeps_backticks_inside_an_unquoted_title() {
        assert_eq!(
            sanitize_thread_title("Explain `vp check`"),
            "Explain `vp check`"
        );
    }

    #[test]
    fn sanitize_thread_title_keeps_quotes_inside_a_title_that_starts_with_a_quote_pair() {
        assert_eq!(
            sanitize_thread_title("\"Open in\" menu ignores Finder"),
            "\"Open in\" menu ignores Finder"
        );
    }

    #[test]
    fn sanitize_thread_title_keeps_each_quote_pair_when_a_title_renames_with_quotes() {
        assert_eq!(
            sanitize_thread_title("Rename \"foo\" to \"bar\""),
            "Rename \"foo\" to \"bar\""
        );
    }

    #[test]
    fn sanitize_thread_title_keeps_multiple_quote_pairs_in_a_title() {
        assert_eq!(
            sanitize_thread_title("\"Open in\" ignores \"Finder\""),
            "\"Open in\" ignores \"Finder\""
        );
    }

    #[test]
    fn sanitize_thread_title_truncates_without_splitting_a_split_surrogate_pair() {
        let prefix = "a".repeat(116);
        assert_eq!(
            sanitize_thread_title(&format!("{prefix}🚀 more")),
            format!("{prefix}...")
        );
    }

    #[test]
    fn sanitize_thread_title_truncates_without_splitting_a_complete_surrogate_pair() {
        let prefix = "a".repeat(115);
        assert_eq!(
            sanitize_thread_title(&format!("{prefix}🚀 more")),
            format!("{prefix}🚀...")
        );
    }

    #[test]
    fn sanitize_thread_title_truncates_without_splitting_a_bmp_character() {
        let prefix = "a".repeat(116);
        assert_eq!(
            sanitize_thread_title(&format!("{prefix}界 more")),
            format!("{prefix}界...")
        );
    }

    #[test]
    fn sanitize_thread_title_decodes_a_json_wrapped_title() {
        assert_eq!(
            sanitize_thread_title("{\"title\":\"  Fix login redirect  \"}"),
            "Fix login redirect"
        );
        assert_eq!(
            sanitize_thread_title("{\"title\":\"Fix login redirect\",\"extra\":1}"),
            "Fix login redirect"
        );
        assert_eq!(sanitize_thread_title("{\"title\": 7}"), "{\"title\": 7}");
    }

    #[test]
    fn sanitize_thread_title_handles_quotes_whitespace_and_multiline_input() {
        assert_eq!(
            sanitize_thread_title("  first line\twith   spaces  \nsecond line"),
            "first line with spaces"
        );
        assert_eq!(sanitize_thread_title("'single quoted'"), "single quoted");
        assert_eq!(
            sanitize_thread_title("`backtick quoted`"),
            "backtick quoted"
        );
        assert_eq!(sanitize_thread_title("\"mismatched'"), "\"mismatched'");
        assert_eq!(sanitize_thread_title("\"\""), "New thread");
        assert_eq!(sanitize_thread_title("  \n\t "), "New thread");
        assert_eq!(sanitize_thread_title("   "), "New thread");
    }

    #[test]
    fn sanitize_thread_title_keeps_120_units_and_trims_end_of_longer() {
        let exact = "a".repeat(120);
        assert_eq!(sanitize_thread_title(&exact), exact);
        let long = format!("{} bcd", "a".repeat(118));
        assert_eq!(
            sanitize_thread_title(&long),
            format!("{}...", "a".repeat(117))
        );
    }

    // ---- sanitizePrTitle ----

    #[test]
    fn sanitize_pr_title_keeps_only_the_first_non_empty_line() {
        assert_eq!(
            sanitize_pr_title("  Add feature  \r\n\nDetails here"),
            "Add feature"
        );
        assert_eq!(sanitize_pr_title("Single line"), "Single line");
    }

    #[test]
    fn sanitize_pr_title_falls_back_for_blank_input() {
        assert_eq!(sanitize_pr_title(""), "Update project changes");
        assert_eq!(sanitize_pr_title("  \n\t "), "Update project changes");
    }

    // ---- decodeJsonThreadTitle ----

    #[test]
    fn decode_json_thread_title_requires_a_string_title() {
        assert_eq!(
            decode_json_thread_title("{\"title\":\"Hello\"}"),
            Some("Hello".to_string())
        );
        assert_eq!(
            decode_json_thread_title("{\"title\":\"\"}"),
            Some(String::new())
        );
        assert_eq!(decode_json_thread_title("{\"title\":null}"), None);
        assert_eq!(decode_json_thread_title("{\"name\":\"Hello\"}"), None);
        assert_eq!(decode_json_thread_title("not json"), None);
        assert_eq!(
            decode_json_thread_title("{\"title\":\"Hello\"} trailing"),
            None
        );
    }

    // ---- cliLabel / normalizeCliError / isTextGenerationError ----

    #[test]
    fn cli_label_capitalizes_the_first_letter_and_names_the_command() {
        assert_eq!(cli_label("cursor"), "Cursor CLI (`cursor`)");
        assert_eq!(cli_label("codex"), "Codex CLI (`codex`)");
        assert_eq!(cli_label(""), " CLI (``)");
    }

    #[test]
    fn normalize_cli_error_passes_a_text_generation_error_through() {
        let existing = TextGenerationError {
            operation: "title".to_string(),
            detail: "already normalized".to_string(),
            cause: None,
        };
        assert!(is_text_generation_error(&existing));
        assert_eq!(
            normalize_cli_error("cursor", "title", Some(&existing), "fallback"),
            existing
        );
    }

    #[test]
    fn normalize_cli_error_reports_a_missing_cli_from_each_message_pattern() {
        for message in [
            "Command not found: cursor",
            "failed to spawn cursor",
            "Error: ENOENT: no such file or directory",
        ] {
            let error = MessageError(message.to_string());
            let normalized = normalize_cli_error("cursor", "title", Some(&error), "fallback");
            assert_eq!(
                normalized.detail, "Cursor CLI (`cursor`) is required but not available on PATH.",
                "message {message}"
            );
            assert_eq!(normalized.operation, "title");
            assert_eq!(normalized.cause.as_deref(), Some(message));
        }
    }

    #[test]
    fn normalize_cli_error_keeps_the_fallback_for_other_errors_and_non_errors() {
        let error = MessageError("rate limited".to_string());
        assert!(!is_text_generation_error(&error));
        let normalized = normalize_cli_error("cursor", "title", Some(&error), "Try again.");
        assert_eq!(
            normalized,
            TextGenerationError {
                operation: "title".to_string(),
                detail: "Try again.".to_string(),
                cause: Some("rate limited".to_string()),
            }
        );
        assert_eq!(
            normalized.to_string(),
            "Text generation failed in title: Try again."
        );

        assert_eq!(
            normalize_cli_error("cursor", "title", None, "Try again."),
            TextGenerationError {
                operation: "title".to_string(),
                detail: "Try again.".to_string(),
                cause: None,
            }
        );
    }
}
