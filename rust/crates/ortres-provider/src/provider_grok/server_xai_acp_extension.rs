#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-grok/src/server/xaiAcpExtension.ts`: what registers handlers on the
//! `AcpSessionRuntime` or wraps it. The payload readers are in `xai_notifications`,
//! `xai_requests` and `xai_tool_calls`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::acp_session_config::AcpSessionModeState;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpNotificationHandler, AcpPromptOptions, AcpRuntime, AcpRuntimeRef,
    AcpSessionActivationOptions, AcpSessionRuntimeEvent, AcpSetConfigOptionOptions,
    forward_acp_handlers,
};
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp::server_adapter::{
    AcpBackgroundTaskMutation, AcpBackgroundTaskStatus, AcpCallback, AcpSubagentNotice,
    AcpSubagentStatus,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_options::OptionValue;
use crate::server_acp_session_router::AcpError;
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_notification::BackgroundWork;
use crate::xai_notifications::{
    X_AI_RATE_LIMITED_ERROR_CODE, XAI_SESSION_NOTIFICATION_METHODS, XAI_TASK_LIFECYCLE_METHODS,
    XAiBackgroundTaskReport, XAiPromptComplete, XAiSubagentFinishedStatus, XAiTaskStatus,
    non_empty_string, xai_background_task_lifecycle_mutation,
    xai_prompt_complete_from_session_update, xai_subagent_finished_notice,
};

type Started = Result<AcpSessionRuntimeStartResult, AcpError>;
type PromptResult = Result<Value, AcpError>;

const COMPLETED_XAI_PROMPT_ID_LIMIT: usize = 128;
/// The ACP stop reasons; any other one Grok sends counts as `end_turn`.
const STOP_REASONS: [&str; 5] = [
    "cancelled",
    "end_turn",
    "max_tokens",
    "max_turn_requests",
    "refusal",
];
const XAI_PROMPT_ERROR: &str = "Grok ended the turn with an error.";

pub fn background_task_status(status: XAiTaskStatus) -> AcpBackgroundTaskStatus {
    match status {
        XAiTaskStatus::Running => AcpBackgroundTaskStatus::Running,
        XAiTaskStatus::Completed => AcpBackgroundTaskStatus::Completed,
        XAiTaskStatus::Failed => AcpBackgroundTaskStatus::Failed,
    }
}

fn background_work(report: XAiBackgroundTaskReport) -> BackgroundWork {
    let (kind, label, exit_code) = match report {
        XAiBackgroundTaskReport::Command { label, exit_code } => ("command", label, exit_code),
        XAiBackgroundTaskReport::Monitor { label } => ("monitor", label, None),
    };
    BackgroundWork {
        kind: kind.to_owned(),
        label,
        child_thread_id: None,
        exit_code: exit_code.map(|code| code as i64),
    }
}

/// `registerXAiBackgroundTaskTracking`: tracks both `x.ai/task_*` and legacy `_x.ai/task_*`;
/// background tasks can survive cancellation.
pub async fn register_xai_background_task_tracking(
    runtime: &AcpRuntimeRef,
    apply: AcpCallback<AcpBackgroundTaskMutation>,
) {
    for (method, status) in XAI_TASK_LIFECYCLE_METHODS {
        let apply = Arc::clone(&apply);
        let handler: AcpNotificationHandler = Arc::new(move |notification| {
            let mutation = xai_background_task_lifecycle_mutation(&notification, status);
            let applied = mutation.map(|mutation| {
                apply(AcpBackgroundTaskMutation {
                    session_id: mutation.session_id,
                    task_id: mutation.task_id,
                    status: background_task_status(mutation.status),
                    output: mutation.output,
                    report: mutation.report.map(background_work),
                })
            });
            async move {
                if let Some(applied) = applied {
                    applied.await;
                }
                Ok(())
            }
            .boxed()
        });
        runtime.handle_ext_notification(method, handler).await;
    }
}

/// `registerXAiSubagentFinished`.
pub async fn register_xai_subagent_finished(
    runtime: &AcpRuntimeRef,
    finish: AcpCallback<AcpSubagentNotice>,
) {
    for method in XAI_SESSION_NOTIFICATION_METHODS {
        let finish = Arc::clone(&finish);
        let handler: AcpNotificationHandler = Arc::new(move |notification| {
            let finished = xai_subagent_finished_notice(&notification).map(|notice| {
                finish(AcpSubagentNotice {
                    session_id: notice.session_id,
                    child_session_id: notice.child_session_id,
                    status: match notice.status {
                        XAiSubagentFinishedStatus::Completed => AcpSubagentStatus::Completed,
                        XAiSubagentFinishedStatus::Failed => AcpSubagentStatus::Failed,
                        XAiSubagentFinishedStatus::Cancelled => AcpSubagentStatus::Cancelled,
                    },
                    result: notice.result,
                })
            });
            async move {
                if let Some(finished) = finished {
                    finished.await;
                }
                Ok(())
            }
            .boxed()
        });
        runtime.handle_ext_notification(method, handler).await;
    }
}

/// `XAiPromptCompleteNotification`.
fn decode_prompt_complete(notification: &Value) -> Option<XAiPromptComplete> {
    let text = |key: &str| match notification.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(|text| Some(text.to_owned())),
    };
    Some(XAiPromptComplete {
        session_id: text("sessionId")??,
        prompt_id: text("promptId")?,
        stop_reason: text("stopReason")?,
        agent_result: notification.get("agentResult").cloned(),
    })
}

