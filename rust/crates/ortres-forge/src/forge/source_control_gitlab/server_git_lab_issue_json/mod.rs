#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabIssueJson.ts` lines 1–328.

use regex::Regex;
use serde_json::{Map, Value, json};

pub const PAGE_SIZE: i64 = 100;

pub type DecodeFailure = Value;

fn decode_failure() -> DecodeFailure {
    json!({"message": "SchemaError"})
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawUserSchema {
    pub id: Option<i64>,
    pub username: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawLabelRefSchema {
    Name(String),
    Detailed {
        name: String,
        color: Option<String>,
        description: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawIssueSchema {
    pub iid: i64,
    pub title: String,
    pub web_url: String,
    pub description: Option<String>,
    pub author: Option<RawUserSchema>,
    pub state: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub assignees: Option<Vec<RawUserSchema>>,
    pub labels: Option<Vec<RawLabelRefSchema>>,
    pub user_notes_count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawNoteSchema {
    pub id: i64,
    pub body: Option<String>,
    pub author: Option<RawUserSchema>,
    pub created_at: String,
    pub system: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLabelEventSchema {
    pub id: i64,
    pub action: String,
    pub created_at: String,
    pub user: Option<RawUserSchema>,
    /// `None` = `label` missing or null; `Some(Some(name))` = `{name}`; `Some(None)` = `{}`.
    pub label: Option<Option<Option<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawStateEventSchema {
    pub id: i64,
    pub state: String,
    pub created_at: String,
    pub user: Option<RawUserSchema>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLinkedMergeRequestSchema {
    pub iid: i64,
    pub title: String,
    pub web_url: String,
    pub state: Option<String>,
    pub draft: Option<bool>,
    pub work_in_progress: Option<bool>,
    /// `None` = references missing/null/object-without-full/null-full; `Some(full)`.
    pub references: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawProjectLabelSchema {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTemplateEntrySchema {
    pub key: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTemplateSchema {
    pub content: Option<String>,
}

fn object(value: &Value) -> Result<&Map<String, Value>, ()> {
    value.as_object().ok_or(())
}

fn required_string(obj: &Map<String, Value>, key: &str) -> Result<String, ()> {
    match obj.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        _ => Err(()),
    }
}

fn required_int(obj: &Map<String, Value>, key: &str) -> Result<i64, ()> {
    match obj.get(key) {
        Some(Value::Number(number)) => {
            if let Some(value) = number.as_i64() {
                Ok(value)
            } else if let Some(value) = number.as_f64()
                && value.fract() == 0.0
                && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&value)
            {
                Ok(value as i64)
            } else {
                Err(())
            }
        }
        _ => Err(()),
    }
}

/// `optional(Schema.Int)`: missing is fine, `null` is not.
fn optional_int(obj: &Map<String, Value>, key: &str) -> Result<Option<i64>, ()> {
    if !obj.contains_key(key) {
        return Ok(None);
    }
    required_int(obj, key).map(Some)
}

/// `optional(NullOr(Schema.Int))`.
fn optional_nullable_int(obj: &Map<String, Value>, key: &str) -> Result<Option<i64>, ()> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        _ => required_int(obj, key).map(Some),
    }
}

/// `optional(NullOr(Schema.String))`.
fn optional_nullable_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(()),
    }
}

/// `optional(Schema.String)` (not nullable).
fn optional_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    if !obj.contains_key(key) {
        return Ok(None);
    }
    required_string(obj, key).map(Some)
}

fn optional_bool(obj: &Map<String, Value>, key: &str) -> Result<Option<bool>, ()> {
    if !obj.contains_key(key) {
        return Ok(None);
    }
    match obj.get(key) {
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => Err(()),
    }
}

fn parse_raw_user(value: &Value) -> Result<RawUserSchema, ()> {
    let obj = object(value)?;
    Ok(RawUserSchema {
        id: optional_int(obj, "id")?,
        username: required_string(obj, "username")?,
        name: optional_nullable_string(obj, "name")?,
        avatar_url: optional_nullable_string(obj, "avatar_url")?,
    })
}

fn parse_optional_nullable_user(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Option<RawUserSchema>, ()> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => parse_raw_user(value).map(Some),
    }
}

fn parse_label_ref(value: &Value) -> Result<RawLabelRefSchema, ()> {
    match value {
        Value::String(name) => Ok(RawLabelRefSchema::Name(name.clone())),
        Value::Object(obj) => Ok(RawLabelRefSchema::Detailed {
            name: required_string(obj, "name")?,
            color: optional_nullable_string(obj, "color")?,
            description: optional_nullable_string(obj, "description")?,
        }),
        _ => Err(()),
    }
}

fn parse_issue(value: &Value) -> Result<RawIssueSchema, ()> {
    let obj = object(value)?;
    let assignees = match obj.get("assignees") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut users = Vec::with_capacity(items.len());
            for item in items {
                users.push(parse_raw_user(item)?);
            }
            Some(users)
        }
        Some(_) => return Err(()),
    };
    let labels = match obj.get("labels") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut refs = Vec::with_capacity(items.len());
            for item in items {
                refs.push(parse_label_ref(item)?);
            }
            Some(refs)
        }
        Some(_) => return Err(()),
    };
    Ok(RawIssueSchema {
        iid: required_int(obj, "iid")?,
        title: required_string(obj, "title")?,
        web_url: required_string(obj, "web_url")?,
        description: optional_nullable_string(obj, "description")?,
        author: parse_optional_nullable_user(obj, "author")?,
        state: optional_nullable_string(obj, "state")?,
        created_at: required_string(obj, "created_at")?,
        updated_at: required_string(obj, "updated_at")?,
        closed_at: optional_nullable_string(obj, "closed_at")?,
        assignees,
        labels,
        user_notes_count: optional_nullable_int(obj, "user_notes_count")?,
    })
}

