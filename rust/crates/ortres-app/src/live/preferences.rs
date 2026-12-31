//! This app's own preferences, under the web app's `ClientSettings` names. They live in the
//! app's config folder, never in a server's `userdata`. The same file as the older Rust window
//! (`ortres-desktop/src/views/settings/store.rs`).

use std::path::{Path, PathBuf};

use ortres_paths::expand_home_path;
use ortres_shared::atomic_write::write_file_string_atomically;
use serde_json::{Map, Value};

const FOLDER: &str = "ortres-native";
const FILE: &str = "client-settings.json";

#[derive(Debug, thiserror::Error)]
pub enum PreferencesError {
    #[error("Could not read the settings file: {0}")]
    Read(#[source] std::io::Error),
    #[error("The settings file is not valid; changes will not be saved.")]
    Invalid,
    #[error("Could not save the settings: {0}")]
    Write(#[source] std::io::Error),
}

/// Where the file goes: the platform's per-user config folder.
pub(super) fn default_path(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    let base = if cfg!(windows) {
        set("APPDATA")?
    } else if cfg!(target_os = "macos") {
        expand_home_path("~/Library/Application Support", &set("HOME")?)
    } else {
        match set("XDG_CONFIG_HOME") {
            Some(base) => base,
            None => expand_home_path("~/.config", &set("HOME")?),
        }
    };
    Some(Path::new(&base).join(FOLDER).join(FILE))
}

/// The preferences held now. Keys this version does not know are kept.
#[derive(Debug, Default)]
pub struct Preferences {
    /// `None` keeps changes in memory only.
    path: Option<PathBuf>,
    values: Value,
}

impl Preferences {
    /// A file that cannot be read or parsed is left alone: defaults apply and nothing is saved
    /// over it.
    pub fn load(path: PathBuf) -> (Self, Option<PreferencesError>) {
        let values = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Map<String, Value>>(&text) {
                Ok(values) => values,
                Err(_) => return (Self::default(), Some(PreferencesError::Invalid)),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(error) => return (Self::default(), Some(PreferencesError::Read(error))),
        };
        let preferences = Self {
            path: Some(path),
            values: Value::Object(values),
        };
        (preferences, None)
    }

    /// Every stored value; a key that was never changed is missing.
    pub fn values(&self) -> &Value {
        &self.values
    }

    /// Applies at once, even when saving fails.
    /// Another file of this app, in the folder of the preferences.
    pub fn beside(&self, name: &str) -> Option<PathBuf> {
        Some(self.path.as_ref()?.with_file_name(name))
    }

    pub(super) fn set(&mut self, changes: &[(&str, Value)]) -> Result<(), PreferencesError> {
        if !self.values.is_object() {
            self.values = Value::Object(Map::new());
        }
        if let Some(values) = self.values.as_object_mut() {
            for (key, value) in changes {
                values.insert((*key).to_owned(), value.clone());
            }
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_file_string_atomically(path, &self.values.to_string())
            .map_err(PreferencesError::Write)
    }
}
