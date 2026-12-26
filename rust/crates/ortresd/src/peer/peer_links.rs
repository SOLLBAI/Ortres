#![allow(dead_code)]

//! The parts of `apps/server/src/peer/PeerLinks.ts` that linking a machine and calling it use:
//! `link`, `list`, `get`, `resolve`, `recordOutcome` and `recordExpiry`. `names` is
//! `crate::peer_links`. `unlink`, `linkUnlessLinked` and `expectedEnvironmentId` stay in Node.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use ortres_shared::host_classification::{is_local_loopback_host, is_tailnet_host};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::base64_url_encode;
use crate::peer::peer_mcp_client::{
    LINKED_ENVIRONMENTS_OFF, PeerHttp, PeerLink, PeerLinkError, PeerLinkErrorReason, PeerLinks,
    PeerRequest, PeerResponse, ResolvedPeerLink, Sleep, probe_timeout, with_timeout,
};

/// The redirect registered for a link. Nothing ever listens there: the code comes back in the
/// response.
const LINK_REDIRECT_URI: &str = "http://127.0.0.1/t3code-peer-link";
/// How long a listing waits on a link's addresses; a real call still gives a waking peer
/// `probeTimeout`.
const LIST_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// What a link's session is called in the peer's Connections, before this environment's label.
pub const LINK_CLIENT_NAME_PREFIX: &str = "Ortres · ";
const MCP_PEER_LINK_SOFTWARE_ID: &str = "t3code-peer-link";
const ACCESS: [&str; 5] = [
    "read-only",
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];

/// `PeerHttpApi`'s client: only the origin `peerOrigin` checked may receive a pairing code or
/// token, so a redirect is never followed.
pub fn peer_http_client() -> Result<reqwest::Client, reqwest::Error> {
    ortres_provider::outbound_client::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerLinkStatus {
    Reachable,
    Unreachable,
    Expired,
}

/// `PeerLink` as stored; times are epoch milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPeerLink {
    pub environment_id: String,
    pub label: String,
    pub urls: Vec<String>,
    pub access: String,
    pub linked_at: i64,
    pub expires_at: i64,
    pub last_reached_at: Option<i64>,
    pub last_error: Option<String>,
}

impl From<StoredPeerLink> for PeerLink {
    fn from(link: StoredPeerLink) -> Self {
        Self {
            environment_id: link.environment_id,
            label: link.label,
            urls: link.urls,
            access: link.access,
            expires_at: link.expires_at,
        }
    }
}

/// `PeerLinkCreateInput` without `expectedEnvironmentId` and `expectedLabel`.
#[derive(Clone)]
pub struct PeerLinkCreateInput {
    pub url: String,
    pub alternate_urls: Vec<String>,
    pub pairing_code: String,
    pub access: String,
}

/// This environment's own descriptor, from `ServerEnvironment`.
#[derive(Clone)]
pub struct SelfEnvironment {
    pub environment_id: String,
    pub label: String,
}

#[derive(Clone, Deserialize)]
struct Capabilities {
    #[serde(rename = "repositoryIdentity")]
    _repository_identity: bool,
    #[serde(rename = "mcpModeLimitHeader", default)]
    mcp_mode_limit_header: Option<bool>,
    #[serde(rename = "linkFence", default)]
    link_fence: Option<bool>,
    #[serde(rename = "linkThreadStream", default)]
    link_thread_stream: Option<bool>,
    #[serde(rename = "linkClientPairing", default)]
    link_client_pairing: Option<bool>,
    #[serde(rename = "linkPairingForLink", default)]
    link_pairing_for_link: Option<bool>,
}

#[derive(Deserialize)]
struct Platform {
    #[serde(rename = "os")]
    _os: String,
    #[serde(rename = "arch")]
    _arch: String,
}

#[derive(Deserialize)]
struct Descriptor {
    #[serde(rename = "environmentId")]
    environment_id: String,
    label: String,
    #[serde(rename = "platform")]
    _platform: Platform,
    #[serde(rename = "serverVersion")]
    _server_version: String,
    capabilities: Capabilities,
}

#[derive(Deserialize)]
struct Issued {
    access_token: String,
    token_type: String,
    expires_in: f64,
    #[serde(rename = "scope")]
    _scope: String,
}

/// Whether a peer holds a linked agent to its limits and keeps its work within its link.
fn link_limits_hold(capabilities: &Capabilities) -> bool {
    capabilities.mcp_mode_limit_header == Some(true) && capabilities.link_fence == Some(true)
}

fn link_error(reason: PeerLinkErrorReason, message: impl Into<String>) -> PeerLinkError {
    PeerLinkError {
        reason,
        message: message.into(),
    }
}

