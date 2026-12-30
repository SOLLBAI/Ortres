//! What `CloudLink.ts` and `CliState.ts` store of a link to Ortres Connect.
//!
//! A change of several files can stop halfway, so each is a list of single writes whose order
//! makes every prefix safe: the tunnel's config, which alone lets a tunnel start, goes first when
//! a link is taken down and comes last when one is stored.

use std::sync::Arc;

use axum::http::StatusCode;
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde_json::{Map, Value, json};

use super::config::{
    CLOUD_ENDPOINT_CONFIRMED_ORIGIN, CLOUD_ENDPOINT_RUNTIME_CONFIG, CLOUD_LINK_REVOKED,
    CLOUD_LINKED_USER_ID, CLOUD_MINT_PUBLIC_KEY, HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET,
    PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_ISSUER_SECRET,
    RELAY_URL_SECRET, decode_runtime_config, encode_endpoint_runtime_config_json,
};
use super::connect_credentials::ConnectRefusal;
use super::environment_keys::bytes_to_string;
use super::managed_endpoint_runtime::RelayManagedEndpointRuntimeConfig;
use super::relay_proof::import_relay_public_key;
use crate::auth::environment_auth::ServerAuthInternalError;
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};

pub const CLOUD_CLI_DESIRED_LINK_SECRET: &str = "cloud-cli-desired-link";

/// `RelayEnvironmentConfigRequest`. No `Debug`: it holds the credential of this environment.
pub struct RelayConfig {
    relay_url: String,
    relay_issuer: Option<String>,
    cloud_user_id: String,
    environment_credential: String,
    cloud_mint_public_key: String,
    endpoint_runtime: Option<EndpointRuntime>,
}

struct EndpointRuntime {
    provider_kind: String,
    encoded: String,
}

fn bad_request(message: &str) -> ConnectRefusal {
    ConnectRefusal::new(
        StatusCode::BAD_REQUEST,
        "EnvironmentHttpBadRequestError",
        message,
    )
}

/// `normalizeSecureRelayUrl`: the origin.
pub fn normalize_secure_relay_url(value: &str) -> Option<String> {
    let url = Url::parse(js_trim(value)).ok()?;
    let is_secure = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none_or(str::is_empty)
        && url.query().is_none_or(str::is_empty)
        && url.fragment().is_none_or(str::is_empty)
        && url.path().bytes().all(|byte| byte == b'/');
    is_secure.then(|| url.origin().ascii_serialization())
}

fn is_secure_relay_url(value: &str) -> bool {
    normalize_secure_relay_url(value).is_some()
}

/// `CliDesiredLinkMode`: the link that the `t3` commands asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DesiredLink {
    Managed,
    PublishOnly,
}

/// One change of one secret. `None` removes it.
type Write<'a> = (&'static str, Option<&'a str>);

impl RelayConfig {
    /// `None` for a payload that the schema refuses. An optional field may be `null` on the wire.
    pub fn decode(payload: &Map<String, Value>) -> Option<Self> {
        let text = |name: &str| payload.get(name)?.as_str().map(str::to_owned);
        let relay_issuer = match payload.get("relayIssuer") {
            None | Some(Value::Null) => None,
            Some(issuer) => Some(issuer.as_str()?.to_owned()),
        };
        let endpoint_runtime = match payload.get("endpointRuntime")? {
            Value::Null => None,
            runtime => {
                let mut fields = runtime.as_object()?.clone();
                fields.retain(|_, value| !value.is_null());
                Some(EndpointRuntime {
                    provider_kind: fields.get("providerKind")?.as_str()?.to_owned(),
                    encoded: encode_endpoint_runtime_config_json(&Value::Object(fields))?,
                })
            }
        };
        Some(Self {
            relay_url: text("relayUrl")?,
            relay_issuer,
            cloud_user_id: text("cloudUserId")?,
            environment_credential: text("environmentCredential")?,
            cloud_mint_public_key: text("cloudMintPublicKey")?,
            endpoint_runtime,
        })
    }

