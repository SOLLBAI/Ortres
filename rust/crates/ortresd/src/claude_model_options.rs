#![allow(dead_code)]

//! Model option compilation for Claude Code, ported from
//! `apps/server/src/claudeModelOptions.ts`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

pub const CLAUDE_CODE_MODEL_ALIASES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

const CLAUDE_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledClaudeModelSelection {
    pub api_model_id: String,
    pub effort: Option<String>,
    pub prompt_effort: Option<String>,
    pub settings: BTreeMap<String, bool>,
    pub pinned_alias: Option<String>,
    pub query_identity: String,
}

const BUNDLED_CLAUDE_MODEL_CATALOG_JSON: &str = r#"{"models":[{"model":{"slug":"claude-opus-5-6","name":"Claude Opus 5.6","aliases":["opus","opus-5.6","claude-opus-5.6"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{}},{"model":{"slug":"claude-sonnet-5-6","name":"Claude Sonnet 5.6","aliases":["sonnet","sonnet-5.6","claude-sonnet-5.6"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{}},{"model":{"slug":"claude-opus-5-5","name":"Claude Opus 5.5","aliases":["opus-5.5","claude-opus-5.5"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"},{"id":"fastMode","label":"Fast Mode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.280"}},{"model":{"slug":"claude-sonnet-5-5","name":"Claude Sonnet 5.5","aliases":["sonnet-5.5","claude-sonnet-5.5"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}},"runtime":{"effortMap":{"ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.284"}},{"model":{"slug":"claude-fable-5-2","name":"Claude Fable 5.2","aliases":["fable","fable-5.2","claude-fable-5.2"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"},{"id":"fastMode","label":"Fast Mode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.321"}},{"model":{"slug":"claude-fable-5-1","name":"Claude Fable 5.1","aliases":["fable-5.1","claude-fable-5.1"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.257"}},{"model":{"slug":"claude-fable-5","name":"Claude Fable 5","isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.169"}},{"model":{"slug":"claude-opus-5","name":"Claude Opus 5","aliases":["opus-5","claude-opus-5.0","claude-opus-5-0"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"},{"id":"fastMode","label":"Fast Mode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.219"}},{"model":{"slug":"claude-opus-4-8","name":"Claude Opus 4.8","aliases":["opus-4.8","claude-opus-4.8"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"},{"id":"fastMode","label":"Fast Mode","type":"boolean"}]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.154"}},{"model":{"slug":"claude-opus-4-7","name":"Claude Opus 4.7","aliases":["opus-4.7","claude-opus-4.7"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High","isDefault":true},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"fastMode","label":"Fast Mode","type":"boolean"}]}},"runtime":{"effortMap":{"xhigh":"max","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.111"}},{"model":{"slug":"claude-opus-4-6","name":"Claude Opus 4.6","aliases":["opus-4.6","claude-opus-4.6","claude-opus-4-6-20251117"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"fastMode","label":"Fast Mode","type":"boolean"},{"id":"contextWindow","label":"Context Window","type":"select","options":[{"id":"200k","label":"200k","isDefault":true},{"id":"1m","label":"1M"}]}]}},"runtime":{"effortMap":{"ultrathink":null},"modelSuffixes":{"contextWindow":{"1m":"[1m]"}},"contextWindowTokens":{"200k":200000,"1m":1000000}},"compatibility":{}},{"model":{"slug":"claude-opus-4-5","name":"Claude Opus 4.5","isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"max","label":"Max"}]},{"id":"fastMode","label":"Fast Mode","type":"boolean"}]}},"runtime":{"fixedContextWindowTokens":200000},"compatibility":{}},{"model":{"slug":"claude-sonnet-5","name":"Claude Sonnet 5","aliases":["sonnet-5","claude-sonnet-5.0","claude-sonnet-5-0"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]}]}},"runtime":{"effortMap":{"ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{}},{"model":{"slug":"claude-sonnet-4-6","name":"Claude Sonnet 4.6","aliases":["sonnet-4.6","claude-sonnet-4.6","claude-sonnet-4-6-20251117"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High","isDefault":true},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"contextWindow","label":"Context Window","type":"select","options":[{"id":"200k","label":"200k","isDefault":true},{"id":"1m","label":"1M"}]}]}},"runtime":{"effortMap":{"max":"high","ultrathink":null},"modelSuffixes":{"contextWindow":{"1m":"[1m]"}},"contextWindowTokens":{"200k":200000,"1m":1000000}},"compatibility":{}},{"model":{"slug":"claude-haiku-5-5","name":"Claude Haiku 5.5","aliases":["haiku","haiku-5.5","claude-haiku-5.5"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High"},{"id":"max","label":"Max"},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}},"runtime":{"effortMap":{"ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.293"}},{"model":{"slug":"claude-haiku-4-5","name":"Claude Haiku 4.5","aliases":["haiku-4.5","claude-haiku-4.5","claude-haiku-4-5-20251001"],"isLegacy":true,"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"thinking","label":"Thinking","type":"boolean","currentValue":true}]}},"runtime":{"fixedContextWindowTokens":200000},"compatibility":{}}]}"#;

fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(js_space)
}

pub(crate) fn bundled_claude_model_catalog() -> Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            serde_json::from_str(BUNDLED_CLAUDE_MODEL_CATALOG_JSON)
                .unwrap_or_else(|_| json!({"models": []}))
        })
        .clone()
}

fn empty_capabilities() -> Value {
    json!({"optionDescriptors": []})
}

fn raw_selection_value_by_id<'a>(selections: Option<&'a [Value]>, id: &str) -> Option<&'a Value> {
    selections?.iter().find_map(|selection| {
        if selection.get("id").and_then(Value::as_str) == Some(id) {
            selection.get("value")
        } else {
            None
        }
    })
}

fn get_model_selection_string_option_value(selection: &Value, id: &str) -> Option<String> {
    let selections = selection.get("options").and_then(Value::as_array);
    match raw_selection_value_by_id(selections.map(Vec::as_slice), id) {
        Some(Value::String(value)) => Some(value.clone()),
        _ => None,
    }
}

fn get_model_selection_boolean_option_value(selection: &Value, id: &str) -> Option<bool> {
    let selections = selection.get("options").and_then(Value::as_array);
    match raw_selection_value_by_id(selections.map(Vec::as_slice), id) {
        Some(Value::Bool(value)) => Some(*value),
        _ => None,
    }
}

fn resolve_catalog_model<'a>(catalog: &'a Value, slug_or_alias: Option<&str>) -> Option<&'a Value> {
    let trimmed = js_trim(slug_or_alias?);
    if trimmed.is_empty() {
        return None;
    }
    let models = catalog.get("models")?.as_array()?;
    if let Some(entry) = models.iter().find(|entry| {
        entry
            .get("model")
            .and_then(|model| model.get("slug"))
            .and_then(Value::as_str)
            == Some(trimmed)
    }) {
        return Some(entry);
    }
    let lowered = trimmed.to_lowercase();
    models.iter().find(|entry| {
        entry
            .get("model")
            .and_then(|model| model.get("aliases"))
            .and_then(Value::as_array)
            .is_some_and(|aliases| {
                aliases.iter().any(|alias| {
                    alias
                        .as_str()
                        .is_some_and(|alias| alias.to_lowercase() == lowered)
                })
            })
    })
}

fn resolve_claude_model_slug(catalog: &Value, slug_or_alias: &str) -> String {
    resolve_catalog_model(catalog, Some(slug_or_alias))
        .and_then(|entry| entry.get("model")?.get("slug")?.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| slug_or_alias.to_string())
}

fn get_claude_catalog_model_capabilities(catalog: &Value, model: Option<&str>) -> Value {
    resolve_catalog_model(catalog, model)
        .and_then(|entry| entry.get("model")?.get("capabilities"))
        .filter(|capabilities| !capabilities.is_null())
        .cloned()
        .unwrap_or_else(empty_capabilities)
}

