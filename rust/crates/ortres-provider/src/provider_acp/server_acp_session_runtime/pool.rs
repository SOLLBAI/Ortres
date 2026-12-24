#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `makeSharedProcessPool` of `packages/provider-acp/src/server/AcpSessionRuntime.ts`: agent
//! processes that several sessions share, one set per launch config.

use std::any::Any;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::provider_acp::server_adapter::acp_completed_turn_should_terminalize_tool::AcpSharedProcessPoolArgs;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpSharedProcessPool, AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::acp_session_scope::{AcpScope, lock};
use crate::server_acp_session_router::{
    AcpClient, AcpError, AcpRoutedSession, AcpRoutedSessionCallbacks, AcpSessionRouter,
    make_acp_session_router,
};
use crate::server_acp_session_runtime::connection::{
    AcpConnectionHooks, AcpInitializeStateRef, AcpRuntimeConnection, CloseDetached,
    spawn_acp_connection,
};
use crate::server_acp_session_runtime::spawn::AcpProcessHost;

/// Sessions one shared process holds at most, so a crash or a slow event loop reaches a bounded
/// number of threads.
const MAX_SESSIONS_PER_SHARED_PROCESS: usize = 200;

/// `spawnAcpConnection`.
pub type AcpOpenConnectionFn = Arc<
    dyn Fn(
            AcpSessionRuntimeOptions,
            AcpProcessHost,
            AcpConnectionHooks,
        ) -> BoxFuture<'static, Result<AcpRuntimeConnection, AcpError>>
        + Send
        + Sync,
>;

/// Agent processes per launch config, shared by refcount; the name keeps instances apart. Kilo
/// keeps MCP servers per working directory by name, so two sessions of one directory would replace
/// each other's servers: unless the flavor opts out, a process never holds two sessions of one
/// directory. m3-native keeps a cwd and MCP servers per session, so it opts out.
pub struct AcpSharedProcesses(Arc<Pool>);

struct Pool {
    args: AcpSharedProcessPoolArgs,
    open: AcpOpenConnectionFn,
    /// Held while a process starts, so sessions that arrive together wait for one instead of
    /// starting one each. A session that leaves does not need it.
    opening: tokio::sync::Mutex<()>,
    state: Mutex<PoolState>,
}

#[derive(Default)]
struct PoolState {
    /// The processes a session can join, by launch key.
    processes: HashMap<String, Vec<Arc<SharedProcess>>>,
    opened: u64,
}

struct SharedProcess {
    key: String,
    router: Arc<AcpSessionRouter>,
    connection: AcpRuntimeConnection,
    initialize_state: AcpInitializeStateRef,
    /// Changes only under the pool's state lock.
    occupancy: Mutex<Occupancy>,
    /// Owns the process. The last holder of a `SharedProcess` stops it.
    scope: CloseDetached,
}

#[derive(Default)]
struct Occupancy {
    sessions: usize,
    /// Live sessions per working directory.
    directories: HashMap<String, usize>,
}

/// One session's place in a process. Dropping it leaves the process, too.
struct Seat {
    pool: Arc<Pool>,
    launch_key: String,
    directory: String,
    shared: Arc<SharedProcess>,
    route: Arc<AcpRoutedSession>,
    left: bool,
}

/// The launch config part of a process key, before its per-process `#n` suffix.
fn launch_key_of_process(shared_process_key: &str) -> &str {
    shared_process_key
        .rsplit_once('#')
        .map_or(shared_process_key, |(launch_key, _)| launch_key)
}

/// Hashed: the launch environment can hold credentials.
fn launch_key(name: &str, options: &AcpSessionRuntimeOptions) -> String {
    let mut launch = json!([
        options.spawn,
        options.client_capabilities,
        options.client_info
    ]);
    // The spawn's cwd is the first session's directory; sessions carry their own, so it is no part
    // of what a process is.
    if let Some(spawn) = launch[0].as_object_mut() {
        spawn.shift_remove("cwd");
    }
    launch.sort_all_objects();
    let digest = Sha256::digest(launch.to_string().as_bytes());
    let hash: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{name}:{hash}")
}

