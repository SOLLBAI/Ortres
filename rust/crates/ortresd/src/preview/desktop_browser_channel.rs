#![allow(dead_code)]
//! Port of `apps/server/src/preview/DesktopBrowserChannel.ts`.
//!
//! Playwright needs a CDP WebSocket; the secret loopback endpoint relays desktop debugger frames
//! over bootstrap descriptors. The descriptors are injected as streams.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::SinkExt;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    DesktopHostDescriptor, write_all_to_file_descriptor,
};

type Input = DesktopHostDescriptor<Box<dyn AsyncRead + Send + Unpin>>;
type Control = DesktopHostDescriptor<Box<dyn AsyncWrite + Send + Unpin>>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DesktopTabKey {
    pub thread_id: String,
    pub tab_id: String,
}

fn key_of(key: &DesktopTabKey) -> String {
    format!("{}\u{0000}{}", key.thread_id, key.tab_id)
}

/// The contract's `PreviewAutomationLoadError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreviewAutomationLoadError {
    pub url: String,
    pub code: i64,
    pub description: String,
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum DesktopBrowserEvent {
    Attached {
        thread_id: String,
        tab_id: String,
    },
    Detached {
        thread_id: String,
        tab_id: String,
    },
    Cdp {
        thread_id: String,
        tab_id: String,
        message: String,
    },
    LoadFailed {
        thread_id: String,
        tab_id: String,
        url: String,
        code: i64,
        description: String,
    },
    Shown {
        thread_id: String,
        tab_id: String,
        shown: bool,
    },
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopBrowserPointerPhase {
    Move,
    Click,
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum DesktopBrowserCommand<'a> {
    Cdp {
        thread_id: &'a str,
        tab_id: &'a str,
        message: &'a str,
    },
    Release {
        thread_id: &'a str,
        tab_id: &'a str,
    },
    Pointer {
        thread_id: &'a str,
        tab_id: &'a str,
        phase: DesktopBrowserPointerPhase,
        x: f64,
        y: f64,
    },
    Turn {
        thread_id: &'a str,
        active: bool,
    },
}

/// The key of an event, with the contract's `TrimmedNonEmptyString` applied.
fn tab_key(thread_id: &str, tab_id: &str) -> Option<DesktopTabKey> {
    let (thread_id, tab_id) = (js_trim(thread_id), js_trim(tab_id));
    (!thread_id.is_empty() && !tab_id.is_empty()).then(|| DesktopTabKey {
        thread_id: thread_id.to_string(),
        tab_id: tab_id.to_string(),
    })
}

fn decode_event(value: Value) -> Option<(DesktopTabKey, DesktopBrowserEvent)> {
    let event = DesktopBrowserEvent::deserialize(value).ok()?;
    let (DesktopBrowserEvent::Attached { thread_id, tab_id }
    | DesktopBrowserEvent::Detached { thread_id, tab_id }
    | DesktopBrowserEvent::Cdp {
        thread_id, tab_id, ..
    }
    | DesktopBrowserEvent::LoadFailed {
        thread_id, tab_id, ..
    }
    | DesktopBrowserEvent::Shown {
        thread_id, tab_id, ..
    }) = &event;
    let key = tab_key(thread_id, tab_id)?;
    Some((key, event))
}

fn encode_command(command: &DesktopBrowserCommand<'_>) -> Result<String, String> {
    let valid = match command {
        DesktopBrowserCommand::Cdp {
            thread_id, tab_id, ..
        }
        | DesktopBrowserCommand::Release { thread_id, tab_id } => {
            tab_key(thread_id, tab_id).is_some()
        }
        DesktopBrowserCommand::Pointer {
            thread_id,
            tab_id,
            x,
            y,
            ..
        } => tab_key(thread_id, tab_id).is_some() && x.is_finite() && y.is_finite(),
        DesktopBrowserCommand::Turn { thread_id, .. } => !js_trim(thread_id).is_empty(),
    };
    if !valid {
        return Err("invalid desktop browser command".to_string());
    }
    serde_json::to_string(command).map_err(|error| error.to_string())
}

/// `url.slice(0, 2048)`, without splitting a character.
fn slice_url(url: &str) -> String {
    let mut units = 0;
    url.chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= 2048
        })
        .collect()
}

