#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Node's side of the socket, played over channels, with a real agent process.

use std::path::Path;

use futures::channel::mpsc as frames;
use ortres_protocol::{
    CallError, Client, ClientOptions, ServerOptions, Subscription, serve_connection,
};
use ortres_provider::provider_core::server_provider_continuation_requests::EffectFuture;
use ortres_provider::server_mcp_provider_sessions::PageInput;
use pretty_assertions::assert_eq;

use super::*;
use crate::acp_registry_host::tests::{is_running, soon, test_process_host, write_agent};

struct Node {
    client: Client,
    socket: tokio::task::JoinHandle<()>,
    folder: tempfile::TempDir,
}

fn tag(method: &str) -> String {
    format!("{PREFIX}{method}")
}

fn node() -> Node {
    let (to_server, from_client) = frames::unbounded::<String>();
    let (to_client, from_server) = frames::unbounded::<String>();
    let router = Arc::new(routes(Router::new(), test_process_host));
    let socket = tokio::spawn(serve_connection(
        from_client,
        to_client,
        router,
        ServerOptions::default(),
    ));
    let (client, driver) = Client::connect(from_server, to_server, ClientOptions::default());
    tokio::spawn(driver);
    Node {
        client,
        socket,
        folder: tempfile::tempdir().unwrap(),
    }
}

async fn next(values: &mut Subscription) -> Value {
    soon(values.next()).await.unwrap().unwrap()
}

/// Skips values until one has this `_tag` or `type`.
async fn until(values: &mut Subscription, kind: &str) -> Value {
    loop {
        let value = next(values).await;
        if value["_tag"] == kind || value["type"] == kind {
            return value;
        }
    }
}

impl Node {
    async fn call(&self, method: &str, payload: Value) -> Result<Value, CallError> {
        soon(self.client.call(&tag(method), payload)).await
    }

    async fn session_call(&self, method: &str, input: Value) -> Result<Value, CallError> {
        let payload = json!({ "providerSessionId": "session", "input": input });
        self.call(method, payload).await
    }

    fn path(&self, name: &str) -> String {
        let path = self.folder.path().join(name);
        path.to_string_lossy().into_owned()
    }

    fn connect_payload(&self) -> Value {
        json!({
            "paths": {
                "cwd": self.path(""),
                "baseDir": self.path(""),
                "stateDir": self.path("state"),
                "providerStatusCacheDir": self.path("cache"),
                "attachmentsDir": self.path("attachments"),
            },
            "selfInvocation": { "command": "/opt/ortres" },
            "legacySubagentThreadIds": [],
            "nativeEvents": false,
        })
    }

    async fn connect(&self) -> Subscription {
        let mut asked = self.client.subscribe(CONNECT, self.connect_payload());
        assert_eq!(next(&mut asked).await, json!({ "_tag": "Connected" }));
        asked
    }

    fn policy(&self) -> Value {
        json!({
            "runtimeMode": "approval-required",
            "interactionMode": "default",
            "cwd": self.folder.path(),
        })
    }

    /// Opens the session `session` and answers what `connect` asks for it.
    async fn open(&self, asked: &mut Subscription) -> Value {
        let agent = write_agent(self.folder.path());
        let opening = self.call(
            "openSession",
            json!({
                "instance": instance(),
                "input": {
                    "threadId": "thread",
                    "providerSessionId": "session",
                    "modelSelection": selection(),
                    "runtimePolicy": self.policy(),
                },
            }),
        );
        let resolving = async {
            let request = until(asked, "Resolve").await;
            assert_eq!(request["settings"]["commandPath"], "/opt/ortres-test/agent");
            assert_eq!(request["environment"]["FROM_NODE"], "yes");
            assert_eq!(request.get("signInId"), None);
            let agent = json!({ "distribution": "local", "spawn": agent });
            self.call("resolved", json!({ "id": request["id"], "agent": agent }))
                .await
                .unwrap();
        };
        let (opened, ()) = tokio::join!(opening, resolving);
        opened.unwrap()
    }

