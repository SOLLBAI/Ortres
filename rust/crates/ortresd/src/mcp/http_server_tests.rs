#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Against what Node answered in the `mcp-endpoint` scenario flow
//! (rust/fixtures/golden/mcp_endpoint/node.json).

use std::collections::BTreeMap;
use std::io::Read as _;
use std::net::Ipv4Addr;

use axum::http::Request as HttpRequest;
use futures::StreamExt as _;
use ortres_protocol::message::Exit;
use ortres_provider::server_mcp_provider_sessions;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::Notify;

use super::*;
use crate::mcp_tools::catalog_tools;
use crate::node_calls::NodeCalls;

const THEME: &str = r##"{"version":1,"name":"Scenario Look","appearance":"dark","canvas":"#101010","accent":"#7aa2f7","css":"[data-chat-header] { border-bottom: 1px solid red; }"}"##;
const PLAIN: [(&str, &str); 3] = [
    ("content-type", "application/json"),
    ("accept", "application/json, text/event-stream"),
    ("accept-encoding", "gzip, deflate"),
];
const DEFERRED: (&str, &str) = (MCP_TOOL_EXPOSURE_HEADER, "deferred");

static RECORDED: LazyLock<HashMap<String, Value>> = LazyLock::new(|| {
    let steps = include_str!("../../../../fixtures/golden/mcp_endpoint/node.json");
    let steps: Vec<Value> = serde_json::from_str(steps).unwrap();
    let named = |step: Value| {
        (
            step["step"].as_str().unwrap().to_owned(),
            step["value"].clone(),
        )
    };
    steps.into_iter().map(named).collect()
});

#[derive(Debug, Clone, PartialEq)]
struct Answered {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

fn recorded(step: &str) -> Answered {
    let value = RECORDED.get(step).unwrap_or_else(|| panic!("{step}"));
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

struct Door {
    endpoint: McpEndpoint,
    folder: TempDir,
    /// Node answers who a caller is once per permit, while there is one of these.
    held: Arc<Mutex<Option<Arc<Notify>>>>,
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
                    let answer = match request["tag"].as_str().unwrap() {
                        "mcpCaller" => {
                            let held = hold.lock().unwrap().clone();
                            if let Some(held) = held {
                                held.notified().await;
                            }
                            match request["payload"]["headers"]["authorization"].as_str() {
                                Some("Bearer agent") => agent(),
                                Some("Bearer full-access") => outside("full-access"),
                                Some("Bearer read-only") => outside("read-only"),
                                _ => Value::Null,
                            }
                        }
                        "orchestrationSettings" => json!({ "defaultTheme": "scenario-look" }),
                        other => panic!("{other}"),
                    };
                    let id = request["id"].as_u64().unwrap();
                    answering.answer(id, Exit::Success(answer));
                }
            }
        });
        let state_dir = folder.path().to_str().unwrap().to_owned();
        Self {
            endpoint: McpEndpoint::new(McpHost::new(&node, state_dir)),
            folder,
            held,
        }
    }

    /// What a client gets, and whether Node answered it with `node`.
    async fn send(
        &self,
        method: Method,
        headers: &[(&str, &str)],
        body: &str,
        node: &Answered,
    ) -> (Answered, bool) {
        let mut request = HttpRequest::builder().method(method).uri(PATH);
        let sent: BTreeMap<&str, &str> = headers.iter().copied().collect();
        for (name, value) in &sent {
            request = request.header(*name, *value);
        }
        if !sent.contains_key("content-length") {
            request = request.header("content-length", body.len());
        }
        let (parts, sent) = request
            .body(Body::from(body.to_owned()))
            .unwrap()
            .into_parts();
        let mut forwarded = false;
        let forward = async |_, passed: Body| {
            let passed = to_bytes(passed, usize::MAX).await.unwrap();
            assert_eq!(passed, body, "Node gets the bytes that were sent");
            forwarded = true;
            node_response(node)
        };
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let response = self.endpoint.serve(peer, parts, sent, forward).await;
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

    /// Opens a session as `bearer`, which Node answers as it did in the step.
    async fn open(&self, bearer: &'static str, step: &str) -> Session<'_> {
        let opened = recorded(step);
        let headers = [&PLAIN[..], &[("authorization", bearer)]].concat();
        let message = r#"{"jsonrpc":"2.0","id":"open","method":"initialize","params":{}}"#;
        let answer = self.send(Method::POST, &headers, message, &opened).await;
        assert_eq!(answer, (opened.clone(), true));
        Session {
            door: self,
            bearer,
            id: opened.headers[SESSION_HEADER].clone(),
        }
    }
}

struct Session<'a> {
    door: &'a Door,
    bearer: &'static str,
    id: String,
}

