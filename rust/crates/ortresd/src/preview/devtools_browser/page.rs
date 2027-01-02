//! `Page`: one tab, with the sessions of its frames.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

use super::browser::{Context, auto_attach, resume};
use super::connection::{CallError, Session, until_true};
use super::downloads::DownloadHandle;
use super::frames::{FrameHandle, FrameSession, PageState, Told, World, WorldName, preview_of};
use super::input::Input;
use super::locator::ElementLocator;
use super::progress::PAGE_CRASHED;
use super::script;
use super::{CLOSED, TABLES, js_error, lock, next_id, prefixed, started};
use crate::preview::server_browser::{
    BrowserContext, BrowserPage, Dialog, Download, FileChooserListener, Frame, NavigationOptions,
    PageConsoleMessage, PageEvent, PageListener, SharedError, Size,
};
use crate::preview::server_browser_page::{self, Error, Locator};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const UNSET: u64 = u64::MAX;

/// The concrete page behind a `dyn BrowserPage`, by `page_id`.
static PAGES: LazyLock<Mutex<HashMap<usize, Weak<Page>>>> = LazyLock::new(Mutex::default);

type Listener = Arc<dyn Fn(PageEvent) + Send + Sync>;
type Named = Arc<dyn Fn() + Send + Sync>;

pub struct Page {
    pub(super) id: usize,
    pub(super) target_id: String,
    me: Weak<Page>,
    pub(super) context: Arc<Context>,
    /// The page's own session; frames of other processes have theirs in the state.
    pub(super) session: Arc<Session>,
    opener: Option<Weak<Page>>,
    utility_world: String,
    main_handle: Arc<FrameHandle>,
    pub(super) state: Mutex<PageState>,
    /// Counts the changes of `state`.
    changed: watch::Sender<u64>,
    initialized: watch::Sender<Option<Result<(), Error>>>,
    closed: watch::Sender<bool>,
    pub(super) crashed: watch::Sender<bool>,
    /// Counts the dialogs that opened.
    pub(super) dialogs_opened: watch::Sender<u64>,
    listeners: Mutex<Vec<Listener>>,
    named_listeners: Mutex<Vec<(String, Named)>>,
    close_listeners: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
    timeout: AtomicU64,
    navigation_timeout: AtomicU64,
    pub(super) input: Input,
    /// Counts the snapshots begun; those of viewers are not queued, so two can overlap.
    pub(super) snapshots: AtomicU64,
    downloads: broadcast::Sender<Arc<DownloadHandle>>,
    pub(super) file_chooser_listener: Mutex<Option<FileChooserListener>>,
}

/// `parseInt` of the `width=` and `height=` in `window.open`'s features.
fn size_of_features(features: &[String]) -> Option<Size> {
    let number = |name: &str| {
        let value = features.iter().find_map(|each| each.strip_prefix(name))?;
        let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok().map(f64::from)
    };
    Some(Size {
        width: number("width=")?,
        height: number("height=")?,
    })
}

impl Page {
    /// The concrete page of one this module gave out.
    pub(super) fn of(page: &dyn BrowserPage) -> Result<Arc<Self>, Error> {
        let known = lock(&PAGES).get(&page.page_id()).and_then(Weak::upgrade);
        known.ok_or_else(|| js_error(CLOSED))
    }

    pub(super) fn dialogs(&self) -> watch::Receiver<u64> {
        self.dialogs_opened.subscribe()
    }

    pub(super) fn open_dialog(&self) -> Option<(String, String)> {
        let state = lock(&self.state);
        let dialog = state.dialogs.last()?;
        Some((dialog.kind.clone(), dialog.message.clone()))
    }

    /// Ends an operation that a dialog interrupts, naming the dialog for the reader.
    pub(super) fn dialog_error(&self) -> SharedError {
        let message = match self.open_dialog() {
            Some((kind, message)) if !message.is_empty() => format!(
                "A browser dialog is pending: {kind} \"{message}\". Read preview_status and use preview_dialog first."
            ),
            Some((kind, _)) => format!(
                "A browser dialog is pending: {kind}. Read preview_status and use preview_dialog first."
            ),
            None => {
                "A browser dialog is pending. Read preview_status and use preview_dialog first."
                    .to_owned()
            }
        };
        Arc::new(crate::preview::session_control::BrowserControlInterrupted {
            message,
            reason: "dialogPending".to_owned(),
        })
    }

