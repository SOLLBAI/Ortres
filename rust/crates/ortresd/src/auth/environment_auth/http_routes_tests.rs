use std::net::Ipv4Addr;
use std::sync::Mutex;

use axum::http::Request;
use futures::{FutureExt as _, StreamExt as _};
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::*;
use crate::auth::environment_auth::renew_peer_link_session::EnvironmentAuthLayerConfig;
use crate::auth::environment_auth::tests::desktop_and_local_only;
use crate::auth::environment_auth::{AuthPairingCredentialResult, layer};
use crate::auth_dpop::testkit::{DpopKey, SignInput};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::connect_credentials::ConnectSources;
use crate::cloud::connect_owner::ConnectServer;
use crate::cloud::live_tunnel::TunnelFolders;
use crate::policy::managed_limits::PolicyDocument;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const LAN: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 23));
const HOST: &str = "box.example:3773";
const NOT_STORED: [Option<&str>; 2] = [Some("no-store"), Some("no-cache")];
const PLAIN: [Option<&str>; 2] = [None, None];

/// The key that rust/fixtures/golden/mcp_oauth/node.json signs client ids with.
const CLIENT_ID_KEY: [u8; 32] = [7; 32];

pub(crate) struct Server {
    pub(crate) routes: AuthRoutes,
    pub(crate) switches: Arc<Mutex<Switches>>,
    connection: Arc<Mutex<Connection>>,
    _home: tempfile::TempDir,
}

struct Got {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }

    fn cache(&self) -> [Option<&str>; 2] {
        [self.header("cache-control"), self.header("pragma")]
    }

    fn challenge(&self) -> Option<&str> {
        self.header("www-authenticate")
    }

    fn cookies(&self) -> Vec<&str> {
        let cookies = self.headers.get_all("set-cookie").iter();
        cookies.map(|value| value.to_str().unwrap()).collect()
    }

    /// Checks the status and the body without its trace id, and returns the reply for the headers.
    fn refused(self, status: u16, mut body: Value) -> Self {
        let trace_id = self.body["traceId"].as_str().unwrap();
        assert_eq!(trace_id.len(), 32);
        body["traceId"] = json!(trace_id);
        assert_eq!((self.status, &self.body), (status, &body));
        self
    }

    fn internal(self, reason: &str) -> Self {
        self.refused(
            500,
            json!({ "_tag": "EnvironmentInternalError", "code": "internal_error", "reason": reason }),
        )
    }

    fn auth_invalid(self, reason: &str) -> Self {
        self.refused(
            401,
            json!({ "_tag": "EnvironmentAuthInvalidError", "code": "auth_invalid", "reason": reason }),
        )
    }

    fn invalid_request(self, reason: &str) -> Self {
        self.refused(
            400,
            json!({
                "_tag": "EnvironmentRequestInvalidError",
                "code": "invalid_request",
                "reason": reason,
            }),
        )
    }
}

fn post(path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("host", HOST)
}

fn bearer(path: &str, token: &str) -> axum::http::request::Builder {
    post(path).header("authorization", format!("Bearer {token}"))
}

fn form(fields: &[(&str, &str)]) -> String {
    let fields = fields.iter();
    let pairs = fields.map(|(name, value)| format!("{name}={}", encode_uri_component(value)));
    pairs.collect::<Vec<_>>().join("&")
}

fn exchange_form(token: &str, token_type: &str, extra: &[(&str, &str)]) -> String {
    let mut fields = vec![
        ("grant_type", TOKEN_EXCHANGE_GRANT),
        ("subject_token", token),
        ("subject_token_type", token_type),
        ("requested_token_type", AUTH_ACCESS_TOKEN_TYPE),
    ];
    fields.extend_from_slice(extra);
    form(&fields)
}

fn token_request() -> axum::http::request::Builder {
    post("/oauth/token").header("content-type", FORM_TYPE)
}

fn proof(key: &DpopKey, path: &str, token: &str) -> String {
    key.sign(SignInput {
        method: "POST",
        url: &format!("http://{HOST}{path}"),
        token,
        iat: Timestamp::now().as_second(),
    })
}

