//! Steers (`steerTurn`, `markSteersAccepted`, `absorbHeldResult`, the steered result handling of
//! `handleSdkMessageFrame` and the steer half of `finalizeActiveTurn` in `ClaudeAdapterV2.ts`).
//!
//! A steer is a user message offered into the running turn with `priority: "next"`. It is
//! `pending` until Claude echoes its uuid (or starts it as a prompt), then `completed`. Claude
//! aborts its current answer to read the steer (an `aborted_streaming` / `aborted_tools`
//! result), which ends no turn: its usage joins the turn's steered segments. A completed result
//! that arrives while a steer is still unread is held until the steer's own answer settles the
//! turn. Steers still pending when the turn ends are settled with it; a stopped turn whose CLI
//! echoes prompts notes the steers it never confirmed.

use serde_json::{Value, json};

use super::{
    CLAUDE_PROVIDER, ClaudeAppContext, ClaudePromptReservation, ClaudeSessionHost,
    ClaudeSessionRuntime, ClaudeSessionRuntimeError, TurnContext, derive_id, iso, native_ref,
    protocol, required_str, str_field,
};
use crate::adapter_event::{ProviderAdapterV2Event, SteerStatus, SteerUpdated};
use crate::claude_result::{
    ClaudePromptEchoMode, claude_echoed_prompt_uuids, claude_prompt_lifecycle,
};
use crate::claude_turn_usage::{ClaudeLedgerUsage, RuntimeTurnState, add_claude_ledger_usage};

/// The input of [`ClaudeSessionRuntime::steer_turn`].
#[derive(Debug, Clone)]
pub struct ClaudeSteerStart {
    /// `ProviderAdapterV2SteerInput`, as orchestration sent it.
    pub input: Value,
    /// The uuid the caller drew (`random.uuidV4()`) for the steer's SDK user message, which is
    /// offered with `priority: "next"`. Claude echoes it once it reads the steer.
    pub steer_uuid: String,
    /// What the steer's message reserved from the native session's attachment budget.
    pub prompt: ClaudePromptReservation,
}

/// One entry of `pendingSteers`.
#[derive(Debug, Clone)]
pub(super) struct PendingSteer {
    pub(super) uuid: String,
    pub(super) message_id: String,
    pub(super) text: String,
    /// The live query it was offered to (`liveQuery`), by [`super::LiveQuery::id`].
    pub(super) query_id: u64,
    pub(super) reservation: ClaudePromptReservation,
    /// The turn's app context with this steer's entries, and what it replaced.
    pub(super) app_context_offered: Option<ClaudeAppContext>,
    pub(super) app_context_before: Option<ClaudeAppContext>,
}

/// The steer state of one turn.
#[derive(Debug, Clone)]
pub(super) struct TurnSteers {
    /// `pendingSteers`, in offer order.
    pub(super) pending: Vec<PendingSteer>,
    /// `steerUuids`: every steer offered in this turn.
    pub(super) uuids: std::collections::HashSet<String>,
    /// `steeredSegmentUsage`.
    pub(super) segment_usage: Vec<Value>,
    /// `steeredLedgerUsage`; `None` once a segment had no ledger growth.
    pub(super) ledger_usage: Option<ClaudeLedgerUsage>,
    /// `heldResult`, with its ledger growth.
    pub(super) held_result: Option<(Value, Option<ClaudeLedgerUsage>)>,
}

impl Default for TurnSteers {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            uuids: std::collections::HashSet::new(),
            segment_usage: Vec::new(),
            ledger_usage: Some(ClaudeLedgerUsage {
                input_tokens: 0,
                output_tokens: 0,
            }),
            held_result: None,
        }
    }
}

