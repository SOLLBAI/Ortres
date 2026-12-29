//! The settings that an organization puts on a machine, from
//! <https://code.claude.com/docs/en/managed-settings>. What cannot be read is an error, never "no
//! policy": the caller then keeps bypass off.
//!
//! Not here: the Windows policy that WSL can inherit.

use std::io;
use std::path::Path;

use serde_json::Value;

use super::settings::{Settings, enforced, is_blank, merge, merge_below};

const DELIVERY: &str = "managedSourcesBehavior";
const DELIVERY_KEYS: [&str; 2] = [DELIVERY, "wslInheritsWindowsSettings"];

#[cfg(windows)]
const FOLDER: &str = "C:\\Program Files\\ClaudeCode";
#[cfg(target_os = "macos")]
const FOLDER: &str = "/Library/Application Support/ClaudeCode";
#[cfg(not(any(windows, target_os = "macos")))]
const FOLDER: &str = "/etc/claude-code";

/// The policies of this machine, unchecked.
#[derive(Default)]
pub(super) struct Machine {
    /// From the device management of the system.
    pub device: Option<Settings>,
    pub files: Option<Settings>,
    /// Which the user can write too, so it only counts alone.
    pub user: Option<Settings>,
}

fn carries_policy(settings: &Settings) -> bool {
    let mut entries = settings.iter();
    entries.any(|(name, value)| !DELIVERY_KEYS.contains(&name.as_str()) && !value.is_null())
}

fn unreadable(source: &str) -> String {
    format!("The managed settings of Claude in {source} cannot be read.")
}

fn parse(text: &str, source: &str) -> Result<Settings, String> {
    serde_json::from_str(text.trim_start_matches('\u{FEFF}')).map_err(|_| unreadable(source))
}

fn found<T>(read: io::Result<T>, source: &str) -> Result<Option<T>, String> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(unreadable(source)),
    }
}

/// `managed-settings.json`, then each file of `managed-settings.d` over it.
pub(super) fn read_files(folder: &Path) -> Result<Option<Settings>, String> {
    let mut paths = vec![folder.join("managed-settings.json")];
    let parts = folder.join("managed-settings.d");
    if let Some(entries) = found(std::fs::read_dir(&parts), &parts.to_string_lossy())? {
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| unreadable(&parts.to_string_lossy()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".json") && !name.starts_with('.') {
                names.push(name);
            }
        }
        names.sort();
        paths.extend(names.iter().map(|name| parts.join(name)));
    }
    let mut merged = None;
    for path in paths {
        let source = path.to_string_lossy();
        if let Some(text) = found(std::fs::read_to_string(&path), &source)? {
            let settings = if is_blank(&text) {
                Settings::new()
            } else {
                parse(&text, &source)?
            };
            merge(merged.get_or_insert_default(), settings);
        }
    }
    Ok(merged)
}

#[cfg(windows)]
mod registry {
    use winreg::enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegType,
    };
    use winreg::{HKEY, RegKey, RegValue};

    use super::{Settings, found, parse, unreadable};

    fn text(value: &RegValue) -> Option<String> {
        if !matches!(value.vtype, RegType::REG_SZ | RegType::REG_EXPAND_SZ) {
            return None;
        }
        let units = value.bytes.as_chunks::<2>().0.iter();
        let units: Vec<u16> = units.map(|pair| u16::from_le_bytes(*pair)).collect();
        let text = String::from_utf16(&units).ok()?;
        Some(text.trim_end_matches('\0').to_owned())
    }

    fn read(root: HKEY, source: &str) -> Result<Option<Settings>, String> {
        let key = RegKey::predef(root)
            .open_subkey_with_flags("SOFTWARE\\Policies\\ClaudeCode", KEY_READ | KEY_WOW64_64KEY)
            .and_then(|key| key.get_raw_value("Settings"));
        match found(key, source)? {
            Some(value) => {
                let text = text(&value).ok_or_else(|| unreadable(source))?;
                parse(&text, source).map(Some)
            }
            None => Ok(None),
        }
    }

    pub(super) fn device() -> Result<Option<Settings>, String> {
        read(HKEY_LOCAL_MACHINE, "HKLM")
    }

    /// Claude Code goes on without a broken value here.
    pub(super) fn user() -> Option<Settings> {
        read(HKEY_CURRENT_USER, "HKCU").ok().flatten()
    }
}

