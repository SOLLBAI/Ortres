//! `persistSettingsSecrets`, `applySettingsSecretChanges` and `rollbackSettingsSecretWrites`
//! (apps/server/src/serverSettings.ts). Nothing here prints a value: the types that hold one have
//! no `Debug`.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::settings_secrets::{
    SecretValue, SettingsSecret, map_settings_secrets, with_echoed_secret_references,
};

/// `SecretChange`: `value` is what to store, and `None` removes the secret.
pub struct SecretChange {
    pub secret_name: String,
    pub value: Option<Vec<u8>>,
    pub provider_instance_id: Option<String>,
    pub environment_variable: Option<String>,
    /// The new settings have no row for it any more.
    pub stale: bool,
}

impl SecretChange {
    fn new(secret: &SettingsSecret, value: Option<Vec<u8>>) -> Self {
        Self {
            secret_name: secret.secret_name.clone(),
            value,
            provider_instance_id: secret.provider_instance_id.clone(),
            environment_variable: secret.environment_variable.clone(),
            stale: false,
        }
    }
}

/// Where the secrets are kept.
pub trait SecretFiles {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError>;
    fn set(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError>;
    fn remove(&self, name: &str) -> Result<(), SecretStoreError>;
}

impl SecretFiles for ServerSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        self.get(name)
    }

    fn set(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        self.set(name, value)
    }

    fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        self.remove(name)
    }
}

/// Why no change was made.
pub enum NotApplied<'a> {
    LockLost,
    Read(&'a SecretChange, SecretStoreError),
    Write(&'a SecretChange, SecretStoreError),
}

/// `next` as the file holds it, with each secret blanked, and what that takes in the store.
pub fn persist(current: &Value, next: &Value) -> (Value, Vec<SecretChange>) {
    let keep = |secret: &SettingsSecret| SecretValue {
        value: secret.value.clone(),
        redacted: secret.redacted,
    };
    // Only sensitive rows own a stored secret; a plain duplicate must not hide one from cleanup.
    let mut previous: Vec<SettingsSecret> = Vec::new();
    let mut inline_values = HashMap::new();
    map_settings_secrets(current, |secret| {
        if secret.sensitive {
            previous.push(secret.clone());
            if !secret.redacted && !secret.value.is_empty() {
                inline_values.insert(secret.secret_name.clone(), secret.value.clone());
            }
        }
        keep(secret)
    });

    let mut changes: Vec<SecretChange> = Vec::new();
    let mut inline_writes: Vec<SecretChange> = Vec::new();
    let mut kept = HashSet::new();
    let mut written = HashSet::new();
    let blank = |redacted| SecretValue {
        value: String::new(),
        redacted,
    };
    let settings = map_settings_secrets(&with_echoed_secret_references(current, next), |secret| {
        let name = secret.secret_name.clone();
        if !secret.sensitive {
            changes.push(SecretChange::new(secret, None));
            return SecretValue {
                value: secret.value.clone(),
                redacted: false,
            };
        }
        if secret.redacted {
            if let Some(value) = inline_values.get(&name)
                && !inline_writes.iter().any(|write| write.secret_name == name)
            {
                inline_writes.push(SecretChange::new(secret, Some(value.clone().into_bytes())));
            }
            kept.insert(name);
            return blank(true);
        }
        if secret.value.is_empty() {
            changes.push(SecretChange::new(secret, None));
            return blank(false);
        }
        written.insert(name);
        let value = secret.value.clone().into_bytes();
        changes.push(SecretChange::new(secret, Some(value)));
        blank(true)
    });
    // An inline value from an older file only moves to the store when no row of this save
    // replaces it.
    for write in inline_writes {
        if !written.contains(&write.secret_name) {
            changes.push(write);
        }
    }
    for secret in previous {
        let named = |change: &SecretChange| change.secret_name == secret.secret_name;
        if !kept.contains(&secret.secret_name) && !changes.iter().any(named) {
            changes.push(SecretChange {
                stale: true,
                ..SecretChange::new(&secret, None)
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
    store: &(impl SecretFiles + ?Sized),
    changes: &'a [SecretChange],
    still_held: impl Fn() -> bool,
) -> Result<WrittenSecrets<'a>, NotApplied<'a>> {
    let mut written = WrittenSecrets(Vec::new());
    for change in changes {
        let made = if still_held() {
            written.make(store, change)
        } else {
            Err(NotApplied::LockLost)
        };
        if let Err(error) = made {
            written.roll_back(store);
            return Err(error);
        }
    }
    Ok(written)
}

fn set(
    store: &(impl SecretFiles + ?Sized),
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
        store: &(impl SecretFiles + ?Sized),
        change: &'a SecretChange,
    ) -> Result<(), NotApplied<'a>> {
        let previous = store
            .get(&change.secret_name)
            .map_err(|error| NotApplied::Read(change, error))?;
        // A store operation may change the file before it reports an error.
        self.0.push(Written { change, previous });
        set(store, &change.secret_name, change.value.as_deref())
            .map_err(|error| NotApplied::Write(change, error))
    }

    /// Puts back what the changes replaced, the last one first. A secret that no longer holds
    /// what was written here is left alone: with the lock lost, Node may have saved it since.
    pub fn roll_back(self, store: &(impl SecretFiles + ?Sized)) {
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
