use serde_json::{Map, Value};

use crate::payload_scalars::{iso_time, trimmed_non_empty};

fn optional_id(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => trimmed_non_empty(value).map(Some),
    }
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> Option<Option<bool>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => value.as_bool().map(Some),
    }
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

fn finite_number_value(value: &Value) -> Option<Value> {
    let number = value.as_number()?;
    let float = number.as_f64()?;
    float.is_finite().then(|| Value::Number(number.clone()))
}

pub fn normalize_limit_recovery(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let request_id = optional_id(object, "requestId")?;
    let run_id = trimmed_non_empty(object.get("runId")?)?;
    let reset_at = object.get("resetAt")?.as_str()?.to_owned();
    let auto_resume = object.get("autoResume")?.as_bool()?;
    let snooze = optional_bool(object, "snooze")?;
    let mut out = Map::new();
    if let Some(request_id) = request_id {
        out.insert("requestId".to_owned(), Value::String(request_id));
    }
    out.insert("runId".to_owned(), Value::String(run_id));
    out.insert("resetAt".to_owned(), Value::String(reset_at));
    out.insert("autoResume".to_owned(), Value::Bool(auto_resume));
    if let Some(snooze) = snooze {
        out.insert("snooze".to_owned(), Value::Bool(snooze));
    }
    Some(Value::Object(out))
}

fn decode_opens(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let opened_at = finite_number_value(object.get("openedAt")?)?;
    let score = finite_number_value(object.get("score")?)?;
    if score.as_f64()? < 0.0 {
        return None;
    }
    let picks = object.get("picks")?.as_array()?;
    if picks.len() > 3 {
        return None;
    }
    let mut out_picks = Vec::with_capacity(picks.len());
    for pick in picks {
        let pick_object = pick.as_object()?;
        let query = pick_object.get("query")?.as_str()?;
        if query.encode_utf16().count() > 32 {
            return None;
        }
        let at = finite_number_value(pick_object.get("at")?)?;
        let mut out_pick = Map::new();
        out_pick.insert("query".to_owned(), Value::String(query.to_owned()));
        out_pick.insert("at".to_owned(), at);
        out_picks.push(Value::Object(out_pick));
    }
    let mut out = Map::new();
    out.insert("openedAt".to_owned(), opened_at);
    out.insert("score".to_owned(), score);
    out.insert("picks".to_owned(), Value::Array(out_picks));
    Some(Value::Object(out))
}

/// `LenientThreadOpens`: never fails. Any value (including `null`) → the decoded opens, or `Value::Null`.
pub fn lenient_opens(value: &Value) -> Value {
    match decode_opens(value) {
        Some(opens) => opens,
        None => Value::Null,
    }
}

pub fn normalize_title_regeneration(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let request_id = trimmed_non_empty(object.get("requestId")?)?;
    let started_at = iso_time(object.get("startedAt")?)?;
    let mut out = Map::new();
    out.insert("requestId".to_owned(), Value::String(request_id));
    out.insert("startedAt".to_owned(), Value::String(started_at));
    Some(Value::Object(out))
}

pub fn normalize_last_title_regeneration(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let status = object.get("status")?.as_str()?;
    if !matches!(status, "renamed" | "unchanged" | "failed") {
        return None;
    }
    let message = optional_string(object, "message")?;
    let request_id = trimmed_non_empty(object.get("requestId")?)?;
    let completed_at = iso_time(object.get("completedAt")?)?;
    let mut out = Map::new();
    out.insert("status".to_owned(), Value::String(status.to_owned()));
    if let Some(message) = message {
        out.insert("message".to_owned(), Value::String(message));
    }
    out.insert("requestId".to_owned(), Value::String(request_id));
    out.insert("completedAt".to_owned(), Value::String(completed_at));
    Some(Value::Object(out))
}

pub fn normalize_rollback_failure(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let request_id = trimmed_non_empty(object.get("requestId")?)?;
    let message = trimmed_non_empty(object.get("message")?)?;
    let mut out = Map::new();
    out.insert("requestId".to_owned(), Value::String(request_id));
    out.insert("message".to_owned(), Value::String(message));
    Some(Value::Object(out))
}

pub fn normalize_rollback_unrestored(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let request_id = trimmed_non_empty(object.get("requestId")?)?;
    let repositories = object
        .get("repositories")?
        .as_array()?
        .iter()
        .map(trimmed_non_empty)
        .collect::<Option<Vec<String>>>()?;
    let mut out = Map::new();
    out.insert("requestId".to_owned(), Value::String(request_id));
    out.insert(
        "repositories".to_owned(),
        Value::Array(repositories.into_iter().map(Value::String).collect()),
    );
    Some(Value::Object(out))
}

/// `StoredThreadTags`: never fails. An array of strings → copied as is (not trimmed); anything else → `[]`.
pub fn stored_tags(value: &Value) -> Value {
    match value {
        Value::Array(items) if items.iter().all(Value::is_string) => value.clone(),
        _ => Value::Array(Vec::new()),
    }
}

/// `ThreadGroup`: an id the server stores and the name its heading shows.
pub fn thread_group(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let id = object.get("id")?.as_str()?.trim();
    let name = object.get("name")?.as_str()?.trim();
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || letter == '-' || letter == '_')
        || name.is_empty()
        || name.chars().count() > 80
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(id.to_owned()));
    out.insert("name".to_owned(), Value::String(name.to_owned()));
    Some(Value::Object(out))
}

