//! Against what Node answered (rust/fixtures/golden/mcp_oauth/node.json), one step after another.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;

use axum::body::to_bytes;
use axum::http::request::Parts;
use axum::http::{Request, Response};
use jiff::Timestamp;
use pretty_assertions::assert_eq;

use super::super::tests::{Server, server};
use super::super::{covers, decode_pairing_input};
use super::*;
use crate::auth::environment_auth::{IssueBearerSessionInput, IssueMcpClientSessionInput};
use crate::auth::owner::Answering;
use crate::auth_dpop::testkit::{DpopKey, SignInput};
use crate::mcp::caller::{Caller, identify};

const PEER: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const HOST: &str = "box.example.ts.net";
const REDIRECT: &str = "http://localhost:4100/callback";
const VERIFIER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-verifier-for-tests";
const CHALLENGE: &str = "DeB41nTVkPwpbbYecrnqtVq7VXLezustdHAK4SWt13c";
const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");
const JSON: (&str, &str) = ("content-type", "application/json");

#[derive(Debug, PartialEq)]
struct Answered {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Answered {
    async fn read(response: Response<Body>) -> Self {
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        let headers = parts.headers.iter();
        Self {
            status: parts.status.as_u16(),
            headers: headers
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
                .collect(),
            body: String::from_utf8(body.to_vec()).unwrap(),
        }
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    /// A string of the body, or a parameter of where the client is sent.
    fn value(&self, place: &str) -> String {
        if place.starts_with('/') {
            return self
                .json()
                .pointer(place)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned();
        }
        let url = match self.headers.get("location") {
            Some(location) => location.clone(),
            None => self.value("/redirectTo"),
        };
        let url = Url::parse(&url).unwrap();
        let found = url.query_pairs().find(|(name, _)| name == place);
        found.unwrap().1.into_owned()
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (Parts, Body) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = Body::from(body.to_owned());
    request.body(body).unwrap().into_parts()
}

async fn send(routes: &AuthRoutes, (parts, body): (Parts, Body)) -> Answered {
    assert!(covers(parts.uri.path()), "{}", parts.uri.path());
    Answered::read(routes.serve(parts, body, PEER).await).await
}

async fn post(routes: &AuthRoutes, path: &str, kind: (&str, &str), body: &str) -> Answered {
    let headers = [("host", HOST), ("x-forwarded-proto", "https"), kind];
    send(routes, request("POST", path, &headers, body)).await
}

struct Replay {
    routes: Arc<AuthRoutes>,
    switches: Arc<Mutex<Switches>>,
    /// What the recording calls the values that differ in every run.
    names: HashMap<String, String>,
}

impl Replay {
    fn fill(&self, text: &str) -> String {
        self.names
            .iter()
            .fold(text.to_owned(), |text, (name, value)| {
                text.replace(&format!("{{{{{name}}}}}"), value)
            })
    }

    fn name(&mut self, name: &str, value: String) {
        self.names.insert(name.to_owned(), value);
    }

    async fn step(&mut self, step: &Value) {
        let auth = self.routes.auth.clone();
        if let Some(name) = step["code"].as_str() {
            let input = decode_pairing_input(step["input"].as_object().unwrap());
            let input = input.unwrap_or_else(|_| panic!("{name}"));
            let issued = auth.issue_pairing_credential(input).await.unwrap();
            self.name(name, issued.credential.value().to_owned());
        } else if let Some(name) = step["session"].as_str() {
            let input = IssueBearerSessionInput {
                scopes: serde_json::from_value(step["scopes"].clone()).unwrap(),
                ..IssueBearerSessionInput::default()
            };
            let issued = auth.issue_session(input).await.unwrap();
            self.name(name, issued.token.value().to_owned());
            self.name(&format!("{name}Id"), issued.session_id);
        } else if let Some(name) = step["client"].as_str() {
            let input = &step["input"];
            let input = IssueMcpClientSessionInput {
                label: input["label"].as_str().unwrap().to_owned(),
                access: serde_json::from_value(input["access"].clone()).unwrap(),
                peer_link: input["peerLink"].as_bool().unwrap(),
                client: json!({ "deviceType": "bot" }),
                approved_at_revocation_count: None,
            };
            let issued = auth.issue_mcp_client_session(input).await.unwrap();
            self.name(name, issued.token.value().to_owned());
            self.name(&format!("{name}Id"), issued.session_id);
        } else if let Some(name) = step["revokeOthersThan"].as_str() {
            let session = &self.names[&format!("{name}Id")];
            auth.revoke_other_client_sessions(session).await.unwrap();
        } else if let Some(changed) = step["settings"].as_object() {
            *self.switches.lock().unwrap() = Switches {
                linked_environments: changed["linkedEnvironmentsEnabled"] == json!(true),
                workflows: changed["workflowsEnabled"] == json!(true),
            };
        } else {
            self.sent(step).await;
        }
    }

    async fn sent(&mut self, step: &Value) {
        let name = step["step"].as_str().unwrap();
        let sent = &step["send"];
        let text = |value: &Value| self.fill(value.as_str().unwrap());
        let method = text(&sent["method"]);
        let headers = sent["headers"].as_object().unwrap().iter();
        let headers: Vec<(&str, String)> = headers
            .map(|(name, value)| (name.as_str(), text(value)))
            .collect();
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let path = text(&sent["path"]);
        let sent = request(&method, &path, &headers, &text(&sent["body"]));
        let mut got = if path == "/mcp" {
            // `/mcp` itself refuses a browser, before it asks whose the request is.
            if sent.0.headers.contains_key("origin") {
                return;
            }
            match self.called(step, &sent.0).await {
                Some(refusal) => refusal,
                None => return,
            }
        } else {
            send(&self.routes, sent).await
        };
        if method == "HEAD" {
            got.body.clear();
        }
        for (name, place) in step["keep"].as_object().unwrap() {
            let value = got.value(place.as_str().unwrap());
            self.name(name, value);
        }
        let headers = step["headers"].as_object().unwrap().iter();
        let expected = Answered {
            status: u16::try_from(step["status"].as_u64().unwrap()).unwrap(),
            headers: headers
                .map(|(name, value)| (name.clone(), self.fill(value.as_str().unwrap())))
                .collect(),
            body: self.fill(step["body"].as_str().unwrap()),
        };
        assert_eq!(got, expected, "{name}");
    }

    /// The refusal of a request to `/mcp`. Checks whom any other one is from.
    async fn called(&self, step: &Value, parts: &Parts) -> Option<Answered> {
        let name = step["step"].as_str().unwrap();
        let sign_in = Answering::Ortresd(Arc::clone(&self.routes));
        let caller = match identify(&sign_in, PEER, parts).await {
            Err(refusal) => {
                let mut refusal = Answered::read(*refusal).await;
                // Compression is a layer that the recording is without.
                let vary = refusal.headers.remove("vary");
                assert_eq!(vary.as_deref(), Some("Accept-Encoding"));
                return Some(refusal);
            }
            Ok(caller) => caller,
        };
        let Caller::Known(mut scope) = caller else {
            // Only Node knows the credential of a thread, which has no dot.
            assert_eq!(name, "mcp.provider");
            return None;
        };
        assert_eq!(step["status"], json!(200), "{name}");
        assert!(scope.issued_at > 0.0);
        scope.issued_at = 0.0;
        let client = scope.client.as_mut().unwrap();
        if let Some(expires_at) = &mut client.link_expires_at {
            assert!(*expires_at > Timestamp::now().as_millisecond());
            *expires_at = 0;
        }
        let expected = self.fill(&step["caller"].to_string());
        let expected: McpInvocationScope = serde_json::from_str(&expected).unwrap();
        assert_eq!(*scope, expected, "{name}");
        None
    }
}

#[tokio::test]
async fn answers_every_recorded_request_as_node_did() {
    let steps = include_str!("../../../../../../fixtures/golden/mcp_oauth/node.json");
    let steps: Vec<Value> = serde_json::from_str(steps).unwrap();
    let Server {
        routes, switches, ..
    } = server().await;
    *switches.lock().unwrap() = Switches {
        linked_environments: true,
        workflows: true,
    };
    let mut replay = Replay {
        routes: Arc::new(routes),
        switches,
        names: HashMap::from([("environment".to_owned(), "test-environment".to_owned())]),
    };
    for step in &steps {
        replay.step(step).await;
    }
}

async fn client_id(routes: &AuthRoutes, metadata: Value) -> String {
    let body = metadata.to_string();
    let registered = post(routes, "/oauth/mcp/register", JSON, &body).await;
    assert_eq!(registered.status, 201);
    registered.value("/client_id")
}

fn asked(client_id: &str) -> Value {
    json!({
        "response_type": "code",
        "client_id": client_id,
        "redirect_uri": REDIRECT,
        "code_challenge": CHALLENGE,
        "code_challenge_method": "S256",
    })
}

fn authorize(client_id: &str) -> (Parts, Body) {
    let query = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT),
        ("code_challenge", CHALLENGE),
        ("code_challenge_method", "S256"),
    ];
    let mut url = Url::parse("http://localhost/oauth/mcp/authorize").unwrap();
    url.query_pairs_mut().extend_pairs(query);
    let path = format!("{}?{}", url.path(), url.query().unwrap());
    request("GET", &path, &[("host", HOST)], "")
}

#[tokio::test]
async fn a_code_is_good_for_a_minute() {
    let routes = server().await.routes;
    let client_id = client_id(&routes, json!({ "redirect_uris": [REDIRECT] })).await;
    let mut code = Map::new();
    code.insert("access".to_owned(), json!("read-only"));
    let code = decode_pairing_input(&code).unwrap_or_else(|_| panic!("an access level"));
    let code = routes.auth.issue_pairing_credential(code).await.unwrap();
    let decision = json!({
        "authorization": asked(&client_id),
        "decision": {
            "_tag": "pairing-code",
            "access": "read-only",
            "code": code.credential.value(),
        },
    });
    let approved = post(&routes, "/oauth/mcp/decision", JSON, &decision.to_string()).await;
    let code = approved.value("code");
    routes.mcp.oauth.expire_codes();
    let form = format!(
        "grant_type=authorization_code&redirect_uri={REDIRECT}&client_id={client_id}&code_verifier={VERIFIER}&code={code}"
    );
    let late = post(&routes, "/oauth/mcp/token", FORM, &form).await;
    assert_eq!(late.status, 400);
    assert_eq!(late.json()["error"], json!("invalid_grant"));
}

#[tokio::test]
async fn refuses_a_body_over_the_limit() {
    let routes = server().await.routes;
    let body = format!("\"{}\"", "a".repeat(1024 * 1024));
    for (path, kind) in [
        ("/oauth/mcp/register", JSON),
        ("/oauth/mcp/approval", JSON),
        ("/oauth/mcp/token", FORM),
    ] {
        let refused = post(&routes, path, kind, &body).await;
        assert_eq!((refused.status, refused.body.as_str()), (413, ""), "{path}");
    }
}

/// The hosted app gets a new token for each call, all bound to one key.
#[tokio::test]
async fn an_approval_belongs_to_the_key_of_a_browser() {
    let routes = server().await.routes;
    let client_id = client_id(&routes, json!({ "redirect_uris": [REDIRECT] })).await;
    let ask = async |key: &DpopKey, path: &str, body: Value| {
        let code = routes
            .auth
            .issue_startup_pairing_credential()
            .await
            .unwrap();
        let proof = |path: &str, token: &str| {
            key.sign(SignInput {
                method: "POST",
                url: &format!("https://{HOST}{path}"),
                token,
                iat: Timestamp::now().as_second(),
            })
        };
        let form = format!(
            "grant_type=urn:ietf:params:oauth:grant-type:token-exchange&subject_token={}&subject_token_type=urn:t3:params:oauth:token-type:environment-bootstrap&requested_token_type=urn:ietf:params:oauth:token-type:access_token",
            code.credential.value()
        );
        let reached = [("host", HOST), ("x-forwarded-proto", "https")];
        let proved = proof("/oauth/token", "");
        let headers = [&reached[..], &[FORM, ("dpop", proved.as_str())]].concat();
        let exchanged = send(&routes, request("POST", "/oauth/token", &headers, &form)).await;
        let token = exchanged.value("/access_token");
        let proved = proof(path, &token);
        let authorization = format!("DPoP {token}");
        let more = [
            JSON,
            ("authorization", authorization.as_str()),
            ("dpop", proved.as_str()),
        ];
        let headers = [&reached[..], &more].concat();
        send(&routes, request("POST", path, &headers, &body.to_string())).await
    };
    let (key, other) = (DpopKey::make(), DpopKey::make());
    let details = ask(&key, "/oauth/mcp/approval", asked(&client_id)).await;
    let decision = json!({
        "authorization": asked(&client_id),
        "decision": {
            "_tag": "browser-session",
            "access": "read-only",
            "csrfToken": details.value("/csrfToken"),
        },
    });
    let refused = ask(&other, "/oauth/mcp/decision", decision.clone()).await;
    assert_eq!(refused.status, 400);
    let approved = ask(&key, "/oauth/mcp/decision", decision).await;
    assert_eq!(approved.status, 200);
    assert!(!approved.value("code").is_empty());
}

#[test]
fn only_the_tunnel_of_the_link_leads_to_the_hosted_approval() {
    let app = "https://nightly.app.example";
    let issuer = "https://abc.tunnel.example";
    let url =
        |hostname: &str, query: &str| hosted_approval_url(app, "env 1", issuer, hostname, query);
    assert_eq!(url("other.tunnel.example", "client_id=a"), None);
    // What Node's `URL` and `URLSearchParams` make of the same.
    assert_eq!(
        url("abc.tunnel.example", "client_id=a.b&state=x%20y~*").unwrap(),
        "https://nightly.app.example/approve-agent?client_id=a.b&state=x+y%7E*&environment=env+1"
    );
    assert_eq!(
        url(
            "abc.tunnel.example",
            "environment=evil&client_id=a&environment=worse"
        )
        .unwrap(),
        "https://nightly.app.example/approve-agent?environment=env+1&client_id=a"
    );
}

#[tokio::test]
async fn a_linked_server_without_a_tunnel_keeps_its_own_approval_page() {
    let Server { routes, .. } = &server().await;
    let app = client_id(routes, json!({ "redirect_uris": [REDIRECT] })).await;
    let secrets = &routes.auth.inner.secrets;
    secrets.set("cloud-linked-user-id", b"user").unwrap();
    secrets.set("cloud-endpoint-runtime-config", b"{}").unwrap();
    let answered = send(routes, authorize(&app)).await;
    assert_eq!(answered.status, 302);
    let location = &answered.headers["location"];
    assert!(location.starts_with("/connect-agent?"), "{location}");
}

#[tokio::test]
async fn takes_no_client_on_mcp_while_nobody_owns_sign_in() {
    let refused = async |sign_in: &Answering, headers: &[(&str, &str)]| {
        let (parts, _) = request("POST", "/mcp", headers, "");
        match identify(sign_in, PEER, &parts).await {
            Err(refusal) => Some(refusal.status().as_u16()),
            Ok(Caller::Asked(_)) => None,
            Ok(Caller::Known(_)) => panic!("nobody signed in"),
        }
    };
    let host = ("host", HOST);
    let session = ("authorization", "Bearer a.b");
    let thread = ("authorization", "Bearer thread");
    let nobody = Answering::Nobody;
    assert_eq!(refused(&nobody, &[host]).await, Some(503));
    assert_eq!(refused(&nobody, &[host, session]).await, Some(503));
    assert_eq!(refused(&nobody, &[host, thread]).await, None);
    assert_eq!(refused(&nobody, &[host, thread, session]).await, Some(400));
    // Node says all of it while it signs clients in.
    assert_eq!(refused(&Answering::Node, &[session, thread]).await, None);
}
