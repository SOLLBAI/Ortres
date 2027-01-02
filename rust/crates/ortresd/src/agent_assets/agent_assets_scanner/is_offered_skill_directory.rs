#![allow(dead_code)]
//! Port of `apps/server/src/agentAssets/AgentAssetsScanner.ts` lines 316–638 (part 2).
//!
//! `makeLayer` is `AgentAssetsScanner::make`; the project store is a trait, served by
//! `ProjectStoreShells`.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use ortres_paths::normalize_project_path_for_comparison;
use serde_json::{Map, Value};

use super::super::skill_library::{
    ImportInput, LibrarySkill, SKILL_FILE_NAME, TURN_LOST, import_library_skill, is_path_inside,
    library_skills_directory, list_library_skills, remove_library_skill, sync_skills_to_directory,
};
use super::marketplace_mcp_scope::{
    forget_marketplace_mcp_installation, forget_marketplace_skill_installation,
};
use super::{
    AgentAssetsProjectRoot, AgentAssetsResult, AgentAssetsScanInput, MCP_FILE_NAME, MCP_GROUPS,
    data_directory_of, harness_config, harness_mcp_files, harness_skill_directories,
    parse_json_or_jsonc, path_to_string, project_skill_directories, read_file_or_null,
    scan_agent_assets,
};
use crate::shared_file_turn::StillHeld;

const NOT_OFFERED: &str = "That folder was not offered by this environment. Choose a skill from a registered project or the app library.";

/// `AgentAssetsError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentAssetsError {
    pub detail: String,
}

fn error(detail: impl Into<String>) -> AgentAssetsError {
    AgentAssetsError {
        detail: detail.into(),
    }
}

/// `ProjectStore.listShells`, as `{ path: workspaceRoot, title }`. A failing store lists nothing.
pub trait ProjectShells: Send + Sync {
    fn list_shells(&self)
    -> Pin<Box<dyn Future<Output = Vec<AgentAssetsProjectRoot>> + Send + '_>>;
}

/// The projects of the environment's database. Opened for each read, so a database that does not
/// exist yet lists nothing.
pub struct ProjectStoreShells {
    pub database_path: String,
}

impl ProjectShells for ProjectStoreShells {
    fn list_shells(
        &self,
    ) -> Pin<Box<dyn Future<Output = Vec<AgentAssetsProjectRoot>> + Send + '_>> {
        let path = self.database_path.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || read_project_roots(&path).unwrap_or_default())
                .await
                .unwrap_or_default()
        })
    }
}

fn read_project_roots(database_path: &str) -> rusqlite::Result<Vec<AgentAssetsProjectRoot>> {
    let connection = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut statement = connection.prepare(
        "SELECT workspace_root, title FROM projection_projects WHERE deleted_at IS NULL ORDER BY created_at ASC, project_id ASC",
    )?;
    statement
        .query_map([], |row| {
            Ok(AgentAssetsProjectRoot {
                path: row.get(0)?,
                title: row.get(1)?,
            })
        })?
        .collect()
}

fn resolve(value: &str) -> PathBuf {
    let absolute = std::path::absolute(value).unwrap_or_else(|_| PathBuf::from(value));
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

fn normalized_path(value: &str) -> String {
    normalize_project_path_for_comparison(&path_to_string(&resolve(value)))
}

struct OfferedInput<'a> {
    directory: &'a str,
    library_directory: String,
    project_roots: Vec<String>,
    harness_directories: Vec<String>,
}

async fn is_offered_skill_directory(input: OfferedInput<'_>) -> bool {
    let resolved = resolve(input.directory);
    let Some(parent) = resolved.parent() else {
        return false;
    };
    let parent = normalized_path(&path_to_string(parent));
    // Each skills directory with the folder its skills must stay inside.
    let mut skill_roots = vec![(input.library_directory.clone(), input.library_directory)];
    skill_roots.extend(input.project_roots.into_iter().flat_map(|root| {
        project_skill_directories(&root).map(|skills| (path_to_string(&skills), root.clone()))
    }));
    skill_roots.extend(
        input
            .harness_directories
            .into_iter()
            .map(|directory| (directory.clone(), directory)),
    );
    // The client may only name a folder the scanner can report: a direct child of the library, a
    // registered project's skills directory, or a harness skills directory.
    let Some((_, boundary)) = skill_roots
        .into_iter()
        .find(|(skills, _)| normalized_path(skills) == parent)
    else {
        return false;
    };
    let Ok(entry) = tokio::fs::symlink_metadata(&resolved).await else {
        return false;
    };
    if !entry.is_dir() && !entry.is_symlink() {
        return false;
    }
    if entry.is_symlink() {
        let (Ok(target), Ok(boundary)) = (
            tokio::fs::canonicalize(&resolved).await,
            tokio::fs::canonicalize(&boundary).await,
        ) else {
            return false;
        };
        if !is_path_inside(&path_to_string(&boundary), &path_to_string(&target)) {
            return false;
        }
    }
    read_file_or_null(&resolved.join(SKILL_FILE_NAME))
        .await
        .is_some()
}

enum EditOutcome {
    Edited,
    Missing,
    Unreadable,
}

type Mutate = fn(Map<String, Value>, bool) -> Option<Map<String, Value>>;

pub struct AgentAssetsScanner {
    home_directory: String,
    data_directory: String,
    project_store: Arc<dyn ProjectShells>,
    still_held: StillHeld,
}

impl AgentAssetsScanner {
    /// Edits then write only while `still_held` says so.
    pub fn under(self, still_held: StillHeld) -> Self {
        Self { still_held, ..self }
    }

    fn check_turn(&self) -> Result<(), AgentAssetsError> {
        if (self.still_held)() {
            Ok(())
        } else {
            Err(error(TURN_LOST))
        }
    }

    pub async fn make(
        home_directory: Option<String>,
        data_directory: Option<String>,
        project_store: Arc<dyn ProjectShells>,
    ) -> Self {
        let home_directory =
            home_directory.unwrap_or_else(ortres_shared::host_process::home_directory);
        let data_directory = data_directory.unwrap_or_else(|| {
            data_directory_of(&AgentAssetsScanInput {
                home_directory: home_directory.clone(),
                project_roots: None,
                data_directory: None,
                now: String::new(),
            })
        });
        let scanner = Self {
            home_directory,
            data_directory,
            project_store,
            still_held: Arc::new(|| true),
        };
        // Link the library once at startup, then after every mutation below.
        scanner.sync_skills().await;
        scanner
    }

