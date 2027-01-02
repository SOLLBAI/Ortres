//! A Codex app-server that follows a script, as `packages/effect-codex-app-server/src/replay.ts`
//! does, and the session under test on the other side of it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::codex_app_server::client::{CodexAppServerClientOptions, make};
use ortres_provider::codex_app_server::errors::CodexAppServerError;
use ortres_provider::codex_app_server::stdio::make_child_stdio;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    PromptSuggestionsFlag, ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2TurnInput,
    ProviderApprovalDecision, ProviderInteractionMode, RuntimeMode,
};
use ortres_provider::provider_core::server_id_allocator::{IdAllocatorV2, derive};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2UnloadThreadInput;
use ortres_provider::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequest, ProviderContinuationRequests,
};
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_mcp_provider_sessions::{self, McpProviderSessions};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream};
use tokio::sync::{Notify, watch};

use super::super::{CodexAdapterV2, CodexAdapterV2Options, CodexSession};
use crate::preview::port_scanner::discovery::{AgentCommandStopWatcher, Registration};
use crate::provider::codex_app_server_client_factory::{
    CodexAppServerClientFactory, CodexAppServerOpenInput, CodexAppServerSession,
    CodexAppServerSettings,
};

pub const THREAD_TITLE: &str = "Codex continuation test";
pub const THREAD_ENV_KEY: &str = "shell_environment_policy.set.ORTRES_THREAD_ID";

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `CodexAppServerReplayEntry`.
#[derive(Debug, Clone)]
pub enum Entry {
    Expect(Value),
    Emit {
        label: String,
        frame: Value,
    },
    /// The streams of the app-server end.
    Exit,
}

pub fn emit(label: &str, frame: Value) -> Entry {
    Entry::Emit {
        label: label.to_owned(),
        frame,
    }
}

pub fn expect(id: u64, method: &str, params: Value) -> Entry {
    Entry::Expect(json!({ "id": id, "method": method, "params": params }))
}

pub fn answer(id: u64, method: &str, result: Value) -> Entry {
    emit(method, json!({ "id": id, "result": result }))
}

pub fn refuse(id: u64, method: &str, code: i64, message: &str) -> Entry {
    emit(
        method,
        json!({ "id": id, "error": { "code": code, "message": message } }),
    )
}

pub fn notify(method: &str, params: Value) -> Entry {
    emit(method, json!({ "method": method, "params": params }))
}

/// A request that Codex makes of its client. Its id has nothing to do with the client's own ids.
pub fn ask(id: u64, method: &str, params: Value) -> Entry {
    emit(
        method,
        json!({ "id": id, "method": method, "params": params }),
    )
}

/// The client's answer to an [`ask`].
pub fn reply(id: u64, result: Value) -> Entry {
    Entry::Expect(json!({ "id": id, "result": result }))
}

/// Changes the policies that `turn/start` must carry.
pub fn with_turn_policy(mut entry: Entry, approval_policy: &str, sandbox: &str) -> Entry {
    if let Entry::Expect(frame) = &mut entry {
        frame["params"]["approvalPolicy"] = json!(approval_policy);
        frame["params"]["sandboxPolicy"] = json!({ "type": sandbox });
    }
    entry
}

/// The same entry under another label, for a gate to tell it apart.
pub fn labelled(label: &str, entry: Entry) -> Entry {
    match entry {
        Entry::Emit { frame, .. } => emit(label, frame),
        other => other,
    }
}

/// A request of the client and its answer: the whole frame but the id.
pub fn exchange(id: u64, method: &str, params: Value, answer: Value) -> [Entry; 2] {
    let mut frame = answer;
    frame["id"] = json!(id);
    [expect(id, method, params), emit(method, frame)]
}

/// `withReplayRequestId`.
pub fn with_id(entry: &Entry, id: u64) -> Entry {
    let mut entry = entry.clone();
    if let Entry::Expect(frame) | Entry::Emit { frame, .. } = &mut entry {
        frame["id"] = json!(id);
    }
    entry
}

