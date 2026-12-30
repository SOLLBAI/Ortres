#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Against what Node answered in the scenario flows `mcp-endpoint` and `mcp-protocol`
//! (rust/fixtures/golden/mcp_endpoint/node.json, and mcp_protocol/node.json with every step).

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::net::Ipv4Addr;
use std::sync::Mutex;

use axum::http::Request as HttpRequest;
use futures::StreamExt as _;
use ortres_protocol::message::Exit;
use ortres_provider::server_mcp_provider_sessions;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::Notify;

use super::*;
#[path = "stateless_tests.rs"]
mod stateless_revision;
use crate::mcp_tools::catalog_tools;
use crate::node_calls::NodeCalls;

const THEME: &str = r##"{"version":1,"name":"Scenario Look","appearance":"dark","canvas":"#101010","accent":"#7aa2f7","css":"[data-chat-header] { border-bottom: 1px solid red; }"}"##;
const PLAIN: [(&str, &str); 3] = [
    ("content-type", "application/json"),
    ("accept", "application/json, text/event-stream"),
    ("accept-encoding", "gzip, deflate"),
];
const DEFERRED: (&str, &str) = (MCP_TOOL_EXPOSURE_HEADER, "deferred");

const OPEN: &str = r#"{"jsonrpc":"2.0","id":"open","method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"scenario","version":"1.0.0"}}}"#;
/// Node's name for the session it opens for one of this process.
const IN_NODE: &str = "in-node";

static RECORDED: LazyLock<HashMap<String, Value>> = LazyLock::new(|| {
    steps(include_str!(
        "../../../../fixtures/golden/mcp_endpoint/node.json"
    ))
});
static PROTOCOL: LazyLock<HashMap<String, Value>> = LazyLock::new(|| {
    steps(include_str!(
        "../../../../fixtures/golden/mcp_protocol/node.json"
    ))
});

fn steps(recorded: &str) -> HashMap<String, Value> {
    let steps: Vec<Value> = serde_json::from_str(recorded).unwrap();
    let named = |step: Value| {
        (
            step["step"].as_str().unwrap().to_owned(),
            step["value"].clone(),
        )
    };
    steps.into_iter().map(named).collect()
}

#[derive(Debug, Clone, PartialEq)]
struct Answered {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

fn recorded(step: &str) -> Answered {
    answered(&RECORDED, step)
}

fn answered(steps: &HashMap<String, Value>, step: &str) -> Answered {
    let value = steps.get(step).unwrap_or_else(|| panic!("{step}"));
    let headers = value["headers"].as_object().unwrap().iter();
    Answered {
        status: u16::try_from(value["status"].as_u64().unwrap()).unwrap(),
        headers: headers
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
            .collect(),
        body: value["body"].as_str().unwrap().to_owned(),
    }
}

fn names(step: &str) -> Vec<&'static str> {
    let names = RECORDED[step].as_array().unwrap().iter();
    names.map(|name| name.as_str().unwrap()).collect()
}

/// Node's answer as it passes ortresd. The recorded text stands for the encoded one.
fn node_response(answered: &Answered) -> Response<Body> {
    let mut response = Response::builder().status(answered.status);
    for (name, value) in &answered.headers {
        response = response.header(name, value);
    }
    response.body(Body::from(answered.body.clone())).unwrap()
}

fn agent() -> Value {
    json!({
        "environmentId": "environment-1",
        "requestNamespace": "session-1",
        "issuedAt": 1,
        "thread": {
            "threadId": "thread-1",
            "providerSessionId": "session-1",
            "providerInstanceId": "scenarioHolder",
        },
        "linkedEnvironments": false,
        "workflows": false,
        "origin": "http://127.0.0.1:3773",
        "forge": false,
        "capabilities": ["orchestration", "worktree", "pull-requests", "issues"],
    })
}

fn outside(access: &str) -> Value {
    json!({
        "environmentId": "environment-1",
        "requestNamespace": "client:session-2",
        "issuedAt": 1,
        "linkedEnvironments": false,
        "workflows": false,
        "origin": "http://127.0.0.1:3773",
        "capabilities": ["orchestration", "worktree", "pull-requests"],
        "client": {
            "sessionId": "session-2",
            "label": "Scenario",
            "access": access,
            "linked": false,
            "hostedAppUrl": "https://app.t3.codes",
        },
    })
}

/// A request that Node got.
#[derive(Debug, Clone, PartialEq)]
struct Got {
    method: Method,
    session: Option<String>,
    body: String,
}

struct Door {
    endpoint: McpEndpoint,
    sign_in: Answering,
    folder: TempDir,
    /// Node answers who a caller is once per permit, while there is one of these.
    held: Arc<Mutex<Option<Arc<Notify>>>>,
    got: Arc<Mutex<Vec<Got>>>,
}

