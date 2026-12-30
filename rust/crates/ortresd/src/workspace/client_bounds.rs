//! Which folders a client may review and write: `assertWorkspaceBoundCwd` in ReviewService.ts and
//! `KnownWorkspaces.assertContains` in WorkspaceFileSystem.ts. A folder of a project is told from
//! the database alone. With Node every other folder is Node's to judge; without it, here.

use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use ortres_fs::read_file::{ReadFailure, node_realpath};
use ortres_protocol::Failure;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::is_in_project;
use super::task_folders::live::TASK_FOLDER_CONTEXT;
use crate::db::Store;
use crate::known_workspaces::{
    KnownWorkspaces, KnownWorkspacesDeps, ProjectShell, WorktreeSettingsLike, is_within_root,
};
use crate::methods::{HandBack, hand_back_because};
use crate::projects_write_file::WriteFailure;
use crate::proxy::AppState;
use crate::vcs_branch::VcsState;
use crate::workspace_paths::path_resolve;

const TIMEOUT: Duration = Duration::from_secs(10);
const SETTINGS: &str = "storageCleanupSettings";
const OUTSIDE: &str = "workspace_path_outside_root";
const RESOLVES_OUTSIDE: &str = "resolved_path_outside_root";

/// A method of ReviewService.ts and what its refusal calls the answer.
#[derive(Clone, Copy)]
pub struct Review(&'static str, &'static str);

pub const BRANCH_COMMITS: Review = Review("ReviewService.getBranchCommits", "commit list");
pub const DIFF_PREVIEW: Review = Review("ReviewService.getDiffPreview", "diff preview");
pub const DIFF_CONTENTS: Review = Review("ReviewService.getDiffFileContents", "diff file contents");

impl Review {
    fn failure(self, cwd: &str, detail: &str) -> Failure {
        Failure::Fail(json!({
            "_tag": "VcsRepositoryDetectionError",
            "operation": self.0,
            "cwd": cwd,
            "detail": detail,
        }))
    }
}

#[derive(Clone)]
pub struct ClientBounds {
    db: Arc<Store>,
    vcs: Arc<VcsState>,
    /// The folder the server works in, which a review may always read.
    server_cwd: Option<String>,
}

impl ClientBounds {
    pub fn of(state: &AppState) -> Self {
        Self {
            db: Arc::clone(&state.db),
            vcs: Arc::clone(&state.vcs),
            server_cwd: state.server_methods.server_cwd().map(str::to_owned),
        }
    }

    fn answers_here(&self) -> bool {
        self.vcs.node().answers_here()
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let db = Arc::clone(&self.db);
        let read = tokio::task::spawn_blocking(move || db.read(read));
        read.await.ok().flatten()
    }

    async fn is_in_project(&self, cwd: &str) -> bool {
        let cwd = cwd.to_owned();
        let found = self.read(move |connection| is_in_project(connection, &cwd));
        found.await == Some(true)
    }

    pub async fn review(&self, review: Review, cwd: &str) -> Result<(), Failure> {
        if self.is_in_project(cwd).await {
            return Ok(());
        }
        if !self.answers_here() {
            return Err(hand_back_because(HandBack::NotInProject));
        }
        let canonical = |path: &str| {
            let path = path_resolve(&[path]);
            match node_realpath(&path) {
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(path),
                real => real.map_err(|_| {
                    review.failure(
                        cwd,
                        "Failed to resolve a path while validating the review workspace.",
                    )
                }),
            }
        };
        let candidate = canonical(cwd)?;
        if let Some(root) = &self.server_cwd
            && is_within_root(&candidate, &canonical(root)?)
        {
            return Ok(());
        }
        if self.known_workspaces().await?.contains(&candidate).await {
            return Ok(());
        }
        let detail = format!(
            "Review {} cwd must stay within the configured workspace root.",
            review.1
        );
        Err(review.failure(cwd, &detail))
    }

    /// For a review that Git did not answer: Node words why, and nobody else can.
    pub fn unread(&self, review: Review, cwd: &str) -> Failure {
        if self.answers_here() {
            return review.failure(cwd, "Git could not read the changes of this folder.");
        }
        hand_back_because(HandBack::Unsupported)
    }

    pub async fn write(&self, payload: &Value) -> Result<(), Failure> {
        let cwd = payload["cwd"].as_str().unwrap_or_default();
        if self.is_in_project(cwd).await {
            return Ok(());
        }
        if !self.answers_here() {
            return Err(hand_back_because(HandBack::NotInProject));
        }
        let known = self.known_workspaces().await?;
        let known = known.assert_contains(cwd).await;
        known.map_err(|_| write_error(payload, OUTSIDE, None))
    }

    pub fn unwritten(&self, payload: &Value, failure: WriteFailure) -> Failure {
        if !self.answers_here() {
            return hand_back_because(HandBack::Unsupported);
        }
        match failure {
            WriteFailure::OutsideWorkspace => write_error(payload, OUTSIDE, None),
            WriteFailure::ResolvesOutsideWorkspace => write_error(payload, RESOLVES_OUTSIDE, None),
            WriteFailure::Operation(name) => write_error(payload, "operation_failed", Some(name)),
        }
    }