/// `makeCodexReplayTurn`.
pub fn replay_turn(id: &str, status: &str) -> Value {
    let completed_at = if status == "inProgress" {
        Value::Null
    } else {
        json!(1_782_622_450)
    };
    json!({
        "id": id,
        "items": [],
        "itemsView": "notLoaded",
        "status": status,
        "error": null,
        "startedAt": 1_782_622_440,
        "completedAt": completed_at,
        "durationMs": null,
    })
}

pub fn turn_completed(native_thread_id: &str, native_turn_id: &str, status: &str) -> Entry {
    notify(
        "turn/completed",
        json!({ "threadId": native_thread_id, "turn": replay_turn(native_turn_id, status) }),
    )
}

/// `CODEX_THREAD_CONFIG`.
pub fn thread_config() -> Value {
    json!({
        "tools.update_plan.enabled": true,
        "mcp_optional_startup_grace_ms": 10_000,
        "features.concurrent_reasoning_summaries": true,
    })
}

/// `codexReplayPreamble`.
pub fn preamble(native_thread_id: &str, native_turn_id: &str, prompt: &str) -> Vec<Entry> {
    vec![
        expect(
            1,
            "initialize",
            json!({
                "clientInfo": { "name": "Ortres", "title": "Ortres", "version": "<ignored>" },
                "capabilities": {
                    "experimentalApi": true,
                    "optOutNotificationMethods": ["turn/diff/updated"],
                    "extensions": {
                        "io.modelcontextprotocol/ui": {
                            "mimeTypes": ["text/html;profile=mcp-app"],
                        },
                    },
                },
            }),
        ),
        answer(
            1,
            "initialize",
            json!({
                "userAgent": "Ortres/0.156.1",
                "codexHome": "/tmp/codex-home",
                "platformFamily": "unix",
                "platformOs": "macos",
            }),
        ),
        Entry::Expect(json!({ "method": "initialized" })),
        expect(2, "thread/start", json!({ "config": thread_config() })),
        answer(
            2,
            "thread/start",
            json!({
                "thread": {
                    "id": native_thread_id,
                    "sessionId": native_thread_id,
                    "projectId": null,
                    "createdAt": 1_782_622_440,
                    "updatedAt": 1_782_622_440,
                    "status": { "type": "idle" },
                    "cwd": "/workspace",
                    "turns": [],
                },
                "model": "gpt-5.4",
                "modelProvider": "openai",
                "cwd": "/workspace",
            }),
        ),
        expect(
            3,
            "turn/start",
            json!({
                "threadId": native_thread_id,
                "input": [{ "type": "text", "text": prompt }],
                "cwd": "/workspace",
                "model": "gpt-5.4",
                "approvalPolicy": "never",
                "approvalsReviewer": "user",
                "sandboxPolicy": { "type": "dangerFullAccess" },
                "summary": "auto",
                "serviceTier": "default",
                "collaborationMode": { "mode": "default", "settings": { "model": "gpt-5.4" } },
            }),
        ),
        answer(
            3,
            "turn/start",
            json!({ "turn": replay_turn(native_turn_id, "inProgress") }),
        ),
        notify(
            "turn/started",
            json!({
                "threadId": native_thread_id,
                "turn": replay_turn(native_turn_id, "inProgress"),
            }),
        ),
    ]
}

