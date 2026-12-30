//! The DevTools protocol of `headlessChrome.ts`, over any pair of byte streams.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use ortres_shared::theme_palettes::ThemeAppearance;

use super::{ConsoleLevel, ConsoleMessage, HtmlRenderBrowserError};
use crate::workflows::options::js_string;

/// The page decides how long some are; a screenshot is far under it.
const MAX_MESSAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CONSOLE_MESSAGES: usize = 20;
const MAX_CONSOLE_TEXT_CHARS: usize = 500;
const VIEWPORT_HEIGHT: u32 = 800;
// Chrome blocks file access; images arrive inlined. Browser-only .localhost permits secure contexts and HTTP resources.
// publicProxy blocks local networks; pinning the main frame and forbidding popups keeps captures on the page.
macro_rules! page_origin {
    () => {
        "http://t3-page.localhost"
    };
}
const PAGE_ORIGIN: &str = page_origin!();
const PAGE_URL: &str = concat!(page_origin!(), "/page.html");
const PAGE_NAME: &str = "page.html";
// Wait for fonts and two paint frames to capture late layout.
const SETTLE_EXPRESSION: &str = "document.fonts.ready.then(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true)))))";
// scrollHeight is at least viewport height; use the root box for shorter pages.
const MEASURE_EXPRESSION: &str = "(() => { const root = document.documentElement; return root.scrollHeight > root.clientHeight ? root.scrollHeight : root.getBoundingClientRect().height; })()";

type Reply<T> = Result<T, HtmlRenderBrowserError>;

/// Why a command has no result.
pub(crate) enum Refusal {
    /// The browser's own words.
    Protocol(String),
    Disconnected(HtmlRenderBrowserError),
}

/// Runs on the reading task, between the messages before and after the reply.
type Answer = Box<dyn FnOnce(Result<Value, Refusal>) + Send>;

/// What a client that follows more than the pages of [`DevTools::open_page`] hears.
pub(crate) enum Heard<'a> {
    Event {
        session_id: Option<&'a str>,
        method: &'a str,
        params: Value,
    },
    /// Nothing more follows.
    Disconnected,
}

type Listener = Arc<dyn Fn(Heard<'_>) + Send + Sync>;

enum Outgoing {
    Command(Vec<u8>),
    /// The page's body is shared between the widths, so it is written from where it is.
    Page {
        head: Vec<u8>,
        body: Arc<str>,
    },
}

#[derive(Default)]
struct PageEvents {
    main_frame_id: String,
    body: Option<Arc<str>>,
    loaded: Option<oneshot::Sender<Reply<()>>>,
    console_messages: Vec<ConsoleMessage>,
    omitted_console_messages: u64,
}

#[derive(Default)]
struct State {
    next_id: u64,
    pending: HashMap<u64, Answer>,
    pages: HashMap<String, PageEvents>,
    listener: Option<Listener>,
    disconnected: Option<HtmlRenderBrowserError>,
}

#[derive(Clone)]
pub(crate) struct DevTools {
    outgoing: mpsc::UnboundedSender<Outgoing>,
    state: Arc<Mutex<State>>,
}

#[derive(Deserialize)]
struct CdpMessage {
    id: Option<u64>,
    method: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    result: Value,
    error: Option<CdpError>,
}

#[derive(Deserialize)]
struct CdpError {
    message: String,
}

/// `browser.openPage`'s result.
pub(super) struct Page {
    devtools: DevTools,
    target_id: String,
    session_id: String,
    width: u32,
}

/// Reads and writes on tasks of their own, which end with the returned set. `ended` says why the
/// browser is gone, once nothing more can be read.
pub(crate) fn connect(
    reader: impl AsyncRead + Send + Unpin + 'static,
    writer: impl AsyncWrite + Send + Unpin + 'static,
    ended: impl Future<Output = HtmlRenderBrowserError> + Send + 'static,
) -> (DevTools, JoinSet<()>) {
    connect_capped(MAX_MESSAGE_BYTES, reader, writer, ended)
}

/// A longer message than `max_message` is a lost connection.
pub(super) fn connect_capped(
    max_message: u64,
    reader: impl AsyncRead + Send + Unpin + 'static,
    mut writer: impl AsyncWrite + Send + Unpin + 'static,
    ended: impl Future<Output = HtmlRenderBrowserError> + Send + 'static,
) -> (DevTools, JoinSet<()>) {
    let (outgoing, mut queued) = mpsc::unbounded_channel::<Outgoing>();
    let devtools = DevTools {
        outgoing,
        state: Arc::default(),
    };
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        while let Some(message) = queued.recv().await {
            let written = async {
                match &message {
                    Outgoing::Command(bytes) => writer.write_all(bytes).await?,
                    Outgoing::Page { head, body } => {
                        writer.write_all(head).await?;
                        writer.write_all(body.as_bytes()).await?;
                        writer.write_all(b"\"}}\0").await?;
                    }
                }
                writer.flush().await
            };
            if written.await.is_err() {
                return;
            }
        }
    });
    let receiving = devtools.clone();
    tasks.spawn(async move {
        let mut reader = BufReader::new(reader);
        // Chunks may split messages; screenshot replies span many chunks.
        let mut message = Vec::new();
        // One byte more for the NUL; a message cut off there ends without it.
        while (&mut reader)
            .take(max_message + 1)
            .read_until(0, &mut message)
            .await
            .is_ok()
        {
            if message.pop() != Some(0) {
                break;
            }
            receiving.receive(&String::from_utf8_lossy(&message));
            message = Vec::new();
        }
        receiving.disconnect(ended.await);
    });
    (devtools, tasks)
}

