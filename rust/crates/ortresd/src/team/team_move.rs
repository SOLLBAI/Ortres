//! Moves one team between workspace documents, ported from
//! `apps/server/src/team/teamMove.ts`. Documents stay opaque records here, as in the service.

use std::collections::HashSet;

use serde_json::{Map, Value};

/// `Doc`.
pub type Doc = Map<String, Value>;
/// `Item`.
pub type Item = Map<String, Value>;

/// `TeamMoveFailure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamMoveFailure {
    MissingTeam,
    TeamRunning,
}

impl TeamMoveFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            TeamMoveFailure::MissingTeam => "missing-team",
            TeamMoveFailure::TeamRunning => "team-running",
        }
    }
}

/// The result of `moveTeamBetweenDocuments`.
#[derive(Debug, Clone, PartialEq)]
pub enum TeamMoveOutcome {
    Moved { from: Doc, to: Doc },
    Failure(TeamMoveFailure),
}

fn is_record(value: &Value) -> bool {
    value.is_object()
}

fn list(doc: &Doc, key: &str) -> Vec<Item> {
    match doc.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_object().cloned())
            .collect(),
        _ => Vec::new(),
    }
}

fn id_of(item: &Item) -> Option<&str> {
    item.get("id").and_then(Value::as_str)
}