/// `group: ThreadGroup | null` of a stored thread; never fails, an unreadable group reads as none.
pub fn stored_group(value: &Value) -> Value {
    if value.is_null() {
        Value::Null
    } else {
        thread_group(value).unwrap_or(Value::Null)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn stringify(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    #[test]
    fn normalizes_limit_recovery() {
        assert_eq!(
            stringify(
                &normalize_limit_recovery(&json!({
                    "runId": " r1 ",
                    "resetAt": "2026-01-01T00:00:00Z",
                    "autoResume": true
                }))
                .unwrap()
            ),
            stringify(&json!({
                "runId": "r1",
                "resetAt": "2026-01-01T00:00:00Z",
                "autoResume": true
            }))
        );
        assert_eq!(
            stringify(
                &normalize_limit_recovery(&json!({
                    "snooze": false,
                    "autoResume": false,
                    "resetAt": "x",
                    "runId": "r",
                    "requestId": " c1 "
                }))
                .unwrap()
            ),
            stringify(&json!({
                "requestId": "c1",
                "runId": "r",
                "resetAt": "x",
                "autoResume": false,
                "snooze": false
            }))
        );
        assert_eq!(
            normalize_limit_recovery(&json!({"runId": "r", "resetAt": "x"})),
            None
        );
    }

    #[test]
    fn decodes_lenient_opens() {
        assert_eq!(
            stringify(&lenient_opens(&json!({
                "openedAt": 1700000000000.5,
                "score": 2.25,
                "picks": [
                    {"query": "abc", "at": 1},
                    {"at": 2, "query": "d"}
                ]
            }))),
            stringify(&json!({
                "openedAt": 1700000000000.5,
                "score": 2.25,
                "picks": [
                    {"query": "abc", "at": 1},
                    {"query": "d", "at": 2}
                ]
            }))
        );
        assert_eq!(stringify(&lenient_opens(&Value::Null)), "null");
        assert_eq!(
            stringify(&lenient_opens(
                &json!({"openedAt": 1, "score": -1, "picks": []})
            )),
            "null"
        );
        let long_query = "a".repeat(33);
        assert_eq!(
            stringify(&lenient_opens(&json!({
                "openedAt": 1,
                "score": 1,
                "picks": [{"query": long_query, "at": 1}]
            }))),
            "null"
        );
        assert_eq!(
            stringify(&lenient_opens(&json!({
                "openedAt": 1,
                "score": 1,
                "picks": [
                    {"query": "a", "at": 1},
                    {"query": "b", "at": 1},
                    {"query": "c", "at": 1},
                    {"query": "d", "at": 1}
                ]
            }))),
            "null"
        );
        assert_eq!(stringify(&lenient_opens(&json!("junk"))), "null");
    }

    #[test]
    fn normalizes_title_regeneration() {
        assert_eq!(
            stringify(
                &normalize_title_regeneration(&json!({
                    "requestId": " c ",
                    "startedAt": "2026-01-01T00:00:00Z"
                }))
                .unwrap()
            ),
            stringify(&json!({
                "requestId": "c",
                "startedAt": "2026-01-01T00:00:00.000Z"
            }))
        );
        assert_eq!(
            normalize_title_regeneration(&json!({
                "requestId": "c",
                "startedAt": "bad"
            })),
            None
        );
    }

    #[test]
    fn normalizes_last_title_regeneration() {
        assert_eq!(
            stringify(
                &normalize_last_title_regeneration(&json!({
                    "completedAt": "2026-01-01T00:00:00Z",
                    "requestId": "c",
                    "message": "m",
                    "status": "renamed"
                }))
                .unwrap()
            ),
            stringify(&json!({
                "status": "renamed",
                "message": "m",
                "requestId": "c",
                "completedAt": "2026-01-01T00:00:00.000Z"
            }))
        );
        let expected = stringify(&json!({
            "status": "unchanged",
            "requestId": "c",
            "completedAt": "2026-01-01T00:00:00.000Z"
        }));
        assert_eq!(
            stringify(
                &normalize_last_title_regeneration(&json!({
                    "status": "unchanged",
                    "requestId": "c",
                    "completedAt": "2026-01-01T00:00:00.000Z"
                }))
                .unwrap()
            ),
            expected
        );
        assert_eq!(
            normalize_last_title_regeneration(&json!({
                "status": "done",
                "requestId": "c",
                "completedAt": "2026-01-01T00:00:00.000Z"
            })),
            None
        );
    }

    #[test]
    fn normalizes_rollback_fields() {
        assert_eq!(
            stringify(
                &normalize_rollback_failure(&json!({"message": " boom ", "requestId": "c"}))
                    .unwrap()
            ),
            stringify(&json!({"requestId": "c", "message": "boom"}))
        );
        assert_eq!(
            normalize_rollback_failure(&json!({"requestId": "c", "message": " "})),
            None
        );
        assert_eq!(
            stringify(
                &normalize_rollback_unrestored(&json!({
                    "repositories": [" /a ", "/b"],
                    "requestId": "c"
                }))
                .unwrap()
            ),
            stringify(&json!({"requestId": "c", "repositories": ["/a", "/b"]}))
        );
    }

    #[test]
    fn stores_thread_tags_leniently() {
        assert_eq!(stringify(&stored_tags(&json!([]))), "[]");
        assert_eq!(
            stringify(&stored_tags(&json!(["a", " b ", ""]))),
            stringify(&json!(["a", " b ", ""]))
        );
        for value in [json!(["x", 1]), json!("nope"), Value::Null] {
            assert_eq!(stringify(&stored_tags(&value)), "[]");
        }
    }
}
