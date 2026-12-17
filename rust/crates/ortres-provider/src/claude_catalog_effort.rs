//! Claude catalog effort caps, effort resolution, API model id and context window tokens,
//! ported from `apps/server/src/provider/ClaudeModelCatalog.ts`.

use crate::claude_model_catalog::{
    CLAUDE_EFFORT_LEVELS, ClaudeModelCatalog, ServerProviderModel, normalize_claude_catalog_effort,
    resolve_claude_catalog_model,
};
use crate::provider_options::{
    ModelCapabilities, ModelSelection, OptionValue, ProviderOptionDescriptor,
    ProviderOptionSelection, get_model_selection_string_option_value,
    get_provider_option_current_value, get_provider_option_descriptors,
};

/// `ClaudeEffortCapSource`. `model_max_effort_levels` keeps the JS `Map` insertion order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeEffortCapSource {
    pub max_effort_level: Option<String>,
    pub model_max_effort_levels: Option<Vec<(String, String)>>,
}

pub const CLAUDE_1M_SUFFIX: &str = "[1m]";
pub const CLAUDE_CODE_FAMILY_ALIASES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\u{0009}'..='\u{000D}'
            | ' '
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

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

/// Index in `CLAUDE_EFFORT_LEVELS`, or -1.
pub fn claude_effort_rank(level: Option<&str>) -> i32 {
    let Some(level) = level else {
        return -1;
    };
    match CLAUDE_EFFORT_LEVELS
        .iter()
        .position(|candidate| *candidate == level)
    {
        Some(index) => index as i32,
        None => -1,
    }
}

pub fn resolve_claude_model_settings_key(
    catalog: &ClaudeModelCatalog,
    key: &str,
) -> Option<String> {
    let lowered = js_trim(key).to_lowercase();
    let unsuffixed = lowered.strip_suffix(CLAUDE_1M_SUFFIX).unwrap_or(&lowered);
    if CLAUDE_CODE_FAMILY_ALIASES.contains(&unsuffixed) {
        return catalog
            .models
            .iter()
            .find(|entry| {
                !entry.model.is_custom
                    && entry
                        .model
                        .aliases
                        .as_ref()
                        .is_some_and(|aliases| aliases.iter().any(|alias| alias == unsuffixed))
            })
            .map(|entry| entry.model.slug.clone());
    }
    let mut best: Option<&str> = None;
    for entry in &catalog.models {
        if entry.model.is_custom {
            continue;
        }
        let slug = entry.model.slug.as_str();
        let slug_len = slug.encode_utf16().count();
        let best_len = best.map_or(0, |current| current.encode_utf16().count());
        if lowered.contains(slug) && slug_len > best_len {
            best = Some(slug);
        }
    }
    best.map(str::to_string)
}

/// Insertion-ordered `(slug, level)` pairs.
pub fn resolve_claude_model_max_effort_levels(
    catalog: &ClaudeModelCatalog,
    levels: Option<&[(String, String)]>,
) -> Vec<(String, String)> {
    let mut resolved: Vec<(String, String)> = Vec::new();
    let Some(levels) = levels else {
        return resolved;
    };
    for (key, level) in levels {
        let Some(slug) = resolve_claude_model_settings_key(catalog, key) else {
            continue;
        };
        if let Some(existing) = resolved.iter_mut().find(|(current, _)| *current == slug) {
            if claude_effort_rank(Some(level)) < claude_effort_rank(Some(&existing.1)) {
                existing.1 = level.clone();
            }
        } else {
            resolved.push((slug, level.clone()));
        }
    }
    resolved
}

fn empty_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        option_descriptors: Some(Vec::new()),
    }
}

fn parse_capabilities(model: &ServerProviderModel) -> Option<ModelCapabilities> {
    model
        .capabilities
        .as_ref()
        .and_then(|value| serde_json::from_value::<ModelCapabilities>(value.clone()).ok())
}

struct ResolvedSource {
    max_effort_level: Option<String>,
    model_max_effort_levels: Vec<(String, String)>,
}

