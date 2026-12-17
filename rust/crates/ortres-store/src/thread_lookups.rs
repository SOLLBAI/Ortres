use rusqlite::Connection;

pub fn active_subagent_thread_ids(connection: &Connection) -> Option<Vec<String>> {
    let sql = r#"SELECT thread_id
        FROM orchestration_v2_projection_threads
        WHERE deleted_at IS NULL
          AND archived_at IS NULL
          AND json_extract(payload_json, '$.lineage.relationshipToParent') = 'subagent'"#;
    let mut stmt = connection.prepare(sql).ok()?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).ok()?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.ok()?);
    }
    Some(out)
}

pub fn app_owned_child_thread_ids(connection: &Connection, thread_id: &str) -> Option<Vec<String>> {
    let sql = r#"SELECT child_thread_id
        FROM orchestration_v2_projection_subagents
        WHERE thread_id = ? AND origin = 'app_owned' AND child_thread_id IS NOT NULL
        ORDER BY COALESCE(started_at, ''), subagent_id ASC"#;
    let mut stmt = connection.prepare(sql).ok()?;
    let rows = stmt
        .query_map([thread_id], |row| row.get::<_, String>(0))
        .ok()?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for r in rows {
        let id = r.ok()?;
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    Some(out)
}

pub fn guest_share_thread_id(connection: &Connection, share_id: &str) -> Option<Option<String>> {
    let sql = r#"SELECT thread_id
        FROM orchestration_v2_projection_threads
        WHERE json_extract(payload_json, '$.guestShare.id') = ?
        LIMIT 1"#;
    let mut stmt = connection.prepare(sql).ok()?;
    let mut rows = stmt
        .query_map([share_id], |row| row.get::<_, String>(0))
        .ok()?;
    match rows.next() {
        Some(Ok(id)) => Some(Some(id)),
        Some(Err(_)) => None,
        None => Some(None),
    }
}

pub fn thread_worktree_paths(
    connection: &Connection,
    include_archived: bool,
) -> Option<Vec<(String, String)>> {
    let sql = if include_archived {
        r#"SELECT thread_id, json_extract(payload_json, '$.worktreePath') AS worktree_path
        FROM orchestration_v2_projection_threads
        WHERE deleted_at IS NULL
          AND json_extract(payload_json, '$.worktreePath') IS NOT NULL"#
    } else {
        r#"SELECT thread_id, json_extract(payload_json, '$.worktreePath') AS worktree_path
        FROM orchestration_v2_projection_threads
        WHERE deleted_at IS NULL
          AND archived_at IS NULL
          AND json_extract(payload_json, '$.worktreePath') IS NOT NULL"#
    };
    let mut stmt = connection.prepare(sql).ok()?;
    let rows = stmt
        .query_map([], |row| {
            let thread_id: String = row.get(0)?;
            // worktree_path may be text or number; we need to check if it's text
            // rusqlite get as String will fail if not text? Actually json_extract may return number as integer
            // We try to get as Value? Simpler: get as rusqlite::types::Value?
            // We'll get as serde_json::Value? But we can get as String via column type check
            // We'll attempt to get as String, if fails -> return error to cause None for whole call
            let wp: String = row.get(1)?;
            Ok((thread_id, wp))
        })
        .ok()?;
    let mut out = Vec::new();
    for r in rows {
        match r {
            Ok(pair) => out.push(pair),
            Err(_) => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_threads (
  thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
  default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
  active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_subagents (
  subagent_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, parent_node_id TEXT NOT NULL,
  provider TEXT NOT NULL, provider_thread_id TEXT, child_thread_id TEXT, origin TEXT NOT NULL,
  status TEXT NOT NULL, started_at TEXT, completed_at TEXT, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL,
  driver TEXT, provider_instance_id TEXT, completion_delivery_state TEXT);",
        )
        .unwrap();
        let threads = vec![
            (
                "c1",
                None::<&str>,
                None::<&str>,
                r#"{"lineage":{"relationshipToParent":"subagent"},"worktreePath":"/w/one"}"#,
            ),
            (
                "c2",
                None::<&str>,
                None::<&str>,
                r#"{"lineage":{"relationshipToParent":"fork"},"guestShare":{"id":"gs-1"}}"#,
            ),
            (
                "c3",
                Some("2026-01-01T00:00:00.000Z"),
                None::<&str>,
                r#"{"lineage":{"relationshipToParent":"subagent"},"worktreePath":"/w/three"}"#,
            ),
            (
                "c4",
                None::<&str>,
                Some("2026-01-01T00:00:00.000Z"),
                r#"{"lineage":{"relationshipToParent":"subagent"},"guestShare":{"id":"gs-4"}}"#,
            ),
            (
                "c5",
                None::<&str>,
                None::<&str>,
                r#"{"lineage":{"relationshipToParent":"subagent"}}"#,
            ),
        ];
        for (tid, archived, deleted, payload) in threads {
            conn.execute(
                "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json) VALUES (?1,'p','t','x','x','x','x',?2,?3,?4,?5)",
                rusqlite::params![tid, "2026-01-01T00:00:00.000Z", archived, deleted, payload],
            )
            .unwrap();
        }
        let subagents = vec![
            (
                "sa1",
                "owner",
                "c-open",
                "app_owned",
                Some("2026-01-02T00:00:00.000Z"),
            ),
            (
                "sa2",
                "owner",
                "c-done",
                "app_owned",
                Some("2026-01-01T00:00:00.000Z"),
            ),
            ("sa3", "owner", "c-claimed", "app_owned", None),
            ("sa4", "owner", "c-native", "provider_native", None),
            (
                "sa5",
                "owner",
                "c-open",
                "app_owned",
                Some("2026-01-03T00:00:00.000Z"),
            ),
            ("sa6", "owner", "", "app_owned", None),
        ];
        for (sid, tid, child, origin, started) in subagents {
            let child_opt: Option<&str> = if child.is_empty() { None } else { Some(child) };
            conn.execute(
                "INSERT INTO orchestration_v2_projection_subagents (subagent_id, thread_id, parent_node_id, provider, child_thread_id, origin, status, started_at, updated_at, payload_json) VALUES (?1,?2,'x','x',?3,?4,'x',?5,'x','{}')",
                rusqlite::params![sid, tid, child_opt, origin, started],
            )
            .unwrap();
        }
        // For sa6, child is NULL, need separate insert? We already handled empty as None
        conn
    }

    #[test]
    fn active_subagents() {
        let conn = setup();
        assert_eq!(
            active_subagent_thread_ids(&conn),
            Some(vec!["c1".to_owned(), "c5".to_owned()])
        );
    }

    #[test]
    fn app_owned() {
        let conn = setup();
        assert_eq!(
            app_owned_child_thread_ids(&conn, "owner"),
            Some(vec![
                "c-claimed".to_owned(),
                "c-done".to_owned(),
                "c-open".to_owned()
            ])
        );
        assert_eq!(app_owned_child_thread_ids(&conn, "nobody"), Some(vec![]));
    }

    #[test]
    fn guest_share() {
        let conn = setup();
        assert_eq!(
            guest_share_thread_id(&conn, "gs-1"),
            Some(Some("c2".to_owned()))
        );
        assert_eq!(
            guest_share_thread_id(&conn, "gs-4"),
            Some(Some("c4".to_owned()))
        );
        assert_eq!(guest_share_thread_id(&conn, "gs-9"), Some(None));
    }

    #[test]
    fn worktree_paths() {
        let conn = setup();
        assert_eq!(
            thread_worktree_paths(&conn, false),
            Some(vec![("c1".to_owned(), "/w/one".to_owned())])
        );
        assert_eq!(
            thread_worktree_paths(&conn, true),
            Some(vec![
                ("c1".to_owned(), "/w/one".to_owned()),
                ("c3".to_owned(), "/w/three".to_owned())
            ])
        );
        conn.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json = '{\"worktreePath\":5}' WHERE thread_id = 'c5'",
            [],
        )
        .unwrap();
        assert_eq!(thread_worktree_paths(&conn, false), None);
    }

    #[test]
    fn dropped_table() {
        let conn = setup();
        conn.execute_batch("DROP TABLE orchestration_v2_projection_subagents;")
            .unwrap();
        assert_eq!(app_owned_child_thread_ids(&conn, "owner"), None);
    }
}
