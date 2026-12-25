#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::collections::HashMap;
use std::future::ready;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::agent_scope::AgentScope;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use super::{AcpSharedProcesses, MAX_SESSIONS_PER_SHARED_PROCESS, launch_key};
use crate::acp_client_handlers::AcpConnectionClient;
use crate::acp_connection::AcpConnectionOptions;
use crate::acp_connection::tests::{Peer, pipes, within};
use crate::provider_acp::server_adapter::AcpClientInfo;
use crate::provider_acp::server_adapter::acp_completed_turn_should_terminalize_tool::AcpSharedProcessPoolArgs;
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpSharedProcessPool as _, AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::acp_session_scope::{AcpScope, lock};
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::{AcpError, AcpRoutedSessionCallbacks};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_acp_session_runtime::connection::{
    AcpAgentProcess, AcpConnectionHooks, AcpRuntimeConnection, CloseDetached,
};
use crate::server_acp_session_runtime::spawn::{AcpNewSessionLauncher, AcpProcessHost};

struct FakeProcess;

impl AcpAgentProcess for FakeProcess {
    fn enrich_exit_error(&self, error: AcpError) -> BoxFuture<'_, AcpError> {
        ready(error).boxed()
    }

    fn kill(&self) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }

    fn terminate_process_group(
        &self,
    ) -> BoxFuture<'_, Result<(), AcpProcessGroupTerminationError>> {
        ready(Ok(())).boxed()
    }
}

/// One process the pool started, with the agent's side of its pipes.
struct Agent {
    options: AcpSessionRuntimeOptions,
    peer: Peer,
    stopped: Arc<AtomicBool>,
}

fn exited() -> AcpError {
    AcpError::process_exited(Some(19), None, Some(42), None)
}

/// `spawnAcpConnection` on in-memory pipes.
async fn connect(hooks: AcpConnectionHooks) -> (AcpRuntimeConnection, Peer, Arc<AtomicBool>) {
    let (stdout, stdin, peer) = pipes();
    let (scope, on_termination) = (hooks.scope.clone(), hooks.on_termination);
    let acp = Arc::new(AcpConnectionClient::make(
        stdout,
        stdin,
        AcpConnectionOptions {
            termination_error: Some(Arc::new(|| ready(exited()).boxed())),
            on_incoming_request: hooks.on_incoming_request,
            on_outgoing_response_failure: hooks.on_outgoing_response_failure,
            on_outgoing_response: hooks.on_outgoing_response,
            on_termination: Some(Arc::new(move |error| {
                let closing = CloseDetached(scope.clone());
                let on_termination = Arc::clone(&on_termination);
                Box::pin(async move {
                    let _closing = closing;
                    on_termination(error).await;
                })
            })),
            ..AcpConnectionOptions::default()
        },
    ));
    let stopped = Arc::new(AtomicBool::new(false));
    let (client, stop) = (Arc::clone(&acp), Arc::clone(&stopped));
    hooks
        .scope
        .add_finalizer(async move {
            client.close().await;
            stop.store(true, Ordering::SeqCst);
        })
        .await;
    let connection = AcpRuntimeConnection {
        acp,
        process: Arc::new(FakeProcess),
        stderr_failure: AcpDeferred::new(),
        route: None,
        shared_process_key: None,
        initialize_state: None,
    };
    (connection, peer, stopped)
}

fn args(isolate_directories: bool) -> AcpSharedProcessPoolArgs {
    AcpSharedProcessPoolArgs {
        name: "test".to_owned(),
        isolate_directories,
    }
}

fn pool(isolate_directories: bool) -> (Arc<AcpSharedProcesses>, mpsc::UnboundedReceiver<Agent>) {
    let (opened, agents) = mpsc::unbounded_channel();
    let pool = AcpSharedProcesses::with_opener(
        args(isolate_directories),
        Arc::new(move |options, _, hooks| {
            let opened = opened.clone();
            Box::pin(async move {
                let (connection, peer, stopped) = connect(hooks).await;
                let agent = Agent {
                    options,
                    peer,
                    stopped,
                };
                assert!(opened.send(agent).is_ok());
                Ok(connection)
            })
        }),
    );
    (Arc::new(pool), agents)
}

fn host() -> AcpProcessHost {
    AcpProcessHost {
        process_watch: None,
        platform: ortres_shared::host_process::platform().to_owned(),
        home_directory: "/home/agent-owner".to_owned(),
        environment: HashMap::new(),
        new_session: AcpNewSessionLauncher {
            program: "setsid".to_owned(),
            args: Vec::new(),
        },
        agent_scope: Arc::new(AgentScope),
        linux_cgroup_controller: None,
        posix_process_tree_controller: None,
        windows_process_tree_terminator: None,
    }
}

