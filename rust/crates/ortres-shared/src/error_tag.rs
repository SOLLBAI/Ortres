#![allow(dead_code)]
//! Port of `packages/shared/src/errorTag.ts`.

use serde_json::Value;

fn is_structural_tag(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let count = value.encode_utf16().count();
    if count > 128 {
        return false;
    }
    characters.all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | ':' | '/' | '-')
    })
}

/// `errorTag`. Rust has no JavaScript `unknown`; a JSON value models it, with an error-like
/// object carrying its `name` (and optionally `message`/`stack`) as a serialized Error would.
pub fn error_tag(error: &Value) -> String {
    match error {
        Value::Object(object) => {
            if let Some(tag) = object.get("_tag") {
                return tag
                    .as_str()
                    .filter(|tag| is_structural_tag(tag))
                    .unwrap_or("TaggedError")
                    .to_owned();
            }
            if let Some(name) = object.get("name").and_then(Value::as_str)
                && (object.contains_key("message") || object.contains_key("stack"))
            {
                return if is_structural_tag(name) {
                    name.to_owned()
                } else {
                    "Error".to_owned()
                };
            }
            "object".to_owned()
        }
        Value::String(_) => "string".to_owned(),
        Value::Number(_) => "number".to_owned(),
        Value::Bool(_) => "boolean".to_owned(),
        Value::Null => "object".to_owned(),
        Value::Array(_) => "object".to_owned(),
    }
}

/// `causeErrorTag`: the first failure in an Effect `Cause` (serialized as its reasons), or the
/// first reason's tag, or `Empty` for a cause without reasons.
pub fn cause_error_tag(cause: &Value) -> String {
    let reasons = cause.get("reasons").and_then(Value::as_array);
    if let Some(reasons) = reasons {
        for reason in reasons {
            if let Some(object) = reason.as_object()
                && object.get("_tag").and_then(Value::as_str) == Some("Fail")
                && let Some(error) = object.get("error")
            {
                return error_tag(error);
            }
        }
        if let Some(first) = reasons.first()
            && let Some(tag) = first.get("_tag").and_then(Value::as_str)
        {
            return tag.to_owned();
        }
    }
    "Empty".to_owned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tags_errors_and_tagged_errors_like_the_typescript_helper() {
        assert_eq!(
            error_tag(&json!({"name": "TypeError", "message": "bad"})),
            "TypeError"
        );
        assert_eq!(
            error_tag(&json!({"name": "not a tag", "message": "bad"})),
            "Error"
        );
        assert_eq!(error_tag(&json!({"_tag": "My.Error"})), "My.Error");
        assert_eq!(error_tag(&json!({"_tag": "not a tag"})), "TaggedError");
        assert_eq!(error_tag(&json!("text")), "string");
        assert_eq!(error_tag(&json!(42)), "number");
        assert_eq!(error_tag(&json!(true)), "boolean");
        assert_eq!(error_tag(&Value::Null), "object");
        assert_eq!(error_tag(&json!({})), "object");
        assert_eq!(
            error_tag(&json!({"_tag": format!("a{}", "b".repeat(128))})),
            "TaggedError"
        );
    }

    #[test]
    fn cause_error_tag_prefers_failure_error_then_reason_tag() {
        assert_eq!(
            cause_error_tag(&json!({
                "reasons": [
                    {"_tag": "Interrupt"},
                    {"_tag": "Fail", "error": {"_tag": "MyError"}}
                ]
            })),
            "MyError"
        );
        assert_eq!(
            cause_error_tag(&json!({"reasons": [{"_tag": "Die"}]})),
            "Die"
        );
        assert_eq!(cause_error_tag(&json!({})), "Empty");
    }
}
