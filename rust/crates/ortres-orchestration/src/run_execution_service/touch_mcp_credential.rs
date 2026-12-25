//! `RunExecutionService.ts` lines 2210–2358: prompts the provider, and keeps the thread's MCP
//! credential valid for as long as the run's events are consumed.

use std::sync::Arc;
use std::time::Duration;

use ortres_provider::adapter_event::OrchestrationV2ProviderFailureClass;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::agent_turns_settled::ProviderEventFiber;
use super::make_failed_terminal_event::{RootRun, RootRunIngestion};
use super::run_baseline_input::{FinalRunEventsInput, WriteIfRunCurrent};
use super::{RunExecutionCause, RunExecutionStartError, field};
use crate::provider_event_ingestor::normalize::text;

const TOUCH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Clients send Stop without a reason; server callers acting for an agent always set one, so a
/// missing reason means a person stopped the run.
pub const USER_STOP_REASON: &str = "Stopped by user";

impl RootRun {
    /// A provider turn is a sign that the session is still alive. Keep its already-issued MCP
    /// credential valid even when the agent goes a long time between browser-tool calls.
    async fn touch_mcp_credential(&self) {
        (self.services.mcp_sessions)
            .touch_active_mcp_thread(&self.identity.thread_id)
            .await;
    }

    async fn turn_input(&self) -> ProviderAdapterV2TurnInput {
        let input = &self.input;
        let profile_id = text(&input.app_thread, "agentProfileId");
        let mut app_context = (self
            .services
            .agent_profiles
            .agent_profile_model_context(profile_id))
        .await;
        let model_context = &self.services.mcp_app_model_context;
        app_context.extend(model_context.for_provider(&self.identity.thread_id).await);
        ProviderAdapterV2TurnInput {
            app_thread: input.app_thread.clone(),
            thread_id: self.identity.thread_id.clone(),
            run_id: self.identity.run_id.clone(),
            run_ordinal: self.run_ordinal(),
            native_thread_has_turns: input.native_thread_has_turns,
            provider_turn_ordinal: input.provider_turn_ordinal,
            restart_continuation_of_run_id: text(&input.run, "restartContinuationOfRunId")
                .map(str::to_owned),
            resume: None,
            attempt_id: input.attempt_id.clone(),
            root_node_id: field(&input.root_node, "id").to_owned(),
            provider_thread: input.provider_thread.clone(),
            message: input.message.clone(),
            inline_context_length: None,
            model_selection: input.model_selection.clone(),
            runtime_policy: input.runtime_policy.clone(),
            app_context: (!app_context.is_empty()).then_some(app_context),
        }
    }

    /// `startTurn`: resumes, compacts or prompts.
    async fn send_turn(&self, turn: ProviderAdapterV2TurnInput) -> Result<(), RunExecutionCause> {
        let session = &self.input.session;
        let unsupported = |cause: ProviderAdapterV2Error| {
            RunExecutionCause::from(ProviderAdapterV2Error::TurnStart {
                driver: session.driver().to_owned(),
                thread_id: self.identity.thread_id.clone(),
                provider_thread_id: self.identity.provider_thread_id.clone(),
                run_id: self.identity.run_id.clone(),
                cause: Some(Box::new(cause.to_cause())),
                refused_before_prompt: None,
            })
        };
        if self.input.resume == Some(true) {
            let resumed = session.resume_turn(ProviderAdapterV2ResumeTurnInput {
                app_thread: turn.app_thread,
                thread_id: turn.thread_id,
                run_id: turn.run_id,
                run_ordinal: turn.run_ordinal,
                native_thread_has_turns: turn.native_thread_has_turns,
                provider_turn_ordinal: turn.provider_turn_ordinal,
                restart_continuation_of_run_id: turn.restart_continuation_of_run_id,
                attempt_id: turn.attempt_id,
                root_node_id: turn.root_node_id,
                provider_thread: turn.provider_thread,
                message_id: turn.message.message_id,
                inline_context_length: turn.inline_context_length,
                model_selection: turn.model_selection,
                runtime_policy: turn.runtime_policy,
                app_context: turn.app_context,
            });
            return match resumed {
                Some(resumed) => Ok(resumed.await?),
                None => Err(unsupported(ProviderAdapterV2Error::ResumeUnsupported {
                    driver: session.driver().to_owned(),
                    provider_thread_id: self.identity.provider_thread_id.clone(),
                })),
            };
        }
        let message = &turn.message;
        let compact =
            message.attachments.is_empty() && js_trim(&message.text).to_lowercase() == "/compact";
        if !compact {
            return Ok(session.start_turn(turn).await?);
        }
        match session.compact_thread(turn) {
            Some(compacted) => Ok(compacted.await?),
            None => Err(unsupported(ProviderAdapterV2Error::CompactionUnsupported {
                driver: session.driver().to_owned(),
                provider_thread_id: self.identity.provider_thread_id.clone(),
            })),
        }
    }
}