impl Door {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("themes")).unwrap();
        std::fs::write(folder.path().join("themes/scenario-look.json"), THEME).unwrap();
        let node = Arc::<NodeCalls>::default();
        let held = Arc::<Mutex<Option<Arc<Notify>>>>::default();
        let mut requests = node.subscribe();
        let (answering, hold) = (Arc::clone(&node), Arc::clone(&held));
        tokio::spawn(async move {
            while let Some(Ok(asked)) = requests.next().await {
                for request in asked {
                    let asks_caller = request["tag"] == "mcpCaller";
                    let held = hold.lock().unwrap().clone().filter(|_| asks_caller);
                    let answering = Arc::clone(&answering);
                    tokio::spawn(async move {
                        if let Some(held) = held {
                            held.notified().await;
                        }
                        let answer = match request["tag"].as_str().unwrap() {
                            "mcpCaller" => {
                                let sent = &request["payload"]["headers"]["authorization"];
                                caller(sent.as_str())
                            }
                            "orchestrationSettings" => json!({ "defaultTheme": "scenario-look" }),
                            other => panic!("{other}"),
                        };
                        let id = request["id"].as_u64().unwrap();
                        answering.answer(id, Exit::Success(answer));
                    });
                }
            }
        });
        let state_dir = folder.path().to_str().unwrap().to_owned();
        Self {
            endpoint: McpEndpoint::new(McpHost::new(&node, state_dir)),
            sign_in: Answering::Node,
            folder,
            held,
            got: Arc::default(),
        }
    }

    /// Of a server without Node.
    fn alone() -> Self {
        let door = Self::new();
        door.endpoint
            .host
            .node
            .answer_here(Box::new(|tag, payload| {
                let answer = match tag {
                    "mcpCaller" => caller(payload["headers"]["authorization"].as_str()),
                    "orchestrationSettings" => json!({ "defaultTheme": "scenario-look" }),
                    other => panic!("{other}"),
                };
                Some(Box::pin(std::future::ready(Ok(answer))))
            }));
        door
    }

    async fn serve(
        &self,
        method: Method,
        headers: &[(&str, &str)],
        body: &str,
        forward: &Forward,
    ) -> Response<Body> {
        let mut request = HttpRequest::builder().method(method).uri(PATH);
        let sent: BTreeMap<&str, &str> = headers.iter().copied().collect();
        for (name, value) in &sent {
            request = request.header(*name, *value);
        }
        if !sent.contains_key("content-length") {
            request = request.header("content-length", body.len());
        }
        let request = request.body(Body::from(body.to_owned())).unwrap();
        let (parts, body) = request.into_parts();
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let served = self
            .endpoint
            .serve(&self.sign_in, peer, parts, body, forward);
        served.await
    }

    /// What a client gets, and whether Node answered it with `node`.
    async fn send(
        &self,
        method: Method,
        headers: &[(&str, &str)],
        body: &str,
        node: &Answered,
    ) -> (Answered, bool) {
        let before = self.got.lock().unwrap().len();
        let (got, node) = (Arc::clone(&self.got), node.clone());
        let forward = move |parts: Parts, body: Body| -> BoxFuture<'static, Response<Body>> {
            let (got, node) = (Arc::clone(&got), node.clone());
            Box::pin(async move {
                let body = to_bytes(body, usize::MAX).await.unwrap();
                let body = String::from_utf8(body.to_vec()).unwrap();
                let session = header(&parts.headers, SESSION_HEADER).map(str::to_owned);
                let known = !caller(header(&parts.headers, "authorization")).is_null();
                let opens = known && session.is_none() && body == OPEN;
                got.lock().unwrap().push(Got {
                    method: parts.method,
                    session,
                    body,
                });
                let mut opened = recorded("initialize");
                opened
                    .headers
                    .insert(SESSION_HEADER.to_owned(), IN_NODE.to_owned());
                node_response(if opens { &opened } else { &node })
            })
        };
        let response = self.serve(method, headers, body, &forward).await;
        let forwarded = {
            let got = self.got.lock().unwrap();
            got.iter().skip(before).any(|got| got.body == body)
        };
        (self.read(response, !forwarded).await, forwarded)
    }

    async fn read(&self, response: Response<Body>, encoded: bool) -> Answered {
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, usize::MAX).await.unwrap();
        let mut text = String::new();
        if encoded && parts.headers.contains_key("content-encoding") {
            let mut decoder = flate2::read::GzDecoder::new(&*bytes);
            decoder.read_to_string(&mut text).unwrap();
        } else {
            text = String::from_utf8(bytes.to_vec()).unwrap();
        }
        let folder = self.folder.path();
        let headers = parts.headers.iter();
        // A path stands in JSON, and in JSON inside JSON, where a Windows separator is escaped.
        for (path, name) in [
            (folder.join("themes"), "<TMP>/home/userdata/themes"),
            (folder.to_owned(), "<TMP>/home/userdata"),
        ] {
            let path = path.to_str().unwrap();
            for separator in [r"\\\\", r"\\", r"\"] {
                text = text.replace(&path.replace('\\', separator), name);
            }
        }
        Answered {
            status: parts.status.as_u16(),
            headers: headers
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
                .collect(),
            body: text,
        }
    }

    /// Opens a session as `bearer`, as Node did in the step.
    async fn open(&self, bearer: &'static str, step: &str) -> Client<'_> {
        let headers = [&PLAIN[..], &[("authorization", bearer)]].concat();
        let (answer, forwarded) = self.send(Method::POST, &headers, OPEN, &unasked()).await;
        assert!(!forwarded);
        let id = answer.headers[SESSION_HEADER].clone();
        assert_eq!(answer, opened(recorded(step), &id));
        Client {
            door: self,
            bearer,
            id,
        }
    }
}

