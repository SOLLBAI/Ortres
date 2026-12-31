//! A member's sessions and worktrees (`retiredSessions.ts`, `memberWorktrees.ts`) and what starting
//! a member writes down (`startAgents` of `orchestration.ts`).

use std::collections::HashSet;

use super::stamp::Stamp;
use super::state::{
    Agent, Event, Group, NO_ACTIVE_TASK, PastSession, State, Task, Worktree, millis,
};
use crate::js_text::js_trim;

const PAST_SESSION_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_PAST_SESSIONS: usize = 30;
const MAX_EVENTS: usize = 200;

impl Agent {
    /// `retireSession`: records `thread_id` as a session the agent left.
    pub fn retire_session(&mut self, thread_id: Option<&str>, task: &str, at: &str) {
        let Some(thread_id) = thread_id else {
            return;
        };
        self.past_sessions
            .retain(|session| session.thread_id != thread_id);
        self.past_sessions.push(PastSession {
            thread_id: thread_id.into(),
            task: task.into(),
            ended_at: at.into(),
            ..PastSession::default()
        });
    }

    /// An agent with a live session is now set to another provider, so its next turn must start a
    /// new session.
    pub fn changed_provider(&self) -> bool {
        self.thread_id.is_some()
            && self
                .session_provider_instance_id
                .as_ref()
                .is_some_and(|instance| *instance != self.provider_instance_id)
    }

    /// `worktreeToReuse`: the kept worktree a turn starts a new branch in.
    pub fn worktree_to_reuse(&self, first_turn: bool) -> Option<&str> {
        let kept = self.kept_worktree.as_ref()?;
        (first_turn || kept.finished).then_some(kept.path.as_str())
    }
}

/// Threads that must stay open: every agent's current session and any a running request holds.
fn busy_threads(state: &State) -> HashSet<&str> {
    let current = state
        .agents
        .iter()
        .filter_map(|agent| agent.thread_id.as_deref());
    let held = state
        .group_requests
        .iter()
        .filter(|request| request.is_running())
        .filter_map(|request| request.thread_id.as_deref());
    current.chain(held).collect()
}

/// `pastSessionsToArchive`: past sessions to archive now. `may_archive` is false while the app sees
/// a run in the thread.
pub fn past_sessions_to_archive(state: &State, may_archive: impl Fn(&str) -> bool) -> Vec<String> {
    let busy = busy_threads(state);
    let mut out: Vec<String> = Vec::new();
    for session in state.agents.iter().flat_map(|agent| &agent.past_sessions) {
        let id = &session.thread_id;
        if session.archived_at.is_none()
            && !busy.contains(id.as_str())
            && !out.contains(id)
            && may_archive(id)
        {
            out.push(id.clone());
        }
    }
    out
}

pub fn mark_past_session_archived(state: &mut State, thread_id: &str, at: &str) {
    for session in state
        .agents
        .iter_mut()
        .flat_map(|agent| &mut agent.past_sessions)
    {
        if session.thread_id == thread_id && session.archived_at.is_none() {
            session.archived_at = Some(at.into());
        }
    }
}

/// `expiredPastSessions`: archived past sessions to delete, past the retention window or beyond a
/// member's cap.
pub fn expired_past_sessions(state: &State, now_ms: i64) -> Vec<String> {
    let busy = busy_threads(state);
    let mut out: Vec<String> = Vec::new();
    for agent in &state.agents {
        let over = agent.past_sessions.len().saturating_sub(MAX_PAST_SESSIONS);
        let archived = agent
            .past_sessions
            .iter()
            .filter(|session| !busy.contains(session.thread_id.as_str()))
            .filter_map(|session| Some((session, session.archived_at.as_deref()?)));
        for (index, (session, at)) in archived.enumerate() {
            let old = millis(at).is_some_and(|at| now_ms - at >= PAST_SESSION_RETENTION_MS);
            if (old || index < over) && !out.contains(&session.thread_id) {
                out.push(session.thread_id.clone());
            }
        }
    }
    out
}