fn parse_note(value: &Value) -> Result<RawNoteSchema, ()> {
    let obj = object(value)?;
    Ok(RawNoteSchema {
        id: required_int(obj, "id")?,
        body: optional_nullable_string(obj, "body")?,
        author: parse_optional_nullable_user(obj, "author")?,
        created_at: required_string(obj, "created_at")?,
        system: optional_bool(obj, "system")?,
    })
}

fn parse_label_event(value: &Value) -> Result<RawLabelEventSchema, ()> {
    let obj = object(value)?;
    let label = match obj.get("label") {
        None | Some(Value::Null) => None,
        Some(Value::Object(label)) => {
            let name = optional_string(label, "name")?;
            Some(Some(name))
        }
        Some(_) => return Err(()),
    };
    Ok(RawLabelEventSchema {
        id: required_int(obj, "id")?,
        action: required_string(obj, "action")?,
        created_at: required_string(obj, "created_at")?,
        user: parse_optional_nullable_user(obj, "user")?,
        label,
    })
}

fn parse_state_event(value: &Value) -> Result<RawStateEventSchema, ()> {
    let obj = object(value)?;
    Ok(RawStateEventSchema {
        id: required_int(obj, "id")?,
        state: required_string(obj, "state")?,
        created_at: required_string(obj, "created_at")?,
        user: parse_optional_nullable_user(obj, "user")?,
    })
}

fn parse_linked_merge_request(value: &Value) -> Result<RawLinkedMergeRequestSchema, ()> {
    let obj = object(value)?;
    let references = match obj.get("references") {
        None | Some(Value::Null) => None,
        Some(Value::Object(references)) => optional_nullable_string(references, "full")?,
        Some(_) => return Err(()),
    };
    Ok(RawLinkedMergeRequestSchema {
        iid: required_int(obj, "iid")?,
        title: required_string(obj, "title")?,
        web_url: required_string(obj, "web_url")?,
        state: optional_nullable_string(obj, "state")?,
        draft: optional_bool(obj, "draft")?,
        work_in_progress: optional_bool(obj, "work_in_progress")?,
        references,
    })
}

fn parse_project_label(value: &Value) -> Result<RawProjectLabelSchema, ()> {
    let obj = object(value)?;
    Ok(RawProjectLabelSchema {
        name: required_string(obj, "name")?,
        color: optional_nullable_string(obj, "color")?,
        description: optional_nullable_string(obj, "description")?,
    })
}

fn parse_template_entry(value: &Value) -> Result<RawTemplateEntrySchema, ()> {
    let obj = object(value)?;
    Ok(RawTemplateEntrySchema {
        key: required_string(obj, "key")?,
        name: optional_nullable_string(obj, "name")?,
    })
}

