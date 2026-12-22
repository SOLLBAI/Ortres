//! The files and models after an `@`.

use std::sync::Arc;

use ortres_client::composer_model_mentions::{
    format_composer_model_mention, rank_composer_model_mentions,
};
use ortres_client::model_search::ModelPickerSearchableModel;
use ortres_client::provider_skills::text;
use ortres_shared::composer_trigger::{composer_file_link_basename, serialize_composer_file_link};
use ortres_shared::js_text::js_trim;
use ortres_shared::palette_search::nfc;
use serde_json::Value;

use super::{Choice, Item, Lookup};

const MAX_QUERY_CHARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchTarget {
    pub cwd: String,
    pub query: String,
}

/// `ProjectEntry`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub is_directory: bool,
}

impl Entry {
    pub fn read_all(found: &Value) -> Vec<Self> {
        let entries = found.get("entries").and_then(Value::as_array);
        entries
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some(Self {
                    path: entry.get("path")?.as_str()?.to_owned(),
                    is_directory: entry.get("kind").and_then(Value::as_str) == Some("directory"),
                })
            })
            .collect()
    }
}

struct Model {
    instance_id: String,
    slug: String,
    label: String,
    searchable: ModelPickerSearchableModel,
}

fn is_true(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Bool(true))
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

fn read_models(config: &Value) -> Vec<Model> {
    let providers = config.get("providers").and_then(Value::as_array);
    let mut found = Vec::new();
    for provider in providers.into_iter().flatten() {
        let Some(instance_id) = text(provider, "instanceId").filter(|_| is_picker_ready(provider))
        else {
            continue;
        };
        let provider_name = text(provider, "displayName")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(instance_id);
        let models = provider.get("models").and_then(Value::as_array);
        for model in models.into_iter().flatten() {
            let Some(slug) = text(model, "slug") else {
                continue;
            };
            if is_true(model, "isLegacy") || model.get("unavailableReason").is_some() {
                continue;
            }
            let name = text(model, "name").unwrap_or(slug);
            let owned = |key| text(model, key).map(str::to_owned);
            found.push(Model {
                instance_id: instance_id.to_owned(),
                slug: slug.to_owned(),
                label: name.to_owned(),
                searchable: ModelPickerSearchableModel {
                    driver_kind: text(provider, "driver").unwrap_or_default().to_owned(),
                    provider_display_name: provider_name.to_owned(),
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

#[derive(Default)]
pub struct Files {
    search: Lookup<SearchTarget, Vec<Entry>>,
    models: Vec<Model>,
    config: Option<Arc<Value>>,
}

impl Files {
    pub fn look_up(&mut self, cwd: Option<&str>, query: &str, now: f64) {
        let target = cwd.map(|cwd| SearchTarget {
            cwd: cwd.to_owned(),
            query: js_trim(query).chars().take(MAX_QUERY_CHARS).collect(),
        });
        self.search.aim(target, Some(now));
    }

    pub fn read_config(&mut self, config: Option<&Arc<Value>>) {
        let same = match (&self.config, config) {
            (Some(held), Some(config)) => Arc::ptr_eq(held, config),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.models = config.map(|config| read_models(config)).unwrap_or_default();
            self.config = config.cloned();
        }
    }

    pub fn search(&mut self) -> &mut Lookup<SearchTarget, Vec<Entry>> {
        &mut self.search
    }

    pub fn is_searching(&self) -> bool {
        self.search.is_waiting()
    }

    pub fn failure(&self) -> Option<&str> {
        self.search.failure()
    }

    pub fn items(&self, query: &str) -> Vec<Item> {
        let models = rank_composer_model_mentions(&self.models, query, |model: &Model| {
            model.searchable.clone()
        });
        let mut items: Vec<Item> = models
            .into_iter()
            .map(|model| {
                let mention = format_composer_model_mention(&model.instance_id, &model.slug);
                let mut item = Item::insert(&model.label, mention);
                item.description = model.searchable.provider_display_name.clone();
                item
            })
            .collect();
        // Another folder's files would insert paths that do not exist here.
        let cwd = self.search.target().map(|target| &target.cwd);
        let entries = self
            .search
            .latest()
            .filter(|(target, _)| Some(&target.cwd) == cwd)
            .into_iter()
            .flat_map(|(_, entries)| entries);
        items.extend(entries.map(|entry| {
            let name = composer_file_link_basename(&entry.path);
            let directory = entry.path[..entry.path.len() - name.len()].trim_end_matches('/');
            Item {
                label: nfc(name) + if entry.is_directory { "/" } else { "" },
                description: nfc(directory),
                badge: None,
                choice: Choice::Insert(serialize_composer_file_link(&entry.path)),
                is_path: true,
            }
        }));
        items
    }
}
