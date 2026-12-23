#![allow(dead_code)]
//! Port of `packages/source-control-azure-devops/src/server/azureDevOpsIssueJson.ts` part 1.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use ortres_shared::js_text::js_trim;

pub type ClosedStates = HashSet<String>;

pub static STOCK_CLOSED_STATES: LazyLock<ClosedStates> = LazyLock::new(|| {
    ["closed", "done", "removed", "resolved", "completed"]
        .into_iter()
        .map(str::to_owned)
        .collect()
});

pub static FINISHED_CATEGORIES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| ["Resolved", "Completed", "Removed"].into_iter().collect());

pub static STOCK_STATES: LazyLock<Vec<Value>> = LazyLock::new(|| {
    vec![
        json!({"category": "open", "name": "New"}),
        json!({"category": "open", "name": "To Do"}),
        json!({"category": "open", "name": "Active"}),
        json!({"category": "open", "name": "Doing"}),
        json!({"category": "closed", "name": "Resolved"}),
        json!({"category": "closed", "name": "Done"}),
        json!({"category": "closed", "name": "Closed"}),
        json!({"category": "closed", "name": "Removed"}),
    ]
});

pub type WorkItemTypes = Vec<Value>;

pub fn closed_state_names(types: &WorkItemTypes) -> ClosedStates {
    let mut names = Vec::new();
    for work_item_type in types {
        let Some(states) = work_item_type.get("states").and_then(Value::as_array) else {
            continue;
        };
        for state in states {
            let category = state.get("category").and_then(Value::as_str).unwrap_or("");
            if FINISHED_CATEGORIES.contains(category)
                && let Some(name) = state.get("name").and_then(Value::as_str)
            {
                names.push(name.to_lowercase());
            }
        }
    }
    if names.is_empty() {
        STOCK_CLOSED_STATES.clone()
    } else {
        names.into_iter().collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub unique_name: Option<String>,
    #[serde(default)]
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IdentityValue {
    Identity(Identity),
    String(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fields {
    #[serde(rename = "System.CommentCount", default)]
    pub system_comment_count: Option<i64>,
    #[serde(rename = "System.Title", default)]
    pub system_title: Option<String>,
    #[serde(rename = "System.State", default)]
    pub system_state: Option<String>,
    #[serde(rename = "System.CreatedDate", default)]
    pub system_created_date: Option<String>,
    #[serde(rename = "System.ChangedDate", default)]
    pub system_changed_date: Option<String>,
    #[serde(rename = "Microsoft.VSTS.Common.ClosedDate", default)]
    pub closed_date: Option<String>,
    #[serde(rename = "System.Description", default)]
    pub system_description: Option<String>,
    #[serde(rename = "Microsoft.VSTS.TCM.ReproSteps", default)]
    pub repro_steps: Option<String>,
    #[serde(rename = "System.Tags", default)]
    pub system_tags: Option<String>,
    #[serde(rename = "System.TeamProject", default)]
    pub system_team_project: Option<String>,
    #[serde(rename = "System.WorkItemType", default)]
    pub system_work_item_type: Option<String>,
    #[serde(rename = "System.CreatedBy", default)]
    pub system_created_by: Option<IdentityValue>,
    #[serde(rename = "System.AssignedTo", default)]
    pub system_assigned_to: Option<IdentityValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    pub rel: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: i64,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub fields: Option<Fields>,
    #[serde(default)]
    pub relations: Option<Vec<Relation>>,
}

pub fn decode_work_item_entry(value: &Value) -> Result<WorkItem, DecodeFailure> {
    serde_json::from_value(value.clone()).map_err(|error| error.to_string())
}

pub type DecodeFailure = String;

#[derive(Deserialize)]
struct WorkItemListPage {
    #[serde(default)]
    value: Option<Vec<Value>>,
}

pub fn decode_work_item_list(raw: &str) -> Result<Vec<Value>, DecodeFailure> {
    let page: WorkItemListPage = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    Ok(page.value.unwrap_or_default())
}

pub fn decode_work_item(raw: &str) -> Result<WorkItem, DecodeFailure> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

pub(crate) fn trimmed(value: Option<&str>) -> Option<String> {
    let text = value.map(js_trim).unwrap_or("");
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

pub(crate) fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if unreserved {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let haystack_lower = haystack.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    haystack_lower.find(&needle_lower)
}

fn browser_url(api_url: Option<&str>, id: i64, project: Option<&str>) -> Option<String> {
    let api_url = api_url?;
    let project = project?;
    let lower = api_url.to_ascii_lowercase();
    let scheme_len = if lower.starts_with("https://") {
        8
    } else if lower.starts_with("http://") {
        7
    } else {
        return None;
    };
    let host_end = api_url[scheme_len..].find('/')? + scheme_len;
    let host = &api_url[scheme_len..host_end];
    if host.is_empty() {
        return None;
    }
    let origin = &api_url[..host_end];
    let suffix = "/_apis/wit/workItems/";
    let suffix_start = find_case_insensitive(&api_url[host_end..], suffix)? + host_end;
    let before = &api_url[host_end..suffix_start];
    let segments: Vec<&str> = before
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() > 2 {
        return None;
    }
    let organization = segments.first().copied();
    let base = if host.to_ascii_lowercase().ends_with(".visualstudio.com") {
        origin.to_owned()
    } else {
        let organization = organization?;
        format!("{origin}/{organization}")
    };
    Some(format!(
        "{base}/{}/_workitems/edit/{id}",
        encode_uri_component(project)
    ))
}

pub(crate) fn to_actor(value: Option<&IdentityValue>) -> Option<Value> {
    let value = value?;
    match value {
        IdentityValue::String(value) => {
            let login = trimmed(Some(value))?;
            Some(json!({"login": login, "name": null, "avatarUrl": null}))
        }
        IdentityValue::Identity(identity) => {
            let login = trimmed(identity.unique_name.as_deref())
                .or_else(|| trimmed(identity.display_name.as_deref()))?;
            Some(json!({
                "login": login,
                "name": trimmed(identity.display_name.as_deref()),
                "avatarUrl": trimmed(identity.image_url.as_deref()),
            }))
        }
    }
}

pub(crate) fn to_issue_state(name: Option<&str>, closed: &ClosedStates) -> Value {
    let state = trimmed(name).unwrap_or_else(|| "New".to_owned());
    let category = if closed.contains(&state.to_lowercase()) {
        "closed"
    } else {
        "open"
    };
    json!({"category": category, "name": state})
}

pub(crate) fn to_labels(tags: Option<&str>) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut labels = Vec::new();
    for tag in tags.unwrap_or("").split(';') {
        if let Some(name) = trimmed(Some(tag))
            && seen.insert(name.clone())
        {
            labels.push(json!({"name": name, "color": null}));
        }
    }
    labels
}

pub type BodyField = &'static str;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureDevOpsWorkItem {
    pub key: String,
    pub display_key: String,
    pub title: String,
    pub url: String,
    pub author: Option<Value>,
    pub state: Value,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub assignees: Vec<Value>,
    pub labels: Vec<Value>,
    pub comment_count: i64,
    pub body: String,
    pub body_field: BodyField,
    pub project: Option<String>,
    pub work_item_type: Option<String>,
    pub relations: Vec<Relation>,
}

fn body_field_of(fields: &Fields) -> BodyField {
    let bug = trimmed(fields.system_work_item_type.as_deref())
        .map(|value| value.to_lowercase() == "bug")
        .unwrap_or(false);
    let description_missing = trimmed(fields.system_description.as_deref()).is_none();
    let repro_present = trimmed(fields.repro_steps.as_deref()).is_some();
    if description_missing && (bug || repro_present) {
        "Microsoft.VSTS.TCM.ReproSteps"
    } else {
        "System.Description"
    }
}

/// `None` for a row this cannot place: no title, no dates, or no project to build a link from.
fn to_work_item(raw: WorkItem, closed: &ClosedStates) -> Option<AzureDevOpsWorkItem> {
    let fields = raw.fields.unwrap_or_default();
    let title = trimmed(fields.system_title.as_deref())?;
    let created_at = trimmed(fields.system_created_date.as_deref())?;
    let updated_at =
        trimmed(fields.system_changed_date.as_deref()).unwrap_or_else(|| created_at.clone());
    let project = trimmed(fields.system_team_project.as_deref());
    let url = browser_url(raw.url.as_deref(), raw.id, project.as_deref())?;
    if raw.id <= 0 {
        return None;
    }
    let body_field = body_field_of(&fields);
    let body = if body_field == "System.Description" {
        &fields.system_description
    } else {
        &fields.repro_steps
    };
    Some(AzureDevOpsWorkItem {
        key: raw.id.to_string(),
        display_key: format!("#{}", raw.id),
        title,
        url,
        author: to_actor(fields.system_created_by.as_ref()),
        state: to_issue_state(fields.system_state.as_deref(), closed),
        created_at,
        updated_at,
        closed_at: trimmed(fields.closed_date.as_deref()),
        assignees: to_actor(fields.system_assigned_to.as_ref())
            .into_iter()
            .collect(),
        labels: to_labels(fields.system_tags.as_deref()),
        comment_count: fields.system_comment_count.unwrap_or(0).max(0),
        body: body.clone().unwrap_or_default(),
        body_field,
        project,
        work_item_type: trimmed(fields.system_work_item_type.as_deref()),
        relations: raw.relations.unwrap_or_default(),
    })
}

/// The states a work item can be in: its own type's, in the order Azure lists them. The item's
/// current state is always among them, even when the stock list stands in.
pub fn work_item_states(types: &WorkItemTypes, item: &AzureDevOpsWorkItem) -> Vec<Value> {
    let wanted = item.work_item_type.as_deref().map(str::to_lowercase);
    let own: Vec<Value> = types
        .iter()
        .find(|entry| {
            wanted.is_some()
                && entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_lowercase)
                    == wanted
        })
        .and_then(|entry| entry.get("states"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|state| {
            let name = trimmed(state.get("name").and_then(Value::as_str))?;
            let category = state.get("category").and_then(Value::as_str).unwrap_or("");
            let category = if FINISHED_CATEGORIES.contains(category) {
                "closed"
            } else {
                "open"
            };
            Some(json!({"category": category, "name": name}))
        })
        .collect();
    let mut states = if own.is_empty() {
        STOCK_STATES.clone()
    } else {
        own
    };
    if !states
        .iter()
        .any(|state| state.get("name") == item.state.get("name"))
    {
        states.push(item.state.clone());
    }
    states
}

/// The `{ count, value }` page `wit/workitemsbatch` answers; a row this cannot place is skipped.
pub fn decode_work_items_json(
    raw: &str,
    closed: &ClosedStates,
) -> Result<Vec<AzureDevOpsWorkItem>, DecodeFailure> {
    Ok(decode_work_item_list(raw)?
        .iter()
        .filter_map(|entry| to_work_item(decode_work_item_entry(entry).ok()?, closed))
        .collect())
}

/// `None` where az answered with a work item this cannot place.
pub fn decode_work_item_json(
    raw: &str,
    closed: &ClosedStates,
) -> Result<Option<AzureDevOpsWorkItem>, DecodeFailure> {
    decode_work_item(raw).map(|item| to_work_item(item, closed))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn closed_state_names_use_finished_categories_or_stock_states() {
        assert_eq!(closed_state_names(&vec![]), STOCK_CLOSED_STATES.clone());
        let types = vec![json!({
            "name": "Custom",
            "states": [
                {"name": "Done", "category": "Completed"},
                {"name": "Doing", "category": "In Progress"},
                {"name": "Gone", "category": "Removed"}
            ]
        })];
        let closed = closed_state_names(&types);
        assert_eq!(
            closed,
            HashSet::from(["done".to_owned(), "gone".to_owned()])
        );
    }

    #[test]
    fn trimmed_returns_none_for_blank_values() {
        assert_eq!(trimmed(Some("  value  ")), Some("value".to_owned()));
        assert_eq!(trimmed(Some("   ")), None);
        assert_eq!(trimmed(None), None);
    }

    #[test]
    fn browser_url_builds_board_links_for_new_and_legacy_hosts() {
        assert_eq!(
            browser_url(
                Some("https://dev.azure.com/org/project/_apis/wit/workItems/123"),
                123,
                Some("My Project")
            ),
            Some("https://dev.azure.com/org/My%20Project/_workitems/edit/123".to_owned())
        );
        assert_eq!(
            browser_url(
                Some("https://org.visualstudio.com/project/_apis/wit/workItems/9"),
                9,
                Some("project")
            ),
            Some("https://org.visualstudio.com/project/_workitems/edit/9".to_owned())
        );
        assert_eq!(
            browser_url(
                Some("https://dev.azure.com/_apis/wit/workItems/1"),
                1,
                Some("project")
            ),
            None
        );
        assert_eq!(
            browser_url(Some("https://example.com/x"), 1, Some("project")),
            None
        );
        assert_eq!(browser_url(None, 1, Some("project")), None);
        assert_eq!(
            browser_url(
                Some("https://dev.azure.com/org/project/_apis/wit/workItems/1"),
                1,
                None
            ),
            None
        );
    }

    #[test]
    fn actor_conversion_handles_string_identity_and_missing_values() {
        assert_eq!(to_actor(None), None);
        assert_eq!(
            to_actor(Some(&IdentityValue::String(
                "  Name <n@example.com> ".to_owned()
            ))),
            Some(json!({"login": "Name <n@example.com>", "name": null, "avatarUrl": null}))
        );
        let identity = IdentityValue::Identity(Identity {
            display_name: Some("Display".to_owned()),
            unique_name: Some(" unique ".to_owned()),
            image_url: Some(" https://img ".to_owned()),
        });
        assert_eq!(
            to_actor(Some(&identity)),
            Some(json!({"login": "unique", "name": "Display", "avatarUrl": "https://img"}))
        );
        let display_only = IdentityValue::Identity(Identity {
            display_name: Some("Display".to_owned()),
            ..Identity::default()
        });
        assert_eq!(
            to_actor(Some(&display_only)),
            Some(json!({"login": "Display", "name": "Display", "avatarUrl": null}))
        );
        assert_eq!(
            to_actor(Some(&IdentityValue::String("   ".to_owned()))),
            None
        );
    }

    #[test]
    fn issue_state_uses_default_new_and_closed_names() {
        let closed = STOCK_CLOSED_STATES.clone();
        assert_eq!(
            to_issue_state(Some(" Done "), &closed),
            json!({"category": "closed", "name": "Done"})
        );
        assert_eq!(
            to_issue_state(Some("Active"), &closed),
            json!({"category": "open", "name": "Active"})
        );
        assert_eq!(
            to_issue_state(None, &closed),
            json!({"category": "open", "name": "New"})
        );
    }

    #[test]
    fn labels_split_trim_dedupe_and_have_no_colour() {
        assert_eq!(
            to_labels(Some("one; two ; ; one;Three")),
            vec![
                json!({"name": "one", "color": null}),
                json!({"name": "two", "color": null}),
                json!({"name": "Three", "color": null}),
            ]
        );
        assert_eq!(to_labels(None), Vec::<Value>::new());
    }

    #[test]
    fn body_field_prefers_repro_steps_only_for_bugs_or_when_description_is_missing() {
        let fields = |description: Option<&str>, repro: Option<&str>, kind: Option<&str>| Fields {
            system_description: description.map(str::to_owned),
            repro_steps: repro.map(str::to_owned),
            system_work_item_type: kind.map(str::to_owned),
            ..Fields::default()
        };
        assert_eq!(
            body_field_of(&fields(None, Some("steps"), Some("Bug"))),
            "Microsoft.VSTS.TCM.ReproSteps"
        );
        assert_eq!(
            body_field_of(&fields(None, Some("steps"), Some("Task"))),
            "Microsoft.VSTS.TCM.ReproSteps"
        );
        assert_eq!(
            body_field_of(&fields(None, None, Some("Bug"))),
            "Microsoft.VSTS.TCM.ReproSteps"
        );
        assert_eq!(
            body_field_of(&fields(Some("desc"), Some("steps"), Some("Bug"))),
            "System.Description"
        );
        assert_eq!(
            body_field_of(&fields(Some("desc"), None, Some("Task"))),
            "System.Description"
        );
    }

    #[test]
    fn decodes_work_item_entry_and_json_errors() {
        let entry = json!({
            "id": 5,
            "url": "https://dev.azure.com/org/project/_apis/wit/workItems/5",
            "fields": {"System.Title": "Bug title"},
            "relations": [{"rel": "System.LinkTypes.Hierarchy-Forward", "url": "https://example"}]
        });
        let decoded = decode_work_item_entry(&entry).expect("work item");
        assert_eq!(decoded.id, 5);
        assert_eq!(
            decoded.fields.expect("fields").system_title.as_deref(),
            Some("Bug title")
        );
        assert!(decode_work_item_entry(&json!({"id": "bad"})).is_err());
        let raw = r#"{"value": [{"id": 1}, {"id": 2}]}"#;
        let list = decode_work_item_list(raw).expect("list");
        assert_eq!(list.len(), 2);
        assert!(decode_work_item_list("not json").is_err());
        assert_eq!(
            decode_work_item_list("{}").expect("empty"),
            Vec::<Value>::new()
        );
        let item = decode_work_item(r#"{"id": 7, "fields": null}"#).expect("item");
        assert_eq!(item.id, 7);
        assert!(decode_work_item("{").is_err());
    }
}
