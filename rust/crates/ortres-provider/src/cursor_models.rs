//! Cursor SDK model catalog, model selection and usage rate helpers, ported from
//! `packages/provider-cursor/src/server/{status,sdkModel,accountUsage}.ts`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `ModelListItem` (`SDKModel`). `description` is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSdkModel {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub aliases: Option<Vec<String>>,
    #[serde(default)]
    pub parameters: Option<Vec<CursorSdkParameterDefinition>>,
    #[serde(default)]
    pub variants: Option<Vec<CursorSdkVariant>>,
}

/// `ModelParameterDefinition`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSdkParameterDefinition {
    pub id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub values: Vec<CursorSdkParameterChoice>,
}

/// One entry of `ModelParameterDefinition.values`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSdkParameterChoice {
    pub value: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// `ModelVariant`. `displayName` and `description` are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSdkVariant {
    pub params: Vec<CursorSdkParameterValue>,
    #[serde(default)]
    pub is_default: Option<bool>,
    #[serde(default)]
    pub is_max_mode: Option<bool>,
}

/// `ModelParameterValue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorSdkParameterValue {
    pub id: String,
    pub value: String,
}

/// JavaScript `trim()`: whitespace plus the byte-order mark.
fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn to_title_case_words(value: &str) -> String {
    value
        .split(|c: char| is_js_whitespace(c) || c == '_' || c == '-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            let Some(first) = chars.next() else {
                return String::new();
            };
            let mut word = String::new();
            word.push(first.to_ascii_uppercase());
            word.extend(chars.map(|c| c.to_ascii_lowercase()));
            word
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `cursorSdkProviderOptionId`.
pub fn cursor_sdk_provider_option_id(parameter_id: &str) -> &str {
    match parameter_id {
        "context" => "contextWindow",
        "fast" => "fastMode",
        other => other,
    }
}

/// `cursorSdkParameterId`.
pub fn cursor_sdk_parameter_id(provider_option_id: &str) -> &str {
    match provider_option_id {
        "contextWindow" => "context",
        "fastMode" => "fast",
        other => other,
    }
}

/// `cursorSdkParameterPriority`; the id is used untrimmed.
pub fn cursor_sdk_parameter_priority(parameter_id: &str) -> u8 {
    match parameter_id {
        "effort" | "reasoning" => 0,
        "context" => 1,
        "fast" => 2,
        "thinking" => 3,
        _ => 4,
    }
}

fn cursor_sdk_default_parameter_value<'a>(
    model: &'a CursorSdkModel,
    parameter_id: &str,
) -> Option<&'a str> {
    model
        .variants
        .as_deref()?
        .iter()
        .find(|variant| variant.is_default == Some(true))?
        .params
        .iter()
        .find(|parameter| parameter.id == parameter_id)
        .map(|parameter| parameter.value.as_str())
}

fn build_boolean_option_descriptor(id: &str, label: &str, current_value: Option<bool>) -> Value {
    let mut descriptor = Map::new();
    descriptor.insert("id".to_string(), Value::String(id.to_string()));
    descriptor.insert("label".to_string(), Value::String(label.to_string()));
    descriptor.insert("type".to_string(), Value::String("boolean".to_string()));
    if let Some(current_value) = current_value {
        descriptor.insert("currentValue".to_string(), Value::Bool(current_value));
    }
    Value::Object(descriptor)
}

fn build_select_option_descriptor(
    id: &str,
    label: &str,
    options: &[(String, String, bool)],
) -> Value {
    let mut option_values = Vec::with_capacity(options.len());
    let mut current_value: Option<String> = None;
    for (value, option_label, is_default) in options {
        let mut option = Map::new();
        option.insert("id".to_string(), Value::String(value.clone()));
        option.insert("label".to_string(), Value::String(option_label.clone()));
        if *is_default {
            option.insert("isDefault".to_string(), Value::Bool(true));
            if current_value.is_none() {
                current_value = Some(value.clone());
            }
        }
        option_values.push(Value::Object(option));
    }
    let mut descriptor = Map::new();
    descriptor.insert("id".to_string(), Value::String(id.to_string()));
    descriptor.insert("label".to_string(), Value::String(label.to_string()));
    descriptor.insert("type".to_string(), Value::String("select".to_string()));
    descriptor.insert("options".to_string(), Value::Array(option_values));
    if let Some(current_value) = current_value
        && !current_value.is_empty()
    {
        descriptor.insert("currentValue".to_string(), Value::String(current_value));
    }
    Value::Object(descriptor)
}

