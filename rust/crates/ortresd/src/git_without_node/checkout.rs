//! `OrtresdCheckoutGuard.ts`: whether a checkout may move, and the build caches a new branch leaves
//! behind.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde_json::{Value, json};

use super::{Answer, Server, text};
use crate::git_command_error::plain_error;
use crate::project::project_service::blocking;
use crate::project_shells::list_shells;

/// The first line of a cache directory tag (<https://bford.info/cachedir/>).
const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

fn is_cache(directory: &Path) -> bool {
    let mut start = vec![0; CACHEDIR_SIGNATURE.len()];
    let tag = fs::File::open(directory.join("CACHEDIR.TAG"));
    tag.and_then(|mut tag| tag.read_exact(&mut start)).is_ok() && start == CACHEDIR_SIGNATURE
}

/// `clearCacheDirectories`: tagged folders at the top level or one folder down. Never through a
/// link.
fn clear_cache_directories(root: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let mut waiting = vec![(root.to_owned(), 0)];
    while let Some((directory, depth)) = waiting.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if !is_directory || name == ".git" || name == "node_modules" {
                continue;
            }
            let child = entry.path();
            if !is_cache(&child) {
                if depth < 1 {
                    waiting.push((child, depth + 1));
                }
            } else if let Err(error) = fs::remove_dir_all(&child) {
                tracing::warn!(path = %child.display(), %error, "could not remove a build cache");
            } else {
                removed.push(child);
            }
        }
    }
    removed
}

/// `describeBusyCheckout`.
fn describe_busy(titles: &[String]) -> String {
    let quoted: Vec<String> = titles.iter().map(|title| format!("'{title}'")).collect();
    let names = match quoted.as_slice() {
        [first, second, rest @ ..] if !rest.is_empty() => {
            format!("{first}, {second} and {} more", rest.len())
        }
        few => few.join(" and "),
    };
    let (are, them) = match quoted.len() {
        1 => ("is", "it"),
        _ => ("are", "them"),
    };
    format!(
        "{names} {are} still working in this checkout. Wait for {them} to finish, or use a worktree for a separate branch."
    )
}

impl Server {
    /// `GitWorkflowService.repositoryRoot`.
    async fn repository_root(&self, cwd: &str) -> Option<String> {
        let found = self.repositories.detect(cwd).await.ok()??;
        (found.kind == "git").then_some(found.repository.root_path)
    }

    /// `assertCheckoutIdle`: `true`, or its error for the client. Node answers `false` for that and
    /// says so itself.
    pub(super) async fn checkout_idle(&self, input: &Value) -> Answer {
        let sql = self.inputs.tables.reader().await;
        let sql = sql.ok_or("The server's database could not be read.")?;
        let projects = sql.read(|connection| list_shells(connection, None)).await;
        let read = |options: ShellRowOptions| {
            let sql = sql.clone();
            async move {
                sql.read(|connection| get_shell_snapshot(connection, &options))
                    .await
            }
        };
        self.idle_among(input, &projects.unwrap_or_default(), read)
            .await
    }

    pub(super) async fn idle_among<R>(
        &self,
        input: &Value,
        projects: &[Value],
        read: impl Fn(ShellRowOptions) -> R,
    ) -> Answer
    where
        R: Future<Output = Option<Value>>,
    {
        let (operation, cwd) = (text(input, "operation")?, text(input, "cwd")?);
        let root = self.repository_root(cwd).await;
        let mut paths = vec![cwd.to_owned()];
        paths.extend(root.clone().filter(|root| root != cwd));
        let mut project_ids = Vec::new();
        for project in projects {
            let (Some(id), Some(folder)) =
                (project["id"].as_str(), project["workspaceRoot"].as_str())
            else {
                continue;
            };
            // A project inside the checkout shares it, unless it is a repository of its own.
            let shares = paths.iter().any(|path| path == folder)
                || match &root {
                    Some(root) if folder.starts_with(&format!("{root}/")) => {
                        self.repository_root(folder).await.as_ref() == Some(root)
                    }
                    _ => false,
                };
            if shares {
                project_ids.push(id.to_owned());
            }
        }

        let in_paths = paths.iter().map(|path| ShellRowOptions {
            worktree_path: Some(path.clone()),
            ..ShellRowOptions::default()
        });
        let in_projects = project_ids.iter().map(|id| ShellRowOptions {
            project_id: Some(id.clone()),
            ..ShellRowOptions::default()
        });
        let is_here = |thread: &Value| match thread["worktreePath"].as_str() {
            Some(path) => paths.iter().any(|other| other == path),
            None => project_ids.iter().any(|id| thread["projectId"] == *id),
        };
        let mut busy = IndexMap::new();
        for options in in_paths.chain(in_projects) {
            // A lookup that fails keeps what the others found.
            let Some(snapshot) = read(options).await else {
                continue;
            };
            // Archiving does not stop a run.
            let lists = ["threads", "archivedThreads"].map(|list| snapshot[list].as_array());
            for thread in lists.into_iter().flatten().flatten() {
                if is_here(thread) && !thread["activityRunStatus"].is_null() {
                    let title = thread["title"].as_str().unwrap_or_default();
                    busy.insert(thread["id"].to_string(), title.to_owned());
                }
            }
        }
        if busy.is_empty() {
            return Ok(Value::Bool(true));
        }
        let titles: Vec<String> = busy.into_values().collect();
        let error = plain_error(operation, "git checkout", cwd, &describe_busy(&titles));
        Ok(json!({ "error": error }))
    }

    /// The branch is made either way; a cache that stays only costs disk space.
    pub(super) async fn clear_caches(&self, cwd: &str) -> Answer {
        if let Ok(root) = self.repositories.root(cwd).await {
            let removed = blocking(move || clear_cache_directories(Path::new(&root))).await;
            if !removed.is_empty() {
                tracing::info!(?removed, "cleared build caches");
            }
        }
        Ok(Value::Null)
    }
}
