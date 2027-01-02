use std::path::Path;
use std::sync::Weak;
use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::remeasure::OpenFileChooser;
use super::*;
use crate::cli::invocation::resolve_root_cli_command;
use crate::preview::manager::{
    PreviewAppearancePreference, PreviewNavStatus, PreviewReportStatusInput, PreviewViewportSetting,
};
use crate::preview::preview_browser_host::{
    NO_SANDBOX_SIGNATURE, SETUP_SUBCOMMAND, sandbox_disabled,
};
use crate::preview::server_browser_page::{DIAGNOSTIC_BUFFER_LIMIT, invalidate_refs};
use crate::preview::session_control::SessionControl;
use crate::server_browser_contexts::ChromeIdentityInput;

pub(super) struct ViewerState {
    pub id: String,
    pub can_operate: bool,
    pub output: Arc<ViewerOutputQueue>,
    pub screencast: setting::Screencast,
    pub input: Mutex<ViewerInput>,
}

/// The mutable fields of `ViewerState`.
#[derive(Default)]
pub(super) struct ViewerInput {
    /// `code || key` to `{ key, code }`.
    pub pressed_keys: IndexMap<String, (String, String)>,
    pub pressed_buttons: IndexMap<&'static str, (f64, f64)>,
    pub scrolled_at: i64,
    pub requested_size: Option<RequestedSize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct RequestedSize {
    pub size: Size,
    pub order: u64,
}

pub(super) struct Recording {
    pub encoder: Arc<dyn BrowserPage>,
    pub session: Arc<dyn BrowserCdpSession>,
    pub started_at: String,
    pub frames_in_flight: Arc<FrameDelivery>,
}

/// Hands frames to the encoder one at a time; a frame that waits is replaced by a newer one.
pub(super) struct FrameDelivery {
    pub pending: Mutex<Option<(String, f64)>>,
    pub delivering: watch::Sender<bool>,
    /// Set once stopping starts; frames that arrive after are not encoded.
    pub stopping: AtomicBool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ServerDownload {
    pub id: String,
    pub file_name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub url: String,
    pub completed_at: String,
}

pub(super) struct AbortedNavigation {
    pub url: String,
    pub generation: u64,
    pub timer: tokio::task::AbortHandle,
}

/// The reported title a watch in the main document's isolated world waits to change from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TitleWatch {
    pub sequence: u64,
    pub context_id: i64,
    pub title: String,
}

pub(super) struct ServerTab {
    pub thread_id: String,
    pub tab_id: String,
    pub page: Arc<dyn BrowserPage>,
    pub cdp: Arc<dyn BrowserCdpSession>,
    pub created_at: i64,
    /// `control.agentId`.
    pub agent_id: Option<String>,
    pub control: SessionControl,
    pub isolated_context: bool,
    /// `desktop.close`; present on a tab the desktop draws.
    pub desktop: Option<DesktopClose>,
    pub profile_id: Option<String>,
    pub opener_tab_id: Option<String>,
    pub on_file_chooser: FileChooserListener,
    /// `pendingFileChooserOffer`.
    pub file_chooser_offers: Chain,
    /// Copy reads run in key order, outside the input queue.
    pub copy_reads: Chain,
    /// Changes when a viewer attaches or the tab goes away.
    pub viewer_attached: watch::Sender<u64>,
    /// Changes at each main-frame resize of the desktop page.
    pub desktop_resize: watch::Sender<u64>,
    /// First come, first served.
    pub capture_lock: tokio::sync::Mutex<()>,
    /// The last status handed to the manager, and the order it was reported in.
    pub last_report: Mutex<(u64, Option<PreviewReportStatusInput>)>,
    pub report_sequence: AtomicU64,
    pub state: Mutex<TabState>,
}

pub(super) type DesktopClose = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The mutable fields of `ServerTab`.
pub(super) struct TabState {
    pub frame_sessions: IndexMap<usize, Arc<dyn BrowserCdpSession>>,
    /// When the last copy or cut key was acknowledged; the next one starts after it.
    pub copy_keyed_until: i64,
    pub used_at: i64,
    pub viewers: Vec<Arc<ViewerState>>,
    pub console_entries: Vec<Value>,
    pub network_entries: Vec<Value>,
    pub action_timeline: Vec<Value>,
    pub agent_operating: bool,
    pub file_chooser_intercepted: bool,
    pub downloads: Vec<ServerDownload>,
    pub file_chooser: Option<OpenFileChooser>,
    pub dialog: Option<Arc<dyn Dialog>>,
    pub setting: PreviewViewportSetting,
    pub color_scheme: PreviewAppearancePreference,
    pub zoom_factor: f64,
    /// Last usable CSS size measured on the desktop.
    pub desktop_viewport: Option<Size>,
    pub desktop_viewport_read: Promise<Option<Size>>,
    /// A read queued behind `desktop_viewport_read`, shared by every caller that waits for it.
    pub desktop_viewport_next: Option<Promise<Option<Size>>>,
    /// A page resize or load since the last read started; status measures again.
    pub desktop_viewport_stale: bool,
    /// Counts page resizes, loads and dialog closes, so a caller can tell one landed during a read.
    pub desktop_viewport_changes: u64,
    /// The last resize failed undrawn, so the tab's setting is a size the page never took.
    pub desktop_resize_undrawn: bool,
    pub loading: bool,
    pub load_error: Option<PreviewAutomationLoadError>,
    /// The renderer crash this page died of, or the one the page it replaced died of.
    pub crash: Option<PreviewAutomationLoadError>,
    /// What Reload loads after a crash; the reported URL is shortened and drops data payloads.
    pub crashed_url: Option<String>,
    pub closing: bool,
    pub recording: Option<Arc<Recording>>,
    pub recording_start: Option<u64>,
    pub initial_navigation: Option<Promise<Result<(), SharedError>>>,
    pub pending_initial_request_url: Option<String>,
    pub navigation_generation: u64,
    /// The request that started the current generation (`navigationGenerations`' only live entry).
    pub navigation_request: Option<usize>,
    pub stopped_generation: Option<u64>,
    pub title_watch: Option<TitleWatch>,
    pub title_watch_sequence: u64,
    pub aborted_navigation: Option<AbortedNavigation>,
    pub capturing: usize,
    /// The desktop page's unload, once one started.
    pub unloading: Option<Promise<()>>,
}

impl ServerTab {
    pub fn state(&self) -> MutexGuard<'_, TabState> {
        lock(&self.state)
    }

