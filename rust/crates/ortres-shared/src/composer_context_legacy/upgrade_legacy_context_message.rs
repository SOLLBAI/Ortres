//! Port of `packages/shared/src/composerContextLegacy.ts` lines 308–439
//! (`upgradeLegacyContextMessage`).

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{
    LEGACY_MARKERS, PLACEHOLDER, ParsedEntry, REVIEW_TOKEN, element_record, inline_terminal_label,
    is_legacy_context_records, is_review_comment_context_record, parse_entries, preview_record,
    review_record, terminal_record,
};

const COMPOSER_CONTEXT_LABEL_MAX_CHARS: usize = 200;
const COMPOSER_CONTEXT_TERMINAL_TEXT_MAX_CHARS: usize = 64_000;
const COMPOSER_CONTEXT_ELEMENT_HTML_MAX_CHARS: usize = 8_000;
const COMPOSER_CONTEXT_ELEMENT_STYLES_MAX_CHARS: usize = 8_000;
const COMPOSER_CONTEXT_REVIEW_TEXT_MAX_CHARS: usize = 16_000;
const COMPOSER_CONTEXT_REVIEW_DIFF_MAX_CHARS: usize = 32_000;
const COMPOSER_CONTEXT_PREVIEW_COMMENT_MAX_CHARS: usize = 8_000;
const SHORT_STRING_MAX_CHARS: usize = 2_048;

