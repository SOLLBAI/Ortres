use std::sync::Mutex;
use std::sync::atomic::Ordering;

use futures::FutureExt;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::auth::environment_auth::tests::{
    Fixture, Options, desktop_and_local_only, exchange_tag, fixture,
};
use crate::auth::environment_auth::{
    AuthenticateError, IssueBearerSessionInput, IssueMcpClientSessionInput, IssuedBearerSession,
};
use crate::peer::peer_links::PeerLinkCreateInput;
use crate::peer::peer_links::tests::{Linking, REGISTERED, linking_from};
use crate::peer::peer_mcp_client::PeerResponse;
use crate::peer::peer_mcp_client::tests::{header, manual_sleep, respond};

const BOX: &str = "environment-box";
const BOX_URL: &str = "https://box.example";
const MINUTE: i64 = 60 * 1000;

/// The environment a link points at: its descriptor, the sign-in that links, and the pairing route
/// of `apps/server/src/peer/http.ts`, on real sessions of its own.
struct ServedBox {
    here: Fixture,
    issuer: Mutex<PeerClientPairingIssuer>,
    enabled: Arc<Mutex<bool>>,
    capabilities: Value,
    /// The name and access of the link being signed in.
    signing_in: Mutex<(String, String)>,
    /// The bearers its pairing route received.
    bearers: Mutex<Vec<String>>,
    /// What answers a pairing request instead of the route.
    instead: Mutex<Option<(u16, String)>>,
}

impl ServedBox {
    async fn new(capabilities: Value) -> Arc<Self> {
        let here = fixture(Options::default()).await;
        let enabled = Arc::new(Mutex::new(true));
        let on = Arc::clone(&enabled);
        let issuer = PeerClientPairingIssuer {
            auth: here.auth.clone(),
            enabled: Arc::new(move || {
                let on = *on.lock().unwrap();
                async move { on }.boxed()
            }),
            max_runtime_mode: None,
        };
        Arc::new(Self {
            here,
            issuer: Mutex::new(issuer),
            enabled,
            capabilities,
            signing_in: Mutex::default(),
            bearers: Mutex::default(),
            instead: Mutex::default(),
        })
    }

    async fn links(&self) -> Vec<Option<String>> {
        let links = self.here.auth.list_pairing_links(None).await.unwrap();
        links.into_iter().map(|link| link.listed.label).collect()
    }

    async fn pairing_route(&self, request: &PeerRequest) -> (u16, String) {
        if let Some(authorization) = header(request, "authorization") {
            self.bearers.lock().unwrap().push(authorization.to_owned());
        }
        if let Some(instead) = self.instead.lock().unwrap().clone() {
            return instead;
        }
        let refused = |status, tag: &str, message: &str| {
            (
                status,
                json!({ "_tag": tag, "message": message }).to_string(),
            )
        };
        if header(request, "origin").is_some() {
            return refused(
                403,
                "EnvironmentHttpForbiddenError",
                "This route does not accept browser requests.",
            );
        }
        let mut headers = json!({});
        if let Some(authorization) = header(request, "authorization") {
            headers["authorization"] = json!(authorization);
        }
        let caller = self
            .here
            .auth
            .authenticate_mcp_client(&json!({ "headers": headers }))
            .await;
        let caller = match caller {
            Ok(caller) => caller,
            Err(AuthenticateError::Credential(_)) => {
                return refused(
                    401,
                    "EnvironmentHttpUnauthorizedError",
                    "Only a linked environment's session is accepted here.",
                );
            }
            Err(AuthenticateError::Internal(error)) => panic!("{error:?}"),
        };
        let payload = serde_json::from_str(request.body.as_deref().unwrap()).unwrap();
        let issuer = self.issuer.lock().unwrap().clone();
        match issuer.issue(&caller, &payload).await {
            Ok(issued) => (200, serde_json::to_string(&issued).unwrap()),
            Err(IssueClientPairingError::Refused(error)) => {
                refused(403, "EnvironmentHttpForbiddenError", &error.message)
            }
            Err(IssueClientPairingError::Internal(_)) => refused(
                500,
                "EnvironmentHttpInternalServerError",
                "The pairing could not be created.",
            ),
        }
    }

