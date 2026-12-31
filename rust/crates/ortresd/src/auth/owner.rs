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
use rusqlite::{Connection, ErrorCode};
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::cli_channel;
use super::environment_auth;
use super::environment_auth::http_routes::{
    AuthRoutes, McpSignIn, covers, switches_in, transport_policy_in,
};
use super::environment_auth::renew_peer_link_session::EnvironmentAuthLayerConfig;
use crate::auth_replay_markers;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::connect_credentials::{ConnectCredentials, ConnectSources};
use crate::cloud::connect_owner::{ConnectOwner, ConnectServer};
use crate::cloud::live_tunnel::TunnelFolders;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::policy::managed_limits::PolicyDocument;

/// Named in what is said of a `server` that lacks something.
const BEGIN: &str = "internal.auth.begin";
/// `AUTH_LOCK_FILE` in serviceProtocol.ts. Holds no data and is never deleted.
const LOCK_FILE: &str = "auth-owner.sqlite";
/// A server that starts looks at the lock for a moment.
const LOCK_WAIT: Duration = Duration::from_millis(250);

/// How long a server without Node waits for `t3` commands, which hold the lock for a moment and
/// wait as long for a server (`SETTLE_ATTEMPTS` of cliAuth.ts).
const ALONE_WAIT: Duration = Duration::from_secs(10);

/// `None` would leave sign-in closed.
const OPENER: Option<OpenAuth> = Some(open);

const NO_ENVIRONMENT: &str = "ortresd cannot rebuild the environment that cloudflared needs";

static OWNER: LazyLock<Arc<AuthOwner>> = LazyLock::new(|| Arc::new(AuthOwner::new(OPENER)));

/// Why sign-in cannot be opened.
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
struct AuthLock(#[allow(dead_code)] Connection);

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

/// Sign-in may be opened and nothing is written yet.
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
    pub server: Value,
}

/// Starts to write. After an error nobody signs in, since something may have been written.
pub type OpenAuth = fn(Granted) -> BoxFuture<'static, Result<AuthRoutes, String>>;

enum State {
    Undecided,
    Prepared(Box<Prepared>),
    /// Kept after a failed start too, so that no other process writes beside what is left of it.
    Ortresd(#[allow(dead_code)] Option<AuthLock>),
}

/// Who answers the auth routes now.
#[derive(Clone)]
pub enum Answering {
    /// Nothing here, as before sign-in was opened.
    Node,
    /// Not settled yet, or lost. The request is refused with 503.
    Nobody,
    Ortresd(Arc<AuthRoutes>),
}

pub struct AuthOwner {
    open: Option<OpenAuth>,
    state: Mutex<State>,
    answering: RwLock<Answering>,
}

impl AuthOwner {
    pub fn new(open: Option<OpenAuth>) -> Self {
        Self {
            open,
            state: Mutex::new(State::Undecided),
            answering: RwLock::new(Answering::Node),
        }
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

/// Whether [`own_alone`] signs anybody in. Without that nothing else of the server is needed.
pub fn opens_alone() -> bool {
    OWNER.open.is_some()
}

/// Opens sign-in, with what `server` says of this server.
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

/// `None` unless Connect runs.
pub fn connect() -> Option<Arc<ConnectOwner>> {
    match OWNER.answering() {
        Answering::Ortresd(routes) => Some(Arc::clone(routes.connect())),
        Answering::Node | Answering::Nobody => None,
    }
}

/// Called as soon as this process was asked to end. Does nothing where Connect does not run.
pub fn begin_stop() {
    if let Some(connect) = connect() {
        connect.begin_stop();
    }
}

/// Ends cloudflared before the process ends.
pub async fn close_connect() {
    if let Some(connect) = connect() {
        connect.close(false).await;
    }
}

/// The end of the server: also gives the tunnel back.
pub async fn stop_alone() {
    if let Some(connect) = connect() {
        connect.close(true).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "owner_tests.rs"]
mod tests;
