//! The services `makeAntigravityAdapterV2` reads, on a clock moved by hand, and one open session.

use std::future::ready;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::{FutureExt, StreamExt};
use ortres_provider::provider_acp::server_adapter::acp_mcp_call_launcher::AcpMcpContext;
use ortres_provider::provider_acp::server_adapter::acp_runtime::AcpSharedProcessPool;
use ortres_provider::provider_acp::server_adapter::acp_session::{
    AcpIdAllocator, AcpSessionHost, T3AcpInstructionState,
};
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2OpenSessionInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2EventStream, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_mcp_provider_sessions::{
    McpProviderSessions, make as make_mcp_sessions,
};

use super::super::*;
use super::mock_agent::Agent;

/// A clock moved by hand. `sleep` ends when `advance` reaches it.
#[derive(Default)]
pub(super) struct TestHost {
    now: Mutex<i64>,
    sleepers: Mutex<Vec<(i64, AcpDeferred)>>,
    uuids: AtomicU64,
    pub attachments_dir: String,
}

impl TestHost {
    fn next_wake(&self) -> Option<Duration> {
        let now = *lock(&self.now);
        let until = lock(&self.sleepers).iter().map(|(until, _)| *until).min()?;
        Some(Duration::from_millis(
            u64::try_from(until - now).unwrap_or(0),
        ))
    }

    fn advance(&self, duration: Duration) {
        let now = {
            let mut now = lock(&self.now);
            *now += i64::try_from(duration.as_millis()).expect("a short step");
            *now
        };
        lock(&self.sleepers).retain(|(until, done)| {
            if *until <= now {
                done.succeed(());
            }
            *until > now
        });
    }
}

impl AcpSessionHost for TestHost {
    fn now_ms(&self) -> i64 {
        *lock(&self.now)
    }
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let done = AcpDeferred::new();
        let until = self.now_ms() + i64::try_from(duration.as_millis()).unwrap_or(i64::MAX / 2);
        lock(&self.sleepers).push((until, done.clone()));
        async move { done.wait().await }.boxed()
    }
    fn random_uuid(&self) -> String {
        format!("uuid-{}", self.uuids.fetch_add(1, Ordering::SeqCst) + 1)
    }
    fn cwd(&self) -> String {
        "/process".to_owned()
    }
    fn href(&self, url: &str) -> Option<String> {
        Some(url.to_owned())
    }
    fn log_info(&self, _message: &str, _annotations: Value) {}
    fn log_warning(&self, _message: &str, _annotations: Value) {}
    fn log_error(&self, _message: &str, _annotations: Value) {}
    fn t3_acp_prompt_with_instructions(
        &self,
        prompt: &str,
        _state: T3AcpInstructionState,
        _previous_state: Option<T3AcpInstructionState>,
        _user_request_first: bool,
    ) -> String {
        prompt.to_owned()
    }
    fn resolve_attachment_path(&self, attachment: &Value) -> Option<String> {
        let id = attachment["id"].as_str()?;
        let extension = Path::new(attachment["name"].as_str()?)
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        Some(
            Path::new(&self.attachments_dir)
                .join(format!("{id}{extension}"))
                .to_string_lossy()
                .into_owned(),
        )
    }
    fn resolve_extracted_text_path(&self, _path: &str) -> Option<String> {
        None
    }
    fn read_mcp_context(&self, _thread_id: Option<String>) -> BoxFuture<'static, AcpMcpContext> {
        ready(AcpMcpContext::default()).boxed()
    }
    fn read_capabilities(&self) -> BoxFuture<'static, Value> {
        ready(json!({})).boxed()
    }
}

struct TestIds;

impl AcpIdAllocator for TestIds {
    fn node_from_provider_item(&self, _driver: &str, native_item_id: &str) -> String {
        format!("node:{native_item_id}")
    }
    fn message_from_provider_item(&self, _driver: &str, native_item_id: &str) -> String {
        format!("message:{native_item_id}")
    }
    fn turn_item_from_provider_item(&self, _driver: &str, native_item_id: &str) -> String {
        format!("item:{native_item_id}")
    }
    fn provider_turn(&self, _driver: &str, native_turn_id: &str) -> String {
        format!("turn:{native_turn_id}")
    }
    fn provider_thread(&self, _driver: &str, _instance: &str, native_thread_id: &str) -> String {
        format!("provider-thread:{native_thread_id}")
    }
    fn subagent_thread(&self, _driver: &str, _instance: &str, native_thread_id: &str) -> String {
        format!("child-thread:{native_thread_id}")
    }
    fn approval_node(&self, request_id: &str) -> String {
        format!("approval-node:{request_id}")
    }
    fn approval_turn_item(&self, request_id: &str) -> String {
        format!("approval-item:{request_id}")
    }
    fn allocate_plan(&self, _thread_id: &str, run_id: &str, _driver: &str) -> String {
        format!("plan:{run_id}")
    }
    fn allocate_runtime_request(
        &self,
        _driver: &str,
        _provider_turn_id: &str,
        native_request_id: &str,
    ) -> String {
        format!("request:{native_request_id}")
    }
}

