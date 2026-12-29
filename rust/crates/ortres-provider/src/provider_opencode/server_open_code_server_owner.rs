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

use ortres_shared::host_process;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;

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
pub type PrepareEnvironment = Arc<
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
    pub prepare_environment: Option<PrepareEnvironment>,
    /// When this changes, an idle server is replaced so new sessions see the new environment.
    pub environment_key: Option<EnvironmentKeyFn>,
    pub verify: Option<String>,
}

/// Runs the environment's finalizer when the server process is let go.
struct EnvironmentRelease(Box<dyn Fn() + Send + Sync>);

impl Drop for EnvironmentRelease {
    fn drop(&mut self) {
        (self.0)();
    }
}

struct RunningServer {
    process: OpenCodeServerProcess,
    /// Tells this process from a later one with the same url.
    generation: u64,
    release_environment: Option<EnvironmentRelease>,
}

#[derive(Default)]
struct OpenCodeServerOwnerState {
    server: Option<RunningServer>,
    starts: u64,
    borrowers: u64,
    environment_key: Option<String>,
    idle_close: Option<JoinHandle<()>>,
    exit_watcher: Option<JoinHandle<()>>,
    closed: bool,
}

/// `OpenCodeServerOwner` service: one shared server process, closed after an idle TTL.
pub struct OpenCodeServerOwner {
    input: OpenCodeServerOwnerInput,
    start: StartServerProcessFn,
    wait_exit: WaitExitFn,
    is_running: IsRunningFn,
    close_server: CloseServerFn,
    idle_ttl: Duration,
    /// The TS semaphore: held across starting and closing a process.
    state: Mutex<OpenCodeServerOwnerState>,
}

/// An owner let go without `close_owner` still stops its server. The exit watcher holds the
/// process for as long as it runs, so nothing else would.
impl Drop for OpenCodeServerOwner {
    fn drop(&mut self) {
        let state = self.state.get_mut();
        cancel_idle_close(state);
        if let Some(watcher) = state.exit_watcher.take() {
            watcher.abort();
        }
        if let Some(server) = state.server.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let close = (self.close_server)(&server.process);
            runtime.spawn(async move {
                close.await;
                drop(server.release_environment);
            });
        }
    }
}

/// One `withServer` borrow; a dropped caller still gives it back.
struct Borrow {
    owner: Option<Arc<OpenCodeServerOwner>>,
    generation: u64,
}

impl Drop for Borrow {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            let generation = self.generation;
            tokio::spawn(async move { owner.release_server(generation).await });
        }
    }
}

fn cancel_idle_close(state: &mut OpenCodeServerOwnerState) {
    if let Some(timer) = state.idle_close.take() {
        timer.abort();
    }
}

