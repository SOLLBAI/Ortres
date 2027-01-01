#![allow(dead_code)]

//! The files `apps/server/src/marketplace/MarketplaceManager.ts` keeps in the shared library: the
//! state, `mcp.json`, the skill folders and the agent templates.

use std::io::{self, ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::connection_test::mcp_request_headers;
use super::{MarketplaceFailure, is_plain_key};
use crate::agent_assets::skill_library::{SKILL_FILE_NAME, sync_skills_to_directory};
use crate::marketplace::{INHERITED, Marketplace, STATE_FILE_NAME, read_installations};
use crate::marketplace::{stats, to_installation, with_installation};
use crate::methods::HandBack;
use crate::provider::unavailable_provider_snapshot::now_iso;

const MAX_HEALTH_MESSAGE: usize = 300;

type Outcome<T> = Result<T, MarketplaceFailure>;

/// `bounded`.
pub(super) fn bounded(value: &str) -> String {
    let trimmed = js_trim(value);
    let units: Vec<u16> = trimmed.encode_utf16().collect();
    match units.get(..MAX_HEALTH_MESSAGE - 1) {
        Some(start) if units.len() > MAX_HEALTH_MESSAGE => {
            format!("{}…", String::from_utf16_lossy(start))
        }
        _ => trimmed.to_owned(),
    }
}

/// The part of an item id after its category, as a file name.
pub(super) fn slug_of(item_id: &str) -> String {
    let slug = item_id.split_once(':').map_or(item_id, |(_, slug)| slug);
    dashed(slug)
}

/// `replace(/[^a-zA-Z0-9._-]+/g, "-")`.
pub(super) fn dashed(text: &str) -> String {
    let mut slug = String::new();
    let mut in_run = false;
    for character in text.chars() {
        let kept = character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-');
        if kept {
            slug.push(character);
        } else if !in_run {
            slug.push('-');
        }
        in_run = !kept;
    }
    slug
}

fn failed(error: io::Error) -> MarketplaceFailure {
    MarketplaceFailure::detail(&error.to_string())
}

fn unreadable() -> MarketplaceFailure {
    MarketplaceFailure::HandBack(HandBack::Io)
}

fn unreadable_config(error: &dyn std::fmt::Display) -> MarketplaceFailure {
    if !ortres_fs::collation::alone() {
        return unreadable();
    }
    let reason = bounded(&error.to_string());
    MarketplaceFailure::detail(&format!(
        "The library's mcp.json is unreadable and will not be overwritten: {reason}"
    ))
}

/// `readState` of a server without Node, which words a syntax error in its own way.
fn state_alone(contents: io::Result<Vec<u8>>) -> Outcome<Map<String, Value>> {
    let parsed = match contents {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(error) => Err(error.to_string()),
        Ok(contents) => serde_json::from_slice(&contents).map_err(|error| error.to_string()),
    };
    let parsed = parsed.map_err(|reason| {
        let reason = bounded(&reason);
        MarketplaceFailure::detail(&format!(
            "The marketplace state file is unreadable and will not be overwritten: {reason}"
        ))
    })?;
    let Value::Object(mut state) = parsed else {
        return Err(MarketplaceFailure::detail(
            "The marketplace state file is malformed and will not be overwritten.",
        ));
    };
    match state.shift_remove("installations") {
        Some(Value::Object(installations)) => Ok(installations),
        _ => Err(MarketplaceFailure::detail(
            "The marketplace state file has no valid installations map.",
        )),
    }
}

/// Whether JavaScript writes `value` back as `serde_json` does: it moves integer-like keys first,
/// drops `__proto__` and spells other numbers its own way.
fn rewrites_alike(value: &Value) -> bool {
    match value {
        Value::Number(number) => {
            const MAX_SAFE: u64 = (1 << 53) - 1;
            number.as_u64().is_some_and(|number| number <= MAX_SAFE)
                || (number.as_i64()).is_some_and(|number| number.unsigned_abs() <= MAX_SAFE)
        }
        Value::Array(values) => values.iter().all(rewrites_alike),
        Value::Object(fields) => (fields.iter()).all(|(key, value)| {
            let integer_like = !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit());
            !integer_like && key != "__proto__" && rewrites_alike(value)
        }),
        _ => true,
    }
}

fn path_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

/// `rm(path, { recursive: true, force: true })`.
fn remove_all(path: &Path) -> io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        metadata => metadata?,
    };
    if metadata.is_dir() {
        return std::fs::remove_dir_all(path);
    }
    // Windows removes a link to a directory as a directory.
    std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
}