    pub fn key(&self) -> String {
        tab_key(&self.thread_id, &self.tab_id)
    }

    pub fn desktop_key(&self) -> DesktopTabKey {
        DesktopTabKey {
            thread_id: self.thread_id.clone(),
            tab_id: self.tab_id.clone(),
        }
    }

    pub fn viewers(&self) -> Vec<Arc<ViewerState>> {
        self.state().viewers.clone()
    }

    /// The viewer that controls the tab.
    pub fn controlling_viewer(&self) -> Option<Arc<ViewerState>> {
        let controller = self.control.controller()?;
        self.state()
            .viewers
            .iter()
            .find(|viewer| viewer.id == controller)
            .cloned()
    }

    pub fn viewport_size(&self) -> Option<Size> {
        self.page
            .viewport_size()
            .map(|(width, height)| Size { width, height })
    }

    pub fn invalidate_refs(&self) {
        invalidate_refs(self.page.as_ref());
    }
}

/// Read-only operations remain available during human control; evaluate requires control because
/// scripts can mutate the page.
pub(super) fn is_read_operation(
    operation: crate::mcp::preview_automation_broker::PreviewAutomationOperation,
) -> bool {
    use crate::mcp::preview_automation_broker::PreviewAutomationOperation::{
        Snapshot, Status, WaitFor,
    };
    matches!(operation, Status | Snapshot | WaitFor)
}