    /// Harnesses that do not take the library plugin (Kilo, OpenCode, Codex) read this folder.
    async fn sync_skills(&self) {
        let target = Path::new(&self.home_directory)
            .join(".agents")
            .join("skills");
        sync_skills_to_directory(&self.data_directory, &path_to_string(&target)).await;
    }

    fn library_directory(&self) -> String {
        path_to_string(&Path::new(&self.data_directory).join("library"))
    }

    pub async fn scan(&self, requested: &[AgentAssetsProjectRoot]) -> AgentAssetsResult {
        let now =
            crate::iso::format(jiff::Timestamp::now().as_millisecond() as f64).unwrap_or_default();
        // A client names projects; only the environment's own roots are read, never the path as
        // sent, so a stale root or a path (or network host) the client made up is dropped.
        let projects = if requested.is_empty() {
            Vec::new()
        } else {
            self.project_store.list_shells().await
        };
        let known: HashMap<String, AgentAssetsProjectRoot> = projects
            .into_iter()
            .map(|project| {
                (
                    normalize_project_path_for_comparison(&project.path),
                    project,
                )
            })
            .collect();
        let project_roots = requested
            .iter()
            .filter_map(|root| {
                known
                    .get(&normalize_project_path_for_comparison(&root.path))
                    .cloned()
            })
            .collect();
        scan_agent_assets(AgentAssetsScanInput {
            home_directory: self.home_directory.clone(),
            data_directory: Some(self.data_directory.clone()),
            now,
            project_roots: Some(project_roots),
        })
        .await
    }

    async fn is_offered(&self, directory: &str) -> bool {
        let projects = self.project_store.list_shells().await;
        is_offered_skill_directory(OfferedInput {
            directory,
            library_directory: path_to_string(&library_skills_directory(&self.data_directory)),
            project_roots: projects.into_iter().map(|project| project.path).collect(),
            harness_directories: harness_skill_directories(&self.home_directory)
                .into_iter()
                .map(|(_, directory)| path_to_string(&directory))
                .collect(),
        })
        .await
    }

    pub async fn install_skill(
        &self,
        directory: &str,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        if !self.is_offered(directory).await {
            return Err(error(NOT_OFFERED));
        }
        import_library_skill(ImportInput {
            base_directory: self.data_directory.clone(),
            source_directory: path_to_string(&resolve(directory)),
            name: None,
            force: None,
            exact_name: None,
            still_held: Arc::clone(&self.still_held),
        })
        .await
        .map_err(error)?;
        self.sync_skills().await;
        Ok(self.scan(requested_roots).await)
    }

    async fn find_library_skill(&self, slug: &str) -> Result<LibrarySkill, AgentAssetsError> {
        list_library_skills(&self.data_directory)
            .await
            .into_iter()
            .find(|skill| skill.name == slug)
            .ok_or_else(|| {
                error(format!(
                    "No skill named {slug} is in the app library. Refresh and try again."
                ))
            })
    }

    /// Removes a library skill by the folder name the scan reported as its slug.
    pub async fn remove_skill(
        &self,
        slug: &str,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        let skill = self.find_library_skill(slug).await?;
        self.check_turn()?;
        let removed = remove_library_skill(&self.data_directory, &skill.name, Some(true))
            .await
            .map_err(error)?;
        if !removed {
            return Err(error(format!(
                "Could not remove {slug} from the app library."
            )));
        }
        self.sync_skills().await;
        // The folder is gone, so any Marketplace record for it is stale: drop it, or
        // Marketplace keeps showing the skill installed (and could later uninstall a
        // same-named skill the user adds themselves).
        self.check_turn()?;
        forget_marketplace_skill_installation(&self.library_directory(), &skill.name).await;
        Ok(self.scan(requested_roots).await)
    }

    /// Rewrites the library `mcp.json` through `mutate`. A missing or unreadable file is
    /// refused, so a hand-edited syntax error is never silently replaced with an empty file.
    async fn edit_library_mcp_config_file(
        &self,
        name: &str,
        mutate: Mutate,
        enabled: bool,
    ) -> Result<EditOutcome, AgentAssetsError> {
        let mcp_path = Path::new(&self.data_directory)
            .join("library")
            .join(MCP_FILE_NAME);
        let Some(raw) = read_file_or_null(&mcp_path).await else {
            return Ok(EditOutcome::Missing);
        };
        let Ok(Value::Object(mut record)) = serde_json::from_str::<Value>(&raw) else {
            return Ok(EditOutcome::Unreadable);
        };
        for section in ["mcpServers", "mcp", "servers"] {
            let Some(Value::Object(entries)) = record.get_mut(section) else {
                continue;
            };
            let Some(entry) = entries.get(name) else {
                continue;
            };
            let entry_record = entry.as_object().cloned().unwrap_or_default();
            match mutate(entry_record, enabled) {
                Some(next) => {
                    entries.insert(name.to_string(), Value::Object(next));
                }
                None => {
                    entries.shift_remove(name);
                }
            }
            self.check_turn()?;
            tokio::fs::write(&mcp_path, Value::Object(record).to_string())
                .await
                .map_err(|cause| error(cause.to_string()))?;
            return Ok(EditOutcome::Edited);
        }
        Ok(EditOutcome::Missing)
    }

    async fn edit_library_mcp_config(
        &self,
        name: &str,
        mutate: Mutate,
        enabled: bool,
    ) -> Result<(), AgentAssetsError> {
        match self
            .edit_library_mcp_config_file(name, mutate, enabled)
            .await?
        {
            EditOutcome::Edited => Ok(()),
            EditOutcome::Unreadable => Err(error(
                "The library's mcp.json is unreadable and cannot be edited.",
            )),
            EditOutcome::Missing => Err(error(format!(
                "No MCP server named {name} is in the app library. Refresh and try again."
            ))),
        }
    }

    /// Removes a library MCP server from the library `mcp.json` by its scan-reported name.
    pub async fn remove_mcp_server(
        &self,
        name: &str,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        self.edit_library_mcp_config(name, |_, _| None, false)
            .await?;
        // The entry is gone, so any Marketplace record for it is stale: drop it.
        self.check_turn()?;
        forget_marketplace_mcp_installation(&self.library_directory(), name).await;
        Ok(self.scan(requested_roots).await)
    }

