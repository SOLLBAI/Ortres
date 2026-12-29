//! `apps/server/src/workspace/TaskFolderStore.ts`.

use std::sync::Arc;

use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::layout_command_approvals::TaskFolderError;
use crate::nested_defect::sql_defect;
use crate::owned_tables::{Caller, OwnedTables, Written};
use crate::project::project_service::blocking;
use crate::task_folder::task_folder_answer;
use crate::workspace::workspace_folders::TaskFolder;
use crate::workspace_paths::{path_is_absolute, path_resolve};
use crate::worktrees_directory::{dirname, real_location};

const DELETE_ROW: &str = "DELETE FROM task_folders WHERE root = ?1";

#[derive(Clone)]
pub struct TaskFolderStore {
    pub sql: SqlClient,
    /// The table's one writer while ortresd fronts Node. `None` writes with `sql`.
    pub owned: Option<(Arc<OwnedTables>, Caller)>,
    /// `DateTime.now`, as the row stores it.
    pub now: Arc<dyn Fn() -> String + Send + Sync>,
}

fn failed_with(cause: Value) -> TaskFolderError {
    TaskFolderError {
        operation: "read".to_owned(),
        detail: "Could not read task folders.".to_owned(),
        cause: Some(cause),
    }
}

fn failed(cause: impl ToString) -> TaskFolderError {
    failed_with(error_defect("Error", &cause.to_string()))
}

fn sql_failed(cause: rusqlite::Error) -> TaskFolderError {
    failed_with(sql_defect(&cause))
}

fn commit_failed(cause: rusqlite::Error) -> Failure {
    Failure::Fail(sql_failed(cause).to_json())
}

fn not_written(failure: Failure) -> TaskFolderError {
    match failure {
        Failure::Fail(cause) | Failure::Die(cause) => failed_with(cause),
    }
}

/// The folder in the answer of [`task_folder_answer`], which wraps it as `{ "taskFolder": … }`.
/// No answer means that the reader is not sure what Node would read. That is an error here: a
/// caller that took it for "no task folder" would leave out the repositories of a real one.
fn answered(mut answer: Option<Value>) -> Result<Option<TaskFolder>, TaskFolderError> {
    let folder = answer
        .as_mut()
        .and_then(|answer| answer.get_mut("taskFolder"));
    let folder = folder.ok_or_else(|| failed("The stored task folder is not one to rely on."))?;
    serde_json::from_value(folder.take()).map_err(failed)
}

/// The task folder recorded as one of `candidates`, as [`spellings`] gives them.
pub(crate) fn find_among(
    connection: &Connection,
    candidates: &[String],
) -> Result<Option<TaskFolder>, TaskFolderError> {
    answered(task_folder_answer(connection, candidates))
}

fn put_row(
    connection: &Connection,
    task_folder: &TaskFolder,
    real_root: &str,
    created_at: &str,
) -> Result<(), TaskFolderError> {
    let repositories = serde_json::to_string(&task_folder.repositories).map_err(failed)?;
    connection
        .execute(
            "INSERT INTO task_folders (
               root, real_root, project_id, project_root, anchor, project_path,
               project_is_worktree, repositories_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (root) DO UPDATE SET
               real_root = excluded.real_root,
               project_path = excluded.project_path,
               project_is_worktree = excluded.project_is_worktree,
               repositories_json = excluded.repositories_json",
            params![
                task_folder.root,
                real_root,
                task_folder.project_id,
                task_folder.project_root,
                task_folder.anchor,
                task_folder.project_path,
                task_folder.project_is_worktree,
                repositories,
                created_at,
            ],
        )
        .map(|_| ())
        .map_err(sql_failed)
}

fn delete_row(connection: &Connection, root: &str) -> Result<(), TaskFolderError> {
    let deleted = connection.execute(DELETE_ROW, [root]);
    deleted.map(|_| ()).map_err(sql_failed)
}

/// `put` on the connection that owns the table. The outer error is a write that did not run.
pub async fn put_owned(
    tables: &OwnedTables,
    caller: Caller,
    task_folder: TaskFolder,
    created_at: String,
) -> Result<Result<(), TaskFolderError>, Failure> {
    let root = task_folder.root.clone();
    let real_root = blocking(move || real_location(&root)).await;
    let put = move |connection: &Connection| {
        let put = put_row(connection, &task_folder, &real_root, &created_at);
        Ok(Written::unchanged(put))
    };
    tables.write(caller, commit_failed, put).await
}