pub fn drop_past_session(state: &mut State, thread_id: &str) {
    for agent in &mut state.agents {
        agent
            .past_sessions
            .retain(|session| session.thread_id != thread_id);
    }
}

pub fn same_path(left: &str, right: &str) -> bool {
    let plain = |path: &str| path.replace('\\', "/").trim_end_matches('/').to_lowercase();
    plain(left) == plain(right)
}

/// `removableMemberWorktreePath`: whether a path is a member's own worktree the app may manage, not
/// the manager's and not the project folder.
pub fn is_member_worktree(
    group: &Group,
    agent_id: &str,
    worktree: Option<&str>,
    project_root: &str,
) -> bool {
    worktree.is_some_and(|path| {
        !js_trim(path).is_empty() && !group.leads(agent_id) && !same_path(path, project_root)
    })
}

/// `needsOwnWorktree`
pub fn needs_own_worktree(group: &Group, agent_id: &str, task: Option<&Task>) -> bool {
    if group.leads(agent_id) {
        return group.members_get_worktrees();
    }
    task.and_then(|task| task.worktree).unwrap_or(true)
}

/// `recoveryWorktree`: the worktree a new session carries on in when a run stopped mid-task.
pub fn recovery_worktree(
    path: Option<&str>,
    branch: Option<&str>,
    project_root: &str,
) -> Option<Worktree> {
    let path = path.filter(|path| !js_trim(path).is_empty() && !same_path(path, project_root))?;
    Some(Worktree {
        path: path.into(),
        branch: branch.map(str::to_owned),
    })
}

/// `memberTaskSettled`: nothing the member handed out is still open, so its branch may be left.
pub fn member_task_settled(state: &State, agent_id: &str) -> bool {
    !state
        .tasks
        .iter()
        .any(|task| task.assigned_by.as_deref() == Some(agent_id) && task.is_open())
}

/// `startAgents` for one agent: its status by the links it waits on, and a task unless one runs.
pub fn start_agent(state: &mut State, agent_id: &str, stamp: &mut Stamp) {
    let Some(agent) = state
        .agent(agent_id)
        .filter(|agent| !state.is_in_deleted_group(agent))
    else {
        return;
    };
    let waits_on: Vec<&Agent> = state
        .agents
        .iter()
        .filter(|other| {
            !state.is_in_deleted_group(other)
                && state.edges.iter().any(|edge| {
                    edge.target == agent_id && edge.kind == "dependency" && edge.source == other.id
                })
        })
        .collect();
    let status = if waits_on.iter().any(|other| other.status == "failed") {
        "blocked"
    } else if waits_on.iter().any(|other| other.status != "completed") {
        "waiting"
    } else {
        "running"
    };
    let name = agent.name.clone();
    let progress = agent.progress.clone();
    let title = if agent.current_task == NO_ACTIVE_TASK {
        "Execute assigned work".to_owned()
    } else {
        agent.current_task.clone()
    };
    let does = if status == "waiting" {
        "is waiting for dependencies"
    } else {
        "started"
    };
    state.events.push(Event {
        id: stamp.id(),
        at: stamp.at.into(),
        agent_id: Some(agent_id.into()),
        text: format!("{name} {does}."),
        tone: if status == "blocked" { "error" } else { "info" }.into(),
        ..Event::default()
    });
    let runs = state
        .tasks
        .iter()
        .any(|task| task.agent_id == agent_id && task.status == "running");
    if !runs {
        state.tasks.push(Task {
            id: stamp.id(),
            agent_id: agent_id.into(),
            title,
            status: if status == "running" {
                "running"
            } else {
                "queued"
            }
            .into(),
            progress,
            started_at: stamp.at.into(),
            ..Task::default()
        });
    }
    if let Some(agent) = state.agent_mut(agent_id) {
        agent.status = status.into();
    }
    let extra = state.events.len().saturating_sub(MAX_EVENTS);
    state.events.drain(..extra);
    state.updated_at = stamp.at.into();
}
