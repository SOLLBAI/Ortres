//! `workspace.taskFolder` and `workspace.layoutCommands`, ported from `findContaining` in
//! `apps/server/src/workspace/TaskFolderStore.ts` and `layoutCommands` in
//! `apps/server/src/workspace/TaskFolders.ts`. Anything Node would fail on, or that this
//! cannot be sure decodes the same, is `None`: the request goes to Node.

use crate::methods::is_untrimmed;
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute, separator};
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

fn root_len() -> usize {
    if cfg!(windows) { 3 } else { 1 }
}

/// `path.dirname` of a resolved plain absolute path.
fn dirname(path: &str) -> String {
    match path.rfind(is_sep) {
        Some(index) if index >= root_len() => path[..index].to_string(),
        _ => path[..root_len().min(path.len())].to_string(),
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
    if found.get(1).is_some_and(|next| next[7] == row[7]) {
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

/// The project's folder when its row decodes as `ProjectDbRow` without doubt: a
/// strict subset, the shape projects without scripts, icons or models are stored in.
fn project_root(connection: &Connection, project_id: &str) -> Option<String> {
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
        && optional_text(&row[15]);
    let root = text(&row[3])?;
    (valid && is_plain_root(root)).then(|| resolve_absolute(root))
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

/// `worktreeLayout` from a `t3.json` that decodes as `T3ProjectFile`; `None` when unsure.
/// Only strict JSON is taken: Node's comment and trailing-comma stripping leaves it unchanged.
fn worktree_layout(contents: &[u8]) -> Option<Vec<(&'static str, String)>> {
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
    let Some(layout) = file.get("worktreeLayout") else {
        return Some(Vec::new());
    };
    let layout = layout.as_object()?;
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
        Ok(contents) => worktree_layout(&contents)?,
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
