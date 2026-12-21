#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/nativeProtocolLogging.ts` (36 lines).
//!
//! Declarations: `structuralProtocolMethod`, `summarizeNativeProtocolPayload`.

use std::collections::BTreeMap;

use serde_json::Value;

pub fn structural_protocol_method(value: &str) -> String {
    let valid = value.len() <= 128
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'));
    if valid {
        value.to_string()
    } else {
        "unknown".to_string()
    }
}

fn error_tag(record: &serde_json::Map<String, Value>) -> String {
    // `errorTag` from @ortres/shared/errorTag; payloads here only reach it with
    // a string `_tag`, so the tag itself is the reported value.
    record
        .get("_tag")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

/// Never log payload values: they may contain secrets, prompts, or unbounded output.
pub fn summarize_native_protocol_payload(payload: &Value) -> BTreeMap<String, Value> {
    let mut summary: BTreeMap<String, Value> = BTreeMap::new();
    match payload {
        Value::Null => {
            summary.insert("valueType".to_string(), Value::String("null".to_string()));
        }
        Value::String(text) => {
            summary.insert("valueType".to_string(), Value::String("string".to_string()));
            summary.insert("byteLength".to_string(), Value::from(text.len() as u64));
        }
        Value::Array(items) => {
            summary.insert("valueType".to_string(), Value::String("array".to_string()));
            summary.insert("itemCount".to_string(), Value::from(items.len() as u64));
        }
        Value::Bool(_) => {
            summary.insert(
                "valueType".to_string(),
                Value::String("boolean".to_string()),
            );
        }
        Value::Number(_) => {
            summary.insert("valueType".to_string(), Value::String("number".to_string()));
        }
        Value::Object(record) => {
            summary.insert("valueType".to_string(), Value::String("object".to_string()));
            summary.insert("fieldCount".to_string(), Value::from(record.len() as u64));
            if record.get("_tag").is_some_and(Value::is_string) {
                summary.insert("messageTag".to_string(), Value::String(error_tag(record)));
            }
            if let Some(tag) = record.get("tag").and_then(Value::as_str) {
                summary.insert(
                    "method".to_string(),
                    Value::String(structural_protocol_method(tag)),
                );
            }
        }
    }
    summary
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn method_names_are_bounded_and_structural() {
        assert_eq!(
            structural_protocol_method("session/prompt"),
            "session/prompt"
        );
        assert_eq!(structural_protocol_method("a.b:c_d-e"), "a.b:c_d-e");
        assert_eq!(structural_protocol_method(""), "unknown");
        assert_eq!(structural_protocol_method("1abc"), "unknown");
        assert_eq!(structural_protocol_method("has space"), "unknown");
        assert_eq!(structural_protocol_method(&"a".repeat(129)), "unknown");
        assert_eq!(
            structural_protocol_method(&"a".repeat(128)),
            "a".repeat(128)
        );
    }

    #[test]
    fn summarizes_each_payload_shape_without_values() {
        let null_payload = summarize_native_protocol_payload(&Value::Null);
        assert_eq!(null_payload["valueType"], Value::String("null".to_string()));

        let string_payload = summarize_native_protocol_payload(&Value::String("héllo".to_string()));
        assert_eq!(
            string_payload["valueType"],
            Value::String("string".to_string())
        );
        assert_eq!(string_payload["byteLength"], Value::from(6u64));

        let array_payload = summarize_native_protocol_payload(&serde_json::json!([1, 2, 3]));
        assert_eq!(
            array_payload["valueType"],
            Value::String("array".to_string())
        );
        assert_eq!(array_payload["itemCount"], Value::from(3u64));

        let number_payload = summarize_native_protocol_payload(&serde_json::json!(42));
        assert_eq!(
            number_payload["valueType"],
            Value::String("number".to_string())
        );

        let object_payload = summarize_native_protocol_payload(&serde_json::json!({
            "_tag": "ProviderError",
            "tag": "session/prompt",
            "secret": "do-not-log"
        }));
        assert_eq!(
            object_payload["valueType"],
            Value::String("object".to_string())
        );
        assert_eq!(object_payload["fieldCount"], Value::from(3u64));
        assert_eq!(
            object_payload["messageTag"],
            Value::String("ProviderError".to_string())
        );
        assert_eq!(
            object_payload["method"],
            Value::String("session/prompt".to_string())
        );
        assert!(!object_payload.contains_key("secret"));
    }
}
