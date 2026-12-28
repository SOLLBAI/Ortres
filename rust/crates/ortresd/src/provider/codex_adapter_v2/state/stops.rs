//! Stopping turns and the commands they leave behind, and commands that outlive their turn.

use std::collections::HashSet;
use std::sync::Arc;

use ortres_provider::adapter_event::TurnTerminal;
use ortres_provider::codex_items::codex_background_command_detail;
use ortres_provider::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, ProviderContinuationRequest,
};
use ortres_provider::server_notification::{
    BackgroundWorkReport, NotificationOutcome, background_work_notification,
};
use serde_json::{Map, Value, json};

use super::super::{CODEX_PROVIDER, now_iso};
use super::turns::{Signal, TurnContext};
use super::{ActiveTurn, State, text_of};

/// The active and the settled turns at one moment.
pub struct TurnSnapshot {
    pub active: Vec<Arc<TurnContext>>,
    pub settled: Vec<Arc<TurnContext>>,
}

/// A background command's terminal.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Terminal {
    pub native_thread_id: String,
    pub process_id: String,
}

fn contexts<'a>(turns: impl Iterator<Item = &'a ActiveTurn>) -> Vec<Arc<TurnContext>> {
    let mut contexts: Vec<_> = turns.map(|turn| Arc::clone(&turn.context)).collect();
    contexts.sort_by(|left, right| left.started_at.cmp(&right.started_at));
    contexts
}

impl State {
    pub fn turn_snapshot(&self) -> TurnSnapshot {
        TurnSnapshot {
            active: contexts(self.turns.active.values()),
            settled: contexts(self.turns.settled.values()),
        }
    }

    /// Whether `context` still is an active turn.
    pub fn runs(&self, context: &Arc<TurnContext>) -> bool {
        self.turns
            .active
            .get(&context.native_turn_id)
            .is_some_and(|turn| Arc::ptr_eq(&turn.context, context))
    }

    /// Whether `context` is one of `roots` or works for one.
    pub fn in_lineage(&self, roots: &[Arc<TurnContext>], context: &TurnContext) -> bool {
        roots.iter().any(|root| {
            std::ptr::eq(Arc::as_ptr(root), context) || self.is_descendant(context, root)
        })
    }

    /// `trackInterruptTarget`: marks a turn as being stopped, and answers what says that it ended
    /// and whether an earlier Stop already waits for that. Its waiter must not be replaced.
    pub fn track_stop(&mut self, context: &Arc<TurnContext>) -> (Signal, bool) {
        let turn_id = &context.native_turn_id;
        self.interrupting.insert(turn_id.clone());
        let pending = self.turn_waiters.get(turn_id).cloned();
        let joined = pending.is_some();
        let ended = pending.unwrap_or_else(Signal::new);
        if !self.runs(context) {
            ended.set();
        }
        self.turn_waiters.insert(turn_id.clone(), ended.clone());
        (ended, joined)
    }

    /// `cleanupInterruptState`.
    pub fn forget_stops(&mut self, contexts: &[Arc<TurnContext>]) {
        for context in contexts {
            let turn_id = &context.native_turn_id;
            self.turn_waiters.remove(turn_id);
            self.interrupting.remove(turn_id);
            self.stopped_commands.remove(turn_id);
        }
    }

    /// Ends a turn that Codex does not end itself; false when it already ended.
    pub fn interrupt(&mut self, context: &Arc<TurnContext>) -> bool {
        let runs = self.runs(context);
        if runs {
            self.finalize_turn(
                &context.native_turn_id,
                "interrupted",
                &now_iso(),
                &Value::Null,
                false,
                false,
            );
        }
        runs
    }

    /// No `turn/completed` arrives for an unloaded thread, so a Stop that Codex never confirmed
    /// would otherwise keep its turn open for the life of the session.
    pub fn thread_unloaded(&mut self, provider_thread_id: &str) {
        for context in self.turn_snapshot().active {
            if context.provider_thread_id() == provider_thread_id
                && self.interrupting.contains(&context.native_turn_id)
            {
                self.interrupt(&context);
            }
        }
    }

    /// `collectTrackedTerminals`: the terminals of the commands that `contexts` left running.
    pub fn terminals_of(&self, contexts: &[Arc<TurnContext>]) -> Vec<Terminal> {
        let mut terminals: Vec<Terminal> = Vec::new();
        for context in contexts {
            let turn_id = &context.native_turn_id;
            let commands = self
                .turns
                .settled
                .get(turn_id)
                .or_else(|| self.turns.active.get(turn_id))
                .map(|turn| &turn.running_commands)
                .or_else(|| self.stopped_commands.get(turn_id));
            for item in commands.into_iter().flat_map(Map::values) {
                if let (Some(native_thread_id), Some(process_id)) =
                    (context.native_thread_id(), text_of(item, "processId"))
                {
                    let terminal = Terminal {
                        native_thread_id: native_thread_id.to_owned(),
                        process_id: process_id.to_owned(),
                    };
                    if !terminals.contains(&terminal) {
                        terminals.push(terminal);
                    }
                }
            }
        }
        terminals
    }

    /// Ends what the settled ones of the stopped turns left running.
    pub fn stop_settled_work(&mut self, contexts: &[Arc<TurnContext>]) {
        let completed_at = now_iso();
        for context in contexts {
            let turn_id = &context.native_turn_id;
            let Some(turn) = self
                .turns
                .settled
                .get_mut(turn_id)
                .filter(|turn| Arc::ptr_eq(&turn.context, context))
            else {
                continue;
            };
            turn.settle_tools(&self.events, "interrupted", &completed_at);
            turn.clear_image_work(&self.events);
            self.release_settled_turn_if_idle(turn_id);
        }
    }

