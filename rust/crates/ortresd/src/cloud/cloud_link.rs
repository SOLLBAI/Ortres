//! The link of `apps/server/src/cloud/CloudLink.ts`: made, kept and ended with the relay, together
//! with the tunnel that belongs to it.
//!
//! A link has one owner. This one is built only while ortresd owns sign-in, and then no Node code
//! may write a Connect secret, run cloudflared or ask the relay about the link.
//!
//! Whatever changes the link runs in a task of its own: a client that goes away must not stop it
//! between two writes. Nothing here has a `Debug`, as requests and secrets hold credentials.
// `auth/owner.rs` builds this once Node's writers stand down then.
#![allow(dead_code)]

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use futures::future::{BoxFuture, FutureExt as _};
use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::js_text::js_trim;
use ortres_shared::relay_jwt::{
    RELAY_LINK_PROOF_TYP, RELAY_MANAGED_TUNNEL_RECOVERY_TYP, decode_relay_jwt,
    normalize_relay_issuer,
};
use reqwest::Method;
use serde_json::{Map, Value, json};

use super::cli_credential::{CliCredential, CliCredentialError};
use super::config::{
    CLOUD_ENDPOINT_CONFIRMED_ORIGIN, CLOUD_LINK_REVOKED, HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
    ManagedEndpointConfirmedOrigin, PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_URL_SECRET,
    decode_confirmed_origin, encode_confirmed_origin_json,
};
use super::connect_credentials::{ConnectRefusal, DescriptorSource, Now};
use super::environment_keys::EnvironmentSigningKey;
use super::link_checks::LocalOrigin;
use super::link_state::{
    DesiredLink, LinkState, RelayAccount, RelayConfig, StoredTunnel, normalize_secure_relay_url,
};
use super::managed_endpoint_runtime::{
    CloudManagedEndpointRuntime, CloudManagedEndpointRuntimeStatus,
    RelayManagedEndpointRuntimeConfig, is_retryable_managed_endpoint_runtime_status,
};
use super::relay_response::{Rejection, RelayCall, RelayRequestError, call_relay};
use crate::auth::environment_auth::{ServerAuthErrorCause, ServerAuthInternalError};
use crate::auth_server_secret_store::SecretStoreError;
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// `MANAGED_ENDPOINT_PROVISION_REQUEST_TIMEOUT`: the relay makes a tunnel meanwhile.
const PROVISION_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const LINK_PROOF_LIFETIME_SECONDS: i64 = 5 * 60;
const RECOVERY_PROOF_LIFETIME_SECONDS: i64 = 60;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const MAX_ACTIVATION_DELAY: Duration = Duration::from_secs(30);

/// What the link needs of cloudflared.
pub trait Tunnel: Send + Sync + 'static {
    fn apply(
        &self,
        config: Option<RelayManagedEndpointRuntimeConfig>,
    ) -> BoxFuture<'static, CloudManagedEndpointRuntimeStatus>;
    fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig);
    fn hostname(&self) -> BoxFuture<'static, Option<String>>;
    /// Where cloudflared sends the requests for that hostname.
    fn ingress_origin(&self) -> BoxFuture<'static, Option<String>>;
}

impl Tunnel for Arc<CloudManagedEndpointRuntime> {
    fn apply(
        &self,
        config: Option<RelayManagedEndpointRuntimeConfig>,
    ) -> BoxFuture<'static, CloudManagedEndpointRuntimeStatus> {
        let runtime = Arc::clone(self);
        async move { runtime.apply_config(config).await }.boxed()
    }

    fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig) {
        CloudManagedEndpointRuntime::request_recovery(self, config);
    }

    fn hostname(&self) -> BoxFuture<'static, Option<String>> {
        let runtime = Arc::clone(self);
        async move { runtime.inspect_connector().await?.hostname }.boxed()
    }

    fn ingress_origin(&self) -> BoxFuture<'static, Option<String>> {
        let runtime = Arc::clone(self);
        async move { runtime.inspect_connector().await?.origin }.boxed()
    }
}

/// Whether another try can help, as `shouldRetryCloudLink` and its callers ask.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Retry {
    Never,
    /// Something on this machine failed.
    Local,
    /// cloudflared did not start.
    Connector,
    /// The relay is unavailable, and may have asked for this many milliseconds.
    Relay(Option<u64>),
}

pub struct LinkError {
    pub retry: Retry,
    refusal: ConnectRefusal,
    rejection: Option<Rejection>,
}

impl LinkError {
    pub fn message(&self) -> &str {
        self.refusal.message()
    }

    fn internal(cause: &str, message: &str) -> Self {
        Self {
            retry: Retry::Local,
            refusal: ConnectRefusal::internal(cause, message),
            rejection: None,
        }
    }

    fn permanent(status: StatusCode, tag: &'static str, message: &str) -> Self {
        Self {
            retry: Retry::Never,
            refusal: ConnectRefusal::new(status, tag, message),
            rejection: None,
        }
    }

    fn bad_request(message: &str) -> Self {
        Self::permanent(
            StatusCode::BAD_REQUEST,
            "EnvironmentHttpBadRequestError",
            message,
        )
    }

    fn local_origin() -> Self {
        Self::bad_request("Could not resolve local environment origin.")
    }

    fn not_linked() -> Self {
        Self::bad_request("Link this environment to Ortres Connect first.")
    }

    fn unavailable(message: &str, status: Value) -> Self {
        Self {
            retry: Retry::Connector,
            refusal: ConnectRefusal::endpoint_unavailable(message, status),
            rejection: None,
        }
    }

