//! `Browser` and `BrowserContext`: targets, profiles and permissions.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::{OnceCell, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::connection::{Session, until_true};
use super::downloads::Downloads;
use super::launch::launch;
use super::page::Page;
use super::{CLOSED, js_error, lock, next_id, prefixed, started};
use crate::html_render::headless_chrome::devtools::{self, DevTools};
use crate::html_render::headless_chrome::{Closer, HtmlRenderBrowserError};
use crate::preview::server_browser::{
    BrowserCdpSession, BrowserContext, BrowserContexts, BrowserPage, DesktopPage, Frame,
    SharedError,
};
use crate::preview::server_browser_page::Error;
use crate::server_browser_contexts::{
    BADGE_STUB, ContextOptions, Engine, EngineBrowser, EngineContext, EnginePage, LaunchOptions,
    ServerBrowserContexts,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const START_TIMEOUT: Duration = Duration::from_secs(180);

type Listener = Box<dyn Fn() + Send + Sync>;

/// `playwright.chromium`.
pub struct Chrome;

/// What `close` ends.
enum Ending {
    Process(Closer),
    /// A desktop's browser keeps running; only the connection to it goes.
    Connection(DevTools, JoinSet<()>),
}

pub struct Browser {
    me: Weak<Browser>,
    root: Arc<Session>,
    /// Launched here, so it has no window of its own.
    pub(super) headless: bool,
    ending: Mutex<Option<Ending>>,
    contexts: Mutex<Vec<Arc<Context>>>,
    /// By target id.
    pages: Mutex<HashMap<String, Arc<Page>>>,
    opened: watch::Sender<usize>,
    disconnected: Mutex<Vec<Listener>>,
    /// `CDPSession`s of the callers are attached through a session of their own.
    callers: OnceCell<Arc<Session>>,
    downloads: Downloads,
}

pub struct Context {
    id: usize,
    me: Weak<Context>,
    /// `None` for the browser's default context, which a persistent profile uses.
    browser_context_id: Option<String>,
    browser: Arc<Browser>,
    /// `None` keeps the size the page has.
    pub(super) options: Option<ContextOptions>,
    closed: AtomicBool,
    listeners: Mutex<Vec<Listener>>,
}

/// Lets a paused target run. The headless shell binds no BadgeService for workers and kills the
/// renderer of one that sets a badge, so the stub goes in first.
pub(super) fn resume(session: &Session) {
    session.post("Runtime.evaluate", json!({ "expression": BADGE_STUB }));
    session.post("Runtime.runIfWaitingForDebugger", json!({}));
}

pub(super) fn auto_attach() -> Value {
    json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true })
}

impl Browser {
    /// `default_context`: the options of the default context, for a browser that uses it.
    async fn start(
        root: Arc<Session>,
        ending: Ending,
        default_context: Option<Option<ContextOptions>>,
    ) -> Result<Arc<Self>, Error> {
        let browser = Arc::new_cyclic(|me: &Weak<Self>| Self {
            me: me.clone(),
            root: Arc::clone(&root),
            headless: matches!(ending, Ending::Process(_)),
            ending: Mutex::new(Some(ending)),
            contexts: Mutex::default(),
            pages: Mutex::default(),
            opened: watch::Sender::new(0),
            disconnected: Mutex::default(),
            callers: OnceCell::new(),
            downloads: Downloads::default(),
        });
        let persistent = default_context.is_some();
        if let Some(options) = default_context {
            let context = Context::new(&browser, None, options);
            lock(&browser.contexts).push(context);
        }
        let following = Arc::downgrade(&browser);
        root.handle(move |method, params| {
            if let Some(browser) = following.upgrade() {
                browser.on_event(method, params);
            }
        });
        let started = async {
            // The connection can have ended before the handler above was there.
            if root.is_closed() {
                return Err(js_error(CLOSED));
            }
            if persistent && browser.headless {
                browser.accept_downloads(None).await?;
            }
            root.call("Target.setAutoAttach", auto_attach()).await?;
            if persistent {
                browser.initialized(browser.headless).await?;
            }
            Ok(())
        };
        let started = timeout(START_TIMEOUT, started).await.unwrap_or_else(|_| {
            Err(Error {
                name: "TimeoutError".to_owned(),
                message: format!("Timeout {}ms exceeded.", START_TIMEOUT.as_millis()),
            })
        });
        if let Err(error) = started {
            browser.end().await;
            return Err(error);
        }
        Ok(browser)
    }

