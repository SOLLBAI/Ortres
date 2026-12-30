#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::watch;

use super::*;

fn failure(message: &str) -> Error {
    Error {
        name: "Error".to_owned(),
        message: message.to_owned(),
    }
}

struct FakePage;

impl EnginePage for FakePage {
    fn close(&self) -> Answer<()> {
        async { Ok(()) }.boxed()
    }

    fn on_close(&self, _: Closed) {}
}

#[derive(Default)]
struct FakeContext {
    key: usize,
    options: Option<ContextOptions>,
    closes: AtomicUsize,
    closed: AtomicBool,
    listeners: Mutex<Vec<Closed>>,
    /// Holds `close` until it turns true.
    gate: Option<watch::Receiver<bool>>,
    fails_new_page: AtomicBool,
    me: Weak<FakeContext>,
}

impl FakeContext {
    fn new(options: Option<ContextOptions>, gate: Option<watch::Receiver<bool>>) -> Arc<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        Arc::new_cyclic(|me| Self {
            key: NEXT.fetch_add(1, Ordering::Relaxed),
            options,
            gate,
            me: me.clone(),
            ..Self::default()
        })
    }

    fn closes(&self) -> usize {
        self.closes.load(Ordering::Relaxed)
    }
}

impl EngineContext for FakeContext {
    type Page = FakePage;

    fn key(&self) -> String {
        self.key.to_string()
    }

    fn pages(&self) -> Vec<Arc<FakePage>> {
        Vec::new()
    }

    fn new_page(&self) -> Answer<Arc<FakePage>> {
        let fails = self.fails_new_page.load(Ordering::Relaxed);
        async move {
            if fails {
                return Err(failure("newPage failed"));
            }
            Ok(Arc::new(FakePage))
        }
        .boxed()
    }

    fn close(&self) -> Answer<()> {
        self.closes.fetch_add(1, Ordering::Relaxed);
        let context = self.me.upgrade().unwrap();
        async move {
            if let Some(mut gate) = context.gate.clone() {
                gate.wait_for(|open| *open).await.unwrap();
            }
            if !context.closed.swap(true, Ordering::Relaxed) {
                for listener in lock(&context.listeners).drain(..) {
                    listener();
                }
            }
            Ok(())
        }
        .boxed()
    }

    fn on_close(&self, listener: Closed) {
        lock(&self.listeners).push(listener);
    }
}

#[derive(Default)]
struct FakeBrowser {
    created: Mutex<Vec<Arc<FakeContext>>>,
    closes: AtomicUsize,
    fails_new_page: AtomicBool,
}

impl FakeBrowser {
    fn created(&self, at: usize) -> Arc<FakeContext> {
        Arc::clone(&lock(&self.created)[at])
    }

    fn closes(&self) -> usize {
        self.closes.load(Ordering::Relaxed)
    }
}

impl EngineBrowser for FakeBrowser {
    type Context = FakeContext;

    fn new_context(&self, options: ContextOptions) -> Answer<Arc<FakeContext>> {
        let context = FakeContext::new(Some(options), None);
        let fails = self.fails_new_page.load(Ordering::Relaxed);
        context.fails_new_page.store(fails, Ordering::Relaxed);
        lock(&self.created).push(Arc::clone(&context));
        async move { Ok(context) }.boxed()
    }

    fn contexts(&self) -> Vec<Arc<FakeContext>> {
        let created = lock(&self.created);
        let open = created
            .iter()
            .filter(|context| !context.closed.load(Ordering::Relaxed));
        open.cloned().collect()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        self.closes.fetch_add(1, Ordering::Relaxed);
        let contexts = self.contexts();
        async move {
            for context in contexts {
                let _ = context.close().await;
            }
        }
        .boxed()
    }

    fn on_disconnected(&self, _: Closed) {}
}

/// `vi.mock("playwright-core")`.
#[derive(Default)]
struct FakeEngine {
    launches: Mutex<Vec<LaunchOptions>>,
    /// The directory of each persistent launch, its options, and whether its marker was there.
    persistent: Mutex<Vec<(String, LaunchOptions, bool)>>,
    browsers: Mutex<Vec<Arc<FakeBrowser>>>,
    people: Mutex<Vec<Arc<FakeContext>>>,
    /// Taken one per launch of either kind; none left means it starts.
    failures: Mutex<Vec<&'static str>>,
    launch_gate: Mutex<Option<watch::Receiver<bool>>>,
    close_gate: Mutex<Option<watch::Receiver<bool>>>,
    fails_new_page: AtomicBool,
}