/// `withConfigReadBeforeTurnStart`: every turn/start follows a config/read, and a thread's first
/// turn names it unless the script names it itself. A thread start or resume follows a config/read
/// unless it retries a failed request or the script reads config itself.
pub fn with_config_reads(entries: &[Entry]) -> Vec<Entry> {
    let mut result = Vec::new();
    let mut offset = 0;
    let mut client_ids: HashMap<u64, u64> = HashMap::new();
    let mut named_threads: HashSet<String> = HashSet::new();
    let mut script_reads = 0;
    let mut previous: Option<(String, u64)> = None;
    let mut failed_method: Option<String> = None;
    for entry in entries {
        let frame = match entry {
            Entry::Expect(frame) | Entry::Emit { frame, .. } => frame,
            Entry::Exit => {
                result.push(entry.clone());
                continue;
            }
        };
        let of_server_request = match entry {
            Entry::Expect(frame) => frame["method"].is_null(),
            _ => !frame["method"].is_null(),
        };
        let Some(id) = frame["id"].as_u64().filter(|_| !of_server_request) else {
            result.push(entry.clone());
            continue;
        };
        let (Entry::Expect(_), Some(method)) = (entry, frame["method"].as_str()) else {
            if let Some((method, previous_id)) = &previous
                && *previous_id == id
                && !frame["error"].is_null()
            {
                failed_method = Some(method.clone());
            }
            result.push(with_id(entry, client_ids.get(&id).copied().unwrap_or(id)));
            continue;
        };
        let params = &frame["params"];
        let native_thread_id = params["threadId"].as_str().unwrap_or_default();
        if method == "thread/name/set" {
            named_threads.insert(native_thread_id.to_owned());
        }
        let config_read = (
            "config/read",
            json!({ "includeLayers": false }),
            json!({ "config": {}, "origins": {} }),
        );
        let mut exchanges = Vec::new();
        let is_thread_request = matches!(method, "thread/start" | "thread/resume" | "thread/fork");
        let unarchived = previous
            .as_ref()
            .is_some_and(|(method, _)| method == "thread/unarchive");
        if method == "config/read" {
            script_reads += 1;
        } else if is_thread_request && script_reads > 0 {
            script_reads -= 1;
        } else if is_thread_request && failed_method.as_deref() != Some(method) && !unarchived {
            exchanges.push(config_read.clone());
        }
        if method == "turn/start" {
            if named_threads.insert(native_thread_id.to_owned()) {
                exchanges.push((
                    "thread/name/set",
                    json!({ "threadId": native_thread_id, "name": THREAD_TITLE }),
                    json!({}),
                ));
            }
            exchanges.push(config_read);
        }
        for (method, params, response) in exchanges {
            result.push(expect(id + offset, method, params));
            result.push(answer(id + offset, method, response));
            offset += 1;
        }
        previous = Some((method.to_owned(), id));
        failed_method = None;
        client_ids.insert(id, id + offset);
        result.push(with_id(entry, id + offset));
    }
    result
}

/// `normalizeReplayFrame` and `normalizeThreadRequest`: what differs per machine or run.
fn normalize(frame: &Value) -> Value {
    let mut frame = frame.clone();
    let method = frame["method"].as_str().unwrap_or_default().to_owned();
    let Some(params) = frame.get_mut("params").and_then(Value::as_object_mut) else {
        return frame;
    };
    match method.as_str() {
        "initialize" => params["clientInfo"]["version"] = json!("<ignored>"),
        "config/read" => {
            params.remove("cwd");
        }
        "thread/start" | "thread/resume" | "thread/fork" => {
            params.remove("cwd");
            params.remove("model");
            if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
                config.retain(|key, _| key != THREAD_ENV_KEY && !key.starts_with("mcp_servers"));
            }
        }
        "turn/start" => {
            let full_access = json!({
                "granular": {
                    "mcp_elicitations": true,
                    "request_permissions": false,
                    "rules": false,
                    "sandbox_approval": false,
                    "skill_approval": false,
                },
            });
            if params["approvalPolicy"] == "never" || params["approvalPolicy"] == full_access {
                params.remove("approvalPolicy");
            }
            if params["sandboxPolicy"]["type"] == "dangerFullAccess" {
                params.remove("sandboxPolicy");
            }
        }
        _ => {}
    }
    frame
}

/// Runs before the app-server sends an `Emit`, given its label.
pub type Gate = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// What the script saw.
#[derive(Default)]
pub struct Seen {
    /// Every frame the client sent.
    pub outbound: Mutex<Vec<Value>>,
    pub failure: Mutex<Option<String>>,
    received: Notify,
    pub opened: AtomicUsize,
}

impl Seen {
    /// The params of every `method` request.
    pub fn params_of(&self, method: &str) -> Vec<Value> {
        lock(&self.outbound)
            .iter()
            .filter(|frame| frame["method"] == method)
            .map(|frame| frame["params"].clone())
            .collect()
    }
}

/// What Codex answers when the client asks for the model of a child thread. The script leaves these
/// questions out, as `withCodexReplayChildMetadata` does.
pub type ChildMetadata = Arc<dyn Fn(&str) -> BoxFuture<'static, Value> + Send + Sync>;

