//! `orchestration.getWorktreeThreadIds` (`apps/server/src/ws.ts`).
//!
//! Lists the ids of the active threads whose worktree matches `worktreePath`, read through
//! `readOmittableShellRows({ worktreePath })`. A failed read or a payload the shell read cannot
//! decode is Node's to answer, so it hands back.

use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::methods::is_untrimmed;
use crate::worktrees_directory::make_is_managed_worktree_path;

/// `OrchestrationV2GetWorktreeThreadIdsInput`: `{ worktreePath }`.
pub fn is_valid_input(payload: &Value) -> bool {
    payload
        .get("worktreePath")
        .and_then(Value::as_str)
        .is_some_and(|path| !path.is_empty() && is_untrimmed(path))
}

/// Whether `worktree_path` is under a folder Ortres manages, read from `settings` JSON.
/// `None` settings means only the default folder is managed, like a failed settings read.
pub fn is_managed_worktree(
    settings: Option<&Value>,
    default_dir: &str,
    home: &str,
    worktree_path: &str,
) -> bool {
    let (worktrees_directory, previous_worktrees_directories) = settings
        .map(|settings| {
            let directory = settings["worktreesDirectory"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let previous = settings["previousWorktreesDirectories"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            (directory, previous)
        })
        .unwrap_or_default();
    make_is_managed_worktree_path(default_dir, home, || {
        Some((
            worktrees_directory.clone(),
            previous_worktrees_directories.clone(),
        ))
    })(worktree_path)
}

/// `{ threadIds, managed }`, or `None` for Node to answer.
pub fn answer(connection: &Connection, worktree_path: &str, managed: bool) -> Option<Value> {
    let options = ShellRowOptions {
        location: Some(ShellLocation::Active),
        worktree_path: Some(worktree_path.to_owned()),
        ..ShellRowOptions::default()
    };
    let snapshot = get_shell_snapshot(connection, &options)?;
    let thread_ids = snapshot
        .get("threads")?
        .as_array()?
        .iter()
        .map(|thread| thread.get("id")?.as_str().map(str::to_owned))
        .collect::<Option<Vec<String>>>()?;
    // The worktree predicate skips malformed payloads, so an empty result may hide the one
    // that belongs to this worktree; hand back when any active payload cannot be decoded.
    if thread_ids.is_empty() && has_undecodable_active_payload(connection)? {
        return None;
    }
    Some(json!({ "threadIds": thread_ids, "managed": managed }))
}

fn has_undecodable_active_payload(connection: &Connection) -> Option<bool> {
    connection
        .query_row(
            "SELECT EXISTS (
                 SELECT 1
                 FROM orchestration_v2_projection_threads
                 WHERE deleted_at IS NULL
                   AND archived_at IS NULL
                   AND json_valid(payload_json) = 0
             )",
            [],
            |row| row.get(0),
        )
        .ok()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const SCHEMA: &str = include_str!("../../../fixtures/golden/shell_snapshot/schema.sql");
    const WORLD: &str = include_str!("../../../fixtures/golden/shell_snapshot/world.sql");
    const WORLD2: &str = include_str!("../../../fixtures/golden/shell_snapshot/world2.sql");

    fn open(world: &str) -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(world).unwrap();
        connection
    }

    fn insert_thread(
        connection: &Connection,
        source_id: &str,
        id: &str,
        update: impl Fn(&mut Value),
    ) {
        let payload: String = connection
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
                [source_id],
                |row| row.get(0),
            )
            .unwrap();
        let mut thread: Value = serde_json::from_str(&payload).unwrap();
        thread["id"] = json!(id);
        update(&mut thread);
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_threads (
                    thread_id, project_id, title, default_provider, runtime_mode,
                    interaction_mode, active_provider_thread_id, created_at, updated_at,
                    archived_at, deleted_at, payload_json, provider_instance_id
                 )
                 SELECT ?1, project_id, ?2, default_provider, runtime_mode, interaction_mode,
                    active_provider_thread_id, created_at, '2026-01-01T00:20:00.000Z',
                    ?3, ?4, ?5, provider_instance_id
                 FROM orchestration_v2_projection_threads WHERE thread_id = ?6",
                rusqlite::params![
                    id,
                    thread["title"].as_str().unwrap_or_default(),
                    thread["archivedAt"].as_str(),
                    thread["deletedAt"].as_str(),
                    thread.to_string(),
                    source_id,
                ],
            )
            .unwrap();
    }

    #[test]
    fn lists_threads_on_the_worktree_in_row_order() {
        let connection = open(WORLD2);
        assert_eq!(
            answer(&connection, "/srv/p", true),
            Some(json!({ "threadIds": ["p1", "k1"], "managed": true }))
        );
        assert_eq!(
            answer(&connection, "/srv/p/", false),
            Some(json!({ "threadIds": ["p1", "k1"], "managed": false }))
        );
        // POSIX paths compare case-sensitively, unlike Windows drive paths.
        assert_eq!(
            answer(&connection, "/SRV/P", false),
            Some(json!({ "threadIds": ["k3"], "managed": false }))
        );
    }

    #[test]
    fn matches_windows_paths_without_case_or_separator_noise() {
        let connection = open(WORLD);
        for path in [
            "C:\\Repo\\WT-A\\",
            "C:\\Repo\\WT-A",
            "c:/repo/wt-a/",
            "C:\\Repo\\WT-A\\.\\",
        ] {
            let expected = if path.contains("\\.") {
                Some(json!({ "threadIds": [], "managed": false }))
            } else {
                Some(json!({ "threadIds": ["c"], "managed": false }))
            };
            assert_eq!(answer(&connection, path, false), expected, "path: {path}");
        }
        assert_eq!(
            answer(&connection, "C:\\Repo\\WT-B", false),
            Some(json!({ "threadIds": [], "managed": false }))
        );
    }

    #[test]
    fn excludes_archived_and_deleted_threads() {
        let connection = open(WORLD);
        insert_thread(&connection, "c", "c-archived", |thread| {
            thread["archivedAt"] = json!("2026-01-01T00:20:00.000Z");
        });
        insert_thread(&connection, "c", "c-deleted", |thread| {
            thread["deletedAt"] = json!("2026-01-01T00:20:00.000Z");
        });
        assert_eq!(
            answer(&connection, "C:\\Repo\\WT-A\\", false),
            Some(json!({ "threadIds": ["c"], "managed": false }))
        );
    }

    #[test]
    fn hands_back_undecodable_stored_payloads() {
        let connection = open(WORLD);
        connection
            .execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json = 'not json' WHERE thread_id = 'c'",
                [],
            )
            .unwrap();
        assert_eq!(answer(&connection, "C:\\Repo\\WT-A\\", false), None);
    }

    #[test]
    fn reports_managed_worktrees_from_the_folders_ortres_manages() {
        let temp = tempfile::tempdir().unwrap();
        let base = ortres_fs::read_file::node_realpath(temp.path().to_str().unwrap()).unwrap();
        let default_dir = crate::worktrees_directory::join(&base, "worktrees");
        let custom_dir = crate::worktrees_directory::join(&base, "custom");
        let home = crate::worktrees_directory::join(&base, "home");
        let managed = |path: &str| {
            let settings = json!({
                "worktreesDirectory": custom_dir.clone(),
                "previousWorktreesDirectories": [],
            });
            is_managed_worktree(Some(&settings), &default_dir, &home, path)
        };
        let in_folder = |root: &str| {
            crate::worktrees_directory::join(
                &crate::worktrees_directory::join(root, "repo"),
                "branch",
            )
        };

        assert!(managed(&in_folder(&default_dir)));
        assert!(managed(&in_folder(&custom_dir)));
        // A worktree the user made by hand is outside the folders Ortres manages.
        assert!(!managed(&in_folder(&crate::worktrees_directory::join(
            &base, "hand"
        ))));
        assert!(!is_managed_worktree(None, &default_dir, &home, &base));
    }

    #[test]
    fn invalid_input_hands_back() {
        for payload in [
            json!(null),
            json!({}),
            json!({ "worktreePath": "" }),
            json!({ "worktreePath": " /repo/wt" }),
            json!({ "worktreePath": "/repo/wt " }),
            json!({ "worktreePath": "\u{feff}/repo/wt" }),
            json!({ "worktreePath": 1 }),
        ] {
            assert!(!is_valid_input(&payload), "payload: {payload}");
        }
        assert!(is_valid_input(&json!({ "worktreePath": "/repo/wt" })));
        assert!(is_valid_input(
            &json!({ "worktreePath": "/repo/wt", "extra": true })
        ));
    }
}
