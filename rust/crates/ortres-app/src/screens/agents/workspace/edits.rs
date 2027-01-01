//! The changes the page makes to a team workspace document (`workspaceState.ts`,
//! `teamManager.ts`, `teamWorkspace.ts`, `teamDeletion.ts`, `agentCopy.ts`). Each one is a plain
//! function on the document, so it can run again on a newer copy from the server.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::document::{
    NO_ACTIVE_TASK, Status, TEAM_DELETION_UNDO_MS, agent, by_id, deletion_remaining_ms, flag,
    group, is_deleted, list, list_mut, manager_id, members, normalized_name, number, some_text,
    text,
};
use super::team_form::{agent_names, is_taken, live_agent_names, unique_name};
use super::{iso, iso_now, new_id, now_ms};

pub fn set_updated(doc: &mut Value) {
    doc["updatedAt"] = json!(iso_now());
}

/// Writes `patch` over the fields of `target`; a null takes the field away.
fn apply(target: &mut Value, patch: &Map<String, Value>) {
    let Some(fields) = target.as_object_mut() else {
        return;
    };
    for (key, value) in patch {
        // Only these two are stored as null.
        if value.is_null() && !matches!(key.as_str(), "parentId" | "groupId") {
            fields.shift_remove(key);
        } else {
            fields.insert(key.clone(), value.clone());
        }
    }
}

pub fn item_mut<'a>(doc: &'a mut Value, key: &str, id: &str) -> Option<&'a mut Value> {
    list_mut(doc, key)?
        .iter_mut()
        .find(|item| text(item, "id") == id)
}

fn retain(doc: &mut Value, key: &str, keep: impl FnMut(&Value) -> bool) {
    if let Some(items) = list_mut(doc, key) {
        items.retain(keep);
    }
}

pub fn new_edge(source: &str, target: &str, kind: &str, condition: &str) -> Value {
    json!({
        "id": new_id(),
        "source": source,
        "target": target,
        "kind": kind,
        "condition": condition,
    })
}

/// `enforceTeamManagers`: a team has exactly one manager, and `leaderId` and `deputyId` name it.
pub fn enforce_managers(doc: &mut Value) {
    let managers: Vec<Option<String>> = list(doc, "groups")
        .iter()
        .map(|group| {
            let members = members(doc, text(group, "id"));
            let live = |key: &str| {
                some_text(group, key)
                    .filter(|id| members.iter().any(|member| text(member, "id") == *id))
            };
            live("deputyId")
                .or_else(|| live("leaderId"))
                .or_else(|| members.first().map(|member| text(member, "id")))
                .map(str::to_owned)
        })
        .collect();
    for (group, manager) in list_mut(doc, "groups").into_iter().flatten().zip(managers) {
        group["leaderId"] = json!(manager);
        group["deputyId"] = json!(manager);
    }
}

/// `addTombstones`: a stale server copy must not bring back what the user took away.
pub fn add_tombstones(doc: &mut Value, key: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    if !doc.get("tombstones").is_some_and(Value::is_object) {
        doc["tombstones"] = json!({});
    }
    if let Some(known) = list_mut(&mut doc["tombstones"], key) {
        for id in ids {
            if !known.iter().any(|held| held.as_str() == Some(id)) {
                known.push(json!(id));
            }
        }
    }
}

/// `updateAgentInWorkspace`: a new parent also draws its delegation link.
pub fn update_agent(doc: &mut Value, id: &str, patch: &Value) {
    let (Some(current), Some(fields)) = (agent(doc, id), patch.as_object()) else {
        return;
    };
    let before = some_text(current, "parentId").map(str::to_owned);
    let requested = match fields.get("parentId") {
        Some(parent) => parent.as_str().map(str::to_owned),
        None => before.clone(),
    };
    let parent = requested
        .filter(|parent| !parent.is_empty() && parent != id && agent(doc, parent).is_some());
    if parent != before {
        retain(doc, "edges", |edge| {
            !(text(edge, "target") == id && text(edge, "kind") == "delegation")
        });
        if let Some(parent) = &parent
            && let Some(edges) = list_mut(doc, "edges")
        {
            edges.push(new_edge(parent, id, "delegation", "always"));
        }
    }
    if let Some(agent) = item_mut(doc, "agents", id) {
        apply(agent, fields);
        agent["parentId"] = json!(parent);
    }
    enforce_managers(doc);
    set_updated(doc);
}

