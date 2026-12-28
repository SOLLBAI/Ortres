//! `persistSettingsSecrets`, `applySettingsSecretChanges` and `rollbackSettingsSecretWrites`
//! (apps/server/src/serverSettings.ts). Nothing here prints a value: the types that hold one have
//! no `Debug`.

use std::collections::{HashMap, HashSet};

use ortres_protocol::Failure;
use serde_json::Value;

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::methods::{HandBack, hand_back_because};
use crate::settings_secrets::{
    SecretValue, SettingsSecret, map_settings_secrets, with_echoed_secret_references,
};
use crate::shared_file_turn::StillHeld;

/// `SecretChange`: `value` is what to store, and `None` removes the secret.
pub struct SecretChange {
    pub secret_name: String,
    pub value: Option<Vec<u8>>,
}

/// `next` as the file holds it, with each secret blanked, and what that takes in the store.
pub fn persist(current: &Value, next: &Value) -> (Value, Vec<SecretChange>) {
    let keep = |secret: &SettingsSecret| SecretValue {
        value: secret.value.clone(),
        redacted: secret.redacted,
    };
    // Only sensitive rows own a stored secret; a plain duplicate must not hide one from cleanup.
    let mut previous = Vec::new();
    let mut inline_values = HashMap::new();
    map_settings_secrets(current, |secret| {
        if secret.sensitive {
            previous.push(secret.secret_name.clone());
            if !secret.redacted && !secret.value.is_empty() {
                inline_values.insert(secret.secret_name.clone(), secret.value.clone());
            }
        }
        keep(secret)
    });

    let mut changes: Vec<SecretChange> = Vec::new();
    let mut inline_writes: Vec<(String, String)> = Vec::new();
    let mut kept = HashSet::new();
    let mut written = HashSet::new();
    let blank = |redacted| SecretValue {
        value: String::new(),
        redacted,
    };
    let settings = map_settings_secrets(&with_echoed_secret_references(current, next), |secret| {
        let name = secret.secret_name.clone();
        if !secret.sensitive {
            changes.push(SecretChange {
                secret_name: name,
                value: None,
            });
            return SecretValue {
                value: secret.value.clone(),
                redacted: false,
            };
        }
        if secret.redacted {
            if let Some(value) = inline_values.get(&name)
                && !inline_writes.iter().any(|(written, _)| *written == name)
            {
                inline_writes.push((name.clone(), value.clone()));
            }
            kept.insert(name);
            return blank(true);
        }
        if secret.value.is_empty() {
            changes.push(SecretChange {
                secret_name: name,
                value: None,
            });
            return blank(false);
        }
        written.insert(name.clone());
        changes.push(SecretChange {
            secret_name: name,
            value: Some(secret.value.clone().into_bytes()),
        });
        blank(true)
    });
    // An inline value from an older file only moves to the store when no row of this save
    // replaces it.
    for (secret_name, value) in inline_writes {
        if !written.contains(&secret_name) {
            changes.push(SecretChange {
                secret_name,
                value: Some(value.into_bytes()),
            });
        }
    }
    for secret_name in previous {
        let named = |change: &SecretChange| change.secret_name == secret_name;
        if !kept.contains(&secret_name) && !changes.iter().any(named) {
            changes.push(SecretChange {
                secret_name,
                value: None,
            });
        }
    }
    // A redacted row still claims its stored secret, so a duplicate row must not remove it.
    changes.retain(|change| change.value.is_some() || !kept.contains(&change.secret_name));
    (settings, changes)
}

struct Written<'a> {
    change: &'a SecretChange,
    previous: Option<Vec<u8>>,
}

/// The changes made so far, the last one possibly in part.
pub struct WrittenSecrets<'a>(Vec<Written<'a>>);

/// Makes the changes, or none of them.
pub fn apply<'a>(
    store: &ServerSecretStore,
    changes: &'a [SecretChange],
    still_held: &StillHeld,
) -> Result<WrittenSecrets<'a>, Failure> {
    let mut written = WrittenSecrets(Vec::new());
    for change in changes {
        if let Err(failure) = written.make(store, change, still_held) {
            written.roll_back(store);
            return Err(failure);
        }
    }
    Ok(written)
}

fn set(
    store: &ServerSecretStore,
    secret_name: &str,
    value: Option<&[u8]>,
) -> Result<(), SecretStoreError> {
    match value {
        Some(value) => store.set(secret_name, value),
        None => store.remove(secret_name),
    }
}

impl<'a> WrittenSecrets<'a> {
    fn make(
        &mut self,
        store: &ServerSecretStore,
        change: &'a SecretChange,
        still_held: &StillHeld,
    ) -> Result<(), Failure> {
        if !still_held() {
            return Err(hand_back_because(HandBack::Lease));
        }
        let failed = |_| hand_back_because(HandBack::Io);
        let previous = store.get(&change.secret_name).map_err(failed)?;
        // A store operation may change the file before it reports an error.
        self.0.push(Written { change, previous });
        set(store, &change.secret_name, change.value.as_deref()).map_err(failed)
    }

    /// Puts back what the changes replaced, the last one first. A secret that no longer holds
    /// what was written here is left alone: with the lock lost, Node may have saved it since.
    pub fn roll_back(self, store: &ServerSecretStore) {
        for Written { change, previous } in self.0.into_iter().rev() {
            let name = &change.secret_name;
            if store.get(name).is_ok_and(|stored| stored != change.value) {
                continue;
            }
            if let Err(error) = set(store, name, previous.as_deref()) {
                tracing::warn!(error = error.tag(), "failed to roll back settings secret");
            }
        }
    }
}
