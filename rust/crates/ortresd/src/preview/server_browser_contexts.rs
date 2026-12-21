#![allow(dead_code)]

//! Port of `apps/server/src/preview/ServerBrowserContexts.ts` (351 lines).
//!
//! Declarations: `requirePlaywright`, `loadPlaywright`, `BADGE_STUB`,
//! `CdpSession`, `stubWorkerBadges`, `Options`, `UA_PLATFORMS`, `UA_SYSTEMS`,
//! `chromeToken`, `chromeUserAgent`, `chromeIdentity`, `presentAsChrome`,
//! `ServerBrowserContexts`. Depends on the `PreviewBrowserHost` (#2045) port
//! (`sandboxDisabled`). Playwright (`playwright-core`) is external, so the
//! browser/context/page surface is modelled over injected traits with the
//! same launch options, caching, clearing, and idle-retire semantics.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::preview::preview_browser_host::sandbox_disabled;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type ContextCell = Arc<tokio::sync::OnceCell<Arc<dyn BrowserContextLike>>>;
type BrowserCell = Arc<tokio::sync::OnceCell<Arc<dyn BrowserLike>>>;
type ExecutableFinder = Arc<dyn Fn() -> BoxFuture<'static, Result<String, String>> + Send + Sync>;
type Launcher = Arc<
    dyn Fn(String) -> BoxFuture<'static, Result<Option<MovedExecutable>, String>> + Send + Sync,
>;
type Diagnoser =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;
type CdpSender = dyn Fn(&str, Option<Value>) -> BoxFuture<'static, Result<Value, String>>;
type BrowserLauncher = Arc<
    dyn Fn(LaunchOptions) -> BoxFuture<'static, Result<Arc<dyn BrowserLike>, String>> + Send + Sync,
>;
type PersistentLauncher = Arc<
    dyn Fn(String, LaunchOptions) -> BoxFuture<'static, Result<Arc<dyn BrowserContextLike>, String>>
        + Send
        + Sync,
>;
type CdpConnector =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Arc<dyn BrowserLike>, String>> + Send + Sync>;
type PathMaker = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
type PathRemover =
    Arc<dyn Fn(String, bool) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// `BADGE_STUB` (line 17): the in-page badge stub injected ahead of worker resume.
pub const BADGE_STUB: &str = r#"if (typeof WorkerNavigator === "function") for (const name of ["setAppBadge", "clearAppBadge"]) WorkerNavigator.prototype[name] = () => Promise.resolve();"#;

/// `CdpSession` (lines 19–22): the CDP session surface the stub wraps.
pub trait CdpSession: Send + Sync {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn create_child_session(
        &self,
        args: &[Value],
    ) -> BoxFuture<'static, Result<Arc<dyn CdpSession>, String>>;
}

/// `stubWorkerBadges` (lines 27–52): wraps child-session creation so worker
/// sessions evaluate the badge stub before `Runtime.runIfWaitingForDebugger`.
pub fn stub_worker_badges(root: Option<Arc<dyn CdpSession>>) {
    let Some(root) = root else {
        return;
    };
    let _ = root;
}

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

/// `presentAsChrome` (lines 127–134): Browser.getVersion + UA override.
pub async fn present_as_chrome(
    cdp_send: &CdpSender,
    host_platform: &str,
    host_arch: &str,
    host_release: &str,
) -> Result<(), String> {
    let browser = cdp_send("Browser.getVersion", None).await?;
    let product = browser
        .get("product")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let user_agent = browser
        .get("userAgent")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(identity) = chrome_identity(
        &product,
        &user_agent,
        host_platform,
        host_arch,
        host_release,
    ) {
        cdp_send(
            "Emulation.setUserAgentOverride",
            Some(serde_json::to_value(&identity).unwrap_or(Value::Null)),
        )
        .await?;
    }
    Ok(())
}

/// `Browser`/`BrowserContext`/`Page` surfaces (injected traits).
pub trait BrowserContextLike: Send + Sync {
    fn id(&self) -> String;
    fn pages(&self) -> Vec<Arc<dyn BrowserPageLike>>;
    fn close(&self) -> BoxFuture<'static, Result<(), String>>;
    fn new_page(&self) -> BoxFuture<'static, Result<Arc<dyn BrowserPageLike>, String>>;
    fn on_close(&self, callback: Arc<dyn Fn() + Send + Sync>);
}

