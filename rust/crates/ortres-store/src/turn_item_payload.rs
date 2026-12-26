//! `decodeTurnItemPayload` followed by the encode Node does before it sends an item: the stored
//! `payload_json` is decoded with `OrchestrationV2TurnItemJson` and encoded again, so keys come
//! in schema field order, undeclared keys are dropped and dates are canonical. A row with a
//! number serde_json spells unlike JavaScript is right by value, not as text.

use serde_json::{Map, Value};

use crate::composer_context::{orchestration_message_context, snap_shot_source};
use crate::model_selection::normalize_model_selection;
use crate::payload_scalars::{iso_time, js_trim, provider_slug};
use crate::projection_run_payloads::{ProjectionPayload, decode_payload};

/// What Node does with a stored turn item payload.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnItemPayload {
    /// The encoded item, as Node would send it.
    Item(Value),
    /// See [`ProjectionPayload::ByValue`].
    ByValue(Value),
    /// Node's decode fails, which fails the whole read it is part of.
    Rejected,
    /// The row needs a schema this port does not cover; let Node read it.
    HandBack,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Fail {
    Reject,
    HandBack,
}

pub(crate) type D = Result<Value, Fail>;

/// Decode one stored `orchestration_v2_projection_turn_items.payload_json`.
pub fn decode_turn_item_payload(payload_json: &str) -> TurnItemPayload {
    match decode_payload(payload_json, turn_item) {
        ProjectionPayload::Row(item) => TurnItemPayload::Item(item),
        ProjectionPayload::ByValue(item) => TurnItemPayload::ByValue(item),
        ProjectionPayload::Rejected => TurnItemPayload::Rejected,
        ProjectionPayload::HandBack => TurnItemPayload::HandBack,
    }
}

// ---------------------------------------------------------------------------------------------
// Scalars

pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn object(value: &Value) -> Result<&Map<String, Value>, Fail> {
    value.as_object().ok_or(Fail::Reject)
}

