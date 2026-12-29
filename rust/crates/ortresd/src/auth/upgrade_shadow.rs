//! Checks the ported auth services against Node on real `/ws` upgrades, while Node stays the only
//! authority. Off unless `ORTRES_RUST_AUTH_SHADOW` is set. Nothing reads its result.
//!
//! It cannot write: the database is opened read-only, and the services get a secret store in
//! memory that holds a copy of the signing key, so a DPoP proof is "spent" only there. What it
//! prints is a fixed name per kind of result, never a value of the request or the session.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::http::request::Parts;
use jiff::Timestamp;
use ortres_db::Database;
use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::format_iso_millis;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use super::environment_auth::{
    self, AuthenticateError, AuthenticatedSession, EnvironmentAuth, EnvironmentAuthConfig,
    EnvironmentAuthDeps, ServerAuthCredentialError, ServerAuthErrorCause,
    server_auth_credential_reason, server_auth_dpop_failure_reason,
};
use super::environment_auth_policy::{self, AuthPolicyConfig};
use super::node_request::{RequestRefusal, node_request};
use super::pairing_grant_store::stored_bootstrap_grant::{
    self, Clock, PairingGrantStoreConfig, PairingGrantStoreDeps,
};
use super::session_store::{
    self, AuthWebSocketTicketUse, SessionCredentialError, SessionCredentialInvalidError,
    SessionStoreConfig, SessionStoreDeps,
};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_session_tokens::SIGNING_SECRET_NAME;
use crate::peer::peer_mcp_client::tokio_sleep;
use crate::policy::managed_limits::PolicyDocument;
use crate::sidecar::Listen;

pub const SHADOW_ENV: &str = "ORTRES_RUST_AUTH_SHADOW";

/// Checks at once. A check beyond them is dropped, not queued.
const MAX_CHECKS: usize = 2;

static SHADOW: OnceLock<Arc<UpgradeShadow>> = OnceLock::new();

/// Turns the check on when the variable asks for it.
pub fn start(listen: &Listen) {
    if !is_enabled(std::env::var(SHADOW_ENV).ok().as_deref()) {
        return;
    }
    match ShadowConfig::of(listen) {
        Some(config) => {
            let _ = SHADOW.set(Arc::new(UpgradeShadow::new(config)));
            print("on");
        }
        None => print("off: this server's sign-in options are not known here"),
    }
}

/// Watches one upgrade before Node sees it. `None` when the check is off or this is not `/ws`.
pub fn begin(parts: &Parts, peer: IpAddr) -> Option<WatchedUpgrade> {
    let shadow = SHADOW.get()?;
    (parts.uri.path() == "/ws").then(|| WatchedUpgrade::new(Arc::clone(shadow), parts, peer))
}

/// As Effect's `Config.Boolean` reads `ORTRES_RUST_ORCHESTRATOR`.
pub(super) fn is_enabled(value: Option<&str>) -> bool {
    matches!(value, Some("true" | "yes" | "on" | "1" | "y"))
}

fn print(line: &str) {
    // Unlike `eprintln!`, a closed stderr is no panic.
    let _ = writeln!(std::io::stderr(), "ortresd: auth shadow check: {line}");
}

fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

