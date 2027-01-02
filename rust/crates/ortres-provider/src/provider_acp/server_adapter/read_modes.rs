#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` `readModes` to `noteAgentUpdate`: session
//! marks, admission of agent requests, native response acknowledgements and background task ids.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use serde_json::Value;
use tokio::task::JoinHandle;

use super::acp_negotiated_flag::AcpNativeResponseLifecycleEvent;
use super::acp_session::{AcpNativeResponseAcknowledgement, AcpSession};
use super::acp_session_scope::lock;
use super::node_status::{
    AcpDeferred, AcpOrderedMap, AcpProjectedToolStatus, AcpRuntimeTeardownState, AcpTurnRef,
    tool_status,
};
use super::{ACP_PROMPT_ACTIVITY_UPDATES, AcpBackgroundTaskStatus};
use crate::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::server_acp_session_router::AcpError;
use crate::server_notification::BackgroundWorkReport;
use crate::server_session_config::ACP_SESSION_MODE_OPTION_ID;

const ENDED_DETACHED_BACKGROUND_COMMAND_LIMIT: usize = 16;
const ENDED_BACKGROUND_TASK_ID_LIMIT: usize = 128;
const NATIVE_RESPONSE_ACKNOWLEDGEMENT_TIMEOUT: Duration = Duration::from_secs(2);

/// A native response to wait for: its transport request id, when known, and its acknowledgement.
pub type AcpAwaitedAcknowledgement = (Option<String>, AcpDeferred<Result<(), AcpError>>);

