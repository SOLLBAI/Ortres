//! `OrchestrationMessageContext` (`packages/contracts/src/composerContext.ts`), the
//! `SnapShotSource` its image records share with image attachments
//! (`packages/contracts/src/chatAttachment.ts`) and `AssistantCitation`
//! (`packages/contracts/src/assistantCitations.ts`): each decoded, then encoded.

use std::collections::HashSet;

use ortres_shared::assistant_citations::{
    ASSISTANT_CITATION_CONTEXT_LENGTH, ASSISTANT_CITATION_MAX_COMMENT_LENGTH,
    ASSISTANT_CITATION_MAX_ID_LENGTH, ASSISTANT_CITATION_MAX_TEXT_LENGTH,
};
use ortres_shared::js_json;
use serde_json::Value;

use crate::payload_scalars::js_trim;
use crate::turn_item_payload::{
    D, Fail, Fields, array, array_max, boolean, first_of, literal, non_negative_int, nullable,
    positive_int, string, string_max, trimmed, trimmed_max, unknown, utf16_len,
};

const COMPOSER_CONTEXT_KINDS: &[&str] = &[
    "image",
    "file",
    "terminal",
    "element",
    "preview-annotation",
    "review-comment",
    "mention",
    "skill",
    "thread",
    "environment",
    "response",
];
const CONTEXT_ID_MAX_CHARS: usize = 128;
const COMPOSER_CONTEXT_LABEL_MAX_CHARS: usize = 200;
const COMPOSER_CONTEXT_TERMINAL_TEXT_MAX_CHARS: usize = 64_000;
const COMPOSER_CONTEXT_ELEMENT_HTML_MAX_CHARS: usize = 8_000;
const COMPOSER_CONTEXT_ELEMENT_STYLES_MAX_CHARS: usize = 8_000;
const COMPOSER_CONTEXT_REVIEW_TEXT_MAX_CHARS: usize = 16_000;
const COMPOSER_CONTEXT_REVIEW_DIFF_MAX_CHARS: usize = 32_000;
const COMPOSER_CONTEXT_PREVIEW_COMMENT_MAX_CHARS: usize = 8_000;
const COMPOSER_CONTEXT_MAX_RECORDS: usize = 200;
const COMPOSER_CONTEXT_MAX_SERIALIZED_CHARS: usize = 16_000_000;
const UNKNOWN_CONTEXT_PAYLOAD_MAX_CHARS: usize = 64_000;
const GUEST_NAME_MAX_LENGTH: usize = 40;
const GUEST_MESSAGE_MAX_LENGTH: usize = 4_000;
const SNAP_SHOT_ACCESSIBLE_TEXT_MAX_CHARS: usize = 32_000;
const SNAP_SHOT_ACCESSIBILITY_MAX_NODES: usize = 10_000;
const SNAP_SHOT_ACCESSIBILITY_MAX_SERIALIZED_CHARS: usize = 32_000;

/// `JSON.stringify(value).length`.
fn serialized_chars(value: &Value) -> Result<usize, Fail> {
    js_json::stringify(value)
        .map(|text| utf16_len(&text))
        .map_err(|_| Fail::Reject)
}

fn literal_one(value: &Value) -> D {
    match value.as_f64() {
        Some(1.0) => Ok(Value::from(1)),
        _ => Err(Fail::Reject),
    }
}

/// `ComposerContextId`, `ComposerContextReferenceId` and `ContextAttachmentId`.
fn context_id(value: &Value) -> D {
    let id = trimmed_max(CONTEXT_ID_MAX_CHARS)(value)?;
    let valid = id.as_str().is_some_and(|text| {
        text.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    });
    if valid { Ok(id) } else { Err(Fail::Reject) }
}

fn context_label(value: &Value) -> D {
    string_max(COMPOSER_CONTEXT_LABEL_MAX_CHARS)(value)
}

fn short_string(value: &Value) -> D {
    string_max(2_048)(value)
}

fn nullable_short_string(value: &Value) -> D {
    nullable(short_string)(value)
}

fn int_field(record: &Value, key: &str) -> i64 {
    record.get(key).and_then(Value::as_i64).unwrap_or_default()
}

/// Passes `record` on when the integer at `end` is not before the one at `start`.
fn ordered(record: Value, start: &str, end: &str) -> D {
    if int_field(&record, end) >= int_field(&record, start) {
        Ok(record)
    } else {
        Err(Fail::Reject)
    }
}

// ---------------------------------------------------------------------------------------------
// Snapshot source

fn accessibility_bounds(value: &Value) -> D {
    Fields::of(value)?
        .required("x", non_negative_int)?
        .required("y", non_negative_int)?
        .required("width", positive_int)?
        .required("height", positive_int)?
        .done()
}

