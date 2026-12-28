//! Prompt-echo gating (`handleSdkMessage`, `releaseHeldRootFrames` and `heldToolUseIds` in
//! `ClaudeAdapterV2.ts`).
//!
//! A turn that offered a prompt with a uuid waits for the CLI to echo that uuid before it trusts
//! root output: a CLI that echoes prompts early (`promptEchoMode: "early"`) can still be finishing
//! a wake or peer turn when the prompt arrives, so root frames are held until the echo (or the
//! turn's own result) shows they belong to this turn. Results that name another prompt are
//! dropped. The echo mode is learned per query from the first echo or prompt acknowledgement.

use std::collections::HashSet;

use serde_json::Value;

use super::{ClaudeSessionHost, ClaudeSessionRuntime, number_field, str_field};
use crate::adapter_event::OrchestrationV2ProviderFailureClass;
use crate::claude_result::{
    ClaudePromptEchoMode, claude_echoed_prompt_uuids, claude_frame_tool_use_ids,
    claude_prompt_lifecycle, is_claude_prompt_echo_gated_frame, is_claude_result_for_other_turn,
    is_claude_task_notification_origin_result,
};
use crate::claude_tool_result::{
    claude_tool_use_blocks_from_assistant_message, parent_tool_use_id_from_sdk_message,
};
use crate::claude_turn_usage::{ClaudeLedgerUsage, RuntimeTurnState};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

/// The failure of a prompt the CLI acknowledged and completed without starting a turn for it.
pub const CLAUDE_PROMPT_COMPLETED_WITHOUT_TURN_MESSAGE: &str =
    "Claude acknowledged the message but never started a turn for it.";

/// The prompt-echo state of one turn (`promptUuid`, `promptEcho`, `promptStarted`,
/// `gatedFramesBeforeEcho` and `heldRootFrames` of `ActiveClaudeTurnContext`).
#[derive(Debug, Clone, Default)]
pub(super) struct PromptEcho {
    /// The uuid the turn's prompt was offered with; `None` gates nothing.
    pub(super) prompt_uuid: Option<String>,
    /// `promptEcho === "confirmed"`.
    pub(super) confirmed: bool,
    pub(super) started: bool,
    pub(super) gated_frames_before_echo: u64,
    pub(super) held_root_frames: Vec<Value>,
}

impl PromptEcho {
    pub(super) fn new(prompt_uuid: Option<String>, confirmed: bool) -> Self {
        Self {
            prompt_uuid,
            confirmed,
            ..Self::default()
        }
    }

    /// `heldToolUseIds`: the tool uses of held root assistant frames.
    pub(super) fn held_tool_use_ids(&self) -> HashSet<String> {
        self.held_root_frames
            .iter()
            .filter(|frame| parent_tool_use_id_from_sdk_message(frame).is_none())
            .flat_map(claude_tool_use_blocks_from_assistant_message)
            .filter_map(|tool_use| str_field(&tool_use, "id").map(str::to_owned))
            .collect()
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// Whether the active turn holds root frames for its prompt echo (`heldForEcho`).
    pub(super) fn holds_frames_for_echo(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|context| !context.echo.held_root_frames.is_empty())
    }

    /// `releaseHeldRootFrames`: the echo is confirmed and the held frames are handled in order.
    pub(super) fn release_held_root_frames(&mut self) {
        let Some(context) = self.active.as_mut() else {
            return;
        };
        context.echo.confirmed = true;
        let held = std::mem::take(&mut context.echo.held_root_frames);
        if self.query.is_none() {
            return;
        }
        for message in &held {
            self.handle_routed(message, false, None);
        }
    }