    /// `RelayEnvironmentLinkResponse`, for a link that this environment asked `relay_url` for.
    pub fn from_link_response(relay_url: &str, response: &Value) -> Option<Self> {
        let text = |value: &Value, name: &str| {
            let value = js_trim(value.get(name)?.as_str()?);
            (!value.is_empty()).then(|| value.to_owned())
        };
        let endpoint = response.get("endpoint")?;
        text(endpoint, "httpBaseUrl")?;
        text(endpoint, "wsBaseUrl")?;
        let kind = endpoint.get("providerKind")?.as_str()?;
        if !matches!(kind, "manual" | "cloudflare_tunnel" | "t3_relay") {
            return None;
        }
        response.get("ok")?.as_bool()?;
        text(response, "environmentId")?;
        let mut payload = Map::new();
        payload.insert("relayUrl".to_owned(), json!(relay_url));
        for name in [
            "relayIssuer",
            "cloudUserId",
            "environmentCredential",
            "cloudMintPublicKey",
        ] {
            payload.insert(name.to_owned(), json!(text(response, name)?));
        }
        payload.insert(
            "endpointRuntime".to_owned(),
            response.get("endpointRuntime")?.clone(),
        );
        Self::decode(&payload)
    }

    /// The tunnel to run, and its text as stored.
    pub fn tunnel(&self) -> Option<StoredTunnel> {
        StoredTunnel::decode(&self.endpoint_runtime.as_ref()?.encoded)
    }

    /// Everything that is refused before a healthy tunnel is stopped.
    pub fn check(&self) -> Result<(), ConnectRefusal> {
        let issuer = self.relay_issuer.as_deref();
        let refusal = if !is_secure_relay_url(&self.relay_url) {
            "Relay URL must be a secure absolute HTTPS URL."
        } else if issuer.is_some_and(|issuer| !is_secure_relay_url(issuer)) {
            "Relay issuer must be a secure absolute HTTPS URL."
        } else if js_trim(&self.environment_credential).is_empty() {
            "Relay environment credential is required."
        } else if js_trim(&self.cloud_user_id).is_empty() {
            "Cloud user id is required."
        } else if import_relay_public_key(&self.cloud_mint_public_key).is_none() {
            "Cloud mint public key must be a valid Ed25519 public key."
        } else {
            return match &self.endpoint_runtime {
                Some(runtime) if runtime.provider_kind != "cloudflare_tunnel" => {
                    Err(ConnectRefusal::endpoint_unavailable(
                        "Managed endpoint runtime could not be started.",
                        json!({ "status": "unsupported", "providerKind": runtime.provider_kind }),
                    ))
                }
                _ => Ok(()),
            };
        };
        Err(bad_request(refusal))
    }
}

/// `CLOUD_ENDPOINT_RUNTIME_CONFIG`. A request to the relay takes time, and what it was asked for
/// counts only while the stored text is still this one.
#[derive(Clone)]
pub struct StoredTunnel {
    pub config: RelayManagedEndpointRuntimeConfig,
    pub text: String,
}

impl StoredTunnel {
    pub fn decode(text: &str) -> Option<Self> {
        let config = serde_json::from_value(decode_runtime_config(text)?).ok()?;
        Some(Self {
            config,
            text: text.to_owned(),
        })
    }

    pub fn encode(runtime: &Value) -> Option<Self> {
        Self::decode(&encode_endpoint_runtime_config_json(runtime)?)
    }

    pub fn is_cloudflare(&self) -> bool {
        self.config.provider_kind == "cloudflare_tunnel"
    }
}

/// What this environment calls the relay with. No `Debug`: it holds the credential.
pub struct RelayAccount {
    pub relay_url: String,
    pub relay_issuer: Option<String>,
    pub cloud_user_id: String,
    pub credential: String,
}

