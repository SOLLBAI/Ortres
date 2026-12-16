use serde_json::{Map, Value};

const CONTEXT_ENVELOPE_TAG: &str = "t3_context";
const CONTEXT_ENTRY_TAG: &str = "context";

/// The fields of `UserInputAttachmentAnswerPayload` these functions read.
#[derive(Debug, Clone, PartialEq)]
pub struct UserInputAttachmentAnswerPayload {
    pub request_id: String,
    pub question_text_by_id: Option<Vec<(String, String)>>,
    pub answers: Map<String, Value>,
    /// attachmentsByQuestionId: question id -> attachment names, in insertion order.
    pub attachments_by_question_id: Vec<(String, Vec<String>)>,
}

/// JS `\s` (and `trim`) exactly: Rust's `char::is_whitespace` includes U+0085 and misses U+FEFF.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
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

fn normalize_js_whitespace(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if is_js_space(c) {
            pending_space = true;
        } else {
            if pending_space && !result.is_empty() {
                result.push(' ');
            }
            pending_space = false;
            result.push(c);
        }
    }
    result
}

fn escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn marker_envelope_prefix() -> String {
    format!("\n\n<{CONTEXT_ENVELOPE_TAG} version=\"1\">\n<{CONTEXT_ENTRY_TAG} kind=\"")
}

fn envelope_close() -> String {
    format!("</{CONTEXT_ENVELOPE_TAG}>")
}

struct ProviderMarker<'a> {
    end: usize,
    kind: &'a str,
    label: &'a str,
    id: &'a str,
}

/// Matches `PROVIDER_MARKER` at `start`: `\[([A-Z][^[\]:;\n]*): ([^[\];\n]*); ref=([^[\]\s]+)\]`.
fn match_provider_marker_at(text: &str, start: usize) -> Option<ProviderMarker<'_>> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let kind_start = start + 1;
    if !bytes.get(kind_start).is_some_and(u8::is_ascii_uppercase) {
        return None;
    }
    let mut pos = kind_start + 1;
    while pos < bytes.len() && !matches!(bytes[pos], b'[' | b']' | b':' | b';' | b'\n') {
        pos += 1;
    }
    let kind = text.get(kind_start..pos)?;
    if bytes.get(pos) != Some(&b':') || bytes.get(pos + 1) != Some(&b' ') {
        return None;
    }
    let label_start = pos + 2;
    pos = label_start;
    while pos < bytes.len() && !matches!(bytes[pos], b'[' | b']' | b';' | b'\n') {
        pos += 1;
    }
    let label = text.get(label_start..pos)?;
    if bytes.get(pos..pos + 6) != Some(b"; ref=".as_slice()) {
        return None;
    }
    let id_start = pos + 6;
    let mut id_end = id_start;
    let mut has_id_char = false;
    for (offset, c) in text.get(id_start..)?.char_indices() {
        if c == '[' || c == ']' || is_js_space(c) {
            break;
        }
        has_id_char = true;
        id_end = id_start + offset + c.len_utf8();
    }
    if !has_id_char || bytes.get(id_end) != Some(&b']') {
        return None;
    }
    let id = text.get(id_start..id_end)?;
    Some(ProviderMarker {
        end: id_end + 1,
        kind,
        label,
        id,
    })
}

/// `composerContextProviderTextForDisplay`.
pub fn composer_context_provider_text_for_display(text: &str) -> String {
    let prefix = marker_envelope_prefix();
    let close_tag = envelope_close();
    let mut result = String::new();
    let mut cursor = 0usize;
    let mut search_from = 0usize;
    while let Some(relative) = text.get(search_from..).and_then(|rest| rest.find('[')) {
        let match_start = search_from + relative;
        let Some(marker) = match_provider_marker_at(text, match_start) else {
            search_from = match_start + 1;
            continue;
        };
        search_from = marker.end;
        if match_start < cursor {
            continue;
        }
        let Some(after_marker) = text.get(marker.end..) else {
            continue;
        };
        if !after_marker.starts_with(&prefix) {
            continue;
        }
        let kind_quote_search = marker.end + prefix.len();
        let Some(kind_quote_relative) = text
            .get(kind_quote_search..)
            .and_then(|rest| rest.find('"'))
        else {
            continue;
        };
        let kind_quote = kind_quote_search + kind_quote_relative;
        let expected_id = format!(" id=\"{}\"", escape_attribute(marker.id));
        let Some(after_kind_quote) = text.get(kind_quote + 1..) else {
            continue;
        };
        if !after_kind_quote.starts_with(&expected_id) {
            continue;
        }
        let Some(close_relative) = text
            .get(kind_quote..)
            .and_then(|rest| rest.find(&close_tag))
        else {
            continue;
        };
        let close = kind_quote + close_relative;
        result.push_str(&text[cursor..match_start]);
        result.push('[');
        result.push_str(marker.kind);
        result.push_str(": ");
        result.push_str(marker.label);
        result.push(']');
        cursor = close + close_tag.len();
    }
    result.push_str(&text[cursor..]);
    result
}