    async fn answer(&self, request: PeerRequest) -> PeerResponse {
        let url = reqwest::Url::parse(&request.url).unwrap();
        assert_eq!(url.origin().ascii_serialization(), BOX_URL);
        let body: Value = request
            .body
            .as_deref()
            .and_then(|body| serde_json::from_str(body).ok())
            .unwrap_or_default();
        let (status, body) = match url.path() {
            "/.well-known/t3/environment" => (
                200,
                json!({
                    "environmentId": BOX, "label": "Box",
                    "platform": { "os": "linux", "arch": "x64" },
                    "serverVersion": "0.0.0-test",
                    "capabilities": self.capabilities,
                })
                .to_string(),
            ),
            "/oauth/mcp/register" => {
                self.signing_in.lock().unwrap().0 =
                    body["client_name"].as_str().unwrap().to_owned();
                (201, REGISTERED.to_owned())
            }
            "/oauth/mcp/decision" => {
                let access = body["decision"]["access"].as_str().unwrap().to_owned();
                self.signing_in.lock().unwrap().1 = access;
                let state = body["authorization"]["state"].as_str().unwrap();
                let redirect = format!("http://127.0.0.1/t3code-peer-link?code=c&state={state}");
                (200, json!({ "redirectTo": redirect }).to_string())
            }
            "/oauth/mcp/token" => {
                let (label, access) = self.signing_in.lock().unwrap().clone();
                let access = AuthMcpClientAccess::parse(&access).unwrap();
                let token = self.agent(&label, access, true).await;
                (
                    200,
                    json!({
                        "access_token": token, "token_type": "Bearer",
                        "expires_in": 30 * 24 * 60 * 60, "scope": "",
                    })
                    .to_string(),
                )
            }
            CLIENT_PAIRING_PATH => self.pairing_route(&request).await,
            path => panic!("unexpected path {path}"),
        };
        respond(status, &[], &body)
    }

    /// An agent's token, approved here at `access`; a link's with `peer_link`.
    async fn agent(&self, label: &str, access: AuthMcpClientAccess, peer_link: bool) -> String {
        let issued = self
            .here
            .auth
            .issue_mcp_client_session(IssueMcpClientSessionInput {
                label: label.to_owned(),
                access,
                peer_link,
                client: json!({ "deviceType": "bot" }),
                approved_at_revocation_count: None,
            })
            .await
            .unwrap();
        issued.token.value().to_owned()
    }
}

struct Network(Arc<ServedBox>);

impl PeerHttp for Network {
    fn execute(&self, request: PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>> {
        let served = Arc::clone(&self.0);
        async move { Ok(served.answer(request).await) }.boxed()
    }
}

fn client_of(here: &Fixture) -> ClientOf {
    let auth = here.auth.clone();
    Arc::new(move |session_id| {
        let auth = auth.clone();
        async move {
            let sessions = auth.list_client_sessions(&session_id).await.unwrap();
            let mut listed = sessions.into_iter().map(|session| session.listed);
            let session = listed.find(|session| session.session_id == session_id)?;
            Some(json!(session.client))
        }
        .boxed()
    })
}

/// The laptop: its links, its own clients, and what answers a client asking to pair with a link.
struct Laptop {
    linking: Linking,
    here: Fixture,
    pairing: PeerClientPairing,
}

impl Laptop {
    async fn new(served: &Arc<ServedBox>) -> Self {
        let now_ms = Arc::clone(&served.here.now_ms);
        let now: Arc<dyn Fn() -> i64 + Send + Sync> =
            Arc::new(move || now_ms.load(Ordering::SeqCst));
        let http_client: Arc<dyn PeerHttp> = Arc::new(Network(Arc::clone(served)));
        let linking = linking_from(
            "environment-laptop",
            "Laptop",
            Arc::clone(&http_client),
            Arc::clone(&now),
        );
        let here = fixture(Options::default()).await;
        let pairing = PeerClientPairing {
            links: Arc::clone(&linking.links) as Arc<dyn PeerLinks>,
            client_of: client_of(&here),
            http_client,
            now,
            sleep: manual_sleep().0,
        };
        Self {
            linking,
            here,
            pairing,
        }
    }

    async fn linked(served: &Arc<ServedBox>, access: &str) -> Self {
        let laptop = Self::new(served).await;
        laptop
            .linking
            .links
            .link(&PeerLinkCreateInput {
                url: BOX_URL.to_owned(),
                alternate_urls: Vec::new(),
                pairing_code: "pairing".to_owned(),
                access: access.to_owned(),
                expected_environment_id: None,
                expected_label: None,
            })
            .await
            .unwrap();
        laptop
    }