static LABEL_SEPARATORS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[\[\]\\\r\n]").ok());
static WHITESPACE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+").ok());
static PRECEDING_BOUNDARY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:\p{L}|\p{N}|\p{M}|[_@.-])$").ok());
static FOLLOWING_BOUNDARY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?:[\p{L}\p{N}\p{M}_-]|[.@]+[\p{L}\p{N}\p{M}_-])").ok());
static REVIEW_OPEN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"<review_comment\b([^>]*)>").ok());
static CONTEXT_OPEN: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?m)^<(terminal_context|element_context|preview_annotation)>").ok()
});
static FENCE_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(`{3,})([^\n]*)$").ok());

fn char_len(value: &str) -> usize {
    value.chars().count()
}

fn trimmed_len(value: &str) -> usize {
    value
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .chars()
        .count()
}

pub(crate) fn sanitize_composer_context_label(label: &str, kind: &str) -> String {
    let mut normalized = label.to_owned();
    if let Some(pattern) = LABEL_SEPARATORS.as_ref() {
        normalized = pattern.replace_all(&normalized, " ").into_owned();
    }
    if let Some(pattern) = WHITESPACE.as_ref() {
        normalized = pattern.replace_all(&normalized, " ").into_owned();
    }
    let normalized = normalized.trim();
    let cleaned: String = normalized
        .chars()
        .take(COMPOSER_CONTEXT_LABEL_MAX_CHARS)
        .collect();
    if cleaned.is_empty() {
        kind.to_owned()
    } else {
        cleaned
    }
}

fn format_composer_context_href(kind: &str, context_id: &str) -> String {
    format!("t3-context://v1/{kind}/{context_id}")
}

pub fn format_composer_context_reference(record: &Value) -> String {
    let kind = record.get("kind").and_then(Value::as_str).unwrap_or("");
    let context_id = record
        .get("contextId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let label = record.get("label").and_then(Value::as_str).unwrap_or("");
    let label = sanitize_composer_context_label(label, kind);
    let href = format_composer_context_href(kind, context_id);
    let prefix = if kind == "image" { "!" } else { "" };
    format!("{prefix}[{label}]({href})")
}

fn string_max_len(record: &Value, key: &str, max: usize) -> bool {
    record
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|value| char_len(value) <= max)
}

fn nullable_string_max_len(record: &Value, key: &str, max: usize) -> bool {
    match record.get(key) {
        Some(Value::Null) => true,
        Some(Value::String(value)) => char_len(value) <= max,
        _ => false,
    }
}

fn trimmed_non_empty_max_len(record: &Value, key: &str, max: usize) -> bool {
    record
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|value| {
            let trimmed = trimmed_len(value);
            trimmed > 0 && trimmed <= max
        })
}

fn non_negative_int(record: &Value, key: &str) -> Option<i64> {
    record
        .get(key)
        .and_then(Value::as_i64)
        .filter(|value| *value >= 0)
}

fn valid_base_record(record: &Value) -> bool {
    record.get("version").and_then(Value::as_i64) == Some(1)
        && record
            .get("contextId")
            .and_then(Value::as_str)
            .is_some_and(|id| {
                let length = char_len(id);
                length > 0
                    && length <= 128
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            })
        && string_max_len(record, "label", COMPOSER_CONTEXT_LABEL_MAX_CHARS)
}

fn valid_element_details(record: &Value) -> bool {
    string_max_len(record, "pageUrl", SHORT_STRING_MAX_CHARS)
        && nullable_string_max_len(record, "pageTitle", SHORT_STRING_MAX_CHARS)
        && trimmed_non_empty_max_len(record, "tagName", 255)
        && nullable_string_max_len(record, "selector", SHORT_STRING_MAX_CHARS)
        && string_max_len(
            record,
            "htmlPreview",
            COMPOSER_CONTEXT_ELEMENT_HTML_MAX_CHARS,
        )
        && nullable_string_max_len(record, "componentName", SHORT_STRING_MAX_CHARS)
        && string_max_len(record, "styles", COMPOSER_CONTEXT_ELEMENT_STYLES_MAX_CHARS)
        && match record.get("source") {
            Some(Value::Null) => true,
            Some(Value::Object(source)) => {
                let string_or_null = |key: &str| match source.get(key) {
                    Some(Value::Null) => true,
                    Some(Value::String(value)) => char_len(value) <= SHORT_STRING_MAX_CHARS,
                    _ => false,
                };
                string_or_null("functionName")
                    && string_or_null("fileName")
                    && source.get("lineNumber").is_some_and(|value| {
                        value.is_null() || value.as_i64().is_some_and(|n| n >= 0)
                    })
                    && source.get("columnNumber").is_some_and(|value| {
                        value.is_null() || value.as_i64().is_some_and(|n| n >= 0)
                    })
            }
            _ => false,
        }
}

fn valid_terminal_record(record: &Value) -> bool {
    let line_start = non_negative_int(record, "lineStart");
    let line_end = non_negative_int(record, "lineEnd");
    valid_base_record(record)
        && record.get("kind").and_then(Value::as_str) == Some("terminal")
        && trimmed_non_empty_max_len(record, "terminalId", 255)
        && trimmed_non_empty_max_len(record, "terminalLabel", 255)
        && matches!((line_start, line_end), (Some(start), Some(end)) if end >= start)
        && string_max_len(record, "text", COMPOSER_CONTEXT_TERMINAL_TEXT_MAX_CHARS)
}

fn valid_element_record(record: &Value) -> bool {
    valid_base_record(record)
        && record.get("kind").and_then(Value::as_str) == Some("element")
        && valid_element_details(record)
}

fn valid_preview_record(record: &Value) -> bool {
    let style_changes_ok = record
        .get("styleChanges")
        .and_then(Value::as_array)
        .is_some_and(|changes| {
            changes.len() <= 200
                && changes.iter().all(|item| {
                    item.as_str()
                        .is_some_and(|text| char_len(text) <= SHORT_STRING_MAX_CHARS)
                })
        });
    let elements_ok = match record.get("elements") {
        None => true,
        Some(Value::Array(elements)) => {
            elements.len() <= 50 && elements.iter().all(valid_element_details)
        }
        _ => false,
    };
    valid_base_record(record)
        && record.get("kind").and_then(Value::as_str) == Some("preview-annotation")
        && string_max_len(record, "annotationId", SHORT_STRING_MAX_CHARS)
        && string_max_len(record, "pageUrl", SHORT_STRING_MAX_CHARS)
        && nullable_string_max_len(record, "pageTitle", SHORT_STRING_MAX_CHARS)
        && string_max_len(
            record,
            "comment",
            COMPOSER_CONTEXT_PREVIEW_COMMENT_MAX_CHARS,
        )
        && string_max_len(record, "targetSummary", SHORT_STRING_MAX_CHARS)
        && style_changes_ok
        && elements_ok
}

fn valid_review_record(record: &Value) -> bool {
    let start = non_negative_int(record, "startIndex");
    let end = non_negative_int(record, "endIndex");
    valid_base_record(record)
        && record.get("kind").and_then(Value::as_str) == Some("review-comment")
        && trimmed_non_empty_max_len(record, "sectionId", 255)
        && string_max_len(record, "sectionTitle", SHORT_STRING_MAX_CHARS)
        && trimmed_non_empty_max_len(record, "filePath", SHORT_STRING_MAX_CHARS)
        && matches!((start, end), (Some(start), Some(end)) if end >= start)
        && string_max_len(record, "rangeLabel", SHORT_STRING_MAX_CHARS)
        && string_max_len(record, "text", COMPOSER_CONTEXT_REVIEW_TEXT_MAX_CHARS)
        && string_max_len(record, "diff", COMPOSER_CONTEXT_REVIEW_DIFF_MAX_CHARS)
        && match record.get("fenceLanguage") {
            None => true,
            Some(Value::String(language)) => char_len(language) <= 64,
            _ => false,
        }
}

fn valid_context_records(records: &[Value]) -> bool {
    if !is_legacy_context_records(records) {
        return false;
    }
    records
        .iter()
        .all(|record| match record.get("kind").and_then(Value::as_str) {
            Some("terminal") => valid_terminal_record(record),
            Some("element") => valid_element_record(record),
            Some("preview-annotation") => valid_preview_record(record),
            Some("review-comment") => {
                is_review_comment_context_record(record) && valid_review_record(record)
            }
            _ => false,
        })
}

fn replace_review_blocks_local(text: &str, replace: impl Fn(&str, &str, &str) -> String) -> String {
    let Some(review_open) = REVIEW_OPEN.as_ref() else {
        return text.to_owned();
    };
    let Some(context_open) = CONTEXT_OPEN.as_ref() else {
        return text.to_owned();
    };
    let mut parts: Vec<String> = Vec::new();
    let mut consumed = 0usize;
    let mut search_from = 0usize;
    loop {
        let next_review = review_open.find_at(text, search_from);
        let next_context = context_open.find_at(text, search_from);
        let choose_review = match (&next_review, &next_context) {
            (None, None) => break,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (Some(review), Some(context)) => review.start() <= context.start(),
        };
        if !choose_review {
            let Some(context) = next_context else {
                break;
            };
            let tag = &text[context.start() + 1..context.end() - 1];
            let closing_tag = format!("\n</{tag}>");
            let Some(relative) = text[context.end()..].find(&closing_tag) else {
                if consumed == 0 {
                    break;
                }
                search_from = context.end();
                continue;
            };
            search_from = context.end() + relative + closing_tag.len();
            continue;
        }
        let Some(opening) = next_review else {
            break;
        };
        let body_start = opening.end();
        let opening_text = opening.as_str();
        let attributes = if opening_text.len() >= "<review_comment>".len() {
            &opening_text["<review_comment".len()..opening_text.len() - 1]
        } else {
            ""
        };
        let mut cursor = body_start;
        let mut fence_length = 0usize;
        let mut closed = false;
        while cursor <= text.len() {
            let line_end = text[cursor..]
                .find('\n')
                .map(|offset| cursor + offset)
                .unwrap_or(text.len());
            let line = &text[cursor..line_end];
            let mut closing_at: Option<usize> = None;
            if let Some(fence_line) = FENCE_LINE.as_ref()
                && let Some(captures) = fence_line.captures(line)
            {
                let ticks = captures.get(1).map(|m| m.as_str().len()).unwrap_or(0);
                let rest = captures.get(2).map(|m| m.as_str()).unwrap_or("");
                if fence_length == 0 {
                    fence_length = ticks;
                } else if ticks >= fence_length && rest.trim().is_empty() {
                    fence_length = 0;
                }
            }
            if fence_length == 0
                && let Some(relative) = line.find("</review_comment>")
            {
                closing_at = Some(cursor + relative);
            }
            if let Some(closing_start) = closing_at {
                let close_end = closing_start + "</review_comment>".len();
                parts.push(text[consumed..opening.start()].to_owned());
                consumed = close_end;
                parts.push(replace(
                    &text[opening.start()..consumed],
                    attributes,
                    &text[body_start..closing_start],
                ));
                search_from = consumed;
                closed = true;
                break;
            }
            if line_end >= text.len() {
                break;
            }
            cursor = line_end + 1;
        }
        if !closed {
            break;
        }
    }
    parts.push(text[consumed..].to_owned());
    parts.concat()
}

fn strip_trailing_context(text: &str, tag: &str) -> Option<(String, String)> {
    let trimmed_end = text.trim_end();
    let closing = format!("\n</{tag}>");
    if !trimmed_end.ends_with(&closing) {
        return None;
    }
    let closing_start = trimmed_end.len() - closing.len();
    let prefix = &trimmed_end[..closing_start];
    let open_line = format!("<{tag}>\n");
    let (open_start, body_start) = if let Some(line_start) = prefix.rfind(&format!("\n{open_line}"))
    {
        let start = line_start + 1;
        (start, start + open_line.len())
    } else if prefix.starts_with(&open_line) {
        (0, open_line.len())
    } else {
        return None;
    };
    let remaining = text[..open_start].trim_end_matches('\n').to_owned();
    let body = prefix[body_start..].to_owned();
    Some((remaining, body))
}

fn regex_escape_literal(value: &str) -> String {
    regex::escape(value)
}

/// `upgradeLegacyContextMessage`
pub fn upgrade_legacy_context_message(text: &str) -> super::UpgradedLegacyContext {
    let unchanged = || super::UpgradedLegacyContext {
        text: text.to_owned(),
        records: Vec::new(),
    };
    let Some(legacy_markers) = LEGACY_MARKERS.as_ref().ok() else {
        return unchanged();
    };
    if !legacy_markers.is_match(text) {
        return unchanged();
    }

    let mut terminal_entries: Vec<ParsedEntry> = Vec::new();
    let mut element_entries: Vec<ParsedEntry> = Vec::new();
    let mut preview_bodies: Vec<String> = Vec::new();
    let reviews_cell: RefCell<Vec<Value>> = RefCell::new(Vec::new());

    // A literal private-use token in the message must never be mistaken for our placeholder.
    let mut review_token = REVIEW_TOKEN.to_owned();
    while text.contains(&review_token) {
        review_token.push_str(&review_token.clone());
    }
    let escaped_token = regex_escape_literal(&review_token);
    let review_token_pattern = Regex::new(&format!("{escaped_token}(\\d+){escaped_token}")).ok();
    let trailing_review_token_pattern =
        Regex::new(&format!("(?:\\s*{escaped_token}\\d+{escaped_token})+\\s*$")).ok();

    let mut rest = replace_review_blocks_local(text, |whole, attributes, raw_body| {
        let Some(record) =
            review_record(attributes, raw_body, reviews_cell.borrow().len() as i64 + 1)
        else {
            return whole.to_owned();
        };
        if !is_review_comment_context_record(&record) {
            return whole.to_owned();
        }
        let mut reviews = reviews_cell.borrow_mut();
        reviews.push(record);
        format!("{review_token}{}{review_token}", reviews.len() - 1)
    });
    let reviews = reviews_cell.into_inner();

    // Peel appended blocks in reverse send order. Peel reviews only to expose context blocks,
    // preserving inline prose spacing.
    let mut trailing_review_tokens: Vec<i64> = Vec::new();
    if let Some(pattern) = trailing_review_token_pattern.as_ref()
        && let Some(tokens) = pattern.find(&rest)
        && !tokens.as_str().is_empty()
    {
        let preceding = &rest[..tokens.start()];
        let has_trailing_context = strip_trailing_context(preceding, "preview_annotation")
            .is_some()
            || strip_trailing_context(preceding, "element_context").is_some()
            || strip_trailing_context(preceding, "terminal_context").is_some();
        if has_trailing_context {
            if let Some(token_pattern) = review_token_pattern.as_ref() {
                for captures in token_pattern.captures_iter(tokens.as_str()) {
                    if let Some(index) =
                        captures.get(1).and_then(|m| m.as_str().parse::<i64>().ok())
                    {
                        trailing_review_tokens.push(index);
                    }
                }
            }
            rest = preceding.to_owned();
        }
    }

    loop {
        let preview = strip_trailing_context(&rest, "preview_annotation");
        if let Some((remaining, body)) = preview {
            rest = remaining;
            preview_bodies.insert(0, body);
            continue;
        }
        let element = strip_trailing_context(&rest, "element_context");
        if let Some((remaining, body)) = element {
            let Some(entries) = parse_entries(&body) else {
                return unchanged();
            };
            if entries.is_empty()
                || entries
                    .iter()
                    .any(|entry| element_record(entry, 1).is_none())
            {
                return unchanged();
            }
            rest = remaining;
            let mut merged = entries;
            merged.extend(element_entries);
            element_entries = merged;
            continue;
        }
        let terminal = strip_trailing_context(&rest, "terminal_context");
        if let Some((remaining, body)) = terminal {
            let Some(entries) = parse_entries(&body) else {
                return unchanged();
            };
            if entries.is_empty()
                || entries
                    .iter()
                    .any(|entry| terminal_record(entry, 1).is_none())
            {
                return unchanged();
            }
            rest = remaining;
            let mut merged = entries;
            merged.extend(terminal_entries);
            terminal_entries = merged;
            continue;
        }
        break;
    }

    let terminals: Vec<Value> = terminal_entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| terminal_record(entry, index as i64 + 1))
        .collect();
    let elements: Vec<Value> = element_entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| element_record(entry, index as i64 + 1))
        .collect();
    let mut previews: Vec<Value> = Vec::new();
    for (index, preview_body) in preview_bodies.iter().enumerate() {
        let Some(record) = preview_record(preview_body, index as i64 + 1) else {
            return unchanged();
        };
        previews.push(record);
    }
    let appended_reviews: Vec<Value> = trailing_review_tokens
        .iter()
        .filter_map(|index| usize::try_from(*index).ok())
        .filter_map(|index| reviews.get(index).cloned())
        .collect();

    let mut body = match review_token_pattern.as_ref() {
        Some(pattern) => pattern
            .replace_all(&rest, |captures: &regex::Captures| {
                let index = captures
                    .get(1)
                    .and_then(|m| m.as_str().parse::<usize>().ok());
                match index.and_then(|index| reviews.get(index)) {
                    Some(record) => format_composer_context_reference(record),
                    None => String::new(),
                }
            })
            .into_owned(),
        None => rest.clone(),
    };

    let placeholder_char = PLACEHOLDER.chars().next().unwrap_or('\u{FFFC}');
    let mut placeholder_index = 0usize;
    let mut with_placeholders = String::with_capacity(body.len());
    for character in body.chars() {
        if character == placeholder_char {
            if let Some(record) = terminals.get(placeholder_index) {
                with_placeholders.push_str(&format_composer_context_reference(record));
            }
            placeholder_index += 1;
        } else {
            with_placeholders.push(character);
        }
    }
    body = with_placeholders;

    let mut placed_terminals: HashSet<usize> =
        (0..placeholder_index.min(terminals.len())).collect();
    for (index, record) in terminals.iter().enumerate() {
        if placed_terminals.contains(&index) {
            continue;
        }
        let label = inline_terminal_label(record);
        let Some(preceding_pattern) = PRECEDING_BOUNDARY.as_ref() else {
            continue;
        };
        let Some(following_pattern) = FOLLOWING_BOUNDARY.as_ref() else {
            continue;
        };
        let mut search_from = 0usize;
        let mut found_at: Option<usize> = None;
        while search_from <= body.len() {
            let Some(relative) = body[search_from..].find(&label) else {
                break;
            };
            let at = search_from + relative;
            let preceded = preceding_pattern.is_match(&body[..at]);
            let after_index = at + label.len();
            let followed = following_pattern.is_match(&body[after_index..]);
            if !preceded && !followed {
                found_at = Some(at);
                break;
            }
            search_from = at + 1;
        }
        let Some(at) = found_at else {
            continue;
        };
        let reference = format_composer_context_reference(record);
        body.replace_range(at..at + label.len(), &reference);
        placed_terminals.insert(index);
    }
    body = body.trim_end().to_owned();

    let mut appended: Vec<String> = Vec::new();
    for (index, record) in terminals.iter().enumerate() {
        if !placed_terminals.contains(&index) {
            appended.push(format_composer_context_reference(record));
        }
    }
    for record in elements
        .iter()
        .chain(previews.iter())
        .chain(appended_reviews.iter())
    {
        appended.push(format_composer_context_reference(record));
    }
    let upgraded_text = if appended.is_empty() {
        body
    } else if !body.is_empty() {
        format!("{body}\n\n{}", appended.join(" "))
    } else {
        appended.join(" ")
    };

    let mut records: Vec<Value> = Vec::new();
    records.extend(terminals);
    records.extend(elements);
    records.extend(previews);
    records.extend(reviews);
    // Conversion is atomic: keep the source if any record would be dropped on the wire.
    if !valid_context_records(&records) {
        return unchanged();
    }
    super::UpgradedLegacyContext {
        text: upgraded_text,
        records,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reference(kind: &str, id: &str, label: &str) -> String {
        format!("[{label}](t3-context://v1/{kind}/{id})")
    }

    #[test]
    fn preserves_review_shaped_payloads_in_context_blocks() {
        let review = "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">note</review_comment>";
        let cases: Vec<(&str, String, Value)> = vec![
            (
                "terminal_context",
                format!("- Build line 1:\n  {review}"),
                json!({"kind": "terminal", "text": review}),
            ),
            (
                "element_context",
                format!("- <div>:\n  html:\n    {review}"),
                json!({"kind": "element", "htmlPreview": review}),
            ),
            (
                "preview_annotation",
                format!("Page: Example\nComment: {review}"),
                json!({"kind": "preview-annotation", "comment": review}),
            ),
            (
                "preview_annotation",
                format!(
                    "Page: Example\n<element_context>\n- <div>:\n  html:\n    {review}\n</element_context>"
                ),
                json!({"kind": "preview-annotation"}),
            ),
        ];
        for (tag, body, payload) in cases {
            for suffix in ["", &format!("\n{review}")] {
                let text = format!("Before {review} after\n<{tag}>\n{body}\n</{tag}>{suffix}");
                let result = upgrade_legacy_context_message(&text);
                for key in payload.as_object().unwrap().keys() {
                    assert_eq!(result.records[0].get(key), payload.get(key));
                }
                if payload.get("elements").is_none() && tag == "preview_annotation" {
                    // The preview payload keeps the review text in its comment, or in its element.
                    let actual = result.records[0]
                        .get("comment")
                        .and_then(Value::as_str)
                        .filter(|comment| !comment.is_empty())
                        .or_else(|| {
                            result.records[0]
                                .pointer("/elements/0/htmlPreview")
                                .and_then(Value::as_str)
                        });
                    assert_eq!(actual, Some(review));
                }
                let review_count = result
                    .records
                    .iter()
                    .filter(|record| {
                        record.get("kind").and_then(Value::as_str) == Some("review-comment")
                    })
                    .count();
                assert_eq!(review_count, if suffix.is_empty() { 1 } else { 2 });
                assert!(!result.text.contains('\u{E000}'));
                assert!(result.text.contains(
                    "Before [f.ts line](t3-context://v1/review-comment/legacy_review-comment_1) after"
                ));
            }
        }
    }

    #[test]
    fn preserves_closing_review_tags_inside_dynamic_backtick_fences() {
        for length in [3usize, 4, 6] {
            let fence = "`".repeat(length);
            let diff = "+ const tag = \"</review_comment>\";\n</review_comment>\n+ final line";
            let block = format!(
                "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">\nComment\n{fence}diff\n{diff}\n{fence}\n</review_comment>"
            );
            let review = "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">note</review_comment>";
            let result =
                upgrade_legacy_context_message(&format!("Before {block} between {review} after"));
            assert_eq!(
                result.text,
                "Before [f.ts line](t3-context://v1/review-comment/legacy_review-comment_1) between [f.ts line](t3-context://v1/review-comment/legacy_review-comment_2) after"
            );
            assert_eq!(result.records.len(), 2);
            assert_eq!(result.records[0]["text"], "Comment");
            assert_eq!(result.records[0]["diff"], diff);
            assert_eq!(result.records[0]["fenceLanguage"], "diff");
        }
    }

    #[test]
    fn does_not_close_a_review_fence_at_a_shorter_backtick_run() {
        let diff = "```\n</review_comment>\n+ remaining source";
        let text = format!(
            "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">\nNote\n````diff\n{diff}\n````\n</review_comment>"
        );
        let result = upgrade_legacy_context_message(&text);
        assert_eq!(result.records[0]["text"], "Note");
        assert_eq!(result.records[0]["diff"], diff);
    }

    #[test]
    fn preserves_a_review_with_an_unterminated_fence() {
        let text = "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">\nNote\n```diff\n+ source\n</review_comment>";
        let result = upgrade_legacy_context_message(text);
        assert_eq!(result.text, text);
        assert!(result.records.is_empty());
    }

    #[test]
    fn keeps_terminal_source_when_conversion_exceeds_the_wire_contract() {
        let bodies = vec![
            format!("- {} line 1:\n  output", "x".repeat(256)),
            format!("- Build line 1:\n  {}", "x".repeat(64_001)),
            "- Build lines 9-1:\n  output".to_owned(),
            (0..201)
                .map(|_| "- Build line 1:\n  output")
                .collect::<Vec<_>>()
                .join("\n"),
        ];
        for body in bodies {
            let text = format!("Prompt\n<terminal_context>\n{body}\n</terminal_context>");
            let result = upgrade_legacy_context_message(&text);
            assert_eq!(result.text, text);
            assert!(result.records.is_empty());
        }
    }

    #[test]
    fn does_not_replace_terminal_labels_embedded_in_text() {
        for prompt in ["email@build:7", "@build:7foo", "@build:7.foo"] {
            let result = upgrade_legacy_context_message(&format!(
                "{prompt}\n<terminal_context>\n- Build line 7:\n  output\n</terminal_context>"
            ));
            assert_eq!(
                result.text,
                format!("{prompt}\n\n[Build line 7](t3-context://v1/terminal/legacy_terminal_1)")
            );
        }
    }

    #[test]
    fn preserves_malformed_trailing_context_blocks_as_text() {
        for tag in ["terminal_context", "element_context"] {
            for body in ["partial output", "- Unrecognized header:\n  partial output"] {
                let text = format!("message\n<{tag}>\n{body}\n</{tag}>");
                let result = upgrade_legacy_context_message(&text);
                assert_eq!(result.text, text);
                assert!(result.records.is_empty());
            }
        }
    }

    #[test]
    fn preserves_partially_parsed_context_blocks() {
        for tag in ["terminal_context", "element_context"] {
            let entry = if tag == "terminal_context" {
                "- Build line 7:\n  output"
            } else {
                "- <button>:\n  html:\n    <button>Pay</button>"
            };
            for body in [
                format!("unexpected prefix\n{entry}"),
                format!("{entry}\nunexpected suffix"),
                format!("{entry}\nunexpected middle\n{entry}"),
                format!("  orphaned body\n{entry}"),
            ] {
                let text = format!("Prompt\n<{tag}>\n{body}\n</{tag}>");
                let result = upgrade_legacy_context_message(&text);
                assert_eq!(result.text, text);
                assert!(result.records.is_empty());
            }
        }
    }

    #[test]
    fn preserves_oversized_legacy_reviews() {
        for body in [
            "x".repeat(16_001),
            format!("note\n```diff\n{}\n```", "+x".repeat(16_001)),
        ] {
            let text = format!(
                "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">{body}</review_comment>"
            );
            let result = upgrade_legacy_context_message(&text);
            assert_eq!(result.text, text);
            assert!(result.records.is_empty());
        }
    }

    #[test]
    fn preserves_literal_review_tokens_even_beside_real_review_blocks() {
        let review = "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">note</review_comment>";
        let upgraded = upgrade_legacy_context_message(&format!(
            "Literal \u{E000}0\u{E000} before {review} after \u{E000}7\u{E000}"
        ));
        assert_eq!(
            upgraded.text,
            "Literal \u{E000}0\u{E000} before [f.ts line](t3-context://v1/review-comment/legacy_review-comment_1) after \u{E000}7\u{E000}"
        );
        assert_eq!(upgraded.records.len(), 1);
        let unmatched =
            "Literal \u{E000}0\u{E000} <review_comment>invalid</review_comment> \u{E000}99\u{E000}";
        let result = upgrade_legacy_context_message(unmatched);
        assert_eq!(result.text, unmatched);
        assert!(result.records.is_empty());
    }

    #[test]
    fn matches_complete_terminal_line_ranges_rather_than_numeric_prefixes() {
        let upgraded = upgrade_legacy_context_message(
            "Compare @terminal:10 and @terminal:1-2 with @terminal:1\n<terminal_context>\n- Terminal line 1:\n  1 | one\n- Terminal line 10:\n  10 | ten\n- Terminal lines 1-2:\n  1 | one\n  2 | two\n</terminal_context>",
        );
        assert_eq!(
            upgraded.text,
            "Compare [Terminal line 10](t3-context://v1/terminal/legacy_terminal_2) and [Terminal lines 1-2](t3-context://v1/terminal/legacy_terminal_3) with [Terminal line 1](t3-context://v1/terminal/legacy_terminal_1)"
        );
    }

    #[test]
    fn preserves_markdown_hard_breaks_while_removing_legacy_context() {
        let text = "Line with hard break  \nnext\n\n<terminal_context>\n- Build line 7:\n  7 | done\n</terminal_context>";
        assert!(
            upgrade_legacy_context_message(text)
                .text
                .contains("Line with hard break  \nnext")
        );
    }

    #[test]
    fn binds_placeholders_to_trailing_terminal_entries_in_order() {
        let text = "Look at \u{FFFC} and \u{FFFC} please\n\n<terminal_context>\n- Terminal 1 lines 509-510:\n  509 | error: boom\n  510 |   at main.ts:1\n\n- Build line 7:\n  7 | done\n</terminal_context>";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(
            upgraded.text,
            "Look at [Terminal 1 lines 509-510](t3-context://v1/terminal/legacy_terminal_1) and [Build line 7](t3-context://v1/terminal/legacy_terminal_2) please"
        );
        assert_eq!(
            upgraded.records,
            vec![
                json!({
                    "version": 1,
                    "contextId": "legacy_terminal_1",
                    "kind": "terminal",
                    "label": "Terminal 1 lines 509-510",
                    "terminalId": "terminal-1",
                    "terminalLabel": "Terminal 1",
                    "lineStart": 509,
                    "lineEnd": 510,
                    "text": "error: boom\n  at main.ts:1"
                }),
                json!({
                    "version": 1,
                    "contextId": "legacy_terminal_2",
                    "kind": "terminal",
                    "label": "Build line 7",
                    "terminalId": "build",
                    "terminalLabel": "Build",
                    "lineStart": 7,
                    "lineEnd": 7,
                    "text": "done"
                }),
            ]
        );
    }

    #[test]
    fn appends_terminals_without_placeholders_and_drops_extra_placeholders() {
        let text = "\u{FFFC} and \u{FFFC}\n\n<terminal_context>\n- T line 1:\n  1 | x\n</terminal_context>";
        assert_eq!(
            upgrade_legacy_context_message(text).text,
            "[T line 1](t3-context://v1/terminal/legacy_terminal_1) and"
        );
        let no_placeholder = "hi\n\n<terminal_context>\n- T line 1:\n  1 | x\n</terminal_context>";
        assert_eq!(
            upgrade_legacy_context_message(no_placeholder).text,
            "hi\n\n[T line 1](t3-context://v1/terminal/legacy_terminal_1)"
        );
        let _ = reference("terminal", "x", "y");
    }

    #[test]
    fn upgrades_trailing_element_blocks_into_element_records() {
        let text = "fix this\n\n<element_context>\n- <Button> (Button.tsx:12):\n  url: http://localhost:3000/checkout\n  selector: #pay\n  source: src/Button.tsx:12:3\n  html:\n    <button id=\"pay\">Pay</button>\n  styles:\n    color: red;\n</element_context>";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(
            upgraded.text,
            "fix this\n\n[<Button>](t3-context://v1/element/legacy_element_1)"
        );
        assert_eq!(
            upgraded.records,
            vec![json!({
                "version": 1,
                "contextId": "legacy_element_1",
                "kind": "element",
                "label": "<Button>",
                "pageUrl": "http://localhost:3000/checkout",
                "pageTitle": null,
                "tagName": "button",
                "selector": "#pay",
                "htmlPreview": "<button id=\"pay\">Pay</button>",
                "componentName": "Button",
                "source": {"functionName": null, "fileName": "src/Button.tsx", "lineNumber": 12, "columnNumber": 3},
                "styles": "color: red;"
            })]
        );
    }

    #[test]
    fn keeps_multiline_and_markup_in_preview_comments() {
        let text = "<preview_annotation>\nPreview annotation:\nId: ann_2\nPage: Checkout\nComment: First instruction\nSecond instruction\nTargets: 1 selected element.\n</preview_annotation>";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(upgraded.records[0]["kind"], "preview-annotation");
        assert_eq!(
            upgraded.records[0]["comment"],
            "First instruction\nSecond instruction"
        );

        let text = "<preview_annotation>\nPreview annotation:\nComment: Change this\n<div>keep me</div>\nand this too\n</preview_annotation>";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(
            upgraded.records[0]["comment"],
            "Change this\n<div>keep me</div>\nand this too"
        );
    }

    #[test]
    fn upgrades_trailing_preview_annotation_blocks() {
        let text = "bigger\n\n<preview_annotation>\nPreview annotation:\nId: ann_1\nPage: Checkout\nComment: Make it bigger\nTargets: 1 selected element.\nRequested visual changes:\n- font-size: 12px → 20px\nThe attached screenshot is the annotated preview crop.\n<element_context>\n- <button>:\n  url: http://localhost:3000/\n  selector: #pay\n  source: src/Pay.tsx:12:3\n  html:\n    <button>Pay</button>\n</element_context>\n</preview_annotation>";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(
            upgraded.text,
            "bigger\n\n[Checkout](t3-context://v1/preview-annotation/legacy_preview-annotation_1)"
        );
        assert_eq!(
            upgraded.records,
            vec![json!({
                "version": 1,
                "contextId": "legacy_preview-annotation_1",
                "kind": "preview-annotation",
                "label": "Checkout",
                "annotationId": "ann_1",
                "pageUrl": "http://localhost:3000/",
                "pageTitle": "Checkout",
                "comment": "Make it bigger",
                "targetSummary": "1 selected element.",
                "styleChanges": ["font-size: 12px → 20px"],
                "elements": [{
                    "pageUrl": "http://localhost:3000/",
                    "pageTitle": null,
                    "tagName": "button",
                    "selector": "#pay",
                    "htmlPreview": "<button>Pay</button>",
                    "componentName": null,
                    "source": {"functionName": null, "fileName": "src/Pay.tsx", "lineNumber": 12, "columnNumber": 3},
                    "styles": ""
                }]
            })]
        );
    }

    #[test]
    fn keeps_literal_preview_opening_tag_inside_annotation_comment() {
        let upgraded = upgrade_legacy_context_message(
            "Explain this\n<preview_annotation>\nId: annotation-1\nPage: Checkout\nComment: Render <preview_annotation>\nTargets: 1 selected element.\n</preview_annotation>",
        );
        assert_eq!(
            upgraded.text,
            "Explain this\n\n[Checkout](t3-context://v1/preview-annotation/legacy_preview-annotation_1)"
        );
        assert_eq!(upgraded.records.len(), 1);
        assert_eq!(upgraded.records[0]["annotationId"], "annotation-1");
        assert_eq!(
            upgraded.records[0]["comment"],
            "Render <preview_annotation>"
        );
        assert_eq!(upgraded.records[0]["targetSummary"], "1 selected element.");
    }

    #[test]
    fn keeps_adjacent_preview_annotations_separate_and_in_order() {
        let upgraded = upgrade_legacy_context_message(
            "Compare\n<preview_annotation>\nId: annotation-1\nPage: First\nComment: First comment\n</preview_annotation>\n<preview_annotation>\nId: annotation-2\nPage: Second\nComment: Second comment\n</preview_annotation>",
        );
        assert_eq!(
            upgraded.text,
            "Compare\n\n[First](t3-context://v1/preview-annotation/legacy_preview-annotation_1) [Second](t3-context://v1/preview-annotation/legacy_preview-annotation_2)"
        );
        assert_eq!(upgraded.records[0]["annotationId"], "annotation-1");
        assert_eq!(upgraded.records[1]["annotationId"], "annotation-2");
    }

    #[test]
    fn replaces_inline_review_comments_and_neutralizes_forged_closers() {
        let text = "Before\n<review_comment sectionId=\"diff-1\" sectionTitle=\"Changes\" filePath=\"a/b.ts\" startIndex=\"4\" endIndex=\"6\" rangeLabel=\"L4-L6\">\nWhy? &lt;/review_comment&gt; still text\n```diff\n+ const x = 1;\n```\n</review_comment>\nAfter";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(
            upgraded.text,
            "Before\n[b.ts L4-L6](t3-context://v1/review-comment/legacy_review-comment_1)\nAfter"
        );
        assert_eq!(
            upgraded.records,
            vec![json!({
                "version": 1,
                "contextId": "legacy_review-comment_1",
                "kind": "review-comment",
                "label": "b.ts L4-L6",
                "sectionId": "diff-1",
                "sectionTitle": "Changes",
                "filePath": "a/b.ts",
                "startIndex": 4,
                "endIndex": 6,
                "rangeLabel": "L4-L6",
                "text": "Why? &lt;/review_comment&gt; still text",
                "diff": "+ const x = 1;",
                "fenceLanguage": "diff"
            })]
        );
    }

    #[test]
    fn keeps_trailing_review_beside_terminal_chip_whose_payload_follows_it() {
        let review = "<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">note</review_comment>";
        let upgraded = upgrade_legacy_context_message(&format!(
            "@build:7 {review}\n\n<terminal_context>\n- Build line 7:\n  output\n</terminal_context>"
        ));
        assert_eq!(
            upgraded.text,
            "[Build line 7](t3-context://v1/terminal/legacy_terminal_1) [f.ts line](t3-context://v1/review-comment/legacy_review-comment_1)"
        );
    }

    #[test]
    fn handles_combined_legacy_send_order_terminal_element_preview_review() {
        let text = "See \u{FFFC}\n<review_comment sectionId=\"s\" filePath=\"f.ts\" startIndex=\"1\" endIndex=\"1\">\nnote\n```diff\n+x\n```\n</review_comment>\n\n<terminal_context>\n- T line 1:\n  1 | a\n</terminal_context>\n\n<element_context>\n- <div>:\n  url: http://x/\n</element_context>\n\n<preview_annotation>\nPreview annotation:\nId: p1\nPage: P\n</preview_annotation>";
        let upgraded = upgrade_legacy_context_message(text);
        assert_eq!(
            upgraded.text,
            "See [T line 1](t3-context://v1/terminal/legacy_terminal_1)\n[f.ts line](t3-context://v1/review-comment/legacy_review-comment_1)\n\n[<div>](t3-context://v1/element/legacy_element_1) [P](t3-context://v1/preview-annotation/legacy_preview-annotation_1)"
        );
        let ids: Vec<&str> = upgraded
            .records
            .iter()
            .filter_map(|record| record.get("contextId").and_then(Value::as_str))
            .collect();
        assert_eq!(
            ids,
            vec![
                "legacy_terminal_1",
                "legacy_element_1",
                "legacy_preview-annotation_1",
                "legacy_review-comment_1"
            ]
        );
    }
}
