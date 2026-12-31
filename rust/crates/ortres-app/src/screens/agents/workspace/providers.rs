//! The providers an agent can run on, as `providerInstanceEntriesFor` and
//! `getAppModelOptionsForInstance` list them for one project.

use serde_json::Value;

use super::document::{flag, list, model_slug_name, some_text, text};

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub slug: String,
    pub name: String,
    pub short_name: Option<String>,
    pub aliases: Vec<String>,
    pub sub_provider: Option<String>,
    pub unavailable: Option<String>,
    /// `optionDescriptors` of its capabilities, such as the effort levels.
    pub options: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub id: String,
    pub label: String,
    pub driver: String,
    pub models: Vec<Model>,
    /// Slash commands and skills the composer and the editors offer.
    pub skills: Vec<Value>,
}

pub fn from_config(config: &Value, project_id: &str) -> Vec<Provider> {
    let settings = config.get("settings").unwrap_or(&Value::Null);
    let enabled_here = |id: &str| {
        settings
            .get("projectSettingsOverrides")
            .and_then(|all| all.get(project_id)?.get("providerInstances")?.get(id))
            .or_else(|| settings.get("providerInstances")?.get(id))
            .and_then(|instance| instance.get("enabled")?.as_bool())
    };
    let shown: Vec<&Value> = list(config, "providers")
        .iter()
        .filter(|provider| {
            let id = text(provider, "instanceId");
            enabled_here(id).unwrap_or_else(|| flag(provider, "enabled"))
                && flag(provider, "installed")
        })
        .collect();
    let is_local = |provider: &Value| text(provider, "inference") == "local";
    let (local, cloud): (Vec<&Value>, Vec<&Value>) =
        shown.into_iter().partition(|provider| is_local(provider));
    let mut drivers: Vec<&str> = Vec::new();
    for provider in &cloud {
        let driver = text(provider, "driver");
        if !drivers.contains(&driver) {
            drivers.push(driver);
        }
    }
    let mut ordered = local;
    for driver in drivers {
        let of_driver = |default: bool| {
            cloud.iter().copied().filter(move |provider| {
                text(provider, "driver") == driver
                    && (text(provider, "instanceId") == driver) == default
            })
        };
        ordered.extend(of_driver(true));
        ordered.extend(of_driver(false));
    }
    ordered
        .into_iter()
        .map(|provider| provider_of(provider, settings))
        .collect()
}

fn provider_of(provider: &Value, settings: &Value) -> Provider {
    let id = text(provider, "instanceId");
    let preferences = settings
        .get("providerModelPreferences")
        .and_then(|all| all.get(id))
        .unwrap_or(&Value::Null);
    let preferred = |key: &str| super::document::texts(preferences, key);
    let mut models: Vec<&Value> = list(provider, "models")
        .iter()
        .filter(|model| !preferred("hiddenModels").contains(&text(model, "slug").to_owned()))
        .collect();
    let order = preferred("modelOrder");
    models.sort_by_key(|model| {
        order
            .iter()
            .position(|slug| slug == text(model, "slug"))
            .unwrap_or(usize::MAX)
    });
    Provider {
        id: id.to_owned(),
        label: some_text(provider, "displayName")
            .map_or_else(|| driver_name(text(provider, "driver")), str::to_owned),
        driver: text(provider, "driver").to_owned(),
        models: models
            .into_iter()
            .map(|model| Model {
                slug: text(model, "slug").to_owned(),
                name: display_name(model),
                short_name: some_text(model, "shortName").map(str::to_owned),
                aliases: super::document::texts(model, "aliases"),
                sub_provider: some_text(model, "subProvider").map(str::to_owned),
                unavailable: some_text(model, "unavailableReason").map(str::to_owned),
                options: model
                    .get("capabilities")
                    .map(|capabilities| list(capabilities, "optionDescriptors").to_vec())
                    .unwrap_or_default(),
            })
            .collect(),
        skills: list(provider, "skills").to_vec(),
    }
}

fn driver_name(driver: &str) -> String {
    let mut letters = driver.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

/// `getDisplayModelName`: the name without the backend it repeats at its start.
fn display_name(model: &Value) -> String {
    let name = text(model, "name");
    some_text(model, "subProvider")
        .and_then(|sub| {
            let head = name.get(..sub.len())?;
            let rest = name.get(sub.len()..)?;
            let ends = rest.starts_with(|next: char| ".:/-".contains(next) || next.is_whitespace());
            (head.eq_ignore_ascii_case(sub) && ends).then_some(rest)
        })
        .map(|rest| rest.trim().trim_start_matches(['.', ':', '/', '-']).trim())
        .filter(|rest| !rest.is_empty())
        .unwrap_or(name)
        .to_owned()
}

pub fn find<'a>(providers: &'a [Provider], id: &str) -> Option<&'a Provider> {
    providers.iter().find(|provider| provider.id == id)
}

/// `modelLabelForSlug`: an agent can outlive its model's place in the list.
pub fn model_label(providers: &[Provider], provider_id: &str, slug: &str) -> String {
    find(providers, provider_id)
        .and_then(|provider| provider.models.iter().find(|model| model.slug == slug))
        .map_or_else(|| model_slug_name(slug), |model| model.name.clone())
}

/// `agentHarnessLabel`
pub fn harness_label(agent: &Value) -> &str {
    let provider = text(agent, "providerLabel").trim();
    if provider.is_empty() {
        text(agent, "harness").trim()
    } else {
        provider
    }
}
