//! Joining this client's document with the server's (`teamWorkspaceSync.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::state::{Agent, Edge, Group, State, Task, Tombstones, millis};

/// `managerTurnGroupIds`: the teams whose manager turn is running. Only their tools write the
/// server's copy during a turn, so a save must merge those teams first.
pub fn manager_turn_group_ids(state: &State) -> HashSet<String> {
    state
        .group_requests
        .iter()
        .filter(|request| {
            request.is_working()
                && state
                    .group(&request.group_id)
                    .is_some_and(|group| group.leads(&request.agent_id))
        })
        .map(|request| request.group_id.clone())
        .collect()
}

/// `withoutRemovedTasks`: the server copy without the cards that were taken off the board here
/// since it was saved. A card that another client started or tried again meanwhile stays.
pub fn without_removed_tasks(remote: &mut State, removed: &HashMap<String, Task>) {
    remote.tasks.retain(|task| match removed.get(&task.id) {
        None => true,
        Some(before) if before.waits_in_queue() => !task.waits_in_queue(),
        Some(before) => task.started_at != before.started_at,
    });
}

fn proposal_text<'a>(proposal: &'a Value, key: &str) -> &'a str {
    proposal
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Takes `items` whose id was not taken yet and that `keep` lets through.
fn add_new<T>(
    held: &mut Vec<T>,
    items: impl IntoIterator<Item = T>,
    id: impl Fn(&T) -> &str,
    keep: impl Fn(&T) -> bool,
) {
    let mut known: HashSet<String> = held.iter().map(|item| id(item).to_owned()).collect();
    for item in items {
        if keep(&item) && known.insert(id(&item).to_owned()) {
            held.push(item);
        }
    }
}

/// `mergeTeamWorkspaceFromServer`: takes only the working teams (`scope`; `None` is every team)
/// from the server. Everything else and any tombstoned id stay as they are here, so a stale copy
/// cannot restore a deleted agent or team, revert another team's link edit, or bring back a
/// decided proposal.
pub fn merge_from_server(local: &mut State, remote: &State, scope: Option<&HashSet<String>>) {
    local.tombstones.add(&remote.tombstones);
    let gone = local.tombstones.clone();
    let in_scope = |group: Option<&str>| {
        group.is_some_and(|group| scope.is_none_or(|scope| scope.contains(group)))
    };

    let held = std::mem::take(&mut local.agents);
    let from_server = remote
        .agents
        .iter()
        .filter(|agent| scope.is_none() || in_scope(agent.group_id.as_deref()))
        .map(
            |theirs| match held.iter().find(|agent| agent.id == theirs.id) {
                None => theirs.clone(),
                Some(ours) => Agent {
                    role: theirs.role.clone(),
                    instructions: theirs.instructions.clone(),
                    parent_id: theirs.parent_id.clone(),
                    x: theirs.x.clone(),
                    y: theirs.y.clone(),
                    ..ours.clone()
                },
            },
        )
        .collect::<Vec<_>>();
    let is_live = |agent: &Agent| {
        !gone.agents.contains(&agent.id)
            && !agent
                .group_id
                .as_ref()
                .is_some_and(|group| gone.groups.contains(group))
    };
    add_new(
        &mut local.agents,
        from_server.into_iter().chain(held),
        |agent| &agent.id,
        is_live,
    );

    let held = std::mem::take(&mut local.groups);
    let from_server = remote
        .groups
        .iter()
        .filter(|group| scope.is_none() || in_scope(Some(&group.id)))
        .map(
            |theirs| match held.iter().find(|group| group.id == theirs.id) {
                None => theirs.clone(),
                Some(ours) => Group {
                    name: theirs.name.clone(),
                    description: theirs
                        .description
                        .clone()
                        .or_else(|| ours.description.clone()),
                    require_approval: theirs.require_approval.or(ours.require_approval),
                    ..ours.clone()
                },
            },
        )
        .collect::<Vec<_>>();
    add_new(
        &mut local.groups,
        from_server.into_iter().chain(held),
        |group| &group.id,
        |group| !gone.groups.contains(&group.id),
    );

    let live: HashSet<&str> = local.agents.iter().map(|agent| agent.id.as_str()).collect();
    let scoped: HashSet<&str> = local
        .agents
        .iter()
        .filter(|agent| in_scope(agent.group_id.as_deref()))
        .map(|agent| agent.id.as_str())
        .collect();
    // A manager replaces its team's links, so those come from the server. Other teams keep the
    // links here, which include edits made while the manager was working.
    let has_ends =
        |edge: &Edge| live.contains(edge.source.as_str()) && live.contains(edge.target.as_str());
    let from_scope = |edge: &Edge| {
        scope.is_none()
            || scoped.contains(edge.source.as_str())
            || scoped.contains(edge.target.as_str())
    };
    local
        .edges
        .retain(|edge| !from_scope(edge) && has_ends(edge));
    local.edges.extend(
        remote
            .edges
            .iter()
            .filter(|edge| from_scope(edge) && has_ends(edge) && !gone.edges.contains(&edge.id))
            .cloned(),
    );

    local
        .tasks
        .retain(|task| live.contains(task.agent_id.as_str()));
    let of_scope =
        |agent: &str| live.contains(agent) && (scope.is_none() || scoped.contains(agent));
    add_new(
        &mut local.tasks,
        remote.tasks.iter().cloned(),
        |task| &task.id,
        |task| of_scope(&task.agent_id),
    );

    let kept = |proposal: &Value| {
        !gone
            .proposals
            .iter()
            .any(|id| id == proposal_text(proposal, "id"))
            && live.contains(proposal_text(proposal, "createdBy"))
    };
    local.proposals.retain(|proposal| kept(proposal));
    add_new(
        &mut local.proposals,
        remote.proposals.iter().cloned(),
        |proposal| proposal_text(proposal, "id"),
        |proposal| kept(proposal) && of_scope(proposal_text(proposal, "createdBy")),
    );

    let ours_is_later = millis(&local.updated_at)
        .zip(millis(&remote.updated_at))
        .is_some_and(|(ours, theirs)| ours > theirs);
    if !ours_is_later {
        local.updated_at.clone_from(&remote.updated_at);
    }
}

/// `rollbackWorkflowToServer`: drops the workflow edits here (links, members' team, parent,
/// position and prompt, removed members) for the server's copy after a save was refused because a
/// team runs. Everything else stays, so the next save carries no workflow change and goes through.
pub fn rollback_workflow(local: &mut State, remote: &State) {
    for agent in &mut local.agents {
        if let Some(stored) = remote.agent(&agent.id) {
            agent.group_id.clone_from(&stored.group_id);
            agent.parent_id.clone_from(&stored.parent_id);
            agent.x.clone_from(&stored.x);
            agent.y.clone_from(&stored.y);
            agent.instructions.clone_from(&stored.instructions);
        }
    }
    add_new(
        &mut local.agents,
        remote.agents.iter().cloned(),
        |agent| &agent.id,
        |_| true,
    );
    local.edges = remote
        .edges
        .iter()
        .filter(|edge| local.agent(&edge.source).is_some() && local.agent(&edge.target).is_some())
        .cloned()
        .collect();
    let Tombstones { agents, edges, .. } = &mut local.tombstones;
    agents.retain(|id| remote.agent(id).is_none());
    edges.retain(|id| !local.edges.iter().any(|edge| edge.id == *id));
}
