//! Port of `apps/server/src/cli/cliAuth.ts`: a command changes sign-in in the database while it
//! holds the lock of sign-in, or asks the ortresd that has the lock (`auth/cli_channel.rs`).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ortres_db::WritableDatabase;
use ortres_store::migrations::LATEST_MIGRATION_ID;
use rusqlite::{Connection, ErrorCode};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::OnceCell;

use super::Failure;
use super::home::Home;
use crate::auth::cli_channel::{self, CallError, CliCall};
use crate::auth::environment_auth::renew_peer_link_session::EnvironmentAuthLayerConfig;
use crate::auth::environment_auth::{self, EnvironmentAuth};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::environment::server_environment::make_identity;
use crate::policy::managed_limits::PolicyDocument;
use crate::server_runtime_state::is_process_alive;

const LOCK_FILE: &str = "auth-owner.sqlite";
const CHANNEL_FILE: &str = "ortresd-cli.bin";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A server that starts or stops holds the lock for a moment before or after it answers.
const SETTLE_RETRY: Duration = Duration::from_millis(100);
const SETTLE_ATTEMPTS: usize = 100;

fn failure(error: impl std::fmt::Display) -> Failure {
    Failure::from(error.to_string())
}

fn call_failure(error: CallError) -> Failure {
    match error {
        CallError::Invalid => Failure::from("Sign-in does not take these options.".to_owned()),
        CallError::Failed(message) => Failure::from(message),
    }
}

/// The lock that ortresd holds while it signs clients in, but shared: commands do not wait for each
/// other, and ortresd cannot take over while one holds it. `None` while ortresd has it.
fn take_shared_lock(path: &Path) -> Result<Option<Connection>, Failure> {
    let take = || {
        let lock = Connection::open(path)?;
        lock.busy_timeout(Duration::ZERO)?;
        lock.execute_batch("BEGIN")?;
        lock.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        Ok(lock)
    };
    match take() {
        Ok(lock) => Ok(Some(lock)),
        Err(error) if is_busy(&error) => Ok(None),
        Err(_) => Err(Failure::from(format!(
            "Could not check which process signs clients in ({}), so nothing was changed.",
            path.display()
        ))),
    }
}

fn is_busy(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
}

/// What the ortresd that owns sign-in leaves for the commands. No `Debug`, for its secret.
#[derive(Deserialize)]
struct Channel {
    version: u32,
    pid: i64,
    port: u16,
    secret: String,
}

fn no_usable_reply<E>(_: E) -> Failure {
    // The cause could quote a credential.
    Failure::from(
        "The Ortres server gave no usable reply, so the change may or may not have been made. Check the current state before you retry."
            .to_owned(),
    )
}

impl Channel {
    /// A killed server leaves its file behind.
    fn read(path: &Path) -> Option<Self> {
        let channel: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (channel.version == 1 && is_process_alive(channel.pid)).then_some(channel)
    }

    /// `None` when what listens there does not own sign-in now, or not yet.
    async fn ask(&self, call: &CliCall) -> Result<Option<Value>, Failure> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(failure)?;
        let url = format!("http://127.0.0.1:{}{}", self.port, cli_channel::PATH);
        let sent = client
            .post(url)
            .header("content-type", "application/json")
            .header("x-ortres-cli", &self.secret)
            .body(serde_json::to_vec(call).map_err(failure)?)
            .send()
            .await;
        let reply = match sent {
            Ok(reply) => reply,
            Err(error) if error.is_connect() => return Ok(None),
            Err(error) => return Err(no_usable_reply(error)),
        };
        let status = reply.status().as_u16();
        let body = reply.bytes().await.map_err(no_usable_reply)?;
        let field = |name: &str| {
            let mut body: Value = serde_json::from_slice(&body).map_err(no_usable_reply)?;
            let field = body.get_mut(name).map(Value::take);
            field.ok_or_else(|| no_usable_reply(()))
        };
        match status {
            401 | 404 | 503 => Ok(None),
            200 => field("value").map(Some),
            500 => match field("error")? {
                Value::String(error) => Err(Failure::from(error)),
                other => Err(no_usable_reply(other)),
            },
            status => Err(Failure::from(format!(
                "The Ortres server refused this command ({status}), so nothing was changed."
            ))),
        }
    }
}

