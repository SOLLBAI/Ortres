//! A request's life besides its answer: started, stopped, held, lost, or finished by the user
//! (`groupChat.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::json;

use super::sessions::start_agent;
use super::settle::tell_waiting;
use super::stamp::Stamp;
use super::state::{Agent, Group, Message, Reply, Request, State, Task};
use super::task_queue::{QueueChange, apply_queue_ops, latest_task_of};
use super::text::task_headline;
use super::turn::{QueueOp, RuleChange};
use super::user_rules::apply_rule_changes;
use super::words::msg;
use crate::team_work::names_other_work;

/// A task another agent handed to the member this request goes to.
#[derive(Clone, Debug, PartialEq)]
pub struct Handoff {
    pub from_agent_id: String,
    pub task_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct StartRequest {
    /// The team, or the agent's own id for a standalone agent's chat.
    pub group_id: String,
    pub agent_id: String,
    pub text: String,
    pub request_id: String,
    pub thread_id: String,
    /// `thread_id` is a new session that replaces the agent's old one.
    pub new_session: bool,
    pub turn_message_id: String,
    pub handoff: Option<Handoff>,
    /// Messages already in the chat that this request sends together.
    pub batched_message_ids: Vec<String>,
    pub depth: Option<u64>,
    pub answers_manager: bool,
    /// The opening message stays in the session (results routed back to an agent).
    pub hidden: bool,
    /// The hand-off this request carries on with, without a new hand-off message.
    pub continues_task_id: Option<String>,
    pub takeover: bool,
    pub status_wake: bool,
    /// The failed task this request takes over.
    pub supersedes_task_id: Option<String>,
    /// A failed hand-off the user told this member to carry on with.
    pub resumes_task_id: Option<String>,
    pub reports_task_ids: Vec<String>,
    /// The message with the question of the agent that this answers.
    pub answers_message_id: Option<String>,
}

/// `startGroupRequest`: delivers a request to one member and starts its session. `false` when the
/// member or its team is gone.
pub fn start_request(state: &mut State, input: StartRequest, stamp: &mut Stamp) -> bool {
    let Some(agent) = state.agent(&input.agent_id) else {
        return false;
    };
    let standalone = agent.group_id.is_none() && input.group_id == agent.id;
    let in_team = agent.group_id.as_ref() == Some(&input.group_id)
        && state
            .group(&input.group_id)
            .is_some_and(|group| !group.is_deleted());
    if !standalone && !in_team {
        return false;
    }
    let name = agent.name.clone();
    let resumes = input.resumes_task_id.as_deref();
    let runs = input
        .handoff
        .as_ref()
        .map(|handoff| handoff.task_id.as_str());
    let runs = runs.or(resumes);
    for task in &mut state.tasks {
        if Some(task.id.as_str()) != runs {
            continue;
        }
        task.cancelled = false;
        task.status = "running".into();
        task.finished_at = None;
        if runs == resumes {
            // Tells another client that this try is newer than the one it took off the board.
            task.started_at = stamp.at.into();
        }
    }
    if let Some(agent) = state.agent_mut(&input.agent_id) {
        begin(agent, &input, stamp.at);
    }
    let resumed = resumes.and_then(|id| state.task(id));
    if let Some((asker, title)) =
        resumed.and_then(|task| Some((task.assigned_by.clone()?, task.title.clone())))
        && let Some(asker) = state.agent_mut(&asker)
    {
        asker.pending_replies.push(Reply {
            from_name: name.clone(),
            text: format!(
                "[The user told me to carry on with this task myself, so do not hand it to anyone else; I will reply when it is done]\n{title}"
            ),
            ..Reply::default()
        });
    }
    let known = state.tasks.len();
    start_agent(state, &input.agent_id, stamp);
    if input.supersedes_task_id.is_some() {
        for task in &mut state.tasks[known..] {
            task.supersedes.clone_from(&input.supersedes_task_id);
            task.takeover = true;
        }
    }
    post_opening(state, &input, &name, stamp.at);
    state.group_requests.push(Request {
        id: input.request_id.clone(),
        group_id: input.group_id,
        agent_id: input.agent_id,
        message_id: input.request_id,
        text: input.text,
        status: "running".into(),
        created_at: stamp.at.into(),
        thread_id: Some(input.thread_id),
        turn_message_id: Some(input.turn_message_id),
        handoff_task_id: input
            .handoff
            .map(|handoff| handoff.task_id)
            .or(input.continues_task_id)
            .or(input.resumes_task_id),
        depth: input.depth,
        answers_manager: input.answers_manager,
        takeover: input.takeover,
        status_wake: input.status_wake,
        ..Request::default()
    });
    state.updated_at = stamp.at.into();
    true
}

/// The agent as its new request takes it over: the replies it waited to hear go into this turn's
/// text, and a member that starts work is not paused any more.
fn begin(agent: &mut Agent, input: &StartRequest, at: &str) {
    agent.pending_replies.clear();
    agent.paused_by_user = false;
    if input.new_session {
        // A new session needs the team again, its own tag and its own worktree.
        agent.session_roster_key = None;
        agent.session_tagged = false;
        agent.worktree_removed = false;
        let left = agent
            .thread_id
            .take()
            .filter(|thread| *thread != input.thread_id);
        let task = agent.current_task.clone();
        agent.retire_session(left.as_deref(), &task, at);
    }
    agent.status = "idle".into();
    agent.progress = json!(0);
    agent.current_task.clone_from(&input.text);
    agent.thread_id = Some(input.thread_id.clone());
    agent.session_provider_instance_id = Some(agent.provider_instance_id.clone());
    for id in &input.reports_task_ids {
        if !agent.reported_task_ids.contains(id) {
            agent.reported_task_ids.push(id.clone());
        }
    }
}

/// What was written along with a card taken from To do. The card itself has its words on the board.
fn without_card_words<'a>(task: &Task, text: &'a str) -> Option<&'a str> {
    let words = format!("card #{}: {}\n\n", task.card?, task.card_text.as_ref()?);
    text.strip_prefix(&words)
        .filter(|rest| rest.starts_with("card #"))
}

