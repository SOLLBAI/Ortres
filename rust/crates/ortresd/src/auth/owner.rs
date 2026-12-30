#![allow(dead_code)]

//! Which process signs clients in, writes the auth tables, the signing key and the DPoP replay
//! markers, and runs Ortres Connect (`ORTRES_RUST_AUTH`, off by default).
//!
//! Settled once per run, before either process serves a request: Node asks `takeOver` before it
//! builds its own sign-in, stops its own writes, and confirms with `begin`; only then does ortresd
//! write. Until the answer is known nobody signs in. Both sides use the same rows, files and token
//! formats, so without the variable Node simply goes on from what ortresd left.
//!
//! A server without Node opens sign-in by the same lock and the same [`OPENER`], but asks nobody.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, PoisonError, RwLock};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_db::{OpenError, WritableDatabase};
use ortres_protocol::{Failure, Router};
use rusqlite::{Connection, ErrorCode};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::cli_channel;
use super::connect_calls;
use super::environment_auth;
use super::environment_auth::http_routes::{
    AuthRoutes, McpSignIn, covers, switches_in, transport_policy_in,
};
use super::environment_auth::renew_peer_link_session::EnvironmentAuthLayerConfig;
use super::node_calls;
use super::upgrade_shadow::is_enabled;
use crate::auth_replay_markers;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::connect_credentials::{ConnectCredentials, ConnectSources};
use crate::cloud::connect_owner::{ConnectOwner, ConnectServer};
use crate::cloud::live_tunnel::TunnelFolders;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::policy::managed_limits::PolicyDocument;

const OWNER_ENV: &str = "ORTRES_RUST_AUTH";
const TAKE_OVER: &str = "internal.auth.takeOver";
const BEGIN: &str = "internal.auth.begin";
/// `AUTH_LOCK_FILE` in serviceProtocol.ts. Holds no data and is never deleted.
const LOCK_FILE: &str = "auth-owner.sqlite";
/// A server that starts looks at the lock for a moment.
const LOCK_WAIT: Duration = Duration::from_millis(250);

/// How long a server without Node waits for `t3` commands, which hold the lock for a moment and
/// wait as long for a server (`SETTLE_ATTEMPTS` of cliAuth.ts).
const ALONE_WAIT: Duration = Duration::from_secs(10);

/// `None` would keep sign-in with Node, and closed on a server without Node.
const OPENER: Option<OpenAuth> = Some(open);

const NO_ENVIRONMENT: &str = "ortresd cannot rebuild the environment that cloudflared needs";

static OWNER: LazyLock<Arc<AuthOwner>> = LazyLock::new(|| {
    let asked_for = is_enabled(std::env::var(OWNER_ENV).ok().as_deref());
    Arc::new(AuthOwner::new(asked_for, OPENER))
});

/// Why Node keeps sign-in.
#[derive(Debug)]
enum Refusal {
    Owned,
    Lock(rusqlite::Error),
    Open(OpenError),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owned => f.write_str("another ortresd still owns sign-in"),
            Self::Lock(error) => write!(f, "could not take the sign-in lock: {error}"),
            Self::Open(error) => write!(f, "could not open the database: {error}"),
        }
    }
}

/// The exclusive transaction that is the lock. The OS releases it even when the process is killed.
struct AuthLock(Connection);

impl AuthLock {
    fn take(state_dir: &Path) -> Result<Self, Refusal> {
        let take = || {
            let connection = Connection::open(state_dir.join(LOCK_FILE))?;
            connection.busy_timeout(LOCK_WAIT)?;
            connection.execute_batch("BEGIN EXCLUSIVE")?;
            Ok(connection)
        };
        take().map(Self).map_err(|error: rusqlite::Error| {
            if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) {
                Refusal::Owned
            } else {
                Refusal::Lock(error)
            }
        })
    }
}

/// ortresd may take over and has written nothing.
struct Prepared {
    lock: AuthLock,
    database: WritableDatabase,
}

fn prepare(database_path: &Path, migration_head: i64) -> Result<Prepared, Refusal> {
    let state_dir = database_path.parent().unwrap_or(Path::new("."));
    let lock = AuthLock::take(state_dir)?;
    let database = WritableDatabase::open(database_path, migration_head).map_err(Refusal::Open)?;
    Ok(Prepared { lock, database })
}

