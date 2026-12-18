#![allow(dead_code)]

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum AppendEventsErrorTag {
    #[serde(rename = "EventStoreAppendEventsError")]
    EventStoreAppendEventsError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum ReadEventsErrorTag {
    #[serde(rename = "EventStoreReadEventsError")]
    EventStoreReadEventsError,
}

fn deserialize_optional_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Err(serde::de::Error::invalid_type(
            serde::de::Unexpected::Unit,
            &"a non-null JSON value",
        ));
    }
    let value = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
    Ok(Some(value))
}

fn deserialize_optional_any_json<'de, D>(deserializer: D) -> Result<Option<Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn deserialize_optional_thread_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    let text = match value {
        Value::String(text) => text,
        other => serde_json::from_value::<String>(other).map_err(serde::de::Error::custom)?,
    };
    let trimmed = js_trim(&text);
    if trimmed.is_empty() {
        return Err(serde::de::Error::invalid_value(
            serde::de::Unexpected::Str(&text),
            &"a non-empty trimmed string",
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn js_number_to_string(number: &Number) -> String {
    let Some(value) = number.as_f64() else {
        return number.to_string();
    };
    if !value.is_finite() {
        return number.to_string();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let negative = value.is_sign_negative();
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent_text) = match scientific.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, exponent),
        None => (scientific.as_str(), "0"),
    };
    let digits: String = mantissa
        .chars()
        .filter(|character| *character != '.')
        .collect();
    let Ok(exponent) = exponent_text.parse::<i32>() else {
        return number.to_string();
    };
    let digit_count = digits.len() as i32;
    let n = exponent + 1;
    let mut output = String::new();
    if negative {
        output.push('-');
    }
    if digit_count <= n && n <= 21 {
        output.push_str(&digits);
        for _ in 0..(n - digit_count) {
            output.push('0');
        }
    } else if 0 < n && n <= 21 {
        let split = n as usize;
        if let Some(integer_part) = digits.get(..split) {
            output.push_str(integer_part);
            output.push('.');
            if let Some(fractional_part) = digits.get(split..) {
                output.push_str(fractional_part);
            }
        }
    } else if -6 < n && n <= 0 {
        output.push_str("0.");
        for _ in 0..(-n) {
            output.push('0');
        }
        output.push_str(&digits);
    } else {
        let Some(first) = digits.chars().next() else {
            return number.to_string();
        };
        output.push(first);
        if digits.len() > 1 {
            output.push('.');
            if let Some(rest) = digits.get(1..) {
                output.push_str(rest);
            }
        }
        output.push('e');
        let exponent = n - 1;
        if exponent >= 0 {
            output.push('+');
        }
        output.push_str(&exponent.to_string());
    }
    output
}

/// The `EventStoreAppendEventsError` tagged error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventStoreAppendEventsError {
    #[serde(rename = "_tag")]
    tag: AppendEventsErrorTag,
    pub event_count: Number,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_any_json"
    )]
    pub cause: Option<Value>,
}

impl EventStoreAppendEventsError {
    pub fn new(event_count: impl Into<Number>, cause: Option<Value>) -> Self {
        Self {
            tag: AppendEventsErrorTag::EventStoreAppendEventsError,
            event_count: event_count.into(),
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to append {} agent orchestration event(s).",
            js_number_to_string(&self.event_count)
        )
    }
}

impl fmt::Display for EventStoreAppendEventsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EventStoreAppendEventsError {}

/// The `EventStoreReadEventsError` tagged error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventStoreReadEventsError {
    #[serde(rename = "_tag")]
    tag: ReadEventsErrorTag,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_non_null"
    )]
    pub after_sequence: Option<Number>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_thread_id"
    )]
    pub thread_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_any_json"
    )]
    pub cause: Option<Value>,
}

