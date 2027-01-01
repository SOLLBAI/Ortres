//! The turns that the members of a team run now (`groupChat.ts`, `stoppedRecovery.ts`). An app
//! that holds the team runs them; this reads what it wrote.

use serde_json::Value;

use super::document::{self as document, flag, list, some_text, text};

pub struct Run<'a> {
    pub request: &'a str,
    pub thread: &'a str,
    pub agent: &'a Value,
    pub is_manager: bool,
    /// Stop was asked and the turn has not ended yet.
    pub stopping: bool,
}

fn running<'a>(doc: &'a Value, team: &str) -> impl Iterator<Item = &'a Value> {
    list(doc, "groupRequests").iter().filter(move |request| {
        text(request, "groupId") == team && text(request, "status") == "running"
    })
}

/// `workingMembers`
pub fn working<'a>(doc: &'a Value, group: &'a Value) -> Vec<Run<'a>> {
    running(doc, text(group, "id"))
        .filter(|request| request.get("interrupted").is_none())
        .filter_map(|request| {
            let agent = document::agent(doc, text(request, "agentId"))?;
            Some(Run {
                request: text(request, "id"),
                thread: some_text(request, "threadId")?,
                agent,
                is_manager: some_text(group, "deputyId") == Some(text(agent, "id")),
                stopping: flag(request, "stopRequested"),
            })
        })
        .collect()
}

/// The members whose runs were cut off, with the requests that wait for Continue or Dismiss
/// (`interruptedMembers`).
pub fn interrupted<'a>(doc: &'a Value, team: &str) -> Vec<(&'a Value, Vec<String>)> {
    let mut members: Vec<(&Value, Vec<String>)> = Vec::new();
    for request in running(doc, team) {
        if request.get("interrupted").is_none() || flag(request, "stopRequested") {
            continue;
        }
        let (id, agent_id) = (text(request, "id").to_owned(), text(request, "agentId"));
        let held = members
            .iter_mut()
            .find(|(agent, _)| text(agent, "id") == agent_id);
        if let Some((_, requests)) = held {
            requests.push(id);
        } else if let Some(agent) = document::agent(doc, agent_id) {
            members.push((agent, vec![id]));
        }
    }
    members
}

/// `failedRequestForAgent`: what Retry runs again.
pub fn failed_request<'a>(doc: &'a Value, agent_id: &str) -> Option<&'a str> {
    list(doc, "groupRequests")
        .iter()
        .rfind(|request| text(request, "agentId") == agent_id)
        .filter(|request| match text(request, "status") {
            "failed" => true,
            // One the user stopped, as long as nobody has gone on with its task.
            "stopped" => some_text(request, "handoffTaskId").is_some_and(|id| {
                let tasks = list(doc, "tasks");
                document::by_id(tasks, id).is_some_and(|task| {
                    text(task, "status") == "stopped"
                        && !flag(task, "returned")
                        && !flag(task, "cancelled")
                }) && !tasks
                    .iter()
                    .any(|task| some_text(task, "supersedes") == Some(id))
            }),
            _ => false,
        })
        .map(|request| text(request, "id"))
}

/// `backupModelBadge`: the backup model a member runs on now, and the one it returns to.
pub fn backup(doc: &Value, agent: &Value) -> Option<(String, String)> {
    let request = list(doc, "groupRequests").iter().find(|request| {
        text(request, "agentId") == text(agent, "id")
            && text(request, "status") == "running"
            && request.get("backupFrom").is_some()
    })?;
    let model = text(agent, "model");
    let own = format!("{}\0{model}", text(agent, "providerInstanceId"));
    let tried = list(request, "triedModels").last().and_then(Value::as_str);
    if tried.is_some_and(|tried| tried != own) {
        return None;
    }
    let from = &request["backupFrom"];
    Some((
        format!("{} · {model}", text(agent, "providerLabel")),
        format!("{} · {}", text(from, "label"), text(from, "model")),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;
    use crate::screens::agents::recorded;

    #[test]
    fn a_stopped_run_is_shown_as_stopping() {
        let mut doc = recorded()["workspace"].clone();
        let stopping = |doc: &Value| -> Vec<bool> {
            let group = document::group(doc, "team-shop").unwrap();
            working(doc, group).iter().map(|run| run.stopping).collect()
        };
        assert_eq!(stopping(&doc), [false]);
        doc["groupRequests"][0]["stopRequested"] = json!(true);
        assert_eq!(stopping(&doc), [true]);
    }

    #[test]
    fn a_member_that_was_cut_off_twice_is_one_member() {
        let mut doc = recorded()["workspace"].clone();
        doc["groupRequests"] = json!([
            { "id": "r1", "agentId": "leo", "groupId": "team-shop", "status": "running",
              "interrupted": {} },
            { "id": "r2", "agentId": "leo", "groupId": "team-shop", "status": "running",
              "interrupted": {} },
            { "id": "r3", "agentId": "kim", "groupId": "team-shop", "status": "failed" },
        ]);
        let members = interrupted(&doc, "team-shop");
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].1, ["r1", "r2"]);
        assert_eq!(failed_request(&doc, "kim"), Some("r3"));
        assert_eq!(failed_request(&doc, "leo"), None);
    }

    #[test]
    fn a_backup_model_shows_only_while_the_member_runs_on_it() {
        let mut doc = recorded()["workspace"].clone();
        doc["groupRequests"][0]["backupFrom"] = json!({ "label": "Claude", "model": "opus" });
        let shown = |doc: &Value| backup(doc, document::agent(doc, "leo").unwrap());
        assert_eq!(
            shown(&doc),
            Some(("Codex · gpt-5.5-codex".into(), "Claude · opus".into()))
        );
        doc["groupRequests"][0]["triedModels"] = json!(["codex\0other"]);
        assert_eq!(shown(&doc), None);
    }
}