pub fn cap_claude_catalog_effort(
    catalog: &ClaudeModelCatalog,
    models: &[ServerProviderModel],
    sources: &[ClaudeEffortCapSource],
) -> Vec<ServerProviderModel> {
    if sources.is_empty() {
        return models.to_vec();
    }
    let resolved_sources: Vec<ResolvedSource> = sources
        .iter()
        .map(|source| ResolvedSource {
            max_effort_level: source.max_effort_level.clone(),
            model_max_effort_levels: resolve_claude_model_max_effort_levels(
                catalog,
                source.model_max_effort_levels.as_deref(),
            ),
        })
        .collect();
    models
        .iter()
        .map(|model| {
            if model.is_custom {
                return model.clone();
            }
            let Some(mut capabilities) = parse_capabilities(model) else {
                return model.clone();
            };
            let Some(descriptors) = capabilities.option_descriptors.as_mut() else {
                return model.clone();
            };
            let mut cap_level: Option<String> = None;
            for source in &resolved_sources {
                let level = source
                    .model_max_effort_levels
                    .iter()
                    .find(|(slug, _)| *slug == model.slug)
                    .map(|(_, level)| level.clone())
                    .or_else(|| source.max_effort_level.clone());
                if let Some(level) = level
                    && level != "max"
                    && (cap_level.is_none()
                        || claude_effort_rank(Some(&level))
                            < claude_effort_rank(cap_level.as_deref()))
                {
                    cap_level = Some(level);
                }
            }
            let Some(cap_level) = cap_level else {
                return model.clone();
            };
            let cap_rank = claude_effort_rank(Some(&cap_level));
            let mut changed = false;
            for descriptor in descriptors.iter_mut() {
                let ProviderOptionDescriptor::Select(select) = descriptor else {
                    continue;
                };
                if select.id != "effort" {
                    continue;
                }
                let mut cap: Option<(i32, String)> = None;
                for option in &select.options {
                    let rank = claude_effort_rank(Some(option.id.as_str()));
                    if rank >= 0
                        && rank <= cap_rank
                        && rank > cap.as_ref().map_or(-1, |(best_rank, _)| *best_rank)
                    {
                        cap = Some((rank, option.label.clone()));
                    }
                }
                let Some((cap_option_rank, cap_label)) = cap else {
                    continue;
                };
                for option in &mut select.options {
                    let id_rank = claude_effort_rank(Some(option.id.as_str()));
                    let sent = normalize_claude_catalog_effort(
                        catalog,
                        Some(option.id.as_str()),
                        Some(model.slug.as_str()),
                    );
                    let sent_rank = claude_effort_rank(sent.as_deref());
                    let displayed_rank = if id_rank >= 0 { id_rank } else { sent_rank };
                    let runs_rank = if sent_rank >= 0 { sent_rank } else { id_rank };
                    if displayed_rank > cap_option_rank && runs_rank > cap_option_rank {
                        option.label = format!("{} (capped to {})", option.label, cap_label);
                        changed = true;
                    }
                }
            }
            if !changed {
                return model.clone();
            }
            let Some(capabilities_value) = serde_json::to_value(&capabilities).ok() else {
                return model.clone();
            };
            let mut next = model.clone();
            next.capabilities = Some(capabilities_value);
            next
        })
        .collect()
}

pub fn get_claude_catalog_model_capabilities(
    catalog: &ClaudeModelCatalog,
    slug_or_alias: Option<&str>,
) -> ModelCapabilities {
    resolve_claude_catalog_model(catalog, slug_or_alias)
        .and_then(|entry| parse_capabilities(&entry.model))
        .unwrap_or_else(empty_capabilities)
}

