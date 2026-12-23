#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Compares the whole migration chain with what Node's `Migrations.ts` left in a new database:
//! `rust/fixtures/golden/migrations.schema`. The values there are SQLite `quote()` text, which keeps
//! integers, reals, text and blobs apart.

use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use serde_json::{Map, Value, json};

use super::fixture_001_065::{migrate_to, rows};
use super::{LATEST_MIGRATION_ID, RunMigrationsOptions, run_migration_module, run_migrations};

const HEAD: &str = include_str!("../../../../fixtures/golden/migrations.schema/head.json");
const V1_SEED: &str = include_str!("../../../../fixtures/golden/migrations.schema/v1_seed.json");
const V1_ROWS: &str = include_str!("../../../../fixtures/golden/migrations.schema/v1_rows.json");

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn open() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn
}

fn migrate_to_head(conn: &Connection) {
    run_migrations(
        conn,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
}

/// The recorder's `dump`, in the same order.
fn dump(conn: &Connection) -> Value {
    let schema = rows(
        conn,
        "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name",
    );
    let mut table_info = Map::new();
    let mut table_rows = Map::new();
    for table in schema.iter().filter(|row| row["type"] == "table") {
        let table = table["name"].as_str().unwrap();
        let columns = rows(conn, &format!("PRAGMA table_xinfo({})", quoted(table)));
        let info = columns.iter().map(|column| {
            json!([
                column["cid"],
                column["name"],
                column["type"],
                column["notnull"],
                column["dflt_value"],
                column["pk"],
                column["hidden"]
            ])
        });
        table_info.insert(table.to_owned(), info.collect());
        if table == "effect_sql_migrations" {
            continue;
        }
        let names: Vec<&str> = columns
            .iter()
            .filter(|column| column["hidden"] != 1)
            .map(|column| column["name"].as_str().unwrap())
            .collect();
        let selected: Vec<String> = names
            .iter()
            .map(|name| format!("quote({})", quoted(name)))
            .collect();
        let order: Vec<String> = (1..=names.len()).map(|index| index.to_string()).collect();
        let mut statement = conn
            .prepare(&format!(
                "SELECT {} FROM {} ORDER BY {}",
                selected.join(", "),
                quoted(table),
                order.join(", ")
            ))
            .unwrap();
        let mut found: Vec<Vec<String>> = statement
            .query_map([], |row| {
                (0..names.len()).map(|index| row.get(index)).collect()
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if table == "orchestration_v2_projection_metadata" {
            let updated_at = names.iter().position(|name| *name == "updated_at").unwrap();
            for row in &mut found {
                assert_clock(&row[updated_at]);
                row[updated_at] = "<clock>".to_owned();
            }
        }
        if !found.is_empty() {
            table_rows.insert(table.to_owned(), json!({ "columns": names, "rows": found }));
        }
    }
    let migrations: Vec<Value> = rows(
        conn,
        "SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id",
    )
    .iter()
    .map(|row| json!([row["migration_id"], row["name"]]))
    .collect();
    json!({
        "migrations": migrations,
        "schema": schema,
        "tableInfo": table_info,
        "rows": table_rows,
    })
}

/// `'2026-01-01T00:00:00.000Z'`: the one clock value the chain writes.
fn assert_clock(value: &str) {
    let shape: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_digit() {
                '0'
            } else {
                character
            }
        })
        .collect();
    assert_eq!(shape, "'0000-00-00T00:00:00.000Z'");
}

/// Every place where the two differ, so that one run shows them all.
fn differences(path: &str, actual: &Value, expected: &Value, found: &mut Vec<String>) {
    match (actual, expected) {
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                differences(
                    &format!("{path}.{key}"),
                    value,
                    right.get(key).unwrap_or(&Value::Null),
                    found,
                );
            }
            for key in right.keys().filter(|key| !left.contains_key(*key)) {
                found.push(format!("{path}.{key}: missing in Rust"));
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            if left.len() != right.len() {
                found.push(format!(
                    "{path}: {} items, Node has {}",
                    left.len(),
                    right.len()
                ));
            }
            for (index, (value, other)) in left.iter().zip(right).enumerate() {
                differences(&format!("{path}[{index}]"), value, other, found);
            }
        }
        _ if actual != expected => found.push(format!("{path}: {actual} != Node's {expected}")),
        _ => {}
    }
}

/// FTS5 declares its hidden column as `BLOB` from SQLite 3.55 and without a type before; Node and
/// this build carry different versions. No statement of ours names that type.
fn without_hidden_types(dump: &Value) -> Value {
    let mut dump = dump.clone();
    for columns in dump["tableInfo"].as_object_mut().unwrap().values_mut() {
        for column in columns.as_array_mut().unwrap() {
            if column[6] == 1 {
                column[2] = Value::Null;
            }
        }
    }
    dump
}

fn assert_same(actual: &Value, expected: &Value) {
    let (actual, expected) = (
        &without_hidden_types(actual),
        &without_hidden_types(expected),
    );
    let mut found = Vec::new();
    differences("", actual, expected, &mut found);
    assert!(
        found.is_empty(),
        "{} differences\n{}",
        found.len(),
        found[..found.len().min(40)].join("\n")
    );
    assert_eq!(actual, expected);
}

#[test]
fn an_empty_database_ends_with_nodes_schema() {
    let expected: Value = serde_json::from_str(HEAD).unwrap();
    let whole = open();
    migrate_to_head(&whole);
    assert_same(&dump(&whole), &expected);

    let stepwise = open();
    for &(id, _) in super::MIGRATION_ENTRIES {
        migrate_to(&stepwise, id);
    }
    assert_same(&dump(&stepwise), &expected);
}

#[test]
fn v1_rows_end_as_nodes_do() {
    let mut expected: Value = serde_json::from_str(HEAD).unwrap();
    expected["rows"] = serde_json::from_str(V1_ROWS).unwrap();
    let steps: Vec<Value> = serde_json::from_str(V1_SEED).unwrap();
    let conn = open();
    for step in &steps {
        if let Some(id) = step["migrateTo"].as_i64() {
            assert!(id < LATEST_MIGRATION_ID);
            migrate_to(&conn, id);
            continue;
        }
        let params = step["params"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| match value {
                Value::Null => SqlValue::Null,
                Value::String(text) => SqlValue::Text(text.clone()),
                Value::Number(number) => SqlValue::Integer(number.as_i64().unwrap()),
                other => panic!("unexpected parameter {other}"),
            });
        conn.execute(step["sql"].as_str().unwrap(), params_from_iter(params))
            .unwrap();
    }
    migrate_to_head(&conn);
    assert_same(&dump(&conn), &expected);
}
