//! The fakes of `ServerBrowser.test.ts`: contexts, pages, CDP sessions, the desktop, and a clock that
//! moves only when a test moves it. No browser starts.

use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::mpsc;

use super::super::resolve_navigation_url::decode_base64;
use super::super::viewer_state::js_number;
use super::super::*;
use crate::pdf_document_navigation::CdpSession;
use crate::preview::server_browser_page::{Locator, refs_for, target_locator};

pub type Answer = Result<Value, String>;

/// `Promise.withResolvers()`.
pub struct Deferred<T>(watch::Sender<Option<T>>);

impl<T: Clone + Send + Sync + 'static> Deferred<T> {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(watch::Sender::new(None)))
    }

    pub fn resolve(&self, value: T) {
        self.0.send_if_modified(|settled| {
            let first = settled.is_none();
            settled.get_or_insert(value);
            first
        });
    }

    pub fn is_settled(&self) -> bool {
        self.0.borrow().is_some()
    }

    pub fn wait(self: &Arc<Self>) -> BoxFuture<'static, T> {
        let deferred = Arc::clone(self);
        async move {
            let mut settled = deferred.0.subscribe();
            let settled = settled
                .wait_for(Option::is_some)
                .await
                .expect("the deferred outlives its waiters");
            settled.clone().expect("settled")
        }
        .boxed()
    }
}

/// Virtual time. A sleep of a few milliseconds passes at once, as it would unnoticed in real time.
pub struct ManualClock {
    now: watch::Sender<f64>,
    /// What `Date.now()` alone is ahead by.
    date_offset: AtomicU64,
    sleepers: Arc<watch::Sender<Vec<(u64, f64)>>>,
    next_id: AtomicU64,
}

const EPOCH_MS: i64 = 1_700_000_000_000;

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: watch::Sender::new(0.0),
            date_offset: AtomicU64::new(0),
            sleepers: Arc::new(watch::Sender::new(Vec::new())),
            next_id: AtomicU64::new(0),
        })
    }

    pub fn advance(&self, ms: f64) {
        self.now.send_modify(|now| *now += ms);
    }

    /// `vi.spyOn(Date, "now")`: no timer fires.
    pub fn move_date_to(&self, ms: u64) {
        self.date_offset.store(ms, Ordering::Relaxed);
    }

    /// Waits until something sleeps for `ms`.
    pub async fn sleeping(&self, ms: f64) {
        self.sleepers
            .subscribe()
            .wait_for(|sleepers| sleepers.iter().any(|sleeper| sleeper.1 == ms))
            .await
            .expect("the clock outlives its waiters");
    }

    /// Lets a sleep of `ms` that has started, or is about to, end.
    pub async fn pass(&self, ms: f64) {
        self.sleeping(ms).await;
        self.advance(ms);
    }

    pub fn sleeps(&self, ms: f64) -> usize {
        let sleepers = self.sleepers.borrow();
        sleepers.iter().filter(|sleeper| sleeper.1 == ms).count()
    }
}

struct Sleeper(u64, Arc<watch::Sender<Vec<(u64, f64)>>>);

impl Drop for Sleeper {
    fn drop(&mut self) {
        self.1
            .send_modify(|sleepers| sleepers.retain(|sleeper| sleeper.0 != self.0));
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        let offset = self.date_offset.load(Ordering::Relaxed) as i64;
        EPOCH_MS + offset + *self.now.borrow() as i64
    }

    fn performance_now(&self) -> f64 {
        *self.now.borrow()
    }

    fn sleep(&self, ms: f64) -> BoxFuture<'static, ()> {
        if ms <= 5.0 {
            self.advance(ms);
            return async {}.boxed();
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let deadline = self.performance_now() + ms;
        self.sleepers
            .send_modify(|sleepers| sleepers.push((id, ms)));
        let sleeper = Sleeper(id, Arc::clone(&self.sleepers));
        let mut now = self.now.subscribe();
        async move {
            let _sleeper = sleeper;
            if now.wait_for(|now| *now >= deadline).await.is_err() {
                futures::future::pending::<()>().await;
            }
        }
        .boxed()
    }
}

type InitialNavigation =
    Box<dyn FnOnce(Arc<FakePage>) -> BoxFuture<'static, Result<(), Error>> + Send>;

/// The module-level `let`s of the TypeScript test file.
#[derive(Default)]
pub struct WorldState {
    pub contexts: Vec<Arc<FakeContext>>,
    pub frames: HashMap<usize, Arc<FakeFrame>>,
    pub context_requests: Vec<(String, bool)>,
    pub context_gate: Option<Arc<Deferred<()>>>,
    pub context_failure: Option<&'static str>,
    pub page_setup_failure: Option<&'static str>,
    pub initial_navigation: Option<InitialNavigation>,
    pub held_still: Option<Arc<Deferred<()>>>,
    pub page_copy: String,
    pub key_copy: String,
    pub focused_frame: Option<Arc<FakeFrame>>,
    pub desktop_page_url: Option<String>,
    pub desktop_connection_gate: Option<Arc<Deferred<()>>>,
    pub desktop_connection_started: Option<Arc<Deferred<()>>>,
    pub desktop_size_answer: Option<Arc<dyn Fn() -> BoxFuture<'static, Answer> + Send + Sync>>,
    pub desktop_connections: Vec<DesktopConnection>,
    pub encoders: Vec<Arc<FakePage>>,
    pub encoder_frame_rates: Vec<String>,
    pub encoder: EncoderScript,
    pub decode_gate: Option<Arc<Deferred<()>>>,
    pub cleared_profiles: Vec<String>,
    /// The time each simulated `keyboard.type` piece takes.
    pub type_delay_ms: f64,
    /// The pieces the simulated `keyboard.type` was asked to type.
    pub typed: Vec<String>,
    /// The paths `saveAs` was called with for the recording download.
    pub recording_download_save_paths: Vec<PathBuf>,
    /// An error the simulated page locator throws on click, as Playwright's strict-mode errors do.
    pub locator_error: Option<String>,
}

/// What the recorder page answers with.
#[derive(Default, Clone)]
pub enum EncoderScript {
    /// Keeps the last painted frame and hands it over in Base64 chunks.
    #[default]
    LastFrame,
    /// Claims `bytes` of video and saves `payload` as its download.
    Download { bytes: u64, payload: Vec<u8> },
}

#[derive(Clone)]
pub struct DesktopConnection {
    pub endpoint: String,
    pub context: Arc<FakeContext>,
    pub closes: Arc<AtomicUsize>,
}

type ContextClosed = Arc<dyn Fn(String) + Send + Sync>;
type CdpListener = Arc<dyn Fn(Value) + Send + Sync>;
type FakePageListener = Arc<dyn Fn(PageEvent) + Send + Sync>;

pub struct World {
    pub clock: Arc<ManualClock>,
    pub state: Mutex<WorldState>,
    pub on_context_close: Mutex<Option<ContextClosed>>,
    me: Weak<World>,
}

pub fn base64(bytes: &[u8]) -> String {
    ortres_forge::auth_utils::base64_url_encode(bytes)
        .replace('-', "+")
        .replace('_', "/")
}

