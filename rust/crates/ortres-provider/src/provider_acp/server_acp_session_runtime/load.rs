#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `adoptSession`, `cancelLateSessionLoad`, `followLateSessionLoad` and
//! `runLoadSessionWithReplayIdle` in `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::time::timeout;

use super::config_options::session_config_options_from_setup;
use super::connection::{AcpFiber, AcpStartState};
use super::events::AcpAssistantSegmentState;
use super::load_gate::{SessionLoadGate, SessionLoadGateRef, wait_for_session_load_replay_idle};
use super::options::{DEFAULT_SESSION_LOAD_REPLAY_IDLE_GAP, DEFAULT_SESSION_LOAD_TIMEOUT};
use super::state::{AcpLateSessionLoad, AcpRuntimeCore, AcpRuntimeState};
use crate::acp_session_config::{
    AcpSessionModeState, extract_model_config_id, parse_session_mode_state,
};
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::provider_acp::server_adapter::acp_runtime::AcpSessionRuntimeEvent;
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp::server_adapter::{AcpSessionRequestLogEvent, AcpSessionRequestStatus};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::server_acp_session_router::AcpError;

const METHOD: &str = "session/load";

fn timed_out(detail: &str) -> AcpError {
    AcpError::transport_operation(Some("call-rpc"), Some(METHOD), Some(detail), None, "")
}

fn log_event(payload: &Value, status: AcpSessionRequestStatus) -> AcpSessionRequestLogEvent {
    AcpSessionRequestLogEvent {
        method: METHOD.to_owned(),
        payload: payload.clone(),
        status,
        result: None,
        cause: None,
    }
}

fn succeeded(payload: &Value, response: &Value) -> AcpSessionRequestLogEvent {
    AcpSessionRequestLogEvent {
        result: Some(response.clone()),
        ..log_event(payload, AcpSessionRequestStatus::Succeeded)
    }
}

fn failed(payload: &Value, error: &AcpError) -> AcpSessionRequestLogEvent {
    AcpSessionRequestLogEvent {
        cause: Some(error.clone()),
        ..log_event(payload, AcpSessionRequestStatus::Failed)
    }
}

struct ClearGateOnDrop<'a>(&'a SessionLoadGateRef);

impl Drop for ClearGateOnDrop<'_> {
    fn drop(&mut self) {
        *lock(self.0) = None;
    }
}

/// Ends the request and logs it as failed when its caller is interrupted, which drops this.
struct InterruptedLoad {
    core: Arc<AcpRuntimeCore>,
    payload: Value,
    response: AcpFiber<Option<Value>>,
    armed: bool,
}

impl Drop for InterruptedLoad {
    fn drop(&mut self) {
        if self.armed
            && let Ok(runtime) = Handle::try_current()
        {
            let core = Arc::clone(&self.core);
            let response = self.response.clone();
            let event = log_event(&self.payload, AcpSessionRequestStatus::Failed);
            runtime.spawn(async move {
                response.interrupt().await;
                core.log_request(event).await;
            });
        }
    }
}

/// What the session was when a replay-idle load became usable. Anything newer than that is also
/// newer than the late answer of the agent.
struct ProvisionalSession {
    started: AcpSessionRuntimeStartResult,
    late: AcpLateSessionLoad,
    config_options: Arc<Vec<Value>>,
    mode_state: Option<AcpSessionModeState>,
    change_count: u64,
}

impl ProvisionalSession {
    fn is_current(&self, core: &AcpRuntimeCore) -> bool {
        let awaits_this_answer = lock(&core.late_session_load)
            .as_ref()
            .is_some_and(|late| late.response.same_as(&self.late.response));
        let is_started = matches!(
            &*lock(&core.start_state),
            AcpStartState::Started(started) if *started == self.started
        );
        awaits_this_answer
            && is_started
            && !core.is_stopping()
            && Arc::ptr_eq(&core.config_options(), &self.config_options)
            && core.mode_state() == self.mode_state
            && core.session_change_count() == self.change_count
    }