/// Without Node nobody else could sign clients in, so this does not give up at once.
async fn prepare_alone(database_path: &Path, migration_head: i64) -> Result<Prepared, String> {
    let deadline = Instant::now() + ALONE_WAIT;
    loop {
        let path = database_path.to_owned();
        // Each attempt waits for `LOCK_WAIT` itself.
        let prepared = tokio::task::spawn_blocking(move || prepare(&path, migration_head))
            .await
            .map_err(|error| error.to_string())?;
        match prepared {
            Err(Refusal::Owned) if Instant::now() < deadline => {}
            prepared => return prepared.map_err(|refusal| refusal.to_string()),
        }
    }
}

/// What sign-in is opened with. No `Debug`: `server` can hold the desktop app's bootstrap secrets.
pub struct Granted {
    pub database: WritableDatabase,
    /// What `begin` says of Node's server.
    pub server: Value,
}

/// Starts to write. After an error nobody signs in, since something may have been written.
pub type OpenAuth = fn(Granted) -> BoxFuture<'static, Result<AuthRoutes, String>>;

enum State {
    Undecided,
    /// Node writes, and may have started to: this holds until both processes restart.
    Node(String),
    Prepared(Box<Prepared>),
    /// Kept after a failed start too, so that no other process writes beside what is left of it.
    Ortresd(Option<AuthLock>),
}

/// Who answers the auth routes now.
#[derive(Clone)]
pub enum Answering {
    Node,
    /// Not settled yet, or lost. The request is refused with 503.
    Nobody,
    Ortresd(Arc<AuthRoutes>),
}

/// Belongs to the process, as Node's socket may reconnect.
pub struct AuthOwner {
    asked_for: bool,
    open: Option<OpenAuth>,
    state: Mutex<State>,
    answering: RwLock<Answering>,
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

fn defect(message: impl Into<String>) -> Failure {
    Failure::Die(json!(message.into()))
}

impl AuthOwner {
    pub fn new(asked_for: bool, open: Option<OpenAuth>) -> Self {
        let owner = Self {
            asked_for,
            open,
            state: Mutex::new(State::Undecided),
            answering: RwLock::new(Answering::Node),
        };
        if owner.may_own() {
            owner.set_answering(Answering::Nobody);
        }
        owner
    }

    /// Without an opener Node is the only possible writer, asked or not.
    fn may_own(&self) -> bool {
        self.asked_for && self.open.is_some()
    }

    pub fn answering(&self) -> Answering {
        match self.answering.read() {
            Ok(answering) => answering.clone(),
            Err(_) => Answering::Nobody,
        }
    }

    fn set_answering(&self, answering: Answering) {
        *self
            .answering
            .write()
            .unwrap_or_else(PoisonError::into_inner) = answering;
    }

    async fn take_over(&self, payload: &Value) -> Result<Value, Failure> {
        let path = payload["databasePath"].as_str().map(PathBuf::from);
        let path = path.ok_or_else(|| invalid(TAKE_OVER))?;
        let head = payload["migrationHead"].as_i64();
        let head = head.ok_or_else(|| invalid(TAKE_OVER))?;
        let mut state = self.state.lock().await;
        if matches!(*state, State::Undecided) {
            // Node says so when it keeps sign-in, as otherwise nobody would answer here.
            *state = match payload["keepReason"].as_str() {
                Some(reason) => State::Node(reason.to_owned()),
                None => self.decide(path, head).await?,
            };
        }
        match &*state {
            State::Node(reason) => {
                self.set_answering(Answering::Node);
                Ok(json!({ "owner": "node", "reason": reason }))
            }
            State::Prepared(_) => Ok(json!({ "owner": "ortresd" })),
            State::Undecided | State::Ortresd(_) => Err(defect("ortresd already owns sign-in")),
        }
    }

    async fn decide(&self, path: PathBuf, head: i64) -> Result<State, Failure> {
        if !self.asked_for {
            let reason = format!("{OWNER_ENV} is not set for ortresd");
            return Ok(State::Node(reason));
        }
        if self.open.is_none() {
            let reason = "this version of ortresd cannot sign clients in for the whole server yet";
            return Ok(State::Node(reason.to_owned()));
        }
        // An AppImage. Settled here, as nothing may be written once Connect cannot run in ortresd.
        if crate::usage_instances::node_environment().is_none() {
            return Ok(State::Node(NO_ENVIRONMENT.to_owned()));
        }
        let prepared = tokio::task::spawn_blocking(move || prepare(&path, head))
            .await
            .map_err(|error| defect(error.to_string()))?;
        Ok(match prepared {
            Ok(prepared) => State::Prepared(Box::new(prepared)),
            Err(refusal) => {
                tracing::warn!(%refusal, "ortresd leaves sign-in to Node");
                State::Node(refusal.to_string())
            }
        })
    }

