//! A strict subset of the review workspace check (`assertWorkspaceBoundCwd` in
//! apps/server/src/review/ReviewService.ts with `KnownWorkspaces.contains`): a cwd
//! inside an active project's folder. Node also allows the server cwd, managed
//! worktree folders, tracked folders and thread worktrees; for those, and for
//! anything this cannot resolve, Rust hands the request to Node, which checks fully.

use ortres_fs::metadata::is_within_root;
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute};
use rusqlite::Connection;
use std::io;

/// `Some(true)` when `cwd` resolves inside an active project's folder.
/// `None` means Node must decide.
pub fn is_in_project(connection: &Connection, cwd: &str) -> Option<bool> {
    if !is_plain_root(cwd) {
        return None;
    }
    let candidate = node_realpath(&resolve_absolute(cwd)).ok()?;
    let mut statement = connection
        .prepare_cached(
            "SELECT workspace_root, tracked_folders_json, scripts_json, project_icon_json,
                    default_model_selection_json
             FROM projection_projects WHERE deleted_at IS NULL",
        )
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut roots = Vec::new();
    while let Some(row) = rows.next().ok()? {
        // Node lists no project at all when any row fails to decode; then it decides.
        for column in 1..=4 {
            let text: Option<String> = row.get(column).ok()?;
            if let Some(text) = text
                && serde_json::from_str::<serde_json::Value>(&text).is_err()
            {
                return None;
            }
        }
        roots.push(row.get::<_, String>(0).ok()?);
    }
    Some(
        roots
            .iter()
            .any(|root| resolve_root(root).is_some_and(|root| is_within_root(&candidate, &root))),
    )
}

/// `resolveRoot` in KnownWorkspaces.ts: missing roots stay lexical, filesystem roots grant nothing.
fn resolve_root(root: &str) -> Option<String> {
    if !is_plain_root(root) {
        return None;
    }
    let lexical = resolve_absolute(root);
    let real = match node_realpath(&lexical) {
        Ok(real) => real,
        Err(error) if error.kind() == io::ErrorKind::NotFound => lexical,
        Err(_) => return None,
    };
    let trimmed = real.trim_end_matches(['\\', '/']);
    let is_filesystem_root = trimmed.is_empty() || (trimmed.len() == 2 && trimmed.ends_with(':'));
    (!is_filesystem_root).then_some(real)
}

pub(crate) mod client_bounds;
pub(crate) mod restore_missing_worktree;
#[cfg(test)]
mod runtime_policy_task_folder;
pub(crate) mod task_folders;
pub(crate) mod workspace_folders;
pub(crate) mod workspace_lease;
#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn connection(roots: &[(&str, Option<&str>)]) -> Connection {
        let connection = Connection::open_in_memory().expect("db");
        connection
            .execute_batch(
                "CREATE TABLE projection_projects (
                   project_id TEXT PRIMARY KEY, workspace_root TEXT NOT NULL,
                   tracked_folders_json TEXT, scripts_json TEXT, project_icon_json TEXT,
                   default_model_selection_json TEXT, deleted_at TEXT)",
            )
            .expect("table");
        for (index, (root, deleted)) in roots.iter().enumerate() {
            connection
                .execute(
                    "INSERT INTO projection_projects VALUES (?1, ?2, NULL, '[]', NULL, NULL, ?3)",
                    rusqlite::params![index.to_string(), root, deleted],
                )
                .expect("row");
        }
        connection
    }

    #[test]
    fn allows_only_active_project_folders() {
        let dir = tempfile::tempdir().expect("dir");
        let root = node_realpath(&dir.path().to_string_lossy()).expect("root");
        let sep = ortres_fs::read_file::separator();
        let project = format!("{root}{sep}project");
        let other = format!("{root}{sep}other");
        std::fs::create_dir_all(format!("{project}{sep}sub")).expect("dir");
        std::fs::create_dir_all(&other).expect("dir");
        let db = connection(&[(&project, None), (&other, Some("2026-01-01"))]);
        assert_eq!(
            is_in_project(&db, &format!("{project}{sep}sub")),
            Some(true)
        );
        assert_eq!(is_in_project(&db, &project), Some(true));
        assert_eq!(is_in_project(&db, &other), Some(false));
        assert_eq!(is_in_project(&db, &format!("{root}{sep}missing")), None);
        assert_eq!(is_in_project(&db, "relative"), None);
        let bad = connection(&[(&project, None)]);
        bad.execute("UPDATE projection_projects SET scripts_json = '{'", [])
            .expect("update");
        assert_eq!(is_in_project(&bad, &project), None);
    }
}
