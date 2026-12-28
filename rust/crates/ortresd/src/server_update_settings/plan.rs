//! What an update makes of the settings, without writing anything.

use std::collections::HashSet;
use std::sync::LazyLock;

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
    if !secret_provider_writes_allowed(&update.patch) {
        return None;
    }
    let mut updated = apply_server_settings_patch(current.as_object()?, &update.patch);
    if let Some(mutation) = &update.instance_mutation {
        mutate_instance(&mut updated, mutation)?;
    }
    let updated = with_echoed_secret_references(&current, &Value::Object(updated));
    let updated = without_redirected_simlock_tokens(&current, &updated);
    let updated = normalize(&updated)?;
    let updated = without_removed_secret_provider_references(&current, &updated);
    let (blanked, secret_changes) = persist(&current, &updated);
    let next = normalize(&blanked)?;
    let text = file_text(&next)?;
    (load(&text)? == next).then_some(Plan {
        text,
        secret_changes,
    })
}

/// `loadSettingsFromDisk`, for a file `answer_from_file` answers for: nothing is migrated there.
fn load(text: &str) -> Option<Value> {
    let mut file = parse_lenient_json(text)?;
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

fn fold_instances(settings: &mut Map<String, Value>) {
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

/// `ensureProviderInstanceMutationAllowed` and `applyProviderInstanceMutation`.
fn mutate_instance(settings: &mut Map<String, Value>, mutation: &Value) -> Option<()> {
    let instances = settings.get_mut("providerInstances")?.as_object_mut()?;
    let id = mutation["instanceId"].as_str()?;
    match mutation["operation"].as_str()? {
        "remove" => {
            instances.shift_remove(id);
        }
        "create" if instances.contains_key(id) => return None,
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
/// instead of the decoded ones: the two only differ inside values without a default.
fn file_text(settings: &Value) -> Option<String> {
    let encoded = encode_server_settings(settings)?;
    let defaults = encode_server_settings(default_server_settings())?;
    let sparse = without_defaults(&encoded, Some(&defaults)).unwrap_or(Value::Object(Map::new()));
    let mut text = serde_json::to_string_pretty(&sparse).ok()?;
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