async fn server_with(host: Option<&str>, policy: PolicyDocument) -> Server {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let connection = Arc::new(Mutex::new(connection));
    let config = EnvironmentAuthLayerConfig {
        mode: "web".to_owned(),
        host: host.map(str::to_owned),
        port: 3773,
        state_dir: "/tmp/auth-routes-test/userdata".to_owned(),
        environment_id: "test-environment".to_owned(),
        ..EnvironmentAuthLayerConfig::default()
    };
    let environment_id = config.environment_id.clone();
    let connect_id = environment_id.clone();
    let secrets = Arc::new(ServerSecretStore::in_memory());
    secrets
        .set("mcp-oauth-signing-key", &CLIENT_ID_KEY)
        .unwrap();
    let switches = Arc::<Mutex<Switches>>::default();
    let read = Arc::clone(&switches);
    let mcp = McpSignIn::open(
        &secrets,
        Arc::new(move || *read.lock().unwrap()),
        environment_id,
        "https://app.t3.codes".to_owned(),
        "https://nightly.app.example".to_owned(),
    )
    .unwrap();
    let auth = layer(
        Arc::clone(&connection),
        config,
        Arc::clone(&secrets),
        policy,
    )
    .await
    .unwrap();
    let sources = || ConnectSources {
        requires_approval: Arc::new(|| Some(false)),
        descriptor: Arc::new(|| async { Some(json!({})) }.boxed()),
        now: Arc::new(|| Timestamp::now().as_millisecond()),
    };
    let relay_credentials = ConnectCredentials::open(
        auth.clone(),
        Arc::clone(&secrets),
        connect_id.clone(),
        sources(),
    )
    .unwrap();
    let home = tempfile::tempdir().unwrap();
    let folder = |name: &str| home.path().join(name);
    let connect = ConnectOwner::open(
        &relay_credentials,
        &secrets,
        ConnectServer {
            folders: TunnelFolders {
                base_dir: folder("base"),
                state_dir: folder("state"),
                logs_dir: folder("logs"),
            },
            environment_id: connect_id,
            sources: sources(),
        },
    )
    .unwrap();
    Server {
        routes: AuthRoutes::new(
            auth,
            Arc::new(|| Some(RemoteTransportPolicy::Any)),
            mcp,
            relay_credentials,
            connect,
        ),
        switches,
        connection,
        _home: home,
    }
}

pub(crate) async fn server() -> Server {
    server_with(None, PolicyDocument::default()).await
}

impl Server {
    async fn send_from(&self, peer: IpAddr, request: Request<Body>) -> Got {
        let (parts, body) = request.into_parts();
        assert!(covers(parts.uri.path()));
        let response = self.routes.serve(parts, body, peer).await;
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        Got {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body: serde_json::from_slice(&body)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&body))),
        }
    }

    async fn send(&self, request: axum::http::request::Builder, body: impl Into<Body>) -> Got {
        self.send_from(LOOPBACK, request.body(body.into()).unwrap())
            .await
    }

    /// A plain pairing code, or the administrator's.
    async fn code(&self, scopes: Option<&[&str]>) -> AuthPairingCredentialResult {
        let Some(scopes) = scopes else {
            let issued = self.routes.auth.issue_startup_pairing_credential().await;
            return issued.unwrap();
        };
        let input = IssuePairingCredentialInput {
            scopes: Some(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
            ..IssuePairingCredentialInput::default()
        };
        let issued = self.routes.auth.issue_pairing_credential(input).await;
        issued.unwrap()
    }

    /// A bearer token with `scopes`, or with all of them.
    async fn token(&self, scopes: Option<&[&str]>) -> String {
        let code = self.code(scopes).await;
        let body = exchange_form(code.credential.value(), BOOTSTRAP_TOKEN_TYPE, &[]);
        let got = self.send(token_request(), body).await;
        assert_eq!(got.status, 200);
        got.body["access_token"].as_str().unwrap().to_owned()
    }

    async fn session_id(&self, token: &str) -> String {
        let request = json!({ "headers": { "authorization": format!("Bearer {token}") } });
        let session = self.routes.auth.authenticate_http_request(&request).await;
        session.unwrap().session_id
    }

    /// Makes every query of `table` fail, as a broken database does.
    fn break_table(&self, table: &str) {
        let connection = self.connection.lock().unwrap();
        let rename = format!("ALTER TABLE {table} RENAME TO {table}_gone");
        connection.execute_batch(&rename).unwrap();
    }
}

fn scope_error(scope: &str, permission: &str) -> Value {
    json!({
        "_tag": "EnvironmentScopeRequiredError",
        "code": "insufficient_scope",
        "requiredScope": scope,
        "requiredPermission": permission,
    })
}

#[test]
fn covers_every_spelling_that_node_could_route_here() {
    for path in [
        "/api/auth/session",
        "/api/auth",
        "/api/auth/anything",
        "/API/auth/session",
        "/api//auth/session/",
        "/%61pi/auth/session",
        "/api%2Fauth/session",
        "/x/../api/auth/session",
        "/x/%2e%2e/oauth/token",
        "/api\\auth\\session",
        "/oauth/token/",
        "/oauth/mcp/token",
        "/oauth/mcp",
        "/oauth%2Fmcp/revoke/",
        "/api/peer-link/client-pairing",
        "/api/t3-connect/health",
        "/api/t3-connect//mint-credential/",
        "/api/connect/link-state",
        "/api/%63onnect/unlink/",
        "/api/connect",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-authorization-server",
    ] {
        assert!(covers(path), "{path}");
    }
    for path in [
        "/",
        "/ws",
        "/api/authors",
        "/api/peer-link",
        "/api/links/thread/item",
        "/api/t3-connect",
        "/api/connection",
        "/oauth",
        "/oauth/mcpx",
        "/.well-known/oauth-authorization-server/mcp",
        "/.well-known/ortres/environment",
        "/%zz",
    ] {
        assert!(!covers(path), "{path}");
    }
}

