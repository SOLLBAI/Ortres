//! `kilo serve` hosted here, against a fake server on 127.0.0.1 and a process that only says
//! where that server listens.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_provider::claude_process::ProcessSignal;
use ortres_provider::provider_acp::server_adapter::AcpCallback;
use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use ortres_provider::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    ChildProcessCommand, ChildProcessHandle, ChildProcessSpawner,
};
use ortres_provider::server_mcp_provider_sessions;
use ortres_shared::host_process::{self, RepairedEnvironment};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};

use super::*;

/// No process has this id, so signalling it reaches nothing.
const PID: u32 = 2_000_000_000;
const SESSION: &str = "ses_kilo";

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .unwrap_or_else(|_| panic!("waited for {what}"))
}

/// The fake `kilo serve`: one turn asks for a permission and ends when it is answered.
#[derive(Clone)]
struct Server {
    events: broadcast::Sender<String>,
    requests: Arc<Mutex<Vec<(String, String, Value)>>>,
    prompt: Arc<Mutex<String>>,
}

impl Server {
    fn push(&self, kind: &str, properties: Value) {
        let event = json!({ "type": kind, "properties": properties });
        // Nothing listens before a session has subscribed, and then no test waits for it.
        let _ = self.events.send(format!("data: {event}\n\n"));
    }

    fn message(&self, id: &str, role: &str, parent: Option<&str>, completed: bool) {
        let mut info = json!({ "id": id, "sessionID": SESSION, "role": role });
        info["time"] = if completed {
            json!({ "created": 2, "completed": 3 })
        } else {
            json!({ "created": 1 })
        };
        if let Some(parent) = parent {
            info["parentID"] = json!(parent);
        }
        self.push(
            "message.updated",
            json!({ "sessionID": SESSION, "info": info }),
        );
    }

    fn status(&self, status: &str) {
        let status = json!({ "sessionID": SESSION, "status": { "type": status } });
        self.push("session.status", status);
    }

    fn answer(&self, method: &str, path: &str, body: &Value) -> Value {
        let session = json!({ "id": SESSION, "time": { "created": 1, "updated": 1 } });
        if path.ends_with("/prompt_async") {
            let message = body["messageID"].as_str().unwrap_or("msg_user").to_owned();
            self.message(&message, "user", None, false);
            self.status("busy");
            self.push(
                "permission.asked",
                json!({
                    "id": "per_1",
                    "sessionID": SESSION,
                    "permission": "bash",
                    "patterns": ["ls"],
                    "always": [],
                    "metadata": {},
                }),
            );
            *lock(&self.prompt) = message;
            return Value::Null;
        }
        if method == "POST" && path.contains("per_1") {
            let prompt = lock(&self.prompt).clone();
            self.push(
                "permission.replied",
                json!({ "sessionID": SESSION, "requestID": "per_1", "reply": "once" }),
            );
            self.message("msg_assistant", "assistant", Some(&prompt), true);
            self.status("idle");
            self.push("session.idle", json!({ "sessionID": SESSION }));
            return json!(true);
        }
        match path {
            "/global/health" => json!({ "healthy": true, "version": "7.10.0" }),
            "/session" => session,
            _ if path == format!("/session/{SESSION}") => session,
            _ if path.ends_with("/children") || path.ends_with("/message") => json!([]),
            "/command" => json!([]),
            _ => json!({}),
        }
    }

    async fn serve(self, mut stream: TcpStream) {
        let mut received = Vec::new();
        let mut buffer = [0; 4096];
        let (head, body) = loop {
            let text = String::from_utf8_lossy(&received).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                });
                if body.len() >= length.unwrap_or(0) {
                    break (head.to_owned(), body.to_owned());
                }
            }
            match stream.read(&mut buffer).await {
                Ok(read) if read > 0 => received.extend_from_slice(&buffer[..read]),
                _ => return,
            }
        };
        let mut line = head.split_whitespace();
        let method = line.next().unwrap_or_default().to_owned();
        let target = line.next().unwrap_or_default();
        let path = target.split('?').next().unwrap_or_default().to_owned();
        if path == "/event" {
            let mut events = self.events.subscribe();
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            if stream.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            while let Ok(event) = events.recv().await {
                if stream.write_all(event.as_bytes()).await.is_err() {
                    return;
                }
            }
            return;
        }
        let body: Value = serde_json::from_str(&body).unwrap_or_default();
        lock(&self.requests).push((method.clone(), path.clone(), body.clone()));
        let answer = self.answer(&method, &path, &body).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
            answer.len()
        );
        // A client that stopped reading has its answer already or wants none.
        let _ = stream.write_all(response.as_bytes()).await;
    }

    async fn start() -> (Self, String) {
        let server = Self {
            events: broadcast::Sender::new(64),
            requests: Arc::default(),
            prompt: Arc::default(),
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = server.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(served.clone().serve(stream));
            }
        });
        (server, url)
    }
}

