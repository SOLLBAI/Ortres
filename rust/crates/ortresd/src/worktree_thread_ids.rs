#![allow(dead_code)]
use rusqlite::Connection;
use serde_json::Value;

fn is_root_path(v: &str) -> bool {
    if v == "/" || v == "\\" {
        return true;
    }
    if v.len() == 3 {
        let bytes = v.as_bytes();
        let first = bytes[0];
        if (first.is_ascii_lowercase() || first.is_ascii_uppercase())
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\')
        {
            return true;
        }
    }
    false
}

fn trim_trailing_path_separators(v: &str) -> String {
    if v.is_empty() || is_root_path(v) {
        return v.to_owned();
    }
    let trimmed = if v.starts_with('/') {
        v.trim_end_matches('/')
    } else {
        v.trim_end_matches(['/', '\\'])
    };
    if trimmed.is_empty() {
        return v.to_owned();
    }
    if trimmed.len() == 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        return format!("{trimmed}\\");
    }
    trimmed.to_owned()
}

fn is_windows_drive_path(v: &str) -> bool {
    if v.len() < 2 {
        return false;
    }
    let bytes = v.as_bytes();
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_uppercase()) {
        return false;
    }
    if bytes[1] != b':' {
        return false;
    }
    if v.len() == 2 {
        return true;
    }
    let third = bytes[2];
    third == b'/' || third == b'\\'
}

fn is_unc_path(v: &str) -> bool {
    v.starts_with("\\\\")
}

fn normalize_for_dispatch(v: &str) -> String {
    trim_trailing_path_separators(v.trim())
}

pub fn normalize_for_comparison(value: &str) -> String {
    let normalized = normalize_for_dispatch(value);
    if is_windows_drive_path(&normalized) || is_unc_path(&normalized) {
        normalized.replace('/', "\\").to_lowercase()
    } else {
        normalized
    }
}

fn has_edge_whitespace(s: &str) -> bool {
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    if s.is_empty() {
        return false;
    }
    s.starts_with(edge) || s.ends_with(edge)
}