#[tokio::test]
async fn refuses_a_covered_path_that_is_no_route() {
    let server = server().await;
    for (method, path) in [
        ("GET", "/oauth/token"),
        ("POST", "/api/auth/session"),
        ("POST", "/oauth/token/"),
        ("POST", "/%6fauth/token"),
        ("POST", "/api/auth/websocket-ticket/"),
        ("POST", "/api/auth/websocket-ticket/r%70c"),
        ("GET", "/api/auth/unknown"),
        ("POST", "/oauth/mcp/token/"),
        ("GET", "/oauth/mcp/register"),
        ("GET", "/api/peer-link/client-pairing"),
        ("GET", "/api/t3-connect/health"),
        ("POST", "/api/t3-connect/mint-credential/"),
        ("GET", "/api/connect/unlink"),
        ("POST", "/api/connect/link-state"),
        ("POST", "/api/connect/unlink/"),
    ] {
        let request = Request::builder().method(method).uri(path);
        let got = server.send(request.header("host", HOST), "").await;
        assert_eq!((got.status, got.body), (404, json!("")), "{method} {path}");
    }
}

/// The steps of rust/fixtures/golden/connect/node.json that no proof decides;
/// `cloud::connect_credentials::tests` repeats the others.
#[tokio::test]
async fn answers_the_relay_without_a_usable_proof_as_node_does() {
    let golden = include_str!("../../../../../fixtures/golden/connect/node.json");
    let golden: Value = serde_json::from_str(golden).unwrap();
    let server = server().await;
    let mut asked = 0;
    for step in golden["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        // The first step of all meets a server that is not linked, as this one is.
        if !name.starts_with("route.") && name != "health.no-public-key" {
            continue;
        }
        let content_type = match name {
            "route.form" => FORM_TYPE,
            _ => JSON_TYPE,
        };
        // The recording leaves out the oversized body.
        let sent = match step["sent"].as_str() {
            Some(sent) => sent.to_owned(),
            None => json!({ "proof": "a".repeat(1_100_000) }).to_string(),
        };
        let request = post(step["path"].as_str().unwrap()).header("content-type", content_type);
        let got = server.send(request, sent).await;
        let answer = step["answer"].as_str().unwrap();
        let answer = serde_json::from_str(answer).unwrap_or_else(|_| json!(answer));
        assert_eq!(json!(got.status), step["status"], "{name}");
        assert_eq!(got.body, answer, "{name}");
        assert_eq!((got.cache(), got.challenge()), (PLAIN, None), "{name}");
        asked += 1;
    }
    assert_eq!(asked, 6);
}

