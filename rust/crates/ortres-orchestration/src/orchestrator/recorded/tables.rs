//! The whole database as rows by table and key, as `tables.mts` reads it, and the first difference
//! between what Node's holds and what Rust's holds.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::Value;

use super::fixture::{Cells, Changes};

pub type Tables = BTreeMap<String, BTreeMap<String, Cells>>;

/// Compared in this order, so that the first difference is the closest to its cause.
const FIRST: [&str; 3] = [
    "orchestration_events",
    "orchestration_v2_effect_outbox",
    "orchestration_command_receipts",
];

fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => number.into(),
        #[expect(
            clippy::cast_possible_truncation,
            reason = "JavaScript has one number type"
        )]
        ValueRef::Real(number) if number.fract() == 0.0 => (number as i64).into(),
        ValueRef::Real(number) => number.into(),
        ValueRef::Text(text) => {
            let text = std::str::from_utf8(text).unwrap();
            if text.starts_with(['[', '{'])
                && let Ok(json) = serde_json::from_str(text)
            {
                return json;
            }
            text.into()
        }
        ValueRef::Blob(_) => panic!("no compared table holds bytes"),
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

pub fn read(connection: &Connection) -> Tables {
    let names = |sql: &str, table: &str| -> Vec<String> {
        let mut statement = connection.prepare_cached(sql).unwrap();
        let rows = statement.query_map([table], |row| row.get(0)).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    };
    let tables = names(
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT GLOB ?1",
        "orchestration_v2_message_search*",
    );
    let read_table = |table: &String| {
        let mut keys = names(
            "SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk",
            table,
        );
        if keys.is_empty() {
            keys.push("name".to_owned());
        }
        let mut statement = connection
            .prepare_cached(&format!("SELECT * FROM \"{table}\""))
            .unwrap();
        let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let rows = statement
            .query_map([], |row| {
                let mut cells = Cells::new();
                for (index, column) in columns.iter().enumerate() {
                    cells.insert(column.clone(), cell(row.get_ref(index)?));
                }
                Ok(cells)
            })
            .unwrap();
        rows.map(|cells| {
            let cells = cells.unwrap();
            let key: Vec<String> = keys.iter().map(|key| text(&cells[key])).collect();
            (key.join(" / "), cells)
        })
        .collect()
    };
    tables
        .iter()
        .map(|table| (table.clone(), read_table(table)))
        .collect()
}

/// Makes `tables` what Node's database held after an operation.
pub fn apply(tables: &mut Tables, changes: &Changes) {
    for (table, rows) in changes {
        let table = tables.get_mut(table).unwrap();
        for (key, row) in rows {
            match row {
                Some(cells) => table.entry(key.clone()).or_default().extend(cells.clone()),
                None => drop(table.remove(key)),
            }
        }
    }
}

/// Leaves what each event says and to which thread, but not when it came, which command wrote it or
/// where a command ended.
pub fn forget_order(tables: &mut Tables) {
    let events = std::mem::take(tables.get_mut("orchestration_events").unwrap());
    let mut events: Vec<Cells> = events.into_values().collect();
    for event in &mut events {
        for column in [
            "sequence",
            "event_id",
            "stream_version",
            "command_id",
            "correlation_id",
        ] {
            event.shift_remove(column);
        }
        event.retain(|_, cell| !cell.is_null());
    }
    events.sort_by_cached_key(|event| {
        let mut event = Value::Object(event.clone());
        event.sort_all_objects();
        event.to_string()
    });
    let numbered = events.into_iter().enumerate();
    tables.insert(
        "orchestration_events".to_owned(),
        numbered
            .map(|(number, event)| (number.to_string(), event))
            .collect(),
    );
    let receipts = tables.get_mut("orchestration_command_receipts").unwrap();
    for receipt in receipts.values_mut() {
        receipt.shift_remove("result_sequence");
    }
}

fn shown(value: Option<&Value>) -> String {
    value.map_or_else(|| "absent".to_owned(), Value::to_string)
}

/// The first place where two values differ. A field that is null is not a field that is absent.
pub fn difference(path: &str, node: Option<&Value>, rust: Option<&Value>) -> Option<String> {
    match (node, rust) {
        (Some(Value::Object(node)), Some(Value::Object(rust))) => {
            let fields: BTreeSet<&String> = node.keys().chain(rust.keys()).collect();
            fields.into_iter().find_map(|field| {
                difference(&format!("{path}.{field}"), node.get(field), rust.get(field))
            })
        }
        (Some(Value::Array(node)), Some(Value::Array(rust))) => (0..node.len().max(rust.len()))
            .find_map(|index| {
                difference(
                    &format!("{path}[{index}]"),
                    node.get(index),
                    rust.get(index),
                )
            }),
        _ if node == rust => None,
        _ => Some(format!(
            "{path}\n  Node: {}\n  Rust: {}",
            shown(node),
            shown(rust)
        )),
    }
}

fn row_difference(
    table: &str,
    key: &str,
    node: Option<&Cells>,
    rust: Option<&Cells>,
) -> Option<String> {
    let path = format!("{table}[{key}]");
    let (Some(node), Some(rust)) = (node, rust) else {
        let row = |cells: Option<&Cells>| cells.map(|cells| Value::Object(cells.clone()));
        return difference(&path, row(node).as_ref(), row(rust).as_ref());
    };
    // A cell the recording leaves out of a new row is null.
    node.keys().chain(rust.keys()).find_map(|column| {
        let cell = |cells: &Cells| cells.get(column).cloned().unwrap_or_default();
        difference(
            &format!("{path}.{column}"),
            Some(&cell(node)),
            Some(&cell(rust)),
        )
    })
}