    fn not_started(status: &CloudManagedEndpointRuntimeStatus) -> Self {
        Self::unavailable(
            "Managed endpoint runtime could not be started.",
            json!(status),
        )
    }
}

impl From<ConnectRefusal> for LinkError {
    fn from(refusal: ConnectRefusal) -> Self {
        let retry = match refusal.status {
            StatusCode::INTERNAL_SERVER_ERROR => Retry::Local,
            StatusCode::SERVICE_UNAVAILABLE => Retry::Connector,
            _ => Retry::Never,
        };
        Self {
            retry,
            refusal,
            rejection: None,
        }
    }
}

impl From<LinkError> for ConnectRefusal {
    fn from(error: LinkError) -> Self {
        error.refusal
    }
}

impl From<RelayRequestError> for LinkError {
    fn from(error: RelayRequestError) -> Self {
        let (status, tag) = match error.rejection {
            Rejection::Unauthorized => {
                (StatusCode::UNAUTHORIZED, "EnvironmentHttpUnauthorizedError")
            }
            Rejection::Forbidden => (StatusCode::FORBIDDEN, "EnvironmentHttpForbiddenError"),
            Rejection::Rejected => (StatusCode::BAD_REQUEST, "EnvironmentHttpBadRequestError"),
            Rejection::Unavailable => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "EnvironmentHttpInternalServerError",
            ),
        };
        Self {
            retry: match error.rejection {
                Rejection::Unavailable => Retry::Relay(error.retry_after_ms),
                _ => Retry::Never,
            },
            refusal: ConnectRefusal::new(status, tag, error.description),
            rejection: Some(error.rejection),
        }
    }
}

const PERSIST: &str = "Could not persist environment relay configuration.";
const PERSIST_DESIRED: &str = "Could not persist desired Ortres Connect link state.";
const READ: &str = "Could not read environment relay configuration.";
const READ_PREFERENCES: &str = "Could not read environment cloud preferences.";
const PERSIST_PREFERENCES: &str = "Could not persist environment cloud preferences.";
const LIVE_ACTIVITY: &str = "Could not update Ortres Connect Live Activity preferences.";

/// `ManagedTunnelRegistration`.
pub enum Registration {
    NotLinked,
    Superseded,
    Revoked,
    RecoveryRequired(RelayManagedEndpointRuntimeConfig),
    Ready(CloudManagedEndpointRuntimeStatus),
}

/// `RelayLinkProofRequest`, but for the origin that the caller names: the tunnel must reach this
/// server, so only its own address is signed.
pub struct LinkProofRequest {
    challenge: String,
    relay_issuer: String,
    endpoint: Value,
    provider_kind: String,
}

impl LinkProofRequest {
    /// `None` for a payload that the schema refuses.
    pub fn decode(payload: &Map<String, Value>) -> Option<Self> {
        let trimmed = |value: &Value, name: &str| {
            let value = js_trim(value.get(name)?.as_str()?);
            (!value.is_empty()).then(|| value.to_owned())
        };
        let endpoint = payload.get("endpoint")?;
        let provider_kind = endpoint.get("providerKind")?.as_str()?;
        let origin = payload.get("origin")?;
        trimmed(origin, "localHttpHost")?;
        let port = origin.get("localHttpPort")?.as_f64()?;
        let is_known = matches!(provider_kind, "manual" | "cloudflare_tunnel" | "t3_relay");
        if !is_known || port.fract() != 0.0 || !(1.0..=65_535.0).contains(&port) {
            return None;
        }
        Some(Self {
            challenge: payload.get("challenge")?.as_str()?.to_owned(),
            relay_issuer: payload.get("relayIssuer")?.as_str()?.to_owned(),
            endpoint: json!({
                "httpBaseUrl": trimmed(endpoint, "httpBaseUrl")?,
                "wsBaseUrl": trimmed(endpoint, "wsBaseUrl")?,
                "providerKind": provider_kind,
            }),
            provider_kind: provider_kind.to_owned(),
        })
    }
}

pub struct Preferences {
    pub publish_agent_activity: bool,
    pub hold_webhooks_while_offline: Option<bool>,
}

pub struct CloudLinkDeps {
    pub state: LinkState,
    pub tunnel: Arc<dyn Tunnel>,
    pub signing_key: Arc<EnvironmentSigningKey>,
    pub environment_id: String,
    pub descriptor: DescriptorSource,
    /// Follows redirects as `fetch` does.
    pub http: HttpClient,
    /// Returns a redirect, which `redirect: "error"` of Node refuses.
    pub direct_http: HttpClient,
    /// `relayUrlConfig`.
    pub relay_url: Option<String>,
    pub cli: Arc<CliCredential>,
    /// `http://host:port` of this server's own listener.
    pub own_origin: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub now: Now,
    /// `AgentAwarenessRelay.requestCatchUp`.
    pub request_catch_up: Arc<dyn Fn() + Send + Sync>,
}

pub struct CloudLink {
    deps: CloudLinkDeps,
    /// `withLinkStateLock`.
    link_turn: tokio::sync::Mutex<()>,
    preferences_turn: tokio::sync::Mutex<()>,
}

type Linked<T> = Result<T, LinkError>;

fn seconds(ms: i64) -> i64 {
    ms.div_euclid(1000)
}

/// From 0 to 1, and the middle when the system has no randomness: it only spreads delays.
pub fn random_fraction() -> f64 {
    let mut bytes = [0_u8; 4];
    match getrandom::fill(&mut bytes) {
        Ok(()) => f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX),
        Err(_) => 0.5,
    }
}

