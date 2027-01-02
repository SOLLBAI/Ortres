//! Port of `apps/server/src/peer/PeerLinks.ts`. `names` is `crate::peer_links`.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt};
use ortres_protocol::message::error_defect;
use ortres_shared::host_classification::{is_local_loopback_host, is_tailnet_host};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::{base64_url_encode, js_trim};
use crate::nested_defect::sql_defect;
use crate::peer::peer_link_requests::LinkPeer;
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

impl PeerLinkStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reachable => "reachable",
            Self::Unreachable => "unreachable",
            Self::Expired => "expired",
        }
    }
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

impl StoredPeerLink {
    /// `PeerLink` as it goes over the wire.
    pub fn encode(&self) -> Value {
        let time = |millis: i64| crate::iso::format(millis as f64);
        json!({
            "environmentId": self.environment_id,
            "label": self.label,
            "urls": self.urls,
            "access": self.access,
            "linkedAt": time(self.linked_at),
            "expiresAt": time(self.expires_at),
            "lastReachedAt": self.last_reached_at.and_then(time),
            "lastError": self.last_error,
        })
    }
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

/// `PeerLinkCreateInput`.
#[derive(Clone)]
pub struct PeerLinkCreateInput {
    pub url: String,
    pub alternate_urls: Vec<String>,
    pub pairing_code: String,
    /// An `AuthMcpClientAccess`.
    pub access: String,
    /// Only an address that answers as this machine receives the pairing code.
    pub expected_environment_id: Option<String>,
    pub expected_label: Option<String>,
}

/// This environment's own descriptor, from `ServerEnvironment`.
#[derive(Clone)]
pub struct SelfEnvironment {
    pub environment_id: String,
    pub label: String,
}

/// The fields of an `ExecutionEnvironmentDescriptor` a link reads.
struct Descriptor {
    environment_id: String,
    label: String,
    /// Only whether each capability read here is a boolean is checked.
    capabilities: Value,
}

impl Descriptor {
    /// `None` for an answer in another shape.
    fn read(body: &Value) -> Option<Self> {
        const READ: [&str; 6] = [
            "repositoryIdentity",
            "mcpModeLimitHeader",
            "linkFence",
            "linkThreadStream",
            "linkClientPairing",
            "linkPairingForLink",
        ];
        let named = |value: &Value| {
            let trimmed = js_trim(value.as_str()?);
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let one_of =
            |value: &Value, known: &[&str]| value.as_str().is_some_and(|it| known.contains(&it));
        let platform = &body["platform"];
        named(&body["serverVersion"])?;
        if !one_of(&platform["os"], &["darwin", "linux", "windows", "unknown"])
            || !one_of(&platform["arch"], &["arm64", "x64", "other"])
        {
            return None;
        }
        let mut capabilities = body["capabilities"].as_object()?.clone();
        capabilities
            .entry("repositoryIdentity")
            .or_insert(Value::Bool(false));
        let boolean = |name: &&str| capabilities.get(*name).is_none_or(Value::is_boolean);
        if !READ.iter().all(boolean) {
            return None;
        }
        Some(Self {
            environment_id: named(&body["environmentId"])?,
            label: named(&body["label"])?,
            capabilities: Value::Object(capabilities),
        })
    }

    fn can(&self, capability: &str) -> bool {
        self.capabilities[capability] == true
    }

    /// Whether the peer holds a linked agent to its limits and keeps its work within its link.
    fn link_limits_hold(&self) -> bool {
        self.can("mcpModeLimitHeader") && self.can("linkFence")
    }
}

/// What a sign-in answer's field must hold.
enum Field {
    Text,
    Texts,
    Is(&'static str),
    Every(&'static str),
    Number,
}

/// Fails with the message of Effect's `SchemaError` for the first field that does not fit.
fn check_fields(body: &Value, fields: &[(&str, Field)]) -> Result<(), String> {
    let Some(body) = body.as_object() else {
        return Err("Expected object".to_owned());
    };
    for (name, field) in fields {
        let at = |problem: String| Err(format!("{problem}\n  at [\"{name}\"]"));
        let Some(value) = body.get(*name) else {
            return at("Missing key".to_owned());
        };
        let items = |fits: &dyn Fn(&Value) -> bool, expected: &str| match value.as_array() {
            None => at("Expected array".to_owned()),
            Some(items) => match items.iter().position(|item| !fits(item)) {
                None => Ok(()),
                Some(index) => Err(format!("Expected {expected}\n  at [\"{name}\"][{index}]")),
            },
        };
        match field {
            Field::Text if !value.is_string() => at("Expected string".to_owned())?,
            Field::Is(literal) if value != literal => at(format!("Expected \"{literal}\""))?,
            Field::Number if !value.is_number() => {
                at("Expected \"Infinity\" | \"-Infinity\" | \"NaN\"".to_owned())?;
            }
            Field::Texts => items(&Value::is_string, "string")?,
            Field::Every(literal) => {
                items(&|item| item == literal, &format!("\"{literal}\""))?;
            }
            Field::Text | Field::Is(_) | Field::Number => {}
        }
    }
    Ok(())
}

/// `AuthMcpRegisteredClient`.
const REGISTERED_CLIENT: [(&str, Field); 6] = [
    ("client_id", Field::Text),
    ("client_name", Field::Text),
    ("redirect_uris", Field::Texts),
    ("grant_types", Field::Every("authorization_code")),
    ("response_types", Field::Every("code")),
    ("token_endpoint_auth_method", Field::Is("none")),
];
/// `AuthMcpTokenResult`.
const TOKEN_RESULT: [(&str, Field); 4] = [
    ("access_token", Field::Text),
    ("token_type", Field::Is("Bearer")),
    ("expires_in", Field::Number),
    ("scope", Field::Text),
];

/// The session a peer issued. It holds the token, so it has no `Debug`.
struct Issued {
    access_token: String,
    expires_in: f64,
}

fn limits_do_not_hold(label: &str) -> PeerLinkError {
    link_error(
        PeerLinkErrorReason::Incompatible,
        format!(
            "{label} runs an Ortres version that cannot keep a linked agent's limits. Update it, then link again."
        ),
    )
}

fn link_error(reason: PeerLinkErrorReason, message: impl Into<String>) -> PeerLinkError {
    PeerLinkError::new(reason, message)
}

fn stored_failure(cause: Value) -> PeerLinkError {
    link_error(
        PeerLinkErrorReason::Storage,
        "Linked environments could not be read or saved here. The server log has details.",
    )
    .caused_by(cause)
}

fn storage_error(cause: impl std::fmt::Display) -> PeerLinkError {
    tracing::warn!(%cause, "Peer link storage failed");
    stored_failure(error_defect("Error", &cause.to_string()))
}

fn sql_error(cause: rusqlite::Error) -> PeerLinkError {
    tracing::warn!(%cause, "Peer link storage failed");
    stored_failure(sql_defect(&cause))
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
    /// The message of Node's `HttpClientError`.
    Transport(String),
    /// The message of Node's `SchemaError`.
    Shape(String),
}

/// How a sign-in endpoint may answer: with its own success, or with its refusal's 400.
struct Endpoint {
    path: &'static str,
    content_type: &'static str,
    success: u16,
    refusal: fn(&Value) -> Option<String>,
}

fn oauth_refusal(body: &Value, errors: &[&str]) -> Option<String> {
    errors.contains(&body["error"].as_str()?).then_some(())?;
    body["error_description"].as_str().map(str::to_owned)
}

const REGISTER: Endpoint = Endpoint {
    path: "/oauth/mcp/register",
    content_type: "application/json",
    success: 201,
    refusal: |body| oauth_refusal(body, &["invalid_client_metadata", "invalid_redirect_uri"]),
};
const DECISION: Endpoint = Endpoint {
    path: "/oauth/mcp/decision",
    content_type: "application/json",
    success: 200,
    refusal: |body| {
        (body["_tag"] == "AuthMcpApprovalError").then_some(())?;
        body["message"].as_str().map(str::to_owned)
    },
};
const TOKEN: Endpoint = Endpoint {
    path: "/oauth/mcp/token",
    content_type: "application/x-www-form-urlencoded",
    success: 200,
    refusal: |body| {
        let errors = [
            "invalid_request",
            "invalid_client",
            "invalid_grant",
            "unsupported_grant_type",
        ];
        oauth_refusal(body, &errors)
    },
};

/// `application/x-www-form-urlencoded`.
fn form(fields: &[(&str, &str)]) -> String {
    reqwest::Url::parse("http://form")
        .map(|mut url| {
            url.query_pairs_mut().extend_pairs(fields);
            url.query().unwrap_or_default().to_owned()
        })
        .unwrap_or_default()
}

/// `toLink`.
fn to_link(row: &Row<'_>) -> Result<(StoredPeerLink, String), PeerLinkError> {
    let text = |name: &str| row.get::<_, String>(name).map_err(sql_error);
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
    let fenced: i64 = row.get("fenced").map_err(sql_error)?;
    let expires_at = if fenced == 1 {
        time(&text("expires_at")?)?
    } else {
        time(&linked_at)?
    };
    let last_reached_at = row
        .get::<_, Option<String>>("last_reached_at")
        .map_err(sql_error)?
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
            last_error: row.get("last_error").map_err(sql_error)?,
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
    pub explain: ExplainFailure,
}

/// Why Node gets no answer at an origin, in the words of its own network stack: a certificate or
/// connection code. `None` when it cannot say.
pub type ExplainFailure =
    Arc<dyn Fn(String) -> BoxFuture<'static, Option<PeerLinkError>> + Send + Sync>;

/// The fields of `PeerLinkRemoveResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unlinked {
    pub removed: bool,
    pub ended_there: bool,
}

/// A link that answered, with the token to send there; so it has no `Debug`.
struct Usable {
    link: StoredPeerLink,
    /// The first address that answered as this peer.
    url: String,
    token: String,
    peer: Descriptor,
}

/// The peer that will be linked, and the addresses the link will keep.
struct Answering {
    primary: String,
    peer: Descriptor,
    origins: Vec<String>,
}

/// Links from this environment to others. The peer's session token is kept in the server secret
/// store; the table keeps the rest.
pub struct PeerLinksService {
    dependencies: PeerLinksDependencies,
}

pub fn make(dependencies: PeerLinksDependencies) -> PeerLinksService {
    PeerLinksService { dependencies }
}

/// The row's link and the name of its secret.
fn read_row(
    database: &Connection,
    environment_id: &str,
) -> Result<Option<(StoredPeerLink, String)>, PeerLinkError> {
    database
        .query_row(
            "SELECT * FROM peer_environment_links WHERE environment_id = ?1",
            [environment_id],
            |row| Ok(to_link(row)),
        )
        .optional()
        .map_err(sql_error)?
        .transpose()
}

fn read_rows(database: &Connection) -> Result<Vec<StoredPeerLink>, PeerLinkError> {
    let mut statement = database
        .prepare("SELECT * FROM peer_environment_links ORDER BY label, environment_id")
        .map_err(sql_error)?;
    let mut rows = statement.query([]).map_err(sql_error)?;
    let mut links = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        links.push(to_link(row)?.0);
    }
    Ok(links)
}

impl PeerLinksService {
    /// Off the async threads: a statement may wait for another process's write lock.
    async fn on_database<T: Send + 'static>(
        &self,
        run: impl FnOnce(&Connection) -> Result<T, PeerLinkError> + Send + 'static,
    ) -> Result<T, PeerLinkError> {
        let database = Arc::clone(&self.dependencies.database);
        tokio::task::spawn_blocking(move || {
            run(&database.lock().unwrap_or_else(PoisonError::into_inner))
        })
        .await
        .map_err(storage_error)?
    }

