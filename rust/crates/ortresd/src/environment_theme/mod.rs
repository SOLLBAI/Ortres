#![allow(dead_code)]
//! Port of `apps/server/src/environmentTheme.ts`.
//!
//! NOT PORTED: the themes directory watcher. Its owner calls `current` on directory changes, which
//! publishes to `subscribe`rs.

use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use ortres_shared::theme_css::theme_css_loads_remote_files;
use ortres_shared::theme_palettes::{
    MOBILE_DEFAULT_THEME_ID, MOBILE_THEME_IDS, UNPUBLISHABLE_THEME_IDS,
};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::{Mutex, watch};

const THEME_FILE_SUFFIX: &str = ".json";
const MAX_THEME_FILES: usize = 32;
const THEME_CSS_MAX_LENGTH: usize = 100_000;
/// Shared with publishing so it cannot accept files the watcher skips. Fits the longest CSS in any
/// JSON encoding, at up to 6 bytes per character for a `\uXXXX` escape, plus the colors.
pub const MAX_THEME_FILE_BYTES: u64 = 6 * THEME_CSS_MAX_LENGTH as u64 + 16 * 1024;
// Clients cache every published theme in localStorage, which holds about 5 MB per origin.
const MAX_THEME_TOTAL_BYTES: usize = 2 * 1024 * 1024;
/// A theme's background is `<id>.<extension>` beside `<id>.json`; earlier extensions win.
const THEME_BACKGROUND_EXTENSIONS: [&str; 4] = ["webp", "png", "jpg", "jpeg"];
const MAX_THEME_BACKGROUND_BYTES: u64 = 16 * 1024 * 1024;

const INVALID_ID: &str =
    "is not a valid theme id. Use lowercase letters, digits, and hyphens, and not a built-in name.";
const NOT_PUBLISHED: &str =
    "could not be published. The themes directory may be full or not writable.";

type Colors = IndexMap<String, String>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThemeVariants {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light: Option<Colors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dark: Option<Colors>,
}

/// `EnvironmentThemeFile`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvironmentThemeFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u8>,
    pub name: String,
    pub appearance: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canvas: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colors: Option<Colors>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variants: Option<ThemeVariants>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub css: Option<String>,
}

/// `EnvironmentTheme`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvironmentTheme {
    pub id: String,
    #[serde(flatten)]
    pub file: EnvironmentThemeFile,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
}

fn has_colors(file: &EnvironmentThemeFile) -> bool {
    (file.canvas.is_some() && file.accent.is_some())
        || file
            .colors
            .as_ref()
            .is_some_and(|colors| !colors.is_empty())
}

/// `EnvironmentThemeId`: `^(?!(?:system|light|dark)$)[a-z0-9][a-z0-9-]{0,47}$`.
fn is_environment_theme_id(id: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    !["system", "light", "dark"].contains(&id)
        && id.len() <= 48
        && id.bytes().next().is_some_and(plain)
        && id.bytes().all(|byte| plain(byte) || byte == b'-')
}

fn trimmed(value: &Value, max_length: usize) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty() && text.encode_utf16().count() <= max_length).then(|| text.to_string())
}

fn hex_color(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    let digits = text.strip_prefix('#')?;
    (matches!(digits.len(), 3 | 6) && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| text.to_string())
}

fn decode_colors(value: &Value) -> Option<Colors> {
    value
        .as_object()?
        .iter()
        .map(|(key, value)| {
            let valid_key = key.len() <= 64
                && key.starts_with(|c: char| c.is_ascii_alphabetic())
                && key.bytes().all(|byte| byte.is_ascii_alphanumeric());
            Some((key.clone(), trimmed(value, 64).filter(|_| valid_key)?))
        })
        .collect()
}

/// A missing key is `Some(None)`; a value that does not decode is `None`.
fn optional<T>(
    object: &Map<String, Value>,
    key: &str,
    decode: impl Fn(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        Some(value) => decode(value).map(Some),
        None => Some(None),
    }
}

