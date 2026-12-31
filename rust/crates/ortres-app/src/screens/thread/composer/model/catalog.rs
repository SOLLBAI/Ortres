//! The providers and models the server offers, read from its configuration.

use ortres_client::model_search::ModelPickerSearchableModel;
use ortres_client::provider_skills::text;
use serde_json::Value;

pub fn is_true(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
}

pub struct Provider<'a> {
    pub instance_id: &'a str,
    pub name: &'a str,
    pub is_ready: bool,
    /// Why it is limited or cannot be used, in the server's words.
    pub message: Option<&'a str>,
    value: &'a Value,
}

pub struct Model {
    pub instance_id: String,
    pub slug: String,
    pub label: String,
    pub searchable: ModelPickerSearchableModel,
    pub is_legacy: bool,
    pub unavailable: Option<String>,
}

/// `isProviderInstancePickerReady`
fn is_picker_ready(provider: &Value) -> bool {
    if !is_true(provider, "enabled")
        || !is_true(provider, "installed")
        || text(provider, "availability") == Some("unavailable")
    {
        return false;
    }
    let status = text(provider, "status");
    let models = provider.get("models").and_then(Value::as_array);
    let sub_providers = provider.get("subProviders").and_then(Value::as_array);
    let healthy = match status {
        Some("ready") => true,
        Some("warning") => sub_providers.into_iter().flatten().any(|sub_provider| {
            sub_provider.get("unavailableReason").is_none()
                && models.into_iter().flatten().any(|model| {
                    model.get("subProvider").is_some()
                        && model.get("subProvider") == sub_provider.get("name")
                })
        }),
        _ => false,
    };
    healthy
        || (sub_providers.is_none()
            && (is_true(provider, "modelsRetained")
                || (status == Some("warning")
                    && provider.get("auth").and_then(|auth| text(auth, "status"))
                        == Some("authenticated")
                    && models.is_some_and(|models| !models.is_empty()))))
}

/// The enabled providers, in the server's order.
pub fn providers(config: &Value) -> Vec<Provider<'_>> {
    let providers = config.get("providers").and_then(Value::as_array);
    let enabled = providers
        .into_iter()
        .flatten()
        .filter(|provider| is_true(provider, "enabled"));
    enabled
        .filter_map(|provider| {
            let instance_id = text(provider, "instanceId")?;
            Some(Provider {
                instance_id,
                name: text(provider, "displayName")
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(instance_id),
                is_ready: is_picker_ready(provider),
                message: text(provider, "message"),
                value: provider,
            })
        })
        .collect()
}

fn models_of<'a>(provider: &Provider<'a>) -> impl Iterator<Item = &'a Value> {
    let models = provider.value.get("models").and_then(Value::as_array);
    models.into_iter().flatten()
}

pub fn models(config: &Value) -> Vec<Model> {
    let mut found = Vec::new();
    for provider in providers(config) {
        for model in models_of(&provider) {
            let Some(slug) = text(model, "slug") else {
                continue;
            };
            let name = text(model, "name").unwrap_or(slug);
            let owned = |key| text(model, key).map(str::to_owned);
            let refused = model.get("unavailableReason").map(|reason| {
                let words = reason.as_str().or_else(|| text(reason, "message"));
                words.unwrap_or_default().to_owned()
            });
            found.push(Model {
                instance_id: provider.instance_id.to_owned(),
                slug: slug.to_owned(),
                label: name.to_owned(),
                is_legacy: is_true(model, "isLegacy"),
                unavailable: refused.or_else(|| {
                    (!provider.is_ready).then(|| provider.message.unwrap_or_default().to_owned())
                }),
                searchable: ModelPickerSearchableModel {
                    driver_kind: text(provider.value, "driver")
                        .unwrap_or_default()
                        .to_owned(),
                    provider_display_name: provider.name.to_owned(),
                    name: name.to_owned(),
                    slug: Some(slug.to_owned()),
                    short_name: owned("shortName"),
                    sub_provider: owned("subProvider"),
                    is_favorite: false,
                },
            });
        }
    }
    found
}

/// The entry of a model, with its `capabilities`.
pub fn find_model<'a>(config: &'a Value, instance_id: &str, slug: &str) -> Option<&'a Value> {
    let providers = providers(config);
    let provider = providers
        .iter()
        .find(|provider| provider.instance_id == instance_id)?;
    models_of(provider).find(|model| text(model, "slug") == Some(slug))
}

/// The provider's own default, or else its first model.
fn default_model(provider: &Provider<'_>) -> Option<String> {
    let usable = || models_of(provider).filter(|model| model.get("unavailableReason").is_none());
    let built_in = || usable().filter(|model| !is_true(model, "isCustom"));
    let model = built_in()
        .find(|model| is_true(model, "isDefault"))
        .or_else(|| built_in().next())
        .or_else(|| usable().next())?;
    text(model, "slug").map(str::to_owned)
}

/// The model a new thread starts with: the one the settings name while its provider is ready,
/// or else the first ready provider's default.
pub fn starting_selection(config: &Value, configured: Option<&Value>) -> Option<Value> {
    let providers = providers(config);
    let is_ready = |selection: &&Value| {
        let id = text(selection, "instanceId");
        let mut ready = providers.iter().filter(|provider| provider.is_ready);
        ready.any(|provider| Some(provider.instance_id) == id)
    };
    if let Some(configured) = configured.filter(is_ready) {
        return Some(configured.clone());
    }
    let provider = providers.iter().find(|provider| provider.is_ready)?;
    let model = default_model(provider)?;
    Some(serde_json::json!({ "instanceId": provider.instance_id, "model": model }))
}
