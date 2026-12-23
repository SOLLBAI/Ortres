#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Runs the migrations on an in-memory database for the tests in 001 to 065, and replays the event
//! log as `ProjectionReplay` does.

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value};

use super::{RunMigrationsOptions, run_migration_module, run_migrations};
use crate::orchestration_event_store::{AgentEventFilter, read_agent_events_page};
use crate::projection_apply::ProjectionWriter;
use crate::thread_payload::decode_thread_payload;
use crate::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};

/// `runMigrations({ toMigrationInclusive: id })`
pub(crate) fn migrate_to(conn: &Connection, id: i64) -> Vec<(i64, String)> {
    let options = RunMigrationsOptions {
        to_migration_inclusive: Some(id),
    };
    run_migrations(conn, options, &run_migration_module, &mut |_| {}).unwrap()
}

pub(crate) fn database_at(id: i64) -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    migrate_to(&conn, id);
    conn
}

/// Every row as an object keyed by column name.
pub(crate) fn rows(conn: &Connection, sql: &str) -> Vec<Value> {
    let mut statement = conn.prepare(sql).unwrap();
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    statement
        .query_map([], |row| {
            let mut object = Map::new();
            for (index, name) in names.iter().enumerate() {
                let value = match row.get_ref(index)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(number) => number.into(),
                    ValueRef::Real(number) => number.into(),
                    ValueRef::Text(text) => std::str::from_utf8(text).unwrap().into(),
                    ValueRef::Blob(_) => panic!("unexpected blob in {name}"),
                };
                object.insert(name.clone(), value);
            }
            Ok(Value::Object(object))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

pub(crate) fn parsed(text: &Value) -> Value {
    serde_json::from_str(text.as_str().unwrap()).unwrap()
}

/// The `name` column of a `PRAGMA table_info`, `PRAGMA index_list` or `sqlite_master` query.
pub(crate) fn names(conn: &Connection, sql: &str) -> Vec<String> {
    rows(conn, sql)
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The events replayed here never change a pull request link, so no host is asked.
struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        panic!("no host is known here")
    }

    fn canonical_repository_key(&self, _key: &str) -> String {
        panic!("no host is known here")
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        panic!("no host is known here")
    }
}

/// `ProjectionReplay.rebuild` for a log that holds only thread events: every thread must come back
/// and be readable.
pub(crate) fn rebuild_threads(conn: &Connection) {
    let ids =
        "SELECT thread_id AS name FROM orchestration_v2_projection_threads ORDER BY thread_id";
    let created = "SELECT DISTINCT stream_id AS name FROM orchestration_events
        WHERE application_event_version = 2 AND aggregate_kind = 'thread'
          AND event_type = 'thread.created' ORDER BY stream_id";
    conn.execute_batch("DELETE FROM orchestration_v2_projection_threads")
        .unwrap();
    let writer = ProjectionWriter {
        connection: conn,
        hosts: &NoHosts,
    };
    let mut after = 0;
    loop {
        let page = read_agent_events_page(conn, after, 500, &AgentEventFilter::default()).unwrap();
        let Some(last) = page.events.last() else {
            break;
        };
        after = last["sequence"].as_i64().unwrap();
        for stored in &page.events {
            writer.apply(&stored["event"], None).unwrap();
        }
    }
    assert_eq!(names(conn, ids), names(conn, created));
    for row in rows(
        conn,
        "SELECT payload_json FROM orchestration_v2_projection_threads",
    ) {
        assert!(decode_thread_payload(row["payload_json"].as_str().unwrap()).is_some());
    }
}