pub(super) const AGENT_TAB_LIMIT: usize = 8;
pub(super) const SERVER_TAB_LIMIT: usize = 32;
pub(super) const AGENT_TAB_IDLE_MS: i64 = 30 * 60 * 1000;
pub(super) const IDLE_SWEEP_INTERVAL_MS: f64 = 60_000.0;

pub(super) const DOWNLOAD_LIMIT: usize = 20;
pub(super) const ABORTED_NAVIGATION_DOWNLOAD_WAIT_MS: f64 = 5_000.0;
pub(super) const PAGE_CLOSE_GRACE_MS: f64 = 5_000.0;
pub(super) const DOWNLOAD_MAX_BYTES: u64 = 1024 * 1024 * 1024;

pub(super) fn tab_key(thread_id: &str, tab_id: &str) -> String {
    format!("{thread_id}\u{0}{tab_id}")
}

pub(super) fn push_bounded<A>(buffer: &mut Vec<A>, entry: A, limit: Option<usize>) {
    let limit = limit.unwrap_or(DIAGNOSTIC_BUFFER_LIMIT);
    buffer.push(entry);
    if buffer.len() > limit {
        buffer.drain(..buffer.len() - limit);
    }
}

pub(super) fn viewport_settings_equal(
    left: &PreviewViewportSetting,
    right: &PreviewViewportSetting,
) -> bool {
    std::mem::discriminant(left) == std::mem::discriminant(right)
        && fixed_viewport_size(left) == fixed_viewport_size(right)
}

pub(super) fn fixed_viewport_size(setting: &PreviewViewportSetting) -> Option<Size> {
    match setting {
        PreviewViewportSetting::Fill => None,
        PreviewViewportSetting::Freeform { width, height }
        | PreviewViewportSetting::Preset { width, height, .. } => Some(Size {
            width: *width as f64,
            height: *height as f64,
        }),
    }
}

pub(super) fn num(value: Option<&Value>, fallback: f64) -> f64 {
    value.and_then(Value::as_f64).unwrap_or(fallback)
}

/// A number as JavaScript writes it: `1280`, not `1280.0`.
pub(crate) fn js_number(value: f64) -> Value {
    crate::inference::js_number(value).unwrap_or_else(|| json!(value))
}

pub(super) fn size_json(size: Size) -> Value {
    json!({ "width": js_number(size.width), "height": js_number(size.height) })
}

pub(super) fn modifiers_of(message: &Value) -> u8 {
    let value = num(message.get("modifiers"), 0.0);
    if value.fract() == 0.0 && (0.0..16.0).contains(&value) {
        value as u8
    } else {
        0
    }
}

/// Linux/headless Chromium needs commands for Cmd editing shortcuts and Ctrl copy/cut.
pub(super) fn editing_command(key: &str, modifiers: u8) -> Option<&'static str> {
    let modifier = modifiers & 0b0111;
    if modifier != 2 && modifier != 4 {
        return None;
    }
    match (key.to_lowercase().as_str(), modifier) {
        ("c", _) => Some("copy"),
        ("x", _) => Some("cut"),
        ("a", 4) => Some("selectAll"),
        ("z", 4) if modifiers & 8 != 0 => Some("redo"),
        ("z", 4) => Some("undo"),
        _ => None,
    }
}

pub(super) const TITLE_LIMIT: usize = 512;
pub(super) const TITLE_WORLD: &str = "t3-preview-title";

/// Observes root replacement without subscribing to body subtree mutations.
#[rustfmt::skip]
const TITLE_CHANGE_SCRIPT: &str = r#"new Promise((resolve) => {
  const changed = () => document.title.slice(0, @LIMIT@) !== @REPORTED@;
  if (changed()) return resolve();
  let head;
  let root;
  let title;
  const observer = new MutationObserver(() => {
    if (changed()) {
      observer.disconnect();
      resolve();
    } else if (head !== document.head || root !== document.documentElement || title !== document.querySelector('title')) {
      observe();
    }
  });
  const observe = () => {
    observer.disconnect();
    observer.observe(document, { childList: true });
    root = document.documentElement;
    head = document.head;
    title = document.querySelector('title');
    if (root) observer.observe(root, { childList: true });
    if (head) observer.observe(head, { subtree: true, childList: true, characterData: true });
    if (title && !head?.contains(title)) {
      observer.observe(title, { subtree: true, childList: true, characterData: true });
      for (let ancestor = title.parentElement; ancestor; ancestor = ancestor.parentElement) {
        observer.observe(ancestor, { childList: true });
      }
    }
  };
  observe();
})"#;