#[tokio::test]
async fn answers_the_clients_of_connect_as_node_does() {
    let golden = include_str!("../../../../../fixtures/golden/connect/node.json");
    let golden: Value = serde_json::from_str(golden).unwrap();
    let server = server().await;
    let connect = server.routes.connect();
    connect.start("http://127.0.0.1:3773".to_owned());
    for step in golden["clientSteps"].as_array().unwrap() {
        let scopes: Option<Vec<&str>> = step["scopes"]
            .as_array()
            .map(|scopes| scopes.iter().map(|scope| scope.as_str().unwrap()).collect());
        let (method, path) = (step["method"].as_str().unwrap(), &step["path"]);
        let mut request = Request::builder()
            .method(method)
            .uri(path.as_str().unwrap())
            .header("host", HOST)
            .header("content-type", JSON_TYPE);
        if let Some(scopes) = &scopes {
            let token = server.token(Some(scopes)).await;
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let got = server
            .send(request, step["sent"].as_str().unwrap().to_owned())
            .await;
        let name = format!("{scopes:?} {path} {}", step["sent"]);
        assert_eq!(json!(got.status), step["status"], "{name}");
        let cache = if step["noStore"] == true {
            NOT_STORED
        } else {
            PLAIN
        };
        assert_eq!((got.cache(), got.challenge()), (cache, None), "{name}");
        let mut body = got.body;
        if body.get("traceId").is_some() {
            body["traceId"] = json!("{{traceId}}");
        }
        // Null is an answer that differs in every run.
        if !step["answer"].is_null() {
            assert_eq!(body, step["answer"], "{name}");
        }
    }
    // Of the preferences above.
    assert_eq!(connect.catch_ups().next().await, Some(()));
    let mut steps = golden["steps"].as_array().unwrap().iter();
    let link = steps.find(|step| step["name"] == "link").unwrap();
    let token = server.token(Some(&["relay:configure"])).await;
    let request = bearer("/api/connect/relay-config", &token).header("content-type", JSON_TYPE);
    let linked = server.send(request, link["sent"].as_str().unwrap().to_owned());
    assert_eq!(linked.await.status, 200);
    // Nobody listened when the link was stored.
    assert_eq!(connect.catch_ups().next().await, Some(()));
    assert_eq!(connect.linked_hostname().await, None);

    connect.close(true).await;
    let token = server.token(Some(&["relay:read"])).await;
    let request = Request::builder()
        .uri("/api/connect/link-state")
        .header("host", HOST)
        .header("authorization", format!("Bearer {token}"));
    assert_eq!(server.send(request, "").await.status, 503);
}

#[tokio::test]
async fn refuses_requests_that_could_be_read_in_two_ways() {
    let server = server().await;
    let token = server.token(None).await;
    let twice = bearer("/api/auth/websocket-ticket", &token)
        .header("authorization", format!("Bearer {token}"));
    assert_eq!(server.send(twice, "").await.status, 400);
    let request = post("/api/auth/websocket-ticket")
        .header("cookie", "a=1")
        .header("cookie", "a=2");
    assert_eq!(server.send(request, "").await.status, 400);
}

#[tokio::test]
async fn answers_browsers_as_node_does_without_a_dev_url() {
    let server = server().await;
    let request = Request::builder().method("OPTIONS").uri("/oauth/token");
    let got = server.send(request, "").await;
    assert_eq!(got.status, 204);
    assert_eq!(got.header("access-control-allow-origin"), Some("*"));
    assert_eq!(
        got.header("access-control-allow-methods"),
        Some("GET, POST, OPTIONS")
    );
    assert_eq!(
        got.header("access-control-allow-headers"),
        Some("authorization,b3,traceparent,content-type,dpop,x-t3-orchestration-protocol")
    );
    assert_eq!(got.header("access-control-max-age"), Some("600"));
}

#[tokio::test]
async fn tells_a_client_whether_it_is_signed_in() {
    let server = server().await;
    let token = server.token(None).await;
    let get = || {
        Request::builder()
            .uri("/api/auth/session")
            .header("host", HOST)
    };

    let nobody = server.send(get(), "").await;
    assert_eq!(nobody.status, 200);
    assert_eq!(nobody.body["authenticated"], json!(false));
    assert_eq!(nobody.body.get("scopes"), None);
    assert_eq!(nobody.header("content-type"), Some("application/json"));
    assert_eq!(nobody.cache(), PLAIN);

    let signed_in = get().header("authorization", format!("Bearer {token}"));
    let signed_in = server.send(signed_in, "").await;
    assert_eq!(signed_in.body["authenticated"], json!(true));
    assert_eq!(
        signed_in.body["sessionMethod"],
        json!("bearer-access-token")
    );
    assert!(signed_in.cookies().is_empty());

    server.break_table("auth_sessions");
    let request = get().header("authorization", format!("Bearer {token}"));
    server.send(request, "").await.internal("internal_error");
}

#[tokio::test]
async fn signs_a_browser_in_with_a_cookie() {
    let server = server().await;
    let code = server.code(None).await;
    let path = "/api/auth/browser-session";
    // Text around a credential is trimmed.
    let body = json!({ "credential": format!(" {} ", code.credential.value()) }).to_string();
    let got = server.send(post(path), body.clone()).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body["sessionMethod"], json!("browser-session-cookie"));
    assert_eq!(got.cache(), NOT_STORED);
    let name = server.routes.auth.inner.sessions.cookie_name();
    let cookie = got.cookies()[0].to_owned();
    let (value, attributes) = cookie.split_once("; ").unwrap();
    assert!(value.starts_with(&format!("{name}=")));
    let expires_at: Timestamp = got.body["expiresAt"].as_str().unwrap().parse().unwrap();
    let expires = expires_at.strftime("%a, %d %b %Y %H:%M:%S GMT");
    assert_eq!(
        attributes,
        format!("Path=/; Expires={expires}; HttpOnly; SameSite=Lax")
    );

    // The cookie signs in, and the code is spent.
    let request = Request::builder().uri("/api/auth/session");
    let request = request.header("host", HOST).header("cookie", value);
    assert_eq!(
        server.send(request, "").await.body["authenticated"],
        json!(true)
    );
    let again = server.send(post(path), body).await;
    let again = again.auth_invalid("invalid_credential");
    assert_eq!((again.cache(), again.challenge()), (PLAIN, None));
    assert!(again.cookies().is_empty());

    server.break_table("auth_pairing_links");
    let body = json!({ "credential": "ABCDEFGHJKLM" }).to_string();
    let broken = server.send(post(path), body).await;
    broken.internal("browser_session_issuance_failed");
}