/// The answer that opens the session `id`, from a server of this version.
fn opened(mut recorded: Answered, id: &str) -> Answered {
    recorded
        .headers
        .insert(SESSION_HEADER.to_owned(), id.to_owned());
    let version = format!(r#""version":"{}""#, *SERVER_VERSION);
    recorded.body = recorded.body.replace(r#""version":"1.1.0""#, &version);
    recorded
}

/// A script on this machine: neither a thread's agent nor a signed-in client.
fn host(workflows: bool) -> Value {
    let mut host = agent();
    host.as_object_mut().unwrap().remove("thread");
    host["workflows"] = json!(workflows);
    host
}

/// Whom Node names.
fn caller(authorization: Option<&str>) -> Value {
    match authorization {
        Some("Bearer agent") => agent(),
        Some("Bearer instructed") => {
            let mut agent = agent();
            agent["capabilities"] = json!(["orchestration", "server-instructions"]);
            agent
        }
        Some("Bearer full-access") => outside("full-access"),
        Some("Bearer read-only") => outside("read-only"),
        Some("Bearer host") => host(false),
        Some("Bearer host-workflows") => host(true),
        _ => Value::Null,
    }
}

struct Client<'a> {
    door: &'a Door,
    bearer: &'static str,
    id: String,
}

impl Client<'_> {
    async fn post(&self, more: &[(&str, &str)], body: &str, node: &Answered) -> (Answered, bool) {
        let own = [
            ("authorization", self.bearer),
            (SESSION_HEADER, self.id.as_str()),
            (VERSION_HEADER, PROTOCOL_VERSION),
        ];
        let headers = [&PLAIN[..], &own, more].concat();
        self.door.send(Method::POST, &headers, body, node).await
    }

    async fn end(&self, node: &Answered) -> (Answered, bool) {
        let headers = [
            ("authorization", self.bearer),
            (SESSION_HEADER, self.id.as_str()),
        ];
        self.door.send(Method::DELETE, &headers, "", node).await
    }

    /// Asserts that ortresd answers as Node did in the step, without asking Node to.
    async fn answers(&self, step: &str, message: Value) {
        let got = self.post(&[], &message.to_string(), &unasked()).await;
        assert_eq!(got, (recorded(step), false), "{step}");
    }

    /// Asserts that Node answers.
    async fn forwards(&self, step: &str, more: &[(&str, &str)], body: &str) {
        let node = recorded(step);
        let answer = self.post(more, body, &node).await;
        assert_eq!(answer, (node, true), "{step}");
    }

    async fn list(&self, more: &[(&str, &str)]) -> Vec<String> {
        let message = request(json!(1), "tools/list", None);
        let (answer, forwarded) = self.post(more, &message.to_string(), &unasked()).await;
        assert!(!forwarded);
        let listed: Value = serde_json::from_str(&answer.body).unwrap();
        let listed = listed["result"]["tools"].as_array().unwrap().clone();
        let name = |tool: Value| tool["name"].as_str().unwrap().to_owned();
        listed.into_iter().map(name).collect()
    }
}

fn unasked() -> Answered {
    Answered {
        status: 599,
        headers: BTreeMap::new(),
        body: "Node was asked".to_owned(),
    }
}

fn empty(status: u16) -> Answered {
    Answered {
        status,
        headers: BTreeMap::new(),
        body: String::new(),
    }
}

fn request(id: Value, method: &str, params: Option<Value>) -> Value {
    let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
    if let Some(params) = params {
        message["params"] = params;
    }
    message
}

fn call(id: Value, tool: &str, arguments: Value) -> Value {
    let params = json!({ "name": tool, "arguments": arguments });
    request(id, "tools/call", Some(params))
}

fn search(id: Value, query: &str) -> Value {
    call(id, TOOL_SEARCH, json!({ "query": query }))
}

#[tokio::test]
async fn serves_a_client_that_signed_in_here_without_asking_node() {
    use crate::auth::environment_auth::IssueMcpClientSessionInput;
    use crate::auth::environment_auth::http_routes::tests::server;
    use crate::auth::pairing_grant_store::AuthMcpClientAccess;

    let routes = server().await.routes;
    let session = IssueMcpClientSessionInput {
        label: "Scenario".to_owned(),
        access: AuthMcpClientAccess::FullAccess,
        peer_link: false,
        client: json!({}),
        approved_at_revocation_count: None,
    };
    let session = routes.auth().issue_mcp_client_session(session).await;
    let session = session.unwrap();
    let mut door = Door::new();
    let routes = Arc::new(routes);
    door.sign_in = Answering::Ortresd(Arc::clone(&routes));
    let bearer = format!("Bearer {}", session.token.value());
    let headers = [
        &PLAIN[..],
        &[("host", "localhost"), ("authorization", bearer.as_str())],
    ]
    .concat();
    let (opened, forwarded) = door.send(Method::POST, &headers, OPEN, &unasked()).await;
    assert_eq!((opened.status, forwarded), (200, false));

    assert!(
        routes
            .auth()
            .revoke_mcp_client_token(session.token.value())
            .await
            .unwrap()
    );
    let (refused, forwarded) = door.send(Method::POST, &headers, OPEN, &unasked()).await;
    assert_eq!((refused.status, forwarded), (401, false));
    assert!(refused.headers["www-authenticate"].contains("invalid_token"));
}

