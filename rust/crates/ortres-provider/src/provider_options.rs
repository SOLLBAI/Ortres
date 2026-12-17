//! Provider option descriptors and selections, ported from the types in
//! `packages/contracts/src/model.ts` / `modelSelection.ts` and the helpers in
//! `packages/shared/src/model.ts`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub const DEFAULT_VARIANT_CHOICE_ID: &str = "t3:default";

/// `ProviderOptionChoice`. Fields in contract order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOptionChoice {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SelectType {
    #[serde(rename = "select")]
    Select,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BooleanType {
    #[serde(rename = "boolean")]
    Boolean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OptionRole {
    #[serde(rename = "reasoning")]
    Reasoning,
}

/// `SelectProviderOptionDescriptor`. `type` sits between `description` and `options`, as in
/// the contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectProviderOptionDescriptor {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub kind: SelectType,
    pub options: Vec<ProviderOptionChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_injected_values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<OptionRole>,
}

/// `BooleanProviderOptionDescriptor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BooleanProviderOptionDescriptor {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub kind: BooleanType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<bool>,
}

/// `ProviderOptionDescriptor`. Untagged so the `type` key keeps its contract position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderOptionDescriptor {
    Select(SelectProviderOptionDescriptor),
    Boolean(BooleanProviderOptionDescriptor),
}

impl ProviderOptionDescriptor {
    pub fn id(&self) -> &str {
        match self {
            ProviderOptionDescriptor::Select(descriptor) => &descriptor.id,
            ProviderOptionDescriptor::Boolean(descriptor) => &descriptor.id,
        }
    }
}

/// `ProviderOptionSelectionValue`: a string or a boolean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OptionValue {
    Bool(bool),
    String(String),
}

/// `ProviderOptionSelection`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOptionSelection {
    pub id: String,
    pub value: OptionValue,
}

/// `ModelCapabilities`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_descriptors: Option<Vec<ProviderOptionDescriptor>>,
}

/// `ModelSelection` as encoded on the wire (`instanceId`, `model`, `options?`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ProviderOptionSelection>>,
}

fn is_js_trim_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// JavaScript `trim()`.
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim_char)
}