pub(crate) fn string(value: &Value) -> D {
    match value {
        Value::String(_) => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

/// `Schema.String.check(isMaxLength(max))`.
pub(crate) fn string_max(max: usize) -> impl Fn(&Value) -> D {
    move |value| match value {
        Value::String(text) if utf16_len(text) <= max => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

/// `Schema.NonEmptyString`: not trimmed.
pub(crate) fn non_empty_string(value: &Value) -> D {
    match value {
        Value::String(text) if !text.is_empty() => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

pub(crate) fn boolean(value: &Value) -> D {
    match value {
        Value::Bool(_) => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

fn trimmed_text(value: &Value) -> Result<String, Fail> {
    let text = value.as_str().ok_or(Fail::Reject)?;
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return Err(Fail::Reject);
    }
    Ok(trimmed.to_owned())
}

/// `TrimmedNonEmptyString` and every entity id built on it.
pub(crate) fn trimmed(value: &Value) -> D {
    trimmed_text(value).map(Value::String)
}

pub(crate) fn trimmed_max(max: usize) -> impl Fn(&Value) -> D {
    move |value| {
        let text = trimmed_text(value)?;
        if utf16_len(&text) > max {
            return Err(Fail::Reject);
        }
        Ok(Value::String(text))
    }
}

/// `ProviderDriverKind` and `ProviderInstanceId`.
pub(crate) fn slug(value: &Value) -> D {
    provider_slug(value).map(Value::String).ok_or(Fail::Reject)
}

fn safe_int(value: &Value) -> Result<i64, Fail> {
    let Value::Number(number) = value else {
        return Err(Fail::Reject);
    };
    let n = if let Some(i) = number.as_i64() {
        i as f64
    } else {
        number.as_f64().ok_or(Fail::Reject)?
    };
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    if !n.is_finite() || n.fract() != 0.0 || n.abs() > MAX_SAFE {
        return Err(Fail::Reject);
    }
    Ok(n as i64)
}

/// `Schema.Int`.
fn int(value: &Value) -> D {
    safe_int(value).map(Value::from)
}

fn int_at_least(min: i64, max: Option<i64>) -> impl Fn(&Value) -> D {
    move |value| {
        let n = safe_int(value)?;
        if n < min || max.is_some_and(|max| n > max) {
            return Err(Fail::Reject);
        }
        Ok(Value::from(n))
    }
}

pub(crate) fn non_negative_int(value: &Value) -> D {
    int_at_least(0, None)(value)
}

pub(crate) fn positive_int(value: &Value) -> D {
    int_at_least(1, None)(value)
}

/// `Schema.DateTimeUtcFromString`, encoded back with `toISOString()`.
pub(crate) fn date(value: &Value) -> D {
    iso_time(value).map(Value::String).ok_or(Fail::Reject)
}

pub(crate) fn literal(allowed: &'static [&'static str]) -> impl Fn(&Value) -> D {
    move |value| match value.as_str() {
        Some(text) if allowed.contains(&text) => Ok(value.clone()),
        _ => Err(Fail::Reject),
    }
}

pub(crate) fn nullable(f: impl Fn(&Value) -> D) -> impl Fn(&Value) -> D {
    move |value| {
        if value.is_null() {
            Ok(Value::Null)
        } else {
            f(value)
        }
    }
}

pub(crate) fn array(f: impl Fn(&Value) -> D) -> impl Fn(&Value) -> D {
    move |value| {
        let items = value.as_array().ok_or(Fail::Reject)?;
        items
            .iter()
            .map(&f)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
    }
}

pub(crate) fn array_max(max: usize, f: impl Fn(&Value) -> D) -> impl Fn(&Value) -> D {
    let decode = array(f);
    move |value| {
        let decoded = decode(value)?;
        if decoded.as_array().is_some_and(|items| items.len() > max) {
            return Err(Fail::Reject);
        }
        Ok(decoded)
    }
}

/// The rank of a key JavaScript lists first, in ascending order: a canonical array index.
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let index = key.parse::<u64>().ok()?;
    u32::try_from(index).ok().filter(|index| *index != u32::MAX)
}

/// The keys of a parsed object in the order `Object.keys` gives them.
fn js_key_order(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut indexed: Vec<(u32, &String, &Value)> = Vec::new();
    let mut named = Vec::new();
    for (key, value) in map {
        match array_index(key) {
            Some(index) => indexed.push((index, key, value)),
            None => named.push((key, value)),
        }
    }
    indexed.sort_by_key(|(index, _, _)| *index);
    indexed
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .chain(named)
        .collect()
}

/// `Schema.Record(Schema.String, value)`.
pub(crate) fn record(f: impl Fn(&Value) -> D) -> impl Fn(&Value) -> D {
    move |value| {
        let map = object(value)?;
        let mut out = Map::new();
        for (key, item) in js_key_order(map) {
            out.insert(key.clone(), f(item)?);
        }
        Ok(Value::Object(out))
    }
}

/// `Schema.Unknown`: the value `JSON.parse` then `JSON.stringify` give.
pub(crate) fn unknown(value: &Value) -> D {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(value.clone()),
        Value::Number(number) => js_number(number),
        Value::Array(items) => items
            .iter()
            .map(unknown)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, item) in js_key_order(map) {
                out.insert(key.clone(), unknown(item)?);
            }
            Ok(Value::Object(out))
        }
    }
}

/// The number JavaScript holds: integers past 2^53 round to the nearest double.
fn js_number(number: &serde_json::Number) -> D {
    let float = number.as_f64().ok_or(Fail::HandBack)?;
    if float.fract() == 0.0 && float.abs() <= MAX_EXACT {
        return Ok(Value::from(float as i64));
    }
    Ok(Value::from(float))
}

const MAX_EXACT: f64 = 9_007_199_254_740_992.0;

/// Whether serde_json spells every number of `row` as `JSON.stringify` does. Exponents and
/// integers past 2^53 differ.
pub(crate) fn spelled_like_js(row: &Value) -> bool {
    match row {
        Value::Number(number) => {
            number.is_i64()
                || number.as_f64().is_some_and(|float| float.fract() != 0.0)
                    && !number.to_string().contains(['e', 'E'])
        }
        Value::Array(items) => items.iter().all(spelled_like_js),
        Value::Object(map) => map.values().all(spelled_like_js),
        _ => true,
    }
}

// ---------------------------------------------------------------------------------------------
// Structs

/// Builds an encoded struct in schema field order; undeclared keys never reach `out`.
pub(crate) struct Fields<'a> {
    source: &'a Map<String, Value>,
    out: Map<String, Value>,
}

impl<'a> Fields<'a> {
    pub(crate) fn of(value: &'a Value) -> Result<Self, Fail> {
        Ok(Self {
            source: object(value)?,
            out: Map::new(),
        })
    }

    pub(crate) fn required(
        &mut self,
        key: &str,
        f: impl Fn(&Value) -> D,
    ) -> Result<&mut Self, Fail> {
        let value = self.source.get(key).ok_or(Fail::Reject)?;
        self.out.insert(key.to_owned(), f(value)?);
        Ok(self)
    }

    pub(crate) fn optional(
        &mut self,
        key: &str,
        f: impl Fn(&Value) -> D,
    ) -> Result<&mut Self, Fail> {
        if let Some(value) = self.source.get(key) {
            self.out.insert(key.to_owned(), f(value)?);
        }
        Ok(self)
    }

    /// `Schema.withDecodingDefault`: a missing key decodes to `default()`, which is encoded.
    pub(crate) fn with_default(
        &mut self,
        key: &str,
        f: impl Fn(&Value) -> D,
        default: impl Fn() -> Value,
    ) -> Result<&mut Self, Fail> {
        let value = match self.source.get(key) {
            Some(value) => f(value)?,
            None => default(),
        };
        self.out.insert(key.to_owned(), value);
        Ok(self)
    }

    pub(crate) fn tag(&mut self, key: &str, expected: &'static str) -> Result<&mut Self, Fail> {
        match self.source.get(key).and_then(Value::as_str) {
            Some(text) if text == expected => {
                self.out
                    .insert(key.to_owned(), Value::String(expected.to_owned()));
                Ok(self)
            }
            _ => Err(Fail::Reject),
        }
    }

    pub(crate) fn done(&mut self) -> D {
        Ok(Value::Object(std::mem::take(&mut self.out)))
    }
}

/// Members tried in order like `Schema.Union`: the first that decodes wins. A member that
/// hands back stops the search, since Node may or may not accept it.
pub(crate) fn first_of(value: &Value, members: &[&dyn Fn(&Value) -> D]) -> D {
    for member in members {
        match member(value) {
            Err(Fail::Reject) => continue,
            other => return other,
        }
    }
    Err(Fail::Reject)
}

// ---------------------------------------------------------------------------------------------
// Nested schemas

const TURN_ITEM_STATUS: &[&str] = &[
    "idle",
    "pending",
    "running",
    "waiting",
    "completed",
    "failed",
    "cancelled",
    "interrupted",
];
const MCP_CLIENT_ACCESS: &[&str] = &[
    "read-only",
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
pub(crate) const NOTIFICATION_OUTCOME: &[&str] =
    &["completed", "failed", "cancelled", "updated", "unknown"];
const IMAGE_MAX_BYTES: i64 = 10 * 1024 * 1024;
const FILE_MAX_BYTES: i64 = 50 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 100;

pub(crate) fn model_selection(value: &Value) -> D {
    normalize_model_selection(value).ok_or(Fail::Reject)
}

pub(crate) fn provider_ref(value: &Value) -> D {
    Fields::of(value)?
        .required("driver", slug)?
        .required("nativeId", nullable(trimmed))?
        .required("strength", literal(&["strong", "weak", "none"]))?
        .optional("fingerprint", trimmed)?
        .optional("ordinal", non_negative_int)?
        .done()
}

fn deferred_work(value: &Value) -> D {
    Fields::of(value)?
        .required("cursor", trimmed)?
        .required("itemCount", positive_int)?
        .required("lastOrdinal", non_negative_int)?
        .done()
}

fn native_app_reference(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| {
                Fields::of(value)?
                    .tag("_tag", "app-id")?
                    .required("appId", |value| {
                        let id = trimmed_max(512)(value)?;
                        let valid = id.as_str().is_some_and(|text| {
                            text.chars().all(|c| {
                                c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-'
                            })
                        });
                        if valid { Ok(id) } else { Err(Fail::Reject) }
                    })?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("_tag", "display-name")?
                    .required("displayName", trimmed_max(160))?
                    .done()
            },
        ],
    )
}

