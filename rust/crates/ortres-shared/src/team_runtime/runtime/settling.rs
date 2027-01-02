//! What happens when a member's run ends: its answer goes into the chat, and what it starts next
//! goes out (`GroupSessionWatchers.tsx`, `settleGroupSessionRequest`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::json;

use super::super::inbox::{mention_turns, report_back_turn};
use super::super::recovery::{
    COMPACTED, CUT_OFF, RecoveryStep, RunFailure, continues_after_process_loss, hold_request,
    join_unfinished_reply, nudges_cut_off, nudges_unfinished, recovery_step, unfinished_reason,
    waits_for_continue,
};
use super::super::requests::{Handoff, keep_stopped_turn_changes, retire_orphaned};
use super::super::session::{
    Answer, Failure, Outcome, TEAM_CANCEL_REASON, hands_out_work, is_orphaned, turn_outcome,
};
use super::super::sessions::{is_member_worktree, member_task_settled, recovery_worktree};
use super::super::settle::{Settle, keep_user_messages, settle_request};
use super::super::state::{KeptWorktree, Message, Request, State, Task, Worktree};
use super::super::taking_back::{apply_cancels, return_cards};
use super::super::task_queue::manager_wakes;
use super::super::turn::{Cancel, Mark, QueueOp, Return, RuleChange, Send, board_updates};
use super::super::user_rules::apply_rule_changes;
use super::super::words::msg;
use super::delivery::{Outgoing, Stopped};
use super::{Call, CallError, Notice, Runtime, Session, may_answer_late};

/// How a run ended.
#[derive(Clone, Debug, Default)]
pub(super) struct End {
    pub succeeded: bool,
    pub text: String,
    /// A stopped run's partial work, kept apart from a final answer.
    pub work_so_far: Option<String>,
    /// The run's own end status, when it did not answer. An end with neither this nor a failure
    /// is that of a session that refused to start.
    pub status: Option<String>,
    /// The turn this is the end of; one of an earlier turn is ignored.
    pub turn: Option<String>,
    /// The run wrote nothing, so its turn stays out of the team chat.
    pub silent: bool,
    pub mark: Option<Mark>,
    /// It wrote and sent nothing about a task handed to it, and may have called a tool.
    pub unanswered: bool,
    /// A member was handed the task and wrote, sent and called nothing about it.
    pub no_report: bool,
    /// Its queue tool calls; of a stopped run, only its removals.
    pub queue_ops: Vec<QueueOp>,
    pub cancels: Vec<Cancel>,
    pub returns: Vec<Return>,
    pub rules: Vec<RuleChange>,
    pub sends: Vec<Send>,
    pub refused: Vec<Send>,
    pub overstepped: bool,
    /// The run is looping: settle it, then stop it in its session for this reason.
    pub stop_run: Option<&'static str>,
    pub worktree: Option<Worktree>,
    pub failure: Option<RunFailure>,
    pub process_lost: bool,
}

/// The turn of a request, which is watched and settled once.
fn turn_key(request: &Request) -> Option<String> {
    Some(format!(
        "{}:{}:{}",
        request.id,
        request.thread_id.as_ref()?,
        request.turn_message_id.as_ref()?
    ))
}

impl Runtime {
    /// Reads every watched turn against what its session holds now.
    pub(super) fn look_at_sessions(&self) {
        while std::mem::take(&mut self.0.borrow_mut().recheck) {
            if !self.is_ready() || !self.0.borrow().can_operate {
                return;
            }
            self.tag_sessions();
            let watched: Vec<(Request, Rc<Session>, String)> = {
                let inner = self.0.borrow();
                let requests = inner.state.group_requests.iter();
                requests
                    .filter(|request| request.is_running() || may_answer_late(request))
                    .filter_map(|request| {
                        let session = inner.sessions.get(request.thread_id.as_ref()?)?;
                        let key = turn_key(request)?;
                        let busy =
                            inner.settled_turns.contains(&key) || inner.settling.contains(&key);
                        (!busy).then(|| (request.clone(), Rc::clone(session), key))
                    })
                    .collect()
            };
            for (request, session, key) in watched {
                self.look_at(&request, &session, key);
            }
        }
    }

