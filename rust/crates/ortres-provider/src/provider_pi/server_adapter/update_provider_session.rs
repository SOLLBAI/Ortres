#![allow(dead_code)]

//! Port of `adapter.ts` lines 782-1238 and `emitCompaction` (#2603): the session and thread rows,
//! the extension statuses, Pi's requests, the token usage and the items both halves build.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::{
    ActivePiTurn, ExtensionStatusReset, PiFailure, PiGate, PiProviderRetryState, PiSession,
    PiSessionState, PiThreadState, PumpEvent, TerminateOnDrop, now_iso, patched,
};
use crate::adapter_event::{
    NodeUpdated, ProviderAdapterV2Event, ProviderThreadUpdated, ProviderTurnUpdated,
    TurnItemUpdated,
};
use crate::codex_stderr::strip_vt_control_characters;
use crate::provider_core::server_id_allocator::derive;
use crate::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, make_provider_retry_turn_item,
};
use crate::server_adapter_discovery_fork::{non_negative_integer, remember_model_context_window};
use crate::server_adapter_extension_ui::{
    ExtensionStatus, MAX_EXTENSION_STATUS_KEY_LENGTH, MAX_EXTENSION_STATUS_TEXT_LENGTH,
    MAX_EXTENSION_STATUSES, update_extension_statuses,
};
use crate::server_adapter_session_events::pi_message_token_usage;
use crate::server_adapter_stream::{PiCompactionState, PiCompactionStatus, compaction_title};

/// Reports the end of a startup phase however the phase ends.
struct StartupPhase<'a>(&'a PiSession);

impl Drop for StartupPhase<'_> {
    fn drop(&mut self) {
        self.0.report_startup_phase(None);
    }
}

/// Forgets a lifecycle request however it ends.
struct PendingReset<'a> {
    session: &'a PiSession,
    ready: Arc<PiGate>,
}

impl Drop for PendingReset<'_> {
    fn drop(&mut self) {
        let mut state = self.session.state();
        if state
            .extension_status_reset
            .as_ref()
            .is_some_and(|reset| Arc::ptr_eq(&reset.ready, &self.ready))
        {
            state.extension_status_reset = None;
        }
    }
}

/// Ends the initial activation however its first request ends.
struct InitialActivation<'a>(&'a PiSession);

impl Drop for InitialActivation<'_> {
    fn drop(&mut self) {
        self.0.state().initial_activation_pending = false;
        self.0.initial_activation_done.succeed();
    }
}

impl PiSession {
    /// `updateProviderSession`; `None` writes `lastError: null`.
    pub fn update_provider_session(&self, status: &str, last_error: Option<&str>) {
        self.write_provider_session(status, Some(last_error));
    }

    /// `updateProviderSession(status)`, which keeps the last error.
    pub fn set_provider_session_status(&self, status: &str) {
        self.write_provider_session(status, None);
    }

    fn write_provider_session(&self, status: &str, last_error: Option<Option<&str>>) {
        {
            let mut state = self.state();
            let mut patch = json!({ "status": status, "updatedAt": now_iso() });
            if let Some(last_error) = last_error {
                patch["lastError"] = json!(last_error);
            }
            state.session_entity = patched(state.session_entity.take(), patch);
            if status == "stopped" || state.runtime_retired || state.unsolicited_activity_detected {
                state.extension_statuses.clear();
            }
        }
        self.emit_provider_session();
    }