fn tool_activity_icon(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| {
                Fields::of(value)?
                    .tag("_tag", "website")?
                    .required("pageUrl", trimmed_max(4096))?
                    .optional("faviconUrl", trimmed_max(4096))?
                    .optional("faviconUrlDark", trimmed_max(4096))?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("_tag", "native-app")?
                    .required("app", native_app_reference)?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("_tag", "themed-logo")?
                    .required("logoUrl", trimmed_max(4096))?
                    .optional("logoUrlDark", trimmed_max(4096))?
                    .done()
            },
        ],
    )
}

fn tool_activity_source(value: &Value) -> D {
    Fields::of(value)?
        .required("key", trimmed_max(512))?
        .required("name", trimmed_max(160))?
        .required("kind", literal(&["browser", "computer", "integration"]))?
        .optional("icon", tool_activity_icon)?
        .done()
}

fn chat_attachment_id(value: &Value) -> D {
    let id = trimmed_max(128)(value)?;
    let valid = id.as_str().is_some_and(|text| {
        text.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    });
    if valid { Ok(id) } else { Err(Fail::Reject) }
}

fn image_mime_type(value: &Value) -> D {
    let mime = trimmed_max(100)(value)?;
    let valid = mime.as_str().is_some_and(|text| {
        text.get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
    });
    if valid { Ok(mime) } else { Err(Fail::Reject) }
}