impl Session<'_> {
    async fn post(&self, more: &[(&str, &str)], body: &str, node: &Answered) -> (Answered, bool) {
        let own = [
            ("authorization", self.bearer),
            (SESSION_HEADER, self.id.as_str()),
            (VERSION_HEADER, PROTOCOL_VERSION),
        ];
        let headers = [&PLAIN[..], &own, more].concat();
        self.door.send(Method::POST, &headers, body, node).await
    }

    /// Asserts that ortresd answers as Node did in the step, without asking Node to.
    async fn answers(&self, step: &str, message: Value) {
        let got = self.post(&[], &message.to_string(), &unasked()).await;
        assert_eq!(got, (recorded(step), false), "{step}");
    }

    /// Asserts that Node answers.
    async fn forwards(&self, step: &str, more: &[(&str, &str)], body: &str) {
        let node = recorded(step);
        let got = self.post(more, body, &node).await;
        assert_eq!(got, (node, true), "{step}");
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
        let find = search(json!(4), "x").to_string();
        client.forwards(&step("search"), &[], &find).await;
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
async fn hands_every_other_request_to_node_as_it_came() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let long = "x".repeat(501);
    let list = |id: u64| request(json!(id), "tools/list", None).to_string();
    let read = |id: u64, arguments: Value| call(json!(id), "t3_theme_read", arguments).to_string();
    for (step, body) in [
        (
            "initialized",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
        ),
        ("ping", request(json!(1), "ping", None).to_string()),
        (
            "tools.list.cursor",
            request(json!(3), "tools/list", Some(json!({ "cursor": "x" }))).to_string(),
        ),
        (
            "deferred.search.tooLong",
            search(json!(4), &long).to_string(),
        ),
        ("theme.read.badId", read(10, json!({ "themeId": "No!" }))),
        ("theme.read.badType", read(11, json!({ "themeId": 7 }))),
        (
            "theme.read.unknownArgument",
            read(12, json!({ "theme": "x", "themeId": "scenario-look" })),
        ),
        ("theme.read.arrayArguments", read(13, json!([]))),
        (
            "forwarded",
            call(json!(14), "t3_environment_read", json!({})).to_string(),
        ),
        (
            "tool.unknown",
            call(json!(17), "no_such_tool", json!({})).to_string(),
        ),
        (
            "tool.hidden",
            call(json!(18), "team_read", json!({})).to_string(),
        ),
        (
            "tool.noName",
            request(json!(19), "tools/call", Some(json!({}))).to_string(),
        ),
        (
            "method.unknown",
            request(json!(20), "no/such", None).to_string(),
        ),
        ("body.notJson", "{".to_owned()),
        (
            "body.batch",
            json!([request(json!(21), "tools/list", None)]).to_string(),
        ),
        ("body.notRequest", r#"{"jsonrpc":"2.0","id":22}"#.to_owned()),
        (
            "body.nullId",
            request(Value::Null, "tools/list", None).to_string(),
        ),
        (
            "body.floatId",
            r#"{"jsonrpc":"2.0","id":1.50,"method":"tools/list"}"#.to_owned(),
        ),
    ] {
        session.forwards(step, &[], &body).await;
    }
    for (step, headers) in [
        ("header.contentType", [("content-type", "text/plain")]),
        ("header.accept", [("accept", "application/json")]),
        ("header.version", [(VERSION_HEADER, "2020-01-01")]),
        ("header.otherVersion", [(VERSION_HEADER, "2026-07-28")]),
        ("header.unknownSession", [(SESSION_HEADER, "nobody")]),
        ("header.origin", [("origin", "https://example.com")]),
        (
            "credential.wrong.inSession",
            [("authorization", "Bearer not-a-token")],
        ),
        ("header.accept", [("content-length", "1048577")]),
    ] {
        session.forwards(step, &headers, &list(1)).await;
    }
    let wrong = [("authorization", "Bearer not-a-token")];
    session
        .forwards("credential.wrong.call", &wrong, &read(30, json!({})))
        .await;

    let newer = [(
        "_meta",
        json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28" }),
    )];
    let newer = request(json!(1), "tools/list", Some(newer.into_iter().collect()));
    session.forwards("ping", &[], &newer.to_string()).await;
    let progress = json!({ "_meta": { "progressToken": 1, "claudecode/toolUseId": "a" } });
    let progress = request(json!(1), "tools/list", Some(progress)).to_string();
    assert!(!session.post(&[], &progress, &unasked()).await.1);
}

#[test]
fn a_repeated_header_is_nodes_to_judge() {
    let mut headers = HeaderMap::new();
    for (name, value) in [&PLAIN[..2], &[("content-length", "2")]].concat() {
        headers.append(name, value.parse().unwrap());
    }
    headers.append(VERSION_HEADER, PROTOCOL_VERSION.parse().unwrap());
    assert!(plain(&headers));
    headers.append(VERSION_HEADER, "2020-01-01".parse().unwrap());
    assert!(!plain(&headers));
}

#[tokio::test]
async fn an_ended_session_is_nodes_to_refuse() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let read = call(json!(41), "t3_theme_read", json!({})).to_string();
    let end = [
        ("authorization", "Bearer agent"),
        (SESSION_HEADER, session.id.as_str()),
    ];

    let refused = recorded("credential.wrong");
    let kept = door.send(Method::DELETE, &end, "", &refused).await;
    assert_eq!(kept, (refused, true));
    assert!(!session.post(&[], &read, &unasked()).await.1);

    let ended = recorded("end");
    let answer = door.send(Method::DELETE, &end, "", &ended).await;
    assert_eq!(answer, (ended, true));
    session.forwards("end.call", &[], &read).await;
    let list = request(json!(40), "tools/list", None).to_string();
    session.forwards("end.list", &[], &list).await;
}

