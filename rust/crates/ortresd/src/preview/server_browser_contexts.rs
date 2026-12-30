#![allow(dead_code)]

//! Port of `apps/server/src/preview/ServerBrowserContexts.ts`. `playwright-core` is behind
//! [`Engine`]; `preview::devtools_browser` is the real one.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::preview::preview_browser_host::sandbox_disabled;
use crate::preview::server_browser::SharedError;
use crate::preview::server_browser_page::Error;

type ExecutableFinder =
    Arc<dyn Fn() -> BoxFuture<'static, Result<String, SharedError>> + Send + Sync>;
type Launcher = Arc<
    dyn Fn(String) -> BoxFuture<'static, Result<Option<MovedExecutable>, String>> + Send + Sync,
>;
/// `None` when the cause says all there is.
type Diagnoser =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, Option<SharedError>> + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `BADGE_STUB` (line 17): the in-page badge stub injected ahead of worker resume.
pub const BADGE_STUB: &str = r#"if (typeof WorkerNavigator === "function") for (const name of ["setAppBadge", "clearAppBadge"]) WorkerNavigator.prototype[name] = () => Promise.resolve();"#;

/// `Options` (lines 54–71).
pub struct ServerBrowserContextsOptions {
    pub profiles_dir: String,
    pub executable: ExecutableFinder,
    pub launcher: Option<Launcher>,
    pub diagnose: Option<Diagnoser>,
    pub env: Option<HashMap<String, String>>,
    /// Names Chrome in the browser's own user agent, which is all a service worker ever sends.
    pub chrome: ChromeIdentityInput,
    /// Closes the shared browser once it has held no context for this long.
    pub idle_browser_ms: Option<u64>,
    pub on_context_close: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

#[derive(Clone)]
pub struct MovedExecutable {
    pub path: String,
    pub release: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChromeIdentityInput {
    pub version: String,
    pub platform: String,
}

pub const UA_PLATFORMS: [(&str, &str); 3] = [
    ("darwin", "macOS"),
    ("linux", "Linux"),
    ("win32", "Windows"),
];

// Chrome froze its user agent apart from the major version.
pub const UA_SYSTEMS: [(&str, &str); 3] = [
    ("darwin", "Macintosh; Intel Mac OS X 10_15_7"),
    ("linux", "X11; Linux x86_64"),
    ("win32", "Windows NT 10.0; Win64; x64"),
];

pub fn chrome_token(major: &str) -> String {
    format!("Chrome/{major}.0.0.0")
}

/// `chromeUserAgent` (lines 88–94).
pub fn chrome_user_agent(chrome: &ChromeIdentityInput) -> Option<String> {
    let major: String = chrome
        .version
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    let system = UA_SYSTEMS
        .iter()
        .find(|(platform, _)| *platform == chrome.platform)
        .map(|(_, system)| *system);
    match (major.is_empty(), system) {
        (false, Some(system)) => Some(format!(
            "Mozilla/5.0 ({system}) AppleWebKit/537.36 (KHTML, like Gecko) {} Safari/537.36",
            chrome_token(&major)
        )),
        _ => None,
    }
}

/// `chromeIdentity` (lines 97–125): UA + Sec-CH-UA metadata for a Chrome browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChromeIdentity {
    #[serde(rename = "userAgent")]
    pub user_agent: String,
    #[serde(rename = "userAgentMetadata")]
    pub user_agent_metadata: UserAgentMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAgentMetadata {
    pub brands: Vec<BrandVersion>,
    #[serde(rename = "fullVersionList")]
    pub full_version_list: Vec<BrandVersion>,
    pub platform: String,
    #[serde(rename = "platformVersion")]
    pub platform_version: String,
    pub architecture: String,
    pub bitness: String,
    pub model: String,
    pub mobile: bool,
    pub wow64: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrandVersion {
    pub brand: String,
    pub version: String,
}

pub fn chrome_identity(
    product: &str,
    user_agent: &str,
    host_platform: &str,
    host_arch: &str,
    host_release: &str,
) -> Option<ChromeIdentity> {
    // /^(?:Headless)?Chrome\/((\d+)[\d.]*)/ — product is the Browser.getVersion product string.
    let (full_version, major) = parse_chrome_product(product)?;
    let brands = |names: &dyn Fn(&str) -> String| -> Vec<BrandVersion> {
        vec![
            BrandVersion {
                brand: "Chromium".to_string(),
                version: names(&major),
            },
            BrandVersion {
                brand: "Google Chrome".to_string(),
                version: names(&major),
            },
            BrandVersion {
                brand: "Not A(Brand".to_string(),
                version: names("99"),
            },
        ]
    };
    let user_agent = regex_replace_headless_chrome(user_agent, &chrome_token(&major));
    Some(ChromeIdentity {
        user_agent,
        user_agent_metadata: UserAgentMetadata {
            brands: brands(&|value| value.to_string()),
            full_version_list: brands(&|value| {
                if value == major {
                    full_version.clone()
                } else {
                    format!("{value}.0.0.0")
                }
            }),
            platform: UA_PLATFORMS
                .iter()
                .find(|(platform, _)| *platform == host_platform)
                .map(|(_, name)| (*name).to_string())
                .unwrap_or_else(|| "Unknown".to_string()),
            platform_version: if host_platform == "linux" {
                host_release.to_string()
            } else {
                String::new()
            },
            architecture: if host_arch.starts_with("arm") {
                "arm".to_string()
            } else {
                "x86".to_string()
            },
            bitness: if host_arch.ends_with("64") {
                "64".to_string()
            } else {
                "32".to_string()
            },
            model: String::new(),
            mobile: false,
            wow64: false,
        },
    })
}

fn parse_chrome_product(product: &str) -> Option<(String, String)> {
    let rest = product
        .strip_prefix("HeadlessChrome/")
        .or_else(|| product.strip_prefix("Chrome/"))?;
    let major: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if major.is_empty() {
        return None;
    }
    let full: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if full.is_empty() {
        return None;
    }
    Some((full, major))
}

fn regex_replace_headless_chrome(user_agent: &str, replacement: &str) -> String {
    // /HeadlessChrome\/[\d.]+/g
    let mut out = String::new();
    let mut rest = user_agent;
    while let Some(start) = rest.find("HeadlessChrome/") {
        out.push_str(&rest[..start]);
        out.push_str(replacement);
        let after = &rest[start + "HeadlessChrome/".len()..];
        let digits: usize = after
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .map(|c| c.len_utf8())
            .sum();
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// `presentAsChrome`: `send` is the page's `CDPSession.send`.
pub async fn present_as_chrome<Sent>(
    send: impl Fn(&'static str, Value) -> Sent,
    host_platform: &str,
    host_arch: &str,
    host_release: &str,
) -> Result<(), String>
where
    Sent: Future<Output = Result<Value, String>>,
{
    let browser = send("Browser.getVersion", serde_json::json!({})).await?;
    let text = |name: &str| browser[name].as_str().unwrap_or_default();
    let identity = chrome_identity(
        text("product"),
        text("userAgent"),
        host_platform,
        host_arch,
        host_release,
    );
    if let Some(identity) = identity {
        let identity = serde_json::to_value(&identity).unwrap_or(Value::Null);
        send("Emulation.setUserAgentOverride", identity).await?;
    }
    Ok(())
}

type Closed = Box<dyn Fn() + Send + Sync>;
type Answer<T> = BoxFuture<'static, Result<T, Error>>;

/// `playwright.chromium`.
pub trait Engine: Send + Sync + 'static {
    type Browser: EngineBrowser;

    fn launch(&self, options: LaunchOptions) -> Answer<Arc<Self::Browser>>;
    /// The browser ends with the context.
    fn launch_persistent_context(
        &self,
        directory: String,
        options: LaunchOptions,
        context: ContextOptions,
    ) -> Answer<Arc<<Self::Browser as EngineBrowser>::Context>>;
    fn connect_over_cdp(&self, endpoint: String) -> Answer<Arc<Self::Browser>>;
}

type ContextOf<E> = <<E as Engine>::Browser as EngineBrowser>::Context;
type PageOf<E> = <ContextOf<E> as EngineContext>::Page;

/// `Browser`. A listener added after the end is called at once, as for the traits below.
pub trait EngineBrowser: Send + Sync + 'static {
    type Context: EngineContext;

    fn new_context(&self, options: ContextOptions) -> Answer<Arc<Self::Context>>;
    fn contexts(&self) -> Vec<Arc<Self::Context>>;
    /// Ends when the process has.
    fn close(&self) -> BoxFuture<'static, ()>;
    fn on_disconnected(&self, listener: Closed);
}

/// `BrowserContext`.
pub trait EngineContext: Send + Sync + 'static {
    type Page: EnginePage;

    /// Never reused by a later context.
    fn key(&self) -> String;
    fn pages(&self) -> Vec<Arc<Self::Page>>;
    fn new_page(&self) -> Answer<Arc<Self::Page>>;
    fn close(&self) -> Answer<()>;
    fn on_close(&self, listener: Closed);
}

/// `Page`.
pub trait EnginePage: Send + Sync + 'static {
    fn close(&self) -> Answer<()>;
    fn on_close(&self, listener: Closed);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOptions {
    pub executable_path: String,
    pub args: Vec<String>,
    pub chromium_sandbox: bool,
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextOptions {
    pub viewport: (u32, u32),
    pub device_scale_factor: f64,
}

impl Default for ContextOptions {
    fn default() -> Self {
        Self {
            viewport: (1280, 720),
            device_scale_factor: 1.0,
        }
    }
}

const SESSION_CONTEXT: ContextOptions = ContextOptions {
    viewport: (1280, 800),
    device_scale_factor: 2.0,
};

pub const INCOGNITO_BROWSER_PROFILE_ID: &str = "incognito";

const CLOSED_MESSAGE: &str = "The preview browser is closed.";

fn js_error(message: impl Into<String>) -> SharedError {
    Arc::new(Error {
        name: "Error".to_owned(),
        message: message.into(),
    })
}

fn shared(error: Error) -> SharedError {
    Arc::new(error)
}

/// A promise: its work runs whether or not anyone awaits it.
type Promise<T> = Shared<BoxFuture<'static, Result<T, SharedError>>>;

fn promise<T: Clone + Send + Sync + 'static>(
    work: impl Future<Output = Result<T, SharedError>> + Send + 'static,
) -> Promise<T> {
    let work = tokio::spawn(work);
    async move {
        work.await
            .unwrap_or_else(|error| Err(js_error(error.to_string())))
    }
    .boxed()
    .shared()
}

/// A promise in a map. `id` tells it from a later one under the same key.
struct Pending<T> {
    id: u64,
    promise: Promise<T>,
}

struct State<E: Engine> {
    next_id: u64,
    contexts: IndexMap<String, Pending<Arc<ContextOf<E>>>>,
    clearing: HashMap<String, Promise<()>>,
    browser: Option<Pending<Arc<E::Browser>>>,
    closing: Option<Shared<BoxFuture<'static, ()>>>,
    idle_timer: Option<tokio::task::AbortHandle>,
    pending_shared_contexts: usize,
}

struct Inner<E: Engine> {
    options: ServerBrowserContextsOptions,
    engine: Arc<E>,
    state: Mutex<State<E>>,
}

/// `ServerBrowserContexts`. Its methods need a runtime.
pub struct ServerBrowserContexts<E: Engine> {
    inner: Arc<Inner<E>>,
}

fn context_key(profile_id: &str, isolation_key: Option<&str>) -> String {
    serde_json::json!([profile_id, isolation_key]).to_string()
}

impl<E: Engine> State<E> {
    fn stop_idle_timer(&mut self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.abort();
        }
    }

    fn forget_context(&mut self, key: &str, id: u64) {
        if self.contexts.get(key).is_some_and(|kept| kept.id == id) {
            self.contexts.shift_remove(key);
        }
    }

    fn forget_browser(&mut self, id: u64) {
        if self.browser.as_ref().is_some_and(|kept| kept.id == id) {
            self.browser = None;
        }
    }

    fn take_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

impl<E: Engine> Inner<E> {
    async fn launch_options(&self) -> Result<LaunchOptions, SharedError> {
        let executable_path = (self.options.executable)().await?;
        let env = self.options.env.clone();
        let env = env.unwrap_or_else(|| {
            std::env::vars_os()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect()
        });
        let mut args = vec![
            "--disable-gpu".to_owned(),
            "--force-device-scale-factor=2".to_owned(),
            "--disable-blink-features=AutomationControlled".to_owned(),
        ];
        // A page's override never reaches its workers, so the browser itself must name Chrome.
        if let Some(user_agent) = chrome_user_agent(&self.options.chrome) {
            args.push(format!("--user-agent={user_agent}"));
        }
        Ok(LaunchOptions {
            executable_path,
            args,
            // Only an explicit operator opt-out disables sandboxing. Launch errors never do.
            chromium_sandbox: !sandbox_disabled(&env),
            env,
        })
    }

    async fn launch<A>(
        &self,
        options: LaunchOptions,
        start: impl FnOnce(LaunchOptions) -> Answer<A>,
    ) -> Result<A, SharedError> {
        let executable = options.executable_path.clone();
        let mut release = None;
        let launched = async {
            let moved = match &self.options.launcher {
                Some(launcher) => launcher(executable.clone()).await.map_err(js_error)?,
                None => None,
            };
            let executable_path = match moved {
                Some(moved) => {
                    release = Some(moved.release);
                    moved.path
                }
                None => executable.clone(),
            };
            let options = LaunchOptions {
                executable_path,
                ..options
            };
            start(options).await.map_err(shared)
        }
        .await;
        let launched = match (launched, &self.options.diagnose) {
            (Err(cause), Some(diagnose)) => {
                let diagnosed = diagnose(executable, cause.to_string()).await;
                Err(diagnosed.unwrap_or(cause))
            }
            (launched, _) => launched,
        };
        if let Some(release) = release {
            release().await;
        }
        launched
    }

    /// `sharedBrowser`: the promise and its id.
    fn shared_browser(self: &Arc<Self>) -> (u64, Promise<Arc<E::Browser>>) {
        let mut state = lock(&self.state);
        if let Some(browser) = &state.browser {
            return (browser.id, browser.promise.clone());
        }
        let id = state.take_id();
        let inner = Arc::clone(self);
        let promise = promise(async move {
            let launched = async {
                let options = inner.launch_options().await?;
                inner
                    .launch(options, |options| inner.engine.launch(options))
                    .await
            }
            .await;
            match &launched {
                Ok(browser) => {
                    let weak = Arc::downgrade(&inner);
                    browser.on_disconnected(Box::new(move || {
                        if let Some(inner) = weak.upgrade() {
                            lock(&inner.state).forget_browser(id);
                        }
                    }));
                }
                Err(_) => lock(&inner.state).forget_browser(id),
            }
            launched
        });
        state.browser = Some(Pending {
            id,
            promise: promise.clone(),
        });
        (id, promise)
    }

    /// `sharedContext`. Runs to its end once started, so the count of pending contexts is right.
    fn shared_context(self: &Arc<Self>, options: ContextOptions) -> Promise<Arc<ContextOf<E>>> {
        {
            let mut state = lock(&self.state);
            state.stop_idle_timer();
            state.pending_shared_contexts += 1;
        }
        let (id, browser) = self.shared_browser();
        let inner = Arc::clone(self);
        promise(async move {
            let created: Result<_, SharedError> = async {
                let browser = browser.await?;
                let context = browser.new_context(options).await.map_err(shared)?;
                let weak = Arc::downgrade(&inner);
                context.on_close(Box::new(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.retire_when_idle(id);
                    }
                }));
                Ok(context)
            }
            .await;
            lock(&inner.state).pending_shared_contexts -= 1;
            inner.retire_when_idle(id);
            created
        })
    }

