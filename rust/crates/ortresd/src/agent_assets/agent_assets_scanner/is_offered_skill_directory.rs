#![allow(dead_code)]
//! Port of `apps/server/src/agentAssets/AgentAssetsScanner.ts` lines 316–638 (part 2).
//!
//! `makeLayer` is `AgentAssetsScanner::make`; the project store is an injected trait.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use ortres_paths::normalize_project_path_for_comparison;
use serde_json::{Map, Value};

use super::super::skill_library::{
    ImportInput, LibrarySkill, SKILL_FILE_NAME, import_library_skill, is_path_inside,
    library_skills_directory, list_library_skills, remove_library_skill, sync_skills_to_directory,
};
use super::{
    AgentAssetsProjectRoot, AgentAssetsResult, AgentAssetsScanInput, MCP_FILE_NAME,
    data_directory_of, harness_skill_directories, path_to_string, read_file_or_null,
    scan_agent_assets,
};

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

/// `forgetMarketplaceSkillInstallation` / `forgetMarketplaceMcpInstallation`, which live in
/// `ortres-provider`; ortresd does not depend on it.
pub trait MarketplaceRecords: Send + Sync {
    fn forget_skill<'a>(
        &'a self,
        library_directory: &'a str,
        slug: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
    fn forget_mcp_server<'a>(
        &'a self,
        library_directory: &'a str,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;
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
    skill_roots.extend(input.project_roots.into_iter().map(|root| {
        let skills = Path::new(&root).join(".claude").join("skills");
        (path_to_string(&skills), root)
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
    marketplace: Arc<dyn MarketplaceRecords>,
}

impl AgentAssetsScanner {
    pub async fn make(
        home_directory: Option<String>,
        data_directory: Option<String>,
        project_store: Arc<dyn ProjectShells>,
        marketplace: Arc<dyn MarketplaceRecords>,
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
            marketplace,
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
        self.marketplace
            .forget_skill(&self.library_directory(), &skill.name)
            .await;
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
        self.marketplace
            .forget_mcp_server(&self.library_directory(), name)
            .await;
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
        })
        .await
        .map_err(error)?;
        self.sync_skills().await;
        Ok(self.scan(requested_roots).await)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Shells(Vec<AgentAssetsProjectRoot>);

    impl ProjectShells for Shells {
        fn list_shells(
            &self,
        ) -> Pin<Box<dyn Future<Output = Vec<AgentAssetsProjectRoot>> + Send + '_>> {
            Box::pin(async { self.0.clone() })
        }
    }

    struct NoRecords;

    impl MarketplaceRecords for NoRecords {
        fn forget_skill<'a>(
            &'a self,
            _library_directory: &'a str,
            _slug: &'a str,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }

        fn forget_mcp_server<'a>(
            &'a self,
            _library_directory: &'a str,
            _name: &'a str,
        ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }
    }

    fn write_skill(directory: &Path, name: &str) -> String {
        let skill = directory.join(name);
        std::fs::create_dir_all(&skill).expect("mkdir");
        std::fs::write(
            skill.join(SKILL_FILE_NAME),
            format!("---\nname: {name}\ndescription: {name}\n---\n"),
        )
        .expect("write");
        path_to_string(&skill)
    }

    struct Setup {
        _temp: tempfile::TempDir,
        project: AgentAssetsProjectRoot,
        data: PathBuf,
        scanner: AgentAssetsScanner,
    }

    async fn setup() -> Setup {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = AgentAssetsProjectRoot {
            path: path_to_string(&temp.path().join("project")),
            title: "Project".to_string(),
        };
        let data = temp.path().join("data");
        let scanner = AgentAssetsScanner::make(
            Some(path_to_string(&temp.path().join("home"))),
            Some(path_to_string(&data)),
            Arc::new(Shells(vec![project.clone()])),
            Arc::new(NoRecords),
        )
        .await;
        Setup {
            _temp: temp,
            project,
            data,
            scanner,
        }
    }

    #[tokio::test]
    async fn installs_offered_skills_and_refuses_others() {
        let setup = setup().await;
        let root = Path::new(&setup.project.path);
        let offered = write_skill(&root.join(".claude").join("skills"), "deploy");
        let outside = write_skill(&root.join("elsewhere"), "other");
        let refused = setup.scanner.install_skill(&outside, &[]).await;
        assert_eq!(refused.map(|_| ()), Err(error(NOT_OFFERED)));
        let result = setup
            .scanner
            .install_skill(&offered, std::slice::from_ref(&setup.project))
            .await
            .expect("install");
        let slugs: Vec<&str> = result
            .skills
            .iter()
            .map(|skill| skill.slug.as_str())
            .collect();
        assert!(slugs.iter().filter(|slug| **slug == "deploy").count() >= 2);

        let removed = setup
            .scanner
            .remove_skill("deploy", &[])
            .await
            .expect("remove");
        assert!(removed.skills.is_empty());
        let missing = setup.scanner.remove_skill("deploy", &[]).await;
        assert_eq!(
            missing.map(|_| ()),
            Err(error(
                "No skill named deploy is in the app library. Refresh and try again."
            ))
        );
    }

    #[tokio::test]
    async fn edits_the_library_mcp_file() {
        let setup = setup().await;
        let library = setup.data.join("library");
        std::fs::create_dir_all(&library).expect("mkdir");
        let file = library.join(MCP_FILE_NAME);
        std::fs::write(&file, r#"{"mcpServers":{"docs":{"command":"docs"}}}"#).expect("write");
        setup
            .scanner
            .set_mcp_server_enabled("docs", false, &[])
            .await
            .expect("disable");
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            r#"{"mcpServers":{"docs":{"command":"docs","disabled":true}}}"#
        );
        let missing = setup.scanner.remove_mcp_server("nope", &[]).await;
        assert_eq!(
            missing.map(|_| ()),
            Err(error(
                "No MCP server named nope is in the app library. Refresh and try again."
            ))
        );
        setup
            .scanner
            .remove_mcp_server("docs", &[])
            .await
            .expect("remove");
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            r#"{"mcpServers":{}}"#
        );
    }
}