/// Page ids index a table shared by the whole process.
fn next_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1_000_000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn done<T: Send + 'static>(value: T) -> PageResult<T> {
    async { Ok(value) }.boxed()
}

pub fn js_failure(name: &str, message: impl Into<String>) -> Error {
    Error {
        name: name.to_owned(),
        message: message.into(),
    }
}

impl World {
    pub fn new() -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            clock: ManualClock::new(),
            state: Mutex::default(),
            on_context_close: Mutex::default(),
            me: me.clone(),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, WorldState> {
        lock(&self.state)
    }

    pub fn context(&self, index: usize) -> Arc<FakeContext> {
        Arc::clone(&self.state().contexts[index])
    }

    pub fn page(&self, index: usize) -> Arc<FakePage> {
        Arc::clone(&self.context(index).page)
    }

    pub fn desktop(&self, index: usize) -> DesktopConnection {
        self.state().desktop_connections[index].clone()
    }

    /// `makeFrame()`.
    pub fn frame(&self) -> Arc<FakeFrame> {
        let frame = Arc::new(FakeFrame {
            id: next_id(),
            detached: AtomicBool::new(false),
            copy: Mutex::default(),
            recording: Deferred::new(),
        });
        self.state().frames.insert(frame.id, Arc::clone(&frame));
        frame
    }

    /// `makeContext(onClose, initialUrl)`.
    pub fn make_context(&self, initial_url: &str) -> Arc<FakeContext> {
        let world = self.me.clone();
        Arc::new_cyclic(|context: &Weak<FakeContext>| FakeContext {
            id: next_id(),
            page: FakePage::new(world.clone(), context.clone(), initial_url),
            sessions: Mutex::default(),
            css_viewport: Arc::new(Mutex::new(Size {
                width: 1920.0,
                height: 1080.0,
            })),
            closing: Deferred::new(),
            closes: AtomicUsize::new(0),
            cdp_failure: Mutex::default(),
            cdp_gate: Mutex::default(),
            world,
            me: context.clone(),
        })
    }

    pub fn navigate_first_with(
        &self,
        navigation: impl FnOnce(Arc<FakePage>) -> BoxFuture<'static, Result<(), Error>> + Send + 'static,
    ) {
        self.state().initial_navigation = Some(Box::new(navigation));
    }

    /// `desktopSizeAnswer`.
    pub fn answer_sizes(
        &self,
        answer: impl Fn() -> BoxFuture<'static, Answer> + Send + Sync + 'static,
    ) {
        self.state().desktop_size_answer = Some(Arc::new(answer));
    }

    fn scratch(&self) -> Arc<FakePage> {
        let page = Arc::clone(&self.make_context("about:blank").page);
        let world = self.me.clone();
        let painted: Arc<Mutex<Vec<u8>>> = Arc::default();
        page.on_call(move |method, argument| {
            let world = world.upgrade()?;
            let script = argument.get("script").and_then(Value::as_str);
            encoder_answer(&world, &painted, method, script, argument.get("argument"))
        });
        self.state().encoders.push(Arc::clone(&page));
        page
    }
}

/// The recorder page's side of `recordingEncoderScript`.
fn encoder_answer(
    world: &Arc<World>,
    painted: &Arc<Mutex<Vec<u8>>>,
    method: &str,
    script: Option<&str>,
    argument: Option<&Value>,
) -> Option<PageResult<Value>> {
    if method != "evaluate" {
        return None;
    }
    let script = script?;
    let encoder = world.state().encoder.clone();
    if let Some(frame_rate) = script.strip_prefix("encoder ") {
        world
            .state()
            .encoder_frame_rates
            .push(frame_rate.to_owned());
        return Some(done(Value::Null));
    }
    if script.contains(".frame(") {
        let gate = world.state().decode_gate.clone();
        let painted = Arc::clone(painted);
        let data = decode_base64(argument?.get(0)?.as_str()?);
        return Some(
            async move {
                if let Some(gate) = gate {
                    gate.wait().await;
                }
                *lock(&painted) = data;
                Ok(json!(true))
            }
            .boxed(),
        );
    }
    let answer = if script.contains(".stop(") {
        let bytes = match encoder {
            EncoderScript::LastFrame => lock(painted).len() as u64,
            EncoderScript::Download { bytes, .. } => bytes,
        };
        json!({ "mimeType": "video/webm", "count": 1, "bytes": bytes })
    } else if script.contains(".chunk(") {
        assert!(
            matches!(encoder, EncoderScript::LastFrame),
            "Large recording used Base64 export"
        );
        json!(base64(&lock(painted)))
    } else {
        Value::Null
    };
    Some(done(answer))
}

pub struct FakeFrame {
    id: usize,
    pub detached: AtomicBool,
    pub copy: Mutex<String>,
    pub recording: Arc<Deferred<()>>,
}

impl Frame for FakeFrame {
    fn id(&self) -> usize {
        self.id
    }

    fn is_detached(&self) -> bool {
        self.detached.load(Ordering::Relaxed)
    }
}

type CdpHook = Arc<dyn Fn(&str, &Value) -> Option<BoxFuture<'static, Answer>> + Send + Sync>;

/// `makeSession`.
pub struct FakeSession {
    world: Weak<World>,
    frame: Option<Arc<FakeFrame>>,
    viewport: Arc<Mutex<Size>>,
    listeners: Mutex<Vec<(String, CdpListener)>>,
    calls: Mutex<Vec<(String, Value)>>,
    hooks: Mutex<Vec<CdpHook>>,
    pub detached: AtomicBool,
}

impl FakeSession {
    pub fn emit(&self, event: &str, params: Value) {
        let listeners: Vec<_> = lock(&self.listeners)
            .iter()
            .filter(|(name, _)| name == event)
            .map(|(_, listener)| Arc::clone(listener))
            .collect();
        for listener in listeners {
            listener(params.clone());
        }
    }

    /// Every `send`, in order.
    pub fn calls(&self) -> Vec<(String, Value)> {
        lock(&self.calls).clone()
    }

    pub fn calls_of(&self, method: &str) -> Vec<Value> {
        let calls = self.calls();
        let of_method = calls.into_iter().filter(|(called, _)| called == method);
        of_method.map(|(_, params)| params).collect()
    }

    pub fn clear_calls(&self) {
        lock(&self.calls).clear();
    }

    /// `send.mockImplementation`: the newest hook that answers wins.
    pub fn on_send(
        &self,
        hook: impl Fn(&str, &Value) -> Option<BoxFuture<'static, Answer>> + Send + Sync + 'static,
    ) {
        lock(&self.hooks).push(Arc::new(hook));
    }

    /// `send.mockImplementationOnce` for the next call of `method`.
    pub fn once(
        &self,
        method: &'static str,
        answer: impl FnOnce() -> BoxFuture<'static, Answer> + Send + 'static,
    ) {
        let answer = Mutex::new(Some(answer));
        self.on_send(move |called, _| {
            let answer = (called == method).then(|| lock(&answer).take()).flatten();
            answer.map(|answer| answer())
        });
    }

