//! `answerHealthRequest` and `mintCredential` of `apps/server/src/cloud/CloudLink.ts`: what the
//! relay asks of this environment with a proof it signed, for when ortresd owns sign-in
//! (`auth/owner.rs`). ortresd then is the only writer of the markers that spend these proofs.
//!
//! A `t3` command can change the link too, so its secrets are read for each request and kept
//! nowhere.
//! Proofs and replies hold credentials: nothing here has a `Debug`, and only fixed names are logged.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use axum::http::StatusCode;
use futures::future::{BoxFuture, FutureExt as _};
use jiff::Timestamp;
use ortres_shared::relay_jwt::{
    RELAY_HEALTH_REQUEST_TYP, RELAY_HEALTH_RESPONSE_TYP, RELAY_MINT_REQUEST_TYP,
    RELAY_MINT_RESPONSE_TYP, normalize_relay_issuer,
};
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::cloud_mint_keys::{CLOUD_MINT_KEY_MANIFEST, MintKeySet};
use super::config::{
    CLOUD_LINKED_USER_ID, CLOUD_MINT_PUBLIC_KEY, RELAY_ISSUER_SECRET, RELAY_URL_SECRET,
};
use super::environment_keys::{self, EnvironmentSigningKey, bytes_to_string};
use super::relay_proof::{Expected, RelayProof};
use crate::auth::environment_auth::{
    CreatePairingLinkError, EnvironmentAuth, ServerAuthErrorCause, ServerAuthInternalError,
};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::server_settings::under_policy;

const RESPONSE_LIFETIME_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RelayRequest {
    Health,
    Mint,
}

/// `requireConnectDeviceApproval`. `None` when only Node could say.
pub type ApprovalSource = Arc<dyn Fn() -> Option<bool> + Send + Sync>;
/// The `ExecutionEnvironmentDescriptor`.
pub type DescriptorSource = Arc<dyn Fn() -> BoxFuture<'static, Option<Value>> + Send + Sync>;
pub type Now = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Read for each request.
pub fn approval_in(settings_path: PathBuf) -> ApprovalSource {
    Arc::new(move || {
        // The file does not hold what a managed policy locks; the settings' owner does.
        if let Some(owner) = under_policy() {
            let settings = owner(&settings_path)?;
            return settings.get("requireConnectDeviceApproval")?.as_bool();
        }
        let raw = match std::fs::read(&settings_path) {
            Ok(raw) => String::from_utf8(raw).ok()?,
            Err(error) if error.kind() == ErrorKind::NotFound => return Some(false),
            Err(_) => return None,
        };
        let settings = crate::lenient_json::parse_lenient_json(&raw)?;
        match settings.as_object()?.get("requireConnectDeviceApproval") {
            None => Some(false),
            Some(required) => required.as_bool(),
        }
    })
}

/// The descriptor that `server.getConfig` holds.
pub fn server_descriptor() -> DescriptorSource {
    Arc::new(|| {
        async {
            let parts = crate::server_get_config::parts().await?;
            parts.environment().await
        }
        .boxed()
    })
}

/// A refusal as `cloud/http.ts` words it for the client.
pub struct ConnectRefusal {
    pub status: StatusCode,
    tag: &'static str,
    message: String,
    endpoint_runtime_status: Option<Box<Value>>,
}

impl ConnectRefusal {
    pub(super) fn new(status: StatusCode, tag: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            tag,
            message: message.into(),
            endpoint_runtime_status: None,
        }
    }

    pub(super) fn endpoint_unavailable(message: &str, status: Value) -> Self {
        Self {
            endpoint_runtime_status: Some(Box::new(status)),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "EnvironmentCloudEndpointUnavailableError",
                message,
            )
        }
    }

    pub(super) fn internal(error: &str, message: impl Into<String>) -> Self {
        tracing::error!(error, "an Ortres Connect request failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "EnvironmentHttpInternalServerError",
            message,
        )
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub(super) fn endpoint_runtime_status(&self) -> Option<&Value> {
        self.endpoint_runtime_status.as_deref()
    }

    pub fn body(&self) -> Value {
        let mut body = json!({ "_tag": self.tag, "message": self.message });
        if let Some(status) = &self.endpoint_runtime_status {
            body["endpointRuntimeStatus"] = Value::clone(status);
        }
        body
    }
}

impl From<ServerAuthInternalError> for ConnectRefusal {
    fn from(error: ServerAuthInternalError) -> Self {
        Self::internal(error.tag(), error.to_string())
    }
}

