//! What the user does with a team that starts or stops work.

use super::super::batching::{pending_batches, queue_message};
use super::super::recovery::RecoveryStep;
use super::super::requests::{
    Handoff, complete_team_task, interrupted_requests, mark_stop_requested, resume_members,
    working_requests,
};
use super::super::state::{Request, State};
use super::super::taking_back::{CARD_RETURNED_REASON, apply_cancels, return_cards};
use super::super::task_queue::{QueueChange, apply_queue_ops};
use super::super::turn::{Cancel, QueueOp, Return};
use super::delivery::{Outgoing, Stopped, continue_key};
use super::settling::End;
use super::{Call, CallError, Runtime};

impl Runtime {
    /// Any change of the document that starts nothing by itself. `false` when it changed nothing.
    pub fn edit(&self, now: i64, edit: impl FnOnce(&mut State)) -> bool {
        let mut did = false;
        self.at(now, |this| {
            did = this.change_if(|state, _| {
                let before = state.clone();
                edit(state);
                *state != before
            });
            if did {
                this.time_next_purge();
                // A shorter reply delay sends what waits sooner.
                let let_go: Vec<String> = this.0.borrow().released.iter().cloned().collect();
                for group_id in let_go {
                    this.time_batches(&group_id);
                }
            }
        });
        did
    }

    /// A team made while the app runs works at once.
    pub fn add_team(&self, group_id: &str, now: i64, add: impl FnOnce(&mut State)) {
        self.0.borrow_mut().released.insert(group_id.into());
        self.edit(now, add);
    }

    /// `queueGroupMessage`: with a reply delay the message waits in the chat, and every message to
    /// the same agent restarts the wait. In a lone agent's chat (`group_id` is its own id) it goes
    /// out at once.
    pub fn say(&self, group_id: &str, agent_id: &str, text: &str, now: i64) {
        self.at(now, |this| {
            let outgoing = Outgoing {
                group_id: group_id.into(),
                agent_id: agent_id.into(),
                text: text.into(),
                ..Outgoing::default()
            };
            let Some(group) = this.group(group_id) else {
                this.send(outgoing);
                return;
            };
            // The user going on in the chat dismisses the runs held for Continue: their asker (or
            // the manager) hears what they did with its next turn.
            for id in this.read(|state| interrupted_requests(state, group_id)) {
                this.end_held(&id);
            }
            let delay = group.reply_delay_seconds();
            if delay <= 0.0 {
                this.send(outgoing);
            } else {
                let id = this.new_id();
                this.change(|state, stamp| {
                    queue_message(state, group_id, agent_id, text, id, stamp.at);
                });
                this.time_batch(group_id, agent_id, now + (delay * 1_000.0) as i64);
            }
            this.release_team(group_id);
        });
    }

    /// `flushGroupBatches`: "Send now".
    pub fn send_now(&self, group_id: &str, now: i64) {
        self.at(now, |this| {
            for batch in this.read(pending_batches) {
                if batch.group_id == group_id {
                    this.flush_batch(group_id, &batch.agent_id);
                }
            }
            this.release_team(group_id);
        });
    }

    /// `unsendGroupMessage`: the agent's other waiting messages go out when the wait from the last
    /// of them ends.
    pub fn unsend(&self, group_id: &str, message_id: &str, now: i64) {
        self.at(now, |this| {
            let agent_id = this.read(|state| {
                let mut log = state.log(group_id).iter();
                log.find(|message| message.id == message_id && message.pending)
                    .and_then(|message| message.recipient_id.clone())
            });
            let Some(agent_id) = agent_id else {
                return;
            };
            this.change(|state, _| {
                state
                    .log_mut(group_id)
                    .retain(|message| message.id != message_id);
            });
            this.drop_batch_timer(group_id, &agent_id);
            this.time_batches(group_id);
        });
    }