    /// Starts a turn and gives the permission request it stops at.
    async fn start_turn(&self, events: &mut Subscription) -> Value {
        let thread = self
            .session_call(
                "ensureThread",
                json!({
                    "threadId": "thread",
                    "modelSelection": selection(),
                    "runtimePolicy": self.policy(),
                }),
            )
            .await
            .unwrap();
        let turn = json!({
            "appThread": { "id": "thread", "title": "Thread" },
            "threadId": "thread",
            "runId": "run",
            "runOrdinal": 1,
            "providerTurnOrdinal": 1,
            "attemptId": "attempt",
            "rootNodeId": "root-node",
            "providerThread": thread,
            "message": {
                "messageId": "message",
                "text": "Say hello",
                "attachments": [],
                "createdBy": "user",
                "creationSource": "web",
            },
            "modelSelection": selection(),
            "runtimePolicy": self.policy(),
        });
        self.session_call("startTurn", turn).await.unwrap();
        until(events, "runtime_request.updated").await
    }

    fn events(&self) -> Subscription {
        let payload = json!({ "providerSessionId": "session" });
        self.client.subscribe(EVENTS, payload)
    }

    fn agent_pid(&self) -> String {
        let starts = std::fs::read_to_string(Path::new(&self.path("starts"))).unwrap();
        starts.split_whitespace().next().unwrap().to_owned()
    }

    /// The process that started last: the terminal of a terminal sign-in.
    fn last_pid(&self) -> String {
        let starts = std::fs::read_to_string(Path::new(&self.path("starts"))).unwrap();
        starts.split_whitespace().last().unwrap().to_owned()
    }
}

fn selection() -> Value {
    json!({ "instanceId": "instance", "model": "default" })
}

fn instance() -> Value {
    json!({
        "instanceId": "instance",
        "enabled": true,
        "environment": [{ "name": "FROM_NODE", "value": "yes", "sensitive": false }],
        "config": { "source": "local", "commandPath": "/opt/ortres-test/agent" },
    })
}

fn no_session() -> CallError {
    CallError::Fail(json!({
        "_tag": "ProviderAdapterSessionStoppedError",
        "driver": "acpRegistry",
    }))
}

#[tokio::test]
async fn runs_one_turn_with_an_agent_for_node() {
    let node = node();
    let mut asked = node.connect().await;
    let opened = node.open(&mut asked).await;
    assert_eq!(opened["providerSessionId"], "session");
    assert_eq!(opened["driver"], "acpRegistry");
    assert_eq!(opened["hasPendingBackgroundWork"], true);
    assert_eq!(opened["awaitsBackgroundTasks"], false);
    let mut events = node.events();
    let request = node.start_turn(&mut events).await;
    assert_eq!(request["runtimeRequest"]["status"], "pending");
    let response = json!({ "requestId": request["runtimeRequest"]["id"], "decision": "accept" });
    node.session_call("respondToRuntimeRequest", response)
        .await
        .unwrap();
    let ended = until(&mut events, "turn.terminal").await;
    assert_eq!(ended["status"], "completed");

    let state = node.session_call("readSession", Value::Null).await.unwrap();
    assert_eq!(state["providerSessionId"], "session");
    for method in UNSUPPORTED {
        if METHODS.contains(&method) {
            let refused = node.session_call(method, Value::Null).await;
            assert!(matches!(refused, Err(CallError::Die(_))), "{method}");
        }
    }

    let pid = node.agent_pid();
    assert!(is_running(&pid));
    let close = json!({ "providerSessionId": "session" });
    assert_eq!(
        node.call("closeSession", close.clone()).await,
        Ok(json!(true))
    );
    assert!(!is_running(&pid));
    assert_eq!(node.call("closeSession", close).await, Ok(json!(false)));
    let rest = soon(events.collect::<Vec<_>>()).await;
    assert!(rest.iter().all(Result::is_ok), "{rest:?}");
}