/// Reads and writes the link. Every change is made under the link state lock of the link
/// (`cloud_link.rs`), which the caller holds.
#[derive(Clone)]
pub struct LinkState {
    secrets: Arc<ServerSecretStore>,
}

fn failed(message: &'static str) -> impl Fn(SecretStoreError) -> ConnectRefusal {
    move |error| ConnectRefusal::internal(error.tag(), message)
}

/// The sign-in of the `t3` commands may belong to the old account; an interrupted drop can leave
/// no user id to tell. The mark goes last, so that the next link finishes a drop that stopped.
fn drop_revoked_writes(is_other_account: bool) -> Vec<Write<'static>> {
    let mut writes: Vec<Write<'static>> = Vec::new();
    if is_other_account {
        writes.push((CLOUD_CLI_DESIRED_LINK_SECRET, None));
    }
    writes.extend([
        (CLOUD_ENDPOINT_RUNTIME_CONFIG, None),
        (CLOUD_ENDPOINT_CONFIRMED_ORIGIN, None),
        (CLOUD_LINKED_USER_ID, None),
        (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, None),
        (CLOUD_MINT_PUBLIC_KEY, None),
        (CLOUD_LINK_REVOKED, None),
    ]);
    writes
}

fn store_writes(config: &RelayConfig) -> [Write<'_>; 9] {
    let issuer = config.relay_issuer.as_ref().unwrap_or(&config.relay_url);
    let runtime = config.endpoint_runtime.as_ref();
    [
        (CLOUD_ENDPOINT_CONFIRMED_ORIGIN, None),
        (CLOUD_ENDPOINT_RUNTIME_CONFIG, None),
        (RELAY_URL_SECRET, Some(&config.relay_url)),
        (RELAY_ISSUER_SECRET, Some(issuer)),
        (CLOUD_LINKED_USER_ID, Some(&config.cloud_user_id)),
        (
            RELAY_ENVIRONMENT_CREDENTIAL_SECRET,
            Some(&config.environment_credential),
        ),
        (CLOUD_LINK_REVOKED, None),
        (CLOUD_MINT_PUBLIC_KEY, Some(&config.cloud_mint_public_key)),
        (
            CLOUD_ENDPOINT_RUNTIME_CONFIG,
            runtime.map(|runtime| runtime.encoded.as_str()),
        ),
    ]
}

/// The wish for a link goes first here: a restart after half an unlink must not link again.
const CLEAR_WRITES: [Write<'static>; 11] = [
    (CLOUD_CLI_DESIRED_LINK_SECRET, None),
    (CLOUD_ENDPOINT_RUNTIME_CONFIG, None),
    (CLOUD_ENDPOINT_CONFIRMED_ORIGIN, None),
    (RELAY_ENVIRONMENT_CREDENTIAL_SECRET, None),
    (CLOUD_MINT_PUBLIC_KEY, None),
    (CLOUD_LINKED_USER_ID, None),
    (RELAY_URL_SECRET, None),
    (RELAY_ISSUER_SECRET, None),
    (PUBLISH_AGENT_ACTIVITY_SECRET, None),
    (HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET, None),
    (CLOUD_LINK_REVOKED, None),
];

const NOT_STORED: &str = "Could not persist environment relay configuration.";

impl LinkState {
    pub fn new(secrets: Arc<ServerSecretStore>) -> Self {
        Self { secrets }
    }

    pub fn text(&self, name: &str) -> Result<Option<String>, SecretStoreError> {
        Ok(self.secrets.get(name)?.map(|bytes| bytes_to_string(&bytes)))
    }

    /// In order, up to the first failure.
    fn write_all(&self, writes: &[Write<'_>]) -> Result<(), SecretStoreError> {
        writes.iter().try_for_each(|(name, value)| match value {
            Some(value) => self.secrets.set(name, value.as_bytes()),
            None => self.secrets.remove(name),
        })
    }

    pub fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        self.secrets.set(name, value.as_bytes())
    }