    fn look_at(&self, request: &Request, session: &Session, key: String) {
        let Some(turn) = request.turn_message_id.clone() else {
            return;
        };
        if session.view.runs.is_empty() {
            return;
        }
        let folder = session.worktree_path.clone().map(|path| Worktree {
            path,
            branch: session.branch.clone(),
        });
        let thread_id = request.thread_id.clone().unwrap_or_default();
        let updates = board_updates(&session.view);
        let read = (self.0.borrow_mut().board_updates).insert(thread_id.clone(), updates);
        if updates > read.unwrap_or(0) {
            self.read_again();
        }
        match turn_outcome(&session.view, &turn, request.takeover) {
            Outcome::Queued { run_id, .. } if request.stop_requested => {
                // A message that never started leaves the queue; nothing else will end it.
                if self.0.borrow_mut().started_queued.insert(run_id.clone()) {
                    self.send_off(Call::CancelQueuedRun { thread_id, run_id });
                }
                let end = End {
                    status: Some("interrupted".into()),
                    turn: Some(turn),
                    work_so_far: Some(String::new()),
                    ..End::default()
                };
                self.settle_once(&request.id, key, end);
            }
            // After a restart the server holds the queue until a client starts it.
            Outcome::Queued { run_id, held, busy } => {
                if held
                    && !busy
                    && !self.is_held(&request.group_id)
                    && self.0.borrow_mut().started_queued.insert(run_id.clone())
                {
                    self.send_off(Call::StartQueuedRun { thread_id, run_id });
                }
            }
            Outcome::Pending => {
                let delivering = self.0.borrow().delivering.contains(&request.id);
                if !delivering && is_orphaned(&session.view, request, self.now()) {
                    let id = request.id.clone();
                    self.with_lease(&request.id, key, move |this| this.retire(&id));
                }
            }
            Outcome::Answered(answer) => {
                let name = self.read(|state| {
                    state
                        .agent(&request.agent_id)
                        .map(|agent| agent.name.clone())
                });
                let mut end = answered(request, answer, &name.unwrap_or("The agent".into()));
                end.turn = Some(turn);
                end.worktree = folder;
                self.settle_once(&request.id, key, end);
            }
            Outcome::Failed(Failure {
                status,
                text,
                failure,
                process_lost,
                removals,
                rules,
                sends,
            }) => {
                let end = End {
                    status: Some(status),
                    turn: Some(turn),
                    work_so_far: Some(text),
                    worktree: folder,
                    failure,
                    process_lost,
                    queue_ops: removals,
                    rules,
                    sends,
                    ..End::default()
                };
                self.settle_once(&request.id, key, end);
            }
        }
    }

    /// Only the holder of the lease settles, so two clients that watch one run post one answer.
    fn settle_once(&self, request_id: &str, key: String, end: End) {
        let id = request_id.to_owned();
        self.with_lease(request_id, key, move |this| {
            if !end.queue_ops.contains(&QueueOp::Done) {
                return this.settle(&id, end);
            }
            // Cards the turn made on the server and hands out now must be here first.
            let runtime = this.clone();
            this.spawn(async move {
                let lane = runtime.lane().await;
                runtime.take_server_copy(&lane, &HashSet::new()).await;
                drop(lane);
                runtime.settle(&id, end);
            });
        });
    }

    fn with_lease(&self, request_id: &str, key: String, run: impl FnOnce(&Self) + 'static) {
        self.0.borrow_mut().settling.insert(key.clone());
        let runtime = self.clone();
        let id = request_id.to_owned();
        self.spawn(async move {
            let claimed = runtime.claim(&id).await;
            let mut inner = runtime.0.borrow_mut();
            inner.settling.remove(&key);
            if claimed {
                inner.settled_turns.insert(key);
                drop(inner);
                run(&runtime);
            }
        });
    }

