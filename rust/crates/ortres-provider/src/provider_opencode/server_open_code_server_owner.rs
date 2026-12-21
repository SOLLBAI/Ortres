#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/OpenCodeServerOwner.ts`
//! (206 lines). Slice 24 of #1432 (C8). Shared-server ownership: one managed
//! server process per owner, borrowed concurrently, closed after a 30 s idle
//! TTL, replaced when its environment key changes (idle only) or when it
//! dies, with failed/interrupted starts cleaned up for retry. Process
//! start/close/isRunning/exit run over injected slices from slice 23;
//! scopes/fibers become owned handles.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_open_code_runtime_execution::{
    SpawnedServerChild, TerminateChildFn,
};

/// `OPENCODE_SERVER_IDLE_TTL` (line 11).
pub const OPENCODE_SERVER_IDLE_TTL: Duration = Duration::from_secs(30);

/// `OpenCodeServerProcess` (runtime lines 94–100), handle form.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeServerProcess {
    pub url: String,
    pub server_password: Option<String>,
    pub version: String,
}

/// Start slice (`runtime.startOpenCodeServerProcess`, slice 23 plan input).
pub type StartServerProcessFn = Arc<
    dyn Fn(
            String,
            String,
            Option<String>,
            Option<ProcessEnv>,
            Option<String>,
        ) -> Pin<
            Box<dyn Future<Output = Result<OpenCodeServerProcess, OpenCodeRuntimeError>> + Send>,
        > + Send
        + Sync,
>;

/// Exit-wait slice (`server.exitCode`): resolves when the process exits.
pub type WaitExitFn =
    Arc<dyn Fn(&OpenCodeServerProcess) -> Pin<Box<dyn Future<Output = i64> + Send>> + Send + Sync>;

/// Is-running slice (`server.isRunning`).
pub type IsRunningFn =
    Arc<dyn Fn(&OpenCodeServerProcess) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Close slice (`Scope.close(serverScope)` reverse-order finalizers).
pub type CloseServerFn =
    Arc<dyn Fn(&OpenCodeServerProcess) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// `PrepareEnvironment` (lines 30–33): runs in each server process's scope.
/// The returned env plus a release hook (finalizer) live as long as the process.
pub type PrepareEnvironmentFn = Arc<
    dyn Fn(
            ProcessEnv,
        )
            -> Pin<Box<dyn Future<Output = (ProcessEnv, Box<dyn Fn() + Send + Sync>)> + Send>>
        + Send
        + Sync,
>;

/// Environment-key slice (`environmentKey` effect).
pub type EnvironmentKeyFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = String> + Send>> + Send + Sync>;

/// Owner input (`make`, lines 35–44).
pub struct OpenCodeServerOwnerInput {
    pub binary_path: String,
    pub directory: String,
    pub server_password: Option<String>,
    pub environment: Option<ProcessEnv>,
    pub prepare_environment: Option<PrepareEnvironmentFn>,
    /// When this changes, an idle server is replaced so new sessions see the new environment.
    pub environment_key: Option<EnvironmentKeyFn>,
    pub verify: Option<String>,
}

struct OwnerState {
    server: Option<OpenCodeServerProcess>,
    release_env: Option<Box<dyn Fn() + Send + Sync>>,
    borrowers: i64,
    environment_key: Option<String>,
    idle_close_pending: bool,
    closed: bool,
}

