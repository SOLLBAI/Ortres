//! Reading encoded records the way the TypeScript reads decoded ones.

use ortres_shared::date_parse::date_parse;
use serde_json::Value;

pub(crate) fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

pub(crate) fn number(row: &Value, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub(crate) fn list<'a>(row: &'a Value, key: &str) -> &'a [Value] {
    row.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `DateTime.toEpochMillis` of an encoded `DateTime`; stored times always parse.
pub(crate) fn millis(row: &Value, key: &str) -> i64 {
    text(row, key).and_then(date_parse).unwrap_or(0)
}

/// `rows.find((row) => row.id === id)`.
pub(crate) fn find<'a>(rows: &'a [Value], id: Option<&str>) -> Option<&'a Value> {
    let id = id?;
    rows.iter().find(|row| text(row, "id") == Some(id))
}

/// `{ ...row, ...changes }`.
pub(crate) fn spread(row: &Value, changes: Value) -> Value {
    let mut next = row.clone();
    if let (Some(next), Value::Object(changes)) = (next.as_object_mut(), changes) {
        next.extend(changes);
    }
    next
}

/// Whether `thread` carries the additive indefinite-snooze marker; older clients ignore it and
/// still see the far-future `snoozedUntil`.
pub(crate) fn snoozed_indefinitely(thread: &Value) -> bool {
    thread.get("snoozedIndefinitely").and_then(Value::as_bool) == Some(true)
}

/// Whether the thread has an unfinished snooze, timed or indefinite.
pub(crate) fn is_snoozed(thread: &Value) -> bool {
    !thread["snoozedUntil"].is_null() || snoozed_indefinitely(thread)
}

/// Clears the indefinite-snooze marker on the changes that wake a thread.
pub(crate) fn woke_snooze(thread: &Value, mut changes: Value) -> Value {
    if snoozed_indefinitely(thread)
        && let Some(changes) = changes.as_object_mut()
    {
        changes.insert("snoozedIndefinitely".to_owned(), Value::Bool(false));
    }
    changes
}
