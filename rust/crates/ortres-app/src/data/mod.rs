//! Live data and server calls for the native app (F4).
//!
//! [`Data`] owns every environment the app is connected to, keyed by its environment id, and
//! names one as active for screens that show a single server. Each environment keeps one
//! [`ortres_client::connection::Connection`] and one [`ortres_client::store::ClientStore`];
//! projects, threads, timelines, reconnect/cursor state, offline and cached states are the ones
//! the client runtime already maintains over HTTP and the socket (`subscribeShell`,
//! `subscribeThread`, `subscribeServerConfig`). Unary calls go through [`Data::call`] so scopes
//! from `packages/contracts/src/clientRpcPermissions.ts` are checked in one place before the
//! server (which still authorizes every request) is asked.
//!
//! There is no relay transport: signing in to Ortres Connect was removed from the web app of this
//! fork (`apps/web/src/cloud/managedAuth.tsx`), so no client has an account to ask the relay with.
//!
//! Cache and invalidation:
//! - server config: the session's `subscribeServerConfig` stream replaces the cached `Value`
//!   (read with [`Data::server_config`]); a reconnect reopens the stream and a new snapshot
//!   invalidates the old one;
//! - shell and threads: `ClientStore` loads an HTTP snapshot (`/api/orchestration/shell`,
//!   `/api/orchestration/threads/:id/bounded` and `/history`), follows the socket from its
//!   sequence cursor, marks itself `Cached` when the connection drops, and asks for a fresh
//!   snapshot or bounded history on `snapshot-required` or when identity changes; read through
//!   [`Data::shell`] and [`Data::open_thread`];
//! - command output, prompt suggestions and worktree setup: [`Data::watch`] keeps the latest
//!   chunk per `(method, payload)` key and hands out an aborting [`StreamWatch`].

mod permissions;
mod pr_routing;
mod subscriptions;

pub use permissions::{
    ACCESS_WRITE, ENVIRONMENT_MAINTAIN, ORCHESTRATION_OPERATE, ORCHESTRATION_READ, PREVIEW_OPERATE,
    PROVIDERS_MANAGE, SETTINGS_WRITE, SOURCE_CONTROL_WRITE, TERMINAL_OPERATE, has_required_scopes,
    required_scopes,
};
pub use pr_routing::RoutingPermission;
pub use subscriptions::{DataStream, StreamWatch, StreamWatchState};

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ortres_client::connection::{
    AccessToken, ChangeCallback, Connection, ConnectionOptions, ConnectionStatus, RpcError,
    RpcStream, Session, StandbyRoute,
};
use ortres_client::store::{ClientStore, OpenThread, ShellState, ShellStatus};
use ortres_client::supervisor::reducer::SupervisorConnectionState;
use ortres_client::thread_commands::ThreadCommands;
use serde_json::{Value, json};

/// The name of a server on this computer before it has told its own id.
pub const LOCAL_ENVIRONMENT: &str = "local";

pub(crate) type RpcFuture<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// One environment's transport. [`Data::connect`] uses the direct HTTP/WebSocket transport;
/// tests implement this instead.
pub trait EnvironmentTransport: Send + Sync {
    fn status(&self) -> ConnectionStatus;
    /// The attempts behind [`Self::status`], for a page that says what failed.
    fn connection_state(&self) -> Option<SupervisorConnectionState> {
        None
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        None
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        None
    }
    fn open_thread(&self, _thread_id: &str) -> Option<OpenThread> {
        None
    }
    /// The server's display name, as last heard.
    fn label(&self) -> Option<String> {
        None
    }
    /// The address in use, or being tried.
    fn address(&self) -> Option<String> {
        None
    }
    /// The session, for requests over HTTP such as attachments. `None` while not connected.
    fn session(&self) -> Option<Arc<Session>> {
        None
    }
    /// Takes in what `orchestration.getOlderSettledThreads` answered for the cut `before`:
    /// a page of `scope`, or the counts without one.
    fn add_older_settled(&self, _before: &str, _scope: Option<(&str, usize)>, _page: Value) {}
    /// Uploads files and sends a thread's commands again when the connection drops.
    fn thread_commands(&self) -> Option<ThreadCommands> {
        None
    }
    /// Tries the connection again now.
    fn retry(&self) {}
    fn call(&self, method: String, payload: Value) -> RpcFuture<Value>;
    fn subscribe(&self, method: String, payload: Value) -> RpcFuture<RpcStream>;
}