impl TurnSteers {
    fn take_pending(&mut self, uuid: &str) -> Option<PendingSteer> {
        let index = self.pending.iter().position(|steer| steer.uuid == uuid)?;
        Some(self.pending.remove(index))
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `steerTurn`. On `Ok`, the caller offers the steer's user message (with
    /// [`ClaudeSteerStart::steer_uuid`] and `priority: "next"`) to the live query.
    pub fn steer_turn(&mut self, steer: ClaudeSteerStart) -> Result<(), ClaudeSessionRuntimeError> {
        let input = &steer.input;
        let provider_thread_id = input
            .get("providerThread")
            .and_then(|thread| thread.get("id"))
            .and_then(|id| id.as_str())
            .unwrap_or_default();
        let Some(query_id) = self.query.as_ref().map(|query| query.id) else {
            return Err(protocol(format!(
                "Claude provider thread {provider_thread_id} has no live query."
            )));
        };
        let provider_turn_id = required_str(input, "providerTurnId")?;
        if self.active_provider_turn_id() != Some(provider_turn_id.as_str()) {
            return Err(protocol(format!(
                "Claude provider turn {provider_turn_id} is not the active turn."
            )));
        }
        let message = input.get("message").unwrap_or(&Value::Null);
        let message_id = required_str(message, "messageId")?;
        let text = str_field(message, "text").unwrap_or_default().to_owned();
        // TODO(#967): moving foreground subagents to the background before the steer
        // (`backgroundForegroundSubagents`).
        let Some(mut context) = self.active.take() else {
            return Err(protocol(format!(
                "Claude provider turn {provider_turn_id} is not the active turn."
            )));
        };
        context.steers.uuids.insert(steer.steer_uuid.clone());
        context.steers.pending.push(PendingSteer {
            uuid: steer.steer_uuid,
            message_id: message_id.clone(),
            text,
            query_id,
            reservation: steer.prompt,
            app_context_offered: None,
            app_context_before: None,
        });
        self.steered_turns.insert(provider_turn_id);
        self.emit_steer_status(&context, &message_id, SteerStatus::Pending);
        let native_thread_id = context.native_thread_id.clone();
        self.active = Some(context);
        // offer: the reservation is committed, then the reservation's scope persists the budget.
        if let Some(budget) = self.budgets.get_mut(&native_thread_id) {
            budget.bytes = budget.bytes.saturating_add(steer.prompt.bytes);
            budget.pages = budget.pages.saturating_add(steer.prompt.pages);
        }
        self.persist_attachment_budget(&native_thread_id);
        Ok(())
    }

    /// The steer just started carries app context: `offered` is all the turn then holds.
    pub fn offer_steer_app_context(&mut self, steer_uuid: &str, offered: ClaudeAppContext) {
        let Some(context) = self.active.as_mut() else {
            return;
        };
        let before = context.app_context_offered.replace(offered.clone());
        if let Some(steer) = context
            .steers
            .pending
            .iter_mut()
            .find(|steer| steer.uuid == steer_uuid)
        {
            steer.app_context_offered = Some(offered);
            steer.app_context_before = before;
        }
    }

    /// The steer could not be offered: it settles, and its reservation is taken back.
    pub fn withdraw_steer(&mut self, steer_uuid: &str) {
        let Some(mut context) = self.active.take() else {
            return;
        };
        let steer = context.steers.take_pending(steer_uuid);
        if let Some(steer) = &steer {
            self.emit_steer_status(&context, &steer.message_id, SteerStatus::Completed);
        }
        let native_thread_id = context.native_thread_id.clone();
        self.active = Some(context);
        if let Some(steer) = steer {
            self.release_prompt(&native_thread_id, steer.reservation);
        }
    }

    /// `emitSteerStatus`.
    pub(super) fn emit_steer_status(
        &mut self,
        context: &TurnContext,
        message_id: &str,
        status: SteerStatus,
    ) {
        self.events
            .push(ProviderAdapterV2Event::SteerUpdated(SteerUpdated {
                driver: CLAUDE_PROVIDER.to_owned(),
                thread_id: context.thread_id.clone(),
                run_id: context.run_id.clone(),
                message_id: message_id.to_owned(),
                status,
            }));
    }

    /// `absorbHeldResult`: a held result's usage joins the steered segments once another
    /// result settles the turn.
    pub(super) fn absorb_held_result(&mut self, context: &mut TurnContext) {
        let Some((held, growth)) = context.steers.held_result.take() else {
            return;
        };
        if !context.fallback_text.is_empty() {
            let fallback = std::mem::take(&mut context.fallback_text);
            context.earlier_fallback_text =
                join_fallback_text(&context.earlier_fallback_text, &fallback);
        }
        context
            .steers
            .segment_usage
            .push(held.get("usage").cloned().unwrap_or(Value::Null));
        context.steers.ledger_usage = add_claude_ledger_usage(context.steers.ledger_usage, growth);
    }

    /// `markSteersAccepted`, for a frame of the live query while the turn has pending steers.
    pub(super) fn mark_steers_accepted(&mut self, message: &Value) {
        let Some(mut context) = self.active.take() else {
            return;
        };
        if context.steers.pending.is_empty() {
            self.active = Some(context);
            return;
        }
        // Completed alone is not proof of acceptance: Claude also completes prompts it never
        // started.
        let lifecycle = claude_prompt_lifecycle(message);
        let accepted = match &lifecycle {
            None => claude_echoed_prompt_uuids(message),
            Some(lifecycle) if lifecycle.state == "started" => vec![lifecycle.uuid.clone()],
            Some(_) => Vec::new(),
        };
        for uuid in accepted {
            let Some(steer) = context.steers.take_pending(&uuid) else {
                continue;
            };
            // Claude now answers this steer, and that answer's result ends the turn.
            self.absorb_held_result(&mut context);
            self.emit_steer_status(&context, &steer.message_id, SteerStatus::Completed);
        }
        // Claude removed the steer before reading it. Its item stays pending, so the
        // orchestrator sends it as the next turn once this run ends.
        let dropped = lifecycle.as_ref().and_then(|lifecycle| {
            matches!(
                lifecycle.state.as_str(),
                "cancelled" | "discarded" | "refused"
            )
            .then(|| context.steers.take_pending(&lifecycle.uuid))
            .flatten()
        });
        let Some(dropped) = dropped else {
            self.active = Some(context);
            return;
        };
        // The follow-up turn offers the dropped steer's app context again.
        if dropped.app_context_offered.is_some()
            && context.app_context_offered == dropped.app_context_offered
        {
            context.app_context_offered = dropped.app_context_before.clone();
        }
        // The follow-up turn sends the same files again.
        if let Some(budget) = self.budgets.get_mut(&context.native_thread_id) {
            budget.bytes = budget.bytes.saturating_sub(dropped.reservation.bytes);
            budget.pages = budget.pages.saturating_sub(dropped.reservation.pages);
        }
        let native_thread_id = context.native_thread_id.clone();
        let held = if context.steers.pending.is_empty() {
            context.steers.held_result.take()
        } else {
            None
        };
        self.active = Some(context);
        self.persist_attachment_budget(&native_thread_id);
        if let Some((result, growth)) = held {
            let completed_at = self.now();
            self.finalize_active_turn(
                RuntimeTurnState::Completed,
                completed_at,
                None,
                Some((&result, growth)),
            );
        }
    }

    /// The steered half of a `result` (before its failure is judged): an active steering abort
    /// ends no turn. Returns `true` when the result is consumed.
    pub(super) fn handle_steering_abort(
        &mut self,
        context: &mut TurnContext,
        message: &Value,
        interrupted: bool,
        completed_at: i64,
        result_ledger_usage: Option<ClaudeLedgerUsage>,
    ) -> bool {
        let was_steered = self.steered_turns.contains(&context.provider_turn_id);
        self.absorb_held_result(context);
        let terminal_reason = str_field(message, "terminal_reason");
        if !interrupted
            && was_steered
            && matches!(terminal_reason, Some("aborted_streaming" | "aborted_tools"))
        {
            let cut_off_reply = context.last_reply.take();
            if terminal_reason == Some("aborted_streaming") {
                self.cut_off_streamed_text(context);
                if let Some(reply) = cut_off_reply {
                    self.publish_assistant_artifacts_with(
                        context,
                        &reply.native_item_id,
                        &reply.text,
                        "interrupted",
                        reply.started_at,
                        completed_at,
                        None,
                        false,
                    );
                }
            }
            context
                .steers
                .segment_usage
                .push(message.get("usage").cloned().unwrap_or(Value::Null));
            context.steers.ledger_usage =
                add_claude_ledger_usage(context.steers.ledger_usage, result_ledger_usage);
            return true;
        }
        self.steered_turns.remove(&context.provider_turn_id);
        false
    }

    /// A completed result while a steer is unread: Claude answers the steer as its next native
    /// turn, which echoes it. The result is held and its reply published as the final answer
    /// so far. Returns `true` when the result is held.
    pub(super) fn hold_result_for_steers(
        &mut self,
        context: &mut TurnContext,
        message: &Value,
        completed_at: i64,
        result_ledger_usage: Option<ClaudeLedgerUsage>,
    ) -> bool {
        if context.steers.pending.is_empty() || claude_echoed_prompt_uuids(message).is_empty() {
            return false;
        }
        context.steers.held_result = Some((message.clone(), result_ledger_usage));
        if let Some(answer) = context.last_reply.clone() {
            self.publish_assistant_artifacts_with(
                context,
                &answer.native_item_id,
                &answer.text,
                "completed",
                answer.started_at,
                completed_at,
                Some(answer.started_at),
                true,
            );
        }
        true
    }

    /// The steers still pending when the turn ends: settled with it. A live Claude still runs a
    /// steer queued at a completed result; a steer of an exited process stays pending, and the
    /// orchestrator sends it as the next turn.
    pub(super) fn settle_dropped_steers(
        &mut self,
        context: &mut TurnContext,
        status: RuntimeTurnState,
    ) -> Vec<PendingSteer> {
        let dropped = std::mem::take(&mut context.steers.pending);
        let current_query = self.query.as_ref().map(|query| query.id);
        for steer in &dropped {
            if status != RuntimeTurnState::Interrupted && Some(steer.query_id) != current_query {
                continue;
            }
            let steer_status = if status == RuntimeTurnState::Completed {
                SteerStatus::Completed
            } else {
                SteerStatus::Cancelled
            };
            self.emit_steer_status(context, &steer.message_id, steer_status);
        }
        dropped
    }

    /// The unread-steer notices of a stopped turn, for CLIs proven to echo prompt uuids.
    pub(super) fn emit_unread_steer_notices(
        &mut self,
        context: &mut TurnContext,
        dropped: &[PendingSteer],
        completed_at: i64,
    ) {
        for steer in dropped {
            let mode = self.query_echo_modes.get(&steer.query_id).copied();
            if !matches!(
                mode,
                Some(ClaudePromptEchoMode::Early | ClaudePromptEchoMode::ResultOnly)
            ) {
                continue;
            }
            let native_item_id = format!("unread-steer:{}", steer.uuid);
            let notice = format!(
                "Claude did not confirm reading your steer before Stop. It may not have been delivered. Resend it if needed: \"{}\"",
                steer.text
            );
            let ordinal = context.resolve_item_ordinal(&native_item_id);
            let item = json!({
                "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
                "threadId": context.thread_id,
                "runId": context.run_id,
                "nodeId": context.root_node_id,
                "providerThreadId": context.provider_thread_id,
                "providerTurnId": context.provider_turn_id,
                "nativeItemRef": native_ref(&native_item_id, "weak"),
                "parentItemId": null,
                "ordinal": ordinal,
                "type": "system_notice",
                "status": "completed",
                "title": "Steer delivery not confirmed",
                "message": notice,
                "startedAt": iso(completed_at),
                "completedAt": iso(completed_at),
                "updatedAt": iso(completed_at),
            });
            self.emit_turn_item(item);
        }
    }
}

/// `joinFallbackText`.
pub(super) fn join_fallback_text(earlier: &str, next: &str) -> String {
    if earlier.is_empty() {
        next.to_owned()
    } else if next.is_empty() {
        earlier.to_owned()
    } else {
        format!("{earlier}\n\n{next}")
    }
}