#[tokio::test]
async fn stops_the_agent_when_the_socket_drops_in_a_turn() {
    let node = node();
    let mut asked = node.connect().await;
    node.open(&mut asked).await;
    let mut events = node.events();
    node.start_turn(&mut events).await;
    let pid = node.agent_pid();
    assert!(is_running(&pid));
    node.socket.abort();
    soon(async {
        while is_running(&pid) {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test]
async fn refuses_unknown_sessions_and_a_second_connection() {
    let node = node();
    assert_eq!(
        node.call("getCapabilities", json!({ "instance": instance() }))
            .await,
        Err(CallError::Die(json!(format!("{CONNECT} is not open"))))
    );
    let asked = node.connect().await;
    let again = soon(
        node.client
            .subscribe(CONNECT, node.connect_payload())
            .next(),
    )
    .await;
    let already = CallError::Die(json!(format!("{CONNECT} is already open")));
    assert_eq!(again, Some(Err(already)));

    assert_eq!(
        node.session_call("startTurn", json!({})).await,
        Err(no_session())
    );
    assert_eq!(soon(node.events().next()).await, Some(Err(no_session())));
    let answered = node
        .call("getCapabilities", json!({ "instance": instance() }))
        .await
        .unwrap();
    assert_eq!(answered["unsupportedMethods"], json!(UNSUPPORTED));
    assert_eq!(answered["supportsSharedProcesses"], json!(false));
    assert!(answered["capabilities"]["sessions"].is_object());
    // No value of the payload may come back in an error.
    let secret = json!({ "threadId": "thread", "authorizationHeader": "Bearer secret" });
    assert_eq!(
        node.call("setMcpSession", secret).await,
        Err(CallError::Die(json!(
            "Invalid payload for internal.acpRegistry.setMcpSession"
        )))
    );
    drop(asked);
}

#[tokio::test]
async fn gives_node_the_reason_an_agent_does_not_open() {
    let node = node();
    let mut asked = node.connect().await;
    let input = json!({
        "threadId": "thread",
        "providerSessionId": "session",
        "modelSelection": selection(),
        "runtimePolicy": node.policy(),
    });
    let opening = node.call(
        "openSession",
        json!({ "instance": instance(), "input": input }),
    );
    let refusing = async {
        let request = until(&mut asked, "Resolve").await;
        let error = json!({ "reason": "runner_unavailable", "detail": "No runner." });
        node.call("resolved", json!({ "id": request["id"], "error": error }))
            .await
            .unwrap();
    };
    let (opened, ()) = tokio::join!(opening, refusing);
    let Err(CallError::Fail(error)) = opened else {
        panic!("the session must not open: {opened:?}");
    };
    assert_eq!(error["_tag"], "ProviderAdapterOpenSessionError");
    assert_eq!(error["providerSessionId"], "session");
}

fn asked() -> (Arc<Asked>, mpsc::UnboundedReceiver<Value>) {
    let (requests, sent) = mpsc::unbounded_channel();
    let asked = Asked {
        requests,
        next_id: AtomicU64::new(1),
        resolving: Mutex::default(),
        continuations: Mutex::default(),
    };
    (Arc::new(asked), sent)
}

fn connection(asked: Arc<Asked>, folder: &Path) -> Current {
    let payload = ConnectPayload {
        paths: ConnectPaths {
            cwd: folder.to_string_lossy().into_owned(),
            base_dir: String::new(),
            state_dir: String::new(),
            provider_status_cache_dir: String::new(),
            attachments_dir: String::new(),
        },
        self_invocation: ConnectSelfInvocation {
            command: String::new(),
            entrypoint: None,
        },
        legacy_subagent_thread_ids: HashSet::new(),
        native_events: false,
    };
    let requests = asked.requests.clone();
    let mut connection = Connection::new(payload, test_process_host(), requests);
    connection.asked = asked;
    Arc::new(Mutex::new(Some(Arc::new(connection))))
}

#[tokio::test]
async fn lets_node_dispatch_a_continuation_while_it_is_current() {
    let folder = tempfile::tempdir().unwrap();
    let (asked, mut sent) = asked();
    let current = connection(Arc::clone(&asked), folder.path());
    let exits = Arc::<Mutex<Vec<Option<Value>>>>::default();
    let seen = Arc::clone(&exits);
    let mut request =
        ProviderContinuationRequest::new("thread", "provider-thread", "acpRegistry", None);
    request.message_id = Some("message".to_owned());
    request.dispatch_if_current = Some(Arc::new(move |effect: EffectFuture<DispatchExit>| {
        let seen = Arc::clone(&seen);
        Box::pin(async move {
            let exit = effect.await;
            lock(&seen).push(exit.as_ref().ok().cloned());
            Some(exit)
        })
    }));
    asked.offer(request);
    assert_eq!(
        sent.recv().await,
        Some(json!({
            "_tag": "ContinuationRequest",
            "id": 1,
            "threadId": "thread",
            "providerThreadId": "provider-thread",
            "driver": "acpRegistry",
            "detail": null,
            "dispatchIfCurrent": true,
            "clearIfCurrent": false,
            "onRunEndedWithoutStarting": false,
            "messageId": "message",
        }))
    );

    let mut dispatch = dispatch_continuation(&current, json!({ "id": 1 }));
    let started = soon(dispatch.next()).await.unwrap().unwrap();
    assert_eq!(started, [json!({ "_tag": "Current" })]);
    let connection = connected(&current).unwrap();
    let done = json!({ "id": 1, "value": "run" });
    connection
        .call("continuationDispatched", done)
        .await
        .unwrap();
    assert!(soon(dispatch.next()).await.is_none());
    assert_eq!(*lock(&exits), [Some(json!("run"))]);

    let release = json!({ "id": 1 });
    connection
        .call("releaseContinuation", release)
        .await
        .unwrap();
    let mut gone = dispatch_continuation(&current, json!({ "id": 1 }));
    assert!(matches!(
        soon(gone.next()).await,
        Some(Err(Failure::Die(_)))
    ));
}

#[tokio::test]
async fn sends_no_value_for_a_stale_continuation() {
    let folder = tempfile::tempdir().unwrap();
    let (asked, _sent) = asked();
    let current = connection(Arc::clone(&asked), folder.path());
    let mut request =
        ProviderContinuationRequest::new("thread", "provider-thread", "acpRegistry", None);
    request.dispatch_if_current = Some(Arc::new(|_| Box::pin(ready(None))));
    asked.offer(request);
    let mut dispatch = dispatch_continuation(&current, json!({ "id": 1 }));
    assert!(soon(dispatch.next()).await.is_none());
}

#[tokio::test]
async fn takes_back_the_page_of_an_interrupted_publish() {
    let folder = tempfile::tempdir().unwrap();
    let current = connection(asked().0, folder.path());
    let connection = connected(&current).unwrap();
    let reference = json!({ "attachmentId": "page", "title": "Page", "height": 400 });
    let render = json!({
        "threadId": "thread",
        "html": "<p>Page</p>",
        "title": "Page",
        "height": 400,
        "reference": reference,
    });
    let taken = || {
        let input = PageInput {
            html: Some(json!("<p>Page</p>")),
            title: Some(json!("Page")),
            height: Some(json!(400)),
            ..PageInput::default()
        };
        let sessions = &connection.mcp_sessions;
        sessions.take_html_render("thread", &input, None)
    };
    let record = || connection.call("recordHtmlRender", render.clone());
    record().await.unwrap();
    assert_eq!(taken().unwrap().attachment_id, "page");

    record().await.unwrap();
    let take = json!({ "threadId": "thread", "reference": reference });
    connection.call("takeHtmlRender", take).await.unwrap();
    assert!(taken().is_none());
}

/// Waits for a `session/prompt` it ends only when cancelled, asks for a page before it signs in
/// with `agent-login`, and reads one line in the terminal that `--login` opens.
const INTERACTIVE_AGENT: &str = r#"
const fs = require("fs");
fs.appendFileSync(STARTS, process.pid + "\n");
const lines = require("readline").createInterface({ input: process.stdin });
if (process.argv.includes("--login")) {
  process.on("SIGHUP", () => {});
  process.stdout.write("code:\n");
  lines.once("line", (line) => process.exit(line.trim() === "right" ? 0 : 1));
} else {
  const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
  let prompt;
  let signIn;
  lines.on("line", (line) => {
    const { id, method, result } = JSON.parse(line);
    if (method === "initialize") {
      send({ id, result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [
        { id: "agent-login", name: "Agent login" },
        { id: "terminal-login", name: "Terminal login", type: "terminal", args: ["--login"] },
      ] } });
    } else if (method === "authenticate") {
      signIn = id;
      send({ id: "page", method: "elicitation/create", params: { mode: "url", requestId: id,
        elicitationId: "consent", url: "https://example.com/sign-in", message: "Sign in" } });
    } else if (method === "session/new") {
      send({ id, result: { sessionId: "native-session" } });
    } else if (method === "session/prompt") {
      prompt = id;
      send({ id: "permission", method: "session/request_permission", params: {
        sessionId: "native-session",
        toolCall: { toolCallId: "tool-1", title: "Terminal", kind: "execute", status: "pending" },
        options: [{ optionId: "allow-once", name: "Allow once", kind: "allow_once" }] } });
    } else if (method === "session/cancel") {
      send({ id: prompt, result: { stopReason: "cancelled" } });
    } else if (method === undefined && signIn !== undefined) {
      send(result && result.action === "accept"
        ? { id: signIn, result: {} }
        : { id: signIn, error: { code: -32000, message: "The page was not opened." } });
    }
  });
  setInterval(() => {}, 1000);
}
"#;

impl Node {
    fn interactive_agent(&self) -> Value {
        let starts = json!(self.path("starts")).to_string();
        let script = self.path("interactive.cjs");
        std::fs::write(&script, INTERACTIVE_AGENT.replace("STARTS", &starts)).unwrap();
        json!({
            "command": "node",
            "args": [script],
            "cwd": self.folder.path(),
            "shell": false,
        })
    }

    async fn stop_sign_in(&self) {
        let stopped = self.call("signInStop", json!({ "signInId": "sign-in" }));
        assert_eq!(stopped.await, Ok(Value::Null));
    }

    /// Answers the next `Resolve` with the interactive agent.
    async fn resolve_interactive(&self, asked: &mut Subscription) {
        let request = until(asked, "Resolve").await;
        let agent = json!({ "distribution": "local", "spawn": self.interactive_agent() });
        self.call("resolved", json!({ "id": request["id"], "agent": agent }))
            .await
            .unwrap();
    }

    fn sign_in(&self, method_id: &str) -> Subscription {
        let environment: HashMap<String, String> = std::env::vars().collect();
        self.client.subscribe(
            SIGN_IN,
            json!({
                "signInId": "sign-in",
                "instanceId": "instance",
                "settings": { "source": "local", "commandPath": "/opt/ortres-test/agent" },
                "cwd": self.folder.path(),
                "environment": environment,
                "methodId": method_id,
            }),
        )
    }

    async fn answer_sign_in(&self, interaction_id: &str, response: Value) {
        let answer = json!({
            "signInId": "sign-in",
            "interactionId": interaction_id,
            "response": response,
        });
        self.call("signInRespond", answer).await.unwrap();
    }
}

/// Reads up to the terminal's question.
async fn until_code(sign_in: &mut Subscription) {
    loop {
        let step = next(sign_in).await;
        let output = step["interaction"]["output"].as_str().unwrap_or_default();
        if output.contains("code:") {
            return;
        }
    }
}

/// The values after the answer, up to the end of a sign-in.
async fn rest_of(sign_in: Subscription) -> Vec<Result<Value, CallError>> {
    soon(sign_in.collect::<Vec<_>>()).await
}

#[tokio::test]
async fn signs_in_once_the_user_agrees_to_the_page() {
    for action in ["accept", "decline"] {
        let node = node();
        let mut asked = node.connect().await;
        let mut sign_in = node.sign_in("agent-login");
        node.resolve_interactive(&mut asked).await;
        let step = next(&mut sign_in).await;
        assert_eq!(
            step["interaction"],
            json!({
                "type": "browser",
                "id": "consent",
                "url": "https://example.com/sign-in",
                "requiresConsent": true,
            })
        );
        node.answer_sign_in("consent", json!({ "type": "browser", "action": action }))
            .await;
        let rest = rest_of(sign_in).await;
        if action == "accept" {
            assert!(rest.iter().all(Result::is_ok), "{rest:?}");
        } else {
            let Some(Err(CallError::Fail(error))) = rest.last() else {
                panic!("a declined page must fail the sign-in: {rest:?}");
            };
            assert_eq!(error["_tag"], "ProviderSetupError");
            assert_eq!(
                error["detail"],
                "The ACP agent could not complete sign-in. The page was not opened."
            );
        }
    }
}

#[tokio::test]
async fn runs_a_terminal_sign_in_with_what_the_user_types() {
    let node = node();
    let mut asked = node.connect().await;
    let mut sign_in = node.sign_in("terminal-login");
    node.resolve_interactive(&mut asked).await;
    until_code(&mut sign_in).await;
    let typed = json!({ "type": "terminal", "data": "right\r" });
    node.answer_sign_in("terminal", typed).await;
    let rest = rest_of(sign_in).await;
    assert!(rest.iter().all(Result::is_ok), "{rest:?}");
}

#[tokio::test]
async fn ends_the_agent_of_a_sign_in_node_gives_up() {
    let node = node();
    let mut asked = node.connect().await;
    let mut sign_in = node.sign_in("agent-login");
    node.resolve_interactive(&mut asked).await;
    next(&mut sign_in).await;
    let pid = node.agent_pid();
    assert!(is_running(&pid));
    drop(sign_in);
    soon(async {
        while is_running(&pid) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let late = json!({
        "signInId": "sign-in",
        "interactionId": "consent",
        "response": { "type": "browser", "action": "accept" },
    });
    assert_eq!(
        node.call("signInRespond", late).await,
        Err(CallError::Die(json!("No such sign-in runs")))
    );
}

#[tokio::test]
async fn answers_a_stop_once_the_agent_of_the_sign_in_is_gone() {
    let node = node();
    let mut asked = node.connect().await;
    let mut sign_in = node.sign_in("agent-login");
    node.resolve_interactive(&mut asked).await;
    next(&mut sign_in).await;
    let pid = node.agent_pid();
    assert!(is_running(&pid));
    drop(sign_in);
    node.stop_sign_in().await;
    assert!(!is_running(&pid));
    // Nothing is left to stop.
    node.stop_sign_in().await;
}

#[tokio::test]
async fn answers_a_stop_once_the_terminal_of_the_sign_in_is_gone() {
    let node = node();
    let mut asked = node.connect().await;
    let mut sign_in = node.sign_in("terminal-login");
    node.resolve_interactive(&mut asked).await;
    until_code(&mut sign_in).await;
    let pid = node.last_pid();
    assert_ne!(pid, node.agent_pid());
    assert!(is_running(&pid));
    drop(sign_in);
    node.stop_sign_in().await;
    assert!(!is_running(&pid));
}

#[tokio::test]
async fn names_the_sign_in_an_agent_is_resolved_for_and_stops_it_meanwhile() {
    let node = node();
    let mut asked = node.connect().await;
    let sign_in = node.sign_in("agent-login");
    let request = until(&mut asked, "Resolve").await;
    assert_eq!(request["signInId"], "sign-in");
    drop(sign_in);
    node.stop_sign_in().await;
}

#[tokio::test]
async fn stops_a_running_turn_when_node_interrupts_it() {
    let node = node();
    let mut asked = node.connect().await;
    let opening = node.call(
        "openSession",
        json!({
            "instance": instance(),
            "input": {
                "threadId": "thread",
                "providerSessionId": "session",
                "modelSelection": selection(),
                "runtimePolicy": node.policy(),
            },
        }),
    );
    let (opened, ()) = tokio::join!(opening, node.resolve_interactive(&mut asked));
    opened.unwrap();
    let mut events = node.events();
    let thread = node
        .session_call(
            "ensureThread",
            json!({
                "threadId": "thread",
                "modelSelection": selection(),
                "runtimePolicy": node.policy(),
            }),
        )
        .await
        .unwrap();
    let turn = json!({
        "appThread": { "id": "thread", "title": "Thread" },
        "threadId": "thread",
        "runId": "run",
        "runOrdinal": 1,
        "providerTurnOrdinal": 1,
        "attemptId": "attempt",
        "rootNodeId": "root-node",
        "providerThread": thread,
        "message": {
            "messageId": "message",
            "text": "Work",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        },
        "modelSelection": selection(),
        "runtimePolicy": node.policy(),
    });
    node.session_call("startTurn", turn).await.unwrap();
    let mut provider_turn = None;
    loop {
        let event = next(&mut events).await;
        if event["type"] == "provider_turn.updated" {
            provider_turn = event["providerTurn"]["id"].as_str().map(str::to_owned);
        }
        if event["type"] == "runtime_request.updated" {
            break;
        }
    }
    let stop = json!({ "providerThread": thread, "providerTurnId": provider_turn });
    node.session_call("interruptTurn", stop).await.unwrap();
    let ended = until(&mut events, "turn.terminal").await;
    assert_eq!(ended["status"], "interrupted");
}