impl FakeEngine {
    fn browser(&self, at: usize) -> Arc<FakeBrowser> {
        Arc::clone(&lock(&self.browsers)[at])
    }

    fn person(&self, at: usize) -> Arc<FakeContext> {
        Arc::clone(&lock(&self.people)[at])
    }

    fn launched(&self) -> usize {
        lock(&self.launches).len()
    }
}

impl Engine for FakeEngine {
    type Browser = FakeBrowser;

    fn launch(&self, options: LaunchOptions) -> Answer<Arc<FakeBrowser>> {
        lock(&self.launches).push(options);
        let failed = lock(&self.failures).pop();
        let browser = Arc::new(FakeBrowser::default());
        let fails = self.fails_new_page.load(Ordering::Relaxed);
        browser.fails_new_page.store(fails, Ordering::Relaxed);
        lock(&self.browsers).push(Arc::clone(&browser));
        let gate = lock(&self.launch_gate).clone();
        async move {
            if let Some(mut gate) = gate {
                gate.wait_for(|open| *open).await.unwrap();
            }
            failed.map_or(Ok(browser), |message| Err(failure(message)))
        }
        .boxed()
    }

    fn launch_persistent_context(
        &self,
        directory: String,
        options: LaunchOptions,
        _: ContextOptions,
    ) -> Answer<Arc<FakeContext>> {
        let marker = Path::new(&directory).join("marker");
        let kept = marker.exists();
        std::fs::write(marker, "").unwrap();
        lock(&self.persistent).push((directory, options, kept));
        let failed = lock(&self.failures).pop();
        let context = FakeContext::new(None, lock(&self.close_gate).clone());
        lock(&self.people).push(Arc::clone(&context));
        async move { failed.map_or(Ok(context), |message| Err(failure(message))) }.boxed()
    }

    fn connect_over_cdp(&self, _: String) -> Answer<Arc<FakeBrowser>> {
        async { Ok(Arc::new(FakeBrowser::default())) }.boxed()
    }
}

fn options(profiles: &TempDir) -> ServerBrowserContextsOptions {
    ServerBrowserContextsOptions {
        profiles_dir: profiles.path().to_string_lossy().into_owned(),
        executable: Arc::new(|| async { Ok("/test/chromium".to_owned()) }.boxed()),
        launcher: None,
        diagnose: None,
        env: Some(HashMap::new()),
        chrome: ChromeIdentityInput {
            version: "157.0.8103.78".to_owned(),
            platform: "linux".to_owned(),
        },
        idle_browser_ms: None,
        on_context_close: None,
    }
}

fn with_launcher(profiles: &TempDir) -> (ServerBrowserContextsOptions, Arc<AtomicUsize>) {
    let released = Arc::new(AtomicUsize::new(0));
    let releases = Arc::clone(&released);
    let release: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync> = Arc::new(move || {
        releases.fetch_add(1, Ordering::Relaxed);
        async {}.boxed()
    });
    let launcher: Launcher = Arc::new(move |executable| {
        let moved = MovedExecutable {
            path: format!("{executable}-launcher"),
            release: Arc::clone(&release),
        };
        async move { Ok(Some(moved)) }.boxed()
    });
    let options = ServerBrowserContextsOptions {
        launcher: Some(launcher),
        ..options(profiles)
    };
    (options, released)
}

fn pool(
    options: ServerBrowserContextsOptions,
) -> (Arc<FakeEngine>, ServerBrowserContexts<FakeEngine>) {
    let engine = Arc::new(FakeEngine::default());
    let pool = ServerBrowserContexts::new(options, Arc::clone(&engine));
    (engine, pool)
}

fn refused<T>(result: Result<T, SharedError>) -> String {
    match result {
        Ok(_) => panic!("the request succeeded"),
        Err(cause) => cause.to_string(),
    }
}

/// Lets every started task get as far as it can.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

