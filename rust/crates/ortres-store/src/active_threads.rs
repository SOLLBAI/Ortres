#![allow(dead_code)]

use rusqlite::{Connection, Row};

use crate::node_text::NodeText;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lineage {
    pub parent_thread_id: Option<String>,
    /// `Some("fork")`, `Some("subagent")` or `None`.
    pub relationship_to_parent: Option<String>,
    pub root_thread_id: String,
    /// `None` when the column is NULL (the key is absent in Node); else `Some(column == 1)`.
    pub side_chat: Option<bool>,
    /// `true` only when the column is 1.
    pub workflow_step: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatedFrom {
    pub environment_id: String,
    pub thread_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveThread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub lineage: Lineage,
    pub delegated_from: Option<DelegatedFrom>,
    /// `Some("settled")`, `Some("active")` or `None`.
    pub settled_override: Option<String>,
    pub settled_at: Option<String>,
    pub snoozed_until: Option<String>,
    pub updated_at: String,
}

/// `shellIndexLineage`. O10 calls this too, so keep it `pub` with this signature.
pub fn lineage(
    relationship_to_parent: Option<&str>,
    parent_thread_id: Option<String>,
    root_thread_id: String,
    side_chat: Option<i64>,
    workflow_step: Option<i64>,
) -> Lineage {
    Lineage {
        parent_thread_id,
        relationship_to_parent: relationship_to_parent
            .filter(|relationship| *relationship == "fork" || *relationship == "subagent")
            .map(str::to_owned),
        root_thread_id,
        side_chat: side_chat.map(|value| value == 1),
        workflow_step: workflow_step == Some(1),
    }
}

const LIST_ACTIVE_THREADS_SQL: &str = r#"
        SELECT
          t.thread_id,
          t.project_id,
          t.title,
          t.updated_at,
          json_extract(t.payload_json, '$.lineage.relationshipToParent') AS relationship_to_parent,
          json_extract(t.payload_json, '$.lineage.parentThreadId') AS parent_thread_id,
          json_extract(t.payload_json, '$.lineage.rootThreadId') AS root_thread_id,
          json_extract(t.payload_json, '$.lineage.sideChat') AS side_chat,
          json_extract(t.payload_json, '$.lineage.workflowStep') AS workflow_step,
          json_extract(t.payload_json, '$.delegatedFrom.environmentId') AS delegated_from_environment_id,
          json_extract(t.payload_json, '$.delegatedFrom.threadId') AS delegated_from_thread_id,
          json_extract(t.payload_json, '$.delegatedFrom.title') AS delegated_from_title,
          json_extract(t.payload_json, '$.settledOverride') AS settled_override,
          json_extract(t.payload_json, '$.settledAt') AS settled_at,
          json_extract(t.payload_json, '$.snoozedUntil') AS snoozed_until
        FROM orchestration_v2_projection_threads t
        WHERE t.deleted_at IS NULL
          AND t.archived_at IS NULL"#;

fn read_row(row: &Row<'_>) -> Option<ActiveThread> {
    let id = row.get::<_, Option<String>>(0).ok()??;
    let project_id = row.get::<_, Option<String>>(1).ok()??;
    let title = row.get::<_, Option<String>>(2).ok()??;
    let updated_at = row.get::<_, Option<String>>(3).ok()??;
    let relationship_to_parent = row.get::<_, Option<String>>(4).ok()?;
    let parent_thread_id = row.get::<_, Option<String>>(5).ok()?;
    let root_thread_id = row.get::<_, Option<String>>(6).ok()??;
    let side_chat = row.get::<_, Option<i64>>(7).ok()?;
    let workflow_step = row.get::<_, Option<i64>>(8).ok()?;
    let delegated_from_environment_id = row.get::<_, Option<String>>(9).ok()?;
    let delegated_from_thread_id = row.get::<_, Option<String>>(10).ok()?;
    let delegated_from_title = row.get::<_, Option<NodeText>>(11).ok()?;
    let settled_override = row.get::<_, Option<String>>(12).ok()?;
    let settled_at = row.get::<_, Option<String>>(13).ok()?;
    let snoozed_until = row.get::<_, Option<String>>(14).ok()?;

    let delegated_from = match (delegated_from_environment_id, delegated_from_thread_id) {
        (Some(environment_id), Some(thread_id)) => Some(DelegatedFrom {
            environment_id,
            thread_id,
            title: delegated_from_title.map(|text| text.0).unwrap_or_default(),
        }),
        _ => None,
    };
    let settled_override = match settled_override.as_deref() {
        Some("settled") => Some("settled".to_owned()),
        Some("active") => Some("active".to_owned()),
        _ => None,
    };
    Some(ActiveThread {
        id,
        project_id,
        title,
        lineage: lineage(
            relationship_to_parent.as_deref(),
            parent_thread_id,
            root_thread_id,
            side_chat,
            workflow_step,
        ),
        delegated_from,
        settled_override,
        settled_at,
        snoozed_until,
        updated_at,
    })
}

/// `listActiveThreads(projectId)`. `None` when the query fails or a row cannot be read.
pub fn list(connection: &Connection, project_id: Option<&str>) -> Option<Vec<ActiveThread>> {
    let sql = match project_id {
        Some(_) => format!("{LIST_ACTIVE_THREADS_SQL} AND t.project_id = ?"),
        None => LIST_ACTIVE_THREADS_SQL.to_owned(),
    };
    let mut statement = connection.prepare(&sql).ok()?;
    let rows = match project_id {
        Some(project_id) => statement.query([project_id]),
        None => statement.query([]),
    };
    let mut rows = rows.ok()?;
    let mut threads = Vec::new();
    loop {
        match rows.next() {
            Ok(Some(row)) => threads.push(read_row(row)?),
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    Some(threads)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use rusqlite::params;
    use serde_json::{Value, json};

    use super::*;

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                  thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
                  default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
                  active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                  archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT)",
            )
            .unwrap();
        insert(
            &connection,
            "s1",
            "p1",
            "One",
            "2026-01-01T00:00:03.000Z",
            None,
            None,
            json!({
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": "s1"
                },
                "settledOverride": "settled",
                "settledAt": "2026-01-02T00:00:00.000Z"
            }),
        );
        insert(
            &connection,
            "s2",
            "p1",
            "Two",
            "2026-01-01T00:00:01.000Z",
            None,
            None,
            json!({
                "lineage": {
                    "parentThreadId": "s1",
                    "relationshipToParent": "subagent",
                    "rootThreadId": "s1",
                    "sideChat": false
                },
                "snoozedUntil": "2026-02-01T00:00:00.000Z",
                "delegatedFrom": {
                    "environmentId": "env-9",
                    "threadId": "rt-1",
                    "title": "Remote"
                }
            }),
        );
        insert(
            &connection,
            "s3",
            "p2",
            "Three",
            "2026-01-01T00:00:02.000Z",
            None,
            None,
            json!({
                "lineage": {
                    "parentThreadId": "s1",
                    "relationshipToParent": "fork",
                    "rootThreadId": "s1",
                    "sideChat": true,
                    "workflowStep": true
                },
                "settledOverride": "weird"
            }),
        );
        insert(
            &connection,
            "s4",
            "p1",
            "Arch",
            "2026-01-01T00:00:04.000Z",
            Some("2026-01-05T00:00:00.000Z"),
            None,
            json!({"lineage": {"rootThreadId": "s4"}}),
        );
        insert(
            &connection,
            "s5",
            "p1",
            "Del",
            "2026-01-01T00:00:05.000Z",
            None,
            Some("2026-01-05T00:00:00.000Z"),
            json!({"lineage": {"rootThreadId": "s5"}}),
        );
        insert(
            &connection,
            "s6",
            "p2",
            "Six",
            "2026-01-01T00:00:06.000Z",
            None,
            None,
            json!({
                "lineage": {"rootThreadId": "s6", "relationshipToParent": "other"},
                "delegatedFrom": {"environmentId": "env-9", "threadId": "rt-2"}
            }),
        );
        connection
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        connection: &Connection,
        thread_id: &str,
        project_id: &str,
        title: &str,
        updated_at: &str,
        archived_at: Option<&str>,
        deleted_at: Option<&str>,
        payload: Value,
    ) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_threads
                 (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                  created_at, updated_at, archived_at, deleted_at, payload_json)
                 VALUES (?1, ?2, ?3, 'x', 'x', 'x', 'x', ?4, ?5, ?6, ?7)",
                params![
                    thread_id,
                    project_id,
                    title,
                    updated_at,
                    archived_at,
                    deleted_at,
                    payload.to_string()
                ],
            )
            .unwrap();
    }

    fn ids(threads: &[ActiveThread]) -> Vec<&str> {
        threads.iter().map(|thread| thread.id.as_str()).collect()
    }

    #[test]
    fn lists_active_threads_in_sqlite_order() {
        let connection = fixture();
        let threads = list(&connection, None).expect("query succeeds");
        assert_eq!(ids(&threads), ["s1", "s2", "s3", "s6"]);
        assert_eq!(
            threads[0],
            ActiveThread {
                id: "s1".to_owned(),
                project_id: "p1".to_owned(),
                title: "One".to_owned(),
                lineage: Lineage {
                    parent_thread_id: None,
                    relationship_to_parent: None,
                    root_thread_id: "s1".to_owned(),
                    side_chat: None,
                    workflow_step: false,
                },
                delegated_from: None,
                settled_override: Some("settled".to_owned()),
                settled_at: Some("2026-01-02T00:00:00.000Z".to_owned()),
                snoozed_until: None,
                updated_at: "2026-01-01T00:00:03.000Z".to_owned(),
            }
        );
        assert_eq!(
            threads[1].lineage,
            Lineage {
                parent_thread_id: Some("s1".to_owned()),
                relationship_to_parent: Some("subagent".to_owned()),
                root_thread_id: "s1".to_owned(),
                side_chat: Some(false),
                workflow_step: false,
            }
        );
        assert_eq!(
            threads[1].delegated_from,
            Some(DelegatedFrom {
                environment_id: "env-9".to_owned(),
                thread_id: "rt-1".to_owned(),
                title: "Remote".to_owned(),
            })
        );
        assert_eq!(
            threads[1].snoozed_until.as_deref(),
            Some("2026-02-01T00:00:00.000Z")
        );
        assert_eq!(threads[1].settled_override, None);
        assert_eq!(
            threads[2].lineage,
            Lineage {
                parent_thread_id: Some("s1".to_owned()),
                relationship_to_parent: Some("fork".to_owned()),
                root_thread_id: "s1".to_owned(),
                side_chat: Some(true),
                workflow_step: true,
            }
        );
        assert_eq!(threads[2].settled_override, None);
        assert_eq!(threads[3].lineage.relationship_to_parent, None);
        assert_eq!(
            threads[3].delegated_from,
            Some(DelegatedFrom {
                environment_id: "env-9".to_owned(),
                thread_id: "rt-2".to_owned(),
                title: String::new(),
            })
        );
    }

    #[test]
    fn filters_by_project() {
        let connection = fixture();
        let threads = list(&connection, Some("p2")).expect("query succeeds");
        assert_eq!(ids(&threads), ["s3", "s6"]);
    }

    #[test]
    fn maps_lineage_columns_to_options() {
        let result = lineage(Some("subagent"), None, "r".to_owned(), Some(0), Some(0));
        assert_eq!(
            result,
            Lineage {
                parent_thread_id: None,
                relationship_to_parent: Some("subagent".to_owned()),
                root_thread_id: "r".to_owned(),
                side_chat: Some(false),
                workflow_step: false,
            }
        );
    }

    #[test]
    fn returns_none_when_a_row_cannot_be_read() {
        let connection = fixture();
        connection
            .execute(
                "UPDATE orchestration_v2_projection_threads
                 SET payload_json = '{\"lineage\":{}}'
                 WHERE thread_id = 's1'",
                [],
            )
            .unwrap();
        assert_eq!(list(&connection, None), None);
    }

    /// SQLite unescapes half an emoji to three bytes, and Node reads U+FFFD for each.
    #[test]
    fn a_title_with_half_an_emoji_does_not_fail_the_list() {
        let connection = fixture();
        connection
            .execute_batch(
                r"UPDATE orchestration_v2_projection_threads
                  SET payload_json = replace(payload_json, 'Remote', 'cut \ud83d')",
            )
            .unwrap();
        let threads = list(&connection, None).unwrap();
        assert_eq!(ids(&threads), ["s1", "s2", "s3", "s6"]);
        let delegated_from = threads[1].delegated_from.as_ref().unwrap();
        assert_eq!(delegated_from.title, "cut \u{fffd}\u{fffd}\u{fffd}");
    }
}