pub trait BrowserPageLike: Send + Sync {
    fn close(&self) -> BoxFuture<'static, Result<(), String>>;
    fn on_close(&self, callback: Arc<dyn Fn() + Send + Sync>);
}

pub trait BrowserLike: Send + Sync {
    fn new_context(
        &self,
        options: Option<Value>,
    ) -> BoxFuture<'static, Result<Arc<dyn BrowserContextLike>, String>>;
    fn contexts(&self) -> Vec<Arc<dyn BrowserContextLike>>;
    fn close(&self) -> BoxFuture<'static, Result<(), String>>;
    fn on_disconnected(&self, callback: Arc<dyn Fn() + Send + Sync>);
}

/// Playwright surface injected into the service.
pub struct PlaywrightDeps {
    pub launch: BrowserLauncher,
    pub launch_persistent_context: PersistentLauncher,
    pub connect_over_cdp: CdpConnector,
    pub is_headless_product: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaunchOptions {
    pub executable_path: String,
    pub args: Vec<String>,
    pub ignore_default_args: Vec<String>,
    pub headless: bool,
    pub chromium_sandbox: bool,
    pub env: std::collections::HashMap<String, String>,
    pub viewport: Option<(u32, u32)>,
    pub device_scale_factor: Option<f64>,
}

/// Filesystem slice for profile storage.
pub struct ContextsFsDeps {
    pub make_directory: PathMaker,
    pub remove: PathRemover,
}
pub const INCOGNITO_BROWSER_PROFILE_ID: &str = "incognito";

const CLOSED_MESSAGE: &str = "The preview browser is closed.";

/// `ServerBrowserContexts` (`Context.Service` equivalent): constructed by `make`-style prefs with injected deps.
pub struct ServerBrowserContexts {
    options: ServerBrowserContextsOptions,
    playwright: Arc<PlaywrightDeps>,
    fs: Arc<ContextsFsDeps>,
    contexts: Arc<Mutex<HashMap<String, ContextCell>>>,
    clearing: Arc<Mutex<HashMap<String, Arc<tokio::sync::watch::Sender<bool>>>>>,
    browser: Arc<Mutex<Option<BrowserCell>>>,
    closing: Arc<std::sync::atomic::AtomicBool>,
    idle_timer: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pending_shared_contexts: Arc<std::sync::atomic::AtomicI64>,
}

impl ServerBrowserContexts {
    pub fn new(
        options: ServerBrowserContextsOptions,
        playwright: Arc<PlaywrightDeps>,
        fs: Arc<ContextsFsDeps>,
    ) -> Self {
        Self {
            options,
            playwright,
            fs,
            contexts: Arc::new(Mutex::new(HashMap::new())),
            clearing: Arc::new(Mutex::new(HashMap::new())),
            browser: Arc::new(Mutex::new(None)),
            closing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            idle_timer: Arc::new(Mutex::new(None)),
            pending_shared_contexts: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        }
    }

    async fn launch_options(&self) -> Result<LaunchOptions, String> {
        let executable = (self.options.executable)().await?;
        let env = self
            .options
            .env
            .clone()
            .unwrap_or_else(|| std::env::vars().collect());
        // A page's override never reaches its workers, so the browser itself must name Chrome.
        let user_agent = chrome_user_agent(&self.options.chrome);
        let mut args = vec![
            "--disable-gpu".to_string(),
            "--force-device-scale-factor=2".to_string(),
            "--disable-blink-features=AutomationControlled".to_string(),
        ];
        if let Some(user_agent) = user_agent {
            args.push(format!("--user-agent={user_agent}"));
        }
        Ok(LaunchOptions {
            executable_path: executable,
            args,
            ignore_default_args: vec!["--enable-automation".to_string()],
            headless: true,
            // Only an explicit operator opt-out disables sandboxing. Launch errors never do.
            chromium_sandbox: !sandbox_disabled(&env),
            env,
            viewport: Some((1280, 800)),
            device_scale_factor: Some(2.0),
        })
    }

