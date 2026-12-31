//! Team members that are at work without a session: nothing on the server moves them on, so the
//! app does (`orchestrationTick` of `orchestration.ts`, `finalizeGroupRequests` of `groupChat.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::json;

use super::stamp::Stamp;
use super::state::{Agent, Event, Message, State, Task};
use super::words::msg;

const MAX_EVENTS: usize = 200;

/// The agents whose session settles their work.
fn in_sessions(state: &State) -> HashSet<&str> {
    let requests = state.group_requests.iter();
    requests
        .filter(|request| request.is_running() && request.thread_id.is_some())
        .map(|request| request.agent_id.as_str())
        .collect()
}

fn simulated(state: &State) -> impl Iterator<Item = &Agent> {
    let in_sessions = in_sessions(state);
    state.agents.iter().filter(move |agent| {
        agent.group_id.is_some()
            && !state.is_in_deleted_group(agent)
            && !in_sessions.contains(agent.id.as_str())
    })
}

/// `hasSimulatedWork`
pub fn has_simulated_work(state: &State) -> bool {
    let mut requests = state.group_requests.iter();
    requests.any(|request| request.is_running() && request.thread_id.is_none())
        || simulated(state).any(|agent| {
            matches!(
                agent.status.as_str(),
                "running" | "planning" | "waiting" | "blocked"
            )
        })
}

/// 5 to 13 percent, from the random digits of a new id.
fn step(stamp: &mut Stamp) -> f64 {
    let digits: u32 = stamp.id().bytes().map(u32::from).sum();
    f64::from(5 + digits % 9)
}

/// `tickAgent`: the next status and progress. `None` when nothing moves.
fn next(state: &State, agent: &Agent, stamp: &mut Stamp) -> Option<(&'static str, f64)> {
    let progress = agent.progress.as_f64().unwrap_or_default();
    match agent.status.as_str() {
        "waiting" | "blocked" => {
            let waits_on = || {
                state.agents.iter().filter(|other| {
                    !state.is_in_deleted_group(other)
                        && state.edges.iter().any(|edge| {
                            edge.kind == "dependency"
                                && edge.target == agent.id
                                && edge.source == other.id
                        })
                })
            };
            if waits_on().any(|other| other.status == "failed") {
                (agent.status != "blocked").then_some(("blocked", progress))
            } else {
                waits_on()
                    .all(|other| other.status == "completed")
                    .then_some(("running", progress))
            }
        }
        "running" | "planning" => {
            let progress = (progress + step(stamp)).min(100.0);
            let status = if progress >= 100.0 {
                "completed"
            } else {
                "running"
            };
            Some((status, progress))
        }
        _ => None,
    }
}

/// Handed out, queued or planned by a manager; only a real reply settles it.
fn is_team_task(task: &Task) -> bool {
    task.queue.is_some()
        || task.assigned_by.is_some()
        || task.parent_task_id.is_some()
        || task.supersedes.is_some()
        || ["dependsOn", "expectedOutput", "parentTodoId"]
            .iter()
            .any(|key| task.extra.contains_key(*key))
}