/// The threads that the script's items make known as children.
fn child_threads(entries: &[Entry]) -> HashSet<String> {
    let mut children = HashSet::new();
    for entry in entries {
        let Entry::Emit { frame, .. } = entry else {
            continue;
        };
        let item = &frame["params"]["item"];
        let ids = if item["type"] == "subAgentActivity" {
            vec![&item["agentThreadId"]]
        } else {
            item["receiverThreadIds"]
                .as_array()
                .into_iter()
                .flatten()
                .collect()
        };
        children.extend(ids.into_iter().filter_map(Value::as_str).map(str::to_owned));
    }
    children
}

fn asks_child_metadata(frame: &Value, children: &HashSet<String>) -> bool {
    let params = &frame["params"];
    let asks = (frame["method"] == "thread/read" && params["includeTurns"] == false)
        || (frame["method"] == "thread/resume" && params["excludeTurns"] == true);
    asks && params["threadId"]
        .as_str()
        .is_some_and(|id| children.contains(id))
}

/// Plays `entries`. The ids of the client's requests need not be the script's; what counts is the
/// order.
async fn follow_script(
    entries: Vec<Entry>,
    gate: Option<Gate>,
    child_metadata: ChildMetadata,
    seen: Arc<Seen>,
    stdout: DuplexStream,
    stdin: DuplexStream,
) {
    let children = child_threads(&entries);
    let stdout = Arc::new(tokio::sync::Mutex::new(stdout));
    let mut client_ids: HashMap<u64, Value> = HashMap::new();
    let mut entries = VecDeque::from(entries);
    let mut lines = BufReader::new(stdin).lines();
    loop {
        match entries.pop_front() {
            Some(Entry::Emit { label, mut frame }) => {
                if let Some(gate) = &gate {
                    gate(label).await;
                }
                if frame["method"].is_null()
                    && let Some(id) = frame["id"].as_u64().and_then(|id| client_ids.get(&id))
                {
                    frame["id"] = id.clone();
                }
                let line = format!("{frame}\n");
                if stdout
                    .lock()
                    .await
                    .write_all(line.as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Some(Entry::Exit) => return,
            // The app-server stays up after its script.
            next => {
                let Ok(Some(line)) = lines.next_line().await else {
                    return;
                };
                let actual: Value = serde_json::from_str(&line).unwrap();
                if asks_child_metadata(&actual, &children) {
                    let thread_id = actual["params"]["threadId"].as_str().unwrap();
                    let metadata = child_metadata(thread_id);
                    let stdout = Arc::clone(&stdout);
                    tokio::spawn(async move {
                        let frame = json!({ "id": actual["id"], "result": metadata.await });
                        let line = format!("{frame}\n");
                        let _ = stdout.lock().await.write_all(line.as_bytes()).await;
                    });
                    if let Some(next) = next {
                        entries.push_front(next);
                    }
                    continue;
                }
                lock(&seen.outbound).push(actual.clone());
                seen.received.notify_waiters();
                let expected = match next {
                    Some(Entry::Expect(expected)) => {
                        let mut expected = normalize(&expected);
                        if !expected["method"].is_null()
                            && let Some(id) = expected["id"].as_u64()
                        {
                            client_ids.insert(id, actual["id"].clone());
                            expected["id"] = actual["id"].clone();
                        }
                        expected
                    }
                    _ => Value::Null,
                };
                if normalize(&actual) != expected {
                    *lock(&seen.failure) = Some(format!("expected {expected}\nreceived {actual}"));
                    return;
                }
            }
        }
    }
}

struct ScriptedFactory {
    script: Mutex<Option<(Vec<Entry>, Option<Gate>)>>,
    termination_error: Option<CodexAppServerError>,
    child_metadata: ChildMetadata,
    seen: Arc<Seen>,
}

impl CodexAppServerClientFactory for ScriptedFactory {
    fn open(
        &self,
        _: CodexAppServerOpenInput,
    ) -> BoxFuture<'_, Result<CodexAppServerSession, ProviderAdapterV2Error>> {
        self.seen.opened.fetch_add(1, Ordering::SeqCst);
        let (entries, gate) = lock(&self.script)
            .take()
            .expect("one app-server per script");
        let (client_stdout, peer_stdout) = tokio::io::duplex(64 * 1024);
        let (client_stdin, peer_stdin) = tokio::io::duplex(64 * 1024);
        let termination = self
            .termination_error
            .clone()
            .map(|error| -> BoxFuture<'static, CodexAppServerError> { ready(error).boxed() });
        let client = make(
            make_child_stdio(Some(client_stdout), Some(client_stdin), ready(())),
            CodexAppServerClientOptions::new(Arc::new(|_, _| {})),
            termination,
        );
        tokio::spawn(follow_script(
            entries,
            gate,
            Arc::clone(&self.child_metadata),
            Arc::clone(&self.seen),
            peer_stdout,
            peer_stdin,
        ));
        ready(Ok(CodexAppServerSession::new(client))).boxed()
    }
}

/// What a test can set before the session opens.
pub struct Setup {
    pub scenario: String,
    pub entries: Vec<Entry>,
    pub gate: Option<Gate>,
    pub termination_error: Option<CodexAppServerError>,
    pub child_metadata: ChildMetadata,
    pub continuations: ProviderContinuationRequests,
    pub command_stops: Arc<Mutex<Vec<AgentCommandStopWatcher>>>,
    pub mcp_sessions: McpProviderSessions,
    pub base_dir: TempDir,
    pub prompt_suggestions: Option<PromptSuggestionsFlag>,
    pub change_options: Option<Box<dyn FnOnce(&mut CodexAdapterV2Options) + Send>>,
}

impl Setup {
    pub fn new(scenario: &str, entries: Vec<Entry>) -> Self {
        Self {
            scenario: scenario.to_owned(),
            entries,
            gate: None,
            termination_error: None,
            child_metadata: Arc::new(|thread_id| {
                let metadata = json!({ "thread": { "id": thread_id }, "model": null });
                ready(metadata).boxed()
            }),
            continuations: server_provider_continuation_requests::layer(),
            command_stops: Arc::default(),
            mcp_sessions: server_mcp_provider_sessions::make(),
            base_dir: tempfile::tempdir().unwrap(),
            prompt_suggestions: None,
            change_options: None,
        }
    }

    pub fn gate(mut self, gate: Gate) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn thread_id(&self) -> String {
        format!("thread-{}", self.scenario)
    }

    pub fn adapter(&mut self) -> (CodexAdapterV2, Arc<Seen>) {
        let (options, seen) = self.options();
        (CodexAdapterV2::new(options), seen)
    }

    pub fn options(&mut self) -> (CodexAdapterV2Options, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let script = (with_config_reads(&self.entries), self.gate.take());
        let base_dir = self.base_dir.path().to_string_lossy().into_owned();
        // The server makes this folder when it starts.
        std::fs::create_dir_all(self.base_dir.path().join("attachments")).unwrap();
        let mut options = CodexAdapterV2Options {
            instance_id: "codex".to_owned(),
            settings: CodexAppServerSettings::default(),
            environment: HashMap::new(),
            client_factory: Arc::new(ScriptedFactory {
                script: Mutex::new(Some(script)),
                termination_error: self.termination_error.take(),
                child_metadata: Arc::clone(&self.child_metadata),
                seen: Arc::clone(&seen),
            }),
            gateway: None,
            linked_to_inference_server: false,
            on_usage_limits: None,
            models: None,
            resolve_runtime: None,
            compatibility: None,
            mcp_sessions: self.mcp_sessions.clone(),
            attachments_dir: format!("{base_dir}/attachments"),
            base_dir,
            id_allocator: IdAllocatorV2::default(),
            continuation_requests: Some(self.continuations.clone()),
            watch_command_stops: Some(Arc::new({
                let watchers = Arc::clone(&self.command_stops);
                move |watcher| {
                    lock(&watchers).push(watcher);
                    Registration::new(|| {})
                }
            })),
        };
        if let Some(change) = self.change_options.take() {
            change(&mut options);
        }
        (options, seen)
    }

    pub fn open_input(&self) -> ProviderAdapterV2OpenSessionInput {
        ProviderAdapterV2OpenSessionInput {
            thread_id: self.thread_id(),
            provider_session_id: format!("provider-session-{}", self.scenario),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            prompt_suggestions: self.prompt_suggestions.clone(),
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
        }
    }

    /// `openReplaySession`.
    pub async fn open(mut self) -> Result<Harness, ProviderAdapterV2Error> {
        let (adapter, seen) = self.adapter();
        let session = adapter.open_session(self.open_input()).await?;
        let collected = Arc::new(Collected::default());
        tokio::spawn({
            let mut events = session.events();
            let collected = Arc::clone(&collected);
            async move {
                while let Some(event) = events.next().await {
                    match event {
                        Ok(event) => {
                            let event = serde_json::to_value(event).unwrap();
                            lock(&collected.events).push(event);
                        }
                        Err(error) => *lock(&collected.failure) = Some(error),
                    }
                    collected.changed.notify_waiters();
                }
            }
        });
        tokio::spawn({
            let continuations = self.continuations.clone();
            let collected = Arc::clone(&collected);
            async move {
                loop {
                    let request = continuations.take().await;
                    lock(&collected.continuations).push(request);
                    collected.changed.notify_waiters();
                }
            }
        });
        Ok(Harness {
            thread_id: self.thread_id(),
            command_stops: self.command_stops,
            session,
            seen,
            collected,
            provider_thread: Value::Null,
            _base_dir: self.base_dir,
        })
    }

    /// `makeCodexReplayHarness`: also starts the scenario's thread.
    pub async fn start(self) -> Harness {
        let mut harness = self.open().await.unwrap();
        harness.provider_thread = harness.ensure_thread(&harness.thread_id).await.unwrap();
        harness
    }
}

#[derive(Default)]
pub struct Collected {
    pub events: Mutex<Vec<Value>>,
    pub failure: Mutex<Option<ProviderAdapterV2Error>>,
    pub continuations: Mutex<Vec<ProviderContinuationRequest>>,
    changed: Notify,
}

pub struct Harness {
    pub thread_id: String,
    pub session: Arc<CodexSession>,
    pub seen: Arc<Seen>,
    pub collected: Arc<Collected>,
    pub provider_thread: Value,
    pub command_stops: Arc<Mutex<Vec<AgentCommandStopWatcher>>>,
    _base_dir: TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert_eq!(
                *lock(&self.seen.failure),
                None,
                "the script was not followed"
            );
        }
    }
}