    /// `handleSdkMessage`'s prompt-echo gate, in front of `handleSdkMessageFrame`.
    pub(super) fn handle_gated_message(
        &mut self,
        message: &Value,
        reports_new_context_window: bool,
        result_ledger_usage: Option<ClaudeLedgerUsage>,
    ) {
        let Some(mode) = self.query.as_ref().map(|query| query.prompt_echo_mode) else {
            return;
        };
        // The API answering again is recovery; judged here, in arrival order, since held
        // frames are handled later.
        if str_field(message, "type") == Some("stream_event")
            && message
                .get("event")
                .and_then(|event| str_field(event, "type"))
                == Some("message_start")
            && let Some(mut context) = self.active.take()
        {
            self.complete_provider_retry(&mut context);
            self.active = Some(context);
        }
        if self
            .active
            .as_ref()
            .is_some_and(|context| !context.steers.pending.is_empty())
        {
            self.mark_steers_accepted(message);
        }
        if let Some(context) = self.active.as_mut()
            && context.echo.prompt_uuid.is_none()
            && crate::claude_background_tasks::is_claude_root_turn_frame(message)
        {
            context.native_wake_started = true;
        }
        let gate = self.active.as_ref().and_then(|context| {
            if context.echo.confirmed {
                None
            } else {
                context.echo.prompt_uuid.clone()
            }
        });
        let Some(prompt_uuid) = gate else {
            self.handle_routed(message, reports_new_context_window, result_ledger_usage);
            return;
        };
        let message_type = str_field(message, "type");
        if claude_echoed_prompt_uuids(message).contains(&prompt_uuid) {
            if matches!(
                mode,
                ClaudePromptEchoMode::Unknown | ClaudePromptEchoMode::Acknowledged
            ) {
                let gated_before = self
                    .active
                    .as_ref()
                    .map_or(0, |context| context.echo.gated_frames_before_echo);
                self.set_prompt_echo_mode(if message_type != Some("result") && gated_before == 0 {
                    ClaudePromptEchoMode::Early
                } else {
                    ClaudePromptEchoMode::ResultOnly
                });
            }
            self.release_held_root_frames();
            self.handle_routed(message, reports_new_context_window, result_ledger_usage);
            return;
        }
        if let Some(lifecycle) = claude_prompt_lifecycle(message)
            && lifecycle.uuid == prompt_uuid
        {
            if mode == ClaudePromptEchoMode::Unknown {
                self.set_prompt_echo_mode(ClaudePromptEchoMode::Acknowledged);
            }
            let Some(context) = self.active.as_mut() else {
                return;
            };
            if lifecycle.state == "started" {
                context.echo.started = true;
            }
            // Previously recorded prompt uuids complete without starting a turn.
            if lifecycle.state == "completed" && !context.echo.started {
                let completed_at = self.now();
                let failure = make_provider_failure(&ProviderFailureInput {
                    cause: None,
                    message: Some(CLAUDE_PROMPT_COMPLETED_WITHOUT_TURN_MESSAGE),
                    code: None,
                    class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                    retryable: None,
                    reset_at: None,
                });
                self.finalize_active_turn(
                    RuntimeTurnState::Failed,
                    completed_at,
                    Some(failure),
                    None,
                );
                return;
            }
        }
        let mode = self
            .query
            .as_ref()
            .map_or(mode, |query| query.prompt_echo_mode);
        let Some(context) = self.active.as_mut() else {
            self.handle_routed(message, reports_new_context_window, result_ledger_usage);
            return;
        };
        if !is_claude_prompt_echo_gated_frame(message) {
            if !context.echo.held_root_frames.is_empty() {
                let held = context.echo.held_tool_use_ids();
                if claude_frame_tool_use_ids(message)
                    .iter()
                    .any(|id| held.contains(id))
                {
                    context.echo.held_root_frames.push(message.clone());
                    return;
                }
            }
            self.handle_routed(message, reports_new_context_window, result_ledger_usage);
            return;
        }
        context.echo.gated_frames_before_echo += 1;
        if message_type == Some("result")
            && is_claude_result_for_other_turn(message, &prompt_uuid, &context.steers.uuids, mode)
        {
            let held = std::mem::take(&mut context.echo.held_root_frames);
            context.echo.gated_frames_before_echo = 0;
            if number_field(message, "num_turns") == Some(0.0) {
                // `claude-result-for-other-turn-dropped`: the frames stay held.
                context.echo.held_root_frames = held;
                return;
            }
            if mode == ClaudePromptEchoMode::Early {
                // `claude-wake-turn-before-prompt`: a wake ran before the prompt.
                let native_thread_id = context.native_thread_id.clone();
                self.wakes.possible_scheduled_start = false;
                for frame in held.iter().chain(std::iter::once(message)) {
                    self.buffer_wake_message(&native_thread_id, frame);
                }
                return;
            }
            // Foreign output already streamed; only the prompt's own echoing result settles the
            // turn.
            if is_claude_task_notification_origin_result(message) {
                let native_thread_id = context.native_thread_id.clone();
                self.background.take_wake_reports(&native_thread_id);
            }
            return;
        }
        if mode != ClaudePromptEchoMode::Early {
            self.handle_routed(message, reports_new_context_window, result_ledger_usage);
            return;
        }
        if message_type != Some("result") {
            context.echo.held_root_frames.push(message.clone());
            return;
        }
        self.release_held_root_frames();
        self.handle_routed(message, reports_new_context_window, result_ledger_usage);
    }

    fn set_prompt_echo_mode(&mut self, mode: ClaudePromptEchoMode) {
        if let Some(query) = self.query.as_mut() {
            query.prompt_echo_mode = mode;
            self.query_echo_modes.insert(query.id, mode);
        }
    }
}