    /// The user answers a question of the manager, which starts its next turn with it; `None`
    /// dismisses the question, and the manager hears that too.
    pub fn answer_question(
        &self,
        group_id: &str,
        message_id: &str,
        answer: Option<&str>,
        now: i64,
    ) {
        self.at(now, |this| {
            let mut asked = None;
            this.change_if(|state, _| {
                let manager = state
                    .group(group_id)
                    .and_then(|group| group.deputy_id.clone());
                let mut log = state.log_mut(group_id).iter_mut();
                let Some(message) = log.find(|message| message.id == message_id) else {
                    return false;
                };
                let sender = message.sender_id.clone();
                let Some(ask) = message.ask.as_mut().filter(|ask| ask.is_open()) else {
                    return false;
                };
                ask.answer = answer.map(str::to_owned);
                ask.dismissed = answer.is_none();
                asked = manager.or(sender).map(|to| (to, ask.question.clone()));
                true
            });
            let Some((agent_id, question)) = asked else {
                return;
            };
            this.send(Outgoing {
                group_id: group_id.into(),
                agent_id,
                text: answer.map_or_else(
                    || {
                        format!(
                            "[The user dismissed your question \"{question}\" without an answer. Decide it yourself if that is safe; otherwise leave out what depends on it and say so. Do not ask it again.]"
                        )
                    },
                    str::to_owned,
                ),
                hidden: answer.is_none(),
                answers_message_id: answer.map(|_| message_id.to_owned()),
                ..Outgoing::default()
            });
            this.release_team(group_id);
        });
    }

    /// Settles a run that waits for Continue as stopped, with what it did.
    fn end_held(&self, request_id: &str) {
        let held = self.read(|state| state.request(request_id)?.interrupted.clone());
        let Some(held) = held else {
            return;
        };
        if self.change_if(|state, _| mark_stop_requested(state, request_id, false)) {
            self.settle(
                request_id,
                End {
                    text: held.work_so_far,
                    status: Some(held.status),
                    ..End::default()
                },
            );
        }
    }

    /// `dismissInterrupted`
    pub fn dismiss(&self, request_id: &str, now: i64) {
        self.at(now, |this| this.end_held(request_id));
    }

    /// `continueInterrupted`: once per member, on its latest held request. Its others are on the
    /// same session, which that one picks up, so they are closed.
    pub fn go_on(&self, request_ids: &[String], now: i64) {
        self.at(now, |this| {
            let mut latest: Vec<Request> = Vec::new();
            let mut closed = Vec::new();
            for id in request_ids {
                let held = this.read(|state| {
                    let request = state.request(id)?;
                    (request.is_running() && request.interrupted.is_some()).then(|| request.clone())
                });
                let Some(held) = held else {
                    continue;
                };
                if let Some(earlier) = latest
                    .iter_mut()
                    .find(|earlier| earlier.agent_id == held.agent_id)
                {
                    closed.push(std::mem::replace(earlier, held).id);
                } else {
                    latest.push(held);
                }
            }
            for id in closed {
                this.end_held(&id);
            }
            let members: Vec<String> = latest.iter().map(|it| it.agent_id.clone()).collect();
            this.change(|state, _| resume_members(state, &members));
            for request in &latest {
                if let Some(held) = request.interrupted.clone() {
                    let stopped = Stopped {
                        status: held.status,
                        text: held.work_so_far,
                        failure: None,
                        worktree: held.worktree,
                        by_user: true,
                        process_lost: false,
                    };
                    let again = RecoveryStep::Continue { wait_ms: None };
                    this.resume(&request.id, again, stopped);
                }
            }
            for request in latest {
                this.release_team(&request.group_id);
            }
        });
    }

    /// The user's Retry on a member whose last request failed.
    pub fn retry(&self, request_id: &str, now: i64) {
        self.at(now, |this| {
            if let Some(group_id) = this.retry_request(request_id) {
                this.release_team(&group_id);
            }
        });
    }

    /// The user resumes a paused member.
    pub fn resume_member(&self, agent_id: &str, now: i64) {
        self.at(now, |this| {
            let group_id = this.read(|state| state.agent(agent_id)?.group_id.clone());
            let Some(group_id) = group_id else {
                return;
            };
            this.change(|state, _| resume_members(state, &[agent_id.to_owned()]));
            this.read_waiting_turns(&group_id, agent_id);
            this.release_team(&group_id);
            this.dispatch_queue(&group_id);
            this.wake_idle_manager(&group_id, true);
        });
    }