/// `Schedule.jittered`: 80% to 120% of the delay.
pub fn jittered(delay: Duration) -> Duration {
    delay.mul_f64(0.8 + 0.4 * random_fraction())
}

impl CloudLink {
    pub fn new(deps: CloudLinkDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            link_turn: tokio::sync::Mutex::new(()),
            preferences_turn: tokio::sync::Mutex::new(()),
        })
    }

    /// Runs to its end whatever happens to the caller.
    async fn whole<T, F>(self: &Arc<Self>, work: impl FnOnce(Arc<Self>) -> F) -> Linked<T>
    where
        T: Send + 'static,
        F: Future<Output = Linked<T>> + Send + 'static,
    {
        tokio::spawn(work(Arc::clone(self)))
            .await
            .unwrap_or_else(|_| Err(LinkError::internal("task", PERSIST)))
    }

    /// Work on the secret files, off the async threads.
    async fn files<T: Send + 'static>(
        &self,
        message: &'static str,
        work: impl FnOnce(&LinkState) -> Result<T, SecretStoreError> + Send + 'static,
    ) -> Linked<T> {
        let state = self.deps.state.clone();
        tokio::task::spawn_blocking(move || work(&state))
            .await
            .map_err(|_| LinkError::internal("task", message))?
            .map_err(|error| LinkError::internal(error.tag(), message))
    }

    /// [`Self::files`] for the parts of a link that word their own refusals.
    async fn link_files<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LinkState) -> Result<T, ConnectRefusal> + Send + 'static,
    ) -> Linked<T> {
        let state = self.deps.state.clone();
        tokio::task::spawn_blocking(move || work(&state))
            .await
            .map_err(|_| LinkError::internal("task", PERSIST))?
            .map_err(LinkError::from)
    }

    fn now(&self) -> i64 {
        (self.deps.now)()
    }

    // Proofs.

    /// `linkProof`: the signed text itself is the reply, sent with `cache-control: no-store`.
    pub async fn link_proof(&self, request: LinkProofRequest) -> Result<Value, ConnectRefusal> {
        Ok(json!(self.sign_link_proof(request).await?))
    }

    async fn sign_link_proof(&self, request: LinkProofRequest) -> Linked<String> {
        const FAILED: &str = "Could not generate environment link proof.";
        let scopes = match request.provider_kind.as_str() {
            "cloudflare_tunnel" => json!(["agent_activity_notifications", "managed_tunnels"]),
            "manual" => json!(["agent_activity_notifications"]),
            _ => return Err(LinkError::bad_request("Invalid managed endpoint origin.")),
        };
        let own_origin = (self.deps.own_origin)().ok_or_else(|| {
            LinkError::internal("no listener", "Could not resolve the local server origin.")
        })?;
        let origin = LocalOrigin::parse(&own_origin)
            .filter(LocalOrigin::is_loopback)
            .ok_or_else(LinkError::local_origin)?;
        // Only the relay's clock is borrowed; the relay itself still checks the challenge.
        let issued_at = decode_relay_jwt(&request.challenge)
            .ok()
            .and_then(|claims| claims.get("iat").and_then(Value::as_f64))
            .filter(|iat| iat.fract() == 0.0 && *iat > 0.0 && *iat <= MAX_SAFE_INTEGER as f64)
            .map_or_else(|| seconds(self.now()), |iat| iat as i64);
        let descriptor = (self.deps.descriptor)()
            .await
            .ok_or_else(|| LinkError::internal("descriptor", FAILED))?;
        let environment_id = &self.deps.environment_id;
        let mut claims = self.claims(
            &request.relay_issuer,
            issued_at,
            LINK_PROOF_LIFETIME_SECONDS,
        );
        let public_key = js_trim(&self.deps.signing_key.public_key);
        for (name, value) in [
            ("challenge", json!(request.challenge)),
            ("descriptor", descriptor),
            ("environmentId", json!(environment_id)),
            ("environmentPublicKey", json!(public_key)),
            ("endpoint", request.endpoint),
            ("origin", origin.origin),
            ("scopes", scopes),
        ] {
            claims.insert(name.to_owned(), value);
        }
        let signed = self.deps.signing_key.sign(RELAY_LINK_PROOF_TYP, &claims);
        signed.map_err(|error| {
            let cause = ServerAuthErrorCause::Defect(error.diagnostic_code());
            ConnectRefusal::from(
                ServerAuthInternalError::ServerAuthCloudLinkJwtSigningError { cause },
            )
            .into()
        })
    }

    fn claims(&self, audience: &str, issued_at: i64, lifetime: i64) -> Map<String, Value> {
        let environment_id = &self.deps.environment_id;
        let claims = [
            ("iss", json!(format!("t3-env:{environment_id}"))),
            ("aud", json!(normalize_relay_issuer(audience))),
            ("sub", json!(environment_id)),
            ("jti", json!(uuid::Uuid::new_v4().to_string())),
            ("iat", json!(issued_at)),
            ("exp", json!(issued_at + lifetime)),
        ];
        claims
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect()
    }

    /// `makeManagedTunnelRecoveryProof`. A tunnel id asks to register it, and none to recover.
    fn recovery_proof(
        &self,
        account: &RelayAccount,
        tunnel_id: Option<&str>,
        origin: &Value,
    ) -> Linked<String> {
        let audience = account.relay_issuer.as_ref().unwrap_or(&account.relay_url);
        let issued_at = seconds(self.now());
        let mut claims = self.claims(audience, issued_at, RECOVERY_PROOF_LIFETIME_SECONDS);
        let mut add = |name: &str, value: Value| claims.insert(name.to_owned(), value);
        add("environmentId", json!(self.deps.environment_id));
        add("cloudUserId", json!(account.cloud_user_id));
        match tunnel_id {
            Some(tunnel_id) => {
                add("action", json!("register"));
                add("tunnelId", json!(tunnel_id));
            }
            None => {
                add("action", json!("recover"));
            }
        }
        add("origin", origin.clone());
        self.deps
            .signing_key
            .sign(RELAY_MANAGED_TUNNEL_RECOVERY_TYP, &claims)
            .map_err(|error| {
                LinkError::internal(
                    &error.diagnostic_code(),
                    "Could not sign the managed tunnel recovery request.",
                )
            })
    }

    // The relay.

    async fn post(
        &self,
        url: String,
        token: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, RelayRequestError> {
        let call = RelayCall {
            method: Method::POST,
            url,
            token,
            payload: Some(payload),
            timeout,
        };
        call_relay(&self.deps.http, call, self.now()).await
    }

    /// `/v1/environments/{id}`, or a client's `/v1/client/environment-links/{id}`.
    fn environment_url(&self, base: &str) -> String {
        format!("{base}/{}", encode_uri_component(&self.deps.environment_id))
    }

    /// `markLinkRevoked`.
    async fn mark_revoked(&self, credential: &str) -> Linked<bool> {
        let _turn = self.link_turn.lock().await;
        let credential = credential.to_owned();
        let is_marked = self
            .files(PERSIST, move |state| state.mark_revoked(&credential))
            .await?;
        if is_marked {
            tracing::warn!(
                "Ortres Connect no longer accepts this environment's link. Link it again to restore remote access."
            );
        }
        Ok(is_marked)
    }

    // The link.

    /// `applyRelayConfig`, which a client asks for that linked this environment.
    pub async fn apply_relay_config(
        self: &Arc<Self>,
        config: RelayConfig,
    ) -> Result<Value, ConnectRefusal> {
        let status = self
            .whole(move |link| async move { link.apply_and_register(config).await })
            .await?;
        Ok(json!({ "ok": true, "endpointRuntimeStatus": status }))
    }

    async fn apply_and_register(
        &self,
        config: RelayConfig,
    ) -> Linked<CloudManagedEndpointRuntimeStatus> {
        let has_tunnel = config.tunnel().is_some_and(|tunnel| tunnel.is_cloudflare());
        {
            let _turn = self.link_turn.lock().await;
            self.store_link(config, true).await?;
        }
        if !has_tunnel {
            return Ok(CloudManagedEndpointRuntimeStatus::Disabled);
        }
        let own_origin = (self.deps.own_origin)().ok_or_else(|| {
            LinkError::internal("no listener", "Could not resolve the local server origin.")
        })?;
        let mut tries_left = 2;
        let registration = loop {
            match self.register(&own_origin, false).await {
                Err(error)
                    if tries_left > 0 && matches!(error.retry, Retry::Local | Retry::Relay(_)) =>
                {
                    tries_left -= 1;
                }
                registration => break registration?,
            }
        };
        match registration {
            Registration::Ready(status) => return Ok(status),
            Registration::Superseded => {
                return Err(LinkError::permanent(
                    StatusCode::CONFLICT,
                    "EnvironmentHttpConflictError",
                    "The managed tunnel configuration changed during registration.",
                ));
            }
            Registration::RecoveryRequired(config) => self.deps.tunnel.request_recovery(config),
            Registration::NotLinked | Registration::Revoked => {}
        }
        Err(LinkError::unavailable(
            "Managed endpoint origin could not be confirmed.",
            json!({ "status": "disabled" }),
        ))
    }

    /// `applyCloudRelayConfig` up to its tunnel, which it leaves stopped. The caller holds the
    /// link's turn. Only a link that a person asked for replaces a revoked one.
    async fn store_link(&self, config: RelayConfig, replaces_revoked: bool) -> Linked<()> {
        let config = self
            .link_files(move |state| {
                config.check()?;
                state.make_way(&config, replaces_revoked)?;
                Ok(config)
            })
            .await?;
        // Stopped before the first write: from there on no stored config speaks for it.
        self.deps.tunnel.apply(None).await;
        self.link_files(move |state| state.store(&config)).await?;
        (self.deps.request_catch_up)();
        Ok(())
    }

    /// `unlink`.
    pub async fn unlink(self: &Arc<Self>) -> Result<Value, ConnectRefusal> {
        let status = self
            .whole(|link| async move {
                let _turn = link.link_turn.lock().await;
                let status = link.deps.tunnel.apply(None).await;
                link.link_files(LinkState::clear).await?;
                Ok(status)
            })
            .await?;
        Ok(json!({ "ok": true, "endpointRuntimeStatus": status }))
    }

    /// `linkState`, but for `linkableHere`, which depends on who asks.
    pub async fn link_state(&self, reachability: Option<Value>) -> Result<Value, ConnectRefusal> {
        let has_tunnel = self.files(READ, LinkState::stored_tunnel).await?.is_some();
        let hostname = if has_tunnel {
            self.deps.tunnel.hostname().await
        } else {
            None
        };
        let state = self
            .link_files(move |state| state.read(reachability.as_ref(), hostname.as_deref()))
            .await?;
        Ok(state)
    }

    // The tunnel.

    /// `activateManagedTunnel`. `None` when another config was stored meanwhile.
    async fn activate(
        &self,
        tunnel: &StoredTunnel,
        origin: &Value,
        retries: bool,
    ) -> Linked<Option<CloudManagedEndpointRuntimeStatus>> {
        let mut delay = Duration::from_secs(1);
        loop {
            match self.activate_once(tunnel, origin).await {
                Err(error) if retries && error.is_retryable_connector() => {
                    // cloudflared can be missing for minutes while it is installed.
                    tokio::time::sleep(jittered(delay.min(MAX_ACTIVATION_DELAY))).await;
                    delay = (delay * 2).min(MAX_ACTIVATION_DELAY);
                }
                activated => return activated,
            }
        }
    }

    async fn activate_once(
        &self,
        tunnel: &StoredTunnel,
        origin: &Value,
    ) -> Linked<Option<CloudManagedEndpointRuntimeStatus>> {
        let _turn = self.link_turn.lock().await;
        let stored = self.files(PERSIST, LinkState::stored_tunnel).await?;
        if stored.as_deref() != Some(tunnel.text.as_str()) {
            return Ok(None);
        }
        let status = self.run_tunnel(tunnel).await?;
        self.confirm_origin(tunnel, origin).await?;
        Ok(Some(status))
    }

    async fn run_tunnel(&self, tunnel: &StoredTunnel) -> Linked<CloudManagedEndpointRuntimeStatus> {
        let status = self.deps.tunnel.apply(Some(tunnel.config.clone())).await;
        match status {
            CloudManagedEndpointRuntimeStatus::Running { .. } => Ok(status),
            status => Err(LinkError::not_started(&status)),
        }
    }

    /// Written once the tunnel runs, and only for the config stored with it: this alone lets the
    /// next start run the tunnel before the relay answered.
    async fn confirm_origin(&self, tunnel: &StoredTunnel, origin: &Value) -> Linked<()> {
        let marker = encode_confirmed_origin_json(&ManagedEndpointConfirmedOrigin {
            config: json!(tunnel.config),
            origin: origin.clone(),
        })
        .ok_or_else(|| LinkError::internal("encode", PERSIST))?;
        self.files(PERSIST, move |state| {
            state.set(CLOUD_ENDPOINT_CONFIRMED_ORIGIN, &marker)
        })
        .await
    }

    /// `startManagedTunnelIfOriginConfirmed`: whether the stored tunnel now runs.
    pub async fn start_stored_tunnel(
        self: &Arc<Self>,
        local_origin: &str,
        needs_confirmed_origin: bool,
    ) -> Linked<bool> {
        let local = LocalOrigin::parse(local_origin).ok_or_else(LinkError::local_origin)?;
        self.whole(move |link| async move {
            let _turn = link.link_turn.lock().await;
            let (stored, marker) = link
                .files(PERSIST, |state| {
                    Ok((
                        state.stored_tunnel()?,
                        state.text(CLOUD_ENDPOINT_CONFIRMED_ORIGIN)?,
                    ))
                })
                .await?;
            let tunnel = stored.as_deref().and_then(StoredTunnel::decode);
            let Some(tunnel) = tunnel.filter(StoredTunnel::is_cloudflare) else {
                return Ok(false);
            };
            let is_confirmed = marker
                .as_deref()
                .and_then(decode_confirmed_origin)
                .is_some_and(|marker| {
                    marker.config == json!(tunnel.config) && marker.origin == local.origin
                });
            if needs_confirmed_origin && !is_confirmed {
                return Ok(false);
            }
            link.run_tunnel(&tunnel).await?;
            Ok(true)
        })
        .await
    }

    /// `registerManagedTunnelRecovery`: tells the relay which origin the stored tunnel serves, and
    /// runs it once the relay agrees.
    pub async fn register(
        &self,
        local_origin: &str,
        retries_connector: bool,
    ) -> Linked<Registration> {
        let (stored, account) = self
            .files(PERSIST, |state| {
                Ok((state.stored_tunnel()?, state.account()?))
            })
            .await?;
        let tunnel = stored.as_deref().and_then(StoredTunnel::decode);
        let (Some(tunnel), Some(account)) = (tunnel.filter(StoredTunnel::is_cloudflare), account)
        else {
            return Ok(Registration::NotLinked);
        };
        let local = LocalOrigin::parse(local_origin).ok_or_else(LinkError::local_origin)?;
        let Some(tunnel_id) = tunnel.config.tunnel_id.clone() else {
            return Ok(Registration::RecoveryRequired(tunnel.config));
        };
        let proof = self.recovery_proof(&account, Some(&tunnel_id), &local.origin)?;
        let environments = format!("{}/v1/environments", account.relay_url);
        let registered = self
            .post(
                format!("{}/tunnel/recovery", self.environment_url(&environments)),
                &account.credential,
                json!({
                    "cloudUserId": account.cloud_user_id,
                    "tunnelId": tunnel_id,
                    "origin": local.origin,
                    "proof": proof,
                }),
                REQUEST_TIMEOUT,
            )
            .await;
        let status = match registered {
            Ok(body) => body["status"].as_str().map(str::to_owned),
            Err(error) if error.rejection == Rejection::Unauthorized => {
                return Ok(if self.mark_revoked(&account.credential).await? {
                    Registration::Revoked
                } else {
                    Registration::Superseded
                });
            }
            Err(error) => return Err(error.into()),
        };
        let needs_recovery = match status.as_deref() {
            Some("ready") => false,
            Some("recovery_required") => true,
            _ => return Err(RelayRequestError::unexpected().into()),
        };
        // The relay took the credential, so an earlier refusal was a wrong clock.
        self.files(PERSIST, |state| state.remove(CLOUD_LINK_REVOKED))
            .await?;
        if needs_recovery {
            return Ok(Registration::RecoveryRequired(tunnel.config));
        }
        let activated = self
            .activate(&tunnel, &local.origin, retries_connector)
            .await?;
        Ok(activated.map_or(Registration::Superseded, Registration::Ready))
    }

    /// `recoverManagedTunnel`: has the relay make the tunnel anew. `expected` is the tunnel that
    /// failed; when another is stored by now there is nothing to recover.
    pub async fn recover(
        &self,
        local_origin: &str,
        expected: Option<&RelayManagedEndpointRuntimeConfig>,
        retries_connector: bool,
    ) -> Linked<bool> {
        const NOT_PERSISTED: &str = "Could not persist the recovered managed tunnel configuration.";
        let (stored, account) = self
            .files(PERSIST, |state| {
                Ok((state.stored_tunnel()?, state.account()?))
            })
            .await?;
        let (Some(stored), Some(account)) = (stored, account) else {
            return Ok(false);
        };
        let is_expected = expected.is_none_or(|expected| {
            StoredTunnel::decode(&stored).is_some_and(|stored| stored.config == *expected)
        });
        if !is_expected {
            return Ok(false);
        }
        let local = LocalOrigin::parse(local_origin).ok_or_else(LinkError::local_origin)?;
        let proof = self.recovery_proof(&account, None, &local.origin)?;
        let environments = format!("{}/v1/environments", account.relay_url);
        let recovered = self
            .post(
                format!("{}/tunnel", self.environment_url(&environments)),
                &account.credential,
                json!({
                    "cloudUserId": account.cloud_user_id,
                    "origin": local.origin,
                    "proof": proof,
                }),
                PROVISION_TIMEOUT,
            )
            .await;
        let recovered = match recovered {
            Ok(recovered) => recovered,
            Err(error) => {
                if error.rejection == Rejection::Unauthorized {
                    self.mark_revoked(&account.credential).await?;
                }
                return Err(error.into());
            }
        };
        let tunnel = StoredTunnel::encode(&without_nulls(&recovered["endpointRuntime"]))
            .filter(|_| is_endpoint(&recovered["endpoint"]))
            .ok_or_else(RelayRequestError::unexpected)?;
        if !tunnel.is_cloudflare() {
            return Err(LinkError::internal(
                "provider",
                "Ortres Connect returned an unsupported managed tunnel configuration.",
            ));
        }
        let is_stored = {
            let _turn = self.link_turn.lock().await;
            let tunnel = tunnel.clone();
            self.files(NOT_PERSISTED, move |state| {
                state.replace_tunnel(&stored, &tunnel)
            })
            .await?
        };
        if !is_stored {
            return Ok(false);
        }
        let activated = self
            .activate(&tunnel, &local.origin, retries_connector)
            .await?;
        Ok(activated.is_some())
    }

    // The link that the `t3` commands asked for.

    /// `reconcileDesiredLinkIfStillDesired`: links with the relay as `t3 connect link` asked. `None`
    /// when nobody asks for it any more.
    pub async fn reconcile_desired(
        self: &Arc<Self>,
        local_origin: &str,
    ) -> Linked<Option<DesiredLink>> {
        let local_origin = local_origin.to_owned();
        self.whole(move |link| async move {
            let _turn = link.link_turn.lock().await;
            let desired = link.files(PERSIST_DESIRED, LinkState::desired).await?;
            if let Some(mode) = desired {
                link.link_as_desired(mode, &local_origin).await?;
            }
            Ok(desired)
        })
        .await
    }

    async fn cli_token(&self) -> Linked<Option<String>> {
        const NOT_REFRESHED: &str = "Could not refresh the Ortres Connect CLI credential.";
        match self.deps.cli.existing().await {
            Ok(token) => Ok(token),
            Err(CliCredentialError::RequiresLogin) => Err(LinkError::permanent(
                StatusCode::INTERNAL_SERVER_ERROR,
                "EnvironmentHttpInternalServerError",
                "Could not refresh the Ortres Connect CLI credential. Run `t3 connect login` to authorize again.",
            )),
            Err(CliCredentialError::Failed(cause)) => {
                Err(LinkError::internal(cause, NOT_REFRESHED))
            }
        }
    }

    /// `reconcileDesiredCloudLinkWith`. The caller holds the link's turn.
    async fn link_as_desired(&self, mode: DesiredLink, local_origin: &str) -> Linked<()> {
        let local = LocalOrigin::parse(local_origin).ok_or_else(LinkError::local_origin)?;
        let token = self.cli_token().await?.ok_or_else(|| {
            LinkError::permanent(
                StatusCode::UNAUTHORIZED,
                "EnvironmentHttpUnauthorizedError",
                "Run `t3 connect link` to authorize this environment.",
            )
        })?;
        let has_tunnel = mode == DesiredLink::Managed;
        let relay_url = self.deps.relay_url.as_deref().ok_or_else(|| {
            LinkError::internal(
                "not configured",
                "ORTRES_RELAY_URL must be configured as a secure absolute HTTPS origin.",
            )
        })?;
        let challenge = self
            .post(
                format!("{relay_url}/v1/client/environment-link-challenges"),
                &token,
                json!({
                    "notificationsEnabled": true,
                    "liveActivitiesEnabled": true,
                    "managedTunnelsEnabled": has_tunnel,
                }),
                REQUEST_TIMEOUT,
            )
            .await?;
        let text = |name: &str| {
            let text = js_trim(challenge[name].as_str()?);
            (!text.is_empty()).then(|| text.to_owned())
        };
        let (Some(challenge), Some(_)) = (text("challenge"), text("expiresAt")) else {
            return Err(RelayRequestError::unexpected().into());
        };
        let provider_kind = if has_tunnel {
            "cloudflare_tunnel"
        } else {
            "manual"
        };
        let proof = self
            .sign_link_proof(LinkProofRequest {
                challenge,
                relay_issuer: relay_url.to_owned(),
                endpoint: json!({
                    "httpBaseUrl": local.http_base_url,
                    "wsBaseUrl": local.ws_base_url,
                    "providerKind": provider_kind,
                }),
                provider_kind: provider_kind.to_owned(),
            })
            .await?;
        let linked = self
            .post(
                format!("{relay_url}/v1/client/environment-links"),
                &token,
                json!({
                    "proof": proof,
                    "notificationsEnabled": true,
                    "liveActivitiesEnabled": true,
                    "managedTunnelsEnabled": has_tunnel,
                }),
                PROVISION_TIMEOUT,
            )
            .await?;
        let config = RelayConfig::from_link_response(relay_url, &linked)
            .ok_or_else(RelayRequestError::unexpected)?;
        let tunnel = config.tunnel();
        self.files(PERSIST_DESIRED, move |state| state.set_desired(mode))
            .await?;
        self.store_link(config, false).await?;
        if let Some(tunnel) = tunnel {
            self.run_tunnel(&tunnel).await?;
            self.confirm_origin(&tunnel, &local.origin).await?;
        }
        Ok(())
    }

    /// `releaseManagedTunnelOnShutdown`: gives the tunnel of a link that the `t3` commands asked
    /// for back, as Cloudflare bills it while this machine is off. Not when an update is about to
    /// start the server again: a new tunnel takes minutes to be found. `restarts_for_update` may
    /// use its answer up, so it is asked only for such a tunnel.
    pub async fn release_on_shutdown(
        &self,
        restarts_for_update: impl FnOnce() -> bool + Send + 'static,
    ) -> Linked<bool> {
        let (stored, desired, linked_url) = self
            .files(READ, |state| {
                Ok((
                    state.stored_tunnel()?,
                    state.desired()?,
                    state.text(RELAY_URL_SECRET)?,
                ))
            })
            .await?;
        let Some(stored) = stored.filter(|_| desired == Some(DesiredLink::Managed)) else {
            return Ok(false);
        };
        let restarts = self.files(READ, move |_| Ok(restarts_for_update()));
        if restarts.await? {
            tracing::info!("Keeping the managed tunnel across the update restart");
            return Ok(false);
        }
        let relay_url = self.deps.relay_url.as_deref();
        let linked_url = linked_url.as_deref().and_then(normalize_secure_relay_url);
        let Some(relay_url) = relay_url.filter(|url| linked_url.as_deref() == Some(*url)) else {
            return Ok(false);
        };
        let Some(token) = self.cli_token().await? else {
            return Ok(false);
        };
        self.deps.tunnel.apply(None).await;
        let links = format!("{relay_url}/v1/client/environment-links");
        let call = RelayCall {
            method: Method::DELETE,
            url: format!("{}/tunnel", self.environment_url(&links)),
            token: &token,
            payload: None,
            timeout: REQUEST_TIMEOUT,
        };
        let released = call_relay(&self.deps.direct_http, call, self.now()).await?;
        // `false` means that someone provisions the tunnel right now, so its config stays.
        if !is_ok(&released)? {
            return Ok(false);
        }
        let _turn = self.link_turn.lock().await;
        self.files(PERSIST, move |state| {
            if state.stored_tunnel()?.as_deref() == Some(stored.as_str()) {
                state.remove(super::config::CLOUD_ENDPOINT_RUNTIME_CONFIG)?;
                state.remove(CLOUD_ENDPOINT_CONFIRMED_ORIGIN)?;
            }
            Ok(())
        })
        .await?;
        Ok(true)
    }

    // Preferences.

    /// `updatePreferences`.
    pub async fn update_preferences(
        self: &Arc<Self>,
        preferences: Preferences,
        reachability: Option<Value>,
    ) -> Result<Value, ConnectRefusal> {
        self.whole(move |link| async move { link.save_preferences(preferences).await })
            .await?;
        self.link_state(reachability).await
    }

    async fn save_preferences(&self, preferences: Preferences) -> Linked<()> {
        let _turn = self.preferences_turn.lock().await;
        // What a rollback needs is read before anything changes.
        let (activity, hold) = self
            .files(READ_PREFERENCES, |state| {
                Ok((
                    state.text(PUBLISH_AGENT_ACTIVITY_SECRET)?,
                    state.text(HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET)?,
                ))
            })
            .await?;
        self.save(
            PUBLISH_AGENT_ACTIVITY_SECRET,
            preferences.publish_agent_activity,
        )
        .await?;
        if let Some(next) = preferences.hold_webhooks_while_offline {
            let was_held = hold.as_deref() == Some("true");
            if let Err(error) = self.save_hold(next, was_held).await {
                let restored = self
                    .files(PERSIST_PREFERENCES, move |state| match activity {
                        Some(activity) => state.set(PUBLISH_AGENT_ACTIVITY_SECRET, &activity),
                        None => state.remove(PUBLISH_AGENT_ACTIVITY_SECRET),
                    })
                    .await;
                warn_if_not_rolled_back(&restored);
                return Err(error);
            }
        }
        (self.deps.request_catch_up)();
        Ok(())
    }

    async fn save(&self, name: &'static str, value: bool) -> Linked<()> {
        self.files(PERSIST_PREFERENCES, move |state| {
            state.set(name, if value { "true" } else { "false" })
        })
        .await
    }

    /// The relay holds the webhooks, so it is told first, and told back when the file fails.
    async fn save_hold(&self, next: bool, previous: bool) -> Linked<()> {
        self.push_hold(next).await?;
        let saved = self.save(HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET, next).await;
        if saved.is_err() && previous != next {
            warn_if_not_rolled_back(&self.push_hold(previous).await);
        }
        saved
    }

    /// `readRelayConnection`: an unreadable or empty secret is no connection.
    async fn connection(&self) -> Option<(String, String)> {
        let account = self.files(READ, LinkState::connection).await.ok()??;
        (!account.0.is_empty() && !account.1.is_empty()).then_some(account)
    }

    async fn push_hold(&self, hold: bool) -> Linked<()> {
        const FAILED: &str = "Could not update Ortres Connect webhook settings.";
        let (relay_url, credential) = self.connection().await.ok_or_else(LinkError::not_linked)?;
        let url = self.environment_url(&format!("{relay_url}/v1/environments"));
        let answer = self
            .post(
                format!("{url}/link-preferences"),
                &credential,
                json!({ "holdWebhooksWhileOffline": hold }),
                REQUEST_TIMEOUT,
            )
            .await;
        match answer {
            Ok(body) if body["holdWebhooksWhileOffline"].is_boolean() => Ok(()),
            _ => Err(LinkError::internal("relay", FAILED)),
        }
    }

    /// `updateLiveActivityPreference`: `ok` is false when there is no link that the relay accepts.
    pub async fn update_live_activity(
        self: &Arc<Self>,
        is_enabled: bool,
    ) -> Result<Value, ConnectRefusal> {
        let is_updated = self
            .whole(move |link| async move { link.push_live_activity(is_enabled).await })
            .await?;
        Ok(json!({ "ok": is_updated }))
    }

    async fn push_live_activity(&self, is_enabled: bool) -> Linked<bool> {
        let _turn = self.link_turn.lock().await;
        let connection = self.connection().await;
        let (user, revoked) = self
            .files(LIVE_ACTIVITY, |state| {
                Ok((
                    state.text(super::config::CLOUD_LINKED_USER_ID)?,
                    state.text(CLOUD_LINK_REVOKED)?,
                ))
            })
            .await?;
        let (Some((relay_url, credential)), Some(user), None) = (connection, user, revoked) else {
            return Ok(false);
        };
        let url = self.environment_url(&format!("{relay_url}/v1/environments"));
        let call = RelayCall {
            method: Method::POST,
            url: format!("{url}/live-activity-preference"),
            token: &credential,
            payload: Some(json!({
                "cloudUserId": user,
                "liveActivitiesEnabled": is_enabled,
            })),
            timeout: REQUEST_TIMEOUT,
        };
        let answer = call_relay(&self.deps.direct_http, call, self.now()).await;
        answer
            .ok()
            .and_then(|body| body["ok"].as_bool())
            .ok_or_else(|| LinkError::internal("relay", LIVE_ACTIVITY))
    }

    pub async fn is_desired(&self) -> Linked<bool> {
        self.files(PERSIST_DESIRED, |state| Ok(state.desired()?.is_some()))
            .await
    }

    pub async fn desired(&self) -> Linked<Option<DesiredLink>> {
        self.files(PERSIST_DESIRED, LinkState::desired).await
    }

    pub fn request_recovery(&self, config: RelayManagedEndpointRuntimeConfig) {
        self.deps.tunnel.request_recovery(config);
    }

    pub async fn ingress_origin(&self) -> Option<String> {
        self.deps.tunnel.ingress_origin().await
    }
}