impl EventStoreReadEventsError {
    pub fn new(
        after_sequence: Option<Number>,
        thread_id: Option<String>,
        cause: Option<Value>,
    ) -> Self {
        Self {
            tag: ReadEventsErrorTag::EventStoreReadEventsError,
            after_sequence,
            thread_id,
            cause,
        }
    }

    /// Without a `thread_id`: `Failed to read agent orchestration events.`
    pub fn message(&self) -> String {
        match &self.thread_id {
            None => "Failed to read agent orchestration events.".to_owned(),
            Some(thread_id) => {
                format!("Failed to read agent orchestration events for thread {thread_id}.")
            }
        }
    }
}

impl fmt::Display for EventStoreReadEventsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EventStoreReadEventsError {}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "_tag")]
enum EventStoreV2ErrorRepr {
    #[serde(rename = "EventStoreAppendEventsError")]
    AppendEvents {
        #[serde(rename = "eventCount")]
        event_count: Number,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_optional_any_json"
        )]
        cause: Option<Value>,
    },
    #[serde(rename = "EventStoreReadEventsError")]
    ReadEvents {
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_optional_non_null",
            rename = "afterSequence"
        )]
        after_sequence: Option<Number>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_optional_thread_id",
            rename = "threadId"
        )]
        thread_id: Option<String>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "deserialize_optional_any_json"
        )]
        cause: Option<Value>,
    },
}

/// `EventStoreV2Error` (the `Schema.Union` of the two tagged errors).
#[derive(Debug, Clone, PartialEq)]
pub enum EventStoreV2Error {
    AppendEvents(EventStoreAppendEventsError),
    ReadEvents(EventStoreReadEventsError),
}

impl Serialize for EventStoreV2Error {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::AppendEvents(error) => EventStoreV2ErrorRepr::AppendEvents {
                event_count: error.event_count.clone(),
                cause: error.cause.clone(),
            }
            .serialize(serializer),
            Self::ReadEvents(error) => EventStoreV2ErrorRepr::ReadEvents {
                after_sequence: error.after_sequence.clone(),
                thread_id: error.thread_id.clone(),
                cause: error.cause.clone(),
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for EventStoreV2Error {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match EventStoreV2ErrorRepr::deserialize(deserializer)? {
            EventStoreV2ErrorRepr::AppendEvents { event_count, cause } => Ok(Self::AppendEvents(
                EventStoreAppendEventsError::new(event_count, cause),
            )),
            EventStoreV2ErrorRepr::ReadEvents {
                after_sequence,
                thread_id,
                cause,
            } => Ok(Self::ReadEvents(EventStoreReadEventsError::new(
                after_sequence,
                thread_id,
                cause,
            ))),
        }
    }
}

impl EventStoreV2Error {
    /// The TypeScript class `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::AppendEvents(_) => "EventStoreAppendEventsError",
            Self::ReadEvents(_) => "EventStoreReadEventsError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::AppendEvents(error) => error.message(),
            Self::ReadEvents(error) => error.message(),
        }
    }
}

