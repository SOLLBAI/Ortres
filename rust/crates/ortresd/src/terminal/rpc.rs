//! The terminal methods of clients (`terminal.*` and `subscribeTerminalMetadata` in
//! apps/server/src/ws.ts), which reach the one `TerminalHost`.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::{FutureExt, StreamExt, stream};
use ortres_protocol::{ChunkStream, Failure, Router};
use ortres_shared::windows_system::windows_powershell_path;
use serde_json::{Map, Value, json};

use crate::methods::{is_untrimmed, require_scope};
use crate::node_calls::NodeCalls;
use crate::output_protocol::MAX_QUEUED_OUTPUT;
use crate::server_settings_codec::schema::{is_slug, longer_than};
use crate::terminal_host::{HostOptions, Listener, Subscription, TerminalHost};
use crate::terminal_launch::{Newest, NodeLaunch, NodePorts};
use crate::terminal_output_stream::{
    BehindCallback, OUTPUT_WINDOW, Subscribe, terminal_output_stream,
    terminal_output_stream_with_behind,
};
use crate::terminal_processes::SystemProcesses;
use crate::terminal_pty::PtyAdapter;
use crate::terminal_sequence::retained_history;
use crate::terminal_session::{AttachInput, OpenInput, TerminalError, WriteInput};
use crate::terminal_wire::session_key;

pub const OPEN: &str = "terminal.open";
pub const ATTACH: &str = "terminal.attach";
pub const OBSERVE: &str = "terminal.observe";
pub const WRITE: &str = "terminal.write";
pub const RESIZE: &str = "terminal.resize";
pub const CLEAR: &str = "terminal.clear";
pub const CLOSE: &str = "terminal.close";
pub const SUBSCRIBE_METADATA: &str = "subscribeTerminalMetadata";

const CLIENT_METHODS: [&str; 8] = [
    OPEN,
    ATTACH,
    OBSERVE,
    WRITE,
    RESIZE,
    CLEAR,
    CLOSE,
    SUBSCRIBE_METADATA,
];

/// `makePrepareTerminalLaunch` in apps/server/src/workspace/restoreMissingWorktree.ts, without the
/// restore, which the host asks for (`LaunchHooks::restore`).
pub const PREPARE_LAUNCH: &str = "terminalPrepareLaunch";
/// Past Node's own 40 s limit on an answer (`HANDLER_TIMEOUT`).
const PREPARE_TIMEOUT: Duration = Duration::from_secs(45);

const ID_MAX_LENGTH: usize = 128;
const ENV_MAX_PROPERTIES: usize = 128;
const ENV_KEY_MAX_LENGTH: usize = 128;
const ENV_VALUE_MAX_LENGTH: usize = 8_192;
/// `TERMINAL_WRITE_MAX_LENGTH` in packages/contracts/src/terminal.ts.
const WRITE_MAX_LENGTH: usize = 65_536;
/// `PROVIDER_SLUG_MAX_CHARS` in packages/contracts/src/providerInstance.ts.
const PROVIDER_SLUG_MAX_CHARS: usize = 64;

/// The terminals of this process.
pub struct Terminals {
    host: OnceLock<Arc<TerminalHost>>,
}

pub static TERMINALS: Terminals = Terminals::new();

impl Terminals {
    pub const fn new() -> Self {
        Self {
            host: OnceLock::new(),
        }
    }

    /// Whether the terminals are here. Until then every request for one fails.
    pub fn are_here(&self) -> bool {
        self.host.get().is_some()
    }

    pub(crate) fn host(&self) -> Result<Arc<TerminalHost>, Failure> {
        let host = self.host.get().cloned();
        host.ok_or_else(|| Failure::Die(json!("ortresd has no terminals")))
    }

