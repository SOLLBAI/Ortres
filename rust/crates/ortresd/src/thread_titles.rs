//! `orchestration.getThreadTitles` and `orchestration.getThreadLinkMetadata`, ported
//! from `getThreadTitles` and `getThreadLinkMetadata` in
//! `apps/server/src/orchestration-v2/ProjectionStore.ts`.

use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value, json};

/// The `getThreadTitles` result: `{ threadId: title }` in row order, as Node's
/// `Object.fromEntries` builds it.
pub fn titles_answer(connection: &Connection, thread_ids: &[String]) -> Option<Value> {
    let rows = titles(connection, thread_ids)?;
    Some(Value::Object(
        rows.into_iter()
            .map(|(id, title)| (id, Value::String(title)))
            .collect::<Map<String, Value>>(),
    ))
}

/// The `getThreadLinkMetadata` result: `{ threadId: { title, projectId } }` in row order.
pub fn link_metadata_answer(connection: &Connection, thread_ids: &[String]) -> Option<Value> {
    let rows = link_metadata(connection, thread_ids)?;
    Some(Value::Object(
        rows.into_iter()
            .map(|(id, title, project_id)| (id, json!({ "title": title, "projectId": project_id })))
            .collect::<Map<String, Value>>(),
    ))
}

/// `(thread_id, title)` for each requested thread that exists and is not deleted, in SQLite's row order.
/// `None` when the query fails.
pub fn titles(connection: &Connection, thread_ids: &[String]) -> Option<Vec<(String, String)>> {
    if thread_ids.is_empty() {
        return Some(Vec::new());
    }
    let placeholders = vec!["?"; thread_ids.len()].join(", ");
    let sql = format!(
        "SELECT thread_id, title
         FROM orchestration_v2_projection_threads
         WHERE deleted_at IS NULL AND thread_id IN ({placeholders})"
    );
    let mut statement = connection.prepare(&sql).ok()?;
    let rows = statement
        .query_map(params_from_iter(thread_ids), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;
    let mut titles = Vec::new();
    for row in rows {
        titles.push(row.ok()?);
    }
    Some(titles)
}

/// `(thread_id, title, project_id)`, same rules.
pub fn link_metadata(
    connection: &Connection,
    thread_ids: &[String],
) -> Option<Vec<(String, String, String)>> {
    if thread_ids.is_empty() {
        return Some(Vec::new());
    }
    let placeholders = vec!["?"; thread_ids.len()].join(", ");
    let sql = format!(
        "SELECT thread_id, title, project_id
         FROM orchestration_v2_projection_threads
         WHERE deleted_at IS NULL AND thread_id IN ({placeholders})"
    );
    let mut statement = connection.prepare(&sql).ok()?;
    let rows = statement
        .query_map(params_from_iter(thread_ids), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .ok()?;
    let mut metadata = Vec::new();
    for row in rows {
        metadata.push(row.ok()?);
    }
    Some(metadata)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                   thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
                   default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
                   active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                   archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL
                 );",
            )
            .expect("create thread table");
        connection
    }

    fn insert(
        connection: &Connection,
        thread_id: &str,
        title: &str,
        project_id: &str,
        archived_at: Option<&str>,
        deleted_at: Option<&str>,
    ) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_threads
                 (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                  active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, payload_json)
                 VALUES (?1, ?2, ?3, 'x', 'x', 'x', NULL, 'x', 'x', ?4, ?5, '{}')",
                rusqlite::params![thread_id, project_id, title, archived_at, deleted_at],
            )
            .expect("insert thread");
    }

    fn ids() -> Vec<String> {
        ["t-b", "t-a", "t-c", "t-d", "missing"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[test]
    fn titles_skip_deleted_and_missing_in_row_order() {
        let connection = connection();
        insert(&connection, "t-b", "Beta", "p1", None, None);
        insert(&connection, "t-a", "Alpha", "p2", None, None);
        insert(
            &connection,
            "t-c",
            "Gone",
            "p1",
            None,
            Some("2026-01-01T00:00:00Z"),
        );
        insert(
            &connection,
            "t-d",
            "Archived",
            "p1",
            Some("2026-01-01T00:00:00Z"),
            None,
        );

        assert_eq!(
            titles(&connection, &ids()),
            Some(vec![
                ("t-a".to_owned(), "Alpha".to_owned()),
                ("t-b".to_owned(), "Beta".to_owned()),
                ("t-d".to_owned(), "Archived".to_owned()),
            ])
        );
    }

    #[test]
    fn link_metadata_carries_the_project_id() {
        let connection = connection();
        insert(&connection, "t-b", "Beta", "p1", None, None);
        insert(&connection, "t-a", "Alpha", "p2", None, None);
        insert(
            &connection,
            "t-c",
            "Gone",
            "p1",
            None,
            Some("2026-01-01T00:00:00Z"),
        );
        insert(
            &connection,
            "t-d",
            "Archived",
            "p1",
            Some("2026-01-01T00:00:00Z"),
            None,
        );

        assert_eq!(
            link_metadata(&connection, &ids()),
            Some(vec![
                ("t-a".to_owned(), "Alpha".to_owned(), "p2".to_owned()),
                ("t-b".to_owned(), "Beta".to_owned(), "p1".to_owned()),
                ("t-d".to_owned(), "Archived".to_owned(), "p1".to_owned()),
            ])
        );
    }

    #[test]
    fn answers_keep_row_order() {
        let connection = connection();
        insert(&connection, "t-b", "Beta", "p1", None, None);
        insert(&connection, "t-a", "Alpha", "p2", None, None);
        let ids = ["t-b".to_owned(), "t-a".to_owned()];
        assert_eq!(
            titles_answer(&connection, &ids).map(|value| value.to_string()),
            Some(r#"{"t-a":"Alpha","t-b":"Beta"}"#.to_owned())
        );
        assert_eq!(
            link_metadata_answer(&connection, &ids).map(|value| value.to_string()),
            Some(
                r#"{"t-a":{"title":"Alpha","projectId":"p2"},"t-b":{"title":"Beta","projectId":"p1"}}"#
                    .to_owned()
            )
        );
        assert_eq!(titles_answer(&connection, &[]), Some(json!({})));
    }

    #[test]
    fn empty_ids_do_not_query() {
        let connection = connection();
        assert_eq!(titles(&connection, &[]), Some(Vec::new()));
        assert_eq!(link_metadata(&connection, &[]), Some(Vec::new()));
    }

    #[test]
    fn a_missing_table_returns_none() {
        let connection = connection();
        connection
            .execute_batch("DROP TABLE orchestration_v2_projection_threads;")
            .expect("drop thread table");
        assert_eq!(titles(&connection, &ids()), None);
        assert_eq!(link_metadata(&connection, &ids()), None);
    }
}