struct Child {
    url: String,
    exited: watch::Sender<bool>,
}

impl ChildProcessHandle for Child {
    fn pid(&self) -> i64 {
        i64::from(PID)
    }

    fn stdout(&self) -> futures::stream::BoxStream<'static, Vec<u8>> {
        let line = format!("opencode server listening on {}\n", self.url);
        futures::stream::once(std::future::ready(line.into_bytes()))
            .chain(futures::stream::pending())
            .boxed()
    }

    fn stderr(&self) -> futures::stream::BoxStream<'static, Vec<u8>> {
        futures::stream::pending().boxed()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i64, String>> {
        let mut exited = self.exited.subscribe();
        async move {
            let _ = exited.wait_for(|exited| *exited).await;
            Ok(1)
        }
        .boxed()
    }

    fn is_running(&self) -> BoxFuture<'static, Result<bool, String>> {
        let running = !*self.exited.borrow();
        std::future::ready(Ok(running)).boxed()
    }

    fn kill(
        &self,
        _signal: ProcessSignal,
        _force_kill_after: Option<Duration>,
    ) -> BoxFuture<'static, Result<(), String>> {
        self.exited.send_replace(true);
        std::future::ready(Ok(())).boxed()
    }
}

#[derive(Default)]
struct Spawner {
    url: String,
    /// The environment of every server start.
    environments: Mutex<Vec<HashMap<String, Option<String>>>>,
    children: Mutex<Vec<Arc<Child>>>,
}