    fn answer(&self, method: &str, params: &Value) -> BoxFuture<'static, Answer> {
        let Some(world) = self.world.upgrade() else {
            return async { Err("The test ended.".to_owned()) }.boxed();
        };
        let context_id = params.get("contextId").and_then(Value::as_i64);
        let answer = match method {
            "Page.getNavigationHistory" => json!({ "currentIndex": 0, "entries": [{}] }),
            "Page.captureScreenshot" => {
                let still = world.state().held_still.clone();
                return async move {
                    if let Some(still) = still {
                        still.wait().await;
                    }
                    Ok(json!({ "data": "ZnJhbWU=" }))
                }
                .boxed();
            }
            "Page.getFrameTree" => json!({ "frameTree": { "frame": { "id": "main" } } }),
            "Page.createIsolatedWorld" => {
                let context_id = match params["worldName"].as_str() {
                    Some("t3-preview-viewport") => 9,
                    Some("t3-preview-title") => 11,
                    _ => 7,
                };
                json!({ "executionContextId": context_id })
            }
            // A title watch settles only when the document's title changes.
            "Runtime.evaluate" if context_id == Some(11) => {
                return futures::future::pending().boxed();
            }
            "Runtime.evaluate" if context_id == Some(7) => {
                let copy = match &self.frame {
                    Some(frame) => std::mem::take(&mut *lock(&frame.copy)),
                    None => std::mem::take(&mut world.state().page_copy),
                };
                json!({ "result": { "value": copy } })
            }
            "Runtime.evaluate" if context_id == Some(9) => {
                let answer = world.state().desktop_size_answer.clone();
                if let Some(answer) = answer {
                    return answer();
                }
                json!({ "result": { "value": viewer_state::size_json(*lock(&self.viewport)) } })
            }
            _ => json!({ "result": { "value": "evaluated" } }),
        };
        if method == "Page.addScriptToEvaluateOnNewDocument"
            && let Some(frame) = &self.frame
        {
            frame.recording.resolve(());
        }
        // The recorder drops its last copy on every copy or cut key it sees.
        if method == "Input.dispatchKeyEvent"
            && matches!(params["commands"][0].as_str(), Some("copy" | "cut"))
        {
            let mut state = world.state();
            let copy = state.key_copy.clone();
            match state.focused_frame.clone() {
                Some(frame) => *lock(&frame.copy) = copy,
                None => state.page_copy = copy,
            }
        }
        async { Ok(answer) }.boxed()
    }
}

impl CdpSession for FakeSession {
    fn send<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Answer> {
        lock(&self.calls).push((method.to_owned(), params.clone()));
        let hooks = lock(&self.hooks).clone();
        hooks
            .iter()
            .rev()
            .find_map(|hook| hook(method, &params))
            .unwrap_or_else(|| self.answer(method, &params))
    }

    fn on(&self, event: &str, listener: Box<dyn Fn(Value) + Send + Sync + 'static>) {
        lock(&self.listeners).push((event.to_owned(), Arc::from(listener)));
    }
}

impl BrowserCdpSession for FakeSession {
    fn detach(&self) -> PageResult<()> {
        self.detached.store(true, Ordering::Relaxed);
        done(())
    }
}

/// `makeContext`.
pub struct FakeContext {
    id: usize,
    pub page: Arc<FakePage>,
    sessions: Mutex<Vec<Arc<FakeSession>>>,
    pub css_viewport: Arc<Mutex<Size>>,
    pub closing: Arc<Deferred<()>>,
    pub closes: AtomicUsize,
    pub cdp_failure: Mutex<Option<&'static str>>,
    pub cdp_gate: Mutex<Option<Arc<Deferred<()>>>>,
    world: Weak<World>,
    me: Weak<FakeContext>,
}

impl FakeContext {
    pub fn session(&self, index: usize) -> Arc<FakeSession> {
        Arc::clone(&lock(&self.sessions)[index])
    }

    /// `sessions.at(-1)`.
    pub fn last_session(&self) -> Arc<FakeSession> {
        Arc::clone(lock(&self.sessions).last().expect("a session"))
    }

    pub fn closed(&self) -> bool {
        self.closes.load(Ordering::Relaxed) > 0
    }

    fn open_session(
        &self,
        frame: Option<Arc<FakeFrame>>,
    ) -> PageResult<Arc<dyn BrowserCdpSession>> {
        if let Some(failure) = *lock(&self.cdp_failure) {
            return async move { Err(js_failure("Error", failure)) }.boxed();
        }
        let context = self.me.upgrade().expect("the context is alive");
        let gate = lock(&self.cdp_gate).clone();
        async move {
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let session = Arc::new(FakeSession {
                world: context.world.clone(),
                frame,
                viewport: Arc::clone(&context.css_viewport),
                listeners: Mutex::default(),
                calls: Mutex::default(),
                hooks: Mutex::default(),
                detached: AtomicBool::new(false),
            });
            lock(&context.sessions).push(Arc::clone(&session));
            Ok(session as Arc<dyn BrowserCdpSession>)
        }
        .boxed()
    }
}

impl BrowserContext for FakeContext {
    fn id(&self) -> usize {
        self.id
    }

    fn key(&self) -> String {
        self.id.to_string()
    }

    fn new_page(&self) -> PageResult<Arc<dyn BrowserPage>> {
        done(Arc::clone(&self.page) as Arc<dyn BrowserPage>)
    }

    fn new_cdp_session(&self, _page: &dyn BrowserPage) -> PageResult<Arc<dyn BrowserCdpSession>> {
        self.open_session(None)
    }

    fn new_frame_cdp_session(&self, frame: &dyn Frame) -> PageResult<Arc<dyn BrowserCdpSession>> {
        let world = self.world.upgrade().expect("the world is alive");
        let frame = world.state().frames.get(&frame.id()).cloned();
        self.open_session(frame)
    }

    fn grant_permissions(&self, _permissions: &[&str]) -> PageResult<()> {
        done(())
    }

