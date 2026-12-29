//! `workspace.taskFolder` and `workspace.layoutCommands`, ported from `findContaining` in
//! `apps/server/src/workspace/TaskFolderStore.ts` and `layoutCommands` in
//! `apps/server/src/workspace/TaskFolders.ts`. Anything Node would fail on, or that this
//! cannot be sure decodes the same, is `None`: the request goes to Node.

use crate::methods::is_untrimmed;
use ortres_fs::read_file::{
    is_plain_root, node_realpath, resolve_absolute, root_length, separator,
};
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io;

/// `T3_PROJECT_FILE_COMMAND_MAX_LENGTH` and `T3_PROJECT_FILE_PATH_MAX_LENGTH` in
/// packages/contracts/src/t3ProjectFile.ts.
const COMMAND_MAX_LENGTH: usize = 4096;
const PATH_MAX_LENGTH: usize = 512;
const MAX_SCRIPTS: usize = 50;

/// `WorkspaceTaskFolderInput` / `WorkspaceLayoutCommandsInput`: one string Node keeps as is.
pub fn is_valid_input(payload: &Value, key: &str) -> bool {
    payload
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty() && is_untrimmed(text))
}

fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// `path.dirname` of a resolved plain absolute path.
fn dirname(path: &str) -> String {
    match path.rfind(is_sep) {
        Some(index) if index >= root_length(path) => path[..index].to_string(),
        _ => path[..root_length(path).min(path.len())].to_string(),
    }
}

fn ancestors(target: &str) -> Vec<String> {
    let mut result = vec![target.to_string()];
    loop {
        let Some(last) = result.last() else {
            return result;
        };
        let parent = dirname(last);
        if &parent == last {
            return result;
        }
        result.push(parent);
    }
}

/// `realLocation`: the nearest real ancestor plus what is missing. Only a missing
/// entry walks up; any other failure goes to Node.
fn real_location(target: &str) -> Option<String> {
    match node_realpath(target) {
        Ok(real) => is_plain_root(&real).then_some(real),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = dirname(target);
            if parent == target {
                return Some(target.to_string());
            }
            let real = real_location(&parent)?;
            let name = &target[target.rfind(is_sep)? + 1..];
            Some(if real.ends_with(is_sep) {
                format!("{real}{name}")
            } else {
                format!("{real}{}{name}", separator())
            })
        }
        Err(_) => None,
    }
}

/// Every spelling `findContaining` looks a path up by: its ancestors, named and resolved.
pub fn candidates(target: &str) -> Option<Vec<String>> {
    if !is_plain_root(target) {
        return None;
    }
    let named = resolve_absolute(target);
    let real = real_location(&named)?;
    let mut all = ancestors(&named);
    for path in ancestors(&real) {
        if !all.contains(&path) {
            all.push(path);
        }
    }
    Some(all)
}

fn text(value: &Sql) -> Option<&str> {
    match value {
        Sql::Text(text) => Some(text),
        _ => None,
    }
}

/// A string `TrimmedNonEmptyString` keeps exactly as stored.
fn kept(value: &Sql) -> Option<Value> {
    text(value)
        .filter(|text| !text.is_empty() && is_untrimmed(text))
        .map(|text| json!(text))
}

fn kept_json(value: &Value) -> Option<Value> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && is_untrimmed(text))
        .map(|text| json!(text))
}

/// `Schema.BooleanFromBit`.
fn bit(value: &Sql) -> Option<bool> {
    match value {
        Sql::Integer(0) => Some(false),
        Sql::Integer(1) => Some(true),
        _ => None,
    }
}