    pub fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        self.secrets.remove(name)
    }

    /// `readCliDesiredCloudLink` and `readCliDesiredLinkMode`.
    pub fn desired(&self) -> Result<Option<DesiredLink>, SecretStoreError> {
        let desired = self.text(CLOUD_CLI_DESIRED_LINK_SECRET)?;
        Ok(desired.map(|mode| match mode.as_str() {
            "publish_only" => DesiredLink::PublishOnly,
            _ => DesiredLink::Managed,
        }))
    }

    pub fn set_desired(&self, mode: DesiredLink) -> Result<(), SecretStoreError> {
        let mode = match mode {
            DesiredLink::Managed => "managed",
            DesiredLink::PublishOnly => "publish_only",
        };
        self.set(CLOUD_CLI_DESIRED_LINK_SECRET, mode)
    }

    /// `None` when the link, or its tunnel's config, is not stored.
    pub fn stored_tunnel(&self) -> Result<Option<String>, SecretStoreError> {
        self.text(CLOUD_ENDPOINT_RUNTIME_CONFIG)
    }

    pub fn account(&self) -> Result<Option<RelayAccount>, SecretStoreError> {
        let relay_url = self.text(RELAY_URL_SECRET)?;
        let cloud_user_id = self.text(CLOUD_LINKED_USER_ID)?;
        let credential = self.text(RELAY_ENVIRONMENT_CREDENTIAL_SECRET)?;
        let relay_issuer = self.text(RELAY_ISSUER_SECRET)?;
        let (Some(relay_url), Some(cloud_user_id), Some(credential)) =
            (relay_url, cloud_user_id, credential)
        else {
            return Ok(None);
        };
        Ok(Some(RelayAccount {
            relay_url,
            relay_issuer,
            cloud_user_id,
            credential,
        }))
    }

    /// The relay's address and the credential for it.
    pub fn connection(&self) -> Result<Option<(String, String)>, SecretStoreError> {
        let relay_url = self.text(RELAY_URL_SECRET)?;
        Ok(relay_url.zip(self.text(RELAY_ENVIRONMENT_CREDENTIAL_SECRET)?))
    }

    /// Stores a tunnel that the relay made anew, if `replaced` is still the one stored.
    pub fn replace_tunnel(
        &self,
        replaced: &str,
        tunnel: &StoredTunnel,
    ) -> Result<bool, SecretStoreError> {
        if self.stored_tunnel()?.as_deref() != Some(replaced) {
            return Ok(false);
        }
        self.write_all(&[
            (CLOUD_ENDPOINT_RUNTIME_CONFIG, Some(&tunnel.text)),
            (CLOUD_ENDPOINT_CONFIRMED_ORIGIN, None),
            (CLOUD_LINK_REVOKED, None),
        ])?;
        Ok(true)
    }

    /// The first half of a link, before the caller stops the tunnel that runs: a revoked link
    /// makes way, and one to another account does not.
    pub fn make_way(
        &self,
        config: &RelayConfig,
        replaces_revoked: bool,
    ) -> Result<(), ConnectRefusal> {
        if replaces_revoked {
            self.drop_revoked(&config.cloud_user_id)
                .map_err(failed(NOT_STORED))?;
        }
        let linked = self.text(CLOUD_LINKED_USER_ID).map_err(|error| {
            ServerAuthInternalError::ServerAuthLinkedCloudAccountVerificationError {
                cause: error.into(),
            }
        })?;
        if linked.is_none_or(|linked| linked == config.cloud_user_id) {
            return Ok(());
        }
        Err(ConnectRefusal::new(
            StatusCode::CONFLICT,
            "EnvironmentHttpConflictError",
            "This environment is already linked to a different cloud account. Unlink it before switching accounts.",
        ))
    }

    /// `dropRevokedCloudLink`: whether there was a revoked link.
    pub fn drop_revoked_link(&self) -> Result<bool, SecretStoreError> {
        let is_revoked = self.secrets.get(CLOUD_LINK_REVOKED)?.is_some();
        if is_revoked {
            self.write_all(&drop_revoked_writes(false))?;
        }
        Ok(is_revoked)
    }

    fn drop_revoked(&self, next_user_id: &str) -> Result<(), SecretStoreError> {
        let is_revoked = self.secrets.get(CLOUD_LINK_REVOKED)?.is_some();
        let previous_user_id = self.text(CLOUD_LINKED_USER_ID)?;
        if !is_revoked {
            return Ok(());
        }
        let is_other_account = previous_user_id.as_deref() != Some(next_user_id);
        self.write_all(&drop_revoked_writes(is_other_account))
    }

    /// The second half, once no tunnel runs.
    pub fn store(&self, config: &RelayConfig) -> Result<(), ConnectRefusal> {
        self.write_all(&store_writes(config))
            .map_err(failed(NOT_STORED))
    }

    /// `unlink`, once no tunnel runs.
    pub fn clear(&self) -> Result<(), ConnectRefusal> {
        self.write_all(&CLEAR_WRITES)
            .map_err(failed("Could not remove environment relay configuration."))
    }

    /// `markLinkRevoked`: whether the link that the relay refused is still the one stored. Its
    /// credential stays, as a wrong clock can be the reason too.
    pub fn mark_revoked(&self, credential: &str) -> Result<bool, SecretStoreError> {
        let current = self.text(RELAY_ENVIRONMENT_CREDENTIAL_SECRET)?;
        if current.as_deref() != Some(credential) {
            return Ok(false);
        }
        self.secrets.set(CLOUD_LINK_REVOKED, b"true")?;
        Ok(true)
    }

    /// `EnvironmentCloudLinkStateResult`, with the last reachability check and what the running
    /// connector says its hostname is.
    pub fn read(
        &self,
        reachability: Option<&Value>,
        tunnel_hostname: Option<&str>,
    ) -> Result<Value, ConnectRefusal> {
        self.read_state(reachability, tunnel_hostname)
            .map_err(failed("Could not read environment relay configuration."))
    }

    fn read_state(
        &self,
        reachability: Option<&Value>,
        tunnel_hostname: Option<&str>,
    ) -> Result<Value, SecretStoreError> {
        let is_on = |name: &str| -> Result<bool, SecretStoreError> {
            Ok(self.text(name)?.as_deref() == Some("true"))
        };
        let cloud_user_id = self.text(CLOUD_LINKED_USER_ID)?;
        let is_revoked = self.secrets.get(CLOUD_LINK_REVOKED)?.is_some();
        let is_managed = self.secrets.get(CLOUD_ENDPOINT_RUNTIME_CONFIG)?.is_some();
        let mut state = json!({
            "linked": cloud_user_id.is_some(),
            "cloudUserId": cloud_user_id,
            "relayUrl": self.text(RELAY_URL_SECRET)?,
            "relayIssuer": self.text(RELAY_ISSUER_SECRET)?,
            "managedTunnelActive": is_managed,
            "publishAgentActivity": is_on(PUBLISH_AGENT_ACTIVITY_SECRET)?,
            "holdWebhooksWhileOffline": is_on(HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET)?,
            "linkRevoked": cloud_user_id.is_some() && is_revoked,
        });
        // A check that found no link is older than the tunnel config; the next one replaces it.
        let current = reachability.filter(|check| {
            !(is_managed && check["status"] == "unreachable" && check["cause"] == "not_linked")
        });
        if let Some(check) = current {
            state["reachability"] = check.clone();
        }
        if let Some(hostname) =
            tunnel_hostname.filter(|hostname| is_managed && !hostname.is_empty())
        {
            state["tunnelHostname"] = json!(hostname);
        }
        Ok(state)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "link_state_tests.rs"]
mod tests;