async fn pass(ms: u64) {
    settle().await;
    tokio::time::advance(Duration::from_millis(ms)).await;
    settle().await;
}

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
    let profiles = TempDir::new().unwrap();
    let (_, pool) = pool(options(&profiles));
    for (profile, directory) in [
        ("profile-1", "profile-1"),
        (".", "%2E"),
        ("..", "%2E%2E"),
        ("my profile", "my%20profile"),
        ("work/team", "work%2Fteam"),
    ] {
        assert_eq!(
            Path::new(&pool.inner.profile_directory(profile)),
            profiles.path().join(directory)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn closes_the_shared_browser_only_after_it_holds_no_context_for_the_idle_period() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(ServerBrowserContextsOptions {
        idle_browser_ms: Some(10),
        ..options(&profiles)
    });
    let agent = pool.context_for("default", Some("agent")).await.unwrap();
    pool.scratch_page().await.unwrap();
    agent.close().await.unwrap();
    pass(10).await;
    let first = engine.browser(0);
    assert_eq!(first.closes(), 0);
    assert_eq!(first.created(1).options, Some(ContextOptions::default()));
    first.created(1).close().await.unwrap();
    pass(9).await;
    let next = pool.context_for("default", Some("next")).await.unwrap();
    pass(10).await;
    assert_eq!(first.closes(), 0);
    next.close().await.unwrap();
    pass(10).await;
    assert_eq!(first.closes(), 1);
    pool.context_for("default", Some("later")).await.unwrap();
    assert_eq!(engine.launched(), 2);
    assert_eq!(lock(&engine.browser(1).created).len(), 1);
    pool.close().await;
}

#[tokio::test]
async fn closes_a_scratch_context_when_creating_its_page_fails() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(options(&profiles));
    engine.fails_new_page.store(true, Ordering::Relaxed);
    let peer = pool.context_for("default", Some("peer")).await.unwrap();
    assert_eq!(refused(pool.scratch_page().await), "newPage failed");
    let browser = engine.browser(0);
    assert_eq!(browser.created(1).closes(), 1);
    assert_eq!((peer.closes(), browser.closes()), (0, 0));
    pool.close().await;
}

#[tokio::test]
async fn lazily_shares_one_browser_across_concurrent_isolated_sessions_and_reuses_each_context() {
    let profiles = TempDir::new().unwrap();
    let (options, released) = with_launcher(&profiles);
    let (engine, pool) = pool(options);
    let (launch, gate) = watch::channel(false);
    *lock(&engine.launch_gate) = Some(gate);
    settle().await;
    assert_eq!(engine.launched(), 0);
    let opening = [
        pool.context_for("default", Some("agent-a")),
        pool.context_for("default", Some("agent-a")),
        pool.context_for("default", Some("agent-b")),
        pool.context_for(INCOGNITO_BROWSER_PROFILE_ID, None),
    ];
    settle().await;
    assert_eq!(engine.launched(), 1);
    // Playwright may retry the same path until the launch settles.
    assert_eq!(released.load(Ordering::Relaxed), 0);
    launch.send_replace(true);
    let opened: Vec<_> = futures::future::join_all(opening)
        .await
        .into_iter()
        .map(|context| context.unwrap().key())
        .collect();
    assert_eq!(released.load(Ordering::Relaxed), 1);
    assert_eq!(opened[0], opened[1]);
    assert_ne!(opened[0], opened[2]);
    assert_ne!(opened[2], opened[3]);
    let launches = lock(&engine.launches).clone();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].executable_path, "/test/chromium-launcher");
    assert!(lock(&engine.persistent).is_empty());
    let browser = engine.browser(0);
    pool.close().await;
    assert_eq!(browser.closes(), 1);
    let created = lock(&browser.created).clone();
    assert_eq!(created.len(), 3);
    for context in created {
        assert_eq!(context.options, Some(SESSION_CONTEXT));
        assert!(context.closes() > 0);
    }
}

#[tokio::test]
async fn a_dropped_request_does_not_cancel_the_launch_it_started() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(options(&profiles));
    drop(pool.context_for("default", Some("agent")));
    let context = pool.context_for("default", Some("agent")).await.unwrap();
    assert_eq!(engine.launched(), 1);
    assert_eq!(context.key(), engine.browser(0).created(0).key());
    pool.close().await;
}