    /// `stopGroupRequest`: the session is interrupted and the request ends as stopped by the user.
    /// A second Stop ends one whose session never reported its end.
    pub fn stop(&self, request_id: &str, now: i64) {
        self.at(now, |this| this.stop_request(request_id, false));
    }

    fn stop_request(&self, request_id: &str, team_stop: bool) {
        let Some(request) = self.read(|state| {
            let request = state.request(request_id)?;
            request.is_running().then(|| request.clone())
        }) else {
            return;
        };
        let runtime = self.clone();
        if request.stop_requested {
            self.spawn(async move {
                if !runtime.claim(&request.id).await {
                    return;
                }
                runtime.settle(
                    &request.id,
                    End {
                        status: Some("interrupted".into()),
                        work_so_far: Some(String::new()),
                        turn: request.turn_message_id,
                        ..End::default()
                    },
                );
                if let Some(thread_id) = request.thread_id {
                    runtime.send_off(Call::Interrupt {
                        thread_id,
                        reason: None,
                    });
                }
            });
            return;
        }
        self.change(|state, _| mark_stop_requested(state, request_id, team_stop));
        // It only waits for its provider, so there is no run that would report its end.
        if self.wake_now(&continue_key(request_id)) {
            self.spawn(async move {
                if runtime.claim(&request.id).await {
                    runtime.settle(
                        &request.id,
                        End {
                            status: Some("interrupted".into()),
                            work_so_far: Some(String::new()),
                            turn: request.turn_message_id,
                            ..End::default()
                        },
                    );
                }
            });
            return;
        }
        let Some(thread_id) = request.thread_id else {
            return;
        };
        self.spawn(async move {
            let stop = Call::Interrupt {
                thread_id,
                reason: None,
            };
            let Err(CallError { message, .. }) = runtime.call(stop).await else {
                return;
            };
            // Nothing will report the run's end, so it is settled here.
            if runtime.claim(&request.id).await {
                runtime.settle(
                    &request.id,
                    End {
                        text: format!("Stopped. The session did not answer the stop: {message}"),
                        status: Some("interrupted".into()),
                        ..End::default()
                    },
                );
            }
        });
    }

    /// `stopTeam`: stops every run and holds the team as when the app opens, until the user
    /// continues, resumes, retries or writes in the chat.
    pub fn stop_team(&self, group_id: &str, now: i64) {
        self.at(now, |this| {
            let Some(group) = this.group(group_id) else {
                return;
            };
            this.0.borrow_mut().released.remove(group_id);
            let (running, others) = this.read(|state| {
                let running: Vec<Request> = working_requests(state, &group).cloned().collect();
                let others: Vec<String> = state
                    .members(group_id)
                    .filter(|agent| !running.iter().any(|request| request.agent_id == agent.id))
                    .filter_map(|agent| agent.thread_id.clone())
                    .collect();
                (running, others)
            });
            for request in running {
                this.stop_request(&request.id, true);
            }
            for thread_id in others {
                this.send_off(Call::Interrupt {
                    thread_id,
                    reason: None,
                });
            }
        });
    }

    /// `completeTeamTask`: the user marks a member's task as done.
    pub fn complete_task(&self, task_id: &str, now: i64) {
        self.at(now, |this| {
            let member = this.read(|state| state.task(task_id).map(|task| task.agent_id.clone()));
            let waiting = member.map_or_else(Vec::new, |id| this.waiting_for(&id));
            let done = this.apply(|state, stamp| complete_team_task(state, task_id, stamp.at));
            let Some(done) = done else {
                return;
            };
            this.changed();
            for id in done.released_request_ids {
                this.release(&id);
            }
            for thread_id in done.interrupted_thread_ids {
                this.send_off(Call::Interrupt {
                    thread_id,
                    reason: None,
                });
            }
            if let Some(group_id) = done.group_id {
                this.wake_waiting(&group_id, waiting);
                this.dispatch_queue(&group_id);
            }
        });
    }