/// How a result differs from Node's. The texts inside are fixed codes of this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mismatch {
    SessionId,
    Subject,
    Scopes,
    Expiry,
    AcceptedHere,
    RefusedHere(&'static str),
    /// Both refuse, and the client would be told another reason.
    RefusalReason(&'static str),
}

impl Mismatch {
    fn label(self) -> String {
        match self {
            Self::SessionId => "mismatch: session id".to_owned(),
            Self::Subject => "mismatch: subject".to_owned(),
            Self::Scopes => "mismatch: scopes".to_owned(),
            Self::Expiry => "mismatch: expiry".to_owned(),
            Self::AcceptedHere => "mismatch: Node refused, accepted here".to_owned(),
            Self::RefusedHere(code) => format!("mismatch: Node accepted, refused here ({code})"),
            Self::RefusalReason(code) => {
                format!("mismatch: refused here for another reason ({code})")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Agreed,
    /// Nothing can be said, and why.
    Unchecked(&'static str),
    Mismatched(Vec<Mismatch>),
}

impl Outcome {
    fn labels(&self) -> Vec<String> {
        match self {
            Self::Agreed => vec!["agreed".to_owned()],
            Self::Unchecked(reason) => vec![format!("not checked: {reason}")],
            Self::Mismatched(kinds) => kinds.iter().map(|kind| kind.label()).collect(),
        }
    }
}

/// What Node did with the upgrade. No `Debug`: it holds a session id.
enum NodeAnswer {
    /// The `OrtresdSession` frame.
    Accepted(Value),
    /// The codes of a 401's body, when it could be read.
    Refused {
        reason: Option<String>,
        dpop_failure_reason: Option<String>,
    },
}

impl NodeAnswer {
    /// `None` for an answer that is not about the credential, such as a protocol too old.
    fn refused(status: u16, body: Option<&[u8]>) -> Option<Self> {
        if status != 401 {
            return None;
        }
        let body: Value = body
            .and_then(|body| serde_json::from_slice(body).ok())
            .unwrap_or_default();
        let code = |key: &str| body.get(key)?.as_str().map(str::to_owned);
        Some(Self::Refused {
            reason: code("reason"),
            dpop_failure_reason: code("dpopFailureReason"),
        })
    }
}

/// One upgrade on its way through Node. No `Debug`: the request holds the client's credentials.
pub struct WatchedUpgrade {
    shadow: Arc<UpgradeShadow>,
    request: Result<Value, RequestRefusal>,
    began_ms: i64,
}

impl WatchedUpgrade {
    fn new(shadow: Arc<UpgradeShadow>, parts: &Parts, peer: IpAddr) -> Self {
        Self {
            shadow,
            // ortresd serves no TLS itself, and Node judged the request as plain HTTP too.
            request: node_request(parts, peer, false),
            began_ms: now_ms(),
        }
    }

    /// Node let the client in and wrote `frame` first.
    pub fn accepted(self, frame: &Value) {
        drop(self.finish(NodeAnswer::Accepted(frame.clone())));
    }

    /// Node answered the upgrade itself.
    pub fn refused(self, status: u16, body: Option<&[u8]>) {
        if let Some(answer) = NodeAnswer::refused(status, body) {
            drop(self.finish(answer));
        }
    }

    /// Checks on a task of its own, so that the socket waits for nothing.
    fn finish(self, node: NodeAnswer) -> Option<JoinHandle<()>> {
        let Self {
            shadow,
            request,
            began_ms,
        } = self;
        let Ok(permit) = Arc::clone(&shadow.permits).try_acquire_owned() else {
            shadow.record(&Outcome::Unchecked("busy"));
            return None;
        };
        Some(tokio::spawn(async move {
            let outcome = match (&request, &node) {
                (Ok(request), _) => {
                    shadow
                        .config
                        .check(request, &node, began_ms, now_ms())
                        .await
                }
                (Err(_), NodeAnswer::Refused { .. }) => Outcome::Agreed,
                (Err(_), NodeAnswer::Accepted(_)) => {
                    Outcome::Mismatched(vec![Mismatch::RefusedHere("request")])
                }
            };
            shadow.record(&outcome);
            drop(permit);
        }))
    }
}

struct UpgradeShadow {
    config: ShadowConfig,
    permits: Arc<Semaphore>,
    /// How often each result was seen. The names are few and fixed.
    seen: Mutex<BTreeMap<String, u64>>,
}

impl UpgradeShadow {
    fn new(config: ShadowConfig) -> Self {
        Self {
            config,
            permits: Arc::new(Semaphore::new(MAX_CHECKS)),
            seen: Mutex::default(),
        }
    }

    /// Prints a result the 1st, 2nd, 4th, 8th... time, so clients that reconnect cannot flood the
    /// log.
    fn record(&self, outcome: &Outcome) {
        for label in outcome.labels() {
            let count = {
                let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
                let count = seen.entry(label.clone()).or_default();
                *count = count.saturating_add(1);
                *count
            };
            if count.is_power_of_two() {
                print(&format!("{label}, seen {count}"));
            }
        }
    }
}

/// What the services need to know of Node's configuration.
#[derive(Debug, Clone)]
struct ShadowConfig {
    mode: String,
    host: Option<String>,
    port: u16,
    state_dir: String,
    secrets_dir: PathBuf,
    db_path: PathBuf,
    migration_head: i64,
}

struct Stores {
    connection: Arc<Mutex<Connection>>,
    signing_key: Vec<u8>,
    environment_id: String,
}

impl ShadowConfig {
    /// `None` for a development server too: its URL, token and origins are Node's flags.
    fn of(listen: &Listen) -> Option<Self> {
        let facts = listen.server_facts.as_ref()?;
        if facts.get("development")?.as_bool()? {
            return None;
        }
        Some(Self {
            mode: facts.get("mode")?.as_str()?.to_owned(),
            host: listen.host.clone(),
            port: listen.port,
            state_dir: listen.state_dir.clone(),
            secrets_dir: listen.secrets_dir.clone().into(),
            db_path: listen.db_path.clone().into(),
            migration_head: listen.migration_head,
        })
    }

    /// Reads plain files: `ServerSecretStore::open` would create the folder and set its mode.
    fn open(&self) -> Result<Stores, &'static str> {
        let key_path = self.secrets_dir.join(format!("{SIGNING_SECRET_NAME}.bin"));
        let signing_key = std::fs::read(key_path)
            .ok()
            .filter(|key| !key.is_empty())
            .ok_or("no signing key")?;
        let environment_id =
            std::fs::read_to_string(Path::new(&self.state_dir).join("environment-id"))
                .map(|id| js_trim(&id).to_owned())
                .ok()
                .filter(|id| !id.is_empty())
                .ok_or("no environment id")?;
        let database =
            Database::open(&self.db_path, self.migration_head).map_err(|_| "no database")?;
        Ok(Stores {
            connection: Arc::new(Mutex::new(database.into_connection())),
            signing_key,
            environment_id,
        })
    }

    /// The ported services with their clock stopped at `at_ms`.
    async fn service(&self, stores: &Stores, at_ms: i64) -> Option<EnvironmentAuth> {
        let at = Timestamp::from_millisecond(at_ms).ok()?;
        let now: Clock = Arc::new(move || at);
        let secrets = ServerSecretStore::in_memory();
        secrets.set(SIGNING_SECRET_NAME, &stores.signing_key).ok()?;
        let pairing_deps = PairingGrantStoreDeps {
            now: Arc::clone(&now),
            ..PairingGrantStoreDeps::new(
                Arc::clone(&stores.connection),
                PairingGrantStoreConfig::default(),
            )
        };
        let sessions = session_store::make(
            SessionStoreDeps {
                connection: Arc::clone(&stores.connection),
                config: SessionStoreConfig {
                    mode: self.mode.clone(),
                    port: self.port,
                    host: self.host.clone(),
                    state_dir: self.state_dir.clone(),
                    environment_id: stores.environment_id.clone(),
                    ..SessionStoreConfig::default()
                },
                random: Arc::clone(&pairing_deps.random),
                now: Arc::clone(&now),
                sleep: tokio_sleep(),
            },
            &secrets,
        )
        .ok()?;
        let policy = environment_auth_policy::make(&AuthPolicyConfig {
            mode: &self.mode,
            host: self.host.as_deref(),
            port: self.port,
            state_dir: &self.state_dir,
            environment_id: &stores.environment_id,
            development: false,
        });
        environment_auth::make(EnvironmentAuthDeps {
            config: EnvironmentAuthConfig {
                mode: self.mode.clone(),
                ..EnvironmentAuthConfig::default()
            },
            policy,
            // Any other policy revokes sessions when the service starts.
            managed_policy: PolicyDocument::default(),
            pairing_links: Arc::new(stored_bootstrap_grant::make(pairing_deps).ok()?),
            sessions,
            secrets: Arc::new(secrets),
            now,
        })
        .await
        .ok()
    }

    /// Node judged the request at some moment from `began_ms` to `ended_ms`, so agreeing with it
    /// at either end is enough: a credential may expire in between.
    async fn check(
        &self,
        request: &Value,
        node: &NodeAnswer,
        began_ms: i64,
        ended_ms: i64,
    ) -> Outcome {
        let config = self.clone();
        let stores = match tokio::task::spawn_blocking(move || config.open()).await {
            Ok(Ok(stores)) => stores,
            Ok(Err(reason)) => return Outcome::Unchecked(reason),
            Err(_) => return Outcome::Unchecked("interrupted"),
        };
        let mut outcome = Outcome::Unchecked("no service");
        for at_ms in [began_ms, ended_ms] {
            let Some(auth) = self.service(&stores, at_ms).await else {
                return Outcome::Unchecked("no service");
            };
            let answer = auth
                .authenticate_web_socket_upgrade(request, AuthWebSocketTicketUse::Rpc)
                .await;
            outcome = judge(node, &answer, began_ms);
            if !matches!(outcome, Outcome::Mismatched(_)) {
                break;
            }
        }
        outcome
    }
}

fn judge(
    node: &NodeAnswer,
    here: &Result<AuthenticatedSession, AuthenticateError>,
    began_ms: i64,
) -> Outcome {
    match (node, here) {
        (_, Err(AuthenticateError::Internal(_))) => Outcome::Unchecked("store failed"),
        (NodeAnswer::Accepted(frame), Ok(session)) => compare(frame, session),
        (NodeAnswer::Accepted(_), Err(AuthenticateError::Credential(error))) => {
            let refusal = session_refusal(error);
            if refusal.and_then(revoked_at_ms) >= Some(began_ms) {
                return Outcome::Unchecked("revoked meanwhile");
            }
            let code =
                refusal.map_or_else(|| told_reason(error), SessionCredentialInvalidError::tag);
            Outcome::Mismatched(vec![Mismatch::RefusedHere(code)])
        }
        (
            NodeAnswer::Refused {
                reason,
                dpop_failure_reason,
            },
            Ok(session),
        ) => {
            // Only Node's store knows the spent proofs. A refusal without a readable reason may
            // be one of them.
            let may_be_replay = match dpop_failure_reason.as_deref() {
                Some(dpop) => dpop == "replay",
                None => reason.is_none() && session.proof_key_thumbprint.is_some(),
            };
            if may_be_replay {
                Outcome::Unchecked("replayed proof")
            } else {
                Outcome::Mismatched(vec![Mismatch::AcceptedHere])
            }
        }
        (
            NodeAnswer::Refused {
                reason,
                dpop_failure_reason,
            },
            Err(AuthenticateError::Credential(error)),
        ) => {
            let same = reason.as_deref().is_none_or(|reason| {
                reason == server_auth_credential_reason(error)
                    && dpop_failure_reason.as_deref() == server_auth_dpop_failure_reason(error)
            });
            if same {
                Outcome::Agreed
            } else {
                Outcome::Mismatched(vec![Mismatch::RefusalReason(told_reason(error))])
            }
        }
    }
}

/// Compares the fields the frame has. An older Node sends no subject and no expiry.
fn compare(frame: &Value, session: &AuthenticatedSession) -> Outcome {
    let expires_at = format_iso_millis(session.expires_at_ms);
    let fields = [
        ("sessionId", json!(session.session_id), Mismatch::SessionId),
        ("subject", json!(session.subject), Mismatch::Subject),
        ("scopes", json!(session.scopes), Mismatch::Scopes),
        ("expiresAt", json!(expires_at), Mismatch::Expiry),
    ];
    let different: Vec<Mismatch> = fields
        .iter()
        .filter(|(key, here, _)| frame.get(key).is_some_and(|node| node != here))
        .map(|(_, _, kind)| *kind)
        .collect();
    if !different.is_empty() {
        return Outcome::Mismatched(different);
    }
    if fields.iter().any(|(key, _, _)| frame.get(key).is_none()) {
        return Outcome::Unchecked("the rest agreed, but Node did not send every field");
    }
    Outcome::Agreed
}

fn told_reason(error: &ServerAuthCredentialError) -> &'static str {
    server_auth_dpop_failure_reason(error).unwrap_or_else(|| server_auth_credential_reason(error))
}

fn session_refusal(error: &ServerAuthCredentialError) -> Option<&SessionCredentialInvalidError> {
    let ServerAuthCredentialError::ServerAuthInvalidCredentialError(error) = error else {
        return None;
    };
    match error.cause.as_ref()? {
        ServerAuthErrorCause::SessionCredential(cause) => match cause.as_ref() {
            SessionCredentialError::Invalid(refusal) => Some(refusal),
            SessionCredentialError::Internal(_) => None,
        },
        _ => None,
    }
}

fn revoked_at_ms(refusal: &SessionCredentialInvalidError) -> Option<i64> {
    match refusal {
        SessionCredentialInvalidError::SessionTokenRevokedError { revoked_at_ms, .. }
        | SessionCredentialInvalidError::WebSocketSessionRevokedError { revoked_at_ms, .. } => {
            Some(*revoked_at_ms)
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "upgrade_shadow_tests.rs"]
mod tests;