impl LinkError {
    fn is_retryable_connector(&self) -> bool {
        self.retry == Retry::Connector
            && self
                .refusal
                .endpoint_runtime_status()
                .is_some_and(is_retryable_managed_endpoint_runtime_status)
    }

    pub fn rejection(&self) -> Option<Rejection> {
        self.rejection
    }
}

fn warn_if_not_rolled_back(rolled_back: &Linked<()>) {
    if rolled_back.is_err() {
        tracing::warn!("Could not roll back an Ortres Connect preference");
    }
}

/// `RelayOkResponse`.
fn is_ok(body: &Value) -> Result<bool, RelayRequestError> {
    body["ok"]
        .as_bool()
        .ok_or_else(RelayRequestError::unexpected)
}

/// `RelayManagedEndpoint`.
fn is_endpoint(endpoint: &Value) -> bool {
    let is_text = |name: &str| {
        endpoint[name]
            .as_str()
            .is_some_and(|text| !js_trim(text).is_empty())
    };
    is_text("httpBaseUrl")
        && is_text("wsBaseUrl")
        && matches!(
            endpoint["providerKind"].as_str(),
            Some("manual" | "cloudflare_tunnel" | "t3_relay")
        )
}

fn without_nulls(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields = fields.clone();
            fields.retain(|_, value| !value.is_null());
            Value::Object(fields)
        }
        value => value.clone(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "cloud_link_tests.rs"]
mod tests;