fn prompt_id_from_response(response: &Value) -> Option<&str> {
    let meta = &response["_meta"];
    Some(&meta["promptId"])
        .filter(|id| !id.is_null())
        .unwrap_or(&meta["requestId"])
        .as_str()
        .filter(|id| !id.is_empty())
}

/// `promptResponseFromXAi`.
fn prompt_response_from_xai(notification: &XAiPromptComplete) -> Value {
    let stop_reason = notification
        .stop_reason
        .as_deref()
        .filter(|reason| STOP_REASONS.contains(reason))
        .unwrap_or("end_turn");
    let mut meta = Map::from_iter([("sessionId".to_owned(), json!(notification.session_id))]);
    if let Some(prompt_id) = &notification.prompt_id {
        meta.insert("promptId".to_owned(), json!(prompt_id));
        meta.insert("requestId".to_owned(), json!(prompt_id));
    }
    if let Some(agent_result) = &notification.agent_result {
        meta.insert("agentResult".to_owned(), agent_result.clone());
    }
    json!({ "stopReason": stop_reason, "_meta": meta })
}

fn cancelled_response(session_id: &str, prompt_id: &str) -> Value {
    prompt_response_from_xai(&XAiPromptComplete {
        session_id: session_id.to_owned(),
        prompt_id: Some(prompt_id.to_owned()),
        stop_reason: Some("cancelled".to_owned()),
        agent_result: Some(Value::Null),
    })
}

/// `xAiPromptFailure`: Grok's completion can beat the prompt RPC error, so it carries the failure
/// in `agentResult`.
fn xai_prompt_failure(notification: &XAiPromptComplete) -> Option<AcpError> {
    let failure = |code, message: &str| AcpError {
        code,
        ..AcpError::invalid_params(message)
    };
    match notification.stop_reason.as_deref()? {
        "rate_limit" => Some(failure(
            X_AI_RATE_LIMITED_ERROR_CODE,
            "Grok usage limit reached. Try again later.",
        )),
        "error" => Some(AcpError {
            operation: Some("receive-response".to_owned()),
            cause: non_empty_string(notification.agent_result.as_ref()),
            ..failure(-32603, XAI_PROMPT_ERROR)
        }),
        _ => None,
    }
}