impl DevTools {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn disconnected(&self) -> bool {
        self.state().disconnected.is_some()
    }

    /// Why the browser is gone.
    pub(crate) fn ended(&self) -> Option<HtmlRenderBrowserError> {
        self.state().disconnected.clone()
    }

    pub(crate) fn post(&self, method: &str, params: Value, session_id: Option<&str>) {
        let mut state = self.state();
        state.next_id += 1;
        self.command(state.next_id, method, params, session_id);
    }

    pub(crate) fn listen(&self, listener: Listener) {
        let mut state = self.state();
        if state.disconnected.is_none() {
            state.listener = Some(listener);
            return;
        }
        drop(state);
        listener(Heard::Disconnected);
    }

    /// Sends the command before it returns, so commands go out in the order of the calls.
    pub(crate) fn request(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        answer: impl FnOnce(Result<Value, Refusal>) + Send + 'static,
    ) {
        let mut state = self.state();
        if let Some(error) = state.disconnected.clone() {
            drop(state);
            answer(Err(Refusal::Disconnected(error)));
            return;
        }
        state.next_id += 1;
        let id = state.next_id;
        state.pending.insert(id, Box::new(answer));
        self.command(id, method, params, session_id);
    }

    fn command(&self, id: u64, method: &str, params: Value, session_id: Option<&str>) {
        let mut command = json!({ "id": id, "method": method, "params": params });
        if let Some(session_id) = session_id {
            command["sessionId"] = session_id.into();
        }
        let mut bytes = command.to_string().into_bytes();
        bytes.push(0);
        let _ = self.outgoing.send(Outgoing::Command(bytes));
    }

    fn fulfill_page(&self, session_id: &str, request_id: &str, body: Arc<str>) {
        let mut state = self.state();
        state.next_id += 1;
        let head = format!(
            r#"{{"id":{},"sessionId":{},"method":"Fetch.fulfillRequest","params":{{"requestId":{},"responseCode":200,"responseHeaders":[{{"name":"Content-Type","value":"text/html; charset=utf-8"}}],"body":""#,
            state.next_id,
            Value::from(session_id),
            Value::from(request_id),
        )
        .into_bytes();
        let _ = self.outgoing.send(Outgoing::Page { head, body });
    }