fn parse_template(value: &Value) -> Result<RawTemplateSchema, ()> {
    let obj = object(value)?;
    Ok(RawTemplateSchema {
        content: optional_nullable_string(obj, "content")?,
    })
}

fn parse_json(raw: &str) -> Result<Value, DecodeFailure> {
    serde_json::from_str(raw).map_err(|_| json!({"message": "ParseError"}))
}

pub fn decode_unknown_list(raw: &str) -> Result<Vec<Value>, DecodeFailure> {
    let value = parse_json(raw)?;
    match value {
        Value::Array(rows) => Ok(rows),
        _ => Err(decode_failure()),
    }
}

pub fn decode_issue(raw: &str) -> Result<RawIssueSchema, DecodeFailure> {
    parse_issue(&parse_json(raw)?).map_err(|_| decode_failure())
}

pub fn decode_issue_list(raw: &str) -> Result<Vec<RawIssueSchema>, DecodeFailure> {
    let value = parse_json(raw)?;
    let Value::Array(rows) = value else {
        return Err(decode_failure());
    };
    let mut issues = Vec::with_capacity(rows.len());
    for row in &rows {
        issues.push(parse_issue(row).map_err(|_| decode_failure())?);
    }
    Ok(issues)
}

pub fn decode_issue_entry(value: &Value) -> Result<RawIssueSchema, DecodeFailure> {
    parse_issue(value).map_err(|_| decode_failure())
}

pub fn decode_note_entry(value: &Value) -> Result<RawNoteSchema, DecodeFailure> {
    parse_note(value).map_err(|_| decode_failure())
}

pub fn decode_label_event_entry(value: &Value) -> Result<RawLabelEventSchema, DecodeFailure> {
    parse_label_event(value).map_err(|_| decode_failure())
}

pub fn decode_state_event_entry(value: &Value) -> Result<RawStateEventSchema, DecodeFailure> {
    parse_state_event(value).map_err(|_| decode_failure())
}

pub fn decode_linked_merge_request_entry(
    value: &Value,
) -> Result<RawLinkedMergeRequestSchema, DecodeFailure> {
    parse_linked_merge_request(value).map_err(|_| decode_failure())
}

pub fn decode_project_label_entry(value: &Value) -> Result<RawProjectLabelSchema, DecodeFailure> {
    parse_project_label(value).map_err(|_| decode_failure())
}

pub fn decode_user_entry(value: &Value) -> Result<RawUserSchema, DecodeFailure> {
    parse_raw_user(value).map_err(|_| decode_failure())
}

pub fn decode_template_entry(value: &Value) -> Result<RawTemplateEntrySchema, DecodeFailure> {
    parse_template_entry(value).map_err(|_| decode_failure())
}

pub fn decode_template(raw: &str) -> Result<RawTemplateSchema, DecodeFailure> {
    parse_template(&parse_json(raw)?).map_err(|_| decode_failure())
}

pub fn trimmed(value: Option<&str>) -> Option<String> {
    let text = value.map(js_trim).unwrap_or("");
    (!text.is_empty()).then(|| text.to_owned())
}

pub fn to_actor(raw: Option<&RawUserSchema>) -> Value {
    let Some(raw) = raw else {
        return Value::Null;
    };
    let Some(login) = trimmed(Some(&raw.username)) else {
        return Value::Null;
    };
    let mut actor = Map::new();
    actor.insert("login".to_owned(), Value::String(login));
    actor.insert(
        "name".to_owned(),
        trimmed(raw.name.as_deref()).map_or(Value::Null, Value::String),
    );
    actor.insert(
        "avatarUrl".to_owned(),
        trimmed(raw.avatar_url.as_deref()).map_or(Value::Null, Value::String),
    );
    Value::Object(actor)
}

pub fn to_labels(raw: Option<&[RawLabelRefSchema]>) -> Vec<Value> {
    let mut labels = Vec::new();
    for label in raw.unwrap_or(&[]) {
        match label {
            RawLabelRefSchema::Name(name) => {
                if let Some(name) = trimmed(Some(name)) {
                    let mut label = Map::new();
                    label.insert("name".to_owned(), Value::String(name));
                    label.insert("color".to_owned(), Value::Null);
                    labels.push(Value::Object(label));
                }
            }
            RawLabelRefSchema::Detailed {
                name,
                color,
                description,
            } => {
                if let Some(name) = trimmed(Some(name)) {
                    let mut label = Map::new();
                    label.insert("name".to_owned(), Value::String(name));
                    label.insert(
                        "color".to_owned(),
                        trimmed(color.as_deref()).map_or(Value::Null, Value::String),
                    );
                    label.insert(
                        "description".to_owned(),
                        trimmed(description.as_deref()).map_or(Value::Null, Value::String),
                    );
                    labels.push(Value::Object(label));
                }
            }
        }
    }
    labels
}

