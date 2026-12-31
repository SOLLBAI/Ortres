//! The environments this app was paired with. Their session tokens live in a file of their own
//! beside the preferences, which only this user may read where the system knows such files.

use std::path::PathBuf;

use ortres_client::connection::AccessToken;
use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};

use super::preferences::PreferencesError;

pub(super) const FILE: &str = "environments.json";

/// Has no `Debug`, as it holds a token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedEnvironment {
    pub id: String,
    pub label: String,
    pub address: String,
    pub enabled: bool,
    token: String,
}

impl SavedEnvironment {
    pub fn new(id: String, label: String, address: String, token: &AccessToken) -> Self {
        Self {
            id,
            label,
            address,
            enabled: true,
            token: token.expose().to_owned(),
        }
    }

    pub(super) fn token(&self) -> &str {
        &self.token
    }
}

#[derive(Default)]
pub(super) struct SavedEnvironments {
    /// `None` keeps the list in memory only.
    path: Option<PathBuf>,
    pub list: Vec<SavedEnvironment>,
}

impl SavedEnvironments {
    /// A file that cannot be read or parsed is left alone and nothing is saved over it.
    pub fn load(path: PathBuf) -> (Self, Option<PreferencesError>) {
        let list = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(list) => list,
                Err(_) => return (Self::default(), Some(PreferencesError::Invalid)),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return (Self::default(), Some(PreferencesError::Read(error))),
        };
        let saved = Self {
            path: Some(path),
            list,
        };
        (saved, None)
    }

    pub fn save(&self) -> Result<(), PreferencesError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = serde_json::to_string(&self.list).map_err(|_| PreferencesError::Invalid)?;
        write_file_string_atomically(path, &text).map_err(PreferencesError::Write)
    }

    /// Pairing again replaces the address and the token of an environment in its place.
    pub fn put(&mut self, environment: SavedEnvironment) {
        match self.list.iter_mut().find(|it| it.id == environment.id) {
            Some(known) => *known = environment,
            None => self.list.push(environment),
        }
    }
}
