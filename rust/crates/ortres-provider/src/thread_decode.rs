#![allow(dead_code)]

//! The thread payloads the peer relay reads from a linked environment: `orchestrationV2.ts`'s
//! `ThreadStreamItem`, `ThreadHistoryPage` and `GetTurnItemResult`. Each function gives what
//! TypeScript's `encode(decode(input))` gives, which is what the relay's own client receives.
//!
//! The schemas are a table, `rust/schema/thread-decode.json`, read by the interpreter in
//! `acp_decode`. The ID table of `orchestrationV2IdTable.ts` is applied here, around it.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::acp_decode::{Table, load_table};

const TABLE_JSON: &str = include_str!("../../../schema/thread-decode.json");

/// The member holding the records an `ids` table covers: `Some(None)` is the value itself, `None`
/// means this value has no records.
type Container = fn(&Map<String, Value>) -> Option<Option<&'static str>>;

fn stream_item_records(item: &Map<String, Value>) -> Option<Option<&'static str>> {
    (item.get("kind").and_then(Value::as_str) == Some("snapshot")).then_some(Some("projection"))
}

fn history_page_records(_: &Map<String, Value>) -> Option<Option<&'static str>> {
    Some(None)
}

fn table() -> Result<&'static Table, String> {
    static TABLE: OnceLock<Result<Table, String>> = OnceLock::new();
    TABLE
        .get_or_init(|| load_table(TABLE_JSON))
        .as_ref()
        .map_err(Clone::clone)
}

fn decode(root: &str, value: &Value) -> Result<Value, String> {
    table()?
        .decode_root(root, value)
        .ok_or_else(|| format!("No decoder for {root}"))?
        .ok_or_else(|| format!("The {root} does not match its schema"))
}

/// One `data` of the thread subscription. `None` for an item this version cannot read, or can read
/// only as an `unknown-event`, which cannot be encoded again.
pub fn decode_stream_item(data: &str) -> Option<Value> {
    let mut raw: Value = serde_json::from_str(data).ok()?;
    expand_ids(&mut raw, stream_item_records);
    let mut item = decode("stream_item", &raw).ok()?;
    intern_ids(&mut item, stream_item_records);
    Some(item)
}

pub fn decode_history_page(mut body: Value) -> Result<Value, String> {
    expand_ids(&mut body, history_page_records);
    let mut page = decode("history_page", &body)?;
    intern_ids(&mut page, history_page_records);
    Ok(page)
}

pub fn decode_turn_item(body: Value) -> Result<Value, String> {
    decode("turn_item", &body)
}

/// Encodes an item of the thread subscription: a snapshot that asked for an ID table gets it.
pub fn encode_stream_item(item: &mut Value) {
    intern_ids(item, stream_item_records);
}

/// Encodes a page of the thread history: one that asked for an ID table gets it.
pub fn encode_history_page(page: &mut Value) {
    intern_ids(page, history_page_records);
}

fn is_id_key(key: &str) -> bool {
    key == "id" || key.ends_with("Id")
}

fn is_id_list_key(key: &str) -> bool {
    key.ends_with("Ids")
}

fn expand_ids(raw: &mut Value, container: Container) {
    let Value::Object(object) = raw else {
        return;
    };
    if !object.get("ids").is_some_and(Value::is_array) {
        return;
    }
    let Some(Value::Array(ids)) = object.shift_remove("ids") else {
        return;
    };
    let target = match container(object) {
        Some(None) => Some(object),
        Some(Some(key)) => object.get_mut(key).and_then(Value::as_object_mut),
        None => None,
    };
    for value in target.into_iter().flat_map(Map::values_mut) {
        match value {
            Value::Array(records) => {
                for record in records.iter_mut().filter_map(Value::as_object_mut) {
                    expand_record(record, &ids);
                }
            }
            Value::Object(record) => expand_record(record, &ids),
            _ => {}
        }
    }
}

fn entry<'a>(ids: &'a [Value], position: &Value) -> Option<&'a Value> {
    let position = position
        .as_f64()
        .filter(|position| position.fract() == 0.0)?;
    (position >= 0.0 && position < ids.len() as f64).then(|| &ids[position as usize])
}

fn expand_record(record: &mut Map<String, Value>, ids: &[Value]) {
    // An index outside the table leaves the member undefined.
    let mut undefined = Vec::new();
    for (key, value) in record.iter_mut() {
        match value {
            Value::Number(_) if is_id_key(key) => match entry(ids, value) {
                Some(id) => *value = id.clone(),
                None => undefined.push(key.clone()),
            },
            Value::Array(items) if is_id_list_key(key) => {
                for item in items.iter_mut().filter(|item| item.is_number()) {
                    *item = entry(ids, item).cloned().unwrap_or(Value::Null);
                }
            }
            Value::Object(item) if key == "item" => expand_record(item, ids),
            _ => {}
        }
    }
    for key in undefined {
        record.shift_remove(&key);
    }
}

#[derive(Default)]
struct Interned {
    ids: Vec<Value>,
    strings: HashMap<String, usize>,
    numbers: HashMap<String, usize>,
}

impl Interned {
    /// Replaces a string or number with its position in the table.
    fn intern(&mut self, value: &mut Value) {
        let next = self.ids.len();
        let position = match value {
            Value::String(text) => match self.strings.get(text.as_str()) {
                Some(position) => *position,
                None => {
                    self.strings.insert(text.clone(), next);
                    next
                }
            },
            Value::Number(number) => *self.numbers.entry(number.to_string()).or_insert(next),
            _ => return,
        };
        let id = std::mem::replace(value, Value::from(position));
        if position == next {
            self.ids.push(id);
        }
    }

    fn record(&mut self, record: &mut Map<String, Value>) {
        for (key, value) in record.iter_mut() {
            if is_id_key(key) {
                self.intern(value);
                continue;
            }
            match value {
                Value::Array(items) if is_id_list_key(key) => {
                    items.iter_mut().for_each(|item| self.intern(item));
                }
                Value::Object(item) if key == "item" => self.record(item),
                _ => {}
            }
        }
    }

    fn container(&mut self, container: &mut Map<String, Value>) {
        for value in container.values_mut() {
            match value {
                Value::Array(records) => {
                    for record in records.iter_mut().filter_map(Value::as_object_mut) {
                        self.record(record);
                    }
                }
                Value::Object(record) => self.record(record),
                _ => {}
            }
        }
    }
}

/// Encodes with an ID table a payload that asked for one with `idTable`.
fn intern_ids(value: &mut Value, container: Container) {
    let Value::Object(object) = value else {
        return;
    };
    if object.get("idTable") != Some(&Value::Bool(true)) {
        return;
    }
    object.shift_remove("idTable");
    let mut interned = Interned::default();
    match container(object) {
        Some(None) => interned.container(object),
        Some(Some(key)) => match object.get_mut(key).and_then(Value::as_object_mut) {
            Some(target) => interned.container(target),
            None => return,
        },
        None => return,
    }
    object.insert("ids".to_owned(), Value::Array(interned.ids));
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "thread_decode_tests.rs"]
mod tests;