    /// Waits for every open page, and first for one to open when `expects_page`.
    async fn initialized(&self, expects_page: bool) -> Result<(), Error> {
        if expects_page {
            let mut opened = self.opened.subscribe();
            let any = async move {
                let _ = opened.wait_for(|count| *count > 0).await;
            };
            tokio::select! {
                () = any => {}
                () = until_true(self.root.closed()) => return Err(js_error(CLOSED)),
            }
        }
        let pages: Vec<Arc<Page>> = lock(&self.pages).values().cloned().collect();
        for page in pages {
            // One that closed or crashed meanwhile is not the browser's failure.
            let _ = page.initialized().await;
        }
        Ok(())
    }

    async fn accept_downloads(&self, context: Option<&str>) -> Result<(), Error> {
        let mut params = json!({
            "behavior": "allowAndName",
            "downloadPath": self.downloads.folder()?,
            "eventsEnabled": true,
        });
        if let Some(context) = context {
            params["browserContextId"] = context.into();
        }
        self.root
            .call("Browser.setDownloadBehavior", params)
            .await?;
        Ok(())
    }

    fn on_event(&self, method: &str, params: &Value) {
        match method {
            "Target.attachedToTarget" => self.attached(params),
            "Target.detachedFromTarget" => {
                let session_id = params["sessionId"].as_str().unwrap_or_default();
                let closed = {
                    let mut pages = lock(&self.pages);
                    let target = pages
                        .iter()
                        .find(|(_, page)| page.session.id() == session_id)
                        .map(|(target, _)| target.clone());
                    target.and_then(|target| pages.remove(&target))
                };
                if let Some(page) = closed {
                    page.did_close();
                }
            }
            "Browser.downloadWillBegin" => self.download_begun(params),
            "Browser.downloadProgress" => {
                let id = params["guid"].as_str().unwrap_or_default();
                match params["state"].as_str() {
                    Some("completed") => self.downloads.ended(id, None),
                    Some("canceled") => self.downloads.ended(id, Some("canceled")),
                    _ => {}
                }
            }
            "close" => self.did_disconnect(),
            _ => {}
        }
    }

    fn download_begun(&self, params: &Value) {
        let text = |name: &str| params[name].as_str().unwrap_or_default();
        let pages: Vec<Arc<Page>> = lock(&self.pages).values().cloned().collect();
        let Some(page) = pages.iter().find(|page| page.has_frame(text("frameId"))) else {
            return;
        };
        let Some(origin) = page.origin_of_download() else {
            return;
        };
        let (id, url, name) = (text("guid"), text("url"), text("suggestedFilename"));
        if let Some(download) = self.downloads.begun(origin.context.id, id, url, name) {
            origin.offer_download(download);
        }
    }

    fn attached(&self, params: &Value) {
        let info = &params["targetInfo"];
        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let kind = info["type"].as_str().unwrap_or_default();
        let Some(session) = self.root.child(session_id) else {
            return;
        };
        if kind == "browser" {
            return;
        }
        let context = {
            let context_id = info["browserContextId"].as_str();
            let contexts = lock(&self.contexts);
            let own = contexts.iter().find(|context| {
                context.browser_context_id.is_some()
                    && context.browser_context_id.as_deref() == context_id
            });
            let default = || {
                contexts
                    .iter()
                    .find(|context| context.browser_context_id.is_none())
            };
            own.or_else(default).cloned()
        };
        let target_id = info["targetId"].as_str().unwrap_or_default().to_owned();
        match (kind, context) {
            ("page", Some(context)) => {
                let opener = info["openerId"].as_str().and_then(|opener| {
                    let pages = lock(&self.pages);
                    pages.get(opener).map(Arc::downgrade)
                });
                let page = Page::open(context, session, target_id.clone(), opener);
                lock(&self.pages).insert(target_id, page);
                self.opened.send_modify(|count| *count += 1);
            }
            ("service_worker", Some(_)) => resume(&session),
            _ => {
                resume(&session);
                self.root.post(
                    "Target.detachFromTarget",
                    json!({ "sessionId": session_id }),
                );
            }
        }
    }