#[tokio::test]
async fn marks_the_cookie_secure_behind_a_tls_proxy() {
    let server = server().await;
    let code = server.code(None).await;
    let request = post("/api/auth/browser-session").header("x-forwarded-proto", "https");
    let body = json!({ "credential": code.credential.value() }).to_string();
    let got = server.send(request, body).await;
    assert!(got.cookies()[0].ends_with("; HttpOnly; Secure; SameSite=Lax"));
}

#[tokio::test]
async fn moves_an_old_cookie_to_the_name_of_this_server() {
    let server = server_with(Some("192.168.1.50"), PolicyDocument::default()).await;
    let code = server.code(None).await;
    let body = json!({ "credential": code.credential.value() }).to_string();
    let got = server.send(post("/api/auth/browser-session"), body).await;
    let sessions = &server.routes.auth.inner.sessions;
    let cookie = got.cookies()[0].split(';').next().unwrap().to_owned();
    let old = cookie.replacen(
        sessions.cookie_name(),
        sessions.legacy_cookie_name().unwrap(),
        1,
    );
    let request = Request::builder().uri("/api/auth/session");
    let request = request.header("host", HOST).header("cookie", old);
    let moved = server.send(request, "").await;
    assert!(moved.cookies()[0].starts_with(&cookie));
    assert_eq!(moved.cache(), NOT_STORED);
}

#[tokio::test]
async fn refuses_payloads_as_effect_does() {
    let server = server().await;
    let path = "/api/auth/browser-session";
    for body in [
        "",
        "{",
        "[]",
        "{}",
        r#"{"credential":" "}"#,
        r#"{"credential":1}"#,
    ] {
        let got = server.send(post(path), body).await;
        assert_eq!((got.status, got.body), (400, json!("")), "{body}");
    }
    let text = post(path).header("content-type", "Text/Plain; charset=utf-8");
    let got = server.send(text, "{}").await;
    assert_eq!(got.status, 415);
    assert_eq!(got.body, json!("Unsupported content-type: text/plain"));
    let large = "x".repeat(MAX_BODY_BYTES + 1);
    assert_eq!(server.send(post(path), large).await.status, 413);
}

#[tokio::test]
async fn exchanges_a_pairing_code_for_a_token() {
    let server = server().await;
    let code = server.code(Some(&["orchestration:read"])).await;
    let body = exchange_form(
        code.credential.value(),
        BOOTSTRAP_TOKEN_TYPE,
        &[
            ("scope", "orchestration:read access:write review:write"),
            ("client_label", "My phone"),
            ("client_device_type", "mobile"),
        ],
    );
    let got = server.send(token_request(), body.clone()).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body["token_type"], json!("Bearer"));
    assert_eq!(got.body["scope"], json!("orchestration:read"));
    assert_eq!((got.cache(), got.challenge()), (NOT_STORED, None));

    let again = server.send(token_request(), body).await;
    let again = again.auth_invalid("invalid_credential");
    assert_eq!((again.cache(), again.challenge()), (NOT_STORED, None));

    let code = server.code(Some(&["orchestration:read"])).await;
    let not_granted = exchange_form(
        code.credential.value(),
        BOOTSTRAP_TOKEN_TYPE,
        &[("scope", "access:write")],
    );
    let got = server.send(token_request(), not_granted).await;
    assert_eq!(got.invalid_request("scope_not_granted").cache(), NOT_STORED);
}

#[tokio::test]
async fn refuses_a_malformed_token_exchange_before_it_reads_the_credential() {
    let server = server().await;
    let code = server.code(None).await;
    let code = code.credential.value();
    for scope in ["review:write", "unknown", "access:write  access:read"] {
        let body = exchange_form(code, BOOTSTRAP_TOKEN_TYPE, &[("scope", scope)]);
        let got = server.send(token_request(), body).await;
        assert_eq!(got.invalid_request("invalid_scope").cache(), PLAIN);
    }
    for body in [
        String::new(),
        form(&[("subject_token", code)]),
        exchange_form(code, "urn:other", &[]),
        exchange_form(code, BOOTSTRAP_TOKEN_TYPE, &[("subject_token", code)]),
        exchange_form(code, BOOTSTRAP_TOKEN_TYPE, &[("client_device_type", "tv")]),
        exchange_form(code, BOOTSTRAP_TOKEN_TYPE, &[("client_label", " ")]),
    ] {
        let got = server.send(token_request(), body).await;
        assert_eq!((got.status, got.body), (400, json!("")));
    }
    let json = post("/oauth/token").header("content-type", JSON_TYPE);
    assert_eq!(server.send(json, "{}").await.status, 415);
    // None of them spent the code.
    let body = exchange_form(code, BOOTSTRAP_TOKEN_TYPE, &[]);
    assert_eq!(server.send(token_request(), body).await.status, 200);
}