/// The chat message a request opens with, or the waiting messages it sends together.
fn post_opening(state: &mut State, input: &StartRequest, name: &str, at: &str) {
    if !input.batched_message_ids.is_empty() {
        for message in state.log_mut(&input.group_id) {
            if input.batched_message_ids.contains(&message.id) {
                message.pending = false;
                message.recipient_id = Some(input.agent_id.clone());
                message.request_id = Some(input.request_id.clone());
            }
        }
        return;
    }
    let mut message = Message {
        id: input.request_id.clone(),
        role: "user".into(),
        text: input.text.clone(),
        at: at.into(),
        recipient_id: Some(input.agent_id.clone()),
        request_id: Some(input.request_id.clone()),
        reply_to_id: input.answers_message_id.clone(),
        visibility: Some(if input.hidden { "session" } else { "group" }.into()),
        ..Message::default()
    };
    if let Some(handoff) = &input.handoff {
        let task = state.task(&handoff.task_id);
        message.handoff_task_id = Some(handoff.task_id.clone());
        let shown = task
            .and_then(|task| task.chat_text.as_deref())
            .or_else(|| without_card_words(task?, &input.text));
        message.role = "agent".into();
        message.text = format!("@{name} {}", shown.unwrap_or(&input.text));
        message.sender_id = Some(handoff.from_agent_id.clone());
        message.visibility = Some("group".into());
    }
    state.log_mut(&input.group_id).push(message);
}

/// `resumableTask`: the hand-off a user's message to a member carries on with: its latest task,
/// when someone handed it out and it stopped without being finished by anyone else.
pub fn resumable_task<'a>(state: &'a State, agent_id: &str, message: &str) -> Option<&'a Task> {
    let latest = latest_task_of(&state.tasks, agent_id)?;
    let handed_out = latest
        .assigned_by
        .as_deref()
        .is_some_and(|by| by != agent_id);
    let finished_elsewhere = state.tasks.iter().any(|task| {
        task.supersedes.as_ref() == Some(&latest.id) && task.status == "completed" && !task.takeover
    });
    (handed_out
        && matches!(latest.status.as_str(), "failed" | "stopped")
        && !names_other_work(message, &latest.title, latest.card)
        && !finished_elsewhere)
        .then_some(latest)
}