    /// Runs on the reading task, so nothing the target sends is missed.
    pub(super) fn open(
        context: Arc<Context>,
        session: Arc<Session>,
        target_id: String,
        opener: Option<Weak<Self>>,
    ) -> Arc<Self> {
        let mut viewport = context.options.map(|options| Size {
            width: f64::from(options.viewport.0),
            height: f64::from(options.viewport.1),
        });
        let opened_by = opener.as_ref().and_then(Weak::upgrade);
        if let Some(opener) = opened_by
            && viewport.is_some()
        {
            let features = lock(&opener.state).popup_features.pop_front();
            viewport = size_of_features(&features.unwrap_or_default()).or(viewport);
        }
        let mut state = PageState::new(&target_id, viewport);
        state
            .sessions
            .insert(target_id.clone(), FrameSession::new(&session, None));
        let main_handle = state.main_frame().map_or_else(
            || FrameHandle::new(&target_id),
            |main| Arc::clone(&main.handle),
        );
        let id = next_id();
        let page = Arc::new_cyclic(|me: &Weak<Self>| Self {
            id,
            me: me.clone(),
            context,
            session: Arc::clone(&session),
            opener,
            utility_world: format!("__playwright_utility_world_{id}"),
            main_handle,
            state: Mutex::new(state),
            changed: watch::Sender::new(0),
            initialized: watch::Sender::new(None),
            closed: watch::Sender::new(false),
            crashed: watch::Sender::new(false),
            dialogs_opened: watch::Sender::new(0),
            listeners: Mutex::default(),
            named_listeners: Mutex::default(),
            close_listeners: Mutex::default(),
            timeout: AtomicU64::new(UNSET),
            navigation_timeout: AtomicU64::new(UNSET),
            input: Input::default(),
            snapshots: AtomicU64::new(0),
            downloads: broadcast::Sender::new(16),
            file_chooser_listener: Mutex::default(),
            target_id: target_id.clone(),
        });
        lock(&PAGES).insert(id, Arc::downgrade(&page));
        page.initialize(&target_id, &session);
        page
    }

    pub(super) fn arc(&self) -> Result<Arc<Self>, Error> {
        self.me.upgrade().ok_or_else(|| js_error(CLOSED))
    }