/// `updateGroup`: a new manager takes the old one's place in the workflow.
pub fn update_group(doc: &mut Value, id: &str, patch: &Value) {
    let (Some(current), Some(fields)) = (group(doc, id), patch.as_object()) else {
        return;
    };
    let before = manager_id(current).map(str::to_owned);
    if let Some(group) = item_mut(doc, "groups", id) {
        apply(group, fields);
    }
    enforce_managers(doc);
    let after = group(doc, id).and_then(manager_id).map(str::to_owned);
    if let (Some(before), Some(after)) = (before, after)
        && before != after
    {
        swap_manager_places(doc, id, &before, &after);
    }
    set_updated(doc);
}

/// `swapManagerPlaces`: positions, parents and links of the two trade places.
fn swap_manager_places(doc: &mut Value, group_id: &str, old: &str, new: &str) {
    let place = |id: &str| {
        agent(doc, id)
            .filter(|agent| text(agent, "groupId") == group_id)
            .map(|agent| {
                (
                    agent["x"].clone(),
                    agent["y"].clone(),
                    agent["parentId"].clone(),
                )
            })
    };
    let (Some(old_place), Some(new_place)) = (place(old), place(new)) else {
        return;
    };
    let swap = |id: &Value| match id.as_str() {
        Some(id) if id == old => json!(new),
        Some(id) if id == new => json!(old),
        _ => id.clone(),
    };
    for agent in list_mut(doc, "agents").into_iter().flatten() {
        let place = match text(agent, "id") {
            id if id == new => &old_place,
            id if id == old => &new_place,
            _ => {
                if text(agent, "groupId") == group_id {
                    agent["parentId"] = swap(&agent["parentId"]);
                }
                continue;
            }
        };
        agent["x"] = place.0.clone();
        agent["y"] = place.1.clone();
        agent["parentId"] = swap(&place.2);
    }
    for edge in list_mut(doc, "edges").into_iter().flatten() {
        edge["source"] = swap(&edge["source"]);
        edge["target"] = swap(&edge["target"]);
    }
}

/// `addAgentToWorkspace`
pub fn add_agent(doc: &mut Value, new_agent: &Value) {
    if agent(doc, text(new_agent, "id")).is_some() {
        return;
    }
    let mut new_agent = new_agent.clone();
    let parent = some_text(&new_agent, "parentId")
        .filter(|parent| agent(doc, parent).is_some())
        .map(str::to_owned);
    new_agent["parentId"] = json!(parent);
    // Another window may have taken the name meanwhile.
    let taken = agent_names(doc, some_text(&new_agent, "groupId"), None);
    new_agent["name"] = json!(unique_name(text(&new_agent, "name"), &taken));
    let id = text(&new_agent, "id").to_owned();
    if let Some(agents) = list_mut(doc, "agents") {
        agents.push(new_agent);
    }
    if let Some(parent) = parent
        && let Some(edges) = list_mut(doc, "edges")
    {
        edges.push(new_edge(&parent, &id, "delegation", "always"));
    }
    enforce_managers(doc);
    set_updated(doc);
}

