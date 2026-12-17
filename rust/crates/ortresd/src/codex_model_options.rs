#![allow(dead_code)]

//! Model option helpers ported from `apps/server/src/codexModelOptions.ts`.

use serde_json::Value;

fn raw_option_value<'a>(selection: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    selection?
        .get("options")?
        .as_array()?
        .iter()
        .find(|option| option.get("id").and_then(Value::as_str) == Some(id))?
        .get("value")
}

pub fn get_codex_service_tier_option_value(model_selection: Option<&Value>) -> Option<String> {
    if let Some(Value::String(value)) = raw_option_value(model_selection, "serviceTier") {
        return Some(value.clone());
    }
    if raw_option_value(model_selection, "fastMode") == Some(&Value::Bool(true)) {
        return Some("fast".to_string());
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn keeps_legacy_persisted_fast_mode_selections_working() {
        let selection = json!({
            "instanceId": "codex",
            "model": "gpt-5.4",
            "options": [{"id": "fastMode", "value": true}]
        });

        assert_eq!(
            get_codex_service_tier_option_value(Some(&selection)),
            Some("fast".to_string())
        );
    }
}