    /// Starts a call when the page still exists, which it does while anybody holds it.
    fn call<T: Send + 'static>(
        &self,
        api: &'static str,
        start: impl FnOnce(Arc<Self>) -> BoxFuture<'static, Result<T, Error>>,
    ) -> BoxFuture<'static, Result<T, Error>> {
        match self.arc() {
            Ok(page) => start(page),
            Err(error) => async move { Err(prefixed(api, error)) }.boxed(),
        }
    }

    pub(super) fn timeout_ms(&self) -> f64 {
        match self.timeout.load(Ordering::Relaxed) {
            UNSET => DEFAULT_TIMEOUT_MS as f64,
            timeout => timeout as f64,
        }
    }

    fn navigation_timeout_ms(&self) -> f64 {
        match self.navigation_timeout.load(Ordering::Relaxed) {
            UNSET => self.timeout_ms(),
            timeout => timeout as f64,
        }
    }

    pub(super) async fn initialized(&self) -> Result<(), Error> {
        let mut initialized = self.initialized.subscribe();
        let answer = initialized.wait_for(Option::is_some).await;
        let answer = answer.ok().and_then(|answer| (*answer).clone());
        answer.unwrap_or_else(|| Err(js_error(CLOSED)))
    }

    /// Changes the state, wakes those waiting for it and tells the listeners.
    pub(super) fn update<R>(&self, change: impl FnOnce(&mut PageState) -> R) -> R {
        let (result, told, initialized) = {
            let mut state = lock(&self.state);
            let result = change(&mut state);
            let told = std::mem::take(&mut state.told);
            (result, told, state.initialized)
        };
        self.changed.send_modify(|count| *count += 1);
        for told in told {
            match told {
                Told::FrameDetached => self.tell_named("framedetached"),
                Told::Event(event) => {
                    if matches!(event, PageEvent::FrameNavigated(_)) {
                        self.tell_named("framenavigated");
                    }
                    if initialized {
                        self.tell(&event);
                    } else if matches!(event, PageEvent::Console(_)) {
                        lock(&self.state).early.push(event);
                    }
                }
            }
        }
        result
    }

    fn tell(&self, event: &PageEvent) {
        let listeners = lock(&self.listeners).clone();
        for listener in listeners {
            listener(event.clone());
        }
    }

    fn tell_named(&self, name: &str) {
        let listeners: Vec<Named> = lock(&self.named_listeners)
            .iter()
            .filter(|(event, _)| event == name)
            .map(|(_, listener)| Arc::clone(listener))
            .collect();
        for listener in listeners {
            listener();
        }
    }

    /// Waits until `check` finds something in the state. Fails when the page is gone.
    pub(super) async fn until<T>(
        &self,
        mut check: impl FnMut(&PageState) -> Option<Result<T, Error>> + Send,
    ) -> Result<T, Error> {
        let mut changed = self.changed.subscribe();
        loop {
            {
                let state = lock(&self.state);
                if let Some(found) = check(&state) {
                    return found;
                }
                if let Some(gone) = &state.gone {
                    return Err(gone.clone());
                }
            }
            if changed.changed().await.is_err() {
                return Err(js_error(CLOSED));
            }
        }
    }

    /// `frame.context(world)`: waits for one while a new document loads.
    pub(super) async fn world(&self, frame: &FrameHandle, name: WorldName) -> Result<World, Error> {
        self.until(|state| match state.frame(frame) {
            None => Some(Err(js_error("Frame was detached"))),
            Some(frame) => frame.world(name).cloned().map(Ok),
        })
        .await
    }

    pub(super) fn is_gone(&self) -> bool {
        lock(&self.state).gone.is_some()
    }

    pub(super) fn closed_flag(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    pub(super) fn main_frame_handle(&self) -> Arc<FrameHandle> {
        Arc::clone(&self.main_handle)
    }

    /// The target of a frame that has a process of its own.
    pub(super) fn frame_target(&self, frame: usize) -> Option<String> {
        let state = lock(&self.state);
        let found = state
            .frames
            .values()
            .find(|each| each.handle.id == frame)
            .map(|each| each.handle.cdp_id.clone());
        found.filter(|id| state.sessions.contains_key(id))
    }

    fn sessions(&self) -> Vec<Arc<Session>> {
        let state = lock(&self.state);
        let sessions = state.sessions.values();
        sessions.map(|each| Arc::clone(&each.session)).collect()
    }

    /// Sends a command to every session of the page. Only the page's own must succeed.
    async fn call_everywhere(&self, method: &str, params: Value) -> Result<(), CallError> {
        let own = self.session.call(method, params.clone());
        let others: Vec<_> = self
            .sessions()
            .into_iter()
            .filter(|session| !session.is(&self.session))
            .map(|session| session.call(method, params.clone()))
            .collect();
        let (own, _) = tokio::join!(own, futures::future::join_all(others));
        own.map(|_| ())
    }

    /// `FrameSession._initialize`: everything goes out at once, and the target runs last.
    fn initialize(self: &Arc<Self>, key: &str, session: &Arc<Session>) {
        let main = key == self.target_id;
        let (weak, own) = (self.me.clone(), key.to_owned());
        session.handle(move |method, params| {
            if let Some(page) = weak.upgrade() {
                page.on_event(&own, method, params);
            }
        });
        let send = |method: &str, params: Value| {
            if main {
                self.step(session, method, params);
            } else {
                session.post(method, params);
            }
        };
        let options = self.context.options;
        if main && options.is_some() {
            let weak = self.me.clone();
            session.call_then("Browser.getWindowForTarget", json!({}), move |answer| {
                if let (Some(page), Ok(answer)) = (weak.upgrade(), answer) {
                    lock(&page.state).window_id = answer["windowId"].as_i64();
                    page.resize_window();
                }
            });
        }
        send("Page.enable", json!({}));
        if main {
            lock(&self.state).steps += 1;
        }
        let (weak, own) = (self.me.clone(), key.to_owned());
        session.call_then("Page.getFrameTree", json!({}), move |answer| {
            if let Some(page) = weak.upgrade() {
                let read = answer.map(|answer| page.read_frame_tree(&own, &answer["frameTree"]));
                if main {
                    page.step_done(read.map_err(Error::from));
                }
            }
        });
        send("Log.enable", json!({}));
        if main {
            lock(&self.state).steps += 1;
        }
        let (weak, own) = (self.me.clone(), key.to_owned());
        let enabled = json!({ "enabled": true });
        session.call_then(
            "Page.setLifecycleEventsEnabled",
            enabled.clone(),
            move |answer| {
                if let Some(page) = weak.upgrade() {
                    if let Some(session) = lock(&page.state).sessions.get_mut(&own) {
                        session.hears_lifecycle = true;
                    }
                    if main {
                        page.step_done(answer.map(|_| ()).map_err(Error::from));
                    }
                }
            },
        );
        send("Runtime.enable", json!({}));
        let world = json!({ "source": "", "worldName": self.utility_world });
        send("Page.addScriptToEvaluateOnNewDocument", world);
        send("Network.enable", json!({}));
        send("Target.setAutoAttach", auto_attach());
        if main {
            send("Emulation.setFocusEmulationEnabled", enabled);
            if let Some(metrics) = self.metrics() {
                send("Emulation.setDeviceMetricsOverride", metrics);
            }
        }
        if self.context.browser().headless {
            let system = match std::env::consts::OS {
                "macos" => "mac",
                "windows" => "win",
                _ => "linux",
            };
            send(
                "Page.setFontFamilies",
                TABLES["fontFamilies"][system].clone(),
            );
        }
        send("Emulation.setEmulatedMedia", self.media());
        let (names, scripts) = {
            let state = lock(&self.state);
            let names: Vec<String> = state.bindings.keys().cloned().collect();
            (names, state.init_scripts.clone())
        };
        for name in names {
            send("Runtime.addBinding", json!({ "name": name }));
        }
        for source in scripts {
            let script = json!({ "source": source, "runImmediately": true });
            send("Page.addScriptToEvaluateOnNewDocument", script);
        }
        if main && options.is_none() {
            session.post("Inspector.enable", json!({}));
        }
        if lock(&self.file_chooser_listener).is_some() {
            let enabled = json!({ "enabled": true });
            session.post("Page.setInterceptFileChooserDialog", enabled);
        }
        send("Runtime.runIfWaitingForDebugger", json!({}));
    }

    /// Sends a command the initialization waits for.
    fn step(&self, session: &Session, method: &str, params: Value) {
        lock(&self.state).steps += 1;
        let weak = self.me.clone();
        session.call_then(method, params, move |answer| {
            if let Some(page) = weak.upgrade() {
                page.step_done(answer.map(|_| ()).map_err(Error::from));
            }
        });
    }

    fn step_done(&self, done: Result<(), Error>) {
        let finished = {
            let mut state = lock(&self.state);
            state.steps = state.steps.saturating_sub(1);
            done.is_err() || state.steps == 0
        };
        if finished {
            self.finish_initialization(done);
        }
    }

    fn finish_initialization(&self, done: Result<(), Error>) {
        let succeeded = done.is_ok();
        let first = self.initialized.send_if_modified(|initialized| {
            let first = initialized.is_none();
            if first {
                *initialized = Some(done);
            }
            first
        });
        if !first || !succeeded {
            return;
        }
        let early = {
            let mut state = lock(&self.state);
            state.initialized = true;
            std::mem::take(&mut state.early)
        };
        let opener = self.opener.as_ref().and_then(Weak::upgrade);
        if let (Some(opener), Ok(page)) = (opener, self.arc()) {
            opener.tell(&PageEvent::Popup(page));
        }
        for event in early {
            self.tell(&event);
        }
    }

    pub(super) fn has_frame(&self, id: &str) -> bool {
        lock(&self.state).frames.contains_key(id)
    }

    /// The page that offers a download which began in this one. A tab opened only to download never
    /// loads a document.
    pub(super) fn origin_of_download(&self) -> Option<Arc<Self>> {
        if lock(&self.state).awaits_navigation {
            self.finish_initialization(Err(js_error("Starting new page download")));
        }
        let is_open = |page: &Arc<Self>| lock(&page.state).initialized;
        self.arc().ok().filter(is_open).or_else(|| {
            let opener = self.opener.as_ref().and_then(Weak::upgrade);
            opener.filter(is_open)
        })
    }

    pub(super) fn offer_download(&self, download: Arc<DownloadHandle>) {
        let _ = self.downloads.send(Arc::clone(&download));
        self.tell(&PageEvent::Download(download));
    }

    fn first_navigation_done(&self) {
        let waited = std::mem::take(&mut lock(&self.state).awaits_navigation);
        if waited {
            self.step_done(Ok(()));
        }
    }

    fn read_frame_tree(self: &Arc<Self>, key: &str, tree: &Value) {
        fn add(state: &mut PageState, key: &str, tree: &Value, frames: &mut Vec<String>) {
            let frame = &tree["frame"];
            let id = frame["id"].as_str().unwrap_or_default();
            let own = id == key;
            if !own {
                state.frame_attached(key, id, frame["parentId"].as_str());
            }
            let url = frame["url"].as_str().unwrap_or_default();
            let is_initial_document = own && key != state.main && matches!(url, "" | ":");
            if !is_initial_document {
                state.committed(key, frame, true);
            }
            if !state.frames.contains_key(id) {
                return;
            }
            frames.push(id.to_owned());
            for child in tree["childFrames"].as_array().into_iter().flatten() {
                add(state, key, child, frames);
            }
        }
        let read = self.update(|state| {
            let mut frames = Vec::new();
            add(state, key, tree, &mut frames);
            let url = state.main_frame().map(|main| main.url.clone());
            let is_empty = key == state.main && url.is_none_or(|url| matches!(&*url, "" | ":"));
            let own = state.sessions.get_mut(key)?;
            own.ready = true;
            own.hears_lifecycle |= !is_empty;
            let buffered = std::mem::take(&mut own.buffered);
            Some((frames, buffered, is_empty, Arc::clone(&own.session)))
        });
        let Some((frames, buffered, is_empty, session)) = read else {
            return;
        };
        for params in buffered {
            self.attached(key, &session, &params);
        }
        for frame in frames {
            session.post(
                "Page.createIsolatedWorld",
                json!({
                    "frameId": frame,
                    "grantUniveralAccess": true,
                    "worldName": self.utility_world,
                }),
            );
        }
        if key == self.target_id && !is_empty {
            self.first_navigation_done();
        }
    }

    fn on_event(self: &Arc<Self>, key: &str, method: &str, params: &Value) {
        let (session, ready, hears_lifecycle) = {
            let mut state = lock(&self.state);
            let Some(own) = state.sessions.get_mut(key) else {
                return;
            };
            if method == "Target.attachedToTarget" && !own.ready {
                own.buffered.push(params.clone());
                return;
            }
            (Arc::clone(&own.session), own.ready, own.hears_lifecycle)
        };
        match method {
            "Target.attachedToTarget" => return self.attached(key, &session, params),
            "Target.detachedFromTarget" => return self.detached(key, &session, params),
            "Inspector.targetCrashed" => return self.did_crash(),
            "Input.dragIntercepted" => {
                let data = params["data"].clone();
                self.input.drag_intercepted.send_replace(Some(data));
                return;
            }
            "Page.windowOpen" => {
                let features = params["windowFeatures"].as_array();
                let features = features.into_iter().flatten().filter_map(Value::as_str);
                let features = features.map(str::to_owned).collect();
                lock(&self.state).popup_features.push_back(features);
                return;
            }
            _ if method.starts_with("Network.") => {
                self.update(|state| state.network(method, params, None));
                return;
            }
            "Page.lifecycleEvent" => {
                if hears_lifecycle {
                    let frame = params["frameId"].as_str().unwrap_or_default();
                    let name = params["name"].as_str().unwrap_or_default();
                    self.update(|state| state.lifecycle(key, frame, name));
                }
                return;
            }
            _ if !ready => return,
            _ => {}
        }
        let frame = params["frameId"].as_str().unwrap_or_default();
        match method {
            "Page.frameAttached" => {
                let parent = params["parentFrameId"].as_str();
                self.update(|state| state.frame_attached(key, frame, parent));
            }
            "Page.frameDetached" => {
                let reason = params["reason"].as_str().unwrap_or_default();
                self.update(|state| state.frame_detached(frame, reason));
            }
            "Page.frameNavigated" => {
                self.update(|state| state.committed(key, &params["frame"], false));
                if key == self.target_id {
                    self.first_navigation_done();
                }
            }
            "Page.navigatedWithinDocument" => {
                let url = params["url"].as_str().unwrap_or_default();
                self.update(|state| state.committed_same_document(key, frame, url));
            }
            "Page.frameRequestedNavigation" if params["disposition"] == "currentTab" => {
                self.update(|state| state.requested_navigation(key, frame));
            }
            "Page.fileChooserOpened" => {
                let handle = lock(&self.state)
                    .frames
                    .get(frame)
                    .map(|frame| Arc::clone(&frame.handle));
                if let (Some(frame), Some(node)) = (handle, params["backendNodeId"].as_i64()) {
                    tokio::spawn(Arc::clone(self).offer_file_chooser(frame, node));
                }
            }
            "Page.javascriptDialogOpening" => self.dialog_opened(&session, params),
            "Page.javascriptDialogClosed" => lock(&self.state).dialogs.clear(),
            "Runtime.executionContextCreated" => {
                let context = &params["context"];
                self.update(|state| state.context_created(key, context, &self.utility_world));
            }
            "Runtime.executionContextDestroyed" => {
                let context = params["executionContextId"].as_i64().unwrap_or_default();
                self.update(|state| state.context_destroyed(session.id(), context));
            }
            "Runtime.executionContextsCleared" => {
                self.update(|state| state.contexts_cleared(session.id(), None));
            }
            "Runtime.bindingCalled" => {
                let name = params["name"].as_str().unwrap_or_default();
                let binding = lock(&self.state).bindings.get(name).cloned();
                if let Some(binding) = binding {
                    binding();
                }
            }
            "Runtime.consoleAPICalled" => {
                let context = params["executionContextId"].as_i64().unwrap_or_default();
                if lock(&self.state).has_context(session.id(), context) {
                    self.console_called(&session, params);
                }
            }
            "Log.entryAdded" => self.log_added(&session, &params["entry"]),
            _ => {}
        }
    }

    fn console_called(&self, session: &Session, params: &Value) {
        let args = params["args"].as_array().map(Vec::as_slice);
        let args = args.unwrap_or_default();
        release(session, args);
        let texts: Vec<String> = args.iter().map(preview_of).collect();
        let message = PageConsoleMessage {
            kind: params["type"].as_str().unwrap_or_default().to_owned(),
            args_len: args.len(),
            text: texts.join(" "),
        };
        self.update(|state| state.console(message));
    }

    fn log_added(&self, session: &Session, entry: &Value) {
        let args = entry["args"].as_array().map(Vec::as_slice);
        release(session, args.unwrap_or_default());
        // A worker's own session reports it too.
        if entry["source"] == "worker" {
            return;
        }
        let message = PageConsoleMessage {
            kind: entry["level"].as_str().unwrap_or_default().to_owned(),
            args_len: 0,
            text: entry["text"].as_str().unwrap_or_default().to_owned(),
        };
        self.update(|state| state.console(message));
    }

    fn attached(self: &Arc<Self>, key: &str, parent: &Arc<Session>, params: &Value) {
        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let info = &params["targetInfo"];
        let target = info["targetId"].as_str().unwrap_or_default();
        let Some(session) = parent.child(session_id) else {
            return;
        };
        let parent_frame = info["parentFrameId"].as_str();
        match info["type"].as_str() {
            Some("iframe") => {
                let known = self.update(|state| {
                    if let Some(parent) = parent_frame {
                        let known = state.frames.contains_key(parent);
                        let parent = if known {
                            parent.to_owned()
                        } else {
                            state.main.clone()
                        };
                        state.add_frame(target, Some(&parent));
                    }
                    if !state.frames.contains_key(target) {
                        return false;
                    }
                    state.remove_children(target);
                    state.contexts_cleared(parent.id(), Some(target));
                    state
                        .sessions
                        .insert(target.to_owned(), FrameSession::new(&session, Some(key)));
                    true
                });
                // An unknown frame is gone already.
                if known {
                    self.initialize(target, &session);
                } else {
                    resume(&session);
                }
            }
            Some("worker") => self.initialize_worker(key, &session, parent_frame.unwrap_or(key)),
            _ => {
                resume(&session);
                parent.post(
                    "Target.detachFromTarget",
                    json!({ "sessionId": session_id }),
                );
            }
        }
    }

    fn initialize_worker(self: &Arc<Self>, key: &str, session: &Arc<Session>, frame: &str) {
        let (weak, own, frame) = (self.me.clone(), key.to_owned(), frame.to_owned());
        let worker = Arc::downgrade(session);
        session.handle(move |method, params| {
            let (Some(page), Some(session)) = (weak.upgrade(), worker.upgrade()) else {
                return;
            };
            match method {
                "Target.attachedToTarget" => page.attached(&own, &session, params),
                "Runtime.consoleAPICalled" => page.console_called(&session, params),
                _ if method.starts_with("Network.") => {
                    page.update(|state| state.network(method, params, Some(&frame)));
                }
                _ => {}
            }
        });
        session.post("Runtime.enable", json!({}));
        session.post("Network.enable", json!({}));
        session.post("Target.setAutoAttach", auto_attach());
        resume(session);
    }

    /// Chrome detaches a frame's own target before it says where the frame went.
    fn detached(self: &Arc<Self>, key: &str, session: &Arc<Session>, params: &Value) {
        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let target = {
            let state = lock(&self.state);
            let gone = state
                .sessions
                .iter()
                .find(|(_, own)| own.session.id() == session_id);
            gone.map(|(target, own)| (target.clone(), own.swapped_in))
        };
        let Some((target, swapped_in)) = target else {
            return;
        };
        if target == key || target == self.target_id {
            return;
        }
        if swapped_in {
            self.update(|state| state.remove_session(&target));
            return;
        }
        let weak = self.me.clone();
        session.call_then("Page.enable", json!({}), move |_| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            page.update(|state| {
                let own = state.sessions.get(&target);
                let swapped_in = own.is_none_or(|own| own.swapped_in);
                state.remove_session(&target);
                if !swapped_in {
                    state.remove_frame(&target);
                }
            });
        });
    }

    fn dialog_opened(&self, session: &Arc<Session>, params: &Value) {
        let text = |name: &str| params[name].as_str().unwrap_or_default().to_owned();
        let dialog = Arc::new(DialogHandle {
            page: self.me.clone(),
            session: Arc::clone(session),
            kind: text("type"),
            message: text("message"),
            default_value: text("defaultPrompt"),
            handled: AtomicBool::new(false),
        });
        lock(&self.state).dialogs.push(Arc::clone(&dialog));
        self.dialogs_opened.send_modify(|count| *count += 1);
        if lock(&self.listeners).is_empty() {
            drop(dialog.answer(dialog.kind == "beforeunload", None));
        } else {
            self.tell(&PageEvent::Dialog(dialog));
        }
    }

    fn did_crash(&self) {
        let gone = js_error(PAGE_CRASHED);
        let first = self.update(|state| {
            let first = state.gone.is_none();
            if first {
                state.gone = Some(gone.clone());
            }
            first
        });
        if first {
            self.crashed.send_replace(true);
            self.finish_initialization(Err(gone));
            self.tell(&PageEvent::Crash);
        }
    }

    pub(super) fn did_close(&self) {
        if self.closed.send_replace(true) {
            return;
        }
        let gone = js_error(CLOSED);
        self.update(|state| state.gone = Some(gone.clone()));
        self.finish_initialization(Err(gone));
        self.tell(&PageEvent::Close);
        lock(&PAGES).remove(&self.id);
        server_browser_page::forget_refs(self.id);
        lock(&self.listeners).clear();
        lock(&self.named_listeners).clear();
        let listeners = std::mem::take(&mut *lock(&self.close_listeners));
        for listener in listeners {
            listener();
        }
    }

    /// Calls `listener` once the page has closed, at once if it has.
    pub(super) fn when_closed(&self, listener: Box<dyn Fn() + Send + Sync>) {
        {
            let mut listeners = lock(&self.close_listeners);
            if !*self.closed.borrow() {
                listeners.push(listener);
                return;
            }
        }
        listener();
    }

    /// `None` leaves the page the size its window gives it.
    fn metrics(&self) -> Option<Value> {
        let size = lock(&self.state).viewport?;
        let (width, height) = (size.width.round() as i64, size.height.round() as i64);
        let scale = self
            .context
            .options
            .map(|options| options.device_scale_factor);
        Some(json!({
            "mobile": false,
            "width": width,
            "height": height,
            "screenWidth": width,
            "screenHeight": height,
            "deviceScaleFactor": scale.unwrap_or(1.0),
            "screenOrientation": { "angle": 0, "type": "landscapePrimary" },
        }))
    }

    /// Gives the page's window the size of its viewport.
    fn resize_window(&self) {
        let (window, size) = {
            let state = lock(&self.state);
            (state.window_id, state.viewport)
        };
        if let (Some(window), Some(size)) = (window, size) {
            let bounds =
                json!({ "width": size.width.round() as i64, "height": size.height.round() as i64 });
            self.session.post(
                "Browser.setWindowBounds",
                json!({ "windowId": window, "bounds": bounds }),
            );
        }
    }

    fn media(&self) -> Value {
        let scheme = lock(&self.state).color_scheme.unwrap_or_default();
        json!({
            "media": "",
            "features": [
                { "name": "prefers-color-scheme", "value": scheme },
                { "name": "prefers-reduced-motion", "value": "no-preference" },
                { "name": "forced-colors", "value": "none" },
                { "name": "prefers-contrast", "value": "no-preference" },
            ],
        })
    }

    async fn expose(&self, name: &str, callback: Named) -> Result<(), Error> {
        // The page gets a function of its own, since Chrome's takes only a string.
        let private = format!("__playwright__binding__{}", next_id());
        let script = format!(
            "(() => {{ const binding = globalThis[{private}]; globalThis[{name}] = () => Promise.resolve(binding(\"\")).then(() => undefined); }})()",
            private = Value::from(private.as_str()),
            name = Value::from(name),
        );
        let frames = {
            let mut state = lock(&self.state);
            state.bindings.insert(private.clone(), callback);
            state.init_scripts.push(script.clone());
            state.ordered_frames()
        };
        self.call_everywhere("Runtime.addBinding", json!({ "name": private }))
            .await?;
        let on_new_documents = json!({ "source": script });
        self.call_everywhere("Page.addScriptToEvaluateOnNewDocument", on_new_documents)
            .await?;
        let worlds: Vec<World> = {
            let state = lock(&self.state);
            let frames = frames.iter().filter_map(|frame| state.frame(frame));
            frames
                .filter_map(|frame| frame.world(WorldName::Main).cloned())
                .collect()
        };
        let run = worlds.iter().map(|world| {
            let params = json!({ "expression": script, "contextId": world.context_id });
            world.session.call("Runtime.evaluate", params)
        });
        // A document that goes meanwhile takes its answer with it; the next one runs the script.
        futures::future::join_all(run).await;
        Ok(())
    }
}