/// What went wrong before or during a server call.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum DataError {
    #[error("No environment is active.")]
    NoActiveEnvironment,
    #[error("No environment is connected as {0}.")]
    UnknownEnvironment(String),
    #[error("The connection could not be started: {0}")]
    Connect(String),
    #[error("The environment is not connected.")]
    NotConnected,
    #[error("This call needs scopes that this client does not hold: {}", .missing.join(", "))]
    PermissionRequired {
        method: String,
        missing: Vec<String>,
    },
    #[error("The environment refused this call: {reason}")]
    Authorization { method: String, reason: String },
    /// An HTTP route of the environment failed; its own words.
    #[error("{0}")]
    Http(String),
    #[error("The request failed: {error}")]
    Rpc { method: String, error: RpcError },
}

/// Whether the client knows the scopes granted to an environment.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PermissionStatus {
    #[default]
    Unknown,
    Granted(Vec<String>),
}

/// Connection and cached-data state for one environment, for a screen's status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataStatus {
    pub connection: ConnectionStatus,
    pub shell: ShellStatus,
    pub permission: PermissionStatus,
}

/// One environment's live data.
pub struct Environment {
    id: String,
    transport: Arc<dyn EnvironmentTransport>,
    scopes: Mutex<Option<HashSet<String>>>,
    watch_cache: Mutex<HashMap<String, Arc<Mutex<subscriptions::StreamWatchState>>>>,
}

impl Environment {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The id the server gives itself, once its configuration arrived.
    pub fn server_id(&self) -> Option<String> {
        let config = self.server_config()?;
        let id = config["environment"]["environmentId"].as_str()?;
        Some(id.to_owned())
    }

    pub fn status(&self) -> ConnectionStatus {
        self.transport.status()
    }

    pub fn connection_state(&self) -> Option<SupervisorConnectionState> {
        self.transport.connection_state()
    }

    /// Sets the scopes this client holds for the environment. `None` means the server's own
    /// authorization is the only check (a local connection), matching `CLIENT_GUARDED_RPC_SCOPES`.
    pub fn set_scopes(&self, scopes: Option<Vec<String>>) {
        *lock(&self.scopes) = scopes.map(|scopes| scopes.into_iter().collect());
    }

    pub fn permission_status(&self) -> PermissionStatus {
        match &*lock(&self.scopes) {
            None => PermissionStatus::Unknown,
            Some(scopes) => {
                let mut scopes: Vec<String> = scopes.iter().cloned().collect();
                scopes.sort();
                PermissionStatus::Granted(scopes)
            }
        }
    }

    /// Checks this environment's scopes for a call. The server still enforces them.
    pub fn check_permission(&self, method: &str, payload: &Value) -> Result<(), DataError> {
        let held = lock(&self.scopes);
        let Some(scopes) = held.as_ref() else {
            return Ok(());
        };
        let granted: Vec<String> = scopes.iter().cloned().collect();
        let missing: Vec<String> = required_scopes(method, payload)
            .into_iter()
            .filter(|scope| !granted.iter().any(|held| held.as_str() == *scope))
            .map(str::to_owned)
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(DataError::PermissionRequired {
                method: method.to_owned(),
                missing,
            })
        }
    }

    pub fn label(&self) -> Option<String> {
        self.transport.label()
    }

    pub fn address(&self) -> Option<String> {
        self.transport.address()
    }

    pub fn server_config(&self) -> Option<Arc<Value>> {
        self.transport.server_config()
    }

    pub fn shell(&self) -> Option<Arc<ShellState>> {
        self.transport.shell()
    }

    pub fn open_thread(&self, thread_id: &str) -> Option<OpenThread> {
        self.transport.open_thread(thread_id)
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.transport.session()
    }

    pub fn add_older_settled(&self, before: &str, scope: Option<(&str, usize)>, page: Value) {
        self.transport.add_older_settled(before, scope, page);
    }

    fn cache_for(&self, key: String) -> Arc<Mutex<subscriptions::StreamWatchState>> {
        let mut cache = lock(&self.watch_cache);
        Arc::clone(
            cache
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(Default::default()))),
        )
    }
}

