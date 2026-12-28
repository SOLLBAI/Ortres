//! `makeFakePi`, `openRuntime` and `startTurn` of `adapter.test.ts`. The adapter starts a relay that
//! joins its stdin and stdout to a listener on 127.0.0.1; the fake answers from this process.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ortres_shared::agent_scope::AgentScope;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use super::pi_thinking_levels::make_pi_adapter_v2;
use super::{
    PI_INHERIT_MODEL_SLUG, PiAdapterServices, PiAdapterV2Options, PiProviderHost, PiSession,
    PiTimeouts, lock, now_iso, patched,
};
use crate::adapter_event::ProviderAdapterV2Event;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2AppContextEntry,
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage, ProviderApprovalDecision,
    ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2SessionRuntime,
};
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_options::ModelSelection;
use crate::provider_pi::settings::{PiSettings, ToolProfile};
use crate::provider_pi_mcp_extension_source::{
    PI_T3_AGENT_INSTRUCTIONS_COMMAND, PI_T3_SERVICE_TIER_COMMAND,
};
use crate::server_mcp_provider_sessions::{self, McpProviderSessions};
use crate::server_rpc::{ResolveSpawnCommandFn, ResolvedSpawnCommand};

pub const PI_INSTANCE_ID: &str = "pi";
pub const THREAD_ID: &str = "thread-pi-test";
pub const SESSION_ID: &str = "provider-session-pi-test";
pub const FAKE_SESSION_FILE: &str = "/fake/.pi/agent/sessions/--workspace--/0001_abc.jsonl";

/// Pi 1.4.0 rejects every prompt while compaction runs, including steers.
pub const PI_COMPACTING_PROMPT_ERROR: &str = "Cannot submit a prompt while compaction is in progress. Wait for compaction to finish and retry.";

/// How long a test waits for what must come.
const PATIENCE: Duration = Duration::from_secs(20);

const RELAY: &str = "const s=require('net').connect(Number(process.argv[1]),'127.0.0.1');\
s.setNoDelay(true);process.stdin.pipe(s);s.on('data',(d)=>process.stdout.write(d));\
s.on('end',()=>process.stdout.write('',()=>process.exit(0)));s.on('error',()=>process.exit(1));";

/// `recordedIdleState`. Pi omits `model` when none is selected and `sessionName` until one is set.
pub fn recorded_idle_state(session_file: &str) -> Value {
    json!({
        "thinkingLevel": "high",
        "isStreaming": false,
        "isCompacting": false,
        "steeringMode": "one-at-a-time",
        "followUpMode": "one-at-a-time",
        "sessionFile": session_file,
        "sessionId": "00000000-0000-4000-8000-000000000002",
        "autoCompactionEnabled": true,
        "messageCount": 0,
        "pendingMessageCount": 0,
    })
}