impl ChildProcessSpawner for Spawner {
    fn spawn(
        &self,
        command: ChildProcessCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>> {
        lock(&self.environments).push(command.env.unwrap_or_default().into_iter().collect());
        let child = Arc::new(Child {
            url: self.url.clone(),
            exited: watch::Sender::new(false),
        });
        lock(&self.children).push(Arc::clone(&child));
        std::future::ready(Ok(child as Arc<dyn ChildProcessHandle>)).boxed()
    }
}

struct Watching {
    agents: watch::Sender<Vec<u32>>,
}

struct Watched(watch::Sender<Vec<u32>>, u32);

impl Drop for Watched {
    fn drop(&mut self) {
        let pid = self.1;
        self.0
            .send_modify(|agents| agents.retain(|one| *one != pid));
    }
}

struct Harness {
    host: KiloServeHost,
    server: Server,
    spawner: Arc<Spawner>,
    watching: Arc<Watching>,
    repaired: &'static RepairedEnvironment,
    folder: tempfile::TempDir,
}

async fn harness() -> Harness {
    let (server, url) = Server::start().await;
    let spawner = Arc::new(Spawner {
        url,
        ..Spawner::default()
    });
    let watching = Arc::new(Watching {
        agents: watch::Sender::new(Vec::new()),
    });
    let watched = Arc::clone(&watching);
    let repaired: &'static RepairedEnvironment = Box::leak(Box::new(RepairedEnvironment::new()));
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().to_string_lossy().into_owned();
    let offer: AcpCallback<ProviderContinuationRequest> =
        Arc::new(|_| std::future::ready(()).boxed());
    let host = KiloServeHost::new(KiloServeHostInput {
        paths: ProviderHostPaths {
            cwd: directory.clone(),
            base_dir: directory.clone(),
            state_dir: directory.clone(),
            provider_status_cache_dir: directory.clone(),
            attachments_dir: directory.clone(),
        },
        id_allocator: IdAllocatorV2::default(),
        mcp_sessions: server_mcp_provider_sessions::layer(),
        continuation_requests: offer,
        native_events: None,
        host: OpenCodeProviderHost {
            cwd: directory.clone(),
            base_dir: directory.clone(),
            compatibility: Arc::new(|_, _| None),
            resolve_attachment_path: Arc::new(|_| None),
            resolve_extracted_text_path: None,
        },
        process: KiloProcess {
            spawner: Arc::clone(&spawner) as Arc<dyn ChildProcessSpawner>,
            watch: Some(Arc::new(move |pid| {
                watched.agents.send_modify(|agents| agents.push(pid));
                Box::new(Watched(watched.agents.clone(), pid))
            })),
            agent_scope: Arc::new(ortres_shared::agent_scope::AgentScope),
            platform: host_process::platform().to_owned(),
            home_directory: directory.clone(),
            environment: HashMap::from([("PATH".to_owned(), "/at-start".to_owned())]),
            repaired,
        },
    });
    Harness {
        host,
        server,
        spawner,
        watching,
        repaired,
        folder,
    }
}

fn instance(id: &str, environment: Vec<Value>) -> ProviderDriverCreateInput<AcpRegistrySettings> {
    ProviderDriverCreateInput {
        instance_id: id.to_owned(),
        display_name: None,
        accent_color: None,
        environment,
        enabled: true,
        config: serde_json::from_value(json!({
            "source": "local",
            "commandPath": "kilo",
            "commandArgs": ["acp"],
        }))
        .unwrap(),
        inference_server_id: None,
    }
}

struct Turn {
    session: Arc<dyn ProviderAdapterV2SessionRuntime>,
    events: ProviderAdapterV2EventStream,
    thread: Value,
}

impl Turn {
    async fn until(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        within("an event", async {
            loop {
                let event = self.events.next().await.expect("an event").unwrap();
                let event = serde_json::to_value(event).unwrap();
                if matches(&event) {
                    return event;
                }
            }
        })
        .await
    }
}

/// Opens a session of `instance`, starts a turn and waits for the permission it asks for.
async fn asking(harness: &Harness, instance_id: &str) -> (Turn, Value) {
    let instance = instance(instance_id, Vec::new());
    let adapter = harness.host.adapter(&instance).await.unwrap();
    let selection = json!({ "instanceId": instance_id, "model": "free/coder" });
    let directory = harness.folder.path().to_string_lossy().into_owned();
    let policy = json!({
        "runtimeMode": "approval-required",
        "interactionMode": "default",
        "cwd": directory,
    });
    let opening = adapter.open_session(ProviderAdapterV2OpenSessionInput {
        thread_id: "thread".to_owned(),
        provider_session_id: format!("session-{instance_id}"),
        model_selection: serde_json::from_value(selection.clone()).unwrap(),
        runtime_policy: serde_json::from_value(policy.clone()).unwrap(),
        prompt_suggestions: None,
        resume_from_session: None,
        initial_native_thread_id: None,
        initial_provider_item_identity_version: None,
    });
    let session = within("the session", opening).await.unwrap();
    let events = session.events();
    let ensuring = session.ensure_thread(
        serde_json::from_value(json!({
            "threadId": "thread",
            "modelSelection": selection,
            "runtimePolicy": policy,
        }))
        .unwrap(),
    );
    let thread = json!(within("the thread", ensuring).await.unwrap());
    let turn = json!({
        "appThread": {
            "id": "thread",
            "title": "Kilo",
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": "thread",
            },
        },
        "threadId": "thread",
        "runId": "run:kilo",
        "runOrdinal": 1,
        "providerTurnOrdinal": 1,
        "attemptId": "attempt:kilo",
        "rootNodeId": "node:kilo",
        "providerThread": thread,
        "message": {
            "messageId": "message:kilo",
            "text": "hi",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        },
        "modelSelection": selection,
        "runtimePolicy": policy,
    });
    let starting = session.start_turn(serde_json::from_value(turn).unwrap());
    within("the turn", starting).await.unwrap();
    let mut turn = Turn {
        session,
        events,
        thread,
    };
    let asked = turn
        .until(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "pending"
        })
        .await;
    let request = asked["runtimeRequest"]["id"].clone();
    (turn, request)
}