#[tokio::test]
async fn keeps_human_profiles_persistent_without_sharing_their_storage_with_agents() {
    let profiles = TempDir::new().unwrap();
    let (options, released) = with_launcher(&profiles);
    let (engine, pool) = pool(options);
    let person = pool.context_for("work/team", None).await.unwrap();
    let again = pool.context_for("work/team", None).await.unwrap();
    assert!(Arc::ptr_eq(&person, &again));
    let agent = pool.context_for("work/team", Some("agent")).await.unwrap();
    assert!(!Arc::ptr_eq(&person, &agent));
    let launches = lock(&engine.persistent).clone();
    assert_eq!(launches.len(), 1);
    let (directory, launch, _) = &launches[0];
    assert_eq!(Path::new(directory), profiles.path().join("work%2Fteam"));
    assert!(launch.chromium_sandbox);
    assert_eq!(launch.executable_path, "/test/chromium-launcher");
    assert_eq!(released.load(Ordering::Relaxed), 2);
    pool.close().await;
    assert_eq!(person.closes(), 1);
}

#[tokio::test]
async fn diagnoses_a_launcher_failure_against_the_real_executable() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(ServerBrowserContextsOptions {
        diagnose: Some(Arc::new(|executable, cause| {
            async move { Some(js_error(format!("diagnosed {executable}: {cause}"))) }.boxed()
        })),
        launcher: Some(Arc::new(|_| async { Err("EACCES".to_owned()) }.boxed())),
        ..options(&profiles)
    });
    let opened = pool.context_for("default", Some("agent")).await;
    assert_eq!(refused(opened), "diagnosed /test/chromium: EACCES");
    assert_eq!(engine.launched(), 0);
}

#[tokio::test]
async fn an_executable_that_is_not_found_is_reported_as_it_is() {
    let profiles = TempDir::new().unwrap();
    let (_, pool) = pool(ServerBrowserContextsOptions {
        executable: Arc::new(|| async { Err(js_error("No Chrome here.")) }.boxed()),
        diagnose: Some(Arc::new(|_, _| {
            async { Some(js_error("diagnosed")) }.boxed()
        })),
        ..options(&profiles)
    });
    let opened = pool.context_for("default", Some("agent")).await;
    assert_eq!(refused(opened), "No Chrome here.");
    let opened = pool.context_for("default", None).await;
    assert_eq!(refused(opened), "No Chrome here.");
}

