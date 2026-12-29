//! `workflowWriteRefusal` of apps/server/src/team/teamLiveWork.ts. The documents are read as
//! loosely as JavaScript reads them: one that lacks fields, as an older or a partial one does,
//! still says who works.

use ortres_shared::js_json::{self, number_text};
use serde::de::IgnoredAny;
use serde_json::Value;

use crate::team_document::live_work::is_live_shell;
use crate::team_document::workflow_proposal::team_workflow_running_message;

const UNCHECKED: &str = "The team's document could not be read, so its running work is not known";
const WORKING: [&str; 4] = ["running", "planning", "waiting", "blocked"];
const ACTIVE: [&str; 2] = ["queued", "running"];

/// Why the workflow of a team that still works may not change from `stored` to `next`. Who works
/// is read from the stored document and from its members' threads.
///
/// Node lets a `next` that is no team document take the place of any other. Here that is a change
/// of every team's workflow.
pub async fn workflow_write_refusal<F>(
    stored: &str,
    next: &str,
    shell_of: impl Fn(String) -> F,
) -> Result<Option<String>, &'static str>
where
    F: Future<Output = Option<Value>>,
{
    let hidden = js_json::hide([stored, next]);
    let [stored, next] = hidden.as_ref().map_or([stored, next], |hidden| {
        hidden.texts.each_ref().map(|text| &**text)
    });
    let Some(stored) = parse_team_document(stored)? else {
        return Ok(None);
    };
    let next = parse_team_document(next).ok().flatten();
    for group_id in changed_groups(&stored, next.as_ref()) {
        let manager = next
            .as_ref()
            .and_then(|next| self_applied_manager(&stored, next, group_id));
        let members = members_of(&stored, group_id);
        let mut names = Vec::new();
        for member in members {
            let is_manager = manager.is_some_and(|manager| manager["id"] == member["id"]);
            let works = !is_manager
                && (is_one_of(&member["status"], &WORKING) || has_active_task(&stored, member)?);
            let is_live = || async {
                let thread_id = member["threadId"].as_str()?;
                if manager.is_some_and(|manager| manager["threadId"] == thread_id) {
                    return None;
                }
                let shell = shell_of(thread_id.to_owned()).await?;
                is_live_shell(&shell).then_some(())
            };
            if works || is_live().await.is_some() {
                names.push(member["name"].as_str().unwrap_or_default());
            }
        }
        if !names.is_empty() {
            let message = team_workflow_running_message(&names);
            return Ok(Some(match &hidden {
                Some(hidden) if hidden.marked => {
                    js_json::replace_marks(&message).unwrap_or(message)
                }
                _ => message,
            }));
        }
    }
    Ok(None)
}

/// `parseTeamDocument`. An error is a document that JavaScript can read and this cannot.
fn parse_team_document(text: &str) -> Result<Option<Value>, &'static str> {
    let Ok(document) = serde_json::from_str::<Value>(text) else {
        return match serde_json::from_str::<IgnoredAny>(text) {
            Ok(_) => Err(UNCHECKED),
            Err(_) => Ok(None),
        };
    };
    let lists = ["agents", "edges", "groups", "tasks"].map(|key| document[key].as_array());
    let [Some(agents), Some(edges), Some(groups), Some(_)] = lists else {
        return Ok(None);
    };
    // Node fails on these.
    if [agents, edges, groups]
        .into_iter()
        .flatten()
        .any(Value::is_null)
    {
        return Err(UNCHECKED);
    }
    Ok(Some(document))
}

fn list<'a>(document: &'a Value, key: &str) -> &'a [Value] {
    document[key].as_array().map_or(&[], Vec::as_slice)
}

fn members_of<'a>(document: &'a Value, group_id: &Value) -> Vec<&'a Value> {
    let members = list(document, "agents").iter();
    members
        .filter(|member| member["groupId"] == *group_id)
        .collect()
}

fn is_one_of(value: &Value, names: &[&str]) -> bool {
    value.as_str().is_some_and(|value| names.contains(&value))
}

