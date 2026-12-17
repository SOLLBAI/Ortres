//! Decode and re-encode a stored pull request snapshot and native stack, matching
//! `ThreadPullRequestSnapshot` and `ThreadPullRequestStack` in
//! `packages/contracts/src/threadPullRequest.ts`.

use serde_json::{Map, Value};

use crate::payload_scalars::{git_ref_name, non_negative_int, positive_int, trimmed_non_empty};

fn required_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    match object.get(key)? {
        Value::String(text) => Some(text.clone()),
        _ => None,
    }
}

fn required_nullable_string(object: &Map<String, Value>, key: &str) -> Option<Value> {
    match object.get(key)? {
        Value::Null => Some(Value::Null),
        Value::String(text) => Some(Value::String(text.clone())),
        _ => None,
    }
}

fn copy_optional_nullable_string(
    object: &Map<String, Value>,
    key: &str,
    out: &mut Map<String, Value>,
) -> Option<()> {
    if let Some(value) = object.get(key) {
        match value {
            Value::Null => {
                out.insert(key.to_string(), Value::Null);
            }
            Value::String(text) => {
                out.insert(key.to_string(), Value::String(text.clone()));
            }
            _ => return None,
        }
    }
    Some(())
}

fn copy_optional_literal(
    object: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
    nullable: bool,
    out: &mut Map<String, Value>,
) -> Option<()> {
    if let Some(value) = object.get(key) {
        match value {
            Value::Null if nullable => {
                out.insert(key.to_string(), Value::Null);
            }
            Value::String(text) if allowed.contains(&text.as_str()) => {
                out.insert(key.to_string(), Value::String(text.clone()));
            }
            _ => return None,
        }
    }
    Some(())
}

fn copy_optional_boolean(
    object: &Map<String, Value>,
    key: &str,
    out: &mut Map<String, Value>,
) -> Option<()> {
    if let Some(value) = object.get(key) {
        match value {
            Value::Bool(flag) => {
                out.insert(key.to_string(), Value::Bool(*flag));
            }
            _ => return None,
        }
    }
    Some(())
}

fn copy_optional_non_negative_int(
    object: &Map<String, Value>,
    key: &str,
    out: &mut Map<String, Value>,
) -> Option<()> {
    if let Some(value) = object.get(key) {
        let number = non_negative_int(value)?;
        out.insert(key.to_string(), Value::Number(number.into()));
    }
    Some(())
}

fn normalize_actor(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::Null),
        Value::Object(object) => {
            let mut actor = Map::new();
            if let Some(is_bot) = object.get("isBot") {
                match is_bot {
                    Value::Bool(flag) => {
                        actor.insert("isBot".to_string(), Value::Bool(*flag));
                    }
                    _ => return None,
                }
            }
            actor.insert(
                "login".to_string(),
                Value::String(trimmed_non_empty(object.get("login")?)?),
            );
            actor.insert(
                "name".to_string(),
                required_nullable_string(object, "name")?,
            );
            actor.insert(
                "avatarUrl".to_string(),
                required_nullable_string(object, "avatarUrl")?,
            );
            Some(Value::Object(actor))
        }
        _ => None,
    }
}

/// `ThreadPullRequestSnapshot` decode then encode. `None` when Node would reject it.
pub fn normalize_snapshot(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut out = Map::new();
    out.insert(
        "state".to_string(),
        Value::String(
            match object.get("state")?.as_str()? {
                "open" => "open",
                "closed" => "closed",
                "merged" => "merged",
                _ => return None,
            }
            .to_string(),
        ),
    );
    out.insert(
        "title".to_string(),
        Value::String(trimmed_non_empty(object.get("title")?)?),
    );
    out.insert(
        "headBranch".to_string(),
        Value::String(git_ref_name(object.get("headBranch")?)?),
    );
    out.insert(
        "baseBranch".to_string(),
        Value::String(git_ref_name(object.get("baseBranch")?)?),
    );
    out.insert(
        "isDraft".to_string(),
        Value::Bool(match object.get("isDraft")? {
            Value::Bool(flag) => *flag,
            _ => return None,
        }),
    );
    out.insert(
        "updatedAt".to_string(),
        required_nullable_string(object, "updatedAt")?,
    );
    out.insert(
        "syncedAt".to_string(),
        Value::String(required_string(object, "syncedAt")?),
    );
    copy_optional_nullable_string(object, "closedAt", &mut out)?;
    copy_optional_nullable_string(object, "mergedAt", &mut out)?;
    if let Some(author) = object.get("author") {
        out.insert("author".to_string(), normalize_actor(author)?);
    }
    copy_optional_non_negative_int(object, "additions", &mut out)?;
    copy_optional_non_negative_int(object, "deletions", &mut out)?;
    copy_optional_non_negative_int(object, "changedFiles", &mut out)?;
    copy_optional_literal(
        object,
        "reviewDecision",
        &["approved", "changes-requested", "review-required"],
        true,
        &mut out,
    )?;
    copy_optional_literal(
        object,
        "checksState",
        &["passing", "failing", "pending"],
        true,
        &mut out,
    )?;
    copy_optional_literal(
        object,
        "mergeability",
        &["mergeable", "conflicting", "unknown"],
        false,
        &mut out,
    )?;
    copy_optional_boolean(object, "rebaseRequired", &mut out)?;
    Some(Value::Object(out))
}

fn normalize_layer(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let number = positive_int(object.get("number")?)?;
    let head_branch = git_ref_name(object.get("headBranch")?)?;
    let state = match object.get("state")?.as_str()? {
        "open" => "open",
        "closed" => "closed",
        "merged" => "merged",
        _ => return None,
    };
    let mut out = Map::new();
    out.insert("number".to_string(), Value::Number(number.into()));
    out.insert("headBranch".to_string(), Value::String(head_branch));
    out.insert("state".to_string(), Value::String(state.to_string()));
    Some(Value::Object(out))
}