    fn close(&self) -> PageResult<()> {
        if self.closes.fetch_add(1, Ordering::Relaxed) > 0 {
            return done(());
        }
        self.closing.resolve(());
        let closed = BrowserPage::close(self.page.as_ref(), false);
        let (world, key) = (self.world.clone(), self.key());
        async move {
            closed.await?;
            let on_close = world
                .upgrade()
                .and_then(|world| lock(&world.on_context_close).clone());
            if let Some(on_close) = on_close {
                on_close(key);
            }
            Ok(())
        }
        .boxed()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BeforeUnload {
    None,
    Listen,
    Guard,
}

type PageHook = Arc<dyn Fn(&str, &Value) -> Option<PageResult<Value>> + Send + Sync>;

pub struct PageState {
    pub url: String,
    pub viewport: Option<Size>,
    /// Models Playwright: unload handlers always run, but `beforeunload` only with
    /// `runBeforeUnload`, and a guarding page stays open behind a `beforeunload` dialog.
    pub before_unload: BeforeUnload,
    pub unload_events: Vec<&'static str>,
    pub before_unload_dialog: Option<Arc<FakeDialog>>,
    /// Set to hold the page open after `beforeunload` until resolved, as Playwright's
    /// `runBeforeUnload` close resolves before the page actually closes.
    pub unload_gate: Option<Arc<Deferred<()>>>,
    pub removed: bool,
    closed: bool,
    pagehide: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// `makeContext().page`.
pub struct FakePage {
    id: usize,
    world: Weak<World>,
    pub context: Weak<FakeContext>,
    me: Weak<FakePage>,
    listeners: Mutex<Vec<FakePageListener>>,
    ref_listeners: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    file_chooser: Mutex<Option<FileChooserListener>>,
    pub native_file_choosers: AtomicUsize,
    calls: Mutex<Vec<(String, Value)>>,
    hooks: Mutex<Vec<PageHook>>,
    closed: Arc<Deferred<()>>,
    pub pagehide_watched: Arc<Deferred<()>>,
    pub state: Mutex<PageState>,
}

impl FakePage {
    fn new(world: Weak<World>, context: Weak<FakeContext>, url: &str) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            id: next_id(),
            world,
            context,
            me: me.clone(),
            listeners: Mutex::default(),
            ref_listeners: Mutex::default(),
            file_chooser: Mutex::default(),
            native_file_choosers: AtomicUsize::new(0),
            calls: Mutex::default(),
            hooks: Mutex::default(),
            closed: Deferred::new(),
            pagehide_watched: Deferred::new(),
            state: Mutex::new(PageState {
                url: url.to_owned(),
                viewport: Some(Size {
                    width: 1280.0,
                    height: 800.0,
                }),
                before_unload: BeforeUnload::None,
                unload_events: Vec::new(),
                before_unload_dialog: None,
                unload_gate: None,
                removed: false,
                closed: false,
                pagehide: None,
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, PageState> {
        lock(&self.state)
    }

    pub fn emit(&self, event: PageEvent) {
        if matches!(event, PageEvent::FrameNavigated(_)) {
            let listeners = lock(&self.ref_listeners).clone();
            for listener in listeners {
                listener();
            }
        }
        let listeners = lock(&self.listeners).clone();
        for listener in listeners {
            listener(event.clone());
        }
    }

    /// `page.emit("framenavigated", page)`.
    pub fn navigated(&self) {
        self.emit(PageEvent::FrameNavigated(self.main_frame()));
    }

    pub fn commit(&self, url: &str) {
        self.state().url = url.to_owned();
    }

    /// A main-frame navigation request, as the tests build it.
    pub fn request(&self, url: &str, failure: &str) -> PageRequest {
        PageRequest {
            id: next_id(),
            url: url.to_owned(),
            method: "GET".to_owned(),
            is_navigation_request: true,
            frame: Some(self.id),
            redirected_from: None,
            failure: Some(failure.to_owned()),
        }
    }

    pub fn open_file_chooser(&self, chooser: Arc<dyn FileChooser>) {
        let listener = lock(&self.file_chooser).clone();
        match listener {
            Some(listener) => listener(chooser),
            None => {
                self.native_file_choosers.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn calls_of(&self, method: &str) -> Vec<Value> {
        let calls = lock(&self.calls);
        let of_method = calls.iter().filter(|(called, _)| called == method);
        of_method.map(|(_, arguments)| arguments.clone()).collect()
    }

    pub fn clear_calls(&self) {
        lock(&self.calls).clear();
    }

    /// `method.mockImplementation`: the newest hook that answers wins.
    pub fn on_call(
        &self,
        hook: impl Fn(&str, &Value) -> Option<PageResult<Value>> + Send + Sync + 'static,
    ) {
        lock(&self.hooks).push(Arc::new(hook));
    }

    /// `method.mockImplementationOnce`.
    pub fn once(
        &self,
        method: &'static str,
        answer: impl FnOnce() -> PageResult<Value> + Send + 'static,
    ) {
        let answer = Mutex::new(Some(answer));
        self.on_call(move |called, _| {
            let answer = (called == method).then(|| lock(&answer).take()).flatten();
            answer.map(|answer| answer())
        });
    }

    fn hooked(&self, method: &str, arguments: Value) -> Option<PageResult<Value>> {
        lock(&self.calls).push((method.to_owned(), arguments.clone()));
        let hooks = lock(&self.hooks).clone();
        hooks.iter().rev().find_map(|hook| hook(method, &arguments))
    }

    fn call(&self, method: &str, arguments: Value) -> PageResult<()> {
        match self.hooked(method, arguments) {
            Some(answer) => answer.map(|answer| answer.map(drop)).boxed(),
            None => done(()),
        }
    }

    fn finish_unload(&self) {
        let pagehide = {
            let mut state = self.state();
            if state.closed || state.removed {
                return;
            }
            state.unload_events.push("pagehide");
            state.pagehide.clone()
        };
        if let Some(pagehide) = pagehide {
            pagehide();
        }
        {
            let mut state = self.state();
            state.unload_events.push("visibilitychange");
            state.closed = true;
        }
        self.closed.resolve(());
        self.emit(PageEvent::Close);
    }
}

fn navigation_arguments(options: NavigationOptions) -> Value {
    json!({ "waitUntil": options.wait_until, "timeout": js_number(options.timeout) })
}

struct NoLocator;

impl Locator for NoLocator {
    fn scroll_into_view_if_needed<'a>(&'a self, _: u64) -> BoxFuture<'a, Result<(), Error>> {
        done(())
    }

    fn bounding_box<'a>(
        &'a self,
        _: u64,
    ) -> BoxFuture<'a, Result<Option<(f64, f64, f64, f64)>, Error>> {
        done(None)
    }
}

impl Page for FakePage {
    fn page_id(&self) -> usize {
        self.id
    }

    fn locator(&self, selector: &str) -> Box<dyn Locator + '_> {
        lock(&self.calls).push(("locator".to_owned(), json!(selector)));
        Box::new(NoLocator)
    }

    fn on(&self, _event: &str, listener: Box<dyn Fn() + Send + Sync>) {
        lock(&self.ref_listeners).push(Arc::from(listener));
    }

    fn viewport_size(&self) -> Option<(f64, f64)> {
        self.state().viewport.map(|size| (size.width, size.height))
    }
}

struct MainFrame(usize);

impl Frame for MainFrame {
    fn id(&self) -> usize {
        self.0
    }

    fn is_detached(&self) -> bool {
        false
    }
}

impl BrowserPage for FakePage {
    fn url(&self) -> String {
        self.state().url.clone()
    }

    fn title(&self) -> PageResult<String> {
        let answer = self.hooked("title", Value::Null);
        async move {
            match answer {
                Some(answer) => Ok(answer.await?.as_str().unwrap_or_default().to_owned()),
                None => Ok("test page".to_owned()),
            }
        }
        .boxed()
    }

    fn is_closed(&self) -> bool {
        self.state().closed
    }

    fn closed(&self) -> BoxFuture<'static, ()> {
        self.closed.wait()
    }

    fn context(&self) -> Arc<dyn BrowserContext> {
        self.context.upgrade().expect("the context is alive")
    }

    fn main_frame(&self) -> Arc<dyn Frame> {
        Arc::new(MainFrame(self.id))
    }

    fn frames(&self) -> Vec<Arc<dyn Frame>> {
        vec![self.main_frame()]
    }

    fn set_default_timeout(&self, _timeout: u64) {}

    fn set_default_navigation_timeout(&self, _timeout: u64) {}

    fn set_viewport_size(&self, size: Size) -> PageResult<()> {
        self.state().viewport = Some(size);
        self.call("setViewportSize", viewer_state::size_json(size))
    }

    fn emulate_media(&self, color_scheme: Option<&'static str>) -> PageResult<()> {
        self.call("emulateMedia", json!({ "colorScheme": color_scheme }))
    }

    fn goto(&self, url: &str, options: NavigationOptions) -> PageResult<()> {
        let mut arguments = navigation_arguments(options);
        arguments["url"] = json!(url);
        if let Some(answer) = self.hooked("goto", arguments) {
            return answer.map(|answer| answer.map(drop)).boxed();
        }
        let page = self.me.upgrade().expect("the page is alive");
        let world = self.world.upgrade().expect("the world is alive");
        let navigation = world.state().initial_navigation.take();
        let pending = navigation.map(|navigation| navigation(Arc::clone(&page)));
        let url = url.to_owned();
        async move {
            if let Some(pending) = pending {
                pending.await?;
            }
            page.commit(&url);
            page.emit(PageEvent::Load);
            Ok(())
        }
        .boxed()
    }

    fn reload(&self, options: NavigationOptions) -> PageResult<()> {
        self.call("reload", navigation_arguments(options))
    }

    fn go_back(&self, options: NavigationOptions) -> PageResult<()> {
        self.call("goBack", navigation_arguments(options))
    }

    fn go_forward(&self, options: NavigationOptions) -> PageResult<()> {
        self.call("goForward", navigation_arguments(options))
    }

    fn wait_for_load_state(&self, state: &'static str, timeout: Option<f64>) -> PageResult<()> {
        self.call(
            "waitForLoadState",
            json!({ "state": state, "timeout": timeout }),
        )
    }

    fn evaluate(&self, script: &str, argument: Option<Value>) -> PageResult<Value> {
        self.hooked(
            "evaluate",
            json!({ "script": script, "argument": argument }),
        )
        .unwrap_or_else(|| done(Value::Null))
    }

    fn expose_function(
        &self,
        _name: &str,
        callback: Arc<dyn Fn() + Send + Sync>,
    ) -> PageResult<()> {
        self.state().pagehide = Some(callback);
        self.pagehide_watched.resolve(());
        done(())
    }

    fn wait_for_download(&self, _timeout: f64) -> PageResult<Arc<dyn Download>> {
        let world = self.world.upgrade().expect("the world is alive");
        let EncoderScript::Download { payload, .. } = world.state().encoder.clone() else {
            return futures::future::pending().boxed();
        };
        let save_world = Arc::clone(&world);
        let download = Arc::new(FakeDownload {
            file_name: "recording.webm".to_owned(),
            url: "blob:recording".to_owned(),
            save_as: Arc::new(move |path| {
                let payload = payload.clone();
                let world = Arc::clone(&save_world);
                async move {
                    world
                        .state()
                        .recording_download_save_paths
                        .push(path.clone());
                    std::fs::write(path, payload)
                }
                .boxed()
            }),
            delete: Arc::new(|| done(())),
        });
        done(download as Arc<dyn Download>)
    }

    fn close(&self, run_before_unload: bool) -> PageResult<()> {
        lock(&self.calls).push((
            "close".to_owned(),
            json!({ "runBeforeUnload": run_before_unload }),
        ));
        let (before_unload, gate) = {
            let mut state = self.state();
            if state.closed {
                return done(());
            }
            if run_before_unload && state.before_unload != BeforeUnload::None {
                state.unload_events.push("beforeunload");
            }
            (state.before_unload, state.unload_gate.clone())
        };
        let page = self.me.upgrade().expect("the page is alive");
        match (run_before_unload, before_unload, gate) {
            (true, BeforeUnload::Listen, Some(gate)) => {
                tokio::spawn(async move {
                    gate.wait().await;
                    page.finish_unload();
                });
            }
            (true, BeforeUnload::Guard, _) => {
                let guarded = Arc::clone(&page);
                let dialog = FakeDialog::new("beforeunload", "", move || guarded.finish_unload());
                page.state().before_unload_dialog = Some(Arc::clone(&dialog));
                page.emit(PageEvent::Dialog(dialog));
            }
            _ => self.finish_unload(),
        }
        done(())
    }

    fn listen(&self, listener: PageListener) {
        lock(&self.listeners).push(Arc::from(listener));
    }

    fn set_file_chooser_listener(&self, listener: Option<FileChooserListener>) {
        *lock(&self.file_chooser) = listener;
    }
}

pub struct FakeDialog {
    kind: &'static str,
    message: &'static str,
    on_accept: Box<dyn Fn() + Send + Sync>,
    pub accepts: Mutex<Vec<Option<String>>>,
    pub dismisses: AtomicUsize,
}

impl FakeDialog {
    pub fn new(
        kind: &'static str,
        message: &'static str,
        on_accept: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            kind,
            message,
            on_accept: Box::new(on_accept),
            accepts: Mutex::default(),
            dismisses: AtomicUsize::new(0),
        })
    }
}