fn repositories(stored: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(stored).ok()?;
    let repositories = parsed
        .as_array()?
        .iter()
        .map(|repository| {
            Some(json!({
                "repositoryPath": kept_json(repository.get("repositoryPath")?)?,
                "worktreePath": kept_json(repository.get("worktreePath")?)?,
                "name": kept_json(repository.get("name")?)?,
            }))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Value::Array(repositories))
}

/// `{ taskFolder }` for the paths from [`candidates`].
pub fn task_folder_answer(connection: &Connection, candidates: &[String]) -> Option<Value> {
    let marks = vec!["?"; candidates.len()].join(", ");
    // Node's query, with the length to see a tie it would break by scan order.
    let sql = format!(
        "SELECT root, project_id, project_root, anchor, project_path, project_is_worktree,
                repositories_json, length(root)
         FROM task_folders WHERE root IN ({marks}) OR real_root IN ({marks})
         ORDER BY length(root) DESC LIMIT 2"
    );
    let mut statement = connection.prepare(&sql).ok()?;
    let params = candidates.iter().chain(candidates.iter());
    let mut rows = statement.query(rusqlite::params_from_iter(params)).ok()?;
    let mut found: Vec<Vec<Sql>> = Vec::new();
    while let Some(row) = rows.next().ok()? {
        found.push(
            (0..8)
                .map(|i| row.get::<_, Sql>(i))
                .collect::<Result<_, _>>()
                .ok()?,
        );
    }
    let Some(row) = found.first() else {
        return Some(json!({ "taskFolder": null }));
    };
    let is_tie = found.get(1).is_some_and(|next| next[7] == row[7]);
    if is_tie && !ortres_fs::collation::alone() {
        return None;
    }
    Some(json!({
        "taskFolder": {
            "root": kept(&row[0])?,
            "projectId": kept(&row[1])?,
            "projectRoot": kept(&row[2])?,
            "anchor": kept(&row[3])?,
            "projectPath": kept(&row[4])?,
            "projectIsWorktree": bit(&row[5])?,
            "repositories": repositories(text(&row[6])?)?,
        }
    }))
}

/// A project row that decodes as `ProjectDbRow` without doubt: its stored folder and
/// tracked folders.
pub(crate) struct ProjectRow {
    pub workspace_root: String,
    pub tracked_folders: Vec<Value>,
}

/// The project's folder when its row decodes as `ProjectDbRow` without doubt.
fn project_root(connection: &Connection, project_id: &str) -> Option<String> {
    let root = project_row(connection, project_id)?.workspace_root;
    is_plain_root(&root).then(|| resolve_absolute(&root))
}

/// A project row Node decodes as `ProjectDbRow` without doubt: a strict subset, the shape
/// projects without scripts, icons or models are stored in.
pub(crate) fn project_row(connection: &Connection, project_id: &str) -> Option<ProjectRow> {
    let mut statement = connection
        .prepare(
            "SELECT project_id, title, has_custom_title, workspace_root,
                    default_model_selection_json, default_thread_env_mode, auto_pull,
                    favicon_path, project_icon_json, scripts_json, tracked_folders_json,
                    pinned_at, archived_at, created_at, updated_at, deleted_at
             FROM projection_projects WHERE deleted_at IS NULL AND project_id = ?1
             ORDER BY created_at ASC, project_id ASC",
        )
        .ok()?;
    let mut rows = statement.query([project_id]).ok()?;
    let row = rows.next().ok()??;
    let row: Vec<Sql> = (0..16)
        .map(|i| row.get::<_, Sql>(i))
        .collect::<Result<_, _>>()
        .ok()?;
    let optional_text = |value: &Sql| matches!(value, Sql::Null | Sql::Text(_));
    let empty_array = |value: &Sql| {
        text(value)
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .is_some_and(|value| value.as_array().is_some_and(Vec::is_empty))
    };
    let valid = kept(&row[0]).is_some()
        && text(&row[1]).is_some()
        && bit(&row[2]).is_some()
        && row[4] == Sql::Null
        && (row[5] == Sql::Null || matches!(text(&row[5]), Some("local" | "worktree")))
        && bit(&row[6]).is_some()
        && optional_text(&row[7])
        && row[8] == Sql::Null
        && empty_array(&row[9])
        && tracked_folders(&row[10])
        && optional_text(&row[11])
        && optional_text(&row[12])
        && text(&row[13]).is_some()
        && text(&row[14]).is_some()
        && optional_text(&row[15])
        && text(&row[3]).is_some_and(is_untrimmed);
    if !valid {
        return None;
    }
    let tracked_folders = serde_json::from_str::<Value>(text(&row[10])?)
        .ok()?
        .as_array()?
        .clone();
    Some(ProjectRow {
        workspace_root: text(&row[3])?.to_string(),
        tracked_folders,
    })
}

/// `ProjectTrackedFolders`, only for entries no decoder could read differently.
fn tracked_folders(value: &Sql) -> bool {
    let Some(parsed) = text(value).and_then(|text| serde_json::from_str::<Value>(text).ok()) else {
        return false;
    };
    parsed.as_array().is_some_and(|folders| {
        folders.len() <= 128
            && folders.iter().all(|folder| {
                folder.is_object()
                    && folder.get("path").and_then(kept_json).is_some()
                    && folder
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| {
                            !name.is_empty()
                                && is_untrimmed(name)
                                && name.encode_utf16().count() <= 128
                        })
                    && folder.get("discovered").is_none_or(Value::is_boolean)
            })
    })
}

