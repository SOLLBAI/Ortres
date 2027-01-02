#![allow(dead_code)]

use serde_json::{Value, json};

use crate::server_git_lab_issue_json::{
    DecodeFailure, decode_label_event_entry, decode_linked_merge_request_entry,
    decode_project_label_entry, decode_template, decode_template_entry, decode_unknown_list,
    decode_user_entry, to_actor, trimmed,
};

fn to_pull_request_state(value: Option<&str>) -> &'static str {
    let normalized = value
        .and_then(|value| trimmed(Some(value)))
        .map(|value| value.to_lowercase());
    match normalized.as_deref() {
        Some("merged") => "merged",
        Some("closed") => "closed",
        _ => "open",
    }
}

pub fn decode_label_events_json(raw: &str) -> Result<Vec<Value>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    Ok(decode_label_event_rows(&rows))
}

/// `decodeLabelEventsJson` with the count of rows on the page, for paging.
pub fn decode_label_events_page_json(raw: &str) -> Result<Value, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    Ok(json!({
        "events": decode_label_event_rows(&rows),
        "rawCount": rows.len(),
    }))
}

fn decode_label_event_rows(rows: &[Value]) -> Vec<Value> {
    let mut events = Vec::new();
    for entry in rows {
        let Ok(event) = decode_label_event_entry(entry) else {
            continue;
        };
        let action = trimmed(Some(&event.action))
            .unwrap_or_default()
            .to_lowercase();
        if action != "add" && action != "remove" {
            continue;
        }
        let detail = match &event.label {
            Some(Some(Some(name))) => trimmed(Some(name)),
            _ => None,
        };
        events.push(json!({
            "id": format!("label-{}", event.id),
            "kind": if action == "add" { "labeled" } else { "unlabeled" },
            "actor": to_actor(event.user.as_ref()),
            "createdAt": event.created_at,
            "detail": detail,
        }));
    }
    events
}

pub fn decode_linked_merge_requests_json(
    raw: &str,
    closes_issue: bool,
) -> Result<Vec<Value>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let mut linked = Vec::new();
    for entry in &rows {
        let Ok(merge_request) = decode_linked_merge_request_entry(entry) else {
            continue;
        };
        let value = merge_request;
        let repository = trimmed(
            value
                .references
                .as_deref()
                .and_then(|full| full.split('!').next()),
        );
        let title = trimmed(Some(&value.title));
        let url = trimmed(Some(&value.web_url));
        let (Some(repository), Some(title), Some(url)) = (repository, title, url) else {
            continue;
        };
        if value.iid <= 0 {
            continue;
        }
        linked.push(json!({
            "repository": repository,
            "number": value.iid,
            "title": title,
            "url": url,
            "state": to_pull_request_state(value.state.as_deref()),
            "isDraft": value.draft.or(value.work_in_progress).unwrap_or(false),
            "closesIssue": closes_issue,
        }));
    }
    Ok(linked)
}

pub fn decode_project_labels_json(raw: &str) -> Result<Vec<Value>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let mut labels = Vec::new();
    for entry in &rows {
        let Ok(label) = decode_project_label_entry(entry) else {
            continue;
        };
        let Some(name) = trimmed(Some(&label.name)) else {
            continue;
        };
        labels.push(json!({
            "name": name,
            "color": trimmed(label.color.as_deref()),
            "description": label.description,
        }));
    }
    Ok(labels)
}

pub fn decode_project_members_json(raw: &str) -> Result<Vec<Value>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let mut members = Vec::new();
    for entry in &rows {
        let Ok(user) = decode_user_entry(entry) else {
            continue;
        };
        let Some(id) = user.id else {
            continue;
        };
        let Value::Object(mut actor) = to_actor(Some(&user)) else {
            continue;
        };
        actor.insert("id".to_owned(), Value::String(id.to_string()));
        members.push(Value::Object(actor));
    }
    Ok(members)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabTemplateEntry {
    pub key: String,
    pub name: String,
}

pub fn decode_template_entries_json(raw: &str) -> Result<Vec<GitLabTemplateEntry>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let mut templates = Vec::new();
    for entry in &rows {
        let Ok(template) = decode_template_entry(entry) else {
            continue;
        };
        let Some(key) = trimmed(Some(&template.key)) else {
            continue;
        };
        let name = trimmed(template.name.as_deref()).unwrap_or_else(|| key.clone());
        templates.push(GitLabTemplateEntry { key, name });
    }
    Ok(templates)
}

pub fn decode_template_json(
    entry: &GitLabTemplateEntry,
    raw: &str,
) -> Result<Value, DecodeFailure> {
    let template = decode_template(raw)?;
    Ok(json!({
        "key": entry.key,
        "name": entry.name,
        "about": "",
        "title": "",
        "body": template.content.unwrap_or_default(),
        "labels": [],
        "assignees": [],
    }))
}