/// Whether Retry can run a request again: it failed, or the user stopped its task and nobody has
/// gone on with that since.
pub fn may_retry(state: &State, request: &Request) -> bool {
    match request.status.as_str() {
        "failed" => true,
        "stopped" => state.handoff_of(request).is_some_and(|task| {
            task.status == "stopped"
                && !task.returned
                && !task.cancelled
                && !state
                    .tasks
                    .iter()
                    .any(|other| other.supersedes.as_ref() == Some(&task.id))
        }),
        _ => false,
    }
}

/// `failedRequestForAgent`: a member's most recent request when Retry can run it again.
pub fn failed_request_of<'a>(state: &'a State, agent_id: &str) -> Option<&'a Request> {
    state
        .group_requests
        .iter()
        .rfind(|request| request.agent_id == agent_id)
        .filter(|request| may_retry(state, request))
}

/// A turn held back because its agent was busy, sent once that agent's run ends.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeferredTurn {
    pub group_id: String,
    pub agent_id: String,
    pub text: String,
    pub depth: u64,
    pub supersedes_task_id: Option<String>,
}

/// `mergeDeferredTurns`: turns held for a busy agent, as one take-over turn.
pub fn merge_deferred_turns(turns: &[DeferredTurn]) -> Option<DeferredTurn> {
    let first = turns.first()?;
    let texts: Vec<&str> = turns.iter().map(|turn| turn.text.as_str()).collect();
    Some(DeferredTurn {
        text: texts.join("\n\n"),
        depth: turns.iter().map(|turn| turn.depth).max().unwrap_or(0),
        supersedes_task_id: turns
            .iter()
            .find_map(|turn| turn.supersedes_task_id.clone()),
        ..first.clone()
    })
}

/// `stoppedTaskIds`: tasks whose runs are stopped or stopping.
pub fn stopped_task_ids(state: &State) -> HashSet<String> {
    state
        .group_requests
        .iter()
        .filter(|request| {
            request.is_running() && (request.interrupted.is_some() || request.stop_requested)
        })
        .filter_map(|request| request.handoff_task_id.clone())
        .collect()
}

/// `resumeMembers`: clears the user's pause on these agents.
pub fn resume_members(state: &mut State, agent_ids: &[String]) {
    for agent in &mut state.agents {
        if agent_ids.contains(&agent.id) {
            agent.paused_by_user = false;
        }
    }
}

/// The team's requests whose sessions run now, for Stop all: a member's run, or a hand-off still
/// being started.
pub fn working_requests<'a>(
    state: &'a State,
    group: &'a Group,
) -> impl Iterator<Item = &'a Request> {
    state
        .group_requests
        .iter()
        .filter(|request| request.group_id == group.id && request.is_working())
}

/// `interruptedMembers`: the requests held for Continue, oldest first.
pub fn interrupted_requests(state: &State, group_id: &str) -> Vec<String> {
    state
        .group_requests
        .iter()
        .filter(|request| {
            request.group_id == group_id
                && request.is_running()
                && request.interrupted.is_some()
                && !request.stop_requested
                && state.agent(&request.agent_id).is_some()
        })
        .map(|request| request.id.clone())
        .collect()
}

/// `markStopRequested`: marked as stopped by the user, before its session is interrupted.
pub fn mark_stop_requested(state: &mut State, request_id: &str, team_stop: bool) -> bool {
    let Some(request) = state
        .request_mut(request_id)
        .filter(|request| request.is_running())
    else {
        return false;
    };
    request.stop_requested = true;
    request.team_stop |= team_stop;
    true
}

/// What a request prepared for its turn does when the turn is about to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prepared {
    Start,
    /// Stop came while its worktree was made, before there was any run to interrupt.
    Stop,
    /// Another client settled it already.
    Settled,
}