#[derive(Clone, Default)]
pub struct FakeSpawn {
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

struct FakeState {
    entries: VecDeque<Value>,
    messages: VecDeque<Value>,
    states: VecDeque<Value>,
    stats: VecDeque<Value>,
    all_requests: Vec<Value>,
    defer_state: bool,
    deferred_state_started: Option<oneshot::Sender<()>>,
    deferred_state_request: Option<Value>,
    fail_state_after: Option<usize>,
    fail_thinking: bool,
    veto_switch: bool,
    fail_fork: bool,
    veto_new_session: bool,
    deferred_lifecycle: Option<String>,
    session_file: String,
    session_generation: u64,
    models: Vec<Value>,
    is_streaming: Option<bool>,
    is_compacting: bool,
    /// `None`: Pi before 0.84.4, which does not know the command.
    clear_queue: Option<Value>,
    thinking_level: String,
    prompt_thinking_levels: Vec<String>,
    prompt_models: Vec<String>,
    prompt_service_tiers: Vec<Option<String>>,
    service_tier: Option<String>,
    prompt_disposition: bool,
    agent_instructions_command_handled: bool,
    current_model: String,
    spawns: Vec<FakeSpawn>,
}

/// What Pi writes: kept until the relay connected.
#[derive(Default)]
struct FakeStdout {
    waiting: Vec<Vec<u8>>,
    relay: Option<mpsc::UnboundedSender<Vec<u8>>>,
}

pub struct FakePi {
    port: u16,
    state: Mutex<FakeState>,
    stdout: Mutex<FakeStdout>,
    request_sender: mpsc::UnboundedSender<Value>,
    requests: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
}

fn text(record: &Value, key: &str) -> String {
    record[key].as_str().unwrap_or("undefined").to_owned()
}

impl FakePi {
    pub async fn start() -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (request_sender, requests) = mpsc::unbounded_channel();
        let fake = Arc::new(Self {
            port: listener.local_addr().unwrap().port(),
            state: Mutex::new(FakeState {
                entries: VecDeque::new(),
                messages: VecDeque::new(),
                states: VecDeque::new(),
                stats: VecDeque::new(),
                all_requests: Vec::new(),
                defer_state: false,
                deferred_state_started: None,
                deferred_state_request: None,
                fail_state_after: None,
                fail_thinking: false,
                veto_switch: false,
                fail_fork: false,
                veto_new_session: false,
                deferred_lifecycle: None,
                session_file: FAKE_SESSION_FILE.to_owned(),
                session_generation: 0,
                models: Vec::new(),
                is_streaming: None,
                is_compacting: false,
                clear_queue: Some(json!({ "steering": [], "followUp": [] })),
                thinking_level: "high".to_owned(),
                prompt_thinking_levels: Vec::new(),
                prompt_models: Vec::new(),
                prompt_service_tiers: Vec::new(),
                service_tier: None,
                prompt_disposition: true,
                agent_instructions_command_handled: true,
                current_model: PI_INHERIT_MODEL_SLUG.to_owned(),
                spawns: Vec::new(),
            }),
            stdout: Mutex::default(),
            request_sender,
            requests: tokio::sync::Mutex::new(requests),
        });
        let served = Arc::downgrade(&fake);
        tokio::spawn(async move {
            while let Ok((relay, _)) = listener.accept().await {
                let Some(fake) = served.upgrade() else {
                    return;
                };
                tokio::spawn(fake.serve(relay));
            }
        });
        fake
    }

