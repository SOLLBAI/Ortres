#![allow(dead_code)]
//! `orchestration.getOlderSettledThreads` listing and its empty answers, ported from
//! `listOlderSettledThreads` in `apps/server/src/orchestration-v2/ProjectionStore.ts` and
//! `loadOlderSettledThreadsPage` in `apps/server/src/orchestration-v2/ShellStream.ts`.

use std::collections::HashMap;

use crate::methods::is_untrimmed;
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use rusqlite::Connection;
use rusqlite::params_from_iter;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

pub struct Query {
    pub settled_at: String,
    pub thread_id: Option<String>,
    pub project_ids: Option<Vec<String>>,
    pub limit: i64,
}

pub struct Listing {
    pub thread_ids: Vec<String>,
    /// `(project_id, count)`, only for `limit == 0`.
    pub counts: Vec<(String, i64)>,
}

pub(crate) fn entity_id(text: &str) -> Option<String> {
    (!text.is_empty() && is_untrimmed(text)).then(|| text.to_string())
}

/// The input, or `None` when anything is missing, of the wrong type, or would be rejected or
/// rewritten by the schema.
pub fn parse_input(payload: &Value) -> Option<Query> {
    let before = payload.get("before")?;
    let settled_at = before.get("settledAt")?.as_str()?.to_string();
    let thread_id = match before.get("threadId") {
        None => None,
        Some(value) => Some(entity_id(value.as_str()?)?),
    };
    let project_ids = match payload.get("projectIds") {
        None => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .map(|item| entity_id(item.as_str()?))
                .collect::<Option<Vec<_>>>()?,
        ),
        Some(_) => return None,
    };
    let limit = payload.get("limit")?.as_i64()?;
    if !(0..=50).contains(&limit) {
        return None;
    }
    Some(Query {
        settled_at,
        thread_id,
        project_ids,
        limit,
    })
}

const OLDER_CTE: &str = "\
SELECT t.thread_id, t.project_id,
  json_extract(t.payload_json, '$.settledAt') AS settled_at
FROM orchestration_v2_projection_threads t
WHERE t.deleted_at IS NULL
  AND t.archived_at IS NULL
  AND json_extract(t.payload_json, '$.lineage.relationshipToParent') IS NOT 'subagent'
  AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1
  AND json_extract(t.payload_json, '$.lineage.workflowStep') IS NOT 1
  AND NOT EXISTS (
    SELECT 1 FROM json_each(t.payload_json, '$.tags') tag
    WHERE tag.value = 'agents-team-session'
  )
  AND json_extract(t.payload_json, '$.settledOverride') = 'settled'
  AND json_extract(t.payload_json, '$.settledAt') IS NOT NULL";

/// `listOlderSettledThreads`. `None` when a query fails.
pub fn list(connection: &Connection, query: &Query) -> Option<Listing> {
    if let Some(project_ids) = &query.project_ids
        && project_ids.is_empty()
    {
        return Some(Listing {
            thread_ids: vec![],
            counts: vec![],
        });
    }
    let mut params: Vec<Sql> = Vec::new();
    let project_filter = match &query.project_ids {
        None => String::new(),
        Some(project_ids) => {
            params.extend(project_ids.iter().map(|id| Sql::Text(id.clone())));
            let placeholders = vec!["?"; project_ids.len()].join(", ");
            format!(" AND t.project_id IN ({placeholders})")
        }
    };
    let (below_cursor, cursor_params): (&str, Vec<Sql>) = match &query.thread_id {
        None => (
            "older.settled_at < ?",
            vec![Sql::Text(query.settled_at.clone())],
        ),
        Some(thread_id) => (
            "(older.settled_at < ?\n              OR (older.settled_at = ? AND older.thread_id > ?))",
            vec![
                Sql::Text(query.settled_at.clone()),
                Sql::Text(query.settled_at.clone()),
                Sql::Text(thread_id.clone()),
            ],
        ),
    };
    params.extend(cursor_params);
    let cte = format!("WITH older AS ({OLDER_CTE}{project_filter})");
    if query.limit == 0 {
        let sql = format!(
            "{cte}\nSELECT older.project_id, COUNT(*) AS count FROM older\nWHERE {below_cursor}\nGROUP BY older.project_id"
        );
        let mut statement = connection.prepare(&sql).ok()?;
        let rows = statement
            .query_map(params_from_iter(params), |row| {
                Ok((row.get::<_, Sql>(0).ok(), row.get::<_, Sql>(1).ok()))
            })
            .ok()?;
        let mut counts = Vec::new();
        for row in rows {
            let (project_id, count) = row.ok()?;
            let project_id = match project_id? {
                Sql::Text(text) => text,
                _ => return None,
            };
            let count = match count? {
                Sql::Integer(count) => count,
                _ => return None,
            };
            counts.push((project_id, count));
        }
        Some(Listing {
            thread_ids: vec![],
            counts,
        })
    } else {
        params.push(Sql::Integer(query.limit));
        let sql = format!(
            "{cte}\nSELECT older.thread_id FROM older\nWHERE {below_cursor}\nORDER BY older.settled_at DESC, older.thread_id ASC\nLIMIT ?"
        );
        let mut statement = connection.prepare(&sql).ok()?;
        let rows = statement
            .query_map(params_from_iter(params), |row| row.get::<_, Sql>(0))
            .ok()?;
        let mut thread_ids = Vec::new();
        for row in rows {
            match row.ok()? {
                Sql::Text(text) => thread_ids.push(text),
                _ => return None,
            }
        }
        Some(Listing {
            thread_ids,
            counts: vec![],
        })
    }
}

