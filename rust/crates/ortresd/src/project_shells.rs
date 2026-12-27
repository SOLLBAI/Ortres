#![allow(dead_code)]
use rusqlite::Connection;
use serde_json::Value;

fn is_untrimmed(text: &str) -> bool {
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    !text.is_empty() && !text.starts_with(edge) && !text.ends_with(edge)
}

fn parse_json_array_text(s: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(s).ok()?;
    if v.is_array() { Some(v) } else { None }
}

fn parse_nullable_json_object_exact_keys(
    text: Option<String>,
    expected_keys: &[&str],
    check_value: Option<fn(&Value) -> bool>,
) -> Option<Option<Value>> {
    match text {
        None => Some(None),
        Some(t) => {
            let v: Value = serde_json::from_str(&t).ok()?;
            let obj = v.as_object()?;
            // Keys must be exactly expected_keys in order, no extra/missing
            if obj.len() != expected_keys.len() {
                return None;
            }
            for (i, key) in expected_keys.iter().enumerate() {
                let (actual_key, _) = obj.iter().nth(i)?;
                if actual_key != *key {
                    return None;
                }
            }
            if let Some(check) = check_value
                && !check(&v)
            {
                return None;
            }
            Some(Some(v))
        }
    }
}

/// The options Node's codec keeps as they are; it rewrites the older object form.
fn is_valid_model_options_json(options: &Value) -> bool {
    options.as_array().is_some_and(|options| {
        options.iter().all(|option| {
            option.as_object().is_some_and(|option| {
                option.keys().eq(["id", "value"])
                    && option["id"].as_str().is_some_and(is_untrimmed)
                    && (option["value"].is_boolean()
                        || option["value"].as_str().is_some_and(is_untrimmed))
            })
        })
    })
}

fn is_valid_model_selection_json(v: &Value) -> bool {
    let obj = match v.as_object() {
        Some(o) => o,
        None => return false,
    };
    let options = obj.get("options");
    if options.is_some_and(|options| !is_valid_model_options_json(options)) {
        return false;
    }
    if obj.len() != 2 + usize::from(options.is_some()) {
        return false;
    }
    let mut iter = obj.iter();
    let (k1, v1) = match iter.next() {
        Some(kv) => kv,
        None => return false,
    };
    let (k2, v2) = match iter.next() {
        Some(kv) => kv,
        None => return false,
    };
    if k1 != "instanceId" || k2 != "model" {
        return false;
    }
    if !v1.is_string() || !v2.is_string() {
        return false;
    }
    true
}

