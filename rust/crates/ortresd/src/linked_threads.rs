//! `issues.linkedThreads`, ported from `listLinkedIssueThreads` in
//! `apps/server/src/issue/linkedThreads.ts`.

use crate::methods::is_untrimmed;
use ortres_fs::collation::alone;
use ortres_shared::js_text::js_trim;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

/// Node's query, unchanged, so SQLite picks and orders the same rows.
const LINKED_THREADS_SQL: &str = r#"
  SELECT t.thread_id AS id, t.project_id AS "projectId", t.title,
    t.archived_at AS "archivedAt",
    (json_extract(t.payload_json, '$.settledAt') IS NOT NULL
      OR json_extract(t.payload_json, '$.settledOverride') IS 'settled') AS settled,
    json_extract(link.value, '$.tracker') AS tracker,
    json_extract(link.value, '$.host') AS host,
    json_extract(link.value, '$.scope') AS scope,
    json_extract(link.value, '$.key') AS key,
    t.updated_at AS "updatedAt"
  FROM orchestration_v2_projection_threads AS t
  JOIN json_each(t.payload_json, '$.issues') AS link
  WHERE t.deleted_at IS NULL
    AND CASE WHEN json_extract(link.value, '$.key') = ?1
      THEN json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1
      ELSE 0
    END
  ORDER BY "updatedAt" DESC, id ASC
"#;

/// `IssueTrackerKind` max length in packages/contracts/src/issue.ts.
const TRACKER_MAX_LENGTH: usize = 64;

/// `ThreadIssueKey` as Node would keep it unchanged. `host` and `scope` are
/// compared lowercased, and JavaScript and Rust lowercase some non-ASCII
/// letters differently, so those go to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty() && is_untrimmed(text))
    };
    let tracker = text("tracker").is_some_and(|tracker| {
        tracker.len() <= TRACKER_MAX_LENGTH
            && tracker.starts_with(|c: char| c.is_ascii_lowercase())
            && tracker
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    });
    tracker
        && text("host").is_some_and(|host| alone() || host.is_ascii())
        && text("scope").is_some_and(|scope| alone() || scope.is_ascii())
        && text("key").is_some()
}

pub(crate) fn text(value: &Sql) -> Option<&str> {
    match value {
        Sql::Text(text) => Some(text),
        _ => None,
    }
}

/// A `ThreadId` or `ProjectId` that decodes to itself.
fn entity_id(value: &Sql) -> Option<Value> {
    text(value)
        .filter(|id| !id.is_empty() && is_untrimmed(id))
        .map(|id| json!(id))
}

/// `threadIssueKeyOf`'s normalization for an ASCII host or scope; anything
/// else may normalize differently in JavaScript.
fn normalized(value: &str) -> Option<String> {
    if alone() {
        return Some(js_trim(value).to_lowercase());
    }
    value.is_ascii().then(|| value.trim().to_ascii_lowercase())
}

/// The `IssueLinkedThreadsResult` for a payload `is_valid_input` accepted.
/// `None` hands the request to Node: a failed read, or a row Node would fail on
/// or rewrite.
pub fn answer(connection: &Connection, payload: &Value) -> Option<Value> {
    let tracker = payload.get("tracker")?.as_str()?;
    let host = payload.get("host")?.as_str()?.to_ascii_lowercase();
    let scope = payload.get("scope")?.as_str()?.to_ascii_lowercase();
    let key = payload.get("key")?.as_str()?;
    let mut statement = connection.prepare(LINKED_THREADS_SQL).ok()?;
    let rows = statement
        .query_map([key], |row| {
            (0..9)
                .map(|index| row.get::<_, Sql>(index))
                .collect::<Result<Vec<_>, _>>()
        })
        .ok()?;
    let mut threads = Vec::new();
    for row in rows {
        let row = row.ok()?;
        let [
            id,
            project_id,
            title,
            archived_at,
            settled,
            row_tracker,
            row_host,
            row_scope,
            row_key,
        ] = row.as_slice()
        else {
            return None;
        };
        // Node normalizes every part before comparing, failing on any non-string.
        let (row_tracker, row_host, row_scope, row_key) = (
            text(row_tracker)?,
            normalized(text(row_host)?)?,
            normalized(text(row_scope)?)?,
            text(row_key)?,
        );
        if row_tracker != tracker || row_host != host || row_scope != scope || row_key != key {
            continue;
        }
        threads.push(thread_json(id, project_id, title, archived_at, settled)?);
    }
    Some(json!({ "threads": threads }))
}

