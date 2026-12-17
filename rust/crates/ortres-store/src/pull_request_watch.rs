use serde_json::{Map, Value};

use crate::payload_scalars::{non_negative_int, trimmed_non_empty};

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// `Schema.Array(TrimmedNonEmptyString)`: every element trimmed, output trimmed.
fn trimmed_list(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(Value::String(trimmed_non_empty(item)?));
    }
    Some(Value::Array(out))
}

fn nullable_trimmed_non_empty(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::Null),
        other => Some(Value::String(trimmed_non_empty(other)?)),
    }
}

/// `ThreadPullRequestWatch` decode then encode. `None` when Node would reject it.
pub fn normalize_watch(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut out = Map::new();

    out.insert(
        "startedAt".to_owned(),
        text(object.get("startedAt")?.as_str()?),
    );
    out.insert(
        "headSha".to_owned(),
        nullable_trimmed_non_empty(object.get("headSha")?)?,
    );
    out.insert(
        "failedChecks".to_owned(),
        trimmed_list(object.get("failedChecks")?)?,
    );
    out.insert(
        "passed".to_owned(),
        Value::Bool(object.get("passed")?.as_bool()?),
    );
    out.insert(
        "passedChecks".to_owned(),
        match object.get("passedChecks") {
            None => Value::Array(Vec::new()),
            Some(value) => trimmed_list(value)?,
        },
    );
    for key in ["owedChecks", "awaitingApproval"] {
        if let Some(value) = object.get(key) {
            out.insert(key.to_owned(), trimmed_list(value)?);
        }
    }
    if let Some(value) = object.get("approvalAnnounced") {
        out.insert(
            "approvalAnnounced".to_owned(),
            Value::Bool(value.as_bool()?),
        );
    }
    out.insert(
        "remarksThrough".to_owned(),
        text(object.get("remarksThrough")?.as_str()?),
    );
    out.insert(
        "remarkIds".to_owned(),
        trimmed_list(object.get("remarkIds")?)?,
    );
    out.insert(
        "conflicting".to_owned(),
        Value::Bool(object.get("conflicting")?.as_bool()?),
    );
    if let Some(value) = object.get("rebaseRequired") {
        out.insert("rebaseRequired".to_owned(), Value::Bool(value.as_bool()?));
    }
    if let Some(value) = object.get("mergeQueueRemovalId") {
        out.insert(
            "mergeQueueRemovalId".to_owned(),
            nullable_trimmed_non_empty(value)?,
        );
    }
    out.insert(
        "wakes".to_owned(),
        Value::from(non_negative_int(object.get("wakes")?)?),
    );
    if let Some(value) = object.get("awaitingBaseline") {
        let baseline = value.as_str()?;
        if baseline != "all" && baseline != "checks" {
            return None;
        }
        out.insert("awaitingBaseline".to_owned(), text(baseline));
    }
    if let Some(value) = object.get("checksAwaitedSince") {
        let awaited = match value {
            Value::Null => Value::Null,
            other => text(other.as_str()?),
        };
        out.insert("checksAwaitedSince".to_owned(), awaited);
    }
    if let Some(value) = object.get("checksPending") {
        out.insert("checksPending".to_owned(), Value::Bool(value.as_bool()?));
    }
    if let Some(value) = object.get("until") {
        if value.as_str()? != "merged" {
            return None;
        }
        out.insert("until".to_owned(), text("merged"));
    }

    Some(Value::Object(out))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn fills_passed_checks_and_outputs_contract_key_order() {
        let input = json!({
            "startedAt": "2026-01-01T00:00:00Z",
            "headSha": null,
            "failedChecks": [" lint "],
            "passed": false,
            "remarksThrough": "2026-01-01T00:00:00Z",
            "remarkIds": [],
            "conflicting": false,
            "wakes": 0
        });
        assert_eq!(
            normalize_watch(&input)
                .map(|value| serde_json::to_string(&value).unwrap())
                .as_deref(),
            Some(
                r#"{"startedAt":"2026-01-01T00:00:00Z","headSha":null,"failedChecks":["lint"],"passed":false,"passedChecks":[],"remarksThrough":"2026-01-01T00:00:00Z","remarkIds":[],"conflicting":false,"wakes":0}"#
            )
        );
    }

    #[test]
    fn keeps_every_optional_field_in_contract_order() {
        let input = json!({
            "until": "merged",
            "checksPending": true,
            "checksAwaitedSince": null,
            "awaitingBaseline": "checks",
            "wakes": 2,
            "mergeQueueRemovalId": null,
            "rebaseRequired": false,
            "conflicting": true,
            "remarkIds": ["r1"],
            "remarksThrough": "t",
            "approvalAnnounced": true,
            "awaitingApproval": ["https://ci/run/1"],
            "owedChecks": ["test"],
            "passedChecks": ["build"],
            "passed": true,
            "failedChecks": [],
            "headSha": " abc ",
            "startedAt": "t0"
        });
        assert_eq!(
            normalize_watch(&input)
                .map(|value| serde_json::to_string(&value).unwrap())
                .as_deref(),
            Some(
                r#"{"startedAt":"t0","headSha":"abc","failedChecks":[],"passed":true,"passedChecks":["build"],"owedChecks":["test"],"awaitingApproval":["https://ci/run/1"],"approvalAnnounced":true,"remarksThrough":"t","remarkIds":["r1"],"conflicting":true,"rebaseRequired":false,"mergeQueueRemovalId":null,"wakes":2,"awaitingBaseline":"checks","checksAwaitedSince":null,"checksPending":true,"until":"merged"}"#
            )
        );
    }

    #[test]
    fn rejects_what_node_rejects() {
        let base = json!({
            "startedAt": "2026-01-01T00:00:00Z",
            "headSha": null,
            "failedChecks": [" lint "],
            "passed": false,
            "remarksThrough": "2026-01-01T00:00:00Z",
            "remarkIds": [],
            "conflicting": false,
            "wakes": 0
        });
        let with = |key: &str, value: Value| {
            let mut input = base.clone();
            input.as_object_mut().unwrap().insert(key.to_owned(), value);
            input
        };
        assert_eq!(normalize_watch(&with("until", json!("checks"))), None);
        assert_eq!(normalize_watch(&with("wakes", json!(1.5))), None);
        assert_eq!(normalize_watch(&with("failedChecks", json!([""]))), None);
        assert_eq!(normalize_watch(&json!("not an object")), None);
    }
}