/// Case-folded everywhere: on Windows one directory has many spellings, and elsewhere folding
/// only ever moves a session to another process, never two of one directory together.
fn directory_key(cwd: &str) -> String {
    let absolute = std::path::absolute(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    let text = absolute.to_string_lossy();
    let resolved = if cfg!(windows) {
        text.trim_end_matches(['/', '\\']).to_owned()
    } else {
        ortres_paths::normalize_posix_path(&text)
            .trim_end_matches('/')
            .to_owned()
    };
    resolved.to_lowercase()
}

impl PoolState {
    fn forget(&mut self, launch_key: &str, key: &str) {
        if let Some(processes) = self.processes.get_mut(launch_key) {
            processes.retain(|shared| shared.key != key);
            if processes.is_empty() {
                self.processes.remove(launch_key);
            }
        }
    }
}

impl Pool {
    fn has_room(&self, shared: &SharedProcess, directory: &str) -> bool {
        let occupancy = lock(&shared.occupancy);
        occupancy.sessions < MAX_SESSIONS_PER_SHARED_PROCESS
            && !(self.args.isolate_directories && occupancy.directories.contains_key(directory))
    }

    fn joinable(
        &self,
        state: &PoolState,
        launch_key: &str,
        directory: &str,
    ) -> Option<Arc<SharedProcess>> {
        let processes = state.processes.get(launch_key)?;
        processes
            .iter()
            .find(|shared| self.has_room(shared, directory))
            .cloned()
    }

    /// Counts the session in. `_state` proves the lock: a process that ends or is left meanwhile
    /// either is no longer found, or tells this session too.
    fn seat(
        self: &Arc<Self>,
        _state: &mut PoolState,
        shared: Arc<SharedProcess>,
        launch_key: &str,
        directory: &str,
        callbacks: AcpRoutedSessionCallbacks,
    ) -> Seat {
        {
            let mut occupancy = lock(&shared.occupancy);
            occupancy.sessions += 1;
            *occupancy
                .directories
                .entry(directory.to_owned())
                .or_default() += 1;
        }
        Seat {
            pool: Arc::clone(self),
            launch_key: launch_key.to_owned(),
            directory: directory.to_owned(),
            route: Arc::new(shared.router.register(callbacks)),
            shared,
            left: false,
        }
    }

    async fn acquire(
        self: &Arc<Self>,
        options: &AcpSessionRuntimeOptions,
        host: &AcpProcessHost,
        callbacks: AcpRoutedSessionCallbacks,
    ) -> Result<Seat, AcpError> {
        let launch_key = launch_key(&self.args.name, options);
        let directory = directory_key(&options.cwd);
        let _opening = self.opening.lock().await;
        {
            let mut state = lock(&self.state);
            if let Some(shared) = self.joinable(&state, &launch_key, &directory) {
                return Ok(self.seat(&mut state, shared, &launch_key, &directory, callbacks));
            }
        }
        let ended = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(self.start(&launch_key, options, host, &ended).await?);
        let mut state = lock(&self.state);
        // One that ended while it started was already forgotten.
        if !ended.load(Ordering::SeqCst) {
            state
                .processes
                .entry(launch_key.clone())
                .or_default()
                .push(Arc::clone(&shared));
        }
        Ok(self.seat(&mut state, shared, &launch_key, &directory, callbacks))
    }

    async fn start(
        self: &Arc<Self>,
        launch_key: &str,
        options: &AcpSessionRuntimeOptions,
        host: &AcpProcessHost,
        ended: &Arc<AtomicBool>,
    ) -> Result<SharedProcess, AcpError> {
        let key = {
            let mut state = lock(&self.state);
            state.opened += 1;
            format!("{launch_key}#{}", state.opened)
        };
        // Started outside any session's directory: on Windows a process holds its cwd open, which
        // would keep a worktree from being removed for as long as the process lives.
        let neutral = std::env::temp_dir().to_string_lossy().into_owned();
        let mut launch = options.clone();
        launch.cwd.clone_from(&neutral);
        launch.spawn.cwd = neutral;
        // The process belongs to no single thread.
        launch.agent_scope_thread_id = None;

        let scope = CloseDetached(AcpScope::make());
        let router = Arc::new(make_acp_session_router());
        let hooks = self.hooks(&scope.0, &router, launch_key, &key, ended);
        let connection = match (self.open)(launch, host.clone(), hooks).await {
            Ok(connection) => connection,
            Err(error) => {
                scope.0.close().await;
                return Err(error);
            }
        };
        let client: Arc<dyn AcpClient> = connection.acp.clone();
        router.install(client);
        let installed = Arc::clone(&router);
        scope
            .0
            .add_finalizer(async move { installed.uninstall() })
            .await;
        Ok(SharedProcess {
            key,
            router,
            connection,
            initialize_state: AcpInitializeStateRef::default(),
            occupancy: Mutex::default(),
            scope,
        })
    }

    fn hooks(
        self: &Arc<Self>,
        scope: &AcpScope,
        router: &Arc<AcpSessionRouter>,
        launch_key: &str,
        key: &str,
        ended: &Arc<AtomicBool>,
    ) -> AcpConnectionHooks {
        let callbacks = router.connection_callbacks();
        let refused = Arc::clone(router);
        let router = Arc::clone(router);
        let pool: Weak<Self> = Arc::downgrade(self);
        let (launch_key, key) = (launch_key.to_owned(), key.to_owned());
        let ended = Arc::clone(ended);
        AcpConnectionHooks {
            scope: scope.clone(),
            on_stderr_failure: Arc::new(move |error| {
                let router = Arc::clone(&refused);
                async move { router.terminate(error).await }.boxed()
            }),
            on_termination: Arc::new(move |error| {
                ended.store(true, Ordering::SeqCst);
                if let Some(pool) = pool.upgrade() {
                    lock(&pool.state).forget(&launch_key, &key);
                }
                let router = Arc::clone(&router);
                async move { router.terminate(error).await }.boxed()
            }),
            on_incoming_request: Some(callbacks.on_incoming_request),
            on_outgoing_response_failure: Some(callbacks.on_outgoing_response_failure),
            on_outgoing_response: Some(callbacks.on_outgoing_response),
        }
    }
}

impl Seat {
    /// Whether that was the last session of the process.
    fn leave(&mut self) -> bool {
        if std::mem::replace(&mut self.left, true) {
            return false;
        }
        self.route.release();
        let mut state = lock(&self.pool.state);
        let last = {
            let mut occupancy = lock(&self.shared.occupancy);
            occupancy.sessions -= 1;
            if let Some(left) = occupancy.directories.get_mut(&self.directory) {
                *left -= 1;
                if *left == 0 {
                    occupancy.directories.remove(&self.directory);
                }
            }
            occupancy.sessions == 0
        };
        if last {
            state.forget(&self.launch_key, &self.shared.key);
        }
        last
    }

    async fn close(mut self) {
        if self.leave() {
            self.shared.scope.0.close().await;
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.leave();
    }
}

impl AcpSharedProcesses {
    pub fn new(args: AcpSharedProcessPoolArgs) -> Self {
        Self::with_opener(
            args,
            Arc::new(|options, host, hooks| {
                async move { spawn_acp_connection(&options, &host, hooks).await }.boxed()
            }),
        )
    }

    fn with_opener(args: AcpSharedProcessPoolArgs, open: AcpOpenConnectionFn) -> Self {
        Self(Arc::new(Pool {
            args,
            open,
            opening: tokio::sync::Mutex::default(),
            state: Mutex::default(),
        }))
    }

    /// The pool behind `sharedProcesses` of the runtime options.
    pub fn from_ref(pool: &AcpSharedProcessPoolRef) -> Option<&Self> {
        let pool: &dyn Any = pool.as_ref();
        pool.downcast_ref()
    }

    /// Joins (or starts) the agent process for this launch config. The session leaves it when
    /// `scope` closes; the process stops when its last session leaves or it exits.
    ///
    /// The process has one reader for all its sessions, and it waits for each session-update
    /// handler: a handler must only queue the update and return.
    pub async fn acquire(
        &self,
        options: &AcpSessionRuntimeOptions,
        host: &AcpProcessHost,
        scope: &AcpScope,
        callbacks: AcpRoutedSessionCallbacks,
    ) -> Result<AcpRuntimeConnection, AcpError> {
        let seat = self.0.acquire(options, host, callbacks).await?;
        let connection = AcpRuntimeConnection {
            route: Some(Arc::clone(&seat.route)),
            shared_process_key: Some(seat.shared.key.clone()),
            initialize_state: Some(Arc::clone(&seat.shared.initialize_state)),
            ..seat.shared.connection.clone()
        };
        scope.add_finalizer(seat.close()).await;
        Ok(connection)
    }
}

impl AcpSharedProcessPool for AcpSharedProcesses {
    fn can_join(&self, key: &str, cwd: &str) -> bool {
        let directory = directory_key(cwd);
        let state = lock(&self.0.state);
        self.0
            .joinable(&state, launch_key_of_process(key), &directory)
            .is_some()
    }
}

/// `makeSharedProcessPool`.
pub fn make_shared_process_pool(args: AcpSharedProcessPoolArgs) -> AcpSharedProcessPoolRef {
    Arc::new(AcpSharedProcesses::new(args))
}

#[cfg(test)]
#[path = "pool_tests.rs"]
mod tests;