pub(super) fn title_change(reported: &str) -> String {
    TITLE_CHANGE_SCRIPT
        .replace("@LIMIT@", &TITLE_LIMIT.to_string())
        .replace("@REPORTED@", &json!(reported).to_string())
}

pub(super) const CLIPBOARD_WORLD: &str = "t3-preview-clipboard";
/// Chromium shares its clipboard across contexts; capture real copy/cut keys in a page-inaccessible
/// world instead. Its text limit is `CLIPBOARD_TEXT_LIMIT`, 1 MiB.
#[rustfmt::skip]
pub(super) const CLIPBOARD_SCRIPT: &str = r#"(() => {
  let keying = false;
  // One entry per copy or cut key, oldest first, so a later key cannot overwrite an unread copy.
  const copies = [];
  // The same Ctrl or Cmd + C or X that editingCommand sends as copy or cut.
  addEventListener("keydown", (event) => {
    if (!event.isTrusted || event.altKey || event.ctrlKey === event.metaKey) return;
    const key = event.key.toLowerCase();
    if (key !== "c" && key !== "x") return;
    keying = true;
    copies.push({ at: Date.now(), text: "" });
    setTimeout(() => { keying = false; });
  }, true);
  const selection = () => {
    let field = document.activeElement;
    while (field?.shadowRoot?.activeElement) field = field.shadowRoot.activeElement;
    if ((field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) && field.selectionStart !== null)
      return field.value.slice(field.selectionStart, field.selectionEnd ?? field.selectionStart);
    return String(document.getSelection() ?? "");
  };
  const record = (text) => {
    const copy = copies.at(-1);
    if (copy) copy.text = String(text ?? "").slice(0, 1048576);
  };
  // Capturing at window runs before page handlers can stop the event, and
  // before cut removes the selection.
  const snapshot = (event) => {
    if (keying && event.isTrusted) record(selection());
  };
  // Bubbling back to window picks up text a page handler set instead.
  const replace = (event) => {
    if (keying && event.isTrusted && event.defaultPrevented) record(event.clipboardData?.getData("text/plain"));
  };
  for (const type of ["copy", "cut"]) {
    addEventListener(type, snapshot, true);
    addEventListener(type, replace);
  }
  // A key's copy was keyed between its dispatch and acknowledgement; older copies are stale.
  globalThis.takeCopy = (since, until) => {
    while (copies.length > 0 && copies[0].at < since) copies.shift();
    return copies[0] && copies[0].at <= until ? copies.shift().text : "";
  };
})();"#;

/// `url` with its payload dropped, shortened as the contract's `Url`.
pub(super) fn reported_url(url: &str) -> String {
    ortres_provider::acp_content::utf16_prefix(
        &crate::preview::server_browser_page::without_data_payload(url),
        2048,
    )
    .to_owned()
}

/// Runs file work off the async threads.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, SharedError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(Arc::new(error)),
        Err(error) => Err(Arc::new(error)),
    }
}