    /// Changes one entry of a harness's own file, which must be one that the scan reads.
    async fn edit_harness_config(
        &self,
        path: &str,
        name: &str,
        change: impl Fn(&str) -> Option<String>,
    ) -> Result<(), AgentAssetsError> {
        let wanted = normalized_path(path);
        let file = harness_mcp_files(&self.home_directory)
            .into_iter()
            .filter(|(harness, _)| *harness != "Codex")
            .map(|(_, file)| file)
            .find(|file| normalized_path(&path_to_string(file)) == wanted)
            .ok_or_else(|| error(format!("{path} is no file that can be changed here.")))?;
        // A linked file stays a link.
        let file = tokio::fs::canonicalize(&file).await.unwrap_or(file);
        let cannot = |cause: std::io::Error| error(format!("{path} cannot be changed: {cause}"));
        let before = tokio::fs::read_to_string(&file).await.map_err(cannot)?;
        let after = change(&before)
            .filter(|after| parse_json_or_jsonc(after).is_some())
            .ok_or_else(|| {
                error(format!(
                    "{name} was not found in {path}, or the file is unreadable. Nothing was changed."
                ))
            })?;
        let mut copy = file.clone().into_os_string();
        copy.push(".ortres-tmp");
        let copy = PathBuf::from(copy);
        // A copy keeps the file's permissions.
        tokio::fs::copy(&file, &copy).await.map_err(cannot)?;
        let written = async {
            tokio::fs::write(&copy, &after).await.map_err(cannot)?;
            self.check_turn()?;
            if tokio::fs::read_to_string(&file).await.map_err(cannot)? != before {
                return Err(error(format!(
                    "{path} was changed meanwhile. Nothing was changed; try again."
                )));
            }
            tokio::fs::rename(&copy, &file).await.map_err(cannot)
        }
        .await;
        if written.is_err() {
            let _ = tokio::fs::remove_file(&copy).await;
        }
        written
    }

    /// Takes a server out of a harness's own file.
    pub async fn remove_harness_mcp_server(
        &self,
        name: &str,
        path: &str,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        let without = |text: &str| harness_config::without_server(text, name);
        self.edit_harness_config(path, name, without).await?;
        Ok(self.scan(requested_roots).await)
    }

    /// Switches a server in a harness's own file, where the harness has such a setting.
    pub async fn set_harness_mcp_server_enabled(
        &self,
        name: &str,
        path: &str,
        enabled: bool,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        let switched = |text: &str| harness_config::with_enabled(text, name, enabled);
        self.edit_harness_config(path, name, switched).await?;
        Ok(self.scan(requested_roots).await)
    }

    /// Sets one library MCP server's `disabled` flag in the library `mcp.json`.
    pub async fn set_mcp_server_enabled(
        &self,
        name: &str,
        enabled: bool,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        self.edit_library_mcp_config(
            name,
            |mut entry, enabled| {
                entry.insert("disabled".to_string(), Value::Bool(!enabled));
                Some(entry)
            },
            enabled,
        )
        .await?;
        Ok(self.scan(requested_roots).await)
    }

    /// Replaces a library skill with the contents of another offered skill folder.
    pub async fn update_skill(
        &self,
        slug: &str,
        directory: &str,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        let skill = self.find_library_skill(slug).await?;
        let source_directory = path_to_string(&resolve(directory));
        if normalized_path(&source_directory) == normalized_path(&skill.directory) {
            return Err(error(
                "That is the library copy itself. Choose the updated skill folder instead.",
            ));
        }
        if !self.is_offered(&source_directory).await {
            return Err(error(NOT_OFFERED));
        }
        import_library_skill(ImportInput {
            base_directory: self.data_directory.clone(),
            source_directory,
            name: Some(skill.name),
            force: Some(true),
            exact_name: Some(true),
            still_held: Arc::clone(&self.still_held),
        })
        .await
        .map_err(error)?;
        self.sync_skills().await;
        Ok(self.scan(requested_roots).await)
    }

    /// Adds or edits an MCP server of this environment (`None`) or one project (`Some(path)`).
    pub async fn upsert_mcp_server(
        &self,
        name: &str,
        project_root: Option<&str>,
        definition: &Value,
        enabled: bool,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        let entry = normalize_mcp_server(definition)
            .ok_or_else(|| error("The MCP server needs a command or URL."))?;
        self.edit_mcp_servers_file(project_root, |servers| {
            servers.insert(name.to_owned(), with_mcp_disabled(entry, !enabled));
            true
        })
        .await?;
        Ok(self.scan(requested_roots).await)
    }

    /// Adds servers from the agents' own config files, or the given definitions, when absent.
    pub async fn import_mcp_servers(
        &self,
        project_root: Option<&str>,
        definitions: Vec<(String, Value)>,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        let definitions = if definitions.is_empty() {
            harness_mcp_definitions(&self.home_directory).await
        } else {
            definitions
        };
        let normalized: Vec<(String, Value)> = definitions
            .into_iter()
            .filter_map(|(name, definition)| {
                normalize_mcp_server(&definition).map(|entry| (name, entry))
            })
            .collect();
        if normalized.is_empty() {
            return Err(error(
                "No MCP servers were found in your agents' config files.",
            ));
        }
        self.edit_mcp_servers_file(project_root, |servers| {
            for (name, entry) in normalized {
                if !servers.contains_key(&name) {
                    servers.insert(name, entry);
                }
            }
            true
        })
        .await?;
        Ok(self.scan(requested_roots).await)
    }

    /// Removes an MCP server from this environment or one project.
    pub async fn remove_owned_mcp_server(
        &self,
        name: &str,
        project_root: Option<&str>,
        requested_roots: &[AgentAssetsProjectRoot],
    ) -> Result<AgentAssetsResult, AgentAssetsError> {
        if project_root.is_none() {
            return self.remove_mcp_server(name, requested_roots).await;
        }
        let existed = self
            .edit_mcp_servers_file(project_root, |servers| servers.shift_remove(name).is_some())
            .await?;
        if !existed {
            return Err(error(format!(
                "No MCP server named {name} is in this project."
            )));
        }
        Ok(self.scan(requested_roots).await)
    }