#[tokio::test]
async fn renews_a_token_once_for_each_proof() {
    let server = server().await;
    let key = DpopKey::make();
    let code = server.code(Some(&["orchestration:read"])).await;
    let body = exchange_form(code.credential.value(), BOOTSTRAP_TOKEN_TYPE, &[]);
    let request = token_request().header("dpop", proof(&key, "/oauth/token", ""));
    let bound = server.send(request, body).await;
    assert_eq!(bound.body["token_type"], json!("DPoP"));
    let token = bound.body["access_token"].as_str().unwrap();

    let renewal = exchange_form(token, AUTH_ACCESS_TOKEN_TYPE, &[]);
    let one = proof(&key, "/oauth/token", token);
    let request = || token_request().header("dpop", one.clone());
    let renewed = server.send(request(), renewal.clone()).await;
    assert_eq!((renewed.status, renewed.cache()), (200, NOT_STORED));
    let replayed = server.send(request(), renewal.clone()).await;
    assert_eq!(replayed.status, 401);
    assert_eq!(replayed.body["dpopFailureReason"], json!("replay"));
    assert_eq!((replayed.cache(), replayed.challenge()), (NOT_STORED, None));

    let unproved = server.send(token_request(), renewal.clone()).await;
    let unproved = unproved.auth_invalid("invalid_credential");
    assert_eq!(
        (unproved.cache(), unproved.challenge()),
        (NOT_STORED, Some("DPoP"))
    );

    let elsewhere = token_request().header("dpop", proof(&key, "/other", token));
    let elsewhere = server.send(elsewhere, renewal).await;
    assert_eq!(elsewhere.status, 401);
    assert_eq!(
        elsewhere.body["dpopFailureReason"],
        json!("request_mismatch")
    );
    assert_eq!(
        (elsewhere.cache(), elsewhere.challenge()),
        (PLAIN, Some("DPoP"))
    );

    let scoped = exchange_form(token, AUTH_ACCESS_TOKEN_TYPE, &[("scope", "access:read")]);
    let request = token_request().header("dpop", proof(&key, "/oauth/token", token));
    let scoped = server.send(request, scoped).await;
    assert_eq!(scoped.invalid_request("invalid_scope").cache(), NOT_STORED);
}

#[tokio::test]
async fn makes_a_connect_device_wait_for_its_approval() {
    let server = server().await;
    let key = DpopKey::make();
    let auth = &server.routes.auth;
    let waiting = auth
        .issue_connect_credential(&key.thumbprint, true)
        .await
        .unwrap();
    let body = exchange_form(waiting.credential.value(), BOOTSTRAP_TOKEN_TYPE, &[]);
    let request = || token_request().header("dpop", proof(&key, "/oauth/token", ""));
    let got = server.send(request(), body.clone()).await;
    let pending = json!({
        "_tag": "EnvironmentConnectApprovalPendingError",
        "code": "connect_approval_pending",
    });
    assert_eq!(got.refused(403, pending).cache(), NOT_STORED);

    let links = auth.list_pairing_links(None).await.unwrap();
    let id = links[0].listed.id.clone();
    let admin = server.token(None).await;
    let approve = bearer("/api/auth/connect-devices/approve", &admin);
    let approval = json!({ "pairingLinkId": id }).to_string();
    let approved = server.send(approve, approval).await;
    assert_eq!(
        (approved.status, approved.body),
        (200, json!({ "approved": true }))
    );
    assert_eq!(server.send(request(), body).await.status, 200);

    let path = "/api/auth/connect-devices/revoke";
    let revocation = json!({ "proofKeyThumbprint": key.thumbprint }).to_string();
    for revoked in [true, false] {
        let got = server.send(bearer(path, &admin), revocation.clone()).await;
        assert_eq!((got.status, got.body), (200, json!({ "revoked": revoked })));
    }
}

#[tokio::test]
async fn gives_a_signed_in_client_socket_tickets() {
    let server = server().await;
    let token = server.token(Some(&["orchestration:read"])).await;
    for path in ["", "/rpc", "/media"] {
        let path = format!("{TICKET_PATH}{path}");
        let got = server.send(bearer(&path, &token), "").await;
        assert_eq!(got.status, 200);
        assert!(got.body["ticket"].is_string() && got.body["expiresAt"].is_string());
        assert_eq!(got.cache(), NOT_STORED);
    }
    let other = format!("{TICKET_PATH}/other");
    let got = server.send(bearer(&other, &token), "").await;
    assert_eq!((got.status, got.cache()), (400, PLAIN));
    // Who asks is checked before what is asked for.
    let got = server.send(post(&other), "").await;
    got.auth_invalid("missing_credential");
}

