//! The turns that the members of a team run now (`groupChat.ts`, `stoppedRecovery.ts`). An app
//! that holds the team runs them; this reads what it wrote and asks for a stop.

use serde_json::{Value, json};

use super::document::{self as document, flag, list, some_text, text};
use super::edits::{item_mut, set_updated};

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

/// `markStopRequested`
pub fn mark_stopped(doc: &mut Value, id: &str, whole_team: bool) {
    let Some(request) =
        item_mut(doc, "groupRequests", id).filter(|request| text(request, "status") == "running")
    else {
        return;
    };
    request["stopRequested"] = json!(true);
    if whole_team {
        request["teamStop"] = json!(true);
    }
    set_updated(doc);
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
        mark_stopped(&mut doc, "req-leo", true);
        assert_eq!(stopping(&doc), [true]);
        assert_eq!(doc["groupRequests"][0]["teamStop"], true);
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