/// Moves the simulated work on by one step. `false` when nothing moved.
pub fn tick(state: &mut State, stamp: &mut Stamp) -> bool {
    let moves: Vec<(String, &'static str, f64)> = simulated(state)
        .filter_map(|agent| {
            let (status, progress) = next(state, agent, stamp)?;
            Some((agent.id.clone(), status, progress))
        })
        .collect();
    let mut events = Vec::new();
    for (id, status, progress) in &moves {
        let Some(agent) = state.agent_mut(id) else {
            continue;
        };
        let (words, tone) = match *status {
            "completed" => ("completed its task.", "success"),
            "running" if matches!(agent.status.as_str(), "waiting" | "blocked") => {
                ("unblocked and started.", "info")
            }
            _ => ("", ""),
        };
        if !words.is_empty() {
            events.push(Event {
                id: stamp.id(),
                at: stamp.at.into(),
                agent_id: Some(id.clone()),
                text: format!("{} {words}", agent.name),
                tone: tone.into(),
                ..Event::default()
            });
        }
        agent.status = (*status).into();
        agent.progress = json!(*progress as i64);
    }
    state.events.extend(events);
    let extra = state.events.len().saturating_sub(MAX_EVENTS);
    state.events.drain(..extra);
    let moved_tasks = follow_agents(state, stamp.at);
    let answered = finalize_requests(state, stamp);
    let moved = !moves.is_empty() || moved_tasks || answered;
    if moved {
        state.updated_at = stamp.at.into();
    }
    moved
}

/// A task that no session settles goes on with its agent.
fn follow_agents(state: &mut State, at: &str) -> bool {
    let agents: HashMap<String, Agent> = simulated_or_alone(state);
    let mut moved = false;
    for task in &mut state.tasks {
        let Some(agent) = agents.get(&task.agent_id) else {
            continue;
        };
        if is_team_task(task) || !task.is_open() {
            continue;
        }
        let status = match agent.status.as_str() {
            "completed" => "completed",
            "running" => "running",
            "blocked" | "failed" => "failed",
            _ => &task.status,
        }
        .to_owned();
        if status == task.status && agent.progress == task.progress {
            continue;
        }
        moved = true;
        task.progress = agent.progress.clone();
        if matches!(status.as_str(), "completed" | "failed") {
            task.finished_at = Some(at.into());
            task.result = if status == "completed" {
                "Work completed."
            } else {
                "Blocked."
            }
            .into();
        }
        task.status = status;
    }
    moved
}

/// The web moves the tasks of lone agents as well, though it never simulates those agents.
fn simulated_or_alone(state: &State) -> HashMap<String, Agent> {
    let in_sessions = in_sessions(state);
    state
        .agents
        .iter()
        .filter(|agent| {
            !state.is_in_deleted_group(agent) && !in_sessions.contains(agent.id.as_str())
        })
        .map(|agent| (agent.id.clone(), agent.clone()))
        .collect()
}

/// `finalizeGroupRequests`: a request without a session ends with its agent.
fn finalize_requests(state: &mut State, stamp: &mut Stamp) -> bool {
    let ended: Vec<(String, bool)> = state
        .group_requests
        .iter()
        .filter(|request| request.is_running() && request.thread_id.is_none())
        .filter_map(|request| {
            let status = state.agent(&request.agent_id)?.status.as_str();
            matches!(status, "completed" | "failed" | "blocked")
                .then(|| (request.id.clone(), status == "completed"))
        })
        .collect();
    for (id, succeeded) in &ended {
        let Some(request) = state.request_mut(id) else {
            continue;
        };
        request.status = if *succeeded { "done" } else { "failed" }.into();
        let request = request.clone();
        let log = state.log_mut(&request.group_id);
        let told = log.iter().any(|message| {
            message.is_final && message.request_id.as_deref() == Some(request.message_id.as_str())
        });
        if told {
            continue;
        }
        let words = if *succeeded {
            "Done: {task}"
        } else {
            "Could not finish: {task}"
        };
        log.push(Message {
            id: stamp.id(),
            role: "agent".into(),
            text: msg(words, &[("task", json!(request.text))]),
            at: stamp.at.into(),
            sender_id: Some(request.agent_id),
            request_id: Some(request.message_id.clone()),
            reply_to_id: Some(request.message_id),
            visibility: Some("group".into()),
            is_final: true,
            ..Message::default()
        });
    }
    !ended.is_empty()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::state::parse;
    use super::*;

    fn state() -> State {
        let agent = |id: &str, status: &str| {
            json!({ "id": id, "name": id, "status": status, "progress": 95, "groupId": "g",
                "role": "", "specialization": "", "instructions": "", "currentTask": "",
                "providerInstanceId": "p", "providerLabel": "P", "model": "m", "harness": "P",
                "skills": [], "executionMode": "supervised", "parentId": null, "x": 0, "y": 0 })
        };
        let doc = json!({
            "version": 1, "projectId": "p1",
            "agents": [agent("ana", "running"), agent("ben", "waiting"), agent("cho", "running")],
            "groups": [{ "id": "g", "name": "G" }],
            "edges": [{ "id": "e", "source": "ana", "target": "ben", "kind": "dependency",
                "condition": "" }],
            "tasks": [{ "id": "t", "agentId": "ana", "title": "Draw", "status": "running",
                "progress": 95, "startedAt": "2026-12-30T10:00:00.000Z", "finishedAt": null,
                "result": "" }],
            "messages": {}, "events": [],
            "groupRequests": [{ "id": "r", "messageId": "m", "agentId": "cho", "groupId": "g",
                "threadId": "thread", "status": "running", "text": "Build" }],
            "updatedAt": "2026-12-30T10:00:00.000Z",
        });
        parse(&doc.to_string(), "p1").unwrap()
    }

    fn tick_once(state: &mut State) -> bool {
        let mut next = 0;
        let mut ids = move || {
            next += 1;
            format!("id-{next}")
        };
        tick(
            state,
            &mut Stamp {
                at: "2026-12-30T10:01:00.000Z",
                ids: &mut ids,
            },
        )
    }

    #[test]
    fn a_member_without_a_session_finishes_and_lets_the_next_one_start() {
        let mut state = state();
        assert!(has_simulated_work(&state));
        assert!(tick_once(&mut state));
        assert_eq!(state.agent("ana").unwrap().status, "completed");
        assert_eq!(state.tasks[0].result, "Work completed.");
        assert_eq!(state.agent("ben").unwrap().status, "waiting");
        assert!(tick_once(&mut state));
        assert_eq!(state.agent("ben").unwrap().status, "running");
        assert_eq!(
            state.events.last().unwrap().text,
            "ben unblocked and started."
        );
        assert!(tick_once(&mut state));
        assert!(!has_simulated_work(&state));
        assert!(!tick_once(&mut state));
    }

    #[test]
    fn a_member_in_a_session_is_left_to_it() {
        let mut state = state();
        tick_once(&mut state);
        let cho = state.agent("cho").unwrap();
        assert_eq!(
            (cho.status.as_str(), &cho.progress),
            ("running", &json!(95))
        );
        assert_eq!(state.group_requests[0].status, "running");
    }

    #[test]
    fn a_request_without_a_session_ends_with_its_agent() {
        let mut state = state();
        state.group_requests[0].thread_id = None;
        tick_once(&mut state);
        assert_eq!(state.group_requests[0].status, "done");
        let last = state.log("g").last().unwrap();
        assert!(last.is_final && last.text.starts_with("Done: Build"));
    }
}