    fn did_disconnect(&self) {
        let pages = std::mem::take(&mut *lock(&self.pages));
        for page in pages.into_values() {
            page.did_close();
        }
        let contexts = std::mem::take(&mut *lock(&self.contexts));
        for context in contexts {
            context.did_close();
        }
        // Ends the process, or removes what a crashed one left.
        drop(lock(&self.ending).take());
        self.downloads.close();
        let listeners = std::mem::take(&mut *lock(&self.disconnected));
        for listener in listeners {
            listener();
        }
    }

    /// Returns when the process has ended, also to a caller that did not start the end.
    async fn end(&self) {
        let ending = lock(&self.ending).take();
        match ending {
            Some(Ending::Process(closer)) => closer.close().await,
            Some(Ending::Connection(devtools, tasks)) => {
                drop(tasks);
                devtools.disconnect(HtmlRenderBrowserError::new("the connection was closed"));
            }
            None => {}
        }
        until_true(self.root.closed()).await;
        self.did_disconnect();
    }

    pub(super) fn page(&self, target_id: &str) -> Option<Arc<Page>> {
        lock(&self.pages).get(target_id).cloned()
    }

    pub(super) async fn close_target(&self, target_id: &str) {
        let params = json!({ "targetId": target_id });
        let _ = self.root.call("Target.closeTarget", params).await;
    }

    async fn attach(&self, target_id: String) -> Result<Arc<Session>, Error> {
        let callers = self
            .callers
            .get_or_try_init(|| async {
                let answer = self
                    .root
                    .call("Target.attachToBrowserTarget", json!({}))
                    .await?;
                self.session_of(&answer)
            })
            .await?;
        let params = json!({ "targetId": target_id, "flatten": true });
        let answer = callers.call("Target.attachToTarget", params).await?;
        self.session_of(&answer)
    }

    fn session_of(&self, answer: &Value) -> Result<Arc<Session>, Error> {
        let session_id = answer["sessionId"].as_str().unwrap_or_default();
        self.root.child(session_id).ok_or_else(|| js_error(CLOSED))
    }
}

impl EngineBrowser for Browser {
    type Context = Context;

    fn new_context(
        &self,
        options: ContextOptions,
    ) -> BoxFuture<'static, Result<Arc<Context>, Error>> {
        let browser = self.me.upgrade();
        async move {
            let browser = browser.ok_or_else(|| js_error(CLOSED))?;
            let params = json!({ "disposeOnDetach": true });
            let created = browser
                .root
                .call("Target.createBrowserContext", params)
                .await?;
            let id = created["browserContextId"].as_str().unwrap_or_default();
            browser.accept_downloads(Some(id)).await?;
            let context = Context::new(&browser, Some(id.to_owned()), Some(options));
            let open = {
                let mut contexts = lock(&browser.contexts);
                let open = !browser.root.is_closed();
                if open {
                    contexts.push(Arc::clone(&context));
                }
                open
            };
            if open {
                Ok(context)
            } else {
                Err(js_error(CLOSED))
            }
        }
        .map(|created| created.map_err(|error| prefixed("browser.newContext", error)))
        .boxed()
    }

    fn contexts(&self) -> Vec<Arc<Context>> {
        lock(&self.contexts).clone()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        let browser = self.me.upgrade();
        async move {
            if let Some(browser) = browser {
                browser.end().await;
            }
        }
        .boxed()
    }

    fn on_disconnected(&self, listener: Listener) {
        {
            let mut listeners = lock(&self.disconnected);
            if !self.root.is_closed() {
                listeners.push(listener);
                return;
            }
        }
        listener();
    }
}