impl OpenCodeServerOwner {
    pub fn make(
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
            idle_ttl: OPENCODE_SERVER_IDLE_TTL,
            state: Mutex::default(),
        }
    }

    async fn close_current(&self, state: &mut OpenCodeServerOwnerState) {
        let Some(server) = state.server.take() else {
            return;
        };
        let close = (self.close_server)(&server.process);
        // A cancelled caller must not leave the process half closed.
        let _ = tokio::spawn(async move {
            close.await;
            drop(server.release_environment);
        })
        .await;
    }

    async fn acquire_server(
        self: &Arc<Self>,
    ) -> Result<(OpenCodeServerProcess, u64), OpenCodeRuntimeError> {
        let mut state = self.state.lock().await;
        if state.closed {
            return Err(OpenCodeRuntimeError::new(
                "OpenCodeServerOwner.acquireServer",
                "OpenCode server owner is closed.".to_string(),
            ));
        }
        cancel_idle_close(&mut state);
        let environment_key = match &self.input.environment_key {
            Some(key) => Some(key().await),
            None => None,
        };
        if let Some(server) = &state.server {
            let stale = state.borrowers == 0 && environment_key != state.environment_key;
            if !stale && (self.is_running)(&server.process).await {
                let current = (server.process.clone(), server.generation);
                state.borrowers += 1;
                return Ok(current);
            }
            self.close_current(&mut state).await;
        }

        let (environment, release_environment) = match &self.input.prepare_environment {
            Some(prepare) => {
                let base = self
                    .input
                    .environment
                    .clone()
                    .unwrap_or_else(|| host_process::environment().into_iter().collect());
                let (environment, release) = prepare(base).await;
                (Some(environment), Some(EnvironmentRelease(release)))
            }
            None => (self.input.environment.clone(), None),
        };
        let process = (self.start)(
            self.input.binary_path.clone(),
            self.input.directory.clone(),
            self.input.server_password.clone(),
            environment,
            self.input.verify.clone(),
        )
        .await?;
        state.starts += 1;
        let generation = state.starts;
        state.server = Some(RunningServer {
            process: process.clone(),
            generation,
            release_environment,
        });
        state.borrowers = 1;
        state.environment_key = environment_key;
        state.exit_watcher = Some(self.watch_server_exit(&process, generation));
        Ok((process, generation))
    }

    fn watch_server_exit(
        self: &Arc<Self>,
        process: &OpenCodeServerProcess,
        generation: u64,
    ) -> JoinHandle<()> {
        let exit = (self.wait_exit)(process);
        let owner = Arc::downgrade(self);
        tokio::spawn(async move {
            exit.await;
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let mut state = owner.state.lock().await;
            if state.server.as_ref().map(|server| server.generation) != Some(generation) {
                return;
            }
            cancel_idle_close(&mut state);
            owner.close_current(&mut state).await;
        })
    }

    async fn release_server(self: &Arc<Self>, generation: u64) {
        let mut state = self.state.lock().await;
        if state.server.as_ref().map(|server| server.generation) != Some(generation) {
            return;
        }
        state.borrowers = state.borrowers.saturating_sub(1);
        if state.borrowers > 0 {
            return;
        }
        cancel_idle_close(&mut state);
        let owner = Arc::downgrade(self);
        let idle_ttl = self.idle_ttl;
        state.idle_close = Some(tokio::spawn(async move {
            tokio::time::sleep(idle_ttl).await;
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let mut state = owner.state.lock().await;
            if state.server.as_ref().map(|server| server.generation) != Some(generation)
                || state.borrowers > 0
            {
                return;
            }
            state.idle_close = None;
            owner.close_current(&mut state).await;
        }));
    }

    /// `withServer`: acquire, use, always release.
    pub async fn with_server<F, Fut, A, E>(
        self: &Arc<Self>,
        use_server: F,
    ) -> Result<A, TreeError<E>>
    where
        F: FnOnce(OpenCodeServerProcess) -> Fut,
        Fut: Future<Output = Result<A, E>>,
    {
        let (server, generation) = self.acquire_server().await.map_err(TreeError::Runtime)?;
        let mut borrow = Borrow {
            owner: Some(Arc::clone(self)),
            generation,
        };
        let result = use_server(server).await;
        self.release_server(generation).await;
        borrow.owner = None;
        result.map_err(TreeError::Use)
    }

    /// The owner scope's finalizer.
    pub async fn close_owner(&self) {
        let mut state = self.state.lock().await;
        state.closed = true;
        self.end_server(&mut state).await;
    }

    /// Ends the server when its instance is replaced. A session that is still open may start
    /// another one, as in Node, whose owner starts servers after its scope has closed.
    pub async fn stop_server(&self) {
        let mut state = self.state.lock().await;
        self.end_server(&mut state).await;
    }

    async fn end_server(&self, state: &mut OpenCodeServerOwnerState) {
        cancel_idle_close(state);
        if let Some(watcher) = state.exit_watcher.take() {
            watcher.abort();
        }
        state.borrowers = 0;
        self.close_current(state).await;
    }

    /// `server.exitCode` of a lent process.
    pub fn exit_code(
        &self,
        server: &OpenCodeServerProcess,
    ) -> Pin<Box<dyn Future<Output = i64> + Send>> {
        (self.wait_exit)(server)
    }

    pub async fn borrower_count(&self) -> u64 {
        self.state.lock().await.borrowers
    }

    pub async fn current_server(&self) -> Option<OpenCodeServerProcess> {
        let state = self.state.lock().await;
        state.server.as_ref().map(|server| server.process.clone())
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

/// `layer`: builds an owner over the injected runtime slices.
pub fn layer(
    input: OpenCodeServerOwnerInput,
    start: StartServerProcessFn,
    wait_exit: WaitExitFn,
    is_running: IsRunningFn,
    close_server: CloseServerFn,
) -> Arc<OpenCodeServerOwner> {
    Arc::new(OpenCodeServerOwner::make(
        input,
        start,
        wait_exit,
        is_running,
        close_server,
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use tokio::sync::Notify;

    use super::*;

    #[derive(Default)]
    struct FakeRuntime {
        starts: AtomicUsize,
        closes: AtomicUsize,
        fail_next_start: AtomicBool,
        hang_first_start: AtomicBool,
        first_start_entered: Notify,
        first_start_closed: Arc<Notify>,
        closed: Notify,
        running: StdMutex<Vec<bool>>,
        environments: StdMutex<Vec<Option<ProcessEnv>>>,
    }

    /// The finalizer of a start that never finishes.
    struct NotifyOnDrop(Arc<Notify>);

    impl Drop for NotifyOnDrop {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    impl FakeRuntime {
        fn owner(self: &Arc<Self>, input: OpenCodeServerOwnerInput) -> OpenCodeServerOwner {
            let starting = Arc::clone(self);
            let start: StartServerProcessFn = Arc::new(move |_, _, _, environment, _| {
                let runtime = Arc::clone(&starting);
                Box::pin(async move {
                    runtime.environments.lock().unwrap().push(environment);
                    if runtime.fail_next_start.swap(false, Ordering::SeqCst) {
                        return Err(OpenCodeRuntimeError::new(
                            "startOpenCodeServerProcess",
                            "start failed".to_string(),
                        ));
                    }
                    let index = runtime.starts.fetch_add(1, Ordering::SeqCst) + 1;
                    runtime.running.lock().unwrap().push(true);
                    if runtime.hang_first_start.swap(false, Ordering::SeqCst) {
                        let _finalizer = NotifyOnDrop(runtime.first_start_closed.clone());
                        runtime.first_start_entered.notify_one();
                        std::future::pending::<()>().await;
                    }
                    Ok(OpenCodeServerProcess {
                        url: format!("http://127.0.0.1:{index}"),
                        server_password: None,
                        version: "1.14.19".to_string(),
                    })
                })
            });
            let closing = Arc::clone(self);
            let close: CloseServerFn = Arc::new(move |_| {
                let runtime = Arc::clone(&closing);
                Box::pin(async move {
                    runtime.closes.fetch_add(1, Ordering::SeqCst);
                    runtime.closed.notify_one();
                })
            });
            let probing = Arc::clone(self);
            let is_running: IsRunningFn = Arc::new(move |server| {
                let index: usize = server.url.rsplit(':').next().unwrap().parse().unwrap();
                let running = probing.running.lock().unwrap()[index - 1];
                Box::pin(async move { running })
            });
            let wait_exit: WaitExitFn = Arc::new(|_| Box::pin(std::future::pending()));
            OpenCodeServerOwner::make(input, start, wait_exit, is_running, close)
        }
    }

    fn input() -> OpenCodeServerOwnerInput {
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

    async fn url_of(owner: &Arc<OpenCodeServerOwner>) -> Result<String, TreeError<String>> {
        owner
            .with_server(|server| async move { Ok::<_, String>(server.url) })
            .await
    }

    fn env(entries: &[(&str, &str)]) -> ProcessEnv {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), Some((*value).to_string())))
            .collect()
    }

    #[tokio::test]
    async fn shares_concurrent_borrowers_and_closes_after_the_idle_ttl() {
        let runtime = Arc::new(FakeRuntime::default());
        let held = Arc::new(AtomicUsize::new(0));
        // Stands in for a gateway credential: held exactly as long as the process.
        let holding = Arc::clone(&held);
        let prepare: PrepareEnvironment = Arc::new(move |mut environment| {
            let held = Arc::clone(&holding);
            Box::pin(async move {
                let token = held.fetch_add(1, Ordering::SeqCst) + 1;
                environment.insert("TOKEN".to_string(), Some(token.to_string()));
                let release: Box<dyn Fn() + Send + Sync> = Box::new(move || {
                    held.fetch_sub(1, Ordering::SeqCst);
                });
                (environment, release)
            })
        });
        let mut owner = runtime.owner(OpenCodeServerOwnerInput {
            environment: Some(env(&[("BASE", "1")])),
            prepare_environment: Some(prepare),
            ..input()
        });
        owner.idle_ttl = Duration::from_millis(1);
        let owner = Arc::new(owner);
        // Both borrow before either returns, so neither release starts the TTL early.
        let both = tokio::sync::Barrier::new(2);
        let use_server = || {
            owner.with_server(|server| {
                let both = &both;
                async move {
                    both.wait().await;
                    Ok::<_, String>(server.url)
                }
            })
        };
        let (first, second) = futures::join!(use_server(), use_server());
        assert_eq!(first.unwrap(), "http://127.0.0.1:1");
        assert_eq!(second.unwrap(), "http://127.0.0.1:1");
        assert_eq!(runtime.starts.load(Ordering::SeqCst), 1);
        assert_eq!(
            *runtime.environments.lock().unwrap(),
            [Some(env(&[("BASE", "1"), ("TOKEN", "1")]))]
        );
        runtime.closed.notified().await;
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
        // Taking the state lock waits for the close, finalizer included, to finish.
        assert_eq!(owner.current_server().await, None);
        assert_eq!(held.load(Ordering::SeqCst), 0);
    }

    // A linked inference server can become ready, or change, after the shared process started.
    #[tokio::test]
    async fn replaces_an_idle_process_whose_environment_key_changed_but_not_a_borrowed_one() {
        let runtime = Arc::new(FakeRuntime::default());
        let key = Arc::new(StdMutex::new("unmanaged".to_string()));
        let reading = Arc::clone(&key);
        let environment_key: EnvironmentKeyFn = Arc::new(move || {
            let value = reading.lock().unwrap().clone();
            Box::pin(async move { value })
        });
        let owner = Arc::new(runtime.owner(OpenCodeServerOwnerInput {
            environment_key: Some(environment_key),
            ..input()
        }));
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:1");
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:1");
        *key.lock().unwrap() = "managed:rtx".to_string();
        let borrowed = owner
            .with_server(|server| {
                let (owner, key) = (&owner, &key);
                async move {
                    assert_eq!(server.url, "http://127.0.0.1:2");
                    *key.lock().unwrap() = "managed:spark1".to_string();
                    url_of(owner).await
                }
            })
            .await
            .unwrap();
        assert_eq!(borrowed, "http://127.0.0.1:2");
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:3");
        owner.close_owner().await;
        assert_eq!(runtime.starts.load(Ordering::SeqCst), 3);
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn retries_a_failed_start_and_closes_on_owner_scope_shutdown() {
        let runtime = Arc::new(FakeRuntime::default());
        runtime.fail_next_start.store(true, Ordering::SeqCst);
        let owner = Arc::new(runtime.owner(input()));
        assert!(url_of(&owner).await.is_err());
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:1");
        owner.close_owner().await;
        assert_eq!(runtime.starts.load(Ordering::SeqCst), 1);
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_stopped_server_is_started_again_but_not_that_of_a_closed_owner() {
        let runtime = Arc::new(FakeRuntime::default());
        let owner = Arc::new(runtime.owner(input()));
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:1");
        owner.stop_server().await;
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:2");
        owner.close_owner().await;
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 2);
        assert!(url_of(&owner).await.is_err());
    }

    #[tokio::test]
    async fn replaces_a_dead_cached_process_before_its_exit_watcher_runs() {
        let runtime = Arc::new(FakeRuntime::default());
        let owner = Arc::new(runtime.owner(input()));
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:1");
        runtime.running.lock().unwrap()[0] = false;
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:2");
        assert_eq!(runtime.starts.load(Ordering::SeqCst), 2);
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_owner_dropped_without_being_closed_stops_its_server() {
        let runtime = Arc::new(FakeRuntime::default());
        let owner = Arc::new(runtime.owner(input()));
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:1");
        drop(owner);
        runtime.closed.notified().await;
        assert_eq!(runtime.closes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cleans_up_an_interrupted_startup_and_allows_a_retry() {
        let runtime = Arc::new(FakeRuntime::default());
        runtime.hang_first_start.store(true, Ordering::SeqCst);
        let owner = Arc::new(runtime.owner(input()));
        let borrowing = Arc::clone(&owner);
        let first_borrower = tokio::spawn(async move { url_of(&borrowing).await });
        runtime.first_start_entered.notified().await;
        first_borrower.abort();
        runtime.first_start_closed.notified().await;
        assert_eq!(url_of(&owner).await.unwrap(), "http://127.0.0.1:2");
    }
}