#[tokio::test]
async fn lists_and_finds_the_tools_node_does() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    assert_eq!(session.list(&[]).await, names("tools.list.agent.names"));

    let listed = names("tools.list.agent.names");
    let mut entries = Vec::new();
    for mut tool in catalog_tools().unwrap() {
        if listed.contains(&tool["name"].as_str().unwrap()) {
            tool.shift_remove("enabledWhen");
            if let Some(title) = tool["annotations"].get("title").cloned() {
                tool.shift_insert(1, "title".to_owned(), title);
            }
            entries.push(Value::Object(tool));
        }
    }
    let whole = json!({ "jsonrpc": "2.0", "id": "list", "result": { "tools": entries } });
    let message = request(json!("list"), "tools/list", None).to_string();
    let (answer, _) = session.post(&[], &message, &unasked()).await;
    assert_eq!(answer.body, format!("{whole}\n"));
    assert_eq!(answer.headers, recorded("theme.read").headers);

    assert_eq!(session.list(&[DEFERRED]).await, names("deferred.list"));
    session
        .answers("deferred.search", search(json!(2), "restyle theme"))
        .await;
    session
        .answers("deferred.search.none", search(json!(3), "zzzz"))
        .await;
    session
        .answers("deferred.search.many", search(json!("many"), "thread"))
        .await;
    assert_eq!(
        session.list(&[DEFERRED]).await,
        names("deferred.list.loaded")
    );
    session
        .answers("search.eager", search(json!(6), "environment"))
        .await;

    for access in ["full-access", "read-only"] {
        let step = |name: &str| format!("outside.{access}.{name}");
        let bearer = if access == "read-only" {
            "Bearer read-only"
        } else {
            "Bearer full-access"
        };
        let client = door.open(bearer, &step("initialize")).await;
        assert_eq!(client.list(&[DEFERRED]).await, names(&step("list")));
        let missing = json!({ "themeId": "not-there" });
        client
            .answers(&step("theme"), call(json!(2), "t3_theme_read", missing))
            .await;
        client.answers(&step("search"), search(json!(4), "x")).await;
        let set = call(json!(3), "t3_theme_set", json!({ "themeId": "not-there" }));
        client
            .forwards(&step("themeSet"), &[], &set.to_string())
            .await;
    }
}

#[tokio::test]
async fn reads_themes_like_node() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let read = |id: Value, arguments: Value| call(id, "t3_theme_read", arguments);
    session
        .answers("theme.read", read(json!("theme"), json!({})))
        .await;
    let bare = request(
        json!(7),
        "tools/call",
        Some(json!({ "name": "t3_theme_read" })),
    );
    session.answers("theme.read.noArguments", bare).await;
    let one = read(json!(8), json!({ "themeId": "scenario-look" }));
    session.answers("theme.read.one", one).await;
    let missing = read(json!(9), json!({ "themeId": "not-there" }));
    session.answers("theme.read.missing", missing).await;
}