fn items_value(items: Vec<Item>) -> Value {
    Value::Array(items.into_iter().map(Value::Object).collect())
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| entry.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// JavaScript's `String(value)` conversion, for the `agentIds.has(String(...))` checks.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| js_string(Some(item)))
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

fn field_is(item: &Item, key: &str, expected: &str) -> bool {
    item.get(key).and_then(Value::as_str) == Some(expected)
}

/// A moved member has no session in the new project yet: its old thread, worktree and roster
/// key point at the old folder. The old thread is kept as a past session, so it can be archived.
fn moved_agent(agent: &Item, now: &str) -> Item {
    let mut moved = agent.clone();
    // `remove` would put the last field in the gap; JavaScript keeps the fields' order.
    let thread_id = moved
        .shift_remove("threadId")
        .and_then(|value| value.as_str().map(str::to_string));
    moved.shift_remove("sessionRosterKey");
    moved.shift_remove("keptWorktree");
    moved.shift_remove("worktreeRemoved");
    moved.shift_remove("worktree");
    let busy = matches!(
        agent.get("status").and_then(Value::as_str),
        Some("running" | "planning")
    );
    // Its configured checkout pointed at the old project's folder; the next session
    // starts in the new project's default checkout instead.
    moved.insert("worktree".to_string(), Value::String(String::new()));
    if busy {
        moved.insert("status".to_string(), Value::String("idle".to_string()));
        moved.insert("progress".to_string(), Value::Number(0.into()));
        moved.insert("currentTask".to_string(), Value::String(String::new()));
    }
    if let Some(thread_id) = thread_id {
        let mut past = match agent.get("pastSessions") {
            Some(Value::Array(sessions)) => sessions.clone(),
            _ => Vec::new(),
        };
        past.push(serde_json::json!({
            "threadId": thread_id,
            "task": "Worked in the previous project",
            "endedAt": now,
        }));
        moved.insert("pastSessions".to_string(), Value::Array(past));
    }
    moved
}

/// `moveTeamBetweenDocuments`.
pub fn move_team_between_documents(
    from: &Doc,
    to: Option<&Doc>,
    group_id: &str,
    to_project_id: &str,
    now: &str,
) -> TeamMoveOutcome {
    let Some(group) = list(from, "groups")
        .into_iter()
        .find(|item| id_of(item) == Some(group_id))
    else {
        return TeamMoveOutcome::Failure(TeamMoveFailure::MissingTeam);
    };
    let _ = &group;
    let running = list(from, "groupRequests").iter().any(|request| {
        field_is(request, "groupId", group_id) && field_is(request, "status", "running")
    });
    if running {
        return TeamMoveOutcome::Failure(TeamMoveFailure::TeamRunning);
    }

    let agent_ids: HashSet<String> = list(from, "agents")
        .iter()
        .filter(|agent| field_is(agent, "groupId", group_id))
        .filter_map(|agent| id_of(agent).map(str::to_string))
        .collect();
    let owners: HashSet<&str> = std::iter::once(group_id)
        .chain(agent_ids.iter().map(String::as_str))
        .collect();
    let is_edge_of_team = |edge: &Item| {
        agent_ids.contains(&js_string(edge.get("source")))
            || agent_ids.contains(&js_string(edge.get("target")))
    };
    let is_task_of_team = |task: &Item| {
        agent_ids.contains(&js_string(task.get("agentId")))
            || task
                .get("queued")
                .and_then(Value::as_object)
                .is_some_and(|queued| field_is(queued, "groupId", group_id))
    };
    let is_event_of_team = |event: &Item| {
        field_is(event, "groupId", group_id) || agent_ids.contains(&js_string(event.get("agentId")))
    };

    let split = |key: &str, belongs: &dyn Fn(&Item) -> bool| {
        let items = list(from, key);
        let (moved, kept): (Vec<Item>, Vec<Item>) =
            items.into_iter().partition(|item| belongs(item));
        (moved, kept)
    };
    let (moved_groups, kept_groups) = split("groups", &|item| id_of(item) == Some(group_id));
    let (moved_agents, kept_agents) = split("agents", &|item| {
        agent_ids.contains(id_of(item).unwrap_or(""))
    });
    let (moved_edges, kept_edges) = split("edges", &is_edge_of_team);
    let (moved_tasks, kept_tasks) = split("tasks", &is_task_of_team);
    let (moved_proposals, kept_proposals) = split("proposals", &|item| {
        agent_ids.contains(&js_string(item.get("createdBy")))
    });
    let (moved_requests, kept_requests) =
        split("groupRequests", &|item| field_is(item, "groupId", group_id));
    let (moved_events, kept_events) = split("events", &is_event_of_team);

    let from_messages = from
        .get("messages")
        .filter(|value| is_record(value))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut moved_messages = Map::new();
    let mut kept_messages = Map::new();
    for (conversation_id, value) in &from_messages {
        if owners.contains(conversation_id.as_str()) {
            moved_messages.insert(conversation_id.clone(), value.clone());
        } else {
            kept_messages.insert(conversation_id.clone(), value.clone());
        }
    }

    let ids = |items: &[Item]| -> Vec<String> {
        items
            .iter()
            .filter_map(|item| id_of(item).map(str::to_string))
            .collect()
    };
    let moved_ids = [
        ("groups", ids(&moved_groups)),
        ("agents", ids(&moved_agents)),
        ("edges", ids(&moved_edges)),
        ("proposals", ids(&moved_proposals)),
    ];
    let moved_ids_for = |key: &str| {
        moved_ids
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, list)| list.clone())
            .unwrap_or_default()
    };
    let tombstones_of = |doc: &Doc| -> Map<String, Value> {
        doc.get("tombstones")
            .filter(|value| is_record(value))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };

    // A tab still showing the old project saves its copy back; tombstones keep it from bringing
    // the team back there.
    let from_tombstones = tombstones_of(from);
    let mut next_from = from.clone();
    next_from.insert("groups".to_string(), items_value(kept_groups));
    next_from.insert("agents".to_string(), items_value(kept_agents));
    next_from.insert("edges".to_string(), items_value(kept_edges));
    next_from.insert("tasks".to_string(), items_value(kept_tasks));
    next_from.insert("proposals".to_string(), items_value(kept_proposals));
    next_from.insert("groupRequests".to_string(), items_value(kept_requests));
    next_from.insert("events".to_string(), items_value(kept_events));
    next_from.insert("messages".to_string(), Value::Object(kept_messages));
    let mut next_from_tombstones = Map::new();
    for key in ["groups", "agents", "edges", "proposals"] {
        let mut union: Vec<String> = Vec::new();
        for id in strings(from_tombstones.get(key))
            .into_iter()
            .chain(moved_ids_for(key))
        {
            if !union.contains(&id) {
                union.push(id);
            }
        }
        next_from_tombstones.insert(
            key.to_string(),
            Value::Array(union.into_iter().map(Value::String).collect()),
        );
    }
    next_from.insert(
        "tombstones".to_string(),
        Value::Object(next_from_tombstones),
    );
    next_from.insert("updatedAt".to_string(), Value::String(now.to_string()));

    let empty_to;
    let to_doc = match to {
        Some(to) => to,
        None => {
            empty_to = serde_json::json!({
                "version": 1,
                "projectId": to_project_id,
                "agents": [],
                "edges": [],
                "groups": [],
                "tasks": [],
                "messages": {},
                "events": [],
                "viewport": { "x": 0, "y": 0, "zoom": 1 },
                "updatedAt": now,
            })
            .as_object()
            .cloned()
            .unwrap_or_default();
            &empty_to
        }
    };
    let to_tombstones = tombstones_of(to_doc);
    let without_moved = |key: &str, moved: Vec<Item>| -> Vec<Item> {
        let moved_set: HashSet<String> = ids(&moved).into_iter().collect();
        let mut kept: Vec<Item> = list(to_doc, key)
            .into_iter()
            .filter(|item| !moved_set.contains(id_of(item).unwrap_or("")))
            .collect();
        kept.extend(moved);
        kept
    };
    let to_messages = to_doc
        .get("messages")
        .filter(|value| is_record(value))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut next_messages = to_messages;
    for (key, value) in moved_messages {
        next_messages.insert(key, value);
    }
    let mut next_to = to_doc.clone();
    next_to.insert(
        "projectId".to_string(),
        Value::String(to_project_id.to_string()),
    );
    next_to.insert(
        "groups".to_string(),
        items_value(without_moved("groups", moved_groups)),
    );
    next_to.insert(
        "agents".to_string(),
        items_value(without_moved(
            "agents",
            moved_agents
                .iter()
                .map(|agent| moved_agent(agent, now))
                .collect(),
        )),
    );
    next_to.insert(
        "edges".to_string(),
        items_value(without_moved("edges", moved_edges)),
    );
    next_to.insert(
        "tasks".to_string(),
        items_value(without_moved("tasks", moved_tasks)),
    );
    next_to.insert(
        "proposals".to_string(),
        items_value(without_moved("proposals", moved_proposals)),
    );
    next_to.insert(
        "groupRequests".to_string(),
        items_value(without_moved("groupRequests", moved_requests)),
    );
    next_to.insert(
        "events".to_string(),
        items_value(without_moved("events", moved_events)),
    );
    next_to.insert("messages".to_string(), Value::Object(next_messages));
    // The team may have lived here before and been moved away; it is welcome back.
    let mut next_to_tombstones = Map::new();
    for key in ["groups", "agents", "edges", "proposals"] {
        let back: HashSet<String> = moved_ids_for(key).into_iter().collect();
        let kept: Vec<Value> = strings(to_tombstones.get(key))
            .into_iter()
            .filter(|id| !back.contains(id))
            .map(Value::String)
            .collect();
        next_to_tombstones.insert(key.to_string(), Value::Array(kept));
    }
    next_to.insert("tombstones".to_string(), Value::Object(next_to_tombstones));
    next_to.insert("updatedAt".to_string(), Value::String(now.to_string()));

    TeamMoveOutcome::Moved {
        from: next_from,
        to: next_to,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: &str = "2026-12-12T05:00:00.000Z";

    fn source() -> Doc {
        json!({
            "version": 1,
            "projectId": "project-a",
            "groups": [
                { "id": "team", "name": "Hackathon" },
                { "id": "other", "name": "Other" },
            ],
            "agents": [
                {
                    "id": "manager",
                    "groupId": "team",
                    "status": "completed",
                    "threadId": "thread-a",
                    "sessionRosterKey": "k",
                    "keptWorktree": { "path": "C:/a/wt", "finished": true },
                    "worktree": "C:/a/wt",
                },
                { "id": "member", "groupId": "team", "status": "failed" },
                { "id": "solo", "groupId": null, "status": "idle", "worktree": "C:/solo/wt" },
            ],
            "edges": [
                { "id": "e1", "source": "manager", "target": "member" },
                { "id": "e2", "source": "solo", "target": "solo" },
            ],
            "tasks": [
                { "id": "t1", "agentId": "member" },
                { "id": "t2", "agentId": "solo" },
            ],
            "proposals": [{ "id": "p1", "createdBy": "manager" }],
            "groupRequests": [{ "id": "r1", "groupId": "team", "agentId": "member", "status": "failed" }],
            "events": [
                { "id": "ev1", "groupId": "team", "agentId": null },
                { "id": "ev2", "agentId": "solo" },
            ],
            "messages": { "team": [{ "id": "m1" }], "manager": [{ "id": "m2" }], "solo": [{ "id": "m3" }] },
            "viewport": { "x": 0, "y": 0, "zoom": 1 },
            "updatedAt": NOW,
        })
        .as_object()
        .expect("source doc")
        .clone()
    }

    fn ids(doc: &Doc, key: &str) -> Vec<String> {
        list(doc, key)
            .iter()
            .filter_map(|item| id_of(item).map(str::to_string))
            .collect()
    }

    fn moved(from: Doc, to: Option<Doc>, group_id: &str, to_project_id: &str) -> (Doc, Doc) {
        match move_team_between_documents(&from, to.as_ref(), group_id, to_project_id, NOW) {
            TeamMoveOutcome::Moved { from, to } => (from, to),
            TeamMoveOutcome::Failure(failure) => {
                assert_eq!(failure.as_str(), "moved");
                (Doc::new(), Doc::new())
            }
        }
    }

    #[test]
    fn moves_the_team_and_everything_of_theirs() {
        let (from, to) = moved(source(), None, "team", "project-b");
        assert_eq!(ids(&to, "groups"), ["team"]);
        assert_eq!(ids(&to, "agents"), ["manager", "member"]);
        assert_eq!(ids(&to, "edges"), ["e1"]);
        assert_eq!(ids(&to, "tasks"), ["t1"]);
        assert_eq!(ids(&to, "proposals"), ["p1"]);
        assert_eq!(ids(&to, "groupRequests"), ["r1"]);
        assert_eq!(ids(&to, "events"), ["ev1"]);
        let mut message_keys: Vec<&String> = to["messages"]
            .as_object()
            .expect("messages")
            .keys()
            .collect();
        message_keys.sort();
        assert_eq!(message_keys, ["manager", "team"]);
        assert_eq!(to["projectId"], json!("project-b"));
        assert_eq!(ids(&from, "groups"), ["other"]);
        assert_eq!(ids(&from, "agents"), ["solo"]);
        assert_eq!(ids(&from, "edges"), ["e2"]);
        let from_message_keys: Vec<&String> = from["messages"]
            .as_object()
            .expect("messages")
            .keys()
            .collect();
        assert_eq!(from_message_keys, ["solo"]);
        assert_eq!(
            from["tombstones"],
            json!({
                "groups": ["team"],
                "agents": ["manager", "member"],
                "edges": ["e1"],
                "proposals": ["p1"],
            })
        );
    }

    #[test]
    fn members_start_the_next_turn_in_a_fresh_session() {
        let (from, to) = moved(source(), None, "team", "project-b");
        let agents = list(&to, "agents");
        let manager = &agents[0];
        assert_eq!(manager.get("threadId"), None);
        assert_eq!(manager.get("sessionRosterKey"), None);
        assert_eq!(manager.get("keptWorktree"), None);
        assert_eq!(manager.get("worktree"), Some(&json!("")));
        let solo = list(&from, "agents")
            .into_iter()
            .find(|agent| id_of(agent) == Some("solo"))
            .expect("solo stays");
        assert_eq!(solo.get("worktree"), Some(&json!("C:/solo/wt")));
        assert_eq!(
            manager.get("pastSessions"),
            Some(&json!([
                { "threadId": "thread-a", "task": "Worked in the previous project", "endedAt": NOW },
            ]))
        );
    }

    #[test]
    fn joins_the_targets_teams_and_lifts_an_old_tombstone() {
        let to = json!({
            "projectId": "project-b",
            "groups": [{ "id": "b-team" }],
            "agents": [{ "id": "b-agent", "groupId": "b-team" }],
            "messages": { "b-team": [{ "id": "x" }] },
            "tombstones": { "groups": ["team", "gone"] },
        })
        .as_object()
        .expect("target doc")
        .clone();
        let (_, to) = moved(source(), Some(to), "team", "project-b");
        assert_eq!(ids(&to, "groups"), ["b-team", "team"]);
        assert_eq!(ids(&to, "agents"), ["b-agent", "manager", "member"]);
        assert!(
            to["messages"]
                .as_object()
                .expect("messages")
                .contains_key("b-team")
        );
        assert_eq!(to["tombstones"]["groups"], json!(["gone"]));
    }

    #[test]
    fn refuses_while_running_and_when_missing() {
        let mut running = source();
        running.insert(
            "groupRequests".to_string(),
            json!([{ "id": "r2", "groupId": "team", "agentId": "member", "status": "running" }]),
        );
        assert_eq!(
            move_team_between_documents(&running, None, "team", "b", NOW),
            TeamMoveOutcome::Failure(TeamMoveFailure::TeamRunning)
        );
        assert_eq!(
            move_team_between_documents(&source(), None, "nope", "b", NOW),
            TeamMoveOutcome::Failure(TeamMoveFailure::MissingTeam)
        );
    }
}
