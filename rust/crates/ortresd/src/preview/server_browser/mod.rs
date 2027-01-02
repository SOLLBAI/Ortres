#![allow(dead_code)]

//! `apps/server/src/preview/ServerBrowser.ts`: the server's own browser tabs, driven by agents and
//! streamed to viewers. The TypeScript closure is one shared [`Inner`]; every file adds methods to it.
//!
//! Lock order: `Inner.state`, then one `ServerTab.state`. Neither is held while calling the manager,
//! the broker, `SessionControl` or a page, because those call back into this module.

pub mod recordings;
pub mod remeasure;
pub mod report_loaded;
pub mod resolve_navigation_url;
pub mod setting;
pub mod take_session_copies;
pub mod viewer_state;

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use futures::stream::BoxStream;
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::{Notify, broadcast, watch};

use crate::cli::invocation::HostProcess;
use crate::mcp::preview_automation_broker::PreviewAutomationBroker;
use crate::preview::desktop_browser_channel::{
    DesktopBrowserChannel, DesktopBrowserPointerPhase, DesktopTabKey, PreviewAutomationLoadError,
};
use crate::preview::manager::PreviewManager;
use crate::preview::preview_browser_host::PreviewBrowserHostError;
use crate::preview::reported_profiles::{ProfileReporter, ProfileStore};
use crate::preview::server_browser_page::{
    Error, Page, PointerReporter, ServerBrowserOperationError,
};
use crate::preview::session_control::BrowserControlInterrupted;
use crate::preview_agent_activity::PreviewAgentTurnChange;
use crate::server_browser_contexts::{MovedExecutable, ServerBrowserContextsOptions};

use viewer_state::{ServerTab, ViewerState};

/// What a rejected promise carries: any error, shared by everyone who awaits it.
pub type SharedError = Arc<dyn std::error::Error + Send + Sync>;
/// A promise: the work runs whether or not anyone awaits it.
pub(super) type Promise<T> = Shared<BoxFuture<'static, T>>;

const RENDER_SCALE: f64 = 2.0;
// Chromium allows three unacked frames, so 100 ms pacing caps viewers near 30 fps.
const SCREENCAST_ACK_PACE_MS: i64 = 100;
const SCREENCAST_SETTLE_MS: i64 = 200;
const SCREENCAST_MOTION_FRAMES: usize = 4;
const SCREENCAST_MOTION_WINDOW_MS: i64 = 300;
const SCREENCAST_MOTION_QUALITY: f64 = 50.0;
const HOST_RECONNECT_DELAY_MS: f64 = 1_000.0;
const DESKTOP_ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
// A viewer still is best-effort; a capture Chromium never answers must not hold the capture lock.
const VIEWER_STILL_TIMEOUT_MS: f64 = 2_000.0;
const VIEWER_OUTPUT_LIMIT: usize = 64;
const RECORDING_SCREENCAST_QUALITY: u32 = 90;
const RECORDING_BINARY_EXPORT_MIN_BYTES: u64 = 8 * 1024 * 1024;
const RECORDING_DOWNLOAD_TIMEOUT_MS: f64 = 5_000.0;
const AGENT_CURSOR_MOVE_MS: i64 = 160;
const AGENT_CURSOR_CLICK_LEAD_MS: i64 = 40;
/// A dialog blocks page script, so a desktop size read gives up after this.
const DESKTOP_VIEWPORT_READ_TIMEOUT_MS: f64 = 1_000.0;
/// A desktop page that keeps its size draws nothing on a resize, so the wait gives up.
const DESKTOP_RESIZE_WAIT_MS: f64 = 1_000.0;
// A revealed tab's client opens the panel and attaches its stream a few round trips later, remote
// ones included.
const REVEAL_VIEWER_WAIT_MS: f64 = 1_000.0;
// A desktop panel's shown report waits on the renderer's layout, which a busy machine can push past
// a second.
const REVEAL_DESKTOP_SHOWN_WAIT_MS: f64 = 3_000.0;
const UNATTACHED_FILL_VIEWPORT: Size = Size {
    width: 1280.0,
    height: 800.0,
};
const NAVIGATION_TIMEOUT_MS: u64 = 15_000;
// Status reads run in the renderer; a busy page must not hold a status past the broker's grace.
const STATUS_READ_MS: f64 = 250.0;
const VIEWER_NAVIGATION_OPTIONS: NavigationOptions = NavigationOptions {
    wait_until: "commit",
    timeout: NAVIGATION_TIMEOUT_MS as f64,
};
const ACTION_TIMELINE_LIMIT: usize = 50;
/// `PROVIDER_SEND_TURN_MAX_FILE_BYTES`.
pub const PROVIDER_SEND_TURN_MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