/// `ThreadPullRequestStack` decode then encode.
pub fn normalize_stack(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let kind = match object.get("kind")?.as_str()? {
        "native" => "native",
        _ => return None,
    };
    let id = trimmed_non_empty(object.get("id")?)?;
    let number = positive_int(object.get("number")?)?;
    let url = trimmed_non_empty(object.get("url")?)?;
    let base = git_ref_name(object.get("base")?)?;
    let layers = match object.get("layers")? {
        Value::Array(items) => items
            .iter()
            .map(normalize_layer)
            .collect::<Option<Vec<Value>>>()?,
        _ => return None,
    };
    let mut out = Map::new();
    out.insert("kind".to_string(), Value::String(kind.to_string()));
    out.insert("id".to_string(), Value::String(id));
    out.insert("number".to_string(), Value::Number(number.into()));
    out.insert("url".to_string(), Value::String(url));
    out.insert("base".to_string(), Value::String(base));
    out.insert("layers".to_string(), Value::Array(layers));
    Some(Value::Object(out))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn compact(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    fn snapshot_one() -> Value {
        json!({
            "state": "open",
            "title": " Fix login ",
            "headBranch": " feat/login ",
            "baseBranch": "main",
            "isDraft": false,
            "updatedAt": "2026-01-02T00:00:00Z",
            "syncedAt": "2026-01-03T00:00:00.000Z",
            "extra": 1
        })
    }

    #[test]
    fn decodes_and_reencodes_snapshots_in_contract_order() {
        let input = snapshot_one();
        assert_eq!(
            compact(&normalize_snapshot(&input).unwrap()),
            r#"{"state":"open","title":"Fix login","headBranch":"feat/login","baseBranch":"main","isDraft":false,"updatedAt":"2026-01-02T00:00:00Z","syncedAt":"2026-01-03T00:00:00.000Z"}"#
        );

        let full = json!({
            "rebaseRequired": true,
            "mergeability": "conflicting",
            "checksState": "failing",
            "reviewDecision": "approved",
            "changedFiles": 3,
            "deletions": 2,
            "additions": 10,
            "author": {
                "name": null,
                "login": " octo ",
                "avatarUrl": "https://a.test/x.png",
                "isBot": false
            },
            "mergedAt": null,
            "closedAt": "2026-01-04T00:00:00Z",
            "syncedAt": "s",
            "updatedAt": null,
            "isDraft": true,
            "baseBranch": "main",
            "headBranch": "x",
            "title": "T",
            "state": "merged"
        });
        assert_eq!(
            compact(&normalize_snapshot(&full).unwrap()),
            r#"{"state":"merged","title":"T","headBranch":"x","baseBranch":"main","isDraft":true,"updatedAt":null,"syncedAt":"s","closedAt":"2026-01-04T00:00:00Z","mergedAt":null,"author":{"isBot":false,"login":"octo","name":null,"avatarUrl":"https://a.test/x.png"},"additions":10,"deletions":2,"changedFiles":3,"reviewDecision":"approved","checksState":"failing","mergeability":"conflicting","rebaseRequired":true}"#
        );
    }

    #[test]
    fn keeps_unicode_whitespace_in_git_ref_names() {
        let mut input = snapshot_one();
        input["headBranch"] = json!("\u{a0}x");
        let expected = format!(
            r#"{{"state":"open","title":"Fix login","headBranch":"{}x","baseBranch":"main","isDraft":false,"updatedAt":"2026-01-02T00:00:00Z","syncedAt":"2026-01-03T00:00:00.000Z"}}"#,
            '\u{a0}'
        );
        assert_eq!(compact(&normalize_snapshot(&input).unwrap()), expected);
    }

    #[test]
    fn rejects_invalid_snapshots() {
        let mut state = snapshot_one();
        state["state"] = json!("draft");
        assert_eq!(normalize_snapshot(&state), None);

        let mut additions = snapshot_one();
        additions["additions"] = json!(-1);
        assert_eq!(normalize_snapshot(&additions), None);

        let mut title = snapshot_one();
        title["title"] = json!(" ");
        assert_eq!(normalize_snapshot(&title), None);

        let mut author = snapshot_one();
        author["author"] = json!({"login": "a"});
        assert_eq!(normalize_snapshot(&author), None);
    }

    #[test]
    fn decodes_and_reencodes_stacks_in_contract_order() {
        let input = json!({
            "kind": "native",
            "id": " st1 ",
            "number": 7,
            "url": "https://h/x/7",
            "base": "main",
            "layers": [
                {"number": 7, "headBranch": "a", "state": "open", "x": 1},
                {"state": "merged", "headBranch": "b", "number": 8}
            ]
        });
        assert_eq!(
            compact(&normalize_stack(&input).unwrap()),
            r#"{"kind":"native","id":"st1","number":7,"url":"https://h/x/7","base":"main","layers":[{"number":7,"headBranch":"a","state":"open"},{"number":8,"headBranch":"b","state":"merged"}]}"#
        );
    }

    #[test]
    fn rejects_invalid_stacks() {
        let input = json!({
            "kind": "native",
            "id": "st1",
            "number": 7,
            "url": "https://h/x/7",
            "base": "main",
            "layers": [{"number": 7, "headBranch": "a", "state": "open"}]
        });
        let mut kind = input.clone();
        kind["kind"] = json!("graphite");
        assert_eq!(normalize_stack(&kind), None);

        let mut layer = input;
        layer["layers"] = json!([{"number": 0, "headBranch": "a", "state": "open"}]);
        assert_eq!(normalize_stack(&layer), None);
    }
}