#[derive(Default)]
struct State {
    attached_tabs: HashSet<String>,
    /// Missing reports protect desktop tabs until the renderer explicitly marks them hidden.
    shown_tabs: HashMap<String, bool>,
    load_failures: HashMap<String, PreviewAutomationLoadError>,
    inbound: HashMap<String, mpsc::UnboundedSender<String>>,
}

#[derive(Debug, Clone)]
struct Change {
    key: DesktopTabKey,
    attached: bool,
}

struct Inner {
    state: Mutex<State>,
    changes: broadcast::Sender<Change>,
    shown_reports: broadcast::Sender<String>,
    control: tokio::sync::Mutex<Control>,
}

/// `DesktopBrowserChannel`. Dropping it stops reading from the desktop.
pub struct DesktopBrowserChannel {
    /// `None` when no desktop app is attached to this server.
    inner: Option<Arc<Inner>>,
    _tasks: JoinSet<()>,
}

/// A tab's relay endpoint. Dropping it stops the relay and releases the tab.
pub struct DesktopBrowserEndpoint {
    pub url: String,
    inner: Arc<Inner>,
    key: DesktopTabKey,
    /// Weak, so that a detach dropping the queue's sender ends the relay.
    sender: mpsc::WeakUnboundedSender<String>,
    _server: JoinSet<()>,
}

impl Drop for DesktopBrowserEndpoint {
    fn drop(&mut self) {
        let id = key_of(&self.key);
        {
            let mut state = self.inner.state();
            if let Some(own) = self.sender.upgrade()
                && state
                    .inbound
                    .get(&id)
                    .is_some_and(|sender| sender.same_channel(&own))
            {
                state.inbound.remove(&id);
            }
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let inner = Arc::clone(&self.inner);
            let key = self.key.clone();
            runtime.spawn(async move {
                inner
                    .command(&DesktopBrowserCommand::Release {
                        thread_id: &key.thread_id,
                        tab_id: &key.tab_id,
                    })
                    .await;
            });
        }
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_shown(&self, id: &str) -> bool {
        self.state().shown_tabs.get(id).copied().unwrap_or(true)
    }

    async fn command(&self, message: &DesktopBrowserCommand<'_>) {
        let mut control = self.control.lock().await;
        let result = match encode_command(message) {
            Ok(line) => write_all_to_file_descriptor(
                control.fd,
                control.stream.as_mut(),
                format!("{line}\n").as_bytes(),
            )
            .await
            .map_err(|error| error.message()),
            Err(error) => Err(error),
        };
        if let Err(cause) = result {
            tracing::warn!(%cause, "desktop browser command failed");
        }
    }

    fn handle_event(&self, key: DesktopTabKey, event: DesktopBrowserEvent) {
        let id = key_of(&key);
        let mut state = self.state();
        match event {
            DesktopBrowserEvent::Cdp { message, .. } => {
                if let Some(queue) = state.inbound.get(&id) {
                    // The relay may already be gone.
                    let _ = queue.send(message);
                }
            }
            DesktopBrowserEvent::Attached { .. } => {
                state.attached_tabs.insert(id);
                let _ = self.changes.send(Change {
                    key,
                    attached: true,
                });
            }
            DesktopBrowserEvent::LoadFailed {
                url,
                code,
                description,
                ..
            } => {
                state.load_failures.insert(
                    id,
                    PreviewAutomationLoadError {
                        url: slice_url(&url),
                        code,
                        description,
                    },
                );
            }
            DesktopBrowserEvent::Detached { .. } => {
                state.attached_tabs.remove(&id);
                state.shown_tabs.remove(&id);
                state.load_failures.remove(&id);
                // Dropping the only sender ends the relay.
                state.inbound.remove(&id);
                let _ = self.changes.send(Change {
                    key,
                    attached: false,
                });
            }
            DesktopBrowserEvent::Shown { shown, .. } => {
                state.shown_tabs.insert(id.clone(), shown);
                if shown {
                    let _ = self.shown_reports.send(id);
                }
            }
        }
    }

    async fn read_events(&self, stream: Box<dyn AsyncRead + Send + Unpin>) -> Result<(), String> {
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader
                .read_until(b'\n', &mut line)
                .await
                .map_err(|error| error.to_string())?;
            if read == 0 {
                return Ok(());
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\n', '\r']);
            if text.is_empty() {
                continue;
            }
            let value = serde_json::from_str(text).map_err(|error| error.to_string())?;
            if let Some((key, event)) = decode_event(value) {
                self.handle_event(key, event);
            }
        }
    }
}

/// `make`.
pub fn make(input: Option<Input>, control: Option<Control>) -> DesktopBrowserChannel {
    let mut tasks = JoinSet::new();
    let (Some(input), Some(control)) = (input, control) else {
        return DesktopBrowserChannel {
            inner: None,
            _tasks: tasks,
        };
    };
    let inner = Arc::new(Inner {
        state: Mutex::default(),
        changes: broadcast::Sender::new(1024),
        shown_reports: broadcast::Sender::new(1024),
        control: tokio::sync::Mutex::new(control),
    });
    let reader = Arc::clone(&inner);
    tasks.spawn(async move {
        if let Err(cause) = reader.read_events(input.stream).await {
            tracing::warn!(%cause, "desktop browser channel stopped");
        }
        let mut state = reader.state();
        state.shown_tabs.clear();
        state.load_failures.clear();
    });
    DesktopBrowserChannel {
        inner: Some(inner),
        _tasks: tasks,
    }
}

/// `layer`.
pub fn layer(input: Option<Input>, control: Option<Control>) -> DesktopBrowserChannel {
    make(input, control)
}

/// Waits for the first published item that matches, or `false` on timeout.
async fn await_change<T: Clone>(
    mut changes: broadcast::Receiver<T>,
    timeout: Duration,
    matches: impl Fn(&T) -> bool,
) -> bool {
    tokio::time::timeout(timeout, async {
        loop {
            match changes.recv().await {
                Ok(change) if matches(&change) => return true,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return false,
            }
        }
    })
    .await
    .unwrap_or(false)
}

impl DesktopBrowserChannel {
    pub fn available(&self) -> bool {
        self.inner.is_some()
    }

