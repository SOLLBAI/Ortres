//! Small counting reads over the orchestration projection store, ported from
//! `apps/server/src/orchestration-v2/ProjectionStore.ts`.

use rusqlite::Connection;

fn count_query(connection: &Connection, sql: &str, thread_id: Option<&str>) -> Option<i64> {
    match thread_id {
        Some(thread_id) => connection
            .query_row(sql, rusqlite::params![thread_id], |row| row.get(0))
            .ok(),
        None => connection.query_row(sql, [], |row| row.get(0)).ok(),
    }
}

fn max_query(connection: &Connection, sql: &str, thread_id: Option<&str>) -> Option<Option<i64>> {
    match thread_id {
        Some(thread_id) => connection
            .query_row(sql, rusqlite::params![thread_id], |row| row.get(0))
            .ok(),
        None => connection.query_row(sql, [], |row| row.get(0)).ok(),
    }
}

pub fn count_threads(connection: &Connection) -> Option<i64> {
    count_query(
        connection,
        "SELECT COUNT(*) AS count FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL",
        None,
    )
}

pub fn message_count(connection: &Connection, thread_id: &str) -> Option<i64> {
    count_query(
        connection,
        "SELECT COUNT(*) AS count FROM orchestration_v2_projection_messages WHERE thread_id = ?",
        Some(thread_id),
    )
}

pub fn run_count(connection: &Connection, thread_id: &str) -> Option<i64> {
    count_query(
        connection,
        "SELECT COUNT(*) AS count FROM orchestration_v2_projection_runs WHERE thread_id = ?",
        Some(thread_id),
    )
}

pub fn subagent_count(connection: &Connection, thread_id: &str) -> Option<i64> {
    count_query(
        connection,
        "SELECT COUNT(*) AS count FROM orchestration_v2_projection_subagents WHERE thread_id = ?",
        Some(thread_id),
    )
}

pub fn next_turn_item_ordinal(connection: &Connection, thread_id: &str) -> Option<i64> {
    let ordinal = max_query(
        connection,
        "SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id = ?",
        Some(thread_id),
    )?;
    ordinal.unwrap_or(0).checked_add(1)
}