    async fn serve(self: Arc<Self>, relay: TcpStream) {
        let _ = relay.set_nodelay(true);
        let (reader, mut writer) = relay.into_split();
        let (sender, mut written) = mpsc::unbounded_channel::<Vec<u8>>();
        {
            let mut stdout = lock(&self.stdout);
            for bytes in stdout.waiting.drain(..) {
                let _ = sender.send(bytes);
            }
            stdout.relay = Some(sender);
        }
        tokio::spawn(async move {
            while let Some(bytes) = written.recv().await {
                if writer.write_all(&bytes).await.is_err() {
                    return;
                }
            }
            let _ = writer.shutdown().await;
        });
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.is_empty() {
                self.receive(serde_json::from_str(&line).unwrap());
            }
        }
    }

    fn receive(&self, record: Value) {
        let kind = text(&record, "type");
        let response = {
            let mut state = lock(&self.state);
            let is_tier_command =
                text(&record, "message").starts_with(&format!("/{PI_T3_SERVICE_TIER_COMMAND}"));
            if kind == "prompt" && !is_tier_command {
                let level = state.thinking_level.clone();
                state.prompt_thinking_levels.push(level);
                let model = state.current_model.clone();
                state.prompt_models.push(model);
                let tier = state.service_tier.clone();
                state.prompt_service_tiers.push(tier);
            }
            state.all_requests.push(record.clone());
            let _ = self.request_sender.send(record.clone());
            if kind == "get_state" && std::mem::take(&mut state.defer_state) {
                state.deferred_state_request = Some(record);
                if let Some(started) = state.deferred_state_started.take() {
                    let _ = started.send(());
                }
                None
            } else if state.deferred_lifecycle.as_ref() == Some(&kind) {
                state.deferred_lifecycle = None;
                None
            } else {
                state.respond_to(&record, &kind)
            }
        };
        if let Some(response) = response {
            self.emit(response);
        }
    }

    pub fn emit(&self, record: Value) {
        self.write(format!("{record}\n").into_bytes());
    }

    /// `emit(record, chunkBytes)`.
    pub fn emit_in_chunks(&self, record: &Value, chunk_bytes: usize) {
        for chunk in format!("{record}\n").into_bytes().chunks(chunk_bytes) {
            self.write(chunk.to_vec());
        }
    }

    fn write(&self, bytes: Vec<u8>) {
        let mut stdout = lock(&self.stdout);
        match &stdout.relay {
            Some(relay) => {
                let _ = relay.send(bytes);
            }
            None => stdout.waiting.push(bytes),
        }
    }

    /// Pi's stdout ends once everything written before arrived.
    pub fn close_stdout(&self) {
        lock(&self.stdout).relay = None;
    }

    /// Pi shows a confirmation dialog.
    pub fn confirm(&self, id: &str, title: &str) {
        self.emit(json!({
            "type": "extension_ui_request",
            "id": id,
            "method": "confirm",
            "title": title,
        }));
    }

    pub fn notify(&self, message: &str) {
        self.emit(json!({
            "type": "extension_ui_request",
            "method": "notify",
            "message": message,
        }));
    }

    /// Pi starts work and settles it.
    pub fn work_and_settle(&self) {
        self.emit(json!({ "type": "agent_start" }));
        self.emit(json!({ "type": "agent_settled" }));
    }

    /// `work_and_settle` with the `agent_end` between them.
    pub fn finish_run(&self) {
        self.emit(json!({ "type": "agent_start" }));
        self.emit(json!({ "type": "agent_end", "messages": [], "willRetry": false }));
        self.emit(json!({ "type": "agent_settled" }));
    }

    /// Acknowledges the oldest prompt, as Pi without response ids does.
    pub fn acknowledge_prompt(&self) {
        self.emit(json!({ "type": "response", "command": "prompt", "success": true }));
    }

    /// The next request of this type; the ones before it are dropped.
    pub async fn take_request(&self, kind: &str) -> Value {
        let wait = async {
            let mut requests = self.requests.lock().await;
            loop {
                let record = requests.recv().await.unwrap();
                if record["type"] == kind {
                    return record;
                }
            }
        };
        tokio::time::timeout(PATIENCE, wait)
            .await
            .unwrap_or_else(|_| panic!("Pi got no {kind} request"))
    }

    pub fn all_requests(&self) -> Vec<Value> {
        lock(&self.state).all_requests.clone()
    }

    pub fn count_requests(&self, kind: &str) -> usize {
        let state = lock(&self.state);
        let requests = state.all_requests.iter();
        requests.filter(|request| request["type"] == kind).count()
    }

    pub fn queue_entries(&self, data: Value) {
        lock(&self.state).entries.push_back(data);
    }

    pub fn queue_messages(&self, data: Value) {
        lock(&self.state).messages.push_back(data);
    }

    pub fn queue_state(&self, data: Value) {
        lock(&self.state).states.push_back(data);
    }

    pub fn queue_stats(&self, data: Value) {
        lock(&self.state).stats.push_back(data);
    }

    pub fn queue_models(&self, models: Vec<Value>) {
        lock(&self.state).models = models;
    }

    pub fn set_streaming(&self, streaming: bool) {
        lock(&self.state).is_streaming = Some(streaming);
    }

    pub fn set_compacting(&self, compacting: bool) {
        lock(&self.state).is_compacting = compacting;
    }

    /// The next `get_state` stays open; the receiver resolves when it arrived.
    pub fn defer_next_state(&self) -> oneshot::Receiver<()> {
        let (sender, started) = oneshot::channel();
        let mut state = lock(&self.state);
        state.defer_state = true;
        state.deferred_state_started = Some(sender);
        started
    }

    pub fn resolve_deferred_state(&self, data: Value) {
        let request = lock(&self.state).deferred_state_request.take().unwrap();
        self.respond(&request, data);
    }

    /// Answers a request that was deferred.
    pub fn respond(&self, request: &Value, data: Value) {
        self.emit(json!({
            "type": "response",
            "id": request["id"],
            "command": request["type"],
            "success": true,
            "data": data,
        }));
    }

    /// Fails one `get_state` after `skip` others.
    pub fn fail_next_state(&self, skip: usize) {
        lock(&self.state).fail_state_after = Some(skip);
    }

    pub fn fail_next_thinking(&self) {
        lock(&self.state).fail_thinking = true;
    }

    pub fn fail_next_fork(&self) {
        lock(&self.state).fail_fork = true;
    }

    pub fn veto_next_switch(&self) {
        lock(&self.state).veto_switch = true;
    }

    pub fn veto_next_new_session(&self) {
        lock(&self.state).veto_new_session = true;
    }

    /// The next request of this type gets no answer.
    pub fn defer_next_lifecycle(&self, kind: &str) {
        lock(&self.state).deferred_lifecycle = Some(kind.to_owned());
    }

    pub fn defer_next_model_selection(&self) {
        self.defer_next_lifecycle("set_model");
    }

    /// Simulates a native extension changing Pi's active selection.
    pub fn change_natively(&self, model: Option<&str>, thinking: Option<&str>) {
        let mut state = lock(&self.state);
        if let Some(model) = model {
            state.current_model = model.to_owned();
        }
        if let Some(thinking) = thinking {
            state.thinking_level = thinking.to_owned();
        }
    }

    /// Pi reloads extensions without the adapter seeing it, e.g. a user extension's
    /// ctx.newSession().
    pub fn reload_extensions(&self, new_session_file: Option<&str>) {
        let mut state = lock(&self.state);
        state.service_tier = None;
        if let Some(file) = new_session_file {
            state.session_file = file.to_owned();
        }
    }

    /// Pi before 0.99 acknowledges prompts without a disposition.
    pub fn omit_prompt_disposition(&self) {
        lock(&self.state).prompt_disposition = false;
    }

    /// Pi without T3's extension starts the agent profile command as an ordinary prompt.
    pub fn drop_agent_instructions_command(&self) {
        lock(&self.state).agent_instructions_command_handled = false;
    }

    /// `None`: Pi answers clear_queue as an unknown command.
    pub fn set_clear_queue(&self, result: Option<Value>) {
        lock(&self.state).clear_queue = result;
    }

    pub fn prompt_thinking_levels(&self) -> Vec<String> {
        lock(&self.state).prompt_thinking_levels.clone()
    }

    pub fn prompt_models(&self) -> Vec<String> {
        lock(&self.state).prompt_models.clone()
    }

    /// The service tier T3's extension had as each prompt was sent; Pi resets it with each session.
    pub fn prompt_service_tiers(&self) -> Vec<Option<String>> {
        lock(&self.state).prompt_service_tiers.clone()
    }

    pub fn last_spawn(&self) -> FakeSpawn {
        let state = lock(&self.state);
        state.spawns.last().cloned().unwrap_or_default()
    }

    pub fn spawn_count(&self) -> usize {
        lock(&self.state).spawns.len()
    }
}