impl Context {
    fn new(
        browser: &Arc<Browser>,
        browser_context_id: Option<String>,
        options: Option<ContextOptions>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            id: next_id(),
            me: me.clone(),
            browser_context_id,
            browser: Arc::clone(browser),
            options,
            closed: AtomicBool::new(false),
            listeners: Mutex::default(),
        })
    }

    pub(super) fn browser(&self) -> &Arc<Browser> {
        &self.browser
    }

    fn open_pages(&self) -> Vec<Arc<Page>> {
        let pages = lock(&self.browser.pages);
        let own = pages.values().filter(|page| page.context.id == self.id);
        let mut own: Vec<Arc<Page>> = own.cloned().collect();
        own.sort_unstable_by_key(|page| page.id);
        own
    }

    fn did_close(&self) {
        self.browser.downloads.stop(Some(self.id));
        let listeners = {
            let mut listeners = lock(&self.listeners);
            if self.closed.swap(true, Ordering::SeqCst) {
                return;
            }
            std::mem::take(&mut *listeners)
        };
        for listener in listeners {
            listener();
        }
    }

    async fn open_page(&self) -> Result<Arc<Page>, Error> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(js_error(CLOSED));
        }
        let mut params = json!({ "url": "about:blank" });
        if let Some(id) = &self.browser_context_id {
            params["browserContextId"] = id.as_str().into();
        }
        let created = self
            .browser
            .root
            .call("Target.createTarget", params)
            .await?;
        let target_id = created["targetId"].as_str().unwrap_or_default();
        // Chrome attaches to a target before it answers for it.
        let page = self.browser.page(target_id);
        let page = page.ok_or_else(|| js_error(CLOSED))?;
        page.initialized().await?;
        Ok(page)
    }

    async fn end(&self) -> Result<(), Error> {
        let Some(id) = &self.browser_context_id else {
            self.browser.end().await;
            return Ok(());
        };
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let params = json!({ "browserContextId": id });
        let disposed = self
            .browser
            .root
            .call("Target.disposeBrowserContext", params)
            .await;
        if let Err(error) = disposed
            && !self.closed.load(Ordering::SeqCst)
        {
            return Err(error.into());
        }
        lock(&self.browser.contexts).retain(|context| context.id != self.id);
        for page in self.open_pages() {
            lock(&self.browser.pages).remove(&page.target_id);
            page.did_close();
        }
        self.did_close();
        Ok(())
    }

    fn with<T: Send + 'static, Work>(
        &self,
        api: &'static str,
        work: impl FnOnce(Arc<Self>) -> Work,
    ) -> BoxFuture<'static, Result<T, Error>>
    where
        Work: Future<Output = Result<T, Error>> + Send + 'static,
    {
        let Some(context) = self.me.upgrade() else {
            return async move { Err(prefixed(api, js_error(CLOSED))) }.boxed();
        };
        started(work(context).map(move |done| done.map_err(|error| prefixed(api, error))))
    }
}

impl EngineContext for Context {
    type Page = Page;

    fn key(&self) -> String {
        self.id.to_string()
    }

    fn pages(&self) -> Vec<Arc<Page>> {
        self.open_pages()
    }

    fn new_page(&self) -> BoxFuture<'static, Result<Arc<Page>, Error>> {
        self.with("browserContext.newPage", |context| async move {
            context.open_page().await
        })
    }

    fn close(&self) -> BoxFuture<'static, Result<(), Error>> {
        self.with("browserContext.close", |context| async move {
            context.end().await
        })
    }

    fn on_close(&self, listener: Listener) {
        {
            let mut listeners = lock(&self.listeners);
            if !self.closed.load(Ordering::SeqCst) {
                listeners.push(listener);
                return;
            }
        }
        listener();
    }
}