/// `remove`, as [`put_owned`].
pub async fn remove_owned(
    tables: &OwnedTables,
    caller: Caller,
    root: String,
) -> Result<Result<(), TaskFolderError>, Failure> {
    let remove =
        move |connection: &Connection| Ok(Written::unchanged(delete_row(connection, &root)));
    tables.write(caller, commit_failed, remove).await
}

fn list_rows(connection: &Connection) -> Result<Vec<TaskFolder>, TaskFolderError> {
    let list = "SELECT root, project_id, project_root, anchor, project_path, project_is_worktree,
                  repositories_json
                FROM task_folders ORDER BY root";
    let mut statement = connection.prepare(list).map_err(sql_failed)?;
    let rows = statement.query_map([], |row| {
        let task_folder = TaskFolder {
            root: row.get(0)?,
            project_id: row.get(1)?,
            project_root: row.get(2)?,
            anchor: row.get(3)?,
            project_path: row.get(4)?,
            project_is_worktree: row.get(5)?,
            repositories: Vec::new(),
        };
        Ok((task_folder, row.get::<_, String>(6)?))
    });
    (rows.map_err(sql_failed)?)
        .map(|row| {
            let (task_folder, repositories) = row.map_err(sql_failed)?;
            Ok(TaskFolder {
                repositories: serde_json::from_str(&repositories).map_err(failed)?,
                ..task_folder
            })
        })
        .collect()
}

fn ancestors(target: &str) -> impl Iterator<Item = String> {
    std::iter::successors(Some(target.to_owned()), |target| {
        Some(dirname(target)).filter(|parent| parent != target)
    })
}

/// What a folder that holds `target` can be recorded as: its ancestors, as named and as resolved.
pub(crate) fn spellings(target: &str) -> Vec<String> {
    let named = path_resolve(&[target]);
    let mut spellings: Vec<String> = ancestors(&named).collect();
    for real in ancestors(&real_location(&named)) {
        if !spellings.contains(&real) {
            spellings.push(real);
        }
    }
    spellings
}

impl TaskFolderStore {
    /// The task folder that is, or contains, `target`.
    pub async fn find_containing(
        &self,
        target: &str,
    ) -> Result<Option<TaskFolder>, TaskFolderError> {
        if !path_is_absolute(target) {
            return Ok(None);
        }
        let named = target.to_owned();
        let candidates = blocking(move || spellings(&named)).await;
        let answer = self
            .sql
            .read(|connection| task_folder_answer(connection, &candidates))
            .await;
        answered(answer)
    }

    pub async fn put(&self, task_folder: &TaskFolder) -> Result<(), TaskFolderError> {
        let created_at = (self.now)();
        if let Some((tables, caller)) = &self.owned {
            let put = put_owned(tables, *caller, task_folder.clone(), created_at);
            return put.await.map_err(not_written)?;
        }
        let root = task_folder.root.clone();
        let real_root = blocking(move || real_location(&root)).await;
        self.sql
            .run(|connection| put_row(connection, task_folder, &real_root, &created_at))
            .await
    }

    pub async fn list(&self) -> Result<Vec<TaskFolder>, TaskFolderError> {
        self.sql.read(list_rows).await
    }

    pub async fn remove(&self, root: &str) -> Result<(), TaskFolderError> {
        if let Some((tables, caller)) = &self.owned {
            let removed = remove_owned(tables, *caller, root.to_owned());
            return removed.await.map_err(not_written)?;
        }
        self.sql
            .run(|connection| delete_row(connection, root))
            .await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn the_answer_is_the_inner_folder_and_a_null_one_is_none() {
        let folder = json!({
            "root": "/worktrees/feature",
            "projectId": "project",
            "projectRoot": "/project",
            "anchor": "/project",
            "projectPath": "/worktrees/feature/project",
            "projectIsWorktree": true,
            "repositories": [{
                "repositoryPath": "/project/api",
                "worktreePath": "/worktrees/feature/project/api",
                "name": "api",
            }],
        });
        let found = answered(Some(json!({ "taskFolder": folder }))).unwrap();
        assert_eq!(serde_json::to_value(found).unwrap(), folder);
        assert_eq!(answered(Some(json!({ "taskFolder": null }))), Ok(None));
        assert!(answered(None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_network_folder_ends_at_its_share() {
        let found: Vec<_> = ancestors(r"\\srv\share\wt\api").collect();
        assert_eq!(
            found,
            [r"\\srv\share\wt\api", r"\\srv\share\wt", r"\\srv\share\"]
        );
    }
}