impl Harness {
    pub async fn ensure_thread(&self, thread_id: &str) -> Result<Value, ProviderAdapterV2Error> {
        self.session.ensure_thread(ensure_input(thread_id)).await
    }

    pub fn events(&self) -> Vec<Value> {
        lock(&self.collected.events).clone()
    }

    /// Waits until `reached` holds for what was collected.
    pub async fn until(&self, reached: impl Fn(&Collected) -> bool) {
        let wait = async {
            loop {
                let mut changed = std::pin::pin!(self.collected.changed.notified());
                changed.as_mut().enable();
                if reached(&self.collected) {
                    return;
                }
                changed.await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .is_err()
        {
            panic!(
                "never reached; script: {:?}; events: {:#?}",
                lock(&self.seen.failure),
                self.events()
            );
        }
    }

    pub async fn stream_failure(&self) -> ProviderAdapterV2Error {
        self.until(|collected| lock(&collected.failure).is_some())
            .await;
        lock(&self.collected.failure).clone().unwrap()
    }

    pub async fn until_events(&self, reached: impl Fn(&[Value]) -> bool) {
        self.until(|collected| reached(&lock(&collected.events)))
            .await;
    }

    /// Waits until the client has made this many `method` requests.
    pub async fn until_sent(&self, method: &str, count: usize) {
        let wait = async {
            loop {
                let mut received = std::pin::pin!(self.seen.received.notified());
                received.as_mut().enable();
                if self.seen.params_of(method).len() >= count {
                    return;
                }
                received.await;
            }
        };
        let sent = tokio::time::timeout(Duration::from_secs(60), wait).await;
        assert!(
            sent.is_ok(),
            "never sent {method}: {:?}",
            lock(&self.seen.failure)
        );
    }

    pub async fn await_continuations(&self, count: usize) {
        self.until(|collected| lock(&collected.continuations).len() >= count)
            .await;
    }

    /// The details of the wakes so far.
    pub fn wakes(&self) -> Vec<String> {
        let continuations = lock(&self.collected.continuations);
        continuations
            .iter()
            .map(|request| request.detail.clone().unwrap())
            .collect()
    }

    pub fn subagents(&self) -> Vec<Value> {
        subagents(&self.events())
    }

    pub async fn interrupt(&self, native_turn_id: &str) -> Result<(), ProviderAdapterV2Error> {
        self.session
            .interrupt_turn(self.stop_of(native_turn_id))
            .await
    }

    pub fn stop_of(&self, native_turn_id: &str) -> ProviderAdapterV2InterruptInput {
        ProviderAdapterV2InterruptInput {
            provider_thread: self.provider_thread.clone(),
            provider_turn_id: derive::provider_turn("codex", native_turn_id),
            request_runtime_restart: None,
        }
    }

    pub async fn unload(&self) {
        self.session
            .unload_thread(ProviderAdapterV2UnloadThreadInput {
                provider_thread: self.provider_thread.clone(),
                archive: None,
            })
            .await
            .unwrap();
    }

    pub fn terminals(&self) -> Vec<Value> {
        of_type(&self.events(), "turn.terminal")
    }

    pub async fn await_terminals(&self, count: usize) {
        self.until(|collected| of_type(&lock(&collected.events), "turn.terminal").len() >= count)
            .await;
    }

    pub fn attachments_dir(&self) -> String {
        format!("{}/attachments", self._base_dir.path().to_string_lossy())
    }

    pub async fn run_turn(&self, attempt_id: &str, text: &str) {
        self.session
            .start_turn(self.turn(attempt_id, text))
            .await
            .unwrap();
    }

    /// The `index`th request made of the user, once it is there.
    pub async fn request(&self, index: usize) -> Value {
        let requests = |events: &[Value]| of_type(events, "runtime_request.updated");
        self.until(|collected| requests(&lock(&collected.events)).len() > index)
            .await;
        requests(&self.events())[index]["runtimeRequest"].clone()
    }

    pub async fn decide(&self, request: &Value, decision: ProviderApprovalDecision) {
        self.session
            .respond_to_runtime_request(response(request, Some(decision), None))
            .await
            .unwrap();
    }

    /// The approval item that shows `request`.
    pub fn approval_item(&self, request: &Value) -> Value {
        turn_items(&self.events(), "approval_request")
            .into_iter()
            .find(|item| item["requestId"] == request["id"])
            .unwrap()
    }

    pub fn terminal_statuses(&self) -> Vec<Value> {
        let terminals = self.terminals();
        terminals
            .iter()
            .map(|event| event["status"].clone())
            .collect()
    }

    /// `makeCodexTestTurnInput`.
    pub fn turn(&self, attempt_id: &str, text: &str) -> ProviderAdapterV2TurnInput {
        turn_input(&self.thread_id, &self.provider_thread, attempt_id, text)
    }

    pub fn session_id(&self) -> String {
        self.session.provider_session_id().to_owned()
    }
}

pub fn response(
    request: &Value,
    decision: Option<ProviderApprovalDecision>,
    answers: Option<Value>,
) -> ProviderAdapterV2RuntimeRequestResponseInput {
    ProviderAdapterV2RuntimeRequestResponseInput {
        request_id: request["id"].as_str().unwrap().to_owned(),
        decision,
        feedback: None,
        answers,
    }
}

/// A gate that waits this long before each entry with a label, as `afterMs` does.
pub fn delayed(delays: &'static [(&'static str, u64)]) -> Gate {
    Arc::new(move |entry| {
        let delay = delays.iter().find(|(label, _)| *label == entry);
        let delay = delay.map_or(0, |(_, ms)| *ms);
        async move {
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        .boxed()
    })
}

/// A gate that is both `first` and `second`.
pub fn both(first: Gate, second: Gate) -> Gate {
    Arc::new(move |entry| {
        let (first, second) = (first(entry.clone()), second(entry));
        async move {
            first.await;
            second.await;
        }
        .boxed()
    })
}

/// A gate that holds back the entries with `label` until the test opens it.
pub fn held(label: &'static str) -> (watch::Sender<bool>, Gate) {
    let (open, opened) = watch::channel(false);
    let gate: Gate = Arc::new(move |entry| {
        let mut opened = opened.clone();
        async move {
            if entry == label {
                let _ = opened.wait_for(|opened| *opened).await;
            }
        }
        .boxed()
    });
    (open, gate)
}

pub fn of_type(events: &[Value], event_type: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|event| event["type"] == event_type)
        .cloned()
        .collect()
}