    /// Starts the terminals. The answer says whether they are here; a second call changes nothing.
    pub fn start(
        &self,
        node: &Arc<NodeCalls>,
        pty: Option<Arc<dyn PtyAdapter>>,
        payload: &Value,
    ) -> Result<Value, Failure> {
        if self.are_here() {
            return Ok(json!(true));
        }
        let folder = |key: &str| {
            let path = payload[key].as_str();
            path.map(str::to_owned)
                .ok_or_else(|| invalid("internal.terminal.start"))
        };
        let logs_dir = PathBuf::from(folder("logsDir")?);
        let managed = (
            folder("managedBinaryCacheDir")?,
            folder("managedBinaryToolsDir")?,
        );
        let Some(pty) = pty else {
            return Ok(json!(false));
        };
        let powershell = windows_powershell_path(&|name| std::env::var(name).ok());
        let mut options = HostOptions::new(
            logs_dir,
            pty,
            Arc::new(NodeLaunch::new(node.clone())),
            Arc::new(NodePorts::new(node.clone())),
            Arc::new(SystemProcesses::new(
                ortres_shared::host_process::platform(),
                powershell,
            )),
        );
        options.managed_binaries = Some(managed);
        let host =
            TerminalHost::start(options).map_err(|error| Failure::Die(json!(error.to_string())))?;
        // Nothing above waits, so no other `start` can have come between.
        Ok(json!(self.host.set(host).is_ok()))
    }

    /// Ends every shell. It must run on every way out of ortresd.
    pub async fn shutdown(&self) {
        if let Some(host) = self.host.get() {
            host.shutdown().await;
        }
    }

    /// For whoever does not wait for `shutdown`: kills every shell and saves its history.
    pub async fn stop_now(&self) {
        if let Some(host) = self.host.get() {
            host.stop_now().await;
        }
    }

    #[cfg(test)]
    pub fn with_host(host: Arc<TerminalHost>) -> Self {
        Self {
            host: OnceLock::from(host),
        }
    }
}

impl Default for Terminals {
    fn default() -> Self {
        Self::new()
    }
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

fn failure(error: TerminalError) -> Failure {
    match error {
        TerminalError::Unavailable(message) => Failure::Die(json!(message)),
        error => Failure::Fail(error.to_wire()),
    }
}

fn done(result: Result<(), TerminalError>) -> Result<Value, Failure> {
    result.map(|()| Value::Null).map_err(failure)
}

fn is_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| !text.is_empty() && is_untrimmed(text))
}

fn is_non_blank(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.trim().is_empty())
}

fn is_terminal_id(value: &Value) -> bool {
    is_text(value)
        && value
            .as_str()
            .is_some_and(|id| !longer_than(id, ID_MAX_LENGTH))
}

fn is_size(value: &Value, maximum: u64) -> bool {
    value
        .as_u64()
        .is_some_and(|size| (1..=maximum).contains(&size))
}

fn is_cols(value: &Value) -> bool {
    is_size(value, 1000)
}

fn is_rows(value: &Value) -> bool {
    is_size(value, 500)
}

fn is_env(value: &Value) -> bool {
    let is_key = |key: &str| {
        key.len() <= ENV_KEY_MAX_LENGTH
            && key.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    value.as_object().is_some_and(|env| {
        env.len() <= ENV_MAX_PROPERTIES
            && env.iter().all(|(key, value)| {
                is_key(key)
                    && value
                        .as_str()
                        .is_some_and(|value| !longer_than(value, ENV_VALUE_MAX_LENGTH))
            })
    })
}

fn is_provider_instance_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        is_slug(id, PROVIDER_SLUG_MAX_CHARS, |first| {
            first.is_ascii_alphabetic()
        })
    })
}

fn is_launch(payload: &Value) -> bool {
    let optional = |key: &str, is_valid: fn(&Value) -> bool| payload.get(key).is_none_or(is_valid);
    optional("worktreePath", |path| path.is_null() || is_non_blank(path))
        && optional("cols", is_cols)
        && optional("rows", is_rows)
        && optional("env", is_env)
        && optional("providerInstanceId", is_provider_instance_id)
        && optional("stopOnSettle", Value::is_boolean)
}

pub fn is_client_method(tag: &str) -> bool {
    CLIENT_METHODS.contains(&tag)
}