impl Dialog for FakeDialog {
    fn kind(&self) -> String {
        self.kind.to_owned()
    }

    fn message(&self) -> String {
        self.message.to_owned()
    }

    fn default_value(&self) -> String {
        String::new()
    }

    fn accept(&self, prompt_text: Option<String>) -> PageResult<()> {
        lock(&self.accepts).push(prompt_text);
        (self.on_accept)();
        done(())
    }

    fn dismiss(&self) -> PageResult<()> {
        self.dismisses.fetch_add(1, Ordering::Relaxed);
        done(())
    }
}

type SaveAs = Arc<dyn Fn(PathBuf) -> BoxFuture<'static, std::io::Result<()>> + Send + Sync>;
type Delete = Arc<dyn Fn() -> BoxFuture<'static, Result<(), Error>> + Send + Sync>;

pub struct FakeDownload {
    pub file_name: String,
    pub url: String,
    pub save_as: SaveAs,
    pub delete: Delete,
}

impl FakeDownload {
    pub fn of(file_name: &str, url: &str, contents: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            file_name: file_name.to_owned(),
            url: url.to_owned(),
            save_as: Arc::new(move |path| {
                let contents = contents.clone();
                async move { std::fs::write(path, contents) }.boxed()
            }),
            delete: Arc::new(|| done(())),
        })
    }
}

impl Download for FakeDownload {
    fn url(&self) -> String {
        self.url.clone()
    }

    fn suggested_filename(&self) -> String {
        self.file_name.clone()
    }

    fn failure(&self) -> PageResult<Option<String>> {
        done(None)
    }