/// `writeJson`.
fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Concurrent writers must not share a temp name, or one rename deletes the other's bytes.
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let temporary = PathBuf::from(temporary);
    let written = write_private(&temporary, &format!("{value:#}\n"))
        .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

fn write_private(path: &Path, contents: &str) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(contents.as_bytes())
}

/// Where the library is, and what Node's catalog says belongs in it.
#[derive(Clone)]
pub(super) struct Library {
    pub(super) marketplace: std::sync::Arc<Marketplace>,
    pub(super) root: PathBuf,
    pub(super) data_directory: String,
    /// Kilo, OpenCode and Codex read skills from `~/.agents/skills`, not the Claude plugin.
    pub(super) agents_skills_directory: PathBuf,
}

impl Library {
    fn skills(&self) -> PathBuf {
        self.root.join("skills")
    }

    fn disabled(&self) -> PathBuf {
        self.root.join(".marketplace-disabled")
    }

    fn mcp_config(&self) -> PathBuf {
        self.root.join("mcp.json")
    }

    pub(super) fn stats_file(&self) -> PathBuf {
        stats::file_in(&self.data_directory)
    }

    fn state_file(&self) -> PathBuf {
        self.root.join(STATE_FILE_NAME)
    }

    pub(super) fn template(&self, item_id: &str) -> PathBuf {
        let name = format!("{}.json", slug_of(item_id));
        self.root.join("agent-templates").join(name)
    }

    fn catalog(&self) -> Outcome<&[Value]> {
        (self.marketplace.catalog.as_deref())
            .ok_or(MarketplaceFailure::HandBack(HandBack::Unsupported))
    }

    /// `findMarketplaceItem`.
    pub(super) fn find_item(&self, item_id: &str) -> Outcome<Option<Value>> {
        let item = self.catalog()?.iter().find(|item| item["id"] == item_id);
        Ok(item.cloned())
    }

    /// `readState`, refused where Node would fail or could answer or rewrite a record another way.
    pub(super) fn read_state(&self) -> Outcome<Map<String, Value>> {
        if ortres_fs::collation::alone() {
            return state_alone(std::fs::read(self.state_file()));
        }
        let path = self.state_file();
        let state = (path.to_str().and_then(read_installations)).ok_or_else(unreadable)?;
        let known = (state.iter()).all(|(id, stored)| {
            !INHERITED.contains(&id.as_str()) && to_installation(id, &Value::Null, stored).is_some()
        });
        if !known || !state.values().all(rewrites_alike) {
            return Err(MarketplaceFailure::HandBack(HandBack::Unsupported));
        }
        Ok(state)
    }

