#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/authenticationState.ts`.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::settings::{AcpRegistrySettings, is_local_acp_source};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInstanceEnvironmentEntry {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpRegistryAuthenticationStateInput {
    pub cache_dir: String,
    pub instance_id: String,
    pub settings: AcpRegistrySettings,
    pub environment: Vec<ProviderInstanceEnvironmentEntry>,
    pub process_environment: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredState {
    binding: String,
    authenticated: bool,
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

fn binding_hash(input: &AcpRegistryAuthenticationStateInput) -> String {
    let mut map = Map::new();
    if is_local_acp_source(&input.settings.source) {
        map.insert("source".to_owned(), json!(input.settings.source));
        map.insert("commandArgs".to_owned(), json!(input.settings.command_args));
    }
    map.insert("agentId".to_owned(), json!(input.settings.agent_id));
    map.insert("commandPath".to_owned(), json!(input.settings.command_path));
    map.insert(
        "distribution".to_owned(),
        serde_json::to_value(input.settings.distribution).unwrap_or(Value::Null),
    );
    map.insert(
        "authMethodId".to_owned(),
        json!(input.settings.auth_method_id),
    );
    let mut environment = input.environment.clone();
    environment.sort_by(|left, right| left.name.cmp(&right.name));
    let environment_values: Vec<Value> = environment
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
        .collect();
    map.insert("environment".to_owned(), Value::Array(environment_values));
    let profiles = [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ]
    .iter()
    .map(|name| {
        input
            .process_environment
            .get(*name)
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null)
    })
    .collect();
    map.insert("profiles".to_owned(), Value::Array(profiles));
    hash(&Value::Object(map))
}

type WarningSink = Arc<dyn Fn(&str) + Send + Sync>;

fn default_warning_sink() -> WarningSink {
    Arc::new(|message| {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "{message}");
    })
}

pub struct AcpRegistryAuthenticationState {
    file_path: PathBuf,
    binding: String,
    confirmed: Mutex<bool>,
    lock: Mutex<()>,
    warning_sink: WarningSink,
}

impl AcpRegistryAuthenticationState {
    fn persist(&self, authenticated: bool) {
        let contents = serde_json::to_string(&StoredState {
            binding: self.binding.clone(),
            authenticated,
        })
        .unwrap_or_default();
        // Matches `Effect.tapError(() => Effect.logWarning("Could not save ACP sign-in confirmation."))` + `Effect.ignore`.
        if write_file_string_atomically(&self.file_path, &contents).is_err() {
            (self.warning_sink)("Could not save ACP sign-in confirmation.");
        }
    }

    pub fn get(&self) -> bool {
        let confirmed = self
            .confirmed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *confirmed
    }

    pub fn set(&self, authenticated: bool) {
        let _permit = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut confirmed = self
                .confirmed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *confirmed = authenticated;
        }
        self.persist(authenticated);
    }
}