pub fn shell_snapshot_sequence(connection: &Connection) -> Option<i64> {
    let sequence = max_query(
        connection,
        "SELECT MAX(sequence) AS snapshot_sequence FROM orchestration_events WHERE application_event_version = 2 AND aggregate_kind = 'thread'",
        None,
    )?;
    Some(sequence.unwrap_or(0))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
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
                   archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
                 CREATE TABLE orchestration_v2_projection_messages (
                   message_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT, role TEXT NOT NULL,
                   streaming INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL,
                   search_text TEXT);
                 CREATE TABLE orchestration_v2_projection_runs (
                   run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL,
                   provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT,
                   payload_json TEXT NOT NULL, provider_instance_id TEXT);
                 CREATE TABLE orchestration_v2_projection_subagents (
                   subagent_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, parent_node_id TEXT NOT NULL,
                   provider TEXT NOT NULL, provider_thread_id TEXT, child_thread_id TEXT, origin TEXT NOT NULL,
                   status TEXT NOT NULL, started_at TEXT, completed_at TEXT, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL,
                   driver TEXT, provider_instance_id TEXT, completion_delivery_state TEXT);
                 CREATE TABLE orchestration_v2_projection_turn_items (
                   turn_item_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT, provider_thread_id TEXT,
                   provider_turn_id TEXT, parent_item_id TEXT, ordinal INTEGER NOT NULL, type TEXT NOT NULL, status TEXT NOT NULL,
                   updated_at TEXT NOT NULL, payload_json TEXT NOT NULL, inline_work_output INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE orchestration_events (
                   sequence INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT NOT NULL UNIQUE, aggregate_kind TEXT NOT NULL,
                   stream_id TEXT NOT NULL, stream_version INTEGER NOT NULL, event_type TEXT NOT NULL, occurred_at TEXT NOT NULL,
                   command_id TEXT, causation_event_id TEXT, correlation_id TEXT, actor_kind TEXT NOT NULL,
                   payload_json TEXT NOT NULL, metadata_json TEXT NOT NULL, application_event_version INTEGER NOT NULL DEFAULT 1);",
            )
            .expect("create tables");
        for (id, deleted_at) in [
            ("t1", None),
            ("t2", None),
            ("t3", Some("2026-01-01T00:00:00.000Z")),
        ] {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_threads
                     (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                      created_at, updated_at, deleted_at, payload_json)
                     VALUES (?1, 'p', ?1, 'x', 'x', 'x', 'x', 'x', ?2, '{}')",
                    rusqlite::params![id, deleted_at],
                )
                .expect("insert thread");
        }
        for (id, thread_id) in [("m1", "t1"), ("m2", "t1"), ("m3", "t1"), ("m4", "t2")] {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_messages
                     (message_id, thread_id, role, streaming, created_at, updated_at, payload_json)
                     VALUES (?1, ?2, 'x', 0, 'x', 'x', '{}')",
                    rusqlite::params![id, thread_id],
                )
                .expect("insert message");
        }
        for (id, ordinal) in [("r1", 1), ("r2", 2)] {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_runs
                     (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
                     VALUES (?1, 't1', ?2, 'x', 'x', 'x', '{}')",
                    rusqlite::params![id, ordinal],
                )
                .expect("insert run");
        }
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_subagents
                 (subagent_id, thread_id, parent_node_id, provider, origin, status, updated_at, payload_json)
                 VALUES ('s1', 't1', 'x', 'x', 'x', 'x', 'x', '{}')",
                [],
            )
            .expect("insert subagent");
        for (id, ordinal) in [("ti1", 3), ("ti2", 7), ("ti3", 5)] {
            connection
                .execute(
                    "INSERT INTO orchestration_v2_projection_turn_items
                     (turn_item_id, thread_id, ordinal, type, status, updated_at, payload_json)
                     VALUES (?1, 't1', ?2, 'x', 'x', 'x', '{}')",
                    rusqlite::params![id, ordinal],
                )
                .expect("insert turn item");
        }
        connection
            .execute_batch(
                "INSERT INTO orchestration_events
                 (sequence, event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json, application_event_version)
                 VALUES
                   (4, 'e4', 'thread', 's', 0, 'e', 'x', 'x', '{}', '{}', 2),
                   (9, 'e9', 'thread', 's', 0, 'e', 'x', 'x', '{}', '{}', 1),
                   (11, 'e11', 'project', 's', 0, 'e', 'x', 'x', '{}', '{}', 2);",
            )
            .expect("insert events");
        connection
    }

    #[test]
    fn counts_threads_messages_runs_and_subagents() {
        let connection = connection();
        assert_eq!(count_threads(&connection), Some(2));
        assert_eq!(message_count(&connection, "t1"), Some(3));
        assert_eq!(message_count(&connection, "t2"), Some(1));
        assert_eq!(message_count(&connection, "none"), Some(0));
        assert_eq!(run_count(&connection, "t1"), Some(2));
        assert_eq!(subagent_count(&connection, "t1"), Some(1));
        assert_eq!(subagent_count(&connection, "t2"), Some(0));
    }

    #[test]
    fn next_turn_item_ordinal_is_one_past_the_max() {
        let connection = connection();
        assert_eq!(next_turn_item_ordinal(&connection, "t1"), Some(8));
        assert_eq!(next_turn_item_ordinal(&connection, "t2"), Some(1));
    }

    #[test]
    fn shell_snapshot_sequence_reads_thread_version_two_only() {
        let connection = connection();
        assert_eq!(shell_snapshot_sequence(&connection), Some(4));
        connection
            .execute("DELETE FROM orchestration_events", [])
            .expect("clear events");
        assert_eq!(shell_snapshot_sequence(&connection), Some(0));
    }

    #[test]
    fn a_failed_read_hands_back() {
        let connection = connection();
        connection
            .execute("DROP TABLE orchestration_v2_projection_runs", [])
            .expect("drop runs");
        assert_eq!(run_count(&connection, "t1"), None);
    }
}