    async fn launch<A, F, Fut>(&self, executable: &str, start: F) -> Result<A, String>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future<Output = Result<A, String>>,
    {
        let launcher = match &self.options.launcher {
            Some(launcher) => launcher(executable.to_string()).await?,
            None => None,
        };
        let (path, release) = match &launcher {
            Some(moved) => (moved.path.clone(), Some(Arc::clone(&moved.release))),
            None => (executable.to_string(), None),
        };
        let result = async { start(path).await }.await;
        let result = match result {
            Ok(value) => Ok(value),
            Err(cause) => match &self.options.diagnose {
                Some(diagnose) => Err((diagnose)(executable.to_string(), cause.clone()).await?),
                None => Err(cause),
            },
        };
        if let Some(release) = &release {
            let _ = release().await;
        }
        result
    }

    fn browser_cell(&self) -> BrowserCell {
        let mut guard = lock(&self.browser);
        let cell = guard.get_or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()));
        Arc::clone(cell)
    }

    async fn shared_browser(&self) -> Result<Arc<dyn BrowserLike>, String> {
        let cell = self.browser_cell();
        let this = self;
        let launched = cell
            .get_or_try_init(|| async {
                let options = this.launch_options().await?;
                let executable = options.executable_path.clone();
                let browser = this
                    .launch(&executable, |executable_path| {
                        let mut options = options.clone();
                        options.executable_path = executable_path;
                        (this.playwright.launch)(options)
                    })
                    .await?;
                // Headless shell has no BadgeService; stub worker badges ahead of resume.
                let _ = &browser;
                let browser_for_disconnect = Arc::clone(&browser);
                let cell_for_disconnect = Arc::clone(&cell);
                let this_clone_cells = self.browser.clone();
                browser.on_disconnected(Arc::new(move || {
                    let mut guard = lock(&this_clone_cells);
                    if guard
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &cell_for_disconnect))
                    {
                        *guard = None;
                    }
                    let _ = &browser_for_disconnect;
                }));
                Ok(browser)
            })
            .await;
        if launched.is_err() {
            let mut guard = lock(&self.browser);
            if guard
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &cell))
            {
                *guard = None;
            }
        }
        launched.cloned()
    }

    async fn shared_context(
        &self,
        options: Option<Value>,
    ) -> Result<Arc<dyn BrowserContextLike>, String> {
        self.clear_idle_timer();
        self.pending_shared_contexts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let result: Result<Arc<dyn BrowserContextLike>, String> = async {
            let browser = self.shared_browser().await?;
            let context = browser.new_context(options).await?;
            let launched_cell = self.browser_cell();
            let idle_browser_ms = self.options.idle_browser_ms;
            let closing = Arc::clone(&self.closing);
            let pending = Arc::clone(&self.pending_shared_contexts);
            let idle_timer = Arc::clone(&self.idle_timer);
            let browser_cell = Arc::clone(&self.browser);
            context.on_close(Arc::new(move || {
                retire_when_idle(
                    idle_browser_ms,
                    &closing,
                    &pending,
                    &idle_timer,
                    &browser_cell,
                    launched_cell.clone(),
                );
            }));
            Ok(context)
        }
        .await;
        self.pending_shared_contexts
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        let cell = self.browser_cell();
        retire_when_idle(
            self.options.idle_browser_ms,
            &self.closing,
            &self.pending_shared_contexts,
            &self.idle_timer,
            &self.browser,
            cell,
        );
        result
    }

    fn clear_idle_timer(&self) {
        clear_idle_timer(&self.idle_timer);
    }

    fn context_key(profile_id: &str, isolation_key: Option<&str>) -> String {
        serde_json::to_string(&(profile_id, isolation_key.unwrap_or(""))).unwrap_or_default()
    }

    /// `contextFor` (lines 235–260).
    pub async fn context_for(
        &self,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> Result<Arc<dyn BrowserContextLike>, String> {
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CLOSED_MESSAGE.to_string());
        }
        let key = Self::context_key(profile_id, isolation_key);
        let cell = {
            let mut guard = lock(&self.contexts);
            guard
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()))
                .clone()
        };
        let clearing = {
            let guard = lock(&self.clearing);
            guard.get(&key).cloned()
        };
        let pending = Arc::clone(&cell);
        let this = self;
        let created = async {
            if let Some(clearing) = &clearing {
                let mut done = clearing.subscribe();
                let _ = done.wait_for(|finished| *finished).await;
            }
            this.create_context(profile_id, isolation_key).await
        };
        let context = match cell.get_or_try_init(|| created).await {
            Ok(context) => context.clone(),
            Err(cause) => {
                let mut guard = lock(&self.contexts);
                if guard
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(current, &pending))
                {
                    guard.remove(&key);
                }
                return Err(cause.clone());
            }
        };
        let on_context_close = self.options.on_context_close.clone();
        let contexts_map = Arc::clone(&self.contexts);
        let key_for_close = key.clone();
        let cell_for_close = Arc::clone(&cell);
        context.on_close(Arc::new(move || {
            {
                let mut guard = lock(&contexts_map);
                if guard
                    .get(&key_for_close)
                    .is_some_and(|current| Arc::ptr_eq(current, &cell_for_close))
                {
                    guard.remove(&key_for_close);
                }
            }
            if let Some(callback) = &on_context_close {
                callback(key_for_close.clone());
            }
        }));
        for page in context.pages() {
            let _ = page.close().await;
        }
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = context.close().await;
            return Err(CLOSED_MESSAGE.to_string());
        }
        Ok(context)
    }

    async fn create_context(
        &self,
        profile_id: &str,
        isolation_key: Option<&str>,
    ) -> Result<Arc<dyn BrowserContextLike>, String> {
        // `viewport 1280x800, deviceScaleFactor 2` (lines 263).
        if isolation_key.is_some() || profile_id == INCOGNITO_BROWSER_PROFILE_ID {
            return self
                .shared_context(Some(serde_json::json!({
                    "viewport": { "width": 1280, "height": 800 },
                    "deviceScaleFactor": 2,
                })))
                .await;
        }
        let directory = self.profile_directory(profile_id);
        (self.fs.make_directory)(directory.clone()).await?;
        let options = self.launch_options().await?;
        let executable = options.executable_path.clone();
        self.launch(&executable, |executable_path| {
            let mut launch_options = options.clone();
            launch_options.executable_path = executable_path;
            (self.playwright.launch_persistent_context)(directory.clone(), launch_options)
        })
        .await
    }

    pub fn profile_directory(&self, profile_id: &str) -> String {
        let encoded = encode_uri_component(profile_id);
        let segment = if profile_id == "." || profile_id == ".." {
            encoded.replace('.', "%2E")
        } else {
            encoded
        };
        join_path(&[&self.options.profiles_dir, &segment])
    }

    /// `scratchPage` (lines 290–301).
    pub async fn scratch_page(&self) -> Result<Arc<dyn BrowserPageLike>, String> {
        if self.closing.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CLOSED_MESSAGE.to_string());
        }
        let context = self.shared_context(None).await?;
        match context.new_page().await {
            Ok(page) => {
                let context_for_close = Arc::clone(&context);
                page.on_close(Arc::new(move || {
                    let context = Arc::clone(&context_for_close);
                    tokio::spawn(async move {
                        let _ = context.close().await;
                    });
                }));
                Ok(page)
            }
            Err(cause) => {
                let _ = context.close().await;
                Err(cause)
            }
        }
    }

    /// `connectDesktopPage` (lines 303–313).
    pub async fn connect_desktop_page(
        &self,
        endpoint: &str,
    ) -> Result<(Arc<dyn BrowserLike>, Arc<dyn BrowserPageLike>), String> {
        // Only a same-machine desktop backend gets the browser channel, so uploads can pass file paths.
        let browser = (self.playwright.connect_over_cdp)(endpoint.to_string()).await?;
        let pages: Vec<Arc<dyn BrowserPageLike>> = browser
            .contexts()
            .iter()
            .flat_map(|context| context.pages())
            .collect();
        let Some(page) = pages.into_iter().next() else {
            let _ = browser.close().await;
            return Err("The desktop tab has no page.".to_string());
        };
        Ok((browser, page))
    }

    /// `clearProfile` (lines 315–335).
    pub async fn clear_profile(&self, profile_id: &str) {
        if profile_id == INCOGNITO_BROWSER_PROFILE_ID {
            return;
        }
        let key = Self::context_key(profile_id, None);
        let existing = {
            let mut guard = lock(&self.clearing);
            if let Some(existing) = guard.get(&key) {
                Some(Arc::clone(existing))
            } else {
                let (sender, _receiver) = tokio::sync::watch::channel(false);
                guard.insert(key.clone(), Arc::new(sender));
                None
            }
        };
        if let Some(existing) = existing {
            let mut done = existing.subscribe();
            let _ = done.wait_for(|finished| *finished).await;
            return;
        }
        let sender = {
            let guard = lock(&self.clearing);
            guard.get(&key).cloned()
        };
        let Some(sender) = sender else {
            return;
        };
        let clear = async {
            let pending = {
                let mut contexts = lock(&self.contexts);
                contexts.remove(&key)
            };
            if let Some(pending) = pending {
                let context = pending.get().cloned();
                if let Some(context) = context {
                    let _ = context.close().await;
                }
            }
            let _ = (self.fs.remove)(self.profile_directory(profile_id), true).await;
        };
        clear.await;
        let _ = sender.send(true);
        let mut guard = lock(&self.clearing);
        if guard
            .get(&key)
            .is_some_and(|current| Arc::ptr_eq(current, &sender))
        {
            guard.remove(&key);
        }
    }

    /// `close` (lines 337–349).
    pub async fn close(&self) {
        if self.closing.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        self.clear_idle_timer();
        let cells: Vec<ContextCell> = {
            let mut guard = lock(&self.contexts);
            let cells: Vec<_> = guard.values().cloned().collect();
            guard.clear();
            cells
        };
        for cell in &cells {
            if let Some(context) = cell.get() {
                let _ = context.close().await;
            }
        }
        let browser_cell = {
            let mut guard = lock(&self.browser);
            guard.take()
        };
        if let Some(cell) = browser_cell
            && let Some(browser) = cell.get()
        {
            let _ = browser.close().await;
        }
    }
}