pub fn resolve_claude_catalog_effort(
    catalog: &ClaudeModelCatalog,
    model: Option<&str>,
    raw: Option<&str>,
) -> Option<String> {
    if resolve_claude_catalog_model(catalog, model).is_none() {
        let effort = js_trim(raw?);
        return if !effort.is_empty() && CLAUDE_EFFORT_LEVELS.contains(&effort) {
            Some(effort.to_string())
        } else {
            None
        };
    }
    let caps = get_claude_catalog_model_capabilities(catalog, model);
    let selections = raw.filter(|value| !value.is_empty()).map(|value| {
        vec![ProviderOptionSelection {
            id: "effort".to_string(),
            value: OptionValue::String(value.to_string()),
        }]
    });
    let descriptors = get_provider_option_descriptors(&caps, selections.as_deref());
    let descriptor = descriptors
        .iter()
        .find(|candidate| candidate.id() == "effort");
    match get_provider_option_current_value(descriptor, None, None) {
        Some(OptionValue::String(value)) => Some(value),
        _ => None,
    }
}

fn resolve_claude_catalog_context_window(
    catalog: &ClaudeModelCatalog,
    model_selection: Option<&ModelSelection>,
) -> Option<String> {
    let caps = get_claude_catalog_model_capabilities(
        catalog,
        model_selection.map(|selection| selection.model.as_str()),
    );
    let raw = get_model_selection_string_option_value(model_selection, "contextWindow");
    let selections = raw.filter(|value| !value.is_empty()).map(|value| {
        vec![ProviderOptionSelection {
            id: "contextWindow".to_string(),
            value: OptionValue::String(value),
        }]
    });
    let descriptors = get_provider_option_descriptors(&caps, selections.as_deref());
    let descriptor = descriptors
        .iter()
        .find(|candidate| candidate.id() == "contextWindow");
    match get_provider_option_current_value(descriptor, None, None) {
        Some(OptionValue::String(value)) => Some(value),
        _ => None,
    }
}

pub fn resolve_claude_catalog_api_model_id(
    catalog: &ClaudeModelCatalog,
    selection: &ModelSelection,
) -> String {
    let entry = resolve_claude_catalog_model(catalog, Some(&selection.model));
    let slug = entry
        .and_then(|entry| entry.api_model.clone())
        .or_else(|| entry.map(|entry| entry.model.slug.clone()))
        .unwrap_or_else(|| selection.model.clone());
    let caps = entry
        .and_then(|entry| parse_capabilities(&entry.model))
        .unwrap_or_else(empty_capabilities);
    let descriptors = get_provider_option_descriptors(&caps, selection.options.as_deref());
    if let Some(entry) = entry
        && let Some(model_suffixes) = &entry.runtime.model_suffixes
    {
        for (option_id, suffixes) in model_suffixes {
            let descriptor = descriptors
                .iter()
                .find(|candidate| candidate.id() == option_id);
            if let Some(OptionValue::String(value)) =
                get_provider_option_current_value(descriptor, None, None)
                && let Some(suffix) = suffixes.get(&value)
                && !suffix.is_empty()
            {
                return format!("{slug}{suffix}");
            }
        }
    }
    slug
}