/// `trimOrNull`.
fn trim_or_null(s: Option<&str>) -> Option<&str> {
    let trimmed = js_trim(s?);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn get_raw_selection_value_by_id(
    selections: Option<&[ProviderOptionSelection]>,
    id: &str,
) -> Option<OptionValue> {
    selections?
        .iter()
        .find(|candidate| candidate.id == id)
        .map(|selection| selection.value.clone())
}

/// `getModelSelectionStringOptionValue`.
pub fn get_model_selection_string_option_value(
    selection: Option<&ModelSelection>,
    id: &str,
) -> Option<String> {
    match get_raw_selection_value_by_id(selection.and_then(|s| s.options.as_deref()), id) {
        Some(OptionValue::String(value)) => Some(value),
        _ => None,
    }
}

/// `getModelSelectionBooleanOptionValue`.
pub fn get_model_selection_boolean_option_value(
    selection: Option<&ModelSelection>,
    id: &str,
) -> Option<bool> {
    match get_raw_selection_value_by_id(selection.and_then(|s| s.options.as_deref()), id) {
        Some(OptionValue::Bool(value)) => Some(value),
        _ => None,
    }
}

/// `None` in = `null`/`undefined` in; `None` out = `undefined` out.
pub fn with_implicit_fast_mode_default(
    caps: &ModelCapabilities,
    options: Option<&[ProviderOptionSelection]>,
) -> Option<Vec<ProviderOptionSelection>> {
    let has_explicit_fast_mode = options.is_some_and(|selections| {
        selections
            .iter()
            .any(|selection| selection.id == "fastMode")
    });
    if has_explicit_fast_mode {
        return options.map(|selections| selections.to_vec());
    }
    let has_fast_mode_descriptor = caps.option_descriptors.as_deref().is_some_and(|descriptors| {
        descriptors.iter().any(|descriptor| {
            matches!(descriptor, ProviderOptionDescriptor::Boolean(boolean) if boolean.id == "fastMode")
        })
    });
    if !has_fast_mode_descriptor {
        return options.map(|selections| selections.to_vec());
    }
    let mut next = options
        .map(|selections| selections.to_vec())
        .unwrap_or_default();
    next.push(ProviderOptionSelection {
        id: "fastMode".to_string(),
        value: OptionValue::Bool(false),
    });
    Some(next)
}

fn first_default_option_id(descriptor: &SelectProviderOptionDescriptor) -> Option<String> {
    descriptor
        .options
        .iter()
        .find(|option| option.is_default == Some(true))
        .map(|option| option.id.clone())
}

/// `resolveDescriptorChoiceValue`.
fn resolve_descriptor_choice_value(
    descriptor: &SelectProviderOptionDescriptor,
    raw: Option<&str>,
) -> Option<String> {
    let Some(trimmed) = trim_or_null(raw) else {
        return descriptor
            .current_value
            .clone()
            .or_else(|| first_default_option_id(descriptor));
    };
    if descriptor.options.is_empty() {
        return Some(trimmed.to_string());
    }
    let is_prompt_injected = descriptor
        .prompt_injected_values
        .as_ref()
        .is_some_and(|values| values.iter().any(|value| value == trimmed));
    let is_option = descriptor.options.iter().any(|option| option.id == trimmed);
    if is_prompt_injected && is_option {
        return first_default_option_id(descriptor);
    }
    if is_option {
        return Some(trimmed.to_string());
    }
    descriptor
        .current_value
        .clone()
        .or_else(|| first_default_option_id(descriptor))
}

fn descriptor_own_current_value(descriptor: &ProviderOptionDescriptor) -> Option<OptionValue> {
    match descriptor {
        ProviderOptionDescriptor::Select(select) => {
            select.current_value.clone().map(OptionValue::String)
        }
        ProviderOptionDescriptor::Boolean(boolean) => boolean.current_value.map(OptionValue::Bool),
    }
}

/// `withDescriptorCurrentValue`.
fn with_descriptor_current_value(
    descriptor: &ProviderOptionDescriptor,
    raw_current_value: Option<&OptionValue>,
) -> ProviderOptionDescriptor {
    match descriptor {
        ProviderOptionDescriptor::Boolean(boolean) => {
            let mut next = boolean.clone();
            if let Some(OptionValue::Bool(value)) = raw_current_value {
                next.current_value = Some(*value);
            }
            ProviderOptionDescriptor::Boolean(next)
        }
        ProviderOptionDescriptor::Select(select) => {
            let current_value = match raw_current_value {
                Some(OptionValue::String(value)) => {
                    resolve_descriptor_choice_value(select, Some(value))
                }
                _ => resolve_descriptor_choice_value(select, select.current_value.as_deref()),
            };
            let mut next = select.clone();
            next.current_value = current_value.filter(|value| !value.is_empty());
            ProviderOptionDescriptor::Select(next)
        }
    }
}

/// `withLegacyUltracodeEffort`. Returns the selections to use (a clone of `selections` when
/// nothing changes).
pub fn with_legacy_ultracode_effort(
    descriptors: Option<&[ProviderOptionDescriptor]>,
    selections: Option<&[ProviderOptionSelection]>,
) -> Option<Vec<ProviderOptionSelection>> {
    let raw_effort = get_raw_selection_value_by_id(selections, "effort");
    let is_legacy_ultracode =
        matches!(&raw_effort, Some(OptionValue::String(value)) if value == "ultracode");
    let has_ultracode_toggle = descriptors.is_some_and(|descriptors| {
        descriptors.iter().any(|descriptor| {
            descriptor.id() == "ultracode"
                && matches!(descriptor, ProviderOptionDescriptor::Boolean(_))
        })
    });
    if !is_legacy_ultracode || !has_ultracode_toggle {
        return selections.map(|selections| selections.to_vec());
    }
    let mut next: Vec<ProviderOptionSelection> = selections
        .unwrap_or(&[])
        .iter()
        .map(|selection| {
            if selection.id == "effort"
                && matches!(&selection.value, OptionValue::String(value) if value == "ultracode")
            {
                ProviderOptionSelection {
                    id: "effort".to_string(),
                    value: OptionValue::String("xhigh".to_string()),
                }
            } else {
                selection.clone()
            }
        })
        .collect();
    if get_raw_selection_value_by_id(selections, "ultracode").is_none() {
        next.push(ProviderOptionSelection {
            id: "ultracode".to_string(),
            value: OptionValue::Bool(true),
        });
    }
    Some(next)
}

/// `getProviderOptionDescriptors`.
pub fn get_provider_option_descriptors(
    caps: &ModelCapabilities,
    selections: Option<&[ProviderOptionSelection]>,
) -> Vec<ProviderOptionDescriptor> {
    let base_descriptors = caps.option_descriptors.clone().unwrap_or_default();
    let effective_selections = with_legacy_ultracode_effort(Some(&base_descriptors), selections);
    base_descriptors
        .iter()
        .map(|descriptor| {
            let raw =
                get_raw_selection_value_by_id(effective_selections.as_deref(), descriptor.id())
                    .or_else(|| descriptor_own_current_value(descriptor));
            with_descriptor_current_value(descriptor, raw.as_ref())
        })
        .collect()
}

/// `getReportedOptionValue`.
fn get_reported_option_value(
    id: &str,
    selection: Option<&ModelSelection>,
    reported_selection: Option<&ModelSelection>,
) -> Option<OptionValue> {
    let (selection, reported_selection) = (selection?, reported_selection?);
    if selection.instance_id != reported_selection.instance_id
        || selection.model != reported_selection.model
    {
        return None;
    }
    if selection
        .options
        .as_deref()
        .is_some_and(|options| options.iter().any(|option| option.id == id))
    {
        return None;
    }
    get_raw_selection_value_by_id(reported_selection.options.as_deref(), id)
}

/// `getProviderOptionStatedValue`.
pub fn get_provider_option_stated_value(
    id: &str,
    selection: Option<&ModelSelection>,
    reported: Option<&ModelSelection>,
) -> Option<OptionValue> {
    get_raw_selection_value_by_id(selection.and_then(|s| s.options.as_deref()), id)
        .or_else(|| get_reported_option_value(id, selection, reported))
}

/// `getProviderOptionCurrentValue`.
pub fn get_provider_option_current_value(
    descriptor: Option<&ProviderOptionDescriptor>,
    selection: Option<&ModelSelection>,
    reported: Option<&ModelSelection>,
) -> Option<OptionValue> {
    let descriptor = descriptor?;
    let id = descriptor.id();
    let has_explicit_option = selection
        .and_then(|s| s.options.as_deref())
        .is_some_and(|options| options.iter().any(|option| option.id == id));
    // Reported values are display-only; callers that build dispatch options omit this context.
    if let Some(reported_value) = get_reported_option_value(id, selection, reported) {
        return Some(reported_value);
    }
    // Without an explicit variant none is sent, which is exactly the catalog's Default choice.
    if let ProviderOptionDescriptor::Select(select) = descriptor
        && id == "variant"
        && selection.is_some()
        && !has_explicit_option
        && select
            .options
            .iter()
            .any(|option| option.id == DEFAULT_VARIANT_CHOICE_ID)
    {
        return Some(OptionValue::String(DEFAULT_VARIANT_CHOICE_ID.to_string()));
    }
    if id == "variant" && selection.is_some() && !has_explicit_option {
        return None;
    }
    match descriptor {
        ProviderOptionDescriptor::Boolean(boolean) => boolean.current_value.map(OptionValue::Bool),
        ProviderOptionDescriptor::Select(select) => {
            if let Some(current_value) = &select.current_value
                && !current_value.is_empty()
            {
                return Some(OptionValue::String(current_value.clone()));
            }
            select
                .options
                .iter()
                .find(|option| option.is_default == Some(true))
                .map(|option| OptionValue::String(option.id.clone()))
        }
    }
}

/// `getProviderOptionCurrentLabel`.
pub fn get_provider_option_current_label(
    descriptor: Option<&ProviderOptionDescriptor>,
    selection: Option<&ModelSelection>,
    reported: Option<&ModelSelection>,
) -> Option<String> {
    let descriptor = descriptor?;
    match descriptor {
        ProviderOptionDescriptor::Boolean(boolean) => boolean
            .current_value
            .map(|value| if value { "On" } else { "Off" }.to_string()),
        ProviderOptionDescriptor::Select(select) => {
            let current_value =
                get_provider_option_current_value(Some(descriptor), selection, reported);
            if let Some(OptionValue::String(current_value)) = &current_value
                && let Some(option) = select
                    .options
                    .iter()
                    .find(|option| &option.id == current_value)
            {
                return Some(option.label.clone());
            }
            if matches!(
                get_reported_option_value(&select.id, selection, reported),
                Some(OptionValue::String(value)) if value == "default"
            ) {
                return Some("Default".to_string());
            }
            if select.id == "variant" {
                return Some("Unknown".to_string());
            }
            None
        }
    }
}

/// `buildProviderOptionSelectionsFromDescriptors`.
pub fn build_provider_option_selections_from_descriptors(
    descriptors: Option<&[ProviderOptionDescriptor]>,
) -> Option<Vec<ProviderOptionSelection>> {
    let descriptors = descriptors?;
    if descriptors.is_empty() {
        return None;
    }
    let mut next: Vec<ProviderOptionSelection> = Vec::new();
    for descriptor in descriptors {
        if let Some(value) = get_provider_option_current_value(Some(descriptor), None, None) {
            next.push(ProviderOptionSelection {
                id: descriptor.id().to_string(),
                value,
            });
        }
    }
    if next.is_empty() { None } else { Some(next) }
}

/// `buildExplicitProviderOptionSelectionsFromDescriptors`.
pub fn build_explicit_provider_option_selections_from_descriptors(
    descriptors: Option<&[ProviderOptionDescriptor]>,
    selections: Option<&[ProviderOptionSelection]>,
) -> Option<Vec<ProviderOptionSelection>> {
    let selections = selections?;
    if selections.is_empty() {
        return None;
    }
    let explicit_ids: BTreeSet<String> =
        with_legacy_ultracode_effort(descriptors, Some(selections))?
            .into_iter()
            .map(|selection| selection.id)
            .collect();
    let normalized: Vec<ProviderOptionSelection> =
        build_provider_option_selections_from_descriptors(descriptors)?
            .into_iter()
            .filter(|selection| explicit_ids.contains(&selection.id))
            .collect();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::{from_str, to_string};

    use super::{
        ModelCapabilities, ModelSelection, ProviderOptionDescriptor, ProviderOptionSelection,
        build_explicit_provider_option_selections_from_descriptors,
        build_provider_option_selections_from_descriptors,
        get_model_selection_boolean_option_value, get_model_selection_string_option_value,
        get_provider_option_current_label, get_provider_option_current_value,
        get_provider_option_descriptors, get_provider_option_stated_value,
        with_implicit_fast_mode_default, with_legacy_ultracode_effort,
    };

    const EFFORT: &str = r#"{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"high","label":"High","isDefault":true},{"id":"ultrathink","label":"Ultrathink"}],"promptInjectedValues":["ultrathink"]}"#;
    const CTX: &str = r#"{"id":"contextWindow","label":"Context","type":"select","options":[{"id":"200k","label":"200k","isDefault":true},{"id":"1m","label":"1M"}],"currentValue":"1m"}"#;
    const FAST: &str = r#"{"id":"fastMode","label":"Fast","type":"boolean"}"#;
    const ULTRA: &str =
        r#"{"id":"ultracode","label":"Ultracode","type":"boolean","currentValue":false}"#;
    const FREE: &str = r#"{"id":"agent","label":"Agent","type":"select","options":[]}"#;
    const VARIANT: &str = r#"{"id":"variant","label":"Variant","type":"select","options":[{"id":"t3:default","label":"Default"},{"id":"fast","label":"Fast"}]}"#;
    const VARIANT2: &str = r#"{"id":"variant","label":"Variant","type":"select","options":[{"id":"fast","label":"Fast","isDefault":true}]}"#;

    fn descriptor(json: &str) -> ProviderOptionDescriptor {
        from_str(json).unwrap()
    }

    fn descriptors(json: &[&str]) -> Vec<ProviderOptionDescriptor> {
        json.iter().map(|json| descriptor(json)).collect()
    }

    fn caps(json: &[&str]) -> ModelCapabilities {
        from_str(&format!(r#"{{"optionDescriptors":[{}]}}"#, json.join(","))).unwrap()
    }

    fn selections(json: &str) -> Vec<ProviderOptionSelection> {
        from_str(json).unwrap()
    }

    fn selection(options: Option<&str>) -> ModelSelection {
        ModelSelection {
            instance_id: "claudeAgent".to_string(),
            model: "claude-opus".to_string(),
            options: options.map(selections),
        }
    }

    fn reported_other() -> ModelSelection {
        selection(Some(r#"[{"id":"effort","value":"max"}]"#))
    }

    fn current_display(descriptor: &ProviderOptionDescriptor) -> String {
        match descriptor {
            ProviderOptionDescriptor::Select(select) => select
                .current_value
                .as_ref()
                .map(|value| format!("\"{value}\""))
                .unwrap_or_else(|| "-".to_string()),
            ProviderOptionDescriptor::Boolean(boolean) => boolean
                .current_value
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_string()),
        }
    }

    fn value_json(value: &Option<super::OptionValue>) -> String {
        match value {
            None => "-".to_string(),
            Some(value) => to_string(value).unwrap(),
        }
    }

    fn option_json<T: serde::Serialize>(value: &T) -> String {
        to_string(value).unwrap()
    }

    #[test]
    fn descriptors_apply_selections_and_legacy_ultracode() {
        let caps = caps(&[EFFORT, CTX, FAST, ULTRA, FREE]);
        let rows: Vec<(Option<&str>, [&str; 5])> = vec![
            (None, ["\"high\"", "\"1m\"", "-", "false", "-"]),
            (
                Some(
                    r#"[{"id":"effort","value":"low"},{"id":"contextWindow","value":"200k"},{"id":"fastMode","value":true},{"id":"agent","value":"  plan "}]"#,
                ),
                ["\"low\"", "\"200k\"", "true", "false", "\"plan\""],
            ),
            (
                Some(
                    r#"[{"id":"effort","value":"ultrathink"},{"id":"contextWindow","value":"nope"},{"id":"fastMode","value":"yes"}]"#,
                ),
                ["\"high\"", "\"1m\"", "-", "false", "-"],
            ),
            (
                Some(r#"[{"id":"effort","value":"ultracode"}]"#),
                ["\"high\"", "\"1m\"", "-", "true", "-"],
            ),
            (
                Some(r#"[{"id":"effort","value":"ultracode"},{"id":"ultracode","value":false}]"#),
                ["\"high\"", "\"1m\"", "-", "false", "-"],
            ),
            (
                Some(r#"[{"id":"effort","value":"   "}]"#),
                ["\"high\"", "\"1m\"", "-", "false", "-"],
            ),
        ];
        for (sels, expected) in rows {
            let sels = sels.map(selections);
            let result = get_provider_option_descriptors(&caps, sels.as_deref());
            assert_eq!(result.len(), 5);
            let got: Vec<String> = result.iter().map(current_display).collect();
            assert_eq!(
                got,
                expected
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
            );
        }
        assert_eq!(
            option_json(&get_provider_option_descriptors(&caps, None)),
            r#"[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"high","label":"High","isDefault":true},{"id":"ultrathink","label":"Ultrathink"}],"currentValue":"high","promptInjectedValues":["ultrathink"]},{"id":"contextWindow","label":"Context","type":"select","options":[{"id":"200k","label":"200k","isDefault":true},{"id":"1m","label":"1M"}],"currentValue":"1m"},{"id":"fastMode","label":"Fast","type":"boolean"},{"id":"ultracode","label":"Ultracode","type":"boolean","currentValue":false},{"id":"agent","label":"Agent","type":"select","options":[]}]"#
        );
    }

    #[test]
    fn keeps_stale_current_values_and_handles_missing_capabilities() {
        let stale = caps(&[
            r#"{"id":"effort","label":"E","type":"select","options":[{"id":"a","label":"A"}],"currentValue":"zzz"}"#,
        ]);
        assert_eq!(
            option_json(&get_provider_option_descriptors(&stale, None)),
            r#"[{"id":"effort","label":"E","type":"select","options":[{"id":"a","label":"A"}],"currentValue":"zzz"}]"#
        );
        let empty = from_str::<ModelCapabilities>(r#"{}"#).unwrap();
        assert_eq!(
            option_json(&get_provider_option_descriptors(&empty, None)),
            "[]"
        );
    }

    #[test]
    fn current_value_rules() {
        let effort = descriptor(EFFORT);
        let ctx = descriptor(CTX);
        let fast = descriptor(FAST);
        let ultra = descriptor(ULTRA);
        let free = descriptor(FREE);
        let variant = descriptor(VARIANT);
        let variant2 = descriptor(VARIANT2);

        assert_eq!(
            value_json(&get_provider_option_current_value(None, None, None)),
            "-"
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&effort),
                None,
                None
            )),
            "\"high\""
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(Some(&ctx), None, None)),
            "\"1m\""
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(Some(&fast), None, None)),
            "-"
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(Some(&ultra), None, None)),
            "false"
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(Some(&free), None, None)),
            "-"
        );

        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&variant),
                Some(&selection(None)),
                None
            )),
            "\"t3:default\""
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&variant),
                Some(&selection(Some(r#"[{"id":"variant","value":"fast"}]"#))),
                None
            )),
            "-"
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&variant),
                None,
                None
            )),
            "-"
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&variant2),
                Some(&selection(None)),
                None
            )),
            "-"
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&variant2),
                None,
                None
            )),
            "\"fast\""
        );

        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&effort),
                Some(&selection(None)),
                Some(&reported_other())
            )),
            "\"max\""
        );
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&effort),
                Some(&selection(Some(r#"[{"id":"effort","value":"low"}]"#))),
                Some(&reported_other())
            )),
            "\"high\""
        );
        let other = selection(Some(r#"[{"id":"effort","value":"max"}]"#));
        let other = ModelSelection {
            instance_id: "other".to_string(),
            ..other
        };
        assert_eq!(
            value_json(&get_provider_option_current_value(
                Some(&effort),
                Some(&selection(None)),
                Some(&other)
            )),
            "\"high\""
        );
    }

    #[test]
    fn current_label_rules() {
        let effort = descriptor(EFFORT);
        let ctx = descriptor(CTX);
        let fast = descriptor(FAST);
        let ultra = descriptor(ULTRA);
        let free = descriptor(FREE);
        let variant2 = descriptor(VARIANT2);
        let fast_on =
            descriptor(r#"{"id":"fastMode","label":"Fast","type":"boolean","currentValue":true}"#);
        let label = |descriptor: Option<&ProviderOptionDescriptor>,
                     selection: Option<&ModelSelection>,
                     reported: Option<&ModelSelection>| {
            get_provider_option_current_label(descriptor, selection, reported)
                .unwrap_or_else(|| "-".to_string())
        };

        assert_eq!(label(None, None, None), "-");
        assert_eq!(label(Some(&effort), None, None), "High");
        assert_eq!(label(Some(&ctx), None, None), "1M");
        assert_eq!(label(Some(&fast), None, None), "-");
        assert_eq!(label(Some(&ultra), None, None), "Off");
        assert_eq!(label(Some(&free), None, None), "-");
        assert_eq!(label(Some(&fast_on), None, None), "On");
        assert_eq!(
            label(
                Some(&effort),
                Some(&selection(None)),
                Some(&selection(Some(r#"[{"id":"effort","value":"default"}]"#)))
            ),
            "Default"
        );
        assert_eq!(
            label(Some(&variant2), Some(&selection(None)), None),
            "Unknown"
        );
        assert_eq!(
            label(
                Some(&effort),
                Some(&selection(None)),
                Some(&reported_other())
            ),
            "-"
        );
    }

    #[test]
    fn stated_value_rules() {
        let stated =
            |id: &str, selection: Option<&ModelSelection>, reported: Option<&ModelSelection>| {
                value_json(&get_provider_option_stated_value(id, selection, reported))
            };
        assert_eq!(stated("effort", None, None), "-");
        assert_eq!(
            stated(
                "effort",
                Some(&selection(Some(r#"[{"id":"effort","value":"low"}]"#))),
                None
            ),
            "\"low\""
        );
        assert_eq!(
            stated("effort", Some(&selection(None)), Some(&reported_other())),
            "\"max\""
        );
        assert_eq!(
            stated(
                "effort",
                Some(&selection(Some(r#"[{"id":"x","value":"y"}]"#))),
                Some(&reported_other())
            ),
            "\"max\""
        );
    }

    #[test]
    fn builds_selections_from_descriptors() {
        let all = descriptors(&[EFFORT, CTX, FAST, ULTRA, FREE]);
        assert_eq!(
            option_json(&build_provider_option_selections_from_descriptors(Some(
                &all
            ))),
            r#"[{"id":"effort","value":"high"},{"id":"contextWindow","value":"1m"},{"id":"ultracode","value":false}]"#
        );
        let empty: Vec<ProviderOptionDescriptor> = Vec::new();
        assert_eq!(
            build_provider_option_selections_from_descriptors(Some(&empty)),
            None
        );
        let fast_free = descriptors(&[FAST, FREE]);
        assert_eq!(
            build_provider_option_selections_from_descriptors(Some(&fast_free)),
            None
        );
    }

    #[test]
    fn builds_explicit_selections_only_for_selected_ids() {
        let four = descriptors(&[EFFORT, CTX, FAST, ULTRA]);
        let sels = selections(r#"[{"id":"effort","value":"ultracode"}]"#);
        assert_eq!(
            option_json(&build_explicit_provider_option_selections_from_descriptors(
                Some(&four),
                Some(&sels)
            )),
            r#"[{"id":"effort","value":"high"},{"id":"ultracode","value":false}]"#
        );
        let two = descriptors(&[EFFORT, CTX]);
        let sels = selections(r#"[{"id":"contextWindow","value":"1m"},{"id":"zzz","value":"q"}]"#);
        assert_eq!(
            option_json(&build_explicit_provider_option_selections_from_descriptors(
                Some(&two),
                Some(&sels)
            )),
            r#"[{"id":"contextWindow","value":"1m"}]"#
        );
        let only_effort = descriptors(&[EFFORT]);
        let none: Vec<ProviderOptionSelection> = Vec::new();
        assert_eq!(
            build_explicit_provider_option_selections_from_descriptors(
                Some(&only_effort),
                Some(&none)
            ),
            None
        );
        let only_fast = descriptors(&[FAST]);
        let unknown = selections(r#"[{"id":"x","value":"1"}]"#);
        assert_eq!(
            build_explicit_provider_option_selections_from_descriptors(
                Some(&only_fast),
                Some(&unknown)
            ),
            None
        );
    }

    #[test]
    fn implicit_fast_mode_default() {
        let model_caps = caps(&[EFFORT, CTX, FAST, ULTRA, FREE]);
        assert_eq!(
            option_json(&with_implicit_fast_mode_default(&model_caps, None)),
            r#"[{"id":"fastMode","value":false}]"#
        );
        let effort_only = selections(r#"[{"id":"effort","value":"low"}]"#);
        assert_eq!(
            option_json(&with_implicit_fast_mode_default(
                &model_caps,
                Some(&effort_only)
            )),
            r#"[{"id":"effort","value":"low"},{"id":"fastMode","value":false}]"#
        );
        let explicit_fast = selections(r#"[{"id":"fastMode","value":true}]"#);
        assert_eq!(
            option_json(&with_implicit_fast_mode_default(
                &model_caps,
                Some(&explicit_fast)
            )),
            r#"[{"id":"fastMode","value":true}]"#
        );
        let no_toggle = caps(&[EFFORT]);
        assert_eq!(with_implicit_fast_mode_default(&no_toggle, None), None);
        let empty: Vec<ProviderOptionSelection> = Vec::new();
        assert_eq!(
            option_json(&with_implicit_fast_mode_default(&no_toggle, Some(&empty))),
            "[]"
        );
    }

    #[test]
    fn reads_selection_values_by_type() {
        let sels = selection(Some(
            r#"[{"id":"effort","value":"low"},{"id":"fastMode","value":true}]"#,
        ));
        assert_eq!(
            get_model_selection_string_option_value(Some(&sels), "effort"),
            Some("low".to_string())
        );
        assert_eq!(
            get_model_selection_string_option_value(Some(&sels), "fastMode"),
            None
        );
        assert_eq!(
            get_model_selection_boolean_option_value(Some(&sels), "fastMode"),
            Some(true)
        );
        assert_eq!(
            get_model_selection_boolean_option_value(None, "fastMode"),
            None
        );
    }

    #[test]
    fn legacy_ultracode_effort_maps_to_xhigh_and_toggle() {
        let effort_ultra = descriptors(&[EFFORT, ULTRA]);
        let sels = selections(r#"[{"id":"effort","value":"ultracode"},{"id":"x","value":"y"}]"#);
        assert_eq!(
            option_json(&with_legacy_ultracode_effort(
                Some(&effort_ultra),
                Some(&sels)
            )),
            r#"[{"id":"effort","value":"xhigh"},{"id":"x","value":"y"},{"id":"ultracode","value":true}]"#
        );
        let effort_only = descriptors(&[EFFORT]);
        let sels = selections(r#"[{"id":"effort","value":"ultracode"}]"#);
        assert_eq!(
            option_json(&with_legacy_ultracode_effort(
                Some(&effort_only),
                Some(&sels)
            )),
            r#"[{"id":"effort","value":"ultracode"}]"#
        );
        assert_eq!(
            with_legacy_ultracode_effort(Some(&effort_ultra), None),
            None
        );
    }
}