    pub(super) async fn send<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        session_id: Option<&str>,
    ) -> Reply<T> {
        let (reply, replied) = oneshot::channel();
        self.request(method, params, session_id, move |answer| {
            let _ = reply.send(answer.map_err(|refusal| match refusal {
                Refusal::Protocol(message) => HtmlRenderBrowserError {
                    cause: Some(message),
                    ..HtmlRenderBrowserError::new(format!("{method} failed"))
                },
                Refusal::Disconnected(error) => error,
            }));
        });
        let result = replied.await.unwrap_or_else(|_| Err(self.gone()))?;
        T::deserialize(result).map_err(|error| HtmlRenderBrowserError {
            cause: Some(error.to_string()),
            ..HtmlRenderBrowserError::new(format!("{method} returned an unexpected result"))
        })
    }

    fn gone(&self) -> HtmlRenderBrowserError {
        self.state()
            .disconnected
            .clone()
            .unwrap_or_else(|| HtmlRenderBrowserError::new("the browser exited unexpectedly"))
    }

    /// Only the first call counts.
    pub(crate) fn disconnect(&self, error: HtmlRenderBrowserError) {
        let mut state = self.state();
        if state.disconnected.is_some() {
            return;
        }
        state.disconnected = Some(error.clone());
        let pending = std::mem::take(&mut state.pending);
        let listener = state.listener.take();
        for page in state.pages.values_mut() {
            if let Some(loaded) = page.loaded.take() {
                let _ = loaded.send(Err(error.clone()));
            }
        }
        drop(state);
        for answer in pending.into_values() {
            answer(Err(Refusal::Disconnected(error.clone())));
        }
        if let Some(listener) = listener {
            listener(Heard::Disconnected);
        }
    }

    fn receive(&self, raw: &str) {
        let Ok(message) = serde_json::from_str::<CdpMessage>(raw) else {
            return;
        };
        if let Some(id) = message.id {
            let answer = self.state().pending.remove(&id);
            if let Some(answer) = answer {
                answer(match message.error {
                    Some(error) => Err(Refusal::Protocol(error.message)),
                    None => Ok(message.result),
                });
            }
            return;
        }
        let listener = self.state().listener.clone();
        if let Some(listener) = listener {
            if let Some(method) = &message.method {
                listener(Heard::Event {
                    session_id: message.session_id.as_deref(),
                    method,
                    params: message.params,
                });
            }
            return;
        }
        let (Some(session_id), Some(method)) = (message.session_id, message.method) else {
            return;
        };
        let mut state = self.state();
        let Some(page) = state.pages.get_mut(&session_id) else {
            return;
        };
        match method.as_str() {
            "Page.loadEventFired" => {
                if let Some(loaded) = page.loaded.take() {
                    let _ = loaded.send(Ok(()));
                }
            }
            "Fetch.requestPaused" => {
                let Ok(paused) = RequestPaused::deserialize(message.params) else {
                    return;
                };
                let body = page.body.clone();
                let url = paused.request.url.split('#').next().unwrap_or_default();
                // Subframes may show other sites covered by Local Network Access; the main frame stays on T3's page.
                let other_site_frame = paused.resource_type.as_deref() == Some("Document")
                    && paused.frame_id.as_deref() != Some(page.main_frame_id.as_str())
                    && !url
                        .strip_prefix(PAGE_ORIGIN)
                        .is_some_and(|path| path.starts_with('/'));
                drop(state);
                if let Some(body) = body.filter(|_| url == PAGE_URL) {
                    self.fulfill_page(&session_id, &paused.request_id, body);
                } else if other_site_frame {
                    let params = json!({ "requestId": paused.request_id });
                    self.post("Fetch.continueRequest", params, Some(&session_id));
                } else {
                    let params =
                        json!({ "requestId": paused.request_id, "errorReason": "AccessDenied" });
                    self.post("Fetch.failRequest", params, Some(&session_id));
                }
            }
            method => {
                let Some(message) = console_message_from_event(method, message.params) else {
                    return;
                };
                if page.console_messages.len() >= MAX_CONSOLE_MESSAGES {
                    page.omitted_console_messages += 1;
                    return;
                }
                page.console_messages.push(ConsoleMessage {
                    level: message.level,
                    text: clip_console_text(&message.text.replace(PAGE_URL, PAGE_NAME)),
                });
            }
        }
    }

    /// Chrome's default context can stall Fetch interception during navigation, so pages open in
    /// this one.
    pub(super) async fn create_browser_context(&self) -> Reply<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Created {
            browser_context_id: String,
        }
        let created: Created = self
            .send("Target.createBrowserContext", json!({}), None)
            .await?;
        Ok(created.browser_context_id)
    }

    pub(super) async fn open_page(
        &self,
        browser_context_id: &str,
        width: u32,
        appearance: ThemeAppearance,
    ) -> Reply<Page> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Target {
            target_id: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Attached {
            session_id: String,
        }
        let params = json!({ "url": "about:blank", "browserContextId": browser_context_id });
        let Target { target_id } = self.send("Target.createTarget", params, None).await?;
        let params = json!({ "targetId": target_id, "flatten": true });
        let Attached { session_id } = self.send("Target.attachToTarget", params, None).await?;
        self.state().pages.insert(
            session_id.clone(),
            PageEvents {
                // A page target's id is its main frame's id.
                main_frame_id: target_id.clone(),
                ..PageEvents::default()
            },
        );
        let appearance = match appearance {
            ThemeAppearance::Light => "light",
            ThemeAppearance::Dark => "dark",
        };
        let commands = [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Log.enable", json!({})),
            (
                "Emulation.setEmulatedMedia",
                json!({ "features": [{ "name": "prefers-color-scheme", "value": appearance }] }),
            ),
            // Previews have no use for WebRTC, whose ICE servers can make the browser
            // resolve names outside the proxy. Runs before page scripts in every frame.
            (
                "Page.addScriptToEvaluateOnNewDocument",
                json!({
                    "source": "delete window.RTCPeerConnection; delete window.webkitRTCPeerConnection;",
                    "runImmediately": true,
                }),
            ),
            // Intercept T3's page and all document navigations to keep the main frame on it.
            (
                "Fetch.enable",
                json!({
                    "patterns": [
                        { "urlPattern": format!("{PAGE_ORIGIN}/*") },
                        { "urlPattern": "*", "resourceType": "Document" },
                    ],
                }),
            ),
            (
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": width,
                    "height": VIEWPORT_HEIGHT,
                    "deviceScaleFactor": 1,
                    "mobile": false,
                }),
            ),
        ];
        for (method, params) in commands {
            self.send::<IgnoredAny>(method, params, Some(&session_id))
                .await?;
        }
        Ok(Page {
            devtools: self.clone(),
            target_id,
            session_id,
            width,
        })
    }
}