fn chat_image_attachment(value: &Value) -> D {
    Fields::of(value)?
        .tag("type", "image")?
        .required("id", chat_attachment_id)?
        .required("name", trimmed_max(255))?
        .required("mimeType", image_mime_type)?
        .required("sizeBytes", int_at_least(0, Some(IMAGE_MAX_BYTES)))?
        .optional("source", snap_shot_source)?
        .done()
}

fn pasted_text_source(value: &Value) -> D {
    Fields::of(value)?.tag("_tag", "pasted-text")?.done()
}

fn chat_file_attachment(value: &Value) -> D {
    Fields::of(value)?
        .tag("type", "file")?
        .required("id", chat_attachment_id)?
        .required("name", trimmed_max(255))?
        .required("mimeType", trimmed_max(100))?
        .required("sizeBytes", int_at_least(1, Some(FILE_MAX_BYTES)))?
        .optional("source", pasted_text_source)?
        .done()
}

fn chat_unknown_attachment(value: &Value) -> D {
    Fields::of(value)?
        .required("type", |value| {
            let kind = trimmed_max(50)(value)?;
            match kind.as_str() {
                Some("image" | "file") => Err(Fail::Reject),
                _ => Ok(kind),
            }
        })?
        .required("id", chat_attachment_id)?
        .required("name", trimmed_max(255))?
        .required("mimeType", trimmed_max(100))?
        .required("sizeBytes", non_negative_int)?
        .done()
}

pub(crate) fn chat_attachment(value: &Value) -> D {
    first_of(
        value,
        &[
            &chat_image_attachment,
            &chat_file_attachment,
            &chat_unknown_attachment,
        ],
    )
}

fn user_input_attachment(value: &Value) -> D {
    first_of(value, &[&chat_image_attachment, &chat_file_attachment])
}

pub(crate) fn linked_sender(value: &Value) -> D {
    Fields::of(value)?
        .required("environmentId", trimmed)?
        .required("threadId", trimmed)?
        .required("title", string)?
        .done()
}

fn model_switch(value: &Value) -> D {
    Fields::of(value)?
        .required("from", model_selection)?
        .required("to", model_selection)?
        .done()
}

pub(crate) fn plan_step(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("text", trimmed)?
        .required("status", literal(&["pending", "running", "completed"]))?
        .optional("durationAnchorAt", string)?
        .optional("durationMs", non_negative_int)?
        .done()
}

fn user_input_question(value: &Value) -> D {
    Fields::of(value)?
        .required("id", trimmed)?
        .required("header", trimmed)?
        .required("question", trimmed)?
        .required(
            "options",
            array(|value| {
                Fields::of(value)?
                    .required("label", trimmed)?
                    .required("description", trimmed)?
                    .optional("value", string)?
                    .optional("preview", string)?
                    .done()
            }),
        )?
        .optional("multiSelect", boolean)?
        .optional("allowCustomAnswer", boolean)?
        .optional("initialAnswer", string)?
        .optional("required", boolean)?
        .done()
}

fn user_input_answer(value: &Value) -> D {
    Fields::of(value)?
        .required("requestId", trimmed)?
        .optional("questionTextById", record(string))?
        .required("answers", record(unknown))?
        .required(
            "attachmentsByQuestionId",
            record(array_max(MAX_ATTACHMENTS, user_input_attachment)),
        )?
        .done()
}

fn approval_option(value: &Value) -> D {
    Fields::of(value)?
        .required(
            "decision",
            literal(&[
                "accept",
                "acceptForSession",
                "acceptAlways",
                "decline",
                "cancel",
            ]),
        )?
        .required("label", trimmed)?
        .optional("warning", trimmed)?
        .done()
}

pub(crate) fn checkpoint_file(value: &Value) -> D {
    Fields::of(value)?
        .required("path", non_empty_string)?
        .required("kind", trimmed)?
        .required("additions", non_negative_int)?
        .required("deletions", non_negative_int)?
        .done()
}

