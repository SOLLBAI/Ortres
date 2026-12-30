//! Muse for the threads ortresd runs. Its SDK is JavaScript, so one Node process hosts it for all
//! sessions (`MuseSdkWorker.ts`). It starts with the first session and ends with the last.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared, join_all, ready};
use ortres_provider::node_child_process::{ChildCommand, ChildScope, spawn_child};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_muse::server_adapter::tools_with_native_rows::{
    MuseAdapterServices, MuseProviderHost, make_muse_adapter_v2,
};
use ortres_provider::provider_muse::server_adapter::{
    CreateMuseHostFn, MuseAdapterV2Options, MuseCommandOptions, MuseHost, MuseNativeEventLogFn,
    MuseNotificationHandler, MuseProcessExit, MuseProtocolErrorHandler, MuseRpcError,
    MuseRpcFuture, MuseServerRequestHandler, MuseSettings as MuseAdapterSettings,
    OnMuseProcessExit,
};
use ortres_provider::provider_muse::settings::MuseSettings;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessWatch;
use ortres_provider::server_sdk::{MuseSdkError, MuseSdkHostOptions, make_muse_environment};
use ortres_shared::agent_scope::AgentScopeShape;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use super::node_cursor::{ResolveSdkWorker, sdk_worker};
use super::node_drivers::NodeDriversInput;
use crate::acp_registry_host::open_code_host;
use crate::provider::codex_adapter_v2::node_host::ORCHESTRATION_CODEX;

const USAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// Muse leads a process group of its own, so only the SDK in the worker can end it. ortresd gives
/// its agents ten seconds when it stops.
const CLOSE_GRACE: Duration = Duration::from_secs(8);
const KILL_GRACE: Duration = Duration::from_secs(1);
const WORKER_ENDED: &str = "The Muse SDK worker ended.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops every Muse worker of this process. Call it after their sessions have ended.
pub async fn close_all() {
    let all: Vec<_> = lock(&ALL).iter().filter_map(Weak::upgrade).collect();
    join_all(all.iter().map(|workers| workers.close())).await;
}

static ALL: Mutex<Vec<Weak<MuseWorkers>>> = Mutex::new(Vec::new());

/// Leases one worker to every open host.
pub struct MuseWorkers {
    resolve_launch: ResolveSdkWorker,
    agent_scope: Arc<dyn AgentScopeShape>,
    watch: Option<AcpProcessWatch>,
    environment: HashMap<String, String>,
    current: tokio::sync::Mutex<Current>,
}

#[derive(Default)]
struct Current {
    stopped: bool,
    worker: Option<Arc<Worker>>,
}

/// The one for all instances.
pub fn make_workers(input: &NodeDriversInput) -> Arc<MuseWorkers> {
    let node = Arc::clone(&input.node);
    let process = &input.process;
    MuseWorkers::new(
        Arc::new(move || {
            let node = Arc::clone(&node);
            async move { sdk_worker(&node, "muse").await }.boxed()
        }),
        Arc::clone(&process.agent_scope),
        process.watch.clone(),
        process.environment.clone(),
    )
}