fn protocol_permission(permission: &str) -> Result<&'static [&'static str], Error> {
    Ok(match permission {
        "geolocation" => &["geolocation"],
        "midi" => &["midi"],
        "notifications" => &["notifications"],
        "camera" => &["videoCapture"],
        "microphone" => &["audioCapture"],
        "background-sync" => &["backgroundSync"],
        "ambient-light-sensor" | "accelerometer" | "gyroscope" | "magnetometer" => &["sensors"],
        "clipboard-read" => &["clipboardReadWrite"],
        "clipboard-write" => &["clipboardSanitizedWrite"],
        "payment-handler" => &["paymentHandler"],
        "midi-sysex" => &["midiSysex"],
        "storage-access" => &["storageAccess"],
        "local-fonts" => &["localFonts"],
        "local-network-access" => &["localNetworkAccess", "localNetwork", "loopbackNetwork"],
        "screen-wake-lock" => &["wakeLockScreen"],
        _ => return Err(js_error(format!("Unknown permission: {permission}"))),
    })
}

impl BrowserContext for Context {
    fn id(&self) -> usize {
        self.id
    }

    fn key(&self) -> String {
        EngineContext::key(self)
    }

    fn new_page(&self) -> BoxFuture<'static, Result<Arc<dyn BrowserPage>, Error>> {
        EngineContext::new_page(self)
            .map(|page| page.map(|page| page as Arc<dyn BrowserPage>))
            .boxed()
    }

    fn new_cdp_session(
        &self,
        page: &dyn BrowserPage,
    ) -> BoxFuture<'static, Result<Arc<dyn BrowserCdpSession>, Error>> {
        let page_id = page.page_id();
        self.with("browserContext.newCDPSession", move |context| async move {
            let mut pages = context.open_pages().into_iter();
            let page = pages.find(|page| page.id == page_id);
            let page = page.ok_or_else(|| js_error(CLOSED))?;
            let session = context.browser.attach(page.target_id.clone()).await?;
            Ok(session as Arc<dyn BrowserCdpSession>)
        })
    }

    fn new_frame_cdp_session(
        &self,
        frame: &dyn Frame,
    ) -> BoxFuture<'static, Result<Arc<dyn BrowserCdpSession>, Error>> {
        let frame_id = frame.id();
        self.with("browserContext.newCDPSession", move |context| async move {
            let pages = context.open_pages();
            let target = pages.iter().find_map(|page| page.frame_target(frame_id));
            let target = target.ok_or_else(|| {
                js_error(
                    "This frame does not have a separate CDP session, it is a part of the parent frame's session",
                )
            })?;
            let session = context.browser.attach(target).await?;
            Ok(session as Arc<dyn BrowserCdpSession>)
        })
    }

    fn grant_permissions(&self, permissions: &[&str]) -> BoxFuture<'static, Result<(), Error>> {
        let protocol: Result<Vec<&'static [&'static str]>, Error> = permissions
            .iter()
            .map(|permission| protocol_permission(permission))
            .collect();
        self.with("browserContext.grantPermissions", |context| async move {
            let mut params = json!({ "permissions": protocol?.concat() });
            if let Some(id) = &context.browser_context_id {
                params["browserContextId"] = id.as_str().into();
            }
            context
                .browser
                .root
                .call("Browser.grantPermissions", params)
                .await?;
            Ok(())
        })
    }

    fn close(&self) -> BoxFuture<'static, Result<(), Error>> {
        EngineContext::close(self)
    }
}

impl EnginePage for Page {
    fn close(&self) -> BoxFuture<'static, Result<(), Error>> {
        BrowserPage::close(self, false)
    }

    fn on_close(&self, listener: Listener) {
        self.when_closed(listener);
    }
}

impl Engine for Chrome {
    type Browser = Browser;