impl RelayRequest {
    fn name(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Mint => "mint",
        }
    }

    /// The marker names of a proof: a digest, as relay-signed text must not name a file.
    fn markers(self, proof: &RelayProof) -> [String; 2] {
        let marker = |part: &str, value: &str| {
            let digest = hex::encode(Sha256::digest(value.as_bytes()));
            format!("cloud-{}-{part}-{digest}", self.name())
        };
        [marker("jti", &proof.jti), marker("nonce", &proof.nonce)]
    }

    fn rejected(self) -> ConnectRefusal {
        ConnectRefusal::new(
            StatusCode::UNAUTHORIZED,
            "EnvironmentHttpUnauthorizedError",
            format!("Invalid cloud {} request.", self.name()),
        )
    }

    fn replayed(self) -> ConnectRefusal {
        ConnectRefusal::new(
            StatusCode::CONFLICT,
            "EnvironmentHttpConflictError",
            format!("Cloud {} request was already consumed.", self.name()),
        )
    }

    /// `CloudLinkInternalError`.
    fn failed(self, error: &str) -> ConnectRefusal {
        let message = match self {
            Self::Health => "Could not answer cloud health request.",
            Self::Mint => "Could not issue cloud connection credential.",
        };
        ConnectRefusal::internal(error, message)
    }
}

/// A proof that was good and is now spent.
struct Spent {
    proof: RelayProof,
    /// Normalized.
    relay_issuer: String,
    now_ms: i64,
}

fn keys_unavailable(request: RelayRequest) -> ConnectRefusal {
    ConnectRefusal::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "EnvironmentCloudMintKeysUnavailableError",
        format!("Could not fetch cloud {} signing keys.", request.name()),
    )
}

struct Inner {
    secrets: Arc<ServerSecretStore>,
    environment_id: String,
    signing_key: Arc<EnvironmentSigningKey>,
    requires_approval: ApprovalSource,
    descriptor: DescriptorSource,
    now: Now,
}

pub struct ConnectCredentials {
    auth: EnvironmentAuth,
    inner: Arc<Inner>,
}

pub struct ConnectSources {
    pub requires_approval: ApprovalSource,
    pub descriptor: DescriptorSource,
    pub now: Now,
}

impl ConnectSources {
    pub fn of_server(settings_path: PathBuf) -> Self {
        Self {
            requires_approval: approval_in(settings_path),
            descriptor: server_descriptor(),
            now: Arc::new(|| Timestamp::now().as_millisecond()),
        }
    }
}

impl ConnectCredentials {
    /// Reads or creates the key that signs for this environment. Call it off the async threads and
    /// before Node builds its own Connect, so that Node only ever finds the key.
    pub fn open(
        auth: EnvironmentAuth,
        secrets: Arc<ServerSecretStore>,
        environment_id: String,
        sources: ConnectSources,
    ) -> Result<Self, String> {
        let signing_key =
            environment_keys::layer(&*secrets).map_err(|error| error.tag().to_owned())?;
        Ok(Self {
            auth,
            inner: Arc::new(Inner {
                secrets,
                environment_id,
                signing_key: Arc::new(signing_key),
                requires_approval: sources.requires_approval,
                descriptor: sources.descriptor,
                now: sources.now,
            }),
        })
    }

    /// The key that `cloud_link.rs` signs with too.
    pub fn signing_key(&self) -> Arc<EnvironmentSigningKey> {
        Arc::clone(&self.inner.signing_key)
    }

    /// The body of the reply to `proof`, which is trimmed and not empty. Node sends it, and not a
    /// refusal, with `cache-control: no-store` and `pragma: no-cache`.
    pub async fn answer(
        &self,
        request: RelayRequest,
        proof: String,
    ) -> Result<Value, ConnectRefusal> {
        self.ensure_mint_keys(request, &proof).await?;
        let spent = self
            .blocking(request, move |inner| inner.spend(request, &proof))
            .await??;
        match request {
            RelayRequest::Health => self.health(spent).await,
            RelayRequest::Mint => self.mint(spent).await,
        }
    }

