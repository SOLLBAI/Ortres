#![allow(dead_code)]
//! Port of packages/source-control-azure-devops/src/server/azureDevOpsIssueJson.ts lines 301-443
//! Part of X877 #2124

use serde_json::Value;

use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::DecodeFailure;

static CONTENT_BY_REACTION: &[(&str, &str)] = &[
    ("like", "thumbs-up"),
    ("dislike", "thumbs-down"),
    ("laugh", "laugh"),
    ("hooray", "hooray"),
    ("confused", "confused"),
    ("heart", "heart"),
    ("rocket", "rocket"),
    ("eyes", "eyes"),
];

fn content_by_reaction(reaction_type: &str) -> Option<&'static str> {
    for (key, content) in CONTENT_BY_REACTION {
        if *key == reaction_type.to_lowercase() {
            return Some(content);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueReaction {
    pub content: String,
    pub count: i64,
    pub actors: Vec<Value>,
    pub viewer_has_reacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct RawReaction {
    #[serde(rename = "type")]
    pub reaction_type: Option<String>,
    pub count: Option<i64>,
    #[serde(rename = "isCurrentUserEngaged")]
    pub is_current_user_engaged: Option<bool>,
}

pub fn to_reactions(raw: Option<&[RawReaction]>) -> Vec<IssueReaction> {
    let raws = match raw {
        Some(r) => r,
        None => return vec![],
    };
    let mut reactions = Vec::new();
    for reaction in raws {
        let Some(ref reaction_type) = reaction.reaction_type else {
            continue;
        };
        let content = match content_by_reaction(reaction_type) {
            Some(c) => c,
            None => continue,
        };
        let count = reaction.count.unwrap_or(0);
        if count <= 0 {
            continue;
        }
        reactions.push(IssueReaction {
            content: content.to_string(),
            count,
            actors: vec![],
            viewer_has_reacted: reaction.is_current_user_engaged.unwrap_or(false),
        });
    }
    reactions
}

#[derive(Debug, Clone)]
pub struct IssueComment {
    pub id: String,
    pub author: Option<Value>,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
    pub reactions: Vec<IssueReaction>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct RawComment {
    pub id: Option<i64>,
    #[serde(rename = "createdBy")]
    pub created_by: Option<Value>,
    pub text: Option<String>,
    #[serde(rename = "createdDate")]
    pub created_date: Option<String>,
    pub reactions: Option<Vec<RawReaction>>,
    #[serde(rename = "isDeleted")]
    pub is_deleted: Option<bool>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommentsPage {
    #[serde(default)]
    pub comments: Option<Vec<RawComment>>,
    #[serde(rename = "continuationToken")]
    pub continuation_token: Option<String>,
}

pub fn decode_comments_page(raw: &str) -> Result<CommentsPage, DecodeFailure> {
    serde_json::from_str(raw).map_err(|e| e.to_string())
}

pub fn decode_comment_entry(value: &Value) -> Result<RawComment, DecodeFailure> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}

pub fn decode_comments_json(
    raw: &str,
) -> Result<(Vec<IssueComment>, Option<String>), DecodeFailure> {
    let page = decode_comments_page(raw)?;
    let comments: Vec<IssueComment> = (page.comments.unwrap_or_default())
        .into_iter()
        .filter_map(|entry| {
            if entry.is_deleted == Some(true) {
                return None;
            }
            let id = entry.id?;
            Some(IssueComment {
                id: id.to_string(),
                author: None, // toActor conversion would need identity check
                body: entry.text.unwrap_or_default(),
                created_at: entry.created_date.unwrap_or_default(),
                url: None,
                reactions: to_reactions(entry.reactions.as_deref()),
            })
        })
        .collect();
    let next_cursor = page.continuation_token.and_then(|t| {
        let trimmed = t.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });
    Ok((comments, next_cursor))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
    pub old_value: Option<Value>,
    pub new_value: Option<Value>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Update {
    pub id: i64,
    #[serde(rename = "revisedDate")]
    pub revised_date: String,
    #[serde(rename = "revisedBy")]
    pub revised_by: Option<Value>,
    pub fields: Option<std::collections::HashMap<String, FieldChangeRaw>>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct FieldChangeRaw {
    #[serde(rename = "oldValue")]
    pub old_value: Option<Value>,
    #[serde(rename = "newValue")]
    pub new_value: Option<Value>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct UpdatesPage {
    #[serde(default)]
    pub value: Option<Vec<Value>>,
}

pub fn decode_updates_page(raw: &str) -> Result<UpdatesPage, DecodeFailure> {
    serde_json::from_str(raw).map_err(|e| e.to_string())
}

#[derive(Debug, Clone)]
pub struct IssueEvent {
    pub id: String,
    pub kind: String,
    pub actor: Option<Value>,
    pub created_at: String,
    pub detail: Option<String>,
}

fn to_issue_state(name: &str, closed: &std::collections::HashSet<String>) -> (String, String) {
    let trimmed = name.trim().to_string();
    let category = if closed.contains(&trimmed.to_lowercase()) {
        "closed"
    } else {
        "open"
    };
    (category.to_string(), trimmed)
}

fn to_labels(tags: Option<&str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut labels = Vec::new();
    if let Some(tags_str) = tags {
        for tag in tags_str.split(';') {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_lowercase()) {
                labels.push(trimmed.to_string());
            }
        }
    }
    labels
}

pub fn decode_updates_json(
    raw: &str,
    closed: &std::collections::HashSet<String>,
) -> Result<(Vec<IssueEvent>, usize), DecodeFailure> {
    let page = decode_updates_page(raw)?;
    let values = page.value.unwrap_or_default();
    let count = values.len();
    let mut events = Vec::new();
    for entry in values {
        let update: Update = match serde_json::from_value(entry) {
            Ok(u) => u,
            Err(_) => continue,
        };
        if update.id == 1 {
            continue;
        }
        let fields = update.fields.unwrap_or_default();
        let changed_date = fields
            .get("System.ChangedDate")
            .and_then(|f| f.new_value.as_ref())
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| update.revised_date.clone());
        let mut add_event = |kind: &str, detail: Option<String>| {
            events.push(IssueEvent {
                id: format!("update-{}-{}", update.id, events.len()),
                kind: kind.to_string(),
                actor: None,
                created_at: changed_date.clone(),
                detail,
            });
        };

        if let Some(state) = fields.get("System.State") {
            if let (Some(old_val), Some(new_val)) = (
                state.old_value.as_ref().and_then(|v| v.as_str()),
                state.new_value.as_ref().and_then(|v| v.as_str()),
            ) {
                let (was_cat, _) = to_issue_state(old_val, closed);
                let (now_cat, now_name) = to_issue_state(new_val, closed);
                if was_cat == now_cat {
                    add_event("state-changed", Some(now_name));
                } else if now_cat == "closed" {
                    add_event("closed", Some(now_name));
                } else {
                    add_event("reopened", Some(now_name));
                }
            }
        }

        if let Some(title) = fields.get("System.Title") {
            if let (Some(_), Some(new_val)) = (
                title.old_value.as_ref().and_then(|v| v.as_str()),
                title.new_value.as_ref().and_then(|v| v.as_str()),
            ) {
                add_event("renamed", Some(new_val.trim().to_string()));
            }
        }

        if let Some(tags) = fields.get("System.Tags") {
            let before = to_labels(tags.old_value.as_ref().and_then(|v| v.as_str()));
            let after = to_labels(tags.new_value.as_ref().and_then(|v| v.as_str()));
            for tag in &before {
                if !after.iter().any(|t| t == tag) {
                    add_event("unlabeled", Some(tag.clone()));
                }
            }
            for tag in &after {
                if !before.iter().any(|t| t == tag) {
                    add_event("labeled", Some(tag.clone()));
                }
            }
        }

        // AssignedTo handling simplified
        if let Some(assigned) = fields.get("System.AssignedTo") {
            let before = assigned
                .old_value
                .as_ref()
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string());
            let after = assigned
                .new_value
                .as_ref()
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string());
            if before != after {
                if let Some(b) = before {
                    if !b.is_empty() {
                        add_event("unassigned", Some(b));
                    }
                }
                if let Some(a) = after {
                    if !a.is_empty() {
                        add_event("assigned", Some(a));
                    }
                }
            }
        }
    }
    Ok((events, count))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let mut s = String::new();
    let mut bytes = input.as_bytes().iter().peekable();
    while let Some(&b) = bytes.next() {
        if b == b'%' {
            let hi = bytes.next().copied().unwrap_or(b'0');
            let lo = bytes.next().copied().unwrap_or(b'0');
            if let (Some(h), Some(l)) = (hex_val(hi), hex_val(lo)) {
                s.push((h * 16 + l) as char);
            } else {
                s.push('%');
                s.push(hi as char);
                s.push(lo as char);
            }
        } else {
            s.push(b as char);
        }
    }
    s
}

pub fn pull_request_number_of(relation: &Relation) -> Option<u64> {
    if relation.rel != "ArtifactLink" {
        return None;
    }
    let re = regex::Regex::new(r"^vstfs:///Git/PullRequestId/(.+)$").ok()?;
    let caps = re.captures(&relation.url)?;
    let path = caps.get(1)?.as_str();
    let decoded_final = percent_decode(path);
    let number_str = decoded_final.split('/').last()?;
    if regex::Regex::new(r"^[1-9]\d{0,9}$")
        .ok()?
        .is_match(number_str)
    {
        number_str.parse().ok()
    } else {
        None
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Relation {
    pub rel: String,
    pub url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_reactions_maps_content_and_counts() {
        let raw = vec![
            RawReaction {
                reaction_type: Some("like".to_string()),
                count: Some(2),
                is_current_user_engaged: Some(true),
            },
            RawReaction {
                reaction_type: Some("unknown".to_string()),
                count: Some(1),
                is_current_user_engaged: None,
            },
            RawReaction {
                reaction_type: Some("like".to_string()),
                count: Some(0),
                is_current_user_engaged: None,
            },
        ];
        let reactions = to_reactions(Some(&raw));
        assert_eq!(reactions.len(), 1);
        assert_eq!(reactions[0].content, "thumbs-up");
        assert_eq!(reactions[0].count, 2);
        assert!(reactions[0].viewer_has_reacted);
    }

    #[test]
    fn decode_comments_json_filters_deleted() {
        let raw = r#"{"comments": [{"id": 1, "text": "hi", "createdDate": "2024-01-01", "isDeleted": false}, {"id": 2, "text": "bye", "isDeleted": true}], "continuationToken": "  next  "} "#;
        let (comments, cursor) = decode_comments_json(raw).unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].id, "1");
        assert_eq!(cursor, Some("next".to_string()));
    }

    #[test]
    fn pull_request_number_of_parses_vstfs_url() {
        let relation = Relation {
            rel: "ArtifactLink".to_string(),
            url: "vstfs:///Git/PullRequestId/project/repo/123".to_string(),
        };
        assert_eq!(pull_request_number_of(&relation), Some(123));
        let relation2 = Relation {
            rel: "Other".to_string(),
            url: "vstfs:///Git/PullRequestId/project/repo/123".to_string(),
        };
        assert_eq!(pull_request_number_of(&relation2), None);
        let relation3 = Relation {
            rel: "ArtifactLink".to_string(),
            url: "https://example.com".to_string(),
        };
        assert_eq!(pull_request_number_of(&relation3), None);
    }

    #[test]
    fn decode_updates_json_counts_and_events() {
        let raw = r#"{"value": [{"id": 1, "revisedDate": "2024-01-01", "fields": {}}, {"id": 2, "revisedDate": "2024-01-02", "fields": {"System.State": {"oldValue": "Active", "newValue": "Closed"}}}, {"id": 3, "revisedDate": "2024-01-03", "fields": {"System.Title": {"oldValue": "old", "newValue": "new title"}}}] }"#;
        let closed: std::collections::HashSet<String> =
            ["closed"].iter().map(|s| s.to_string()).collect();
        let (events, count) = decode_updates_json(raw, &closed).unwrap();
        assert_eq!(count, 3);
        // id 1 skipped, so 2 events from id 2 and 3
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "closed");
        assert_eq!(events[1].kind, "renamed");
    }
}