/// `getQuestionAnswerText`.
pub fn get_question_answer_text(value: &Value) -> String {
    match value {
        Value::String(text) => composer_context_provider_text_for_display(text),
        Value::Array(items) => items
            .iter()
            .map(get_question_answer_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(map) => map
            .get("answers")
            .map_or_else(String::new, get_question_answer_text),
        _ => String::new(),
    }
}

/// JS array-index keys sort ascending first; the other keys keep insertion order.
fn array_index_rank(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = key.parse::<u32>().ok()?;
    if value == u32::MAX { None } else { Some(value) }
}

/// `Object.values` order for `(key, value)` pairs: array indexes ascending, then insertion order.
fn ordered_object_values<'a, T>(entries: impl IntoIterator<Item = (&'a str, &'a T)>) -> Vec<&'a T> {
    let mut ranked: Vec<(Option<u32>, usize, &'a T)> = entries
        .into_iter()
        .enumerate()
        .map(|(index, (key, value))| (array_index_rank(key), index, value))
        .collect();
    ranked.sort_by_key(|(rank, index, _)| (rank.is_none(), rank.unwrap_or(0), *index));
    ranked.into_iter().map(|(_, _, value)| value).collect()
}

fn ordered_question_texts(answer: &UserInputAttachmentAnswerPayload) -> Vec<&str> {
    let Some(entries) = answer.question_text_by_id.as_ref() else {
        return Vec::new();
    };
    ordered_object_values(entries.iter().map(|(key, value)| (key.as_str(), value)))
        .into_iter()
        .map(String::as_str)
        .collect()
}

/// `getQuestionTextPreview`.
pub fn get_question_text_preview(answer: &UserInputAttachmentAnswerPayload) -> String {
    ordered_question_texts(answer)
        .into_iter()
        .map(normalize_js_whitespace)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// `getQuestionAnswerPreview`.
pub fn get_question_answer_preview(answer: &UserInputAttachmentAnswerPayload) -> String {
    let answers = ordered_object_values(
        answer
            .answers
            .iter()
            .map(|(key, value)| (key.as_str(), value)),
    )
    .into_iter()
    .map(get_question_answer_text)
    .filter(|text| !text.is_empty())
    .collect::<Vec<_>>();
    let attachments = ordered_object_values(
        answer
            .attachments_by_question_id
            .iter()
            .map(|(key, value)| (key.as_str(), value)),
    )
    .into_iter()
    .flat_map(|names| names.iter().map(String::as_str))
    .collect::<Vec<_>>();
    let preview = if !answers.is_empty() {
        answers.join(" · ")
    } else if !attachments.is_empty() {
        attachments.join(", ")
    } else {
        ordered_question_texts(answer).join(" · ")
    };
    normalize_js_whitespace(&preview)
}

/// `hasQuestionAnswer`.
pub fn has_question_answer(answer: &UserInputAttachmentAnswerPayload) -> bool {
    answer
        .answers
        .values()
        .any(|value| !get_question_answer_text(value).is_empty())
        || answer
            .attachments_by_question_id
            .iter()
            .any(|(_, names)| !names.is_empty())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn env_text() -> String {
        [
            "See my note: [Review comment: notes.md L2; ref=review-comment_c1]",
            "",
            "<t3_context version=\"1\">",
            "<context kind=\"review-comment\" id=\"review-comment_c1\">",
            "file: notes.md",
            "</context>",
            "</t3_context>",
        ]
        .join("\n")
    }

    fn payload(
        answers: Value,
        question_text_by_id: Option<Vec<(&str, &str)>>,
        attachments_by_question_id: Vec<(&str, Vec<&str>)>,
    ) -> UserInputAttachmentAnswerPayload {
        UserInputAttachmentAnswerPayload {
            request_id: "r".to_owned(),
            question_text_by_id: question_text_by_id.map(|entries| {
                entries
                    .into_iter()
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .collect()
            }),
            answers: answers.as_object().cloned().unwrap_or_default(),
            attachments_by_question_id: attachments_by_question_id
                .into_iter()
                .map(|(key, names)| {
                    (
                        key.to_owned(),
                        names.into_iter().map(str::to_owned).collect(),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn drops_the_context_envelope_after_its_marker() {
        let env = env_text();
        assert_eq!(
            get_question_answer_text(&Value::String(env)),
            "See my note: [Review comment: notes.md L2]"
        );
    }

    #[test]
    fn keeps_typed_xml_that_is_not_after_a_marker() {
        let text = "Use this XML literally: <t3_context version=\"1\"><context kind=\"review-comment\" id=\"example\">keep me</context></t3_context>";
        assert_eq!(get_question_answer_text(&Value::String(text.into())), text);
    }

    #[test]
    fn keeps_text_without_a_matching_envelope() {
        for text in [
            "[Review comment: a.md L1; ref=x1] tail",
            "[review: x; ref=y]",
            "",
            "plain",
        ] {
            assert_eq!(get_question_answer_text(&Value::String(text.into())), text);
        }
    }

    #[test]
    fn requires_the_escaped_id_in_the_context_tag() {
        let lines = [
            "A [File: a.ts; ref=f&1]",
            "",
            "<t3_context version=\"1\">",
            "<context kind=\"file\" id=\"f&1\">",
            "x",
            "</context>",
            "</t3_context>",
            " after",
        ];
        let raw_id = lines.join("\n");
        assert_eq!(
            get_question_answer_text(&Value::String(raw_id.clone())),
            raw_id
        );
        let escaped_id = raw_id.replace("id=\"f&1\"", "id=\"f&amp;1\"");
        assert_eq!(
            get_question_answer_text(&Value::String(escaped_id)),
            "A [File: a.ts]\n after"
        );
    }

    #[test]
    fn drops_each_envelope_in_a_text_with_two_contexts() {
        let first = env_text();
        let second = first.replace("c1", "c2");
        let text = format!("{first} and {second}");
        assert_eq!(
            get_question_answer_text(&Value::String(text)),
            "See my note: [Review comment: notes.md L2] and See my note: [Review comment: notes.md L2]"
        );
    }

    #[test]
    fn reads_non_string_answer_values() {
        assert_eq!(
            get_question_answer_text(&json!(["a", "", ["b"], {"answers": "c"}])),
            "a, b, c"
        );
        assert_eq!(
            get_question_answer_text(&json!({"answers": ["x", "y"]})),
            "x, y"
        );
        assert_eq!(get_question_answer_text(&json!({"other": 1})), "");
        assert_eq!(get_question_answer_text(&json!(5)), "");
        assert_eq!(get_question_answer_text(&Value::Null), "");
        assert_eq!(get_question_answer_text(&json!(true)), "");
        assert_eq!(get_question_answer_text(&json!([null, "z"])), "z");
    }

    #[test]
    fn previews_answers_and_question_texts() {
        let env = env_text();
        let answer = payload(
            json!({"q1": env}),
            Some(vec![("q1", "What should change?")]),
            vec![],
        );
        assert_eq!(
            get_question_answer_preview(&answer),
            "See my note: [Review comment: notes.md L2]"
        );
        assert_eq!(get_question_text_preview(&answer), "What should change?");
        assert!(has_question_answer(&answer));

        let answer = payload(json!({"q1": "  a\n\n b ", "q2": ["x", "y"]}), None, vec![]);
        assert_eq!(get_question_answer_preview(&answer), "a b · x, y");
        assert_eq!(get_question_text_preview(&answer), "");
        assert!(has_question_answer(&answer));

        let answer = payload(
            json!({"q1": ""}),
            None,
            vec![("q1", vec!["shot.png"]), ("q2", vec!["b.txt"])],
        );
        assert_eq!(get_question_answer_preview(&answer), "shot.png, b.txt");
        assert_eq!(get_question_text_preview(&answer), "");
        assert!(has_question_answer(&answer));

        let answer = payload(
            json!({}),
            Some(vec![
                ("b", " Pick\tone "),
                ("a", ""),
                ("2", "two"),
                ("1", "one"),
            ]),
            vec![],
        );
        assert_eq!(
            get_question_answer_preview(&answer),
            "one · two · Pick one ·"
        );
        assert_eq!(get_question_text_preview(&answer), "one · two · Pick one");
        assert!(!has_question_answer(&answer));

        let answer = payload(json!({}), None, vec![("q", vec![])]);
        assert_eq!(get_question_answer_preview(&answer), "");
        assert_eq!(get_question_text_preview(&answer), "");
        assert!(!has_question_answer(&answer));

        let answer = payload(
            json!({"b": "second", "10": "ten", "2": "two"}),
            None,
            vec![],
        );
        assert_eq!(get_question_answer_preview(&answer), "two · ten · second");
        assert_eq!(get_question_text_preview(&answer), "");
        assert!(has_question_answer(&answer));
    }
}