fn release(session: &Session, objects: &[Value]) {
    for object in objects {
        if let Some(id) = object["objectId"].as_str() {
            session.post("Runtime.releaseObject", json!({ "objectId": id }));
        }
    }
}

pub(super) struct DialogHandle {
    page: Weak<Page>,
    session: Arc<Session>,
    kind: String,
    message: String,
    default_value: String,
    handled: AtomicBool,
}

impl DialogHandle {
    fn answer(
        &self,
        accept: bool,
        prompt_text: Option<String>,
    ) -> BoxFuture<'static, Result<(), Error>> {
        let api = if accept { "accept" } else { "dismiss" };
        let sent = if self.handled.swap(true, Ordering::SeqCst) {
            Err(js_error(format!(
                "Cannot {api} dialog which is already handled!"
            )))
        } else {
            let page = self.page.upgrade();
            if let Some(page) = page.filter(|page| page.session.is(&self.session))
                && self.kind == "beforeunload"
                && !accept
            {
                page.update(|state| {
                    let main = state.main.clone();
                    let reason = "navigation cancelled by beforeunload dialog";
                    state.aborted(&main, reason, None);
                });
            }
            let mut params = json!({ "accept": accept });
            if let Some(text) = prompt_text {
                params["promptText"] = text.into();
            }
            Ok(self.session.call("Page.handleJavaScriptDialog", params))
        };
        async move {
            let answered = match sent {
                Ok(sent) => sent.await.map(|_| ()).map_err(Error::from),
                Err(error) => Err(error),
            };
            answered.map_err(|error| prefixed(&format!("dialog.{api}"), error))
        }
        .boxed()
    }
}