fn accessibility_state(value: &Value) -> D {
    Fields::of(value)?
        .optional("active", boolean)?
        .optional("busy", boolean)?
        .optional("checked", literal(&["on", "off", "mixed"]))?
        .optional("editable", boolean)?
        .optional("enabled", boolean)?
        .optional("expanded", boolean)?
        .optional("focused", boolean)?
        .optional("selected", boolean)?
        .optional("visible", boolean)?
        .done()
}

fn accessibility_node(value: &Value) -> D {
    Fields::of(value)?
        .required("role", trimmed_max(100))?
        .optional("name", trimmed_max(1_000))?
        .optional("value", trimmed_max(8_000))?
        .optional("description", trimmed_max(2_000))?
        .required("bounds", nullable(accessibility_bounds))?
        .optional("state", accessibility_state)?
        .optional("actions", array_max(32, trimmed_max(100)))?
        .required(
            "children",
            array_max(SNAP_SHOT_ACCESSIBILITY_MAX_NODES, accessibility_node),
        )?
        .done()
}

fn count_nodes(node: &Value) -> usize {
    let children = node.get("children").and_then(Value::as_array);
    1 + children.map_or(0, |children| children.iter().map(count_nodes).sum())
}

fn image_size(value: &Value) -> D {
    Fields::of(value)?
        .required("width", positive_int)?
        .required("height", positive_int)?
        .done()
}

fn element_tree(value: &Value) -> D {
    let tree = Fields::of(value)?
        .tag("format", "element-tree")?
        .tag("coordinateSpace", "captured-image")?
        .required("imageSize", image_size)?
        .required("truncated", boolean)?
        .required("root", accessibility_node)?
        .done()?;
    let nodes = tree.get("root").map_or(0, count_nodes);
    if nodes > SNAP_SHOT_ACCESSIBILITY_MAX_NODES
        || serialized_chars(&tree)? > SNAP_SHOT_ACCESSIBILITY_MAX_SERIALIZED_CHARS
    {
        return Err(Fail::Reject);
    }
    Ok(tree)
}

fn flat_text(value: &Value) -> D {
    Fields::of(value)?
        .tag("format", "flat-text")?
        .required("text", trimmed_max(SNAP_SHOT_ACCESSIBLE_TEXT_MAX_CHARS))?
        .required("truncated", boolean)?
        .done()
}

/// `TrimmedString` of at most `max` characters; it can be empty.
fn trimmed_string_max(max: usize) -> impl Fn(&Value) -> D {
    move |value| {
        let text = js_trim(value.as_str().ok_or(Fail::Reject)?);
        if utf16_len(text) > max {
            return Err(Fail::Reject);
        }
        Ok(Value::from(text))
    }
}

fn png_data_url(value: &Value) -> D {
    const PREFIX: &str = "data:image/png;base64,";
    let url = trimmed_max(100_000)(value)?;
    let valid = url
        .as_str()
        .and_then(|text| text.get(..PREFIX.len()))
        .is_some_and(|start| start.eq_ignore_ascii_case(PREFIX));
    if valid { Ok(url) } else { Err(Fail::Reject) }
}

/// `SnapShotSource`.
pub(crate) fn snap_shot_source(value: &Value) -> D {
    Fields::of(value)?
        .tag("kind", "snap-shot")?
        .required("capturedAt", string)?
        .required("appName", trimmed_max(255))?
        .required("windowTitle", trimmed_string_max(1_000))?
        .optional(
            "accessibleText",
            trimmed_max(SNAP_SHOT_ACCESSIBLE_TEXT_MAX_CHARS),
        )?
        .optional("accessibility", |value| {
            first_of(value, &[&flat_text, &element_tree])
        })?
        .optional("appIdentifier", trimmed_max(255))?
        .optional("appIconDataUrl", png_data_url)?
        .done()
}

// ---------------------------------------------------------------------------------------------
// Records

fn assistant_citation(value: &Value) -> D {
    let citation = Fields::of(value)?
        .required("version", literal_one)?
        .required(
            "environmentId",
            trimmed_max(ASSISTANT_CITATION_MAX_ID_LENGTH),
        )?
        .required("threadId", trimmed_max(ASSISTANT_CITATION_MAX_ID_LENGTH))?
        .required("messageId", trimmed_max(ASSISTANT_CITATION_MAX_ID_LENGTH))?
        .required("text", string_max(ASSISTANT_CITATION_MAX_TEXT_LENGTH))?
        .optional("comment", string_max(ASSISTANT_CITATION_MAX_COMMENT_LENGTH))?
        .required("start", non_negative_int)?
        .required("end", non_negative_int)?
        .required("prefix", string_max(ASSISTANT_CITATION_CONTEXT_LENGTH))?
        .required("suffix", string_max(ASSISTANT_CITATION_CONTEXT_LENGTH))?
        .done()?;
    let has_text = citation
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| !js_trim(text).is_empty());
    if has_text && int_field(&citation, "end") > int_field(&citation, "start") {
        Ok(citation)
    } else {
        Err(Fail::Reject)
    }
}

