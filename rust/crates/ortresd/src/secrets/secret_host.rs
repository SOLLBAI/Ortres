//! The server's one resolver of secrets in secret providers, for this process and for Node
//! (`internal.secrets.*`, apps/server/src/secrets/SecretResolver.ts), and
//! `server.checkSecretSource`. Values go to Node alone: never log them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_protocol::{Failure, Router};
use ortres_shared::host_process;
use serde_json::{Value, json};

use super::secret_check::{SecretSourceCheckResult, read_fresh};
use super::secret_request_rpc::read_reference;
use crate::forge::secret_provider_onepassword::server_driver as one_password;
use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner;
use crate::server_secret_resolver::{self, SecretProviderDriver, SecretReference, SecretResolver};
use crate::source_control::server_source_control_host::ReadSettings;

pub static SECRETS: OnceLock<Arc<SecretHost>> = OnceLock::new();

pub const CHECK: &str = "server.checkSecretSource";
pub const CHECK_SCOPE: &str = "settings:write";

const READ: &str = "internal.secrets.read";
const INVALIDATE: &str = "internal.secrets.invalidate";

/// Rebuilds and probes the provider instances that read a secret, which Node runs.
const APPLY: &str = "applySecret";
/// Past the probes of several slow provider CLIs.
const APPLY_TIMEOUT: Duration = Duration::from_secs(300);

pub struct SecretHost {
    node: Arc<NodeCalls>,
    read_settings: ReadSettings,
    /// The settings Node last sent with a read, for the ones only Node can read.
    sent: Arc<Mutex<Option<Value>>>,
    resolver: Arc<SecretResolver>,
}

impl SecretHost {
    pub fn new(
        node: Arc<NodeCalls>,
        read_settings: ReadSettings,
        drivers: Vec<Arc<dyn SecretProviderDriver>>,
    ) -> Self {
        let sent: Arc<Mutex<Option<Value>>> = Arc::default();
        let (read, last_sent) = (Arc::clone(&read_settings), Arc::clone(&sent));
        let settings = move || {
            read().or_else(|| {
                let sent = last_sent.lock().unwrap_or_else(PoisonError::into_inner);
                sent.clone()
            })
        };
        let resolver = server_secret_resolver::over_settings(drivers, Arc::new(settings));
        Self {
            node,
            read_settings,
            sent,
            resolver: Arc::new(resolver),
        }
    }

    pub fn production(node: Arc<NodeCalls>, read_settings: ReadSettings) -> Self {
        let driver = one_password::driver(run_one_password(), std::env::temp_dir());
        Self::new(node, read_settings, vec![Arc::new(driver)])
    }

    pub fn resolver(&self) -> Arc<SecretResolver> {
        Arc::clone(&self.resolver)
    }

    /// Whether this process can read the settings in force, and needs no copy that Node sent.
    pub fn reads_settings(&self) -> bool {
        (self.read_settings)().is_some()
    }

    /// `SecretCheck.check`. Node does it again when it cannot be told of the secret: a check can
    /// be repeated.
    pub async fn check(&self, payload: &Value) -> Result<Value, Failure> {
        let reference = check_input(payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
        if !self.reads_settings() {
            return Err(hand_back_because(HandBack::Unsupported));
        }
        let result = match read_fresh(&self.resolver, &reference).await {
            Err(failed) => failed,
            Ok(value) => {
                let applied = json!({ "reference": wire(&reference), "value": value });
                let applied = self.node.call(APPLY, applied, APPLY_TIMEOUT).await;
                applied.map_err(|_| hand_back_because(HandBack::NodeCall))?;
                SecretSourceCheckResult::Resolved
            }
        };
        serde_json::to_value(result).map_err(|error| Failure::Die(json!(error.to_string())))
    }

    /// The `secretProviders` in force, which Node sent: under a managed policy only it knows them.
    pub fn remember(&self, providers: &Value) {
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        *sent = Some(json!({ "secretProviders": providers }));
    }

    async fn read(&self, payload: &Value) -> Option<Value> {
        let references = references(payload.get("references")?)?;
        let fresh = payload.get("fresh")?.as_bool()?;
        let providers = payload.get("secretProviders")?;
        providers.is_object().then_some(())?;
        self.remember(providers);
        Some(json!(self.resolver.read(&references, fresh).await))
    }

    async fn invalidate(&self, payload: &Value) -> Option<Value> {
        let forgotten = match payload.get("references")? {
            Value::Null => None,
            listed => Some(references(listed)?),
        };
        self.resolver.invalidate(forgotten.as_deref()).await;
        Some(Value::Null)
    }
}

/// `op`, with the environment of now: Node repairs the PATH after this process has started.
fn run_one_password() -> one_password::SpawnFn {
    Arc::new(|arguments: Vec<String>| {
        let environment = host_process::environment().into_iter();
        let environment: HashMap<_, _> = environment
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        let runner = process_runner::make(
            Arc::new(NodeChildProcessSpawner::default()),
            host_process::platform(),
            environment,
            None,
        );
        let binary = one_password::ONE_PASSWORD_BINARY.to_owned();
        one_password::process_spawn(Arc::new(runner), binary)(arguments)
    })
}

fn wire(reference: &SecretReference) -> Value {
    json!({ "provider": reference.provider, "reference": reference.reference })
}

fn references(listed: &Value) -> Option<Vec<SecretReference>> {
    listed.as_array()?.iter().map(read_reference).collect()
}

fn check_input(payload: &Value) -> Option<SecretReference> {
    read_reference(payload.get("source")?)
}

pub fn is_valid_check(payload: &Value) -> bool {
    check_input(payload).is_some()
}

/// Answers a client, whose scope the caller has checked.
pub async fn check_for_client(
    host: Option<Arc<SecretHost>>,
    payload: &Value,
) -> Result<Value, Failure> {
    let host = host.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    host.check(payload).await
}

async fn answer(
    host: Option<Arc<SecretHost>>,
    tag: &str,
    payload: &Value,
) -> Result<Value, Failure> {
    let host = host.ok_or_else(|| Failure::Die(json!("Secrets are not served yet")))?;
    let answer = match tag {
        READ => host.read(payload).await,
        INVALIDATE => host.invalidate(payload).await,
        _ => None,
    };
    answer.ok_or_else(|| Failure::Die(json!(format!("Invalid payload for {tag}"))))
}

/// What Node calls.
pub fn routes(router: Router) -> Router {
    [READ, INVALIDATE].into_iter().fold(router, |router, tag| {
        router.unary(tag, move |payload, _| {
            async move { answer(SECRETS.get().cloned(), tag, &payload).await }.boxed()
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "secret_host_tests.rs"]
mod secret_host_tests;
#[cfg(test)]
pub(crate) use secret_host_tests::test_support;