fn provider_failure(value: &Value) -> D {
    Fields::of(value)?
        .required(
            "class",
            literal(&[
                "usage_limit",
                "provider_error",
                "transport_error",
                "permission_error",
                "validation_error",
                "unknown",
            ]),
        )?
        .required("message", trimmed_max(4_096))?
        .required("code", nullable(trimmed_max(128)))?
        .required("retryable", nullable(boolean))?
        .optional("resetAt", nullable(string))?
        .done()
}

fn provider_retry(value: &Value) -> D {
    Fields::of(value)?
        .required("attempt", positive_int)?
        .required("maxAttempts", nullable(positive_int))?
        .required("retryDelayMs", nullable(non_negative_int))?
        .done()
}

fn file_change_detail(value: &Value) -> D {
    Fields::of(value)?
        .required("operation", trimmed)?
        .required("path", trimmed)?
        .optional("oldPath", trimmed)?
        .optional("fileType", trimmed)?
        .optional("mimeType", trimmed)?
        .done()
}

fn file_search_result(value: &Value) -> D {
    Fields::of(value)?
        .required("fileName", trimmed)?
        .optional("line", positive_int)?
        .optional("column", positive_int)?
        .optional("preview", string)?
        .done()
}

fn web_search_result(value: &Value) -> D {
    Fields::of(value)?
        .optional("title", string)?
        .optional("url", trimmed)?
        .optional("snippet", string)?
        .done()
}

pub(crate) fn remote_task_child(value: &Value) -> D {
    Fields::of(value)?
        .required("environmentId", trimmed)?
        .required("threadId", trimmed)?
        .required("label", string)?
        .optional("title", string)?
        .optional("runId", trimmed)?
        .optional("stoppedThere", boolean)?
        .optional("stopCount", non_negative_int)?
        .done()
}

fn fork_source(value: &Value) -> D {
    first_of(
        value,
        &[
            &|value| {
                Fields::of(value)?
                    .tag("type", "run")?
                    .required("threadId", trimmed)?
                    .required("runId", trimmed)?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("type", "node")?
                    .required("nodeId", trimmed)?
                    .done()
            },
            &|value| {
                Fields::of(value)?
                    .tag("type", "provider_thread")?
                    .required("providerThreadId", trimmed)?
                    .optional("providerTurnId", trimmed)?
                    .done()
            },
        ],
    )
}

fn kind_only(kind: &str) -> Value {
    let mut out = Map::new();
    out.insert("kind".to_owned(), Value::String(kind.to_owned()));
    Value::Object(out)
}

/// A subagent source as Node encodes it: the legacy `background_task` shape.
fn legacy_subagent_source(child_thread_id: Option<Value>) -> Value {
    let mut out = Map::new();
    out.insert(
        "kind".to_owned(),
        Value::String("background_task".to_owned()),
    );
    out.insert("work".to_owned(), Value::String("subagent".to_owned()));
    if let Some(child) = child_thread_id {
        out.insert("childThreadId".to_owned(), child);
    }
    Value::Object(out)
}

fn optional_child_thread_id(source: &Map<String, Value>) -> Result<Option<Value>, Fail> {
    source.get("childThreadId").map(trimmed).transpose()
}

fn pull_request_wake_section(value: &Value) -> D {
    Fields::of(value)?
        .required("text", string)?
        .required("outcome", literal(NOTIFICATION_OUTCOME))?
        .required("summary", trimmed)?
        .done()
}

fn monitor_pull_request_stamp(value: &Value) -> D {
    Fields::of(value)?
        .required("host", trimmed)?
        .required("repository", trimmed)?
        .required("number", positive_int)?
        .required("watchStartedAt", string)?
        .required("headSha", nullable(trimmed))?
        .optional("watchEnded", boolean)?
        .optional("section", pull_request_wake_section)?
        .done()
}

/// `OrchestrationV2NotificationSource`: decoded, then encoded with the legacy shapes first.
pub(crate) fn notification_source(value: &Value) -> D {
    let source = object(value)?;
    let kind = match source.get("kind") {
        None => None,
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(_) => return Err(Fail::Reject),
    };
    match kind {
        Some("delegated_task") => Fields::of(value)?
            .tag("kind", "delegated_task")?
            .required("taskIds", array(trimmed))?
            .optional("childThreadId", trimmed)?
            .done(),
        Some("background_task") => {
            if source.get("work").and_then(Value::as_str) == Some("subagent")
                && let Ok(child) = optional_child_thread_id(source)
            {
                return Ok(legacy_subagent_source(child));
            }
            Ok(kind_only("background_task"))
        }
        Some("subagent") => Ok(legacy_subagent_source(optional_child_thread_id(source)?)),
        Some("background_command" | "command") => Ok(kind_only("background_command")),
        Some("monitor") => Fields::of(value)?
            .tag("kind", "monitor")?
            .optional("pullRequest", monitor_pull_request_stamp)?
            .optional("otherPullRequests", array(monitor_pull_request_stamp))?
            .done(),
        Some("system") => Ok(kind_only("system")),
        // Unknown kinds decode to the fallback `background_task`.
        _ => Ok(kind_only("background_task")),
    }
}