fn is_valid_project_icon_json(v: &Value) -> bool {
    let obj = match v.as_object() {
        Some(o) => o,
        None => return false,
    };
    // Check three possible shapes, exact keys order
    if obj.len() == 3 {
        let keys: Vec<&String> = obj.keys().collect();
        if keys[0] == "kind"
            && keys[1] == "name"
            && keys[2] == "color"
            && obj.get("kind").and_then(|k| k.as_str()) == Some("lucide")
        {
            return obj.get("name").and_then(|n| n.as_str()).is_some()
                && obj.get("color").and_then(|c| c.as_str()).is_some();
        }
        if keys[0] == "kind"
            && keys[1] == "text"
            && keys[2] == "color"
            && obj.get("kind").and_then(|k| k.as_str()) == Some("monogram")
        {
            return obj.get("text").and_then(|t| t.as_str()).is_some()
                && obj.get("color").and_then(|c| c.as_str()).is_some();
        }
    } else if obj.len() == 2 {
        let keys: Vec<&String> = obj.keys().collect();
        if keys[0] == "kind"
            && keys[1] == "emoji"
            && obj.get("kind").and_then(|k| k.as_str()) == Some("emoji")
        {
            return obj.get("emoji").and_then(|e| e.as_str()).is_some();
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn make_shell_from_row(
    project_id: String,
    title: String,
    has_custom_title: i64,
    workspace_root: String,
    default_model_selection_json: Option<String>,
    default_thread_env_mode: Option<String>,
    auto_pull: i64,
    favicon_path: Option<String>,
    project_icon_json: Option<String>,
    scripts_json: String,
    tracked_folders_json: String,
    pinned_at: Option<String>,
    archived_at: Option<String>,
    created_at: String,
    updated_at: String,
) -> Option<Value> {
    if !is_untrimmed(&title) || !is_untrimmed(&workspace_root) {
        return None;
    }
    if has_custom_title != 0 && has_custom_title != 1 {
        return None;
    }
    if auto_pull != 0 && auto_pull != 1 {
        return None;
    }
    let dtem = match default_thread_env_mode {
        None => Value::Null,
        Some(ref s) if s == "local" || s == "worktree" => Value::String(s.clone()),
        Some(_) => return None,
    };
    // default_model_selection
    let default_model_selection = match default_model_selection_json {
        None => Value::Null,
        Some(ref txt) => {
            let v: Value = serde_json::from_str(txt).ok()?;
            if !is_valid_model_selection_json(&v) {
                return None;
            }
            v
        }
    };
    // project_icon
    let project_icon = match project_icon_json {
        None => Value::Null,
        Some(ref txt) => {
            let v: Value = serde_json::from_str(txt).ok()?;
            if !is_valid_project_icon_json(&v) {
                return None;
            }
            v
        }
    };
    // scripts and tracked folders must be arrays of objects
    let scripts_val: Value = serde_json::from_str(&scripts_json).ok()?;
    let scripts_arr = scripts_val.as_array()?;
    for item in scripts_arr {
        if !item.is_object() {
            return None;
        }
    }
    let tracked_val: Value = serde_json::from_str(&tracked_folders_json).ok()?;
    let tracked_arr = tracked_val.as_array()?;
    for item in tracked_arr {
        if !item.is_object() {
            return None;
        }
    }

    let favicon = match favicon_path {
        None => Value::Null,
        Some(s) => Value::String(s),
    };
    let pinned = match pinned_at {
        None => Value::Null,
        Some(s) => Value::String(s),
    };
    let archived = match archived_at {
        None => Value::Null,
        Some(s) => Value::String(s),
    };

    let mut map = serde_json::Map::new();
    // Key order per spec: id, title, hasCustomTitle, workspaceRoot, repositoryIdentity, defaultModelSelection, defaultThreadEnvMode, autoPull, faviconPath, projectIcon, scripts, trackedFolders, pinnedAt, archivedAt, createdAt, updatedAt
    map.insert("id".to_owned(), Value::String(project_id));
    map.insert("title".to_owned(), Value::String(title));
    map.insert(
        "hasCustomTitle".to_owned(),
        Value::Bool(has_custom_title == 1),
    );
    map.insert("workspaceRoot".to_owned(), Value::String(workspace_root));
    map.insert("repositoryIdentity".to_owned(), Value::Null);
    map.insert("defaultModelSelection".to_owned(), default_model_selection);
    map.insert("defaultThreadEnvMode".to_owned(), dtem);
    map.insert("autoPull".to_owned(), Value::Bool(auto_pull == 1));
    map.insert("faviconPath".to_owned(), favicon);
    map.insert("projectIcon".to_owned(), project_icon);
    map.insert("scripts".to_owned(), scripts_val);
    map.insert("trackedFolders".to_owned(), tracked_val);
    map.insert("pinnedAt".to_owned(), pinned);
    map.insert("archivedAt".to_owned(), archived);
    map.insert("createdAt".to_owned(), Value::String(created_at));
    map.insert("updatedAt".to_owned(), Value::String(updated_at));
    Some(Value::Object(map))
}

pub fn list_shells(connection: &Connection, project_ids: Option<&[String]>) -> Option<Vec<Value>> {
    if let Some(ids) = project_ids
        && ids.is_empty()
    {
        return Some(vec![]);
    }
    let mut sql = String::from(
        "SELECT project_id, title, has_custom_title, workspace_root, default_model_selection_json, default_thread_env_mode, auto_pull, favicon_path, project_icon_json, scripts_json, tracked_folders_json, pinned_at, archived_at, created_at, updated_at FROM projection_projects WHERE deleted_at IS NULL",
    );
    let mut params_vec: Vec<String> = Vec::new();
    if let Some(ids) = project_ids
        && !ids.is_empty()
    {
        sql.push_str(" AND project_id IN (");
        for (i, _) in ids.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push('?');
        }
        sql.push(')');
        params_vec.extend(ids.iter().cloned());
    }
    sql.push_str(" ORDER BY created_at ASC, project_id ASC");
    let mut stmt = connection.prepare(&sql).ok()?;
    type ShellRow = (
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let rows: Vec<ShellRow> = if params_vec.is_empty() {
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get::<_, String>(13)?,
                row.get::<_, String>(14)?,
            ))
        })
        .ok()?
        .filter_map(|r| r.ok())
        .collect()
    } else {
        let params_refs: Vec<&dyn rusqlite::ToSql> = params_vec
            .iter()
            .map(|s| s as &dyn rusqlite::ToSql)
            .collect();
        stmt.query_map(params_refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get::<_, String>(13)?,
                row.get::<_, String>(14)?,
            ))
        })
        .ok()?
        .filter_map(|r| r.ok())
        .collect()
    };
    let mut out = Vec::new();
    for (
        project_id,
        title,
        has_custom_title,
        workspace_root,
        default_model_selection_json,
        default_thread_env_mode,
        auto_pull,
        favicon_path,
        project_icon_json,
        scripts_json,
        tracked_folders_json,
        pinned_at,
        archived_at,
        created_at,
        updated_at,
    ) in rows
    {
        let shell = make_shell_from_row(
            project_id,
            title,
            has_custom_title,
            workspace_root,
            default_model_selection_json,
            default_thread_env_mode,
            auto_pull,
            favicon_path,
            project_icon_json,
            scripts_json,
            tracked_folders_json,
            pinned_at,
            archived_at,
            created_at,
            updated_at,
        )?;
        out.push(shell);
    }
    Some(out)
}