#[tokio::test]
async fn a_client_that_goes_while_it_ends_its_session_leaves_it_to_node() {
    let door = Door::new();
    let session = door.open("Bearer agent", "initialize").await;
    let request = HttpRequest::delete(PATH).header(SESSION_HEADER, &session.id);
    let (parts, body) = request.body(Body::empty()).unwrap().into_parts();
    let never = async |_, _| std::future::pending().await;
    let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let ending = door.endpoint.serve(peer, parts, body, never);
    assert!(ending.now_or_never().is_none());
    assert!(!door.endpoint.knows(&session.id));
}

/// Starts `t3_theme_read` as `id`, then sends `then` while Node still thinks about the caller.
async fn meanwhile<T>(
    session: &Session<'_>,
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

    let node = recorded("cancel");
    let message = cancel(json!("wait"));
    let cancelling = session.post(&[], &message, &node);
    let (answer, cancelled) = meanwhile(&session, json!("wait"), cancelling).await;
    assert_eq!(cancelled, (node.clone(), true));
    assert_eq!(answer, recorded("cancelled"));

    // Another request, and one Node did not take from this caller.
    let refused = recorded("credential.wrong");
    for (id, node) in [(json!("1"), &node), (json!(1), &refused)] {
        let message = cancel(id);
        let cancelling = session.post(&[], &message, node);
        let (answer, _) = meanwhile(&session, json!(1), cancelling).await;
        assert!(
            answer
                .body
                .starts_with(r#"{"jsonrpc":"2.0","id":1,"result""#)
        );
    }

    // Also when Node does not say whose request that was.
    let unknown = Session {
        door: &door,
        bearer: "Bearer not-a-token",
        id: session.id.clone(),
    };
    let message = cancel(json!("wait"));
    let cancelling = session.post(&[], &message, &node);
    let (answer, _) = meanwhile(&unknown, json!("wait"), cancelling).await;
    assert_eq!(answer, recorded("cancelled"));

    let end = [(SESSION_HEADER, session.id.as_str())];
    let node = empty(204);
    let ending = door.send(Method::DELETE, &end, "", &node);
    let (answer, _) = meanwhile(&session, json!(1), ending).await;
    assert_eq!(answer, recorded("ended.running"));
    assert!(door.endpoint.sessions().running.is_empty());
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
    let result = door
        .endpoint
        .call(
            &scope,
            "t3_theme_read",
            |_| Box::pin(async { panic!("secret") }),
            Map::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        result,
        r#"{"content":[{"type":"text","text":"Tool execution failed due to an internal server error."}],"isError":true}"#
    );
}

#[tokio::test]
async fn a_peer_link_learns_when_it_expires() {
    let answer = Answer {
        id: "1".to_owned(),
        result: Ok("{}".to_owned()),
        list_changes: 0,
        link_expires_at: Some(4_102_444_800_000),
    };
    let response = respond(answer, None).await;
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

    let client = serde_json::from_value(outside("full-access")).unwrap();
    assert!(Capture::begin(Some(results), &client).is_none());
}

#[test]
fn forgets_the_oldest_session_first() {
    let node = Arc::<NodeCalls>::default();
    let endpoint = McpEndpoint::new(McpHost::new(&node, String::new()));
    for session in 0..=MAX_SESSIONS {
        endpoint.adopt(&session.to_string());
    }
    assert!(!endpoint.knows("0"));
    assert!(endpoint.knows("1"));
    assert_eq!(endpoint.sessions().running.len(), MAX_SESSIONS);
}