/// The turn items of `item_type`, in the order they were emitted.
pub fn turn_items(events: &[Value], item_type: &str) -> Vec<Value> {
    of_type(events, "turn_item.updated")
        .into_iter()
        .map(|event| event["turnItem"].clone())
        .filter(|item| item["type"] == item_type)
        .collect()
}

/// The subagents as each update showed them.
pub fn subagents(events: &[Value]) -> Vec<Value> {
    of_type(events, "subagent.updated")
        .into_iter()
        .map(|event| event["subagent"].clone())
        .collect()
}

/// The statuses a native item's turn items went through.
pub fn item_statuses(events: &[Value], native_item_id: &str) -> Vec<Value> {
    of_type(events, "turn_item.updated")
        .into_iter()
        .map(|event| event["turnItem"].clone())
        .filter(|item| item["nativeItemRef"]["nativeId"] == native_item_id)
        .map(|item| item["status"].clone())
        .collect()
}

/// The texts of the completed assistant messages.
pub fn assistant_texts(events: &[Value]) -> Vec<Value> {
    of_type(events, "message.updated")
        .into_iter()
        .map(|event| event["message"].clone())
        .filter(|message| message["role"] == "assistant" && message["streaming"] == false)
        .map(|message| message["text"].clone())
        .collect()
}