    /// Rewrites the `mcpServers` map of the library or a project's `.mcp.json`. Answers what
    /// `edit` did: whether it changed anything.
    async fn edit_mcp_servers_file(
        &self,
        project_root: Option<&str>,
        edit: impl FnOnce(&mut Map<String, Value>) -> bool,
    ) -> Result<bool, AgentAssetsError> {
        let path = match project_root {
            Some(root) => {
                let known = self
                    .project_store
                    .list_shells()
                    .await
                    .into_iter()
                    .any(|project| {
                        normalize_project_path_for_comparison(&project.path)
                            == normalize_project_path_for_comparison(root)
                    });
                if !known {
                    return Err(error(format!(
                        "The project {root} is not known to this environment."
                    )));
                }
                Path::new(root).join(".mcp.json")
            }
            None => Path::new(&self.library_directory()).join(MCP_FILE_NAME),
        };
        let mut config = match tokio::fs::read_to_string(&path).await {
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(object)) => object,
                _ => {
                    let name = path_to_string(&path);
                    return Err(error(format!(
                        "{name} is unreadable and will not be overwritten."
                    )));
                }
            },
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(cause) => {
                return Err(error(format!(
                    "{} cannot be read: {cause}",
                    path_to_string(&path)
                )));
            }
        };
        let servers = config
            .entry("mcpServers".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !servers.is_object() {
            *servers = Value::Object(Map::new());
        }
        let Some(servers) = servers.as_object_mut() else {
            return Ok(false);
        };
        let changed = edit(servers);
        if !changed {
            return Ok(false);
        }
        self.check_turn()?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|cause| error(cause.to_string()))?;
        }
        let written = format!("{}\n", Value::Object(config));
        tokio::fs::write(&path, written)
            .await
            .map_err(|cause| error(cause.to_string()))?;
        Ok(true)
    }
}

fn with_mcp_disabled(mut entry: Value, disabled: bool) -> Value {
    if let Some(entry) = entry.as_object_mut() {
        entry.insert("disabled".to_owned(), Value::Bool(disabled));
    }
    entry
}

