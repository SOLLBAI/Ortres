//! The tool inputs as their schemas in `orchestratorMcp.ts` decode them. `None` is what the schema
//! refuses; such a call is for Node, which says why.

use ortres_provider::provider_options::{OptionValue, ProviderOptionSelection};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::McpTarget;

pub type Arguments = Map<String, Value>;

/// An absent key is `Some(None)`; a value `decode` refuses is `None`.
pub(super) fn optional<T>(
    arguments: &Arguments,
    key: &str,
    decode: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match arguments.get(key) {
        None => Some(None),
        Some(value) => decode(value).map(Some),
    }
}

pub(super) fn boolean(value: &Value) -> Option<bool> {
    value.as_bool()
}

/// `TrimmedNonEmptyString`.
pub(super) fn trimmed(value: &Value) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

/// `TrimmedNonEmptyString` of at most `max` UTF-16 units.
pub(super) fn trimmed_within(max: usize) -> impl FnOnce(&Value) -> Option<String> {
    move |value| trimmed(value).filter(|text| text.encode_utf16().count() <= max)
}

pub(super) fn client_request_id(arguments: &Arguments) -> Option<Option<String>> {
    optional(arguments, "clientRequestId", trimmed_within(256))
}

/// `Schema.Int`.
pub(super) fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

pub(super) fn non_negative(value: &Value) -> Option<u64> {
    integer(value).and_then(|number| u64::try_from(number).ok())
}

/// `clampedPositiveInt`.
pub(super) fn clamped(max: u64) -> impl FnOnce(&Value) -> Option<u64> {
    move |value| {
        non_negative(value)
            .filter(|number| *number > 0)
            .map(|number| number.min(max))
    }
}

/// `ProviderInstanceId` and `ProviderDriverKind`.
fn slug(value: &Value) -> Option<String> {
    trimmed(value).filter(|slug| {
        slug.len() <= 64
            && slug.starts_with(|first: char| first.is_ascii_alphabetic())
            && slug
                .chars()
                .all(|next| next.is_ascii_alphanumeric() || next == '_' || next == '-')
    })
}

fn option_selection(id: &str, value: &Value) -> Option<ProviderOptionSelection> {
    let id = js_trim(id);
    if id.is_empty() {
        return None;
    }
    let value = match value {
        Value::Bool(value) => OptionValue::Bool(*value),
        value => OptionValue::String(trimmed(value)?),
    };
    Some(ProviderOptionSelection {
        id: id.to_owned(),
        value,
    })
}

/// `OrchestratorMcpTargetOptions`: a list of selections, or a record of values by id.
fn options(value: &Value) -> Option<Vec<ProviderOptionSelection>> {
    match value {
        Value::Array(selections) => selections
            .iter()
            .map(|selection| option_selection(selection["id"].as_str()?, &selection["value"]))
            .collect(),
        Value::Object(record) => record
            .iter()
            .map(|(id, value)| option_selection(id, value))
            .collect(),
        _ => None,
    }
}

/// `OrchestratorMcpTarget`.
pub(super) fn target(value: &Value) -> Option<McpTarget> {
    let record = value.as_object()?;
    Some(McpTarget {
        provider_instance_id: optional(record, "providerInstanceId", slug)?,
        driver_kind: optional(record, "driverKind", slug)?,
        model: optional(record, "model", trimmed)?,
        options: optional(record, "options", options)?,
        environment_id: optional(record, "environmentId", trimmed)?,
        project_id: optional(record, "projectId", trimmed)?,
    })
}
