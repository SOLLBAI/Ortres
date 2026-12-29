#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Repeats the steps of `rust/fixtures/golden/migrations.rows` on the Rust migrations: made-up rows
//! before each migration that changes data, and in every table from the first V2 head on. After each
//! step the rows, the schema and the migration records must be what Node's own migrations left.

use std::fmt::Write;

use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use serde_json::{Map, Value, json};

use super::fixture_001_065::{migrate_to, names, rows};

const GOLDEN: &str = include_str!("../../../../fixtures/golden/migrations.rows/node.json");
const SEARCH: &str = "orchestration_v2_message_search";

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The recorder's `digest`: FNV-1a over 64 bits.
fn digest(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// The recorder's `masked`: the seeds have no time from December 2026 on, so one is the clock.
fn masked(value: String) -> String {
    let shape: String = value
        .chars()
        .map(|character| match character {
            '0'..='9' => '0',
            other => other,
        })
        .collect();
    if shape == "'0000-00-00T00:00:00.000Z'" && value.as_str() > "'2026-12-01" {
        "<clock>".to_owned()
    } else {
        value
    }
}

enum Table {
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Search {
        documents: Vec<i64>,
        terms: String,
    },
}

/// The recorder's `dumpRows`, in the same order.
fn dump(conn: &Connection) -> Vec<(String, Table)> {
    let tables = names(
        conn,
        "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
    );
    let mut dump = Vec::new();
    for table in &tables {
        if table == "effect_sql_migrations" || table.starts_with(SEARCH) {
            continue;
        }
        let columns = names(conn, &format!("PRAGMA table_xinfo({})", quoted(table)));
        let selected: Vec<String> = columns
            .iter()
            .map(|name| format!("quote({})", quoted(name)))
            .collect();
        let order: Vec<String> = (1..=columns.len()).map(|index| index.to_string()).collect();
        let found: Vec<Vec<String>> = conn
            .prepare(&format!(
                "SELECT {} FROM {} ORDER BY {}",
                selected.join(", "),
                quoted(table),
                order.join(", ")
            ))
            .unwrap()
            .query_map([], |row| {
                (0..columns.len())
                    .map(|index| row.get(index).map(masked))
                    .collect()
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if !found.is_empty() {
            let rows = Table::Rows {
                columns,
                rows: found,
            };
            dump.push((table.clone(), rows));
        }
    }
    if tables.iter().any(|table| table == SEARCH) {
        dump.extend(search_terms(conn).map(|terms| (SEARCH.to_owned(), terms)));
    }
    dump
}

/// The search index by its terms: its blocks are SQLite's own and may differ between versions.
fn search_terms(conn: &Connection) -> Option<Table> {
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE temp.search_terms USING fts5vocab('main', '{SEARCH}', 'instance')"
    ))
    .unwrap();
    let found: Vec<(i64, String)> = conn
        .prepare(
            "SELECT doc, doc || ' ' || \"offset\" || ' ' || term FROM temp.search_terms
             ORDER BY doc, \"offset\", term",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    conn.execute_batch("DROP TABLE temp.search_terms").unwrap();
    if found.is_empty() {
        return None;
    }
    let mut documents: Vec<i64> = found.iter().map(|(document, _)| *document).collect();
    documents.dedup();
    let lines: String = found.iter().map(|(_, line)| format!("{line}\n")).collect();
    Some(Table::Search {
        documents,
        terms: digest(&lines),
    })
}

fn as_json(dump: &[(String, Table)]) -> Value {
    let tables: Map<String, Value> = dump
        .iter()
        .map(|(name, table)| {
            let table = match table {
                Table::Rows { columns, rows } => json!({ "columns": columns, "rows": rows }),
                Table::Search { documents, terms } => {
                    json!({ "documents": documents, "terms": terms })
                }
            };
            (name.clone(), table)
        })
        .collect();
    Value::Object(tables)
}

/// The recorder's `lines`.
fn lines(dump: &[(String, Table)]) -> String {
    let mut text = String::new();
    for (name, table) in dump {
        match table {
            Table::Rows { columns, rows } => {
                writeln!(text, "{name}\n{}", columns.join("\t")).unwrap();
                for row in rows {
                    writeln!(text, "{}", row.join("\t")).unwrap();
                }
            }
            Table::Search { documents, terms } => {
                let documents: Vec<String> = documents.iter().map(i64::to_string).collect();
                writeln!(text, "{name}\n{}\n{terms}", documents.join(" ")).unwrap();
            }
        }
    }
    text
}

fn schema(conn: &Connection) -> String {
    let mut text = String::new();
    for object in rows(
        conn,
        "SELECT type, name, tbl_name, COALESCE(sql, '') AS sql FROM sqlite_master ORDER BY type, name",
    ) {
        let part = |key: &str| object[key].as_str().unwrap();
        writeln!(
            text,
            "{}\t{}\t{}\t{}",
            part("type"),
            part("name"),
            part("tbl_name"),
            part("sql")
        )
        .unwrap();
    }
    for record in rows(
        conn,
        "SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id",
    ) {
        writeln!(
            text,
            "{}\t{}",
            record["migration_id"],
            record["name"].as_str().unwrap()
        )
        .unwrap();
    }
    text
}

fn run(conn: &Connection, sql: &str, params: &Value) {
    let params = params.as_array().unwrap().iter().map(|value| match value {
        Value::Null => SqlValue::Null,
        Value::String(text) => SqlValue::Text(text.clone()),
        Value::Number(number) => SqlValue::Integer(number.as_i64().unwrap()),
        other => panic!("unexpected parameter {other}"),
    });
    conn.execute(sql, params_from_iter(params)).unwrap();
}

/// The first tables that differ, with both sides.
fn row_differences(actual: &Value, expected: &Value) -> Vec<String> {
    let (actual, expected) = (actual.as_object().unwrap(), expected.as_object().unwrap());
    let mut tables: Vec<&String> = actual.keys().chain(expected.keys()).collect();
    tables.sort();
    tables.dedup();
    tables
        .into_iter()
        .filter(|table| actual.get(*table) != expected.get(*table))
        .map(|table| {
            let side = |tables: &Map<String, Value>| {
                tables
                    .get(table)
                    .map_or_else(|| "nothing".to_owned(), Value::to_string)
            };
            format!(
                "{table}\n  Rust: {}\n  Node: {}",
                side(actual),
                side(expected)
            )
        })
        .collect()
}

#[test]
fn made_up_rows_end_as_nodes_do() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let mut failures = Vec::new();
    let mut compared = 0;
    for case in golden["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        let mut head = 0;
        for step in case["steps"].as_array().unwrap() {
            if let Some(id) = step["migrateTo"].as_i64() {
                migrate_to(&conn, id);
                head = id;
                continue;
            }
            if let Some(sql) = step["sql"].as_str() {
                run(&conn, sql, &step["params"]);
                continue;
            }
            compared += 1;
            if step["rows"].is_object() {
                let found = row_differences(&as_json(&dump(&conn)), &step["rows"]);
                if !found.is_empty() {
                    failures.push(format!("{name}, rows at {head}:\n{}", found.join("\n")));
                }
            } else if let Some(expected) = step["rowsDigest"].as_str() {
                let rows = lines(&dump(&conn));
                if digest(&rows) != expected {
                    failures.push(format!("{name}, digest of the rows at {head}"));
                }
            } else {
                let expected = step["schemaDigest"].as_str().unwrap();
                if digest(&schema(&conn)) != expected {
                    failures.push(format!("{name}, schema or migration records at {head}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {compared} comparisons differ from Node\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(compared > 200);
}