impl Page {
    /// Loads the base64 `body` as the page and returns its content height.
    pub(super) async fn load(&self, body: Arc<str>, url_fragment: &str) -> Reply<u64> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Navigation {
            error_text: Option<String>,
        }
        #[derive(Deserialize)]
        struct Measured {
            result: Number,
        }
        #[derive(Deserialize)]
        struct Number {
            value: f64,
        }
        let session = Some(self.session_id.as_str());
        let (loaded, on_load) = oneshot::channel();
        if let Some(page) = self.devtools.state().pages.get_mut(&self.session_id) {
            page.body = Some(body);
            page.loaded = Some(loaded);
        }
        let params = json!({ "url": format!("{PAGE_URL}{url_fragment}") });
        let navigation: Navigation = self.devtools.send("Page.navigate", params, session).await?;
        if navigation.error_text.is_some_and(|text| !text.is_empty()) {
            return Err(HtmlRenderBrowserError::new("the page could not be opened"));
        }
        on_load
            .await
            .unwrap_or_else(|_| Err(self.devtools.gone()))?;
        let params = json!({ "expression": SETTLE_EXPRESSION, "awaitPromise": true });
        self.devtools
            .send::<IgnoredAny>("Runtime.evaluate", params, session)
            .await?;
        let params = json!({ "expression": MEASURE_EXPRESSION, "returnByValue": true });
        let measured: Measured = self
            .devtools
            .send("Runtime.evaluate", params, session)
            .await?;
        // A float cast saturates, so a height below zero becomes zero.
        Ok(measured.result.value.ceil() as u64)
    }

    /// The page as a base64 PNG.
    pub(super) async fn screenshot(&self, height: u64) -> Reply<String> {
        #[derive(Deserialize)]
        struct Screenshot {
            data: String,
        }
        let params = json!({
            "format": "png",
            "captureBeyondViewport": true,
            "clip": { "x": 0, "y": 0, "width": self.width, "height": height, "scale": 1 },
        });
        let screenshot: Screenshot = self
            .devtools
            .send("Page.captureScreenshot", params, Some(&self.session_id))
            .await?;
        Ok(screenshot.data)
    }

    pub(super) fn console_messages(&self) -> Vec<ConsoleMessage> {
        let state = self.devtools.state();
        let Some(page) = state.pages.get(&self.session_id) else {
            return Vec::new();
        };
        let mut messages = page.console_messages.clone();
        if page.omitted_console_messages > 0 {
            messages.push(ConsoleMessage {
                level: ConsoleLevel::Warning,
                text: format!(
                    "{} more console messages were omitted.",
                    page.omitted_console_messages
                ),
            });
        }
        messages
    }

    pub(super) async fn close(&self) {
        let params = json!({ "targetId": self.target_id });
        let _ = self
            .devtools
            .send::<IgnoredAny>("Target.closeTarget", params, None)
            .await;
        self.devtools.state().pages.remove(&self.session_id);
    }
}

