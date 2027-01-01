//! Who works next: queued cards for free members, replies for whoever asked, and reminders for a
//! manager whose team stands idle.

use serde_json::json;

use super::super::batching::pending_batches;
use super::super::inbox::{InboxTurn, idle_manager_turn, inbox_turn, team_stands_idle};
use super::super::requests::{Handoff, failed_request_of, merge_deferred_turns};
use super::super::state::Agent;
use super::super::task_queue::{
    queue_dispatch, queued_task_text, requests_to_retry, take_queued_task,
};
use super::super::words::msg;
use super::delivery::{Outgoing, takeover_turn};
use super::{CallError, LEASE_RENEW_MS, LEASE_TIMER, Runtime};

fn wake_key(group_id: &str, agent_id: &str) -> String {
    format!("wake {group_id}|{agent_id}")
}

fn batch_key(group_id: &str, agent_id: &str) -> String {
    format!("batch {group_id}|{agent_id}")
}

/// A turn that reads an agent's inbox.
fn read_inbox(turn: InboxTurn, status_wake: bool) -> Outgoing {
    Outgoing {
        group_id: turn.group_id,
        agent_id: turn.agent_id,
        text: turn.text,
        depth: Some(turn.depth),
        continues_task_id: turn.continues_task_id,
        answers_manager: turn.answers_manager,
        reports_task_ids: turn.reports_task_ids,
        status_wake,
        hidden: true,
        reads_inbox: true,
        ..Outgoing::default()
    }
}

impl Runtime {
    /// Keeps this client's leases. When it closes they run out, and another client that shows the
    /// team can settle its requests once.
    pub(super) fn renew_leases(&self) {
        let running: Vec<String> = self.read(|state| {
            let requests = state.group_requests.iter();
            requests
                .filter(|request| request.is_running())
                .map(|request| request.id.clone())
                .collect()
        });
        if self.0.borrow().can_operate {
            for id in running {
                let runtime = self.clone();
                self.spawn(async move {
                    let held = runtime.0.borrow().mine.contains(&id);
                    // A turn whose owner went away is this client's to settle now.
                    if runtime.claim(&id).await && !held {
                        runtime.0.borrow_mut().recheck = true;
                    }
                });
            }
            if self.has_unsaved() {
                self.save_soon(false);
            }
        }
        // A lost run is known by its age, not by a change of its session.
        self.0.borrow_mut().recheck = true;
        self.set_timer(LEASE_TIMER, self.now() + LEASE_RENEW_MS, Self::renew_leases);
    }

    /// `inboxOptions`: whether members' work may sit in worktrees of their own.
    pub(super) fn inbox_worktrees(&self, group_id: &str) -> bool {
        let inner = self.0.borrow();
        let state = &inner.state;
        let Some(group) = state.group(group_id).filter(|_| inner.git) else {
            return false;
        };
        let requests = || {
            let all = state.group_requests.iter();
            all.filter(|request| request.group_id == group_id)
        };
        group.members_get_worktrees()
            || requests().next().is_none()
            || requests().any(|request| {
                state.handoff_of(request).and_then(|task| task.worktree) != Some(false)
            })
    }

    fn inbox(&self, group_id: &str, agent_id: &str) -> Option<InboxTurn> {
        let worktrees = self.inbox_worktrees(group_id);
        if self.0.borrow().reading.contains(agent_id) {
            return None;
        }
        self.read(|state| inbox_turn(state, agent_id, group_id, worktrees))
    }

    /// The inbox turn as it stands once claimed: a reply that came in meanwhile, such as from a
    /// member that finished at the same moment, goes with it instead of waking the agent again.
    pub(super) fn read_again(&self, claimed: Outgoing) -> Outgoing {
        if !claimed.reads_inbox {
            return claimed;
        }
        match self.inbox(&claimed.group_id, &claimed.agent_id) {
            Some(due) => {
                let status_wake = due.still_working;
                read_inbox(due, status_wake)
            }
            None => claimed,
        }
    }

    /// `wakeAsker`: while others still work it waits the team's manager wake delay, timed from the
    /// first reply, so close replies are read in one turn. The last reply wakes it right away.
    pub(super) fn wake_asker(&self, turn: InboxTurn) {
        // Letting a held team go reads every inbox again.
        if self.is_held(&turn.group_id) || self.0.borrow().reading.contains(&turn.agent_id) {
            return;
        }
        let key = wake_key(&turn.group_id, &turn.agent_id);
        let delay = self
            .group(&turn.group_id)
            .map_or(0.0, |group| group.manager_wake_delay_seconds());
        if !turn.still_working || delay <= 0.0 {
            self.clear_timer(&key);
            let status_wake = turn.still_working;
            self.send(read_inbox(turn, status_wake));
            return;
        }
        if self.has_timer(&key) {
            return;
        }
        let due = self.now() + (delay * 1_000.0) as i64;
        self.set_timer(&key, due, move |this| {
            // The replies may have been heard meanwhile, or the asker got busy.
            if let Some(due) = this.inbox(&turn.group_id, &turn.agent_id) {
                let status_wake = due.still_working;
                this.send(read_inbox(due, status_wake));
            }
        });
    }

