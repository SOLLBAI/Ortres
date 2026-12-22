use serde_json::Value;
use std::sync::Arc;

/// One record as the server sent it, shared between snapshots. Fields this client does not know
/// stay readable, so a newer server loses nothing.
#[derive(Clone, Debug)]
pub struct Row(Arc<Value>);

impl Row {
    pub fn value(&self) -> &Value {
        &self.0
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    /// A text field; `None` when absent or null.
    pub fn str(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_str()
    }

    pub fn id(&self) -> &str {
        self.str("id").unwrap_or_default()
    }

    pub(super) fn flag(&self, key: &str) -> bool {
        self.0.get(key) == Some(&Value::Bool(true))
    }

    pub(super) fn ordinal(&self) -> i64 {
        self.0.get("ordinal").map_or(0, number)
    }

    /// Whether both are the same record in memory, without comparing contents.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// A copy with `edit` applied.
    pub(super) fn with(&self, edit: impl FnOnce(&mut Value)) -> Self {
        let mut value = Value::clone(&self.0);
        edit(&mut value);
        Self::from(value)
    }

    /// A copy with one field replaced.
    pub(super) fn with_field(&self, key: &str, field: Value) -> Self {
        self.with(|value| value[key] = field)
    }
}

impl From<Value> for Row {
    fn from(value: Value) -> Self {
        Self(Arc::new(value))
    }
}

impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        self.is(other) || self.0 == other.0
    }
}

pub(super) fn number(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
        .unwrap_or(0)
}

/// `upsertById` / `upsertEntity`: replaces the record with this id or appends it.
pub(super) fn upsert(rows: &mut Arc<Vec<Row>>, row: Row) {
    let index = rows.iter().rposition(|held| held.id() == row.id());
    let rows = Arc::make_mut(rows);
    match index {
        Some(index) => rows[index] = row,
        None => rows.push(row),
    }
}

/// Removes the record with this id, keeping the list itself when there is none.
pub(super) fn remove(rows: &mut Arc<Vec<Row>>, id: &str) {
    if rows.iter().any(|row| row.id() == id) {
        Arc::make_mut(rows).retain(|row| row.id() != id);
    }
}