    /// Holds a run for Continue or Dismiss.
    fn hold(&self, request_id: &str, end: &End, worktree: Option<Worktree>) {
        let work = end.work_so_far.as_ref().unwrap_or(&end.text);
        let status = end.status.as_deref().unwrap_or("failed");
        self.change(|state, stamp| hold_request(state, request_id, status, work, worktree, stamp));
    }

    /// `settleGroupSessionRequest`: posts a run's answer to its request, or gets the member going
    /// again, and starts what comes after it.
    pub(super) fn settle(&self, request_id: &str, end: End) {
        let Some(existing) = self.read(|state| state.request(request_id).cloned()) else {
            return;
        };
        if let Some(thread_id) = existing.thread_id.clone().filter(|_| existing.is_running())
            && let Some(reason) = end.stop_run
        {
            self.send_off(Call::Interrupt {
                thread_id,
                reason: Some(reason),
            });
        }
        // A run that stopped and settled can still answer late.
        let revive = end.succeeded
            && may_answer_late(&existing)
            && existing.turn_message_id.is_some()
            && existing.turn_message_id == end.turn;
        let running = existing.is_running();
        if !running && !revive {
            return;
        }
        if running && end.turn.is_some() && end.turn != existing.turn_message_id {
            return;
        }
        // An interrupted run waiting for Continue keeps waiting.
        let is_held = running && existing.interrupted.is_some();
        if is_held && !existing.stop_requested && !end.succeeded {
            return;
        }
        if !end.succeeded
            && running
            && !is_held
            && (!end.queue_ops.is_empty() || !end.rules.is_empty())
        {
            self.change(|state, stamp| {
                keep_stopped_turn_changes(state, request_id, &end.queue_ops, &end.rules, stamp);
            });
        }
        if !end.succeeded && running && !is_held {
            self.keep_for_user(&existing, &end.sends);
        }
        if running && self.goes_on(&existing, &end) {
            return;
        }
        if end.no_report && running {
            let is_manager = self
                .group(&existing.group_id)
                .is_some_and(|group| group.is_manager(&existing.agent_id));
            // Told to continue and still silent: nobody can call that task done. A manager's run
            // just ends: after a failed one it would get no reminder.
            if existing.stop_requested || !is_manager {
                let name = self.read(|state| {
                    let agent = state.agent(&existing.agent_id);
                    agent.map(|agent| agent.name.clone()).unwrap_or_default()
                });
                let stopped = existing.stop_requested;
                self.settle(
                    request_id,
                    End {
                        text: if stopped { String::new() } else { end.text },
                        status: stopped.then(|| "interrupted".into()),
                        work_so_far: stopped.then(String::new),
                        failure: (!stopped).then(|| RunFailure::no_report(&name)),
                        turn: end.turn,
                        worktree: end.worktree,
                        ..End::default()
                    },
                );
                return;
            }
        }
        self.finish(&existing, end, revive);
    }