fn first_default_option_id(descriptor: &Value) -> Option<String> {
    descriptor
        .get("options")
        .and_then(Value::as_array)?
        .iter()
        .find(|option| option.get("isDefault").and_then(Value::as_bool) == Some(true))
        .and_then(|option| option.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn current_value_or_default(descriptor: &Value) -> Option<String> {
    match descriptor.get("currentValue") {
        Some(Value::String(value)) => Some(value.clone()),
        _ => first_default_option_id(descriptor),
    }
}

fn resolve_descriptor_choice_value(descriptor: &Value, raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return current_value_or_default(descriptor);
    };
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return current_value_or_default(descriptor);
    }
    let options = descriptor
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if options.is_empty() {
        return Some(trimmed.to_string());
    }
    let is_prompt_injected = descriptor
        .get("promptInjectedValues")
        .and_then(Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(trimmed)));
    let is_option = options
        .iter()
        .any(|option| option.get("id").and_then(Value::as_str) == Some(trimmed));
    if is_prompt_injected && is_option {
        return first_default_option_id(descriptor);
    }
    if is_option {
        return Some(trimmed.to_string());
    }
    current_value_or_default(descriptor)
}

fn with_descriptor_current_value(descriptor: &Value, raw: Option<&Value>) -> Value {
    let mut next = descriptor.clone();
    let Some(map) = next.as_object_mut() else {
        return next;
    };
    match descriptor.get("type").and_then(Value::as_str) {
        Some("boolean") => {
            if let Some(Value::Bool(value)) = raw {
                map.insert("currentValue".to_string(), Value::Bool(*value));
            }
        }
        Some("select") => {
            let current_value = match raw {
                Some(Value::String(value)) => {
                    resolve_descriptor_choice_value(descriptor, Some(value))
                }
                _ => resolve_descriptor_choice_value(
                    descriptor,
                    descriptor.get("currentValue").and_then(Value::as_str),
                ),
            };
            match current_value.filter(|value| !value.is_empty()) {
                Some(value) => {
                    map.insert("currentValue".to_string(), Value::String(value));
                }
                None => {
                    map.remove("currentValue");
                }
            }
        }
        _ => {}
    }
    next
}

fn with_legacy_ultracode_effort(descriptors: &[Value], selections: Option<&[Value]>) -> Vec<Value> {
    let mut effective: Vec<Value> = selections.unwrap_or(&[]).to_vec();
    let has_ultracode_toggle = descriptors.iter().any(|descriptor| {
        descriptor.get("id").and_then(Value::as_str) == Some("ultracode")
            && descriptor.get("type").and_then(Value::as_str) == Some("boolean")
    });
    if !has_ultracode_toggle
        || raw_selection_value_by_id(Some(&effective), "effort")
            != Some(&Value::String("ultracode".to_string()))
    {
        return effective;
    }
    for selection in &mut effective {
        if selection.get("id").and_then(Value::as_str) == Some("effort")
            && selection.get("value").and_then(Value::as_str) == Some("ultracode")
            && let Some(map) = selection.as_object_mut()
        {
            map.insert("value".to_string(), Value::String("xhigh".to_string()));
        }
    }
    if raw_selection_value_by_id(Some(&effective), "ultracode").is_none() {
        effective.push(json!({"id": "ultracode", "value": true}));
    }
    effective
}

