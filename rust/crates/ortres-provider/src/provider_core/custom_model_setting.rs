#![allow(dead_code)]

//! `CustomModelSetting` of `packages/contracts/src/model.ts`, as provider settings decode it.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::custom_models::{decode_model_capabilities, normalize_custom_model_slug};

/// Whether `value` is a slug, or a `CustomModelEntry`.
fn is_custom_model_setting(value: &Value) -> bool {
    let text = |key: &str| normalize_custom_model_slug(value.get(key)).is_some();
    value.is_string()
        || value.is_object()
            && text("slug")
            && (value.get("name").is_none() || text("name"))
            && value
                .get("capabilities")
                .is_none_or(|capabilities| decode_model_capabilities(capabilities).is_some())
}

/// `Schema.Array(CustomModelSetting)`. The entries stay JSON.
pub fn deserialize_custom_models<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Value>, D::Error> {
    let models = Vec::<Value>::deserialize(deserializer)?;
    match models.iter().find(|model| !is_custom_model_setting(model)) {
        Some(model) => Err(serde::de::Error::custom(format!(
            "not a custom model: {model}"
        ))),
        None => Ok(models),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn takes_slugs_and_entries_with_a_slug() {
        for (value, valid) in [
            (json!("one"), true),
            (json!({ "slug": "two" }), true),
            (
                json!({ "slug": "two", "name": "Two", "capabilities": {} }),
                true,
            ),
            (json!({ "slug": " " }), false),
            (json!({ "name": "Two" }), false),
            (json!({ "slug": "two", "name": 2 }), false),
            (json!({ "slug": "two", "capabilities": 2 }), false),
            (json!(1), false),
        ] {
            assert_eq!(is_custom_model_setting(&value), valid, "{value}");
        }
    }
}