/// `recordBase` and the record's `kind`.
fn record_of<'a>(value: &'a Value, kind: &'static str) -> Result<Fields<'a>, Fail> {
    let mut fields = Fields::of(value)?;
    fields
        .required("version", literal_one)?
        .required("contextId", context_id)?
        .required("label", context_label)?
        .tag("kind", kind)?;
    Ok(fields)
}

fn attachment_binding(fields: &mut Fields<'_>) -> Result<(), Fail> {
    fields
        .required("attachmentId", context_id)?
        .required("name", trimmed_max(255))?
        .required("mimeType", trimmed_max(100))?
        .required("sizeBytes", non_negative_int)?;
    Ok(())
}

fn element_context_source(value: &Value) -> D {
    Fields::of(value)?
        .required("functionName", nullable_short_string)?
        .required("fileName", nullable_short_string)?
        .required("lineNumber", nullable(non_negative_int))?
        .required("columnNumber", nullable(non_negative_int))?
        .done()
}

fn element_context_details(fields: &mut Fields<'_>) -> Result<(), Fail> {
    fields
        .required("pageUrl", short_string)?
        .required("pageTitle", nullable_short_string)?
        .required("tagName", trimmed_max(255))?
        .required("selector", nullable_short_string)?
        .required(
            "htmlPreview",
            string_max(COMPOSER_CONTEXT_ELEMENT_HTML_MAX_CHARS),
        )?
        .required("componentName", nullable_short_string)?
        .required("source", nullable(element_context_source))?
        .required(
            "styles",
            string_max(COMPOSER_CONTEXT_ELEMENT_STYLES_MAX_CHARS),
        )?;
    Ok(())
}

fn style_change_detail(value: &Value) -> D {
    Fields::of(value)?
        .required("targetId", short_string)?
        .required("selector", nullable_short_string)?
        .required("property", short_string)?
        .required(
            "previousValue",
            string_max(COMPOSER_CONTEXT_ELEMENT_STYLES_MAX_CHARS),
        )?
        .required(
            "value",
            string_max(COMPOSER_CONTEXT_ELEMENT_STYLES_MAX_CHARS),
        )?
        .done()
}

fn pull_request_context_metadata(value: &Value) -> D {
    Fields::of(value)?
        .required("number", positive_int)?
        .required("title", short_string)?
        .required("url", short_string)?
        .required("headBranch", short_string)?
        .required("baseBranch", short_string)?
        .required("state", literal(&["open", "closed", "merged"]))?
        .required("isDraft", boolean)?
        .done()
}

fn response_subagent(value: &Value) -> D {
    Fields::of(value)?
        .required("threadId", trimmed)?
        .required("title", context_label)?
        .optional("environmentId", trimmed)?
        .done()
}

/// `ComposerContextKind` when it is not one this build knows.
fn unknown_context_kind(value: &Value) -> D {
    let kind = trimmed_max(40)(value)?;
    let valid = kind.as_str().is_some_and(|text| {
        text.starts_with(|c: char| c.is_ascii_lowercase())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && !COMPOSER_CONTEXT_KINDS.contains(&text)
    });
    if valid { Ok(kind) } else { Err(Fail::Reject) }
}

fn unknown_context_payload(value: &Value) -> D {
    let payload = unknown(value)?;
    if serialized_chars(&payload)? > UNKNOWN_CONTEXT_PAYLOAD_MAX_CHARS {
        return Err(Fail::Reject);
    }
    Ok(payload)
}

