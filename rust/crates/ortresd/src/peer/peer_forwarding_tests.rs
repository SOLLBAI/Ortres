use std::collections::HashSet;
use std::sync::Mutex;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_service::{ProjectThread, ThreadManagementError};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::mcp_invocation_context::{McpCapability, McpThreadCaller};
use crate::peer::peer_mcp_client::tests::{FakeHttp, FakeLinks, header, respond};
use crate::peer::peer_mcp_client::{PeerRequest, PeerResponse, tokio_sleep};

pub const BOX: &str = "environment-box";
pub const HERE: &str = "environment-here";
pub const PARENT: &str = "parent";

/// The threads here: only the calling one.
pub struct Shells(pub Mutex<Value>);

impl Shells {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(json!({
            "id": PARENT,
            "title": "Parent",
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "deletedAt": null,
        }))))
    }
}

impl ThreadAccessReads for Shells {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Value>, OrchestratorError>> {
        let shell = self.0.lock().unwrap().clone();
        async move { Ok(Some(shell).filter(|shell| shell["id"] == thread_id)) }.boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        _input: ProjectThread<'a>,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, std::result::Result<ThreadRecords, ThreadManagementError>> {
        async { Ok(ThreadRecords::default()) }.boxed()
    }
}

pub fn scope(namespace: &str) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: HERE.to_owned(),
        capabilities: HashSet::from([McpCapability::Orchestration]),
        issued_at: 1.0,
        request_namespace: namespace.to_owned(),
        thread: Some(McpThreadCaller {
            thread_id: PARENT.to_owned(),
            provider_session_id: namespace.to_owned(),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        }),
        client: None,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