/// `ModelCapabilities` JSON: `{"optionDescriptors":[...]}`.
pub fn build_cursor_capabilities_from_sdk_model(model: &CursorSdkModel) -> Value {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut option_descriptors: Vec<Value> = Vec::new();
    let mut parameters: Vec<(usize, &CursorSdkParameterDefinition)> = model
        .parameters
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .enumerate()
        .collect();
    parameters
        .sort_by_key(|(index, parameter)| (cursor_sdk_parameter_priority(&parameter.id), *index));
    for (_, parameter) in parameters {
        let native_id = js_trim(&parameter.id);
        let id = cursor_sdk_provider_option_id(native_id);
        if native_id.is_empty() || id.is_empty() || seen.contains(id) {
            continue;
        }
        seen.insert(id.to_string());

        let mut values: Vec<(String, String)> = Vec::new();
        for entry in &parameter.values {
            let value = js_trim(&entry.value);
            if value.is_empty() {
                continue;
            }
            let label = match &entry.display_name {
                Some(display_name) if !js_trim(display_name).is_empty() => {
                    js_trim(display_name).to_string()
                }
                _ => value.to_string(),
            };
            values.push((value.to_string(), label));
        }
        if values.is_empty() {
            continue;
        }

        let label = match &parameter.display_name {
            Some(display_name) if !js_trim(display_name).is_empty() => {
                js_trim(display_name).to_string()
            }
            _ => to_title_case_words(id),
        };
        let default_value = cursor_sdk_default_parameter_value(model, native_id);
        let normalized: BTreeSet<String> = values
            .iter()
            .map(|(value, _)| value.to_lowercase())
            .collect();
        if values.len() == 2 && normalized.contains("true") && normalized.contains("false") {
            let current_value = match default_value {
                Some("true") => Some(true),
                Some("false") => Some(false),
                _ => None,
            };
            option_descriptors.push(build_boolean_option_descriptor(id, &label, current_value));
            continue;
        }

        let options: Vec<(String, String, bool)> = values
            .into_iter()
            .map(|(value, option_label)| {
                let is_default = default_value == Some(value.as_str());
                (value, option_label, is_default)
            })
            .collect();
        option_descriptors.push(build_select_option_descriptor(id, &label, &options));
    }

    let mut capabilities = Map::new();
    capabilities.insert(
        "optionDescriptors".to_string(),
        Value::Array(option_descriptors),
    );
    Value::Object(capabilities)
}

/// `ServerProviderModel` JSON list.
pub fn build_cursor_discovered_models_from_sdk(models: &[CursorSdkModel]) -> Vec<Value> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut discovered = Vec::new();
    for model in models {
        let slug = js_trim(&model.id);
        let name = js_trim(&model.display_name);
        if slug.is_empty() || name.is_empty() || seen.contains(slug) {
            continue;
        }
        seen.insert(slug.to_string());
        let aliases: Vec<String> = model
            .aliases
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .map(|alias| js_trim(alias))
            .filter(|alias| !alias.is_empty())
            .map(str::to_string)
            .collect();
        let mut output = Map::new();
        output.insert("slug".to_string(), Value::String(slug.to_string()));
        output.insert("name".to_string(), Value::String(name.to_string()));
        if !aliases.is_empty() {
            output.insert(
                "aliases".to_string(),
                Value::Array(aliases.into_iter().map(Value::String).collect()),
            );
        }
        output.insert("isCustom".to_string(), Value::Bool(false));
        output.insert(
            "capabilities".to_string(),
            build_cursor_capabilities_from_sdk_model(model),
        );
        discovered.push(Value::Object(output));
    }
    discovered
}

/// `getProviderOptionCurrentValue(descriptor)` with no selection.
fn get_provider_option_current_value(descriptor: &Value) -> Option<Value> {
    let descriptor = descriptor.as_object()?;
    if descriptor.get("type").and_then(Value::as_str) == Some("boolean") {
        return descriptor.get("currentValue").cloned();
    }
    if let Some(Value::String(current)) = descriptor.get("currentValue")
        && !current.is_empty()
    {
        return Some(Value::String(current.clone()));
    }
    let options = descriptor.get("options").and_then(Value::as_array)?;
    for option in options {
        let Some(option) = option.as_object() else {
            continue;
        };
        if option.get("isDefault").and_then(Value::as_bool) == Some(true) {
            return option.get("id").filter(|id| id.is_string()).cloned();
        }
    }
    None
}