const SCOPED: [(&str, &str); 6] = [
    ("/api/auth/pairing-token", "{}"),
    ("/api/auth/pairing-links/revoke", r#"{"id":"x"}"#),
    ("/api/auth/clients/revoke", r#"{"sessionId":"x"}"#),
    ("/api/auth/clients/revoke-others", ""),
    (
        "/api/auth/connect-devices/approve",
        r#"{"pairingLinkId":"x"}"#,
    ),
    (
        "/api/auth/connect-devices/revoke",
        r#"{"proofKeyThumbprint":"x"}"#,
    ),
];

#[tokio::test]
async fn needs_a_session_with_the_access_scope_to_manage_access() {
    let server = server().await;
    let token = server.token(Some(&["access:read"])).await;
    for (path, body) in SCOPED {
        let missing = server.send(post(path), body).await;
        let missing = missing.auth_invalid("missing_credential");
        assert_eq!((missing.cache(), missing.challenge()), (PLAIN, None));

        let wrong = server.send(bearer(path, "wrong"), body).await;
        assert_eq!(wrong.auth_invalid("invalid_credential").challenge(), None);

        let dpop = post(path).header("authorization", "dpop wrong");
        let dpop = server.send(dpop, body).await;
        assert_eq!((dpop.status, dpop.challenge()), (401, Some("DPoP")));

        let scoped = server.send(bearer(path, &token), body).await;
        scoped.refused(403, scope_error("access:write", "access:write"));
        // The payload is read before the scope is checked.
        if !body.is_empty() {
            let undecodable = server.send(bearer(path, &token), "").await;
            assert_eq!((undecodable.status, undecodable.body), (400, json!("")));
        }
    }
}

#[tokio::test]
async fn reports_a_broken_store_by_the_reason_of_each_route() {
    let server = server().await;
    let token = server.token(None).await;
    server.break_table("auth_pairing_links");
    server.break_table("auth_connect_devices");
    for ((path, body), reason) in SCOPED.into_iter().zip([
        Some("pairing_credential_issuance_failed"),
        Some("pairing_link_revoke_failed"),
        None,
        Some("client_session_revoke_failed"),
        Some("connect_device_approve_failed"),
        Some("connect_device_revoke_failed"),
    ]) {
        if let Some(reason) = reason {
            let got = server.send(bearer(path, &token), body).await;
            got.internal(reason);
        }
    }
    server.break_table("auth_sessions");
    let got = server.send(bearer(SCOPED[2].0, &token), SCOPED[2].1).await;
    got.internal("internal_error");
}

#[tokio::test]
async fn hands_out_only_pairing_codes_the_caller_could_use() {
    let server = server().await;
    let path = "/api/auth/pairing-token";
    let admin = server.token(None).await;
    let ask = async |token: &str, body: Value| {
        let body = body.to_string();
        server.send(bearer(path, token), body).await
    };
    let plain = ask(&admin, json!({ "label": " Phone " })).await;
    assert_eq!(plain.status, 200);
    assert_eq!(plain.body["label"], json!("Phone"));
    assert!(plain.body["credential"].is_string());
    let peer = json!({ "access": "read-only", "purpose": "peer-link" });
    let peer = ask(&admin, peer).await;
    assert_eq!(peer.body["purpose"], json!("peer-link"));
    assert_eq!(peer.body["access"], json!("read-only"));

    for scopes in [json!([]), json!(["access:read", "access:read"])] {
        let got = ask(&admin, json!({ "scopes": scopes })).await;
        got.invalid_request("invalid_scope");
    }
    for body in [
        json!({ "scopes": ["review:write"] }),
        json!({ "scopes": null }),
        json!({ "purpose": "peer-link" }),
        json!({ "purpose": null }),
        json!({ "access": "root" }),
        json!({ "label": "" }),
    ] {
        assert_eq!(ask(&admin, body).await.status, 400);
    }

    let limited = server.token(Some(&["access:write"])).await;
    for (body, scope, permission) in [
        (
            json!({ "scopes": ["access:write", "filesystem:read"] }),
            "orchestration:read",
            "filesystem:read",
        ),
        (
            json!({ "scopes": ["relay:configure"] }),
            "relay:write",
            "relay:configure",
        ),
        (
            json!({ "access": "read-only" }),
            "orchestration:read",
            "orchestration:read",
        ),
    ] {
        let got = ask(&limited, body).await;
        got.refused(403, scope_error(scope, permission));
    }
}

#[tokio::test]
async fn tells_what_the_managed_policy_refuses() {
    let server = server_with(None, desktop_and_local_only()).await;
    let token = server.token(None).await;
    let got = server
        .send(bearer("/api/auth/pairing-token", &token), "{}")
        .await;
    assert_eq!(got.status, 403);
    assert_eq!(got.body["_tag"], json!("EnvironmentHttpForbiddenError"));
    let message = got.body["message"].as_str().unwrap();
    assert!(message.starts_with("Example Corp's policy does not allow"));
    assert_eq!(got.body.get("traceId"), None);
}

#[tokio::test]
async fn revokes_links_and_sessions_but_never_the_callers_own() {
    let server = server().await;
    let admin = server.token(None).await;
    let link = server.code(Some(&["access:read"])).await;
    let body = json!({ "id": link.id }).to_string();
    for revoked in [true, false] {
        let request = bearer("/api/auth/pairing-links/revoke", &admin);
        let got = server.send(request, body.clone()).await;
        assert_eq!((got.status, got.body), (200, json!({ "revoked": revoked })));
    }

    let revoke = async |token: &str| {
        let body = json!({ "sessionId": server.session_id(token).await }).to_string();
        let request = bearer("/api/auth/clients/revoke", &admin);
        server.send(request, body).await
    };
    let other = server.token(Some(&["access:read"])).await;
    assert_eq!(revoke(&other).await.body, json!({ "revoked": true }));
    let own = json!({
        "_tag": "EnvironmentOperationForbiddenError",
        "code": "operation_forbidden",
        "reason": "current_session_revoke_not_allowed",
    });
    revoke(&admin).await.refused(403, own);

    for _ in 0..2 {
        server.token(Some(&["access:read"])).await;
    }
    let request = bearer("/api/auth/clients/revoke-others", &admin);
    let got = server.send(request, "").await;
    assert_eq!((got.status, got.body), (200, json!({ "revokedCount": 2 })));
    let gone = server.send(bearer(TICKET_PATH, &other), "").await;
    gone.auth_invalid("invalid_credential");
}

#[tokio::test]
async fn keeps_other_transports_out_when_the_host_asks_for_it() {
    let mut server = server().await;
    let token = server.token(None).await;
    let ticket = || bearer(TICKET_PATH, &token).body(Body::empty()).unwrap();
    assert_eq!(server.send_from(LAN, ticket()).await.status, 200);

    server.routes.transport_policy = Arc::new(|| Some(RemoteTransportPolicy::PrivateE2eeOnly));
    let refused = server.send_from(LAN, ticket()).await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.body["code"], json!("REMOTE_TRANSPORT_NOT_ALLOWED"));
    assert_eq!(server.send_from(LOOPBACK, ticket()).await.status, 200);

    // A setting that cannot be read never lets another transport in.
    server.routes.transport_policy = Arc::new(|| None);
    assert_eq!(server.send_from(LAN, ticket()).await.status, 503);
    assert_eq!(server.send_from(LOOPBACK, ticket()).await.status, 200);
}

#[test]
fn reads_the_transport_policy_from_the_settings_file() {
    use RemoteTransportPolicy::{Any, PrivateE2eeOnly};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let policy = transport_policy_in(path.clone());
    assert_eq!(policy(), Some(Any));
    for (text, expected) in [
        ("{}", Some(Any)),
        (
            r#"{"remoteTransportPolicy":"private-e2ee-only"}"#,
            Some(PrivateE2eeOnly),
        ),
        (r#"{"remoteTransportPolicy":"other"}"#, None),
        ("// comment\n{}", None),
        ("", None),
    ] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(policy(), expected, "{text}");
    }
}

#[test]
fn reads_what_is_switched_on_from_the_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let switches = switches_in(path.clone());
    let read = || (switches().linked_environments, switches().workflows);
    assert_eq!(read(), (false, false));
    for (text, expected) in [
        (r#"{"linkedEnvironmentsEnabled":true}"#, (true, false)),
        (r#"{"workflowsEnabled":true}"#, (false, true)),
        (r#"{"linkedEnvironmentsEnabled":"true"}"#, (false, false)),
        ("// comment\n{\"workflowsEnabled\":true}", (false, false)),
    ] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(read(), expected, "{text}");
    }
}

#[test]
fn writes_an_expired_cookie_as_effect_does() {
    let cookie = expired_cookie("t3_session", true).unwrap();
    assert_eq!(
        cookie.to_str().unwrap(),
        "t3_session=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; Secure; SameSite=Lax"
    );
    assert_eq!(encode_uri_component("a b.é/"), "a%20b.%C3%A9%2F");
}
