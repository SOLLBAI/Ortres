//! Against the rows Node's engine wrote, recorded by
//! `apps/server/src/workflows/workflowJournalRows.test.ts`.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use pretty_assertions::assert_eq;
use rusqlite::types::Value as Cell;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value, json};

use super::cluster_rows::{give, take};
use super::journal::Journal;
use crate::workflows::workflow_store::tests::Fixture;

/// After the short sleep of the recording and long before the other one ends.
const NOW: i64 = 24 * 60 * 60 * 1000;

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/workflow_journal")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn cell(value: &Value) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::Number(number) => Cell::Integer(number.as_i64().unwrap()),
        value => Cell::Text(value.as_str().unwrap().to_owned()),
    }
}

fn insert(connection: &Connection, rows: &Value) {
    for (table, rows) in rows.as_object().unwrap() {
        for row in rows.as_array().unwrap() {
            let row = row.as_object().unwrap();
            let columns: Vec<&str> = row.keys().map(String::as_str).collect();
            let sql = format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                columns.join(", "),
                vec!["?"; columns.len()].join(", ")
            );
            let cells = params_from_iter(row.values().map(cell));
            connection.execute(&sql, cells).unwrap();
        }
    }
}

fn dump(connection: &Connection, table: &str) -> Vec<Value> {
    let mut statement =
        (connection.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))).unwrap();
    let columns: Vec<String> = statement
        .column_names()
        .iter()
        .map(|&name| name.to_owned())
        .collect();
    let rows = statement.query_map([], |row| {
        let mut object = Map::new();
        for (at, column) in columns.iter().enumerate() {
            let value = match row.get::<_, Cell>(at)? {
                Cell::Null | Cell::Blob(_) => Value::Null,
                // As the recording writes them.
                Cell::Integer(id) if column == "id" || column.ends_with("_id") => {
                    json!(id.to_string())
                }
                Cell::Integer(number) => json!(number),
                Cell::Real(number) => json!(number),
                Cell::Text(text) => json!(text),
            };
            object.insert(column.clone(), value);
        }
        Ok(Value::Object(object))
    });
    rows.unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

/// A database with the recorded runs in Node's hands.
async fn recorded() -> Fixture {
    let fixture_db = Fixture::new();
    // Node's engine makes its tables, as `give` does for a server that never ran it.
    let sql = fixture_db.sql.clone();
    sql.run(|connection| connection.execute_batch(super::cluster_rows::TABLES))
        .await
        .unwrap();
    let rows = fixture("node.json");
    sql.run(|connection| insert(connection, &rows)).await;
    fixture_db
}

async fn rows_in(db: &Fixture, table: &str) -> Vec<Value> {
    db.sql.run(|connection| dump(connection, table)).await
}

fn run_id(key: &str) -> String {
    let runs = fixture("node.json")["workflow_runs"].clone();
    let run = (runs.as_array().unwrap().iter()).find(|run| run["idempotency_key"] == key);
    run.unwrap()["run_id"].as_str().unwrap().to_owned()
}

async fn journal(db: &Fixture, key: &str) -> Vec<(String, String, Value)> {
    let entries = Journal::open(db.sql.clone()).await.unwrap();
    let entries = entries.load(&run_id(key)).await.unwrap();
    let mut entries: Vec<_> = (entries.into_iter())
        .map(|((kind, name), value)| (kind, name, value))
        .collect();
    entries.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    entries
}

fn named<'a>(entries: &'a [(String, String, Value)], kind: &str) -> Vec<(&'a str, &'a Value)> {
    (entries.iter())
        .filter(|entry| entry.0 == kind)
        .map(|(_, name, value)| (name.as_str(), value))
        .collect()
}

#[tokio::test]
async fn takes_what_nodes_engine_kept() {
    let db = recorded().await;
    take(&db.sql).await.unwrap();

    let failed = journal(&db, "fail").await;
    let run =
        json!({ "engineTag": "mover@1", "idempotencyKey": "fail", "input": { "mode": "fail" } });
    assert_eq!(named(&failed, "run"), [("", &run)]);
    assert_eq!(named(&failed, "failed"), [("", &json!("breaks: not today"))]);
    let done = named(&failed, "activity");
    assert!(done.contains(&("step/first", &json!(1))), "{done:?}");
    assert!(done.contains(&("step/nothing", &Value::Null)), "{done:?}");
    assert!(done.iter().all(|(name, _)| *name != "step/breaks"), "{done:?}");

    let twice = journal(&db, "twice").await;
    assert_eq!(named(&twice, "failed"), []);
    let woke: Vec<&str> = named(&twice, "deferred")
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(woke, ["wait/before"]);

    for (key, name, day) in [("slept", "sleep/wink", 0), ("sleep", "sleep/nap", 60)] {
        let entries = journal(&db, key).await;
        let clocks = named(&entries, "clock");
        assert_eq!(clocks.len(), 1, "{key}");
        assert_eq!(clocks[0].0, name);
        assert_eq!(clocks[0].1.as_i64().unwrap() / NOW, day, "{key}");
        assert_eq!(named(&entries, "deferred"), [], "{key}");
    }
    for table in ["cluster_messages", "cluster_replies"] {
        assert_eq!(rows_in(&db, table).await, Vec::<Value>::new(), "{table}");
    }
}

/// The other half, that Node's engine goes on from these, is a test on Node's side.
#[tokio::test]
async fn gives_the_rows_nodes_engine_goes_on_from() {
    let db = recorded().await;
    take(&db.sql).await.unwrap();
    give(&db.sql, NOW).await.unwrap();
    let exported = fixture("exported.json");
    for table in ["cluster_messages", "cluster_replies"] {
        let expected = exported[table].as_array().unwrap().clone();
        assert_eq!(rows_in(&db, table).await, expected, "{table}");
    }
    assert_eq!(
        rows_in(&db, "workflow_engine_journal").await,
        Vec::<Value>::new()
    );
}

#[tokio::test]
async fn leaves_a_run_with_a_damaged_row_to_node() {
    let db = recorded().await;
    let run = run_id("wait");
    let damage = "UPDATE cluster_replies SET payload = '{' WHERE request_id IN (
        SELECT id FROM cluster_messages WHERE entity_id = ? AND tag = 'activity')";
    let damaged = (db.sql).run(|connection| connection.execute(damage, [&run]));
    assert!(damaged.await.unwrap() > 0);
    take(&db.sql).await.unwrap();
    assert_eq!(journal(&db, "wait").await, []);
    assert!(!journal(&db, "twice").await.is_empty());
    let left = rows_in(&db, "cluster_messages").await;
    assert!(!left.is_empty());
    assert!(left.iter().all(|row| row["entity_id"] == run.as_str()));
}

#[tokio::test]
async fn does_nothing_in_a_database_without_runs() {
    let db = Fixture::new();
    give(&db.sql, NOW).await.unwrap();
    take(&db.sql).await.unwrap();
    give(&db.sql, NOW).await.unwrap();
    let sql = "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'cluster_%'";
    let tables =
        (db.sql).run(|connection| connection.query_row(sql, [], |row| row.get::<_, i64>(0)));
    assert_eq!(tables.await.unwrap(), 0);
}