pub fn prepared(state: &State, request_id: &str) -> Prepared {
    match state.request(request_id) {
        Some(request) if request.is_running() && request.stop_requested => Prepared::Stop,
        Some(request) if request.is_running() => Prepared::Start,
        _ => Prepared::Settled,
    }
}

pub fn mark_dispatched(state: &mut State, request_id: &str, at: &str) {
    if let Some(request) = state
        .request_mut(request_id)
        .filter(|request| request.is_running())
    {
        request.dispatched_at = Some(at.into());
    }
}

/// An agent whose session does no more work for the team is idle again.
fn rest_when_free(state: &mut State, agent_id: &str) {
    if !state.is_busy(agent_id)
        && let Some(agent) = state
            .agent_mut(agent_id)
            .filter(|agent| agent.status == "running")
    {
        agent.status = "idle".into();
    }
}

/// `retireOrphanedRequest`: ends a request whose run was lost, so its member is free again.
pub fn retire_orphaned(state: &mut State, request_id: &str, at: &str) -> bool {
    let Some(request) = state
        .request_mut(request_id)
        .filter(|request| request.is_working())
    else {
        return false;
    };
    request.status = "stopped".into();
    let (agent_id, handoff) = (request.agent_id.clone(), request.handoff_task_id.clone());
    let still_busy = state.is_busy(&agent_id);
    for task in &mut state.tasks {
        let retires = match &handoff {
            Some(handoff) => task.id == *handoff && task.is_open(),
            None => !still_busy && task.agent_id == agent_id && task.status == "running",
        };
        if retires {
            task.status = "stopped".into();
            task.finished_at = Some(at.into());
        }
    }
    rest_when_free(state, &agent_id);
    tell_waiting(state, &agent_id);
    state.updated_at = at.into();
    true
}

/// What the user finishing a task by hand leaves to do.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completed {
    pub interrupted_thread_ids: Vec<String>,
    pub released_request_ids: Vec<String>,
    pub group_id: Option<String>,
}

/// `completeTeamTask`: marks a running or stopped team task as completed and frees its member.
pub fn complete_team_task(state: &mut State, task_id: &str, at: &str) -> Option<Completed> {
    let task = state
        .tasks
        .iter_mut()
        .find(|task| task.id == task_id)
        .filter(|task| task.status != "completed" && task.status != "queued")?;
    task.status = "completed".into();
    task.progress = json!(100);
    task.finished_at.get_or_insert_with(|| at.into());
    let agent_id = task.agent_id.clone();
    complete_superseded(state, at);
    let mut done = Completed::default();
    let mut group_id = None;
    for request in &mut state.group_requests {
        if !request.is_running() || request.handoff_task_id.as_deref() != Some(task_id) {
            continue;
        }
        group_id.get_or_insert_with(|| request.group_id.clone());
        done.released_request_ids.push(request.id.clone());
        if request.interrupted.take().is_none()
            && let Some(thread) = &request.thread_id
            && !done.interrupted_thread_ids.contains(thread)
        {
            done.interrupted_thread_ids.push(thread.clone());
        }
        request.status = "done".into();
    }
    rest_when_free(state, &agent_id);
    tell_waiting(state, &agent_id);
    done.group_id = state
        .agent(&agent_id)
        .and_then(|agent| agent.group_id.clone())
        .or(group_id);
    state.updated_at = at.into();
    Some(done)
}

/// `completeSuperseded`: finishes every failed task whose take-over chain now ends in a completed
/// one. A manager's take-over finishing is not enough: only work a member finished counts.
pub fn complete_superseded(state: &mut State, at: &str) {
    let mut results: HashMap<String, String> = state
        .tasks
        .iter()
        .filter(|task| task.status == "completed" && !task.takeover)
        .map(|task| (task.id.clone(), task.result.clone()))
        .collect();
    let mut added = !results.is_empty();
    while added {
        added = false;
        for task in &state.tasks {
            let Some(replaced) = &task.supersedes else {
                continue;
            };
            if results.contains_key(replaced) {
                continue;
            }
            if let Some(result) = results.get(&task.id).cloned() {
                results.insert(replaced.clone(), result);
                added = true;
            }
        }
    }
    for task in &mut state.tasks {
        if task.status == "completed" || task.takeover {
            continue;
        }
        if let Some(result) = results.remove(&task.id) {
            task.status = "completed".into();
            task.progress = json!(100);
            task.finished_at = Some(at.into());
            if !result.is_empty() {
                task.result = result;
            }
        }
    }
}

