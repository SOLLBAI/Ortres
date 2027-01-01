//! Clearing teams whose hour to undo the deletion is over (`teamDeletion.ts`).

use std::collections::HashSet;

use serde_json::Value;

use super::state::{Agent, DeletedAgent, State, Tombstones, millis};

/// A deleted team or agent stays undoable for an hour, then it is purged.
pub const DELETED_TEAM_TTL_MS: i64 = 60 * 60 * 1_000;

fn deadlines(state: &State) -> impl Iterator<Item = (&str, i64)> {
    state.groups.iter().filter_map(|group| {
        let deleted = millis(group.deleted_at.as_deref()?)?;
        Some((group.id.as_str(), deleted + DELETED_TEAM_TTL_MS))
    })
}

/// When the next deleted team is purged.
pub fn next_purge(state: &State) -> Option<i64> {
    deadlines(state).map(|(_, deadline)| deadline).min()
}

/// Chats that cannot be deleted are tried for this long after the hour.
const GIVE_UP_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// When a deleted agent is purged: never when the time of its deletion cannot be read.
pub fn agent_deadline(entry: &DeletedAgent) -> Option<i64> {
    millis(&entry.deleted_at).map(|deleted| deleted + DELETED_TEAM_TTL_MS)
}

/// The chats to delete with an agent whose hour is over.
pub fn agent_thread_ids(state: &State, entry: &DeletedAgent, now_ms: i64) -> Vec<String> {
    let profile = &entry.agent.profile_id;
    let restorable = state
        .deleted_agents
        .iter()
        .filter(|other| {
            other.id != entry.id && agent_deadline(other).is_none_or(|due| due > now_ms)
        })
        .map(|other| &other.agent);
    let shared = profile.is_some()
        && state
            .agents
            .iter()
            .chain(restorable)
            .any(|agent| agent.profile_id == *profile);
    let of_profile = entry.profile_thread_ids.iter().filter(|_| !shared);
    let held: HashSet<&String> = state
        .agents
        .iter()
        .flat_map(|agent| {
            let past = agent.past_sessions.iter().map(|past| &past.thread_id);
            agent.thread_id.iter().chain(past)
        })
        .collect();
    let ids = entry.thread_ids.iter().chain(of_profile);
    ids.filter(|id| !held.contains(id)).cloned().collect()
}

/// Lets go of a deleted agent, when its chats are gone or cannot be deleted for days.
pub fn forget_agent(state: &mut State, id: &str, gone: bool, now_ms: i64, at: &str) -> bool {
    let before = state.deleted_agents.len();
    state.deleted_agents.retain(|entry| {
        let late = agent_deadline(entry).is_some_and(|due| due + GIVE_UP_MS <= now_ms);
        entry.id != id || !(gone || late)
    });
    if state.deleted_agents.len() == before {
        return false;
    }
    state.updated_at = at.into();
    true
}

fn expired(state: &State, now_ms: i64) -> HashSet<String> {
    deadlines(state)
        .filter(|(_, deadline)| *deadline <= now_ms)
        .map(|(id, _)| id.to_owned())
        .collect()
}

/// `purgedSessionThreadIds`: the sessions to delete with the next purge, with the members' earlier
/// ones: those of teams the user deleted with their sessions. Read before purging.
pub fn purged_session_thread_ids(state: &State, now_ms: i64) -> Vec<String> {
    let expired = expired(state, now_ms);
    let with_sessions = |agent: &&Agent| {
        agent
            .group_id
            .as_deref()
            .filter(|id| expired.contains(*id))
            .and_then(|id| state.group(id))
            .is_some_and(|group| group.delete_sessions == Some(true))
    };
    state
        .agents
        .iter()
        .filter(with_sessions)
        .flat_map(|agent| {
            let past = agent.past_sessions.iter().map(|past| &past.thread_id);
            agent.thread_id.iter().chain(past).cloned()
        })
        .collect()
}

/// A member whose worktree the purge should remove.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurgedMember {
    pub agent_name: String,
    pub thread_id: String,
}

/// `purgedMemberSessions`: the leader and the deputy stay out, since their work belongs to the
/// team's branch. Read before purging.
pub fn purged_member_sessions(state: &State, now_ms: i64) -> Vec<PurgedMember> {
    let expired = expired(state, now_ms);
    state
        .agents
        .iter()
        .filter_map(|agent| {
            let group = state.group(agent.group_id.as_deref()?)?;
            if !expired.contains(&group.id) || group.leads(&agent.id) {
                return None;
            }
            Some(PurgedMember {
                agent_name: agent.name.clone(),
                thread_id: agent.thread_id.clone()?,
            })
        })
        .collect()
}

/// `purgeDeletedGroups`: `false` when there was nothing to purge. Agents whose team is gone go too.
pub fn purge_deleted_groups(state: &mut State, now_ms: i64, at: &str) -> bool {
    let groups = expired(state, now_ms);
    let agents: HashSet<String> = state
        .agents
        .iter()
        .filter(|agent| {
            agent
                .group_id
                .as_deref()
                .is_some_and(|id| groups.contains(id) || state.group(id).is_none())
        })
        .map(|agent| agent.id.clone())
        .collect();
    if groups.is_empty() && agents.is_empty() {
        return false;
    }
    state.groups.retain(|group| !groups.contains(&group.id));
    state.agents.retain(|agent| !agents.contains(&agent.id));
    state
        .edges
        .retain(|edge| !agents.contains(&edge.source) && !agents.contains(&edge.target));
    state.tasks.retain(|task| !agents.contains(&task.agent_id));
    state
        .messages
        .retain(|id, _| !groups.contains(id) && !agents.contains(id));
    state.group_requests.retain(|request| {
        !groups.contains(&request.group_id) && !agents.contains(&request.agent_id)
    });
    state.proposals.retain(|proposal| {
        let by = proposal.get("createdBy").and_then(Value::as_str);
        !by.is_some_and(|by| agents.contains(by))
    });
    state.events.retain(|event| {
        !event
            .agent_id
            .as_ref()
            .is_some_and(|id| agents.contains(id))
            && !event
                .group_id
                .as_ref()
                .is_some_and(|id| groups.contains(id))
    });
    // The server may still hold the team: remember the purge so a merge cannot restore it.
    state.tombstones.add(&Tombstones {
        groups: groups.into_iter().collect(),
        agents: agents.into_iter().collect(),
        ..Tombstones::default()
    });
    state.updated_at = at.into();
    true
}
