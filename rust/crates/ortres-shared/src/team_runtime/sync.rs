//! Joining this client's document with the server's (`teamWorkspaceSync.ts`).

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::state::{Agent, Edge, Group, Message, Request, State, Task, Tombstones, millis};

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

fn field<'a>(item: &'a Value, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or_default()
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
        !gone.proposals.iter().any(|id| id == field(proposal, "id"))
            && live.contains(field(proposal, "createdBy"))
    };
    local.proposals.retain(|proposal| kept(proposal));
    add_new(
        &mut local.proposals,
        remote.proposals.iter().cloned(),
        |proposal| field(proposal, "id"),
        |proposal| kept(proposal) && of_scope(field(proposal, "createdBy")),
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

/// What the server held when this client last read or saved it, to tell which side changed.
#[derive(Clone, Debug, Default)]
pub struct Base(State);

impl Base {
    pub fn of(state: &State) -> Self {
        Self(State {
            agents: state.agents.clone(),
            edges: state.edges.clone(),
            groups: state.groups.clone(),
            tasks: state.tasks.clone(),
            cards: state.cards.clone(),
            proposals: state.proposals.clone(),
            group_requests: state.group_requests.clone(),
            events: state.events.clone(),
            deleted_agents: state.deleted_agents.clone(),
            ..State::default()
        })
    }
}

fn values<T: Serialize>(items: &[T]) -> Vec<Value> {
    items
        .iter()
        .filter_map(|item| serde_json::to_value(item).ok())
        .collect()
}

fn find<'a>(items: &'a [Value], key: &str, id: &Value) -> Option<&'a Value> {
    items.iter().find(|item| item.get(key) == Some(id))
}

/// Each field from the side that changed it; `ours` when both did.
fn join_fields(base: &Value, ours: &Value, theirs: &Value) -> Value {
    let (Some(base), Some(ours), Some(theirs)) =
        (base.as_object(), ours.as_object(), theirs.as_object())
    else {
        return ours.clone();
    };
    let mut joined = ours.clone();
    for key in ours.keys().chain(theirs.keys()) {
        if ours.get(key) != base.get(key) {
            continue;
        }
        match theirs.get(key) {
            Some(value) => joined.insert(key.clone(), value.clone()),
            None => joined.shift_remove(key),
        };
    }
    Value::Object(joined)
}

/// How one list of the document is joined.
struct Join<'a> {
    /// The field that names an item.
    key: &'a str,
    /// An item the server lacks stays, since a client that saved an older copy may have lost it.
    keeps_missing: bool,
    /// An item the server no longer has goes, even one changed here.
    removal_wins: bool,
    /// The item when ours must stand against theirs, changed or not.
    ours_stands: &'a dyn Fn(&Value, &Value) -> Option<Value>,
}