/// A `trimmedNonEmpty` string from `t3.json` that decodes to itself.
fn file_text(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && is_untrimmed(text) && text.encode_utf16().count() <= max)
}

fn optional<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    valid: impl Fn(&'a Value) -> bool,
) -> bool {
    object.get(key).is_none_or(valid)
}

fn one_of(value: &Value, allowed: &[&str]) -> bool {
    value.as_str().is_some_and(|text| allowed.contains(&text))
}

/// A `t3.json` that decodes as `T3ProjectFile`; `None` when unsure. Only strict JSON is
/// taken: Node's comment and trailing-comma stripping leaves it unchanged.
pub(crate) fn project_file(contents: &[u8]) -> Option<Map<String, Value>> {
    if contents.starts_with(b"\xEF\xBB\xBF") {
        return None;
    }
    let parsed: Value = serde_json::from_str(std::str::from_utf8(contents).ok()?).ok()?;
    let file = parsed.as_object()?;
    let script = |script: &Value| {
        script.as_object().is_some_and(|script| {
            script
                .get("name")
                .and_then(|v| file_text(v, usize::MAX))
                .is_some()
                && script
                    .get("command")
                    .and_then(|v| file_text(v, usize::MAX))
                    .is_some()
                && optional(script, "icon", |icon| {
                    one_of(
                        icon,
                        &["play", "test", "lint", "configure", "build", "debug"],
                    )
                })
                && [
                    "runOnWorktreeCreate",
                    "runOnSettle",
                    "stopOnSettle",
                    "async",
                    "autoOpenPreview",
                ]
                .iter()
                .all(|key| optional(script, key, Value::is_boolean))
                && optional(script, "previewUrl", |url| {
                    file_text(url, usize::MAX).is_some()
                })
        })
    };
    let valid = optional(file, "$schema", Value::is_string)
        && optional(file, "iconPath", |v| {
            file_text(v, PATH_MAX_LENGTH).is_some()
        })
        && optional(file, "defaultThreadEnvMode", |v| {
            one_of(v, &["local", "worktree"])
        })
        && optional(file, "worktreeSubmodules", |v| {
            one_of(v, &["recursive", "top-level", "none"])
        })
        && optional(file, "ignoreRepositories", |v| {
            v.as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        })
        && optional(file, "worktreeSparsePatternsPath", |v| {
            file_text(v, PATH_MAX_LENGTH).is_some()
        })
        && optional(file, "scripts", |v| {
            v.as_array()
                .is_some_and(|scripts| scripts.len() <= MAX_SCRIPTS && scripts.iter().all(script))
        });
    if !valid {
        return None;
    }
    if file.contains_key("worktreeLayout") {
        worktree_layout(file)?;
    }
    Some(file.clone())
}

/// `worktreeLayout` from a `t3.json` that decodes as `T3ProjectFile`; `None` when unsure.
fn layout_commands(contents: &[u8]) -> Option<Vec<(&'static str, String)>> {
    let file = project_file(contents)?;
    if file.contains_key("worktreeLayout") {
        worktree_layout(&file)
    } else {
        Some(Vec::new())
    }
}

fn worktree_layout(file: &Map<String, Value>) -> Option<Vec<(&'static str, String)>> {
    let layout = file.get("worktreeLayout")?.as_object()?;
    let mut commands = vec![(
        "create",
        file_text(layout.get("create")?, COMMAND_MAX_LENGTH)?.to_string(),
    )];
    if let Some(remove) = layout.get("remove") {
        commands.push(("remove", file_text(remove, COMMAND_MAX_LENGTH)?.to_string()));
    }
    Some(commands)
}