/// `make`.
pub async fn make(inputs: ServerBrowserInputs) -> ServerBrowser {
    // sudo resets the environment, so the command has to name this server's home.
    let setup_command = resolve_root_cli_command(
        &inputs.host,
        SETUP_SUBCOMMAND,
        &["--base-dir", &inputs.base_dir],
    );
    let browser_dir = inputs.state_dir.join("server-browser");
    let downloads_root = browser_dir.join("downloads");
    remeasure::clear_downloads_root(&downloads_root).await;
    let profiles = match &inputs.profiles {
        Some(profiles) => Arc::clone(profiles),
        None => ProfileStore::read(browser_dir.join("reported-profiles.json")).await,
    };

    if !sandbox_disabled(&inputs.host.environment) && inputs.sandbox_blocked {
        tracing::warn!(
            "This host blocks the sandbox T3's browser runs in, so browser tabs and HTML previews will not start. Run `{setup_command}` once to allow it."
        );
    }
    let options = contexts_options(&inputs, &browser_dir, setup_command);
    let inner = Arc::new_cyclic(|inner: &Weak<Inner>| {
        let options = ServerBrowserContextsOptions {
            on_context_close: Some(drop_tabs_of(inner.clone())),
            ..options
        };
        Inner {
            runtime: tokio::runtime::Handle::current(),
            clock: inputs.clock,
            manager: inputs.manager,
            broker: inputs.broker,
            desktop_channel: inputs.desktop_channel,
            contexts: (inputs.contexts)(options),
            present_as_chrome: inputs.present_as_chrome,
            page_operations: inputs.page_operations,
            environment_id: inputs.environment_id,
            attachments_dir: inputs.attachments_dir,
            downloads_root,
            profiles,
            viewer_resize_order: AtomicU64::new(0),
            pointer_sequence: AtomicU64::new(0),
            state: Mutex::default(),
        }
    });
    ServerBrowser::start(inner, inputs.agent_turns)
}

/// The options of `new ServerBrowserContexts(…)`, without `onContextClose`.
fn contexts_options(
    inputs: &ServerBrowserInputs,
    browser_dir: &Path,
    setup_command: String,
) -> ServerBrowserContextsOptions {
    let agent_scope = Arc::clone(&inputs.agent_scope);
    let launchers_dir = browser_dir.join("launchers");
    let diagnose = Arc::clone(&inputs.diagnose);
    ServerBrowserContextsOptions {
        profiles_dir: browser_dir.join("profiles").to_string_lossy().into_owned(),
        executable: Arc::clone(&inputs.executable),
        // An agent scope keeps Chrome out of the server's memory protection and OOM score.
        launcher: Some(Arc::new(move |executable| {
            let agent_scope = Arc::clone(&agent_scope);
            let launchers_dir = launchers_dir.clone();
            async move { launcher(agent_scope, launchers_dir, executable).await }.boxed()
        })),
        // Playwright's launch error drops Chrome's own output; its sandbox note survives.
        diagnose: Some(Arc::new(move |executable, cause| {
            let output = if cause.to_lowercase().contains("sandboxing failed") {
                NO_SANDBOX_SIGNATURE
            } else {
                ""
            };
            let diagnosed = diagnose(LaunchFailure {
                executable,
                setup_command: setup_command.clone(),
                output: output.to_owned(),
            });
            async move { diagnosed.await.map(|error| Arc::new(error) as SharedError) }.boxed()
        })),
        env: None,
        chrome: ChromeIdentityInput {
            version: crate::preview::preview_browser::VERSION.to_owned(),
            platform: inputs.host.platform.clone(),
        },
        idle_browser_ms: Some(5 * 60_000),
        on_context_close: None,
    }
}

/// `onContextClose`.
fn drop_tabs_of(inner: Weak<Inner>) -> Arc<dyn Fn(String) + Send + Sync> {
    Arc::new(move |context| {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        for tab in inner.tabs() {
            if tab.page.context().key() == context {
                inner.drop_tab(&tab, true, false);
            }
        }
    })
}