/// A server definition as `mcp.json` keeps it, accepted from form rows or agent configs.
fn normalize_mcp_server(definition: &Value) -> Option<Value> {
    let transport = definition.get("transport").unwrap_or(definition);
    let strings = |value: Option<&Value>| -> Option<Vec<String>> {
        match value {
            None | Some(Value::Null) => Some(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect(),
            Some(_) => None,
        }
    };
    let pairs = |value: Option<&Value>| -> Option<Map<String, Value>> {
        match value {
            None | Some(Value::Null) => Some(Map::new()),
            Some(Value::Object(entries)) => entries
                .iter()
                .map(|(key, value)| {
                    if key.is_empty() || key.trim().is_empty() || !Value::is_string(value) {
                        return None;
                    }
                    Some((key.clone(), value.clone()))
                })
                .collect(),
            Some(Value::Array(items)) => {
                let mut map = Map::new();
                for item in items {
                    let key = item.get("name").or_else(|| item.get("key"))?.as_str()?;
                    let value = item
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if key.trim().is_empty() {
                        return None;
                    }
                    map.insert(key.to_owned(), Value::String(value.to_owned()));
                }
                Some(map)
            }
            Some(_) => None,
        }
    };
    let kind = transport.get("type").and_then(Value::as_str).unwrap_or(
        if transport.get("url").is_some() {
            "http"
        } else {
            "stdio"
        },
    );
    match kind {
        "http" | "http-sse" => {
            let url = transport.get("url")?.as_str()?.trim();
            if url.is_empty() {
                return None;
            }
            let mut entry = Map::new();
            entry.insert("type".to_owned(), Value::String("http".to_owned()));
            entry.insert("url".to_owned(), Value::String(url.to_owned()));
            let headers = pairs(transport.get("headers"))?;
            if !headers.is_empty() {
                entry.insert("headers".to_owned(), Value::Object(headers));
            }
            if let Some(disabled) = transport.get("disabled").and_then(Value::as_bool) {
                entry.insert("disabled".to_owned(), Value::Bool(disabled));
            }
            Some(Value::Object(entry))
        }
        "stdio" => {
            let (command, extra_args) = match transport.get("command")? {
                Value::String(command) => (command.trim().to_owned(), Vec::new()),
                Value::Array(items) => {
                    let mut values = items
                        .iter()
                        .map(|item| item.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()?;
                    if values.is_empty() {
                        return None;
                    }
                    let command = values.remove(0);
                    (command.trim().to_owned(), values)
                }
                _ => return None,
            };
            if command.is_empty() {
                return None;
            }
            let mut args = strings(transport.get("args"))?;
            args.extend(extra_args);
            let mut entry = Map::new();
            entry.insert("command".to_owned(), Value::String(command));
            if !args.is_empty() {
                entry.insert(
                    "args".to_owned(),
                    Value::Array(args.into_iter().map(Value::String).collect()),
                );
            }
            let env = pairs(transport.get("env"))?;
            if !env.is_empty() {
                entry.insert("env".to_owned(), Value::Object(env));
            }
            if let Some(disabled) = transport.get("disabled").and_then(Value::as_bool) {
                entry.insert("disabled".to_owned(), Value::Bool(disabled));
            }
            Some(Value::Object(entry))
        }
        _ => None,
    }
}

/// Servers the agents load from their own config files.
async fn harness_mcp_definitions(home: &str) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for (harness, path) in harness_mcp_files(home) {
        let Some(text) = read_file_or_null(&path).await else {
            continue;
        };
        let parsed = if harness == "Codex" {
            harness_config::codex_servers(&text)
        } else {
            parse_json_or_jsonc(&text).unwrap_or(Value::Null)
        };
        let Some(root) = parsed.as_object() else {
            continue;
        };
        for group in MCP_GROUPS {
            let Some(servers) = root.get(group).and_then(Value::as_object) else {
                continue;
            };
            for (name, definition) in servers {
                if name.trim().is_empty() || normalize_mcp_server(definition).is_none() {
                    continue;
                }
                if !found.iter().any(|(existing, _)| existing == name) {
                    found.push((name.clone(), definition.clone()));
                }
            }
        }
    }
    found
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::{AgentAssetOrigin, AgentAssetSkill};
    use super::*;

    struct Shells(Vec<AgentAssetsProjectRoot>);

    impl ProjectShells for Shells {
        fn list_shells(
            &self,
        ) -> Pin<Box<dyn Future<Output = Vec<AgentAssetsProjectRoot>> + Send + '_>> {
            Box::pin(async { self.0.clone() })
        }
    }

    struct Roots {
        temp: tempfile::TempDir,
        home: PathBuf,
        data: PathBuf,
        project: PathBuf,
    }

    fn roots() -> Roots {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        Roots {
            data: home.join(".t3"),
            home,
            project,
            temp,
        }
    }

    impl Roots {
        /// `withScanner`, over projects titled "Project 1", "Project 2" and so on.
        async fn scanner(&self, known: &[&str]) -> AgentAssetsScanner {
            AgentAssetsScanner::make(
                Some(path_to_string(&self.home)),
                Some(path_to_string(&self.data)),
                Arc::new(Shells(
                    known
                        .iter()
                        .enumerate()
                        .map(|(index, path)| project_root(path, &format!("Project {}", index + 1)))
                        .collect(),
                )),
            )
            .await
        }

        fn project(&self) -> String {
            path_to_string(&self.project)
        }

        fn project_skills(&self) -> PathBuf {
            self.project.join(".claude").join("skills")
        }

        async fn library_names(&self) -> Vec<String> {
            list_library_skills(&path_to_string(&self.data))
                .await
                .into_iter()
                .map(|skill| skill.name)
                .collect()
        }

        fn library(&self) -> PathBuf {
            self.data.join("library")
        }
    }

    fn project_root(path: &str, title: &str) -> AgentAssetsProjectRoot {
        AgentAssetsProjectRoot {
            path: path.to_string(),
            title: title.to_string(),
        }
    }

    fn write_file(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn write_skill(directory: &Path, folder: &str, name: &str, description: &str) -> String {
        let skill = directory.join(folder);
        write_file(
            &skill.join(SKILL_FILE_NAME),
            &format!("---\nname: {name}\ndescription: {description}\n---\n"),
        );
        path_to_string(&skill)
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn slugs(result: &AgentAssetsResult) -> Vec<&str> {
        result
            .skills
            .iter()
            .map(|skill| skill.slug.as_str())
            .collect()
    }

    /// A local folder spelled as a network path, so the test never contacts a host.
    fn network_spelling(root: &str) -> String {
        if cfg!(windows) {
            format!("\\\\?\\{root}")
        } else {
            format!("//{root}")
        }
    }

    /// `makeProject`: a project folder whose `.mcp.json` names one server.
    fn make_project(roots: &Roots, server_name: &str) -> String {
        let root = roots.temp.path().join(format!("project-{server_name}"));
        write_file(
            &root.join(".mcp.json"),
            &json!({ "mcpServers": { server_name: { "command": "node" } } }).to_string(),
        );
        path_to_string(&root)
    }

    async fn scan_projects(
        roots: &Roots,
        known: &[&str],
        requested: &[AgentAssetsProjectRoot],
    ) -> Vec<String> {
        roots
            .scanner(known)
            .await
            .scan(requested)
            .await
            .mcp_servers
            .into_iter()
            .filter(|server| server.origin == Some(AgentAssetOrigin::Project))
            .map(|server| server.name)
            .collect()
    }

    fn names_from(result: &AgentAssetsResult, origin: &AgentAssetOrigin) -> Vec<String> {
        let mut names: Vec<String> = result
            .skills
            .iter()
            .filter(|skill| skill.origin.as_ref() == Some(origin))
            .map(|skill| skill.name.clone())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn scans_a_known_project_root_and_drops_a_path_the_environment_does_not_know() {
        let roots = roots();
        let known = make_project(&roots, "known");
        let unknown = make_project(&roots, "unknown");
        let names = scan_projects(
            &roots,
            &[&known],
            &[
                project_root(&format!("{known}{}", std::path::MAIN_SEPARATOR), "Known"),
                project_root(&unknown, "Unknown"),
            ],
        )
        .await;
        assert_eq!(names, vec!["known"]);
    }

    #[tokio::test]
    async fn lists_a_projects_skills_from_agents_and_claude_skills() {
        let roots = roots();
        write_skill(
            &roots.project.join(".agents").join("skills"),
            "agent-side",
            "Agent side",
            "a",
        );
        write_skill(&roots.project_skills(), "claude-side", "Claude side", "b");
        let project = roots.project();
        let result = roots
            .scanner(&[&project])
            .await
            .scan(&[project_root(&project, "Project")])
            .await;
        assert_eq!(
            names_from(&result, &AgentAssetOrigin::Project),
            vec!["Agent side", "Claude side"]
        );
    }

    #[tokio::test]
    async fn drops_an_unknown_network_path_and_scans_a_project_on_one() {
        let roots = roots();
        let local = make_project(&roots, "local");
        let made = network_spelling(&make_project(&roots, "made-up"));
        let share = network_spelling(&make_project(&roots, "share"));
        let names = scan_projects(
            &roots,
            &[&local, &share],
            &[
                project_root(&made, "Made up"),
                project_root(&share, "Share"),
            ],
        )
        .await;
        assert_eq!(names, vec!["share"]);
    }

    #[tokio::test]
    async fn creates_edits_imports_and_project_scopes_mcp_servers() {
        let roots = roots();
        let scanner = roots.scanner(&[&roots.project()]).await;
        let requested = vec![project_root(&roots.project(), "Project 1")];
        scanner
            .upsert_mcp_server(
                "private",
                None,
                &serde_json::json!({
                    "type": "stdio",
                    "command": "node",
                    "args": ["server.js"],
                    "env": [{ "name": "TOKEN", "value": "x" }],
                }),
                true,
                &requested,
            )
            .await
            .unwrap();
        let library = read_json(&roots.library().join("mcp.json"));
        assert_eq!(library["mcpServers"]["private"]["command"], "node");
        assert_eq!(
            library["mcpServers"]["private"]["args"],
            serde_json::json!(["server.js"])
        );
        assert_eq!(library["mcpServers"]["private"]["env"]["TOKEN"], "x");

        scanner
            .upsert_mcp_server(
                "private",
                None,
                &serde_json::json!({ "type": "http", "url": "https://mcp.example/http", "headers": { "Authorization": "Bearer y" } }),
                false,
                &requested,
            )
            .await
            .unwrap();
        let library = read_json(&roots.library().join("mcp.json"));
        assert_eq!(
            library["mcpServers"]["private"]["url"],
            "https://mcp.example/http"
        );
        assert_eq!(library["mcpServers"]["private"]["disabled"], true);

        scanner
            .upsert_mcp_server(
                "local",
                Some(&roots.project()),
                &serde_json::json!({ "type": "stdio", "command": "local-mcp" }),
                true,
                &requested,
            )
            .await
            .unwrap();
        let project = read_json(&roots.project.join(".mcp.json"));
        assert_eq!(project["mcpServers"]["local"]["command"], "local-mcp");
        let scanned = scanner.scan(&requested).await;
        assert!(
            scanned
                .mcp_servers
                .iter()
                .any(|server| server.name == "local")
        );
        let elsewhere = scanner.scan(&[]).await;
        assert!(
            !elsewhere
                .mcp_servers
                .iter()
                .any(|server| server.name == "local")
        );

        write_file(
            &roots.home.join(".claude.json"),
            r#"{"mcpServers":{"imported":{"command":"import-mcp","args":["a","b"]}}}"#,
        );
        scanner
            .import_mcp_servers(None, Vec::new(), &requested)
            .await
            .unwrap();
        let library = read_json(&roots.library().join("mcp.json"));
        assert_eq!(library["mcpServers"]["imported"]["command"], "import-mcp");
        assert_eq!(
            library["mcpServers"]["imported"]["args"],
            serde_json::json!(["a", "b"])
        );

        scanner
            .remove_owned_mcp_server("local", Some(&roots.project()), &requested)
            .await
            .unwrap();
        assert!(
            !read_json(&roots.project.join(".mcp.json"))["mcpServers"]
                .as_object()
                .unwrap()
                .contains_key("local")
        );
    }

    #[tokio::test]
    async fn lists_skills_and_mcp_servers_configured_directly_in_a_harness() {
        let roots = roots();
        let config = roots.home.join(".config");
        write_skill(
            &config.join("kilo").join("skills"),
            "kilo-only",
            "Kilo only",
            "a",
        );
        write_skill(
            &roots.home.join(".agents").join("skills"),
            "find-skills",
            "Find skills",
            "b",
        );
        write_file(
            &config.join("kilo").join("kilo.jsonc"),
            "{\n  // harness server\n  \"mcpServers\": { \"forma\": { \"command\": [\"npx\", \"forma\"] } },\n}",
        );
        write_file(
            &config.join("opencode").join("opencode.json"),
            &json!({ "mcp": { "rea": { "type": "local", "command": ["rea"] } } }).to_string(),
        );
        let result = roots.scanner(&[]).await.scan(&[]).await;
        assert_eq!(
            names_from(&result, &AgentAssetOrigin::Harness),
            vec!["Find skills", "Kilo only"]
        );
        let servers: Vec<(&str, &str)> = result
            .mcp_servers
            .iter()
            .filter(|server| server.origin == Some(AgentAssetOrigin::Harness))
            .map(|server| (server.name.as_str(), server.source.as_str()))
            .collect();
        assert_eq!(servers, vec![("forma", "Kilo Code"), ("rea", "OpenCode")]);
    }

    #[tokio::test]
    async fn installs_a_skill_the_scanner_reported_for_a_registered_project() {
        let roots = roots();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "a");
        let result = roots
            .scanner(&[&roots.project()])
            .await
            .install_skill(&format!("{skill}{}", std::path::MAIN_SEPARATOR), &[])
            .await
            .unwrap();
        assert!(slugs(&result).contains(&"alpha"));
        assert_eq!(roots.library_names().await, vec!["alpha"]);
    }

    #[tokio::test]
    async fn copies_a_harness_skill_into_the_shared_library() {
        let roots = roots();
        let harness = roots.home.join(".config").join("kilo").join("skills");
        let skill = write_skill(&harness, "kilo-only", "Kilo only", "a");
        let result = roots
            .scanner(&[])
            .await
            .install_skill(&skill, &[])
            .await
            .unwrap();
        assert!(slugs(&result).contains(&"kilo-only"));
        assert_eq!(roots.library_names().await, vec!["kilo-only"]);
    }

    #[tokio::test]
    async fn returns_project_skills_and_mcp_servers_after_an_import_when_given_the_roots() {
        let roots = roots();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "a");
        write_file(
            &roots.project.join(".mcp.json"),
            &json!({ "mcpServers": { "local": { "command": "node" } } }).to_string(),
        );
        let project = roots.project();
        let result = roots
            .scanner(&[&project])
            .await
            .install_skill(&skill, &[project_root(&project, "Project 1")])
            .await
            .unwrap();
        let skills: Vec<_> = result
            .skills
            .iter()
            .map(|skill| (skill.slug.as_str(), skill.origin.clone()))
            .collect();
        assert_eq!(
            skills,
            vec![
                ("alpha", Some(AgentAssetOrigin::Library)),
                ("alpha", Some(AgentAssetOrigin::Project))
            ]
        );
        let servers: Vec<_> = result
            .mcp_servers
            .iter()
            .map(|server| (server.name.as_str(), server.origin.clone()))
            .collect();
        assert_eq!(servers, vec![("local", Some(AgentAssetOrigin::Project))]);
    }

    #[tokio::test]
    async fn links_a_library_skill_into_the_agents_folder_for_every_harness() {
        let roots = roots();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "a");
        let project = roots.project();
        roots
            .scanner(&[&project])
            .await
            .install_skill(&skill, &[])
            .await
            .unwrap();
        let linked = roots.home.join(".agents").join("skills").join("alpha");
        assert!(std::fs::symlink_metadata(&linked).unwrap().is_symlink());
        assert_eq!(
            std::fs::canonicalize(&linked).unwrap(),
            std::fs::canonicalize(roots.library().join("skills").join("alpha")).unwrap()
        );
        roots
            .scanner(&[&project])
            .await
            .remove_skill("alpha", &[])
            .await
            .unwrap();
        assert!(std::fs::symlink_metadata(&linked).is_err());
    }

    #[tokio::test]
    async fn installs_a_project_skill_that_lives_on_a_network_share() {
        let roots = roots();
        write_skill(&roots.project_skills(), "shared", "Shared", "a");
        let share = network_spelling(&roots.project());
        let skill = Path::new(&share)
            .join(".claude")
            .join("skills")
            .join("shared");
        let result = roots
            .scanner(&[&share])
            .await
            .install_skill(&path_to_string(&skill), &[])
            .await
            .unwrap();
        assert!(slugs(&result).contains(&"shared"));
    }

    async fn refuses(roots: &Roots, known: &[&str], directory: &str) {
        let refused = roots
            .scanner(known)
            .await
            .install_skill(directory, &[])
            .await;
        assert_eq!(refused, Err(error(NOT_OFFERED)));
        assert_eq!(roots.library_names().await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn refuses_a_local_folder_the_environment_did_not_offer() {
        let roots = roots();
        let skill = write_skill(&roots.temp.path().join("loose"), "loose", "Loose", "a");
        refuses(&roots, &[], &skill).await;
    }

    #[tokio::test]
    async fn installs_a_project_skill_from_every_folder_the_scan_lists() {
        for folder in [".agents", ".claude"] {
            let roots = roots();
            let skills = roots.project.join(folder).join("skills");
            let skill = write_skill(&skills, "beta", "Beta", "b");
            let scanner = roots.scanner(&[&roots.project()]).await;
            scanner.install_skill(&skill, &[]).await.unwrap();
            assert_eq!(roots.library_names().await, vec!["beta"], "{folder}");
        }
    }

    #[tokio::test]
    async fn refuses_a_project_skill_entry_that_links_outside_the_project() {
        use crate::antigravity_auth_support::rule_copies_json::{LinkType, create_link};
        let roots = roots();
        let target = write_skill(&roots.temp.path().join("else"), "private", "Private", "a");
        std::fs::create_dir_all(roots.project_skills()).unwrap();
        let entry = path_to_string(&roots.project_skills().join("private"));
        create_link(&entry, &target, LinkType::Junction).unwrap();
        refuses(&roots, &[&roots.project()], &entry).await;
    }

    #[tokio::test]
    async fn refuses_a_network_folder_the_environment_did_not_offer() {
        let roots = roots();
        let loose = roots.temp.path().join("loose");
        write_skill(&loose, "loose", "Loose", "a");
        let made_up = network_spelling(&path_to_string(&loose));
        let skill = path_to_string(&Path::new(&made_up).join("loose"));
        refuses(&roots, &[], &skill).await;
    }

    #[tokio::test]
    async fn refuses_a_folder_inside_a_project_but_outside_its_skills_directory() {
        let roots = roots();
        let skill = write_skill(&roots.project.join("docs"), "secret", "Secret", "a");
        refuses(&roots, &[&roots.project()], &skill).await;
    }

    #[tokio::test]
    async fn removes_a_library_skill_by_the_slug_the_scan_reports() {
        let roots = roots();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "a");
        let project = roots.project();
        let installed = roots
            .scanner(&[&project])
            .await
            .install_skill(&skill, &[])
            .await
            .unwrap();
        assert!(slugs(&installed).contains(&"alpha"));
        let result = roots
            .scanner(&[&project])
            .await
            .remove_skill("alpha", &[])
            .await
            .unwrap();
        assert!(!slugs(&result).contains(&"alpha"));
        assert_eq!(roots.library_names().await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn clears_the_marketplace_record_of_a_removed_skill() {
        let roots = roots();
        write_skill(
            &roots.library().join("skills"),
            "code-review",
            "Code Review",
            "a",
        );
        let state = roots.library().join("marketplace-state.json");
        write_file(
            &state,
            &json!({
                "version": 1,
                "installations": {
                    "skill:code-review": { "itemId": "skill:code-review", "version": "1.0.0" },
                },
            })
            .to_string(),
        );
        roots
            .scanner(&[])
            .await
            .remove_skill("code-review", &[])
            .await
            .unwrap();
        assert_eq!(read_json(&state)["installations"], json!({}));
        assert_eq!(roots.library_names().await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn fails_to_remove_a_slug_that_is_not_in_the_library() {
        let missing = roots()
            .scanner(&[])
            .await
            .remove_skill("missing", &[])
            .await;
        assert_eq!(
            missing,
            Err(error(
                "No skill named missing is in the app library. Refresh and try again."
            ))
        );
    }

    fn write_library_mcp(roots: &Roots) -> PathBuf {
        let path = roots.library().join(MCP_FILE_NAME);
        write_file(
            &path,
            &json!({
                "mcpServers": {
                    "sequential-thinking": {
                        "command": "npx",
                        "args": ["-y", "@modelcontextprotocol/server-sequential-thinking"],
                    },
                    "memory": {
                        "command": "npx",
                        "args": ["-y", "@modelcontextprotocol/server-memory"],
                    },
                },
            })
            .to_string(),
        );
        path
    }

    #[tokio::test]
    async fn removes_a_library_mcp_server_and_clears_its_marketplace_record() {
        let roots = roots();
        let mcp_path = write_library_mcp(&roots);
        let state = roots.library().join("marketplace-state.json");
        write_file(
            &state,
            &json!({
                "version": 1,
                "installations": {
                    "mcp:sequential-thinking": {
                        "itemId": "mcp:sequential-thinking",
                        "version": "1.0.0",
                    },
                },
            })
            .to_string(),
        );
        let result = roots
            .scanner(&[])
            .await
            .remove_mcp_server("sequential-thinking", &[])
            .await
            .unwrap();
        let names: Vec<&str> = result
            .mcp_servers
            .iter()
            .map(|server| server.name.as_str())
            .collect();
        assert_eq!(names, vec!["memory"]);
        let written = read_json(&mcp_path);
        let keys: Vec<&String> = written["mcpServers"].as_object().unwrap().keys().collect();
        assert_eq!(keys, vec!["memory"]);
        assert_eq!(read_json(&state)["installations"], json!({}));
    }

    /// A turn that ends after `writes` more questions.
    fn lost_after(writes: usize) -> StillHeld {
        let left = std::sync::Mutex::new(0..writes);
        Arc::new(move || left.lock().unwrap().next().is_some())
    }

    #[tokio::test]
    async fn an_edit_whose_turn_ran_out_writes_nothing_more() {
        let lost = Err(error(TURN_LOST));
        let roots = roots();
        let project = roots.project();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "First version");
        let known = [project.as_str()];
        let scanner = roots.scanner(&known).await.under(lost_after(0));
        assert_eq!(scanner.install_skill(&skill, &[]).await, lost);
        assert!(roots.library_names().await.is_empty());

        let scanner = roots.scanner(&known).await;
        scanner.install_skill(&skill, &[]).await.unwrap();
        write_skill(&roots.project_skills(), "alpha", "Alpha", "Second version");
        let scanner = scanner.under(lost_after(0));
        assert_eq!(scanner.update_skill("alpha", &skill, &[]).await, lost);
        let copied = roots.library().join("skills").join("alpha");
        let copied = std::fs::read_to_string(copied.join(SKILL_FILE_NAME)).unwrap();
        assert!(copied.contains("First version"));
        assert_eq!(scanner.remove_skill("alpha", &[]).await, lost);
        assert_eq!(roots.library_names().await, ["alpha"]);

        let mcp_path = write_library_mcp(&roots);
        let config = read_json(&mcp_path);
        let enabled = scanner.set_mcp_server_enabled("memory", false, &[]);
        assert_eq!(enabled.await, lost);
        assert_eq!(scanner.remove_mcp_server("memory", &[]).await, lost);
        assert_eq!(read_json(&mcp_path), config);

        // Node holds the library again once the first of two writes is done.
        let state = roots.library().join("marketplace-state.json");
        let record = json!({ "version": 1, "installations": {
            "mcp:memory": { "itemId": "mcp:memory", "version": "1.0.0" },
        } });
        write_file(&state, &record.to_string());
        let scanner = scanner.under(lost_after(1));
        assert_eq!(scanner.remove_mcp_server("memory", &[]).await, lost);
        assert_ne!(read_json(&mcp_path), config);
        assert_eq!(read_json(&state), record);
    }

    #[tokio::test]
    async fn a_harness_server_is_removed_only_from_the_file_that_was_named() {
        let roots = roots();
        let scanner = roots.scanner(&[]).await;
        let home = Path::new(&scanner.home_directory).to_path_buf();
        let claude = home.join(".claude.json");
        let kilo = home.join(".config").join("kilo").join("kilo.jsonc");
        write_file(
            &claude,
            r#"{ "theme": "dark", "mcpServers": { "docs": { "command": "a" } } }"#,
        );
        let kept = "{ // mine\n  \"mcp\": { \"docs\": { \"url\": \"https://a.test\" } }\n}";
        write_file(&kilo, kept);
        let path = path_to_string(&claude);
        let result = scanner.remove_harness_mcp_server("docs", &path, &[]).await;
        let sources: Vec<String> = (result.unwrap().mcp_servers.into_iter())
            .map(|server| server.source)
            .collect();
        assert_eq!(sources, ["Kilo Code"]);
        assert_eq!(
            read_json(&claude),
            json!({ "theme": "dark", "mcpServers": {} })
        );
        assert_eq!(std::fs::read_to_string(&kilo).unwrap(), kept);

        let kilo_path = path_to_string(&kilo);
        let off = scanner.set_harness_mcp_server_enabled("docs", &kilo_path, false, &[]);
        assert!(off.await.unwrap().mcp_servers[0].disabled);

        let other = home.join("other.json");
        write_file(&other, r#"{ "mcpServers": { "docs": {} } }"#);
        for path in [path_to_string(&other), path] {
            let refused = scanner.remove_harness_mcp_server("docs", &path, &[]).await;
            assert!(refused.is_err());
        }
        assert_eq!(read_json(&other), json!({ "mcpServers": { "docs": {} } }));
    }

    #[tokio::test]
    async fn fails_when_the_server_is_not_in_the_library_file() {
        let roots = roots();
        write_library_mcp(&roots);
        let missing = roots
            .scanner(&[])
            .await
            .remove_mcp_server("missing", &[])
            .await;
        assert_eq!(
            missing,
            Err(error(
                "No MCP server named missing is in the app library. Refresh and try again."
            ))
        );
    }

    #[tokio::test]
    async fn toggles_the_disabled_flag_in_the_library_mcp_file() {
        let roots = roots();
        write_library_mcp(&roots);
        for enabled in [false, true] {
            let result = roots
                .scanner(&[])
                .await
                .set_mcp_server_enabled("memory", enabled, &[])
                .await
                .unwrap();
            let memory = result
                .mcp_servers
                .iter()
                .find(|server| server.name == "memory")
                .unwrap();
            assert_eq!(memory.disabled, !enabled);
        }
    }

    #[tokio::test]
    async fn replaces_a_library_skill_with_an_edited_project_folder() {
        let roots = roots();
        let project = roots.project();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "First version");
        roots
            .scanner(&[&project])
            .await
            .install_skill(&skill, &[])
            .await
            .unwrap();
        write_skill(&roots.project_skills(), "alpha", "Alpha", "Second version");
        let result = roots
            .scanner(&[&project])
            .await
            .update_skill("alpha", &skill, &[])
            .await
            .unwrap();
        let updated: Option<&AgentAssetSkill> =
            result.skills.iter().find(|skill| skill.slug == "alpha");
        assert_eq!(
            updated.and_then(|skill| skill.description.as_deref()),
            Some("Second version")
        );
        assert_eq!(roots.library_names().await, vec!["alpha"]);
        let copied = roots
            .library()
            .join("skills")
            .join("alpha")
            .join(SKILL_FILE_NAME);
        assert!(
            std::fs::read_to_string(copied)
                .unwrap()
                .contains("Second version")
        );
    }

    #[tokio::test]
    async fn refuses_to_update_an_unknown_slug() {
        let roots = roots();
        let skill = write_skill(&roots.project_skills(), "alpha", "Alpha", "a");
        let missing = roots
            .scanner(&[&roots.project()])
            .await
            .update_skill("missing", &skill, &[])
            .await;
        assert_eq!(
            missing,
            Err(error(
                "No skill named missing is in the app library. Refresh and try again."
            ))
        );
    }

    #[tokio::test]
    async fn the_project_store_lists_the_projects_that_are_not_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let store = ProjectStoreShells {
            database_path: path_to_string(&temp.path().join("state.sqlite")),
        };
        assert_eq!(store.list_shells().await, Vec::new());
        rusqlite::Connection::open(&store.database_path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE projection_projects (project_id TEXT, title TEXT, workspace_root TEXT, created_at TEXT, deleted_at TEXT);
                 INSERT INTO projection_projects VALUES ('b', 'Second', '/b', '2026-01-02', NULL);
                 INSERT INTO projection_projects VALUES ('a', 'First', '/a', '2026-01-01', NULL);
                 INSERT INTO projection_projects VALUES ('c', 'Gone', '/c', '2026-01-03', '2026-01-04');",
            )
            .unwrap();
        assert_eq!(
            store.list_shells().await,
            vec![project_root("/a", "First"), project_root("/b", "Second")]
        );
    }
}