    fn launch(&self, options: LaunchOptions) -> BoxFuture<'static, Result<Arc<Browser>, Error>> {
        async move {
            let launched = launch(options, None).await?;
            Browser::start(launched.root, Ending::Process(launched.closer), None).await
        }
        .map(|launched| launched.map_err(|error| prefixed("browserType.launch", error)))
        .boxed()
    }

    fn launch_persistent_context(
        &self,
        directory: String,
        options: LaunchOptions,
        context: ContextOptions,
    ) -> BoxFuture<'static, Result<Arc<Context>, Error>> {
        async move {
            let launched = launch(options, Some(directory)).await?;
            let ending = Ending::Process(launched.closer);
            let browser = Browser::start(launched.root, ending, Some(Some(context))).await?;
            let default = browser.contexts().into_iter().next();
            default.ok_or_else(|| js_error(CLOSED))
        }
        .map(|launched| {
            launched.map_err(|error| prefixed("browserType.launchPersistentContext", error))
        })
        .boxed()
    }

    fn connect_over_cdp(
        &self,
        endpoint: String,
    ) -> BoxFuture<'static, Result<Arc<Browser>, Error>> {
        async move {
            let connected = async {
                let (devtools, tasks) = connect(&endpoint).await?;
                let root = Session::root(devtools.clone());
                Browser::start(root, Ending::Connection(devtools, tasks), Some(None)).await
            };
            timeout(CONNECT_TIMEOUT, connected)
                .await
                .unwrap_or_else(|_| {
                    Err(Error {
                        name: "TimeoutError".to_owned(),
                        message: format!("Timeout {}ms exceeded.", CONNECT_TIMEOUT.as_millis()),
                    })
                })
        }
        .map(|connected| connected.map_err(|error| prefixed("browserType.connectOverCDP", error)))
        .boxed()
    }
}

/// Carries a WebSocket's messages over the client's byte streams, which end each with a NUL.
async fn connect(endpoint: &str) -> Result<(DevTools, JoinSet<()>), Error> {
    let config = WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None);
    let (socket, _) = tokio_tungstenite::connect_async_with_config(endpoint, Some(config), true)
        .await
        .map_err(|error| js_error(format!("WebSocket error: {endpoint} {error}")))?;
    let (mut outgoing, mut incoming) = socket.split();
    let (from_browser, mut received) = tokio::io::duplex(1 << 16);
    let (to_browser, commands) = tokio::io::duplex(1 << 16);
    let ended = async { HtmlRenderBrowserError::new("the connection was closed") };
    let (devtools, mut tasks) = devtools::connect(from_browser, to_browser, ended);
    tasks.spawn(async move {
        while let Some(Ok(message)) = incoming.next().await {
            let Message::Text(text) = message else {
                continue;
            };
            let written = async {
                received.write_all(text.as_bytes()).await?;
                received.write_all(&[0]).await
            };
            if written.await.is_err() {
                return;
            }
        }
    });
    tasks.spawn(async move {
        let mut commands = BufReader::new(commands);
        let mut command = Vec::new();
        while let Ok(1..) = commands.read_until(0, &mut command).await {
            command.pop();
            let text = String::from_utf8_lossy(&command).into_owned();
            command.clear();
            if outgoing.send(Message::text(text)).await.is_err() {
                return;
            }
        }
    });
    Ok((devtools, tasks))
}

impl BrowserContexts for ServerBrowserContexts<Chrome> {
    fn context_for(
        &self,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> BoxFuture<'static, Result<Arc<dyn BrowserContext>, SharedError>> {
        Self::context_for(self, profile_id, isolation_key)
            .map(|context| context.map(|context| context as Arc<dyn BrowserContext>))
            .boxed()
    }

    fn scratch_page(&self) -> BoxFuture<'static, Result<Arc<dyn BrowserPage>, SharedError>> {
        Self::scratch_page(self)
            .map(|page| page.map(|page| page as Arc<dyn BrowserPage>))
            .boxed()
    }

    fn connect_desktop_page(
        &self,
        endpoint: &str,
    ) -> BoxFuture<'static, Result<DesktopPage, SharedError>> {
        Self::connect_desktop_page(self, endpoint)
            .map(|connected| {
                connected.map(|(browser, page)| DesktopPage {
                    page,
                    close_browser: Arc::new(move || browser.close()),
                })
            })
            .boxed()
    }

    fn clear_profile(&self, profile_id: &str) -> BoxFuture<'static, Result<(), SharedError>> {
        Self::clear_profile(self, profile_id)
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        Self::close(self)
    }
}