    /// `adoptLateSessionLoad`, for the holder of the notification permit.
    fn adopt(self, core: &AcpRuntimeCore, response: &Value) {
        if !self.is_current(core) {
            return;
        }
        *lock(&core.late_session_load) = None;
        if let Some(model_config_id) = extract_model_config_id(response) {
            *lock(&core.model_config_id) = Some(model_config_id);
        }
        let result = AcpSessionRuntimeStartResult {
            session_setup_result: response.clone(),
            ..self.started
        };
        *lock(&core.start_state) = AcpStartState::Started(result.clone());
        let mode_state = parse_session_mode_state(response);
        let update = if response["configOptions"].is_null() {
            mode_state.as_ref().map(|mode_state| {
                json!({
                    "sessionUpdate": "current_mode_update",
                    "currentModeId": mode_state.current_mode_id,
                })
            })
        } else {
            Some(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": response["configOptions"],
            }))
        };
        if mode_state.is_some() {
            core.project(|updates| {
                updates.mode_state = mode_state;
                None::<AcpParsedSessionEvent>
            });
        }
        if let Some(update) = update {
            core.process_session_update(
                &json!({ "sessionId": result.session_id, "update": update }),
            );
        }
        core.offer_event(AcpSessionRuntimeEvent::SessionSetupAdopted { result });
    }
}

impl AcpRuntimeState {
    /// `session_setup_result` is the answer to a load, resume, fork or new request.
    pub fn adopt_session(
        &self,
        session_id: &str,
        session_setup_result: Value,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let core = &self.core;
        let current = core.get_started_state()?;
        // Such an answer only carries the mode of `initialize`; the live config options stay, so
        // that `set_config_option` still validates.
        let replay_idle = session_setup_result["_meta"]["t3SessionLoadReady"] == "replay_idle";
        let mode_state = parse_session_mode_state(&session_setup_result);
        core.project(|updates| {
            if mode_state.is_some() || !replay_idle {
                updates.mode_state = mode_state;
            }
            if !session_setup_result["configOptions"].is_null() || !replay_idle {
                let config_options = session_config_options_from_setup(&session_setup_result);
                updates.config_options = Arc::new(config_options);
            }
            updates.tool_calls.clear();
            updates.assistant_segment = AcpAssistantSegmentState::default();
            None::<AcpParsedSessionEvent>
        });
        let model_config_id = extract_model_config_id(&session_setup_result);
        if model_config_id.is_some() || !replay_idle {
            *lock(&core.model_config_id) = model_config_id;
        }
        let result = AcpSessionRuntimeStartResult {
            session_id: session_id.to_owned(),
            initialize_result: current.initialize_result,
            session_setup_result,
        };
        *lock(&core.start_state) = AcpStartState::Started(result.clone());
        Ok(result)
    }

    pub async fn cancel_late_session_load(&self) {
        let late = lock(&self.core.late_session_load).take();
        if let Some(late) = late {
            late.response.interrupt().await;
        }
    }

    /// Adopts the agent's real `session/load` answer after a replay-idle start. Anything that
    /// changed the session or its configuration in between is newer than this answer, so the
    /// answer is dropped then. Changes counted after `provisional_change_count` are newer.
    pub fn follow_late_session_load(
        &self,
        started: &AcpSessionRuntimeStartResult,
        provisional_change_count: Option<u64>,
    ) {
        let core = Arc::clone(&self.core);
        let late = lock(&core.late_session_load).clone();
        let Some(late) = late.filter(|late| late.provisional == started.session_setup_result)
        else {
            return;
        };
        let provisional = ProvisionalSession {
            started: started.clone(),
            config_options: core.config_options(),
            mode_state: core.mode_state(),
            change_count: provisional_change_count.unwrap_or_else(|| core.session_change_count()),
            late,
        };
        self.runtime_scope.fork_in(async move {
            let payload = provisional.late.payload.clone();
            let exit = provisional.late.response.exit().await;
            let event = match exit {
                // Superseded, or the runtime closed.
                None => return,
                Some(Ok(Some(response))) => {
                    {
                        let _permit = core.take_notification_permit().await;
                        provisional.adopt(&core, &response);
                    }
                    succeeded(&payload, &response)
                }
                Some(Ok(None)) => failed(
                    &payload,
                    &timed_out("session/load timed out after replay idle"),
                ),
                Some(Err(error)) => failed(&payload, &error),
            };
            core.log_request(event).await;
        });
    }