/// Takes an agent out of the document with its links, tasks and chat. What was taken out comes
/// back, without work that was still open.
fn take_agent(doc: &mut Value, id: &str) -> Option<Value> {
    let mut taken = agent(doc, id)?.clone();
    taken["status"] = json!("idle");
    taken["progress"] = json!(0);
    taken["currentTask"] = json!(NO_ACTIVE_TASK);
    if let Some(fields) = taken.as_object_mut() {
        fields.shift_remove("pendingReplies");
        fields.shift_remove("waitsFor");
    }
    let at_agent = |edge: &Value| text(edge, "source") == id || text(edge, "target") == id;
    let edges: Vec<Value> = list(doc, "edges")
        .iter()
        .filter(|edge| at_agent(edge))
        .cloned()
        .collect();
    let tasks: Vec<Value> = list(doc, "tasks")
        .iter()
        .filter(|task| {
            text(task, "agentId") == id && !matches!(text(task, "status"), "queued" | "running")
        })
        .cloned()
        .collect();
    retain(doc, "agents", |agent| text(agent, "id") != id);
    for agent in list_mut(doc, "agents").into_iter().flatten() {
        if text(agent, "parentId") == id {
            agent["parentId"] = Value::Null;
        }
    }
    retain(doc, "edges", |edge| !at_agent(edge));
    retain(doc, "tasks", |task| text(task, "agentId") != id);
    retain(doc, "groupRequests", |request| {
        text(request, "agentId") != id
    });
    let messages = doc
        .get_mut("messages")
        .and_then(Value::as_object_mut)
        .and_then(|messages| messages.shift_remove(id))
        .unwrap_or_else(|| json!([]));
    enforce_managers(doc);
    add_tombstones(doc, "agents", &[id.to_owned()]);
    set_updated(doc);
    Some(json!({ "id": id, "agent": taken, "edges": edges, "tasks": tasks, "messages": messages }))
}

/// Removes an agent that never worked, without a way back.
pub fn remove_agent(doc: &mut Value, id: &str) {
    take_agent(doc, id);
}

/// Whether an agent can be deleted now: a member only while its team rests.
pub fn can_delete_agent(doc: &Value, id: &str) -> bool {
    agent(doc, id).is_some_and(|agent| some_text(agent, "groupId").is_none())
        || can_leave_team(doc, id)
}

/// Deletes an agent, on its own or in a team. It can come back for an hour; then the chats in
/// `threads` go, and those in `of_profile` unless another agent uses the profile.
pub fn delete_agent(doc: &mut Value, id: &str, threads: &[String], of_profile: &[String]) {
    if !can_delete_agent(doc, id) {
        return;
    }
    let Some(mut entry) = take_agent(doc, id) else {
        return;
    };
    entry["deletedAt"] = json!(iso_now());
    entry["threadIds"] = json!(threads);
    entry["profileThreadIds"] = json!(of_profile);
    if let Some(deleted) = list_mut(doc, "deletedAgents") {
        deleted.push(entry);
    }
}

/// Ends the hour to undo of a deleted agent.
pub fn end_agent_undo(doc: &mut Value, id: &str) {
    if let Some(entry) = item_mut(doc, "deletedAgents", id) {
        // Not longer ago: chats that cannot be deleted are given up on after some days.
        entry["deletedAt"] = json!(iso(now_ms() - TEAM_DELETION_UNDO_MS));
        set_updated(doc);
    }
}