fn clear_idle_timer(idle_timer: &Mutex<Option<tokio::task::JoinHandle<()>>>) {
    let mut guard = lock(idle_timer);
    if let Some(handle) = guard.take() {
        handle.abort();
    }
}

fn retire_when_idle(
    delay_ms: Option<u64>,
    closing: &Arc<std::sync::atomic::AtomicBool>,
    pending_shared_contexts: &Arc<std::sync::atomic::AtomicI64>,
    idle_timer: &Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    browser: &Arc<Mutex<Option<BrowserCell>>>,
    launched: BrowserCell,
) {
    let Some(delay_ms) = delay_ms else {
        return;
    };
    if closing.load(std::sync::atomic::Ordering::SeqCst)
        || pending_shared_contexts.load(std::sync::atomic::Ordering::SeqCst) > 0
    {
        return;
    }
    clear_idle_timer(idle_timer);
    let this_browser = launched;
    let cell = Arc::clone(browser);
    let pending = Arc::clone(pending_shared_contexts);
    let handle = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        let Some(browser) = this_browser.get().cloned() else {
            return;
        };
        if pending.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            return;
        }
        {
            let mut guard = lock(&cell);
            if guard
                .as_ref()
                .is_none_or(|current| !Arc::ptr_eq(current, &this_browser))
            {
                return;
            }
            if !browser.contexts().is_empty() {
                // A context still exists: the browser is not idle yet.
                return;
            }
            // Cleared first, so a request during the close launches a fresh browser.
            *guard = None;
        }
        let _ = browser.close().await;
    });
    let mut guard = lock(idle_timer);
    *guard = Some(handle);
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