pub(super) fn clip_console_text(text: &str) -> String {
    let mut units = 0;
    for (at, character) in text.char_indices() {
        units += character.len_utf16();
        // Half an emoji serializes to a lone surrogate escape, which provider JSON parsers reject.
        if units > MAX_CONSOLE_TEXT_CHARS {
            return format!("{}…", &text[..at]);
        }
    }
    text.to_owned()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RequestPaused {
    request_id: String,
    request: Request,
    frame_id: Option<String>,
    resource_type: Option<String>,
}

#[derive(Deserialize)]
struct Request {
    url: String,
}

#[derive(Deserialize)]
struct RemoteObject {
    #[serde(rename = "type")]
    kind: String,
    /// `null` is a value; only a missing key is `undefined`.
    #[serde(default, deserialize_with = "present")]
    value: Option<Value>,
    description: Option<String>,
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

fn remote_object_text(object: RemoteObject) -> String {
    match (object.value, object.description) {
        (Some(Value::String(text)), _) => text,
        (_, Some(description)) => description,
        (Some(value), None) => js_string(&value),
        (None, None) => object.kind,
    }
}

fn console_message_from_event(method: &str, params: Value) -> Option<ConsoleMessage> {
    match method {
        "Runtime.consoleAPICalled" => {
            #[derive(Deserialize)]
            struct Called {
                #[serde(rename = "type")]
                kind: String,
                args: Vec<RemoteObject>,
            }
            let event = Called::deserialize(params).ok()?;
            let level = match event.kind.as_str() {
                "log" | "debug" | "dir" | "dirxml" | "table" | "trace" => ConsoleLevel::Log,
                "info" => ConsoleLevel::Info,
                "warning" => ConsoleLevel::Warning,
                "error" | "assert" => ConsoleLevel::Error,
                _ => return None,
            };
            let args: Vec<String> = event.args.into_iter().map(remote_object_text).collect();
            Some(ConsoleMessage {
                level,
                text: args.join(" "),
            })
        }
        "Runtime.exceptionThrown" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Thrown {
                exception_details: Details,
            }
            #[derive(Deserialize)]
            struct Details {
                text: String,
                exception: Option<RemoteObject>,
            }
            let details = Thrown::deserialize(params).ok()?.exception_details;
            Some(ConsoleMessage {
                level: ConsoleLevel::Error,
                text: details
                    .exception
                    .and_then(|exception| exception.description)
                    .unwrap_or(details.text),
            })
        }
        "Log.entryAdded" => {
            #[derive(Deserialize)]
            struct Added {
                entry: Entry,
            }
            #[derive(Deserialize)]
            struct Entry {
                level: String,
                text: String,
                url: Option<String>,
            }
            let entry = Added::deserialize(params).ok()?.entry;
            let level = match entry.level.as_str() {
                "error" => ConsoleLevel::Error,
                "warning" => ConsoleLevel::Warning,
                _ => return None,
            };
            let text = match entry.url.filter(|url| !url.is_empty()) {
                Some(url) => format!("{} {url}", entry.text),
                None => entry.text,
            };
            Some(ConsoleMessage { level, text })
        }
        _ => None,
    }
}