    /// A client paired with the laptop, such as a phone.
    async fn client(&self, scopes: Vec<String>) -> IssuedBearerSession {
        self.here
            .auth
            .issue_session(IssueBearerSessionInput {
                scopes: Some(scopes),
                label: Some("Phone".to_owned()),
                ..IssueBearerSessionInput::default()
            })
            .await
            .unwrap()
    }

    async fn request(
        &self,
        phone: &IssuedBearerSession,
    ) -> Result<PeerLinkClientPairingResult, PeerLinkError> {
        let client = PairingClient {
            session_id: &phone.session_id,
            scopes: &phone.scopes,
        };
        self.pairing.request(BOX, client).await
    }

    async fn link_token(&self) -> String {
        self.linking.links.resolve(BOX).await.unwrap().token
    }
}

fn pairs_clients_and_links() -> Value {
    with_capabilities(json!({ "linkClientPairing": true, "linkPairingForLink": true }))
}

fn with_capabilities(more: Value) -> Value {
    let mut capabilities =
        json!({ "repositoryIdentity": true, "mcpModeLimitHeader": true, "linkFence": true });
    for (name, value) in more.as_object().unwrap() {
        capabilities[name] = value.clone();
    }
    capabilities
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn issued(result: PeerLinkClientPairingResult) -> PeerLinkClientPairingCredential {
    match result {
        PeerLinkClientPairingResult::Credential { issued, .. } => issued,
        PeerLinkClientPairingResult::Unsupported { reason, .. } => panic!("{reason:?}"),
    }
}

fn unsupported(reason: UnsupportedReason) -> PeerLinkClientPairingResult {
    PeerLinkClientPairingResult::Unsupported {
        target: PeerLinkClientPairingTarget {
            environment_id: BOX.to_owned(),
            label: "Box".to_owned(),
            urls: vec![BOX_URL.to_owned()],
        },
        reason,
    }
}

/// Asks the box's route directly, as anything holding `bearer` could, and answers its status.
async fn ask_box(served: &ServedBox, bearer: Option<&str>, origin: Option<&str>) -> u16 {
    let mut headers = Vec::new();
    if let Some(bearer) = bearer {
        headers.push(("authorization", format!("Bearer {bearer}")));
    }
    if let Some(origin) = origin {
        headers.push(("origin", origin.to_owned()));
    }
    let request = PeerLinkClientPairingRequest {
        scopes: standard_client_scopes(),
        client_label: "Phone".to_owned(),
        link: None,
    };
    let response = served
        .answer(PeerRequest {
            method: reqwest::Method::POST,
            url: format!("{BOX_URL}{CLIENT_PAIRING_PATH}"),
            headers,
            body: Some(serde_json::to_string(&request).unwrap()),
        })
        .await;
    response.status
}

#[tokio::test]
async fn a_full_access_link_gets_a_client_one_pairing_with_no_more_than_the_client_holds_here() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    // Holds less than a pairing code grants, and one scope no pairing code grants.
    let held = [
        "orchestration:read",
        "orchestration:operate",
        "access:write",
        "relay:configure",
    ];
    let phone = laptop.client(owned(&held)).await;

    let result = laptop.request(&phone).await.unwrap();
    let credential = issued(result.clone()).credential;
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({
            "type": "credential",
            "environmentId": BOX,
            "label": "Box",
            "urls": [BOX_URL],
            "credential": credential.value(),
            "expiresAt": "2026-01-01T00:03:00.000Z",
        })
    );
    assert!(!format!("{result:?}").contains(credential.value()));
    // The box's Connections says where the pairing came from, and can revoke it.
    assert_eq!(
        served.links().await,
        [Some("Phone · via Laptop".to_owned())]
    );

    let redeem = |credential: Redacted| {
        let auth = served.here.auth.clone();
        async move {
            auth.exchange_bootstrap_credential_for_access_token(
                credential.value(),
                None,
                json!({ "deviceType": "mobile" }),
                None,
            )
            .await
        }
    };
    let session = redeem(credential.clone()).await.unwrap();
    let mut scopes: Vec<&str> = session.scope.split(' ').collect();
    scopes.sort_unstable();
    assert_eq!(
        scopes,
        [
            "access:write",
            "orchestration:operate",
            "orchestration:read"
        ]
    );
    let again = redeem(credential).await.unwrap_err();
    assert_eq!(exchange_tag(again), "ServerAuthInvalidCredentialError");

