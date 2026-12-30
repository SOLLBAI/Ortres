//! What an update makes of the settings, without writing anything.

use std::collections::HashSet;
use std::sync::LazyLock;

use ortres_shared::js_json;
use ortres_shared::server_settings_pick_override_keys::{
    apply_server_settings_patch, normalize_idle_compaction, normalize_legacy_project_overrides,
};
use serde_json::{Map, Value};

use super::Update;
use super::secrets::{SecretChange, persist};
use crate::lenient_json::parse_lenient_json;
use crate::server_settings::fold_enabled_flags;
use crate::server_settings_codec::{
    decode_server_settings, default_server_settings, encode_server_settings,
};
use crate::settings_secrets::{
    with_echoed_secret_references, without_redirected_simlock_tokens,
    without_removed_secret_provider_references,
};

pub struct Plan {
    /// The new `settings.json`.
    pub text: String,
    pub secret_changes: Vec<SecretChange>,
}

/// `None` where Node refuses the change, or where the file would not read back as the settings it
/// was written from.
pub fn plan(text: &str, update: &Update) -> Option<Plan> {
    let current = load(text)?;
    let (next, secret_changes) = updated(&current, update).ok()?;
    let text = file_text(&next, &Map::new())?;
    (load(&text)? == next).then_some(Plan {
        text,
        secret_changes,
    })
}

/// Why Node refuses a change.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    SecretProvider,
    /// A new provider instance whose id is taken.
    Instance(String),
    Invalid,
}

/// The settings after `update`, as the file holds them, and what that takes in the secret store.
pub fn updated(current: &Value, update: &Update) -> Result<(Value, Vec<SecretChange>), Refused> {
    if !secret_provider_writes_allowed(&update.patch) {
        return Err(Refused::SecretProvider);
    }
    if let Some(id) = update
        .instance_mutation
        .as_ref()
        .and_then(|mutation| taken_instance(current, mutation))
    {
        return Err(Refused::Instance(id));
    }
    applied(current, update).ok_or(Refused::Invalid)
}

fn applied(current: &Value, update: &Update) -> Option<(Value, Vec<SecretChange>)> {
    let mut updated = apply_server_settings_patch(current.as_object()?, &update.patch);
    if let Some(mutation) = &update.instance_mutation {
        mutate_instance(&mut updated, mutation)?;
    }
    let updated = with_echoed_secret_references(current, &Value::Object(updated));
    let updated = without_redirected_simlock_tokens(current, &updated);
    let updated = normalize(&updated)?;
    let updated = without_removed_secret_provider_references(current, &updated);
    let (blanked, secret_changes) = persist(current, &updated);
    Some((normalize(&blanked)?, secret_changes))
}

fn load(text: &str) -> Option<Value> {
    decode_file(parse_lenient_json(text)?)
}

/// The settings a file holds, before `loadSettingsFromDisk` migrates any of them.
pub fn decode_file(mut file: Value) -> Option<Value> {
    read_retired_streaming_mode(&mut file);
    for overrides in file
        .get_mut("projectSettingsOverrides")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(Map::values_mut)
    {
        read_retired_streaming_mode(overrides);
    }
    let Value::Object(mut settings) = decode_server_settings(&file)? else {
        return None;
    };
    // `withStoredTextGenerationIntent`.
    if file.get("textGenerationModelSelection").is_some()
        && file.get("textGenerationModelSelectionExplicit").is_none()
    {
        settings.insert(
            "textGenerationModelSelectionExplicit".to_owned(),
            Value::Bool(true),
        );
    }
    normalize_idle_compaction(&mut settings);
    fold_instances(&mut settings);
    Some(Value::Object(settings))
}

/// `PersistedResponseStreamingMode`.
fn read_retired_streaming_mode(settings: &mut Value) {
    if let Some(mode) = settings
        .get_mut("responseStreamingMode")
        .filter(|mode| mode.as_str() == Some("token"))
    {
        *mode = Value::from("paragraph");
    }
}

pub fn fold_instances(settings: &mut Map<String, Value>) {
    if let Some(Value::Object(instances)) = settings.get_mut("providerInstances") {
        *instances = fold_enabled_flags(std::mem::take(instances));
    }
}