    async fn ensure_mint_keys(
        &self,
        request: RelayRequest,
        proof: &str,
    ) -> Result<(), ConnectRefusal> {
        let Some(kid) = super::relay_proof::token_kid(proof) else {
            return Ok(());
        };
        let inner = Arc::clone(&self.inner);
        let lookup = tokio::task::spawn_blocking(move || {
            let public_key = inner
                .secret(CLOUD_MINT_PUBLIC_KEY)
                .map_err(|error| request.failed(error.tag()))?
                .ok_or_else(|| {
                    ConnectRefusal::from(
                        ServerAuthInternalError::ServerAuthCloudMintPublicKeyMissingError,
                    )
                })?;
            let stored = inner
                .secrets
                .get(CLOUD_MINT_KEY_MANIFEST)
                .map_err(|error| request.failed(error.tag()))?;
            let Some(set) = MintKeySet::load(&public_key, stored.as_deref()) else {
                return Ok(None);
            };
            if set.has_kid(&kid) {
                return Ok(None);
            }
            let Some(relay_url) = inner
                .secret(RELAY_URL_SECRET)
                .map_err(|error| request.failed(error.tag()))?
            else {
                return Ok(None);
            };
            Ok::<_, ConnectRefusal>(Some((
                normalize_relay_issuer(&relay_url),
                set.generation(),
                public_key,
            )))
        })
        .await
        .map_err(|_| request.failed("task"))??;
        let Some((relay_url, generation, pinned)) = lookup else {
            return Ok(());
        };
        let url = format!("{relay_url}/v1/cloud-mint-keys?after={generation}");
        let client = ortres_provider::outbound_client::client_builder()
            .timeout(std::time::Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| request.failed("keys"))?;
        let response = client
            .get(url)
            .send()
            .await
            .map_err(|_| keys_unavailable(request))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !response.status().is_success() {
            return Err(keys_unavailable(request));
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| keys_unavailable(request))?;
        if body.len() > 1024 * 1024 {
            return Err(keys_unavailable(request));
        }
        let body: Value = serde_json::from_slice(&body).map_err(|_| keys_unavailable(request))?;
        let manifests: Vec<String> = body
            .get("manifests")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(256)
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if manifests.is_empty() {
            return Ok(());
        }
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || -> Result<(), ConnectRefusal> {
            let current = inner
                .secret(CLOUD_MINT_PUBLIC_KEY)
                .map_err(|error| request.failed(error.tag()))?;
            if current.as_deref() != Some(pinned.as_str()) {
                return Ok(());
            }
            let stored = inner
                .secrets
                .get(CLOUD_MINT_KEY_MANIFEST)
                .map_err(|error| request.failed(error.tag()))?;
            let Some(mut set) = MintKeySet::load(&pinned, stored.as_deref()) else {
                return Ok(());
            };
            let mut changed = false;
            for token in manifests {
                changed |= set.follow(&token);
            }
            if changed && let Some(value) = set.stored_value() {
                inner
                    .secrets
                    .set(CLOUD_MINT_KEY_MANIFEST, &value)
                    .map_err(|error| request.failed(error.tag()))?;
            }
            Ok(())
        })
        .await
        .map_err(|_| request.failed("task"))??;
        Ok(())
    }

    async fn blocking<T: Send + 'static>(
        &self,
        request: RelayRequest,
        work: impl FnOnce(&Inner) -> T + Send + 'static,
    ) -> Result<T, ConnectRefusal> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || work(&inner))
            .await
            .map_err(|_| request.failed("task"))
    }

    async fn health(&self, spent: Spent) -> Result<Value, ConnectRefusal> {
        let inner = &self.inner;
        let descriptor = (inner.descriptor)()
            .await
            .ok_or_else(|| RelayRequest::Health.failed("descriptor"))?;
        let checked_at = format_iso_millis(spent.now_ms);
        let mut claims = inner.response_claims(&spent, spent.now_ms + RESPONSE_LIFETIME_MS);
        claims.insert("requestNonce".to_owned(), json!(spent.proof.nonce));
        claims.insert("status".to_owned(), json!("online"));
        claims.insert("descriptor".to_owned(), descriptor.clone());
        claims.insert("checkedAt".to_owned(), json!(checked_at));
        let proof = inner
            .signing_key
            .sign(RELAY_HEALTH_RESPONSE_TYP, &claims)
            .map_err(
                |error| ServerAuthInternalError::ServerAuthCloudHealthJwtSigningError {
                    cause: ServerAuthErrorCause::Defect(error.diagnostic_code()),
                },
            )?;
        Ok(json!({
            "environmentId": inner.environment_id,
            "status": "online",
            "descriptor": descriptor,
            "checkedAt": checked_at,
            "proof": proof,
        }))
    }

    async fn mint(&self, spent: Spent) -> Result<Value, ConnectRefusal> {
        const REQUEST: RelayRequest = RelayRequest::Mint;
        let inner = &self.inner;
        let client_key = spent
            .proof
            .client_key
            .as_deref()
            .ok_or_else(|| REQUEST.rejected())?;
        let requires_approval = self
            .blocking(REQUEST, |inner| (inner.requires_approval)())
            .await?
            .ok_or_else(|| REQUEST.failed("settings"))?;
        let issued = self
            .auth
            .issue_connect_credential(client_key, requires_approval)
            .await
            .map_err(|error| match error {
                CreatePairingLinkError::Internal(error) => ConnectRefusal::from(error),
                CreatePairingLinkError::PolicyRefused(error) => ConnectRefusal::new(
                    StatusCode::FORBIDDEN,
                    "EnvironmentHttpForbiddenError",
                    error.to_string(),
                ),
            })?;
        let credential = issued.credential.value();
        let mut claims = inner.response_claims(&spent, issued.expires_at_ms);
        claims.insert("clientProofKeyThumbprint".to_owned(), json!(client_key));
        claims.insert("requestNonce".to_owned(), json!(spent.proof.nonce));
        claims.insert("credential".to_owned(), json!(credential));
        let proof = inner
            .signing_key
            .sign(RELAY_MINT_RESPONSE_TYP, &claims)
            .map_err(
                |error| ServerAuthInternalError::ServerAuthCloudMintJwtSigningError {
                    cause: ServerAuthErrorCause::Defect(error.diagnostic_code()),
                },
            )?;
        Ok(json!({
            "credential": credential,
            "expiresAt": format_iso_millis(issued.expires_at_ms),
            "proof": proof,
        }))
    }
}