    /// Subscribes before checking so concurrent attaches cannot be missed.
    pub async fn await_attached(&self, key: &DesktopTabKey, timeout: Duration) -> bool {
        let Some(inner) = &self.inner else {
            return false;
        };
        let changes = inner.changes.subscribe();
        let id = key_of(key);
        if inner.state().attached_tabs.contains(&id) {
            return true;
        }
        await_change(changes, timeout, |change| {
            change.attached && key_of(&change.key) == id
        })
        .await
    }

    fn keys(&self, attached: bool) -> BoxStream<'static, DesktopTabKey> {
        let Some(inner) = &self.inner else {
            return stream::empty().boxed();
        };
        stream::unfold(inner.changes.subscribe(), move |mut changes| async move {
            loop {
                match changes.recv().await {
                    Ok(change) if change.attached == attached => {
                        return Some((change.key, changes));
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return None,
                }
            }
        })
        .boxed()
    }

    pub fn detached(&self) -> BoxStream<'static, DesktopTabKey> {
        self.keys(false)
    }

    pub fn attached(&self) -> BoxStream<'static, DesktopTabKey> {
        self.keys(true)
    }

    pub fn is_attached(&self, key: &DesktopTabKey) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.state().attached_tabs.contains(&key_of(key)))
    }

    /// Whether a desktop window draws the tab on screen, which no streamed viewer counts.
    pub fn is_shown(&self, key: &DesktopTabKey) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.is_shown(&key_of(key)))
    }

    /// Resolves true once the tab is shown, or false on timeout.
    pub async fn await_shown(&self, key: &DesktopTabKey, timeout: Duration) -> bool {
        let Some(inner) = &self.inner else {
            return false;
        };
        let reports = inner.shown_reports.subscribe();
        let id = key_of(key);
        if inner.is_shown(&id) {
            return true;
        }
        await_change(reports, timeout, |report| *report == id).await
    }

    /// A load failure the desktop saw, possibly before the server connected to the tab.
    pub fn load_failure(&self, key: &DesktopTabKey) -> Option<PreviewAutomationLoadError> {
        self.inner
            .as_ref()?
            .state()
            .load_failures
            .get(&key_of(key))
            .cloned()
    }

    pub async fn endpoint(&self, key: &DesktopTabKey) -> Result<DesktopBrowserEndpoint, String> {
        let Some(inner) = &self.inner else {
            return Err("No desktop app is attached to this server.".to_string());
        };
        let mut random = [0_u8; 24];
        getrandom::fill(&mut random).map_err(|error| error.to_string())?;
        let secret = hex::encode(random);
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let (sender, receiver) = mpsc::unbounded_channel();
        {
            let id = key_of(key);
            let mut state = inner.state();
            // A detach before this registration shut down no queue, so check again.
            if !state.attached_tabs.contains(&id) {
                return Err("The desktop tab detached before the server connected.".to_string());
            }
            state.inbound.insert(id, sender.clone());
        }
        let mut server = JoinSet::new();
        server.spawn(serve(
            Arc::clone(inner),
            key.clone(),
            listener,
            format!("/{secret}"),
            receiver,
        ));
        Ok(DesktopBrowserEndpoint {
            url: format!("ws://127.0.0.1:{port}/{secret}"),
            inner: Arc::clone(inner),
            key: key.clone(),
            sender: sender.downgrade(),
            _server: server,
        })
    }

    pub async fn pointer(
        &self,
        key: &DesktopTabKey,
        phase: DesktopBrowserPointerPhase,
        x: f64,
        y: f64,
    ) {
        if let Some(inner) = &self.inner {
            inner
                .command(&DesktopBrowserCommand::Pointer {
                    thread_id: &key.thread_id,
                    tab_id: &key.tab_id,
                    phase,
                    x,
                    y,
                })
                .await;
        }
    }

    /// Never fails. A failed write means a broken channel; the next backend starts with no turns.
    pub async fn turn(&self, thread_id: &str, active: bool) {
        if let Some(inner) = &self.inner {
            inner
                .command(&DesktopBrowserCommand::Turn { thread_id, active })
                .await;
        }
    }
}