/// What a tool there says: its result, or the code and message of its failure.
pub type Said = std::result::Result<Value, (&'static str, String)>;

fn body(request: &PeerRequest) -> Value {
    serde_json::from_str(request.body.as_deref().unwrap()).unwrap()
}

fn said(answer: Said) -> PeerResponse {
    let (value, is_error) = match answer {
        Ok(value) => (value, false),
        Err((code, message)) => {
            let tag = "OrchestratorMcpFailure";
            let failure = json!({ "_tag": tag, "code": code, "message": message });
            (failure, true)
        }
    };
    let content = json!([{ "type": "text", "text": value.to_string() }]);
    let result = json!({ "content": content, "isError": is_error });
    let answer = json!({ "jsonrpc": "2.0", "id": 1, "result": result });
    respond(200, &[], &answer.to_string())
}

/// A linked environment, and the calls it got.
pub struct Peer {
    pub links: Arc<FakeLinks>,
    pub http: Arc<FakeHttp>,
    pub shells: Arc<Shells>,
}

impl Peer {
    /// `answer` gets the tool's name and arguments.
    pub fn new(
        answer: impl Fn(&str, &Value) -> BoxFuture<'static, Said> + Send + Sync + 'static,
    ) -> Self {
        let http = FakeHttp::new(move |_, request| {
            let body = body(&request);
            match body["method"].as_str().unwrap() {
                "initialize" => {
                    async { Ok(respond(200, &[("mcp-session-id", "session")], "{}")) }.boxed()
                }
                "tools/call" => {
                    let params = &body["params"];
                    let answer = answer(params["name"].as_str().unwrap(), &params["arguments"]);
                    async move { Ok(said(answer.await)) }.boxed()
                }
                _ => async { Ok(respond(202, &[], "")) }.boxed(),
            }
        });
        Self {
            links: FakeLinks::new("http://127.0.0.1:1", false, i64::MAX),
            http,
            shells: Shells::new(),
        }
    }

    pub fn forwarding(&self) -> PeerForwarding {
        PeerForwarding {
            peers: peer_mcp_client::make(self.links.clone(), self.http.clone(), tokio_sleep()),
            links: self.links.clone(),
            threads: self.shells.clone(),
            now: Arc::new(|| 0),
        }
    }

    /// The tools that were called there, with their arguments.
    pub fn calls(&self) -> Vec<(String, Value)> {
        let requests = self.http.requests.lock().unwrap();
        let bodies = requests.iter().map(body);
        bodies
            .filter(|body| body["method"] == "tools/call")
            .map(|body| {
                let params = &body["params"];
                let name = params["name"].as_str().unwrap().to_owned();
                (name, params["arguments"].clone())
            })
            .collect()
    }
}

fn answering(result: Value) -> Peer {
    Peer::new(move |_, _| {
        let result = result.clone();
        async move { Ok(result) }.boxed()
    })
}

fn waited() -> Value {
    json!({ "threadId": "there", "runId": null, "status": "idle", "timedOut": true })
}

fn read() -> Value {
    json!({
        "thread": {}, "recentRuns": [], "items": [], "nextPosition": null, "hasMore": false,
    })
}

fn sent() -> Value {
    json!({
        "threadId": "there", "messageId": "m", "runId": null, "status": "sent",
        "delivery": "steered",
    })
}

async fn call(peer: &Peer, tool: &str, input: Value) -> Result<Value> {
    let scope = scope("session");
    let forwarding = peer.forwarding();
    forwarding.call(&scope, tool, BOX, arguments(input)).await
}

#[tokio::test]
async fn a_wait_there_ends_before_the_caller_times_out() {
    let peer = answering(waited());
    for (asked, bounded) in [
        (json!({}), 30_000),
        (json!({ "timeoutMs": 600_000 }), 45_000),
        (json!({ "timeoutMs": 0 }), 1),
    ] {
        call(&peer, "t3_thread_wait", asked).await.unwrap();
        let (_, sent) = peer.calls().pop().unwrap();
        assert_eq!(sent, json!({ "timeoutMs": bounded }));
    }
}

#[tokio::test]
async fn a_call_carries_the_caller_and_its_modes_but_not_where_it_goes() {
    let peer = answering(sent());
    peer.shells.0.lock().unwrap()["runtimeMode"] = json!("auto-accept-edits");
    let input = json!({ "environmentId": BOX, "threadId": "there", "message": "Go on." });
    call(&peer, "t3_thread_send", input).await.unwrap();
    let (_, arguments) = peer.calls().pop().unwrap();
    assert_eq!(
        arguments,
        json!({ "threadId": "there", "message": "Go on." })
    );
    let requests = peer.http.requests.lock().unwrap();
    let last = requests.last().unwrap();
    assert_eq!(
        header(last, "t3-mode-limit"),
        Some("auto-accept-edits/default")
    );
    assert!(last.headers.iter().any(|(_, value)| value.contains(PARENT)));
}

#[tokio::test]
async fn two_callers_with_one_retry_key_stay_apart_there() {
    let peer = answering(sent());
    let forwarding = peer.forwarding();
    let mut keys = Vec::new();
    for namespace in ["a", "a", "b"] {
        let input = arguments(json!({ "clientRequestId": "key" }));
        let scope = scope(namespace);
        let sent = forwarding.call(&scope, "t3_thread_send", BOX, input).await;
        sent.unwrap();
        keys.push(peer.calls().pop().unwrap().1["clientRequestId"].clone());
    }
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[0], keys[2]);
    assert!(keys[0].as_str().unwrap().starts_with("fwd:"));
}