    // One the client never redeems is gone within minutes.
    let unused = issued(laptop.request(&phone).await.unwrap()).credential;
    served.here.now_ms.fetch_add(3 * MINUTE, Ordering::SeqCst);
    let late = redeem(unused).await.unwrap_err();
    assert_eq!(exchange_tag(late), "ServerAuthInvalidCredentialError");
}

async fn cannot_pair_a_client(access: &str) {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, access).await;
    let phone = laptop.client(standard_client_scopes()).await;
    assert_eq!(
        laptop.request(&phone).await.unwrap(),
        unsupported(UnsupportedReason::LinkAccess)
    );
    assert!(served.bearers.lock().unwrap().is_empty());

    let link_token = laptop.link_token().await;
    assert_eq!(ask_box(&served, Some(&link_token), None).await, 403);
    assert!(served.links().await.is_empty());
}

#[tokio::test]
async fn a_read_only_link_cannot_pair_a_client_even_when_the_linking_environment_is_bypassed() {
    cannot_pair_a_client("read-only").await;
}

#[tokio::test]
async fn an_approval_required_link_cannot_pair_a_client_even_when_the_linking_environment_is_bypassed()
 {
    cannot_pair_a_client("approval-required").await;
}

#[tokio::test]
async fn an_auto_link_cannot_pair_a_client_even_when_the_linking_environment_is_bypassed() {
    cannot_pair_a_client("auto").await;
}

#[tokio::test]
async fn only_a_full_access_links_own_session_reaches_the_boxs_pairing_route() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let link_token = laptop.link_token().await;

    // An outside agent approved at full access is not a link.
    let agent = served
        .agent("Outside agent", AuthMcpClientAccess::FullAccess, false)
        .await;
    assert_eq!(ask_box(&served, Some(&agent), None).await, 403);
    // An agent's thread credential is not a session; its registry is not ported, so this one is
    // only shaped like it.
    let thread = crate::auth_utils::base64_url_encode([7_u8; 32]);
    assert_eq!(ask_box(&served, Some(&thread), None).await, 401);
    // The box's own administrator client pairs devices from Connections, not from here.
    let owner = served
        .here
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    assert_eq!(ask_box(&served, Some(owner.token.value()), None).await, 401);
    assert_eq!(ask_box(&served, None, None).await, 401);
    // A page in a browser never holds a link's token.
    let page = Some("https://example.com");
    assert_eq!(ask_box(&served, Some(&link_token), page).await, 403);
    assert!(served.links().await.is_empty());

    assert_eq!(ask_box(&served, Some(&link_token), None).await, 200);
}

#[tokio::test]
async fn pairs_no_client_while_linked_environments_is_off_on_either_side() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(standard_client_scopes()).await;
    let link_token = laptop.link_token().await;

    *served.enabled.lock().unwrap() = false;
    assert_eq!(ask_box(&served, Some(&link_token), None).await, 403);
    assert_eq!(
        laptop.request(&phone).await.unwrap(),
        unsupported(UnsupportedReason::Refused)
    );
    *served.enabled.lock().unwrap() = true;

    *laptop.linking.enabled.lock().unwrap() = false;
    assert_eq!(
        laptop.request(&phone).await.unwrap_err(),
        PeerLinkError::new(
            PeerLinkErrorReason::Disabled,
            LINKED_ENVIRONMENTS_OFF.to_owned()
        )
    );
    assert!(served.links().await.is_empty());
}