struct ConnectedEnvironment {
    connection: Connection,
    store: ClientStore,
}

impl EnvironmentTransport for ConnectedEnvironment {
    fn retry(&self) {
        self.connection.retry_now();
    }

    fn status(&self) -> ConnectionStatus {
        self.connection.status()
    }

    fn address(&self) -> Option<String> {
        Some(self.connection.address().to_owned())
    }

    fn label(&self) -> Option<String> {
        Some(self.connection.label())
    }

    fn connection_state(&self) -> Option<SupervisorConnectionState> {
        Some(self.connection.state())
    }

    fn server_config(&self) -> Option<Arc<Value>> {
        self.connection
            .session()
            .and_then(|session| session.server_config())
    }

    fn shell(&self) -> Option<Arc<ShellState>> {
        Some(self.store.shell())
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.connection.session()
    }

    fn thread_commands(&self) -> Option<ThreadCommands> {
        Some(ThreadCommands::new(&self.connection))
    }

    fn open_thread(&self, thread_id: &str) -> Option<OpenThread> {
        Some(self.store.open_thread(thread_id))
    }

    fn add_older_settled(&self, before: &str, scope: Option<(&str, usize)>, page: Value) {
        match scope {
            Some((scope, limit)) => {
                self.store
                    .add_older_settled_page(before, scope, limit, page);
            }
            None => {
                self.store.set_older_settled_counts(before, &page);
            }
        }
    }

    fn call(&self, method: String, payload: Value) -> RpcFuture<Value> {
        let Some(session) = self.connection.session() else {
            return Box::pin(async { Err(RpcError::Disconnected) });
        };
        Box::pin(async move { session.rpc().call(&method, payload).await })
    }

    fn subscribe(&self, method: String, payload: Value) -> RpcFuture<RpcStream> {
        let Some(session) = self.connection.session() else {
            return Box::pin(async { Err(RpcError::Disconnected) });
        };
        Box::pin(async move { session.rpc().subscribe(&method, payload).await })
    }
}

struct DataState {
    environments: HashMap<String, Arc<Environment>>,
    active: Option<String>,
    routing: pr_routing::Routing,
}

/// Every environment the app knows and the one screens show. Clones share the environments.
#[derive(Clone)]
pub struct Data {
    runtime: tokio::runtime::Handle,
    on_change: ChangeCallback,
    state: Arc<Mutex<DataState>>,
    /// What "the active environment" means to this clone, once [`Data::pinned`] fixed it.
    pinned: Option<String>,
}