pub fn resolve_claude_catalog_context_window_tokens(
    catalog: &ClaudeModelCatalog,
    selection: Option<&ModelSelection>,
) -> Option<u64> {
    let selection = selection?;
    let entry = resolve_claude_catalog_model(catalog, Some(&selection.model))?;
    if let Some(fixed) = entry.runtime.fixed_context_window_tokens
        && fixed != 0
    {
        return Some(fixed);
    }
    let context_window = resolve_claude_catalog_context_window(catalog, Some(selection))?;
    if context_window.is_empty() {
        return None;
    }
    entry
        .runtime
        .context_window_tokens
        .as_ref()?
        .get(&context_window)
        .copied()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    fn fixture_catalog() -> ClaudeModelCatalog {
        serde_json::from_value(json!({
            "models": [
                {
                    "model": {
                        "slug": "claude-opus-5-5",
                        "name": "claude-opus-5-5",
                        "aliases": ["opus"],
                        "isCustom": false,
                        "capabilities": {"optionDescriptors": [
                            {"id": "effort", "label": "Reasoning", "type": "select", "options": [
                                {"id": "low", "label": "Low"},
                                {"id": "medium", "label": "Medium"},
                                {"id": "high", "label": "High", "isDefault": true},
                                {"id": "xhigh", "label": "Extra High"},
                                {"id": "max", "label": "Max"}
                            ]},
                            {"id": "contextWindow", "label": "Context", "type": "select", "options": [
                                {"id": "200k", "label": "200k", "isDefault": true},
                                {"id": "1m", "label": "1M"}
                            ]},
                            {"id": "fastMode", "label": "Fast", "type": "boolean"}
                        ]}
                    },
                    "runtime": {
                        "modelSuffixes": {"contextWindow": {"1m": "[1m]"}},
                        "contextWindowTokens": {"200k": 200000, "1m": 1000000},
                        "effortMap": {"max": "xhigh"}
                    },
                    "compatibility": {}
                },
                {
                    "model": {
                        "slug": "claude-opus-5-5-fast",
                        "name": "claude-opus-5-5-fast",
                        "isCustom": false,
                        "capabilities": {"optionDescriptors": [
                            {"id": "effort", "label": "Reasoning", "type": "select", "options": [
                                {"id": "low", "label": "Low"},
                                {"id": "high", "label": "High", "isDefault": true}
                            ]}
                        ]}
                    },
                    "runtime": {"fixedContextWindowTokens": 500000},
                    "compatibility": {},
                    "apiModel": "us.anthropic.claude-opus-5-5-fast-v1:0"
                },
                {
                    "model": {
                        "slug": "claude-sonnet-5",
                        "name": "claude-sonnet-5",
                        "aliases": ["sonnet"],
                        "isCustom": false,
                        "capabilities": {"optionDescriptors": [
                            {"id": "effort", "label": "Reasoning", "type": "select", "options": [
                                {"id": "low", "label": "Low"},
                                {"id": "medium", "label": "Medium", "isDefault": true},
                                {"id": "high", "label": "High"},
                                {"id": "ultrathink", "label": "Ultrathink"}
                            ], "promptInjectedValues": ["ultrathink"]}
                        ]}
                    },
                    "runtime": {},
                    "compatibility": {}
                },
                {
                    "model": {
                        "slug": "claude-haiku-4-5",
                        "name": "claude-haiku-4-5",
                        "aliases": ["haiku"],
                        "isCustom": false,
                        "capabilities": {"optionDescriptors": []}
                    },
                    "runtime": {},
                    "compatibility": {}
                },
                {
                    "model": {
                        "slug": "my-custom",
                        "name": "Mine",
                        "isCustom": true,
                        "capabilities": {"optionDescriptors": [
                            {"id": "effort", "label": "Reasoning", "type": "select", "options": [
                                {"id": "low", "label": "Low"},
                                {"id": "max", "label": "Max", "isDefault": true}
                            ]}
                        ]}
                    },
                    "runtime": {},
                    "compatibility": {}
                }
            ]
        }))
        .expect("fixture catalog")
    }

    fn fixture_models(catalog: &ClaudeModelCatalog) -> Vec<ServerProviderModel> {
        catalog
            .models
            .iter()
            .map(|entry| entry.model.clone())
            .collect()
    }

    fn effort_labels(model: &ServerProviderModel) -> Vec<String> {
        let Some(capabilities) = parse_capabilities(model) else {
            return Vec::new();
        };
        capabilities
            .option_descriptors
            .unwrap_or_default()
            .into_iter()
            .find_map(|descriptor| match descriptor {
                ProviderOptionDescriptor::Select(select) if select.id == "effort" => Some(
                    select
                        .options
                        .into_iter()
                        .map(|option| option.label)
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn labels_strings(labels: &[&str]) -> Vec<String> {
        labels.iter().map(|label| (*label).to_string()).collect()
    }

    fn source(
        max_effort_level: Option<&str>,
        model_max_effort_levels: Option<&[(&str, &str)]>,
    ) -> ClaudeEffortCapSource {
        ClaudeEffortCapSource {
            max_effort_level: max_effort_level.map(str::to_string),
            model_max_effort_levels: model_max_effort_levels.map(|levels| {
                levels
                    .iter()
                    .map(|(key, level)| ((*key).to_string(), (*level).to_string()))
                    .collect()
            }),
        }
    }

    fn selection(model: &str, options: Option<&[(&str, &str)]>) -> ModelSelection {
        ModelSelection {
            instance_id: "claudeAgent".to_string(),
            model: model.to_string(),
            options: options.map(|options| {
                options
                    .iter()
                    .map(|(id, value)| ProviderOptionSelection {
                        id: (*id).to_string(),
                        value: OptionValue::String((*value).to_string()),
                    })
                    .collect()
            }),
        }
    }

    #[test]
    fn resolves_settings_keys_like_claude_code() {
        let c = fixture_catalog();
        let cases: [(&str, Option<&str>); 9] = [
            ("opus", Some("claude-opus-5-5")),
            ("OPUS[1m]", Some("claude-opus-5-5")),
            (" Sonnet ", Some("claude-sonnet-5")),
            ("fable", None),
            ("claude-opus-5-5-20260101", Some("claude-opus-5-5")),
            (
                "us.anthropic.claude-opus-5-5-fast-v1:0",
                Some("claude-opus-5-5-fast"),
            ),
            ("claude-opus-5.5", None),
            ("my-custom", None),
            ("claude-haiku-4-5[1m]", Some("claude-haiku-4-5")),
        ];
        for (key, expected) in cases {
            assert_eq!(
                resolve_claude_model_settings_key(&c, key).as_deref(),
                expected,
                "key {key:?}"
            );
        }
    }

    #[test]
    fn resolves_per_model_caps_keeping_the_lowest() {
        let c = fixture_catalog();
        let levels = vec![
            ("opus".to_string(), "high".to_string()),
            ("claude-opus-5-5".to_string(), "medium".to_string()),
            ("claude-sonnet-5".to_string(), "max".to_string()),
            ("nothing".to_string(), "low".to_string()),
        ];
        assert_eq!(
            resolve_claude_model_max_effort_levels(&c, Some(&levels)),
            vec![
                ("claude-opus-5-5".to_string(), "medium".to_string()),
                ("claude-sonnet-5".to_string(), "max".to_string()),
            ]
        );
    }

    #[test]
    fn caps_effort_labels_and_keeps_custom_and_unknown_options() {
        let c = fixture_catalog();
        let models = fixture_models(&c);
        assert_eq!(
            cap_claude_catalog_effort(&c, &models, &[]),
            models,
            "no sources leaves every model unchanged"
        );

        let medium = cap_claude_catalog_effort(&c, &models, &[source(Some("medium"), None)]);
        assert_eq!(
            effort_labels(&medium[0]),
            labels_strings(&[
                "Low",
                "Medium",
                "High (capped to Medium)",
                "Extra High (capped to Medium)",
                "Max (capped to Medium)",
            ])
        );
        assert_eq!(
            effort_labels(&medium[1]),
            labels_strings(&["Low", "High (capped to Low)"])
        );
        assert_eq!(
            effort_labels(&medium[2]),
            labels_strings(&["Low", "Medium", "High (capped to Medium)", "Ultrathink"])
        );
        assert_eq!(effort_labels(&medium[3]), Vec::<String>::new());
        assert_eq!(effort_labels(&medium[4]), labels_strings(&["Low", "Max"]));
        assert_eq!(
            serde_json::to_string(&medium[0]).unwrap(),
            r#"{"slug":"claude-opus-5-5","name":"claude-opus-5-5","aliases":["opus"],"isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium"},{"id":"high","label":"High (capped to Medium)","isDefault":true},{"id":"xhigh","label":"Extra High (capped to Medium)"},{"id":"max","label":"Max (capped to Medium)"}]},{"id":"contextWindow","label":"Context","type":"select","options":[{"id":"200k","label":"200k","isDefault":true},{"id":"1m","label":"1M"}]},{"id":"fastMode","label":"Fast","type":"boolean"}]}}"#
        );

        let mixed = cap_claude_catalog_effort(
            &c,
            &models,
            &[
                source(
                    Some("high"),
                    Some(&[("sonnet", "low"), ("claude-opus-5-5", "max")]),
                ),
                source(Some("xhigh"), None),
            ],
        );
        assert_eq!(
            effort_labels(&mixed[0]),
            labels_strings(&["Low", "Medium", "High", "Extra High", "Max"])
        );
        assert_eq!(effort_labels(&mixed[1]), labels_strings(&["Low", "High"]));
        assert_eq!(
            effort_labels(&mixed[2]),
            labels_strings(&[
                "Low",
                "Medium (capped to Low)",
                "High (capped to Low)",
                "Ultrathink",
            ])
        );
        assert_eq!(effort_labels(&mixed[3]), Vec::<String>::new());
        assert_eq!(effort_labels(&mixed[4]), labels_strings(&["Low", "Max"]));

        let max_cap = cap_claude_catalog_effort(&c, &models, &[source(Some("max"), None)]);
        assert_eq!(
            effort_labels(&max_cap[0]),
            labels_strings(&["Low", "Medium", "High", "Extra High", "Max"])
        );
        assert_eq!(effort_labels(&max_cap[1]), labels_strings(&["Low", "High"]));
        assert_eq!(
            effort_labels(&max_cap[2]),
            labels_strings(&["Low", "Medium", "High", "Ultrathink"])
        );
        assert_eq!(effort_labels(&max_cap[3]), Vec::<String>::new());
        assert_eq!(effort_labels(&max_cap[4]), labels_strings(&["Low", "Max"]));

        let per_model =
            cap_claude_catalog_effort(&c, &models, &[source(None, Some(&[("opus", "high")]))]);
        assert_eq!(
            effort_labels(&per_model[0]),
            labels_strings(&[
                "Low",
                "Medium",
                "High",
                "Extra High (capped to High)",
                "Max (capped to High)",
            ])
        );
        assert_eq!(
            effort_labels(&per_model[1]),
            labels_strings(&["Low", "High"])
        );
        assert_eq!(
            effort_labels(&per_model[2]),
            labels_strings(&["Low", "Medium", "High", "Ultrathink"])
        );
        assert_eq!(
            effort_labels(&per_model[4]),
            labels_strings(&["Low", "Max"])
        );
    }

    #[test]
    fn caps_follow_the_effort_map_and_leave_models_without_options() {
        let c: ClaudeModelCatalog = serde_json::from_value(json!({
            "models": [
                {
                    "model": {
                        "slug": "m1",
                        "name": "m1",
                        "isCustom": false,
                        "capabilities": {"optionDescriptors": [
                            {"id": "effort", "label": "Reasoning", "type": "select", "options": [
                                {"id": "medium", "label": "Medium"},
                                {"id": "high", "label": "High", "isDefault": true},
                                {"id": "xhigh", "label": "Extra High"},
                                {"id": "turbo", "label": "Turbo"}
                            ]}
                        ]}
                    },
                    "runtime": {"effortMap": {"xhigh": "high", "turbo": "max"}},
                    "compatibility": {}
                },
                {
                    "model": {
                        "slug": "m2",
                        "name": "m2",
                        "isCustom": false,
                        "capabilities": {"optionDescriptors": [
                            {"id": "effort", "label": "Reasoning", "type": "select", "options": [
                                {"id": "xhigh", "label": "Extra High"},
                                {"id": "max", "label": "Max"}
                            ]}
                        ]}
                    },
                    "runtime": {},
                    "compatibility": {}
                },
                {
                    "model": {
                        "slug": "m3",
                        "name": "m3",
                        "isCustom": false,
                        "capabilities": null
                    },
                    "runtime": {},
                    "compatibility": {}
                }
            ]
        }))
        .unwrap();
        let models = fixture_models(&c);
        let result = cap_claude_catalog_effort(&c, &models, &[source(Some("high"), None)]);
        assert_eq!(
            effort_labels(&result[0]),
            labels_strings(&["Medium", "High", "Extra High", "Turbo (capped to High)"])
        );
        assert_eq!(
            effort_labels(&result[1]),
            labels_strings(&["Extra High", "Max"])
        );
        assert_eq!(result[2], models[2]);
    }

    #[test]
    fn resolves_effort_for_known_and_unknown_models() {
        let c = fixture_catalog();
        let cases: [(Option<&str>, Option<&str>, Option<&str>); 11] = [
            (Some("opus"), Some("high"), Some("high")),
            (Some("opus"), Some("max"), Some("max")),
            (Some("opus"), Some("ultrathink"), Some("high")),
            (Some("opus"), None, Some("high")),
            (Some("sonnet"), Some("ultrathink"), Some("medium")),
            (Some("sonnet"), Some(" low "), Some("low")),
            (Some("unknown-model"), Some(" high "), Some("high")),
            (Some("unknown-model"), Some("ultra"), None),
            (Some("unknown-model"), None, None),
            (Some("claude-haiku-4-5"), Some("high"), None),
            (None, Some("max"), Some("max")),
        ];
        for (model, raw, expected) in cases {
            assert_eq!(
                resolve_claude_catalog_effort(&c, model, raw).as_deref(),
                expected,
                "model {model:?} raw {raw:?}"
            );
        }
    }

    type ApiModelCase<'a> = (&'a str, Option<&'a [(&'a str, &'a str)]>, &'a str);

    #[test]
    fn resolves_api_model_ids() {
        let c = fixture_catalog();
        let cases: [ApiModelCase<'_>; 6] = [
            ("opus", None, "claude-opus-5-5"),
            (
                "opus",
                Some(&[("contextWindow", "1m")]),
                "claude-opus-5-5[1m]",
            ),
            (
                "claude-opus-5-5",
                Some(&[("contextWindow", "200k")]),
                "claude-opus-5-5",
            ),
            (
                "claude-opus-5-5-fast",
                Some(&[("contextWindow", "1m")]),
                "us.anthropic.claude-opus-5-5-fast-v1:0",
            ),
            ("unknown", Some(&[("contextWindow", "1m")]), "unknown"),
            ("SONNET", None, "claude-sonnet-5"),
        ];
        for (model, options, expected) in cases {
            assert_eq!(
                resolve_claude_catalog_api_model_id(&c, &selection(model, options)),
                expected,
                "model {model:?}"
            );
        }
    }

    #[test]
    fn resolves_context_window_tokens() {
        let c = fixture_catalog();
        assert_eq!(
            resolve_claude_catalog_context_window_tokens(&c, Some(&selection("opus", None))),
            Some(200000)
        );
        assert_eq!(
            resolve_claude_catalog_context_window_tokens(
                &c,
                Some(&selection("opus", Some(&[("contextWindow", "1m")])))
            ),
            Some(1000000)
        );
        assert_eq!(
            resolve_claude_catalog_context_window_tokens(
                &c,
                Some(&selection("opus", Some(&[("contextWindow", "weird")])))
            ),
            Some(200000)
        );
        assert_eq!(
            resolve_claude_catalog_context_window_tokens(
                &c,
                Some(&selection("claude-opus-5-5-fast", None))
            ),
            Some(500000)
        );
        assert_eq!(
            resolve_claude_catalog_context_window_tokens(&c, Some(&selection("sonnet", None))),
            None
        );
        assert_eq!(
            resolve_claude_catalog_context_window_tokens(&c, Some(&selection("unknown", None))),
            None
        );
        assert_eq!(resolve_claude_catalog_context_window_tokens(&c, None), None);
    }

    #[test]
    fn returns_empty_capabilities_for_missing_or_unknown_models() {
        let c = fixture_catalog();
        for lookup in [Some("haiku"), Some("nope"), None] {
            let caps = get_claude_catalog_model_capabilities(&c, lookup);
            assert_eq!(
                serde_json::to_string(&caps).unwrap(),
                r#"{"optionDescriptors":[]}"#,
                "lookup {lookup:?}"
            );
        }
        let opus = get_claude_catalog_model_capabilities(&c, Some("opus"));
        let _: Value = serde_json::to_value(&opus).unwrap();
    }
}