    /// `sendTeamTask`: the user hands a planned task to the member it is for. A task in the queue
    /// goes out with [`QueueOp::Send`] instead, and a member at work gets it once it is free.
    pub fn send_task(&self, task_id: &str, now: i64) {
        self.at(now, |this| {
            let outgoing = this.read(|state| {
                let task = state.task(task_id).filter(|task| {
                    task.status == "queued" && task.queue.is_none() && !task.returned
                })?;
                let member = state.agent(&task.agent_id)?;
                let group = state
                    .group(member.group_id.as_deref()?)
                    .filter(|group| !group.is_deleted())?;
                let busy = state
                    .group_requests
                    .iter()
                    .any(|request| request.agent_id == member.id && request.is_running());
                if busy {
                    return None;
                }
                Some(Outgoing {
                    group_id: group.id.clone(),
                    agent_id: member.id.clone(),
                    text: task.title.clone(),
                    handoff: Some(Handoff {
                        from_agent_id: task.assigned_by.clone().or(group.deputy_id.clone())?,
                        task_id: task.id.clone(),
                    }),
                    depth: Some(task.depth.unwrap_or(1)),
                    ..Outgoing::default()
                })
            });
            let Some(outgoing) = outgoing else {
                return;
            };
            // Until the server answers, nothing else may start this member.
            let member = outgoing.agent_id.clone();
            if !this.0.borrow_mut().starting.insert(member) {
                return;
            }
            let group_id = outgoing.group_id.clone();
            this.send_handoff(outgoing);
            this.release_team(&group_id);
        });
    }

    /// `returnTeamCard`: takes a card back to To do. A member still running on it stops, and keeps
    /// its work so far.
    pub fn return_card(&self, task_id: &str, now: i64) {
        self.at(now, |this| {
            let found = this.read(|state| {
                let task = state.task(task_id)?;
                let group = state.group(state.agent(&task.agent_id)?.group_id.as_deref()?)?;
                Some((task.card?, group.id.clone(), group.deputy_id.clone()))
            });
            let Some((card, group_id, manager_id)) = found else {
                return;
            };
            let stopped = this.change(|state, stamp| {
                let returns = [Return {
                    cards: vec![card],
                    ..Return::default()
                }];
                let cancels: Vec<Cancel> = return_cards(state, &group_id, &returns, None, stamp)
                    .into_iter()
                    .map(|cancel| Cancel {
                        reason: CARD_RETURNED_REASON.into(),
                        ..cancel
                    })
                    .collect();
                let ids = match &manager_id {
                    Some(manager) if !cancels.is_empty() => {
                        apply_cancels(state, &group_id, manager, &cancels, stamp)
                    }
                    _ => Vec::new(),
                };
                ids.iter()
                    .filter_map(|id| state.request(id).cloned())
                    .collect()
            });
            this.end_cancelled(stopped);
        });
    }

    /// `editTaskQueue`: the user's own changes of the board. Answers with what could not be done.
    pub fn edit_queue(&self, group_id: &str, ops: &[QueueOp], now: i64) -> Vec<String> {
        let mut notes = Vec::new();
        self.at(now, |this| {
            let manager = this
                .group(group_id)
                .filter(|group| !group.is_deleted())
                .and_then(|group| group.deputy_id);
            let Some(manager_id) = manager else {
                return;
            };
            notes = this.change(|state, stamp| {
                let change = QueueChange {
                    group_id,
                    manager_id: &manager_id,
                    parent_task_id: None,
                    depth: 1,
                    handoff_limit: None,
                    stopped_task_ids: std::collections::HashSet::new(),
                    by_user: true,
                };
                apply_queue_ops(state, &change, ops, stamp).notes
            });
            // Sending a card now lets a held team work.
            if ops.iter().any(|op| matches!(op, QueueOp::Send { .. })) {
                this.release_team(group_id);
            }
            this.dispatch_queue(group_id);
        });
        notes
    }
}