async fn launcher(
    agent_scope: Arc<dyn ortres_shared::agent_scope::AgentScopeShape>,
    launchers_dir: PathBuf,
    executable: String,
) -> Result<Option<MovedExecutable>, String> {
    let launch = agent_scope
        .wrap(
            executable.clone(),
            Vec::new(),
            "preview-browser".to_owned(),
            None,
            None,
            None,
            None,
        )
        .await;
    if launch.command == executable {
        return Ok(None);
    }
    let launcher = launchers_dir.join(uuid::Uuid::new_v4().to_string());
    let written = launcher.clone();
    blocking(move || {
        std::fs::create_dir_all(&launchers_dir)?;
        write_executable(
            &written,
            &ortres_shared::agent_scope::agent_scope_launcher_script(&launch),
        )
    })
    .await
    .map_err(|error| error.to_string())?;
    Ok(Some(MovedExecutable {
        path: launcher.to_string_lossy().into_owned(),
        release: Arc::new(move || {
            let launcher = launcher.clone();
            async move {
                let _ = blocking(move || std::fs::remove_file(launcher)).await;
            }
            .boxed()
        }),
    }))
}

fn write_executable(path: &Path, script: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o700);
    options.open(path)?.write_all(script.as_bytes())
}

impl Inner {
    pub(super) fn tabs(&self) -> Vec<Arc<ServerTab>> {
        lock(&self.state).tabs.values().cloned().collect()
    }

    pub(super) fn tab(&self, thread_id: &str, tab_id: &str) -> Option<Arc<ServerTab>> {
        lock(&self.state)
            .tabs
            .get(&tab_key(thread_id, tab_id))
            .cloned()
    }