/// `latestApplicationSequence`. `None` when the query fails.
pub fn latest_application_sequence(connection: &Connection) -> Option<i64> {
    let sequence: Option<i64> = connection
        .query_row(
            "SELECT MAX(sequence) AS sequence\n    FROM orchestration_events INDEXED BY idx_orchestration_events_application_high_water\n    WHERE aggregate_kind = 'project'\n      OR (application_event_version = 2 AND aggregate_kind = 'thread')",
            [],
            |row| row.get(0),
        )
        .ok()?;
    Some(sequence.unwrap_or(0))
}

/// A loaded page: `snapshotSequence` and the shells of the listed threads, in listed order.
pub struct Page {
    pub snapshot_sequence: i64,
    pub threads: Vec<Value>,
}

const PAGE_SAVEPOINT: &str = "ortres_older_settled_page";

/// `loadOlderSettledThreadsPage` for an already listed page: in one read, the active shells of
/// `thread_ids` (`readShellSnapshot({ location: "active", threadIds })`, skipped when there are
/// none) and `latestApplicationSequence`; then the shells in `thread_ids` order. `None` when a
/// read fails or a stored payload does not decode, where Node fails too.
pub fn load_page(connection: &Connection, thread_ids: &[String]) -> Option<Page> {
    connection
        .execute_batch(&format!("SAVEPOINT {PAGE_SAVEPOINT}"))
        .ok()?;
    let read = || -> Option<Page> {
        let threads = if thread_ids.is_empty() {
            Vec::new()
        } else {
            let snapshot = get_shell_snapshot(
                connection,
                &ShellRowOptions {
                    location: Some(ShellLocation::Active),
                    thread_ids: Some(thread_ids.to_vec()),
                    ..ShellRowOptions::default()
                },
            )?;
            let Value::Object(mut snapshot) = snapshot else {
                return None;
            };
            let Some(Value::Array(threads)) = snapshot.remove("threads") else {
                return None;
            };
            threads
        };
        let snapshot_sequence = latest_application_sequence(connection)?;
        Some(Page {
            snapshot_sequence,
            threads,
        })
    };
    let page = read();
    let released = connection
        .execute_batch(&format!("RELEASE {PAGE_SAVEPOINT}"))
        .is_ok();
    let mut page = page.filter(|_| released)?;
    let order: HashMap<&str, usize> = thread_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();
    let position = |shell: &Value| {
        shell
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| order.get(id).copied())
    };
    // Every shell is one of the listed threads; anything else would sort as Node's NaN does.
    if page.threads.iter().any(|shell| position(shell).is_none()) {
        return None;
    }
    page.threads.sort_by_key(|shell| position(shell));
    Some(page)
}