impl FakeState {
    fn respond_to(&mut self, record: &Value, kind: &str) -> Option<Value> {
        let answers_unnamed_prompt =
            kind == "prompt" && (self.is_streaming.is_some() || self.is_compacting);
        if !record["id"].is_string() && !answers_unnamed_prompt {
            return None;
        }
        let mut base = json!({ "type": "response", "command": kind, "success": true });
        if record["id"].is_string() {
            base["id"] = record["id"].clone();
        }
        let with = |data: Value| patched(base.clone(), json!({ "data": data }));
        let failed =
            |error: &str| patched(base.clone(), json!({ "success": false, "error": error }));
        Some(match kind {
            "get_state" => {
                if let Some(skip) = self.fail_state_after {
                    self.fail_state_after = skip.checked_sub(1);
                    if skip == 0 {
                        return Some(failed("state unavailable"));
                    }
                }
                with(self.current_state())
            }
            "set_model" => {
                // Pi reapplies the target model's configured thinking default.
                self.thinking_level = "low".to_owned();
                self.current_model =
                    format!("{}/{}", text(record, "provider"), text(record, "modelId"));
                base
            }
            "set_thinking_level" => {
                if std::mem::take(&mut self.fail_thinking) {
                    return Some(failed("thinking unavailable"));
                }
                self.thinking_level = text(record, "level");
                base
            }
            "prompt" => {
                let message = text(record, "message");
                let tier = message.strip_prefix(&format!("/{PI_T3_SERVICE_TIER_COMMAND}"));
                let is_profile =
                    message.starts_with(&format!("/{PI_T3_AGENT_INSTRUCTIONS_COMMAND}"));
                let disposition = if let Some(tier) = tier {
                    self.service_tier =
                        Some(tier.trim().to_owned()).filter(|tier| !tier.is_empty());
                    Some("handled")
                } else if is_profile && self.agent_instructions_command_handled {
                    Some("handled")
                } else if is_profile {
                    Some("started")
                } else if self.is_compacting {
                    return Some(failed(PI_COMPACTING_PROMPT_ERROR));
                } else if self.is_streaming == Some(true) {
                    if record["streamingBehavior"].is_null() {
                        return Some(failed(
                            "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.",
                        ));
                    }
                    Some("queued")
                } else {
                    None
                };
                match disposition {
                    Some(disposition) if self.prompt_disposition => {
                        with(json!({ "disposition": disposition }))
                    }
                    _ => base,
                }
            }
            "get_available_models" => with(json!({ "models": self.models })),
            "new_session" => {
                let cancelled = std::mem::take(&mut self.veto_new_session);
                if !cancelled {
                    self.session_generation += 1;
                    self.session_file = format!("/fake/new-{}.jsonl", self.session_generation);
                    self.service_tier = None;
                }
                with(json!({ "cancelled": cancelled }))
            }
            "switch_session" => {
                let cancelled = std::mem::take(&mut self.veto_switch);
                if !cancelled {
                    self.service_tier = None;
                }
                with(json!({ "cancelled": cancelled }))
            }
            "get_entries" => with(
                self.entries
                    .pop_front()
                    .unwrap_or_else(|| json!({ "entries": [], "leafId": null })),
            ),
            "get_messages" => with(
                self.messages
                    .pop_front()
                    .unwrap_or_else(|| json!({ "messages": [] })),
            ),
            "get_session_stats" => with(self.stats.pop_front().unwrap_or_else(|| json!({}))),
            "fork" => {
                if std::mem::take(&mut self.fail_fork) {
                    return Some(failed("Invalid entry ID for forking"));
                }
                self.service_tier = None;
                with(json!({ "text": "Hello pi", "cancelled": false }))
            }
            "clear_queue" => match &self.clear_queue {
                Some(cleared) => with(cleared.clone()),
                None => failed("Unknown command: clear_queue"),
            },
            _ => base,
        })
    }