impl Inner {
    /// The claims that both replies start with.
    fn response_claims(&self, spent: &Spent, expires_at_ms: i64) -> Map<String, Value> {
        let claims = [
            ("iss", json!(format!("t3-env:{}", self.environment_id))),
            ("aud", json!(spent.relay_issuer)),
            ("sub", json!(self.environment_id)),
            ("jti", json!(uuid::Uuid::new_v4().to_string())),
            ("iat", json!(spent.now_ms.div_euclid(1000))),
            ("exp", json!(expires_at_ms.div_euclid(1000))),
            ("environmentId", json!(self.environment_id)),
        ];
        claims
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect()
    }

    fn secret(&self, name: &str) -> Result<Option<String>, SecretStoreError> {
        Ok(self.secrets.get(name)?.map(|bytes| bytes_to_string(&bytes)))
    }

    /// Checks `proof` against the link as it is now, and spends it.
    fn spend(&self, request: RelayRequest, proof: &str) -> Result<Spent, ConnectRefusal> {
        let unreadable = |error: SecretStoreError| request.failed(error.tag());
        let public_key = self
            .secret(CLOUD_MINT_PUBLIC_KEY)
            .map_err(unreadable)?
            .ok_or(ServerAuthInternalError::ServerAuthCloudMintPublicKeyMissingError)?;
        let relay_issuer = match self.secret(RELAY_ISSUER_SECRET).map_err(unreadable)? {
            Some(issuer) => issuer,
            None => self
                .secret(RELAY_URL_SECRET)
                .map_err(unreadable)?
                .ok_or(ServerAuthInternalError::ServerAuthCloudRelayIssuerMissingError)?,
        };
        let relay_issuer = normalize_relay_issuer(&relay_issuer);
        let cloud_user_id = self
            .secret(CLOUD_LINKED_USER_ID)
            .map_err(
                |error| ServerAuthInternalError::ServerAuthLinkedCloudAccountReadError {
                    cause: error.into(),
                },
            )?
            .ok_or(ServerAuthInternalError::ServerAuthLinkedCloudAccountMissingError)?;
        let now_ms = (self.now)();
        let (typ, scope) = match request {
            RelayRequest::Health => (RELAY_HEALTH_REQUEST_TYP, "environment:status"),
            RelayRequest::Mint => (RELAY_MINT_REQUEST_TYP, "environment:connect"),
        };
        let expected = Expected {
            typ,
            issuer: &relay_issuer,
            environment_id: &self.environment_id,
            cloud_user_id: &cloud_user_id,
            scope,
            names_client_key: request == RelayRequest::Mint,
            now_seconds: now_ms.div_euclid(1000),
        };
        let stored_manifest = self
            .secrets
            .get(CLOUD_MINT_KEY_MANIFEST)
            .map_err(unreadable)?;
        let keys = MintKeySet::load(&public_key, stored_manifest.as_deref())
            .ok_or_else(|| request.rejected())?;
        let proof = keys
            .verify(proof, &expected)
            .ok_or_else(|| request.rejected())?;
        // Both are made whatever the other met, so that a proof refused here is spent as a whole.
        let at = format_iso_millis(now_ms);
        let [jti, nonce] =
            request
                .markers(&proof)
                .map(|name| match self.secrets.create(&name, at.as_bytes()) {
                    Ok(()) => Ok(true),
                    Err(error) if error.is_secret_already_exists() => Ok(false),
                    Err(error) => Err(unreadable(error)),
                });
        if !(jti? & nonce?) {
            return Err(request.replayed());
        }
        Ok(Spent {
            proof,
            relay_issuer,
            now_ms,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "connect_credentials_tests.rs"]
pub(super) mod tests;