/// Brings a deleted agent back, into its team when that is still there. It gets a new id, since
/// other copies of the document know the old one as deleted. The answer is the new name when
/// another agent took its own.
pub fn restore_agent(doc: &mut Value, id: &str) -> Option<String> {
    // The button can be a moment old, and its chats may be on their way out already.
    let entry = by_id(list(doc, "deletedAgents"), id)
        .filter(|entry| deletion_remaining_ms(entry, now_ms()) > 0)?;
    let new = new_id();
    let entry = entry
        .to_string()
        .replace(&json!(id).to_string(), &json!(new).to_string());
    let mut entry: Value = serde_json::from_str(&entry).ok()?;
    let mut back = entry["agent"].take();
    let team = some_text(&back, "groupId")
        .filter(|team| group(doc, team).is_some_and(|group| !is_deleted(group)))
        .map(str::to_owned);
    let parent = some_text(&back, "parentId")
        .filter(|parent| team.is_some() && agent(doc, parent).is_some())
        .map(str::to_owned);
    let taken = live_agent_names(doc, team.as_deref(), None);
    let name = text(&back, "name").trim().to_owned();
    let renamed = is_taken(&name, &taken).then(|| {
        std::iter::once(format!("{name} (restored)"))
            .chain((2..).map(|index| format!("{name} (restored {index})")))
            .find(|name| !is_taken(name, &taken))
            .unwrap_or_default()
    });
    if let Some(name) = &renamed {
        back["name"] = json!(name);
    }
    back["groupId"] = json!(team);
    back["parentId"] = json!(parent);
    back["updatedAt"] = json!(iso_now());
    list_mut(doc, "agents")?.push(back);
    for edge in list(&entry, "edges") {
        let has_ends = ["source", "target"].iter().all(|end| {
            agent(doc, text(edge, end))
                .is_some_and(|agent| some_text(agent, "groupId") == team.as_deref())
        });
        if has_ends {
            let mut edge = edge.clone();
            edge["id"] = json!(new_id());
            list_mut(doc, "edges")?.push(edge);
        }
    }
    list_mut(doc, "tasks")?.extend(list(&entry, "tasks").iter().cloned());
    if !list(&entry, "messages").is_empty() {
        doc["messages"][&new] = entry["messages"].take();
    }
    retain(doc, "deletedAgents", |entry| text(entry, "id") != id);
    rename_in_history(doc, id, &new);
    enforce_managers(doc);
    set_updated(doc);
    renamed
}

/// Points what a team's chat and activity say of an agent at its new id.
fn rename_in_history(doc: &mut Value, old: &str, new: &str) {
    let logs = doc.get_mut("messages").and_then(Value::as_object_mut);
    let said = logs
        .into_iter()
        .flat_map(|logs| logs.values_mut())
        .filter_map(Value::as_array_mut)
        .flatten();
    for message in said {
        for key in ["senderId", "recipientId"] {
            if text(message, key) == old {
                message[key] = json!(new);
            }
        }
    }
    for event in list_mut(doc, "events").into_iter().flatten() {
        if text(event, "agentId") == old {
            event["agentId"] = json!(new);
        }
    }
}

/// Whether a member can leave its team now (`agentRemovalBlock`).
pub fn can_leave_team(doc: &Value, agent_id: &str) -> bool {
    let Some(group) = agent(doc, agent_id)
        .and_then(|agent| some_text(agent, "groupId"))
        .and_then(|id| group(doc, id))
    else {
        return false;
    };
    if [some_text(group, "leaderId"), some_text(group, "deputyId")].contains(&Some(agent_id)) {
        return false;
    }
    let members = members(doc, text(group, "id"));
    let has_work = list(doc, "tasks").iter().any(|task| {
        matches!(text(task, "status"), "queued" | "running")
            && members
                .iter()
                .any(|member| text(member, "id") == text(task, "agentId"))
    });
    let working = members.iter().any(|member| {
        matches!(
            Status::parse(text(member, "status")),
            Status::Running | Status::Planning | Status::Waiting | Status::Blocked
        )
    });
    !has_work && !working
}

/// `duplicateAgent`: the configuration only, without its profile, session, worktree and work.
pub fn copy_of_agent(agent: &Value) -> Value {
    let mut copy = agent.clone();
    if let Some(fields) = copy.as_object_mut() {
        for key in [
            "profileId",
            "threadId",
            "sessionRosterKey",
            "sessionTagged",
            "pastSessions",
            "worktreeRemoved",
            "pendingReplies",
            "reportedTaskIds",
        ] {
            fields.shift_remove(key);
        }
    }
    copy["id"] = json!(new_id());
    copy["name"] = json!(format!("{} copy", text(agent, "name")));
    copy["parentId"] = Value::Null;
    copy["status"] = json!("idle");
    copy["progress"] = json!(0);
    copy["x"] = json!(number(agent, "x") + 40.);
    copy["y"] = json!(number(agent, "y") + 40.);
    copy["createdAt"] = json!(iso_now());
    copy["worktree"] = json!("");
    copy["artifacts"] = json!([]);
    copy
}