pub const ISSUE_AWARD_EMOJI_GRAPHQL_QUERY: &str = r#"query($fullPath: ID!, $iid: String!, $cursor: String) {
  currentUser { username }
  project(fullPath: $fullPath) {
    mergeRequest: issue(iid: $iid) {
      notes(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes { id awardEmoji { nodes { name user { username } } } }
      }
    }
  }
}"#;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn decoders_propagate_list_failures() {
        assert_eq!(
            decode_label_events_json("{").unwrap_err(),
            json!({"message": "ParseError"})
        );
        assert_eq!(
            decode_label_events_json("{}").unwrap_err(),
            json!({"message": "SchemaError"})
        );
        assert_eq!(
            decode_linked_merge_requests_json("{}", false).unwrap_err(),
            json!({"message": "SchemaError"})
        );
        assert_eq!(
            decode_project_labels_json("{").unwrap_err(),
            json!({"message": "ParseError"})
        );
        assert_eq!(
            decode_project_members_json("{}").unwrap_err(),
            json!({"message": "SchemaError"})
        );
        assert_eq!(
            decode_template_entries_json("{").unwrap_err(),
            json!({"message": "ParseError"})
        );
    }

    #[test]
    fn decode_label_events_json_maps_add_and_remove() {
        let events = decode_label_events_json(
            &json!([
                {
                    "id": 1,
                    "action": " Add ",
                    "created_at": "2026-01-01T00:00:00Z",
                    "user": {"username": " alice ", "name": " Alice ", "avatar_url": " a.png "},
                    "label": {"name": " bug "}
                },
                {
                    "id": 2,
                    "action": "REMOVE",
                    "created_at": "2026-01-02T00:00:00Z",
                    "user": null,
                    "label": null
                },
                {
                    "id": 3,
                    "action": "add",
                    "created_at": "2026-01-03T00:00:00Z",
                    "label": {}
                },
                {
                    "id": 4,
                    "action": "update",
                    "created_at": "2026-01-04T00:00:00Z",
                    "label": {"name": "bug"}
                },
                {
                    "id": "invalid",
                    "action": "add",
                    "created_at": "2026-01-05T00:00:00Z"
                }
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                json!({
                    "id": "label-1",
                    "kind": "labeled",
                    "actor": {"login": "alice", "name": "Alice", "avatarUrl": "a.png"},
                    "createdAt": "2026-01-01T00:00:00Z",
                    "detail": "bug"
                }),
                json!({
                    "id": "label-2",
                    "kind": "unlabeled",
                    "actor": null,
                    "createdAt": "2026-01-02T00:00:00Z",
                    "detail": null
                }),
                json!({
                    "id": "label-3",
                    "kind": "labeled",
                    "actor": null,
                    "createdAt": "2026-01-03T00:00:00Z",
                    "detail": null
                }),
            ]
        );
    }

    #[test]
    fn to_pull_request_state_maps_merged_closed_and_default_open() {
        assert_eq!(to_pull_request_state(Some(" MERGED ")), "merged");
        assert_eq!(to_pull_request_state(Some("Closed")), "closed");
        assert_eq!(to_pull_request_state(Some("locked")), "open");
        assert_eq!(to_pull_request_state(Some("")), "open");
        assert_eq!(to_pull_request_state(None), "open");
    }

    #[test]
    fn decode_linked_merge_requests_json_maps_linked_merge_request() {
        let raw = json!([
            {
                "iid": 12,
                "title": " Fix bug ",
                "web_url": " https://gitlab.example.com/g/p/-/merge_requests/12 ",
                "state": " merged ",
                "draft": false,
                "work_in_progress": true,
                "references": {"full": " g/p!12 "}
            },
            {
                "iid": 13,
                "title": "MR",
                "web_url": "u",
                "state": "locked",
                "work_in_progress": true,
                "references": {"full": "g/p!13"}
            }
        ])
        .to_string();
        assert_eq!(
            decode_linked_merge_requests_json(&raw, true).unwrap(),
            vec![
                json!({
                    "repository": "g/p",
                    "number": 12,
                    "title": "Fix bug",
                    "url": "https://gitlab.example.com/g/p/-/merge_requests/12",
                    "state": "merged",
                    "isDraft": false,
                    "closesIssue": true
                }),
                json!({
                    "repository": "g/p",
                    "number": 13,
                    "title": "MR",
                    "url": "u",
                    "state": "open",
                    "isDraft": true,
                    "closesIssue": true
                }),
            ]
        );
        assert_eq!(
            decode_linked_merge_requests_json(&raw, false).unwrap()[0]["closesIssue"],
            json!(false)
        );
    }

    #[test]
    fn decode_linked_merge_requests_json_skips_invalid_entries() {
        let linked = decode_linked_merge_requests_json(
            &json!([
                {
                    "iid": 0,
                    "title": "MR",
                    "web_url": "u",
                    "references": {"full": "g/p!0"}
                },
                {
                    "iid": -1,
                    "title": "MR",
                    "web_url": "u",
                    "references": {"full": "g/p!-1"}
                },
                {"iid": 2, "title": "MR", "web_url": "u"},
                {
                    "iid": 3,
                    "title": "MR",
                    "web_url": "u",
                    "references": {"full": null}
                },
                {
                    "iid": 4,
                    "title": "   ",
                    "web_url": "u",
                    "references": {"full": "g/p!4"}
                },
                {
                    "iid": 5,
                    "title": "MR",
                    "web_url": " ",
                    "references": {"full": "g/p!5"}
                },
                {"iid": 6, "title": "MR"},
                {
                    "iid": 1,
                    "title": "MR",
                    "web_url": "u",
                    "references": {"full": "g/p!1"}
                }
            ])
            .to_string(),
            false,
        )
        .unwrap();
        assert_eq!(
            linked,
            vec![json!({
                "repository": "g/p",
                "number": 1,
                "title": "MR",
                "url": "u",
                "state": "open",
                "isDraft": false,
                "closesIssue": false
            })]
        );
    }

    #[test]
    fn decode_project_labels_json_maps_labels() {
        let labels = decode_project_labels_json(
            &json!([
                {"name": " bug ", "color": " #fff ", "description": " details "},
                {"name": "Critical", "color": null, "description": null},
                {"name": "no-desc"},
                {"name": "   ", "color": "red"},
                {"color": "red"}
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            labels,
            vec![
                json!({"name": "bug", "color": "#fff", "description": " details "}),
                json!({"name": "Critical", "color": null, "description": null}),
                json!({"name": "no-desc", "color": null, "description": null}),
            ]
        );
    }

    #[test]
    fn decode_project_members_json_maps_members_with_numeric_id() {
        let members = decode_project_members_json(
            &json!([
                {
                    "id": 7,
                    "username": " alice ",
                    "name": " Alice ",
                    "avatar_url": " a.png "
                },
                {"username": "bob"},
                {"id": null, "username": "bob"},
                {"id": 8, "username": "   "},
                {"id": 1}
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            members,
            vec![json!({
                "login": "alice",
                "name": "Alice",
                "avatarUrl": "a.png",
                "id": "7"
            })]
        );
    }

    #[test]
    fn decode_template_entries_json_maps_templates_and_falls_back_to_key() {
        let templates = decode_template_entries_json(
            &json!([
                {"key": " bug ", "name": " Bug report "},
                {"key": "feature", "name": null},
                {"key": "missing", "name": "  "},
                {"key": "  ", "name": "Dropped"},
                {"name": "No key"}
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            templates,
            vec![
                GitLabTemplateEntry {
                    key: "bug".into(),
                    name: "Bug report".into(),
                },
                GitLabTemplateEntry {
                    key: "feature".into(),
                    name: "feature".into(),
                },
                GitLabTemplateEntry {
                    key: "missing".into(),
                    name: "missing".into(),
                },
            ]
        );
    }

    #[test]
    fn decode_template_json_maps_template_body() {
        let entry = GitLabTemplateEntry {
            key: "bug".into(),
            name: "Bug report".into(),
        };
        assert_eq!(
            decode_template_json(&entry, r#"{"content":" body "}"#).unwrap(),
            json!({
                "key": "bug",
                "name": "Bug report",
                "about": "",
                "title": "",
                "body": " body ",
                "labels": [],
                "assignees": [],
            })
        );
        assert_eq!(
            decode_template_json(&entry, r#"{"content":null}"#).unwrap()["body"],
            json!("")
        );
        assert_eq!(
            decode_template_json(&entry, "{}").unwrap()["body"],
            json!("")
        );
        assert_eq!(
            decode_template_json(&entry, r#"{"content":1}"#).unwrap_err(),
            json!({"message": "SchemaError"})
        );
        assert_eq!(
            decode_template_json(&entry, "{").unwrap_err(),
            json!({"message": "ParseError"})
        );
    }

    #[test]
    fn issue_award_emoji_graphql_query_matches_ts_template() {
        let expected = "query($fullPath: ID!, $iid: String!, $cursor: String) {\n  currentUser { username }\n  project(fullPath: $fullPath) {\n    mergeRequest: issue(iid: $iid) {\n      notes(first: 100, after: $cursor) {\n        pageInfo { hasNextPage endCursor }\n        nodes { id awardEmoji { nodes { name user { username } } } }\n      }\n    }\n  }\n}";
        assert_eq!(ISSUE_AWARD_EMOJI_GRAPHQL_QUERY, expected);
        assert_eq!(crate::server_git_lab_issue_json::PAGE_SIZE, 100);
    }
}
