//! The files and the composer context of a client's message (`chatAttachment.ts` and
//! `composerContext.ts` of packages/contracts). A check holds only for a value that Node's schema
//! takes and leaves as it is. A picture of another app's window, and a record or file of a kind that
//! this version does not know, are left to Node.

use std::collections::HashSet;

use ortres_provider::tool_output::PROVIDER_SEND_TURN_MAX_IMAGE_BYTES;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::client_commands::{Holds, is_name, is_record, is_sequence, is_struct};

const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 100;
const MAX_RECORDS: usize = 200;
const MAX_CONTEXT: usize = 16_000_000;
const MAX_CITATION: usize = 8_000;
const MAX_CITATION_ID: usize = 4_096;

fn text<const MAX: usize>(value: &Value) -> bool {
    let text = value.as_str();
    text.is_some_and(|text| text.len() <= MAX || text.encode_utf16().count() <= MAX)
}

fn text_or_null<const MAX: usize>(value: &Value) -> bool {
    value.is_null() || text::<MAX>(value)
}

fn name<const MAX: usize>(value: &Value) -> bool {
    is_name(value) && text::<MAX>(value)
}

/// `ChatAttachmentId` and `ComposerContextId`.
fn slug(value: &Value) -> bool {
    let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    let text = value.as_str();
    text.is_some_and(|text| (1..=128).contains(&text.len()) && text.bytes().all(is_allowed))
}

fn list_of<const MAX: usize>(value: &Value, holds: Holds) -> bool {
    let list = value.as_array();
    list.is_some_and(|list| list.len() <= MAX && list.iter().all(holds))
}

pub(super) fn is_positive(value: &Value) -> bool {
    is_sequence(value) && value.as_u64() != Some(0)
}

fn is_sequence_or_null(value: &Value) -> bool {
    value.is_null() || is_sequence(value)
}

fn is_image_type(value: &Value) -> bool {
    let start = value.as_str().and_then(|text| text.get(..6));
    name::<100>(value) && start.is_some_and(|start| start.eq_ignore_ascii_case("image/"))
}

fn is_attachment(value: &Value) -> bool {
    let image_limit = PROVIDER_SEND_TURN_MAX_IMAGE_BYTES as u64;
    let size = value["sizeBytes"].as_u64().unwrap_or(u64::MAX);
    let (holds_type, sizes): (Holds, _) = match value["type"].as_str() {
        Some("image") => (is_image_type, 0..=image_limit),
        Some("file") => (name::<100>, 1..=MAX_FILE_BYTES),
        _ => return false,
    };
    let required: &[(&str, Holds)] = &[
        ("type", Value::is_string),
        ("id", slug),
        ("name", name::<255>),
        ("mimeType", holds_type),
        ("sizeBytes", is_sequence),
    ];
    let is_pasted: Holds = |source| {
        is_struct(source, &[("_tag", Value::is_string)]) && source["_tag"] == "pasted-text"
    };
    let source = [("source", is_pasted)];
    let optional = if value["type"] == "file" {
        &source[..]
    } else {
        &[]
    };
    sizes.contains(&size) && is_record(value, &[required], optional)
}

pub(super) fn are_attachments(value: &Value) -> bool {
    let attachments = value.as_array();
    attachments.is_some_and(|attachments| attachments.iter().all(is_attachment))
}

/// `UserInputAttachments`.
pub(super) fn are_answer_attachments(value: &Value) -> bool {
    let by_question = value.as_object();
    by_question.is_some_and(|by_question| {
        let mut lists = by_question.values();
        lists.all(|list| list_of::<MAX_ATTACHMENTS>(list, is_attachment))
    })
}