    /// The members that wanted to hand this one work while it was busy.
    pub(super) fn waiting_for(&self, agent_id: &str) -> Vec<String> {
        self.read(|state| {
            let waits = |agent: &&Agent| agent.waits_for.iter().any(|it| it.agent_id == agent_id);
            let waiting = state.agents.iter().filter(waits);
            waiting.map(|agent| agent.id.clone()).collect()
        })
    }

    /// Wakes those just told that a member is free. One already starting reads it in that turn.
    pub(super) fn wake_waiting(&self, group_id: &str, waiting: Vec<String>) {
        for id in waiting {
            if self.0.borrow().starting.contains(&id) {
                continue;
            }
            if let Some(turn) = self.inbox(group_id, &id) {
                self.wake_asker(turn);
            }
        }
    }

    /// `readWaitingTurns`: what reached an agent while it was busy or paused, in one turn: a
    /// take-over held for it, with the replies waiting for it.
    pub(super) fn read_waiting_turns(&self, group_id: &str, agent_id: &str) {
        let (paused, busy) = self.read(|state| {
            (
                state.agent(agent_id).is_some_and(|it| it.paused_by_user),
                state.is_busy(agent_id),
            )
        });
        // A turn would end the pause.
        if paused {
            return;
        }
        let key = (group_id.to_owned(), agent_id.to_owned());
        let mut held = self
            .0
            .borrow_mut()
            .deferred
            .remove(&key)
            .unwrap_or_default();
        // A card taken off the board or back to To do needs no one to take it over.
        self.read(|state| {
            held.retain(|turn| {
                turn.supersedes_task_id
                    .as_ref()
                    .is_none_or(|id| state.task(id).is_some_and(|task| !task.returned))
            });
        });
        if let Some(turn) = merge_deferred_turns(&held) {
            if !busy {
                self.follow_up(group_id, |this| this.send(takeover_turn(turn)));
                return;
            }
            self.0.borrow_mut().deferred.insert(key, held);
        }
        if self.is_held(group_id) {
            return;
        }
        if let Some(missed) = self.inbox(group_id, agent_id) {
            self.send(read_inbox(missed, false));
        }
    }

    /// `wakeIdleManager`: when a run's end left the whole team idle, with the replies the manager
    /// has not read, or once for the cards still in To do.
    pub(super) fn wake_idle_manager(&self, group_id: &str, let_go: bool) {
        let Some(group) = self.group(group_id).filter(|_| !self.is_held(group_id)) else {
            return;
        };
        let Some(manager_id) = group.deputy_id.clone() else {
            return;
        };
        let idle = {
            let inner = self.0.borrow();
            team_stands_idle(&inner.state, &group, &inner.starting)
        };
        if !idle {
            return;
        }
        if let Some(unread) = self.inbox(group_id, &manager_id) {
            self.wake_asker(unread);
            return;
        }
        if let Some(turn) = self.read(|state| idle_manager_turn(state, &group, let_go)) {
            self.send(Outgoing {
                group_id: group_id.into(),
                agent_id: turn.agent_id,
                text: turn.text,
                request_id: Some(turn.request_id),
                hidden: true,
                ..Outgoing::default()
            });
        }
    }

    /// `dispatchQueue`: gives every free member the next queued card it may take.
    pub(super) fn dispatch_queue(&self, group_id: &str) {
        let Some(group) = self
            .group(group_id)
            .filter(|group| !group.is_deleted() && !self.is_held(group_id))
        else {
            return;
        };
        let Some(manager_id) = group.deputy_id.clone() else {
            return;
        };
        let retried: Vec<String> = {
            let inner = self.0.borrow();
            requests_to_retry(&inner.state, group_id, &manager_id)
                .into_iter()
                .filter(|request| !inner.starting.contains(&request.agent_id))
                .map(|request| request.id.clone())
                .collect()
        };
        for id in retried {
            if let Some((again, _)) = self.retried(&id) {
                self.send(again);
            }
        }
        let picks = {
            let inner = self.0.borrow();
            let limit = inner.state.handoff_limit(&group);
            queue_dispatch(&inner.state, group_id, &manager_id, limit, &inner.starting)
        };
        if picks.is_empty() {
            return;
        }
        let handoffs: Vec<Outgoing> = self.change(|state, stamp| {
            for (member, task) in &picks {
                take_queued_task(&mut state.tasks, task, member, stamp.at);
            }
            picks
                .iter()
                .filter_map(|(member, task)| {
                    let task = state.task(task)?;
                    Some(Outgoing {
                        group_id: group_id.into(),
                        agent_id: member.clone(),
                        text: queued_task_text(task, &state.tasks),
                        handoff: Some(Handoff {
                            from_agent_id: manager_id.clone(),
                            task_id: task.id.clone(),
                        }),
                        depth: Some(task.depth.unwrap_or(1)),
                        ..Outgoing::default()
                    })
                })
                .collect()
        });
        for handoff in handoffs {
            self.send_handoff(handoff);
        }
    }