#[tokio::test]
async fn runs_a_turn_that_asks_a_permission_and_stops_the_server_with_the_host() {
    let harness = harness().await;
    let (mut turn, request) = asking(&harness, "kilo").await;
    // The spawned server is watched for a killed ortresd.
    assert_eq!(*harness.watching.agents.borrow(), [PID]);
    let answer = json!({ "requestId": request, "decision": "accept" });
    let answering = turn
        .session
        .respond_to_runtime_request(serde_json::from_value(answer).unwrap());
    within("the answer", answering).await.unwrap();
    let ended = turn.until(|event| event["type"] == "turn.terminal").await;
    assert_eq!(ended["status"], "completed", "{ended}");
    let replied = lock(&harness.server.requests)
        .iter()
        .any(|(method, path, _)| method == "POST" && path.contains("per_1"));
    assert!(replied);

    within("the session's end", turn.session.close().unwrap()).await;
    within("the server's end", harness.host.close()).await;
    assert!(*lock(&harness.spawner.children)[0].exited.borrow());
    let mut agents = harness.watching.agents.subscribe();
    within("the watch's end", agents.wait_for(Vec::is_empty))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_server_that_dies_ends_the_turn() {
    let harness = harness().await;
    let (mut turn, _) = asking(&harness, "kilo").await;
    lock(&harness.spawner.children)[0].exited.send_replace(true);
    let ended = turn.until(|event| event["type"] == "turn.terminal").await;
    assert_eq!(ended["status"], "failed", "{ended}");
    assert_eq!(turn.thread["driver"], "acpRegistry");
}

#[tokio::test]
async fn each_start_takes_the_environment_node_repaired_last() {
    let harness = harness().await;
    let path = |index: usize| lock(&harness.spawner.environments)[index]["PATH"].clone();
    harness
        .repaired
        .replace([("PATH".to_owned(), "/repaired".to_owned())]);
    let first = asking(&harness, "kilo-one").await;
    assert_eq!(path(0).as_deref(), Some("/repaired"));
    harness
        .repaired
        .replace([("PATH".to_owned(), "/refreshed".to_owned())]);
    let second = asking(&harness, "kilo-two").await;
    assert_eq!(path(1).as_deref(), Some("/refreshed"));
    drop((first, second));
    within("the servers' end", harness.host.close()).await;
}

#[test]
fn the_values_an_instance_sets_itself_win_over_the_repaired_ones() {
    // Node's environment first, then the instance's.
    let environment = [
        json!({ "name": "PATH", "value": "/node" }),
        json!({ "name": "HOME", "value": "/home/node" }),
        json!({ "name": "PATH", "value": "/mine" }),
    ];
    let own = HashMap::from([("PATH".to_owned(), "/mine".to_owned())]);
    assert_eq!(set_by_instance(&environment, "linux"), own);
}

/// Ends the session of `turn` and lets go of it.
async fn ended(turn: Turn) {
    within("the session's end", turn.session.close().unwrap()).await;
    drop(turn);
}

#[tokio::test]
async fn a_host_dropped_without_being_closed_stops_its_server() {
    let harness = harness().await;
    let (turn, _) = asking(&harness, "kilo").await;
    let child = Arc::clone(&lock(&harness.spawner.children)[0]);
    ended(turn).await;
    let Harness { host, .. } = harness;
    drop(host);
    within("the server's end", child.exit_code()).await.unwrap();
}

#[tokio::test]
async fn a_dropped_host_stops_taking_continuation_requests() {
    let mut harness = harness().await;
    // Closed once the host and the task no longer hold the callback.
    let (held, mut released) = tokio::sync::mpsc::channel::<()>(1);
    harness.host.input.continuation_requests = Arc::new(move |_| {
        let _ = &held;
        std::future::ready(()).boxed()
    });
    harness.host.continuations().await;
    let Harness { host, .. } = harness;
    drop(host);
    assert_eq!(within("the task's end", released.recv()).await, None);
}

#[tokio::test]
async fn a_replaced_instance_keeps_its_server_only_while_its_session_is_open() {
    let harness = harness().await;
    let (turn, _) = asking(&harness, "kilo").await;
    let child = Arc::clone(&lock(&harness.spawner.children)[0]);
    let changed = instance("kilo", vec![json!({ "name": "KILO_FLAG", "value": "1" })]);
    harness.host.adapter(&changed).await.unwrap();
    assert!(!*child.exited.borrow());
    ended(turn).await;
    within("the old server's end", child.exit_code())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_new_name_or_colour_keeps_the_adapter() {
    let harness = harness().await;
    let first = harness
        .host
        .adapter(&instance("kilo", Vec::new()))
        .await
        .unwrap();
    let mut renamed = instance("kilo", Vec::new());
    renamed.display_name = Some("Work".to_owned());
    renamed.accent_color = Some("#ff0000".to_owned());
    let second = harness.host.adapter(&renamed).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn the_instances_own_variable_wins_whatever_its_case_on_windows() {
    let environment = [
        json!({ "name": "PATH", "value": "/node" }),
        json!({ "name": "Path", "value": "/mine" }),
    ];
    assert_eq!(
        set_by_instance(&environment, "win32"),
        HashMap::from([("PATH".to_owned(), "/mine".to_owned())])
    );
    assert_eq!(set_by_instance(&environment, "linux"), HashMap::new());
}