pub fn answer(connection: &Connection, worktree_path: &str) -> Option<Value> {
    if has_edge_whitespace(worktree_path) {
        return None;
    }

    let sql = r#"SELECT t.thread_id, json_extract(t.payload_json, '$.worktreePath') AS worktree_path,
  json_type(t.payload_json, '$.archivedAt') AS archived_type
FROM orchestration_v2_projection_threads t
WHERE t.deleted_at IS NULL AND t.archived_at IS NULL AND CASE WHEN json_valid(t.payload_json)
                    THEN lower(rtrim(replace(trim(json_extract(t.payload_json, '$.worktreePath')), '\', '/'), '/'))
                  END = lower(rtrim(replace(trim(?), '\', '/'), '/'))
ORDER BY t.updated_at ASC, t.thread_id ASC"#;

    let mut stmt = connection.prepare(sql).ok()?;
    let rows = stmt
        .query_map([worktree_path], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .ok()?;

    let mut kept = Vec::new();
    for r in rows {
        let (thread_id, wp_text_opt, archived_type) = match r {
            Ok(v) => v,
            Err(_) => return None,
        };
        match archived_type.as_deref() {
            None => return None,
            Some(t) if t == "null" || t == "text" => {
                if t == "text" {
                    continue;
                }
            }
            Some(_) => return None,
        }
        let wp_text = match wp_text_opt {
            Some(s) => s,
            None => continue,
        };
        if has_edge_whitespace(&wp_text) {
            return None;
        }
        if normalize_for_comparison(&wp_text) == normalize_for_comparison(worktree_path) {
            kept.push(thread_id);
        }
    }

    let mut map = serde_json::Map::new();
    map.insert(
        "threadIds".to_owned(),
        Value::Array(kept.into_iter().map(Value::String).collect()),
    );
    Some(Value::Object(map))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serde_json::json;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_threads (
  thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
  default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
  active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT)",
        )
        .unwrap();
        let rows = vec![
            (
                "w1",
                "2026-01-01T00:00:02.000Z",
                None::<&str>,
                None::<&str>,
                json!({"archivedAt":null,"worktreePath":r"C:\Work\Repo\"}),
            ),
            (
                "w2",
                "2026-01-01T00:00:01.000Z",
                None::<&str>,
                None::<&str>,
                json!({"archivedAt":null,"worktreePath":"c:/work/repo"}),
            ),
            (
                "w3",
                "2026-01-01T00:00:03.000Z",
                None::<&str>,
                None::<&str>,
                json!({"archivedAt":null,"worktreePath":"C:/Work/Other"}),
            ),
            (
                "w4",
                "2026-01-01T00:00:04.000Z",
                None::<&str>,
                Some("2026-01-02T00:00:00.000Z"),
                json!({"archivedAt":null,"worktreePath":"C:/work/repo"}),
            ),
            (
                "w5",
                "2026-01-01T00:00:05.000Z",
                Some("2026-01-02T00:00:00.000Z"),
                None::<&str>,
                json!({"archivedAt":"2026-01-02T00:00:00.000Z","worktreePath":"C:/work/repo"}),
            ),
            (
                "w6",
                "2026-01-01T00:00:06.000Z",
                None::<&str>,
                None::<&str>,
                json!({"archivedAt":"2026-01-02T00:00:00.000Z","worktreePath":"c:/work/repo"}),
            ),
            (
                "w8",
                "2026-01-01T00:00:08.000Z",
                None::<&str>,
                None::<&str>,
                json!({"archivedAt":null,"worktreePath":"/home/u/repo/"}),
            ),
            (
                "w9",
                "2026-01-01T00:00:09.000Z",
                None::<&str>,
                None::<&str>,
                json!({"archivedAt":null,"worktreePath":"/home/U/repo"}),
            ),
            (
                "w10",
                "2026-01-01T00:00:10.000Z",
                None::<&str>,
                None::<&str>,
                json!({"worktreePath":"/srv/x"}),
            ),
        ];
        for (tid, updated, archived, deleted, payload) in rows {
            conn.execute(
                "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json) VALUES (?1,'p1',?1,'x','x','x','x',?2,?3,?4,?5)",
                rusqlite::params![tid, updated, archived, deleted, payload.to_string()],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn answer_checks() {
        let conn = setup();
        let v = answer(&conn, r"C:\work\repo").unwrap();
        assert_eq!(
            serde_json::to_string(&v).unwrap(),
            r#"{"threadIds":["w2","w1"]}"#
        );
        let v = answer(&conn, "/home/u/repo").unwrap();
        assert_eq!(
            serde_json::to_string(&v).unwrap(),
            r#"{"threadIds":["w8"]}"#
        );
        assert!(answer(&conn, "/srv/x").is_none());
        let v = answer(&conn, "/nowhere").unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), r#"{"threadIds":[]}"#);
        assert!(answer(&conn, " /home/u/repo").is_none());
    }

    #[test]
    fn normalize_cases() {
        assert_eq!(normalize_for_comparison(r"C:\Work\Repo\"), r"c:\work\repo");
        assert_eq!(normalize_for_comparison("c:/work/repo"), r"c:\work\repo");
        assert_eq!(normalize_for_comparison("C:/"), r"c:\");
        assert_eq!(normalize_for_comparison("C:"), r"c:\");
        assert_eq!(normalize_for_comparison("/home/U/repo/"), "/home/U/repo");
        assert_eq!(normalize_for_comparison("/"), "/");
        assert_eq!(
            normalize_for_comparison(r"\\server\Share\"),
            r"\\server\share"
        );
        assert_eq!(normalize_for_comparison("relative/dir//"), "relative/dir");
    }

    #[test]
    fn dropped_table() {
        let conn = setup();
        conn.execute_batch("DROP TABLE orchestration_v2_projection_threads;")
            .unwrap();
        assert!(answer(&conn, "/x").is_none());
    }
}