    fn save_as(&self, path: PathBuf) -> PageResult<()> {
        let saved = (self.save_as)(path);
        async move {
            saved
                .await
                .map_err(|error| js_failure("Error", error.to_string()))
        }
        .boxed()
    }

    fn delete(&self) -> PageResult<()> {
        (self.delete)()
    }
}

type Answering<T> = BoxFuture<'static, Result<T, Error>>;
type ChosenFiles = Vec<(String, Vec<u8>)>;

/// A file picker whose document probes a test can answer one by one.
pub struct FakeChooser {
    pub accept: Mutex<Option<Answering<Option<String>>>>,
    pub accept_read: Arc<Deferred<()>>,
    /// Answers of `ownerDocument === document`, in order; `true` once they run out.
    pub probes: Mutex<VecDeque<Answering<bool>>>,
    pub probed: watch::Sender<usize>,
    pub files: Mutex<Vec<ChosenFiles>>,
}

impl FakeChooser {
    pub fn new(accept: &str) -> Arc<Self> {
        let accept = accept.to_owned();
        Arc::new(Self {
            accept: Mutex::new(Some(done(Some(accept)))),
            accept_read: Deferred::new(),
            probes: Mutex::default(),
            probed: watch::Sender::new(0),
            files: Mutex::default(),
        })
    }

    pub fn answer_probe(&self, answer: BoxFuture<'static, Result<bool, Error>>) {
        lock(&self.probes).push_back(answer);
    }

    pub async fn probed(&self, times: usize) {
        self.probed
            .subscribe()
            .wait_for(|probed| *probed >= times)
            .await
            .expect("the chooser is alive");
    }
}

impl FileChooser for FakeChooser {
    fn is_multiple(&self) -> bool {
        false
    }

    fn accept_attribute(&self) -> PageResult<Option<String>> {
        self.accept_read.resolve(());
        lock(&self.accept).take().unwrap_or_else(|| done(None))
    }

    fn owns_current_document(&self) -> PageResult<bool> {
        self.probed.send_modify(|probed| *probed += 1);
        let answer = lock(&self.probes).pop_front();
        answer.unwrap_or_else(|| done(true))
    }

    fn set_files(&self, files: ChooserFiles) -> PageResult<()> {
        if let ChooserFiles::Buffers(files) = files {
            let files = files.into_iter().map(|file| (file.name, file.buffer));
            lock(&self.files).push(files.collect());
        }
        done(())
    }
}

/// `ServerBrowserContexts` as the TypeScript tests mock it.
pub struct FakeContexts(pub Arc<World>);

impl BrowserContexts for FakeContexts {
    fn context_for(
        &self,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> BoxFuture<'static, Result<Arc<dyn BrowserContext>, SharedError>> {
        let world = Arc::clone(&self.0);
        let request = (profile_id.to_owned(), isolation_key.is_some());
        async move {
            let gate = {
                let mut state = world.state();
                state.context_requests.push(request);
                if let Some(failure) = state.context_failure {
                    return Err(js_error(failure));
                }
                state.context_gate.clone()
            };
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let context = world.make_context("about:blank");
            *lock(&context.cdp_failure) = world.state().page_setup_failure;
            world.state().contexts.push(Arc::clone(&context));
            Ok(context as Arc<dyn BrowserContext>)
        }
        .boxed()
    }

    fn scratch_page(&self) -> BoxFuture<'static, Result<Arc<dyn BrowserPage>, SharedError>> {
        let page: Arc<dyn BrowserPage> = self.0.scratch();
        async move { Ok(page) }.boxed()
    }

    fn connect_desktop_page(
        &self,
        endpoint: &str,
    ) -> BoxFuture<'static, Result<DesktopPage, SharedError>> {
        let mut state = self.0.state();
        let url = state.desktop_page_url.clone();
        let context = self.0.make_context(url.as_deref().unwrap_or("about:blank"));
        context.page.state().viewport = None;
        let closes = Arc::new(AtomicUsize::new(0));
        state.desktop_connections.push(DesktopConnection {
            endpoint: endpoint.to_owned(),
            context: Arc::clone(&context),
            closes: Arc::clone(&closes),
        });
        if let Some(started) = &state.desktop_connection_started {
            started.resolve(());
        }
        let gate = state.desktop_connection_gate.clone();
        async move {
            if let Some(gate) = gate {
                gate.wait().await;
            }
            let page: Arc<dyn BrowserPage> = Arc::clone(&context.page) as Arc<dyn BrowserPage>;
            Ok(DesktopPage {
                page,
                close_browser: Arc::new(move || {
                    closes.fetch_add(1, Ordering::Relaxed);
                    async {}.boxed()
                }),
            })
        }
        .boxed()
    }

    fn clear_profile(&self, profile_id: &str) -> BoxFuture<'static, Result<(), SharedError>> {
        let mut state = self.0.state();
        state.cleared_profiles.push(profile_id.to_owned());
        let failure = state.context_failure.map(js_error);
        async move { failure.map_or(Ok(()), Err) }.boxed()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        let contexts = self.0.state().contexts.clone();
        async move {
            for context in contexts {
                let _ = context.close().await;
            }
        }
        .boxed()
    }
}

#[derive(Default)]
pub struct DesktopState {
    pub renders_next: bool,
    pub tabs: HashSet<String>,
    /// When set, a desktop that has not attached a tab waits for it the way the real channel does.
    pub attaches_late: bool,
    pub shown: HashSet<String>,
    pub load_failures: HashMap<String, PreviewAutomationLoadError>,
    /// The failure of tabs that have none of their own.
    pub load_failure: Option<PreviewAutomationLoadError>,
    pub released: Vec<String>,
    pub pointers: Vec<(DesktopBrowserPointerPhase, f64, f64)>,
}

/// The desktop app's side of `DesktopBrowserChannel`.
pub struct FakeDesktop {
    clock: Arc<ManualClock>,
    pub state: watch::Sender<DesktopState>,
    attached: broadcast::Sender<DesktopTabKey>,
    detached: broadcast::Sender<DesktopTabKey>,
    pub turns: mpsc::UnboundedSender<(String, bool)>,
}

impl FakeDesktop {
    pub fn new(clock: Arc<ManualClock>, turns: mpsc::UnboundedSender<(String, bool)>) -> Arc<Self> {
        Arc::new(Self {
            clock,
            state: watch::Sender::default(),
            attached: broadcast::channel(64).0,
            detached: broadcast::channel(64).0,
            turns,
        })
    }

    pub fn update(&self, change: impl FnOnce(&mut DesktopState)) {
        self.state.send_modify(change);
    }

    pub fn render_next(&self) {
        self.update(|state| state.renders_next = true);
    }

    pub fn show(&self, tab_id: &str) {
        self.update(|state| {
            state.shown.insert(tab_id.to_owned());
        });
    }

    pub fn attach(&self, key: DesktopTabKey) {
        self.update(|state| {
            state.tabs.insert(key.tab_id.clone());
        });
        self.attached.send(key).expect("the server listens");
    }

    pub fn detach(&self, key: DesktopTabKey) {
        self.detached.send(key).expect("the server listens");
    }