pub fn get_shell(connection: &Connection, project_id: &str) -> Option<Option<Value>> {
    let shells = list_shells(connection, Some(&[project_id.to_owned()]))?;
    if shells.is_empty() {
        Some(None)
    } else {
        Some(Some(shells.into_iter().next()?))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE projection_projects (
  project_id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_root TEXT NOT NULL, scripts_json TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT,
  default_model_selection_json TEXT, default_thread_env_mode TEXT, favicon_path TEXT,
  auto_pull INTEGER NOT NULL DEFAULT 0, project_icon_json TEXT, pinned_at TEXT, archived_at TEXT,
  has_custom_title INTEGER NOT NULL DEFAULT 0, tracked_folders_json TEXT NOT NULL DEFAULT '[]')",
        )
        .unwrap();
        // pb
        conn.execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params!["pb", "Beta", "/src/beta", "[]", "2026-01-01T00:00:00.000Z", "2026-01-03T00:00:00.000Z"],
        )
        .unwrap();
        // pa
        conn.execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at, default_model_selection_json, default_thread_env_mode, favicon_path, auto_pull, project_icon_json, pinned_at, has_custom_title, tracked_folders_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            rusqlite::params![
                "pa",
                "Alpha",
                "/src/alpha",
                r#"[{"id":"dev","name":"Dev","command":"vp dev","icon":"play","runOnWorktreeCreate":false}]"#,
                "2026-01-02T00:00:00.000Z",
                "2026-01-05T00:00:00.000Z",
                r#"{"instanceId":"codex","model":"gpt-5"}"#,
                "worktree",
                "public/favicon.svg",
                1,
                r#"{"kind":"emoji","emoji":"🚀"}"#,
                "2026-01-06T00:00:00.000Z",
                1,
                r#"[{"path":"/src/alpha/web","name":"web","discovered":true}]"#
            ],
        )
        .unwrap();
        // pc deleted
        conn.execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["pc", "Gone", "/src/gone", "[]", "2026-01-01T00:00:00.000Z", "2026-01-01T00:00:00.000Z", "2026-01-04T00:00:00.000Z"],
        )
        .unwrap();
        // pd archived
        conn.execute(
            "INSERT INTO projection_projects (project_id, title, workspace_root, scripts_json, created_at, updated_at, archived_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params!["pd", "Arch", "/src/arch", "[]", "2026-01-01T00:00:00.000Z", "2026-01-01T00:00:00.000Z", "2026-01-07T00:00:00.000Z"],
        )
        .unwrap();
        conn
    }

    #[test]
    fn list_and_get() {
        let conn = setup();
        let shells = list_shells(&conn, None).unwrap();
        assert_eq!(shells.len(), 3);
        // order pb, pd, pa
        assert_eq!(shells[0].get("id").unwrap().as_str().unwrap(), "pb");
        assert_eq!(shells[1].get("id").unwrap().as_str().unwrap(), "pd");
        assert_eq!(shells[2].get("id").unwrap().as_str().unwrap(), "pa");
        let pb_str = serde_json::to_string(&shells[0]).unwrap();
        assert_eq!(
            pb_str,
            r#"{"id":"pb","title":"Beta","hasCustomTitle":false,"workspaceRoot":"/src/beta","repositoryIdentity":null,"defaultModelSelection":null,"defaultThreadEnvMode":null,"autoPull":false,"faviconPath":null,"projectIcon":null,"scripts":[],"trackedFolders":[],"pinnedAt":null,"archivedAt":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-03T00:00:00.000Z"}"#
        );
        let pa_str = serde_json::to_string(&shells[2]).unwrap();
        assert_eq!(
            pa_str,
            r#"{"id":"pa","title":"Alpha","hasCustomTitle":true,"workspaceRoot":"/src/alpha","repositoryIdentity":null,"defaultModelSelection":{"instanceId":"codex","model":"gpt-5"},"defaultThreadEnvMode":"worktree","autoPull":true,"faviconPath":"public/favicon.svg","projectIcon":{"kind":"emoji","emoji":"🚀"},"scripts":[{"id":"dev","name":"Dev","command":"vp dev","icon":"play","runOnWorktreeCreate":false}],"trackedFolders":[{"path":"/src/alpha/web","name":"web","discovered":true}],"pinnedAt":"2026-01-06T00:00:00.000Z","archivedAt":null,"createdAt":"2026-01-02T00:00:00.000Z","updatedAt":"2026-01-05T00:00:00.000Z"}"#
        );
        assert_eq!(
            shells[1].get("archivedAt").unwrap().as_str().unwrap(),
            "2026-01-07T00:00:00.000Z"
        );

        let filtered = list_shells(&conn, Some(&["pa".to_owned(), "pc".to_owned()])).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].get("id").unwrap().as_str().unwrap(), "pa");

        assert_eq!(
            get_shell(&conn, "pa")
                .unwrap()
                .unwrap()
                .get("id")
                .unwrap()
                .as_str()
                .unwrap(),
            "pa"
        );
        assert!(get_shell(&conn, "pc").unwrap().is_none());
        assert!(get_shell(&conn, "nope").unwrap().is_none());

        assert_eq!(list_shells(&conn, Some(&[])).unwrap().len(), 0);
    }

    #[test]
    fn invalid_rows_return_none() {
        let cases = vec![
            (
                "auto_pull = 2",
                "UPDATE projection_projects SET auto_pull = 2 WHERE project_id = 'pa'",
            ),
            (
                "default_thread_env_mode = 'cloud'",
                "UPDATE projection_projects SET default_thread_env_mode = 'cloud' WHERE project_id = 'pa'",
            ),
            (
                "scripts_json = '{'",
                "UPDATE projection_projects SET scripts_json = '{' WHERE project_id = 'pa'",
            ),
            (
                "default_model_selection_json legacy provider",
                "UPDATE projection_projects SET default_model_selection_json = '{\"provider\":\"codex\",\"model\":\"gpt-5\"}' WHERE project_id = 'pa'",
            ),
            (
                "project_icon_json legacy lucide with monogram",
                "UPDATE projection_projects SET project_icon_json = '{\"kind\":\"lucide\",\"name\":\"rocket\",\"color\":\"red\",\"monogram\":\"AB\"}' WHERE project_id = 'pa'",
            ),
            (
                "title leading space",
                "UPDATE projection_projects SET title = ' Alpha' WHERE project_id = 'pa'",
            ),
        ];
        for (name, sql) in cases {
            let conn = setup();
            conn.execute_batch(sql).unwrap();
            assert!(
                list_shells(&conn, None).is_none(),
                "expected None for case {}",
                name
            );
        }
        // valid lucide
        let conn = setup();
        conn.execute(
            "UPDATE projection_projects SET project_icon_json = ?1 WHERE project_id = 'pa'",
            rusqlite::params![r#"{"kind":"lucide","name":"rocket","color":"red"}"#],
        )
        .unwrap();
        assert!(list_shells(&conn, None).is_some());
    }
}