    /// Whether the member goes on, or waits to, instead of its request ending here.
    fn goes_on(&self, request: &Request, end: &End) -> bool {
        let id = &request.id;
        let known = self.read(|state| {
            Some((
                state.group(&request.group_id)?.clone(),
                state.agent(&request.agent_id)?.clone(),
            ))
        });
        let root = self.0.borrow().root.clone();
        let worktree = end.worktree.as_ref().and_then(|worktree| {
            recovery_worktree(Some(&worktree.path), worktree.branch.as_deref(), &root)
        });
        let work = end.work_so_far.as_ref().unwrap_or(&end.text).clone();
        let stopped = |status: &str, text: String| Stopped {
            status: status.into(),
            text,
            failure: None,
            worktree: worktree.clone(),
            by_user: false,
            process_lost: false,
        };
        let again = RecoveryStep::Continue { wait_ms: None };
        // The session was compacting after it grew too long: continue on it, or on a new one.
        if request.compaction.as_deref() == Some("running")
            && !request.stop_requested
            && known.is_some()
        {
            let work = request.stopped_work.clone().unwrap_or_default();
            let status = end.status.as_deref().unwrap_or("failed");
            let (step, stopped) = if end.succeeded {
                (again, stopped(COMPACTED, work))
            } else {
                (RecoveryStep::Fresh, stopped(status, work))
            };
            let id = id.clone();
            self.follow_up(&request.group_id, move |this| {
                this.resume(&id, step, stopped);
            });
            return true;
        }
        if let Some(status) = end.status.as_deref().filter(|_| !end.succeeded) {
            let waits = waits_for_continue(status, end.failure.as_ref());
            if request.stop_requested {
                // Stop all holds each run for Continue; one member's Stop ends its run.
                let holds = request.team_stop
                    && request.interrupted.is_none()
                    && request.cancelled_by.is_none()
                    && waits;
                if holds {
                    self.hold(id, end, worktree);
                }
                return holds;
            }
            let Some((group, agent)) = known else {
                return false;
            };
            // A team held since the app started starts nothing from a run's end.
            let held = self.is_held(&request.group_id);
            if continues_after_process_loss(&group, request, end.process_lost, held) {
                let stopped = Stopped {
                    process_lost: true,
                    ..stopped(status, work)
                };
                self.resume(id, again, stopped);
                return true;
            }
            if waits || held {
                self.hold(id, end, worktree);
                return true;
            }
            let can_compact = !self
                .0
                .borrow()
                .facts
                .cannot_compact
                .contains(&agent.provider_instance_id);
            let failure = end.failure.as_ref();
            let step = recovery_step(&group, &agent, request, status, failure, can_compact);
            let Some(step) = step else {
                return false;
            };
            let stopped = Stopped {
                failure: end.failure.clone(),
                ..stopped(status, work)
            };
            self.resume(id, step, stopped);
            return true;
        }
        // A run that ended normally with its task unfinished is told to continue, unless it said
        // itself where the task stands.
        let hands_out = |send: &Send| hands_out_work(Some(&send.message), !send.tasks.is_empty());
        let Some((group, _)) = known.filter(|_| {
            end.succeeded
                && end.stop_run.is_none()
                && !end.silent
                && end.mark.is_none()
                && end.queue_ops.is_empty()
                && !end.sends.iter().any(hands_out)
        }) else {
            return false;
        };
        let reply = if end.no_report {
            String::new()
        } else {
            let sent = end.sends.iter().map(|send| send.message.as_str());
            let parts: Vec<&str> = std::iter::once(end.text.as_str()).chain(sent).collect();
            parts.join("\n\n")
        };
        let Some(reason) = unfinished_reason(&request.text, &reply) else {
            return false;
        };
        let nudges = nudges_unfinished(&group, request)
            || (reason == CUT_OFF && nudges_cut_off(&group, request));
        if !nudges || self.is_held(&request.group_id) {
            return false;
        }
        let stopped = Stopped {
            worktree: None,
            ..stopped(reason, end.text.clone())
        };
        self.keep_for_user(request, &end.sends);
        self.resume(id, again, stopped);
        true
    }

    /// Posts what a run told the user although its answer will not be posted: the run failed or is
    /// told to go on, and the server already answered that the user is told.
    fn keep_for_user(&self, request: &Request, sends: &[Send]) {
        if sends.is_empty() {
            return;
        }
        let kept = self.change(|state, stamp| keep_user_messages(state, &request.id, sends, stamp));
        self.tell_user(&request.group_id, kept);
    }

    fn tell_user(&self, group_id: &str, messages: Vec<Message>) {
        for message in messages {
            let team = self.group(group_id).map(|group| group.name);
            let asks = message.ask.is_some();
            self.tell(Notice::ForUser {
                group_id: group_id.to_owned(),
                team: team.unwrap_or_default(),
                text: message.ask.map_or(message.text, |ask| ask.question),
                asks,
            });
        }
    }