fn session_update_kind(notification: &Value) -> &str {
    notification
        .pointer("/update/sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn session_id_of(notification: &Value) -> &str {
    notification
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

impl AcpSession {
    /// `readModes`; `None` before a runtime exists.
    pub async fn read_modes(&self) -> Option<AcpOrderedMap<String>> {
        let runtime = self.runtime()?;
        let mut modes = AcpOrderedMap::default();
        for option in runtime.get_config_options().await {
            let category = option.get("category").and_then(Value::as_str);
            if option.get("type").and_then(Value::as_str) == Some("select")
                && matches!(category, Some("mode" | "collaboration_mode"))
                && let (Some(id), Some(current)) = (
                    option.get("id").and_then(Value::as_str),
                    option.get("currentValue").and_then(Value::as_str),
                )
            {
                modes.insert(id.to_owned(), current.to_owned());
            }
        }
        if let Some(state) = runtime.get_mode_state().await
            && !modes.contains_key(ACP_SESSION_MODE_OPTION_ID)
        {
            modes.insert(ACP_SESSION_MODE_OPTION_ID.to_owned(), state.current_mode_id);
        }
        Some(modes)
    }

    /// `markSessionCompacted`. The next prompt in a compacted session resends T3's instructions
    /// and runtime notes; ACP may patch a completed compaction again, so each id marks once.
    pub fn mark_session_compacted(&self, session_id: &str, compaction_id: Option<&str>) {
        let marker = self.next_token();
        let turn = self.with_state(|state| {
            if let Some(compaction_id) = compaction_id
                && !state
                    .completed_compaction_ids
                    .insert(format!("{session_id}\0{compaction_id}"))
            {
                return None;
            }
            state
                .compaction_markers
                .insert(session_id.to_owned(), marker);
            state.delivered_app_context.remove(session_id);
            if let Some(metadata) = state.native_metadata_by_session_id.get_mut(session_id)
                && let Some(metadata) = metadata.as_object_mut()
            {
                metadata.remove("deliveredInstructions");
            }
            state.active_turn.clone()
        });
        if let Some(turn) = turn {
            let mut turn = lock(&turn);
            if turn.native_thread_id == session_id {
                turn.app_context_offered = None;
                turn.app_context_committed_sequence.clear();
                if let Some(metadata) = turn.native_metadata.as_mut()
                    && let Some(metadata) = metadata.as_object_mut()
                {
                    metadata.remove("deliveredInstructions");
                }
            }
        }
    }

    /// `compactsContext`.
    pub fn compacts_context(&self) -> bool {
        let flavor = self.flavor();
        flavor.supports_compaction
            || flavor.compact_session.is_some()
            || flavor.compact_via_advertised_command
    }

    /// `allocateRuntimeCallbackGeneration`.
    pub fn allocate_runtime_callback_generation(&self) -> u64 {
        self.with_state(|state| {
            state.runtime_callback_generation_counter += 1;
            state.runtime_callback_generation_counter
        })
    }

    /// `advanceRuntimeCallbackGeneration`.
    pub fn advance_runtime_callback_generation(&self) -> u64 {
        self.with_state(|state| {
            state.runtime_callback_generation_counter += 1;
            state.runtime_callback_generation = state.runtime_callback_generation_counter;
            state.runtime_callback_generation
        })
    }

    /// `emitNativeResponseLifecycle`.
    pub async fn emit_native_response_lifecycle(
        &self,
        event_type: &'static str,
        generation: Option<u64>,
        request_id: Option<&str>,
    ) {
        if let Some(hook) = self
            .options
            .test_hooks
            .as_ref()
            .and_then(|hooks| hooks.on_native_response_lifecycle.as_ref())
        {
            hook(AcpNativeResponseLifecycleEvent {
                generation,
                request_id: request_id.map(str::to_owned),
                event_type,
            })
            .await;
        }
    }

    /// `awaitRuntimeTeardown`.
    pub async fn await_runtime_teardown(&self) -> Result<(), ProviderAdapterV2Error> {
        match self.with_state(|state| state.runtime_teardown_state.clone()) {
            AcpRuntimeTeardownState::Idle => Ok(()),
            AcpRuntimeTeardownState::InProgress { completed } => completed.wait().await,
            AcpRuntimeTeardownState::Failed { error } => Err(error),
        }
    }

    /// `runRuntimeCallbackAtGeneration`: `None` when the runtime of `generation` is being torn
    /// down or was replaced. `effect` must not take `runtime_callback_permit`.
    pub async fn run_runtime_callback_at_generation<F: Future>(
        &self,
        generation: u64,
        effect: F,
    ) -> Option<F::Output> {
        let _permit = self.runtime_callback_permit.take().await;
        let admitted = self.with_state(|state| {
            matches!(state.runtime_teardown_state, AcpRuntimeTeardownState::Idle)
                && state.runtime_callback_generation == generation
        });
        if !admitted {
            return None;
        }
        Some(effect.await)
    }

    /// `registerNativeResponseAcknowledgement`.
    pub async fn register_native_response_acknowledgement(
        &self,
        generation: u64,
        transport_request_id: &str,
        acknowledgement: AcpDeferred<Result<(), AcpError>>,
    ) {
        let entry = AcpNativeResponseAcknowledgement {
            acknowledgement: acknowledgement.clone(),
            generation,
        };
        self.with_state(|state| {
            state
                .native_response_acknowledgements
                .insert(transport_request_id.to_owned(), entry);
        });
        self.emit_native_response_lifecycle(
            "registered",
            Some(generation),
            Some(transport_request_id),
        )
        .await;
        if acknowledgement.is_done() {
            self.remove_settled_acknowledgement(transport_request_id);
        }
    }

    /// TypeScript removes an entry only when it still holds the acknowledgement that just
    /// settled. A replacement registered under the same id has not settled, so it stays.
    fn remove_settled_acknowledgement(&self, transport_request_id: &str) {
        self.with_state(|state| {
            let entries = &mut state.native_response_acknowledgements;
            if entries
                .get(transport_request_id)
                .is_some_and(|entry| entry.acknowledgement.is_done())
            {
                entries.remove(transport_request_id);
            }
        });
    }

    /// `acknowledgeNativeResponse`.
    pub async fn acknowledge_native_response(
        &self,
        generation: u64,
        transport_request_id: &str,
    ) -> Result<(), AcpError> {
        if self
            .run_runtime_callback_at_generation(generation, std::future::ready(()))
            .await
            .is_some()
        {
            return Ok(());
        }
        self.emit_native_response_lifecycle(
            "admission_rejected",
            Some(generation),
            Some(transport_request_id),
        )
        .await;
        Err(AcpError::transport(
            "The ACP runtime closed before its response could be admitted",
            "Native response registration rejected during teardown",
        ))
    }

    /// `Effect.forkDetach` of `effect`, interruptible, with `exited` reported in `ensuring`.
    fn fork_detached_waiter(
        self: &Arc<Self>,
        effect: BoxFuture<'static, ()>,
        exited: &'static str,
    ) -> (AcpDeferred, JoinHandle<()>) {
        let interrupt = AcpDeferred::new();
        let (session, interrupted) = (Arc::clone(self), interrupt.clone());
        let fiber = tokio::spawn(async move {
            tokio::select! {
                () = interrupted.wait() => {}
                () = effect => {}
            }
            session
                .emit_native_response_lifecycle(exited, None, None)
                .await;
        });
        (interrupt, fiber)
    }

    /// `awaitNativeResponseAcknowledgements`: `false` when they took over two seconds; the
    /// acknowledgements then fail.
    pub async fn await_native_response_acknowledgements(
        self: &Arc<Self>,
        acknowledgements: Vec<AcpAwaitedAcknowledgement>,
    ) -> bool {
        if acknowledgements.is_empty() {
            return true;
        }
        let settled = AcpDeferred::<bool>::new();
        self.emit_native_response_lifecycle("watcher_started", None, None)
            .await;
        let watched: Vec<_> = acknowledgements
            .iter()
            .map(|(_, acknowledgement)| acknowledgement.clone())
            .collect();
        let completed = settled.clone();
        let (interrupt_watcher, watcher) = self.fork_detached_waiter(
            Box::pin(async move {
                join_all(watched.iter().map(AcpDeferred::wait)).await;
                completed.succeed(true);
            }),
            "watcher_exited",
        );
        self.emit_native_response_lifecycle("timer_started", None, None)
            .await;
        let completed = settled.clone();
        let sleep = self.host.sleep(NATIVE_RESPONSE_ACKNOWLEDGEMENT_TIMEOUT);
        let (interrupt_timer, timer) = self.fork_detached_waiter(
            Box::pin(async move {
                sleep.await;
                completed.succeed(false);
            }),
            "timer_exited",
        );
        let settled = settled.wait().await;
        for (interrupt, fiber) in [(interrupt_watcher, watcher), (interrupt_timer, timer)] {
            interrupt.succeed(());
            // The fiber neither panics nor is aborted.
            let _ = fiber.await;
        }
        if settled {
            return true;
        }

        let error = AcpError::transport(
            "Timed out waiting for an admitted ACP response to reach the transport queue",
            "Native response acknowledgement timed out",
        );
        // Settling first tells this wait's entries from a replacement under the same id.
        for (request_id, acknowledgement) in &acknowledgements {
            acknowledgement.succeed(Err(error.clone()));
            if let Some(request_id) = request_id {
                self.remove_settled_acknowledgement(request_id);
            }
        }
        for event_type in ["removed", "failed"] {
            for (request_id, _) in &acknowledgements {
                self.emit_native_response_lifecycle(event_type, None, request_id.as_deref())
                    .await;
            }
        }
        false
    }

    /// `awaitAdmittedNativeResponses`.
    pub async fn await_admitted_native_responses(self: &Arc<Self>) -> bool {
        let admitted = self.with_state(|state| {
            state
                .native_response_acknowledgements
                .iter()
                .map(|(request_id, entry)| {
                    (Some(request_id.to_owned()), entry.acknowledgement.clone())
                })
                .collect()
        });
        self.await_native_response_acknowledgements(admitted).await
    }

    /// `quarantineNativeTransportAtGeneration`.
    pub fn quarantine_native_transport_at_generation(&self, generation: u64) {
        let error = AcpError::transport(
            "The ACP runtime was replaced before its response reached the transport queue",
            "ACP runtime transport was quarantined during teardown",
        );
        let quarantined = self.with_state(|state| {
            let entries = std::mem::take(&mut state.native_response_acknowledgements);
            let mut quarantined = Vec::new();
            for (request_id, entry) in entries.iter() {
                if entry.generation == generation {
                    quarantined.push(entry.acknowledgement.clone());
                } else {
                    state
                        .native_response_acknowledgements
                        .insert(request_id.to_owned(), entry.clone());
                }
            }
            quarantined
        });
        for acknowledgement in quarantined {
            acknowledgement.succeed(Err(error.clone()));
        }
    }

    /// `closeNativeTransport`: `true` when responses were still outstanding. Takes
    /// `runtime_callback_permit`.
    pub async fn close_native_transport(&self) -> bool {
        let _permit = self.runtime_callback_permit.take().await;
        self.advance_runtime_callback_generation();
        let acknowledgements =
            self.with_state(|state| std::mem::take(&mut state.native_response_acknowledgements));
        let error = AcpError::transport(
            "The ACP session closed before its admitted response reached the transport",
            "ACP session transport closed",
        );
        for (request_id, entry) in acknowledgements.iter() {
            entry.acknowledgement.succeed(Err(error.clone()));
            for event_type in ["removed", "failed"] {
                self.emit_native_response_lifecycle(
                    event_type,
                    Some(entry.generation),
                    Some(request_id),
                )
                .await;
            }
        }
        !acknowledgements.is_empty()
    }

    /// `recordWakeReport`: a turn whose prompt still runs reports the work itself.
    pub fn record_wake_report(&self, key: &str, report: BackgroundWorkReport) {
        self.with_state(|state| {
            let prompting = state.active_turn.as_ref().is_some_and(|turn| {
                let turn = lock(turn);
                !turn.prompt_settled && !turn.finalized
            });
            if !prompting {
                state.wake_reports.reports.insert(key.to_owned(), report);
            }
        });
    }

    /// `detachedBackgroundCommandTurn`.
    pub fn detached_background_command_turn(&self, task_id: &str) -> Option<AcpTurnRef> {
        self.with_state(|state| state.detached_background_commands.get(task_id).cloned())
    }

    /// `backgroundCommandTurn`: the turn a background task's terminal belongs to, its detached
    /// turn or else the live one.
    pub fn background_command_turn(&self, task_id: &str) -> Option<AcpTurnRef> {
        self.with_state(|state| {
            state
                .detached_background_commands
                .get(task_id)
                .or_else(|| {
                    state
                        .active_turn
                        .as_ref()
                        .filter(|turn| !lock(turn).finalized)
                })
                .cloned()
        })
    }

    /// `detachBackgroundCommands`. Ended commands stay, bounded, so a later authoritative
    /// terminal still corrects the row on its run.
    pub fn detach_background_commands(&self, context: &AcpTurnRef) {
        self.with_state(|state| {
            let commands = &mut state.detached_background_commands;
            for task_id in lock(context).background_commands.keys() {
                commands.insert(task_id.to_owned(), Arc::clone(context));
            }
            let ended: Vec<String> = commands
                .iter()
                .filter(|(task_id, turn)| {
                    let turn = lock(turn);
                    let status = turn
                        .tool_call_ids_by_background_task_id
                        .get(*task_id)
                        .and_then(|tool_call_id| turn.tool_state.tools.get(tool_call_id))
                        .map_or(AcpProjectedToolStatus::Completed, |tool| {
                            tool_status(tool.call.status)
                        });
                    !matches!(
                        status,
                        AcpProjectedToolStatus::Pending | AcpProjectedToolStatus::Running
                    )
                })
                .map(|(task_id, _)| task_id.to_owned())
                .collect();
            let dropped = ended
                .len()
                .saturating_sub(ENDED_DETACHED_BACKGROUND_COMMAND_LIMIT);
            for task_id in &ended[..dropped] {
                commands.remove(task_id);
            }
        });
    }

    /// `setBackgroundTaskRunning`. A late update must not revive an ended task.
    pub fn set_background_task_running(&self, task_id: &str, running: bool) {
        self.with_state(|state| {
            if !running {
                state.running_background_task_ids.remove(task_id);
            } else if !state.ended_background_task_ids.contains_key(task_id) {
                state.running_background_task_ids.insert(task_id.to_owned());
            }
        });
    }

    /// `markBackgroundTaskEnded`.
    pub fn mark_background_task_ended(&self, task_id: &str) {
        self.with_state(|state| {
            let ended = &mut state.ended_background_task_ids;
            ended.insert(task_id.to_owned(), ());
            while ended.len() > ENDED_BACKGROUND_TASK_ID_LIMIT {
                let Some(oldest) = ended.keys().next().map(str::to_owned) else {
                    break;
                };
                ended.remove(&oldest);
            }
            state.running_background_task_ids.remove(task_id);
        });
    }

    /// `applyBackgroundTaskMutationRunning`.
    pub fn apply_background_task_mutation_running(
        &self,
        task_id: &str,
        status: AcpBackgroundTaskStatus,
    ) {
        match status {
            AcpBackgroundTaskStatus::Running => self.set_background_task_running(task_id, true),
            AcpBackgroundTaskStatus::Completed | AcpBackgroundTaskStatus::Failed => {
                self.mark_background_task_ended(task_id);
            }
        }
    }

    /// `trackRunningBackgroundTools`.
    pub fn track_running_background_tools(&self, notification: &Value) {
        let flavor = self.flavor();
        let Some(extract_background_task_id) = &flavor.extract_background_task_id else {
            return;
        };
        for event in parse_session_update_event(notification).events {
            let AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } = event else {
                continue;
            };
            let tool_call = match &flavor.normalize_tool_call {
                Some(normalize) => normalize(&tool_call),
                None => tool_call,
            };
            if let Some(task_id) = extract_background_task_id(&tool_call) {
                self.set_background_task_running(
                    &task_id,
                    matches!(
                        tool_status(tool_call.status),
                        AcpProjectedToolStatus::Pending | AcpProjectedToolStatus::Running
                    ),
                );
            }
        }
    }

    /// `promptInactivityTimeoutMillis`.
    pub fn prompt_inactivity_timeout_millis(&self) -> Option<i64> {
        self.flavor()
            .prompt_inactivity_timeout
            .map(|timeout| i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX))
    }

    /// The active turn when `notification` is prompt output of its session or a subagent's.
    fn turn_with_prompt_activity(&self, notification: &Value) -> Option<AcpTurnRef> {
        if !ACP_PROMPT_ACTIVITY_UPDATES.contains(&session_update_kind(notification)) {
            return None;
        }
        let turn = self.active_turn()?;
        let session_id = session_id_of(notification);
        let belongs = {
            let turn = lock(&turn);
            turn.native_thread_id == session_id
                || turn.subagents_by_session_id.contains_key(session_id)
        };
        belongs.then_some(turn)
    }

    /// `notePromptProgress`.
    pub fn note_prompt_progress(&self, notification: Option<&Value>) {
        let flavor = self.flavor();
        if flavor.prompt_inactivity_timeout.is_none() && flavor.post_settle_command_hold.is_none() {
            return;
        }
        let turn = match notification {
            Some(notification) => self.turn_with_prompt_activity(notification),
            None => self.active_turn(),
        };
        if let Some(turn) = turn {
            lock(&turn).last_progress_at = self.host.now_ms();
        }
    }

    /// `noteAgentUpdate`.
    pub fn note_agent_update(&self, notification: &Value) {
        if let Some(turn) = self.turn_with_prompt_activity(notification) {
            lock(&turn).last_agent_update_at = Some(self.host.now_ms());
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::acp_completed_turn_should_terminalize_tool::AcpSubagentRef;
    use super::super::acp_negotiated_flag::AcpAdapterV2TestHooks;
    use super::super::acp_session_test_support::{RecordingRuntime, TestSession, turn};
    use super::super::node_status::AcpTurnTool;
    use super::*;
    use crate::acp_session_config::AcpSessionModeState;
    use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
    use crate::server_notification::NotificationOutcome;

    type Lifecycle = Arc<Mutex<Vec<(&'static str, Option<u64>, Option<String>)>>>;

    async fn with_lifecycle() -> (TestSession, Lifecycle) {
        let log = Lifecycle::default();
        let events = Arc::clone(&log);
        let test = TestSession::open_with(
            |_| {},
            |input| {
                input.options.test_hooks = Some(AcpAdapterV2TestHooks {
                    on_native_response_lifecycle: Some(Arc::new(move |event| {
                        lock(&events).push((event.event_type, event.generation, event.request_id));
                        Box::pin(std::future::ready(()))
                    })),
                    ..AcpAdapterV2TestHooks::default()
                });
            },
        )
        .await;
        (test, log)
    }

    fn types(log: &Lifecycle) -> Vec<&'static str> {
        lock(log).iter().map(|(event, ..)| *event).collect()
    }

    fn message_of(acknowledgement: &AcpDeferred<Result<(), AcpError>>) -> (String, String) {
        let error = acknowledgement.poll().unwrap().unwrap_err();
        assert_eq!(error.tag(), "AcpTransportError");
        (error.error_message, error.cause.unwrap())
    }

    fn update(session_id: &str, kind: &str) -> Value {
        json!({ "sessionId": session_id, "update": { "sessionUpdate": kind } })
    }

    #[tokio::test]
    async fn reads_mode_options_and_adds_the_session_mode() {
        let test = TestSession::open(|_| {}).await;
        assert_eq!(test.session.read_modes().await, None);
        let runtime = Arc::new(RecordingRuntime::default());
        test.session
            .with_state(|state| state.runtime = Some(runtime.clone()));
        let options = |id: &str| {
            vec![
                json!({"type": "select", "category": "mode", "id": id, "currentValue": "plan"}),
                json!({"type": "select", "category": "collaboration_mode", "id": "c", "currentValue": "x"}),
                json!({"type": "select", "category": "model", "id": "m", "currentValue": "y"}),
                json!({"type": "boolean", "category": "mode", "id": "b", "currentValue": true}),
            ]
        };
        let mode = || {
            Some(AcpSessionModeState {
                current_mode_id: "ask".to_owned(),
                available_modes: vec![],
            })
        };
        let read = async |id: &str, mode: Option<AcpSessionModeState>| {
            runtime.calls.queue("get_config_options", options(id));
            runtime.calls.queue("get_mode_state", mode);
            let modes = test.session.read_modes().await.unwrap();
            modes
                .iter()
                .map(|(id, value)| format!("{id}={value}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            read("o", mode()).await,
            ["o=plan", "c=x", "_t3/session-mode=ask"]
        );
        assert_eq!(read("o", None).await, ["o=plan", "c=x"]);
        assert_eq!(
            read(ACP_SESSION_MODE_OPTION_ID, mode()).await,
            ["_t3/session-mode=plan", "c=x"]
        );
    }

    #[tokio::test]
    async fn marks_a_compacted_session_once_per_compaction() {
        let test = TestSession::open(|_| {}).await;
        let session = &test.session;
        let active = turn();
        let offer = |turn: &AcpTurnRef| {
            let mut turn = lock(turn);
            turn.app_context_offered = Some(Arc::new(HashMap::new()));
            turn.app_context_committed_sequence
                .insert("key".to_owned(), 1);
        };
        let offered = |turn: &AcpTurnRef| {
            let turn = lock(turn);
            (
                turn.app_context_offered.is_some(),
                turn.app_context_committed_sequence.len(),
            )
        };
        let marker =
            |id: &str| session.with_state(|state| state.compaction_markers.get(id).copied());
        offer(&active);
        session.with_state(|state| {
            state.active_turn = Some(Arc::clone(&active));
            state
                .delivered_app_context
                .insert("root".to_owned(), HashMap::new());
        });
        session.mark_session_compacted("other", Some("1"));
        assert_eq!(offered(&active), (true, 1));

        session.mark_session_compacted("root", Some("1"));
        let first = marker("root");
        assert!(first.is_some());
        assert_eq!(offered(&active), (false, 0));
        assert!(session.with_state(|state| state.delivered_app_context.is_empty()));

        offer(&active);
        session.mark_session_compacted("root", Some("1"));
        assert_eq!((marker("root"), offered(&active)), (first, (true, 1)));

        session.mark_session_compacted("root", None);
        assert_ne!(marker("root"), first);
        assert_eq!(offered(&active), (false, 0));
    }

    #[tokio::test]
    async fn compacts_context_when_the_flavor_can() {
        assert!(!TestSession::open(|_| {}).await.session.compacts_context());
        let supported = TestSession::open(|flavor| flavor.supports_compaction = true).await;
        assert!(supported.session.compacts_context());
        let command =
            TestSession::open(|flavor| flavor.compact_via_advertised_command = true).await;
        assert!(command.session.compacts_context());
    }

    #[tokio::test]
    async fn admits_callbacks_only_for_the_live_generation() {
        let test = TestSession::open(|_| {}).await;
        let session = &test.session;
        assert_eq!(session.advance_runtime_callback_generation(), 1);
        assert_eq!(session.allocate_runtime_callback_generation(), 2);
        let run = |generation| {
            session.run_runtime_callback_at_generation(generation, std::future::ready(7))
        };
        assert_eq!((run(1).await, run(2).await), (Some(7), None));
        assert!(session.await_runtime_teardown().await.is_ok());

        let completed = AcpDeferred::new();
        session.with_state(|state| {
            state.runtime_teardown_state = AcpRuntimeTeardownState::InProgress {
                completed: completed.clone(),
            };
        });
        assert_eq!(run(1).await, None);
        completed.succeed(Ok(()));
        assert!(session.await_runtime_teardown().await.is_ok());

        session.with_state(|state| {
            state.runtime_teardown_state = AcpRuntimeTeardownState::Failed {
                error: ProviderAdapterV2Error::Protocol {
                    driver: "test".to_owned(),
                    detail: "stuck".to_owned(),
                    reason: None,
                    payload: None,
                    cause: None,
                },
            };
        });
        assert!(session.await_runtime_teardown().await.is_err());
    }

    #[tokio::test]
    async fn registers_a_response_unless_it_already_settled() {
        let (test, log) = with_lifecycle().await;
        let open = || {
            test.session
                .with_state(|state| state.native_response_acknowledgements.len())
        };
        test.session
            .register_native_response_acknowledgement(3, "a", AcpDeferred::new())
            .await;
        let settled = AcpDeferred::new();
        settled.succeed(Ok(()));
        test.session
            .register_native_response_acknowledgement(3, "b", settled)
            .await;
        assert_eq!(open(), 1);
        assert_eq!(
            *lock(&log),
            [
                ("registered", Some(3), Some("a".to_owned())),
                ("registered", Some(3), Some("b".to_owned())),
            ]
        );
    }

    #[tokio::test]
    async fn rejects_a_response_of_an_old_generation() {
        let (test, log) = with_lifecycle().await;
        assert!(
            test.session
                .acknowledge_native_response(0, "a")
                .await
                .is_ok()
        );
        let error = test
            .session
            .acknowledge_native_response(4, "a")
            .await
            .unwrap_err();
        assert_eq!(
            error.error_message,
            "ACP transport operation failed: The ACP runtime closed before its response could be admitted."
        );
        assert_eq!(
            error.cause.as_deref(),
            Some("Native response registration rejected during teardown")
        );
        assert_eq!(
            *lock(&log),
            [("admission_rejected", Some(4), Some("a".to_owned()))]
        );
    }

    #[tokio::test]
    async fn waits_until_the_admitted_responses_settle() {
        let (test, log) = with_lifecycle().await;
        assert!(test.session.await_admitted_native_responses().await);
        assert!(lock(&log).is_empty());
        let acknowledgement = AcpDeferred::new();
        let waiting = tokio::spawn({
            let (session, pending) = (Arc::clone(&test.session), acknowledgement.clone());
            async move {
                session
                    .await_native_response_acknowledgements(vec![(None, pending)])
                    .await
            }
        });
        test.settle().await;
        assert!(!waiting.is_finished());
        acknowledgement.succeed(Ok(()));
        assert!(waiting.await.unwrap());
        assert_eq!(
            types(&log),
            [
                "watcher_started",
                "timer_started",
                "watcher_exited",
                "timer_exited"
            ]
        );
        assert_eq!(*lock(&test.host.sleeps), [Duration::from_secs(2)]);
    }

    #[tokio::test]
    async fn fails_responses_that_never_settle() {
        let (test, log) = with_lifecycle().await;
        let (named, unnamed) = (AcpDeferred::new(), AcpDeferred::new());
        test.session
            .register_native_response_acknowledgement(1, "a", named.clone())
            .await;
        test.session
            .register_native_response_acknowledgement(1, "other", AcpDeferred::new())
            .await;
        lock(&log).clear();
        let waiting = tokio::spawn({
            let session = Arc::clone(&test.session);
            let entries = vec![
                (Some("a".to_owned()), named.clone()),
                (None, unnamed.clone()),
            ];
            async move {
                session
                    .await_native_response_acknowledgements(entries)
                    .await
            }
        });
        test.settle().await;
        test.host.advance(Duration::from_secs(2));
        assert!(!waiting.await.unwrap());
        for acknowledgement in [&named, &unnamed] {
            assert_eq!(
                message_of(acknowledgement),
                (
                    "ACP transport operation failed: Timed out waiting for an admitted ACP response to reach the transport queue.".to_owned(),
                    "Native response acknowledgement timed out".to_owned()
                )
            );
        }
        let left: Vec<String> = test.session.with_state(|state| {
            state
                .native_response_acknowledgements
                .keys()
                .map(str::to_owned)
                .collect()
        });
        assert_eq!(left, ["other"]);
        assert_eq!(
            lock(&log)[4..],
            [
                ("removed", None, Some("a".to_owned())),
                ("removed", None, None),
                ("failed", None, Some("a".to_owned())),
                ("failed", None, None),
            ]
        );
    }

    #[tokio::test]
    async fn quarantines_one_generation_and_closes_the_rest() {
        let (test, log) = with_lifecycle().await;
        let (old, new) = (AcpDeferred::new(), AcpDeferred::new());
        for (generation, id, acknowledgement) in [(1, "a", &old), (2, "b", &new)] {
            test.session
                .register_native_response_acknowledgement(generation, id, acknowledgement.clone())
                .await;
        }
        test.session.quarantine_native_transport_at_generation(1);
        assert_eq!(
            message_of(&old),
            (
                "ACP transport operation failed: The ACP runtime was replaced before its response reached the transport queue.".to_owned(),
                "ACP runtime transport was quarantined during teardown".to_owned()
            )
        );
        assert!(!new.is_done());
        lock(&log).clear();
        assert!(test.session.close_native_transport().await);
        assert_eq!(
            message_of(&new),
            (
                "ACP transport operation failed: The ACP session closed before its admitted response reached the transport.".to_owned(),
                "ACP session transport closed".to_owned()
            )
        );
        assert_eq!(
            *lock(&log),
            [
                ("removed", Some(2), Some("b".to_owned())),
                ("failed", Some(2), Some("b".to_owned())),
            ]
        );
        assert_eq!(
            test.session
                .with_state(|state| state.runtime_callback_generation),
            1
        );
        assert!(!test.session.close_native_transport().await);
    }

    #[tokio::test]
    async fn records_a_wake_report_only_outside_a_running_prompt() {
        let test = TestSession::open(|_| {}).await;
        let active = turn();
        test.session
            .with_state(|state| state.active_turn = Some(Arc::clone(&active)));
        let record = |key: &str| {
            test.session.record_wake_report(
                key,
                BackgroundWorkReport {
                    kind: "command".to_owned(),
                    label: None,
                    child_thread_id: None,
                    exit_code: None,
                    outcome: NotificationOutcome::Completed,
                },
            );
            test.session
                .with_state(|state| state.wake_reports.reports.len())
        };
        assert_eq!(record("a"), 0);
        lock(&active).prompt_settled = true;
        assert_eq!(record("a"), 1);
        {
            let mut turn = lock(&active);
            (turn.prompt_settled, turn.finalized) = (false, true);
        }
        assert_eq!(record("b"), 2);
        test.session.with_state(|state| state.active_turn = None);
        assert_eq!(record("c"), 3);
    }

    fn command(turn: &AcpTurnRef, task_id: &str, status: Option<AcpToolCallStatus>) {
        let mut turn = lock(turn);
        turn.background_commands.insert(task_id.to_owned(), None);
        if let Some(status) = status {
            let tool_call_id = format!("tool-{task_id}");
            turn.tool_call_ids_by_background_task_id
                .insert(task_id.to_owned(), tool_call_id.clone());
            turn.tool_state.tools.insert(
                tool_call_id.clone(),
                AcpTurnTool {
                    call: AcpToolCallState {
                        tool_call_id,
                        kind: None,
                        title: None,
                        status: Some(status),
                        command: None,
                        detail: None,
                        data: serde_json::Map::new(),
                    },
                    background_command_task_id: Some(task_id.to_owned()),
                },
            );
        }
    }

    #[tokio::test]
    async fn keeps_running_detached_commands_and_the_last_sixteen_ended_ones() {
        let test = TestSession::open(|_| {}).await;
        let context = turn();
        command(&context, "running", Some(AcpToolCallStatus::InProgress));
        command(&context, "pending", Some(AcpToolCallStatus::Pending));
        command(&context, "failed", Some(AcpToolCallStatus::Failed));
        for index in 0..16 {
            command(&context, &format!("ended-{index}"), None);
        }
        test.session.detach_background_commands(&context);
        let detached = |id: &str| test.session.detached_background_command_turn(id).is_some();
        assert_eq!(
            ["running", "pending", "failed", "ended-0", "ended-15"].map(detached),
            [true, true, false, true, true]
        );
    }

    #[tokio::test]
    async fn finds_the_turn_of_a_background_command() {
        let test = TestSession::open(|_| {}).await;
        let (detached, active) = (turn(), turn());
        let owner = |id: &str| test.session.background_command_turn(id);
        assert!(owner("a").is_none());
        test.session.with_state(|state| {
            state.active_turn = Some(Arc::clone(&active));
            state
                .detached_background_commands
                .insert("a".to_owned(), Arc::clone(&detached));
        });
        assert!(Arc::ptr_eq(&owner("a").unwrap(), &detached));
        assert!(Arc::ptr_eq(&owner("b").unwrap(), &active));
        lock(&active).finalized = true;
        assert!(owner("b").is_none());
    }

    #[tokio::test]
    async fn an_ended_background_task_does_not_run_again() {
        let test = TestSession::open(|_| {}).await;
        let session = &test.session;
        let running = || session.with_state(|state| state.running_background_task_ids.clone());
        let apply = |id: &str, status| session.apply_background_task_mutation_running(id, status);
        apply("a", AcpBackgroundTaskStatus::Running);
        apply("b", AcpBackgroundTaskStatus::Running);
        assert_eq!(running(), HashSet::from(["a".to_owned(), "b".to_owned()]));
        apply("a", AcpBackgroundTaskStatus::Completed);
        apply("b", AcpBackgroundTaskStatus::Failed);
        apply("a", AcpBackgroundTaskStatus::Running);
        assert_eq!(running(), HashSet::new());
        for index in 0..127 {
            session.mark_background_task_ended(&index.to_string());
        }
        apply("a", AcpBackgroundTaskStatus::Running);
        apply("b", AcpBackgroundTaskStatus::Running);
        assert_eq!(running(), HashSet::from(["a".to_owned()]));
    }

    #[tokio::test]
    async fn tracks_the_tasks_of_tool_updates() {
        let notification = |status: &str| {
            json!({
                "sessionId": "root",
                "update": { "sessionUpdate": "tool_call_update", "toolCallId": "tool", "title": "Run", "status": status },
            })
        };
        let plain = TestSession::open(|_| {}).await;
        plain
            .session
            .track_running_background_tools(&notification("in_progress"));
        assert!(
            plain
                .session
                .with_state(|state| state.running_background_task_ids.is_empty())
        );

        let test = TestSession::open(|flavor| {
            flavor.normalize_tool_call = Some(Arc::new(|tool| AcpToolCallState {
                title: Some("task".to_owned()),
                ..tool.clone()
            }));
            flavor.extract_background_task_id = Some(Arc::new(|tool| tool.title.clone()));
        })
        .await;
        let running = || {
            test.session
                .with_state(|state| state.running_background_task_ids.contains("task"))
        };
        test.session
            .track_running_background_tools(&notification("in_progress"));
        assert!(running());
        test.session
            .track_running_background_tools(&notification("completed"));
        assert!(!running());
    }

    #[tokio::test]
    async fn notes_progress_of_the_turns_own_sessions() {
        let test = TestSession::open(|flavor| {
            flavor.prompt_inactivity_timeout = Some(Duration::from_secs(60));
        })
        .await;
        let session = &test.session;
        assert_eq!(session.prompt_inactivity_timeout_millis(), Some(60_000));
        session.note_prompt_progress(None);
        let active = turn();
        session.with_state(|state| state.active_turn = Some(Arc::clone(&active)));
        test.host.advance(Duration::from_millis(5));
        let noted = || {
            let turn = lock(&active);
            (turn.last_progress_at, turn.last_agent_update_at)
        };
        for ignored in [
            update("root", "usage_update"),
            update("elsewhere", "agent_message_chunk"),
        ] {
            session.note_prompt_progress(Some(&ignored));
            session.note_agent_update(&ignored);
        }
        assert_eq!(noted(), (0, None));
        session.note_prompt_progress(Some(&update("root", "agent_message_chunk")));
        session.note_agent_update(&update("root", "agent_message_chunk"));
        assert_eq!(noted(), (5, Some(5)));

        test.host.advance(Duration::from_millis(5));
        let child: AcpSubagentRef = super::super::acp_session_test_support::subagent();
        lock(&active)
            .subagents_by_session_id
            .insert("child".to_owned(), child);
        session.note_prompt_progress(Some(&update("child", "tool_call")));
        session.note_agent_update(&update("child", "tool_call"));
        assert_eq!(noted(), (10, Some(10)));
        test.host.advance(Duration::from_millis(5));
        session.note_prompt_progress(None);
        assert_eq!(noted(), (15, Some(10)));
    }

    #[tokio::test]
    async fn progress_is_not_noted_without_a_timeout() {
        let test = TestSession::open(|_| {}).await;
        assert_eq!(test.session.prompt_inactivity_timeout_millis(), None);
        let active = turn();
        test.session
            .with_state(|state| state.active_turn = Some(Arc::clone(&active)));
        test.host.advance(Duration::from_millis(5));
        test.session.note_prompt_progress(None);
        assert_eq!(lock(&active).last_progress_at, 0);
    }
}