/// The message of the `XAiPromptFailureText` that is the cause of `error`. `AcpError.cause` is
/// text here, so the error [`xai_prompt_failure`] makes is told by its other members.
pub fn xai_prompt_failure_text(error: &AcpError) -> Option<&str> {
    let made_here = error.operation.as_deref() == Some("receive-response")
        && error.error_message == XAI_PROMPT_ERROR;
    error.cause.as_deref().filter(|_| made_here)
}

/// `PendingXAiPromptCompletion`.
struct PendingPrompt {
    session_id: String,
    prompt_id: String,
    settle: oneshot::Sender<PromptResult>,
}

#[derive(Default)]
struct PromptCompletions {
    pending: Mutex<Vec<PendingPrompt>>,
    completed: Mutex<Vec<String>>,
    session_notification_handlers: Mutex<HashMap<String, AcpNotificationHandler>>,
    next_id: AtomicU64,
}

impl PromptCompletions {
    /// `resolveXAiPromptCompletionFallback`.
    fn settle(&self, notification: &XAiPromptComplete) {
        if let Some(prompt_id) = &notification.prompt_id
            && lock(&self.completed).contains(prompt_id)
        {
            return;
        }
        let entry = {
            let mut pending = lock(&self.pending);
            let mut in_session = pending
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.session_id == notification.session_id);
            let index = match &notification.prompt_id {
                Some(prompt_id) => in_session.find(|(_, entry)| entry.prompt_id == *prompt_id),
                None => in_session.next().filter(|_| in_session.next().is_none()),
            }
            .map(|(index, _)| index);
            let Some(index) = index else { return };
            pending.remove(index)
        };
        let _ = entry.settle.send(match xai_prompt_failure(notification) {
            Some(failure) => Err(failure),
            None => Ok(prompt_response_from_xai(notification)),
        });
    }

    /// `rememberCompletedXAiPromptId`.
    fn remember(&self, prompt_id: &str) {
        let mut completed = lock(&self.completed);
        if completed.iter().any(|known| known == prompt_id) {
            return;
        }
        completed.push(prompt_id.to_owned());
        let excess = completed
            .len()
            .saturating_sub(COMPLETED_XAI_PROMPT_ID_LIMIT);
        completed.drain(..excess);
    }

    /// `abortPendingPromptCompletions`.
    fn abort_all(&self) {
        for entry in std::mem::take(&mut *lock(&self.pending)) {
            let response = cancelled_response(&entry.session_id, &entry.prompt_id);
            let _ = entry.settle.send(Ok(response));
        }
    }
}

/// `unregisterXAiPromptCompletionFallback` once the prompt ends or is dropped.
struct Registered<'a> {
    completions: &'a PromptCompletions,
    prompt_id: &'a str,
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        lock(&self.completions.pending).retain(|entry| entry.prompt_id != self.prompt_id);
    }
}

struct XAiPromptCompletionRuntime {
    runtime: AcpRuntimeRef,
    completions: Arc<PromptCompletions>,
}

/// `makeXAiPromptCompletionRuntime`.
pub async fn make_xai_prompt_completion_runtime(runtime: AcpRuntimeRef) -> AcpRuntimeRef {
    let completions = Arc::new(PromptCompletions::default());
    for method in [
        "x.ai/session/prompt_complete",
        "_x.ai/session/prompt_complete",
    ] {
        let completions = Arc::clone(&completions);
        let handler: AcpNotificationHandler = Arc::new(move |notification| {
            let decoded = decode_prompt_complete(&notification).ok_or_else(|| {
                AcpError::invalid_extension_payload(method, "XAiPromptCompleteNotification")
            });
            std::future::ready(decoded.map(|complete| completions.settle(&complete))).boxed()
        });
        runtime.handle_ext_notification(method, handler).await;
    }
    // Grok multiplexes session updates on extension methods that permit only one handler.
    for method in XAI_SESSION_NOTIFICATION_METHODS {
        let completions = Arc::clone(&completions);
        let handler: AcpNotificationHandler = Arc::new(move |notification| {
            if let Some(complete) = xai_prompt_complete_from_session_update(&notification) {
                completions.settle(&complete);
            }
            let next = lock(&completions.session_notification_handlers)
                .get(method)
                .cloned();
            match next {
                Some(next) => next(notification),
                None => std::future::ready(Ok(())).boxed(),
            }
        });
        runtime.handle_ext_notification(method, handler).await;
    }
    Arc::new(XAiPromptCompletionRuntime {
        runtime,
        completions,
    })
}