/// `normalizeServerSettings`.
fn normalize(settings: &Value) -> Option<Value> {
    let Value::Object(mut settings) = decode_server_settings(&encode_server_settings(settings)?)?
    else {
        return None;
    };
    fold_instances(&mut settings);
    normalize_idle_compaction(&mut settings);
    normalize_legacy_project_overrides(&mut settings);
    Some(Value::Object(settings))
}

/// `ensureSecretProviderWritesAllowed`: only a kind this server has loaded, with a config it can
/// check.
fn secret_provider_writes_allowed(patch: &Map<String, Value>) -> bool {
    patch
        .get("secretProviders")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
        .filter(|entry| !entry.is_null())
        .all(|entry| {
            entry["kind"] == "one_password"
                && entry["config"]["account"]
                    .as_str()
                    .is_some_and(is_one_password_account)
        })
}

/// `OnePasswordAccount` (packages/secret-provider-onepassword).
fn is_one_password_account(account: &str) -> bool {
    account.len() <= 253
        && account.starts_with(|c: char| c.is_ascii_alphanumeric())
        && account
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `ensureProviderInstanceMutationAllowed`: the id it refuses.
fn taken_instance(current: &Value, mutation: &Value) -> Option<String> {
    let id = mutation["instanceId"].as_str()?;
    let taken = mutation["operation"] == "create"
        && current["providerInstances"]
            .as_object()
            .is_some_and(|instances| instances.contains_key(id));
    taken.then(|| id.to_owned())
}

/// `applyProviderInstanceMutation`.
fn mutate_instance(settings: &mut Map<String, Value>, mutation: &Value) -> Option<()> {
    let instances = settings.get_mut("providerInstances")?.as_object_mut()?;
    let id = mutation["instanceId"].as_str()?;
    match mutation["operation"].as_str()? {
        "remove" => {
            instances.shift_remove(id);
        }
        _ => {
            instances.insert(id.to_owned(), mutation["instance"].clone());
        }
    }
    Some(())
}

/// `ATOMIC_SETTINGS_KEYS`: written whole or not at all, at any depth.
static ATOMIC_KEYS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    let empty_by_default = default_server_settings()
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, value)| value.is_null())
        .map(|(key, _)| key.as_str());
    [
        "backgroundActivity",
        "automaticGitFetchInterval",
        "providerHealthRefreshInterval",
        "sourceControlWriterModelSelection",
        "reviewGuideModelSelection",
        "textGenerationModelSelection",
        "fallbackModelSelection",
        "pullRequestMergeMethod",
    ]
    .into_iter()
    .chain(empty_by_default)
    .collect()
});

/// The file `writeSettingsAtomically` writes. The defaults are left out of the encoded settings
/// instead of the decoded ones: the two only differ inside values without a default. `unknown` are
/// the keys of the file that no setting has.
pub fn file_text(settings: &Value, unknown: &Map<String, Value>) -> Option<String> {
    let encoded = encode_server_settings(settings)?;
    let defaults = encode_server_settings(default_server_settings())?;
    let mut file = match without_defaults(&encoded, Some(&defaults)) {
        Some(Value::Object(sparse)) => sparse,
        _ => Map::new(),
    };
    file.extend(unknown.clone());
    let file = js_json::in_key_order(&Value::Object(file));
    let mut text = js_json::stringify_pretty(&file).ok()?;
    text.push('\n');
    Some(text)
}

/// `stripDefaultServerSettings`.
fn without_defaults(current: &Value, default: Option<&Value>) -> Option<Value> {
    if let (Value::Object(current), Some(Value::Object(defaults))) = (current, default) {
        let sparse: Map<String, Value> = current
            .iter()
            .filter_map(|(key, value)| {
                let default = defaults.get(key);
                let kept = if ATOMIC_KEYS.contains(key.as_str()) {
                    (Some(value) != default).then(|| value.clone())
                } else {
                    without_defaults(value, default)
                };
                Some((key.clone(), kept?))
            })
            .collect();
        return (!sparse.is_empty()).then_some(Value::Object(sparse));
    }
    (Some(current) != default).then(|| current.clone())
}