    /// The session's status as it is now.
    fn session_status(&self) -> String {
        self.state().session_entity["status"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// `reportStartupPhase`.
    pub fn report_startup_phase(&self, phase: Option<&str>) {
        {
            let mut state = self.state();
            let Some(session) = state.session_entity.as_object_mut() else {
                return;
            };
            if session.get("startupPhase").and_then(Value::as_str) == phase {
                return;
            }
            match phase {
                Some(phase) => session.insert("startupPhase".to_owned(), json!(phase)),
                None => session.remove("startupPhase"),
            };
            session.insert("updatedAt".to_owned(), json!(now_iso()));
        }
        self.emit_provider_session();
    }

    /// `reportingResume`.
    pub async fn reporting_resume<T>(
        &self,
        resume: impl Future<Output = Result<T, PiFailure>> + Send,
    ) -> Result<T, PiFailure> {
        self.report_startup_phase(Some("resume"));
        let _phase = StartupPhase(self);
        resume.await
    }

    /// `updateExtensionStatus`.
    pub fn update_extension_status(&self, event: &Value) {
        // `String.length` counts UTF-16 units.
        if event["statusKey"]
            .as_str()
            .is_some_and(|key| key.encode_utf16().count() > MAX_EXTENSION_STATUS_KEY_LENGTH)
        {
            return;
        }
        let mut event = event.clone();
        if let Some(text) = event["statusText"].as_str() {
            let mut units = 0;
            let head: String = text
                .chars()
                .take_while(|character| {
                    units += character.len_utf16();
                    units <= MAX_EXTENSION_STATUS_TEXT_LENGTH * 4
                })
                .collect();
            event["statusText"] = json!(strip_vt_control_characters(&head));
        }
        let changed = {
            let mut state = self.state();
            if state.closed
                || state.stop_requested
                || state.runtime_retired
                || state.unsolicited_activity_detected
                || state.session_entity["status"] == "stopped"
            {
                return;
            }
            let PiSessionState {
                extension_statuses,
                extension_status_reset,
                ..
            } = &mut *state;
            match extension_status_reset {
                Some(ExtensionStatusReset {
                    previous, touched, ..
                }) => {
                    let previous = previous.iter().map(|status| status.key.clone()).collect();
                    update_extension_statuses(extension_statuses, &previous, touched, &event, false)
                }
                None => update_extension_statuses(
                    extension_statuses,
                    &HashSet::new(),
                    &mut HashSet::new(),
                    &event,
                    false,
                ),
            }
        };
        if changed {
            self.set_provider_session_status(&self.session_status());
        }
    }

    /// `clearExtensionStatuses`.
    pub fn clear_extension_statuses(&self) {
        {
            let mut state = self.state();
            if state.extension_statuses.is_empty() {
                return;
            }
            state.extension_statuses.clear();
        }
        self.set_provider_session_status(&self.session_status());
    }

    /// `updateProviderThread`.
    pub fn update_provider_thread(
        &self,
        thread: &PiThreadState,
        patch: Value,
        retained_native_turn_ids: Option<Vec<String>>,
    ) {
        let provider_thread = {
            let mut fields = thread.fields();
            let updated = patched(fields.provider_thread.take(), patch);
            fields.provider_thread = patched(updated, json!({ "updatedAt": now_iso() }));
            fields.provider_thread.clone()
        };
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: self.driver.clone(),
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids,
            },
        ));
    }

    /// `request` with `PI_REQUEST_TIMEOUT_MS`.
    pub async fn request(&self, record: Value) -> Result<Value, PiFailure> {
        self.request_within(record, self.services.timeouts.request)
            .await
    }

    /// `request`.
    pub async fn request_within(
        &self,
        record: Value,
        timeout: Duration,
    ) -> Result<Value, PiFailure> {
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        let (connection, first) = {
            let mut state = self.state();
            let first = state.initial_activation_pending && !state.initial_request_started;
            state.initial_request_started |= first;
            (Arc::clone(&state.started.connection), first)
        };
        if !first {
            return Ok(connection.request(&record, Some(timeout_ms)).await?);
        }
        let _activation = InitialActivation(self);
        match connection.request(&record, Some(timeout_ms)).await {
            Ok(value) => Ok(value),
            Err(error) => {
                self.recover_spawn_session(record, timeout_ms, error.into())
                    .await
            }
        }
    }

    /// `recoverSpawnSession`: Pi can exit on an unusable `--session` before RPC starts.
    fn recover_spawn_session(
        &self,
        record: Value,
        timeout_ms: u64,
        failure: PiFailure,
    ) -> BoxFuture<'_, Result<Value, PiFailure>> {
        Box::pin(async move {
            let PiFailure::Rpc(error) = &failure else {
                return Err(failure);
            };
            let unusable = {
                let state = self.state();
                !state.closed
                    && !state.stop_requested
                    && !state.unsolicited_activity_detected
                    && matches!(error.operation.as_str(), "read" | "write")
            };
            if !unusable {
                return Err(failure);
            }
            let (connection, close) = {
                let state = self.state();
                (
                    Arc::clone(&state.started.connection),
                    Arc::clone(&state.started.close),
                )
            };
            // The queue has to fail before its readers are retired.
            connection.fail_events(error.clone());
            close().await;
            {
                let _permit = self.session_event_permit.lock().await;
                self.cancel_pending_prompts(&now_iso()).await;
            }
            let started = self.restart_connection().await?;
            let connection = Arc::clone(&started.connection);
            let close = Arc::clone(&started.close);
            let stopped = {
                let mut state = self.state();
                state.started = started;
                state.closed || state.stop_requested
            };
            if stopped {
                // The session's release may already have run, so this start is ended here.
                close().await;
                return Err(failure);
            }
            Ok(connection.request(&record, Some(timeout_ms)).await?)
        })
    }

    /// `rememberModelContextWindow`.
    pub fn remember_model_context_window(&self, model: &Value) -> Option<i64> {
        remember_model_context_window(&mut self.state().model_context_windows, model)
    }

    /// `lifecycleRequest`.
    pub async fn lifecycle_request(&self, record: Value) -> Result<Value, PiFailure> {
        let operation = record["type"].clone();
        let terminate = TerminateOnDrop::new(self.connection());
        let result = self.run_lifecycle_request(record).await;
        terminate.finished();
        if let Err(failure) = &result {
            self.log_warning(
                "Pi session lifecycle request failed",
                json!({
                    "providerSessionId": self.input.provider_session_id,
                    "operation": operation,
                    "errorTag": failure.tag(),
                }),
            );
            // A failed lifecycle RPC can leave Pi's previous native session disposed.
            if matches!(failure, PiFailure::Rpc(_) | PiFailure::Timeout(_)) {
                self.connection().terminate().await;
            }
        }
        result
    }

    async fn run_lifecycle_request(&self, record: Value) -> Result<Value, PiFailure> {
        let ready = PiGate::new();
        let pending = {
            let mut state = self.state();
            let pending = state.extension_status_reset.is_some();
            if !pending {
                state.extension_status_reset = Some(ExtensionStatusReset {
                    previous: state.extension_statuses.clone(),
                    touched: HashSet::new(),
                    ready: Arc::clone(&ready),
                });
            }
            pending
        };
        if pending {
            return Err(self
                .protocol_error("A Pi session lifecycle request is already pending")
                .into());
        }
        let _reset = PendingReset {
            session: self,
            ready: Arc::clone(&ready),
        };
        // RPC responses bypass the pump. Reset after all earlier native notifications.
        if !self.offer_to_pump(PumpEvent::ExtensionStatusReset(Arc::clone(&ready))) {
            return Err(self
                .protocol_error("Pi transport closed during status reset")
                .into());
        }
        ready.wait().await?;
        let result = self
            .request_within(record, self.services.timeouts.session)
            .await?;
        if result["cancelled"] == true {
            let _permit = self.session_event_permit.lock().await;
            if self.restore_extension_statuses() {
                self.set_provider_session_status(&self.session_status());
            }
        }
        Ok(result)
    }

    /// A veto keeps the old session, with the updates and clears of its lifecycle hooks.
    fn restore_extension_statuses(&self) -> bool {
        let mut state = self.state();
        if state.closed || state.stop_requested {
            return false;
        }
        let Some(reset) = &state.extension_status_reset else {
            return false;
        };
        let current = &state.extension_statuses;
        let mut restored: Vec<ExtensionStatus> = reset
            .previous
            .iter()
            .filter_map(|status| {
                if !reset.touched.contains(&status.key) {
                    return Some(status.clone());
                }
                current.iter().find(|one| one.key == status.key).cloned()
            })
            .collect();
        restored.extend(
            current
                .iter()
                .filter(|status| !reset.previous.iter().any(|one| one.key == status.key))
                .cloned(),
        );
        restored.truncate(MAX_EXTENSION_STATUSES);
        if restored == *current {
            return false;
        }
        state.extension_statuses = restored;
        true
    }

    /// `readTokenUsage`; `None` when the stats cannot be read or name no window.
    pub async fn read_token_usage(
        self: &Arc<Self>,
        turn: &Arc<ActivePiTurn>,
        updated_at: &str,
    ) -> Option<Value> {
        let stats = self
            .request_within(
                json!({ "type": "get_session_stats" }),
                self.services.timeouts.short_request,
            )
            .await
            .ok()?;
        let (fallback, message_usage) = {
            let fields = turn.fields();
            (
                fields.latest_compaction_after_tokens,
                fields.last_message_usage.clone(),
            )
        };
        token_usage_from_stats(&stats, fallback, message_usage.as_ref(), updated_at)
    }

    /// `reportLiveUsage`: Pi attaches the message's cumulative usage to every streaming update.
    pub fn report_live_usage(&self, turn: &ActivePiTurn, usage: &Value) {
        let Some(used_tokens) = non_negative_integer(usage, "totalTokens").filter(|used| *used > 0)
        else {
            return;
        };
        let context_window = self.state().context_window;
        let token_usage = {
            let mut fields = turn.fields();
            fields.last_message_usage = Some(pi_message_token_usage(usage));
            if fields.last_live_used_tokens == Some(used_tokens) {
                return;
            }
            let Some(max_tokens) = context_window.filter(|window| *window != 0) else {
                return;
            };
            fields.last_live_used_tokens = Some(used_tokens);
            usage_row(
                used_tokens,
                max_tokens,
                fields.last_message_usage.as_ref(),
                &now_iso(),
            )
        };
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: self.driver.clone(),
                thread_id: Some(turn.turn_input.thread_id.clone()),
                provider_turn: patched(
                    turn.provider_turn.clone(),
                    json!({ "tokenUsage": token_usage }),
                ),
                retained_runtime_request_ids: None,
            },
        ));
    }

    fn node_id(&self, native_item_id: &str) -> String {
        derive::node_from_provider_item(&self.driver, native_item_id)
    }

    fn turn_item_id(&self, native_item_id: &str) -> String {
        derive::turn_item_from_provider_item(&self.driver, native_item_id)
    }

    /// `baseItemFields`.
    pub fn base_item_fields(
        &self,
        turn: &ActivePiTurn,
        native_item_id: &str,
        started_at: &str,
        updated_at: &str,
        parent_native_item_id: Option<&str>,
    ) -> Value {
        json!({
            "id": self.turn_item_id(native_item_id),
            "threadId": turn.turn_input.thread_id,
            "runId": turn.turn_input.run_id,
            "nodeId": self.node_id(native_item_id),
            "providerThreadId": turn.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id(),
            "nativeItemRef": self.provider_ref(native_item_id),
            "parentItemId": parent_native_item_id.map(|parent| self.turn_item_id(parent)),
            "ordinal": turn.item_ordinal(native_item_id),
            "startedAt": started_at,
            "updatedAt": updated_at,
        })
    }

    /// `emit` of a `turn_item.updated`.
    pub fn emit_turn_item(&self, turn_item: Value) {
        self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: self.driver.clone(),
            turn_item,
            session_scoped: None,
        }));
    }

    /// `emitItemNode`.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_item_node(
        &self,
        turn: &ActivePiTurn,
        native_item_id: &str,
        kind: &str,
        status: &str,
        started_at: &str,
        completed_at: Option<&str>,
        parent_native_item_id: Option<&str>,
    ) {
        let root_node_id = &turn.turn_input.root_node_id;
        let node = json!({
            "id": self.node_id(native_item_id),
            "threadId": turn.turn_input.thread_id,
            "runId": turn.turn_input.run_id,
            "parentNodeId": parent_native_item_id
                .map_or_else(|| root_node_id.clone(), |parent| self.node_id(parent)),
            "rootNodeId": root_node_id,
            "kind": kind,
            "status": status,
            "countsForRun": false,
            "providerThreadId": turn.provider_thread_id(),
            "providerTurnId": turn.provider_turn_id(),
            "nativeItemRef": self.provider_ref(native_item_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": started_at,
            "completedAt": completed_at,
        });
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: self.driver.clone(),
            node,
        }));
    }

    /// `emitProviderRetry`.
    pub fn emit_provider_retry(
        &self,
        turn: &ActivePiTurn,
        retry: &PiProviderRetryState,
        status: RetryTurnItemStatus,
        updated_at: &str,
    ) {
        self.emit_turn_item(make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
            id: None,
            driver: &self.driver,
            thread_id: &turn.turn_input.thread_id,
            run_id: Some(&turn.turn_input.run_id),
            node_id: Some(&turn.turn_input.root_node_id),
            provider_thread_id: turn.provider_thread_id(),
            provider_turn_id: turn.provider_turn_id(),
            item_ordinal: retry.item_ordinal,
            failure: &retry.failure,
            retry: &retry.retry,
            status,
            started_at: &retry.started_at,
            updated_at,
        }));
    }

    /// `emitCompaction`; `details` holds `summary`, `beforeTokenCount` and `afterTokenCount`.
    pub fn emit_compaction(
        &self,
        turn: &ActivePiTurn,
        compaction: &PiCompactionState,
        status: PiCompactionStatus,
        details: Map<String, Value>,
    ) {
        let emitted_at = now_iso();
        let completed_at = (status != PiCompactionStatus::Running).then_some(emitted_at.as_str());
        self.emit_item_node(
            turn,
            &compaction.native_item_id,
            "system",
            status.as_str(),
            &compaction.started_at,
            completed_at,
            None,
        );
        let item = patched(
            self.base_item_fields(
                turn,
                &compaction.native_item_id,
                &compaction.started_at,
                &emitted_at,
                None,
            ),
            json!({
                "status": status.as_str(),
                "title": compaction_title(status),
                "completedAt": completed_at,
                "type": "compaction",
                "driver": self.driver,
            }),
        );
        self.emit_turn_item(patched(item, Value::Object(details)));
    }
}

/// `tokenUsageFromStats`. The stats' `tokens` are whole-session totals, so the breakdown comes from
/// the turn's last message.
pub fn token_usage_from_stats(
    stats: &Value,
    fallback_used_tokens: Option<i64>,
    message_usage: Option<&Value>,
    updated_at: &str,
) -> Option<Value> {
    let context_usage = &stats["contextUsage"];
    let max_tokens =
        non_negative_integer(context_usage, "contextWindow").filter(|window| *window != 0)?;
    let used_tokens = non_negative_integer(context_usage, "tokens").or(fallback_used_tokens)?;
    Some(usage_row(
        used_tokens,
        max_tokens,
        message_usage,
        updated_at,
    ))
}

fn usage_row(
    used_tokens: i64,
    max_tokens: i64,
    message_usage: Option<&Value>,
    updated_at: &str,
) -> Value {
    let usage = patched(
        json!({ "usedTokens": used_tokens, "maxTokens": max_tokens }),
        message_usage.cloned().unwrap_or(Value::Null),
    );
    patched(usage, json!({ "updatedAt": updated_at }))
}