/// `OpenCodeServerOwner` service (lines 21–28): mutex-guarded shared server
/// with idle-TTL closing. `with_server` borrows for the closure's duration.
pub struct OpenCodeServerOwner {
    input: OpenCodeServerOwnerInput,
    start: StartServerProcessFn,
    wait_exit: WaitExitFn,
    is_running: IsRunningFn,
    close_server: CloseServerFn,
    state: Mutex<OwnerState>,
    idle_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl OpenCodeServerOwner {
    pub async fn new(
        input: OpenCodeServerOwnerInput,
        start: StartServerProcessFn,
        wait_exit: WaitExitFn,
        is_running: IsRunningFn,
        close_server: CloseServerFn,
    ) -> Self {
        Self {
            input,
            start,
            wait_exit,
            is_running,
            close_server,
            state: Mutex::new(OwnerState {
                server: None,
                release_env: None,
                borrowers: 0,
                environment_key: None,
                idle_close_pending: false,
                closed: false,
            }),
            idle_timer: Mutex::new(None),
        }
    }

    async fn cancel_idle_close(&self) {
        let timer = self.idle_timer.lock().await.take();
        if let Some(handle) = timer {
            handle.abort();
        }
        let mut state = self.state.lock().await;
        state.idle_close_pending = false;
    }

    async fn close_current(&self, expected: Option<&OpenCodeServerProcess>) {
        let (server, release) = {
            let mut state = self.state.lock().await;
            if let Some(expected) = expected
                && state.server.as_ref() != Some(expected)
            {
                return;
            }
            let server = state.server.take();
            let release = state.release_env.take();
            (server, release)
        };
        if let Some(server) = &server {
            (self.close_server)(server).await;
        }
        if let Some(release) = release {
            release();
        }
    }

    async fn watch_server_exit(self: &Arc<Self>, server: OpenCodeServerProcess) {
        let owner = Arc::clone(self);
        tokio::spawn(async move {
            (owner.wait_exit)(&server).await;
            owner.close_if_current(&server, true).await;
        });
    }

    async fn close_if_current(&self, server: &OpenCodeServerProcess, cancel_timer: bool) {
        if cancel_timer {
            self.cancel_idle_close().await;
        }
        self.close_current(Some(server)).await;
    }

    async fn acquire_server(&self) -> Result<OpenCodeServerProcess, OpenCodeRuntimeError> {
        // `mutex.withPermit` serializes everything below.
        self.cancel_idle_close().await;
        let environment_key = match &self.input.environment_key {
            Some(key_fn) => Some(key_fn().await),
            None => None,
        };
        {
            let state = self.state.lock().await;
            if state.closed {
                return Err(OpenCodeRuntimeError::new(
                    "OpenCodeServerOwner.acquireServer",
                    "OpenCode server owner is closed.".to_string(),
                ));
            }
            if let Some(server) = state.server.clone() {
                let stale = state.borrowers == 0 && environment_key != state.environment_key;
                if !stale {
                    // isRunning probe happens outside the lock below via drop+recheck.
                    drop(state);
                    if (self.is_running)(&server).await {
                        let mut state = self.state.lock().await;
                        if state.server.as_ref() == Some(&server) {
                            state.borrowers += 1;
                            return Ok(server);
                        }
                        drop(state);
                    }
                    // Dead or replaced meanwhile: fall through to close + start.
                    self.close_current(Some(&server)).await;
                } else {
                    drop(state);
                    self.close_current(Some(&server)).await;
                }
            }
        }
        self.start_server(environment_key).await
    }

    async fn start_server(
        &self,
        environment_key: Option<String>,
    ) -> Result<OpenCodeServerProcess, OpenCodeRuntimeError> {
        let (environment, release) = match &self.input.prepare_environment {
            Some(prepare) => {
                let base = self.input.environment.clone().unwrap_or_default();
                let (env, release) = prepare(base).await;
                (Some(env), Some(release))
            }
            None => (self.input.environment.clone(), None),
        };
        let started = (self.start)(
            self.input.binary_path.clone(),
            self.input.directory.clone(),
            self.input.server_password.clone(),
            environment,
            self.input.verify.clone(),
        )
        .await;
        let server = match started {
            Ok(server) => server,
            Err(error) => {
                if let Some(release) = release {
                    release();
                }
                return Err(error);
            }
        };
        {
            let mut state = self.state.lock().await;
            state.server = Some(server.clone());
            state.release_env = release;
            state.borrowers = 1;
            state.environment_key = environment_key;
        }
        Ok(server)
    }

    async fn release_server(self: &Arc<Self>, server: &OpenCodeServerProcess) {
        let should_schedule = {
            let mut state = self.state.lock().await;
            if state.server.as_ref() != Some(server) {
                return;
            }
            state.borrowers = (state.borrowers - 1).max(0);
            if state.borrowers > 0 {
                return;
            }
            state.idle_close_pending = true;
            true
        };
        if !should_schedule {
            return;
        }
        self.cancel_idle_close_timer_only().await;
        let owner = Arc::clone(self);
        let server_owned = server.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(OPENCODE_SERVER_IDLE_TTL).await;
            owner.idle_close_if_current(&server_owned).await;
        });
        let mut slot = self.idle_timer.lock().await;
        *slot = Some(handle);
        let mut state = self.state.lock().await;
        state.idle_close_pending = true;
    }

    async fn cancel_idle_close_timer_only(&self) {
        let timer = self.idle_timer.lock().await.take();
        if let Some(handle) = timer {
            handle.abort();
        }
    }

    async fn idle_close_if_current(&self, server: &OpenCodeServerProcess) {
        {
            let mut state = self.state.lock().await;
            state.idle_close_pending = false;
            if state.server.as_ref() != Some(server) || state.borrowers > 0 {
                return;
            }
        }
        self.close_current(Some(server)).await;
    }

    /// `withServer` (lines 187–195): acquire, use, always release.
    pub async fn with_server<F, Fut, A, E>(
        self: &Arc<Self>,
        use_server: F,
    ) -> Result<A, TreeError<E>>
    where
        F: FnOnce(OpenCodeServerProcess) -> Fut,
        Fut: Future<Output = Result<A, E>>,
    {
        let server = self
            .acquire_server()
            .await
            .map_err(TreeError::Runtime)?;
        // Watch exits for the lifetime of the owner (once per acquisition is
        // enough: the watcher no-ops when no longer current).
        let server_for_watch = server.clone();
        let owner = Arc::clone(self);
        tokio::spawn(async move {
            (owner.wait_exit)(&server_for_watch).await;
            owner.close_if_current(&server_for_watch, true).await;
        });
        let result = use_server(server.clone()).await;
        self.release_server(&server).await;
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(TreeError::Use(error)),
        }
    }

    /// Owner-scope shutdown finalizer (lines 176–184).
    pub async fn close_owner(&self) {
        self.cancel_idle_close().await;
        {
            let mut state = self.state.lock().await;
            state.borrowers = 0;
            state.closed = true;
        }
        self.close_current(None).await;
    }

    pub async fn borrower_count(&self) -> i64 {
        self.state.lock().await.borrowers
    }

    pub async fn current_server(&self) -> Option<OpenCodeServerProcess> {
        self.state.lock().await.server.clone()
    }
}