fn get_provider_option_descriptors(
    capabilities: &Value,
    selections: Option<&[Value]>,
) -> Vec<Value> {
    let base: Vec<Value> = capabilities
        .get("optionDescriptors")
        .and_then(Value::as_array)
        .map(|descriptors| {
            descriptors
                .iter()
                .filter(|descriptor| descriptor.is_object())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let effective = with_legacy_ultracode_effort(&base, selections);
    base.iter()
        .map(|descriptor| {
            let id = descriptor.get("id").and_then(Value::as_str).unwrap_or("");
            let selected = raw_selection_value_by_id(Some(&effective), id).cloned();
            let raw = match selected {
                Some(Value::Null) | None => descriptor
                    .get("currentValue")
                    .filter(|value| !value.is_null())
                    .cloned(),
                Some(value) => Some(value),
            };
            with_descriptor_current_value(descriptor, raw.as_ref())
        })
        .collect()
}

fn get_provider_option_current_value(descriptor: &Value) -> Option<Value> {
    match descriptor.get("type").and_then(Value::as_str)? {
        "boolean" => descriptor
            .get("currentValue")
            .filter(|value| !value.is_null())
            .cloned(),
        "select" => {
            if let Some(Value::String(value)) = descriptor.get("currentValue")
                && !value.is_empty()
            {
                return Some(Value::String(value.clone()));
            }
            first_default_option_id(descriptor).map(Value::String)
        }
        _ => None,
    }
}

fn resolve_prompt_injected_effort(
    capabilities: &Value,
    raw_effort: Option<&str>,
) -> Option<String> {
    let trimmed = js_trim(raw_effort?);
    if trimmed.is_empty() {
        return None;
    }
    let descriptors = get_provider_option_descriptors(capabilities, None);
    for descriptor in descriptors {
        if descriptor.get("type").and_then(Value::as_str) != Some("select") {
            continue;
        }
        if descriptor
            .get("promptInjectedValues")
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(trimmed)))
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn resolve_claude_catalog_effort(
    catalog: &Value,
    model: Option<&str>,
    raw: Option<&str>,
) -> Option<String> {
    if resolve_catalog_model(catalog, model).is_none() {
        let effort = js_trim(raw?);
        return (!effort.is_empty() && CLAUDE_EFFORT_LEVELS.contains(&effort))
            .then(|| effort.to_string());
    }
    let capabilities = get_claude_catalog_model_capabilities(catalog, model);
    let selections = raw
        .filter(|value| !value.is_empty())
        .map(|value| vec![json!({"id": "effort", "value": value})]);
    let descriptors = get_provider_option_descriptors(&capabilities, selections.as_deref());
    let descriptor = descriptors
        .iter()
        .find(|descriptor| descriptor.get("id").and_then(Value::as_str) == Some("effort"))?;
    match get_provider_option_current_value(descriptor) {
        Some(Value::String(value)) => Some(value),
        _ => None,
    }
}

fn normalize_claude_catalog_effort(
    catalog: &Value,
    effort: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    let effort = effort?;
    if effort.is_empty() {
        return None;
    }
    let Some(entry) = resolve_catalog_model(catalog, model) else {
        return Some(effort.to_string());
    };
    let Some(effort_map) = entry
        .get("runtime")
        .and_then(|runtime| runtime.get("effortMap"))
        .and_then(Value::as_object)
    else {
        return Some(effort.to_string());
    };
    let Some(mapped) = effort_map.get(effort) else {
        return Some(effort.to_string());
    };
    match mapped {
        Value::String(value) => Some(value.clone()),
        _ => None,
    }
}

fn resolve_claude_catalog_api_model_id(catalog: &Value, selection: &Value) -> String {
    let model = selection.get("model").and_then(Value::as_str).unwrap_or("");
    let entry = resolve_catalog_model(catalog, Some(model));
    let slug = entry
        .and_then(|entry| entry.get("apiModel"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            entry
                .and_then(|entry| entry.get("model")?.get("slug")?.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| model.to_string());
    let capabilities = entry
        .and_then(|entry| entry.get("model")?.get("capabilities"))
        .filter(|capabilities| !capabilities.is_null())
        .cloned()
        .unwrap_or_else(empty_capabilities);
    let selections = selection.get("options").and_then(Value::as_array);
    let descriptors = get_provider_option_descriptors(&capabilities, selections.map(Vec::as_slice));
    if let Some(entry) = entry
        && let Some(suffixes) = entry
            .get("runtime")
            .and_then(|runtime| runtime.get("modelSuffixes"))
            .and_then(Value::as_object)
    {
        for (option_id, option_suffixes) in suffixes {
            let descriptor = descriptors.iter().find(|descriptor| {
                descriptor.get("id").and_then(Value::as_str) == Some(option_id.as_str())
            });
            let value = descriptor.and_then(get_provider_option_current_value);
            if let Some(Value::String(value)) = value
                && let Some(Value::String(suffix)) = option_suffixes.get(&value)
                && !suffix.is_empty()
            {
                return format!("{slug}{suffix}");
            }
        }
    }
    slug
}

pub fn compile_claude_model_selection(
    selection: &Value,
    catalog: Option<&Value>,
) -> CompiledClaudeModelSelection {
    let bundled;
    let catalog = match catalog {
        Some(catalog) => catalog,
        None => {
            bundled = bundled_claude_model_catalog();
            &bundled
        }
    };
    let model = selection.get("model").and_then(Value::as_str);
    let capabilities = get_claude_catalog_model_capabilities(catalog, model);
    let options = selection.get("options").and_then(Value::as_array);
    let descriptors = get_provider_option_descriptors(&capabilities, options.map(Vec::as_slice));
    let supports_boolean = |id: &str| {
        descriptors.iter().any(|descriptor| {
            descriptor.get("type").and_then(Value::as_str) == Some("boolean")
                && descriptor.get("id").and_then(Value::as_str) == Some(id)
        })
    };
    let raw_effort = get_model_selection_string_option_value(selection, "effort");
    let resolved_effort = resolve_claude_catalog_effort(catalog, model, raw_effort.as_deref());
    let effort = normalize_claude_catalog_effort(catalog, resolved_effort.as_deref(), model);
    let fast_mode = supports_boolean("fastMode")
        .then(|| get_model_selection_boolean_option_value(selection, "fastMode").unwrap_or(false));
    let in_catalog = resolve_catalog_model(catalog, model).is_some();
    let thinking = if !in_catalog || supports_boolean("thinking") {
        get_model_selection_boolean_option_value(selection, "thinking")
    } else {
        None
    };
    let ultracode = descriptors
        .iter()
        .find(|descriptor| descriptor.get("id").and_then(Value::as_str) == Some("ultracode"))
        .and_then(|descriptor| descriptor.get("currentValue"))
        .and_then(Value::as_bool);
    let mut settings = BTreeMap::new();
    if let Some(value) = thinking {
        settings.insert("alwaysThinkingEnabled".to_string(), value);
    }
    if let Some(value) = fast_mode {
        settings.insert("fastMode".to_string(), value);
    }
    if let Some(value) = ultracode {
        settings.insert("ultracode".to_string(), value);
    }
    let api_model_id = resolve_claude_catalog_api_model_id(catalog, selection);
    let prompt_effort = resolve_prompt_injected_effort(&capabilities, raw_effort.as_deref());
    let pinned_alias = (CLAUDE_CODE_MODEL_ALIASES.contains(&api_model_id.as_str())
        && resolve_claude_model_slug(catalog, model.unwrap_or("")) == api_model_id)
        .then(|| api_model_id.clone());
    let mut identity = Map::new();
    identity.insert(
        "apiModelId".to_string(),
        Value::String(api_model_id.clone()),
    );
    identity.insert(
        "effort".to_string(),
        effort
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null),
    );
    let mut settings_json = Map::new();
    if let Some(value) = thinking {
        settings_json.insert("alwaysThinkingEnabled".to_string(), Value::Bool(value));
    }
    if let Some(value) = fast_mode {
        settings_json.insert("fastMode".to_string(), Value::Bool(value));
    }
    if let Some(value) = ultracode {
        settings_json.insert("ultracode".to_string(), Value::Bool(value));
    }
    identity.insert("settings".to_string(), Value::Object(settings_json));
    identity.insert(
        "pinnedAlias".to_string(),
        pinned_alias
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null),
    );
    let query_identity = serde_json::to_string(&Value::Object(identity)).unwrap_or_default();
    CompiledClaudeModelSelection {
        api_model_id,
        effort,
        prompt_effort,
        settings,
        pinned_alias,
        query_identity,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn selection(model: &str, options: &[(&str, Value)]) -> Value {
        let options: Vec<Value> = options
            .iter()
            .map(|(id, value)| json!({"id": id, "value": value}))
            .collect();
        json!({
            "instanceId": "claude_test",
            "model": model,
            "options": options
        })
    }

    fn custom_model(slug: &str, choices: &[&str]) -> Value {
        let options: Vec<Value> = choices
            .iter()
            .map(|id| {
                json!({
                    "id": id,
                    "label": id,
                    "isDefault": *id == "ultracode"
                })
            })
            .collect();
        json!({
            "slug": slug,
            "name": slug,
            "capabilities": {
                "optionDescriptors": [{
                    "id": "effort",
                    "label": "Reasoning",
                    "type": "select",
                    "currentValue": "ultracode",
                    "options": options
                }]
            }
        })
    }

    fn with_ultracode_toggle(capabilities: &Value) -> Value {
        let descriptors = capabilities
            .get("optionDescriptors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(effort_index) = descriptors.iter().position(|descriptor| {
            descriptor.get("id").and_then(Value::as_str) == Some("effort")
                && descriptor.get("type").and_then(Value::as_str) == Some("select")
                && descriptor
                    .get("options")
                    .and_then(Value::as_array)
                    .is_some_and(|options| {
                        options.iter().any(|option| {
                            option.get("id").and_then(Value::as_str) == Some("ultracode")
                        })
                    })
        }) else {
            return capabilities.clone();
        };
        let effort = descriptors[effort_index].clone();
        let options = effort
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let ultracode_by_default =
            effort
                .get("currentValue")
                .and_then(Value::as_str)
                .or_else(|| {
                    options
                        .iter()
                        .find(|option| {
                            option.get("isDefault").and_then(Value::as_bool) == Some(true)
                        })
                        .and_then(|option| option.get("id"))
                        .and_then(Value::as_str)
                })
                == Some("ultracode");
        let has_xhigh = options
            .iter()
            .any(|option| option.get("id").and_then(Value::as_str) == Some("xhigh"));
        let mut next_options = Vec::new();
        for option in &options {
            let id = option.get("id").and_then(Value::as_str).unwrap_or("");
            let is_default = option.get("isDefault").and_then(Value::as_bool) == Some(true);
            if id == "ultracode" {
                if has_xhigh {
                    continue;
                }
                let mut replacement = json!({"id": "xhigh", "label": "Extra High"});
                if is_default {
                    replacement
                        .as_object_mut()
                        .unwrap()
                        .insert("isDefault".to_string(), Value::Bool(true));
                }
                next_options.push(replacement);
            } else if ultracode_by_default && id == "xhigh" {
                let mut option = option.clone();
                option
                    .as_object_mut()
                    .unwrap()
                    .insert("isDefault".to_string(), Value::Bool(true));
                next_options.push(option);
            } else {
                let mut option = option.clone();
                if let Some(map) = option.as_object_mut() {
                    map.remove("isDefault");
                    if is_default && !ultracode_by_default {
                        map.insert("isDefault".to_string(), Value::Bool(true));
                    }
                }
                next_options.push(option);
            }
        }
        let mut new_effort = effort.clone();
        if new_effort.get("currentValue").and_then(Value::as_str) == Some("ultracode")
            && let Some(map) = new_effort.as_object_mut()
        {
            map.insert(
                "currentValue".to_string(),
                Value::String("xhigh".to_string()),
            );
        }
        new_effort
            .as_object_mut()
            .unwrap()
            .insert("options".to_string(), Value::Array(next_options));
        let mut toggle = json!({"id": "ultracode", "label": "Ultracode", "type": "boolean"});
        if ultracode_by_default {
            toggle
                .as_object_mut()
                .unwrap()
                .insert("currentValue".to_string(), Value::Bool(true));
        }
        let mut next_descriptors = Vec::new();
        for (index, descriptor) in descriptors.into_iter().enumerate() {
            if index == effort_index {
                next_descriptors.push(new_effort.clone());
                next_descriptors.push(toggle.clone());
            } else {
                next_descriptors.push(descriptor);
            }
        }
        let mut next = capabilities.clone();
        next.as_object_mut().unwrap().insert(
            "optionDescriptors".to_string(),
            Value::Array(next_descriptors),
        );
        next
    }

    fn scope_claude_model_catalog(catalog: &Value, custom_models: &Value) -> Value {
        let entries = custom_models.as_array().cloned().unwrap_or_default();
        if entries.is_empty() {
            return catalog.clone();
        }
        let custom_aliases: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.get("slug").and_then(Value::as_str))
            .map(|slug| slug.to_lowercase())
            .collect();
        let mut built_in_models = Vec::new();
        for entry in catalog
            .get("models")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let mut entry = entry;
            if let Some(aliases) = entry
                .get("model")
                .and_then(|model| model.get("aliases"))
                .and_then(Value::as_array)
                .cloned()
                && aliases.iter().any(|alias| {
                    alias
                        .as_str()
                        .is_some_and(|alias| custom_aliases.contains(&alias.to_lowercase()))
                })
            {
                let filtered: Vec<Value> = aliases
                    .into_iter()
                    .filter(|alias| {
                        !alias
                            .as_str()
                            .is_some_and(|alias| custom_aliases.contains(&alias.to_lowercase()))
                    })
                    .collect();
                entry
                    .get_mut("model")
                    .and_then(Value::as_object_mut)
                    .unwrap()
                    .insert("aliases".to_string(), Value::Array(filtered));
            }
            built_in_models.push(entry);
        }
        let built_in_slugs: Vec<String> = built_in_models
            .iter()
            .filter_map(|entry| {
                entry
                    .get("model")
                    .and_then(|model| model.get("slug"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        let mut models = built_in_models;
        for entry in entries {
            let Some(slug) = entry.get("slug").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = entry.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(capabilities) = entry.get("capabilities").filter(|value| !value.is_null())
            else {
                continue;
            };
            if built_in_slugs.iter().any(|built_in| built_in == slug) {
                continue;
            }
            models.push(json!({
                "model": {
                    "slug": slug,
                    "name": name,
                    "isCustom": true,
                    "capabilities": with_ultracode_toggle(capabilities)
                },
                "runtime": {},
                "compatibility": {}
            }));
        }
        json!({"models": models})
    }

    #[test]
    fn defaults_opus_4_6_to_the_200k_context_window() {
        let result = compile_claude_model_selection(&selection("claude-opus-4-6", &[]), None);
        assert_eq!(result.api_model_id, "claude-opus-4-6");
        let explicit = compile_claude_model_selection(
            &selection("claude-opus-4-6", &[("contextWindow", json!("1m"))]),
            None,
        );
        assert_eq!(explicit.api_model_id, "claude-opus-4-6[1m]");
    }

    #[test]
    fn resolves_opus_and_sonnet_aliases_and_keeps_older_models() {
        let catalog = bundled_claude_model_catalog();
        for (alias, slug) in [
            ("opus", "claude-opus-5-6"),
            ("sonnet", "claude-sonnet-5-6"),
            ("claude-opus-5-6", "claude-opus-5-6"),
            ("claude-sonnet-5-6", "claude-sonnet-5-6"),
        ] {
            let compiled = compile_claude_model_selection(&selection(alias, &[]), Some(&catalog));
            assert_eq!(compiled.api_model_id, slug, "{alias}");
        }
        let opus = compile_claude_model_selection(
            &selection("claude-opus-5-6", &[("effort", json!("medium"))]),
            Some(&catalog),
        );
        assert_eq!(opus.api_model_id, "claude-opus-5-6");
        assert_eq!(opus.effort.as_deref(), Some("medium"));
        let older = compile_claude_model_selection(
            &selection("claude-opus-5-5", &[("effort", json!("medium"))]),
            Some(&catalog),
        );
        assert_eq!(older.api_model_id, "claude-opus-5-5");
        let older_sonnet =
            compile_claude_model_selection(&selection("claude-sonnet-5-5", &[]), Some(&catalog));
        assert_eq!(older_sonnet.api_model_id, "claude-sonnet-5-5");
    }

    #[test]
    fn compiles_context_effort_and_settings_together() {
        let result = compile_claude_model_selection(
            &selection(
                "claude-opus-4-6",
                &[
                    ("contextWindow", json!("1m")),
                    ("effort", json!("max")),
                    ("fastMode", json!(true)),
                ],
            ),
            None,
        );
        assert_eq!(result.api_model_id, "claude-opus-4-6[1m]");
        assert_eq!(result.effort.as_deref(), Some("max"));
        assert_eq!(result.settings.get("fastMode"), Some(&true));
    }

    #[test]
    fn runs_ultracode_at_chosen_effort_and_reads_old_ultracode_effort_as_xhigh() {
        let chosen = compile_claude_model_selection(
            &selection(
                "claude-opus-5-5",
                &[("effort", json!("high")), ("ultracode", json!(true))],
            ),
            None,
        );
        assert_eq!(chosen.effort.as_deref(), Some("high"));
        assert_eq!(chosen.settings.get("ultracode"), Some(&true));

        let legacy = compile_claude_model_selection(
            &selection("claude-opus-5-5", &[("effort", json!("ultracode"))]),
            None,
        );
        assert_eq!(legacy.effort.as_deref(), Some("xhigh"));
        assert_eq!(legacy.settings.get("ultracode"), Some(&true));

        let legacy_off = compile_claude_model_selection(
            &selection(
                "claude-opus-5-5",
                &[("effort", json!("ultracode")), ("ultracode", json!(false))],
            ),
            None,
        );
        assert_eq!(legacy_off.effort.as_deref(), Some("xhigh"));
        assert_eq!(legacy_off.settings.get("ultracode"), Some(&false));

        let high = compile_claude_model_selection(
            &selection("claude-opus-5-5", &[("effort", json!("high"))]),
            None,
        );
        assert!(!high.settings.contains_key("ultracode"));
    }

    #[test]
    fn keeps_old_ultracode_defaults_and_selections_at_extra_high_on_custom_models() {
        let catalog = scope_claude_model_catalog(
            &bundled_claude_model_catalog(),
            &json!([
                custom_model("claude-custom-tuned", &["high", "xhigh", "ultracode"]),
                custom_model("claude-custom-no-xhigh", &["high", "ultracode"]),
            ]),
        );
        for model in ["claude-custom-tuned", "claude-custom-no-xhigh"] {
            let default = compile_claude_model_selection(&selection(model, &[]), Some(&catalog));
            assert_eq!(default.effort.as_deref(), Some("xhigh"));
            assert_eq!(default.settings.get("ultracode"), Some(&true));

            let explicit = compile_claude_model_selection(
                &selection(model, &[("effort", json!("ultracode"))]),
                Some(&catalog),
            );
            assert_eq!(explicit.effort.as_deref(), Some("xhigh"));
            assert_eq!(explicit.settings.get("ultracode"), Some(&true));
        }
    }

    #[test]
    fn uses_model_default_sdk_effort_alongside_prompt_injected_effort() {
        let result = compile_claude_model_selection(
            &selection("claude-sonnet-4-6", &[("effort", json!("ultrathink"))]),
            None,
        );
        assert_eq!(result.effort.as_deref(), Some("high"));
        assert_eq!(result.prompt_effort.as_deref(), Some("ultrathink"));
    }

    #[test]
    fn ignores_thinking_for_catalog_models_without_a_thinking_option() {
        let result = compile_claude_model_selection(
            &selection("claude-opus-5-5", &[("thinking", json!(false))]),
            None,
        );
        assert!(!result.settings.contains_key("alwaysThinkingEnabled"));
    }

    #[test]
    fn keeps_explicit_effort_and_thinking_outside_the_local_catalog() {
        for model in ["gateway-route", "gateway-route[1m]"] {
            for thinking in [true, false] {
                let result = compile_claude_model_selection(
                    &selection(
                        model,
                        &[("effort", json!("max")), ("thinking", json!(thinking))],
                    ),
                    None,
                );
                assert_eq!(result.api_model_id, model);
                assert_eq!(result.effort.as_deref(), Some("max"));
                assert_eq!(
                    result.settings.get("alwaysThinkingEnabled"),
                    Some(&thinking)
                );
            }
            let unconfigured = compile_claude_model_selection(&selection(model, &[]), None);
            assert_eq!(unconfigured.effort, None);
            assert!(unconfigured.settings.is_empty());
        }
    }
}