/// The relay serves one Playwright connection; a second would see the first's sessions.
async fn serve(
    inner: Arc<Inner>,
    key: DesktopTabKey,
    listener: TcpListener,
    path: String,
    receiver: mpsc::UnboundedReceiver<String>,
) {
    let connected = Arc::new(AtomicBool::new(false));
    let receiver = Arc::new(Mutex::new(Some(receiver)));
    // Dropped with this task, so connections end with the endpoint.
    let mut connections = JoinSet::new();
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(cause) => {
                tracing::warn!(%cause, "desktop browser relay stopped");
                return;
            }
        };
        let inner = Arc::clone(&inner);
        let key = key.clone();
        let path = path.clone();
        let connected = Arc::clone(&connected);
        let receiver = Arc::clone(&receiver);
        connections.spawn(async move {
            relay(inner, key, stream, path, &connected, &receiver).await;
        });
    }
}

#[allow(clippy::result_large_err)]
fn check_path(
    path: &str,
    request: &Request,
    response: Response,
) -> Result<Response, ErrorResponse> {
    if request.uri().path() == path {
        Ok(response)
    } else {
        let mut refused = ErrorResponse::new(None);
        *refused.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::NOT_FOUND;
        Err(refused)
    }
}

async fn relay(
    inner: Arc<Inner>,
    key: DesktopTabKey,
    stream: TcpStream,
    path: String,
    connected: &AtomicBool,
    receiver: &Mutex<Option<mpsc::UnboundedReceiver<String>>>,
) {
    let handshake = tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response| {
        check_path(&path, request, response)
    })
    .await;
    let Ok(socket) = handshake else {
        return;
    };
    if connected.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(mut queue) = receiver
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    else {
        return;
    };
    let (mut writer, mut reader) = socket.split();
    // A detach ends the queue. Ending here closes the socket, so Playwright's pending commands
    // fail instead of waiting forever for the tab to answer.
    let to_playwright = async {
        while let Some(message) = queue.recv().await {
            if writer.send(Message::text(message)).await.is_err() {
                return;
            }
        }
        let _ = writer.close().await;
    };
    let to_desktop = async {
        while let Some(Ok(frame)) = reader.next().await {
            let message = match frame {
                Message::Text(text) => text.as_str().to_string(),
                Message::Binary(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Message::Close(_) => return,
                _ => continue,
            };
            inner
                .command(&DesktopBrowserCommand::Cdp {
                    thread_id: &key.thread_id,
                    tab_id: &key.tab_id,
                    message: &message,
                })
                .await;
        }
    };
    tokio::select! {
        () = to_playwright => {}
        () = to_desktop => {}
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, DuplexStream, duplex};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    fn channel() -> (DesktopBrowserChannel, DuplexStream, DuplexStream) {
        let (input, app_input) = duplex(64 * 1024);
        let (control, app_control) = duplex(64 * 1024);
        let channel = layer(
            Some(DesktopHostDescriptor {
                fd: 41,
                stream: Box::new(input),
            }),
            Some(DesktopHostDescriptor {
                fd: 42,
                stream: Box::new(control),
            }),
        );
        (channel, app_input, app_control)
    }

    async fn send(input: &mut DuplexStream, event: Value) {
        input
            .write_all(format!("{event}\n").as_bytes())
            .await
            .unwrap();
    }

    fn tab(tab_id: &str) -> DesktopTabKey {
        DesktopTabKey {
            thread_id: "thread-1".to_string(),
            tab_id: tab_id.to_string(),
        }
    }

    fn event(kind: &str, tab_id: &str) -> Value {
        json!({ "type": kind, "threadId": "thread-1", "tabId": tab_id })
    }

    fn shown(value: bool) -> Value {
        json!({ "type": "shown", "threadId": "thread-1", "tabId": "tab-1", "shown": value })
    }

    // TS: "protects unknown desktop visibility until an explicit hidden report arrives"
    #[tokio::test]
    async fn protects_unknown_desktop_visibility_until_an_explicit_hidden_report_arrives() {
        let (channel, mut input, _control) = channel();
        let key = tab("tab-1");

        assert!(channel.is_shown(&key));
        send(&mut input, event("attached", "tab-1")).await;
        assert!(channel.await_attached(&key, WAIT).await);
        assert!(channel.is_shown(&key));

        send(&mut input, shown(false)).await;
        send(&mut input, event("attached", "sentinel-1")).await;
        assert!(channel.await_attached(&tab("sentinel-1"), WAIT).await);
        assert!(!channel.is_shown(&key));

        let mut awaited = Box::pin(channel.await_shown(&key, WAIT));
        assert!(futures::poll!(awaited.as_mut()).is_pending());
        send(&mut input, shown(true)).await;
        assert!(awaited.await);
        assert!(channel.is_shown(&key));

        send(&mut input, shown(false)).await;
        send(&mut input, event("detached", "tab-1")).await;
        send(&mut input, event("attached", "sentinel-3")).await;
        assert!(channel.await_attached(&tab("sentinel-3"), WAIT).await);
        assert!(channel.is_shown(&key));
    }

    // TS: "closes a tab's relay connection when the desktop detaches the tab"
    #[tokio::test]
    async fn closes_a_tabs_relay_connection_when_the_desktop_detaches_the_tab() {
        let (channel, mut input, _control) = channel();
        let key = tab("tab-1");

        send(&mut input, event("attached", "tab-1")).await;
        assert!(channel.await_attached(&key, WAIT).await);
        let endpoint = channel.endpoint(&key).await.unwrap();
        let (mut socket, _) = tokio_tungstenite::connect_async(endpoint.url.as_str())
            .await
            .unwrap();

        // Playwright waits on this socket for CDP replies; it must learn the tab is gone.
        send(&mut input, event("detached", "tab-1")).await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(Ok(message)) = socket.next().await {
                if message.is_close() {
                    break;
                }
            }
        })
        .await
        .unwrap();
    }
}