/// The joined list, and whether something of ours stands that the server had overwritten.
fn join_list<T: Serialize + DeserializeOwned>(
    base: &[T],
    ours: &mut Vec<T>,
    theirs: &[T],
    join: &Join,
) -> bool {
    let (base, held, theirs) = (values(base), values(ours), values(theirs));
    let ids = |items: &[Value]| -> Vec<Value> {
        items
            .iter()
            .filter_map(|item| item.get(join.key).cloned())
            .collect()
    };
    let mut stood = false;
    let item = |id: &Value, stood: &mut bool| -> Option<Value> {
        let was = find(&base, join.key, id);
        match (find(&held, join.key, id), find(&theirs, join.key, id)) {
            (Some(ours), Some(theirs)) => match (join.ours_stands)(ours, theirs) {
                Some(kept) => {
                    *stood |= kept != *theirs;
                    Some(kept)
                }
                None => Some(join_fields(was.unwrap_or(ours), ours, theirs)),
            },
            (Some(ours), None) => {
                let untouched = was == Some(ours) && !join.keeps_missing;
                let deleted = untouched || (was.is_some() && join.removal_wins);
                (!deleted).then(|| ours.clone())
            }
            // Deleted here, and nobody did anything with it since.
            (None, theirs) if was.is_some() && was == theirs => None,
            (None, theirs) => theirs.cloned(),
        }
    };
    let (ours_order, theirs_order) = (ids(&held), ids(&theirs));
    let (first, then) = if ours_order == ids(&base) {
        (theirs_order, ours_order)
    } else {
        (ours_order, theirs_order)
    };
    let mut order: Vec<Value> = Vec::new();
    for id in first.into_iter().chain(then) {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    let joined: Option<Vec<T>> = order
        .iter()
        .filter_map(|id| item(id, &mut stood))
        .map(|value| serde_json::from_value(value).ok())
        .collect();
    if let Some(joined) = joined {
        *ours = joined;
    }
    stood
}

/// What an agent's session changes of it while a turn runs.
fn keep_session(agent: &mut Agent, ours: Agent) {
    *agent = Agent {
        name: std::mem::take(&mut agent.name),
        role: std::mem::take(&mut agent.role),
        specialization: std::mem::take(&mut agent.specialization),
        instructions: std::mem::take(&mut agent.instructions),
        skills: std::mem::take(&mut agent.skills),
        execution_mode: std::mem::take(&mut agent.execution_mode),
        follows_team_access: agent.follows_team_access,
        parent_id: agent.parent_id.take(),
        group_id: agent.group_id.take(),
        x: agent.x.take(),
        y: agent.y.take(),
        extra: std::mem::take(&mut agent.extra),
        ..ours
    };
}

/// Joins what the server holds now into the document here, field by field: what only the other side
/// changed since `base` is taken. The web app keeps its own copy of every request and task instead,
/// so a client that stayed open can save an old one: a turn or task that ended here stays ended,
/// and the requests in `mine`, which this client runs, stay as they are here.
/// `true` when the server must be told so again.
pub fn reconcile(local: &mut State, base: &Base, remote: &State, mine: &HashSet<String>) -> bool {
    let base = &base.0;
    let runs = |request: &&Request| request.is_running() && mine.contains(&request.id);
    let running: Vec<Request> = local.group_requests.iter().filter(runs).cloned().collect();
    let working: Vec<Agent> = running
        .iter()
        .filter_map(|request| local.agent(&request.agent_id).cloned())
        .collect();
    let never = |_: &Value, _: &Value| None;
    let plain = Join {
        key: "id",
        keeps_missing: false,
        removal_wins: false,
        ours_stands: &never,
    };
    local.tombstones.add(&remote.tombstones);
    join_list(&base.agents, &mut local.agents, &remote.agents, &plain);
    for ours in working {
        if let Some(agent) = local.agent_mut(&ours.id) {
            keep_session(agent, ours);
        }
    }
    join_list(&base.groups, &mut local.groups, &remote.groups, &plain);
    join_list(&base.edges, &mut local.edges, &remote.edges, &plain);
    join_list(
        &base.proposals,
        &mut local.proposals,
        &remote.proposals,
        &plain,
    );
    join_list(&base.events, &mut local.events, &remote.events, &plain);
    join_list(
        &base.deleted_agents,
        &mut local.deleted_agents,
        &remote.deleted_agents,
        // It was brought back or purged elsewhere.
        &Join {
            removal_wins: true,
            ..plain
        },
    );
    let cards = Join {
        key: "number",
        keeps_missing: true,
        ..plain
    };
    join_list(&base.cards, &mut local.cards, &remote.cards, &cards);
    let is_open = |item: &Value| matches!(field(item, "status"), "queued" | "running");
    let task = |ours: &Value, theirs: &Value| {
        let same_try = field(ours, "startedAt") == field(theirs, "startedAt");
        let ended = !is_open(ours) && same_try;
        let runs_here = running
            .iter()
            .any(|request| request.handoff_task_id.as_deref() == Some(field(ours, "id")));
        (is_open(theirs) && (ended || runs_here)).then(|| ours.clone())
    };
    let request = |ours: &Value, theirs: &Value| {
        let same_turn = field(ours, "turnMessageId") == field(theirs, "turnMessageId");
        let ended = !is_open(ours) && same_turn;
        let runs_here = is_open(ours) && mine.contains(field(ours, "id"));
        let mut kept = (is_open(theirs) && (ended || runs_here)).then(|| ours.clone())?;
        if runs_here && same_turn {
            // Another client can stop the turn that runs here.
            for key in ["stopRequested", "teamStop"] {
                if let Some(asked) = theirs.get(key) {
                    kept[key] = asked.clone();
                }
            }
        }
        Some(kept)
    };
    let tasks = Join {
        key: "id",
        keeps_missing: true,
        removal_wins: false,
        ours_stands: &task,
    };
    let mut stood = join_list(&base.tasks, &mut local.tasks, &remote.tasks, &tasks);
    let requests = Join {
        ours_stands: &request,
        ..tasks
    };
    stood |= join_list(
        &base.group_requests,
        &mut local.group_requests,
        &remote.group_requests,
        &requests,
    );
    // An older copy was saved over the turns that run here.
    stood |= running
        .iter()
        .any(|request| remote.request(&request.id).is_none());
    for (id, log) in &remote.messages {
        join_log(local.log_mut(id), log);
    }
    let gone = local.tombstones.clone();
    local
        .agents
        .retain(|agent| !gone.agents.contains(&agent.id));
    local
        .groups
        .retain(|group| !gone.groups.contains(&group.id));
    local.edges.retain(|edge| !gone.edges.contains(&edge.id));
    local
        .proposals
        .retain(|proposal| !gone.proposals.iter().any(|id| id == field(proposal, "id")));
    // What a team left behind that was moved to another project is not kept for it here.
    let agents: HashSet<String> = local.agents.iter().map(|agent| agent.id.clone()).collect();
    let moved = |agent_id: &str| {
        !agents.contains(agent_id) && base.agents.iter().any(|agent| agent.id == agent_id)
    };
    let known = |id: &str| remote.tasks.iter().any(|task| task.id == id);
    local
        .tasks
        .retain(|task| known(&task.id) || !moved(&task.agent_id));
    local
        .group_requests
        .retain(|request| remote.request(&request.id).is_some() || !moved(&request.agent_id));
    if millis(&remote.updated_at) > millis(&local.updated_at) {
        local.updated_at.clone_from(&remote.updated_at);
    }
    stood
}

/// Adds the messages only the server has, each at its time. A waiting message that another client
/// sent waits no more.
fn join_log(held: &mut Vec<Message>, theirs: &[Message]) {
    for message in theirs {
        if let Some(ours) = held.iter_mut().find(|ours| ours.id == message.id) {
            if ours.pending && !message.pending {
                ours.pending = false;
                ours.request_id.clone_from(&message.request_id);
            }
            if ours.open_question().is_some() && message.ask.is_some() {
                ours.ask.clone_from(&message.ask);
            }
            continue;
        }
        let at = millis(&message.at);
        let place = held
            .iter()
            .rposition(|ours| millis(&ours.at) <= at)
            .map_or(0, |index| index + 1);
        held.insert(place, message.clone());
    }
}