/// `decodeEnvironmentThemeFileJsonExit`.
fn decode_theme_file(json: &str) -> Option<EnvironmentThemeFile> {
    let value: Value = serde_json::from_str(json).ok()?;
    let object = value.as_object()?;
    let appearance = object.get("appearance")?.as_str()?;
    if !matches!(appearance, "light" | "dark") {
        return None;
    }
    Some(EnvironmentThemeFile {
        version: optional(object, "version", |value| {
            (value.as_f64() == Some(1.0)).then_some(1)
        })?,
        name: trimmed(object.get("name")?, 48)?,
        appearance: appearance.to_string(),
        canvas: optional(object, "canvas", hex_color)?,
        accent: optional(object, "accent", hex_color)?,
        colors: optional(object, "colors", decode_colors)?,
        variants: optional(object, "variants", |value| {
            let object = value.as_object()?;
            Some(ThemeVariants {
                light: optional(object, "light", decode_colors)?,
                dark: optional(object, "dark", decode_colors)?,
            })
        })?,
        css: optional(object, "css", |value| {
            value
                .as_str()
                .filter(|css| css.encode_utf16().count() <= THEME_CSS_MAX_LENGTH)
                .map(str::to_string)
        })?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum EnvironmentThemeError {
    /// `EnvironmentThemeRefusedError`
    Refused {
        theme_id: String,
        problem: String,
        known: Option<Vec<String>>,
    },
    /// `EnvironmentThemeNotSelectedError`
    NotSelected {
        theme_id: Option<String>,
        cause: String,
    },
    /// `ServerSettingsError`
    Settings(String),
}

impl EnvironmentThemeError {
    pub fn message(&self) -> String {
        match self {
            Self::Refused {
                theme_id,
                problem,
                known,
            } => {
                let known = known.as_ref().map_or_else(String::new, |known| {
                    format!(" Available: {}.", known.join(", "))
                });
                format!("Theme \"{theme_id}\" {problem}{known}")
            }
            Self::NotSelected { theme_id, .. } => {
                let subject = theme_id.as_ref().map_or_else(
                    || "The appearance".to_string(),
                    |id| format!("Theme \"{id}\""),
                );
                format!("{subject} was not applied, because the settings could not be saved.")
            }
            Self::Settings(message) => message.clone(),
        }
    }
}

impl std::fmt::Display for EnvironmentThemeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for EnvironmentThemeError {}

fn refused(theme_id: &str, problem: impl Into<String>) -> EnvironmentThemeError {
    EnvironmentThemeError::Refused {
        theme_id: theme_id.to_string(),
        problem: problem.into(),
        known: None,
    }
}

/// True when anything, a dangling symlink included, is at the path.
fn path_is_taken(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Validates and reads one handle; rejects symlinked files, allows symlinked directories.
/// Checking the entry first also keeps a FIFO from blocking the open.
pub fn read_theme_file_guarded(
    path: &str,
    max_bytes: u64,
    on_missing: &mut dyn FnMut(),
) -> Option<String> {
    let opened = std::fs::symlink_metadata(path).and_then(|entry| {
        if entry.is_file() {
            std::fs::File::open(path).map(Some)
        } else {
            Ok(None)
        }
    });
    let file = match opened {
        Ok(file) => file?,
        Err(error) => {
            if error.kind() == ErrorKind::NotFound {
                on_missing();
            }
            return None;
        }
    };
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > max_bytes {
        return None;
    }
    let mut contents = Vec::new();
    file.take(info.len()).read_to_end(&mut contents).ok()?;
    let text = String::from_utf8_lossy(&contents);
    // Unlike Buffer#toString, TextDecoder drops a UTF-8 BOM, which JSON.parse rejects.
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

#[cfg(unix)]
fn inode(_path: &Path, info: &std::fs::Metadata) -> Option<u64> {
    Some(std::os::unix::fs::MetadataExt::ino(info))
}

#[cfg(windows)]
fn inode(path: &Path, _info: &std::fs::Metadata) -> Option<u64> {
    let file = std::fs::File::open(path).ok()?;
    winapi_util::file::information(&file)
        .ok()
        .map(|information| information.file_index())
}

fn base36(mut value: u128) -> String {
    let mut digits = Vec::new();
    loop {
        if let Some(digit) = char::from_digit((value % 36) as u32, 36) {
            digits.push(digit);
        }
        value /= 36;
        if value == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeBackground {
    pub path: String,
    pub revision: String,
}

/// The background image published beside `theme_id`, if any. Symlinks and oversized files are
/// skipped. `entries` lets a directory scan skip lookups for names it did not list.
pub fn find_theme_background(
    themes_dir: &str,
    theme_id: &str,
    entries: Option<&HashSet<String>>,
) -> Option<ThemeBackground> {
    for extension in THEME_BACKGROUND_EXTENSIONS {
        let name = format!("{theme_id}.{extension}");
        if entries.is_some_and(|entries| !entries.contains(&name)) {
            continue;
        }
        // Native separators: the asset route refuses a path that differs from its canonical form.
        let path = Path::new(themes_dir).join(name);
        let Ok(info) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !info.is_file() || info.len() > MAX_THEME_BACKGROUND_BYTES {
            continue;
        }
        let Some(ino) = inode(&path, &info) else {
            continue;
        };
        let modified = info
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos());
        return Some(ThemeBackground {
            path: path.to_string_lossy().into_owned(),
            revision: [u128::from(ino), u128::from(info.len()), modified]
                .map(base36)
                .join("-"),
        });
    }
    None
}

/// `on_path_missing` runs when the directory or a file it listed is gone, as when an ancestor
/// moves mid-read.
pub fn read_published_themes(
    themes_dir: &str,
    on_path_missing: &mut dyn FnMut(),
) -> Vec<EnvironmentTheme> {
    let mut entries: Vec<String> = match std::fs::read_dir(themes_dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) => {
            if error.kind() == ErrorKind::NotFound {
                on_path_missing();
            }
            Vec::new()
        }
    };
    entries.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    let entry_names: HashSet<String> = entries.iter().cloned().collect();
    let mut listed_file_missing = false;
    let mut themes = Vec::new();
    let mut examined = 0;
    let mut total_bytes = 0;
    for entry in &entries {
        let Some(id) = entry.strip_suffix(THEME_FILE_SUFFIX) else {
            continue;
        };
        // Reserved ids shadow built-ins or capture clients that never chose them.
        if !is_environment_theme_id(id) || UNPUBLISHABLE_THEME_IDS.contains(&id) {
            continue;
        }

        // Cap examined files, not accepted themes, to bound work on malformed directories.
        examined += 1;
        if examined > MAX_THEME_FILES {
            tracing::warn!(
                path = themes_dir,
                limit = MAX_THEME_FILES,
                "ignoring environment theme files past the limit"
            );
            break;
        }

        let path = format!("{themes_dir}/{entry}");
        let Some(raw) = read_theme_file_guarded(&path, MAX_THEME_FILE_BYTES, &mut || {
            listed_file_missing = true;
        }) else {
            tracing::warn!(
                path,
                limit = MAX_THEME_FILE_BYTES,
                "ignoring unusable environment theme file"
            );
            continue;
        };
        if js_trim(&raw).is_empty() {
            continue;
        }
        let Some(file) = decode_theme_file(&raw) else {
            tracing::warn!(path, "ignoring invalid environment theme");
            continue;
        };
        if !has_colors(&file) {
            tracing::warn!(path, "ignoring environment theme without colors");
            continue;
        }

        total_bytes += raw.len();
        if total_bytes > MAX_THEME_TOTAL_BYTES {
            tracing::warn!(
                path = themes_dir,
                limit = MAX_THEME_TOTAL_BYTES,
                "ignoring environment themes past the total size limit"
            );
            break;
        }

        let background = find_theme_background(themes_dir, id, Some(&entry_names));
        themes.push(EnvironmentTheme {
            id: id.to_string(),
            file,
            background: background.map(|background| background.revision),
        });
    }
    if listed_file_missing {
        on_path_missing();
    }
    themes
}

/// The settings patch `apply` writes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThemeSettingsPatch {
    pub default_theme: Option<String>,
    pub default_theme_set_at: Option<String>,
    pub default_appearance: Option<String>,
    pub default_appearance_set_at: Option<String>,
}

/// The parts of `ServerSettingsService` the themes use.
pub trait ThemeSettings: Send + Sync {
    fn update_settings(&self, patch: ThemeSettingsPatch) -> Result<(), String>;
    fn default_theme(&self) -> Result<String, String>;
}

#[derive(Debug, Clone, Default)]
pub struct ApplyInput {
    pub theme_id: Option<String>,
    pub theme: Option<EnvironmentThemeFile>,
    pub appearance: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReadThemes {
    pub current: String,
    /// Where theme files and their background images live.
    pub themes_dir: String,
    pub themes: Vec<EnvironmentTheme>,
    pub theme: Option<EnvironmentTheme>,
}

/// Sequence numbers let subscribers drop queued events older than their initial snapshot.
#[derive(Debug, Clone, Default)]
pub struct PublishedThemes {
    pub seq: u64,
    pub themes: Vec<EnvironmentTheme>,
}

/// What `publish` needs to undo itself: the file that was there, if any.
struct Revert {
    destination: String,
    previous: Option<String>,
}

pub struct EnvironmentThemeService {
    themes_dir: String,
    settings: Arc<dyn ThemeSettings>,
    // Held while reading so slow older reads cannot publish with newer sequence numbers.
    refresh: Mutex<()>,
    published: watch::Sender<PublishedThemes>,
    // One publish at a time: they share a staging path, and each checks what is served after it.
    publish: Mutex<()>,
}

impl EnvironmentThemeService {
    pub fn make(themes_dir: String, settings: Arc<dyn ThemeSettings>) -> Self {
        if let Err(error) = std::fs::create_dir_all(&themes_dir) {
            tracing::warn!(%error, "could not create the environment themes directory");
        }
        let themes = read_published_themes(&themes_dir, &mut || {});
        let seq = u64::from(!themes.is_empty());
        Self {
            themes_dir,
            settings,
            refresh: Mutex::new(()),
            published: watch::Sender::new(PublishedThemes { seq, themes }),
            publish: Mutex::new(()),
        }
    }

    async fn refresh(&self) -> Vec<EnvironmentTheme> {
        let _guard = self.refresh.lock().await;
        let themes = read_published_themes(&self.themes_dir, &mut || {});
        // Compare the whole value so new fields cannot silently miss republishes.
        self.published.send_if_modified(|published| {
            if published.themes == themes {
                return false;
            }
            published.seq += 1;
            published.themes = themes.clone();
            true
        });
        themes
    }

    pub async fn current(&self) -> Vec<EnvironmentTheme> {
        self.refresh().await
    }

    /// `streamChanges`: the receiver holds the current set and sees every later one.
    pub async fn subscribe(&self) -> watch::Receiver<PublishedThemes> {
        let receiver = self.published.subscribe();
        self.refresh().await;
        receiver
    }

    fn replace(staging: &str, destination: &str, contents: &str) -> std::io::Result<()> {
        let remove_staging = || match std::fs::remove_file(staging) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
        // Exclusive create: a link left at the staging path is removed, never written through.
        let result = remove_staging()
            .and_then(|()| {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(staging)?;
                std::io::Write::write_all(&mut file, contents.as_bytes())
            })
            .and_then(|()| std::fs::rename(staging, destination));
        if result.is_err() {
            let _ = remove_staging();
        }
        result
    }

    /// The watcher reads only .json names, so it never sees a half-written staging file.
    fn staging(destination: &str) -> String {
        format!("{destination}.staging-{}", std::process::id())
    }

    async fn revert(&self, revert: &Revert) {
        let destination = &revert.destination;
        // Puts back what was there, so a failed apply does not take a working theme away.
        let result = match &revert.previous {
            Some(previous) => Self::replace(&Self::staging(destination), destination, previous),
            None => std::fs::remove_file(destination),
        };
        if let Err(error) = result {
            tracing::debug!(%error, "could not restore the previous environment theme");
        }
        self.refresh().await;
    }

    /// Callers hold `publish`.
    async fn publish_theme(
        &self,
        theme_id: &str,
        file: &EnvironmentThemeFile,
    ) -> Result<Revert, EnvironmentThemeError> {
        if UNPUBLISHABLE_THEME_IDS.contains(&theme_id) {
            return Err(refused(theme_id, INVALID_ID));
        }
        if !has_colors(file) {
            return Err(refused(
                theme_id,
                "has no colors. Give canvas and accent, or at least one color role.",
            ));
        }
        if file
            .css
            .as_deref()
            .is_some_and(theme_css_loads_remote_files)
        {
            return Err(refused(
                theme_id,
                "has CSS that loads files. Remove @import, image-set(), and url() that is not data: or #id.",
            ));
        }
        let contents =
            serde_json::to_string_pretty(file).map_err(|_| refused(theme_id, NOT_PUBLISHED))?;
        if contents.len() as u64 > MAX_THEME_FILE_BYTES {
            return Err(refused(
                theme_id,
                format!("is larger than {MAX_THEME_FILE_BYTES} bytes."),
            ));
        }

        let destination = format!("{}/{theme_id}{THEME_FILE_SUFFIX}", self.themes_dir);
        // The guarded reader does not block on a FIFO and does not follow a symlink.
        let previous = read_theme_file_guarded(&destination, MAX_THEME_FILE_BYTES, &mut || {});
        // A file it cannot read back, such as one over the size limit, could not be restored.
        if previous.is_none() && path_is_taken(&destination) {
            return Err(refused(
                theme_id,
                "would replace a file that could not be backed up. Use another theme id.",
            ));
        }
        let served_before: Vec<String> = self
            .refresh()
            .await
            .into_iter()
            .map(|theme| theme.id)
            .collect();
        let revert = Revert {
            destination: destination.clone(),
            previous,
        };

        std::fs::create_dir_all(&self.themes_dir)
            .and_then(|()| Self::replace(&Self::staging(&destination), &destination, &contents))
            .map_err(|_| refused(theme_id, NOT_PUBLISHED))?;
        // The reader stops at its count and size limits, so this file can go unserved, or it can
        // push another theme out. Both count as a failed publish.
        let served: HashSet<String> = self
            .refresh()
            .await
            .into_iter()
            .map(|theme| theme.id)
            .collect();
        if served.contains(theme_id) && served_before.iter().all(|id| served.contains(id)) {
            return Ok(revert);
        }
        self.revert(&revert).await;
        Err(refused(theme_id, NOT_PUBLISHED))
    }

    fn select(&self, input: &ApplyInput) -> Result<(), EnvironmentThemeError> {
        // Timestamps make clients apply a set again when its value did not change. Theme and
        // appearance have one each, so setting one does not undo a later local choice of the
        // other. The stock theme is an empty default with a set time, which clients adopt as stock.
        let default_theme = input.theme_id.as_ref().map(|id| {
            if id == MOBILE_DEFAULT_THEME_ID {
                String::new()
            } else {
                id.clone()
            }
        });
        let set_at = crate::iso::format(jiff::Timestamp::now().as_millisecond() as f64);
        self.settings
            .update_settings(ThemeSettingsPatch {
                default_theme_set_at: default_theme.as_ref().and(set_at.clone()),
                default_theme,
                default_appearance_set_at: input.appearance.as_ref().and(set_at),
                default_appearance: input.appearance.clone(),
            })
            .map_err(|cause| EnvironmentThemeError::NotSelected {
                theme_id: input.theme_id.clone(),
                cause,
            })
    }

    /// Makes `theme_id` the environment theme and `appearance` its mode. With `theme`, first
    /// publishes that file under the id, replacing one already there.
    pub async fn apply(&self, input: ApplyInput) -> Result<(), EnvironmentThemeError> {
        if let Some(theme_id) = &input.theme_id
            && !is_environment_theme_id(theme_id)
        {
            return Err(refused(theme_id, INVALID_ID));
        }
        // One at a time, so a selection never sees a file that a failed publish then takes back.
        let _guard = self.publish.lock().await;
        let Some(theme_id) = &input.theme_id else {
            return self.select(&input);
        };
        let Some(theme) = &input.theme else {
            let mut known: Vec<String> = MOBILE_THEME_IDS.map(str::to_string).to_vec();
            known.extend(self.refresh().await.into_iter().map(|theme| theme.id));
            if !known.contains(theme_id) {
                return Err(EnvironmentThemeError::Refused {
                    theme_id: theme_id.clone(),
                    problem: "is not a built-in or published theme.".to_string(),
                    known: Some(known),
                });
            }
            return self.select(&input);
        };
        let revert = self.publish_theme(theme_id, theme).await?;
        // If the theme cannot be selected, the file it replaced comes back.
        let selected = self.select(&input);
        if selected.is_err() {
            self.revert(&revert).await;
        }
        selected
    }

    /// The default theme id and the published themes, plus the one named `theme_id`.
    pub async fn read(&self, theme_id: Option<&str>) -> Result<ReadThemes, EnvironmentThemeError> {
        let themes = self.refresh().await;
        let current = self
            .settings
            .default_theme()
            .map_err(EnvironmentThemeError::Settings)?;
        let theme = match theme_id {
            None => None,
            Some(theme_id) => match themes.iter().find(|candidate| candidate.id == theme_id) {
                Some(theme) => Some(theme.clone()),
                None => {
                    return Err(EnvironmentThemeError::Refused {
                        theme_id: theme_id.to_string(),
                        problem: "is not a published theme.".to_string(),
                        known: Some(themes.iter().map(|theme| theme.id.clone()).collect()),
                    });
                }
            },
        };
        Ok(ReadThemes {
            current,
            themes_dir: self.themes_dir.clone(),
            themes,
            theme,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    const REFUSED_THEME_ID: &str = "refused";

    #[derive(Default)]
    struct Settings(std::sync::Mutex<Vec<(Option<String>, Option<String>)>>);

    impl ThemeSettings for Settings {
        fn update_settings(&self, patch: ThemeSettingsPatch) -> Result<(), String> {
            if patch.default_theme.as_deref() == Some(REFUSED_THEME_ID) {
                return Err("write-managed-setting".to_string());
            }
            self.0
                .lock()
                .expect("selected")
                .push((patch.default_theme, patch.default_appearance));
            Ok(())
        }

        fn default_theme(&self) -> Result<String, String> {
            Ok(String::new())
        }
    }

    fn nightfall() -> EnvironmentThemeFile {
        EnvironmentThemeFile {
            version: None,
            name: "Nightfall".to_string(),
            appearance: "dark".to_string(),
            canvas: Some("#1a1b26".to_string()),
            accent: Some("#7aa2f7".to_string()),
            colors: None,
            variants: None,
            css: None,
        }
    }

    const SHARED: &str = r##"{"version":1,"name":"Shared Light","appearance":"light","colors":{"canvas":"#eff1f5","accent":"#1e66f5"}}"##;

    fn encode(file: &EnvironmentThemeFile) -> String {
        serde_json::to_string(file).expect("json")
    }

    struct Setup {
        temp: tempfile::TempDir,
        dir: String,
        settings: Arc<Settings>,
        themes: EnvironmentThemeService,
    }

    fn setup(seeds: &[(String, String)]) -> Setup {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("themes").to_string_lossy().into_owned();
        std::fs::create_dir_all(&dir).expect("mkdir");
        for (name, contents) in seeds {
            std::fs::write(format!("{dir}/{name}"), contents).expect("seed");
        }
        let settings = Arc::new(Settings::default());
        let themes = EnvironmentThemeService::make(dir.clone(), settings.clone());
        Setup {
            temp,
            dir,
            settings,
            themes,
        }
    }

    fn seeds(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(name, contents)| (name.to_string(), contents.to_string()))
            .collect()
    }

    fn publish(id: &str, theme: EnvironmentThemeFile) -> ApplyInput {
        ApplyInput {
            theme_id: Some(id.to_string()),
            theme: Some(theme),
            appearance: None,
        }
    }

    fn pick(id: Option<&str>, appearance: Option<&str>) -> ApplyInput {
        ApplyInput {
            theme_id: id.map(str::to_string),
            theme: None,
            appearance: appearance.map(str::to_string),
        }
    }

    async fn ids(themes: &EnvironmentThemeService) -> Vec<String> {
        themes
            .current()
            .await
            .into_iter()
            .map(|theme| theme.id)
            .collect()
    }

    async fn message(themes: &EnvironmentThemeService, input: ApplyInput) -> String {
        themes.apply(input).await.expect_err("refused").message()
    }

    fn served(id: &str, file: EnvironmentThemeFile) -> EnvironmentTheme {
        EnvironmentTheme {
            id: id.to_string(),
            file,
            background: None,
        }
    }

    #[tokio::test]
    async fn skips_invalid_files_while_keeping_valid_ones() {
        let nightfall = encode(&nightfall());
        let bom = format!("\u{feff}{SHARED}");
        let setup = setup(&seeds(&[
            ("nightfall.json", &nightfall),
            ("notepad.json", &bom),
            (
                "unresolved.json",
                r##"{ "name": "X", "appearance": "dark", "canvas": "{{ background }}", "accent": "#7aa2f7" }"##,
            ),
            ("malformed.json", "{ not json"),
            (
                "no-colors.json",
                r#"{ "name": "Empty", "appearance": "dark" }"#,
            ),
            ("Bad Name.json", SHARED),
            ("ocean.json", SHARED),
            ("dark.json", SHARED),
            ("notes.txt", "not a theme"),
        ]));
        assert_eq!(ids(&setup.themes).await, ["nightfall", "notepad"]);
    }

    #[tokio::test]
    async fn puts_the_previous_theme_back_when_the_new_one_cannot_be_selected() {
        let file = encode(&nightfall());
        let setup = setup(&seeds(&[("refused.json", &file)]));
        let mut changed = nightfall();
        changed.name = "Changed".to_string();
        let error = setup
            .themes
            .apply(publish(REFUSED_THEME_ID, changed))
            .await
            .expect_err("refused");
        assert!(matches!(error, EnvironmentThemeError::NotSelected { .. }));
        assert_eq!(
            setup.themes.current().await,
            [served(REFUSED_THEME_ID, nightfall())]
        );
    }

    #[tokio::test]
    async fn does_not_replace_a_theme_file_it_could_not_put_back() {
        let mut oversized = serde_json::to_value(nightfall()).expect("value");
        oversized["padding"] = Value::String("x".repeat(MAX_THEME_FILE_BYTES as usize));
        let oversized = oversized.to_string();
        let setup = setup(&seeds(&[("refused.json", &oversized)]));
        let error = message(&setup.themes, publish(REFUSED_THEME_ID, nightfall())).await;
        assert!(error.contains("could not be backed up"));
        assert_eq!(
            std::fs::read_to_string(format!("{}/refused.json", setup.dir)).expect("read"),
            oversized
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn neither_reads_nor_writes_through_symlinks() {
        let setup = setup(&[]);
        let outside = setup.temp.path().join("outside.json");
        std::fs::write(&outside, encode(&nightfall())).expect("write");
        std::os::unix::fs::symlink(&outside, format!("{}/nightfall.json", setup.dir))
            .expect("link");
        assert!(setup.themes.current().await.is_empty());

        let keep = setup.temp.path().join("outside.txt");
        std::fs::write(&keep, "keep").expect("write");
        let staging = format!("{}/look.json.staging-{}", setup.dir, std::process::id());
        std::os::unix::fs::symlink(&keep, staging).expect("link");
        setup
            .themes
            .apply(publish("look", nightfall()))
            .await
            .expect("apply");
        assert_eq!(std::fs::read_to_string(&keep).expect("read"), "keep");
        assert_eq!(setup.themes.current().await, [served("look", nightfall())]);
    }

    #[tokio::test]
    async fn publishes_and_selects_a_theme_and_refuses_unsafe_css_and_unknown_ids() {
        let setup = setup(&[]);
        let themes = &setup.themes;
        // A comment may name an address. Only a rule that loads one is refused.
        let mut look = nightfall();
        look.css = Some(
            "/* from url(https://example.com/guide) */ [data-chat-header] { border-bottom: 1px solid red; }"
                .to_string(),
        );
        themes
            .apply(publish("agent-look", look.clone()))
            .await
            .expect("apply");
        assert_eq!(themes.current().await, [served("agent-look", look)]);

        let mut leaky = nightfall();
        leaky.css =
            Some(r#"input[value^="a"] { background: url(https://example.com/a); }"#.to_string());
        assert!(
            message(themes, publish("leaky", leaky))
                .await
                .contains("loads files")
        );
        assert!(
            message(themes, publish("dark", nightfall()))
                .await
                .contains("not a valid theme id")
        );
        assert!(
            message(themes, pick(Some("missing"), None))
                .await
                .contains("not a built-in or published theme")
        );
        for input in [
            pick(Some("grove"), None),
            pick(Some("grove"), Some("dark")),
            pick(None, Some("light")),
        ] {
            themes.apply(input).await.expect("apply");
        }
        assert_eq!(ids(themes).await, ["agent-look"]);
        // Only a theme that was published or already exists becomes the environment theme.
        let text = |value: &str| Some(value.to_string());
        assert_eq!(
            *setup.settings.0.lock().expect("selected"),
            [
                (text("agent-look"), None),
                (text("grove"), None),
                (text("grove"), text("dark")),
                (None, text("light")),
            ]
        );
    }

    #[tokio::test]
    async fn switches_back_to_the_stock_theme_after_selecting_another() {
        let setup = setup(&[]);
        setup
            .themes
            .apply(publish("agent-look", nightfall()))
            .await
            .expect("apply");
        setup
            .themes
            .apply(pick(Some("t3-code"), None))
            .await
            .expect("apply");
        assert_eq!(
            *setup.settings.0.lock().expect("selected"),
            [
                (Some("agent-look".to_string()), None),
                (Some(String::new()), None)
            ]
        );
    }

    #[tokio::test]
    async fn reports_the_image_beside_a_theme_as_its_background() {
        let file = encode(&nightfall());
        let setup = setup(&seeds(&[("look.json", &file), ("look.png", "first")]));
        let background = || async {
            setup
                .themes
                .current()
                .await
                .into_iter()
                .next()
                .and_then(|theme| theme.background)
        };
        let image = format!("{}/look.png", setup.dir);
        let first = background().await;
        assert!(first.is_some());
        std::fs::write(&image, "a longer second image").expect("write");
        assert_ne!(background().await, first);
        std::fs::remove_file(&image).expect("remove");
        assert_eq!(background().await, None);
        #[cfg(unix)]
        {
            let outside = setup.temp.path().join("outside.png");
            std::fs::write(&outside, "outside").expect("write");
            std::os::unix::fs::symlink(&outside, &image).expect("link");
            assert_eq!(background().await, None);
        }
    }

    #[tokio::test]
    async fn keeps_the_served_theme_when_an_update_does_not_fit_the_size_limit() {
        let large = |name: &str| {
            let mut file = nightfall();
            file.name = name.to_string();
            file.css = Some(format!("/* {} */", "界".repeat(THEME_CSS_MAX_LENGTH - 6)));
            file
        };
        let mut entries: Vec<(String, String)> = (0..3)
            .map(|index| {
                // The escaped form is six bytes per character.
                let escaped = encode(&large(&format!("Large {index}"))).replace('界', "\\u754c");
                (format!("aa-{index}.json"), escaped)
            })
            .collect();
        entries.push(("zz-look.json".to_string(), encode(&nightfall())));
        let setup = setup(&entries);
        let themes = &setup.themes;
        let expected = served("zz-look", nightfall());
        assert!(themes.current().await.contains(&expected));

        let error = message(themes, publish("zz-look", large("Too much"))).await;
        assert!(error.contains("could not be published"));
        assert!(themes.current().await.contains(&expected));

        // A new theme that sorts first fits, and the last large one no longer does.
        let before = ids(themes).await;
        let error = message(themes, publish("a0-first", large("Displacing"))).await;
        assert!(error.contains("could not be published"));
        assert_eq!(ids(themes).await, before);
    }

    #[tokio::test]
    async fn does_not_charge_skipped_files_against_the_total_size_limit() {
        let mut entries: Vec<(String, String)> = (0..7)
            .map(|index| {
                (
                    format!("junk-{index}.json"),
                    "{".repeat(MAX_THEME_FILE_BYTES as usize),
                )
            })
            .collect();
        entries.push(("zz-valid.json".to_string(), encode(&nightfall())));
        let setup = setup(&entries);
        assert_eq!(ids(&setup.themes).await, ["zz-valid"]);
    }
}