impl MuseWorkers {
    pub fn new(
        resolve_launch: ResolveSdkWorker,
        agent_scope: Arc<dyn AgentScopeShape>,
        watch: Option<AcpProcessWatch>,
        mut environment: HashMap<String, String>,
    ) -> Arc<Self> {
        environment.insert("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned());
        let workers = Arc::new(Self {
            resolve_launch,
            agent_scope,
            watch,
            environment,
            current: tokio::sync::Mutex::default(),
        });
        let mut all = lock(&ALL);
        all.retain(|workers| workers.strong_count() > 0);
        all.push(Arc::downgrade(&workers));
        workers
    }

    async fn acquire(&self) -> Result<Arc<Worker>, String> {
        let mut current = self.current.lock().await;
        if current.stopped {
            return Err("The server is stopping.".to_owned());
        }
        let worker = match &current.worker {
            Some(worker) if !worker.shared.has_ended() => Arc::clone(worker),
            _ => Arc::new(self.spawn().await?),
        };
        worker.users.fetch_add(1, Ordering::SeqCst);
        current.worker = Some(Arc::clone(&worker));
        Ok(worker)
    }

    /// Ends the worker with its last host, before another one can start.
    async fn release(&self, worker: &Arc<Worker>) {
        let mut current = self.current.lock().await;
        if worker.users.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        if current
            .worker
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, worker))
        {
            current.worker = None;
        }
        worker.close().await;
    }

    async fn close(&self) {
        let mut current = self.current.lock().await;
        current.stopped = true;
        if let Some(worker) = current.worker.take() {
            worker.close().await;
        }
    }

    async fn spawn(&self) -> Result<Worker, String> {
        let launch = (self.resolve_launch)().await?;
        let environment = self.environment.clone();
        let wrapped = self
            .agent_scope
            .wrap(
                launch.command,
                launch.args,
                "muse-sdk".to_owned(),
                None,
                Some(environment.clone()),
                None,
                Some(true),
            )
            .await;
        let child = spawn_child(&ChildCommand {
            command: wrapped.command,
            args: wrapped.args,
            env: Some(environment.into_iter().collect()),
            force_kill_after: Some(KILL_GRACE),
            ..ChildCommand::default()
        })
        .map_err(|error| error.to_string())?;
        let watched = match (&self.watch, child.scope.pid()) {
            (Some(watch), Some(pid)) => Some(watch(pid)),
            _ => None,
        };
        let (input, lines) = mpsc::unbounded_channel();
        let shared = Arc::new(WorkerShared::default());
        tokio::spawn(write_lines(child.scope.take_stdin(), lines));
        tokio::spawn(discard(child.stderr));
        let reading = read_messages(child.stdout, Arc::clone(&shared), input.downgrade());
        let exited = child.scope.exit_code();
        tokio::spawn(async move {
            reading.await;
            let _ = exited.await;
            drop(watched);
        });
        Ok(Worker {
            input,
            shared,
            next_id: AtomicU64::new(1),
            users: AtomicUsize::new(0),
            child: child.scope,
            unit: wrapped.unit,
            agent_scope: Arc::clone(&self.agent_scope),
        })
    }
}

struct Worker {
    input: mpsc::UnboundedSender<String>,
    shared: Arc<WorkerShared>,
    next_id: AtomicU64,
    /// Changed only while `MuseWorkers::current` is locked.
    users: AtomicUsize,
    child: ChildScope,
    unit: Option<String>,
    agent_scope: Arc<dyn AgentScopeShape>,
}

impl Worker {
    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Sends the request at once; the future only waits for its answer.
    fn call(&self, id: u64, mut request: Value) -> MuseRpcFuture {
        request["id"] = json!(id);
        let (answer, answered) = oneshot::channel();
        let sent = match lock(&self.shared.pending).as_mut() {
            Some(pending) => {
                pending.insert(id, answer);
                self.input.send(line(&request)).is_ok()
            }
            None => false,
        };
        async move {
            let answer = if sent { answered.await.ok() } else { None };
            answer.unwrap_or_else(|| Err(worker_ended()))
        }
        .boxed()
    }

    async fn close(&self) {
        let ended = async {
            let _ = self.call(self.next_id(), json!({ "type": "close" })).await;
            let _ = self.child.exit_code().await;
        };
        let _ = tokio::time::timeout(CLOSE_GRACE, ended).await;
        self.child.close().await;
        if let Some(unit) = &self.unit {
            self.agent_scope.stop(unit.clone()).await;
        }
    }
}

fn worker_ended() -> MuseRpcError {
    MuseRpcError {
        message: WORKER_ENDED.to_owned(),
        ..MuseRpcError::default()
    }
}

fn line(message: &Value) -> String {
    format!("{message}\n")
}

type Answer = Result<Value, MuseRpcError>;

struct WorkerShared {
    /// `None` once the worker has ended.
    pending: Mutex<Option<HashMap<u64, oneshot::Sender<Answer>>>>,
    hosts: Mutex<HashMap<u64, Arc<HostState>>>,
}