fn storage_error(cause: impl std::fmt::Display) -> PeerLinkError {
    tracing::warn!(%cause, "Peer link storage failed");
    link_error(
        PeerLinkErrorReason::Storage,
        "Linked environments could not be read or saved here. The server log has details.",
    )
}

/// The base URL a peer is reached at, normalised to its origin. The pairing code and then the
/// link's token travel to it, so plain http is accepted only where the network already encrypts:
/// this machine, or a Tailscale address.
fn peer_origin(url: &str) -> Result<String, PeerLinkError> {
    let unreachable = |message: String| link_error(PeerLinkErrorReason::Unreachable, message);
    let parsed = reqwest::Url::parse(url)
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "https" | "http"));
    // Never the address as given: it may hold a username, password or query.
    let Some(parsed) = parsed else {
        return Err(unreachable(
            "That address is not an http or https address.".to_owned(),
        ));
    };
    let origin = parsed.origin().ascii_serialization();
    let host = parsed.host_str().unwrap_or_default();
    if parsed.scheme() == "http" && !is_local_loopback_host(host) && !is_tailnet_host(host) {
        return Err(unreachable(format!(
            "{origin} is plain http, which would send the link's credentials unencrypted. Use its https address, or its Tailscale address."
        )));
    }
    Ok(origin)
}

/// Why one of the sign-in requests has no answer this version reads.
enum SignInFailure {
    Refused(PeerLinkError),
    /// `HttpClientError`.
    Transport,
    /// `SchemaError`.
    Shape,
}

/// `toLink`.
fn to_link(row: &Row<'_>) -> Result<(StoredPeerLink, String), PeerLinkError> {
    let text = |name: &str| row.get::<_, String>(name).map_err(storage_error);
    let time = |value: &str| {
        crate::iso::parse(value).ok_or_else(|| storage_error(format!("bad date {value}")))
    };
    let linked_at = text("linked_at")?;
    let access = text("access")?;
    if !ACCESS.contains(&access.as_str()) {
        return Err(storage_error(format!("unknown access {access}")));
    }
    // Its token predates link fencing, so the peer would not fence its work: like an expired
    // link, only a new pairing code brings it back.
    let fenced: i64 = row.get("fenced").map_err(storage_error)?;
    let expires_at = if fenced == 1 {
        time(&text("expires_at")?)?
    } else {
        time(&linked_at)?
    };
    let last_reached_at = row
        .get::<_, Option<String>>("last_reached_at")
        .map_err(storage_error)?
        .map(|value| time(&value))
        .transpose()?;
    Ok((
        StoredPeerLink {
            environment_id: text("environment_id")?,
            label: text("label")?,
            urls: serde_json::from_str(&text("urls_json")?).map_err(storage_error)?,
            access,
            linked_at: time(&linked_at)?,
            expires_at,
            last_reached_at,
            last_error: row.get("last_error").map_err(storage_error)?,
        },
        text("secret_name")?,
    ))
}

fn iso(millis: i64) -> Result<String, PeerLinkError> {
    crate::iso::format(millis as f64).ok_or_else(|| storage_error("date out of range"))
}

pub struct PeerLinksDependencies {
    pub database: Arc<Mutex<Connection>>,
    pub secrets: Arc<ServerSecretStore>,
    /// Built by `peer_http_client`.
    pub http_client: Arc<dyn PeerHttp>,
    pub environment: Arc<dyn Fn() -> BoxFuture<'static, SelfEnvironment> + Send + Sync>,
    /// `linkedEnvironmentsEnabled`, false when the settings cannot be read.
    pub enabled: Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>,
    /// Epoch milliseconds.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub sleep: Sleep,
}

/// Links from this environment to others. The peer's session token is kept in the server secret
/// store; the table keeps the rest.
pub struct PeerLinksService {
    dependencies: PeerLinksDependencies,
}

pub fn make(dependencies: PeerLinksDependencies) -> PeerLinksService {
    PeerLinksService { dependencies }
}