    /// `makeSnapshot`.
    pub(super) fn snapshot(&self, state: &Map<String, Value>) -> Outcome<Value> {
        let mut items = (self.catalog()?.iter())
            .map(|item| with_installation(item, state))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                if ortres_fs::collation::alone() {
                    MarketplaceFailure::detail("The marketplace state file has an invalid record.")
                } else {
                    MarketplaceFailure::HandBack(HandBack::Unsupported)
                }
            })?;
        stats::add_to(&mut items, &self.stats_file());
        Ok(json!({
            "items": items,
            "libraryPath": self.marketplace.library_dir,
            "checkedAt": now_iso(),
        }))
    }

    /// `saveUpdatedState`: `update` answers the item's next record, or `None` to drop it.
    pub(super) fn save_updated_state(
        &self,
        item_id: &str,
        update: impl FnOnce(Option<&Value>) -> Option<Value>,
    ) -> Outcome<Value> {
        let mut installations = self.read_state()?;
        match update(installations.get(item_id)) {
            Some(next) => {
                installations.insert(item_id.to_owned(), next);
            }
            None => {
                installations.shift_remove(item_id);
            }
        }
        let state = json!({ "version": 1, "installations": installations });
        write_json(&self.state_file(), &state).map_err(failed)?;
        self.snapshot(&installations)
    }

    /// The whole of `mcp.json`, its `mcpServers` always an object.
    fn read_mcp_config(&self) -> Outcome<Map<String, Value>> {
        let empty = || Value::Object(Map::new());
        let contents = match std::fs::read(self.mcp_config()) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Map::from_iter([("mcpServers".to_owned(), empty())]));
            }
            contents => contents.map_err(|error| unreadable_config(&error))?,
        };
        // Node words a syntax error its own way.
        let config =
            serde_json::from_slice(&contents).map_err(|error| unreadable_config(&error))?;
        let Value::Object(mut config) = config else {
            return Err(MarketplaceFailure::detail(
                "The library's mcp.json is malformed and will not be overwritten.",
            ));
        };
        let is_nodes =
            !config.values().all(rewrites_alike) || !config.keys().all(|key| is_plain_key(key));
        if is_nodes && !ortres_fs::collation::alone() {
            return Err(MarketplaceFailure::HandBack(HandBack::Unsupported));
        }
        if !config.get("mcpServers").is_some_and(Value::is_object) {
            config.insert("mcpServers".to_owned(), empty());
        }
        Ok(config)
    }

    fn edit_mcp_servers(&self, edit: impl FnOnce(&mut Map<String, Value>)) -> Outcome<()> {
        let mut config = self.read_mcp_config()?;
        if let Some(servers) = (config.get_mut("mcpServers")).and_then(Value::as_object_mut) {
            edit(servers);
        }
        write_json(&self.mcp_config(), &Value::Object(config)).map_err(failed)
    }

    /// `writeMcpServer`.
    pub(super) fn write_mcp_server(
        &self,
        item: &Value,
        credentials: &Map<String, Value>,
        enabled: bool,
    ) -> Outcome<()> {
        let mcp = &item["mcp"];
        if !mcp.is_object() {
            return Err(MarketplaceFailure::detail(
                "The catalog item has no MCP configuration.",
            ));
        }
        let mut server = Map::new();
        let mut set = |key: &str, value: Value| server.insert(key.to_owned(), value);
        if mcp["transport"] == "stdio" {
            let required = mcp["requiredEnv"].as_array().into_iter().flatten();
            let env: Map<_, _> = required
                .filter_map(|field| credentials.get_key_value(field["key"].as_str()?))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            set("command", mcp["command"].clone());
            set("args", mcp["args"].clone());
            if !env.is_empty() {
                set("env", Value::Object(env));
            }
        } else {
            let headers = mcp_request_headers(mcp.get("headers"), credentials);
            set("type", mcp["transport"].clone());
            set("url", mcp["url"].clone());
            if !headers.is_empty() {
                set("headers", Value::Object(headers));
            }
        }
        set("disabled", Value::Bool(!enabled));
        let slug = slug_of(item["id"].as_str().unwrap_or_default());
        self.edit_mcp_servers(|servers| {
            servers.insert(slug, Value::Object(server));
        })
    }

    pub(super) fn remove_mcp_server(&self, item_id: &str) -> Outcome<()> {
        self.edit_mcp_servers(|servers| {
            servers.shift_remove(&slug_of(item_id));
        })
    }

    /// Whether the item's skill has its `SKILL.md`, enabled or not.
    pub(super) fn has_skill(&self, item_id: &str) -> bool {
        let slug = slug_of(item_id);
        let active = self.skills().join(&slug);
        let directory = if path_exists(&active) {
            active
        } else {
            self.disabled().join(slug)
        };
        path_exists(&directory.join(SKILL_FILE_NAME))
    }

    /// `writeSkill`, without the link into `~/.agents/skills`.
    pub(super) fn write_skill(&self, item: &Value, enabled: bool) -> Outcome<()> {
        let files = (item["skill"]["files"].as_array())
            .ok_or_else(|| MarketplaceFailure::detail("The catalog item has no skill files."))?;
        let slug = slug_of(item["id"].as_str().unwrap_or_default());
        let (active, disabled) = (self.skills().join(&slug), self.disabled().join(&slug));
        let (target, other) = if enabled {
            (active, disabled)
        } else {
            (disabled, active)
        };
        let replace = || {
            remove_all(&other)?;
            remove_all(&target)?;
            std::fs::create_dir_all(&target)
        };
        replace().map_err(failed)?;
        for file in files {
            let path = skill_file(&target, file).ok_or_else(|| {
                MarketplaceFailure::detail("The skill package contains an unsafe file path.")
            })?;
            let write = || {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, file["contents"].as_str().unwrap_or_default())
            };
            write().map_err(failed)?;
        }
        Ok(())
    }

    /// `setSkillEnabled`, without the link into `~/.agents/skills`.
    pub(super) fn set_skill_enabled(&self, item_id: &str, enabled: bool) -> Outcome<()> {
        let slug = slug_of(item_id);
        let (active, disabled) = (self.skills().join(&slug), self.disabled().join(&slug));
        let change = || {
            if enabled {
                if !path_exists(&active) && path_exists(&disabled) {
                    std::fs::create_dir_all(self.skills())?;
                    std::fs::rename(&disabled, &active)?;
                }
            } else if path_exists(&active) {
                std::fs::create_dir_all(self.disabled())?;
                remove_all(&disabled)?;
                std::fs::rename(&active, &disabled)?;
            }
            Ok(())
        };
        change().map_err(failed)
    }

    /// `skillFolderMatchesCatalog`: whether the folder still holds exactly what Marketplace wrote
    /// for this item. A stale record (the folder was removed elsewhere and the user added their
    /// own skill under the same name) must not let uninstall delete the user's copy.
    fn skill_folder_matches_catalog(&self, item: &Value, slug: &str) -> bool {
        let Some(files) = item["skill"]["files"].as_array() else {
            return false;
        };
        let folders = [self.skills(), self.disabled()].map(|folder| folder.join(slug));
        let Some(root) = folders.iter().find(|root| path_exists(root)) else {
            return true;
        };
        files.iter().all(|file| {
            skill_file(root, file)
                .and_then(|path| std::fs::read(path).ok())
                .is_some_and(|contents| {
                    Some(contents.as_slice()) == file["contents"].as_str().map(str::as_bytes)
                })
        })
    }

    /// `removeSkill`, without the link into `~/.agents/skills`. False when the folder is the
    /// user's.
    pub(super) fn remove_skill(&self, item: &Value) -> Outcome<bool> {
        let slug = slug_of(item["id"].as_str().unwrap_or_default());
        if !self.skill_folder_matches_catalog(item, &slug) {
            return Ok(false);
        }
        remove_all(&self.skills().join(&slug)).map_err(failed)?;
        remove_all(&self.disabled().join(&slug)).map_err(failed)?;
        Ok(true)
    }

    pub(super) async fn sync_agent_skills(&self) {
        let target = self.agents_skills_directory.to_string_lossy();
        sync_skills_to_directory(&self.data_directory, &target).await;
    }

    pub(super) fn write_template(&self, item: &Value) -> Outcome<()> {
        let template = (item["agentTemplate"].as_object())
            .ok_or_else(|| MarketplaceFailure::detail("The catalog item has no agent template."))?;
        let mut payload = Map::new();
        for key in ["id", "name", "version"] {
            payload.insert(key.to_owned(), item[key].clone());
        }
        payload.extend(template.clone());
        let path = self.template(item["id"].as_str().unwrap_or_default());
        write_json(&path, &Value::Object(payload)).map_err(failed)
    }

    pub(super) fn remove_template(&self, item_id: &str) -> Outcome<()> {
        match std::fs::remove_file(self.template(item_id)) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(error)),
            _ => Ok(()),
        }
    }

    /// `foreignEntry`. The library is shared with skills and servers the user adds by hand.
    /// Marketplace replaces only what its state says it installed; a same-named entry it has no
    /// record of is the user's.
    pub(super) fn foreign_entry(&self, item: &Value) -> Outcome<Option<String>> {
        let slug = slug_of(item["id"].as_str().unwrap_or_default());
        if item["category"] == "skill" && path_exists(&self.skills().join(&slug)) {
            return Ok(Some(format!(
                "The skill library already has a skill named \"{slug}\" that Marketplace did not install. Rename or remove it, then install again."
            )));
        }
        if item["category"] == "mcp" && self.read_mcp_config()?["mcpServers"].get(&slug).is_some() {
            return Ok(Some(format!(
                "The library's mcp.json already has a server named \"{slug}\" that Marketplace did not install. Rename or remove it, then install again."
            )));
        }
        Ok(None)
    }
}

/// The file's place in the skill folder; `None` when it would leave it.
fn skill_file(folder: &Path, file: &Value) -> Option<PathBuf> {
    let relative = Path::new(file["path"].as_str()?);
    (relative.components())
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        .then(|| folder.join(relative))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn a_broken_state_file_is_told_and_not_taken_as_empty_without_node() {
        let told = |contents: &str| match state_alone(Ok(contents.as_bytes().to_vec())) {
            Err(MarketplaceFailure::Error { detail }) => detail,
            other => format!("{other:?}"),
        };
        let unreadable = "The marketplace state file is unreadable and will not be overwritten: ";
        assert!(told("{ not json").starts_with(unreadable));
        assert!(told("[]").contains("malformed"));
        assert!(told(r#"{"installations":[]}"#).contains("no valid installations map"));

        let missing = state_alone(Err(io::Error::from(ErrorKind::NotFound)));
        assert_eq!(missing, Ok(Map::new()));
        let state = r#"{"installations":{"mcp:gone":{"size":1.5}}}"#;
        let kept = state_alone(Ok(state.as_bytes().to_vec())).unwrap();
        assert_eq!(kept["mcp:gone"], json!({ "size": 1.5 }));
    }
}