    pub fn released(&self) -> Vec<String> {
        self.state.borrow().released.clone()
    }

    pub async fn until(&self, condition: impl FnMut(&DesktopState) -> bool) {
        self.state
            .subscribe()
            .wait_for(condition)
            .await
            .expect("the desktop is alive");
    }

    fn renders(&self, tab_id: &str) -> bool {
        let mut renders = false;
        self.state.send_if_modified(|state| {
            let next = std::mem::take(&mut state.renders_next);
            if next {
                state.tabs.insert(tab_id.to_owned());
            }
            renders = state.tabs.contains(tab_id);
            next
        });
        renders
    }

    fn eventually(
        &self,
        timeout: Duration,
        condition: impl Fn(&DesktopState) -> bool + Send + 'static,
    ) -> BoxFuture<'static, bool> {
        let mut state = self.state.subscribe();
        let expired = self.clock.sleep(timeout.as_secs_f64() * 1_000.0);
        async move {
            tokio::select! {
                biased;
                _ = state.wait_for(condition) => true,
                () = expired => false,
            }
        }
        .boxed()
    }
}

fn stream(events: broadcast::Receiver<DesktopTabKey>) -> BoxStream<'static, DesktopTabKey> {
    Box::pin(futures::stream::unfold(events, |mut events| async {
        let key = events.recv().await.ok()?;
        Some((key, events))
    }))
}

struct Release(Weak<FakeDesktop>, String);

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(desktop) = self.0.upgrade() {
            desktop.update(|state| state.released.push(self.1.clone()));
        }
    }
}

/// The trait takes `&self`, but a released endpoint reports back to the desktop.
pub struct DesktopHandle(pub Arc<FakeDesktop>);

impl DesktopChannel for DesktopHandle {
    fn available(&self) -> bool {
        true
    }

    fn is_attached(&self, key: &DesktopTabKey) -> bool {
        self.0.renders(&key.tab_id)
    }

    fn await_attached(&self, key: DesktopTabKey, timeout: Duration) -> BoxFuture<'static, bool> {
        let renders = self.0.renders(&key.tab_id);
        if renders || !self.0.state.borrow().attaches_late {
            return async move { renders }.boxed();
        }
        self.0
            .eventually(timeout, move |state| state.tabs.contains(&key.tab_id))
    }

    fn is_shown(&self, key: &DesktopTabKey) -> bool {
        self.0.state.borrow().shown.contains(&key.tab_id)
    }

    fn await_shown(&self, key: DesktopTabKey, timeout: Duration) -> BoxFuture<'static, bool> {
        self.0
            .eventually(timeout, move |state| state.shown.contains(&key.tab_id))
    }

    fn load_failure(&self, key: &DesktopTabKey) -> Option<PreviewAutomationLoadError> {
        let state = self.0.state.borrow();
        let failure = state.load_failures.get(&key.tab_id);
        failure.or(state.load_failure.as_ref()).cloned()
    }

    fn endpoint(
        &self,
        key: DesktopTabKey,
    ) -> BoxFuture<'static, Result<DesktopEndpoint, SharedError>> {
        let release = Release(Arc::downgrade(&self.0), key.tab_id.clone());
        async move {
            Ok(DesktopEndpoint {
                url: format!("ws://desktop/{}", key.tab_id),
                release: Box::new(release),
            })
        }
        .boxed()
    }

    fn pointer(
        &self,
        _key: DesktopTabKey,
        phase: DesktopBrowserPointerPhase,
        x: f64,
        y: f64,
    ) -> BoxFuture<'static, ()> {
        self.0.update(|state| state.pointers.push((phase, x, y)));
        async {}.boxed()
    }

    fn turn(&self, thread_id: String, active: bool) -> BoxFuture<'static, ()> {
        let _ = self.0.turns.send((thread_id, active));
        async {}.boxed()
    }

    fn attached(&self) -> BoxStream<'static, DesktopTabKey> {
        stream(self.0.attached.subscribe())
    }

    fn detached(&self) -> BoxStream<'static, DesktopTabKey> {
        stream(self.0.detached.subscribe())
    }
}

/// Stands in for the page functions that are not ported: it sends the same CDP calls where a test
/// depends on them and records everything else.
pub struct FakeOperations {
    pub world: Arc<World>,
    pub calls: Mutex<Vec<(&'static str, Value)>>,
    /// The ref generation each page's last snapshot was taken at.
    snapshots: Mutex<HashMap<usize, String>>,
}

impl FakeOperations {
    pub fn new(world: Arc<World>) -> Arc<Self> {
        Arc::new(Self {
            world,
            calls: Mutex::default(),
            snapshots: Mutex::default(),
        })
    }

    pub fn calls_of(&self, operation: &str) -> Vec<Value> {
        let calls = lock(&self.calls);
        let of_operation = calls.iter().filter(|(called, _)| *called == operation);
        of_operation.map(|(_, input)| input.clone()).collect()
    }

    fn record(&self, operation: &'static str, input: Value) -> BoxFuture<'static, OperationResult> {
        lock(&self.calls).push((operation, input));
        async { Ok(None) }.boxed()
    }

    fn point(
        &self,
        operation: &'static str,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        let named = |name: &str| input.get(name).and_then(Value::as_str);
        let refs = format!("{:?}", refs_for(page.as_ref()));
        let fresh = lock(&self.snapshots).get(&page.page_id()) == Some(&refs);
        let is_ref = named("locator").is_some_and(|locator| locator.starts_with("aria-ref="));
        if !(is_ref && fresh)
            && let Err(stale) = target_locator(page.as_ref(), named("locator"), named("selector"))
        {
            return async move { Err(Arc::new(stale) as SharedError) }.boxed();
        }
        if let Some(message) = self.world.state().locator_error.clone() {
            let error = js_failure("Error", message);
            return async move { Err(Arc::new(error) as SharedError) }.boxed();
        }
        let recorded = self.record(operation, input);
        async move {
            pointer((30.0, 40.0), "click").await;
            recorded.await
        }
        .boxed()
    }

    fn picture(
        &self,
        rendering: SnapshotRendering,
        operation: &'static str,
    ) -> BoxFuture<'static, Result<Value, SharedError>> {
        drop(self.record(operation, Value::Null));
        let page = rendering.page;
        lock(&self.snapshots).insert(page.page_id(), format!("{:?}", refs_for(page.as_ref())));
        async move {
            rendering
                .cdp
                .send("Page.captureScreenshot", json!({ "format": "png" }))
                .await
                .map_err(js_error)?;
            let diagnostics = (rendering.diagnostics)();
            Ok(json!({
                "url": page.url(),
                "title": "test page",
                "accessibilityTree": "- button \"delete\" [ref=e1]",
                "consoleEntries": diagnostics.console_entries,
                "networkEntries": diagnostics.network_entries,
                "actionTimeline": diagnostics.action_timeline,
            }))
        }
        .boxed()
    }
}

async fn screenshot(cdp: Arc<dyn BrowserCdpSession>, quality: u32) -> Result<String, String> {
    let params = json!({ "format": "jpeg", "quality": quality });
    let captured = cdp.send("Page.captureScreenshot", params).await?;
    Ok(captured["data"].as_str().unwrap_or_default().to_owned())
}

impl ServerBrowserPageOperations for FakeOperations {
    fn click(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        self.point("click", page, input, pointer)
    }