fn options(cwd: &str) -> AcpSessionRuntimeOptions {
    AcpSessionRuntimeOptions {
        agent_scope_thread_id: Some("thread-1".to_owned()),
        ..AcpSessionRuntimeOptions::new(
            AcpSpawnInput {
                command: "agent".to_owned(),
                args: vec!["acp".to_owned()],
                cwd: cwd.to_owned(),
                env: None,
                extend_env: None,
                shell: None,
            },
            AcpClientInfo {
                name: "t3-code-test".to_owned(),
                title: None,
                version: "0.0.0".to_owned(),
            },
        )
    }
}

const HERE: &str = "/work/here";
const ELSEWHERE: &str = "/work/elsewhere";

struct Session {
    connection: AcpRuntimeConnection,
    scope: AcpScope,
    updates: mpsc::UnboundedReceiver<Value>,
    terminations: mpsc::UnboundedReceiver<AcpError>,
}

impl Session {
    fn key(&self) -> &str {
        self.connection.shared_process_key.as_deref().unwrap()
    }

    fn claim(&self, session_id: &str) {
        let route = self.connection.route.as_ref().unwrap();
        route.claim(&json!({ "sessionId": session_id }));
    }

    async fn text(&mut self) -> String {
        let update = within(self.updates.recv()).await.unwrap();
        let text = update["update"]["content"]["text"].as_str().unwrap();
        format!("{}:{text}", update["sessionId"].as_str().unwrap())
    }
}

/// A session whose update handler queues what it gets.
async fn try_session(pool: &AcpSharedProcesses, cwd: &str) -> Result<Session, AcpError> {
    let scope = AcpScope::make();
    let (terminated, terminations) = mpsc::unbounded_channel();
    let callbacks = AcpRoutedSessionCallbacks {
        on_incoming_request: None,
        on_outgoing_response: None,
        on_outgoing_response_failure: None,
        on_termination: Arc::new(move |error| {
            let _ = terminated.send(error);
            Box::pin(ready(()))
        }),
    };
    let connection = pool
        .acquire(&options(cwd), &host(), &scope, callbacks)
        .await?;
    let (queue, updates) = mpsc::unbounded_channel();
    let route = connection.route.as_ref().unwrap();
    route
        .handlers
        .handle_session_update(Arc::new(move |update| {
            let _ = queue.send(update);
            Box::pin(ready(Ok(())))
        }));
    Ok(Session {
        connection,
        scope,
        updates,
        terminations,
    })
}

async fn session(pool: &AcpSharedProcesses, cwd: &str) -> Session {
    within(try_session(pool, cwd)).await.unwrap()
}

fn chunk(session_id: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": "message-1",
                "content": { "type": "text", "text": text },
            },
        },
    })
}

fn read_file(id: u64, session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "fs/read_text_file",
        "params": { "sessionId": session_id, "path": "/a.txt" },
    })
}

fn ask_permission(id: u64, session_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "toolCall": { "toolCallId": "tool-1", "title": "Run" },
            "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
        },
    })
}