    async fn row(
        &self,
        environment_id: &str,
    ) -> Result<Option<(StoredPeerLink, String)>, PeerLinkError> {
        let environment_id = environment_id.to_owned();
        self.on_database(move |database| read_row(database, &environment_id))
            .await
    }

    /// A write that only keeps the listing current, so its failure is logged and dropped.
    async fn note(
        &self,
        write: impl FnOnce(&Connection) -> rusqlite::Result<usize> + Send + 'static,
    ) {
        // The failure is logged where it is made.
        let _ = self
            .on_database(move |database| write(database).map_err(sql_error))
            .await;
    }

    async fn send(&self, request: PeerRequest) -> Result<(u16, String), String> {
        let response: PeerResponse = self.dependencies.http_client.execute(request).await?;
        let status = response.status;
        Ok((status, response.text().await?))
    }

    /// Fails with whether anything answered at all.
    async fn descriptor(&self, origin: &str) -> Result<Descriptor, bool> {
        let (status, body) = self
            .send(PeerRequest {
                method: reqwest::Method::GET,
                url: format!("{origin}/.well-known/t3/environment"),
                headers: Vec::new(),
                body: None,
            })
            .await
            .map_err(|_| false)?;
        let body = (status == 200).then(|| serde_json::from_str(&body).ok());
        body.flatten()
            .as_ref()
            .and_then(Descriptor::read)
            .ok_or(true)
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
            Ok(Err(false)) => Err(unreachable(format!("{origin} did not answer."))),
            Ok(Err(true)) => Err(link_error(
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

    /// `probe` for the user who waits for this link: a failed connection is told with its code.
    async fn probe_to_link(&self, origin: &str) -> Result<Descriptor, PeerLinkError> {
        let failure = match self.probe(origin).await {
            Err(failure) if failure.message == format!("{origin} did not answer.") => failure,
            answered => return answered,
        };
        Err((self.dependencies.explain)(origin.to_owned())
            .await
            .unwrap_or(failure))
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

    /// The endpoint's success, or its own refusal in words.
    async fn post(
        &self,
        origin: &str,
        endpoint: &Endpoint,
        body: String,
    ) -> Result<Result<Value, String>, SignInFailure> {
        let url = format!("{origin}{}", endpoint.path);
        let transport = |what: &str| SignInFailure::Transport(format!("{what} (POST {url})"));
        let answered = |what: &str, status: u16| {
            SignInFailure::Transport(format!("{what} ({status} POST {url})"))
        };
        let request = PeerRequest {
            method: reqwest::Method::POST,
            url: url.clone(),
            headers: vec![("content-type", endpoint.content_type.to_owned())],
            body: Some(body),
        };
        let response = self.dependencies.http_client.execute(request).await;
        let response = response.map_err(|_| transport("Transport error"))?;
        let status = response.status;
        if status != endpoint.success && status != 400 {
            return Err(answered("Decode: undeclared status code", status));
        }
        let text = response.text().await;
        if status == 400 {
            let body = text.ok().and_then(|text| serde_json::from_str(&text).ok());
            return body
                .as_ref()
                .and_then(endpoint.refusal)
                .map(Err)
                .ok_or_else(|| answered("StatusCode error", status));
        }
        let text = text.map_err(|_| answered("Decode error", status))?;
        if text.is_empty() {
            return Ok(Ok(Value::Null));
        }
        serde_json::from_str(&text)
            .map(Ok)
            .map_err(|_| SignInFailure::Shape("Expected a valid JSON string".to_owned()))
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
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();

        let register = json!({
            "client_name": client_name,
            "software_id": MCP_PEER_LINK_SOFTWARE_ID,
            "redirect_uris": [LINK_REDIRECT_URI],
        });
        let registered = self
            .post(origin, &REGISTER, register.to_string())
            .await?
            .map_err(|reason| {
                rejected(format!(
                    "The peer refused to register this environment: {reason}"
                ))
            })?;
        check_fields(&registered, &REGISTERED_CLIENT).map_err(SignInFailure::Shape)?;
        let client_id = text(&registered["client_id"]);

        let verifier = base64_url_encode(random()?);
        let challenge = base64_url_encode(Sha256::digest(verifier.as_bytes()));
        let state = base64_url_encode(&random()?[..16]);
        let resource = format!("{origin}/mcp");
        let decision = json!({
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
        });
        let decided = self
            .post(origin, &DECISION, decision.to_string())
            .await?
            .map_err(rejected)?;
        check_fields(&decided, &[("redirectTo", Field::Text)]).map_err(SignInFailure::Shape)?;
        let Ok(redirect) = reqwest::Url::parse(&text(&decided["redirectTo"])) else {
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

        let token = form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", LINK_REDIRECT_URI),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
            ("resource", &resource),
        ]);
        let issued = self
            .post(origin, &TOKEN, token)
            .await?
            .map_err(|reason| rejected(format!("The peer refused the sign-in: {reason}")))?;
        check_fields(&issued, &TOKEN_RESULT).map_err(SignInFailure::Shape)?;
        Ok(Issued {
            access_token: text(&issued["access_token"]),
            expires_in: issued["expires_in"].as_f64().unwrap_or_default(),
        })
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
                SignInFailure::Shape(cause) => link_error(
                    PeerLinkErrorReason::Incompatible,
                    format!(
                        "{origin} answered in a shape this version does not understand. Update both environments."
                    ),
                )
                .caused_by(error_defect("SchemaError", &cause)),
                SignInFailure::Transport(cause) => link_error(
                    PeerLinkErrorReason::Unreachable,
                    format!("{origin} stopped answering while linking."),
                )
                .caused_by(error_defect("HttpClientError", &cause)),
            })
    }

    /// Whether `url` answers as the machine the user picked, which it is called `name` after.
    async fn answering_as_one(
        &self,
        url: &str,
        environment_id: &str,
        name: &str,
    ) -> Result<(String, Descriptor), PeerLinkError> {
        let origin = peer_origin(url)?;
        // Loopback is this machine, where anything may answer as the one picked.
        let loopback = reqwest::Url::parse(&origin)
            .ok()
            .and_then(|url| url.host_str().map(is_local_loopback_host))
            .unwrap_or(false);
        if loopback {
            return Err(link_error(
                PeerLinkErrorReason::Unreachable,
                format!("{origin} is this machine, not {name}."),
            ));
        }
        let peer = self.probe_to_link(&origin).await?;
        if peer.environment_id != environment_id {
            return Err(PeerLinkError {
                answered_as: Some(peer.label.clone()),
                ..link_error(
                    PeerLinkErrorReason::Unreachable,
                    format!("{origin} answered as another environment, {}.", peer.label),
                )
            });
        }
        Ok((origin, peer))
    }

    /// The addresses that answer as `environment_id`, in the order given, with what the first one
    /// answered. When none answers as it, the failure says why for each.
    async fn answering_as(
        &self,
        urls: &[&String],
        environment_id: &str,
        name: &str,
    ) -> Result<Answering, PeerLinkError> {
        let checked = join_all(
            urls.iter()
                .map(|url| self.answering_as_one(url, environment_id, name)),
        )
        .await;
        let mut first = None;
        let mut origins = Vec::new();
        let mut failures = Vec::new();
        for result in checked {
            match result {
                Ok((origin, peer)) => {
                    first.get_or_insert_with(|| (origin.clone(), peer));
                    if !origins.contains(&origin) {
                        origins.push(origin);
                    }
                }
                Err(failure) => failures.push(failure),
            }
        }
        let Some((primary, peer)) = first else {
            let messages: Vec<&str> = failures.iter().map(|it| it.message.as_str()).collect();
            let error = link_error(
                PeerLinkErrorReason::Unreachable,
                format!(
                    "This environment could not reach {name}: {}",
                    messages.join(" ")
                ),
            );
            return Err(PeerLinkError {
                answered_as: failures.into_iter().find_map(|it| it.answered_as),
                ..error
            });
        };
        Ok(Answering {
            primary,
            peer,
            origins,
        })
    }

    /// The peer at the first address, with every address checked for credentials before any is
    /// called.
    async fn answering_at(&self, urls: &[&String]) -> Result<Answering, PeerLinkError> {
        let origins = urls
            .iter()
            .map(|url| peer_origin(url))
            .collect::<Result<Vec<_>, _>>()?;
        let primary = origins.first().cloned().unwrap_or_default();
        Ok(Answering {
            peer: self.probe_to_link(&primary).await?,
            primary,
            origins,
        })
    }

    pub async fn link(&self, input: &PeerLinkCreateInput) -> Result<StoredPeerLink, PeerLinkError> {
        self.link_with(input, false).await.map(|(link, _)| link)
    }

    /// An environment that is linked already keeps its link, and the pairing code stays unused.
    /// Returns whether that was so.
    pub async fn link_unless_linked(
        &self,
        input: &PeerLinkCreateInput,
    ) -> Result<(StoredPeerLink, bool), PeerLinkError> {
        self.link_with(input, true).await
    }

    async fn link_with(
        &self,
        input: &PeerLinkCreateInput,
        keep_linked: bool,
    ) -> Result<(StoredPeerLink, bool), PeerLinkError> {
        if !(self.dependencies.enabled)().await {
            return Err(link_error(
                PeerLinkErrorReason::Disabled,
                LINKED_ENVIRONMENTS_OFF,
            ));
        }
        let urls: Vec<&String> = std::iter::once(&input.url)
            .chain(&input.alternate_urls)
            .collect();
        // The user picked a machine: link through the addresses that answer as it, so one that now
        // answers as another never receives the pairing code.
        let Answering {
            primary,
            peer,
            origins,
        } = match &input.expected_environment_id {
            None => self.answering_at(&urls).await?,
            Some(expected) => {
                let name = input.expected_label.as_ref().unwrap_or(expected);
                self.answering_as(&urls, expected, name).await?
            }
        };
        let current = self
            .row(&peer.environment_id)
            .await?
            .map(|(link, _)| link)
            .filter(|link| link.expires_at > (self.dependencies.now)());
        let current = match current {
            Some(current) if keep_linked => return Ok((current, true)),
            current => current,
        };
        // Anything can answer as a linked machine, so an address alone renews its link only
        // where the link already reaches it, and never moves it.
        if input.expected_environment_id.is_none()
            && let Some(current) = current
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
        if !peer.link_limits_hold() {
            return Err(limits_do_not_hold(&peer.label));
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
        let stored = self.store(&linked, &secret_name).await;
        let previous = stored.inspect_err(|_| {
            // A token no row names could never be removed.
            let _ = self.dependencies.secrets.remove(&secret_name);
        })?;
        // Linking again replaces the old token.
        if let Some(previous) = previous.filter(|previous| *previous != secret_name) {
            let _ = self.dependencies.secrets.remove(&previous);
        }
        Ok((linked, false))
    }

    /// The secret the row named before.
    async fn store(
        &self,
        linked: &StoredPeerLink,
        secret_name: &str,
    ) -> Result<Option<String>, PeerLinkError> {
        let urls = serde_json::to_string(&linked.urls).map_err(storage_error)?;
        let (now, expires_at) = (iso(linked.linked_at)?, iso(linked.expires_at)?);
        let (linked, secret_name) = (linked.clone(), secret_name.to_owned());
        self.on_database(move |database| {
            let previous = database
                .query_row(
                    "SELECT secret_name FROM peer_environment_links WHERE environment_id = ?1",
                    [&linked.environment_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_error)?;
            database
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
                        expires_at,
                    ],
                )
                .map_err(sql_error)?;
            Ok(previous)
        })
        .await
    }

    /// Best effort: a peer that is gone or too old to revoke lets its session expire instead.
    async fn revoke_at_peer(&self, environment_id: &str, urls: &str, token: &str) -> bool {
        let urls: Vec<String> = serde_json::from_str(urls).unwrap_or_default();
        let body = form(&[("token", token)]);
        let mut racing: FuturesUnordered<_> = urls
            .iter()
            .map(|url| {
                let request = PeerRequest {
                    method: reqwest::Method::POST,
                    url: format!("{url}/oauth/mcp/revoke"),
                    headers: vec![("content-type", TOKEN.content_type.to_owned())],
                    body: Some(body.clone()),
                };
                async move {
                    // An address can change hands after linking; only the linked peer may see the
                    // token.
                    if self.answers_as(url, environment_id).await.is_none() {
                        return false;
                    }
                    let sleep = &self.dependencies.sleep;
                    let answer = with_timeout(sleep, probe_timeout(url), self.send(request)).await;
                    matches!(answer, Ok(Ok((200, body))) if body.is_empty())
                }
            })
            .collect();
        while let Some(revoked) = racing.next().await {
            if revoked {
                return true;
            }
        }
        false
    }

    /// Forgets the link here, then asks the peer to end the link's session.
    pub async fn unlink(&self, environment_id: &str) -> Result<Unlinked, PeerLinkError> {
        let id = environment_id.to_owned();
        let deleted = self
            .on_database(move |database| {
                database
                    .query_row(
                        "DELETE FROM peer_environment_links WHERE environment_id = ?1
                         RETURNING secret_name, urls_json",
                        [id],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()
                    .map_err(sql_error)
            })
            .await?;
        let Some((secret_name, urls)) = deleted else {
            return Ok(Unlinked {
                removed: false,
                ended_there: false,
            });
        };
        let secrets = &self.dependencies.secrets;
        // Unreadable only skips the revocation; the secret is still removed below.
        let token = secrets.get(&secret_name).unwrap_or_else(|cause| {
            tracing::warn!(%cause, "Could not read the unlinked peer's token");
            None
        });
        secrets.remove(&secret_name).map_err(storage_error)?;
        let ended_there = match token {
            Some(token) => {
                let token = String::from_utf8_lossy(&token);
                self.revoke_at_peer(environment_id, &urls, &token).await
            }
            None => false,
        };
        Ok(Unlinked {
            removed: true,
            ended_there,
        })
    }

    /// A peer's label follows its machine name, so the link takes the one its own address answers
    /// with.
    async fn with_label(&self, mut link: StoredPeerLink, label: &str) -> StoredPeerLink {
        if label != link.label {
            let row = (label.to_owned(), link.environment_id.clone());
            self.note(move |database| {
                database.execute(
                    "UPDATE peer_environment_links SET label = ?1 WHERE environment_id = ?2",
                    params![row.0, row.1],
                )
            })
            .await;
            label.clone_into(&mut link.label);
        }
        link
    }

    /// `probeClearsError`: the probe only reads the descriptor, so it cannot disprove credential,
    /// beta-off, version or link-identity errors.
    fn probe_clears_error(error: &str) -> bool {
        let sticky = error
            == "The linked environment no longer accepts this link. It may have been revoked there; link it again."
            || error.starts_with("The linked environment has Linked environments turned off.")
            || error.contains("cannot keep a linked agent's limits")
            || (error.starts_with("The link to ")
                && (error.contains(" expired.") || error.contains("lost its credential")));
        !sticky
    }

    async fn clear_probe_error(&self, environment_id: &str) {
        let id = environment_id.to_owned();
        self.note(move |database| {
            database.execute(
                "UPDATE peer_environment_links SET last_error = NULL WHERE environment_id = ?1",
                [id],
            )
        })
        .await;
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
            Some((_, peer)) => {
                let mut link = self.with_label(link, &peer.label).await;
                if link
                    .last_error
                    .as_deref()
                    .is_some_and(Self::probe_clears_error)
                {
                    self.clear_probe_error(&link.environment_id).await;
                    link.last_error = None;
                }
                (link, PeerLinkStatus::Reachable)
            }
            None => (link, PeerLinkStatus::Unreachable),
        }
    }

    pub async fn list(&self) -> Result<Vec<(StoredPeerLink, PeerLinkStatus)>, PeerLinkError> {
        let links = self.on_database(read_rows).await?;
        let now = (self.dependencies.now)();
        Ok(join_all(links.into_iter().map(|link| self.status_of(link, now))).await)
    }

    pub async fn stored(
        &self,
        environment_id: &str,
    ) -> Result<Option<StoredPeerLink>, PeerLinkError> {
        Ok(self.row(environment_id).await?.map(|(link, _)| link))
    }

    async fn resolve_link(&self, environment_id: &str) -> Result<Usable, PeerLinkError> {
        let not_linked = || {
            link_error(
                PeerLinkErrorReason::UnknownLink,
                format!(
                    "This environment is not linked to {environment_id}. t3_environment_links lists the linked ones."
                ),
            )
        };
        let (link, secret_name) = self.row(environment_id).await?.ok_or_else(not_linked)?;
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
            if self.row(environment_id).await?.is_none() {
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
        if !peer.link_limits_hold() {
            return Err(limits_do_not_hold(&link.label));
        }
        Ok(Usable {
            link: self.with_label(link, &peer.label).await,
            url,
            token: String::from_utf8_lossy(&stored).into_owned(),
            peer,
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
        async move { Ok(self.stored(environment_id).await?.map(PeerLink::from)) }.boxed()
    }

    fn resolve<'a>(
        &'a self,
        environment_id: &'a str,
    ) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>> {
        async move {
            let Usable {
                link,
                url,
                token,
                peer,
            } = self.resolve_link(environment_id).await?;
            Ok(ResolvedPeerLink {
                link: link.into(),
                url,
                token,
                link_thread_stream: peer.can("linkThreadStream"),
                link_client_pairing: peer.can("linkClientPairing"),
                link_pairing_for_link: peer.can("linkPairingForLink"),
            })
        }
        .boxed()
    }

    fn record_outcome<'a>(
        &'a self,
        environment_id: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        let id = environment_id.to_owned();
        let error = error.map(str::to_owned);
        let now = iso((self.dependencies.now)()).ok();
        async move {
            self.note(move |database| match error {
                None => database.execute(
                    "UPDATE peer_environment_links
                     SET last_reached_at = ?1, last_error = NULL WHERE environment_id = ?2",
                    params![now, id],
                ),
                Some(error) => database.execute(
                    "UPDATE peer_environment_links SET last_error = ?1 WHERE environment_id = ?2",
                    params![error, id],
                ),
            })
            .await;
        }
        .boxed()
    }

    fn record_expiry<'a>(&'a self, environment_id: &'a str, expires_at: i64) -> BoxFuture<'a, ()> {
        let id = environment_id.to_owned();
        async move {
            let Ok(expires_at) = iso(expires_at) else {
                return;
            };
            self.note(move |database| {
                database.execute(
                    "UPDATE peer_environment_links SET expires_at = ?1
                     WHERE environment_id = ?2 AND expires_at < ?1",
                    params![expires_at, id],
                )
            })
            .await;
        }
        .boxed()
    }
}

impl LinkPeer for PeerLinksService {
    fn link(&self, input: PeerLinkCreateInput) -> BoxFuture<'_, Result<PeerLink, PeerLinkError>> {
        async move {
            let linked = PeerLinksService::link(self, &input).await?;
            Ok(linked.into())
        }
        .boxed()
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
    pub const REGISTERED: &str = r#"{"client_id":"client","client_name":"A","redirect_uris":[],"grant_types":["authorization_code"],"response_types":["code"],"token_endpoint_auth_method":"none"}"#;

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
                "/oauth/mcp/register" => respond(201, &[], REGISTERED),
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
            explain: Arc::new(|_| async { None }.boxed()),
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
            expected_environment_id: None,
            expected_label: None,
        }
    }