struct NoPool;

impl AcpSharedProcessPool for NoPool {
    fn can_join(&self, _key: &str, _cwd: &str) -> bool {
        false
    }
}

pub(super) async fn settle() {
    for _ in 0..300 {
        tokio::task::yield_now().await;
    }
}

/// Fails a test that would hang.
pub(super) async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("the session did not get there")
}

pub(super) struct Env {
    pub host: Arc<TestHost>,
    pub mcp_sessions: McpProviderSessions,
    /// A temp folder of the test; its `attachments` folder is the host's.
    pub state: tempfile::TempDir,
}

impl Env {
    pub fn new() -> Self {
        let state = tempfile::tempdir().expect("a temp folder");
        let attachments = state.path().join("attachments");
        std::fs::create_dir_all(&attachments).expect("the attachments folder");
        Self {
            host: Arc::new(TestHost {
                attachments_dir: attachments.to_string_lossy().into_owned(),
                ..TestHost::default()
            }),
            mcp_sessions: make_mcp_sessions(),
            state,
        }
    }

    /// `TestClock.adjust`: every sleeper on the way wakes at its own time.
    pub async fn advance(&self, duration: Duration) {
        let mut left = duration;
        settle().await;
        while !left.is_zero() {
            let step = self.host.next_wake().map_or(left, |wake| wake.min(left));
            self.host.advance(step);
            left -= step;
            settle().await;
        }
    }

    pub fn services(&self) -> AcpAdapterV2Services {
        let path = self.state.path().to_string_lossy().into_owned();
        AcpAdapterV2Services {
            host: self.host.clone(),
            paths: ProviderHostPaths {
                cwd: path.clone(),
                base_dir: path.clone(),
                state_dir: path.clone(),
                provider_status_cache_dir: path,
                attachments_dir: self.host.attachments_dir.clone(),
            },
            id_allocator: Arc::new(TestIds),
            mcp_sessions: self.mcp_sessions.clone(),
            client_terminals: AcpClientTerminalsServices::live(),
            make_shared_process_pool: Arc::new(|_| Arc::new(NoPool)),
        }
    }

    pub fn options(&self, agent: &Agent) -> AntigravityAdapterV2Options {
        AntigravityAdapterV2Options {
            instance_id: "antigravity".to_owned(),
            self_invocation: SelfInvocation {
                command: "t3".to_owned(),
                entrypoint: None,
            },
            make_runtime: agent.make_runtime(),
            with_process: Arc::new(|_, task| async move { Ok(task.await) }.boxed()),
            default_model: Arc::new(|| async { None }.boxed()),
            supports_native_goals: None,
            on_session_started: None,
            on_session_event: None,
            native_logging: None,
            continuation_requests: None,
            profile_directory: None,
            attachments_dir: self.host.attachments_dir.clone(),
        }
    }

    pub async fn adapter(&self, agent: &Agent) -> AcpAdapterV2 {
        make_antigravity_adapter_v2(self.options(agent), self.services()).await
    }
}

pub(super) fn selection(options: &[(&str, &str)]) -> ModelSelection {
    let mut selection = json!({ "instanceId": "antigravity", "model": "gemini-test-low" });
    if !options.is_empty() {
        selection["options"] = options
            .iter()
            .map(|(id, value)| json!({ "id": id, "value": value }))
            .collect();
    }
    serde_json::from_value(selection).expect("a model selection")
}

pub(super) fn policy(cwd: &str) -> Value {
    json!({ "runtimeMode": "full-access", "interactionMode": "default", "cwd": cwd })
}

pub(super) fn process_cwd() -> String {
    std::env::current_dir()
        .expect("a working folder")
        .to_string_lossy()
        .into_owned()
}

pub(super) fn open_input(
    thread_id: &str,
    model_selection: ModelSelection,
    runtime_policy: Value,
) -> ProviderAdapterV2OpenSessionInput {
    serde_json::from_value(json!({
        "threadId": thread_id,
        "providerSessionId": format!("provider-session-{thread_id}"),
        "modelSelection": model_selection,
        "runtimePolicy": runtime_policy,
    }))
    .expect("an open-session input")
}