const BASE: &[(&str, Holds)] = &[
    ("version", |value| value.as_u64() == Some(1)),
    ("contextId", slug),
    ("label", text::<200>),
    ("kind", Value::is_string),
];
const FILE: &[(&str, Holds)] = &[
    ("attachmentId", slug),
    ("name", name::<255>),
    ("mimeType", name::<100>),
    ("sizeBytes", is_sequence),
];
const TERMINAL: &[(&str, Holds)] = &[
    ("terminalId", name::<255>),
    ("terminalLabel", name::<255>),
    ("lineStart", is_sequence),
    ("lineEnd", is_sequence),
    ("text", text::<64_000>),
];
const ELEMENT: &[(&str, Holds)] = &[
    ("pageUrl", text::<2_048>),
    ("pageTitle", text_or_null::<2_048>),
    ("tagName", name::<255>),
    ("selector", text_or_null::<2_048>),
    ("htmlPreview", text::<8_000>),
    ("componentName", text_or_null::<2_048>),
    ("source", |value| {
        value.is_null() || is_struct(value, ELEMENT_SOURCE)
    }),
    ("styles", text::<8_000>),
];
const ELEMENT_SOURCE: &[(&str, Holds)] = &[
    ("functionName", text_or_null::<2_048>),
    ("fileName", text_or_null::<2_048>),
    ("lineNumber", is_sequence_or_null),
    ("columnNumber", is_sequence_or_null),
];
const ANNOTATION: &[(&str, Holds)] = &[
    ("annotationId", text::<2_048>),
    ("pageUrl", text::<2_048>),
    ("pageTitle", text_or_null::<2_048>),
    ("comment", text::<8_000>),
    ("targetSummary", text::<2_048>),
    ("styleChanges", |value| list_of::<200>(value, text::<2_048>)),
];
const ANNOTATION_OPTIONS: &[(&str, Holds)] = &[
    ("elements", |value| {
        list_of::<50>(value, |element| is_struct(element, ELEMENT))
    }),
    ("elementIds", |value| list_of::<50>(value, text::<2_048>)),
    ("regionCount", is_sequence),
    ("strokeCount", is_sequence),
    ("styleChangeDetails", |value| {
        list_of::<200>(value, |change| is_struct(change, STYLE_CHANGE))
    }),
    ("screenshotContextId", slug),
];
const STYLE_CHANGE: &[(&str, Holds)] = &[
    ("targetId", text::<2_048>),
    ("selector", text_or_null::<2_048>),
    ("property", text::<2_048>),
    ("previousValue", text::<8_000>),
    ("value", text::<8_000>),
];
const REVIEW_COMMENT: &[(&str, Holds)] = &[
    ("sectionId", name::<255>),
    ("sectionTitle", text::<2_048>),
    ("filePath", name::<2_048>),
    ("startIndex", is_sequence),
    ("endIndex", is_sequence),
    ("rangeLabel", text::<2_048>),
    ("text", text::<16_000>),
    ("diff", text::<32_000>),
];
const REVIEW_COMMENT_OPTIONS: &[(&str, Holds)] = &[
    ("fenceLanguage", text::<64>),
    ("pullRequest", |value| is_struct(value, PULL_REQUEST)),
];
const PULL_REQUEST: &[(&str, Holds)] = &[
    ("number", is_positive),
    ("title", text::<2_048>),
    ("url", text::<2_048>),
    ("headBranch", text::<2_048>),
    ("baseBranch", text::<2_048>),
    ("state", |value| {
        matches!(value.as_str(), Some("open" | "closed" | "merged"))
    }),
    ("isDraft", Value::is_boolean),
];
const THREAD: &[(&str, Holds)] = &[
    ("environmentId", is_name),
    ("threadId", is_name),
    ("title", text::<200>),
];
const RESPONSE: &[(&str, Holds)] = &[("citation", is_citation), ("itemId", is_name)];
const RESPONSE_OPTIONS: &[(&str, Holds)] = &[("subagents", |value| {
    list_of::<20>(value, |subagent| {
        is_record(
            subagent,
            &[&[("threadId", is_name), ("title", text::<200>)]],
            &[("environmentId", is_name)],
        )
    })
})];
const CITATION: &[(&str, Holds)] = &[
    ("version", |value| value.as_u64() == Some(1)),
    ("environmentId", name::<MAX_CITATION_ID>),
    ("threadId", name::<MAX_CITATION_ID>),
    ("messageId", name::<MAX_CITATION_ID>),
    ("text", text::<MAX_CITATION>),
    ("start", is_sequence),
    ("end", is_sequence),
    ("prefix", text::<32>),
    ("suffix", text::<32>),
];

fn is_citation(value: &Value) -> bool {
    is_record(value, &[CITATION], &[("comment", text::<MAX_CITATION>)])
        && value["end"].as_u64() > value["start"].as_u64()
        && value["text"]
            .as_str()
            .is_some_and(|text| !js_trim(text).is_empty())
}

/// `KnownComposerContextRecord`.
fn is_context_record(value: &Value) -> bool {
    let is_ordered = |from: &str, to: &str| value[to].as_u64() >= value[from].as_u64();
    let (required, optional): (&[(&str, Holds)], &[(&str, Holds)]) = match value["kind"].as_str() {
        Some("image" | "file") => (FILE, &[]),
        Some("terminal") if is_ordered("lineStart", "lineEnd") => (TERMINAL, &[]),
        Some("element") => (ELEMENT, &[]),
        Some("preview-annotation") => (ANNOTATION, ANNOTATION_OPTIONS),
        Some("review-comment") if is_ordered("startIndex", "endIndex") => {
            (REVIEW_COMMENT, REVIEW_COMMENT_OPTIONS)
        }
        Some("mention") => (&[("path", name::<2_048>)], &[]),
        Some("skill") => (&[("name", name::<255>)], &[]),
        Some("thread") => (THREAD, &[]),
        Some("environment") => (&[("environmentId", is_name)], &[]),
        Some("response") => (RESPONSE, RESPONSE_OPTIONS),
        _ => return false,
    };
    is_record(value, &[BASE, required], optional)
}

/// `OrchestrationMessageContext`, without the `guest` that only the server sets.
pub(super) fn is_context(value: &Value) -> bool {
    let has_known_records = |records: &Value| {
        // No longer than its UTF-8 form.
        let is_short = records.to_string().len() <= MAX_CONTEXT;
        let records = records.as_array();
        is_short
            && records.is_some_and(|records| {
                let ids = records.iter().map(|record| record["contextId"].as_str());
                records.len() <= MAX_RECORDS
                    && records.iter().all(is_context_record)
                    && ids.collect::<HashSet<_>>().len() == records.len()
            })
    };
    value["version"].as_u64() == Some(1)
        && has_known_records(&value["records"])
        && value.as_object().is_some_and(|context| context.len() == 2)
}

/// The files that a command or a launch names.
pub fn named_attachments(payload: &Value) -> Vec<&Value> {
    let by_question = payload["attachmentsByQuestionId"].as_object();
    let answers = by_question.into_iter().flat_map(Map::values);
    [
        &payload["attachments"],
        &payload["initialMessage"]["attachments"],
    ]
    .into_iter()
    .chain(answers)
    .filter_map(Value::as_array)
    .flatten()
    .collect()
}

#[cfg(test)]
#[path = "client_message_fields_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