/// Whether `payload` is an input of packages/contracts/src/terminal.ts that decodes to itself.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    if tag == SUBSCRIBE_METADATA {
        return payload.is_object();
    }
    let optional = |key: &str, is_valid: fn(&Value) -> bool| payload.get(key).is_none_or(is_valid);
    let required = |key: &str, is_valid: fn(&Value) -> bool| payload.get(key).is_some_and(is_valid);
    if !required("threadId", is_text) {
        return false;
    }
    if tag == CLOSE {
        return optional("terminalId", is_terminal_id)
            && optional("deleteHistory", Value::is_boolean);
    }
    if !required("terminalId", is_terminal_id) {
        return false;
    }
    match tag {
        OPEN => required("cwd", is_non_blank) && is_launch(payload),
        ATTACH => {
            optional("cwd", is_non_blank)
                && is_launch(payload)
                && optional("restartIfNotRunning", Value::is_boolean)
                && optional("resume", Value::is_boolean)
                && optional("maxHistoryBytes", Value::is_u64)
        }
        WRITE => {
            required("data", |data| {
                data.as_str()
                    .is_some_and(|data| !data.is_empty() && !longer_than(data, WRITE_MAX_LENGTH))
            }) && optional("binary", Value::is_boolean)
                && optional("reply", Value::is_boolean)
        }
        RESIZE => required("cols", is_cols) && required("rows", is_rows),
        CLEAR | OBSERVE => true,
        _ => false,
    }
}

fn launch_payload(input: &Value) -> Value {
    let keys = ["threadId", "cwd", "worktreePath"];
    let fields = keys
        .iter()
        .filter_map(|key| Some(((*key).to_owned(), input.get(key)?.clone())));
    Value::Object(fields.collect::<Map<_, _>>())
}

/// The input as ws.ts hands it to the terminals, and whether its folder can be restored.
///
/// An unanswered call fails the request.
async fn prepare(node: &Arc<NodeCalls>, mut input: Value) -> Result<(Value, bool), Failure> {
    let answer = node
        .call(PREPARE_LAUNCH, launch_payload(&input), PREPARE_TIMEOUT)
        .await
        .map_err(|_| Failure::Die(json!("Node did not prepare the terminal's launch")))?;
    let worktree_path = answer["worktreePath"].as_str();
    if let Some(path) = worktree_path {
        input["worktreePath"] = json!(path);
    }
    Ok((input, worktree_path.is_some()))
}

async fn open(
    host: Arc<TerminalHost>,
    node: Arc<NodeCalls>,
    input: Value,
) -> Result<Value, Failure> {
    if OpenInput::from_json(&input).is_none() {
        return Err(invalid(OPEN));
    }
    let (input, restorable) = prepare(&node, input).await?;
    let input = OpenInput::from_json(&input).ok_or_else(|| invalid(OPEN))?;
    let input = OpenInput {
        restorable,
        ..input
    };
    host.open(input).await.map_err(failure)
}

struct Ids {
    thread_id: String,
    terminal_id: String,
}

impl Ids {
    fn read(input: &Value) -> Option<Self> {
        Some(Self {
            thread_id: input["threadId"].as_str()?.to_owned(),
            terminal_id: input["terminalId"].as_str()?.to_owned(),
        })
    }
}

/// Snapshots with only the history a client bounded by `maximum` keeps.
fn retained(listener: Listener, maximum: Option<usize>) -> Listener {
    let Some(maximum) = maximum else {
        return listener;
    };
    Arc::new(move |event| {
        let history = event["snapshot"]["history"].as_str();
        match history.map(|history| (history, retained_history(history, maximum))) {
            Some((history, kept)) if kept.len() < history.len() => {
                let mut event = event.clone();
                event["snapshot"]["history"] = json!(kept);
                listener(&event);
            }
            _ => listener(event),
        }
    })
}

fn boxed_subscription(subscription: Subscription) -> Box<dyn Send> {
    Box::new(subscription)
}

fn resync(host: Arc<TerminalHost>, ids: Arc<Ids>, maximum: Option<usize>) -> Subscribe {
    Box::new(move |listener| {
        let (host, ids) = (host.clone(), ids.clone());
        async move {
            let listener = retained(listener, maximum);
            host.resync(&ids.thread_id, &ids.terminal_id, listener)
                .await
                .map(boxed_subscription)
                .map_err(failure)
        }
        .boxed()
    })
}

fn failed(failure: Failure) -> ChunkStream {
    stream::once(async { Err(failure) }).boxed()
}