impl Default for WorkerShared {
    fn default() -> Self {
        Self {
            pending: Mutex::new(Some(HashMap::new())),
            hosts: Mutex::default(),
        }
    }
}

impl WorkerShared {
    fn has_ended(&self) -> bool {
        lock(&self.pending).is_none()
    }

    /// Dropping the pending requests fails them.
    fn end(&self) {
        lock(&self.pending).take();
        let hosts: Vec<_> = lock(&self.hosts).drain().collect();
        for (_, host) in hosts {
            host.closed.send_replace(true);
        }
    }

    fn receive(&self, mut message: Value, input: &mpsc::WeakUnboundedSender<String>) {
        if message["type"] == "response" {
            let id = message["id"].as_u64().unwrap_or_default();
            let waiting = lock(&self.pending)
                .as_mut()
                .and_then(|pending| pending.remove(&id));
            if let Some(waiting) = waiting {
                let _ = waiting.send(answer_of(&mut message));
            }
            return;
        }
        let host = message["hostId"].as_u64();
        let Some(host) = host.and_then(|id| lock(&self.hosts).get(&id).cloned()) else {
            return;
        };
        let method = message["method"].as_str().unwrap_or_default();
        match message["type"].as_str().unwrap_or_default() {
            "notification" => {
                let method = method.to_owned();
                host.notify(method, message["params"].take());
            }
            "protocolError" => {
                if let Some(handler) = &*lock(&host.on_protocol_error) {
                    handler(text(&message["message"]));
                }
            }
            "serverRequest" => {
                let mut answer = json!({ "type": "serverResponse", "id": message["id"] });
                match &*lock(&host.on_server_request) {
                    Some(handler) => match handler(method) {
                        Ok(result) => answer["result"] = result,
                        Err(error) => answer["error"] = json!(error),
                    },
                    None => answer["error"] = json!("Nobody answers Muse's requests yet."),
                }
                if let Some(input) = input.upgrade() {
                    let _ = input.send(line(&answer));
                }
            }
            "closed" => {
                host.closed.send_replace(true);
            }
            "processExit" => {
                let exit = host.exit_of(&message);
                (host.on_process_exit)(exit);
            }
            "exited" => {
                let exit = host.exit_of(&message);
                host.exited.send_replace(Some(exit));
            }
            _ => {}
        }
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn answer_of(message: &mut Value) -> Answer {
    if message["ok"] == true {
        return Ok(message["result"].take());
    }
    let error = &message["error"];
    Err(MuseRpcError {
        message: text(&error["message"]),
        code: error["code"].as_i64(),
        kind: error["kind"].as_str().map(str::to_owned),
    })
}

async fn read_messages(
    stdout: Option<ChildStdout>,
    shared: Arc<WorkerShared>,
    input: mpsc::WeakUnboundedSender<String>,
) {
    if let Some(stdout) = stdout {
        let mut stdout = BufReader::new(stdout);
        let mut bytes = Vec::new();
        while matches!(stdout.read_until(b'\n', &mut bytes).await, Ok(length) if length > 0) {
            // The line is left out of the log: it can quote the conversation.
            match ortres_protocol::frame::decode_frame(&String::from_utf8_lossy(&bytes)) {
                Ok(messages) => {
                    for message in messages {
                        shared.receive(message, &input);
                    }
                }
                Err(_) => tracing::warn!("The Muse SDK worker sent an unreadable line"),
            }
            bytes.clear();
        }
    }
    shared.end();
}

/// Closes stdin after the last line, on which the worker closes its hosts and ends.
async fn write_lines(stdin: Option<ChildStdin>, mut lines: mpsc::UnboundedReceiver<String>) {
    let Some(mut stdin) = stdin else { return };
    while let Some(line) = lines.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
}

/// Muse's own stderr comes in the messages; this is what Node prints.
async fn discard(stderr: Option<ChildStderr>) {
    if let Some(mut stderr) = stderr {
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    }
}

struct HostState {
    notifications: Mutex<Notifications>,
    on_protocol_error: Mutex<Option<MuseProtocolErrorHandler>>,
    on_server_request: Mutex<Option<MuseServerRequestHandler>>,
    on_process_exit: OnMuseProcessExit,
    closed: watch::Sender<bool>,
    exited: watch::Sender<Option<MuseProcessExit>>,
    stderr_tail: Mutex<Vec<String>>,
}

enum Notifications {
    /// Muse can speak before the adapter listens.
    Early(Vec<(String, Value)>),
    To(MuseNotificationHandler),
}

impl HostState {
    fn new(on_process_exit: OnMuseProcessExit) -> Self {
        Self {
            notifications: Mutex::new(Notifications::Early(Vec::new())),
            on_protocol_error: Mutex::default(),
            on_server_request: Mutex::default(),
            on_process_exit,
            closed: watch::Sender::new(false),
            exited: watch::Sender::new(None),
            stderr_tail: Mutex::default(),
        }
    }

    fn notify(&self, method: String, params: Value) {
        match &mut *lock(&self.notifications) {
            Notifications::Early(early) => early.push((method, params)),
            Notifications::To(handler) => handler(method, params),
        }
    }

    fn exit_of(&self, message: &Value) -> MuseProcessExit {
        let tail = message["stderrTail"].as_array();
        *lock(&self.stderr_tail) = tail.into_iter().flatten().map(text).collect();
        MuseProcessExit {
            code: message["code"].as_i64(),
            signal: message["signal"].as_str().map(str::to_owned),
        }
    }
}

type Closing = Shared<BoxFuture<'static, Result<(), String>>>;

/// A host's share of the worker. Dropping it closes the host in the background.
struct Lease {
    workers: Arc<MuseWorkers>,
    worker: Arc<Worker>,
    host_id: u64,
    closing: Mutex<Option<Closing>>,
}

impl Lease {
    fn close(&self) -> Closing {
        let mut closing = lock(&self.closing);
        let started = closing.get_or_insert_with(|| {
            let (workers, worker) = (Arc::clone(&self.workers), Arc::clone(&self.worker));
            let host_id = self.host_id;
            let request = json!({ "type": "closeHost", "hostId": host_id });
            let asked = worker.call(worker.next_id(), request);
            let closed = tokio::spawn(async move {
                let answer = asked.await;
                lock(&worker.shared.hosts).remove(&host_id);
                let has_ended = worker.shared.has_ended();
                workers.release(&worker).await;
                match answer {
                    Err(error) if !has_ended => Err(error.message),
                    _ => Ok(()),
                }
            });
            async move { closed.await.unwrap_or_else(|error| Err(error.to_string())) }
                .boxed()
                .shared()
        });
        started.clone()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if tokio::runtime::Handle::try_current().is_ok() {
            drop(self.close());
        }
    }
}

struct NodeMuseHost {
    lease: Lease,
    state: Arc<HostState>,
    granted_capabilities: Vec<String>,
    command_ids: CommandIds,
}

/// `createMuseSdkHostEffect` over these workers.
pub fn host_maker(workers: &Arc<MuseWorkers>) -> CreateMuseHostFn {
    let workers = Arc::clone(workers);
    Arc::new(move |options, on_process_exit| {
        open_host(Arc::clone(&workers), options, on_process_exit).boxed()
    })
}

/// `createMuseSdkHostEffect`, in the worker.
async fn open_host(
    workers: Arc<MuseWorkers>,
    options: MuseSdkHostOptions,
    on_process_exit: OnMuseProcessExit,
) -> Result<Arc<dyn MuseHost>, MuseSdkError> {
    let failed = |cause: String| MuseSdkError::new("start", cause);
    let worker = workers.acquire().await.map_err(failed)?;
    let host_id = worker.next_id();
    let state = Arc::new(HostState::new(on_process_exit));
    lock(&worker.shared.hosts).insert(host_id, Arc::clone(&state));
    let lease = Lease {
        workers,
        worker,
        host_id,
        closing: Mutex::default(),
    };
    let request = json!({ "type": "open", "options": host_options(options) });
    let opened = lease.worker.call(host_id, request).await;
    let opened = match opened {
        Ok(opened) => opened,
        Err(error) => {
            let _ = lease.close().await;
            return Err(failed(error.message));
        }
    };
    let capabilities = opened["grantedCapabilities"].as_array();
    Ok(Arc::new(NodeMuseHost {
        granted_capabilities: capabilities.into_iter().flatten().map(text).collect(),
        lease,
        state,
        command_ids: CommandIds::default(),
    }))
}

fn host_options(options: MuseSdkHostOptions) -> Value {
    let fields = [
        ("binaryPath", json!(options.binary_path)),
        ("launchArgs", json!(options.launch_args)),
        ("launch", json!(options.launch)),
        ("cwd", json!(options.cwd)),
        ("environment", json!(options.environment)),
        ("runtimeMode", json!(options.runtime_mode)),
        ("readOnly", json!(options.read_only)),
        ("sessionLogging", json!(options.session_logging)),
        ("startupTimeoutMs", json!(options.startup_timeout_ms)),
    ];
    let set = fields.into_iter().filter(|(_, value)| !value.is_null());
    Value::Object(
        set.map(|(name, value)| (name.to_owned(), value))
            .collect::<Map<_, _>>(),
    )
}

/// The SDK's UUIDv7 command ids, which count up within a millisecond.
#[derive(Default)]
struct CommandIds(Mutex<(u64, u16)>);

impl CommandIds {
    fn mint(&self) -> String {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = since.map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
        self.mint_at(now)
    }

    fn mint_at(&self, now: u64) -> String {
        let (time, sequence) = {
            let mut last = lock(&self.0);
            *last = match *last {
                (time, _) if now > time => (now, 0),
                (time, 0x0fff) => (time + 1, 0),
                (time, sequence) => (time, sequence + 1),
            };
            *last
        };
        let mut bytes = *Uuid::new_v4().as_bytes();
        bytes[..6].copy_from_slice(&time.to_be_bytes()[2..]);
        let [high, low] = sequence.to_be_bytes();
        bytes[6] = 0x70 | high;
        bytes[7] = low;
        Uuid::from_bytes(bytes).to_string()
    }
}

impl MuseHost for NodeMuseHost {
    fn mint_command_id(&self) -> String {
        self.command_ids.mint()
    }

    fn command(&self, method: &str, params: Value, options: MuseCommandOptions) -> MuseRpcFuture {
        // Always named here, so that one source counts the ids of a connection.
        let command_id = options.command_id.unwrap_or_else(|| self.mint_command_id());
        let mut sent = json!({ "commandId": command_id });
        if let Some(max_attempts) = options.max_attempts {
            sent["maxAttempts"] = json!(max_attempts);
        }
        let request = json!({
            "type": "command",
            "hostId": self.lease.host_id,
            "method": method,
            "params": params,
            "options": sent,
        });
        self.lease.worker.call(self.lease.worker.next_id(), request)
    }

    fn request(&self, method: &str, params: Value) -> MuseRpcFuture {
        let request = json!({
            "type": "request",
            "hostId": self.lease.host_id,
            "method": method,
            "params": params,
        });
        self.lease.worker.call(self.lease.worker.next_id(), request)
    }

    fn on_notification(&self, handler: MuseNotificationHandler) {
        let mut notifications = lock(&self.state.notifications);
        if let Notifications::Early(early) = &mut *notifications {
            for (method, params) in early.drain(..) {
                handler(method, params);
            }
        }
        *notifications = Notifications::To(handler);
    }

    fn on_protocol_error(&self, handler: MuseProtocolErrorHandler) {
        *lock(&self.state.on_protocol_error) = Some(handler);
    }

    fn on_server_request(&self, handler: MuseServerRequestHandler) {
        *lock(&self.state.on_server_request) = Some(handler);
    }

    fn closed(&self) -> BoxFuture<'static, ()> {
        let mut closed = self.state.closed.subscribe();
        async move {
            if closed.wait_for(|closed| *closed).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        .boxed()
    }

    fn granted_capabilities(&self) -> Vec<String> {
        self.granted_capabilities.clone()
    }

    /// Stays open when the worker ended instead of Muse: then only `closed` can say so.
    fn exited(&self) -> BoxFuture<'static, MuseProcessExit> {
        let mut exited = self.state.exited.subscribe();
        async move {
            let exit = exited.wait_for(Option::is_some).await;
            match exit.ok().and_then(|exit| exit.clone()) {
                Some(exit) => exit,
                None => std::future::pending().await,
            }
        }
        .boxed()
    }

    fn stderr_tail(&self) -> Vec<String> {
        lock(&self.state.stderr_tail).clone()
    }

    fn close(&self) -> BoxFuture<'static, Result<(), String>> {
        self.lease.close().boxed()
    }
}