impl Data {
    pub fn new(
        runtime: &tokio::runtime::Handle,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            runtime: runtime.clone(),
            on_change: Arc::new(on_change),
            state: Arc::new(Mutex::new(DataState {
                environments: HashMap::new(),
                active: None,
                routing: pr_routing::Routing::default(),
            })),
            pinned: None,
        }
    }

    /// A clone whose active environment stays the one of this moment, so that a request which
    /// outlives the page it came from does not reach another machine.
    pub fn pinned(&self) -> Self {
        Self {
            pinned: self.active_id(),
            ..self.clone()
        }
    }

    /// Makes the environment of the page shown the active one. `id` is the one the server gives
    /// itself; `None` stands for the app's own server.
    pub fn focus(&self, id: Option<&str>) {
        let found = {
            let environments = self.environments();
            let named = |environment: &&Arc<Environment>| {
                Some(environment.id()) == id || environment.server_id().as_deref() == id
            };
            match id {
                Some(id) => environments
                    .iter()
                    .find(named)
                    .or_else(|| environments.first().filter(|_| environments.len() == 1))
                    .map_or_else(|| id.to_owned(), |it| it.id().to_owned()),
                None => match environments.first() {
                    Some(own) => own.id().to_owned(),
                    None => return,
                },
            }
        };
        let changed = {
            let mut state = lock(&self.state);
            let changed = state.active.as_ref() != Some(&found);
            state.active = Some(found);
            changed
        };
        if changed {
            (self.on_change)();
        }
    }

    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Starts a direct HTTP/WebSocket connection to a server and stores it under its environment
    /// id. The first environment becomes active.
    pub fn connect(
        &self,
        environment_id: &str,
        address: &str,
        token: &str,
    ) -> Result<Arc<Environment>, DataError> {
        self.connect_with_standby(environment_id, address, token, Vec::new())
    }

    /// Like [`Self::connect`], with further addresses of a saved environment.
    pub fn connect_with_standby(
        &self,
        environment_id: &str,
        address: &str,
        token: &str,
        standby: Vec<StandbyRoute>,
    ) -> Result<Arc<Environment>, DataError> {
        let connection = Connection::open_with_standby(
            &self.runtime,
            ConnectionOptions {
                address: address.to_owned(),
                token: AccessToken::new(token),
                environment_id: (environment_id != LOCAL_ENVIRONMENT)
                    .then(|| environment_id.to_owned()),
                on_change: Arc::clone(&self.on_change),
            },
            standby,
        )
        .map_err(|error| DataError::Connect(error.to_string()))?;
        let store = ClientStore::new(&self.runtime, &connection, Arc::clone(&self.on_change));
        let transport: Arc<dyn EnvironmentTransport> =
            Arc::new(ConnectedEnvironment { connection, store });
        Ok(self.add_transport(environment_id, transport, None))
    }

    /// Adds an environment backed by an explicit transport (tests).
    pub fn add_transport(
        &self,
        environment_id: &str,
        transport: Arc<dyn EnvironmentTransport>,
        scopes: Option<Vec<String>>,
    ) -> Arc<Environment> {
        let environment = Arc::new(Environment {
            id: environment_id.to_owned(),
            transport,
            scopes: Mutex::new(scopes.map(|scopes| scopes.into_iter().collect())),
            watch_cache: Mutex::new(HashMap::new()),
        });
        let mut state = lock(&self.state);
        state
            .environments
            .insert(environment_id.to_owned(), Arc::clone(&environment));
        if state.active.is_none() {
            state.active = Some(environment_id.to_owned());
        }
        drop(state);
        (self.on_change)();
        environment
    }

    pub fn remove(&self, environment_id: &str) -> Option<Arc<Environment>> {
        let mut state = lock(&self.state);
        let removed = state.environments.remove(environment_id);
        if state.active.as_deref() == Some(environment_id) {
            state.active = state.environments.keys().next().cloned();
        }
        drop(state);
        if removed.is_some() {
            (self.on_change)();
        }
        removed
    }

    pub fn set_active(&self, environment_id: &str) -> Result<(), DataError> {
        {
            let mut state = lock(&self.state);
            if !state.environments.contains_key(environment_id) {
                return Err(DataError::UnknownEnvironment(environment_id.to_owned()));
            }
            state.active = Some(environment_id.to_owned());
        }
        (self.on_change)();
        Ok(())
    }

    pub fn active_id(&self) -> Option<String> {
        self.pinned
            .clone()
            .or_else(|| lock(&self.state).active.clone())
    }

    pub fn environment(&self, environment_id: Option<&str>) -> Result<Arc<Environment>, DataError> {
        let active = self.active_id();
        let id = match environment_id {
            Some(id) => id,
            None => active.as_deref().ok_or(DataError::NoActiveEnvironment)?,
        };
        let state = lock(&self.state);
        if let (false, Some(id)) = (state.environments.contains_key(id), environment_id) {
            // A route names a server by the id it gives itself, also the app's own.
            let named = state.environments.values();
            let mut named = named.filter(|it| it.server_id().as_deref() == Some(id));
            if let Some(environment) = named.next() {
                return Ok(Arc::clone(environment));
            }
        }
        state
            .environments
            .get(id)
            .cloned()
            .ok_or_else(|| DataError::UnknownEnvironment(id.to_owned()))
    }

    /// The app's own server first, then by id, so that lists keep their order. A server reached
    /// twice, such as the own one that was also paired with, is there once, as in the web.
    pub fn environments(&self) -> Vec<Arc<Environment>> {
        let mut environments: Vec<Arc<Environment>> =
            lock(&self.state).environments.values().cloned().collect();
        environments.sort_by(|left, right| {
            let place = |it: &Environment| (it.id != LOCAL_ENVIRONMENT, it.id.clone());
            place(left).cmp(&place(right))
        });
        let mut seen = HashSet::new();
        environments.retain(|it| seen.insert(it.server_id().unwrap_or_else(|| it.id.clone())));
        environments
    }

    /// One place for unary server calls: the active environment when none is named, scope check
    /// from `clientRpcPermissions`, then the server's own authorization and typed error.
    pub async fn call(
        &self,
        environment_id: Option<&str>,
        method: &str,
        payload: Value,
    ) -> Result<Value, DataError> {
        let environment = self.environment(environment_id)?;
        environment.check_permission(method, &payload)?;
        if method.starts_with("pullRequests.") {
            return self.pull_request_call(environment, method, payload).await;
        }
        environment
            .transport
            .call(method.to_owned(), payload)
            .await
            .map_err(|error| map_rpc_error(method, error))
    }

    /// Every value of a streaming method, for screens that need more than the latest one.
    pub async fn subscribe(
        &self,
        environment_id: Option<&str>,
        method: &str,
        payload: Value,
    ) -> Result<DataStream, DataError> {
        subscriptions::subscribe(self, environment_id, method, payload).await
    }

    /// The commands of the active environment's threads, after the same scope check as
    /// [`Data::call`].
    pub fn thread_commands(&self) -> Result<ThreadCommands, DataError> {
        let environment = self.environment(None)?;
        environment.check_permission("orchestration.dispatchCommand", &Value::Null)?;
        environment
            .transport
            .thread_commands()
            .ok_or(DataError::NotConnected)
    }

    /// Server configuration, currently held by the session's `subscribeServerConfig` stream.
    pub fn server_config(&self, environment_id: Option<&str>) -> Result<Arc<Value>, DataError> {
        let environment = self.environment(environment_id)?;
        environment.server_config().ok_or(DataError::NotConnected)
    }

    /// The projects and threads of an environment. A disconnected one keeps the last snapshot
    /// with [`ShellStatus::Cached`].
    pub fn shell(&self, environment_id: Option<&str>) -> Result<Arc<ShellState>, DataError> {
        let environment = self.environment(environment_id)?;
        environment.shell().ok_or(DataError::NotConnected)
    }

    /// Opens or shares the bounded timeline and subscription of one thread.
    pub fn open_thread(
        &self,
        environment_id: Option<&str>,
        thread_id: &str,
    ) -> Result<Option<OpenThread>, DataError> {
        let environment = self.environment(environment_id)?;
        Ok(environment.open_thread(thread_id))
    }

    /// Tries the environment's connection again now.
    pub fn retry(&self, environment_id: Option<&str>) {
        if let Ok(environment) = self.environment(environment_id) {
            environment.transport.retry();
        }
    }

    pub fn status(&self, environment_id: Option<&str>) -> Result<DataStatus, DataError> {
        let environment = self.environment(environment_id)?;
        Ok(DataStatus {
            connection: environment.status(),
            shell: environment
                .shell()
                .map(|shell| shell.status)
                .unwrap_or(ShellStatus::Empty),
            permission: environment.permission_status(),
        })
    }

    pub fn is_offline(&self, environment_id: Option<&str>) -> Result<bool, DataError> {
        Ok(matches!(
            self.environment(environment_id)?.status(),
            ConnectionStatus::Offline { .. } | ConnectionStatus::Disconnected
        ))
    }

    /// `subscribeCommandOutput`: the latest frame for one command item of a thread.
    pub async fn subscribe_command_output(
        &self,
        environment_id: Option<&str>,
        thread_id: &str,
        item_id: &str,
    ) -> Result<StreamWatch, DataError> {
        subscriptions::watch(
            self,
            environment_id,
            "orchestration.subscribeCommandOutput",
            json!({ "threadId": thread_id, "itemId": item_id }),
        )
        .await
    }

    /// `subscribePromptSuggestion`: the latest predicted prompt for one thread.
    pub async fn subscribe_prompt_suggestion(
        &self,
        environment_id: Option<&str>,
        thread_id: &str,
    ) -> Result<StreamWatch, DataError> {
        subscriptions::watch(
            self,
            environment_id,
            "orchestration.subscribePromptSuggestion",
            json!({ "threadId": thread_id }),
        )
        .await
    }

    /// `workflows.subscribe`: the workflows, their runs and the questions they ask.
    pub async fn subscribe_workflows(
        &self,
        environment_id: Option<&str>,
    ) -> Result<StreamWatch, DataError> {
        subscriptions::watch(self, environment_id, "workflows.subscribe", json!({})).await
    }

    /// `subscribeWorktreeSetup`: setup progress for a worktree.
    pub async fn subscribe_worktree_setup(
        &self,
        environment_id: Option<&str>,
        input: Value,
    ) -> Result<StreamWatch, DataError> {
        subscriptions::watch(self, environment_id, "subscribeWorktreeSetup", input).await
    }

    /// Any other stream of which only the latest value counts, such as `provider.auth.subscribe`.
    pub async fn watch(
        &self,
        environment_id: Option<&str>,
        method: &str,
        input: Value,
    ) -> Result<StreamWatch, DataError> {
        subscriptions::watch(self, environment_id, method, input).await
    }

    /// Every agent profile of the server, again after each change.
    pub async fn watch_agent_profiles(
        &self,
        environment_id: Option<&str>,
    ) -> Result<StreamWatch, DataError> {
        subscriptions::watch(self, environment_id, "agentProfiles.subscribe", json!({})).await
    }
}