impl Dialog for DialogHandle {
    fn kind(&self) -> String {
        self.kind.clone()
    }

    fn message(&self) -> String {
        self.message.clone()
    }

    fn default_value(&self) -> String {
        self.default_value.clone()
    }

    fn accept(&self, prompt_text: Option<String>) -> BoxFuture<'static, Result<(), Error>> {
        self.answer(true, prompt_text)
    }

    fn dismiss(&self) -> BoxFuture<'static, Result<(), Error>> {
        self.answer(false, None)
    }
}

impl server_browser_page::Page for Page {
    fn page_id(&self) -> usize {
        self.id
    }

    fn locator(&self, selector: &str) -> Box<dyn Locator + '_> {
        Box::new(ElementLocator::new(self.me.clone(), selector))
    }

    fn on(&self, event: &str, listener: Box<dyn Fn() + Send + Sync>) {
        lock(&self.named_listeners).push((event.to_owned(), Arc::from(listener)));
    }

    fn viewport_size(&self) -> Option<(f64, f64)> {
        let size = lock(&self.state).viewport;
        size.map(|size| (size.width, size.height))
    }
}

impl BrowserPage for Page {
    fn url(&self) -> String {
        let state = lock(&self.state);
        state
            .main_frame()
            .map(|main| main.url.clone())
            .unwrap_or_default()
    }