// AcpSessionRuntime.sharedProcess.test.ts:140, without the runtime's part
#[tokio::test]
async fn routes_each_sessions_traffic_to_it_on_one_process() {
    let (pool, mut agents) = pool(true);
    let mut a = session(&pool, HERE).await;
    let mut b = session(&pool, ELSEWHERE).await;
    let mut agent = agents.try_recv().unwrap();
    assert!(agents.try_recv().is_err());
    assert_eq!(a.key(), b.key());
    let neutral = std::env::temp_dir().to_string_lossy().into_owned();
    assert_eq!(agent.options.cwd, neutral);
    assert_eq!(agent.options.spawn.cwd, neutral);
    assert_eq!(agent.options.agent_scope_thread_id, None);

    a.claim("a");
    b.claim("b");
    for (session, name) in [(&a, "a"), (&b, "b")] {
        let handlers = &session.connection.route.as_ref().unwrap().handlers;
        handlers.handle_read_text_file(Arc::new(move |_, _| {
            Box::pin(ready(Ok(json!({ "content": name }))))
        }));
        handlers.handle_request_permission(Arc::new(move |_, _| {
            let outcome = json!({ "outcome": "selected", "optionId": name });
            Box::pin(ready(Ok(json!({ "outcome": outcome }))))
        }));
    }
    for text in ["1", "2", "3"] {
        agent.peer.send(&chunk("b", text));
        agent.peer.send(&chunk("a", text));
    }
    for text in ["1", "2", "3"] {
        assert_eq!(a.text().await, format!("a:{text}"));
        assert_eq!(b.text().await, format!("b:{text}"));
    }
    assert!(a.updates.try_recv().is_err() && b.updates.try_recv().is_err());
    for (id, name) in [(1, "b"), (2, "a")] {
        agent.peer.send(&read_file(id, name));
        let answer = agent.peer.recv().await;
        assert_eq!(answer["id"], id);
        assert_eq!(answer["result"]["content"], name);
        agent.peer.send(&ask_permission(id + 10, name));
        let answer = agent.peer.recv().await;
        assert_eq!(answer["result"]["outcome"]["optionId"], name);
    }

    // One session closing leaves the process to the other.
    within(a.scope.close()).await;
    agent.peer.send(&chunk("b", "4"));
    assert_eq!(b.text().await, "b:4");
    assert!(!agent.stopped.load(Ordering::SeqCst));
    let key = b.key().to_owned();
    within(b.scope.close()).await;
    assert!(agent.stopped.load(Ordering::SeqCst));
    assert!(!pool.can_join(&key, "/work/third"));

    // The last session leaving stopped the process; the next session starts a new one.
    let c = session(&pool, HERE).await;
    assert!(agents.try_recv().is_ok());
    assert_ne!(c.key(), key);
    assert!(b.terminations.try_recv().is_err());
}

// AcpSessionRuntime.sharedProcess.test.ts:183
#[tokio::test]
async fn never_puts_two_sessions_of_one_directory_on_the_same_process() {
    let (pool, mut agents) = pool(true);
    let first = session(&pool, HERE).await;
    assert!(!pool.can_join(first.key(), HERE));
    assert!(!pool.can_join(first.key(), "/work/x/../HERE/"));
    assert!(pool.can_join(first.key(), ELSEWHERE));
    let same_directory = session(&pool, HERE).await;
    assert_ne!(same_directory.key(), first.key());
    let elsewhere = session(&pool, ELSEWHERE).await;
    assert_eq!(elsewhere.key(), first.key());
    assert!(pool.can_join(first.key(), ELSEWHERE));
    assert!(agents.try_recv().is_ok() && agents.try_recv().is_ok());
    assert!(agents.try_recv().is_err());

    // The folder is free again once its session has left.
    within(first.scope.close()).await;
    assert!(pool.can_join(elsewhere.key(), HERE));
}

// AcpSessionRuntime.sharedProcess.test.ts:207
#[tokio::test]
async fn puts_two_sessions_of_one_directory_on_one_process_when_told_to() {
    let (pool, mut agents) = pool(false);
    let first = session(&pool, HERE).await;
    assert!(pool.can_join(first.key(), HERE));
    let second = session(&pool, HERE).await;
    assert_eq!(second.key(), first.key());
    assert!(agents.try_recv().is_ok());
    assert!(agents.try_recv().is_err());
}

#[tokio::test]
async fn a_process_takes_no_more_than_its_limit() {
    let (pool, mut agents) = pool(false);
    let first = session(&pool, HERE).await;
    let mut others = Vec::new();
    for _ in 1..MAX_SESSIONS_PER_SHARED_PROCESS {
        others.push(session(&pool, HERE).await);
    }
    assert!(others.iter().all(|other| other.key() == first.key()));
    assert!(!pool.can_join(first.key(), HERE));
    assert_ne!(session(&pool, HERE).await.key(), first.key());
    assert!(agents.try_recv().is_ok() && agents.try_recv().is_ok());
    assert!(agents.try_recv().is_err());
}

#[tokio::test]
async fn a_waiting_initialize_does_not_block_the_pool() {
    let (pool, mut agents) = pool(true);
    let first = session(&pool, HERE).await;
    let mut agent = agents.try_recv().unwrap();
    let acp = Arc::clone(&first.connection.acp);
    let initializing = tokio::spawn(async move {
        acp.agent()
            .initialize(json!({ "protocolVersion": 1 }))
            .await
    });
    let request = agent.peer.recv().await;
    assert_eq!(request["method"], "initialize");

    let (second, third) = tokio::join!(session(&pool, ELSEWHERE), session(&pool, "/work/third"));
    assert!(!initializing.is_finished());
    for other in [&second, &third] {
        assert_eq!(other.key(), first.key());
        assert!(Arc::ptr_eq(
            other.connection.initialize_state.as_ref().unwrap(),
            first.connection.initialize_state.as_ref().unwrap(),
        ));
    }
    agent.peer.send(&json!({
        "jsonrpc": "2.0",
        "id": request["id"],
        "result": { "protocolVersion": 1, "agentCapabilities": {} },
    }));
    assert!(within(initializing).await.unwrap().is_ok());
}