/// `addTeamToState`: the members report to `leader_id`.
pub fn add_team(doc: &mut Value, new_group: &Value, new_members: &[Value], leader_id: &str) {
    let group_id = text(new_group, "id");
    if group(doc, group_id).is_some() || new_members.is_empty() {
        return;
    }
    if let Some(groups) = list_mut(doc, "groups") {
        groups.push(new_group.clone());
    }
    if let Some(agents) = list_mut(doc, "agents") {
        agents.extend(new_members.iter().map(|member| {
            let mut member = member.clone();
            member["groupId"] = json!(group_id);
            member
        }));
    }
    if let Some(edges) = list_mut(doc, "edges") {
        edges.extend(
            new_members
                .iter()
                .map(|member| text(member, "id"))
                .filter(|id| *id != leader_id)
                .map(|id| new_edge(leader_id, id, "delegation", "always")),
        );
    }
    enforce_managers(doc);
    let manager = group(doc, group_id)
        .and_then(manager_id)
        .and_then(|id| agent(doc, id))
        .map_or("none", |manager| text(manager, "name"));
    let count = new_members.len();
    let event = json!({
        "id": new_id(),
        "at": iso_now(),
        "agentId": null,
        "groupId": group_id,
        "tone": "success",
        "text": format!(
            "Team \"{}\" created with {count} member{}; manager: {manager}.",
            text(new_group, "name"),
            if count == 1 { "" } else { "s" },
        ),
    });
    if let Some(events) = list_mut(doc, "events") {
        events.push(event);
    }
    set_updated(doc);
}

/// `softDeleteGroup`: the members stay with the team until the hour to undo ends.
pub fn delete_group(doc: &mut Value, id: &str, delete_sessions: bool) {
    if group(doc, id).is_none_or(is_deleted) {
        return;
    }
    if let Some(group) = item_mut(doc, "groups", id) {
        group["deletedAt"] = json!(iso_now());
        if delete_sessions {
            group["deleteSessions"] = json!(true);
        }
    }
    for agent in list_mut(doc, "agents").into_iter().flatten() {
        if text(agent, "groupId") == id {
            agent["status"] = json!("idle");
            agent["progress"] = json!(0);
            agent["currentTask"] = json!(NO_ACTIVE_TASK);
        }
    }
    set_updated(doc);
}

/// The name a team comes back under when another live team took its own (`nextRestoredName`).
pub fn restored_name(doc: &Value, id: &str) -> Option<String> {
    let name = text(group(doc, id)?, "name").trim();
    let taken: HashSet<String> = list(doc, "groups")
        .iter()
        .filter(|other| text(other, "id") != id && !is_deleted(other))
        .map(|other| normalized_name(text(other, "name")))
        .collect();
    if !taken.contains(&normalized_name(name)) {
        return None;
    }
    std::iter::once(format!("{name} (restored)"))
        .chain((2..).map(|index| format!("{name} (restored {index})")))
        .find(|name| !taken.contains(&normalized_name(name)))
}

/// `restoreGroupWithFreeName`
pub fn restore_group(doc: &mut Value, id: &str) {
    let renamed = restored_name(doc, id);
    if let Some(group) = item_mut(doc, "groups", id)
        && let Some(fields) = group.as_object_mut()
        && fields.shift_remove("deletedAt").is_some()
    {
        fields.shift_remove("deleteSessions");
        if let Some(name) = renamed {
            fields.insert("name".into(), json!(name));
        }
        set_updated(doc);
    }
}

pub fn toggle(doc: &mut Value, kind: &str, id: &str, key: &str) {
    let on = super::document::by_id(list(doc, kind), id).is_some_and(|item| flag(item, key));
    let patch = json!({ key: !on });
    if kind == "groups" {
        update_group(doc, id, &patch);
    } else {
        update_agent(doc, id, &patch);
    }
}