// ---------------------------------------------------------------------------------------------
// The item

fn base_fields(fields: &mut Fields<'_>) -> Result<(), Fail> {
    fields
        .optional("deferredWork", deferred_work)?
        .optional("toolNonExecutionKind", string)?
        .optional("toolSurface", literal(&["browser", "computer"]))?
        .optional("toolIcon", tool_activity_icon)?
        .optional("toolSource", tool_activity_source)?
        .required("id", trimmed)?
        .required("threadId", trimmed)?
        .required("runId", nullable(trimmed))?
        .required("nodeId", nullable(trimmed))?
        .required("providerThreadId", nullable(trimmed))?
        .required("providerTurnId", nullable(trimmed))?
        .required("nativeItemRef", nullable(provider_ref))?
        .required("parentItemId", nullable(trimmed))?
        .required("ordinal", non_negative_int)?
        .required("status", literal(TURN_ITEM_STATUS))?
        .required("title", nullable(string))?
        .required("startedAt", nullable(date))?
        .required("completedAt", nullable(date))?
        .required("updatedAt", date)?;
    Ok(())
}

pub(crate) fn turn_item(value: &Value) -> D {
    let source = object(value)?;
    let Some(Value::String(kind)) = source.get("type") else {
        return Err(Fail::Reject);
    };
    let mut fields = Fields::of(value)?;
    base_fields(&mut fields)?;
    let f = &mut fields;
    match kind.as_str() {
        "notification" => f
            .tag("type", "notification")?
            .required("source", notification_source)?
            .required("outcome", literal(NOTIFICATION_OUTCOME))?
            .required("summary", trimmed)?
            .optional("detail", string)?,
        "user_message" => f
            .required("createdBy", literal(&["user", "agent", "system"]))?
            .required(
                "creationSource",
                literal(&["web", "mobile", "mcp", "provider", "server"]),
            )?
            .tag("type", "user_message")?
            .required("messageId", trimmed)?
            .optional("scheduledTaskId", trimmed)?
            .optional("senderThreadId", trimmed)?
            .optional("linkedSender", linked_sender)?
            .optional(
                "idleCompaction",
                literal(&["beforeCacheExpires", "onReturn"]),
            )?
            .optional("workflowScript", boolean)?
            .optional("freshContext", boolean)?
            .required(
                "inputIntent",
                literal(&[
                    "turn_start",
                    "queued_turn",
                    "steer",
                    "promoted_queued_to_steer",
                ]),
            )?
            .required("text", string)?
            .optional("context", orchestration_message_context)?
            .required("attachments", array(chat_attachment))?
            .optional("modelSwitch", model_switch)?,
        "assistant_message" => f
            .tag("type", "assistant_message")?
            .optional(
                "phase",
                literal(&["commentary", "partial_answer", "final_answer"]),
            )?
            .optional("delivery", literal(&["async"]))?
            .required("messageId", trimmed)?
            .required("text", string)?
            .optional("attachments", array(chat_attachment))?
            .required("streaming", boolean)?,
        "reasoning" => f
            .tag("type", "reasoning")?
            .required("text", string)?
            .required("streaming", boolean)?,
        "proposed_plan" => f
            .tag("type", "proposed_plan")?
            .required("planId", trimmed)?
            .required("markdown", string)?
            .required("streaming", boolean)?,
        "todo_list" => f
            .tag("type", "todo_list")?
            .required("planId", trimmed)?
            .required("steps", array(plan_step))?
            .optional("explanation", string)?,
        "user_input_request" => f
            .tag("type", "user_input_request")?
            .required("requestId", trimmed)?
            .required("questions", array(user_input_question))?
            .optional("questionAnswer", user_input_answer)?
            .optional("responseMode", literal(&["message"]))?,
        "file_change" => f
            .tag("type", "file_change")?
            .required("fileName", trimmed)?
            .optional("additions", non_negative_int)?
            .optional("deletions", non_negative_int)?
            .optional("diffStr", string)?
            .optional("oldStr", string)?
            .optional("newStr", string)?
            .optional("changes", array(file_change_detail))?,
        "command_execution" => f
            .tag("type", "command_execution")?
            .required("input", string)?
            .optional("output", string)?
            .optional("outputOmitted", boolean)?
            .optional("outputIndicatesFailure", boolean)?
            .optional("exitCode", int)?
            .optional("monitor", boolean)?
            .optional("completionWake", literal(&["always"]))?,
        "file_search" => f
            .tag("type", "file_search")?
            .optional("pattern", string)?
            .optional("results", array(file_search_result))?,
        "web_search" => f
            .tag("type", "web_search")?
            .optional("patterns", array(string))?
            .optional("results", array(web_search_result))?,
        "approval_request" => f
            .tag("type", "approval_request")?
            .required("requestId", trimmed)?
            .required(
                "requestKind",
                literal(&[
                    "command",
                    "file-read",
                    "file-change",
                    "mcp-elicitation",
                    "permission",
                ]),
            )?
            .optional("prompt", string)?
            .optional("reason", string)?
            .optional(
                "fullAccessOverride",
                literal(&["ask_rule", "provider_check"]),
            )?
            .optional("appName", string)?
            .optional("options", array(approval_option))?,
        "checkpoint" => f
            .tag("type", "checkpoint")?
            .required("checkpointId", trimmed)?
            .required("scopeId", trimmed)?
            .required("files", array(checkpoint_file))?,
        "run_interrupt_request" => f
            .tag("type", "run_interrupt_request")?
            .required("message", string)?
            .optional("unresponsiveAt", date)?,
        "run_interrupt_result" => f
            .tag("type", "run_interrupt_result")?
            .required("message", string)?,
        "system_notice" => f
            .tag("type", "system_notice")?
            .required("message", string)?
            .optional("level", literal(&["info", "warning", "error"]))?
            .optional("mcpSignIn", |value| {
                Fields::of(value)?.required("server", string)?.done()
            })?,
        "error" => f
            .tag("type", "error")?
            .required("failure", provider_failure)?
            .optional("retry", provider_retry)?,
        "compaction" => f
            .tag("type", "compaction")?
            .required("driver", nullable(slug))?
            .optional("summary", string)?
            .optional("beforeTokenCount", non_negative_int)?
            .optional("afterTokenCount", non_negative_int)?,
        "handoff" => f
            .tag("type", "handoff")?
            .required("contextHandoffId", trimmed)?
            .required("fromProviderThreadIds", array(trimmed))?
            .required("toProviderThreadId", trimmed)?
            .required("fromProviderInstanceIds", array(slug))?
            .required("toProviderInstanceId", slug)?
            .optional("fromModelSelections", array(model_selection))?
            .optional("toModel", string)?
            .required(
                "strategy",
                literal(&[
                    "delta_since_target_last_seen",
                    "fork_delta_summary",
                    "full_thread_summary",
                    "checkpoint_summary",
                    "manual_context",
                ]),
            )?
            .optional("summary", string)?,
        "fork" => f
            .tag("type", "fork")?
            .required("source", fork_source)?
            .required("targetThreadId", trimmed)?
            .optional("providerThreadId", trimmed)?,
        "thread_created" => f
            .tag("type", "thread_created")?
            .required("targetThreadId", trimmed)?
            .required("targetRunId", nullable(trimmed))?
            .required("targetProviderInstanceId", slug)?
            .required("targetModel", trimmed)?,
        "secret_request" => f
            .tag("type", "secret_request")?
            .required("label", trimmed)?
            .required("reason", string)?
            .optional("url", string)?
            .optional("placeholder", string)?
            .optional("delivery", literal(&["file"]))?
            .optional(
                "fields",
                array(|value| {
                    Fields::of(value)?
                        .required("name", trimmed)?
                        .required("label", trimmed)?
                        .optional("placeholder", string)?
                        .optional("secret", boolean)?
                        .done()
                }),
            )?
            .required(
                "secretStatus",
                literal(&["pending", "saved", "declined", "cancelled"]),
            )?,
        "link_request" => f
            .tag("type", "link_request")?
            .optional("url", trimmed)?
            .required("reason", string)?
            .optional("environmentId", trimmed)?
            .optional("label", string)?
            .optional("hint", string)?
            .optional("requestedAccess", literal(MCP_CLIENT_ACCESS))?
            .required(
                "linkStatus",
                literal(&["pending", "linked", "declined", "cancelled", "failed"]),
            )?
            .optional("linkedEnvironmentId", trimmed)?
            .optional("linkedLabel", string)?
            .optional("linkedAccess", literal(MCP_CLIENT_ACCESS))?
            .optional("failure", string)?,
        "subagent" => f
            .tag("type", "subagent")?
            .required("subagentId", trimmed)?
            .required("origin", literal(&["provider_native", "app_owned"]))?
            .required("driver", slug)?
            .required("providerInstanceId", slug)?
            .required("childThreadId", nullable(trimmed))?
            .optional("remoteChild", remote_task_child)?
            .required("prompt", string)?
            .optional("progress", string)?
            .required("result", nullable(string))?,
        "dynamic_tool" => f
            .tag("type", "dynamic_tool")?
            .required("toolName", nullable(trimmed))?
            .optional("viewedImagePath", trimmed)?
            .required("input", unknown)?
            .optional("output", unknown)?
            .optional("outputOmitted", boolean)?,
        _ => return Err(Fail::Reject),
    };
    fields.done()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use ortres_shared::js_json;

    const CASES: &str = include_str!("../../../fixtures/golden/turn_item_payload/cases.json");
    const EXPECTED: &str = include_str!("../../../fixtures/golden/turn_item_payload/expected.json");

    /// Cases this port hands back to Node on purpose, with the reason.
    const HANDED_BACK: &[(&str, &str)] = &[(
        "not_json",
        "serde_json errors are not proof that JSON.parse fails",
    )];
    /// serde_json spells the numbers of these unlike JavaScript.
    const BY_VALUE: &[&str] = &[
        "dynamic_tool_raw_tiny",
        "dynamic_tool_raw_huge",
        "dynamic_tool_raw_bigint",
    ];

    #[test]
    fn turn_item_payload_matches_node() {
        let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
        let expected: Map<String, Value> = serde_json::from_str(EXPECTED).unwrap();
        assert_eq!(cases.len(), expected.len());
        let mut handed_back = Vec::new();
        let (mut items, mut by_value, mut rejected) = (0, 0, 0);
        for case in &cases {
            let name = case["name"].as_str().unwrap();
            let payload = case["payload"].as_str().unwrap();
            let want = &expected[name];
            let got = decode_turn_item_payload(payload);
            if let Some((_, _reason)) = HANDED_BACK.iter().find(|(case, _)| *case == name) {
                assert_eq!(got, TurnItemPayload::HandBack, "case {name}");
                handed_back.push(name);
                continue;
            }
            match (want, got) {
                (Value::Null, TurnItemPayload::Rejected) => rejected += 1,
                (Value::String(text), TurnItemPayload::Item(item)) => {
                    assert_eq!(&serde_json::to_string(&item).unwrap(), text, "case {name}");
                    items += 1;
                }
                (Value::String(text), TurnItemPayload::ByValue(item)) => {
                    assert!(BY_VALUE.contains(&name), "case {name}");
                    assert_eq!(&js_json::stringify(&item).unwrap(), text, "case {name}");
                    by_value += 1;
                }
                (want, got) => panic!("case {name}: want {want}, got {got:?}"),
            }
        }
        assert_eq!(handed_back.len(), HANDED_BACK.len());
        assert_eq!(by_value, BY_VALUE.len());
        assert_eq!(items + by_value + rejected + handed_back.len(), cases.len());
        assert!(
            items > 80 && rejected > 60,
            "items {items}, rejected {rejected}"
        );
    }

    #[test]
    fn turn_item_payload_covers_every_kind() {
        let expected: Map<String, Value> = serde_json::from_str(EXPECTED).unwrap();
        for kind in [
            "notification",
            "user_message",
            "assistant_message",
            "reasoning",
            "proposed_plan",
            "todo_list",
            "user_input_request",
            "file_change",
            "command_execution",
            "file_search",
            "web_search",
            "approval_request",
            "checkpoint",
            "run_interrupt_request",
            "run_interrupt_result",
            "system_notice",
            "error",
            "compaction",
            "handoff",
            "fork",
            "thread_created",
            "secret_request",
            "link_request",
            "subagent",
            "dynamic_tool",
        ] {
            for suffix in ["min", "full"] {
                let name = format!("{kind}_{suffix}");
                assert!(
                    expected.get(&name).is_some_and(Value::is_string),
                    "{name} must decode in Node"
                );
            }
        }
    }

    #[test]
    fn turn_item_payload_js_key_order() {
        let mut map = Map::new();
        for key in ["b", "10", "01", "4294967295", "2", "4294967294"] {
            map.insert(key.to_owned(), Value::Null);
        }
        let keys: Vec<&str> = js_key_order(&map)
            .into_iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(keys, ["2", "10", "4294967294", "b", "01", "4294967295"]);
    }
}