fn has_active_task(document: &Value, member: &Value) -> Result<bool, &'static str> {
    let tasks = list(document, "tasks");
    if tasks.iter().any(Value::is_null) {
        return Err(UNCHECKED);
    }
    Ok(tasks
        .iter()
        .any(|task| task["agentId"] == member["id"] && is_one_of(&task["status"], &ACTIVE)))
}

/// `Array.prototype.join` of some fields.
fn key(item: &Value, fields: &[&str]) -> String {
    let fields = fields.iter().map(|field| match &item[*field] {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Number(number) => number.as_f64().map_or_else(String::new, number_text),
        other => other.to_string(),
    });
    fields.collect::<Vec<_>>().join("\u{1}")
}

fn sorted(keys: impl Iterator<Item = String>) -> Vec<String> {
    let mut keys: Vec<String> = keys.collect();
    keys.sort_unstable();
    keys
}

fn edges_within(document: &Value, group_id: &Value) -> Vec<String> {
    let is_inside = |id: &Value| {
        let mut members = list(document, "agents").iter().rev();
        let member = members.find(|member| member["id"] == *id);
        member.is_some_and(|member| member["groupId"] == *group_id)
    };
    let edges = list(document, "edges").iter();
    let inside = edges.filter(|edge| is_inside(&edge["source"]) && is_inside(&edge["target"]));
    sorted(inside.map(|edge| key(edge, &["source", "target", "kind", "condition", "maxLoops"])))
}

/// `changedWorkflowGroupIds`.
fn changed_groups<'a>(previous: &'a Value, next: Option<&'a Value>) -> Vec<&'a Value> {
    let mut group_ids: Vec<&Value> = Vec::new();
    let next_groups = next.map_or(&[][..], |next| list(next, "groups"));
    for group in list(previous, "groups").iter().chain(next_groups) {
        if !group_ids.contains(&&group["id"]) {
            group_ids.push(&group["id"]);
        }
    }
    let Some(next) = next else {
        return group_ids;
    };
    let is_known = |member: &&&Value| {
        let mut known = list(previous, "agents").iter();
        known.any(|known| known["id"] == member["id"])
    };
    let fields = ["id", "parentId", "x", "y", "instructions"];
    group_ids.retain(|group_id| {
        // A member added after the last save is not a workflow edit: its links would be.
        let members = |document| {
            let members = members_of(document, group_id);
            let known = members.iter().filter(is_known);
            sorted(known.map(|member| key(member, &fields)))
        };
        members(previous) != members(next)
            || edges_within(previous, group_id) != edges_within(next, group_id)
    });
    group_ids
}

fn records<'a>(document: &'a Value, group_id: &Value) -> impl Iterator<Item = &'a Value> {
    let group_id = group_id.as_str().unwrap_or_default();
    list(&document["messages"], group_id)
        .iter()
        .filter(|item| item.is_object())
}

/// `selfAppliedManager`: the manager whose finished turn this save carries, with the workflow its
/// answer drew. The stored copy still shows that turn, which must not lock out its own workflow.
fn self_applied_manager<'a>(
    stored: &'a Value,
    next: &Value,
    group_id: &Value,
) -> Option<&'a Value> {
    let mut groups = list(next, "groups").iter();
    let group = groups.find(|group| group["id"] == *group_id)?;
    let manager_id = [&group["deputyId"], &group["leaderId"]]
        .into_iter()
        .find(|id| !id.is_null())
        .filter(|id| id.is_string())?;
    let answer = records(next, group_id).find(|message| {
        message["workflowApplied"] == true
            && message["senderId"] == *manager_id
            && !records(stored, group_id).any(|known| known["id"] == message["id"])
    })?;
    let still_running = list(next, "groupRequests").iter().any(|request| {
        request["agentId"] == *manager_id
            && request["messageId"] == answer["requestId"]
            && request["status"] == "running"
    });
    if still_running {
        return None;
    }
    let mut members = list(stored, "agents").iter();
    members.find(|member| member["id"] == *manager_id)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_team_tests.rs"]
mod tests;