#[tokio::test]
async fn nothing_leaves_while_the_setting_is_off() {
    let peer = answering(waited());
    *peer.links.enabled.lock().unwrap() = false;
    let refused = call(&peer, "t3_thread_wait", json!({})).await.unwrap_err();
    assert_eq!(refused, linked_environments_off());
    assert!(peer.http.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn work_that_a_link_started_or_that_may_not_control_threads_goes_nowhere() {
    let peer = answering(waited());
    let mut preview = scope("session");
    preview.capabilities = HashSet::from([McpCapability::Preview]);
    let forwarding = peer.forwarding();
    let refused = forwarding.call(&preview, "t3_thread_wait", BOX, Arguments::new());
    assert_eq!(refused.await.unwrap_err().code, "capability_denied");

    peer.shells.0.lock().unwrap()["linkOrigin"] =
        json!({ "sessionId": "link", "label": "Laptop", "access": "auto" });
    for tool in ["t3_thread_wait", "t3_thread_read", "t3_thread_launch"] {
        let refused = call(&peer, tool, json!({})).await.unwrap_err();
        assert_eq!(refused.code, "capability_denied");
        assert!(refused.message.contains("Laptop"), "{}", refused.message);
        assert!(
            refused.message.contains("use this environment's links"),
            "{}",
            refused.message
        );
    }
    assert!(peer.http.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_launch_above_the_links_access_names_the_link() {
    let launched = json!({
        "threadId": "there", "projectId": "p", "modelSelection": {}, "runId": null,
        "status": "idle",
    });
    let peer = answering(launched);
    let launch = |mode: &str| call(&peer, "t3_thread_launch", json!({ "runtimeMode": mode }));
    let refused = launch("full-access").await.unwrap_err();
    assert_eq!(refused.code, "runtime_mode_escalation_denied");
    assert_eq!(
        refused.message,
        "Linked environment \"Box\" was linked with auto access, so work there cannot run in full-access. Omit runtimeMode to run it at a mode up to auto, or link it again with broader access."
    );
    assert!(peer.calls().is_empty());
    launch("auto").await.unwrap();
    launch("inherit").await.unwrap();

    let files = json!({ "attachments": [{ "id": "upload" }] });
    let refused = call(&peer, "t3_thread_launch", files).await.unwrap_err();
    assert_eq!(refused.code, "invalid_request");
    assert_eq!(peer.calls().len(), 2);
}

#[tokio::test]
async fn a_read_asks_an_older_peer_again_without_the_newest_page() {
    let peer = Peer::new(|_, arguments| {
        let answer = match arguments.get("beforePosition") {
            None => Ok(read()),
            Some(_) => Err((
                "invalid_request",
                "Invalid parameters for tool 't3_thread_read': Unknown argument \"beforePosition\". Accepted arguments: threadId.".to_owned(),
            )),
        };
        async move { answer }.boxed()
    });
    let input = json!({ "threadId": "there" });
    call(&peer, "t3_thread_read", input).await.unwrap();
    let positions: Vec<Value> = peer
        .calls()
        .into_iter()
        .map(|(_, arguments)| arguments["beforePosition"].clone())
        .collect();
    assert_eq!(positions, [json!(NEWEST_POSITION), Value::Null]);

    call(&peer, "t3_thread_read", json!({ "afterPosition": 3 }))
        .await
        .unwrap();
    assert_eq!(peer.calls().len(), 3);
}

#[test]
fn only_a_refusal_of_the_argument_itself_is_asked_again() {
    let refusal = |code: &'static str, message: &str| {
        let message = format!("Invalid parameters for tool 't3_thread_read': {message}");
        refuses_before_position(&failure(code, message))
    };
    let both = "Unknown arguments \"view\", \"beforePosition\". Accepted arguments: threadId.";
    assert!(refusal("invalid_request", both));
    assert!(!refusal("orchestration_error", both));
    let other = "Unknown argument \"view\". Accepted arguments: \"beforePosition\".";
    assert!(!refusal("invalid_request", other));
}

#[tokio::test]
async fn an_answer_without_what_the_tool_returns_is_another_version() {
    let peer = answering(json!({ "threadId": "there" }));
    let refused = call(&peer, "t3_thread_wait", json!({})).await.unwrap_err();
    assert_eq!(refused.code, "orchestration_error");
    assert!(refused.message.contains("Update both environments."));
}