/// `null`, or the startup phase of a `provider_session.updated` and its thread.
pub fn startup_phase(event: &Value) -> Value {
    let session = &event["providerSession"];
    match (
        session["startupPhase"].as_str(),
        session["startupPhaseThreadId"].as_str(),
    ) {
        (Some(phase), Some(thread_id)) => json!(format!("{phase} for {thread_id}")),
        _ => Value::Null,
    }
}

pub fn model_selection() -> ModelSelection {
    ModelSelection {
        instance_id: "codex".to_owned(),
        model: "gpt-5.4".to_owned(),
        options: None,
    }
}

pub fn runtime_policy() -> ProviderAdapterV2RuntimePolicy {
    ProviderAdapterV2RuntimePolicy {
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: ProviderInteractionMode::Default,
        cwd: Some("/workspace".to_owned()),
        approval_policy: None,
        sandbox_policy: None,
        max_runtime_mode: None,
        workspace: None,
    }
}

pub fn ensure_input(thread_id: &str) -> ProviderAdapterV2EnsureThreadInput {
    ProviderAdapterV2EnsureThreadInput {
        thread_id: thread_id.to_owned(),
        title: None,
        model_selection: model_selection(),
        runtime_policy: runtime_policy(),
        provider_session_id: None,
        existing_provider_thread: None,
        force_new_native_thread: None,
    }
}