#[tokio::test]
async fn speaks_the_protocol_as_node_does() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let call = |id: u64, tool: &str, arguments: Value| call(json!(id), tool, arguments);
    let bare = |id: u64, method: &str| request(json!(id), method, None);
    let with = |id: u64, method: &str, params: Value| request(json!(id), method, Some(params));
    let notify = |method: &str| json!({ "jsonrpc": "2.0", "method": method });
    let ping = || request(json!("text"), "ping", None);
    let long = "x".repeat(65);
    let version = |version: &'static str| vec![(VERSION_HEADER, version)];
    let old = || version("2020-01-01");
    let kind = |kind: &'static str| vec![("content-type", kind)];
    let accept = |accept: &'static str| vec![("accept", accept)];
    let cursor = || json!({ "cursor": "x" });
    let open = || serde_json::from_str::<Value>(OPEN).unwrap();
    for (step, more, message) in [
        ("open.again", vec![], open()),
        ("open.again.version", old(), open()),
        ("ping", vec![], bare(1, "ping")),
        ("resources/list", vec![], bare(2, "resources/list")),
        (
            "resources/templates/list",
            vec![],
            bare(2, "resources/templates/list"),
        ),
        ("prompts/list", vec![], bare(2, "prompts/list")),
        (
            "prompts/list.cursor",
            vec![],
            with(3, "prompts/list", cursor()),
        ),
        ("tools/list.cursor", vec![], with(3, "tools/list", cursor())),
        (
            "tools/list.cursor.empty",
            vec![],
            with(3, "tools/list", json!({ "cursor": "" })),
        ),
        ("server/discover", vec![], bare(10, "server/discover")),
        ("unknown", vec![], with(11, "no/such", json!({ "a": 1 }))),
        ("unknown.quoted", vec![], bare(12, "no \"such\"\n")),
        ("unknown.empty", vec![], bare(13, "")),
        (
            "notification.asRequest",
            vec![],
            bare(14, "notifications/initialized"),
        ),
        (
            "message.initialized",
            vec![],
            notify("notifications/initialized"),
        ),
        (
            "message.cancelled.invalid",
            vec![],
            notify("notifications/cancelled"),
        ),
        ("message.unknown", vec![], notify("notifications/no/such")),
        ("message.ping", vec![], notify("ping")),
        (
            "message.result",
            vec![],
            json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
        ),
        (
            "message.error",
            vec![],
            json!({ "jsonrpc": "2.0", "id": null, "error": { "code": 1, "message": "x" } }),
        ),
        (
            "message.both",
            vec![],
            json!({ "jsonrpc": "2.0", "id": 1, "result": {}, "error": {} }),
        ),
        (
            "message.version",
            vec![],
            json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
        ),
        ("message.idObject", vec![], request(json!({}), "ping", None)),
        (
            "message.methodNumber",
            vec![],
            json!({ "jsonrpc": "2.0", "id": "text", "method": 7 }),
        ),
        ("message.scalar", vec![], json!(7)),
        ("message.batch.empty", vec![], json!([])),
        (
            "message.batch.notifications",
            vec![],
            json!([notify("notifications/initialized")]),
        ),
        ("version.2020-01-01", old(), ping()),
        (
            "version.2020-01-01.notification",
            old(),
            notify("notifications/initialized"),
        ),
        ("version.2020-01-01.batch", old(), json!([ping()])),
        ("version.2025-03-26", version("2025-03-26"), ping()),
        (
            "version.2026-07-28.batch",
            version("2026-07-28"),
            json!([ping()]),
        ),
        ("contentType.upper", kind("Application/JSON"), ping()),
        ("contentType.jsonRpc", kind("application/json-rpc"), ping()),
        ("accept.any", accept("*/*"), ping()),
        ("accept.json", accept("application/json"), ping()),
        (
            "accept.upper",
            accept("Text/Event-Stream , APPLICATION/JSON"),
            ping(),
        ),
        (
            "accept.parameters",
            accept("application/json; a=b, text/event-stream; charset=utf-8"),
            ping(),
        ),
        (
            "call.unknownArgument",
            vec![],
            call(3, "send_to_user", json!({ "extra": 1 })),
        ),
        (
            "call.unknownArguments",
            vec![],
            call(
                4,
                "t3_theme_read",
                json!({ "b": 1, "a": 1, "quo\"te": 1, "ý": 1, "e": 1, "f": 1, "g": 1 }),
            ),
        ),
        (
            "call.unknownArguments.numbers",
            vec![],
            call(5, "t3_theme_read", json!({ "b": 1, "2": 1, "1": 1 })),
        ),
        (
            "call.unknownArgument.long",
            vec![],
            call(6, "t3_theme_read", json!({ (long.as_str()): 1 })),
        ),
        (
            "call.unknownTool",
            vec![],
            call(9, "no \"tool\"", json!({ "a": 1 })),
        ),
        (
            "call.hiddenTool",
            vec![],
            call(10, "team_read", json!({ "a": 1 })),
        ),
    ] {
        let body = message.to_string();
        let answer = session.post(&more, &body, &unasked()).await;
        assert_eq!(answer, (answered(&PROTOCOL, step), false), "{step}");
    }

    let agent = [&PLAIN[..], &[("authorization", "Bearer agent")]].concat();
    let own = [&agent[..], &[(SESSION_HEADER, session.id.as_str())]].concat();
    let empty_batch = json!([]);
    for (step, method, headers, more, message) in [
        ("bare.ping", Method::POST, &agent, vec![], bare(1, "ping")),
        (
            "bare.initialized",
            Method::POST,
            &agent,
            vec![],
            notify("notifications/initialized"),
        ),
        (
            "bare.invalid",
            Method::POST,
            &agent,
            vec![],
            json!({ "jsonrpc": "2.0", "id": 2 }),
        ),
        ("bare.null", Method::POST, &agent, vec![], Value::Null),
        (
            "bare.batch",
            Method::POST,
            &agent,
            vec![],
            json!([bare(1, "ping")]),
        ),
        (
            "bare.batch.empty",
            Method::POST,
            &agent,
            vec![],
            empty_batch,
        ),
        ("bare.version", Method::POST, &agent, old(), bare(3, "ping")),
        ("version.none", Method::POST, &own, vec![], ping()),
        ("get", Method::GET, &own, vec![], Value::Null),
        (
            "get.origin",
            Method::GET,
            &own,
            vec![("origin", "https://example.com")],
            Value::Null,
        ),
        ("put", Method::PUT, &own, vec![], Value::Null),
        ("options", Method::OPTIONS, &own, vec![], Value::Null),
        ("end.none", Method::DELETE, &agent, vec![], Value::Null),
        ("end.version", Method::DELETE, &own, old(), Value::Null),
    ] {
        let headers = [&headers[..], &more].concat();
        let body = message.to_string();
        let answer = door.send(method, &headers, &body, &unasked()).await;
        assert_eq!(answer, (answered(&PROTOCOL, step), false), "{step}");
    }
}