#[tokio::test]
async fn sessions_that_arrive_together_wait_for_one_process() {
    let (opened, mut agents) = mpsc::unbounded_channel();
    let gate = Arc::new(Semaphore::new(0));
    let release = Arc::clone(&gate);
    let pool = AcpSharedProcesses::with_opener(
        args(true),
        Arc::new(move |_, _, hooks| {
            let (opened, gate) = (opened.clone(), Arc::clone(&gate));
            Box::pin(async move {
                gate.acquire().await.unwrap().forget();
                let (connection, peer, _) = connect(hooks).await;
                assert!(opened.send(peer).is_ok());
                Ok(connection)
            })
        }),
    );
    let opening = async { tokio::join!(session(&pool, HERE), session(&pool, ELSEWHERE)) };
    let (sessions, ()) = tokio::join!(opening, async { release.add_permits(2) });
    assert_eq!(sessions.0.key(), sessions.1.key());
    assert!(agents.try_recv().is_ok());
    assert!(agents.try_recv().is_err());
}

#[tokio::test]
async fn a_dead_process_tells_every_session_and_is_freed() {
    let (pool, mut agents) = pool(true);
    let mut a = session(&pool, HERE).await;
    let mut b = session(&pool, ELSEWHERE).await;
    let mut agent = agents.try_recv().unwrap();
    let key = a.key().to_owned();
    let (client, router) = {
        let state = lock(&pool.0.state);
        let shared = &state.processes.values().next().unwrap()[0];
        (
            Arc::downgrade(&shared.connection.acp),
            shared.router.probe(),
        )
    };

    agent.peer.end_input();
    for session in [&mut a, &mut b] {
        assert_eq!(within(session.terminations.recv()).await, Some(exited()));
    }
    assert!(!pool.can_join(&key, "/work/third"));
    let next = session(&pool, "/work/third").await;
    assert_ne!(next.key(), key);
    assert!(agents.try_recv().is_ok());

    for session in [a, b] {
        within(session.scope.close()).await;
    }
    within(async {
        while client.strong_count() + router.strong_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(agent.stopped.load(Ordering::SeqCst));
    // The sessions of the dead process do not count against the new one.
    assert!(pool.can_join(next.key(), HERE));
}

#[tokio::test]
async fn the_client_and_the_router_are_freed_after_the_last_session() {
    let (pool, mut agents) = pool(true);
    let session = session(&pool, HERE).await;
    let agent = agents.try_recv().unwrap();
    let client = Arc::downgrade(&session.connection.acp);
    let router: Weak<dyn Send + Sync> = lock(&pool.0.state).processes.values().next().unwrap()[0]
        .router
        .probe();
    within(session.scope.close()).await;
    assert!(agent.stopped.load(Ordering::SeqCst));
    drop(session);
    within(async {
        while client.strong_count() + router.strong_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_slow_session_does_not_delay_another_one() {
    let (pool, mut agents) = pool(true);
    let mut slow = session(&pool, HERE).await;
    let mut quick = session(&pool, ELSEWHERE).await;
    slow.claim("slow");
    quick.claim("quick");
    let mut agent = agents.try_recv().unwrap();
    // The slow session works through its queue one permit at a time.
    let work = Arc::new(Semaphore::new(0));
    let permits = Arc::clone(&work);
    let slow_reader = tokio::spawn(async move {
        let mut seen = Vec::new();
        for _ in 0..50 {
            let text = slow.text().await;
            permits.acquire().await.unwrap().forget();
            seen.push(text);
        }
        seen
    });
    let route = quick.connection.route.as_ref().unwrap();
    route.handlers.handle_read_text_file(Arc::new(|_, _| {
        Box::pin(ready(Ok(json!({ "content": "quick" }))))
    }));
    for index in 0..50 {
        agent.peer.send(&chunk("slow", &index.to_string()));
        agent.peer.send(&chunk("quick", &index.to_string()));
    }
    agent.peer.send(&read_file(7, "quick"));
    for index in 0..50 {
        assert_eq!(quick.text().await, format!("quick:{index}"));
    }
    assert_eq!(agent.peer.recv().await["result"]["content"], "quick");
    assert!(!slow_reader.is_finished());
    work.add_permits(50);
    let expected: Vec<_> = (0..50).map(|index| format!("slow:{index}")).collect();
    assert_eq!(within(slow_reader).await.unwrap(), expected);
}

#[tokio::test]
async fn a_failed_start_stops_what_was_started_and_the_next_one_can_work() {
    let failing = Arc::new(AtomicBool::new(true));
    let scopes = Arc::new(Mutex::new(Vec::new()));
    let (fails, seen) = (Arc::clone(&failing), Arc::clone(&scopes));
    let pool = AcpSharedProcesses::with_opener(
        args(true),
        Arc::new(move |_, _, hooks| {
            lock(&seen).push(hooks.scope.clone());
            let fails = fails.load(Ordering::SeqCst);
            Box::pin(async move {
                if fails {
                    return Err(AcpError::spawn(Some("agent"), "ENOENT"));
                }
                Ok(connect(hooks).await.0)
            })
        }),
    );
    let error = within(try_session(&pool, HERE)).await.err();
    assert_eq!(error, Some(AcpError::spawn(Some("agent"), "ENOENT")));
    assert!(lock(&scopes)[0].is_closed());
    failing.store(false, Ordering::SeqCst);
    let started = session(&pool, HERE).await;
    assert!(started.key().ends_with("#2"));
    assert!(!lock(&scopes)[1].is_closed());
}

#[tokio::test]
async fn a_start_that_is_given_up_stops_the_process() {
    let scopes = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&scopes);
    let pool = AcpSharedProcesses::with_opener(
        args(true),
        Arc::new(move |_, _, hooks| {
            lock(&seen).push(hooks.scope.clone());
            Box::pin(std::future::pending())
        }),
    );
    let mut opening = Box::pin(try_session(&pool, HERE));
    assert!(futures::poll!(opening.as_mut()).is_pending());
    drop(opening);
    let scope = lock(&scopes)[0].clone();
    within(async {
        while !scope.is_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(pool.0.opening.try_lock().is_ok());
}

#[tokio::test]
async fn a_process_that_ends_while_it_starts_is_not_kept() {
    let (opened, mut agents) = mpsc::unbounded_channel();
    let pool = AcpSharedProcesses::with_opener(
        args(true),
        Arc::new(move |_, _, hooks| {
            let opened = opened.clone();
            Box::pin(async move {
                let scope = hooks.scope.clone();
                let (connection, mut peer, _) = connect(hooks).await;
                peer.end_input();
                while !scope.is_closed() {
                    tokio::task::yield_now().await;
                }
                assert!(opened.send(peer).is_ok());
                Ok(connection)
            })
        }),
    );
    let first = session(&pool, HERE).await;
    assert!(!pool.can_join(first.key(), ELSEWHERE));
    let refused = first.connection.acp.agent().initialize(json!({}));
    assert_eq!(within(refused).await, Err(exited()));
    let second = session(&pool, ELSEWHERE).await;
    assert_ne!(second.key(), first.key());
    assert!(agents.try_recv().is_ok() && agents.try_recv().is_ok());
}

#[test]
fn the_key_is_stable_and_shows_no_launch_value() {
    let with_env = |cwd: &str, env: &[(&str, &str)]| {
        let mut options = options(cwd);
        options.spawn.env = Some(
            env.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<HashMap<_, _>>(),
        );
        options
    };
    let env = [("API_KEY", "launch-secret"), ("B", "1"), ("C", "2")];
    let mut reversed = env;
    reversed.reverse();
    let key = launch_key("acp:kilo", &with_env(HERE, &env));
    let hash = key.strip_prefix("acp:kilo:").unwrap();
    assert_eq!(hash.len(), 16);
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    for _ in 0..20 {
        assert_eq!(launch_key("acp:kilo", &with_env(ELSEWHERE, &reversed)), key);
    }
    let mut capable = with_env(HERE, &env);
    capable.client_capabilities = Some(json!({ "terminal": true }));
    let mut renamed = with_env(HERE, &env);
    renamed.client_info.version = "0.0.1".to_owned();
    for other in [with_env(HERE, &env[..2]), capable, renamed] {
        assert_ne!(launch_key("acp:kilo", &other), key);
    }
}

#[test]
fn the_pool_is_found_behind_the_runtime_option() {
    let pool: AcpSharedProcessPoolRef = super::make_shared_process_pool(args(true));
    assert!(AcpSharedProcesses::from_ref(&pool).is_some());
}