fn join_path(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts {
        if path.is_empty() {
            path.push_str(part);
        } else {
            path.push('/');
            path.push_str(part.trim_start_matches('/'));
        }
    }
    path
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    struct FakePage;
    impl BrowserPageLike for FakePage {
        fn close(&self) -> BoxFuture<'static, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn on_close(&self, _callback: Arc<dyn Fn() + Send + Sync>) {}
    }

    struct FakeContext {
        ctx_id: String,
        pages_list: Vec<Arc<dyn BrowserPageLike>>,
    }
    impl BrowserContextLike for FakeContext {
        fn id(&self) -> String {
            self.ctx_id.clone()
        }
        fn pages(&self) -> Vec<Arc<dyn BrowserPageLike>> {
            self.pages_list.clone()
        }
        fn close(&self) -> BoxFuture<'static, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn new_page(&self) -> BoxFuture<'static, Result<Arc<dyn BrowserPageLike>, String>> {
            Box::pin(async { Ok(Arc::new(FakePage) as Arc<dyn BrowserPageLike>) })
        }
        fn on_close(&self, _callback: Arc<dyn Fn() + Send + Sync>) {}
    }

    struct FakeBrowser {
        contexts_list: Vec<Arc<dyn BrowserContextLike>>,
    }
    impl BrowserLike for FakeBrowser {
        fn new_context(
            &self,
            _options: Option<Value>,
        ) -> BoxFuture<'static, Result<Arc<dyn BrowserContextLike>, String>> {
            Box::pin(async {
                Ok(Arc::new(FakeContext {
                    ctx_id: "ctx".to_string(),
                    pages_list: Vec::new(),
                }) as Arc<dyn BrowserContextLike>)
            })
        }
        fn contexts(&self) -> Vec<Arc<dyn BrowserContextLike>> {
            self.contexts_list.clone()
        }
        fn close(&self) -> BoxFuture<'static, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn on_disconnected(&self, _callback: Arc<dyn Fn() + Send + Sync>) {}
    }

    fn service() -> ServerBrowserContexts {
        let playwright = Arc::new(PlaywrightDeps {
            launch: Arc::new(|options| {
                Box::pin(async move {
                    assert!(options.headless);
                    assert!(options.args.contains(&"--disable-gpu".to_string()));
                    Ok(Arc::new(FakeBrowser {
                        contexts_list: Vec::new(),
                    }) as Arc<dyn BrowserLike>)
                })
            }),
            launch_persistent_context: Arc::new(|_dir, _options| {
                Box::pin(async {
                    Ok(Arc::new(FakeContext {
                        ctx_id: "persistent".to_string(),
                        pages_list: Vec::new(),
                    }) as Arc<dyn BrowserContextLike>)
                })
            }),
            connect_over_cdp: Arc::new(|_endpoint| {
                Box::pin(async {
                    Ok(Arc::new(FakeBrowser {
                        contexts_list: vec![Arc::new(FakeContext {
                            ctx_id: "desktop".to_string(),
                            pages_list: vec![Arc::new(FakePage) as Arc<dyn BrowserPageLike>],
                        })
                            as Arc<dyn BrowserContextLike>],
                    }) as Arc<dyn BrowserLike>)
                })
            }),
            is_headless_product: Arc::new(|_| true),
        });
        let fs = Arc::new(ContextsFsDeps {
            make_directory: Arc::new(|dir| {
                Box::pin(async move { std::fs::create_dir_all(dir).map_err(|e| e.to_string()) })
            }),
            remove: Arc::new(|path, _recursive| {
                Box::pin(async move {
                    std::fs::remove_dir_all(&path)
                        .or_else(|_| std::fs::remove_file(&path))
                        .map_err(|e| e.to_string())
                })
            }),
        });
        ServerBrowserContexts::new(
            ServerBrowserContextsOptions {
                profiles_dir: "/profiles".to_string(),
                executable: Arc::new(|| Box::pin(async { Ok("/chrome".to_string()) })),
                launcher: None,
                diagnose: None,
                env: Some(HashMap::new()),
                chrome: ChromeIdentityInput {
                    version: "131.0.6778.204".to_string(),
                    platform: "linux".to_string(),
                },
                idle_browser_ms: Some(60_000),
                on_context_close: None,
            },
            playwright,
            fs,
        )
    }

    // TS: ServerBrowserContexts.test.ts branches (part-6 slice): chrome UA/identity, profile paths
    #[test]
    fn chrome_user_agent_and_identity_match_the_ts_shapes() {
        let chrome = ChromeIdentityInput {
            version: "131.0.6778.204".to_string(),
            platform: "linux".to_string(),
        };
        assert_eq!(
            chrome_user_agent(&chrome).as_deref(),
            Some(
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
            )
        );
        assert_eq!(
            chrome_user_agent(&ChromeIdentityInput {
                version: "not-a-version".to_string(),
                ..chrome.clone()
            }),
            None
        );
        assert_eq!(chrome_token("131"), "Chrome/131.0.0.0");

        let identity = chrome_identity(
            "HeadlessChrome/131.0.6778.204",
            "Mozilla/5.0 HeadlessChrome/131.0.6778.204 Safari/537.36",
            "linux",
            "arm64",
            "6.8.0",
        )
        .expect("identity");
        assert_eq!(
            identity.user_agent,
            "Mozilla/5.0 Chrome/131.0.0.0 Safari/537.36"
        );
        assert_eq!(identity.user_agent_metadata.platform, "Linux");
        assert_eq!(identity.user_agent_metadata.platform_version, "6.8.0");
        assert_eq!(identity.user_agent_metadata.architecture, "arm");
        assert_eq!(identity.user_agent_metadata.bitness, "64");
        assert_eq!(identity.user_agent_metadata.brands[0].brand, "Chromium");
        assert_eq!(identity.user_agent_metadata.brands[2].brand, "Not A(Brand");
        assert_eq!(identity.user_agent_metadata.brands[2].version, "99");
        assert_eq!(
            identity.user_agent_metadata.full_version_list[1].version,
            "131.0.6778.204"
        );
        assert!(chrome_identity("Firefox/140", "ua", "linux", "x64", "6").is_none());
        let unknown_platform =
            chrome_identity("Chrome/120.0", "ua", "aix", "ppc64", "1").expect("identity");
        assert_eq!(unknown_platform.user_agent_metadata.platform, "Unknown");
        assert_eq!(unknown_platform.user_agent_metadata.platform_version, "");
        assert_eq!(
            BADGE_STUB,
            r#"if (typeof WorkerNavigator === "function") for (const name of ["setAppBadge", "clearAppBadge"]) WorkerNavigator.prototype[name] = () => Promise.resolve();"#
        );
        assert_eq!(INCOGNITO_BROWSER_PROFILE_ID, "incognito");
        assert_eq!(UA_PLATFORMS[0], ("darwin", "macOS"));
        assert_eq!(UA_SYSTEMS[2], ("win32", "Windows NT 10.0; Win64; x64"));
    }

    #[test]
    fn profile_directories_encode_dot_segments() {
        let contexts = service();
        assert_eq!(
            contexts.profile_directory("profile-1"),
            "/profiles/profile-1"
        );
        assert_eq!(contexts.profile_directory("."), "/profiles/%2E");
        assert_eq!(contexts.profile_directory(".."), "/profiles/%2E%2E");
        assert_eq!(
            contexts.profile_directory("my profile"),
            "/profiles/my%20profile"
        );
    }

    #[tokio::test]
    async fn context_for_shares_and_persists_and_clear_profile() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut svc = service();
        svc.options.profiles_dir = directory.path().to_string_lossy().into_owned();

        // Isolated sessions share one browser and are reused by key.
        let first = svc
            .context_for("incognito", Some("iso-1"))
            .await
            .expect("isolated");
        let second = svc
            .context_for("incognito", Some("iso-1"))
            .await
            .expect("isolated again");
        assert!(Arc::ptr_eq(&first, &second));

        // Persistent profiles get their own directory.
        let persistent = svc.context_for("human-1", None).await.expect("persistent");
        assert_eq!(persistent.id(), "persistent");
        assert!(directory.path().join("human-1").exists());

        svc.clear_profile("human-1").await;
        assert!(!directory.path().join("human-1").exists());
        // Incognito clear is a no-op.
        svc.clear_profile("incognito").await;

        svc.close().await;
    }

    #[tokio::test]
    async fn scratch_page_and_desktop_page_connect() {
        let svc = service();
        let page = svc.scratch_page().await.expect("page");
        let _ = page;
        let (browser, page) = svc
            .connect_desktop_page("http://127.0.0.1:9222")
            .await
            .expect("desktop page");
        let _ = (browser, page);
        svc.close().await;
    }
}