    /// Writes the end of a run, and starts what waited for it.
    fn finish(&self, existing: &Request, end: End, revive: bool) {
        let id = &existing.id;
        let (group_id, agent_id) = (&existing.group_id, &existing.agent_id);
        let acts = end.succeeded && existing.is_running();
        let harness = self.0.borrow().facts.harness.clone();
        let known: HashSet<String> =
            self.read(|state| state.tasks.iter().map(|task| task.id.clone()).collect());
        let text = match &existing.unfinished_reply {
            // A reply held while the member was told to push carries the report; send both.
            Some(held) if acts => join_unfinished_reply(Some(held), &end.text),
            _ => end.text.clone(),
        };
        let (settled, stopped, stale, for_user) = self.change(|state, stamp| {
            // Cancels apply first, so work the manager cancels and queues again in one reply is
            // not refused as running. Cards taken back stop the members on them like cancels.
            let mut cancelled = Vec::new();
            if acts {
                let by = state.agent(agent_id).map(|agent| agent.name.clone());
                let mut cancels = end.cancels.clone();
                if !end.returns.is_empty() {
                    let by = Some(by.unwrap_or_default());
                    let returns = &end.returns;
                    cancels.extend(return_cards(state, group_id, returns, by.as_deref(), stamp));
                }
                if !cancels.is_empty() {
                    cancelled = apply_cancels(state, group_id, agent_id, &cancels, stamp);
                }
            }
            let stale: Vec<String> = state
                .group_requests
                .iter()
                .filter(|other| {
                    other.id != *id
                        && other.agent_id == *agent_id
                        && other.is_working()
                        && other.created_at <= existing.created_at
                })
                .map(|other| other.id.clone())
                .collect();
            let input = Settle {
                request_id: id,
                succeeded: end.succeeded,
                revive,
                failure: end.failure.as_ref(),
                text: &text,
                work_so_far: end.work_so_far.as_deref(),
                status: end.status.as_deref(),
                silent: end.silent,
                mark: end.mark.as_ref(),
                unanswered: end.unanswered,
                sends: &end.sends,
                refused: &end.refused,
                queue_ops: &end.queue_ops,
                overstepped: end.overstepped,
                harness: harness.as_ref(),
            };
            let said = state.log(group_id).len();
            let settled = settle_request(state, &input, stamp);
            let new = state.log(group_id).iter().skip(said);
            let for_user: Vec<Message> = new.filter(|it| it.for_user).cloned().collect();
            if settled && acts {
                apply_rule_changes(state, group_id, agent_id, &end.rules, stamp);
            }
            let cancelled: Vec<Request> = cancelled
                .iter()
                .filter_map(|id| state.request(id).cloned())
                .collect();
            (settled, cancelled, stale, for_user)
        });
        self.end_cancelled(stopped);
        if !settled {
            return;
        }
        let refused = !end.succeeded && end.status.is_none() && end.failure.is_none();
        // No other client may settle it again. A refused start may have gone through all the same:
        // its lease runs out by itself, so a late answer still counts.
        if !refused {
            self.release(id);
        }
        for id in &stale {
            self.release(id);
        }
        let Some(request) = self.read(|state| state.request(id).cloned()) else {
            return;
        };
        self.keep_folder(&request, &end);
        self.tell_user(group_id, for_user);
        self.tell_finished(&request);
        let leads = self
            .group(group_id)
            .is_some_and(|group| group.leads(agent_id));
        let new_tasks: Vec<Task> = self.read(|state| {
            let handed = |task: &&Task| {
                !known.contains(&task.id)
                    && task.assigned_by.as_ref() == Some(agent_id)
                    // Queued tasks wait for a free member instead.
                    && task.queue.is_none()
            };
            state.tasks.iter().filter(handed).cloned().collect()
        });
        for task in new_tasks {
            let handoff = Outgoing {
                group_id: group_id.clone(),
                agent_id: task.agent_id,
                text: task.title,
                handoff: Some(Handoff {
                    from_agent_id: agent_id.clone(),
                    task_id: task.id,
                }),
                depth: Some(task.depth.unwrap_or(1)),
                ..Outgoing::default()
            };
            self.follow_up(group_id, |this| this.send_handoff(handoff));
        }
        // Before waking the asker, so it hears who is working on what.
        self.dispatch_queue(group_id);
        let worktrees = self.inbox_worktrees(group_id);
        let report = self.read(|state| {
            report_back_turn(state, id, worktrees).filter(|report| {
                let involvement = state
                    .group(group_id)
                    .map_or("balanced", |group| group.manager_involvement());
                manager_wakes(state, id, &report.agent_id, involvement)
            })
        });
        if let Some(report) = report {
            self.wake_asker(report);
        }
        for mention in self.read(|state| mention_turns(state, id, worktrees)) {
            self.wake_asker(mention);
        }
        // Not when the user stopped it; the next run that ends sends them.
        if !request.stop_requested {
            self.read_waiting_turns(group_id, agent_id);
        }
        if !end.succeeded {
            let happened = refused.then(|| {
                let reason: String = end.text.chars().take(300).collect();
                format!("did not start its task: {reason}")
            });
            let work = if refused {
                ""
            } else {
                end.work_so_far.as_deref().unwrap_or(&end.text)
            };
            self.pass_on(&request, work, end.failure.as_ref(), happened.as_deref());
        }
        if !leads {
            self.wake_idle_manager(group_id, false);
            return;
        }
        // What the manager's tools wrote on the server, such as a plan that waits for the user,
        // comes first.
        let runtime = self.clone();
        let group_id = group_id.clone();
        self.spawn(async move {
            let lane = runtime.lane().await;
            let scope = HashSet::from([group_id.clone()]);
            // What this turn changed here must be on the server before its copy counts again.
            if !runtime.has_unsaved() {
                runtime.take_server_copy(&lane, &scope).await;
            }
            drop(lane);
            runtime.wake_idle_manager(&group_id, false);
        });
    }