#[tokio::test]
async fn a_linked_environment_from_before_link_pairing_is_never_asked_for_one() {
    let served = ServedBox::new(with_capabilities(json!({ "linkClientPairing": true }))).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(owned(&["access:write"])).await;
    // It would read the request as a client's and hand back a client pairing.
    assert_eq!(
        laptop
            .pairing
            .request_for_link(BOX, AuthMcpClientAccess::Auto, &phone.session_id)
            .await
            .unwrap(),
        unsupported(UnsupportedReason::Version)
    );
    assert!(served.bearers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_linked_environment_from_before_client_pairing_is_never_asked() {
    let served = ServedBox::new(with_capabilities(json!({}))).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(standard_client_scopes()).await;
    assert_eq!(
        laptop.request(&phone).await.unwrap(),
        unsupported(UnsupportedReason::Version)
    );
    assert!(served.bearers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_pairing_for_a_link_is_a_link_code_at_the_asked_access_and_nothing_else() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(owned(&["access:write"])).await;
    let result = laptop
        .pairing
        .request_for_link(BOX, AuthMcpClientAccess::Auto, &phone.session_id)
        .await
        .unwrap();
    let credential = issued(result).credential;
    let auth = &served.here.auth;
    // It opens no session, so it is not listed as a client's pairing link either.
    let session = auth
        .create_browser_session(credential.value(), json!({ "deviceType": "mobile" }), None)
        .await;
    assert!(session.is_err());
    assert!(served.links().await.is_empty());
    for (access, peer_link) in [
        (AuthMcpClientAccess::FullAccess, true),
        (AuthMcpClientAccess::Auto, false),
    ] {
        let refused = auth
            .consume_mcp_approval_code(credential.value(), access, peer_link)
            .await;
        assert!(refused.is_err());
    }
    let level = auth
        .consume_mcp_approval_code(credential.value(), AuthMcpClientAccess::Auto, true)
        .await;
    assert_eq!(level.unwrap(), AuthMcpClientAccess::Auto);
}

#[tokio::test]
async fn an_administrators_limits_hold_for_a_full_access_link() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let link_token = laptop.link_token().await;
    let request = json!({ "headers": { "authorization": format!("Bearer {link_token}") } });
    let caller = served
        .here
        .auth
        .authenticate_mcp_client(&request)
        .await
        .unwrap();
    let ask = PeerLinkClientPairingRequest {
        scopes: standard_client_scopes(),
        client_label: "Phone".to_owned(),
        link: None,
    };
    let reason = |error| match error {
        IssueClientPairingError::Refused(refused) => refused.reason,
        IssueClientPairingError::Internal(error) => panic!("{error:?}"),
    };
    let issuer = served.issuer.lock().unwrap().clone();

    let capped = PeerClientPairingIssuer {
        max_runtime_mode: Some(RuntimeMode::Auto),
        ..issuer.clone()
    };
    let error = capped.issue(&caller, &ask).await.unwrap_err();
    assert_eq!(
        reason(error),
        PeerClientPairingRefusedReason::NotAFullAccessLink
    );
    let uncapped = PeerClientPairingIssuer {
        max_runtime_mode: Some(RuntimeMode::FullAccess),
        ..issuer.clone()
    };
    uncapped.issue(&caller, &ask).await.unwrap();

    let nothing_held = PeerLinkClientPairingRequest {
        scopes: owned(&["relay:configure"]),
        ..ask.clone()
    };
    let error = issuer.issue(&caller, &nothing_held).await.unwrap_err();
    assert_eq!(reason(error), PeerClientPairingRefusedReason::NoScopes);

    let local_only = fixture(Options {
        policy: desktop_and_local_only(),
        ..Options::default()
    })
    .await;
    let managed = PeerClientPairingIssuer {
        auth: local_only.auth.clone(),
        ..issuer
    };
    for link in [
        None,
        Some(LinkPairing {
            access: AuthMcpClientAccess::Auto,
        }),
    ] {
        let ask = PeerLinkClientPairingRequest {
            link,
            ..ask.clone()
        };
        let error = managed.issue(&caller, &ask).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Example Corp's policy does not allow remote clients, so this server cannot create pairing links."
        );
        assert_eq!(reason(error), PeerClientPairingRefusedReason::Policy);
    }
}

#[tokio::test]
async fn a_long_client_label_is_cut_between_characters() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let issuer = served.issuer.lock().unwrap().clone();
    let caller = McpClientSession {
        session_id: "session".to_owned(),
        label: "Unprefixed".to_owned(),
        access: AuthMcpClientAccess::FullAccess,
        peer_link: true,
        link_expires_at_ms: None,
    };
    let ask = PeerLinkClientPairingRequest {
        scopes: standard_client_scopes(),
        client_label: "📱".repeat(81),
        link: None,
    };
    issuer.issue(&caller, &ask).await.unwrap();
    let expected = format!("{} · via Unprefixed", "📱".repeat(80));
    assert_eq!(served.links().await, [Some(expected)]);

    // A client without a name is called by its browser and system.
    for (client, label) in [
        (
            json!({ "deviceType": "mobile", "browser": "Safari", "os": "iOS" }),
            "Safari on iOS",
        ),
        (json!({ "deviceType": "mobile", "os": "iOS" }), "iOS"),
        (json!({ "deviceType": "mobile" }), "Ortres client"),
    ] {
        let session = laptop
            .here
            .auth
            .issue_mcp_client_session(IssueMcpClientSessionInput {
                label: String::new(),
                access: AuthMcpClientAccess::ReadOnly,
                peer_link: false,
                client,
                approved_at_revocation_count: None,
            })
            .await
            .unwrap();
        let named = laptop.pairing.client_label_of(&session.session_id).await;
        assert_eq!(named, label);
    }
    let unknown = laptop.pairing.client_label_of("unknown").await;
    assert_eq!(unknown, "Ortres client");
}