/// The whole `orchestration.getOlderSettledThreads` result. `None` when a read fails or a
/// stored payload does not decode.
pub fn answer(connection: &Connection, query: &Query) -> Option<Value> {
    let listing = list(connection, query)?;
    let page = load_page(connection, &listing.thread_ids)?;
    let counts: Vec<Value> = listing
        .counts
        .iter()
        .map(|(project_id, count)| json!({ "projectId": project_id, "count": count }))
        .collect();
    Some(json!({
        "snapshotSequence": page.snapshot_sequence,
        "threads": page.threads,
        "counts": counts,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn settled(at: &str) -> String {
        format!(r#"{{"settledOverride":"settled","settledAt":"{at}","lineage":{{}}}}"#)
    }

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                   thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
                   default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
                   active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                   archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
                 CREATE TABLE orchestration_events (
                   sequence INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT NOT NULL UNIQUE, aggregate_kind TEXT NOT NULL,
                   stream_id TEXT NOT NULL, stream_version INTEGER NOT NULL, event_type TEXT NOT NULL, occurred_at TEXT NOT NULL,
                   command_id TEXT, causation_event_id TEXT, correlation_id TEXT, actor_kind TEXT NOT NULL,
                   payload_json TEXT NOT NULL, metadata_json TEXT NOT NULL, application_event_version INTEGER NOT NULL DEFAULT 1);
                 CREATE INDEX idx_orchestration_events_application_high_water
                     ON orchestration_events(sequence)
                     WHERE aggregate_kind = 'project'
                       OR (application_event_version = 2 AND aggregate_kind = 'thread');",
            )
            .expect("create tables");
        let day = "2026-01-02T00:00:00.000Z";
        let threads = [
            ("a1", "p1", None, settled("2026-01-05T00:00:00.000Z")),
            ("a2", "p1", None, settled("2026-01-03T00:00:00.000Z")),
            ("a3", "p2", None, settled("2026-01-03T00:00:00.000Z")),
            (
                "a4",
                "p1",
                None,
                r#"{"settledOverride":"active","settledAt":"2026-01-02T00:00:00.000Z","lineage":{}}"#
                    .to_string(),
            ),
            (
                "a5",
                "p2",
                None,
                format!(
                    r#"{{"settledOverride":"settled","settledAt":"{day}","lineage":{{"relationshipToParent":"subagent"}}}}"#
                ),
            ),
            (
                "a6",
                "p1",
                None,
                format!(
                    r#"{{"settledOverride":"settled","settledAt":"{day}","lineage":{{}},"tags":["agents-team-session"]}}"#
                ),
            ),
            ("a7", "p1", Some("2026-01-09T00:00:00.000Z"), settled(day)),
            (
                "a8",
                "p2",
                None,
                format!(
                    r#"{{"settledOverride":"settled","settledAt":"{day}","lineage":{{"sideChat":true}}}}"#
                ),
            ),
            ("a9", "p1", None, settled("2026-01-01T00:00:00.000Z")),
            (
                "a10",
                "p2",
                None,
                format!(
                    r#"{{"settledOverride":"settled","settledAt":"{day}","lineage":{{"workflowStep":true}}}}"#
                ),
            ),
            (
                "a11",
                "p2",
                None,
                r#"{"settledOverride":"settled","lineage":{}}"#.to_string(),
            ),
        ];
        for (id, project_id, archived_at, payload) in threads {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_threads
                     (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                      active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, payload_json)
                     VALUES (?1, ?2, ?1, 'x', 'x', 'x', NULL, 'x', 'x', ?3, NULL, ?4)",
                    rusqlite::params![id, project_id, archived_at, payload],
                )
                .expect("insert thread");
        }
        connection
            .execute_batch(
                "INSERT INTO orchestration_events
                 (sequence, event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json, application_event_version)
                 VALUES
                   (1, 'e1', 'project', 's', 0, 'e', 'x', 'x', '{}', '{}', 1),
                   (2, 'e2', 'thread', 's', 0, 'e', 'x', 'x', '{}', '{}', 2),
                   (3, 'e3', 'thread', 's', 0, 'e', 'x', 'x', '{}', '{}', 1);",
            )
            .expect("insert events");
        connection
    }

    fn query(
        settled_at: &str,
        thread_id: Option<&str>,
        project_ids: Option<Vec<&str>>,
        limit: i64,
    ) -> Query {
        Query {
            settled_at: settled_at.to_string(),
            thread_id: thread_id.map(str::to_string),
            project_ids: project_ids.map(|ids| ids.into_iter().map(str::to_string).collect()),
            limit,
        }
    }

    #[test]
    fn lists_a_page_below_the_cursor() {
        let connection = connection();
        let listing = list(
            &connection,
            &query("2026-01-04T00:00:00.000Z", None, None, 10),
        )
        .expect("list page");
        assert_eq!(listing.thread_ids, ["a2", "a3", "a9"]);
        assert_eq!(listing.counts, Vec::<(String, i64)>::new());

        let listing = list(
            &connection,
            &query("2026-01-03T00:00:00.000Z", Some("a2"), None, 10),
        )
        .expect("list page after cursor id");
        assert_eq!(listing.thread_ids, ["a3", "a9"]);

        let listing = list(
            &connection,
            &query("2026-01-06T00:00:00.000Z", None, Some(vec!["p2"]), 10),
        )
        .expect("list filtered page");
        assert_eq!(listing.thread_ids, ["a3"]);

        let listing = list(
            &connection,
            &query("2026-01-06T00:00:00.000Z", None, None, 2),
        )
        .expect("list short page");
        assert_eq!(listing.thread_ids, ["a1", "a2"]);
    }

    #[test]
    fn counts_per_project_for_limit_zero() {
        let connection = connection();
        let listing = list(
            &connection,
            &query("2026-01-06T00:00:00.000Z", None, None, 0),
        )
        .expect("list counts");
        assert_eq!(listing.thread_ids, Vec::<String>::new());
        assert_eq!(
            listing.counts,
            [("p1".to_string(), 3), ("p2".to_string(), 1)]
        );
    }

    #[test]
    fn latest_sequence_reads_the_high_water_mark() {
        let connection = connection();
        assert_eq!(latest_application_sequence(&connection), Some(2));
        connection
            .execute("DELETE FROM orchestration_events", [])
            .expect("clear events");
        assert_eq!(latest_application_sequence(&connection), Some(0));
    }

    #[test]
    fn answers_pages_and_hands_back_failed_shell_reads() {
        let connection = connection();
        assert_eq!(
            answer(
                &connection,
                &query("2026-01-06T00:00:00.000Z", None, None, 0)
            ),
            Some(json!({
                "snapshotSequence": 2,
                "threads": [],
                "counts": [
                    { "projectId": "p1", "count": 3 },
                    { "projectId": "p2", "count": 1 },
                ],
            }))
        );
        assert_eq!(
            answer(
                &connection,
                &query("2025-01-01T00:00:00.000Z", None, None, 10)
            ),
            Some(json!({ "snapshotSequence": 2, "threads": [], "counts": [] }))
        );
        assert_eq!(
            answer(
                &connection,
                &query("2026-01-04T00:00:00.000Z", None, None, 10)
            ),
            // This database has no shell tables, so the shell read fails and Node answers.
            None
        );
    }

    #[test]
    fn an_empty_project_filter_lists_nothing_without_a_query() {
        let connection = connection();
        for limit in [10, 0] {
            let listing = list(
                &connection,
                &query("2026-01-06T00:00:00.000Z", None, Some(vec![]), limit),
            )
            .expect("list with empty project filter");
            assert_eq!(listing.thread_ids, Vec::<String>::new());
            assert_eq!(listing.counts, Vec::<(String, i64)>::new());
        }
        assert_eq!(
            answer(
                &connection,
                &query("2026-01-06T00:00:00.000Z", None, Some(vec![]), 0)
            ),
            Some(json!({ "snapshotSequence": 2, "threads": [], "counts": [] }))
        );
    }

    #[test]
    fn parses_inputs_like_the_schema() {
        let parsed = parse_input(&json!({
            "before": { "settledAt": "2026-01-04T00:00:00.000Z" },
            "limit": 10,
        }))
        .expect("parse minimal input");
        assert_eq!(parsed.settled_at, "2026-01-04T00:00:00.000Z");
        assert_eq!(parsed.thread_id, None);
        assert_eq!(parsed.project_ids, None);
        assert_eq!(parsed.limit, 10);

        for payload in [
            json!({ "before": { "settledAt": "2026-01-04T00:00:00.000Z" }, "limit": 51 }),
            json!({ "before": { "settledAt": "2026-01-04T00:00:00.000Z" }, "limit": -1 }),
            json!({ "before": { "settledAt": "2026-01-04T00:00:00.000Z" }, "limit": 1.5 }),
            json!({ "before": { "settledAt": "2026-01-04T00:00:00.000Z" } }),
            json!({
                "before": { "settledAt": "2026-01-04T00:00:00.000Z", "threadId": " a2" },
                "limit": 10,
            }),
            json!({
                "before": { "settledAt": "2026-01-04T00:00:00.000Z" },
                "projectIds": ["p1", ""],
                "limit": 10,
            }),
        ] {
            assert!(parse_input(&payload).is_none(), "{payload}");
        }
    }

    #[test]
    fn a_failed_sequence_read_hands_back() {
        let connection = connection();
        connection
            .execute("DROP TABLE orchestration_events", [])
            .expect("drop events");
        assert_eq!(
            answer(
                &connection,
                &query("2026-01-06T00:00:00.000Z", None, None, 0)
            ),
            None
        );
    }
}