    /// Playwright cannot reload a crashed page, so a fresh page takes over its tab.
    pub(super) fn reopen_crashed_tab(self: &Arc<Self>, tab: &Arc<ServerTab>) {
        if tab.desktop.is_some() {
            return self.drop_tab(tab, true, false);
        }
        let key = tab.key();
        let mut state = lock(&self.state);
        if !state
            .tabs
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, tab))
        {
            return;
        }
        let crash = PreviewAutomationLoadError {
            url: reported_url(&tab.page.url()),
            code: -2,
            description: "Page crashed".to_owned(),
        };
        tab.state().crash = Some(crash.clone());
        let inner = Arc::clone(self);
        let crashed = Arc::clone(tab);
        let pending_key = key.clone();
        let reopening = self.promise(
            async move {
                let reopened = inner.replace_crashed_page(&crashed, crash).await;
                let mut state = lock(&inner.state);
                state.pending_tabs.shift_remove(&pending_key);
                state.closed_pending_tabs.remove(&pending_key);
                reopened
            },
            Err(js_error("The preview tab closed.")),
        );
        // Reserved before the dead page leaves, so a lookup in between waits for its replacement.
        state.pending_tabs.insert(
            key,
            PendingTab {
                agent_id: tab.agent_id.clone(),
                promise: Some(reopening),
            },
        );
    }

    async fn replace_crashed_page(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        crash: PreviewAutomationLoadError,
    ) -> Result<Arc<ServerTab>, SharedError> {
        // The session must name the crash before a new page reads it, or it would load the URL again.
        let _ = self.manager.report_status(PreviewReportStatusInput {
            thread_id: tab.thread_id.clone(),
            tab_id: tab.tab_id.clone(),
            server_controlled: Some(true),
            nav_status: PreviewNavStatus::LoadFailed {
                url: crash.url,
                title: String::new(),
                code: crash.code,
                description: crash.description,
                download: None,
            },
            can_go_back: false,
            can_go_forward: false,
        });
        self.drop_tab(tab, false, true);
        // A context that is still closing would take the new page down with it.
        if tab.isolated_context {
            let _ = tab.page.context().close().await;
        }
        let Some(snapshot) = self.server_session(&tab.thread_id, &tab.tab_id) else {
            return Err(Arc::new(ServerBrowserTabNotFoundError {
                thread_id: tab.thread_id.clone(),
                tab_id: tab.tab_id.clone(),
            }));
        };
        self.create_tab(snapshot, Some(tab.page.url())).await
    }

    pub(super) fn dialog_status(tab: &ServerTab) -> Option<DialogStatus> {
        let dialog = tab.state().dialog.clone()?;
        let text =
            |value: String| ortres_provider::acp_content::utf16_prefix(&value, 4000).to_owned();
        Some(DialogStatus {
            kind: dialog.kind(),
            message: text(dialog.message()),
            default_value: text(dialog.default_value()),
        })
    }

    pub(super) fn update_file_chooser_interception(tab: &ServerTab) {
        let controlled = tab.control.controller().is_some();
        let mut state = tab.state();
        // Only agents and streamed controllers can answer intercepted uploads; native desktop views
        // use the OS picker.
        let intercept = tab.desktop.is_none() || state.agent_operating || controlled;
        if intercept == state.file_chooser_intercepted {
            return;
        }
        state.file_chooser_intercepted = intercept;
        // Under the lock, so two callers cannot leave the listener opposite to the flag.
        tab.page
            .set_file_chooser_listener(intercept.then(|| Arc::clone(&tab.on_file_chooser)));
    }

    pub(super) fn broadcast_control(tab: &ServerTab) {
        Self::update_file_chooser_interception(tab);
        let controller = tab.control.controller();
        let generation = tab.control.generation();
        let dialog = Self::dialog_status(tab);
        for viewer in tab.viewers() {
            viewer.push(ServerBrowserViewerOutput::Control {
                can_operate: viewer.can_operate,
                controller: match &controller {
                    Some(id) if *id == viewer.id => "you",
                    Some(_) => "another-viewer",
                    None if tab.agent_id.is_some() => "agent",
                    None => "unclaimed",
                },
                generation,
                dialog: dialog.clone(),
            });
        }
    }

    pub(super) async fn resolve_dialog(
        tab: &ServerTab,
        accept: bool,
        prompt_text: Option<String>,
    ) -> Result<(), SharedError> {
        let Some(dialog) = tab.state().dialog.clone() else {
            return Err(js_error("No dialog is pending."));
        };
        let closed = if accept {
            dialog.accept(prompt_text)
        } else {
            dialog.dismiss()
        };
        closed.await.map_err(page_error)?;
        {
            let mut state = tab.state();
            if state
                .dialog
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &dialog))
            {
                state.dialog = None;
            }
        }
        tab.invalidate_refs();
        Self::broadcast_control(tab);
        Ok(())
    }

    pub(super) fn report(self: &Arc<Self>, tab: &Arc<ServerTab>, nav_status: PreviewNavStatus) {
        let (generation, load_error) = {
            let state = tab.state();
            (state.navigation_generation, state.load_error.clone())
        };
        let sequence = Self::next_sequence(&tab.report_sequence);
        let inner = Arc::clone(self);
        let tab = Arc::clone(tab);
        self.detach(async move {
            let history = tab
                .cdp
                .send("Page.getNavigationHistory", json!({}))
                .await
                .unwrap_or(Value::Null);
            let mut last_report = lock(&tab.last_report);
            // Replies are handled on several threads; a later status must not be undone.
            if last_report.0 > sequence {
                return;
            }
            {
                let state = tab.state();
                // A status the dead page still had in flight must not replace the crash.
                if state.crash.is_some() {
                    return;
                }
                if matches!(nav_status, PreviewNavStatus::Success { .. })
                    && (state.navigation_generation != generation || state.load_error != load_error)
                {
                    return;
                }
            }
            let index = history
                .get("currentIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let count = history
                .get("entries")
                .and_then(Value::as_array)
                .map_or(0, Vec::len) as i64;
            let input = PreviewReportStatusInput {
                thread_id: tab.thread_id.clone(),
                tab_id: tab.tab_id.clone(),
                server_controlled: Some(true),
                nav_status,
                can_go_back: index > 0,
                can_go_forward: index < count - 1,
            };
            last_report.0 = sequence;
            if last_report.1.as_ref() == Some(&input) {
                return;
            }
            last_report.1 = Some(input.clone());
            let _ = inner.manager.report_status(input);
        });
    }
}

pub(super) fn page_error(error: Error) -> SharedError {
    Arc::new(error)
}

pub(super) fn cdp_error(message: String) -> SharedError {
    js_error(message)
}