pub struct SignIn<'a> {
    home: &'a Home,
    /// Only names the cookie of a session, which no command uses.
    port: u16,
    lock_path: PathBuf,
    is_database_ready: Cell<bool>,
    auth: OnceCell<EnvironmentAuth>,
}

impl<'a> SignIn<'a> {
    /// Finds out who signs clients in. Call it before [`Home::own`]: a new database takes that.
    pub async fn open(home: &'a Home, port: u16) -> Result<Self, Failure> {
        let sign_in = Self {
            home,
            port,
            lock_path: home.state_dir.join(LOCK_FILE),
            is_database_ready: Cell::new(false),
            auth: OnceCell::new(),
        };
        sign_in.by_owner(None).await?;
        Ok(sign_in)
    }

    pub async fn call(&self, call: CliCall) -> Result<Value, Failure> {
        self.by_owner(Some(&call)).await
    }

    /// The lock alone decides who runs it. Without a call this only waits until that is settled.
    async fn by_owner(&self, call: Option<&CliCall>) -> Result<Value, Failure> {
        let channel_path = self.home.secrets_dir().join(CHANNEL_FILE);
        for attempt in 0..SETTLE_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(SETTLE_RETRY).await;
            }
            if let Some(value) = self.here(call).await? {
                return Ok(value);
            }
            let Some(channel) = Channel::read(&channel_path) else {
                continue;
            };
            let Some(call) = call else {
                return Ok(Value::Null);
            };
            if let Some(value) = channel.ask(call).await? {
                return Ok(value);
            }
        }
        Err(Failure::from(format!(
            "An Ortres server signs clients in but does not answer this command, so nothing was changed. Retry, or restart the server and retry. The lock is {}; do not delete it.",
            self.lock_path.display()
        )))
    }

    /// `None` when ortresd has the lock, and then nothing was changed.
    async fn here(&self, call: Option<&CliCall>) -> Result<Option<Value>, Failure> {
        if !self.is_database_ready.get() {
            let is_free = take_shared_lock(&self.lock_path)?.is_some();
            if !is_free {
                return Ok(None);
            }
            // An upgrade waits for every holder of the lock, so not while it is held here.
            self.home.prepare_database().await?;
            self.is_database_ready.set(true);
        }
        let Some(call) = call else {
            return Ok(Some(Value::Null));
        };
        let Some(_held) = take_shared_lock(&self.lock_path)? else {
            return Ok(None);
        };
        // Opening it can already write.
        let auth = self.auth.get_or_try_init(|| self.open_auth()).await?;
        let answer = cli_channel::run(auth, call.clone()).await;
        answer.map(Some).map_err(call_failure)
    }

    async fn open_auth(&self) -> Result<EnvironmentAuth, Failure> {
        let state_dir = &self.home.state_dir;
        let database = WritableDatabase::open(&self.home.database(), LATEST_MIGRATION_ID);
        let database = database.map_err(failure)?.into_connection();
        let secrets = ServerSecretStore::open(self.home.secrets_dir()).map_err(failure)?;
        let identity = make_identity(state_dir, &state_dir.join("environment-id"))
            .map_err(|_| "The id of this environment cannot be read.".to_owned())?;
        let config = EnvironmentAuthLayerConfig {
            mode: "web".to_owned(),
            port: self.port,
            state_dir: state_dir.to_string_lossy().into_owned(),
            environment_id: identity.get_environment_id().to_owned(),
            ..EnvironmentAuthLayerConfig::default()
        };
        let database = Arc::new(Mutex::new(database));
        environment_auth::layer(
            database,
            config,
            Arc::new(secrets),
            PolicyDocument::default(),
        )
        .await
        .map_err(failure)
    }
}

/// `Duration.toMillis` of a `--ttl`.
pub fn millis(ttl: Option<Duration>) -> Option<u64> {
    ttl.and_then(|ttl| u64::try_from(ttl.as_millis()).ok())
}