impl fmt::Display for EventStoreV2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EventStoreV2Error {}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn formats_the_append_error_message_and_json() {
        let error = EventStoreAppendEventsError::new(0, None);
        assert_eq!(
            error.message(),
            "Failed to append 0 agent orchestration event(s)."
        );
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":0}"#
        );

        let error = EventStoreAppendEventsError::new(3, Some(json!({"name": "SqlError"})));
        assert_eq!(
            error.message(),
            "Failed to append 3 agent orchestration event(s)."
        );
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":3,"cause":{"name":"SqlError"}}"#
        );
    }

    #[test]
    fn formats_the_read_error_message_with_and_without_thread() {
        let without_thread = EventStoreReadEventsError::new(None, None, None);
        assert_eq!(
            without_thread.message(),
            "Failed to read agent orchestration events."
        );
        assert_eq!(
            serde_json::to_string(&without_thread).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError"}"#
        );

        let with_thread = EventStoreReadEventsError::new(
            Some(Number::from(7)),
            Some("thread-1".to_owned()),
            Some(json!("cause")),
        );
        assert_eq!(
            with_thread.message(),
            "Failed to read agent orchestration events for thread thread-1."
        );
        assert_eq!(
            serde_json::to_string(&with_thread).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","afterSequence":7,"threadId":"thread-1","cause":"cause"}"#
        );

        let only_after = EventStoreReadEventsError::new(Some(Number::from(0)), None, None);
        assert_eq!(
            only_after.message(),
            "Failed to read agent orchestration events."
        );
        assert_eq!(
            serde_json::to_string(&only_after).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","afterSequence":0}"#
        );
    }

    #[test]
    fn wraps_both_errors_in_event_store_v2_error() {
        let append = EventStoreV2Error::AppendEvents(EventStoreAppendEventsError::new(1, None));
        assert_eq!(append.tag(), "EventStoreAppendEventsError");
        assert_eq!(
            append.message(),
            "Failed to append 1 agent orchestration event(s)."
        );
        assert_eq!(
            serde_json::to_string(&append).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":1}"#
        );
        assert_eq!(
            append.to_string(),
            "Failed to append 1 agent orchestration event(s)."
        );

        let read = EventStoreV2Error::ReadEvents(EventStoreReadEventsError::new(
            None,
            Some("t".to_owned()),
            None,
        ));
        assert_eq!(read.tag(), "EventStoreReadEventsError");
        assert_eq!(
            read.message(),
            "Failed to read agent orchestration events for thread t."
        );
        assert_eq!(
            serde_json::to_string(&read).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","threadId":"t"}"#
        );

        let decoded: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","afterSequence":4}"#)
                .unwrap();
        assert_eq!(
            decoded,
            EventStoreV2Error::ReadEvents(EventStoreReadEventsError::new(
                Some(Number::from(4)),
                None,
                None
            ))
        );
    }

    #[test]
    fn rejects_unknown_and_missing_error_tags() {
        for input in [
            r#"{"_tag":"wrong"}"#,
            r#"{"_tag":"EventStoreWrongError","afterSequence":4}"#,
            r#"{"afterSequence":4}"#,
            r#"{}"#,
        ] {
            assert!(
                serde_json::from_str::<EventStoreV2Error>(input).is_err(),
                "expected unknown or missing tag to fail: {input}"
            );
        }
    }

    #[test]
    fn rejects_tag_and_payload_mismatches() {
        for input in [
            r#"{"_tag":"EventStoreAppendEventsError"}"#,
            r#"{"_tag":"EventStoreAppendEventsError","afterSequence":4}"#,
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":"3"}"#,
            r#"{"_tag":"EventStoreReadEventsError","afterSequence":"4"}"#,
            r#"{"_tag":"EventStoreReadEventsError","threadId":7}"#,
        ] {
            assert!(
                serde_json::from_str::<EventStoreV2Error>(input).is_err(),
                "expected tag/payload mismatch to fail: {input}"
            );
        }
    }

    #[test]
    fn validates_literal_tags_when_decoding_errors_directly() {
        assert!(
            serde_json::from_str::<EventStoreAppendEventsError>(
                r#"{"_tag":"wrong","eventCount":2}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<EventStoreAppendEventsError>(r#"{"eventCount":2}"#).is_err()
        );
        assert!(
            serde_json::from_str::<EventStoreReadEventsError>(
                r#"{"_tag":"wrong","afterSequence":4}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<EventStoreReadEventsError>(r#"{"afterSequence":4}"#).is_err()
        );

        let append: EventStoreAppendEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":2}"#)
                .unwrap();
        assert_eq!(append.event_count, Number::from(2));
        let read: EventStoreReadEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","afterSequence":4}"#)
                .unwrap();
        assert_eq!(read.after_sequence, Some(Number::from(4)));
    }

    #[test]
    fn accepts_typescript_number_domains_for_counts_and_sequences() {
        let append_negative: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":-1}"#)
                .unwrap();
        assert_eq!(
            append_negative.message(),
            "Failed to append -1 agent orchestration event(s)."
        );
        assert_eq!(
            serde_json::to_string(&append_negative).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":-1}"#
        );

        let append_fraction: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":1.5}"#)
                .unwrap();
        assert_eq!(
            append_fraction.message(),
            "Failed to append 1.5 agent orchestration event(s)."
        );
        assert_eq!(
            serde_json::to_string(&append_fraction).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":1.5}"#
        );

        let read_fraction: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","afterSequence":1.5}"#)
                .unwrap();
        assert_eq!(
            serde_json::to_string(&read_fraction).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","afterSequence":1.5}"#
        );
        match read_fraction {
            EventStoreV2Error::ReadEvents(error) => {
                assert_eq!(
                    error.after_sequence.and_then(|value| value.as_f64()),
                    Some(1.5)
                );
            }
            EventStoreV2Error::AppendEvents(_) => panic!("expected read error"),
        }

        let read_negative: EventStoreReadEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","afterSequence":-2}"#)
                .unwrap();
        assert_eq!(read_negative.after_sequence, Some(Number::from(-2)));

        let direct_append: EventStoreAppendEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":0.25}"#)
                .unwrap();
        assert_eq!(direct_append.event_count.as_f64(), Some(0.25));
        let direct_read: EventStoreReadEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","afterSequence":-1.5}"#)
                .unwrap();
        assert_eq!(
            direct_read.after_sequence.and_then(|value| value.as_f64()),
            Some(-1.5)
        );
    }

    #[test]
    fn formats_append_counts_with_javascript_number_to_string_semantics() {
        for (raw, expected) in [
            ("1.0", "Failed to append 1 agent orchestration event(s)."),
            ("1e3", "Failed to append 1000 agent orchestration event(s)."),
            (
                "1e20",
                "Failed to append 100000000000000000000 agent orchestration event(s).",
            ),
            (
                "1e21",
                "Failed to append 1e+21 agent orchestration event(s).",
            ),
            (
                "1e-7",
                "Failed to append 1e-7 agent orchestration event(s).",
            ),
            (
                "0.000001",
                "Failed to append 0.000001 agent orchestration event(s).",
            ),
            ("1.5", "Failed to append 1.5 agent orchestration event(s)."),
            ("-1.0", "Failed to append -1 agent orchestration event(s)."),
        ] {
            let input = format!(r#"{{"_tag":"EventStoreAppendEventsError","eventCount":{raw}}}"#);
            let error: EventStoreAppendEventsError = serde_json::from_str(&input).unwrap();
            assert_eq!(error.message(), expected, "{raw}");
        }

        let error: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":1.0}"#)
                .unwrap();
        assert_eq!(
            error.message(),
            "Failed to append 1 agent orchestration event(s)."
        );
    }

    #[test]
    fn rejects_null_optional_fields_while_accepting_missing_fields() {
        for input in [
            r#"{"_tag":"EventStoreReadEventsError","afterSequence":null}"#,
            r#"{"_tag":"EventStoreReadEventsError","threadId":null}"#,
        ] {
            assert!(
                serde_json::from_str::<EventStoreV2Error>(input).is_err(),
                "expected null optional field to fail in union: {input}"
            );
        }
        assert!(
            serde_json::from_str::<EventStoreReadEventsError>(
                r#"{"_tag":"EventStoreReadEventsError","afterSequence":null}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<EventStoreReadEventsError>(
                r#"{"_tag":"EventStoreReadEventsError","threadId":null}"#
            )
            .is_err()
        );

        let append: EventStoreAppendEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":1}"#)
                .unwrap();
        assert!(append.cause.is_none());
        let read: EventStoreReadEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError"}"#).unwrap();
        assert!(read.after_sequence.is_none());
        assert!(read.thread_id.is_none());
        assert!(read.cause.is_none());
        let union: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError"}"#).unwrap();
        assert_eq!(union.tag(), "EventStoreReadEventsError");
        let union_append: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreAppendEventsError","eventCount":2}"#)
                .unwrap();
        assert_eq!(
            union_append.message(),
            "Failed to append 2 agent orchestration event(s)."
        );
    }

    #[test]
    fn allows_null_cause_while_preserving_missing_cause() {
        let append: EventStoreAppendEventsError = serde_json::from_str(
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":1,"cause":null}"#,
        )
        .unwrap();
        assert_eq!(append.cause, Some(Value::Null));
        assert_eq!(
            serde_json::to_string(&append).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":1,"cause":null}"#
        );

        let read: EventStoreReadEventsError =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","cause":null}"#).unwrap();
        assert_eq!(read.cause, Some(Value::Null));
        assert_eq!(
            serde_json::to_string(&read).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","cause":null}"#
        );

        let union_append: EventStoreV2Error = serde_json::from_str(
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":1,"cause":null}"#,
        )
        .unwrap();
        match &union_append {
            EventStoreV2Error::AppendEvents(error) => {
                assert_eq!(error.cause, Some(Value::Null));
            }
            EventStoreV2Error::ReadEvents(_) => panic!("expected append error"),
        }
        assert_eq!(
            serde_json::to_string(&union_append).unwrap(),
            r#"{"_tag":"EventStoreAppendEventsError","eventCount":1,"cause":null}"#
        );

        let union_read: EventStoreV2Error =
            serde_json::from_str(r#"{"_tag":"EventStoreReadEventsError","cause":null}"#).unwrap();
        match &union_read {
            EventStoreV2Error::ReadEvents(error) => {
                assert_eq!(error.cause, Some(Value::Null));
            }
            EventStoreV2Error::AppendEvents(_) => panic!("expected read error"),
        }
        assert_eq!(
            serde_json::to_string(&union_read).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","cause":null}"#
        );
    }

    #[test]
    fn trims_thread_ids_and_rejects_blank_thread_ids() {
        let read: EventStoreReadEventsError = serde_json::from_value(json!({
            "_tag": "EventStoreReadEventsError",
            "threadId": "\u{00A0}\u{FEFF} thread-1 \t\u{3000}"
        }))
        .unwrap();
        assert_eq!(read.thread_id.as_deref(), Some("thread-1"));
        assert_eq!(
            read.message(),
            "Failed to read agent orchestration events for thread thread-1."
        );
        assert_eq!(
            serde_json::to_string(&read).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","threadId":"thread-1"}"#
        );

        let union: EventStoreV2Error = serde_json::from_value(json!({
            "_tag": "EventStoreReadEventsError",
            "threadId": "\u{2003}thread-1\u{202F}"
        }))
        .unwrap();
        match &union {
            EventStoreV2Error::ReadEvents(error) => {
                assert_eq!(error.thread_id.as_deref(), Some("thread-1"));
            }
            EventStoreV2Error::AppendEvents(_) => panic!("expected read error"),
        }
        assert_eq!(
            serde_json::to_string(&union).unwrap(),
            r#"{"_tag":"EventStoreReadEventsError","threadId":"thread-1"}"#
        );

        for input in [
            json!({"_tag": "EventStoreReadEventsError", "threadId": ""}),
            json!({"_tag": "EventStoreReadEventsError", "threadId": "   "}),
            json!({"_tag": "EventStoreReadEventsError", "threadId": "\u{00A0}\u{FEFF}\t\n"}),
        ] {
            assert!(
                serde_json::from_value::<EventStoreReadEventsError>(input.clone()).is_err(),
                "expected blank threadId to fail directly: {input}"
            );
            assert!(
                serde_json::from_value::<EventStoreV2Error>(input.clone()).is_err(),
                "expected blank threadId to fail in union: {input}"
            );
        }
    }
}
