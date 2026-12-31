//! The files and models after an `@`.

use std::sync::Arc;

use ortres_client::composer_model_mentions::{
    format_composer_model_mention, rank_composer_model_mentions,
};
use ortres_shared::composer_trigger::{composer_file_link_basename, serialize_composer_file_link};
use ortres_shared::js_text::js_trim;
use ortres_shared::palette_search::nfc;
use serde_json::Value;

use super::{Choice, Item, Lookup};
use crate::screens::thread::composer::model::catalog::{Model, models};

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

/// The models a message can name.
fn read_models(config: &Value) -> Vec<Model> {
    let mut models = models(config);
    models.retain(|model| !model.is_legacy && model.unavailable.is_none());
    models
}

#[derive(Default)]
pub struct Files {
    search: Lookup<SearchTarget, Vec<Entry>>,
    models: Vec<Model>,
    config: Option<Arc<Value>>,
}

impl Files {
    pub fn look_up(&mut self, cwd: Option<&str>, query: &str, now: i64) {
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
