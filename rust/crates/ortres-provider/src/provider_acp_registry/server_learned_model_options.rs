#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/learnedModelOptions.ts`.
//!
//! A `ServerProvider` and `ServerSettings` are their contracts' JSON objects here.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::super::provider_options::ProviderOptionDescriptor;
use super::server_probe::AcpRegistryLiveConfiguration;
use crate::settings::AcpRegistrySettings;

/// `AcpRegistryLearnedModelOptions`: options an ACP agent reports for one model only.
pub type AcpRegistryLearnedModelOptions = BTreeMap<String, Vec<ProviderOptionDescriptor>>;

#[derive(Debug, Clone, PartialEq)]
pub struct AcpRegistryLearnedModelOptionsStoreInput {
    pub cache_dir: String,
    pub instance_id: String,
    pub settings: AcpRegistrySettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredModelOptions {
    binding: String,
    version: Option<String>,
    models: BTreeMap<String, Vec<ProviderOptionDescriptor>>,
}

/// `decodeStored`.
pub fn decode_stored(
    raw: &str,
) -> Option<(String, Option<String>, AcpRegistryLearnedModelOptions)> {
    let stored = serde_json::from_str::<StoredModelOptions>(raw).ok()?;
    Some((stored.binding, stored.version, stored.models))
}

/// `hash`: JSON.stringify through the schema encoder, then SHA-256 hex.
pub fn hash(value: &Value) -> String {
    let json = serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned());
    let mut digest = Sha256::new();
    digest.update(json.as_bytes());
    let bytes = digest.finalize();
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedState {
    pub version: Option<String>,
    pub models: AcpRegistryLearnedModelOptions,
    pub saved: Option<SavedLearnedState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedLearnedState {
    pub version: Option<String>,
    pub models: AcpRegistryLearnedModelOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearnedOptionSource {
    Live,
    Discovered,
}

#[derive(Debug)]
pub struct AcpRegistryLearnedModelOptionsStore {
    file_path: PathBuf,
    binding: String,
    state: Mutex<LearnedState>,
    lock: Mutex<()>,
}

impl AcpRegistryLearnedModelOptionsStore {
    fn persist(&self, current: &LearnedState) {
        let mut models = Map::new();
        for (model_id, options) in &current.models {
            models.insert(
                model_id.clone(),
                serde_json::to_value(options).unwrap_or(Value::Null),
            );
        }
        let contents = serde_json::to_string(&json!({
            "binding": self.binding,
            "version": current.version,
            "models": Value::Object(models),
        }))
        .unwrap_or_default();
        let _ = write_file_string_atomically(&self.file_path, &contents);
    }

    pub fn get(&self) -> AcpRegistryLearnedModelOptions {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .models
            .clone()
    }

    pub fn set_version(&self, version: Option<String>) {
        let _permit = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(version) = version else {
            return;
        };
        if state.version.as_deref() == Some(version.as_str()) {
            return;
        }
        let learned_this_run = if state.version.is_none() {
            state.models.clone()
        } else {
            BTreeMap::new()
        };
        let stored = state
            .saved
            .as_ref()
            .filter(|saved| saved.version.as_deref() == Some(version.as_str()))
            .map(|saved| saved.models.clone())
            .unwrap_or_default();
        let mut models = stored;
        models.extend(learned_this_run);
        state.version = Some(version);
        state.models = models;
        state.saved = None;
        self.persist(&state);
    }

    pub fn learn(
        &self,
        model_id: &str,
        options: Vec<ProviderOptionDescriptor>,
        source: LearnedOptionSource,
    ) {
        let _permit = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let existing = state.models.get(model_id);
        if existing.is_some()
            && (source == LearnedOptionSource::Discovered || existing == Some(&options))
        {
            return;
        }
        state.models.insert(model_id.to_owned(), options);
        state.saved = None;
        self.persist(&state);
    }

    pub fn clear(&self) {
        let _permit = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.models.clear();
        state.saved = None;
        self.persist(&state);
    }
}

pub fn make_acp_registry_learned_model_options_store(
    input: AcpRegistryLearnedModelOptionsStoreInput,
) -> AcpRegistryLearnedModelOptionsStore {
    let file_path = PathBuf::from(&input.cache_dir).join(format!(
        "acp-model-options-{}.json",
        hash(&Value::String(input.instance_id))
    ));
    let mut binding_object = Map::new();
    binding_object.insert("source".to_owned(), json!(input.settings.source));
    binding_object.insert("agentId".to_owned(), json!(input.settings.agent_id));
    binding_object.insert("commandPath".to_owned(), json!(input.settings.command_path));
    binding_object.insert("commandArgs".to_owned(), json!(input.settings.command_args));
    binding_object.insert(
        "distribution".to_owned(),
        serde_json::to_value(input.settings.distribution).unwrap_or(Value::Null),
    );
    let binding = hash(&Value::Object(binding_object));
    let saved = fs::read_to_string(&file_path)
        .ok()
        .and_then(|raw| decode_stored(&raw))
        .filter(|(saved_binding, _, _)| saved_binding == &binding)
        .map(|(_, version, models)| SavedLearnedState { version, models });
    AcpRegistryLearnedModelOptionsStore {
        file_path,
        binding,
        state: Mutex::new(LearnedState {
            version: None,
            models: BTreeMap::new(),
            saved,
        }),
        lock: Mutex::new(()),
    }
}

/// `acpRegistryCurrentModelOptions`: the session's model and the options only it has.
pub fn acp_registry_current_model_options(
    configuration: &AcpRegistryLiveConfiguration,
) -> Option<(String, Vec<ProviderOptionDescriptor>)> {
    let model_id = configuration.current_model_id.as_ref()?;
    // An empty report without a model select is a placeholder, not a statement about the model.
    if configuration.config_options.is_empty()
        && configuration.models_from_model_select != Some(true)
    {
        return None;
    }
    let model_option_ids = configuration
        .model_option_ids
        .as_deref()
        .unwrap_or_default();
    let options = configuration
        .config_options
        .iter()
        .filter(|option| {
            let id = json!(option)["id"].clone();
            model_option_ids.iter().any(|owned| id == owned.as_str())
        })
        .cloned()
        .collect();
    Some((model_id.clone(), options))
}

fn descriptors_of(model: &Value) -> Vec<Value> {
    model["capabilities"]["optionDescriptors"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Adds learned options to models that are not the session's own and lack them.
pub fn with_acp_registry_learned_model_options(
    mut provider: Map<String, Value>,
    learned: &AcpRegistryLearnedModelOptions,
) -> Map<String, Value> {
    if learned.is_empty() {
        return provider;
    }
    let Some(models) = provider.get_mut("models").and_then(Value::as_array_mut) else {
        return provider;
    };
    for model in models {
        if model["isCustom"] == true || model["isDefault"] == true {
            continue;
        }
        let Some(options) = model["slug"].as_str().and_then(|slug| learned.get(slug)) else {
            continue;
        };
        let mut current = descriptors_of(model);
        // Levels the model advertises itself (`_meta`) keep their place.
        let missing: Vec<Value> = options
            .iter()
            .map(|option| json!(option))
            .filter(|option| !current.iter().any(|known| known["id"] == option["id"]))
            .collect();
        if missing.is_empty() {
            continue;
        }
        current.extend(missing);
        model["capabilities"] = json!({ "optionDescriptors": current });
    }
    provider
}

/// Visible models whose options no session has reported yet: favorites first, then the user's
/// model order, then the agent's. Models that advertise their levels are skipped.
pub fn acp_registry_models_to_discover(
    provider: &Map<String, Value>,
    settings: &Value,
    learned: &AcpRegistryLearnedModelOptions,
) -> Vec<String> {
    let instance_id = provider
        .get("instanceId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let preferences = &settings["providerModelPreferences"][instance_id];
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let hidden = strings(&preferences["hiddenModels"]);
    let order = strings(&preferences["modelOrder"]);
    let favorites: Vec<&str> = settings["favorites"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|favorite| favorite["provider"] == instance_id)
        .filter_map(|favorite| favorite["model"].as_str())
        .collect();
    let models = provider
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut unread: Vec<(usize, usize, usize, String)> = models
        .iter()
        .enumerate()
        .filter_map(|(catalog_rank, model)| {
            let slug = model["slug"].as_str()?;
            let skipped = model["isCustom"] == true
                || model["isDefault"] == true
                || hidden.iter().any(|hidden| hidden == slug)
                || learned.contains_key(slug)
                || descriptors_of(model)
                    .iter()
                    .any(|option| option["type"] == "select" && option["role"] == "reasoning");
            let favorite_rank = favorites
                .iter()
                .rposition(|favorite| *favorite == slug)
                .unwrap_or(usize::MAX);
            let order_rank = order
                .iter()
                .rposition(|ordered| ordered == slug)
                .unwrap_or(usize::MAX);
            (!skipped).then(|| (favorite_rank, order_rank, catalog_rank, slug.to_owned()))
        })
        .collect();
    unread.sort();
    unread.into_iter().map(|(.., slug)| slug).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::provider_options::{
        BooleanProviderOptionDescriptor, BooleanType, ProviderOptionDescriptor,
    };

    fn settings() -> AcpRegistrySettings {
        AcpRegistrySettings {
            agent_id: "devin".to_owned(),
            ..AcpRegistrySettings::default()
        }
    }

    fn input(cache_dir: &str) -> AcpRegistryLearnedModelOptionsStoreInput {
        AcpRegistryLearnedModelOptionsStoreInput {
            cache_dir: cache_dir.to_owned(),
            instance_id: "acp_devin".to_owned(),
            settings: settings(),
        }
    }

    fn option(id: &str) -> ProviderOptionDescriptor {
        ProviderOptionDescriptor::Boolean(BooleanProviderOptionDescriptor {
            id: id.to_owned(),
            label: "Fast".to_owned(),
            description: None,
            kind: BooleanType::Boolean,
            current_value: None,
        })
    }

    #[test]
    fn set_version_restores_saved_models_for_the_same_agent_version() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let store = make_acp_registry_learned_model_options_store(input(&cache_dir));
        assert!(store.get().is_empty());
        store.learn(
            "model-a",
            vec![option("thought_level")],
            LearnedOptionSource::Live,
        );
        store.set_version(Some("1.0.0".to_owned()));
        let restored = make_acp_registry_learned_model_options_store(input(&cache_dir));
        restored.set_version(None);
        assert!(restored.get().is_empty());
        restored.set_version(Some("1.0.0".to_owned()));
        assert_eq!(
            restored.get().get("model-a").map(Vec::as_slice),
            Some([option("thought_level")].as_slice())
        );
        restored.set_version(Some("2.0.0".to_owned()));
        assert!(restored.get().is_empty());
    }

    #[test]
    fn set_version_keeps_models_learned_before_the_version_was_known() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let store = make_acp_registry_learned_model_options_store(input(&cache_dir));
        store.learn("model-a", vec![option("a")], LearnedOptionSource::Live);
        store.set_version(Some("1.0.0".to_owned()));
        assert_eq!(store.get().len(), 1);
        store.set_version(Some("1.0.0".to_owned()));
        assert_eq!(store.get().len(), 1);
    }

    #[test]
    fn live_learn_replaces_but_discovered_does_not_overwrite_existing_options() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let store = make_acp_registry_learned_model_options_store(input(&cache_dir));
        store.learn("model-a", vec![option("a")], LearnedOptionSource::Live);
        store.learn(
            "model-a",
            vec![option("b")],
            LearnedOptionSource::Discovered,
        );
        assert_eq!(
            store.get().get("model-a").map(Vec::as_slice),
            Some([option("a")].as_slice())
        );
        store.learn("model-a", vec![option("b")], LearnedOptionSource::Live);
        assert_eq!(
            store.get().get("model-a").map(Vec::as_slice),
            Some([option("b")].as_slice())
        );
    }

    #[test]
    fn clear_empties_models_and_ignores_a_different_binding_or_damaged_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let store = make_acp_registry_learned_model_options_store(input(&cache_dir));
        store.learn("model-a", vec![option("a")], LearnedOptionSource::Live);
        store.set_version(Some("1.0.0".to_owned()));
        store.clear();
        let restored = make_acp_registry_learned_model_options_store(input(&cache_dir));
        restored.set_version(Some("1.0.0".to_owned()));
        assert!(restored.get().is_empty());

        let mut different = input(&cache_dir);
        different.settings.agent_id = "other-agent".to_owned();
        let other = make_acp_registry_learned_model_options_store(different);
        assert!(other.get().is_empty());

        for entry in fs::read_dir(temp.path()).expect("read dir").flatten() {
            fs::write(entry.path(), "invalid").expect("damage file");
        }
        let damaged = make_acp_registry_learned_model_options_store(input(&cache_dir));
        assert!(damaged.get().is_empty());
    }

    #[test]
    fn hash_and_decode_stored_match_the_json_shape() {
        let value = json!({"source":"local","agentId":"devin"});
        assert_eq!(hash(&value).len(), 64);
        assert!(decode_stored("invalid").is_none());
        let decoded =
            decode_stored(r#"{"binding":"b","version":null,"models":{}}"#).expect("decode stored");
        assert_eq!(decoded.0, "b");
        assert!(decoded.1.is_none());
        assert!(decoded.2.is_empty());
    }
}