#[rustfmt::skip]
const EDITABLE_AT_POINT_SCRIPT: &str = r#"(x, y) => {
  let element = document.elementFromPoint(x, y);
  while (element && element.shadowRoot) {
    const inner = element.shadowRoot.elementFromPoint(x, y);
    if (!inner || inner === element) break;
    element = inner;
  }
  if (element && element.tagName === "LABEL" && element.control) element = element.control;
  if (!element) return false;
  if (element.tagName === "IFRAME" || element.tagName === "FRAME") return true;
  if (element.isContentEditable) return true;
  if (element.tagName === "TEXTAREA") return !element.disabled && !element.readOnly;
  if (element.tagName !== "INPUT") return false;
  const nonText = ["button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit"];
  return !nonText.includes(element.type) && !element.disabled && !element.readOnly;
}"#;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// `Date.now()`, `performance.now()` and `setTimeout`.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn performance_now(&self) -> f64;
    fn sleep(&self, ms: f64) -> BoxFuture<'static, ()>;
}

pub struct SystemClock {
    started: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64)
    }

    fn performance_now(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }

    fn sleep(&self, ms: f64) -> BoxFuture<'static, ()> {
        tokio::time::sleep(Duration::from_secs_f64(ms.max(0.0) / 1000.0)).boxed()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerBrowserTabNotFoundError {
    pub thread_id: String,
    pub tab_id: String,
}

impl fmt::Display for ServerBrowserTabNotFoundError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("The server preview tab does not exist.")
    }
}

impl std::error::Error for ServerBrowserTabNotFoundError {}

#[derive(Debug, Clone)]
struct ServerBrowserDownloadsCleanupError {
    cause: SharedError,
}

impl fmt::Display for ServerBrowserDownloadsCleanupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("The server preview could not clear earlier downloads.")
    }
}

impl std::error::Error for ServerBrowserDownloadsCleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct ServerBrowserLaunchError {
    pub cause: SharedError,
}

impl fmt::Display for ServerBrowserLaunchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("The server preview browser could not start.")
    }
}

impl std::error::Error for ServerBrowserLaunchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

/// What `findTab` fails with.
#[derive(Debug, Clone)]
pub enum ServerBrowserError {
    TabNotFound(ServerBrowserTabNotFoundError),
    Launch(ServerBrowserLaunchError),
}

impl fmt::Display for ServerBrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TabNotFound(error) => error.fmt(formatter),
            Self::Launch(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ServerBrowserError {}

/// `PreviewClearProfileError`.
#[derive(Debug, Clone)]
pub struct PreviewClearProfileError {
    pub profile_id: String,
    pub cause: SharedError,
}

impl fmt::Display for PreviewClearProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("The environment could not delete this browser profile's data.")
    }
}

impl std::error::Error for PreviewClearProfileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

/// `new Error(message)`.
fn js_error(message: impl Into<String>) -> SharedError {
    Arc::new(Error {
        name: "Error".to_owned(),
        message: message.into(),
    })
}

fn operation_error(tag: &str, message: impl Into<String>) -> SharedError {
    Arc::new(ServerBrowserOperationError {
        tag: tag.to_owned(),
        message: message.into(),
        detail: None,
        cause: None,
    })
}

fn control_interrupted(message: &str, reason: &str) -> SharedError {
    Arc::new(BrowserControlInterrupted {
        message: message.to_owned(),
        reason: reason.to_owned(),
    })
}