    // The end of a root turn.

    fn has_active_descendants(&self, context: &Arc<TurnContext>) -> bool {
        // `isContinuedRunDescendant`.
        let run = self.run_turns(context);
        self.turns.active.values().any(|turn| {
            run.iter()
                .any(|ancestor| self.is_descendant(&turn.context, ancestor))
        })
    }

    /// `emitOrDeferRootTerminal`. The stream stays open until the children of an interrupted root
    /// settled, because Stop interrupts the whole lineage. A failed root leaves its children
    /// working and must settle without them.
    pub(super) fn end_root(&mut self, context: &Arc<TurnContext>, mut terminal: TurnTerminal) {
        if self.has_active_descendants(context) {
            match &mut terminal {
                TurnTerminal::Failed(failed) => failed.child_turns_continue = Some(true),
                TurnTerminal::Settled(_)
                    if self
                        .terminalized_non_completed
                        .contains(&context.native_turn_id) =>
                {
                    self.deferred_terminals
                        .push((Arc::clone(context), terminal));
                    return;
                }
                TurnTerminal::Settled(_) => {}
            }
        }
        self.emit_root_terminal(context, terminal);
    }

    /// `flushReadyRootTerminals`.
    pub(super) fn flush_deferred_terminals(&mut self) {
        for (context, terminal) in std::mem::take(&mut self.deferred_terminals) {
            if self.has_active_descendants(&context) {
                self.deferred_terminals.push((context, terminal));
            } else {
                self.emit_root_terminal(&context, terminal);
            }
        }
    }

    // Commands that outlive their turn.

    /// `settleExitedCommandItems`: only a live terminal keeps a command running past its turn. The
    /// rest settle as cancelled, since their result is unknown.
    pub fn settle_exited_commands(&mut self, turn_id: &str, live: &HashSet<String>) {
        if self.interrupting.contains(turn_id) {
            return;
        }
        // A command whose process id Codex never sent may own any terminal no other one claims.
        let unclaimed_live = {
            let claimed: HashSet<&str> = self
                .turns
                .all()
                .flat_map(|turn| turn.running_commands.values())
                .chain(self.stopped_commands.values().flat_map(Map::values))
                .filter_map(|item| text_of(item, "processId"))
                .collect();
            live.iter().any(|id| !claimed.contains(id.as_str()))
        };
        let Some(turn) = self.turns.settled.get_mut(turn_id) else {
            return;
        };
        let exited: Vec<String> = turn
            .running_commands
            .iter()
            .filter(|(_, item)| match text_of(item, "processId") {
                Some(process_id) => !live.contains(process_id),
                None => !unclaimed_live,
            })
            .map(|(id, _)| id.clone())
            .collect();
        let completed_at = now_iso();
        for id in exited {
            if let Some(item) = turn.running_commands.shift_remove(&id) {
                let statuses = ("cancelled", "cancelled");
                let records = turn.command_as(&item, statuses, true, &completed_at);
                self.events.emit_item(records);
            }
            // Its late item/completed still needs this turn to route its result and wake.
            turn.unknown_outcome_command_ids.insert(id);
        }
    }

    /// `onStop` and `onStopAbandoned` of `watchCommandStops`: the exit of a command that the user
    /// stops wakes nobody.
    pub fn user_stops_command(&mut self, item_id: &str, abandoned: bool) {
        if abandoned {
            self.user_stopped_commands.remove(item_id);
            return;
        }
        let runs = self
            .turns
            .all()
            .any(|turn| turn.running_commands.contains_key(item_id));
        if runs {
            self.user_stopped_commands.insert(item_id.to_owned());
        }
    }

    /// Wakes the agent for a command that ended after its turn.
    pub(super) fn offer_command_wake(&mut self, turn_id: &str, item: &Value) {
        let item_id = text_of(item, "id").unwrap_or_default();
        let (Some(continuations), Some(turn)) =
            (&self.continuations, self.turns.settled.get_mut(turn_id))
        else {
            return;
        };
        if turn.context.subagent.is_some()
            || self.interrupting.contains(turn_id)
            || !turn.offered_command_ids.insert(item_id.to_owned())
        {
            return;
        }
        let command = text_of(item, "command").unwrap_or_default();
        let exit_code = item["exitCode"].as_i64();
        let mut request = ProviderContinuationRequest::new(
            &turn.context.thread_id,
            turn.context.provider_thread_id(),
            CODEX_PROVIDER,
            Some(codex_background_command_detail(
                command,
                exit_code,
                text_of(item, "aggregatedOutput"),
            )),
        );
        // Codex starts a new turn from this text, so nothing is buffered.
        request.delivery = Some(ContinuationDelivery::MessageText);
        request.notification = background_work_notification(&[BackgroundWorkReport {
            kind: "command".to_owned(),
            label: Some(command.to_owned()),
            child_thread_id: None,
            exit_code,
            outcome: match exit_code {
                Some(0) => NotificationOutcome::Completed,
                Some(_) => NotificationOutcome::Failed,
                None => NotificationOutcome::Unknown,
            },
        }])
        .map(|mut notification| {
            notification["detail"] = json!(command);
            notification
        });
        continuations.offer(request);
    }
}