    #[tokio::test]
    async fn a_recovered_link_lists_without_its_reachability_error() {
        let peer = Peer::new(false);
        let here = linking(&peer);
        here.links.link(&pairing()).await.unwrap();
        here.links
            .record_outcome(BOX, Some("The linked environment stopped answering."))
            .await;
        assert!(
            here.links
                .stored(BOX)
                .await
                .unwrap()
                .unwrap()
                .last_error
                .is_some()
        );

        let listed = here.links.list().await.unwrap();
        assert_eq!(listed[0].1, PeerLinkStatus::Reachable);
        assert_eq!(listed[0].0.last_error, None);
        assert_eq!(
            here.links.stored(BOX).await.unwrap().unwrap().last_error,
            None
        );
    }

    #[tokio::test]
    async fn a_reachable_link_keeps_a_revoked_credential_error() {
        let peer = Peer::new(false);
        let here = linking(&peer);
        here.links.link(&pairing()).await.unwrap();
        let revoked = "The linked environment no longer accepts this link. It may have been revoked there; link it again.";
        here.links.record_outcome(BOX, Some(revoked)).await;

        let listed = here.links.list().await.unwrap();
        assert_eq!(listed[0].1, PeerLinkStatus::Reachable);
        assert_eq!(listed[0].0.last_error.as_deref(), Some(revoked));
        assert_eq!(
            here.links.stored(BOX).await.unwrap().unwrap().last_error,
            Some(revoked.to_owned())
        );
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
        let stored = async || here.links.stored(BOX).await.unwrap().unwrap().expires_at;
        let advance = |days: i64| *peer.now.lock().unwrap() += days * DAY;
        let linked_at = linked.linked_at;
        assert_eq!(stored().await, linked_at + 30 * DAY);

        advance(20);
        call().await.unwrap();
        assert_eq!(peer.linked_sessions(), [linked_at + 50 * DAY]);
        assert_eq!(stored().await, linked_at + 50 * DAY);

        advance(20);
        assert_eq!(call().await.unwrap(), json!({ "modes": "" }));
        assert_eq!(stored().await, linked_at + 70 * DAY);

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