pub type FrameAck = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogStatus {
    pub kind: String,
    pub message: String,
    pub default_value: String,
}

#[derive(Clone)]
pub enum ServerBrowserViewerOutput {
    Frame {
        data: Vec<u8>,
        ack: FrameAck,
    },
    Viewport {
        width: f64,
        height: f64,
    },
    Control {
        can_operate: bool,
        /// `"agent"`, `"you"`, `"another-viewer"` or `"unclaimed"`.
        controller: &'static str,
        generation: u64,
        dialog: Option<DialogStatus>,
    },
    Probe {
        x: f64,
        y: f64,
        editable: bool,
    },
    Clipboard {
        text: String,
    },
    Pointer {
        /// `"move"` or `"click"`.
        phase: &'static str,
        x: f64,
        y: f64,
        sequence: u64,
    },
    FileChooser {
        id: String,
        multiple: bool,
        accept: String,
    },
    FileChooserClosed {
        id: String,
    },
    Popup {
        tab_id: String,
    },
    Download {
        id: String,
        file_name: String,
        size_bytes: u64,
    },
    Gone,
    Reconnect,
}

impl ServerBrowserViewerOutput {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Frame { .. } => "frame",
            Self::Viewport { .. } => "viewport",
            Self::Control { .. } => "control",
            Self::Probe { .. } => "probe",
            Self::Clipboard { .. } => "clipboard",
            Self::Pointer { .. } => "pointer",
            Self::FileChooser { .. } => "fileChooser",
            Self::FileChooserClosed { .. } => "fileChooserClosed",
            Self::Popup { .. } => "popup",
            Self::Download { .. } => "download",
            Self::Gone => "gone",
            Self::Reconnect => "reconnect",
        }
    }
}

impl fmt::Debug for ServerBrowserViewerOutput {
    /// Only the tag: copied text and page pictures can hold secrets.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.tag())
    }
}

/// A viewer's `Queue` with the `dropping` strategy.
#[derive(Default)]
pub struct ViewerOutputQueue {
    items: Mutex<VecDeque<ServerBrowserViewerOutput>>,
    ready: Notify,
}

impl ViewerOutputQueue {
    /// `Queue.take`. One reader.
    pub async fn take(&self) -> ServerBrowserViewerOutput {
        loop {
            if let Some(item) = self.poll() {
                return item;
            }
            self.ready.notified().await;
        }
    }

    /// `Queue.poll`.
    pub fn poll(&self) -> Option<ServerBrowserViewerOutput> {
        lock(&self.items).pop_front()
    }
}

/// `NavigationOptions` of `page.goto`, `reload`, `goBack` and `goForward`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavigationOptions {
    pub wait_until: &'static str,
    pub timeout: f64,
}

type PageResult<T> = BoxFuture<'static, Result<T, Error>>;

/// `CDPSession`: a closed session emits `close`.
pub trait BrowserCdpSession: crate::pdf_document_navigation::CdpSession {
    fn detach(&self) -> PageResult<()>;
}

/// `Frame`. Two handles with one `id` are the same frame.
pub trait Frame: Send + Sync {
    fn id(&self) -> usize;
    fn is_detached(&self) -> bool;
}

/// `BrowserContext`.
pub trait BrowserContext: Send + Sync {
    /// Unlike `key`, never reused by a later context.
    fn id(&self) -> usize;
    /// The key `ServerBrowserContexts` reports to `onContextClose`.
    fn key(&self) -> String;
    fn new_page(&self) -> PageResult<Arc<dyn BrowserPage>>;
    fn new_cdp_session(&self, page: &dyn BrowserPage) -> PageResult<Arc<dyn BrowserCdpSession>>;
    /// `newCDPSession(frame)`.
    fn new_frame_cdp_session(&self, frame: &dyn Frame) -> PageResult<Arc<dyn BrowserCdpSession>>;
    fn grant_permissions(&self, permissions: &[&str]) -> PageResult<()>;
    fn close(&self) -> PageResult<()>;
}

