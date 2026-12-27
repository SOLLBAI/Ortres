#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2RollbackThreadInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2StopSubagentInput,
    ProviderAdapterV2SubagentOutcome, ProviderAdapterV2ThreadSnapshot,
};
use pretty_assertions::assert_eq;

use super::*;
use crate::provider_session_manager::{
    DetachProviderSessionInput, ForgetLoadedProviderThreadInput, OpenProviderSessionInput,
    ProviderSessionManagerV2Result, ReleaseProviderSessionInput, ReleaseUnlessBusyInput,
};

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;
type Hook<I, T> =
    Box<dyn Fn(I) -> BoxFuture<'static, Result<T, ProviderAdapterV2Error>> + Send + Sync>;

fn answered<T: Send + 'static>(value: T) -> Answer<T> {
    Box::pin(async move { Ok(value) })
}

/// A provider session that records what it is asked and answers from its hooks.
#[derive(Default)]
pub(crate) struct FakeRuntime {
    pub(crate) responses: Mutex<Vec<ProviderAdapterV2RuntimeRequestResponseInput>>,
    pub(crate) steered: Mutex<Vec<ProviderAdapterV2SteerInput>>,
    pub(crate) interrupted: Mutex<Vec<ProviderAdapterV2InterruptInput>>,
    pub(crate) titles: Mutex<Vec<ProviderAdapterV2ApplyThreadTitleInput>>,
    pub(crate) selections: Mutex<Vec<ProviderAdapterV2ApplyModelSelectionInput>>,
    pub(crate) on_respond: Option<Hook<ProviderAdapterV2RuntimeRequestResponseInput, ()>>,
    pub(crate) on_steer: Option<Hook<ProviderAdapterV2SteerInput, ()>>,
    pub(crate) on_interrupt: Option<Hook<ProviderAdapterV2InterruptInput, ()>>,
    pub(crate) on_stop_subagent:
        Option<Hook<ProviderAdapterV2StopSubagentInput, Option<ProviderAdapterV2SubagentOutcome>>>,
    pub(crate) on_rollback:
        Option<Hook<ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2ThreadSnapshot>>,
}

impl ProviderAdapterV2SessionRuntime for FakeRuntime {
    fn instance_id(&self) -> &str {
        "codex"
    }

    fn driver(&self) -> &str {
        "codex"
    }

    fn provider_session_id(&self) -> &str {
        "provider-session:fake"
    }

    fn provider_session(&self) -> Value {
        Value::Null
    }

    fn events(
        &self,
    ) -> BoxStream<
        'static,
        Result<ortres_provider::adapter_event::ProviderAdapterV2Event, ProviderAdapterV2Error>,
    > {
        Box::pin(futures::stream::empty())
    }

    fn ensure_thread(&self, _input: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        panic!("unused ensureThread")
    }

    fn resume_thread(&self, _input: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        panic!("unused resumeThread")
    }