/// `failStrandedHandoffs`: hand-offs a closed client left queued with no request end as failed.
pub fn fail_stranded_handoffs(state: &mut State, stamp: &mut Stamp) -> bool {
    let stranded: Vec<String> = state
        .tasks
        .iter()
        .filter(|task| {
            task.status == "queued"
                && task.queue.is_none()
                && task
                    .assigned_by
                    .as_ref()
                    .is_some_and(|by| *by != task.agent_id)
                && !state
                    .group_requests
                    .iter()
                    .any(|request| request.handoff_task_id.as_ref() == Some(&task.id))
        })
        .map(|task| task.id.clone())
        .collect();
    for id in &stranded {
        fail_unstarted_task(state, id, stamp);
    }
    !stranded.is_empty()
}

/// `failUnstartedTask`: a handed-out task whose session never started ends as failed with a note.
pub fn fail_unstarted_task(state: &mut State, task_id: &str, stamp: &mut Stamp) -> bool {
    let started = state
        .group_requests
        .iter()
        .any(|request| request.handoff_task_id.as_deref() == Some(task_id) && request.is_running());
    let Some(task) = state
        .tasks
        .iter_mut()
        .find(|task| task.id == task_id && task.status == "queued" && !started)
    else {
        return false;
    };
    task.status = "failed".into();
    task.finished_at = Some(stamp.at.into());
    task.result = msg("Its session could not start.", &[]);
    let headline = format!("\"{}\"", task_headline(&task.title));
    let agent_id = task.agent_id.clone();
    let agent = state.agent(&agent_id);
    let name = agent.map(|agent| agent.name.clone()).unwrap_or_default();
    if let Some(group_id) = agent.and_then(|agent| agent.group_id.clone()) {
        let note = stamp.note(msg(
            "@{name} did not get {task}: its session could not start. Hand it out again.",
            &[("name", json!(name)), ("task", json!(headline))],
        ));
        state.log_mut(&group_id).push(note);
    }
    state.updated_at = stamp.at.into();
    true
}

/// The agent without a session that was never created, so its next request starts a fresh one.
pub fn forget_session(state: &mut State, agent_id: &str, thread_id: &str) {
    if let Some(agent) = state
        .agent_mut(agent_id)
        .filter(|agent| agent.thread_id.as_deref() == Some(thread_id))
    {
        agent.thread_id = None;
        agent.session_tagged = false;
        agent.worktree_removed = false;
    }
}

/// `keepStoppedTurnChanges`: applies what a turn already settled before it was stopped or lost:
/// cards it removed and rules it changed. The server had answered those calls, so the agent counts
/// them as done. What would start work stops with the turn.
pub fn keep_stopped_turn_changes(
    state: &mut State,
    request_id: &str,
    removals: &[QueueOp],
    rules: &[RuleChange],
    stamp: &mut Stamp,
) {
    let Some(request) = state.request(request_id) else {
        return;
    };
    let (group_id, agent_id) = (request.group_id.clone(), request.agent_id.clone());
    let is_manager = state
        .group(&group_id)
        .is_some_and(|group| group.is_manager(&agent_id));
    if !removals.is_empty() && is_manager {
        let change = QueueChange {
            group_id: &group_id,
            manager_id: &agent_id,
            parent_task_id: None,
            depth: 1,
            handoff_limit: None,
            stopped_task_ids: HashSet::new(),
            by_user: false,
        };
        let changed = apply_queue_ops(state, &change, removals, stamp);
        let notes: Vec<Message> = changed
            .notes
            .into_iter()
            .map(|note| stamp.note(note))
            .collect();
        state.log_mut(&group_id).extend(notes);
    }
    apply_rule_changes(state, &group_id, &agent_id, rules, stamp);
}