#[tokio::test]
async fn creates_no_launcher_for_a_profile_whose_storage_cannot_be_created() {
    let profiles = TempDir::new().unwrap();
    std::fs::write(profiles.path().join("work%2Fteam"), "a file").unwrap();
    let (options, released) = with_launcher(&profiles);
    let (engine, pool) = pool(options);
    refused(pool.context_for("work/team", None).await);
    assert!(lock(&engine.persistent).is_empty());
    assert_eq!(released.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn clears_a_profile_by_closing_its_open_context_before_deleting_its_storage() {
    let profiles = TempDir::new().unwrap();
    let closed: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
    let storage = profiles.path().join("work%2Fteam");
    let (reported, watched) = (Arc::clone(&closed), storage.clone());
    let (engine, pool) = pool(ServerBrowserContextsOptions {
        on_context_close: Some(Arc::new(move |context| {
            lock(&reported).push((context, watched.exists()));
        })),
        ..options(&profiles)
    });
    let person = pool.context_for("work/team", None).await.unwrap();
    let agent = pool.context_for("work/team", Some("agent")).await.unwrap();
    pool.clear_profile("work/team").await.unwrap();
    assert_eq!(*lock(&closed), [(person.key(), true)]);
    assert!(!storage.exists());
    let same = pool.context_for("work/team", Some("agent")).await.unwrap();
    assert!(Arc::ptr_eq(&agent, &same));
    assert_eq!(engine.browser(0).created(0).closes(), 0);
    let reopened = pool.context_for("work/team", None).await.unwrap();
    assert!(!Arc::ptr_eq(&person, &reopened));
    pool.clear_profile("never-opened").await.unwrap();
    pool.clear_profile(INCOGNITO_BROWSER_PROFILE_ID)
        .await
        .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn waits_for_the_context_to_close_when_the_same_profile_is_cleared_concurrently() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(options(&profiles));
    let (close, gate) = watch::channel(false);
    *lock(&engine.close_gate) = Some(gate);
    pool.context_for("work/team", None).await.unwrap();
    let first = pool.clear_profile("work/team");
    let second = pool.clear_profile("work/team");
    settle().await;
    assert!(profiles.path().join("work%2Fteam").exists());
    close.send_replace(true);
    let (first, second) = tokio::join!(first, second);
    first.unwrap();
    second.unwrap();
    assert_eq!(engine.person(0).closes(), 1);
    assert!(!profiles.path().join("work%2Fteam").exists());
    pool.close().await;
}

#[tokio::test]
async fn opens_a_profile_requested_during_its_clear_only_after_the_storage_is_deleted() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(options(&profiles));
    let (close, gate) = watch::channel(false);
    *lock(&engine.close_gate) = Some(gate);
    pool.context_for("work/team", None).await.unwrap();
    let clearing = pool.clear_profile("work/team");
    let reopening = pool.context_for("work/team", None);
    settle().await;
    assert_eq!(lock(&engine.persistent).len(), 1);
    close.send_replace(true);
    let (cleared, reopened) = tokio::join!(clearing, reopening);
    cleared.unwrap();
    reopened.unwrap();
    let kept: Vec<bool> = lock(&engine.persistent).iter().map(|run| run.2).collect();
    assert_eq!(kept, [false, false]);
    pool.close().await;
}

#[tokio::test]
async fn never_retries_a_failed_launch_with_the_sandbox_disabled() {
    for profile in [INCOGNITO_BROWSER_PROFILE_ID, "default"] {
        let profiles = TempDir::new().unwrap();
        let (engine, pool) = pool(options(&profiles));
        lock(&engine.failures).push("sandbox unavailable");
        let opened = pool.context_for(profile, None).await;
        assert_eq!(refused(opened), "sandbox unavailable");
        let mut launches = lock(&engine.launches).clone();
        let persistent = lock(&engine.persistent).clone();
        launches.extend(persistent.into_iter().map(|(_, launch, _)| launch));
        assert_eq!(launches.len(), 1);
        assert!(launches[0].chromium_sandbox);
        pool.close().await;
    }
}

#[tokio::test]
async fn allows_only_an_explicit_sandbox_opt_out() {
    let profiles = TempDir::new().unwrap();
    let env = [("ORTRES_SERVER_BROWSER_SANDBOX", "0")];
    let env = env.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let (engine, pool) = pool(ServerBrowserContextsOptions {
        env: Some(env.into()),
        ..options(&profiles)
    });
    let opened = pool.context_for(INCOGNITO_BROWSER_PROFILE_ID, None).await;
    opened.unwrap();
    assert!(!lock(&engine.launches)[0].chromium_sandbox);
    pool.close().await;
}

#[tokio::test]
async fn retries_a_failed_startup_on_a_later_request_with_sandboxing_still_enabled() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(options(&profiles));
    lock(&engine.failures).push("executable unavailable");
    let opened = pool.context_for("default", Some("agent")).await;
    assert_eq!(refused(opened), "executable unavailable");
    pool.context_for("default", Some("agent")).await.unwrap();
    let launches = lock(&engine.launches).clone();
    assert_eq!(launches.len(), 2);
    assert!(launches[1].chromium_sandbox);
    pool.close().await;
}

#[tokio::test]
async fn cleans_up_a_browser_whose_launch_finishes_during_shutdown_and_rejects_future_work() {
    let profiles = TempDir::new().unwrap();
    let (engine, pool) = pool(options(&profiles));
    let (launch, gate) = watch::channel(false);
    *lock(&engine.launch_gate) = Some(gate);
    let opening = pool.context_for("default", Some("agent"));
    let closing = pool.close();
    settle().await;
    launch.send_replace(true);
    let (opened, ()) = tokio::join!(opening, closing);
    assert_eq!(refused(opened), CLOSED_MESSAGE);
    let opened = pool.context_for("default", Some("agent")).await;
    assert_eq!(refused(opened), CLOSED_MESSAGE);
    refused(pool.scratch_page().await);
    pool.close().await;
    let browser = engine.browser(0);
    assert_eq!(browser.closes(), 1);
    assert!(browser.created(0).closes() > 0);
}