/// The profile for this user, else the one for the machine.
#[cfg(target_os = "macos")]
fn read_profile() -> Result<Option<Settings>, String> {
    let folder = Path::new("/Library/Managed Preferences");
    let user = std::env::var("USER").unwrap_or_default();
    let folders = [folder.join(user), folder.to_owned()];
    for path in folders.map(|folder| folder.join("com.anthropic.claudecode.plist")) {
        let source = path.to_string_lossy();
        if found(std::fs::metadata(&path), &source)?.is_none() {
            continue;
        }
        let converted = std::process::Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "--"])
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|_| unreadable(&source))?;
        if !converted.status.success() {
            return Err(unreadable(&source));
        }
        return parse(&String::from_utf8_lossy(&converted.stdout), &source).map(Some);
    }
    Ok(None)
}

impl Machine {
    pub(super) fn read() -> Result<Self, String> {
        #[cfg(windows)]
        let (device, user) = (registry::device()?, registry::user());
        #[cfg(target_os = "macos")]
        let (device, user) = (read_profile()?, None);
        #[cfg(not(any(windows, target_os = "macos")))]
        let (device, user) = (None, None);
        Ok(Self {
            device,
            files: read_files(Path::new(FOLDER))?,
            user,
        })
    }

    /// The policy that applies: that of the highest source with one, and the variables that only
    /// a lower one sets, or all of them together where the highest says so. `remote` came from the
    /// organization's account.
    pub(super) fn policy(self, remote: Option<Settings>) -> Option<Settings> {
        let mut admin: Vec<Settings> = [remote, self.device, self.files]
            .into_iter()
            .flatten()
            .filter(|settings| settings.contains_key(DELIVERY) || carries_policy(settings))
            .collect();
        let delivery = admin.first().and_then(|first| first.get(DELIVERY));
        let merges = delivery.is_some_and(|delivery| delivery == "merge");
        admin.retain(carries_policy);
        if merges && admin.len() > 1 {
            let admin: Vec<_> = admin.into_iter().map(enforced).collect();
            return Some(combined(&admin)).filter(|policy| !policy.is_empty());
        }
        let mut admin = admin.into_iter().map(enforced);
        let mut policy = match admin.next() {
            Some(policy) => policy,
            None => match self.user.filter(carries_policy) {
                Some(user) => enforced(user),
                None => return None,
            },
        };
        for lower in admin {
            let Some(Value::Object(variables)) = lower.get("env") else {
                continue;
            };
            let env = policy
                .entry("env")
                .or_insert_with(|| Settings::new().into());
            if let Value::Object(env) = env {
                for (name, value) in variables {
                    env.entry(name).or_insert_with(|| value.clone());
                }
            }
        }
        (!policy.is_empty()).then_some(policy)
    }
}

/// `managedSourcesBehavior: "merge"`, as the types of the agent SDK describe it. The highest source
/// comes first.
fn combined(sources: &[Settings]) -> Settings {
    let first_with = |name: &str| sources.iter().position(|source| source.contains_key(name));
    let mut policy = Settings::new();
    for (index, source) in sources.iter().enumerate() {
        merge_below(&mut policy, source, index == 0);
    }
    policy.shift_remove(DELIVERY);
    // Below the list of the models, a source could give one of them the name of another.
    let overrides = first_with("modelOverrides");
    if first_with("availableModels").is_some_and(|models| overrides > Some(models)) {
        policy.shift_remove("modelOverrides");
    }
    policy
}