/// `cursorContextWindowTokens`. `selection` is an Ortres `ModelSelection` JSON object,
/// `models` a list of `ServerProviderModel` JSON objects.
pub fn cursor_context_window_tokens(selection: &Value, models: &[Value]) -> Option<u64> {
    let explicit = selection
        .get("options")
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|option| option.get("id").and_then(Value::as_str) == Some("contextWindow"))
        });
    let value: Option<Value> = match explicit {
        Some(option) => option.get("value").cloned(),
        None => {
            let model_name = selection.get("model").and_then(Value::as_str);
            let descriptor = models
                .iter()
                .find(|model| {
                    model_name.is_some() && model.get("slug").and_then(Value::as_str) == model_name
                })
                .and_then(|model| model.get("capabilities"))
                .and_then(|capabilities| capabilities.get("optionDescriptors"))
                .and_then(Value::as_array)
                .and_then(|descriptors| {
                    descriptors.iter().find(|descriptor| {
                        descriptor.get("id").and_then(Value::as_str) == Some("contextWindow")
                    })
                });
            descriptor.and_then(get_provider_option_current_value)
        }
    };
    let text = match &value {
        Some(Value::String(text)) => js_trim(text),
        _ => "",
    };
    let bytes = text.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let unit = bytes[bytes.len() - 1];
    let digits = &text[..text.len() - 1];
    let multiplier: u128 = match unit {
        b'm' | b'M' => 1_000_000,
        b'k' | b'K' => 1_000,
        _ => return None,
    };
    if digits.is_empty() || digits.len() > 30 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: u128 = digits.parse().ok()?;
    let tokens = number.checked_mul(multiplier)?;
    if tokens == 0 || tokens > 9_007_199_254_740_991 {
        return None;
    }
    Some(tokens as u64)
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "true".to_string(),
        Value::Bool(false) => "false".to_string(),
        Value::Number(number) => number.to_string(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

fn cursor_sdk_max_mode(sdk_model: Option<&CursorSdkModel>, params: &[(String, String)]) -> bool {
    if params.is_empty() {
        return false;
    }
    let variants: Vec<&CursorSdkVariant> = sdk_model
        .and_then(|model| model.variants.as_deref())
        .unwrap_or(&[])
        .iter()
        .filter(|variant| {
            params.iter().all(|(id, value)| {
                variant.params.iter().any(|candidate| {
                    js_trim(&candidate.id) == js_trim(id)
                        && js_trim(&candidate.value) == js_trim(value)
                })
            })
        })
        .collect();
    !variants.is_empty()
        && variants
            .iter()
            .all(|variant| variant.is_max_mode == Some(true))
}

/// `cursorSdkModelSelection`: the SDK `ModelSelection` JSON
/// `{"id":..[,"params":[..]][,"maxMode":true]}`.
pub fn cursor_sdk_model_selection(
    selection: &Value,
    models: &[Value],
    sdk_models: &[CursorSdkModel],
) -> Value {
    let explicit: Vec<&Value> = selection
        .get("options")
        .and_then(Value::as_array)
        .map(|options| options.iter().collect())
        .unwrap_or_default();
    let model_name = selection.get("model").and_then(Value::as_str).unwrap_or("");
    let descriptors: Vec<&Value> = models
        .iter()
        .find(|model| model.get("slug").and_then(Value::as_str) == Some(model_name))
        .and_then(|model| model.get("capabilities"))
        .and_then(|capabilities| capabilities.get("optionDescriptors"))
        .and_then(Value::as_array)
        .map(|descriptors| descriptors.iter().collect())
        .unwrap_or_default();

    // Some Cursor plans reject runs that leave a catalog parameter unset; Fast stays off until picked.
    let mut defaults: Vec<(String, Value)> = Vec::new();
    for descriptor in descriptors {
        let id = descriptor.get("id").and_then(Value::as_str).unwrap_or("");
        if explicit
            .iter()
            .any(|option| option.get("id").and_then(Value::as_str) == Some(id))
        {
            continue;
        }
        let value = if id == "fastMode" {
            Some(Value::Bool(false))
        } else {
            get_provider_option_current_value(descriptor)
        };
        if let Some(value) = value {
            defaults.push((id.to_string(), value));
        }
    }

    let mut params: Vec<(String, String)> = Vec::with_capacity(explicit.len() + defaults.len());
    for option in &explicit {
        let id = option.get("id").and_then(Value::as_str).unwrap_or("");
        let value = option
            .get("value")
            .map(js_string)
            .unwrap_or_else(|| "undefined".to_string());
        params.push((cursor_sdk_parameter_id(id).to_string(), value));
    }
    for (id, value) in &defaults {
        params.push((cursor_sdk_parameter_id(id).to_string(), js_string(value)));
    }

    let sdk_model = sdk_models.iter().find(|model| {
        model.id == model_name
            || model
                .aliases
                .as_deref()
                .is_some_and(|aliases| aliases.iter().any(|alias| alias == model_name))
    });
    let max_mode = cursor_sdk_max_mode(sdk_model, &params);

    let mut output = Map::new();
    output.insert(
        "id".to_string(),
        Value::String(if model_name == "auto" {
            "default".to_string()
        } else {
            model_name.to_string()
        }),
    );
    if !params.is_empty() {
        let values: Vec<Value> = params
            .into_iter()
            .map(|(id, value)| {
                let mut entry = Map::new();
                entry.insert("id".to_string(), Value::String(id));
                entry.insert("value".to_string(), Value::String(value));
                Value::Object(entry)
            })
            .collect();
        output.insert("params".to_string(), Value::Array(values));
    }
    if max_mode {
        output.insert("maxMode".to_string(), Value::Bool(true));
    }
    Value::Object(output)
}

/// `cursorRateModel`.
pub fn cursor_rate_model(model: &str) -> String {
    let base = model.strip_prefix("cursor-").unwrap_or(model);
    let mut suffixes: Vec<String> = Vec::with_capacity(32);
    for thinking in ["", "-thinking"] {
        for effort in [
            "", "-none", "-minimal", "-low", "-medium", "-high", "-xhigh", "-max",
        ] {
            for fast in ["", "-fast"] {
                suffixes.push(format!("{thinking}{effort}{fast}"));
            }
        }
    }
    suffixes.sort_by_key(|suffix| std::cmp::Reverse(suffix.len()));
    let base = suffixes
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix.as_str()))
        .unwrap_or(base);
    if base.starts_with("grok-") {
        format!("xai/{base}")
    } else {
        base.to_string()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::{
        CursorSdkModel, build_cursor_capabilities_from_sdk_model,
        build_cursor_discovered_models_from_sdk, cursor_context_window_tokens, cursor_rate_model,
        cursor_sdk_model_selection, cursor_sdk_parameter_id, cursor_sdk_parameter_priority,
        cursor_sdk_provider_option_id,
    };

    fn gpt() -> serde_json::Value {
        json!({
            "id": "gpt-5.5",
            "displayName": " GPT-5.5 ",
            "aliases": [" gpt5 ", "", "g"],
            "parameters": [
                {"id": "thinking", "values": [{"value": "true"}, {"value": "FALSE"}]},
                {"id": "fast", "displayName": "Fast", "values": [{"value": "false"}, {"value": "true"}]},
                {"id": "context", "values": [{"value": "272k", "displayName": "272K"}, {"value": " 1m "}, {"value": "  "}]},
                {"id": "reasoning", "displayName": " ", "values": [{"value": "low"}, {"value": "medium", "displayName": "Medium"}, {"value": "high"}]},
                {"id": "effort", "values": [{"value": "x"}]},
                {"id": "empty_one", "values": [{"value": " "}]},
                {"id": "custom_option-name", "values": [{"value": "a"}, {"value": "b"}]},
                {"id": " ", "values": [{"value": "z"}]}
            ],
            "variants": [
                {"displayName": "v1", "params": [{"id": "reasoning", "value": "high"}, {"id": "fast", "value": "true"}]},
                {"displayName": "v2", "isDefault": true, "params": [{"id": "reasoning", "value": "medium"}, {"id": "context", "value": "1m"}, {"id": "thinking", "value": "true"}]}
            ]
        })
    }

    fn model(value: &serde_json::Value) -> CursorSdkModel {
        serde_json::from_value(value.clone()).unwrap()
    }

    fn json_string(value: &serde_json::Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    const GPT_CAPABILITIES: &str = r#"{"optionDescriptors":[{"id":"reasoning","label":"Reasoning","type":"select","options":[{"id":"low","label":"low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"high"}],"currentValue":"medium"},{"id":"effort","label":"Effort","type":"select","options":[{"id":"x","label":"x"}]},{"id":"contextWindow","label":"Contextwindow","type":"select","options":[{"id":"272k","label":"272K"},{"id":"1m","label":"1m","isDefault":true}],"currentValue":"1m"},{"id":"fastMode","label":"Fast","type":"boolean"},{"id":"thinking","label":"Thinking","type":"boolean","currentValue":true},{"id":"custom_option-name","label":"Custom Option Name","type":"select","options":[{"id":"a","label":"a"},{"id":"b","label":"b"}]}]}"#;

    #[test]
    fn capabilities_of_gpt_serialize_exactly() {
        assert_eq!(
            json_string(&build_cursor_capabilities_from_sdk_model(&model(&gpt()))),
            GPT_CAPABILITIES
        );
    }

    #[test]
    fn discovered_models_trim_dedupe_and_skip_empty() {
        let models = [
            model(&gpt()),
            model(&json!({"id": "gpt-5.5", "displayName": "dup"})),
            model(&json!({"id": " ", "displayName": "x"})),
            model(&json!({"id": "auto", "displayName": "Auto"})),
            model(&json!({"id": "y", "displayName": "  "})),
        ];
        let discovered = build_cursor_discovered_models_from_sdk(&models);
        assert_eq!(discovered.len(), 2);
        assert_eq!(
            json_string(&discovered[0]),
            format!(
                r#"{{"slug":"gpt-5.5","name":"GPT-5.5","aliases":["gpt5","g"],"isCustom":false,"capabilities":{GPT_CAPABILITIES}}}"#
            )
        );
        assert_eq!(
            json_string(&discovered[1]),
            r#"{"slug":"auto","name":"Auto","isCustom":false,"capabilities":{"optionDescriptors":[]}}"#
        );
    }

    #[test]
    fn boolean_default_outside_true_false_is_omitted() {
        let value = json!({
            "id": "b",
            "displayName": "B",
            "parameters": [{"id": "fast", "values": [{"value": "true"}, {"value": "false"}]}],
            "variants": [{"displayName": "d", "isDefault": true, "params": [{"id": "fast", "value": "yes"}]}]
        });
        assert_eq!(
            json_string(&build_cursor_capabilities_from_sdk_model(&model(&value))),
            r#"{"optionDescriptors":[{"id":"fastMode","label":"Fastmode","type":"boolean"}]}"#
        );
    }

    #[test]
    fn context_window_tokens_from_selection_and_descriptor() {
        let models = build_cursor_discovered_models_from_sdk(&[model(&gpt())]);
        assert_eq!(
            cursor_context_window_tokens(
                &json!({"instanceId": "cursor", "model": "gpt-5.5"}),
                &models
            ),
            Some(1_000_000)
        );
        assert_eq!(
            cursor_context_window_tokens(
                &json!({"instanceId": "cursor", "model": "gpt-5.5", "options": [{"id": "contextWindow", "value": "272K"}]}),
                &models
            ),
            Some(272_000)
        );
        for value in ["1.5m", "0k"] {
            assert_eq!(
                cursor_context_window_tokens(
                    &json!({"instanceId": "cursor", "model": "x", "options": [{"id": "contextWindow", "value": value}]}),
                    &models
                ),
                None,
                "value {value}"
            );
        }
        assert_eq!(
            cursor_context_window_tokens(&json!({"instanceId": "cursor", "model": "x"}), &models),
            None
        );
    }

    const GPT2_VARIANTS: &str = r#"[
        {"displayName":"a","isMaxMode":true,"params":[{"id":"reasoning","value":"high"},{"id":"context","value":"1m"}]},
        {"displayName":"b","isMaxMode":true,"params":[{"id":"reasoning","value":"high"},{"id":"context","value":"1m"},{"id":"fast","value":"false"}]},
        {"displayName":"c","isDefault":true,"params":[{"id":"reasoning","value":"medium"},{"id":"context","value":"272k"}]}
    ]"#;

    fn gpt2() -> CursorSdkModel {
        let mut value = gpt();
        value["variants"] = serde_json::from_str(GPT2_VARIANTS).unwrap();
        model(&value)
    }

    #[test]
    fn model_selection_fills_defaults_and_maps_ids() {
        let models = build_cursor_discovered_models_from_sdk(&[model(&gpt())]);
        let sdk_models = [gpt2()];
        assert_eq!(
            json_string(&cursor_sdk_model_selection(
                &json!({"instanceId": "cursor", "model": "gpt-5.5"}),
                &models,
                &sdk_models
            )),
            r#"{"id":"gpt-5.5","params":[{"id":"reasoning","value":"medium"},{"id":"context","value":"1m"},{"id":"fast","value":"false"},{"id":"thinking","value":"true"}]}"#
        );
        assert_eq!(
            json_string(&cursor_sdk_model_selection(
                &json!({"instanceId": "cursor", "model": "gpt5", "options": [
                    {"id": "reasoning", "value": "high"},
                    {"id": "contextWindow", "value": "1m"},
                    {"id": "fastMode", "value": false}
                ]}),
                &models,
                &sdk_models
            )),
            r#"{"id":"gpt5","params":[{"id":"reasoning","value":"high"},{"id":"context","value":"1m"},{"id":"fast","value":"false"}]}"#
        );
        assert_eq!(
            json_string(&cursor_sdk_model_selection(
                &json!({"instanceId": "cursor", "model": "auto"}),
                &[],
                &[]
            )),
            r#"{"id":"default"}"#
        );
        assert_eq!(
            json_string(&cursor_sdk_model_selection(
                &json!({"instanceId": "cursor", "model": "gpt-5.5", "options": [
                    {"id": "reasoning", "value": "high"},
                    {"id": "contextWindow", "value": "1m"},
                    {"id": "thinking", "value": true}
                ]}),
                &models,
                &sdk_models
            )),
            r#"{"id":"gpt-5.5","params":[{"id":"reasoning","value":"high"},{"id":"context","value":"1m"},{"id":"thinking","value":"true"},{"id":"fast","value":"false"}]}"#
        );
    }

    fn opus() -> CursorSdkModel {
        model(&json!({
            "id": "opus",
            "displayName": "Opus",
            "aliases": ["o"],
            "parameters": [{"id": "context", "values": [{"value": "200k"}, {"value": "1m"}]}],
            "variants": [
                {"displayName": "a", "isDefault": true, "params": [{"id": "context", "value": "200k"}]},
                {"displayName": "b", "isMaxMode": true, "params": [{"id": "context", "value": "1m"}]},
                {"displayName": "c", "isMaxMode": true, "params": [{"id": " context ", "value": "1m "}, {"id": "x", "value": "y"}]}
            ]
        }))
    }

    #[test]
    fn max_mode_needs_every_matching_variant_to_be_max() {
        let opus = opus();
        let models = build_cursor_discovered_models_from_sdk(std::slice::from_ref(&opus));
        let sdk_models = [opus];
        assert_eq!(
            json_string(&cursor_sdk_model_selection(
                &json!({"instanceId": "cursor", "model": "o", "options": [{"id": "contextWindow", "value": "1m"}]}),
                &models,
                &sdk_models
            )),
            r#"{"id":"o","params":[{"id":"context","value":"1m"}],"maxMode":true}"#
        );
        assert_eq!(
            json_string(&cursor_sdk_model_selection(
                &json!({"instanceId": "cursor", "model": "opus"}),
                &models,
                &sdk_models
            )),
            r#"{"id":"opus","params":[{"id":"context","value":"200k"}]}"#
        );
    }

    #[test]
    fn rate_model_strips_prefix_and_longest_suffix() {
        let cases = [
            ("cursor-gpt-5.5-high-fast", "gpt-5.5"),
            ("gpt-5.5-thinking-xhigh", "gpt-5.5"),
            ("claude-4.6-opus-thinking", "claude-4.6-opus"),
            ("grok-4.5-fast", "xai/grok-4.5"),
            ("cursor-grok-code", "xai/grok-code"),
            ("composer-2-max-fast", "composer-2"),
            ("gpt-5-low-high", "gpt-5-low"),
            ("fast", "fast"),
            ("auto", "auto"),
            ("cursor-cursor-x", "cursor-x"),
            ("o3-medium-thinking", "o3-medium"),
        ];
        for (input, expected) in cases {
            assert_eq!(cursor_rate_model(input), expected, "input {input}");
        }
    }

    #[test]
    fn parameter_priority_and_id_mapping() {
        assert_eq!(cursor_sdk_parameter_priority("effort"), 0);
        assert_eq!(cursor_sdk_parameter_priority("context"), 1);
        assert_eq!(cursor_sdk_parameter_priority("fast"), 2);
        assert_eq!(cursor_sdk_parameter_priority("thinking"), 3);
        assert_eq!(cursor_sdk_parameter_priority("other"), 4);
        assert_eq!(cursor_sdk_parameter_id("fastMode"), "fast");
        assert_eq!(cursor_sdk_parameter_id("reasoning"), "reasoning");
        assert_eq!(cursor_sdk_provider_option_id("context"), "contextWindow");
        assert_eq!(cursor_sdk_provider_option_id("fast"), "fastMode");
        assert_eq!(cursor_sdk_provider_option_id("other"), "other");
    }
}