fn open_state() -> Value {
    json!({"category": "open", "name": "Open"})
}

fn closed_state() -> Value {
    json!({"category": "closed", "name": "Closed"})
}

pub fn issue_states() -> Vec<Value> {
    vec![open_state(), closed_state()]
}

fn to_summary(raw: &RawIssueSchema) -> Value {
    let state = if raw
        .state
        .as_deref()
        .map(|state| js_trim(state).to_lowercase() == "closed")
        .unwrap_or(false)
    {
        closed_state()
    } else {
        open_state()
    };
    let assignees: Vec<Value> = raw
        .assignees
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|user| {
            let actor = to_actor(Some(user));
            (!actor.is_null()).then_some(actor)
        })
        .collect();
    let mut summary = Map::new();
    summary.insert("key".to_owned(), Value::String(raw.iid.to_string()));
    summary.insert(
        "displayKey".to_owned(),
        Value::String(format!("#{}", raw.iid)),
    );
    summary.insert("title".to_owned(), Value::String(raw.title.clone()));
    summary.insert("url".to_owned(), Value::String(raw.web_url.clone()));
    summary.insert("author".to_owned(), to_actor(raw.author.as_ref()));
    summary.insert("state".to_owned(), state);
    summary.insert(
        "createdAt".to_owned(),
        Value::String(raw.created_at.clone()),
    );
    summary.insert(
        "updatedAt".to_owned(),
        Value::String(raw.updated_at.clone()),
    );
    summary.insert(
        "closedAt".to_owned(),
        trimmed(raw.closed_at.as_deref()).map_or(Value::Null, Value::String),
    );
    summary.insert("assignees".to_owned(), Value::Array(assignees));
    summary.insert(
        "labels".to_owned(),
        Value::Array(to_labels(raw.labels.as_deref())),
    );
    summary.insert(
        "commentCount".to_owned(),
        Value::from(raw.user_notes_count.unwrap_or(0).max(0)),
    );
    Value::Object(summary)
}

pub fn decode_issue_list_json(raw: &str) -> Result<Value, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let raw_count = rows.len();
    let mut items = Vec::new();
    for entry in &rows {
        if let Ok(issue) = decode_issue_entry(entry) {
            items.push(to_summary(&issue));
        }
    }
    Ok(json!({"items": items, "rawCount": raw_count}))
}

pub fn decode_issue_detail_list_json(raw: &str) -> Result<Value, DecodeFailure> {
    let issues = decode_issue_list(raw)?;
    let Some(issue) = issues.first() else {
        return Ok(Value::Null);
    };
    let Value::Object(mut detail) = to_summary(issue) else {
        return Err(decode_failure());
    };
    detail.insert(
        "body".to_owned(),
        Value::String(issue.description.clone().unwrap_or_default()),
    );
    Ok(Value::Object(detail))
}