    fn retire_when_idle(self: &Arc<Self>, browser_id: u64) {
        let Some(delay) = self.options.idle_browser_ms else {
            return;
        };
        let mut state = lock(&self.state);
        if state.closing.is_some() || state.pending_shared_contexts > 0 {
            return;
        }
        state.stop_idle_timer();
        let inner = Arc::downgrade(self);
        // The close must not end with the timer, which a later context stops.
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if let Some(inner) = inner.upgrade() {
                tokio::spawn(async move { inner.retire(browser_id).await });
            }
        });
        state.idle_timer = Some(timer.abort_handle());
    }

    async fn retire(self: Arc<Self>, browser_id: u64) {
        let current = |state: &State<E>| {
            let browser = state.browser.as_ref();
            browser
                .filter(|browser| browser.id == browser_id && state.pending_shared_contexts == 0)
                .map(|browser| browser.promise.clone())
        };
        let Some(launched) = current(&lock(&self.state)) else {
            return;
        };
        let Ok(browser) = launched.await else {
            return;
        };
        {
            let mut state = lock(&self.state);
            if current(&state).is_none() || !browser.contexts().is_empty() {
                return;
            }
            // Cleared first, so a request during the close launches a fresh browser.
            state.browser = None;
        }
        browser.close().await;
    }

    fn is_closing(&self) -> bool {
        lock(&self.state).closing.is_some()
    }

    fn context_for(
        self: &Arc<Self>,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> Promise<Arc<ContextOf<E>>> {
        let mut state = lock(&self.state);
        if state.closing.is_some() {
            return async { Err(js_error(CLOSED_MESSAGE)) }.boxed().shared();
        }
        let key = context_key(profile_id, isolation_key);
        if let Some(cached) = state.contexts.get(&key) {
            return cached.promise.clone();
        }
        let id = state.take_id();
        let cleared = state.clearing.get(&key).cloned();
        let (inner, pending_key) = (Arc::clone(self), key.clone());
        let isolated = isolation_key.is_some() || profile_id == INCOGNITO_BROWSER_PROFILE_ID;
        let directory = (!isolated).then(|| self.profile_directory(profile_id));
        let promise = promise(async move {
            if let Some(cleared) = cleared {
                let _ = cleared.await;
            }
            let opened = inner.open_context(directory, &pending_key, id).await;
            if opened.is_err() {
                lock(&inner.state).forget_context(&pending_key, id);
            }
            opened
        });
        state.contexts.insert(
            key,
            Pending {
                id,
                promise: promise.clone(),
            },
        );
        promise
    }

    /// `createContext` and what `contextFor` does with its answer.
    async fn open_context(
        self: &Arc<Self>,
        directory: Option<String>,
        key: &str,
        id: u64,
    ) -> Result<Arc<ContextOf<E>>, SharedError> {
        let context = match directory {
            None => self.shared_context(SESSION_CONTEXT).await?,
            Some(directory) => {
                make_directory(directory.clone()).await?;
                let options = self.launch_options().await?;
                let launch = |options| {
                    self.engine
                        .launch_persistent_context(directory, options, SESSION_CONTEXT)
                };
                self.launch(options, launch).await?
            }
        };
        let (weak, closed_key) = (Arc::downgrade(self), key.to_owned());
        let context_id = context.key();
        context.on_close(Box::new(move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            lock(&inner.state).forget_context(&closed_key, id);
            if let Some(on_context_close) = &inner.options.on_context_close {
                on_context_close(context_id.clone());
            }
        }));
        for page in context.pages() {
            let _ = page.close().await;
        }
        if self.is_closing() {
            let _ = context.close().await;
            return Err(js_error(CLOSED_MESSAGE));
        }
        Ok(context)
    }

    fn profile_directory(&self, profile_id: &str) -> String {
        let encoded = encode_uri_component(profile_id);
        let segment = if profile_id == "." || profile_id == ".." {
            encoded.replace('.', "%2E")
        } else {
            encoded
        };
        let directory = std::path::Path::new(&self.options.profiles_dir).join(segment);
        directory.to_string_lossy().into_owned()
    }

    async fn scratch_page(self: Arc<Self>) -> Result<Arc<PageOf<E>>, SharedError> {
        if self.is_closing() {
            return Err(js_error(CLOSED_MESSAGE));
        }
        let context = self.shared_context(ContextOptions::default()).await?;
        match context.new_page().await {
            Ok(page) => {
                let runtime = tokio::runtime::Handle::current();
                page.on_close(Box::new(move || {
                    drop(runtime.spawn(context.close()));
                }));
                Ok(page)
            }
            Err(cause) => {
                let _ = context.close().await;
                Err(shared(cause))
            }
        }
    }

    async fn connect_desktop_page(
        self: Arc<Self>,
        endpoint: String,
    ) -> Result<(Arc<E::Browser>, Arc<PageOf<E>>), SharedError> {
        let browser = self
            .engine
            .connect_over_cdp(endpoint)
            .await
            .map_err(shared)?;
        let contexts = browser.contexts();
        let page = contexts.iter().flat_map(|context| context.pages()).next();
        let Some(page) = page else {
            browser.close().await;
            return Err(js_error("The desktop tab has no page."));
        };
        Ok((browser, page))
    }

    fn clear_profile(self: &Arc<Self>, profile_id: &str) -> Promise<()> {
        if profile_id == INCOGNITO_BROWSER_PROFILE_ID {
            return async { Ok(()) }.boxed().shared();
        }
        let key = context_key(profile_id, None);
        let mut state = lock(&self.state);
        if let Some(existing) = state.clearing.get(&key) {
            return existing.clone();
        }
        let pending = state.contexts.shift_remove(&key);
        let directory = self.profile_directory(profile_id);
        let (inner, cleared_key) = (Arc::clone(self), key.clone());
        let clearing = promise(async move {
            let cleared = async {
                if let Some(pending) = pending
                    && let Ok(context) = pending.promise.await
                {
                    context.close().await.map_err(shared)?;
                }
                remove_directory(directory).await
            }
            .await;
            lock(&inner.state).clearing.remove(&cleared_key);
            cleared
        });
        state.clearing.insert(key, clearing.clone());
        clearing
    }

    fn close(self: &Arc<Self>) -> Shared<BoxFuture<'static, ()>> {
        let mut state = lock(&self.state);
        if let Some(closing) = &state.closing {
            return closing.clone();
        }
        state.stop_idle_timer();
        let contexts: Vec<_> = state
            .contexts
            .values()
            .map(|pending| pending.promise.clone())
            .collect();
        let inner = Arc::clone(self);
        let disposed = tokio::spawn(async move {
            futures::future::join_all(contexts.into_iter().map(|pending| async move {
                if let Ok(context) = pending.await {
                    let _ = context.close().await;
                }
            }))
            .await;
            let browser = lock(&inner.state)
                .browser
                .as_ref()
                .map(|browser| browser.promise.clone());
            if let Some(browser) = browser
                && let Ok(browser) = browser.await
            {
                browser.close().await;
            }
            lock(&inner.state).contexts.clear();
        });
        let closing = async move {
            let _ = disposed.await;
        }
        .boxed()
        .shared();
        state.closing = Some(closing.clone());
        closing
    }
}