    fn title(&self) -> BoxFuture<'static, Result<String, Error>> {
        self.call("page.title", |page| {
            page.run("page.title", 0.0, |page, _| async move {
                let world = page.world(&page.main_handle, WorldName::Utility).await?;
                let title = script::evaluate(&world, "document.title", None).await?;
                Ok(title.as_str().unwrap_or_default().to_owned())
            })
        })
    }

    fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    fn closed(&self) -> BoxFuture<'static, ()> {
        until_true(self.closed.subscribe()).boxed()
    }

    fn context(&self) -> Arc<dyn BrowserContext> {
        Arc::clone(&self.context) as Arc<dyn BrowserContext>
    }

    fn main_frame(&self) -> Arc<dyn Frame> {
        self.main_frame_handle()
    }

    fn frames(&self) -> Vec<Arc<dyn Frame>> {
        let frames = lock(&self.state).ordered_frames();
        frames
            .into_iter()
            .map(|frame| frame as Arc<dyn Frame>)
            .collect()
    }

    fn set_default_timeout(&self, timeout: u64) {
        self.timeout.store(timeout, Ordering::Relaxed);
    }

    fn set_default_navigation_timeout(&self, timeout: u64) {
        self.navigation_timeout.store(timeout, Ordering::Relaxed);
    }

    fn set_viewport_size(&self, size: Size) -> BoxFuture<'static, Result<(), Error>> {
        self.call("page.setViewportSize", |page| {
            page.run("page.setViewportSize", 0.0, move |page, _| async move {
                lock(&page.state).viewport = Some(size);
                page.resize_window();
                if let Some(metrics) = page.metrics() {
                    page.session
                        .call("Emulation.setDeviceMetricsOverride", metrics)
                        .await?;
                }
                Ok(())
            })
        })
    }

    fn emulate_media(
        &self,
        color_scheme: Option<&'static str>,
    ) -> BoxFuture<'static, Result<(), Error>> {
        self.call("page.emulateMedia", |page| {
            page.run("page.emulateMedia", 0.0, move |page, _| async move {
                lock(&page.state).color_scheme = color_scheme;
                let media = page.media();
                page.call_everywhere("Emulation.setEmulatedMedia", media)
                    .await?;
                Ok(())
            })
        })
    }

    fn goto(&self, url: &str, options: NavigationOptions) -> BoxFuture<'static, Result<(), Error>> {
        let url = url.to_owned();
        self.call("page.goto", |page| {
            page.run(
                "page.goto",
                options.timeout,
                move |page, progress| async move {
                    page.navigate(&progress, &url, options.wait_until).await
                },
            )
        })
    }

    fn reload(&self, options: NavigationOptions) -> BoxFuture<'static, Result<(), Error>> {
        self.call("page.reload", |page| {
            page.run(
                "page.reload",
                options.timeout,
                move |page, progress| async move {
                    page.load_again(&progress, options.wait_until).await
                },
            )
        })
    }

    fn go_back(&self, options: NavigationOptions) -> BoxFuture<'static, Result<(), Error>> {
        self.call("page.goBack", |page| {
            page.run("page.goBack", options.timeout, move |page, progress| async move {
                page.go(&progress, -1, options.wait_until).await
            })
        })
    }

    fn go_forward(&self, options: NavigationOptions) -> BoxFuture<'static, Result<(), Error>> {
        self.call("page.goForward", |page| {
            page.run("page.goForward", options.timeout, move |page, progress| async move {
                page.go(&progress, 1, options.wait_until).await
            })
        })
    }

    fn wait_for_load_state(
        &self,
        state: &'static str,
        timeout: Option<f64>,
    ) -> BoxFuture<'static, Result<(), Error>> {
        let timeout = timeout.unwrap_or_else(|| self.navigation_timeout_ms());
        self.call("page.waitForLoadState", |page| {
            page.run(
                "page.waitForLoadState",
                timeout,
                move |page, _| async move { page.wait_for_lifecycle(state).await },
            )
        })
    }

    fn evaluate(
        &self,
        script: &str,
        argument: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, Error>> {
        let script = script.to_owned();
        self.call("page.evaluate", |page| {
            page.run("page.evaluate", 0.0, move |page, _| async move {
                let world = page.world(&page.main_handle, WorldName::Main).await?;
                script::evaluate(&world, &script, argument).await
            })
        })
    }

    fn expose_function(
        &self,
        name: &str,
        callback: Arc<dyn Fn() + Send + Sync>,
    ) -> BoxFuture<'static, Result<(), Error>> {
        let name = name.to_owned();
        self.call("page.exposeFunction", |page| {
            page.run("page.exposeFunction", 0.0, move |page, _| async move {
                page.expose(&name, callback).await
            })
        })
    }

    fn wait_for_download(
        &self,
        timeout: f64,
    ) -> BoxFuture<'static, Result<Arc<dyn Download>, Error>> {
        // From here on, so a download that begins before the first poll counts.
        let mut downloads = self.downloads.subscribe();
        let closed = until_true(self.closed.subscribe());
        let limit = Duration::from_secs_f64((timeout / 1000.0).clamp(0.0, 1e9));
        async move {
            let failed = tokio::select! {
                biased;
                Ok(download) = downloads.recv() => return Ok(download as Arc<dyn Download>),
                () = closed => js_error(CLOSED),
                () = tokio::time::sleep(limit) => Error {
                    name: "TimeoutError".to_owned(),
                    message: format!(
                        "Timeout {timeout}ms exceeded while waiting for event \"download\""
                    ),
                },
            };
            Err(prefixed("page.waitForEvent", failed))
        }
        .boxed()
    }

    fn close(&self, run_before_unload: bool) -> BoxFuture<'static, Result<(), Error>> {
        self.call("page.close", |page| {
            started(async move {
                if *page.closed.borrow() {
                    return Ok(());
                }
                // A page that is going refuses, which is as good.
                if run_before_unload {
                    let _ = page.session.call("Page.close", json!({})).await;
                    return Ok(());
                }
                page.context.browser().close_target(&page.target_id).await;
                until_true(page.closed.subscribe()).await;
                Ok(())
            })
        })
    }

    fn listen(&self, listener: PageListener) {
        lock(&self.listeners).push(Arc::from(listener));
    }

    fn set_file_chooser_listener(&self, listener: Option<FileChooserListener>) {
        let enabled = listener.is_some();
        let was_enabled = {
            let mut current = lock(&self.file_chooser_listener);
            std::mem::replace(&mut *current, listener).is_some()
        };
        if enabled != was_enabled {
            for session in self.sessions() {
                let params = json!({ "enabled": enabled });
                session.post("Page.setInterceptFileChooserDialog", params);
            }
        }
    }
}