#[tokio::test]
async fn opens_the_sessions_node_would() {
    let door = Door::new();
    let agent = [&PLAIN[..], &[("authorization", "Bearer agent")]].concat();
    let open = |params: Value| request(json!("open"), "initialize", Some(params)).to_string();
    let rich = json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {
            "roots": { "listChanged": true },
            "sampling": {},
            "elicitation": { "form": {} },
            "experimental": { "a.b": { "c": 1 } },
            "extensions": { "io.modelcontextprotocol/ui": {} },
            "tasks": { "list": {} },
        },
        "clientInfo": { "name": "scenario", "title": "Scenario", "version": "1", "icons": [] },
    });
    let sent = open(rich.clone());
    let (answer, forwarded) = door.send(Method::POST, &agent, &sent, &unasked()).await;
    assert!(!forwarded);
    let id = answer.headers[SESSION_HEADER].clone();
    assert_eq!(answer, opened(answered(&PROTOCOL, "open.rich"), &id));

    let changed = |path: &str, value: Value| {
        let mut params = rich.clone();
        *params.pointer_mut(path).unwrap() = value;
        open(params)
    };
    for (step, body) in [
        ("protocolVersion", changed("/protocolVersion", json!(1))),
        ("capabilities", changed("/capabilities", json!([]))),
        (
            "roots",
            changed("/capabilities/roots/listChanged", json!("yes")),
        ),
        (
            "experimental",
            changed("/capabilities/experimental", json!({ "a": 1 })),
        ),
        ("clientInfo", changed("/clientInfo/version", Value::Null)),
        ("title", changed("/clientInfo/title", Value::Null)),
        // Node opens this one, and keeps it.
        (
            "extensions",
            changed("/clientInfo/name", json!("x".repeat(MAX_INITIALIZE_BYTES))),
        ),
    ] {
        let node = answered(&PROTOCOL, &format!("open.odd.{step}"));
        let answer = door.send(Method::POST, &agent, &body, &node).await;
        assert_eq!(answer, (node, true), "{step}");
    }

    let headers = [&PLAIN[..], &[("authorization", "Bearer instructed")]].concat();
    let (answer, _) = door.send(Method::POST, &headers, OPEN, &unasked()).await;
    let answer: Value = serde_json::from_str(&answer.body).unwrap();
    let instructions = crate::mcp_tools::server_instructions(false, false).unwrap();
    assert_eq!(answer["result"]["instructions"], json!(instructions));
}

#[tokio::test]
async fn hands_what_only_node_can_answer_to_one_session_there() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let long = "x".repeat(501);
    let list = request(json!(1), "tools/list", None).to_string();
    let read = |id: u64, arguments: Value| call(json!(id), "t3_theme_read", arguments).to_string();
    let bodies = [
        (
            "deferred.search.tooLong",
            search(json!(4), &long).to_string(),
        ),
        ("theme.read.badId", read(10, json!({ "themeId": "No!" }))),
        ("theme.read.badType", read(11, json!({ "themeId": 7 }))),
        ("theme.read.arrayArguments", read(13, json!([]))),
        (
            "tool.noName",
            request(json!(19), "tools/call", Some(json!({}))).to_string(),
        ),
        ("body.notJson", "{".to_owned()),
        (
            "body.floatId",
            r#"{"jsonrpc":"2.0","id":1.50,"method":"ping"}"#.to_owned(),
        ),
    ];
    let requests = bodies
        .iter()
        .map(|(step, body)| session.forwards(step, &[], body));
    futures::future::join_all(requests).await;
    for (step, headers) in [
        ("header.otherVersion", [(VERSION_HEADER, "2026-07-28")]),
        ("header.accept", [("content-length", "1048577")]),
    ] {
        session.forwards(step, &headers, &list).await;
    }
    {
        let mut got = door.got.lock().unwrap();
        let (opening, handed): (Vec<Got>, Vec<Got>) =
            got.drain(..).partition(|got| got.session.is_none());
        assert_eq!(opening.len(), 1);
        assert_eq!(handed.len(), bodies.len() + 2);
        assert!(
            handed
                .iter()
                .all(|got| got.session.as_deref() == Some(IN_NODE))
        );
    }

    let answer = session.end(&empty(204)).await;
    assert_eq!(answer, (recorded("end"), true));
    let ended = Got {
        method: Method::DELETE,
        session: Some(IN_NODE.to_owned()),
        body: String::new(),
    };
    assert_eq!(*door.got.lock().unwrap(), [ended]);
}