    fn current_state(&mut self) -> Value {
        let mut changes = Map::new();
        changes.insert("thinkingLevel".to_owned(), json!(self.thinking_level));
        if self.current_model != PI_INHERIT_MODEL_SLUG {
            let (provider, id) = self.current_model.split_once('/').unwrap();
            changes.insert(
                "model".to_owned(),
                json!({ "provider": provider, "id": id }),
            );
        }
        let is_streaming = self.is_streaming.unwrap_or(false);
        changes.insert("isStreaming".to_owned(), json!(is_streaming));
        let state = patched(
            recorded_idle_state(&self.session_file),
            Value::Object(changes),
        );
        match self.states.pop_front() {
            Some(queued) => patched(state, queued),
            None => state,
        }
    }
}

pub fn model_selection(model: &str) -> ModelSelection {
    ModelSelection {
        instance_id: PI_INSTANCE_ID.to_owned(),
        model: model.to_owned(),
        options: None,
    }
}

pub fn runtime_policy() -> ProviderAdapterV2RuntimePolicy {
    ProviderAdapterV2RuntimePolicy {
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: ProviderInteractionMode::Default,
        cwd: None,
        approval_policy: None,
        sandbox_policy: None,
        max_runtime_mode: None,
        workspace: None,
    }
}

/// The arguments of `openRuntime` and the services it runs with.
pub struct OpenRuntime {
    pub model: String,
    pub thread_id: String,
    pub provider_session_id: String,
    pub launch_args: String,
    /// Takes the spawns with `--fork`.
    pub fork_fake: Option<Arc<FakePi>>,
    pub continuation_requests: Option<ProviderContinuationRequests>,
    pub initial_native_thread_id: Option<String>,
    /// Defaults to a new empty folder.
    pub cwd: Option<String>,
    pub mcp_sessions: McpProviderSessions,
    pub timeouts: PiTimeouts,
    /// The messages of the logged warnings.
    pub warnings: Arc<Mutex<Vec<String>>>,
    /// Changes the services last.
    pub adjust: Option<Box<dyn FnOnce(&mut PiAdapterServices) + Send>>,
}

impl Default for OpenRuntime {
    fn default() -> Self {
        Self {
            model: PI_INHERIT_MODEL_SLUG.to_owned(),
            thread_id: THREAD_ID.to_owned(),
            provider_session_id: SESSION_ID.to_owned(),
            launch_args: String::new(),
            fork_fake: None,
            continuation_requests: None,
            initial_native_thread_id: None,
            cwd: None,
            mcp_sessions: server_mcp_provider_sessions::layer(),
            timeouts: PiTimeouts::default(),
            warnings: Arc::default(),
            adjust: None,
        }
    }
}

/// What node needs to start on Windows, and nothing else of the machine.
fn relay_environment() -> HashMap<String, String> {
    ["PATH", "SystemRoot"]
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
        .collect()
}