pub fn make_acp_registry_authentication_state(
    input: AcpRegistryAuthenticationStateInput,
) -> AcpRegistryAuthenticationState {
    let file_path = PathBuf::from(&input.cache_dir).join(format!(
        "acp-auth-{}.json",
        hash(&Value::String(input.instance_id.clone()))
    ));
    let binding = binding_hash(&input);
    let saved = fs::read_to_string(&file_path)
        .ok()
        .and_then(|contents| serde_json::from_str::<StoredState>(&contents).ok());
    let confirmed = saved
        .as_ref()
        .is_some_and(|state| state.binding == binding && state.authenticated);
    let state = AcpRegistryAuthenticationState {
        file_path,
        binding,
        confirmed: Mutex::new(confirmed),
        lock: Mutex::new(()),
        warning_sink: default_warning_sink(),
    };
    if let Some(saved) = saved
        && saved.binding != state.binding
    {
        state.persist(false);
    }
    state
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn settings() -> AcpRegistrySettings {
        AcpRegistrySettings {
            agent_id: "devin".to_owned(),
            ..AcpRegistrySettings::default()
        }
    }

    fn input(cache_dir: &str) -> AcpRegistryAuthenticationStateInput {
        AcpRegistryAuthenticationStateInput {
            cache_dir: cache_dir.to_owned(),
            instance_id: "acp_devin".to_owned(),
            settings: settings(),
            environment: Vec::new(),
            process_environment: HashMap::from([("HOME".to_owned(), "/home/test".to_owned())]),
        }
    }

    #[test]
    fn restores_explicit_sign_in_across_driver_recreation_and_server_restart() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let first_input = input(&cache_dir);
        let first = make_acp_registry_authentication_state(first_input.clone());
        assert!(!first.get());
        first.set(true);
        let mut cosmetic = first_input.clone();
        cosmetic.settings.custom_models = vec![json!("new-model")];
        let recreated = make_acp_registry_authentication_state(cosmetic);
        assert!(recreated.get());
        recreated.set(false);
        let restarted = make_acp_registry_authentication_state(first_input);
        assert!(!restarted.get());
    }

    #[test]
    fn does_not_carry_confirmation_to_a_different_agent_method_executable_or_credential_environment()
     {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let mut base = input(&cache_dir);
        base.environment = vec![ProviderInstanceEnvironmentEntry {
            name: "DEVIN_TOKEN".to_owned(),
            value: "test-only-token".to_owned(),
            sensitive: Some(true),
        }];
        let mut changes = Vec::new();
        {
            let mut changed = base.clone();
            changed.settings.agent_id = "other-agent".to_owned();
            changes.push(changed);
        }
        {
            let mut changed = base.clone();
            changed.settings.auth_method_id = "enterprise".to_owned();
            changes.push(changed);
        }
        {
            let mut changed = base.clone();
            changed.settings.command_path = "/other/devin".to_owned();
            changes.push(changed);
        }
        {
            let mut changed = base.clone();
            changed.environment[0].value = "different-token".to_owned();
            changes.push(changed);
        }
        {
            let mut changed = base.clone();
            changed
                .process_environment
                .insert("HOME".to_owned(), "/home/other".to_owned());
            changes.push(changed);
        }
        for change in changes {
            let signed_in = make_acp_registry_authentication_state(base.clone());
            signed_in.set(true);
            let changed = make_acp_registry_authentication_state(change);
            assert!(!changed.get());
            let restored_config = make_acp_registry_authentication_state(base.clone());
            assert!(!restored_config.get());
        }
        for entry in fs::read_dir(temp.path()).expect("read cache dir").flatten() {
            let contents = fs::read_to_string(entry.path()).expect("read state file");
            assert!(!contents.contains("test-only-token"));
            assert!(!contents.contains("different-token"));
        }
    }

    #[test]
    fn logs_a_warning_when_persisting_fails_and_keeps_in_memory_state() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let mut state = make_acp_registry_authentication_state(input(&cache_dir));
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&warnings);
        state.warning_sink = Arc::new(move |message| {
            captured
                .lock()
                .expect("warnings lock")
                .push(message.to_owned());
        });
        state.file_path = temp.path().to_path_buf();
        state.set(true);
        assert!(state.get());
        assert_eq!(
            warnings.lock().expect("warnings lock").as_slice(),
            ["Could not save ACP sign-in confirmation."]
        );
        assert!(state.file_path.is_dir());
    }

    #[test]
    fn ignores_damaged_confirmation_and_keeps_another_instance_independent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let cache_dir = temp.path().to_string_lossy().into_owned();
        let mut first_input = input(&cache_dir);
        first_input.process_environment = HashMap::new();
        let first = make_acp_registry_authentication_state(first_input.clone());
        first.set(true);
        let mut other_input = first_input.clone();
        other_input.instance_id = "acp_other".to_owned();
        let other = make_acp_registry_authentication_state(other_input);
        assert!(!other.get());
        for entry in fs::read_dir(temp.path()).expect("read cache dir").flatten() {
            fs::write(entry.path(), "invalid").expect("damage state file");
        }
        let restored = make_acp_registry_authentication_state(first_input);
        assert!(!restored.get());
    }
}