    fn hover(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        self.point("hover", page, input, pointer)
    }

    fn select(&self, _: Arc<dyn BrowserPage>, input: Value) -> BoxFuture<'static, OperationResult> {
        self.record("select", input)
    }

    fn drag(
        &self,
        page: Arc<dyn BrowserPage>,
        input: Value,
        pointer: PointerReporter,
    ) -> BoxFuture<'static, OperationResult> {
        self.point("drag", page, input, pointer)
    }

    fn set_input_files(
        &self,
        _: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, Result<bool, SharedError>> {
        let named = input.get("locator").is_some() || input.get("selector").is_some();
        drop(self.record("setInputFiles", input));
        async move { Ok(named) }.boxed()
    }

    fn type_text(
        &self,
        _: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        lock(&self.calls).push(("type", input.clone()));
        let world = Arc::clone(&self.world);
        async move {
            let text = input
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let timeout_ms = input
                .get("timeoutMs")
                .and_then(Value::as_f64)
                .unwrap_or(15_000.0);
            let deadline = world.clock.performance_now() + timeout_ms;
            let delay = world.state().type_delay_ms;
            let mut typed = 0usize;
            let mut pieces = Vec::new();
            let mut rest = text.as_str();
            while !rest.is_empty() {
                let mut end = rest.len().min(64);
                while !rest.is_char_boundary(end) {
                    end -= 1;
                }
                pieces.push(rest[..end].to_owned());
                rest = &rest[end..];
            }
            for piece in pieces {
                if world.clock.performance_now() >= deadline {
                    let reason = format!(
                        "Typing stopped after {typed} of {} characters, which the field now holds. \
                         Type the rest in another call or raise timeoutMs.",
                        text.len()
                    );
                    let timeout = timeout_ms as u64;
                    return Err(Arc::new(
                        crate::preview::server_browser_page::ServerBrowserOperationError {
                            tag: "PreviewAutomationTimeoutError".to_owned(),
                            message: reason.clone(),
                            detail: Some(json!({ "timeoutMs": timeout, "reason": reason })),
                            cause: None,
                        },
                    ) as SharedError);
                }
                typed += piece.len();
                world.state().typed.push(piece);
                if delay > 0.0 {
                    world.clock.advance(delay);
                }
            }
            Ok(None)
        }
        .boxed()
    }

    fn press(&self, _: Arc<dyn BrowserPage>, input: Value) -> BoxFuture<'static, OperationResult> {
        self.record("press", input)
    }

    fn scroll(&self, _: Arc<dyn BrowserPage>, input: Value) -> BoxFuture<'static, OperationResult> {
        self.record("scroll", input)
    }

    fn evaluate(
        &self,
        _page: Arc<dyn BrowserPage>,
        cdp: Arc<dyn BrowserCdpSession>,
        input: Value,
        _timeout_ms: u64,
    ) -> BoxFuture<'static, OperationResult> {
        async move {
            let params = json!({ "expression": input["expression"], "awaitPromise": true });
            let answer = cdp
                .send("Runtime.evaluate", params)
                .await
                .map_err(js_error)?;
            Ok(answer.pointer("/result/value").cloned())
        }
        .boxed()
    }

    fn wait_for(
        &self,
        _: Arc<dyn BrowserPage>,
        input: Value,
    ) -> BoxFuture<'static, OperationResult> {
        self.record("waitFor", input)
    }

    fn snapshot(
        &self,
        rendering: SnapshotRendering,
    ) -> BoxFuture<'static, Result<Value, SharedError>> {
        self.picture(rendering, "snapshot")
    }

    fn snapshot_metadata(
        &self,
        rendering: SnapshotRendering,
    ) -> BoxFuture<'static, Result<Value, SharedError>> {
        self.picture(rendering, "snapshotMetadata")
    }

    fn stop_unresponsive_script(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        budget_ms: Option<f64>,
    ) -> BoxFuture<'static, Result<(), SharedError>> {
        let expired = self
            .world
            .clock
            .sleep(budget_ms.unwrap_or(1_000.0).min(1_000.0));
        async move {
            tokio::select! {
                biased;
                _ = cdp.send("Runtime.evaluate", json!({ "expression": "0" })) => {}
                () = expired => {
                    let _ = cdp.send("Runtime.terminateExecution", json!({})).await;
                }
            }
            Ok(())
        }
        .boxed()
    }

    fn capture_viewport(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        quality: u32,
    ) -> BoxFuture<'static, Result<String, SharedError>> {
        async move { screenshot(cdp, quality).await.map_err(js_error) }.boxed()
    }

    fn capture_final_recording_frame(
        &self,
        cdp: Arc<dyn BrowserCdpSession>,
        quality: u32,
    ) -> BoxFuture<'static, Result<Option<String>, SharedError>> {
        async move { Ok(screenshot(cdp, quality).await.ok()) }.boxed()
    }

    fn recording_encoder_script(&self, frame_rate: u32) -> String {
        format!("encoder {frame_rate}")
    }
}

/// A viewer output as the contract names its fields, without the frame's acknowledgement.
pub fn shown(output: &ServerBrowserViewerOutput) -> Value {
    use ServerBrowserViewerOutput as Output;
    let mut shown = match output {
        Output::Frame { data, .. } => json!({ "data": String::from_utf8_lossy(data) }),
        Output::Viewport { width, height } => {
            json!({ "width": js_number(*width), "height": js_number(*height) })
        }
        Output::Control {
            can_operate,
            controller,
            generation: _,
            dialog,
        } => json!({
            "canOperate": can_operate,
            "controller": controller,
            "dialog": dialog.as_ref().map(|dialog| dialog.message.clone()),
        }),
        Output::Probe { x, y, editable } => {
            json!({ "x": js_number(*x), "y": js_number(*y), "editable": editable })
        }
        Output::Clipboard { text } => json!({ "text": text }),
        Output::Pointer { phase, x, y, .. } => {
            json!({ "phase": phase, "x": js_number(*x), "y": js_number(*y) })
        }
        Output::FileChooser {
            id,
            multiple,
            accept,
        } => json!({ "id": id, "multiple": multiple, "accept": accept }),
        Output::FileChooserClosed { id } => json!({ "id": id }),
        Output::Popup { tab_id } => json!({ "tabId": tab_id }),
        Output::Download {
            id,
            file_name,
            size_bytes,
        } => json!({ "id": id, "fileName": file_name, "sizeBytes": size_bytes }),
        Output::Gone | Output::Reconnect => json!({}),
    };
    shown["_tag"] = json!(output.tag());
    shown
}

#[test]
fn a_deferred_keeps_its_first_answer() {
    let deferred = Deferred::new();
    deferred.resolve(1);
    deferred.resolve(2);
    assert_eq!(deferred.wait().now_or_never(), Some(1));
}