impl<E: Engine> ServerBrowserContexts<E> {
    pub fn new(options: ServerBrowserContextsOptions, engine: Arc<E>) -> Self {
        Self {
            inner: Arc::new(Inner {
                options,
                engine,
                state: Mutex::new(State {
                    next_id: 0,
                    contexts: IndexMap::new(),
                    clearing: HashMap::new(),
                    browser: None,
                    closing: None,
                    idle_timer: None,
                    pending_shared_contexts: 0,
                }),
            }),
        }
    }

    pub fn context_for(
        &self,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> BoxFuture<'static, Result<Arc<ContextOf<E>>, SharedError>> {
        self.inner.context_for(profile_id, isolation_key).boxed()
    }

    pub fn scratch_page(&self) -> BoxFuture<'static, Result<Arc<PageOf<E>>, SharedError>> {
        Arc::clone(&self.inner).scratch_page().boxed()
    }

    #[allow(clippy::type_complexity)]
    pub fn connect_desktop_page(
        &self,
        endpoint: &str,
    ) -> BoxFuture<'static, Result<(Arc<E::Browser>, Arc<PageOf<E>>), SharedError>> {
        Arc::clone(&self.inner)
            .connect_desktop_page(endpoint.to_owned())
            .boxed()
    }

    pub fn clear_profile(&self, profile_id: &str) -> BoxFuture<'static, Result<(), SharedError>> {
        self.inner.clear_profile(profile_id).boxed()
    }

    pub fn close(&self) -> BoxFuture<'static, ()> {
        self.inner.close().boxed()
    }
}

async fn on_disk(
    work: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> Result<(), SharedError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done.map_err(|error| Arc::new(error) as SharedError),
        Err(error) => Err(Arc::new(error)),
    }
}

async fn make_directory(directory: String) -> Result<(), SharedError> {
    on_disk(move || std::fs::create_dir_all(directory)).await
}

/// `rm(directory, { recursive: true, force: true })`.
async fn remove_directory(directory: String) -> Result<(), SharedError> {
    on_disk(move || match std::fs::remove_dir_all(directory) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    })
    .await
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
#[path = "server_browser_contexts/tests.rs"]
mod tests;