/// `Request`.
#[derive(Debug, Clone, PartialEq)]
pub struct PageRequest {
    pub id: usize,
    pub url: String,
    pub method: String,
    pub is_navigation_request: bool,
    /// `frame()`'s id; `None` when Playwright throws because the frame does not exist yet.
    pub frame: Option<usize>,
    /// `redirectedFrom()`'s id.
    pub redirected_from: Option<usize>,
    /// `failure()?.errorText`.
    pub failure: Option<String>,
}

/// `Response`.
#[derive(Debug, Clone, PartialEq)]
pub struct PageResponse {
    pub url: String,
    /// `request().method()`.
    pub method: String,
    pub status: u16,
}

/// `ConsoleMessage`.
#[derive(Debug, Clone, PartialEq)]
pub struct PageConsoleMessage {
    pub kind: String,
    pub args_len: usize,
    pub text: String,
}

impl crate::preview::server_browser_page::ConsoleMessage for PageConsoleMessage {
    fn args_len(&self) -> usize {
        self.args_len
    }

    fn text(&self) -> &str {
        &self.text
    }
}

/// `Dialog`.
pub trait Dialog: Send + Sync {
    /// `type()`.
    fn kind(&self) -> String;
    fn message(&self) -> String;
    fn default_value(&self) -> String;
    fn accept(&self, prompt_text: Option<String>) -> PageResult<()>;
    fn dismiss(&self) -> PageResult<()>;
}

/// `Download`.
pub trait Download: Send + Sync {
    fn url(&self) -> String;
    fn suggested_filename(&self) -> String;
    fn failure(&self) -> PageResult<Option<String>>;
    fn save_as(&self, path: PathBuf) -> PageResult<()>;
    fn delete(&self) -> PageResult<()>;
}

/// One uploaded file: `{ name, mimeType, buffer }`.
#[derive(Clone, PartialEq, Eq)]
pub struct ChooserFile {
    pub name: String,
    pub mime_type: String,
    pub buffer: Vec<u8>,
}

/// What `FileChooser.setFiles` takes.
#[derive(Clone, PartialEq, Eq)]
pub enum ChooserFiles {
    Buffers(Vec<ChooserFile>),
    Paths { paths: Vec<String>, timeout: u64 },
}

/// `FileChooser`.
pub trait FileChooser: Send + Sync {
    fn is_multiple(&self) -> bool;
    /// `element().getAttribute("accept")`.
    fn accept_attribute(&self) -> PageResult<Option<String>>;
    /// `element().evaluate((element) => element.ownerDocument === document)`; the handle's context is
    /// destroyed with its document, so a replaced document fails.
    fn owns_current_document(&self) -> PageResult<bool>;
    fn set_files(&self, files: ChooserFiles) -> PageResult<()>;
}

/// A `page.on(…)` event.
#[derive(Clone)]
pub enum PageEvent {
    Request(PageRequest),
    RequestFailed(PageRequest),
    Response(PageResponse),
    Load,
    FrameNavigated(Arc<dyn Frame>),
    Console(PageConsoleMessage),
    Dialog(Arc<dyn Dialog>),
    Download(Arc<dyn Download>),
    Popup(Arc<dyn BrowserPage>),
    Close,
    Crash,
}

pub type PageListener = Box<dyn Fn(PageEvent) + Send + Sync>;
pub type FileChooserListener = Arc<dyn Fn(Arc<dyn FileChooser>) + Send + Sync>;