impl PeerLinksService {
    fn database(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.dependencies
            .database
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The row's link and the name of its secret.
    fn read_row(
        &self,
        environment_id: &str,
    ) -> Result<Option<(StoredPeerLink, String)>, PeerLinkError> {
        self.database()
            .query_row(
                "SELECT * FROM peer_environment_links WHERE environment_id = ?1",
                [environment_id],
                |row| Ok(to_link(row)),
            )
            .optional()
            .map_err(storage_error)?
            .transpose()
    }

    fn read_rows(&self) -> Result<Vec<StoredPeerLink>, PeerLinkError> {
        let database = self.database();
        let mut statement = database
            .prepare("SELECT * FROM peer_environment_links ORDER BY label, environment_id")
            .map_err(storage_error)?;
        let mut rows = statement.query([]).map_err(storage_error)?;
        let mut links = Vec::new();
        while let Some(row) = rows.next().map_err(storage_error)? {
            links.push(to_link(row)?.0);
        }
        Ok(links)
    }

    async fn send(&self, request: PeerRequest) -> Result<(u16, String), String> {
        let response: PeerResponse = self.dependencies.http_client.execute(request).await?;
        let status = response.status;
        Ok((status, response.text().await?))
    }

    async fn descriptor(&self, origin: &str) -> Result<Descriptor, Option<SignInFailure>> {
        let (status, body) = self
            .send(PeerRequest {
                method: reqwest::Method::GET,
                url: format!("{origin}/.well-known/t3/environment"),
                headers: Vec::new(),
                body: None,
            })
            .await
            .map_err(|_| Some(SignInFailure::Transport))?;
        if status != 200 {
            return Err(None);
        }
        serde_json::from_str(&body).map_err(|_| None)
    }

    /// The environment answering at `origin`, or why nothing there answers as Ortres.
    async fn probe(&self, origin: &str) -> Result<Descriptor, PeerLinkError> {
        let timeout = probe_timeout(origin);
        let tried = async {
            match self.descriptor(origin).await {
                Ok(found) => Ok(found),
                // A brief network drop must not list a live peer as down; the timeout still
                // bounds both tries.
                Err(_) => {
                    (self.dependencies.sleep)(Duration::from_secs(1)).await;
                    self.descriptor(origin).await
                }
            }
        };
        let unreachable = |message: String| link_error(PeerLinkErrorReason::Unreachable, message);
        match with_timeout(&self.dependencies.sleep, timeout, tried).await {
            Ok(Ok(found)) => Ok(found),
            Ok(Err(Some(_))) => Err(unreachable(format!("{origin} did not answer."))),
            Ok(Err(None)) => Err(link_error(
                PeerLinkErrorReason::NotAT3Environment,
                format!(
                    "{origin} answered, but not as an Ortres environment this version understands."
                ),
            )),
            Err(_) => Err(unreachable(format!(
                "{origin} did not answer within {} seconds.",
                timeout.as_secs()
            ))),
        }
    }

    /// Whether `url` answers as `environmentId`, counting any failure as no.
    async fn answers_as(&self, url: &str, environment_id: &str) -> Option<Descriptor> {
        self.probe(url)
            .await
            .ok()
            .filter(|peer| peer.environment_id == environment_id)
    }

    /// The addresses race, so a silent one never delays one that answers.
    async fn first_answering(&self, link: &StoredPeerLink) -> Option<(String, Descriptor)> {
        let mut racing: FuturesUnordered<_> = link
            .urls
            .iter()
            .map(|url| async move {
                self.answers_as(url, &link.environment_id)
                    .await
                    .map(|peer| (url.clone(), peer))
            })
            .collect();
        while let Some(answered) = racing.next().await {
            if answered.is_some() {
                return answered;
            }
        }
        None
    }

    async fn post(
        &self,
        url: String,
        content_type: &str,
        body: String,
    ) -> Result<(u16, Value), SignInFailure> {
        let (status, body) = self
            .send(PeerRequest {
                method: reqwest::Method::POST,
                url,
                headers: vec![("content-type", content_type.to_owned())],
                body: Some(body),
            })
            .await
            .map_err(|_| SignInFailure::Transport)?;
        match status {
            200 | 201 => serde_json::from_str(&body)
                .map(|body| (status, body))
                .map_err(|_| SignInFailure::Shape),
            400 => serde_json::from_str(&body)
                .map(|body| (status, body))
                .map_err(|_| SignInFailure::Shape),
            _ => Err(SignInFailure::Transport),
        }
    }

    /// Signs in to the peer's `/mcp` with a pairing code: register, decide, exchange.
    async fn exchange(
        &self,
        origin: &str,
        input: &PeerLinkCreateInput,
        client_name: &str,
    ) -> Result<Issued, SignInFailure> {
        let rejected = |message: String| {
            SignInFailure::Refused(link_error(PeerLinkErrorReason::PairingRejected, message))
        };
        let random = || -> Result<[u8; 32], SignInFailure> {
            let mut bytes = [0_u8; 32];
            getrandom::fill(&mut bytes)
                .map_err(|error| SignInFailure::Refused(storage_error(error)))?;
            Ok(bytes)
        };
        let text = |value: &Value| value.as_str().map(str::to_owned);

        let (status, registered) = self
            .post(
                format!("{origin}/oauth/mcp/register"),
                "application/json",
                json!({
                    "client_name": client_name,
                    "software_id": MCP_PEER_LINK_SOFTWARE_ID,
                    "redirect_uris": [LINK_REDIRECT_URI],
                })
                .to_string(),
            )
            .await?;
        if status == 400 {
            let reason = text(&registered["error_description"]).ok_or(SignInFailure::Shape)?;
            return Err(rejected(format!(
                "The peer refused to register this environment: {reason}"
            )));
        }
        let client_id = text(&registered["client_id"]).ok_or(SignInFailure::Shape)?;

        let verifier = base64_url_encode(random()?);
        let challenge = base64_url_encode(Sha256::digest(verifier.as_bytes()));
        let state = base64_url_encode(&random()?[..16]);
        let resource = format!("{origin}/mcp");
        let (status, decided) = self
            .post(
                format!("{origin}/oauth/mcp/decision"),
                "application/json",
                json!({
                    "authorization": {
                        "response_type": "code",
                        "client_id": client_id,
                        "redirect_uri": LINK_REDIRECT_URI,
                        "code_challenge": challenge,
                        "code_challenge_method": "S256",
                        "state": state,
                        "resource": resource,
                    },
                    "decision": {
                        "_tag": "pairing-code",
                        "access": input.access,
                        "code": input.pairing_code,
                    },
                })
                .to_string(),
            )
            .await?;
        if status == 400 {
            let message = text(&decided["message"]).ok_or(SignInFailure::Shape)?;
            return Err(rejected(message));
        }
        let redirect_to = text(&decided["redirectTo"]).ok_or(SignInFailure::Shape)?;
        let Ok(redirect) = reqwest::Url::parse(&redirect_to) else {
            return Err(SignInFailure::Refused(link_error(
                PeerLinkErrorReason::Incompatible,
                format!(
                    "{origin} answered the sign-in with an address this version cannot read. Update both environments."
                ),
            )));
        };
        let param = |name: &str| {
            redirect
                .query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        let code = match param("code") {
            Some(code) if param("state").as_deref() == Some(state.as_str()) => code,
            _ => {
                return Err(rejected(param("error_description").unwrap_or_else(|| {
                    "The peer did not approve the link. Check the pairing code and try again."
                        .to_owned()
                })));
            }
        };

        let Ok(mut form) = reqwest::Url::parse("http://form") else {
            return Err(SignInFailure::Shape);
        };
        form.query_pairs_mut()
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &code)
            .append_pair("redirect_uri", LINK_REDIRECT_URI)
            .append_pair("client_id", &client_id)
            .append_pair("code_verifier", &verifier)
            .append_pair("resource", &resource);
        let (status, issued) = self
            .post(
                format!("{origin}/oauth/mcp/token"),
                "application/x-www-form-urlencoded",
                form.query().unwrap_or_default().to_owned(),
            )
            .await?;
        if status == 400 {
            let reason = text(&issued["error_description"]).ok_or(SignInFailure::Shape)?;
            return Err(rejected(format!("The peer refused the sign-in: {reason}")));
        }
        let issued: Issued = serde_json::from_value(issued).map_err(|_| SignInFailure::Shape)?;
        if issued.token_type != "Bearer" {
            return Err(SignInFailure::Shape);
        }
        Ok(issued)
    }

    async fn sign_in(
        &self,
        origin: &str,
        input: &PeerLinkCreateInput,
        client_name: &str,
    ) -> Result<Issued, PeerLinkError> {
        self.exchange(origin, input, client_name)
            .await
            .map_err(|failure| match failure {
                SignInFailure::Refused(error) => error,
                SignInFailure::Shape => link_error(
                    PeerLinkErrorReason::Incompatible,
                    format!(
                        "{origin} answered in a shape this version does not understand. Update both environments."
                    ),
                ),
                SignInFailure::Transport => link_error(
                    PeerLinkErrorReason::Unreachable,
                    format!("{origin} stopped answering while linking."),
                ),
            })
    }

    pub async fn link(&self, input: &PeerLinkCreateInput) -> Result<StoredPeerLink, PeerLinkError> {
        if !(self.dependencies.enabled)().await {
            return Err(link_error(
                PeerLinkErrorReason::Disabled,
                LINKED_ENVIRONMENTS_OFF,
            ));
        }
        // Every address is checked for credentials before any is called.
        let origins = std::iter::once(&input.url)
            .chain(&input.alternate_urls)
            .map(|url| peer_origin(url))
            .collect::<Result<Vec<_>, _>>()?;
        let primary = origins.first().cloned().unwrap_or_default();
        let peer = self.probe(&primary).await?;
        let current = self
            .read_row(&peer.environment_id)?
            .map(|(link, _)| link)
            .filter(|link| link.expires_at > (self.dependencies.now)());
        // Anything can answer as a linked machine, so an address alone renews its link only
        // where the link already reaches it, and never moves it.
        if let Some(current) = current
            && !current.urls.contains(&primary)
        {
            return Err(link_error(
                PeerLinkErrorReason::PairingRejected,
                format!(
                    "{primary} answers as {label}, which is already linked at another address. If {label} moved, forget that link first.",
                    label = current.label
                ),
            ));
        }
        let own = (self.dependencies.environment)().await;
        if peer.environment_id == own.environment_id {
            return Err(link_error(
                PeerLinkErrorReason::OwnEnvironment,
                "That address is this environment.",
            ));
        }
        if !link_limits_hold(&peer.capabilities) {
            return Err(link_error(
                PeerLinkErrorReason::Incompatible,
                format!(
                    "{} runs an Ortres version that cannot keep a linked agent's limits. Update it, then link again.",
                    peer.label
                ),
            ));
        }
        let client_name = format!("{LINK_CLIENT_NAME_PREFIX}{}", own.label);
        let issued = self.sign_in(&primary, input, &client_name).await?;
        let now = (self.dependencies.now)();
        let linked = StoredPeerLink {
            environment_id: peer.environment_id,
            label: peer.label,
            urls: origins,
            access: input.access.clone(),
            linked_at: now,
            expires_at: now + (issued.expires_in * 1000.0) as i64,
            last_reached_at: Some(now),
            last_error: None,
        };
        // The token goes under a name of its own before the row points at it, so the row and its
        // token are replaced together.
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(storage_error)?;
        let secret_name = format!("peer-link-{}", hex::encode(bytes));
        self.dependencies
            .secrets
            .set(&secret_name, issued.access_token.as_bytes())
            .map_err(storage_error)?;
        let previous = self.store(&linked, &secret_name).inspect_err(|_| {
            // A token no row names could never be removed.
            let _ = self.dependencies.secrets.remove(&secret_name);
        })?;
        // Linking again replaces the old token.
        if let Some(previous) = previous.filter(|previous| *previous != secret_name) {
            let _ = self.dependencies.secrets.remove(&previous);
        }
        Ok(linked)
    }

    /// The secret the row named before.
    fn store(
        &self,
        linked: &StoredPeerLink,
        secret_name: &str,
    ) -> Result<Option<String>, PeerLinkError> {
        let urls = serde_json::to_string(&linked.urls).map_err(storage_error)?;
        let previous = self
            .read_row(&linked.environment_id)?
            .map(|(_, secret_name)| secret_name);
        let now = iso(linked.linked_at)?;
        self.database()
            .execute(
                "INSERT INTO peer_environment_links (
                   environment_id, secret_name, label, urls_json, access, linked_at, expires_at,
                   last_reached_at, last_error, fenced
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, NULL, 1)
                 ON CONFLICT (environment_id) DO UPDATE SET
                   secret_name = excluded.secret_name,
                   fenced = excluded.fenced,
                   label = excluded.label,
                   urls_json = excluded.urls_json,
                   access = excluded.access,
                   linked_at = excluded.linked_at,
                   expires_at = excluded.expires_at,
                   last_reached_at = excluded.last_reached_at,
                   last_error = NULL",
                params![
                    linked.environment_id,
                    secret_name,
                    linked.label,
                    urls,
                    linked.access,
                    now,
                    iso(linked.expires_at)?,
                ],
            )
            .map_err(storage_error)?;
        Ok(previous)
    }