pub fn turn_input(
    thread_id: &str,
    provider_thread: &Value,
    attempt_id: &str,
    text: &str,
) -> ProviderAdapterV2TurnInput {
    serde_json::from_value(json!({
        "appThread": { "id": thread_id, "title": THREAD_TITLE },
        "threadId": thread_id,
        "runId": format!("run-{attempt_id}"),
        "runOrdinal": 1,
        "providerTurnOrdinal": 1,
        "attemptId": attempt_id,
        "rootNodeId": format!("node-{attempt_id}"),
        "providerThread": provider_thread,
        "message": {
            "createdBy": "user",
            "creationSource": "web",
            "messageId": format!("message-{attempt_id}"),
            "text": text,
            "attachments": [],
        },
        "modelSelection": model_selection(),
        "runtimePolicy": runtime_policy(),
    }))
    .unwrap()
}

/// Whether `error` or one of its causes has `tag`.
pub fn caused_by(error: &ProviderAdapterV2Error, tag: &str) -> bool {
    let mut current = error.to_cause();
    while current.is_object() {
        if current["_tag"] == tag {
            return true;
        }
        current = current["cause"].take();
    }
    false
}

/// The keys of a JSON object.
pub fn keys(value: &Value) -> Vec<String> {
    value
        .as_object()
        .map(Map::keys)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}
