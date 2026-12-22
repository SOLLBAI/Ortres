//! This app's own preferences, under the web app's `ClientSettings` names (the theme is the web
//! app's `localStorage` value). They live in the app's config folder, never in a server's
//! `userdata`.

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

/// One setting with a fixed set of values: its key and default.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    pub key: &'static str,
    pub default: &'static str,
}

pub const THEME: Choice = Choice {
    key: "theme",
    default: "system",
};
pub const LANGUAGE: Choice = Choice {
    key: "language",
    default: "en",
};
pub const TIMESTAMP_FORMAT: Choice = Choice {
    key: "timestampFormat",
    default: "locale",
};
pub const SEND_SHORTCUT: Choice = Choice {
    key: "sendShortcut",
    default: "enter",
};
pub const FOLLOW_UP_BEHAVIOR: Choice = Choice {
    key: "followUpBehavior",
    default: "steer",
};
pub const TOOL_CALL_VISIBILITY: Choice = Choice {
    key: "toolCallVisibility",
    default: "showAll",
};

/// A switch: its key and default.
#[derive(Clone, Copy, Debug)]
pub struct Flag {
    pub key: &'static str,
    pub default: bool,
}

pub const SHOW_SKILLS_IN_SLASH_MENU: Flag = Flag {
    key: "showSkillsInSlashMenu",
    default: true,
};
pub const CONFIRM_THREAD_ARCHIVE: Flag = Flag {
    key: "confirmThreadArchive",
    default: false,
};
pub const CONFIRM_THREAD_DELETE: Flag = Flag {
    key: "confirmThreadDelete",
    default: true,
};

/// The keys of the sidebar's closed project folders.
pub const COLLAPSED_PROJECTS: &str = "sidebarCollapsedProjects";

/// Where the file goes: the platform's per-user config folder.
pub fn default_path(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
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
pub struct ClientSettings {
    /// `None` keeps changes in memory only.
    path: Option<PathBuf>,
    values: Map<String, Value>,
}

impl ClientSettings {
    /// A file that cannot be read or parsed is left alone: defaults apply and nothing is saved
    /// over it.
    pub fn load(path: PathBuf) -> (Self, Option<PreferencesError>) {
        let values = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(values) => values,
                Err(_) => return (Self::default(), Some(PreferencesError::Invalid)),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(error) => return (Self::default(), Some(PreferencesError::Read(error))),
        };
        let settings = Self {
            path: Some(path),
            values,
        };
        (settings, None)
    }

    pub fn choice(&self, choice: Choice) -> &str {
        self.values
            .get(choice.key)
            .and_then(Value::as_str)
            .unwrap_or(choice.default)
    }

    pub fn flag(&self, flag: Flag) -> bool {
        self.values
            .get(flag.key)
            .and_then(Value::as_bool)
            .unwrap_or(flag.default)
    }

    /// A list of names; empty when unset.
    pub fn strings(&self, key: &str) -> impl Iterator<Item = &str> {
        self.values
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }

    /// Applies at once, even when saving fails.
    pub fn set(&mut self, key: &str, value: Value) -> Result<(), PreferencesError> {
        self.values.insert(key.to_owned(), value);
        let Some(path) = &self.path else {
            return Ok(());
        };
        let text = Value::Object(self.values.clone()).to_string();
        write_file_string_atomically(path, &text).map_err(PreferencesError::Write)
    }
}