/// One linked thread as the result schema decodes it, or `None` for a row
/// Node would fail to decode.
pub(crate) fn thread_json(
    id: &Sql,
    project_id: &Sql,
    title: &Sql,
    archived_at: &Sql,
    settled: &Sql,
) -> Option<Value> {
    let archived_at = match archived_at {
        Sql::Null => Value::Null,
        other => json!(text(other)?),
    };
    Some(json!({
        "id": entity_id(id)?,
        "projectId": entity_id(project_id)?,
        "title": text(title)?,
        "archivedAt": archived_at,
        "settled": matches!(settled, Sql::Integer(1)),
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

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
        updated_at: &str,
        archived_at: Option<&str>,
        deleted_at: Option<&str>,
        payload: Value,
    ) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_threads
                 (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                  active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, payload_json)
                 VALUES (?1, 'p-1', 'Title ' || ?1, 'x', 'x', 'x', NULL, 'x', ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    thread_id,
                    updated_at,
                    archived_at,
                    deleted_at,
                    payload.to_string()
                ],
            )
            .expect("insert thread");
    }

    fn link(host: &str, scope: &str, key: &str) -> Value {
        json!({ "tracker": "github", "host": host, "scope": scope, "key": key })
    }

    fn input() -> Value {
        link("github.com", "owner/repo", "42")
    }

    #[test]
    fn validates_like_thread_issue_key() {
        assert!(is_valid_input(&input()));
        let with = |key: &str, value: Value| {
            let mut payload = input();
            payload[key] = value;
            is_valid_input(&payload)
        };
        assert!(with("tracker", json!("jira-cloud2")));
        assert!(with("key", json!("ÄBC-1")));
        for (key, value) in [
            ("tracker", json!("GitHub")),
            ("tracker", json!("1hub")),
            ("tracker", json!(" github")),
            ("tracker", json!("a".repeat(TRACKER_MAX_LENGTH + 1))),
            ("host", json!("")),
            ("host", json!("GİTHUB.com")),
            ("scope", json!("owner/repo ")),
            ("key", json!("\u{feff}42")),
            ("key", json!(42)),
        ] {
            assert!(!with(key, value.clone()), "{key} {value}");
        }
        let mut missing = input();
        missing
            .as_object_mut()
            .map(|payload| payload.remove("scope"));
        assert!(!is_valid_input(&missing));
    }

    #[test]
    fn lists_matching_threads_most_recent_first() {
        let connection = connection();
        let issues = |links: Vec<Value>| json!({ "issues": links });
        insert(
            &connection,
            "t-old",
            "2026-01-01T00:00:00.000Z",
            None,
            None,
            issues(vec![link(" GitHub.COM ", "Owner/Repo", "42")]),
        );
        insert(
            &connection,
            "t-new",
            "2026-02-01T00:00:00.000Z",
            Some("2026-02-02T00:00:00.000Z"),
            None,
            json!({ "issues": [link("github.com", "owner/repo", "42")], "settledAt": "x" }),
        );
        insert(
            &connection,
            "t-same-b",
            "2026-01-15T00:00:00.000Z",
            None,
            None,
            json!({ "issues": [link("github.com", "owner/repo", "42")], "settledOverride": "settled" }),
        );
        insert(
            &connection,
            "t-same-a",
            "2026-01-15T00:00:00.000Z",
            None,
            None,
            json!({ "issues": [link("github.com", "owner/repo", "42")], "settledAt": null }),
        );
        insert(
            &connection,
            "t-deleted",
            "2026-03-01T00:00:00.000Z",
            None,
            Some("x"),
            issues(vec![link("github.com", "owner/repo", "42")]),
        );
        insert(
            &connection,
            "t-side",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            json!({ "issues": [link("github.com", "owner/repo", "42")], "lineage": { "sideChat": true } }),
        );
        insert(
            &connection,
            "t-other",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            issues(vec![
                link("github.com", "other/repo", "42"),
                link("github.com", "owner/repo", "43"),
            ]),
        );
        insert(
            &connection,
            "t-none",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            json!({}),
        );
        assert_eq!(
            answer(&connection, &input()).map(|value| value.to_string()),
            Some(
                concat!(
                    r#"{"threads":["#,
                    r#"{"id":"t-new","projectId":"p-1","title":"Title t-new","archivedAt":"2026-02-02T00:00:00.000Z","settled":true},"#,
                    r#"{"id":"t-same-a","projectId":"p-1","title":"Title t-same-a","archivedAt":null,"settled":false},"#,
                    r#"{"id":"t-same-b","projectId":"p-1","title":"Title t-same-b","archivedAt":null,"settled":true},"#,
                    r#"{"id":"t-old","projectId":"p-1","title":"Title t-old","archivedAt":null,"settled":false}"#,
                    "]}"
                )
                .to_owned()
            )
        );
        assert_eq!(
            answer(&connection, &link("github.com", "owner/repo", "7")),
            Some(json!({ "threads": [] }))
        );
    }

    #[test]
    fn hands_back_rows_node_would_fail_on_or_rewrite() {
        for (thread_id, payload) in [
            (
                " t-1",
                json!({ "issues": [link("github.com", "owner/repo", "42")] }),
            ),
            (
                "t-2",
                json!({ "issues": [link("gİthub.com", "owner/repo", "42")] }),
            ),
            (
                "t-3",
                json!({ "issues": [{ "tracker": "github", "scope": "owner/repo", "key": "42" }] }),
            ),
            (
                "t-4",
                json!({ "issues": [{ "tracker": "gitlab", "scope": "owner/repo", "key": "42" }] }),
            ),
        ] {
            let connection = connection();
            insert(&connection, thread_id, "x", None, None, payload);
            assert_eq!(answer(&connection, &input()), None, "{thread_id}");
        }
        let connection = connection();
        insert(
            &connection,
            " t-unmatched",
            "x",
            None,
            None,
            json!({ "issues": [link("github.com", "owner/repo", "41")] }),
        );
        assert_eq!(
            answer(&connection, &input()),
            Some(json!({ "threads": [] }))
        );
    }

    #[test]
    fn a_failed_read_hands_back() {
        let connection = connection();
        insert(&connection, "t-1", "x", None, None, json!({}));
        connection
            .execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json = 'not json'",
                [],
            )
            .expect("break payload");
        assert_eq!(answer(&connection, &input()), None);
    }
}