/// The first cell of `table` that differs in the rows that `compares` picks.
fn table_difference(
    table: &str,
    node: &Tables,
    rust: &Tables,
    compares: impl Fn(&Cells) -> bool,
) -> Option<String> {
    let (node, rust) = (&node[table], &rust[table]);
    let rows = node.iter().chain(rust).filter(|(_, row)| compares(row));
    let mut keys: Vec<&String> = rows.map(|(key, _)| key).collect();
    keys.sort_by_key(|key| (key.parse::<u64>().unwrap_or(u64::MAX), *key));
    keys.dedup();
    keys.into_iter()
        .find_map(|key| row_difference(table, key, node.get(key), rust.get(key)))
}

/// The first cell that differs in what a command stored itself: the events with these `sequences`,
/// and the effects and the receipt with its id.
pub fn own_rows_difference(
    node: &Tables,
    rust: &Tables,
    sequences: &[Value],
    command_id: Option<&str>,
) -> Option<String> {
    let [events, rest @ ..] = FIRST;
    let is_own_event = |row: &Cells| {
        let sequence = row.get("sequence");
        sequence.is_some_and(|sequence| sequences.contains(sequence))
    };
    let has_id = |row: &Cells| {
        let id = row.get("command_id").and_then(Value::as_str);
        id.is_some() && id == command_id
    };
    table_difference(events, node, rust, is_own_event).or_else(|| {
        let mut tables = rest.into_iter();
        tables.find_map(|table| table_difference(table, node, rust, has_id))
    })
}

/// The first cell where the databases differ.
pub fn first_difference(node: &Tables, rust: &Tables) -> Option<String> {
    let others = node.keys().map(String::as_str);
    let mut tables = FIRST
        .into_iter()
        .chain(others.filter(|table| !FIRST.contains(table)));
    tables.find_map(|table| table_difference(table, node, rust, |_| true))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tables(rows: Value) -> Tables {
        let mut tables: Tables = serde_json::from_value(rows).unwrap();
        for table in FIRST {
            tables.entry(table.to_owned()).or_default();
        }
        tables
    }

    #[test]
    fn names_the_first_event_that_differs() {
        let events = |title: &str| {
            json!({ "orchestration_events": {
                "9": { "payload_json": { "title": "Same" } },
                "10": { "payload_json": { "title": title, "runs": [1, 2] } },
            }, "a_table": { "a": { "x": title } } })
        };
        let (node, rust) = (tables(events("Node's")), tables(events("Rust's")));
        assert_eq!(
            first_difference(&node, &rust).unwrap(),
            "orchestration_events[10].payload_json.title\n  Node: \"Node's\"\n  Rust: \"Rust's\""
        );
        assert_eq!(first_difference(&node, &node), None);
    }

    #[test]
    fn tells_absent_from_null_in_json_but_not_in_a_row() {
        let table = |cells: Value| tables(json!({ "t": { "a": cells } }));
        let node = table(json!({ "id": "a", "payload_json": { "x": null } }));
        assert_eq!(
            first_difference(&node, &table(json!({ "id": "a", "payload_json": {} }))).unwrap(),
            "t[a].payload_json.x\n  Node: null\n  Rust: absent"
        );
        let rust = table(json!({ "id": "a", "payload_json": { "x": null }, "error": null }));
        assert_eq!(first_difference(&node, &rust), None);
        assert_eq!(
            first_difference(&node, &tables(json!({ "t": {} }))).unwrap(),
            "t[a]\n  Node: {\"id\":\"a\",\"payload_json\":{\"x\":null}}\n  Rust: absent"
        );
    }

    #[test]
    fn finds_what_only_rust_wrote() {
        let node = tables(json!({ "t": { "a": { "id": "a" } } }));
        let row = tables(json!({ "t": { "a": { "id": "a" }, "b": { "id": "b" } } }));
        let cell = tables(json!({ "t": { "a": { "id": "a", "x": 1 } } }));
        assert_eq!(
            first_difference(&node, &row).unwrap(),
            "t[b]\n  Node: absent\n  Rust: {\"id\":\"b\"}"
        );
        assert_eq!(
            first_difference(&node, &cell).unwrap(),
            "t[a].x\n  Node: null\n  Rust: 1"
        );
    }

    #[test]
    fn forgets_the_order_of_events_but_not_what_they_say() {
        let events = |first: Value, second: Value| {
            let mut tables = tables(json!({ "orchestration_events": { "1": first, "2": second } }));
            forget_order(&mut tables);
            tables
        };
        let a = |sequence: i64| json!({ "sequence": sequence, "stream_id": "a" });
        let b = |sequence: i64| json!({ "stream_id": "b", "sequence": sequence, "x": null });
        let node = events(a(1), b(2));
        assert_eq!(first_difference(&node, &events(b(1), a(2))), None);
        assert!(first_difference(&node, &events(a(1), a(2))).is_some());
    }

    #[test]
    fn applies_new_changed_and_deleted_rows() {
        let mut held = tables(json!({ "t": { "a": { "id": "a", "x": 1, "y": 2 }, "b": {} } }));
        let changes: Changes = serde_json::from_value(
            json!({ "t": { "a": { "x": null }, "b": null, "c": { "id": "c" } } }),
        )
        .unwrap();
        apply(&mut held, &changes);
        assert_eq!(
            held,
            tables(json!({ "t": { "a": { "id": "a", "x": null, "y": 2 }, "c": { "id": "c" } } }))
        );
    }
}