pub fn make_muse(
    input: &NodeDriversInput,
    workers: &Arc<MuseWorkers>,
    instance: ProviderDriverCreateInput<MuseSettings>,
) -> Arc<dyn ProviderAdapterV2> {
    let acp = &input.acp;
    let id = instance.instance_id;
    // An inherited META_API_KEY is dropped so that Muse uses its login; the instance's own wins.
    let environment = merge_provider_instance_environment(
        Some(&provider_instance_variables(&instance.environment)),
        &make_muse_environment(&acp.host_environment),
        &acp.home,
        &acp.platform,
    );
    let options = MuseAdapterV2Options {
        settings: MuseAdapterSettings {
            enabled: instance.enabled,
            binary_path: ortres_paths::expand_home_path(&instance.config.binary_path, &acp.home),
            custom_models: instance.config.custom_models,
        },
        environment,
        model_catalog: Some({
            let (instances, id) = (input.instances.clone(), id.clone());
            Arc::new(move || {
                let mut status = instances.status(&id).unwrap_or_default();
                let models = match status["models"].take() {
                    Value::Array(models) => models,
                    _ => Vec::new(),
                };
                ready(models).boxed()
            })
        }),
        create_host: host_maker(workers),
        request_timeout_ms: None,
        native_event_logger: acp.native_events.clone().map(|write| {
            Arc::new(move |event, thread_id| {
                let written = write(event, thread_id);
                async move {
                    let _ = written.await;
                }
                .boxed()
            }) as MuseNativeEventLogFn
        }),
        on_usage_limits: Some({
            let (node, id) = (Arc::clone(&input.node), id.clone());
            // Node's driver leaves out a late report and keeps the newest for its status checks.
            Arc::new(move |report| {
                let mut sent = json!({ "windows": report.windows, "checkedAt": report.checked_at });
                if let Some(auth_label) = report.auth_label {
                    sent["authLabel"] = json!(auth_label);
                }
                let request =
                    json!({ "op": "usageLimits", "providerInstanceId": id, "report": sent });
                let node = Arc::clone(&node);
                async move {
                    let told = node.call(ORCHESTRATION_CODEX, request, USAGE_TIMEOUT);
                    if told.await.is_err() {
                        tracing::debug!("Node did not take the usage limits of a Muse session");
                    }
                }
                .boxed()
            })
        }),
        continuation_requests: Some({
            let continuation_requests = input.continuation_requests.clone();
            Arc::new(move |request| {
                continuation_requests.offer(request);
                ready(()).boxed()
            })
        }),
        instance_id: id,
    };
    let host = open_code_host(&acp.adapter.paths);
    let services = MuseAdapterServices::new(
        MuseProviderHost {
            cwd: host.cwd,
            base_dir: host.base_dir,
            resolve_attachment_path: host.resolve_attachment_path,
            resolve_extracted_text_path: host.resolve_extracted_text_path,
        },
        acp.adapter.mcp_sessions.clone(),
        Arc::clone(&input.process.agent_scope),
    );
    Arc::new(make_muse_adapter_v2(options, services))
}

#[cfg(test)]
#[path = "node_muse_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