    /// A peer's label follows its machine name, so the link takes the one its own address answers
    /// with.
    fn with_label(&self, mut link: StoredPeerLink, label: String) -> StoredPeerLink {
        if label != link.label {
            let updated = self.database().execute(
                "UPDATE peer_environment_links SET label = ?1 WHERE environment_id = ?2",
                params![label, link.environment_id],
            );
            if let Err(error) = updated {
                tracing::warn!(%error, "Could not rename a peer link");
            }
            link.label = label;
        }
        link
    }

    async fn status_of(&self, link: StoredPeerLink, now: i64) -> (StoredPeerLink, PeerLinkStatus) {
        if link.expires_at <= now {
            return (link, PeerLinkStatus::Expired);
        }
        let answered = with_timeout(
            &self.dependencies.sleep,
            LIST_PROBE_TIMEOUT,
            self.first_answering(&link),
        )
        .await
        .ok()
        .flatten();
        match answered {
            Some((_, peer)) => (self.with_label(link, peer.label), PeerLinkStatus::Reachable),
            None => (link, PeerLinkStatus::Unreachable),
        }
    }

    pub async fn list(&self) -> Result<Vec<(StoredPeerLink, PeerLinkStatus)>, PeerLinkError> {
        let links = self.read_rows()?;
        let now = (self.dependencies.now)();
        Ok(join_all(links.into_iter().map(|link| self.status_of(link, now))).await)
    }