pub fn decode_user_ids_json(raw: &str) -> Result<Vec<i64>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let mut ids = Vec::new();
    for entry in &rows {
        if let Ok(user) = decode_user_entry(entry)
            && let Some(id) = user.id
        {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub fn decode_created_issue_json(raw: &str) -> Result<Value, DecodeFailure> {
    let issue = decode_issue(raw)?;
    Ok(json!({"number": issue.iid, "url": issue.web_url}))
}

fn to_system_event(body: &str) -> Option<(String, Option<String>)> {
    let text = js_trim(body);
    if text == "closed" {
        return Some(("closed".to_owned(), None));
    }
    if text == "reopened" {
        return Some(("reopened".to_owned(), None));
    }
    if let Some(rest) = text.strip_prefix("assigned to ") {
        let rest = rest.strip_prefix('@').unwrap_or(rest);
        return Some(("assigned".to_owned(), trimmed(Some(rest))));
    }
    if let Some(rest) = text.strip_prefix("unassigned ") {
        let rest = rest.strip_prefix('@').unwrap_or(rest);
        return Some(("unassigned".to_owned(), trimmed(Some(rest))));
    }
    if let Some(rest) = text.strip_prefix("mentioned in ") {
        return Some(("referenced".to_owned(), trimmed(Some(rest))));
    }
    if text.starts_with("changed title") {
        let detail = Regex::new(r"\{\+(.+)\+\}")
            .ok()
            .and_then(|pattern| pattern.captures(text))
            .and_then(|captures| captures.get(1).map(|m| m.as_str().to_owned()));
        return Some(("renamed".to_owned(), trimmed(detail.as_deref())));
    }
    None
}

pub fn with_mention_reference(event: &Value, issue_url: &str, scope: &str) -> Value {
    if event.get("kind").and_then(Value::as_str) != Some("referenced") {
        return event.clone();
    }
    let detail = event.get("detail").and_then(Value::as_str).unwrap_or("");
    let Some(pattern) =
        Regex::new(r"^(?:merge request ([\w.\-/]*)!|issue ([\w.\-/]*)#)([1-9]\d*)$").ok()
    else {
        return event.clone();
    };
    let Some(captures) = pattern.captures(detail) else {
        return event.clone();
    };
    let project_url = issue_url.split("/-/").next().unwrap_or(issue_url);
    let scope_lower = scope.to_lowercase();
    if !project_url
        .to_lowercase()
        .ends_with(&format!("/{scope_lower}"))
    {
        return event.clone();
    }
    let merge_request_path = captures.get(1).map(|m| m.as_str());
    let issue_path = captures.get(2).map(|m| m.as_str());
    let digits = captures.get(3).map(|m| m.as_str()).unwrap_or("");
    let is_merge_request = merge_request_path.is_some();
    let path = merge_request_path.or(issue_path).unwrap_or("");
    let repository = if path.is_empty() {
        scope.to_owned()
    } else if path.contains('/') {
        path.to_owned()
    } else {
        let empty_prefix = Regex::new(r"[^/]*$")
            .ok()
            .map(|pattern| pattern.replace(scope, "").into_owned())
            .unwrap_or_default();
        format!("{empty_prefix}{path}")
    };
    let base = &project_url[..project_url.len().saturating_sub(scope.len())];
    let reference = json!({
        "repository": repository,
        "number": digits.parse::<i64>().unwrap_or(0),
        "kind": if is_merge_request { "pull-request" } else { "issue" },
        "url": format!("{base}{repository}/-/{}/{}", if is_merge_request { "merge_requests" } else { "issues" }, digits),
    });
    let mut output = event.as_object().cloned().unwrap_or_default();
    output.insert("reference".to_owned(), reference);
    Value::Object(output)
}

pub fn decode_issue_notes_json(raw: &str) -> Result<Value, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let raw_count = rows.len();
    let mut comments: Vec<Value> = Vec::new();
    let mut events: Vec<Value> = Vec::new();
    for entry in &rows {
        let Ok(value) = decode_note_entry(entry) else {
            continue;
        };
        let body = value.body.clone().unwrap_or_default();
        if value.system == Some(true) {
            let Some((kind, detail)) = to_system_event(&body) else {
                continue;
            };
            events.push(json!({
                "id": format!("note-{}", value.id),
                "kind": kind,
                "actor": to_actor(value.author.as_ref()),
                "createdAt": value.created_at,
                "detail": detail.map_or(Value::Null, Value::String),
            }));
            continue;
        }
        comments.push(json!({
            "id": value.id.to_string(),
            "author": to_actor(value.author.as_ref()),
            "body": body,
            "createdAt": value.created_at,
            "url": null,
        }));
    }
    Ok(json!({"comments": comments, "events": events, "rawCount": raw_count}))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn issue_json() -> Value {
        json!({
            "iid": 7, "title": "Bug", "web_url": "https://gitlab.example/g/p/-/issues/7",
            "description": " details ", "author": {"id": 2, "username": " alice ", "name": null, "avatar_url": " a.png "},
            "state": "closed", "created_at": "t0", "updated_at": "t1", "closed_at": " t2 ",
            "assignees": [{"username": "bob"}, {"username": "  "}],
            "labels": [" bug ", "", {"name": "Critical", "color": " #f00 ", "description": null}],
            "user_notes_count": -3
        })
    }

    #[test]
    fn decodes_issue_lists_skipping_unreadable_rows_and_keeping_raw_count() {
        let raw = serde_json::to_string(&json!([issue_json(), {"iid": 1}])).unwrap();
        let result = decode_issue_list_json(&raw).unwrap();
        assert_eq!(result["rawCount"], 2);
        assert_eq!(result["items"].as_array().unwrap().len(), 1);
        let item = &result["items"][0];
        assert_eq!(item["key"], "7");
        assert_eq!(item["displayKey"], "#7");
        assert_eq!(
            item["state"],
            json!({"category": "closed", "name": "Closed"})
        );
        assert_eq!(
            item["author"],
            json!({"login": "alice", "name": null, "avatarUrl": "a.png"})
        );
        assert_eq!(
            item["assignees"],
            json!([{"login": "bob", "name": null, "avatarUrl": null}])
        );
        assert_eq!(
            item["labels"],
            json!([{"name": "bug", "color": null}, {"name": "Critical", "color": "#f00", "description": null}])
        );
        assert_eq!(item["commentCount"], 0);
        assert_eq!(item["closedAt"], "t2");
        assert!(decode_issue_list_json("{}").is_err());
        assert!(decode_issue_list_json("nope").is_err());
    }

    #[test]
    fn decodes_issue_details_users_and_created_issues() {
        let raw = serde_json::to_string(&json!([issue_json()])).unwrap();
        let detail = decode_issue_detail_list_json(&raw).unwrap();
        assert_eq!(detail["body"], " details ");
        assert_eq!(decode_issue_detail_list_json("[]").unwrap(), Value::Null);
        assert_eq!(decode_issue_list_json("[]").unwrap()["items"], json!([]));

        let users =
            r#"[{"id":3,"username":"a"},{"username":"b"},{"id":4,"username":"c","name":null}]"#;
        assert_eq!(decode_user_ids_json(users).unwrap(), vec![3, 4]);
        let created =
            decode_created_issue_json(&serde_json::to_string(&issue_json()).unwrap()).unwrap();
        assert_eq!(
            created,
            json!({"number": 7, "url": "https://gitlab.example/g/p/-/issues/7"})
        );
    }

    #[test]
    fn decodes_open_state_trimmed_and_untrimmed() {
        let mut open = issue_json();
        open["state"] = json!(" opened ");
        let raw = serde_json::to_string(&json!([open])).unwrap();
        let result = decode_issue_list_json(&raw).unwrap();
        assert_eq!(
            result["items"][0]["state"],
            json!({"category": "open", "name": "Open"})
        );
        assert_eq!(
            issue_states(),
            vec![
                json!({"category":"open","name":"Open"}),
                json!({"category":"closed","name":"Closed"})
            ]
        );
        let missing_state = serde_json::to_string(
            &json!([{"iid":1,"title":"T","web_url":"u","created_at":"a","updated_at":"b"}]),
        )
        .unwrap();
        assert_eq!(
            decode_issue_list_json(&missing_state).unwrap()["items"][0]["state"]["category"],
            "open"
        );
        assert_eq!(trimmed(None), None);
        assert_eq!(trimmed(Some("  ")), None);
        assert_eq!(trimmed(Some(" x ")), Some("x".to_owned()));
    }

    #[test]
    fn decodes_notes_into_comments_and_system_events() {
        let raw = serde_json::to_string(&json!([
            {"id": 1, "body": " hello ", "author": {"username": "alice"}, "created_at": "t1"},
            {"id": 2, "body": "closed", "author": {"username": "alice"}, "created_at": "t2", "system": true},
            {"id": 3, "body": "reopened", "created_at": "t3", "system": true},
            {"id": 4, "body": "assigned to @bob", "created_at": "t4", "system": true},
            {"id": 5, "body": "unassigned bob", "created_at": "t5", "system": true},
            {"id": 6, "body": "mentioned in merge request group/proj!12", "created_at": "t6", "system": true},
            {"id": 7, "body": "changed title to {+New title+}", "created_at": "t7", "system": true},
            {"id": 8, "body": "added ~7 label", "created_at": "t8", "system": true},
            {"id": "bad", "created_at": "t9"}
        ]))
        .unwrap();
        let result = decode_issue_notes_json(&raw).unwrap();
        assert_eq!(result["rawCount"], 9);
        assert_eq!(result["comments"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["comments"][0],
            json!({"id": "1", "author": {"login": "alice", "name": null, "avatarUrl": null}, "body": " hello ", "createdAt": "t1", "url": null})
        );
        let events = result["events"].as_array().unwrap();
        assert_eq!(events.len(), 6);
        assert_eq!(
            events[0],
            json!({"id": "note-2", "kind": "closed", "actor": {"login": "alice", "name": null, "avatarUrl": null}, "createdAt": "t2", "detail": null})
        );
        assert_eq!(events[1]["kind"], "reopened");
        assert_eq!(events[2]["detail"], "bob");
        assert_eq!(events[3]["detail"], "bob");
        assert_eq!(events[4]["kind"], "referenced");
        assert_eq!(events[4]["detail"], "merge request group/proj!12");
        assert_eq!(
            events[5],
            json!({"id": "note-7", "kind": "renamed", "actor": null, "createdAt": "t7", "detail": "New title"})
        );
    }

    #[test]
    fn adds_mention_references_for_same_namespace_paths_and_ignores_others() {
        let event =
            json!({"id": "note-6", "kind": "referenced", "detail": "merge request sub/proj!42"});
        let with_reference = with_mention_reference(
            &event,
            "https://gitlab.example/org/issue-project/-/issues/1",
            "org/issue-project",
        );
        assert_eq!(
            with_reference["reference"],
            json!({"repository": "sub/proj", "number": 42, "kind": "pull-request", "url": "https://gitlab.example/sub/proj/-/merge_requests/42"})
        );
        let issue_ref = with_mention_reference(
            &json!({"kind": "referenced", "detail": "issue team/proj#7"}),
            "https://gitlab.example/org/app/-/issues/1",
            "org/app",
        );
        assert_eq!(issue_ref["reference"]["repository"], "team/proj");
        assert_eq!(issue_ref["reference"]["kind"], "issue");
        let same_path = with_mention_reference(
            &json!({"kind": "referenced", "detail": "merge request app!9"}),
            "https://gitlab.example/org/app/-/issues/1",
            "org/app",
        );
        assert_eq!(same_path["reference"]["repository"], "org/app");
        let other_scope = with_mention_reference(
            &event,
            "https://gitlab.example/other/project/-/issues/1",
            "org",
        );
        assert_eq!(other_scope, event);
        let other_kind = with_mention_reference(
            &json!({"kind": "closed", "detail": "merge request p!1"}),
            "https://gitlab.example/org/p/-/issues/1",
            "org",
        );
        assert_eq!(
            other_kind,
            json!({"kind": "closed", "detail": "merge request p!1"})
        );
    }

    #[test]
    fn decodes_labels_and_entry_validators() {
        assert_eq!(
            to_labels(Some(&[
                RawLabelRefSchema::Name(" bug ".to_owned()),
                RawLabelRefSchema::Name("  ".to_owned()),
                RawLabelRefSchema::Detailed {
                    name: " Critical ".to_owned(),
                    color: Some(" red ".to_owned()),
                    description: None
                },
            ])),
            vec![
                json!({"name": "bug", "color": null}),
                json!({"name": "Critical", "color": "red", "description": null}),
            ]
        );
        assert_eq!(
            decode_label_event_entry(
                &json!({"id": 1, "action": "add", "created_at": "t", "label": {"name": "bug"}})
            )
            .unwrap()
            .label,
            Some(Some(Some("bug".to_owned())))
        );
        assert_eq!(
            decode_label_event_entry(
                &json!({"id": 1, "action": "remove", "created_at": "t", "label": null})
            )
            .unwrap()
            .label,
            None
        );
        assert!(decode_linked_merge_request_entry(&json!({"iid": 1, "title": "MR", "web_url": "u", "draft": true, "references": {"full": "g/p!1"}})).is_ok());
        assert!(
            decode_project_label_entry(
                &json!({"name": "bug", "color": "#fff", "description": null})
            )
            .is_ok()
        );
        assert!(decode_template_entry(&json!({"key": "bug", "name": null})).is_ok());
        assert_eq!(
            decode_template(r#"{"content":null}"#).unwrap().content,
            None
        );
        assert!(decode_user_entry(&json!({"id": null, "username": "x"})).is_err());
        assert!(
            decode_note_entry(&json!({"id": 1, "body": "x", "created_at": "t", "system": null}))
                .is_err()
        );
        assert_eq!(PAGE_SIZE, 100);
    }
}