/// `{ commands }` for a project, with each command's approval as `layout_command_approvals` holds it.
pub fn layout_commands_answer(connection: &Connection, project_id: &str) -> Option<Value> {
    let root = project_root(connection, project_id)?;
    let file = if root.ends_with(is_sep) {
        format!("{root}t3.json")
    } else {
        format!("{root}{}t3.json", separator())
    };
    let declared = match std::fs::read(&file) {
        Ok(contents) => layout_commands(&contents)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return None,
    };
    let mut statement = connection
        .prepare(
            "SELECT command_hash FROM layout_command_approvals WHERE project_id = ?1 AND kind = ?2",
        )
        .ok()?;
    let commands = declared
        .into_iter()
        .map(|(kind, command)| {
            let mut rows = statement.query([project_id, kind]).ok()?;
            let approved = match rows.next().ok()? {
                None => false,
                Some(row) => {
                    let Sql::Text(hash) = row.get::<_, Sql>(0).ok()? else {
                        return None;
                    };
                    hash == hex_sha256(&command)
                }
            };
            Some(json!({ "kind": kind, "command": command, "approved": approved }))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(json!({ "commands": commands }))
}

fn hex_sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("db");
        connection
            .execute_batch(
                "CREATE TABLE task_folders (
                   root TEXT PRIMARY KEY, real_root TEXT NOT NULL, project_id TEXT NOT NULL,
                   project_root TEXT NOT NULL, anchor TEXT NOT NULL, project_path TEXT NOT NULL,
                   project_is_worktree INTEGER NOT NULL,
                   repositories_json TEXT NOT NULL DEFAULT '[]', created_at TEXT NOT NULL);
                 CREATE TABLE layout_command_approvals (
                   project_id TEXT NOT NULL, kind TEXT NOT NULL, command_hash TEXT NOT NULL,
                   approved_at TEXT NOT NULL, PRIMARY KEY (project_id, kind));
                 CREATE TABLE projection_projects (
                   project_id TEXT PRIMARY KEY, title TEXT NOT NULL, has_custom_title INTEGER,
                   workspace_root TEXT NOT NULL, default_model_selection_json TEXT,
                   default_thread_env_mode TEXT, auto_pull INTEGER, favicon_path TEXT,
                   project_icon_json TEXT, scripts_json TEXT, tracked_folders_json TEXT,
                   pinned_at TEXT, archived_at TEXT, created_at TEXT, updated_at TEXT,
                   deleted_at TEXT);",
            )
            .expect("tables");
        connection
    }

    fn add_folder(db: &Connection, root: &str, real_root: &str, repositories: &str) {
        db.execute(
            "INSERT INTO task_folders VALUES (?1, ?2, 'p-1', 'C:\\p', 'C:\\p', ?1, 1, ?3, 'x')",
            rusqlite::params![root, real_root, repositories],
        )
        .expect("row");
    }

    fn real_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("dir");
        let root = node_realpath(&dir.path().to_string_lossy()).expect("root");
        (dir, root)
    }

    #[test]
    fn finds_the_task_folder_containing_a_path() {
        let (_dir, base) = real_dir();
        let sep = separator();
        let root = format!("{base}{sep}t");
        std::fs::create_dir_all(format!("{root}{sep}sub")).expect("dir");
        let db = connection();
        let repos = r#"[{"name":"a","worktreePath":"C:\\t\\a","repositoryPath":"C:\\a","x":1}]"#;
        add_folder(&db, &root, &root, repos);
        let find = |path: &str| task_folder_answer(&db, &candidates(path).expect("candidates"));
        let found = find(&format!("{root}{sep}sub{sep}missing{sep}deeper")).expect("answer");
        assert_eq!(found["taskFolder"]["root"], json!(root));
        assert_eq!(
            found["taskFolder"]["repositories"].to_string(),
            r#"[{"repositoryPath":"C:\\a","worktreePath":"C:\\t\\a","name":"a"}]"#
        );
        assert_eq!(found["taskFolder"]["projectIsWorktree"], json!(true));
        assert_eq!(find(&base), Some(json!({ "taskFolder": null })));
        if cfg!(windows) {
            let upper = root.to_uppercase();
            assert_eq!(
                find(&upper),
                Some(found.clone()),
                "matched by its real path"
            );
            assert_eq!(find(&root.replace('\\', "/")), Some(found));
        }
        assert_eq!(candidates("relative"), None);
    }

    #[test]
    fn hands_back_rows_it_cannot_be_sure_of() {
        let (_dir, base) = real_dir();
        let db = connection();
        add_folder(
            &db,
            &base,
            &base,
            r#"[{"name":" a","worktreePath":"w","repositoryPath":"r"}]"#,
        );
        let all = candidates(&base).expect("candidates");
        assert_eq!(task_folder_answer(&db, &all), None);
        db.execute(
            "UPDATE task_folders SET repositories_json = '[]', project_is_worktree = 2",
            [],
        )
        .expect("update");
        assert_eq!(task_folder_answer(&db, &all), None);
        db.execute("UPDATE task_folders SET project_is_worktree = 0", [])
            .expect("update");
        assert!(task_folder_answer(&db, &all).is_some());
        // Two matches of one length: Node's pick depends on scan order.
        let twin: String = base.chars().rev().collect();
        add_folder(&db, &twin, &base, "[]");
        assert_eq!(task_folder_answer(&db, &all), None);
    }

    fn add_project(db: &Connection, root: &str) {
        db.execute(
            "INSERT INTO projection_projects VALUES ('p-1', 'P', 0, ?1, NULL, NULL, 0, NULL,
               NULL, '[]', '[]', NULL, NULL, '2026-01-01', '2026-01-01', NULL)",
            [root],
        )
        .expect("project");
    }

    #[test]
    fn answers_layout_commands_with_their_approval() {
        let (_dir, root) = real_dir();
        let db = connection();
        add_project(&db, &root);
        assert_eq!(
            layout_commands_answer(&db, "p-1"),
            Some(json!({ "commands": [] }))
        );
        assert_eq!(layout_commands_answer(&db, "p-2"), None);
        let file = std::path::Path::new(&root).join("t3.json");
        std::fs::write(
            &file,
            r#"{"scripts":[{"name":"b","command":"x","icon":"build"}],"other":1,
               "worktreeLayout":{"remove":"rm -rf x","create":"make layout"}}"#,
        )
        .expect("write");
        db.execute(
            "INSERT INTO layout_command_approvals VALUES ('p-1', 'create', ?1, 'x')",
            [hex_sha256("make layout")],
        )
        .expect("approval");
        db.execute(
            "INSERT INTO layout_command_approvals VALUES ('p-1', 'remove', 'stale', 'x')",
            [],
        )
        .expect("approval");
        assert_eq!(
            layout_commands_answer(&db, "p-1").map(|v| v.to_string()),
            Some(
                r#"{"commands":[{"kind":"create","command":"make layout","approved":true},{"kind":"remove","command":"rm -rf x","approved":false}]}"#
                    .to_string()
            )
        );
        for unsure in [
            r#"{"worktreeLayout":{"create":" make"}}"#,
            r#"{"worktreeLayout":{"remove":"x"}}"#,
            r#"{"scripts":[{"name":"b","command":"x","icon":"rocket"}]}"#,
            "{\"worktreeLayout\":{\"create\":\"x\",}}",
            "// comment\n{}",
            "\u{feff}{}",
        ] {
            std::fs::write(&file, unsure).expect("write");
            assert_eq!(layout_commands_answer(&db, "p-1"), None, "{unsure}");
        }
        std::fs::write(&file, "{}").expect("write");
        db.execute("UPDATE projection_projects SET scripts_json = '[{}]'", [])
            .expect("update");
        assert_eq!(layout_commands_answer(&db, "p-1"), None);
    }

    #[test]
    fn takes_only_inputs_node_keeps_as_is() {
        assert!(is_valid_input(
            &json!({ "worktreePath": "C:/w" }),
            "worktreePath"
        ));
        assert!(!is_valid_input(
            &json!({ "worktreePath": " C:/w" }),
            "worktreePath"
        ));
        assert!(!is_valid_input(
            &json!({ "worktreePath": "" }),
            "worktreePath"
        ));
        assert!(!is_valid_input(
            &json!({ "worktreePath": 1 }),
            "worktreePath"
        ));
        assert!(!is_valid_input(&json!({}), "projectId"));
    }

    #[test]
    fn hashes_like_node() {
        assert_eq!(
            hex_sha256("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