#[tokio::test]
async fn without_node_a_call_that_no_tool_took_is_answered_in_words() {
    let door = Door::alone();
    let session = door.open("Bearer agent", "initialize").await;
    let read = |id: u64, arguments: Value| call(json!(id), "t3_theme_read", arguments);
    for (step, message) in [
        (
            "deferred.search.tooLong",
            search(json!(4), &"x".repeat(501)),
        ),
        ("theme.read.badId", read(10, json!({ "themeId": "No!" }))),
        ("theme.read.badType", read(11, json!({ "themeId": 7 }))),
        ("theme.read.arrayArguments", read(13, json!([]))),
        (
            "tool.noName",
            request(json!(19), "tools/call", Some(json!({}))),
        ),
    ] {
        session.answers(step, message).await;
    }
    let said = async |message: Value| -> Value {
        let (answer, forwarded) = session.post(&[], &message.to_string(), &unasked()).await;
        assert!(!forwarded, "{message}");
        assert_eq!(answer.status, 200, "{message}");
        serde_json::from_str(&answer.body).unwrap()
    };
    let refused = said(call(
        json!(1),
        "html_render",
        json!({ "title": "Report", "html": "<p>Hi</p>" }),
    ))
    .await;
    assert_eq!(refused["error"]["code"], INVALID_PARAMS);
    assert_eq!(
        refused["error"]["message"],
        "Invalid parameters for tool 'html_render': Missing key\n  at [\"height\"]"
    );
    // No threads run in this test, so the tool has nothing to work with.
    let failed = said(call(json!(2), "t3_thread_list", json!({}))).await;
    assert_eq!(failed["result"]["isError"], true);
    let text = failed["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("t3_thread_list could not run"), "{text}");
    // As the caller's `linkedEnvironments` is off.
    let elsewhere = json!({ "environmentId": "environment-2" });
    let failed = said(call(json!(3), "t3_thread_list", elsewhere)).await;
    let text = failed["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Linked environments is off"), "{text}");

    let (parse, _) = session.post(&[], "{", &unasked()).await;
    assert!(parse.body.contains("Parse error"), "{parse:?}");
    let stranger = Client {
        door: &door,
        bearer: "Bearer agent",
        id: "unknown".to_owned(),
    };
    let (gone, forwarded) = stranger.post(&[], "{}", &unasked()).await;
    assert_eq!((gone.status, forwarded), (404, false));
}

#[tokio::test]
async fn node_words_the_refusal_of_a_credential() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let wrong = [("authorization", "Bearer not-a-token")];
    let list = request(json!(29), "tools/list", None).to_string();
    let read = call(json!(30), "t3_theme_read", json!({})).to_string();
    let refused = recorded("credential.wrong.inSession");
    for body in [list.as_str(), &read, "[]", "{"] {
        let (answer, _) = session.post(&wrong, body, &refused).await;
        assert_eq!(answer, refused, "{body}");
    }
    let stranger = Client {
        bearer: "Bearer not-a-token",
        id: session.id.clone(),
        door: &door,
    };
    assert_eq!(stranger.end(&refused).await, (refused, true));
    // Such a caller neither ended the session nor left one in Node.
    session
        .answers("ping", request(json!(1), "ping", None))
        .await;
    let known = door.endpoint.sessions.find(&session.id).unwrap();
    assert!(!known.in_node.initialized());
}

#[tokio::test]
async fn a_session_that_is_not_open_here_is_nodes() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    assert_eq!(session.end(&unasked()).await, (recorded("end"), false));
    let read = call(json!(41), "t3_theme_read", json!({})).to_string();
    session.forwards("end.call", &[], &read).await;
    let list = request(json!(40), "tools/list", None).to_string();
    session.forwards("end.list", &[], &list).await;
    let again = recorded("end.again");
    assert_eq!(session.end(&again).await, (again, true));
    let got = door.got.lock().unwrap();
    assert!(
        got.iter()
            .all(|got| got.session.as_ref() == Some(&session.id))
    );
}

#[tokio::test]
async fn a_request_that_node_answers_can_be_stopped() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let known = door.endpoint.sessions.find(&session.id).unwrap();
    known.in_node.set(IN_NODE.to_owned()).unwrap();
    let never = |_: Parts, _: Body| -> BoxFuture<'static, Response<Body>> {
        Box::pin(std::future::pending())
    };
    let own = [
        &PLAIN[..],
        &[
            ("authorization", "Bearer agent"),
            (SESSION_HEADER, session.id.as_str()),
        ],
    ]
    .concat();
    let read = request(json!(1), "resources/read", None).to_string();
    let cancel = json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 1 },
    })
    .to_string();
    let node = recorded("cancel");
    let (answer, cancelled) = tokio::join!(
        door.serve(Method::POST, &own, &read, &never),
        session.post(&[], &cancel, &node)
    );
    assert_eq!(cancelled, (node.clone(), false));
    assert_eq!(door.read(answer, true).await, recorded("cancelled"));
    // One that this process does not know can still run there.
    assert_eq!(session.post(&[], &cancel, &node).await, (node, true));
}