pub(super) struct Session {
    pub runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    events: ProviderAdapterV2EventStream,
    pub provider_thread: Value,
    pub thread_id: String,
    pub cwd: String,
}

impl Session {
    /// `openSession` and `ensureThread` in `cwd`.
    pub async fn open(adapter: &AcpAdapterV2, thread_id: &str, cwd: &str) -> Self {
        let runtime =
            soon(adapter.open_session(open_input(thread_id, selection(&[]), policy(cwd))))
                .await
                .expect("the session opens");
        Self::of(runtime, thread_id, cwd, policy(cwd)).await
    }

    pub async fn of(
        runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
        thread_id: &str,
        cwd: &str,
        runtime_policy: Value,
    ) -> Self {
        let events = runtime.events();
        let provider_thread = soon(runtime.ensure_thread(ProviderAdapterV2EnsureThreadInput {
            thread_id: thread_id.to_owned(),
            title: None,
            model_selection: selection(&[]),
            runtime_policy: serde_json::from_value(runtime_policy).expect("a runtime policy"),
            provider_session_id: None,
            existing_provider_thread: None,
            force_new_native_thread: None,
        }))
        .await
        .expect("the thread starts");
        Self {
            runtime,
            events,
            provider_thread: serde_json::to_value(provider_thread).expect("a provider thread"),
            thread_id: thread_id.to_owned(),
            cwd: cwd.to_owned(),
        }
    }

    /// The JSON of a turn, to change before [`Session::start_input`].
    pub fn turn(&self, ordinal: u64, text: &str, continuation: bool) -> Value {
        let (created_by, source) = if continuation {
            ("agent", "provider")
        } else {
            ("user", "web")
        };
        json!({
            "appThread": { "id": self.thread_id, "title": "Antigravity" },
            "threadId": self.thread_id,
            "runId": format!("run-{ordinal}"),
            "runOrdinal": ordinal,
            "providerTurnOrdinal": ordinal,
            "attemptId": format!("attempt-{ordinal}"),
            "rootNodeId": format!("node-{ordinal}"),
            "providerThread": self.provider_thread,
            "message": {
                "messageId": format!("message-{ordinal}"),
                "text": text,
                "attachments": [],
                "createdBy": created_by,
                "creationSource": source,
            },
            "modelSelection": selection(&[]),
            "runtimePolicy": policy(&self.cwd),
        })
    }

    pub fn input(turn: Value) -> ProviderAdapterV2TurnInput {
        serde_json::from_value(turn).expect("a turn input")
    }

    pub async fn start_input(&self, turn: Value) {
        soon(self.runtime.start_turn(Self::input(turn)))
            .await
            .expect("the turn starts");
    }

    pub async fn start(&self, ordinal: u64, continuation: bool) {
        self.start_input(self.turn(ordinal, "chart the throughput", continuation))
            .await;
    }

    pub async fn next(&mut self) -> Value {
        let event = soon(self.events.next())
            .await
            .expect("the stream stays open")
            .expect("an event");
        serde_json::to_value(event).expect("an event")
    }

    pub async fn until(&mut self, done: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            seen.push(self.next().await);
            if seen.last().is_some_and(&done) {
                return seen;
            }
        }
    }

    pub async fn through_terminal(&mut self) -> Vec<Value> {
        self.until(|event| event["type"] == "turn.terminal").await
    }

    /// The reply before `end_turn` closes when the prompt settles, held open or not.
    pub async fn through_prompt_settled(&mut self) -> Vec<Value> {
        self.until(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "assistant_message"
                && event["turnItem"]["status"] == "completed"
        })
        .await
    }
}

/// The last `turn_item.updated` of the native call.
pub(super) fn last_item<'a>(events: &'a [Value], native_id: &str) -> Option<&'a Value> {
    events
        .iter()
        .rev()
        .find(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == native_id
        })
        .map(|event| &event["turnItem"])
}

pub(super) fn subagent_statuses(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["type"] == "subagent.updated")
        .filter_map(|event| event["subagent"]["status"].as_str().map(str::to_owned))
        .collect()
}

pub(super) fn provider_turn_id(events: &[Value]) -> String {
    events
        .iter()
        .find(|event| event["type"] == "provider_turn.updated")
        .and_then(|event| event["providerTurn"]["id"].as_str())
        .expect("the turn must start")
        .to_owned()
}