    pub fn stored(&self, environment_id: &str) -> Result<Option<StoredPeerLink>, PeerLinkError> {
        Ok(self.read_row(environment_id)?.map(|(link, _)| link))
    }

    async fn resolve_link(&self, environment_id: &str) -> Result<ResolvedPeerLink, PeerLinkError> {
        let not_linked = || {
            link_error(
                PeerLinkErrorReason::UnknownLink,
                format!(
                    "This environment is not linked to {environment_id}. t3_environment_links lists the linked ones."
                ),
            )
        };
        let (link, secret_name) = self.read_row(environment_id)?.ok_or_else(not_linked)?;
        if link.expires_at <= (self.dependencies.now)() {
            return Err(link_error(
                PeerLinkErrorReason::Expired,
                format!(
                    "The link to {label} expired. Link it again with a new pairing code from {label}.",
                    label = link.label
                ),
            ));
        }
        let stored = self
            .dependencies
            .secrets
            .get(&secret_name)
            .map_err(storage_error)?;
        let Some(stored) = stored else {
            // An unlink between the two reads removes the row before its secret.
            if self.read_row(environment_id)?.is_none() {
                return Err(not_linked());
            }
            return Err(link_error(
                PeerLinkErrorReason::UnknownLink,
                format!(
                    "The link to {} lost its credential. Link it again.",
                    link.label
                ),
            ));
        };
        // The token goes only to an address that still answers as this peer, so one that now
        // answers as another machine never receives it.
        let Some((url, peer)) = self.first_answering(&link).await else {
            return Err(link_error(
                PeerLinkErrorReason::Unreachable,
                format!("{} did not answer at {}.", link.label, link.urls.join(", ")),
            ));
        };
        // A link made before the peer had to fence linked work, or a peer moved back to such a
        // version, would carry work past those limits.
        if !link_limits_hold(&peer.capabilities) {
            return Err(link_error(
                PeerLinkErrorReason::Incompatible,
                format!(
                    "{} runs an Ortres version that cannot keep a linked agent's limits. Update it, then link again.",
                    link.label
                ),
            ));
        }
        let link = self.with_label(link, peer.label);
        Ok(ResolvedPeerLink {
            link: link.into(),
            url,
            token: String::from_utf8_lossy(&stored).into_owned(),
            link_thread_stream: peer.capabilities.link_thread_stream == Some(true),
            link_client_pairing: peer.capabilities.link_client_pairing == Some(true),
            link_pairing_for_link: peer.capabilities.link_pairing_for_link == Some(true),
        })
    }
}