    /// Ends the sessions of requests the manager or the user called off, and settles the ones that
    /// only waited for Continue.
    pub(super) fn end_cancelled(&self, requests: Vec<Request>) {
        for request in requests {
            if let Some(held) = request.interrupted {
                self.settle(
                    &request.id,
                    End {
                        text: held.work_so_far,
                        status: Some(held.status),
                        ..End::default()
                    },
                );
                continue;
            }
            let Some(thread_id) = request.thread_id else {
                continue;
            };
            let runtime = self.clone();
            self.spawn(async move {
                let stop = Call::Interrupt {
                    thread_id,
                    reason: Some(TEAM_CANCEL_REASON),
                };
                let Err(CallError { message, .. }) = runtime.call(stop).await else {
                    return;
                };
                runtime.change(|state, stamp| {
                    let name = state
                        .agent(&request.agent_id)
                        .map(|agent| agent.name.clone())
                        .unwrap_or_default();
                    let note = stamp.note(msg(
                        "@{name} could not be stopped, so its card stays in Working: {reason}. Press Stop on it to try again.",
                        &[("name", json!(name)), ("reason", json!(message))],
                    ));
                    state.log_mut(&request.group_id).push(note);
                });
            });
        }
    }

    /// Records that the request has its one final answer.
    pub(super) fn release(&self, request_id: &str) {
        self.0.borrow_mut().mine.remove(request_id);
        self.send_off(Call::Release {
            request_id: request_id.into(),
            settled: true,
        });
    }

    /// `keepMemberWorktree`: the worktree stays on its branch until the task is really done: a turn
    /// that handed work on must report back on the branch that holds its own commits.
    fn keep_folder(&self, request: &Request, end: &End) {
        let (is_git, root) = {
            let inner = self.0.borrow();
            (inner.git, inner.root.clone())
        };
        let path = end.worktree.as_ref().map(|worktree| worktree.path.clone());
        let is_members = self.read(|state| {
            state.group(&request.group_id).is_some_and(|group| {
                is_member_worktree(group, &request.agent_id, path.as_deref(), &root)
            })
        });
        if let Some(path) = path.filter(|_| is_git && is_members) {
            let finished =
                end.succeeded && self.read(|state| member_task_settled(state, &request.agent_id));
            self.keep_worktree(&request.agent_id, Some(KeptWorktree { path, finished }));
        }
    }

