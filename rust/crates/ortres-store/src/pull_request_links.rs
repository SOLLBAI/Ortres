use serde_json::{Map, Value};

use crate::payload_scalars::{positive_int, trimmed_non_empty};
use crate::pull_request_snapshot::{normalize_snapshot, normalize_stack};
use crate::pull_request_watch::normalize_watch;

fn required_positive_int(object: &Map<String, Value>, key: &str) -> Option<Value> {
    Some(Value::from(positive_int(object.get(key)?)?))
}

fn nullable_field(
    object: &Map<String, Value>,
    key: &str,
    normalize: fn(&Value) -> Option<Value>,
) -> Option<Value> {
    let value = object.get(key)?;
    if value.is_null() {
        Some(Value::Null)
    } else {
        normalize(value)
    }
}

/// `ThreadLinkedPullRequest` decode then encode.
pub fn normalize_linked_pull_request(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let project_id = trimmed_non_empty(object.get("projectId")?)?;
    let repository = trimmed_non_empty(object.get("repository")?)?;
    let number = required_positive_int(object, "number")?;
    let url = trimmed_non_empty(object.get("url")?)?;
    let mut out = Map::new();
    out.insert("projectId".to_owned(), Value::String(project_id));
    out.insert("repository".to_owned(), Value::String(repository));
    out.insert("number".to_owned(), number);
    out.insert("url".to_owned(), Value::String(url));
    Some(Value::Object(out))
}

/// `ThreadPullRequestLink` decode then encode.
pub fn normalize_pull_request_link(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let host = trimmed_non_empty(object.get("host")?)?;
    let repository = trimmed_non_empty(object.get("repository")?)?;
    let number = required_positive_int(object, "number")?;
    let url = trimmed_non_empty(object.get("url")?)?;
    let repository_web_url = match object.get("repositoryWebUrl") {
        None => None,
        Some(value) => Some(trimmed_non_empty(value)?),
    };
    let source = match object.get("source")?.as_str()? {
        "manual" => "manual",
        "created" => "created",
        "agent" => "agent",
        "stack" => "stack",
        "stack-dismissed" => "stack-dismissed",
        _ => return None,
    };
    let linked_at = object.get("linkedAt")?.as_str()?.to_owned();
    let snapshot = nullable_field(object, "snapshot", normalize_snapshot)?;
    let stack = nullable_field(object, "stack", normalize_stack)?;
    let watch = match object.get("watch") {
        None => None,
        Some(value) => Some(normalize_watch(value)?),
    };
    let ended_watch = match object.get("endedWatch") {
        None => None,
        Some(value) => Some(normalize_watch(value)?),
    };
    let mut out = Map::new();
    out.insert("host".to_owned(), Value::String(host));
    out.insert("repository".to_owned(), Value::String(repository));
    out.insert("number".to_owned(), number);
    out.insert("url".to_owned(), Value::String(url));
    if let Some(repository_web_url) = repository_web_url {
        out.insert(
            "repositoryWebUrl".to_owned(),
            Value::String(repository_web_url),
        );
    }
    out.insert("source".to_owned(), Value::String(source.to_owned()));
    out.insert("linkedAt".to_owned(), Value::String(linked_at));
    out.insert("snapshot".to_owned(), snapshot);
    out.insert("stack".to_owned(), stack);
    if let Some(watch) = watch {
        out.insert("watch".to_owned(), watch);
    }
    if let Some(ended_watch) = ended_watch {
        out.insert("endedWatch".to_owned(), ended_watch);
    }
    Some(Value::Object(out))
}