impl PeerLinks for PeerLinksService {
    fn enabled(&self) -> BoxFuture<'_, bool> {
        (self.dependencies.enabled)()
    }

    fn get<'a>(
        &'a self,
        environment_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<PeerLink>, PeerLinkError>> {
        let found = self
            .stored(environment_id)
            .map(|link| link.map(PeerLink::from));
        async move { found }.boxed()
    }

    fn resolve<'a>(
        &'a self,
        environment_id: &'a str,
    ) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>> {
        self.resolve_link(environment_id).boxed()
    }

    fn record_outcome<'a>(
        &'a self,
        environment_id: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        let updated = match error {
            None => iso((self.dependencies.now)()).ok().map(|now| {
                self.database().execute(
                    "UPDATE peer_environment_links
                     SET last_reached_at = ?1, last_error = NULL WHERE environment_id = ?2",
                    params![now, environment_id],
                )
            }),
            Some(error) => Some(self.database().execute(
                "UPDATE peer_environment_links SET last_error = ?1 WHERE environment_id = ?2",
                params![error, environment_id],
            )),
        };
        if let Some(Err(error)) = updated {
            tracing::warn!(%error, "Could not record a peer link's outcome");
        }
        async {}.boxed()
    }

    fn record_expiry<'a>(&'a self, environment_id: &'a str, expires_at: i64) -> BoxFuture<'a, ()> {
        if let Ok(expires_at) = iso(expires_at) {
            let updated = self.database().execute(
                "UPDATE peer_environment_links SET expires_at = ?1
                 WHERE environment_id = ?2 AND expires_at < ?1",
                params![expires_at, environment_id],
            );
            if let Err(error) = updated {
                tracing::warn!(%error, "Could not record a peer link's expiry");
            }
        }
        async {}.boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::managed_settings::RuntimeMode;
    use crate::mcp::mcp_invocation_context::{LINK_EXPIRES_AT_HEADER, ProviderInteractionMode};
    use crate::peer::peer_mcp_client::tests::{header, respond};
    use crate::peer::peer_mcp_client::{PeerCall, PeerCallLimits};

    pub const DAY: i64 = 24 * 60 * 60 * 1000;
    pub const BOX: &str = "environment-box";

    /// A session the peer issued; `peer_link` is one its linking sign-in made.
    pub struct Session {
        pub token: String,
        pub peer_link: bool,
        pub expires_at: i64,
    }

    /// Serves a request whose path this peer does not know.
    pub type Routes = Arc<dyn Fn(PeerRequest) -> PeerResponse + Send + Sync>;

    /// The environment a link points at: descriptor, MCP OAuth and `/mcp`, on the test's clock.
    pub struct Peer {
        pub now: Arc<Mutex<i64>>,
        pub sessions: Mutex<Vec<Session>>,
        pub link_thread_stream: bool,
        pub routes: Mutex<Option<Routes>>,
        state: Mutex<String>,
    }

    impl Peer {
        pub fn new(link_thread_stream: bool) -> Arc<Self> {
            Arc::new(Self {
                now: Arc::default(),
                sessions: Mutex::default(),
                link_thread_stream,
                routes: Mutex::default(),
                state: Mutex::default(),
            })
        }

        pub fn linked_sessions(&self) -> Vec<i64> {
            let now = *self.now.lock().unwrap();
            self.sessions
                .lock()
                .unwrap()
                .iter()
                .filter(|session| session.peer_link && session.expires_at > now)
                .map(|session| session.expires_at)
                .collect()
        }

        /// Verifies a bearer, renewing a link's session for 30 days as the peer does.
        pub fn authenticate(&self, authorization: Option<&str>) -> Option<(bool, i64)> {
            let token = authorization?.strip_prefix("Bearer ")?;
            let now = *self.now.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let session = sessions
                .iter_mut()
                .find(|session| session.token == token && session.expires_at > now)?;
            if session.peer_link {
                session.expires_at = now + 30 * DAY;
            }
            Some((session.peer_link, session.expires_at))
        }

        fn answer(&self, request: PeerRequest) -> PeerResponse {
            let path = reqwest::Url::parse(&request.url).unwrap().path().to_owned();
            let body = request.body.clone().unwrap_or_default();
            match path.as_str() {
                "/.well-known/t3/environment" => respond(
                    200,
                    &[],
                    &json!({
                        "environmentId": BOX, "label": "Box",
                        "platform": { "os": "linux", "arch": "x64" },
                        "serverVersion": "0.0.0-test",
                        "capabilities": {
                            "repositoryIdentity": true, "mcpModeLimitHeader": true,
                            "linkFence": true, "linkThreadStream": self.link_thread_stream,
                        },
                    })
                    .to_string(),
                ),
                "/oauth/mcp/register" => respond(201, &[], r#"{"client_id":"client"}"#),
                "/oauth/mcp/decision" => {
                    let body: Value = serde_json::from_str(&body).unwrap();
                    let state = body["authorization"]["state"].as_str().unwrap().to_owned();
                    *self.state.lock().unwrap() = state.clone();
                    respond(
                        200,
                        &[],
                        &json!({ "redirectTo": format!("{LINK_REDIRECT_URI}?code=c&state={state}") })
                            .to_string(),
                    )
                }
                "/oauth/mcp/token" => {
                    assert!(body.starts_with("grant_type=authorization_code&code=c&"));
                    let mut sessions = self.sessions.lock().unwrap();
                    let token = format!("token-{}", sessions.len());
                    sessions.push(Session {
                        token: token.clone(),
                        peer_link: true,
                        expires_at: *self.now.lock().unwrap() + 30 * DAY,
                    });
                    respond(
                        200,
                        &[],
                        &json!({
                            "access_token": token, "token_type": "Bearer",
                            "expires_in": 30 * DAY / 1000, "scope": "",
                        })
                        .to_string(),
                    )
                }
                "/mcp" => {
                    let Some((_, ends)) = self.authenticate(header(&request, "authorization"))
                    else {
                        return respond(401, &[], "");
                    };
                    let ends = crate::iso::format(ends as f64).unwrap();
                    let body: Value = serde_json::from_str(&body).unwrap();
                    let headers = [
                        (LINK_EXPIRES_AT_HEADER, ends.as_str()),
                        ("mcp-session-id", "session"),
                    ];
                    match body["method"].as_str().unwrap() {
                        "notifications/initialized" => respond(202, &headers, ""),
                        "initialize" => respond(200, &headers, "{}"),
                        _ => respond(
                            200,
                            &headers,
                            &json!({ "result": { "content": [
                                { "type": "text", "text": r#"{"modes":""}"# },
                            ] } })
                            .to_string(),
                        ),
                    }
                }
                _ => {
                    let routes = self.routes.lock().unwrap().clone();
                    routes.expect("unknown path")(request)
                }
            }
        }
    }

    struct PeerNetwork(Arc<Peer>);

    impl PeerHttp for PeerNetwork {
        fn execute(
            &self,
            request: PeerRequest,
        ) -> BoxFuture<'static, Result<PeerResponse, String>> {
            let response = self.0.answer(request);
            async move { Ok(response) }.boxed()
        }
    }

    pub fn network(peer: &Arc<Peer>) -> Arc<dyn PeerHttp> {
        Arc::new(PeerNetwork(peer.clone()))
    }

    /// The environment that links, with its own database and secret store.
    pub struct Linking {
        pub links: Arc<PeerLinksService>,
        pub enabled: Arc<Mutex<bool>>,
        _secrets: TempDir,
    }

    pub fn linking(peer: &Arc<Peer>) -> Linking {
        let now = peer.now.clone();
        linking_from(
            "environment-a",
            "A",
            network(peer),
            Arc::new(move || *now.lock().unwrap()),
        )
    }

    pub fn linking_from(
        environment_id: &'static str,
        label: &'static str,
        http_client: Arc<dyn PeerHttp>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Linking {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE peer_environment_links (
                    environment_id TEXT PRIMARY KEY, secret_name TEXT NOT NULL,
                    label TEXT NOT NULL, urls_json TEXT NOT NULL, access TEXT NOT NULL,
                    linked_at TEXT NOT NULL, expires_at TEXT NOT NULL, last_reached_at TEXT,
                    last_error TEXT, fenced INTEGER NOT NULL DEFAULT 0)",
            )
            .unwrap();
        let secrets = TempDir::new().unwrap();
        let enabled = Arc::new(Mutex::new(true));
        let on = enabled.clone();
        let links = make(PeerLinksDependencies {
            database: Arc::new(Mutex::new(connection)),
            secrets: Arc::new(ServerSecretStore::open(secrets.path().join("secrets")).unwrap()),
            http_client,
            environment: Arc::new(move || {
                async move {
                    SelfEnvironment {
                        environment_id: environment_id.to_owned(),
                        label: label.to_owned(),
                    }
                }
                .boxed()
            }),
            enabled: Arc::new(move || {
                let on = *on.lock().unwrap();
                async move { on }.boxed()
            }),
            now,
            // Nothing here stalls, so no limit ever ends.
            sleep: Arc::new(|_| futures::future::pending().boxed()),
        });
        Linking {
            links: Arc::new(links),
            enabled,
            _secrets: secrets,
        }
    }

    pub fn pairing() -> PeerLinkCreateInput {
        PeerLinkCreateInput {
            url: "https://peer.example".to_owned(),
            alternate_urls: Vec::new(),
            pairing_code: "pairing".to_owned(),
            access: "auto".to_owned(),
        }
    }

    #[tokio::test]
    async fn keeps_the_expiry_the_peer_answers_with_so_a_used_link_outlives_its_first_30_days() {
        let peer = Peer::new(false);
        let here = linking(&peer);
        let linked = here.links.link(&pairing()).await.unwrap();
        let client = crate::peer::peer_mcp_client::make(
            here.links.clone(),
            network(&peer),
            Arc::new(|_| futures::future::pending().boxed()),
        );
        let call = || {
            client.call::<Value>(PeerCall {
                environment_id: BOX.to_owned(),
                tool: "probe".to_owned(),
                arguments: serde_json::Map::new(),
                limits: PeerCallLimits {
                    runtime_mode: RuntimeMode::FullAccess,
                    interaction_mode: ProviderInteractionMode::Default,
                },
                sender: None,
            })
        };
        let stored = || here.links.stored(BOX).unwrap().unwrap().expires_at;
        let advance = |days: i64| *peer.now.lock().unwrap() += days * DAY;
        let linked_at = linked.linked_at;
        assert_eq!(stored(), linked_at + 30 * DAY);

        advance(20);
        call().await.unwrap();
        assert_eq!(peer.linked_sessions(), [linked_at + 50 * DAY]);
        assert_eq!(stored(), linked_at + 50 * DAY);

        advance(20);
        assert_eq!(call().await.unwrap(), json!({ "modes": "" }));
        assert_eq!(stored(), linked_at + 70 * DAY);

        // Idle for the whole window, the link expires on both sides.
        advance(30);
        assert_eq!(call().await.unwrap_err().code, "capability_denied");
        assert_eq!(
            here.links.list().await.unwrap()[0].1,
            PeerLinkStatus::Expired
        );
        assert!(peer.linked_sessions().is_empty());
    }

    #[test]
    fn accepts_plain_http_only_where_the_network_encrypts() {
        assert_eq!(
            peer_origin("http://peer.example").unwrap_err().message,
            "http://peer.example is plain http, which would send the link's credentials unencrypted. Use its https address, or its Tailscale address."
        );
        assert_eq!(
            peer_origin("ftp://peer.example").unwrap_err().message,
            "That address is not an http or https address."
        );
        assert_eq!(
            peer_origin("http://127.0.0.1:3773/x?y=1").unwrap(),
            "http://127.0.0.1:3773"
        );
    }
}