    /// `retryFailedRequest`: runs a failed member's last request again in its session.
    fn retried(&self, request_id: &str) -> Option<(Outgoing, String)> {
        self.read(|state| {
            let agent = state.agent(&state.request(request_id)?.agent_id)?;
            let failed =
                failed_request_of(state, &agent.id).filter(|latest| latest.id == request_id)?;
            let again = Outgoing {
                group_id: failed.group_id.clone(),
                agent_id: failed.agent_id.clone(),
                text: failed.text.clone(),
                hidden: true,
                retries_request_id: Some(failed.id.clone()),
                ..Outgoing::default()
            };
            Some((again, agent.name.clone()))
        })
    }

    /// The user's Retry. When the server cannot take the request, the chat says so and why.
    pub(super) fn retry_request(&self, request_id: &str) -> Option<String> {
        let (mut again, name) = self.retried(request_id)?;
        let group_id = again.group_id.clone();
        let new_id = self.new_id();
        again.request_id = Some(new_id.clone());
        // Until the server answers, nobody else may start this member.
        self.0.borrow_mut().starting.insert(again.agent_id.clone());
        let runtime = self.clone();
        self.spawn(async move {
            let mut claimed = runtime.try_claim(&new_id).await;
            if claimed.is_err() {
                claimed = runtime.try_claim(&new_id).await;
            }
            let Err(CallError { message, .. }) = claimed else {
                runtime.start(again).await;
                return;
            };
            runtime.0.borrow_mut().starting.remove(&again.agent_id);
            runtime.change(|state, stamp| {
                let note = stamp.note(msg(
                    "@{name} was not started again: {reason} Press Retry once that is fixed.",
                    &[("name", json!(name)), ("reason", json!(message))],
                ));
                state.log_mut(&again.group_id).push(note);
            });
        });
        Some(group_id)
    }

    /// `releaseTeam`: lets a team held since the app started work again: what its runs' ends held
    /// back goes out, free members take queued cards, agents with unread replies are woken, and
    /// messages left waiting go out when their wait ends.
    pub(super) fn release_team(&self, group_id: &str) {
        if !self.is_held(group_id) {
            return;
        }
        let follow_ups = {
            let mut inner = self.0.borrow_mut();
            inner.released.insert(group_id.into());
            inner.recheck = true;
            inner.held_follow_ups.remove(group_id).unwrap_or_default()
        };
        for run in follow_ups {
            run(self);
        }
        self.dispatch_queue(group_id);
        let members: Vec<String> = self.read(|state| {
            let members = state.members(group_id);
            members.map(|agent| agent.id.clone()).collect()
        });
        for id in members {
            // A turn already starting, such as the user's message, takes the replies with it.
            if self.0.borrow().starting.contains(&id) {
                continue;
            }
            if let Some(missed) = self.inbox(group_id, &id) {
                self.wake_asker(missed);
            }
        }
        self.time_batches(group_id);
        self.wake_idle_manager(group_id, true);
    }

    /// Sends each batch of a team's waiting messages when its wait ends.
    pub(super) fn time_batches(&self, group_id: &str) {
        let Some(group) = self.group(group_id) else {
            return;
        };
        for batch in self.read(pending_batches) {
            if batch.group_id == group_id {
                let due = batch.due(group.reply_delay_seconds());
                self.time_batch(group_id, &batch.agent_id, due);
            }
        }
    }

    pub(super) fn time_batch(&self, group_id: &str, agent_id: &str, due: i64) {
        let (group, agent) = (group_id.to_owned(), agent_id.to_owned());
        self.set_timer(&batch_key(group_id, agent_id), due, move |this| {
            this.flush_batch(&group, &agent);
        });
    }

    pub(super) fn drop_batch_timer(&self, group_id: &str, agent_id: &str) {
        self.clear_timer(&batch_key(group_id, agent_id));
    }

    /// `flushGroupBatch`: sends an agent's waiting messages now, as one request.
    pub(super) fn flush_batch(&self, group_id: &str, agent_id: &str) {
        self.drop_batch_timer(group_id, agent_id);
        let batches = self.read(pending_batches).into_iter();
        let mut of_agent =
            batches.filter(|batch| batch.group_id == group_id && batch.agent_id == agent_id);
        if let Some(batch) = of_agent.next() {
            self.send(Outgoing {
                group_id: batch.group_id,
                agent_id: batch.agent_id,
                text: batch.text,
                batched_message_ids: batch.message_ids,
                ..Outgoing::default()
            });
        }
    }
}