    /// Sends `payload`, a `LoadSessionRequest`, and gives the `LoadSessionResponse`. Some agents
    /// replay the session and never answer: when the options allow it, a replay that went quiet
    /// counts as loaded, and the answer may still come later.
    pub async fn run_load_session_with_replay_idle(
        &self,
        payload: Value,
        initialize_result: &Value,
    ) -> Result<Value, AcpError> {
        let core = &self.core;
        let options = &core.options;
        let load_timeout = options
            .session_load_timeout
            .unwrap_or(DEFAULT_SESSION_LOAD_TIMEOUT);
        let _load_permit = core.session_load_permit.take().await;
        let _gate = ClearGateOnDrop(&core.session_load_gate);
        *lock(&core.session_load_gate) = Some(SessionLoadGate {
            active: true,
            session_id: payload["sessionId"].as_str().unwrap_or_default().to_owned(),
            last_activity_at: None,
            idle_gap: options
                .session_load_replay_idle_gap
                .unwrap_or(DEFAULT_SESSION_LOAD_REPLAY_IDLE_GAP),
            initialize_result: initialize_result.clone(),
            candidate_config_options: None,
        });
        self.cancel_late_session_load().await;
        core.log_request(log_event(&payload, AcpSessionRequestStatus::Started))
            .await;

        // Its own fiber, so that it goes on when the replay is quiet first. The time limit still
        // bounds it, and the runtime scope ends it at shutdown.
        let acp = Arc::clone(&self.connection.acp);
        let request = payload.clone();
        let response = AcpFiber::fork_in(&self.runtime_scope, async move {
            match timeout(load_timeout, acp.agent().load_session(request)).await {
                Ok(response) => response.map(Some),
                Err(_) => Ok(None),
            }
        });
        let mut interrupted = InterruptedLoad {
            core: Arc::clone(core),
            payload: payload.clone(),
            response: response.clone(),
            armed: true,
        };
        let answered = async {
            match response.exit().await {
                Some(answer) => answer.map(|answer| answer.map(|answer| (answer, false))),
                None => Err(AcpError::transport(
                    "The ACP session runtime is closed.",
                    "",
                )),
            }
        };
        let answered_or_idle = async {
            if options.session_load_replay_idle_readiness != Some(true) {
                return answered.await;
            }
            tokio::select! {
                biased;
                answer = answered => answer,
                idle = wait_for_session_load_replay_idle(Arc::clone(&core.session_load_gate)) => {
                    Ok(Some((idle, true)))
                }
            }
        };
        let loaded = match timeout(load_timeout, answered_or_idle).await {
            Ok(Ok(Some(loaded))) => Ok(loaded),
            Ok(Err(error)) => Err(error),
            Ok(Ok(None)) | Err(_) => Err(timed_out(
                "session/load timed out waiting for RPC response or replay idle gap",
            )),
        };
        let (mut answer, is_provisional) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                response.interrupt().await;
                interrupted.armed = false;
                core.log_request(failed(&payload, &error)).await;
                return Err(error);
            }
        };
        core.log_request(succeeded(&payload, &answer)).await;
        interrupted.armed = false;

        // The updates sent before the answer may still wait for the permit.
        drop(core.take_notification_permit().await);
        let candidate = lock(&core.session_load_gate)
            .as_mut()
            .and_then(|gate| gate.candidate_config_options.take());
        if let Some(candidate) = candidate
            && answer["configOptions"].is_null()
            && let Some(answer) = answer.as_object_mut()
        {
            answer.insert("configOptions".to_owned(), Value::Array(candidate));
        }
        if is_provisional {
            *lock(&core.late_session_load) = Some(AcpLateSessionLoad {
                payload,
                provisional: answer.clone(),
                response,
            });
        }
        Ok(answer)
    }
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;
