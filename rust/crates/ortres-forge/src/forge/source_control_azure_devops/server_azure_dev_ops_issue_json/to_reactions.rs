#![allow(dead_code)]
//! Port of packages/source-control-azure-devops/src/server/azureDevOpsIssueJson.ts lines 301-443
//! Part of X877 #2124

use serde_json::Value;

pub use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::Relation;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::{
    ClosedStates, DecodeFailure, Identity, IdentityValue, to_actor, to_issue_state, to_labels,
    trimmed,
};

static CONTENT_BY_REACTION: &[(&str, &str)] = &[
    ("like", "thumbs-up"),
    ("dislike", "thumbs-down"),
    ("heart", "heart"),
    ("hooray", "hooray"),
    ("smile", "laugh"),
    ("confused", "confused"),
];

pub fn azure_dev_ops_reaction_type(content: &str) -> Option<&'static str> {
    CONTENT_BY_REACTION
        .iter()
        .find(|(_, mapped)| *mapped == content)
        .map(|(reaction, _)| *reaction)
}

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
    pub reaction_type: String,
    pub count: i64,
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
        let content = match content_by_reaction(&reaction.reaction_type) {
            Some(c) => c,
            None => continue,
        };
        let count = reaction.count;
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
    pub id: i64,
    #[serde(rename = "createdBy")]
    pub created_by: Option<Identity>,
    pub text: Option<String>,
    #[serde(rename = "createdDate")]
    pub created_date: String,
    pub reactions: Option<Vec<RawReaction>>,
    #[serde(rename = "isDeleted")]
    pub is_deleted: Option<bool>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CommentsPage {
    #[serde(default)]
    pub comments: Option<Vec<Value>>,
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
    let comments = page
        .comments
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| decode_comment_entry(entry).ok())
        .filter(|entry| entry.is_deleted != Some(true))
        .map(|entry| IssueComment {
            id: entry.id.to_string(),
            author: identity_actor(entry.created_by),
            body: entry.text.unwrap_or_default(),
            created_at: entry.created_date,
            url: None,
            reactions: to_reactions(entry.reactions.as_deref()),
        })
        .collect();
    Ok((comments, trimmed(page.continuation_token.as_deref())))
}

fn identity_actor(identity: Option<Identity>) -> Option<Value> {
    to_actor(identity.map(IdentityValue::Identity).as_ref())
}

fn identity_login(value: Option<&Value>) -> Option<String> {
    let identity: Option<IdentityValue> = serde_json::from_value(value?.clone()).ok()?;
    name_of(&to_actor(identity.as_ref())?, "login")
}

fn name_of(value: &Value, field: &str) -> Option<String> {
    value.get(field)?.as_str().map(str::to_owned)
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
    pub revised_by: Option<Identity>,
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

pub fn decode_updates_json(
    raw: &str,
    closed: &ClosedStates,
) -> Result<(Vec<IssueEvent>, usize), DecodeFailure> {
    let page = decode_updates_page(raw)?.value.unwrap_or_default();
    let count = page.len();
    let events = page
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Update>(entry).ok())
        .filter(|update| update.id != 1)
        .flat_map(|update| update_events(update, closed))
        .collect();
    Ok((events, count))
}

fn update_events(update: Update, closed: &ClosedStates) -> Vec<IssueEvent> {
    let id = update.id;
    let fields = update.fields.unwrap_or_default();
    // A revision is dated 9999-01-01 until the next one supersedes it.
    let created_at = fields
        .get("System.ChangedDate")
        .and_then(|change| text(&change.new_value))
        .map_or(update.revised_date, str::to_owned);
    let actor = identity_actor(update.revised_by);
    let mut events: Vec<IssueEvent> = Vec::new();
    let mut add = |kind: &str, detail: Option<String>| {
        events.push(IssueEvent {
            id: format!("update-{id}-{}", events.len()),
            kind: kind.to_owned(),
            actor: actor.clone(),
            created_at: created_at.clone(),
            detail,
        });
    };
    let changed = |field: &str| {
        let change = fields.get(field)?;
        Some((text(&change.old_value)?, text(&change.new_value)?))
    };
    if let Some((was, now)) = changed("System.State") {
        let was = to_issue_state(Some(was), closed);
        let now = to_issue_state(Some(now), closed);
        let kind = if was["category"] == now["category"] {
            "state-changed"
        } else if now["category"] == "closed" {
            "closed"
        } else {
            "reopened"
        };
        add(kind, name_of(&now, "name"));
    }
    if let Some((_, title)) = changed("System.Title") {
        add("renamed", trimmed(Some(title)));
    }
    if let Some(tags) = fields.get("System.Tags") {
        let before = to_labels(text(&tags.old_value));
        let after = to_labels(text(&tags.new_value));
        for tag in before.iter().filter(|tag| !after.contains(tag)) {
            add("unlabeled", name_of(tag, "name"));
        }
        for tag in after.iter().filter(|tag| !before.contains(tag)) {
            add("labeled", name_of(tag, "name"));
        }
    }
    if let Some(assigned) = fields.get("System.AssignedTo") {
        let before = identity_login(assigned.old_value.as_ref());
        let after = identity_login(assigned.new_value.as_ref());
        if before != after {
            if before.is_some() {
                add("unassigned", before);
            }
            if after.is_some() {
                add("assigned", after);
            }
        }
    }
    events
}

fn text(value: &Option<Value>) -> Option<&str> {
    value.as_ref()?.as_str()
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
    let number_str = decoded_final.split('/').next_back()?;
    if regex::Regex::new(r"^[1-9]\d{0,9}$")
        .ok()?
        .is_match(number_str)
    {
        number_str.parse().ok()
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn to_reactions_maps_content_and_counts() {
        let raw = vec![
            RawReaction {
                reaction_type: "like".to_string(),
                count: 2,
                is_current_user_engaged: Some(true),
            },
            RawReaction {
                reaction_type: "unknown".to_string(),
                count: 1,
                is_current_user_engaged: None,
            },
            RawReaction {
                reaction_type: "like".to_string(),
                count: 0,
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