/// `ComposerContextRecord`.
fn composer_context_record(value: &Value) -> D {
    let kind = value.get("kind").and_then(Value::as_str);
    match kind {
        Some("image") => {
            let mut fields = record_of(value, "image")?;
            attachment_binding(&mut fields)?;
            fields.optional("source", snap_shot_source)?.done()
        }
        Some("file") => {
            let mut fields = record_of(value, "file")?;
            attachment_binding(&mut fields)?;
            fields.done()
        }
        Some("terminal") => {
            let record = record_of(value, "terminal")?
                .required("terminalId", trimmed_max(255))?
                .required("terminalLabel", trimmed_max(255))?
                .required("lineStart", non_negative_int)?
                .required("lineEnd", non_negative_int)?
                .required("text", string_max(COMPOSER_CONTEXT_TERMINAL_TEXT_MAX_CHARS))?
                .done()?;
            ordered(record, "lineStart", "lineEnd")
        }
        Some("element") => {
            let mut fields = record_of(value, "element")?;
            element_context_details(&mut fields)?;
            fields.done()
        }
        Some("preview-annotation") => record_of(value, "preview-annotation")?
            .required("annotationId", short_string)?
            .required("pageUrl", short_string)?
            .required("pageTitle", nullable_short_string)?
            .required(
                "comment",
                string_max(COMPOSER_CONTEXT_PREVIEW_COMMENT_MAX_CHARS),
            )?
            .required("targetSummary", short_string)?
            .required("styleChanges", array_max(200, short_string))?
            .optional(
                "elements",
                array_max(50, |value| {
                    let mut fields = Fields::of(value)?;
                    element_context_details(&mut fields)?;
                    fields.done()
                }),
            )?
            .optional("elementIds", array_max(50, short_string))?
            .optional("regionCount", non_negative_int)?
            .optional("strokeCount", non_negative_int)?
            .optional("styleChangeDetails", array_max(200, style_change_detail))?
            .optional("screenshotContextId", context_id)?
            .done(),
        Some("review-comment") => {
            let record = record_of(value, "review-comment")?
                .required("sectionId", trimmed_max(255))?
                .required("sectionTitle", short_string)?
                .required("filePath", trimmed_max(2_048))?
                .required("startIndex", non_negative_int)?
                .required("endIndex", non_negative_int)?
                .required("rangeLabel", short_string)?
                .required("text", string_max(COMPOSER_CONTEXT_REVIEW_TEXT_MAX_CHARS))?
                .required("diff", string_max(COMPOSER_CONTEXT_REVIEW_DIFF_MAX_CHARS))?
                .optional("fenceLanguage", string_max(64))?
                .optional("pullRequest", pull_request_context_metadata)?
                .done()?;
            ordered(record, "startIndex", "endIndex")
        }
        Some("mention") => record_of(value, "mention")?
            .required("path", trimmed_max(2_048))?
            .done(),
        Some("skill") => record_of(value, "skill")?
            .required("name", trimmed_max(255))?
            .done(),
        Some("thread") => record_of(value, "thread")?
            .required("environmentId", trimmed)?
            .required("threadId", trimmed)?
            .required("title", context_label)?
            .done(),
        Some("environment") => record_of(value, "environment")?
            .required("environmentId", trimmed)?
            .done(),
        Some("response") => record_of(value, "response")?
            .required("citation", assistant_citation)?
            .required("itemId", trimmed)?
            .optional("subagents", array_max(20, response_subagent))?
            .done(),
        _ => Fields::of(value)?
            .required("version", literal_one)?
            .required("contextId", context_id)?
            .required("label", context_label)?
            .required("kind", unknown_context_kind)?
            .required("payload", unknown_context_payload)?
            .done(),
    }
}

fn guest_message_attribution(value: &Value) -> D {
    Fields::of(value)?
        .required("guestMessageId", trimmed)?
        .required("name", trimmed_max(GUEST_NAME_MAX_LENGTH))?
        .required("text", string_max(GUEST_MESSAGE_MAX_LENGTH))?
        .optional("shareId", trimmed)?
        .done()
}

/// The records that decode; `ForwardCompatibleArray` drops the others.
fn context_records(value: &Value) -> D {
    let raw = array_max(COMPOSER_CONTEXT_MAX_RECORDS, unknown)(value)?;
    if serialized_chars(&raw)? > COMPOSER_CONTEXT_MAX_SERIALIZED_CHARS {
        return Err(Fail::Reject);
    }
    let records = array(|record| match composer_context_record(record) {
        Err(Fail::Reject) => Ok(Value::Null),
        decoded => decoded,
    })(&raw)?;
    let Value::Array(mut records) = records else {
        return Err(Fail::Reject);
    };
    records.retain(|record| !record.is_null());
    let ids: HashSet<Option<&str>> = records
        .iter()
        .map(|record| record.get("contextId").and_then(Value::as_str))
        .collect();
    if ids.len() != records.len() {
        return Err(Fail::Reject);
    }
    Ok(Value::Array(records))
}

/// `OrchestrationMessageContext`.
pub(crate) fn orchestration_message_context(value: &Value) -> D {
    Fields::of(value)?
        .required("version", literal_one)?
        .optional("guest", guest_message_attribution)?
        .required("records", context_records)?
        .done()
}