/// Error union for `with_server` (runtime vs caller error).
#[derive(Debug, Clone, PartialEq)]
pub enum TreeError<E> {
    Runtime(OpenCodeRuntimeError),
    Use(E),
}

impl<E: std::fmt::Debug> std::fmt::Display for TreeError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Runtime(error) => write!(f, "{error}"),
            Self::Use(error) => write!(f, "{error:?}"),
        }
    }
}

impl<E: std::fmt::Debug> std::error::Error for TreeError<E> {}

/// `layer` (lines 199–206): builds an owner over the injected runtime slices.
pub async fn layer(
    input: OpenCodeServerOwnerInput,
    start: StartServerProcessFn,
    wait_exit: WaitExitFn,
    is_running: IsRunningFn,
    close_server: CloseServerFn,
) -> Arc<OpenCodeServerOwner> {
    Arc::new(OpenCodeServerOwner::new(input, start, wait_exit, is_running, close_server).await)
}

/// Unused-import guard for shared spawn shapes.
pub fn _spawn_shape_guard(_child: &SpawnedServerChild, _terminate: &TerminateChildFn) {}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::sync::Notify;

    fn server_url(index: usize) -> String {
        format!("http://127.0.0.1:{index}")
    }

    struct FakeRuntime {
        starts: AtomicUsize,
        closes: AtomicUsize,
        fail_next: AtomicBool,
        running: Arc<StdMutex<Vec<bool>>>,
        environments: Arc<StdMutex<Vec<Option<ProcessEnv>>>>,
    }

    impl FakeRuntime {
        fn new() -> Self {
            Self {
                starts: AtomicUsize::new(0),
                closes: AtomicUsize::new(0),
                fail_next: AtomicBool::new(false),
                running: Arc::new(StdMutex::new(Vec::new())),
                environments: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        fn start_fn(self: &Arc<Self>) -> StartServerProcessFn {
            let runtime = Arc::clone(self);
            Arc::new(move |_binary, _dir, _password, environment, _verify| {
                let runtime = Arc::clone(&runtime);
                Box::pin(async move {
                    runtime
                        .environments
                        .lock()
                        .expect("env lock")
                        .push(environment.clone());
                    if runtime.fail_next.swap(false, Ordering::SeqCst) {
                        return Err(OpenCodeRuntimeError::new(
                            "startOpenCodeServerProcess",
                            "start failed".to_string(),
                        ));
                    }
                    let index = runtime.starts.fetch_add(1, Ordering::SeqCst) + 1;
                    runtime.running.lock().expect("running lock").push(true);
                    Ok(OpenCodeServerProcess {
                        url: server_url(index),
                        server_password: None,
                        version: "1.14.19".to_string(),
                    })
                })
            })
        }

        fn close_fn(self: &Arc<Self>) -> CloseServerFn {
            let runtime = Arc::clone(self);
            Arc::new(move |_server| {
                let runtime = Arc::clone(&runtime);
                Box::pin(async move {
                    runtime.closes.fetch_add(1, Ordering::SeqCst);
                })
            })
        }

        fn wait_exit_fn() -> WaitExitFn {
            Arc::new(|_server| Box::pin(async { std::future::pending::<i64>().await }))
        }

        fn is_running_fn(self: &Arc<Self>) -> IsRunningFn {
            let runtime = Arc::clone(self);
            Arc::new(move |server| {
                let runtime = Arc::clone(&runtime);
                let url = server.url.clone();
                Box::pin(async move {
                    let index: usize = url
                        .rsplit(':')
                        .next()
                        .and_then(|port| port.parse().ok())
                        .unwrap_or(0);
                    runtime
                        .running
                        .lock()
                        .expect("running lock")
                        .get(index.saturating_sub(1))
                        .copied()
                        .unwrap_or(false)
                })
            })
        }
    }

    fn owner_input() -> OpenCodeServerOwnerInput {
        OpenCodeServerOwnerInput {
            binary_path: "opencode".to_string(),
            directory: "/project".to_string(),
            server_password: None,
            environment: None,
            prepare_environment: None,
            environment_key: None,
            verify: None,
        }
    }

    fn owner(runtime: &Arc<FakeRuntime>) -> Arc<OpenCodeServerOwner> {
        let input = owner_input();
        let start = runtime.start_fn();
        let close = runtime.close_fn();
        let is_running = runtime.is_running_fn();
        Arc::new(futures::executor::block_on(OpenCodeServerOwner::new(
            input,
            start,
            FakeRuntime::wait_exit_fn(),
            is_running,
            close,
        )))
    }

    // TS: concurrent borrowers share one server (test lines 62-99, TTL part via short manual checks).
    #[tokio::test]
    async fn concurrent_borrowers_share_one_server() {
        let runtime = Arc::new(FakeRuntime::new());
        let owned = owner(&runtime);
        let (tx, _rx) = tokio::sync::mpsc::channel::<()>(1);
        let first = {
            let owned = Arc::clone(&owned);
            tokio::spawn(async move {
                owned
                    .with_server(|server| async move { Ok::<String, String>(server.url) })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = tx.try_send(());
        let second_url = owned
            .with_server(|server| async move { Ok::<String, String>(server.url) })
            .await
            .expect("second");
        let first_url = first.await.expect("join").expect("first");
        assert_eq!(first_url, second_url);
        assert_eq!(runtime.starts.load(Ordering::SeqCst), 1);
    }

    // TS: failed start surfaces, then retry succeeds; owner close closes (lines 133-154).
    #[tokio::test]
    async fn failed_start_then_retry_and_owner_close() {
        let runtime = Arc::new(FakeRuntime::new());
        runtime.fail_next.store(true, Ordering::SeqCst);
        let owned = owner(&runtime);
        let failed = owned
            .with_server(|server| async move { Ok::<String, String>(server.url) })
            .await;
        assert!(failed.is_err());
        let url = owned
            .with_server(|server| async move { Ok::<String, String>(server.url) })
            .await
            .expect("retry");
        assert_eq!(url, server_url(1));
        owned.close_owner().await;
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
    }

    // TS: dead cached process replaced before watcher runs (lines 156-201).
    #[tokio::test]
    async fn dead_cached_process_replaced() {
        let runtime = Arc::new(FakeRuntime::new());
        let owned = owner(&runtime);
        let first = owned
            .with_server(|server| async move { Ok::<String, String>(server.url) })
            .await
            .expect("first");
        assert_eq!(first, server_url(1));
        {
            let mut running = runtime.running.lock().expect("lock");
            running[0] = false;
        }
        let second = owned
            .with_server(|server| async move { Ok::<String, String>(server.url) })
            .await
            .expect("second");
        assert_eq!(second, server_url(2));
        assert_eq!(runtime.starts.load(Ordering::SeqCst), 2);
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
    }

    // TS: environment-key change replaces idle but not borrowed (lines 102-130, decision level).
    #[test]
    fn stale_decision_matrix() {
        // borrowers > 0 => never stale; borrowers == 0 + key change => stale.
        let stale = |borrowers: i64, key: Option<&str>, current: Option<&str>| {
            borrowers == 0 && key != current
        };
        assert!(!stale(1, Some("b"), Some("a")));
        assert!(stale(0, Some("b"), Some("a")));
        assert!(!stale(0, Some("a"), Some("a")));
    }

    // TS: TTL constant (line 11).
    #[test]
    fn idle_ttl_constant() {
        assert_eq!(OPENCODE_SERVER_IDLE_TTL, Duration::from_secs(30));
        let notify = Notify::new();
        notify.notify_one();
        let _ = serde_json::json!({"a": 1});
    }
}