    /// `workspaceCompletionForSettledRequest`
    fn tell_finished(&self, request: &Request) {
        let notice = self.read(|state| {
            let agent = state.agent(&request.agent_id)?;
            let group = state.group(&request.group_id);
            let led = group.filter(|group| group.leads(&agent.id));
            Some(Notice::Finished {
                name: led.map_or(&agent.name, |group| &group.name).clone(),
                thread_id: request.thread_id.clone().filter(|_| led.is_none()),
                group_id: group.map(|group| group.id.clone()),
            })
        });
        if let Some(notice) = notice {
            self.tell(notice);
        }
    }

    /// `retireOrphanedGroupRequest`
    fn retire(&self, request_id: &str) {
        let Some(request) = self.read(|state| state.request(request_id).cloned()) else {
            return;
        };
        let waiting = self.waiting_for(&request.agent_id);
        if !self.change_if(|state, stamp| retire_orphaned(state, request_id, stamp.at)) {
            return;
        }
        self.release(request_id);
        self.dispatch_queue(&request.group_id);
        if !request.stop_requested {
            self.read_waiting_turns(&request.group_id, &request.agent_id);
        }
        let happened = "did not finish: its run was lost";
        self.pass_on(&request, "", None, Some(happened));
        self.wake_waiting(&request.group_id, waiting);
        self.wake_idle_manager(&request.group_id, false);
    }

    /// Marks each agent's session as a team's once, so the thread list keeps it out.
    fn tag_sessions(&self) {
        let untagged: HashMap<String, String> = self.read(|state| {
            let agents = state.agents.iter().filter(|agent| !agent.session_tagged);
            agents
                .filter_map(|agent| Some((agent.thread_id.clone()?, agent.id.clone())))
                .collect()
        });
        for (thread_id, agent_id) in untagged {
            // One that is still being made has no thread to mark yet.
            let being_made = self.read(|state| {
                state.group_requests.iter().any(|request| {
                    request.thread_id.as_ref() == Some(&thread_id) && request.is_running()
                })
            }) && !self.0.borrow().sessions.contains_key(&thread_id);
            if being_made || !self.0.borrow_mut().tagging.insert(thread_id.clone()) {
                continue;
            }
            let runtime = self.clone();
            self.spawn(async move {
                let tag = Call::TagSession {
                    thread_id: thread_id.clone(),
                };
                if runtime.call(tag).await.is_ok() {
                    runtime.change_if(|state: &mut State, _| {
                        let agent = state
                            .agent_mut(&agent_id)
                            .filter(|agent| agent.thread_id.as_ref() == Some(&thread_id));
                        agent.map(|agent| agent.session_tagged = true).is_some()
                    });
                }
            });
        }
    }
}

fn answered(request: &Request, answer: Answer, name: &str) -> End {
    // A member that wrote and sent nothing about a task handed to it still answers whoever asked;
    // any other empty turn stays out of the chat.
    let unanswered = request.handoff_task_id.is_some() && answer.sends.is_empty();
    let did_nothing = answer.queue_ops.is_empty()
        && answer.cancels.is_empty()
        && answer.returns.is_empty()
        && answer.rules.is_empty()
        && answer.mark.is_none()
        && answer.stop_run.is_none();
    let text = if answer.text.is_empty() && answer.sends.is_empty() {
        format!("{name} finished without a written answer.")
    } else {
        answer.text
    };
    End {
        succeeded: true,
        text,
        silent: answer.silent && !unanswered,
        unanswered: answer.silent && unanswered,
        no_report: answer.silent && unanswered && did_nothing,
        mark: answer.mark,
        queue_ops: answer.queue_ops,
        cancels: answer.cancels,
        returns: answer.returns,
        rules: answer.rules,
        sends: answer.sends,
        refused: answer.refused,
        overstepped: answer.overstepped,
        stop_run: answer.stop_run,
        ..End::default()
    }
}