/// Playwright's `Page`, as far as the server browser drives it.
pub trait BrowserPage: Page + Send + Sync {
    fn url(&self) -> String;
    fn title(&self) -> PageResult<String>;
    fn is_closed(&self) -> bool;
    /// Ends when the page has closed, at once if it already has.
    fn closed(&self) -> BoxFuture<'static, ()>;
    fn context(&self) -> Arc<dyn BrowserContext>;
    fn main_frame(&self) -> Arc<dyn Frame>;
    fn frames(&self) -> Vec<Arc<dyn Frame>>;
    fn set_default_timeout(&self, timeout: u64);
    fn set_default_navigation_timeout(&self, timeout: u64);
    fn set_viewport_size(&self, size: Size) -> PageResult<()>;
    /// `emulateMedia({ colorScheme })`; `None` is `null`, which ends the emulation.
    fn emulate_media(&self, color_scheme: Option<&'static str>) -> PageResult<()>;
    fn goto(&self, url: &str, options: NavigationOptions) -> PageResult<()>;
    fn reload(&self, options: NavigationOptions) -> PageResult<()>;
    fn go_back(&self, options: NavigationOptions) -> PageResult<()>;
    fn go_forward(&self, options: NavigationOptions) -> PageResult<()>;
    fn wait_for_load_state(&self, state: &'static str, timeout: Option<f64>) -> PageResult<()>;
    /// `evaluate`: `script` is an expression, or a function called with `argument`.
    fn evaluate(&self, script: &str, argument: Option<Value>) -> PageResult<Value>;
    fn expose_function(&self, name: &str, callback: Arc<dyn Fn() + Send + Sync>) -> PageResult<()>;
    /// `waitForEvent("download", { timeout })`.
    fn wait_for_download(&self, timeout: f64) -> PageResult<Arc<dyn Download>>;
    fn close(&self, run_before_unload: bool) -> PageResult<()>;
    fn listen(&self, listener: PageListener);
    /// `on("filechooser")` and `off("filechooser")`: Playwright intercepts pickers while one listens.
    fn set_file_chooser_listener(&self, listener: Option<FileChooserListener>);
}

/// `connectDesktopPage`'s `{ page, browser }`.
pub struct DesktopPage {
    pub page: Arc<dyn BrowserPage>,
    /// `browser.close()`.
    pub close_browser: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

/// The methods of `ServerBrowserContexts` this module calls.
pub trait BrowserContexts: Send + Sync {
    fn context_for(
        &self,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> BoxFuture<'static, Result<Arc<dyn BrowserContext>, SharedError>>;
    fn scratch_page(&self) -> BoxFuture<'static, Result<Arc<dyn BrowserPage>, SharedError>>;
    fn connect_desktop_page(
        &self,
        endpoint: &str,
    ) -> BoxFuture<'static, Result<DesktopPage, SharedError>>;
    fn clear_profile(&self, profile_id: &str) -> BoxFuture<'static, Result<(), SharedError>>;
    fn close(&self) -> BoxFuture<'static, ()>;
}

/// `renderScale`: a server page's fixed scale, or the scale of the desktop's display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RenderScale {
    Fixed(f64),
    Display,
}

/// What `snapshot` and `snapshotMetadata` read from the tab.
pub struct SnapshotRendering {
    pub page: Arc<dyn BrowserPage>,
    pub cdp: Arc<dyn BrowserCdpSession>,
    pub render_scale: RenderScale,
    pub full_screenshot: Option<bool>,
    /// Read when the capture ends, so entries that arrive during it are included.
    pub diagnostics: Arc<dyn Fn() -> SnapshotDiagnostics + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotDiagnostics {
    pub console_entries: Vec<Value>,
    pub network_entries: Vec<Value>,
    pub action_timeline: Vec<Value>,
}

/// An operation's answer; `None` is `undefined`.
pub type OperationResult = Result<Option<Value>, SharedError>;

/// The functions of `ServerBrowserPage.ts` that drive a page and are not ported yet. `input` is the
/// operation's decoded contract input.
pub trait ServerBrowserPageOperations: Send + Sync {
    fn click(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult>;
    fn hover(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult>;
    fn select(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult>;
    fn drag(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult>;
    /// Whether the input named a file input, whose files are now set.
    fn set_input_files(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, Result<bool, SharedError>>;
    /// `type`.
    fn type_text(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult>;
    fn press(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult>;
    fn scroll(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult>;
    fn evaluate(
        &self,
        page: Arc<dyn BrowserPage>,
        cdp: Arc<dyn BrowserCdpSession>,
        input: Value,
        timeout_ms: u64,
    ) -> BoxFuture<'static, OperationResult>;
    fn wait_for(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult>;
    fn snapshot(
        &self,
        rendering: SnapshotRendering,
    ) -> BoxFuture<'static, Result<Value, SharedError>>;
    fn snapshot_metadata(
        &self,
        rendering: SnapshotRendering,
    ) -> BoxFuture<'static, Result<Value, SharedError>>;
    /// `budget_ms` is `Infinity` when `None`.
    fn stop_unresponsive_script(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        budget_ms: Option<f64>,
    ) -> BoxFuture<'static, Result<(), SharedError>>;
    /// `captureViewport(cdp, { format: "jpeg", quality })`: base64 data.
    fn capture_viewport(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        quality: u32,
    ) -> BoxFuture<'static, Result<String, SharedError>>;
    fn capture_final_recording_frame(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        quality: u32,
    ) -> BoxFuture<'static, Result<Option<String>, SharedError>>;
    fn recording_encoder_script(&self, frame_rate: u32) -> String;
}

/// `DesktopBrowserChannel.endpoint`; dropping it releases the tab.
pub struct DesktopEndpoint {
    pub url: String,
    pub release: Box<dyn Any + Send + Sync>,
}

/// The methods of `DesktopBrowserChannel` this module calls.
pub trait DesktopChannel: Send + Sync {
    fn available(&self) -> bool;
    fn is_attached(&self, key: &DesktopTabKey) -> bool;
    fn await_attached(&self, key: DesktopTabKey, timeout: Duration) -> BoxFuture<'static, bool>;
    fn is_shown(&self, key: &DesktopTabKey) -> bool;
    fn await_shown(&self, key: DesktopTabKey, timeout: Duration) -> BoxFuture<'static, bool>;
    fn load_failure(&self, key: &DesktopTabKey) -> Option<PreviewAutomationLoadError>;
    fn endpoint(
        &self,
        key: DesktopTabKey,
    ) -> BoxFuture<'static, Result<DesktopEndpoint, SharedError>>;
    fn pointer(
        &self,
        key: DesktopTabKey,
        phase: DesktopBrowserPointerPhase,
        x: f64,
        y: f64,
    ) -> BoxFuture<'static, ()>;
    fn turn(&self, thread_id: String, active: bool) -> BoxFuture<'static, ()>;
    fn attached(&self) -> BoxStream<'static, DesktopTabKey>;
    fn detached(&self) -> BoxStream<'static, DesktopTabKey>;
}

/// The channel is shared with the RPC layer, so the calls that wait hold their own handle.
pub struct SharedDesktopChannel(pub Arc<DesktopBrowserChannel>);

impl DesktopChannel for SharedDesktopChannel {
    fn available(&self) -> bool {
        self.0.available()
    }

    fn is_attached(&self, key: &DesktopTabKey) -> bool {
        self.0.is_attached(key)
    }

    fn await_attached(&self, key: DesktopTabKey, timeout: Duration) -> BoxFuture<'static, bool> {
        let channel = Arc::clone(&self.0);
        async move { channel.await_attached(&key, timeout).await }.boxed()
    }

    fn is_shown(&self, key: &DesktopTabKey) -> bool {
        self.0.is_shown(key)
    }

    fn await_shown(&self, key: DesktopTabKey, timeout: Duration) -> BoxFuture<'static, bool> {
        let channel = Arc::clone(&self.0);
        async move { channel.await_shown(&key, timeout).await }.boxed()
    }

    fn load_failure(&self, key: &DesktopTabKey) -> Option<PreviewAutomationLoadError> {
        self.0.load_failure(key)
    }

    fn endpoint(
        &self,
        key: DesktopTabKey,
    ) -> BoxFuture<'static, Result<DesktopEndpoint, SharedError>> {
        let channel = Arc::clone(&self.0);
        async move {
            let endpoint = channel.endpoint(&key).await.map_err(js_error)?;
            Ok(DesktopEndpoint {
                url: endpoint.url.clone(),
                release: Box::new(endpoint),
            })
        }
        .boxed()
    }

    fn pointer(
        &self,
        key: DesktopTabKey,
        phase: DesktopBrowserPointerPhase,
        x: f64,
        y: f64,
    ) -> BoxFuture<'static, ()> {
        let channel = Arc::clone(&self.0);
        async move { channel.pointer(&key, phase, x, y).await }.boxed()
    }

    fn turn(&self, thread_id: String, active: bool) -> BoxFuture<'static, ()> {
        let channel = Arc::clone(&self.0);
        async move { channel.turn(&thread_id, active).await }.boxed()
    }

    fn attached(&self) -> BoxStream<'static, DesktopTabKey> {
        self.0.attached()
    }

    fn detached(&self) -> BoxStream<'static, DesktopTabKey> {
        self.0.detached()
    }
}

/// `previewBrowser.executable`.
pub type FindExecutable =
    Arc<dyn Fn() -> BoxFuture<'static, Result<String, SharedError>> + Send + Sync>;
/// `diagnoseLaunchFailure({ executable, setupCommand, output })`.
pub type DiagnoseLaunchFailure =
    Arc<dyn Fn(LaunchFailure) -> BoxFuture<'static, Option<PreviewBrowserHostError>> + Send + Sync>;
/// `presentAsChrome(cdp, host)`.
pub type PresentAsChrome = Arc<
    dyn Fn(Arc<dyn BrowserCdpSession>) -> BoxFuture<'static, Result<(), SharedError>> + Send + Sync,
>;
/// `new ServerBrowserContexts(options)`.
pub type MakeContexts =
    Box<dyn FnOnce(ServerBrowserContextsOptions) -> Arc<dyn BrowserContexts> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchFailure {
    pub executable: String,
    pub setup_command: String,
    pub output: String,
}

/// The services `make` yields from its context.
pub struct ServerBrowserInputs {
    pub base_dir: String,
    pub state_dir: PathBuf,
    pub attachments_dir: PathBuf,
    pub environment_id: String,
    pub host: HostProcess,
    /// `PreviewBrowserHost.sandboxBlocked`.
    pub sandbox_blocked: bool,
    pub manager: Arc<PreviewManager>,
    pub broker: Arc<PreviewAutomationBroker>,
    pub desktop_channel: Arc<dyn DesktopChannel>,
    /// `PreviewAgentActivity.changes`.
    pub agent_turns: broadcast::Receiver<PreviewAgentTurnChange>,
    pub agent_scope: Arc<dyn ortres_shared::agent_scope::AgentScopeShape>,
    pub executable: FindExecutable,
    pub diagnose: DiagnoseLaunchFailure,
    /// `None` reads the saved ones.
    pub profiles: Option<Arc<ProfileStore>>,
    pub contexts: MakeContexts,
    pub present_as_chrome: PresentAsChrome,
    pub page_operations: Arc<dyn ServerBrowserPageOperations>,
    pub clock: Arc<dyn Clock>,
}

/// `{ agentId, promise? }` of a tab that is still opening.
#[derive(Clone)]
struct PendingTab {
    agent_id: Option<String>,
    promise: Option<Promise<Result<Arc<ServerTab>, SharedError>>>,
}

struct AdoptedPage {
    page: Arc<dyn BrowserPage>,
    opener_tab_id: String,
}

/// The `let`s and maps of the TypeScript closure.
#[derive(Default)]
struct State {
    tabs: IndexMap<String, Arc<ServerTab>>,
    pending_tabs: IndexMap<String, PendingTab>,
    closed_pending_tabs: HashSet<String>,
    adopted_pages: HashMap<String, AdoptedPage>,
    closed_sessions: HashSet<String>,
    host_connection_id: Option<String>,
    prepared_contexts: HashSet<usize>,
    /// Keys of `reclaimingTabs`.
    reclaiming_tabs: HashSet<String>,
}

struct Inner {
    runtime: tokio::runtime::Handle,
    clock: Arc<dyn Clock>,
    manager: Arc<PreviewManager>,
    broker: Arc<PreviewAutomationBroker>,
    desktop_channel: Arc<dyn DesktopChannel>,
    contexts: Arc<dyn BrowserContexts>,
    present_as_chrome: PresentAsChrome,
    page_operations: Arc<dyn ServerBrowserPageOperations>,
    environment_id: String,
    attachments_dir: PathBuf,
    downloads_root: PathBuf,
    profiles: Arc<ProfileStore>,
    viewer_resize_order: AtomicU64,
    pointer_sequence: AtomicU64,
    state: Mutex<State>,
}

impl Inner {
    /// Starts a promise nobody waits for.
    fn detach(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.runtime.spawn(work);
    }

    /// Starts a promise; `abandoned` answers for work that ended without a result.
    fn promise<T: Clone + Send + Sync + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
        abandoned: T,
    ) -> Promise<T> {
        let task = self.runtime.spawn(work);
        async move { task.await.unwrap_or(abandoned) }
            .boxed()
            .shared()
    }

    /// `setTimeout`; abort the handle to clear it.
    fn set_timeout(
        &self,
        ms: f64,
        callback: impl FnOnce() + Send + 'static,
    ) -> tokio::task::AbortHandle {
        let sleep = self.clock.sleep(ms);
        self.runtime
            .spawn(async move {
                sleep.await;
                callback();
            })
            .abort_handle()
    }

    /// `Effect.timeoutOption`.
    async fn within<T>(&self, work: impl Future<Output = T>, ms: f64) -> Option<T> {
        tokio::select! {
            biased;
            result = work => Some(result),
            () = self.clock.sleep(ms) => None,
        }
    }

    fn now_iso(&self) -> String {
        ortres_store::payload_scalars::format_iso_millis(self.clock.now_ms())
    }

    /// `sleepUntil`.
    async fn sleep_until(&self, deadline: i64) {
        let remaining = (deadline - self.clock.now_ms()).max(0);
        self.clock.sleep(remaining as f64).await;
    }

    /// `awaitViewer`; `attached` was subscribed before the caller saw that no viewer is attached.
    async fn await_viewer(&self, mut attached: watch::Receiver<u64>, timeout_ms: f64) {
        self.within(attached.changed(), timeout_ms.max(0.0)).await;
    }

    fn next_sequence(counter: &AtomicU64) -> u64 {
        counter.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// A promise chain: each piece of work starts when the ones before it have settled.
struct Chain(Mutex<Promise<()>>);

impl Chain {
    fn new() -> Self {
        Self(Mutex::new(async {}.boxed().shared()))
    }

    /// `chain = chain.then(work)`.
    fn then(&self, inner: &Inner, work: impl Future<Output = ()> + Send + 'static) -> Promise<()> {
        let mut last = lock(&self.0);
        let previous = last.clone();
        let next = inner.promise(
            async move {
                previous.await;
                work.await;
            },
            (),
        );
        *last = next.clone();
        next
    }
}

/// `attachViewer`'s input.
#[derive(Debug, Clone, PartialEq)]
pub struct AttachViewerInput {
    pub thread_id: String,
    pub tab_id: String,
    pub max_width: f64,
    pub max_height: f64,
    pub quality: f64,
    pub can_operate: bool,
}

/// `answerFileChooser`'s input.
pub struct AnswerFileChooserInput {
    pub thread_id: String,
    pub tab_id: String,
    pub chooser_id: String,
    pub files: Vec<ChooserFile>,
}

/// `openDownload`'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedDownload {
    pub path: PathBuf,
    pub file_name: String,
}

/// One attached viewer. Dropping it detaches: the page stops streaming, its keys are released and
/// control goes back.
pub struct ServerBrowserViewer {
    pub output: Arc<ViewerOutputQueue>,
    inner: Arc<Inner>,
    tab: Arc<ServerTab>,
    viewer: Arc<ViewerState>,
    /// `None` once detached.
    session: Option<setting::ViewerSession>,
    settle_timer: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
}

/// `ServerBrowser`. Dropping it stops its loops and closes the browser.
pub struct ServerBrowser {
    inner: Arc<Inner>,
    /// `None` once it is closing.
    running: Mutex<Option<Running>>,
}

struct Running {
    tasks: Vec<tokio::task::AbortHandle>,
    before_close: crate::preview::manager::BeforeCloseGuard,
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::unwrap_used
)]
mod tests;
