use crate::payload_scalars::{non_negative_int, trimmed_non_empty};
use serde_json::{Map, Value};

fn any_string(value: &Value) -> Option<String> {
    value.as_str().map(|s| s.to_owned())
}

fn list_value(value: &Value) -> Option<Vec<String>> {
    let arr = value.as_array()?;
    let mut out = Vec::new();
    for el in arr {
        let t = trimmed_non_empty(el)?;
        out.push(t);
    }
    Some(out)
}

fn optional_list(obj: &Map<String, Value>, key: &str) -> Option<Option<Vec<String>>> {
    match obj.get(key) {
        None => Some(None),
        Some(v) => {
            let list = list_value(v)?;
            Some(Some(list))
        }
    }
}

fn optional_bool(obj: &Map<String, Value>, key: &str) -> Option<Option<bool>> {
    match obj.get(key) {
        None => Some(None),
        Some(Value::Bool(b)) => Some(Some(*b)),
        Some(_) => None,
    }
}

pub fn normalize_watch(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;

    // 1. startedAt any string required
    let started_at = any_string(obj.get("startedAt")?)?;

    // 2. headSha null or trimmed_non_empty required
    let head_sha_raw = obj.get("headSha")?;
    let head_sha: Value = if head_sha_raw.is_null() {
        Value::Null
    } else {
        let s = trimmed_non_empty(head_sha_raw)?;
        Value::String(s)
    };

    // 3. failedChecks list required
    let failed_checks = list_value(obj.get("failedChecks")?)?;

    // 4. passed boolean required
    let passed = match obj.get("passed") {
        Some(Value::Bool(b)) => *b,
        _ => return None,
    };

    // 5. passedChecks list, default []
    let passed_checks = match obj.get("passedChecks") {
        None => vec![],
        Some(v) => list_value(v)?,
    };

    // 6. owedChecks, awaitingApproval optional lists
    let owed_checks = optional_list(obj, "owedChecks")?;
    let awaiting_approval = optional_list(obj, "awaitingApproval")?;

    // 7. approvalAnnounced optional bool
    let approval_announced = optional_bool(obj, "approvalAnnounced")?;

    // 8. remarksThrough any string required
    let remarks_through = any_string(obj.get("remarksThrough")?)?;

    // 9. remarkIds list required
    let remark_ids = list_value(obj.get("remarkIds")?)?;

    // 9b. reportedPreMergeFailures optional { remarkId, digest } of trimmed non-empty strings
    let reported_pre_merge_failures = match obj.get("reportedPreMergeFailures") {
        None => None,
        Some(value) => {
            let entry = value.as_object()?;
            let remark_id = trimmed_non_empty(entry.get("remarkId")?)?;
            let digest = trimmed_non_empty(entry.get("digest")?)?;
            Some((remark_id, digest))
        }
    };

    // 10. conflicting boolean required
    let conflicting = match obj.get("conflicting") {
        Some(Value::Bool(b)) => *b,
        _ => return None,
    };

    // 11. rebaseRequired optional bool
    let rebase_required = optional_bool(obj, "rebaseRequired")?;

    // 12. mergeQueueRemovalId optional null or trimmed_non_empty
    let merge_queue_removal_id = match obj.get("mergeQueueRemovalId") {
        None => None,
        Some(v) if v.is_null() => Some(None),
        Some(v) => {
            let s = trimmed_non_empty(v)?;
            Some(Some(s))
        }
    };

    // 13. wakes non_negative_int required
    let wakes = non_negative_int(obj.get("wakes")?)?;

    // 14. awaitingBaseline optional all or checks
    let awaiting_baseline = match obj.get("awaitingBaseline") {
        None => None,
        Some(v) => {
            let s = v.as_str()?;
            if s != "all" && s != "checks" {
                return None;
            }
            Some(Some(s.to_owned()))
        }
    };
    let awaiting_baseline: Option<String> = match awaiting_baseline {
        Some(v) => v,
        None => {
            if obj.contains_key("awaitingBaseline") {
                return None;
            }
            None
        }
    };

    // 15. checksAwaitedSince optional null or any string
    let checks_awaited_since = match obj.get("checksAwaitedSince") {
        None => None,
        Some(v) if v.is_null() => Some(None),
        Some(v) => {
            let s = v.as_str()?;
            Some(Some(s.to_owned()))
        }
    };

    // 16. checksPending optional boolean
    let checks_pending = optional_bool(obj, "checksPending")?;

    // 17. until optional exactly merged
    let until = match obj.get("until") {
        None => None,
        Some(v) => {
            let s = v.as_str()?;
            if s != "merged" {
                return None;
            }
            Some(Some(s.to_owned()))
        }
    };
    let until = match until {
        Some(v) => v,
        None => {
            if obj.contains_key("until") {
                return None;
            }
            None
        }
    };

    // 18. stoppedAt optional any string: Stop ended the watch
    let stopped_at = match obj.get("stoppedAt") {
        None => None,
        Some(v) => Some(any_string(v)?),
    };

    let mut out = Map::new();
    out.insert("startedAt".to_owned(), Value::String(started_at));
    out.insert("headSha".to_owned(), head_sha);
    out.insert(
        "failedChecks".to_owned(),
        Value::Array(failed_checks.into_iter().map(Value::String).collect()),
    );
    out.insert("passed".to_owned(), Value::Bool(passed));
    out.insert(
        "passedChecks".to_owned(),
        Value::Array(passed_checks.into_iter().map(Value::String).collect()),
    );
    if let Some(v) = owed_checks {
        out.insert(
            "owedChecks".to_owned(),
            Value::Array(v.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(v) = awaiting_approval {
        out.insert(
            "awaitingApproval".to_owned(),
            Value::Array(v.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(b) = approval_announced {
        out.insert("approvalAnnounced".to_owned(), Value::Bool(b));
    }
    out.insert("remarksThrough".to_owned(), Value::String(remarks_through));
    out.insert(
        "remarkIds".to_owned(),
        Value::Array(remark_ids.into_iter().map(Value::String).collect()),
    );
    if let Some((remark_id, digest)) = reported_pre_merge_failures {
        out.insert(
            "reportedPreMergeFailures".to_owned(),
            serde_json::json!({ "remarkId": remark_id, "digest": digest }),
        );
    }
    out.insert("conflicting".to_owned(), Value::Bool(conflicting));
    if let Some(b) = rebase_required {
        out.insert("rebaseRequired".to_owned(), Value::Bool(b));
    }
    if let Some(opt) = merge_queue_removal_id {
        match opt {
            Some(s) => {
                out.insert("mergeQueueRemovalId".to_owned(), Value::String(s));
            }
            None => {
                out.insert("mergeQueueRemovalId".to_owned(), Value::Null);
            }
        }
    }
    out.insert(
        "wakes".to_owned(),
        Value::Number(serde_json::Number::from(wakes as u64)),
    );
    if let Some(s) = awaiting_baseline {
        out.insert("awaitingBaseline".to_owned(), Value::String(s));
    }
    if let Some(opt) = checks_awaited_since {
        match opt {
            Some(s) => {
                out.insert("checksAwaitedSince".to_owned(), Value::String(s));
            }
            None => {
                out.insert("checksAwaitedSince".to_owned(), Value::Null);
            }
        }
    }
    if let Some(b) = checks_pending {
        out.insert("checksPending".to_owned(), Value::Bool(b));
    }
    if let Some(s) = until {
        out.insert("until".to_owned(), Value::String(s));
    }

    if let Some(stopped_at) = stopped_at {
        out.insert("stoppedAt".to_owned(), Value::String(stopped_at));
    }
    Some(Value::Object(out))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cases() {
        let input = json!({"startedAt":"2026-01-01T00:00:00Z","headSha":null,"failedChecks":[" lint "],"passed":false,"remarksThrough":"2026-01-01T00:00:00Z","remarkIds":[],"conflicting":false,"wakes":0});
        let expected = json!({"startedAt":"2026-01-01T00:00:00Z","headSha":null,"failedChecks":["lint"],"passed":false,"passedChecks":[],"remarksThrough":"2026-01-01T00:00:00Z","remarkIds":[],"conflicting":false,"wakes":0});
        assert_eq!(
            serde_json::to_string(&normalize_watch(&input).unwrap()).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );

        let input = json!({"until":"merged","checksPending":true,"checksAwaitedSince":null,"awaitingBaseline":"checks","wakes":2,"mergeQueueRemovalId":null,"rebaseRequired":false,"conflicting":true,"remarkIds":["r1"],"remarksThrough":"t","approvalAnnounced":true,"awaitingApproval":["https://ci/run/1"],"owedChecks":["test"],"passedChecks":["build"],"passed":true,"failedChecks":[],"headSha":" abc ","startedAt":"t0"});
        let expected = json!({"startedAt":"t0","headSha":"abc","failedChecks":[],"passed":true,"passedChecks":["build"],"owedChecks":["test"],"awaitingApproval":["https://ci/run/1"],"approvalAnnounced":true,"remarksThrough":"t","remarkIds":["r1"],"conflicting":true,"rebaseRequired":false,"mergeQueueRemovalId":null,"wakes":2,"awaitingBaseline":"checks","checksAwaitedSince":null,"checksPending":true,"until":"merged"});
        assert_eq!(
            serde_json::to_string(&normalize_watch(&input).unwrap()).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );

        let mut with_until_checks = input;
        with_until_checks["until"] = json!("checks");
        assert_eq!(normalize_watch(&with_until_checks), None);

        let with_float_wakes = json!({"startedAt":"t0","headSha":null,"failedChecks":[],"passed":false,"remarksThrough":"t","remarkIds":[],"conflicting":false,"wakes":1.5});
        assert_eq!(normalize_watch(&with_float_wakes), None);

        let with_empty_failed = json!({"startedAt":"t0","headSha":null,"failedChecks":[""],"passed":false,"remarksThrough":"t","remarkIds":[],"conflicting":false,"wakes":0});
        assert_eq!(normalize_watch(&with_empty_failed), None);
    }
}