#[tokio::test]
async fn an_unknown_or_expired_link_is_never_asked() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let unlinked = Laptop::new(&served).await;
    let phone = unlinked.client(standard_client_scopes()).await;
    let error = unlinked.request(&phone).await.unwrap_err();
    assert_eq!(error.reason, PeerLinkErrorReason::UnknownLink);
    assert_eq!(
        error.message,
        "This environment is no longer linked to that one."
    );

    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(standard_client_scopes()).await;
    served
        .here
        .now_ms
        .fetch_add(30 * 24 * 60 * MINUTE, Ordering::SeqCst);
    let error = laptop.request(&phone).await.unwrap_err();
    assert_eq!(error.reason, PeerLinkErrorReason::Expired);
    assert_eq!(
        error.message,
        "The link to Box expired. Link it again with a new pairing code from Box."
    );
    assert!(served.bearers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_it_cannot_use_says_only_that_the_box_refused_or_was_not_reached() {
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(standard_client_scopes()).await;
    let tagged = |tag: &str| json!({ "_tag": tag, "message": "no" }).to_string();
    let forbidden = tagged("EnvironmentHttpForbiddenError");
    let at = "2026-01-01T00:03:00.000Z";
    for (status, body, reason) in [
        (200, "{}".to_owned(), UnsupportedReason::Refused),
        (
            200,
            json!({ "credential": " ", "expiresAt": at }).to_string(),
            UnsupportedReason::Refused,
        ),
        (
            200,
            json!({ "credential": "SECRETCODE22", "expiresAt": "soon" }).to_string(),
            UnsupportedReason::Refused,
        ),
        (
            401,
            tagged("EnvironmentHttpUnauthorizedError"),
            UnsupportedReason::Refused,
        ),
        (403, forbidden.clone(), UnsupportedReason::Refused),
        (
            500,
            tagged("EnvironmentHttpInternalServerError"),
            UnsupportedReason::Refused,
        ),
        // A proxy's answer, or another route's.
        (403, "<html>".to_owned(), UnsupportedReason::Unreachable),
        (401, forbidden, UnsupportedReason::Unreachable),
        (404, String::new(), UnsupportedReason::Unreachable),
        (302, String::new(), UnsupportedReason::Unreachable),
    ] {
        *served.instead.lock().unwrap() = Some((status, body.clone()));
        let result = laptop.request(&phone).await.unwrap();
        assert_eq!(result, unsupported(reason), "{status} {body}");
    }
}

#[tokio::test]
async fn a_box_that_never_answers_counts_as_unreachable() {
    struct Stalled(Network);
    impl PeerHttp for Stalled {
        fn execute(
            &self,
            request: PeerRequest,
        ) -> BoxFuture<'static, Result<PeerResponse, String>> {
            if request.url.ends_with(CLIENT_PAIRING_PATH) {
                futures::future::pending().boxed()
            } else {
                self.0.execute(request)
            }
        }
    }
    let served = ServedBox::new(pairs_clients_and_links()).await;
    let laptop = Laptop::linked(&served, "full-access").await;
    let phone = laptop.client(standard_client_scopes()).await;
    let (sleep, mut sleeps) = manual_sleep();
    let pairing = PeerClientPairing {
        http_client: Arc::new(Stalled(Network(Arc::clone(&served)))),
        sleep,
        ..laptop.pairing.clone()
    };
    let client = PairingClient {
        session_id: &phone.session_id,
        scopes: &phone.scopes,
    };
    let (result, ()) = tokio::join!(pairing.request(BOX, client), async {
        let (duration, wake) = sleeps.recv().await.unwrap();
        assert_eq!(duration, std::time::Duration::from_secs(10));
        wake.send(()).unwrap();
    });
    assert_eq!(result.unwrap(), unsupported(UnsupportedReason::Unreachable));
}