pub fn resolve_spawn(fake: &Arc<FakePi>, fork_fake: Option<Arc<FakePi>>) -> ResolveSpawnCommandFn {
    let fake = Arc::clone(fake);
    Arc::new(move |_, args, env| {
        let is_fork = args.iter().any(|arg| arg == "--fork");
        let target = fork_fake.as_ref().filter(|_| is_fork).unwrap_or(&fake);
        lock(&target.state).spawns.push(FakeSpawn { args, env });
        Ok(ResolvedSpawnCommand {
            command: "node".to_owned(),
            args: vec!["-e".to_owned(), RELAY.to_owned(), target.port.to_string()],
            shell: false,
        })
    })
}

thread_local! {
    static LAST_SESSION: RefCell<Weak<PiSession>> = const { RefCell::new(Weak::new()) };
}

/// Lets a test reach the session behind the runtime it opens.
pub fn remember_session(session: &Arc<PiSession>) {
    LAST_SESSION.with(|last| *last.borrow_mut() = Arc::downgrade(session));
}

/// An opened runtime and the events it emitted.
pub struct TestRuntime {
    pub runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    session: Weak<PiSession>,
    pub thread_id: String,
    events: mpsc::UnboundedReceiver<Result<Value, ProviderAdapterV2Error>>,
    /// `runtime.providerSession`, from its last update.
    provider_session: Value,
    _folder: tempfile::TempDir,
}

pub async fn open_runtime(fake: &Arc<FakePi>) -> TestRuntime {
    open_runtime_with(fake, OpenRuntime::default()).await
}

pub async fn open_runtime_with(fake: &Arc<FakePi>, open: OpenRuntime) -> TestRuntime {
    try_open_runtime(fake, open).await.unwrap()
}

pub async fn try_open_runtime(
    fake: &Arc<FakePi>,
    open: OpenRuntime,
) -> Result<TestRuntime, ProviderAdapterV2Error> {
    let folder = tempfile::tempdir().unwrap();
    let folder_path = folder.path().to_string_lossy().into_owned();
    let attachments = folder.path().to_path_buf();
    let warnings = open.warnings;
    let mut services = PiAdapterServices {
        resolve_spawn: resolve_spawn(fake, open.fork_fake),
        agent_scope: Arc::new(AgentScope),
        host: PiProviderHost {
            cwd: open.cwd.unwrap_or_else(|| folder_path.clone()),
            provider_status_cache_dir: folder_path,
            resolve_attachment_path: Arc::new(move |attachment: &Value| {
                let path = attachments.join(attachment["id"].as_str()?);
                Some(path.to_string_lossy().into_owned())
            }),
            resolve_extracted_text_path: None,
            track_agent: None,
        },
        mcp_sessions: open.mcp_sessions,
        log_warning: Arc::new(move |message, _| lock(&warnings).push(message.to_owned())),
        timeouts: open.timeouts,
    };
    if let Some(adjust) = open.adjust {
        adjust(&mut services);
    }
    let options = PiAdapterV2Options {
        instance_id: PI_INSTANCE_ID.to_owned(),
        settings: PiSettings {
            enabled: true,
            binary_path: "pi".to_owned(),
            launch_args: open.launch_args,
            tool_profile: ToolProfile::Auto,
            custom_models: Vec::new(),
        },
        environment: relay_environment(),
        gateway: None,
        linked_to_inference_server: false,
        driver_kind: None,
        default_binary: None,
        continuation_requests: open.continuation_requests,
    };
    let runtime = make_pi_adapter_v2(options, services)
        .open_session(ProviderAdapterV2OpenSessionInput {
            thread_id: open.thread_id.clone(),
            provider_session_id: open.provider_session_id,
            model_selection: model_selection(&open.model),
            runtime_policy: runtime_policy(),
            prompt_suggestions: None,
            resume_from_session: None,
            initial_native_thread_id: open.initial_native_thread_id,
            initial_provider_item_identity_version: None,
        })
        .await?;
    let (sender, events) = mpsc::unbounded_channel();
    let mut stream = runtime.events();
    tokio::spawn(async move {
        use futures::StreamExt;
        while let Some(event) = stream.next().await {
            let event =
                event.map(|event: ProviderAdapterV2Event| serde_json::to_value(event).unwrap());
            if sender.send(event).is_err() {
                return;
            }
        }
    });
    Ok(TestRuntime {
        provider_session: runtime.provider_session().clone(),
        runtime,
        session: LAST_SESSION.with(|last| last.borrow().clone()),
        thread_id: open.thread_id,
        events,
        _folder: folder,
    })
}