/// Starts `t3_theme_read` as `id`, then sends `then` while Node still thinks about the caller.
async fn meanwhile<T>(
    session: &Client<'_>,
    id: Value,
    then: impl Future<Output = T>,
) -> (Answered, T) {
    let held = Arc::new(Notify::new());
    *session.door.held.lock().unwrap() = Some(Arc::clone(&held));
    let read = call(id, "t3_theme_read", json!({})).to_string();
    let unasked = unasked();
    let ((answer, forwarded), then) = tokio::join!(session.post(&[], &read, &unasked), async {
        tokio::task::yield_now().await;
        *session.door.held.lock().unwrap() = None;
        let then = then.await;
        held.notify_one();
        then
    });
    assert!(!forwarded);
    (answer, then)
}

#[tokio::test]
async fn a_cancelled_or_ended_request_answers_nothing() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let cancel = |id: Value| {
        let params = json!({ "requestId": id });
        json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": params })
            .to_string()
    };

    let node = unasked();
    let message = cancel(json!("wait"));
    let cancelling = session.post(&[], &message, &node);
    let (answer, cancelled) = meanwhile(&session, json!("wait"), cancelling).await;
    assert_eq!(cancelled, (recorded("cancel"), false));
    assert_eq!(answer, recorded("cancelled"));

    // Another request, and one Node did not take from this caller.
    let refused = recorded("credential.wrong");
    let wrong = [("authorization", "Bearer not-a-token")];
    for (id, more, node) in [
        (json!("1"), &wrong[..0], &node),
        (json!(1), &wrong[..], &refused),
    ] {
        let message = cancel(id);
        let cancelling = session.post(more, &message, node);
        let (answer, _) = meanwhile(&session, json!(1), cancelling).await;
        assert!(
            answer
                .body
                .starts_with(r#"{"jsonrpc":"2.0","id":1,"result""#)
        );
    }

    // Also when Node does not say whose request that was.
    let unknown = Client {
        door: &door,
        bearer: "Bearer not-a-token",
        id: session.id.clone(),
    };
    let message = cancel(json!("wait"));
    let cancelling = session.post(&[], &message, &node);
    let (answer, _) = meanwhile(&unknown, json!("wait"), cancelling).await;
    assert_eq!(answer, recorded("cancelled"));

    let ending = session.end(&node);
    let (answer, ended) = meanwhile(&session, json!(1), ending).await;
    assert_eq!(ended, (recorded("end.running"), false));
    assert_eq!(answer, recorded("ended.running"));
}

#[tokio::test]
async fn a_request_learns_that_the_list_changed_meanwhile() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let node = unasked();
    let find = search(json!(2), "restyle theme").to_string();
    let finding = async {
        // Its own caller is known at once.
        let exposure = tool_listing::advertised().await.unwrap();
        let scope = serde_json::from_value(agent()).unwrap();
        let host = &door.endpoint.host;
        host.search_tools(exposure, &scope, "session-1", "restyle theme")
    };
    let (answer, found) = meanwhile(&session, json!(9), finding).await;
    assert!(!found.is_empty());
    let (changed, result) = answer.body.split_once("\n\n").unwrap();
    assert_eq!(changed, format!("data: {LIST_CHANGED}"));
    assert!(result.starts_with(r#"data: {"jsonrpc":"2.0","id":9,"result""#));
    assert_eq!(answer.headers["content-type"], "text/event-stream");
    let (answer, _) = session.post(&[], &find, &node).await;
    assert_eq!(answer, recorded("deferred.search"));
}

#[tokio::test]
async fn a_handler_that_panics_tells_the_client_nothing_of_it() {
    let door = Door::new();
    let scope = Arc::new(serde_json::from_value(agent()).unwrap());
    let panics: ToolHandler = |_| Box::pin(async { panic!("secret") });
    let running = door
        .endpoint
        .run(&scope, "t3_theme_read", panics, Map::new());
    assert_eq!(
        running.await.unwrap().to_string(),
        r#"{"content":[{"type":"text","text":"Tool execution failed due to an internal server error."}],"isError":true}"#
    );
}

#[test]
fn a_peer_link_learns_when_it_expires() {
    let response = linked(status(StatusCode::NOT_FOUND), Some(4_102_444_800_000));
    let expires = header(response.headers(), LINK_EXPIRES_AT_HEADER);
    assert_eq!(expires, Some("2100-01-01T00:00:00.000Z"));
}

#[test]
fn records_what_a_threads_tool_did() {
    let results = server_mcp_provider_sessions::make();
    let scope: McpInvocationScope = serde_json::from_value(agent()).unwrap();
    let input = json!({ "threadId": "a" });
    let capture = Capture::begin(Some(results.clone()), &scope).unwrap();
    let failure = ToolOutcome::Failure(json!({ "code": "invalid_request" }));
    capture.record("t3_thread_read", &input, &call_result(failure).unwrap());
    let kept = results.take_tool_result("thread-1", "t3_thread_read", &input, None);
    assert_eq!(kept.unwrap()["isError"], json!(true));
    // As Node keeps a call whose arguments it refuses.
    capture.keep("t3_thread_read", &input, &json!({ "isError": true }));
    let kept = results.take_tool_result("thread-1", "t3_thread_read", &input, None);
    assert_eq!(kept.unwrap()["isError"], json!(true));

    let client = serde_json::from_value(outside("full-access")).unwrap();
    assert!(Capture::begin(Some(results), &client).is_none());
}