fn map_rpc_error(method: &str, error: RpcError) -> DataError {
    let tag = error.failure_tag();
    let authorization = error.is_authorization_failure()
        || matches!(
            tag,
            Some(
                "EnvironmentScopeRequiredError"
                    | "EnvironmentAuthInvalidError"
                    | "EnvironmentOperationForbiddenError"
            )
        );
    if authorization {
        DataError::Authorization {
            method: method.to_owned(),
            reason: error
                .message()
                .unwrap_or("The environment refused access.")
                .to_owned(),
        }
    } else {
        DataError::Rpc {
            method: method.to_owned(),
            error,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ortres_client::connection::ConnectionStatus;

    struct FakeTransport {
        status: ConnectionStatus,
        config: Option<Arc<Value>>,
        shell: Option<Arc<ShellState>>,
        replies: Mutex<VecDeque<Result<Value, RpcError>>>,
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl FakeTransport {
        fn new(status: ConnectionStatus) -> Self {
            Self {
                status,
                config: None,
                shell: None,
                replies: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl EnvironmentTransport for FakeTransport {
        fn status(&self) -> ConnectionStatus {
            self.status.clone()
        }

        fn server_config(&self) -> Option<Arc<Value>> {
            self.config.clone()
        }

        fn shell(&self) -> Option<Arc<ShellState>> {
            self.shell.clone()
        }

        fn call(&self, method: String, payload: Value) -> RpcFuture<Value> {
            lock(&self.calls).push((method, payload));
            let reply = lock(&self.replies)
                .pop_front()
                .unwrap_or(Ok(json!({ "ok": true })));
            Box::pin(async move { reply })
        }

        fn subscribe(&self, _method: String, _payload: Value) -> RpcFuture<RpcStream> {
            Box::pin(async { Err(RpcError::Disconnected) })
        }
    }

    #[tokio::test]
    async fn routes_calls_to_the_active_or_named_environment() {
        let changed = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&changed);
        let data = Data::new(&tokio::runtime::Handle::current(), move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let first = Arc::new(FakeTransport::new(ConnectionStatus::Connected));
        let second = Arc::new(FakeTransport::new(ConnectionStatus::Connected));
        lock(&second.replies).push_back(Ok(json!({ "id": "second" })));
        data.add_transport("env-a", first.clone(), None);
        data.add_transport("env-b", second.clone(), None);
        assert_eq!(data.active_id().as_deref(), Some("env-a"));
        data.set_active("env-b").unwrap();
        assert_eq!(
            data.call(None, "server.probe", json!({ "x": 1 }))
                .await
                .unwrap(),
            json!({ "id": "second" })
        );
        assert_eq!(lock(&second.calls).len(), 1);
        assert!(lock(&first.calls).is_empty());
        assert!(matches!(
            data.call(Some("missing"), "server.probe", json!({})).await,
            Err(DataError::UnknownEnvironment(_))
        ));
        assert!(changed.load(Ordering::SeqCst) >= 1);
    }

    #[tokio::test]
    async fn enforces_client_guarded_scopes_in_one_place() {
        let data = Data::new(&tokio::runtime::Handle::current(), || {});
        let transport = Arc::new(FakeTransport::new(ConnectionStatus::Connected));
        let environment = data.add_transport(
            "env",
            transport.clone(),
            Some(vec![ORCHESTRATION_READ.to_owned()]),
        );
        let refused = data
            .call(Some("env"), "vcs.pull", json!({}))
            .await
            .unwrap_err();
        assert_eq!(
            refused,
            DataError::PermissionRequired {
                method: "vcs.pull".to_owned(),
                missing: vec![SOURCE_CONTROL_WRITE.to_owned()],
            }
        );
        assert!(lock(&transport.calls).is_empty());
        environment.set_scopes(Some(vec![
            ORCHESTRATION_READ.to_owned(),
            SOURCE_CONTROL_WRITE.to_owned(),
        ]));
        assert!(data.call(Some("env"), "vcs.pull", json!({})).await.is_ok());
        assert_eq!(lock(&transport.calls).len(), 1);
        assert!(matches!(
            environment.permission_status(),
            PermissionStatus::Granted(_)
        ));
    }

    #[tokio::test]
    async fn exposes_offline_cached_and_authorization_states() {
        let data = Data::new(&tokio::runtime::Handle::current(), || {});
        let shell = ShellState {
            status: ShellStatus::Cached,
            snapshot: Some(Default::default()),
            ..Default::default()
        };
        let offline_env = Arc::new(FakeTransport {
            shell: Some(Arc::new(shell)),
            config: Some(Arc::new(json!({ "environment": { "label": "laptop" } }))),
            ..FakeTransport::new(ConnectionStatus::Offline {
                reason: "offline".to_owned(),
                retry_at_ms: Some(1000),
            })
        });
        offline_env
            .replies
            .lock()
            .unwrap()
            .push_back(Err(RpcError::Fail(json!({
                "_tag": "EnvironmentAuthorizationError",
                "message": "This credential has expired."
            }))));
        data.add_transport("env", offline_env, None);
        let status = data.status(Some("env")).unwrap();
        assert!(matches!(
            status.connection,
            ConnectionStatus::Offline { .. }
        ));
        assert_eq!(status.shell, ShellStatus::Cached);
        assert_eq!(status.permission, PermissionStatus::Unknown);
        assert!(data.is_offline(Some("env")).unwrap());
        assert_eq!(
            data.server_config(Some("env")).unwrap()["environment"]["label"],
            json!("laptop")
        );
        let refused = data
            .call(Some("env"), "server.probe", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(refused, DataError::Authorization { .. }));
    }

    #[tokio::test]
    async fn a_call_without_a_connection_is_reported_as_not_connected() {
        let data = Data::new(&tokio::runtime::Handle::current(), || {});
        let transport = Arc::new(FakeTransport::new(ConnectionStatus::Disconnected));
        lock(&transport.replies).push_back(Err(RpcError::Disconnected));
        data.add_transport("env", transport, None);
        assert!(matches!(
            data.call(Some("env"), "server.probe", json!({})).await,
            Err(DataError::Rpc {
                error: RpcError::Disconnected,
                ..
            })
        ));
        assert!(matches!(
            data.server_config(Some("env")),
            Err(DataError::NotConnected)
        ));
        assert!(matches!(data.environment(None).map(|_| ()), Ok(())));
        data.remove("env");
        assert!(matches!(
            data.environment(None),
            Err(DataError::NoActiveEnvironment)
        ));
    }
}