impl TestRuntime {
    /// The next event the predicate accepts, as JSON; the ones before it are dropped.
    pub async fn take_event(&mut self, mut predicate: impl FnMut(&Value) -> bool) -> Value {
        let wait = async {
            while let Some(event) = self.next_event().await {
                let event = event.unwrap();
                if predicate(&event) {
                    return Some(event);
                }
            }
            None
        };
        tokio::time::timeout(PATIENCE, wait)
            .await
            .expect("the event did not come in time")
            .expect("the events ended before the awaited one")
    }

    pub async fn take_type(&mut self, kind: &str) -> Value {
        self.take_event(|event| event["type"] == kind).await
    }

    pub async fn take_session_status(&mut self, status: &str) -> Value {
        self.take_event(|event| {
            event["type"] == "provider_session.updated"
                && event["providerSession"]["status"] == status
        })
        .await
    }

    /// `None` once the runtime's events ended.
    pub async fn next_event(&mut self) -> Option<Result<Value, ProviderAdapterV2Error>> {
        let event = self.events.recv().await?;
        if let Ok(event) = &event
            && event["type"] == "provider_session.updated"
        {
            self.provider_session = event["providerSession"].clone();
        }
        Some(event)
    }

    /// The events that already arrived.
    pub fn arrived_events(&mut self) -> Vec<Value> {
        let mut arrived = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            arrived.extend(event);
        }
        arrived
    }

    /// `runtime.providerSession` as of the events taken so far.
    pub fn provider_session(&self) -> &Value {
        &self.provider_session
    }

    pub fn session(&self) -> Arc<PiSession> {
        self.session.upgrade().unwrap()
    }

    pub fn ensure_input(&self) -> ProviderAdapterV2EnsureThreadInput {
        ProviderAdapterV2EnsureThreadInput {
            thread_id: self.thread_id.clone(),
            title: None,
            model_selection: model_selection(PI_INHERIT_MODEL_SLUG),
            runtime_policy: runtime_policy(),
            provider_session_id: None,
            existing_provider_thread: None,
            force_new_native_thread: None,
        }
    }

    pub async fn ensure_thread(&self) -> Value {
        self.runtime
            .ensure_thread(self.ensure_input())
            .await
            .unwrap()
    }

    pub async fn resume(&self, provider_thread: &Value) -> Result<Value, ProviderAdapterV2Error> {
        self.runtime
            .resume_thread(ProviderAdapterV2ResumeThreadInput {
                provider_thread: provider_thread.clone(),
                thread_id: None,
                model_selection: None,
                runtime_policy: None,
                imported_native_session: None,
            })
            .await
    }

    /// The id of the turn that runs next.
    pub async fn running_turn_id(&mut self) -> String {
        let event = self
            .take_event(|event| {
                event["type"] == "provider_turn.updated"
                    && event["providerTurn"]["status"] == "running"
            })
            .await;
        text(&event["providerTurn"], "id")
    }

    pub async fn take_item(&mut self, kind: &str) -> Value {
        self.take_event(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == kind
        })
        .await["turnItem"]
            .take()
    }

    pub async fn take_item_with(&mut self, kind: &str, status: &str) -> Value {
        self.take_event(|event| {
            let item = &event["turnItem"];
            event["type"] == "turn_item.updated" && item["type"] == kind && item["status"] == status
        })
        .await["turnItem"]
            .take()
    }

    /// The status of the next `turn.terminal`.
    pub async fn terminal_status(&mut self) -> String {
        text(&self.take_type("turn.terminal").await, "status")
    }

    /// The next pending dialog's id.
    pub async fn pending_dialog(&mut self) -> Value {
        self.take_event(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "pending"
        })
        .await["runtimeRequest"]
            .take()
    }

    pub async fn answer(&self, dialog: &Value, decision: ProviderApprovalDecision) {
        self.runtime
            .respond_to_runtime_request(ProviderAdapterV2RuntimeRequestResponseInput {
                request_id: text(dialog, "id"),
                decision: Some(decision),
                feedback: None,
                answers: None,
            })
            .await
            .unwrap();
    }

    pub async fn interrupt(&self, provider_thread: &Value, turn_id: &str, restart: bool) {
        self.runtime
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: provider_thread.clone(),
                provider_turn_id: turn_id.to_owned(),
                request_runtime_restart: restart.then_some(true),
            })
            .await
            .unwrap();
    }

    pub async fn steer(
        &self,
        provider_thread: &Value,
        turn_id: &str,
        message_id: &str,
        text: &str,
    ) {
        self.runtime
            .steer_turn(ProviderAdapterV2SteerInput {
                thread_id: self.thread_id.clone(),
                run_id: format!("run:{}:1", self.thread_id),
                provider_thread: provider_thread.clone(),
                provider_turn_id: turn_id.to_owned(),
                message: ProviderAdapterV2TurnMessage {
                    message_id: message_id.to_owned(),
                    text: text.to_owned(),
                    attachments: Vec::new(),
                    created_by: OrchestrationV2Actor::User,
                    creation_source: OrchestrationV2CreationSource::Web,
                    scheduled_task_id: None,
                    sender_thread_id: None,
                },
                model_selection: None,
                app_context: None,
            })
            .await
            .unwrap();
    }

    pub async fn has_background_work(&self) -> bool {
        self.runtime.has_pending_background_work().unwrap().await
    }

    pub async fn start_turn(&self, provider_thread: &Value, turn: Turn) {
        self.try_start_turn(provider_thread, turn).await.unwrap();
    }

    pub async fn try_start_turn(
        &self,
        provider_thread: &Value,
        turn: Turn,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.runtime
            .start_turn(self.turn_input(provider_thread, turn))
            .await
    }

    pub fn turn_input(&self, provider_thread: &Value, turn: Turn) -> ProviderAdapterV2TurnInput {
        let thread_id = &self.thread_id;
        let ordinal = turn.run_ordinal;
        let run_id = format!("run:{thread_id}:{ordinal}");
        let now = now_iso();
        ProviderAdapterV2TurnInput {
            app_thread: json!({
                "id": thread_id,
                "title": "Pi test thread",
                "providerInstanceId": PI_INSTANCE_ID,
                "createdAt": now,
                "updatedAt": now,
            }),
            thread_id: thread_id.clone(),
            run_ordinal: ordinal,
            native_thread_has_turns: None,
            provider_turn_ordinal: ordinal,
            restart_continuation_of_run_id: None,
            resume: None,
            attempt_id: format!("run-attempt:{run_id}:1"),
            root_node_id: format!("node:{run_id}:root"),
            run_id,
            provider_thread: provider_thread.clone(),
            message: ProviderAdapterV2TurnMessage {
                message_id: format!("message:{thread_id}:{ordinal}"),
                text: turn.text,
                attachments: turn.attachments,
                created_by: if turn.continuation {
                    OrchestrationV2Actor::Agent
                } else {
                    OrchestrationV2Actor::User
                },
                creation_source: if turn.continuation {
                    OrchestrationV2CreationSource::Provider
                } else {
                    OrchestrationV2CreationSource::Web
                },
                scheduled_task_id: None,
                sender_thread_id: None,
            },
            inline_context_length: None,
            model_selection: turn.selection,
            runtime_policy: runtime_policy(),
            app_context: turn.app_context,
        }
    }
}

/// The arguments of the test file's `startTurn`.
pub struct Turn {
    pub text: String,
    pub selection: ModelSelection,
    pub attachments: Vec<Value>,
    pub run_ordinal: u64,
    pub continuation: bool,
    pub app_context: Option<Vec<ProviderAdapterV2AppContextEntry>>,
}

impl Default for Turn {
    fn default() -> Self {
        Self {
            text: "Hello pi".to_owned(),
            selection: model_selection(PI_INHERIT_MODEL_SLUG),
            attachments: Vec::new(),
            run_ordinal: 1,
            continuation: false,
            app_context: None,
        }
    }
}

impl Turn {
    pub fn text(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Self::default()
        }
    }

    pub fn ordinal(run_ordinal: u64) -> Self {
        Self {
            run_ordinal,
            ..Self::default()
        }
    }

    pub fn model(model: &str) -> Self {
        Self {
            selection: model_selection(model),
            ..Self::default()
        }
    }

    pub fn continuation(run_ordinal: u64) -> Self {
        Self {
            text: "Synthetic wake".to_owned(),
            run_ordinal,
            continuation: true,
            ..Self::default()
        }
    }
}