    pub fn not_read(&self, payload: &Value, failure: ReadFailure) -> Failure {
        if !self.answers_here() {
            return hand_back_because(HandBack::Io);
        }
        let (failure, operation) = match failure {
            ReadFailure::OutsideWorkspace => (OUTSIDE, None),
            ReadFailure::ResolvesOutsideWorkspace => (RESOLVES_OUTSIDE, None),
            ReadFailure::NotAFile => ("path_not_file", None),
            ReadFailure::Binary => ("binary_file", None),
            ReadFailure::WorkspaceUnreadable => {
                ("operation_failed", Some("realpath-workspace-root"))
            }
            ReadFailure::Unreadable => ("operation_failed", None),
        };
        file_error("ProjectReadFileError", "read", payload, failure, operation)
    }

    async fn ask(&self, tag: &str) -> Result<Value, Failure> {
        let answer = self.vcs.node().call(tag, json!({}), TIMEOUT).await;
        answer.map_err(|_| hand_back_because(HandBack::NodeCall))
    }

    async fn known_workspaces(&self) -> Result<KnownWorkspaces, Failure> {
        let folders = self.ask(TASK_FOLDER_CONTEXT).await?;
        let text = |key: &str| folders[key].as_str().unwrap_or_default().to_owned();
        let settings = self.ask(SETTINGS).await?;
        let previous = settings["previousWorktreesDirectories"].as_array();
        let settings = WorktreeSettingsLike {
            worktrees_directory: settings["worktreesDirectory"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            previous_worktrees_directories: previous
                .into_iter()
                .flatten()
                .filter_map(|directory| directory.as_str().map(str::to_owned))
                .collect(),
        };
        let (projects, threads, vcs) = (self.clone(), self.clone(), Arc::clone(&self.vcs));
        Ok(KnownWorkspaces::make(KnownWorkspacesDeps {
            worktrees_dir: text("worktreesDir"),
            home_directory: text("home"),
            get_settings: Arc::new(move || Box::pin(std::future::ready(settings.clone()))),
            list_shells: Arc::new(move || {
                let bounds = projects.clone();
                Box::pin(async move { bounds.read(read_projects).await.unwrap_or_default() })
            }),
            list_thread_worktrees: Arc::new(move || {
                let bounds = threads.clone();
                Box::pin(async move { bounds.read(read_worktrees).await.unwrap_or_default() })
            }),
            list_worktree_paths: Arc::new(move |root| {
                let git = vcs.git();
                Box::pin(async move {
                    let git = git.ok_or("Git is not available")?;
                    Ok(
                        crate::mcp::toolkits::project::ports::list_worktree_paths(&git, &root)
                            .await,
                    )
                })
            }),
        }))
    }
}

/// `ProjectStore.listShells`, which lists nothing when a row does not decode.
fn read_projects(connection: &Connection) -> Option<Vec<ProjectShell>> {
    let mut statement = connection
        .prepare_cached(
            "SELECT project_id, workspace_root, tracked_folders_json,
                    coalesce(json_valid(scripts_json), 1)
                      AND coalesce(json_valid(project_icon_json), 1)
                      AND coalesce(json_valid(default_model_selection_json), 1)
             FROM projection_projects WHERE deleted_at IS NULL",
        )
        .ok()?;
    let rows = statement
        .query_map([], |row| {
            let folders: Option<String> = row.get(2)?;
            Ok((row.get(0)?, row.get(1)?, folders, row.get(3)?))
        })
        .ok()?;
    let mut projects = Vec::new();
    for row in rows {
        let (id, workspace_root, folders, is_valid): (_, _, _, bool) = row.ok()?;
        if !is_valid {
            return None;
        }
        let folders: Value = serde_json::from_str(folders.as_deref().unwrap_or("[]")).ok()?;
        projects.push(ProjectShell {
            id,
            workspace_root,
            tracked_folders: folders
                .as_array()?
                .iter()
                .filter_map(|folder| folder["path"].as_str().map(str::to_owned))
                .collect(),
        });
    }
    Some(projects)
}

/// The worktree of every thread, with its project.
fn read_worktrees(connection: &Connection) -> Option<Vec<(String, String)>> {
    let mut statement = connection
        .prepare_cached(
            "SELECT DISTINCT json_extract(payload_json, '$.worktreePath'), project_id
             FROM orchestration_v2_projection_threads
             WHERE deleted_at IS NULL AND json_extract(payload_json, '$.worktreePath') IS NOT NULL",
        )
        .ok()?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
    rows.ok()?.collect::<Result<_, _>>().ok()
}

fn write_error(payload: &Value, failure: &str, operation: Option<&str>) -> Failure {
    file_error(
        "ProjectWriteFileError",
        "write",
        payload,
        failure,
        operation,
    )
}

fn file_error(
    tag: &str,
    verb: &str,
    payload: &Value,
    failure: &str,
    operation: Option<&str>,
) -> Failure {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let (cwd, relative_path) = (text("cwd"), text("relativePath"));
    let mut error = json!({
        "_tag": tag,
        "cwd": cwd,
        "relativePath": relative_path,
        "failure": failure,
        "message": format!("Failed to {verb} workspace file '{relative_path}' in '{cwd}'."),
    });
    if let Some(operation) = operation {
        error["operation"] = json!(operation);
    }
    Failure::Fail(error)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "client_bounds_tests.rs"]
mod tests;