/// `attachOutputStream`.
fn attach(
    host: Arc<TerminalHost>,
    node: Arc<NodeCalls>,
    input: Value,
    viewer: String,
) -> ChunkStream {
    let Some(ids) = Ids::read(&input).map(Arc::new) else {
        return failed(invalid(ATTACH));
    };
    let maximum = (input["maxHistoryBytes"].as_u64())
        .map(|maximum| usize::try_from(maximum).unwrap_or(usize::MAX));
    let resync = resync(host.clone(), ids.clone(), maximum);
    stream::once(async move {
        // Recovery from an overflow swaps the subscription; the viewer and its size stay.
        let behind = Arc::new(AtomicBool::new(false));
        let set_behind: BehindCallback = Arc::new({
            let (host, ids, viewer, behind) = (
                host.clone(),
                ids.clone(),
                viewer.clone(),
                Arc::clone(&behind),
            );
            move |behind_now| {
                if behind.swap(behind_now, Ordering::SeqCst) != behind_now {
                    host.set_viewer_behind(&ids.thread_id, &ids.terminal_id, &viewer, behind_now);
                }
            }
        });
        let reset = BehindReset(Arc::clone(&set_behind));
        let guard = host.retain_viewer(&ids.thread_id, &ids.terminal_id, &viewer);
        let subscribe: Subscribe = Box::new(move |listener| {
            let (host, viewer) = (host.clone(), viewer.clone());
            let (node, input) = (node.clone(), input.clone());
            let listener = retained(listener, maximum);
            async move {
                let (input, restorable) = prepare(&node, input).await?;
                let input = AttachInput::from_json(&input).ok_or_else(|| invalid(ATTACH))?;
                let input = AttachInput {
                    restorable,
                    ..input
                };
                let attached = host.attach(input, Some(&viewer), listener).await;
                attached.map(boxed_subscription).map_err(failure)
            }
            .boxed()
        });
        terminal_output_stream_with_behind(
            subscribe,
            Some(resync),
            MAX_QUEUED_OUTPUT,
            Some(set_behind),
        )
        .map(move |batch| {
            let _attached = (&guard, &reset);
            batch
        })
    })
    .flatten()
    .boxed()
}

struct BehindReset(BehindCallback);

impl Drop for BehindReset {
    fn drop(&mut self) {
        (self.0)(false);
    }
}

/// `observeOutputStream`.
fn observe(host: Arc<TerminalHost>, input: &Value) -> ChunkStream {
    let Some(ids) = Ids::read(input).map(Arc::new) else {
        return failed(invalid(OBSERVE));
    };
    let resync = resync(host.clone(), ids.clone(), None);
    let subscribe: Subscribe = Box::new(move |listener| {
        let (host, ids) = (host.clone(), ids.clone());
        async move {
            host.observe(&ids.thread_id, &ids.terminal_id, listener)
                .await
                .map(boxed_subscription)
                .map_err(failure)
        }
        .boxed()
    });
    terminal_output_stream(subscribe, Some(resync), MAX_QUEUED_OUTPUT)
}

/// A stream that subscribes when it is first read, and then takes what `next` gives.
fn events<Queue, Next>(
    queue: Queue,
    subscribe: impl FnOnce(&Queue) -> Subscription + Send + 'static,
    next: impl Fn(Queue) -> Next + Send + 'static,
) -> ChunkStream
where
    Queue: Clone + Send + 'static,
    Next: Future<Output = Vec<Value>> + Send + 'static,
{
    stream::once(async move {
        let subscription = subscribe(&queue);
        stream::unfold(
            (queue, subscription, next),
            |(queue, subscription, next)| async move {
                let waiting = next(queue.clone());
                let batch = waiting.await;
                Some((Ok(batch), (queue, subscription, next)))
            },
        )
    })
    .flatten()
    .boxed()
}

/// The snapshot, then the newest summary of each terminal that changed.
fn metadata(host: Arc<TerminalHost>) -> ChunkStream {
    let subscribe = move |changes: &Arc<Newest>| {
        let changes = changes.clone();
        host.subscribe_metadata(Arc::new(move |event: &Value| {
            // An upsert names its terminal inside, a removal itself, and the snapshot none.
            let of = event.get("terminal").unwrap_or(event);
            let id = |key: &str| of[key].as_str().unwrap_or_default();
            changes.put(session_key(id("threadId"), id("terminalId")), event.clone());
        }))
    };
    events(
        Arc::new(Newest::default()),
        subscribe,
        |changes| async move { vec![changes.next().await] },
    )
}