    fn start_turn(&self, _input: ProviderAdapterV2TurnInput) -> Answer<()> {
        panic!("unused startTurn")
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Answer<()> {
        self.steered.lock().unwrap().push(input.clone());
        (self.on_steer.as_ref()).map_or_else(|| answered(()), |hook| hook(input))
    }

    fn apply_model_selection(
        &self,
        input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<Answer<()>> {
        self.selections.lock().unwrap().push(input);
        Some(answered(()))
    }

    fn apply_thread_title(
        &self,
        input: ProviderAdapterV2ApplyThreadTitleInput,
    ) -> Option<Answer<()>> {
        self.titles.lock().unwrap().push(input);
        Some(answered(()))
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        self.interrupted.lock().unwrap().push(input.clone());
        (self.on_interrupt.as_ref()).map_or_else(|| answered(()), |hook| hook(input))
    }

    fn stop_subagent(
        &self,
        input: ProviderAdapterV2StopSubagentInput,
    ) -> Option<Answer<Option<ProviderAdapterV2SubagentOutcome>>> {
        self.on_stop_subagent.as_ref().map(|hook| hook(input))
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        self.responses.lock().unwrap().push(input.clone());
        (self.on_respond.as_ref()).map_or_else(|| answered(()), |hook| hook(input))
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        panic!("unused readThreadSnapshot")
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        (self.on_rollback.as_ref()).expect("unused rollbackThread")(input)
    }

    fn fork_thread(&self, _input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        panic!("unused forkThread")
    }
}

/// Runs on each `open`, which then answers the live runtime.
pub(crate) type OpenHook =
    Box<dyn Fn(&OpenProviderSessionInput) -> ProviderSessionManagerV2Result<()> + Send>;

/// A session manager that holds one live session.
pub(crate) struct FakeSessions {
    pub(crate) live_session_id: String,
    pub(crate) runtime: Arc<FakeRuntime>,
    pub(crate) lookups: Mutex<Vec<String>>,
    pub(crate) on_open: Mutex<Option<OpenHook>>,
}

impl FakeSessions {
    pub(crate) fn new(live_session_id: &str, runtime: FakeRuntime) -> Arc<Self> {
        Arc::new(Self {
            live_session_id: live_session_id.to_owned(),
            runtime: Arc::new(runtime),
            lookups: Mutex::default(),
            on_open: Mutex::default(),
        })
    }
}

impl ProviderSessionManagerV2Shape for FakeSessions {
    fn shutdown(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn open(
        &self,
        input: OpenProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>>
    {
        let hook = self.on_open.lock().unwrap();
        let opened = (hook.as_ref()).expect("unused open")(&input);
        let runtime = Arc::clone(&self.runtime) as Arc<dyn ProviderAdapterV2SessionRuntime>;
        Box::pin(async move { opened.map(|()| runtime) })
    }

    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<
        'static,
        ProviderSessionManagerV2Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>>,
    > {
        self.lookups
            .lock()
            .unwrap()
            .push(provider_session_id.to_owned());
        let runtime = (provider_session_id == self.live_session_id)
            .then(|| Arc::clone(&self.runtime) as Arc<dyn ProviderAdapterV2SessionRuntime>);
        Box::pin(async move { Ok(runtime) })
    }

    fn is_live(&self, provider_session_id: &str) -> bool {
        provider_session_id == self.live_session_id
    }

    fn close(&self, _: &str) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn close_instance(&self, _: &str) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn release(
        &self,
        _: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn detach(
        &self,
        _: DetachProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn release_unless_busy(
        &self,
        _: ReleaseUnlessBusyInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn other_working_threads(&self, _: &str, _: &str) -> BoxFuture<'static, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    fn forget_loaded_provider_thread(&self, _: ForgetLoadedProviderThreadInput) {}

    fn subscribe_prompt_suggestion(&self, _: &str) -> BoxStream<'static, Option<Value>> {
        Box::pin(futures::stream::empty())
    }
}

const THREAD: &str = "thread-runtime-request-expired";
const SESSION: &str = "provider-session-runtime-request-expired";
const REQUEST: &str = "request-expired";

struct OneRequest(Option<Value>);

impl RuntimeRequestProjections for OneRequest {
    fn get_runtime_request<'a>(
        &'a self,
        _thread_id: &'a str,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, ControlReadError>> {
        let request = self.0.clone().filter(|request| request["id"] == request_id);
        Box::pin(async move { Ok(request) })
    }
}

fn request(status: &str) -> Value {
    json!({
        "id": REQUEST,
        "nodeId": "node-runtime-request-expired",
        "providerTurnId": null,
        "nativeRequestRef": null,
        "kind": "command",
        "status": status,
        "responseCapability": { "type": "live", "providerSessionId": SESSION },
        "createdAt": "2026-07-29T00:00:00.000Z",
        "resolvedAt": "2026-07-29T00:00:01.000Z",
    })
}

fn respond_input() -> RuntimeRequestRespondInput {
    RuntimeRequestRespondInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: SESSION.to_owned(),
        request_id: REQUEST.to_owned(),
        decision: Some(ProviderApprovalDecision::Decline),
        feedback: Some("Use an explicit path.".to_owned()),
        answers: None,
    }
}

async fn respond(
    stored: Option<Value>,
    sessions: &Arc<FakeSessions>,
) -> Result<(), RuntimeRequestResponseExecutionError> {
    let service = layer(Arc::new(OneRequest(stored)), sessions.clone());
    service.respond(respond_input()).await
}

async fn responds_only_to_resolved_requests_and_preserves_feedback(status: &str) {
    let sessions = FakeSessions::new(SESSION, FakeRuntime::default());
    let response = respond(Some(request(status)), &sessions).await;
    let calls = sessions.runtime.responses.lock().unwrap().clone();
    if status == "resolved" {
        response.unwrap();
        assert_eq!(
            calls,
            [ProviderAdapterV2RuntimeRequestResponseInput {
                request_id: REQUEST.to_owned(),
                decision: Some(ProviderApprovalDecision::Decline),
                feedback: Some("Use an explicit path.".to_owned()),
                answers: None,
            }]
        );
        return;
    }
    let error = response.unwrap_err();
    assert_eq!(error.reason.as_str(), "request-not-ready");
    assert_eq!(
        error.to_string(),
        format!(
            "Runtime request {REQUEST} on thread {THREAD} is not ready for response execution."
        )
    );
    assert_eq!(error.cause, None);
    assert!(sessions.lookups.lock().unwrap().is_empty());
    assert!(calls.is_empty());
}

#[tokio::test]
async fn responds_only_to_resolved_requests_and_preserves_feedback_expired() {
    responds_only_to_resolved_requests_and_preserves_feedback("expired").await;
}

#[tokio::test]
async fn responds_only_to_resolved_requests_and_preserves_feedback_resolved() {
    responds_only_to_resolved_requests_and_preserves_feedback("resolved").await;
}

#[tokio::test]
async fn refuses_a_request_that_no_live_session_can_take() {
    use RuntimeRequestFailureReason as Reason;

    let sessions = FakeSessions::new(SESSION, FakeRuntime::default());
    let missing = respond(None, &sessions).await.unwrap_err();
    assert_eq!(missing.reason, Reason::RequestMissing);

    let mut other_session = request("resolved");
    other_session["responseCapability"]["providerSessionId"] = json!("another");
    let mut not_live = request("resolved");
    not_live["responseCapability"] = json!({ "type": "message" });
    for stored in [other_session, not_live] {
        let error = respond(Some(stored), &sessions).await.unwrap_err();
        assert_eq!(error.reason, Reason::RequestNotResumable);
    }
    assert!(sessions.lookups.lock().unwrap().is_empty());

    let released = FakeSessions::new("another", FakeRuntime::default());
    let error = respond(Some(request("resolved")), &released)
        .await
        .unwrap_err();
    assert_eq!(error.reason, Reason::ProviderSessionNotActive);
}

#[tokio::test]
async fn wraps_a_provider_failure_with_its_cause() {
    let failure = ProviderAdapterV2Error::RuntimeRequestResponse {
        driver: "codex".to_owned(),
        request_id: REQUEST.to_owned(),
        cause: None,
    };
    let raised = failure.clone();
    let sessions = FakeSessions::new(
        SESSION,
        FakeRuntime {
            on_respond: Some(Box::new(move |_| {
                let raised = raised.clone();
                Box::pin(async move { Err(raised) })
            })),
            ..FakeRuntime::default()
        },
    );
    let error = respond(Some(request("resolved")), &sessions)
        .await
        .unwrap_err();
    assert_eq!(error.reason, RuntimeRequestFailureReason::UnexpectedFailure);
    assert_eq!(error.cause, Some(RunExecutionCause(failure.to_cause())));
}