    async fn begin(&self, server: Value) -> Result<Value, Failure> {
        let begun = self.start_writing(server).await;
        begun.map(|_| Value::Null).map_err(defect)
    }

    /// `None`, with nothing written, while this version has no opener. After an error nobody signs
    /// in for the rest of the run.
    async fn own_alone(
        &self,
        database_path: &Path,
        migration_head: i64,
        server: Value,
    ) -> Result<Option<Arc<AuthRoutes>>, String> {
        if self.open.is_none() {
            return Ok(None);
        }
        {
            let mut state = self.state.lock().await;
            if !matches!(*state, State::Undecided) {
                return Err("who signs clients in is already settled".to_owned());
            }
            self.set_answering(Answering::Nobody);
            if crate::usage_instances::node_environment().is_none() {
                return Err(NO_ENVIRONMENT.to_owned());
            }
            let prepared = prepare_alone(database_path, migration_head).await?;
            *state = State::Prepared(Box::new(prepared));
        }
        self.start_writing(server).await.map(Some)
    }

    async fn start_writing(&self, server: Value) -> Result<Arc<AuthRoutes>, String> {
        let mut state = self.state.lock().await;
        let open = self.open.ok_or("ortresd does not own sign-in")?;
        // Settled before the first write, so that no failure or lost caller can lead to a second
        // writer.
        let prepared = match std::mem::replace(&mut *state, State::Ortresd(None)) {
            State::Prepared(prepared) => *prepared,
            other => {
                *state = other;
                return Err("ortresd was not asked to own sign-in, or already does".to_owned());
            }
        };
        *state = State::Ortresd(Some(prepared.lock));
        let database = prepared.database;
        // Its own task, so that a caller who is gone cannot stop it halfway.
        let routes = tokio::spawn(open(Granted { database, server }))
            .await
            .map_err(|error| error.to_string())??;
        let routes = Arc::new(routes);
        self.set_answering(Answering::Ortresd(Arc::clone(&routes)));
        Ok(routes)
    }
}

/// Who answers a request for `path`. Paths that are no auth route are Node's.
pub fn answering(path: &str) -> Answering {
    if covers(path) {
        OWNER.answering()
    } else {
        Answering::Node
    }
}

/// The real opener, for [`OPENER`]. No server with a managed policy gets here, so none is read.
pub fn open(granted: Granted) -> BoxFuture<'static, Result<AuthRoutes, String>> {
    async move {
        let Granted { database, server } = granted;
        let text = |name: &str| server.get(name).and_then(Value::as_str).map(str::to_owned);
        let needed = |name: &str| text(name).ok_or_else(|| format!("{BEGIN} has no {name}"));
        let port = server.get("port").and_then(Value::as_u64);
        let config = EnvironmentAuthLayerConfig {
            mode: needed("mode")?,
            host: text("host"),
            port: port
                .and_then(|port| u16::try_from(port).ok())
                .ok_or_else(|| format!("{BEGIN} has no port"))?,
            state_dir: needed("stateDir")?,
            environment_id: needed("environmentId")?,
            desktop_bootstrap_token: text("desktopBootstrapToken").map(Redacted::make),
            desktop_bootstrap_secret: text("desktopBootstrapSecret").map(Redacted::make),
            dev_url: text("devUrl"),
            dev_auth_token: text("devAuthToken").map(Redacted::make),
            dev_allowed_origins: server["devAllowedOrigins"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|origin| origin.as_str().map(str::to_owned))
                .collect(),
        };
        let settings_path = PathBuf::from(needed("settingsPath")?);
        let transport_policy = transport_policy_in(settings_path.clone());
        let environment_id = config.environment_id.clone();
        let hosted_app_url = needed("hostedAppUrl")?;
        let agent_approval_app_url = needed("agentApprovalAppUrl")?;
        let folders = TunnelFolders {
            base_dir: PathBuf::from(needed("baseDir")?),
            state_dir: PathBuf::from(&config.state_dir),
            logs_dir: PathBuf::from(needed("logsDir")?),
        };
        let secrets_dir = needed("secretsDir")?;
        let markers_dir = PathBuf::from(&secrets_dir);
        let secrets = tokio::task::spawn_blocking(move || ServerSecretStore::open(secrets_dir))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let secrets = Arc::new(secrets);
        let auth = environment_auth::layer(
            Arc::new(std::sync::Mutex::new(database.into_connection())),
            config,
            Arc::clone(&secrets),
            PolicyDocument::default(),
        )
        .await
        .map_err(|error| error.to_string())?;
        // Both now, so that Node finds the keys that sign for this environment and for client ids,
        // and never makes one.
        let (issuer, kept) = (auth.clone(), Arc::clone(&secrets));
        let id = environment_id.clone();
        let settings_file = settings_path.clone();
        let sources = ConnectSources::of_server(settings_path.clone());
        let (credentials, connect) = tokio::task::spawn_blocking(move || {
            let server = ConnectServer {
                folders,
                environment_id: id.clone(),
                sources: ConnectSources::of_server(settings_file),
            };
            let credentials = ConnectCredentials::open(issuer, Arc::clone(&kept), id, sources)?;
            let connect = ConnectOwner::open(&credentials, &kept, server)
                .ok_or("the environment of the server cannot be rebuilt")?;
            Ok::<_, String>((credentials, connect))
        })
        .await
        .map_err(|error| error.to_string())??;
        let kept = Arc::clone(&secrets);
        let mcp = tokio::task::spawn_blocking(move || {
            McpSignIn::open(
                &kept,
                switches_in(settings_path),
                environment_id,
                hosted_app_url,
                agent_approval_app_url,
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        auth_replay_markers::prune_hourly(markers_dir);
        // Without the channel the `t3` commands refuse to change sign-in, and clients still sign in.
        let served = auth.clone();
        let opened = tokio::task::spawn_blocking(move || cli_channel::open(served, secrets)).await;
        if let Err(error) = opened.unwrap_or_else(|error| Err(error.to_string())) {
            tracing::warn!(error, "the t3 commands cannot reach sign-in");
        }
        Ok(AuthRoutes::new(
            auth,
            transport_policy,
            mcp,
            credentials,
            connect,
        ))
    }
    .boxed()
}

/// Whether sign-in can become this process's, which [`TAKE_OVER`] settles later. Only then does
/// ortresd serve local mTLS.
pub fn may_own() -> bool {
    OWNER.may_own()
}

/// Whether [`own_alone`] signs anybody in. Without that nothing else of the server is needed.
pub fn opens_alone() -> bool {
    OWNER.open.is_some()
}

/// Opens sign-in for a server that has no Node to ask, with what [`BEGIN`] says of a server.
/// `None` while this version cannot sign anybody in.
pub async fn own_alone(
    database_path: &Path,
    migration_head: i64,
    server: Value,
) -> Result<Option<Arc<AuthRoutes>>, String> {
    OWNER.own_alone(database_path, migration_head, server).await
}

/// Who checks a client's credential on `/mcp` and the routes of linked threads.
pub fn sign_in() -> Answering {
    OWNER.answering()
}

/// `None` unless Connect runs in this process.
pub fn connect() -> Option<Arc<ConnectOwner>> {
    match OWNER.answering() {
        Answering::Ortresd(routes) => Some(Arc::clone(routes.connect())),
        Answering::Node | Answering::Nobody => None,
    }
}

/// Called as soon as this process was asked to end. Does nothing while Node owns Connect.
pub fn begin_stop() {
    if let Some(connect) = connect() {
        connect.begin_stop();
    }
}

/// Ends cloudflared before the process ends, and waits for Node's own request to do so, which also
/// gives the tunnel back.
pub async fn close_connect() {
    if let Some(connect) = connect() {
        connect.close(false).await;
    }
}

/// The end of a server without Node: also gives the tunnel back, as Node asks for when it ends.
pub async fn stop_alone() {
    if let Some(connect) = connect() {
        connect.close(true).await;
    }
}

pub fn routes(router: Router) -> Router {
    routes_of(router, &OWNER)
}

fn routes_of(router: Router, owner: &Arc<AuthOwner>) -> Router {
    let (asked, confirmed) = (Arc::clone(owner), Arc::clone(owner));
    connect_calls::routes(node_calls::routes(router, owner), owner)
        .unary(TAKE_OVER, move |payload, _| {
            let owner = Arc::clone(&asked);
            async move { owner.take_over(&payload).await }.boxed()
        })
        .unary(BEGIN, move |payload, _| {
            let owner = Arc::clone(&confirmed);
            async move { owner.begin(payload).await }.boxed()
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "owner_tests.rs"]
mod tests;