async fn prompt(
    runtime: AcpRuntimeRef,
    completions: Arc<PromptCompletions>,
    mut payload: Value,
    options: AcpPromptOptions,
) -> PromptResult {
    let started = runtime.start().await?;
    let ordinal = completions.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    let prompt_id = format!("t3-xai-prompt-{ordinal}");
    let (settle, settled) = oneshot::channel();
    lock(&completions.pending).push(PendingPrompt {
        session_id: started.session_id,
        prompt_id: prompt_id.clone(),
        settle,
    });
    let _registered = Registered {
        completions: &completions,
        prompt_id: &prompt_id,
    };
    if !payload["_meta"].is_object() {
        payload["_meta"] = json!({});
    }
    payload["_meta"]["promptId"] = json!(prompt_id);
    payload["_meta"]["requestId"] = json!(prompt_id);
    let answer = tokio::select! {
        biased;
        answer = runtime.prompt(payload, options) => answer,
        Ok(answer) = settled => answer,
    }?;
    completions.remember(prompt_id_from_response(&answer).unwrap_or(&prompt_id));
    Ok(answer)
}

impl AcpRuntime for XAiPromptCompletionRuntime {
    forward_acp_handlers!(runtime, own handle_ext_notification);

    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        if !XAI_SESSION_NOTIFICATION_METHODS.contains(&method) {
            return self.runtime.handle_ext_notification(method, handler);
        }
        lock(&self.completions.session_notification_handlers).insert(method.to_owned(), handler);
        std::future::ready(()).boxed()
    }
    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.initialize()
    }
    fn start(&self) -> BoxFuture<'static, Started> {
        self.runtime.start()
    }
    fn shared_process_key(&self) -> Option<String> {
        self.runtime.shared_process_key()
    }
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.runtime.get_events()
    }
    fn drain_events(&self) -> BoxFuture<'static, ()> {
        self.runtime.drain_events()
    }
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        self.runtime.get_mode_state()
    }
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        self.runtime.get_config_options()
    }
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        self.runtime.config_option_changes()
    }
    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.request(method, params)
    }
    fn load_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Started> {
        self.runtime.load_session(session_id, options)
    }
    fn resume_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Started> {
        self.runtime.resume_session(session_id, options)
    }
    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Started> {
        self.runtime.fork_session(session_id, options, meta)
    }
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.close_session()
    }
    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, PromptResult> {
        let (runtime, completions) = (Arc::clone(&self.runtime), Arc::clone(&self.completions));
        prompt(runtime, completions, payload, options).boxed()
    }
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        let (runtime, completions) = (Arc::clone(&self.runtime), Arc::clone(&self.completions));
        async move {
            // Cancellation must bypass start so it can reach a stalled runtime.
            completions.abort_all();
            runtime.cancel().await
        }
        .boxed()
    }
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        self.runtime.terminate_process_group()
    }
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.set_mode(mode_id)
    }
    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.set_session_model(model_id, meta)
    }
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        self.runtime.set_model(model)
    }
    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.runtime.set_config_option(config_id, value, options)
    }
    fn dispose(&self) -> BoxFuture<'static, ()> {
        self.runtime.dispose()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_acp::server_adapter::acp_session_test_support::{
        RecordingRuntime, ScriptedPrompt,
    };
    use crate::provider_acp::server_adapter::acp_wire_test_support::{settle, soon};
    use crate::provider_acp::server_adapter::node_status::AcpDeferred;

    /// A runtime whose first `start` answers and whose prompt never does.
    fn hung_runtime() -> Arc<RecordingRuntime> {
        let base = Arc::new(RecordingRuntime::default());
        let started: Started = Ok(AcpSessionRuntimeStartResult {
            session_id: "root-session".to_owned(),
            initialize_result: json!({}),
            session_setup_result: json!({}),
        });
        base.calls.queue("start", started);
        lock(&base.prompts).push_back(ScriptedPrompt {
            updates: vec![],
            permission: None,
            gate: Some(AcpDeferred::new()),
            answer: Ok(json!({})),
            outlives_exit: false,
        });
        base
    }

    async fn hung_prompt(
        base: &Arc<RecordingRuntime>,
    ) -> (AcpRuntimeRef, tokio::task::JoinHandle<PromptResult>) {
        let runtime = make_xai_prompt_completion_runtime(base.clone()).await;
        let answer = runtime.prompt(
            json!({ "prompt": [{ "type": "text", "text": "hi" }] }),
            AcpPromptOptions::default(),
        );
        let fiber = tokio::spawn(answer);
        settle().await;
        (runtime, fiber)
    }

    async fn notify(base: &RecordingRuntime, method: &str, notification: Value) {
        let handler = lock(&base.ext_notification_handlers).get(method).cloned();
        handler.expect("a handler")(notification).await.unwrap();
    }

    // xaiAcpExtension.test.ts:1278 "settles a hung prompt from a root-session prompt_complete
    // notification"
    #[tokio::test]
    async fn settles_a_hung_prompt_from_a_root_session_prompt_complete_notification() {
        let base = hung_runtime();
        let (_runtime, fiber) = hung_prompt(&base).await;
        notify(
            &base,
            "x.ai/session/prompt_complete",
            json!({ "sessionId": "root-session", "stopReason": "end_turn" }),
        )
        .await;
        let response = soon(fiber).await.unwrap().unwrap();
        assert_eq!(response["stopReason"], "end_turn");
        assert!(
            lock(&base.ext_notification_handlers).contains_key("_x.ai/session/prompt_complete")
        );
    }

    // xaiAcpExtension.test.ts:1320 "fails a hung prompt from an xAI rate-limit completion (#8358)"
    #[tokio::test]
    async fn fails_a_hung_prompt_from_an_xai_rate_limit_completion() {
        let base = hung_runtime();
        let (_runtime, fiber) = hung_prompt(&base).await;
        notify(
            &base,
            "x.ai/session/prompt_complete",
            json!({ "sessionId": "root-session", "stopReason": "rate_limit" }),
        )
        .await;
        let error = soon(fiber).await.unwrap().unwrap_err();
        assert_eq!(error.tag(), "AcpRequestError");
        assert_eq!(error.code, -32003);
        assert_eq!(
            error.error_message,
            "Grok usage limit reached. Try again later."
        );
    }

    // xaiAcpExtension.test.ts:1399 "settles a hung prompt from released
    // _x.ai/session_notification turns"
    #[tokio::test]
    async fn settles_a_hung_prompt_from_released_session_notification_turns() {
        let base = hung_runtime();
        let (_runtime, fiber) = hung_prompt(&base).await;
        notify(
            &base,
            "_x.ai/session_notification",
            json!({
                "sessionId": "root-session",
                "update": {
                    "sessionUpdate": "turn_completed",
                    "prompt_id": "t3-xai-prompt-1",
                    "stop_reason": "end_turn",
                },
            }),
        )
        .await;
        let response = soon(fiber).await.unwrap().unwrap();
        assert_eq!(response["stopReason"], "end_turn");
        assert!(lock(&base.ext_notification_handlers).contains_key("_x.ai/session/update"));
    }

    // xaiAcpExtension.test.ts:1445 "injects promptId and requestId into prompt _meta"
    #[tokio::test]
    async fn injects_prompt_id_and_request_id_into_prompt_meta() {
        let base = hung_runtime();
        lock(&base.prompts).clear();
        let answer: PromptResult = Ok(json!({ "stopReason": "end_turn" }));
        base.calls.queue("prompt", answer);
        let runtime = make_xai_prompt_completion_runtime(base.clone()).await;
        let payload = json!({ "prompt": [], "_meta": { "kept": true } });
        soon(runtime.prompt(payload, AcpPromptOptions::default()))
            .await
            .unwrap();
        assert_eq!(
            *lock(&base.sent),
            [(
                "prompt",
                json!({
                    "prompt": [],
                    "_meta": {
                        "kept": true,
                        "promptId": "t3-xai-prompt-1",
                        "requestId": "t3-xai-prompt-1",
                    },
                })
            )]
        );
    }

    // xaiAcpExtension.test.ts:1470 "cancels pending completions without restarting a stalled
    // runtime"
    #[tokio::test]
    async fn cancels_pending_completions_without_restarting_a_stalled_runtime() {
        let base = hung_runtime();
        let cancelled: Result<(), AcpError> = Ok(());
        base.calls.queue("cancel", cancelled);
        let (runtime, fiber) = hung_prompt(&base).await;
        soon(runtime.cancel()).await.unwrap();
        // A second `start` would panic: only one answer is queued.
        assert_eq!(base.calls.calls(), ["start", "prompt", "cancel"]);
        let response = soon(fiber).await.unwrap().unwrap();
        assert_eq!(response["stopReason"], "cancelled");
    }

    #[tokio::test]
    async fn carries_the_text_of_a_failed_turn_and_unregisters_the_prompt() {
        let base = hung_runtime();
        let (runtime, fiber) = hung_prompt(&base).await;
        // Another session, an unknown prompt and a background wake leave the prompt open.
        for (session_id, prompt_id) in [("other", None), ("root-session", Some("unknown"))] {
            let mut notification = json!({ "sessionId": session_id, "stopReason": "error" });
            if let Some(prompt_id) = prompt_id {
                notification["promptId"] = json!(prompt_id);
            }
            notify(&base, "x.ai/session/prompt_complete", notification).await;
        }
        settle().await;
        assert!(!fiber.is_finished());
        notify(
            &base,
            "x.ai/session/prompt_complete",
            json!({ "sessionId": "root-session", "stopReason": "error", "agentResult": " Boom " }),
        )
        .await;
        let error = soon(fiber).await.unwrap().unwrap_err();
        assert_eq!(error.code, -32603);
        assert_eq!(error.error_message, "Grok ended the turn with an error.");
        assert_eq!(xai_prompt_failure_text(&error), Some("Boom"));
        drop(runtime);
    }

    #[tokio::test]
    async fn passes_session_notifications_on_to_the_registered_handler() {
        let base = Arc::new(RecordingRuntime::default());
        let runtime = make_xai_prompt_completion_runtime(base.clone()).await;
        let notices = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&notices);
        register_xai_subagent_finished(
            &runtime,
            Arc::new(move |notice| {
                lock(&seen).push(notice);
                std::future::ready(()).boxed()
            }),
        )
        .await;
        let finished = json!({
            "sessionId": "root",
            "update": {
                "sessionUpdate": "subagent_finished",
                "child_session_id": "child",
                "status": "completed",
                "output": "Done",
            },
        });
        notify(&base, "_x.ai/session/update", finished).await;
        assert_eq!(
            *lock(&notices),
            [AcpSubagentNotice {
                session_id: "root".to_owned(),
                child_session_id: "child".to_owned(),
                status: AcpSubagentStatus::Completed,
                result: Some("Done".to_owned()),
            }]
        );
    }

    #[test]
    fn keeps_the_last_completed_prompt_ids() {
        let completions = PromptCompletions::default();
        for ordinal in 0..130 {
            completions.remember(&format!("prompt-{ordinal}"));
        }
        completions.remember("prompt-129");
        let completed = lock(&completions.completed);
        assert_eq!(completed.len(), COMPLETED_XAI_PROMPT_ID_LIMIT);
        assert_eq!(completed[0], "prompt-2");
    }
}