impl RootRunIngestion {
    pub(super) async fn start_turn(
        &self,
        provider_event_fiber: ProviderEventFiber,
    ) -> Result<(), RunExecutionStartError> {
        let root = &self.root;
        root.touch_mcp_credential().await;
        let turn = root.turn_input().await;
        // Check after the context read: ingestion can settle the run while it awaits. A failed
        // ownership read fails the start below.
        let should_start = match &root.input.should_start_provider_turn {
            Some(should_start) => should_start().await,
            None => Ok(true),
        };
        let (cause, class) = match should_start {
            Ok(false) => {
                provider_event_fiber.interrupt().await;
                return Ok(());
            }
            Ok(true) => match root.send_turn(turn).await {
                Ok(()) => {
                    // Wait for acceptance so abandoned startup cannot leave a refresher on the
                    // already-detached ingestion fiber.
                    keep_mcp_credential(Arc::clone(root), provider_event_fiber.ended());
                    return Ok(());
                }
                Err(cause) => (cause, OrchestrationV2ProviderFailureClass::ProviderError),
            },
            Err(error) => (
                RunExecutionCause::from(error),
                OrchestrationV2ProviderFailureClass::Unknown,
            ),
        };
        tracing::error!(
            run_id = root.identity.run_id,
            %cause,
            "orchestration V2 provider turn start failed"
        );
        provider_event_fiber.interrupt().await;
        let (provider_thread, latest_item_ordinal, open_subagents) = {
            let state = self.state();
            (
                state.latest_provider_thread.clone(),
                state.latest_turn_item_ordinal,
                state.open_run_owned_subagents.clone(),
            )
        };
        let failure = make_provider_failure(&ProviderFailureInput {
            cause: Some(&cause.0),
            class: Some(class),
            ..ProviderFailureInput::default()
        });
        let terminal = root.make_failed_terminal_event(failure, latest_item_ordinal + 1, false);
        root.write_final_run_events(FinalRunEventsInput {
            write_if_run_current: Some(WriteIfRunCurrent {
                active_attempt_id: &root.identity.attempt_id,
                expected_status: "running",
                unless_interrupt_requested: false,
            }),
            open_run_owned_subagents: Some(&open_subagents),
            ..FinalRunEventsInput::new(&provider_thread, &terminal)
        })
        .await
        .map(|_| ())
        .map_err(|RunExecutionCause(write)| {
            let RunExecutionCause(start) = cause;
            let both: Value = json!({ "start": start, "write": write });
            root.start_error(RunExecutionCause(both))
        })
    }
}

fn keep_mcp_credential(root: Arc<RootRun>, ended: impl Future<Output = ()> + Send + 'static) {
    tokio::spawn(async move {
        let touch = async {
            loop {
                tokio::time::sleep(TOUCH_INTERVAL).await;
                root.touch_mcp_credential().await;
            }
        };
        tokio::select! {
            () = ended => {}
            () = touch => {}
        }
    });
}