/// `threadPullRequestsOf` for an already normalized thread payload.
/// `Some(list)` when it can answer; `None` when Node would build a legacy link.
pub fn thread_pull_requests_of(thread: &Value) -> Option<Value> {
    let Value::Object(object) = thread else {
        return Some(Value::Array(Vec::new()));
    };
    if let Some(pull_requests) = object.get("pullRequests") {
        return Some(pull_requests.clone());
    }
    match object.get("linkedPullRequest") {
        None | Some(Value::Null) => Some(Value::Array(Vec::new())),
        Some(_) => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rendered(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    #[test]
    fn normalizes_linked_pull_requests() {
        let input = json!({
            "projectId": " p1 ",
            "repository": "o/r",
            "number": 12,
            "url": "https://h/o/r/pull/12"
        });
        assert_eq!(
            rendered(&normalize_linked_pull_request(&input).expect("decodes")),
            rendered(&json!({
                "projectId": "p1",
                "repository": "o/r",
                "number": 12,
                "url": "https://h/o/r/pull/12"
            }))
        );
        let zero = json!({
            "projectId": "p1",
            "repository": "o/r",
            "number": 0,
            "url": "https://h/o/r/pull/12"
        });
        assert_eq!(normalize_linked_pull_request(&zero), None);
    }

    fn base_link() -> Value {
        json!({
            "host": "github.com",
            "repository": " o/r ",
            "number": 12,
            "url": "https://github.com/o/r/pull/12",
            "source": "agent",
            "linkedAt": "2026-01-01T00:00:00Z",
            "snapshot": null,
            "stack": null
        })
    }

    #[test]
    fn normalizes_pull_request_links() {
        assert_eq!(
            rendered(&normalize_pull_request_link(&base_link()).expect("decodes")),
            rendered(&json!({
                "host": "github.com",
                "repository": "o/r",
                "number": 12,
                "url": "https://github.com/o/r/pull/12",
                "source": "agent",
                "linkedAt": "2026-01-01T00:00:00Z",
                "snapshot": null,
                "stack": null
            }))
        );
    }

    #[test]
    fn normalizes_links_with_every_field_in_schema_order() {
        let w1 = json!({
            "startedAt": "2026-01-01T00:00:00Z",
            "headSha": null,
            "failedChecks": [" lint "],
            "passed": false,
            "remarksThrough": "2026-01-01T00:00:00Z",
            "remarkIds": [],
            "conflicting": false,
            "wakes": 0
        });
        let w2 = json!({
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
        let s = json!({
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
        let p = json!({
            "state": "open",
            "title": " Fix login ",
            "headBranch": " feat/login ",
            "baseBranch": "main",
            "isDraft": false,
            "updatedAt": "2026-01-02T00:00:00Z",
            "syncedAt": "2026-01-03T00:00:00.000Z",
            "extra": 1
        });
        let input = json!({
            "endedWatch": w1,
            "watch": w2,
            "stack": s,
            "snapshot": p,
            "linkedAt": "x",
            "source": "stack-dismissed",
            "repositoryWebUrl": " https://github.com/o/r ",
            "url": "u",
            "number": 3,
            "repository": "o/r",
            "host": "h"
        });
        assert_eq!(
            rendered(&normalize_pull_request_link(&input).expect("decodes")),
            rendered(&json!({
                "host": "h",
                "repository": "o/r",
                "number": 3,
                "url": "u",
                "repositoryWebUrl": "https://github.com/o/r",
                "source": "stack-dismissed",
                "linkedAt": "x",
                "snapshot": {
                    "state": "open",
                    "title": "Fix login",
                    "headBranch": "feat/login",
                    "baseBranch": "main",
                    "isDraft": false,
                    "updatedAt": "2026-01-02T00:00:00Z",
                    "syncedAt": "2026-01-03T00:00:00.000Z"
                },
                "stack": {
                    "kind": "native",
                    "id": "st1",
                    "number": 7,
                    "url": "https://h/x/7",
                    "base": "main",
                    "layers": [
                        {"number": 7, "headBranch": "a", "state": "open"},
                        {"number": 8, "headBranch": "b", "state": "merged"}
                    ]
                },
                "watch": {
                    "startedAt": "t0",
                    "headSha": "abc",
                    "failedChecks": [],
                    "passed": true,
                    "passedChecks": ["build"],
                    "owedChecks": ["test"],
                    "awaitingApproval": ["https://ci/run/1"],
                    "approvalAnnounced": true,
                    "remarksThrough": "t",
                    "remarkIds": ["r1"],
                    "conflicting": true,
                    "rebaseRequired": false,
                    "mergeQueueRemovalId": null,
                    "wakes": 2,
                    "awaitingBaseline": "checks",
                    "checksAwaitedSince": null,
                    "checksPending": true,
                    "until": "merged"
                },
                "endedWatch": {
                    "startedAt": "2026-01-01T00:00:00Z",
                    "headSha": null,
                    "failedChecks": ["lint"],
                    "passed": false,
                    "passedChecks": [],
                    "remarksThrough": "2026-01-01T00:00:00Z",
                    "remarkIds": [],
                    "conflicting": false,
                    "wakes": 0
                }
            }))
        );
    }

    #[test]
    fn rejects_invalid_links() {
        let mut bad_source = base_link();
        bad_source["source"] = json!("bot");
        assert_eq!(normalize_pull_request_link(&bad_source), None);

        let mut missing_snapshot = base_link();
        missing_snapshot
            .as_object_mut()
            .expect("object")
            .remove("snapshot");
        assert_eq!(normalize_pull_request_link(&missing_snapshot), None);

        let mut bad_watch = base_link();
        bad_watch["watch"] = json!({
            "startedAt": "2026-01-01T00:00:00Z",
            "headSha": null,
            "failedChecks": [" lint "],
            "passed": false,
            "remarksThrough": "2026-01-01T00:00:00Z",
            "remarkIds": [],
            "conflicting": false,
            "wakes": -1
        });
        assert_eq!(normalize_pull_request_link(&bad_watch), None);
    }

    #[test]
    fn picks_thread_pull_requests() {
        assert_eq!(
            thread_pull_requests_of(&json!({"pullRequests": []})),
            Some(json!([]))
        );
        assert_eq!(
            thread_pull_requests_of(&json!({
                "pullRequests": [],
                "linkedPullRequest": {
                    "projectId": "p1",
                    "repository": "o/r",
                    "number": 40,
                    "url": "u"
                }
            })),
            Some(json!([]))
        );
        assert_eq!(thread_pull_requests_of(&json!({})), Some(json!([])));
        assert_eq!(
            thread_pull_requests_of(&json!({"linkedPullRequest": null})),
            Some(json!([]))
        );
        assert_eq!(
            thread_pull_requests_of(&json!({
                "linkedPullRequest": {
                    "projectId": "p1",
                    "repository": "o/r",
                    "number": 40,
                    "url": "u"
                }
            })),
            None
        );
    }
}