fn write(host: &TerminalHost, input: &Value, viewer: Option<&str>) -> Result<Value, Failure> {
    let ids = Ids::read(input).ok_or_else(|| invalid(WRITE))?;
    let data = input["data"].as_str().ok_or_else(|| invalid(WRITE))?;
    let input = WriteInput {
        thread_id: ids.thread_id,
        terminal_id: ids.terminal_id,
        data: data.to_owned(),
        binary: input["binary"] == true,
        reply: input["reply"] == true,
    };
    done(host.write(&input, viewer))
}

/// Runs in a task of its own: a client that goes away while it waits for the thread's turn does
/// not take its change back.
async fn change(
    work: impl Future<Output = Result<Value, Failure>> + Send + 'static,
) -> Result<Value, Failure> {
    tokio::spawn(work)
        .await
        .map_err(|error| Failure::Die(json!(error.to_string())))?
}

async fn resize(
    host: Arc<TerminalHost>,
    input: Value,
    viewer: Option<String>,
) -> Result<Value, Failure> {
    let size = |key: &str| {
        input[key]
            .as_u64()
            .and_then(|size| u16::try_from(size).ok())
            .ok_or_else(|| invalid(RESIZE))
    };
    let (cols, rows) = (size("cols")?, size("rows")?);
    let ids = Ids::read(&input).ok_or_else(|| invalid(RESIZE))?;
    change(async move {
        let viewer = viewer.as_deref();
        let resized = host.resize(&ids.thread_id, &ids.terminal_id, cols, rows, viewer);
        done(resized.await)
    })
    .await
}

async fn clear(host: Arc<TerminalHost>, input: Value) -> Result<Value, Failure> {
    let ids = Ids::read(&input).ok_or_else(|| invalid(CLEAR))?;
    change(async move { done(host.clear(&ids.thread_id, &ids.terminal_id).await) }).await
}

async fn close(host: Arc<TerminalHost>, input: Value) -> Result<Value, Failure> {
    let thread_id = input["threadId"].as_str().ok_or_else(|| invalid(CLOSE))?;
    let terminal_id = input["terminalId"].as_str();
    let delete_history = input["deleteHistory"] == true;
    done(host.close(thread_id, terminal_id, delete_history).await)
}

/// The methods of one client connection, for a session with `scopes`.
pub fn client_routes(
    mut router: Router,
    terminals: &'static Terminals,
    scopes: &Arc<Vec<String>>,
    node: &Arc<NodeCalls>,
) -> Router {
    // Terminals share viewers across connections, and each connection is one viewer.
    let viewer = uuid::Uuid::new_v4().to_string();
    for tag in [OPEN, WRITE, RESIZE, CLEAR, CLOSE] {
        let (scopes, node, viewer) = (scopes.clone(), node.clone(), viewer.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, node, viewer) = (scopes.clone(), node.clone(), viewer.clone());
            async move {
                require_scope(&scopes, "terminal:operate")?;
                let host = terminals.host()?;
                match tag {
                    OPEN => open(host, node, payload).await,
                    WRITE => write(&host, &payload, Some(&viewer)),
                    RESIZE => resize(host, payload, Some(viewer)).await,
                    CLEAR => clear(host, payload).await,
                    _ => close(host, payload).await,
                }
            }
            .boxed()
        });
    }
    let (attach_scopes, node) = (scopes.clone(), node.clone());
    let observe_scopes = scopes.clone();
    let metadata_scopes = scopes.clone();
    router
        .windowed_stream(ATTACH, OUTPUT_WINDOW, move |payload, _| {
            let host =
                require_scope(&attach_scopes, "terminal:operate").and_then(|()| terminals.host());
            match host {
                Ok(host) => attach(host, node.clone(), payload, viewer.clone()),
                Err(failure) => failed(failure),
            }
        })
        .windowed_stream(OBSERVE, OUTPUT_WINDOW, move |payload, _| {
            let host =
                require_scope(&observe_scopes, "terminal:read").and_then(|()| terminals.host());
            match host {
                Ok(host) => observe(host, &payload),
                Err(failure) => failed(failure),
            }
        })
        .stream(SUBSCRIBE_METADATA, move |_, _| {
            let host =
                require_scope(&metadata_scopes, "terminal:read").and_then(|()| terminals.host());
            host.map_or_else(failed, metadata)
        })
}

#[cfg(test)]
#[path = "rpc_tests.rs"]
mod tests;
