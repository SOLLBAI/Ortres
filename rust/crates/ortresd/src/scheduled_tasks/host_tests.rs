#![allow(clippy::expect_used, clippy::panic)]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::owned_tables::testing::{HEAD, tables_expecting};
use ortres_forge::node_calls::ChunkStream;
use ortres_protocol::message::{Exit, FromServer};
use ortres_protocol::server::Session;
use ortres_store::migrations::{MIGRATION_ENTRIES, run_migration_module};
use pretty_assertions::assert_eq;

/// Node's subscription, answering each request with what `answer` makes of it.
fn node_answering(answer: impl Fn(&str, &Value) -> Value + Send + 'static) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests: ChunkStream = node.subscribe();
    let answers = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let value = answer(
                    request["tag"].as_str().unwrap_or_default(),
                    &request["payload"],
                );
                let id = request["id"].as_u64().unwrap_or_default();
                answers.answer(id, Exit::Success(value));
            }
        }
    });
    node
}

/// The launch and send payloads, which OrtresdDispatch.test.ts decodes with Node's schemas.
fn dispatch_fixture(op: &str) -> Value {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../fixtures/scheduled_dispatch.json"))
            .expect("fixture");
    fixture[op].clone()
}

/// A launch payload with the fixture's task and run in place of this run's generated ids.
fn with_fixed_ids(mut input: Value) -> Value {
    let command = input["commandId"].as_str().expect("command").to_owned();
    let message = format!(
        "scheduled-task-message:{}",
        &command["scheduled-task:".len()..]
    );
    assert_eq!(input["initialMessage"]["messageId"], message);
    let fixed = dispatch_fixture("launch");
    input["commandId"] = fixed["commandId"].clone();
    for key in ["messageId", "scheduledTaskId"] {
        input["initialMessage"][key] = fixed["initialMessage"][key].clone();
    }
    input
}

fn threads_in_node() -> FindLocalThreads {
    Arc::new(|| None)
}

/// The threads of this process: it notes each launch, and answers once `gate` lets it.
struct ThreadsHere {
    launched: tokio::sync::mpsc::UnboundedSender<ThreadLaunchInput>,
    gate: tokio::sync::Semaphore,
}

type Launched = tokio::sync::mpsc::UnboundedReceiver<ThreadLaunchInput>;

fn threads_here(answers: usize) -> (Arc<ThreadsHere>, FindLocalThreads, Launched) {
    let (launched, launches) = tokio::sync::mpsc::unbounded_channel();
    let here = Arc::new(ThreadsHere {
        launched,
        gate: tokio::sync::Semaphore::new(answers),
    });
    let found = Arc::clone(&here);
    let local = Arc::new(move || Some(Arc::clone(&found) as Arc<dyn LocalThreads>));
    (here, local, launches)
}

impl LocalThreads for ThreadsHere {
    fn launch(
        self: Arc<Self>,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'static, Result<String, String>> {
        async move {
            self.launched.send(input).expect("the test listens");
            self.gate.acquire().await.expect("open").forget();
            Ok("thread-1".to_owned())
        }
        .boxed()
    }

    fn send(
        self: Arc<Self>,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'static, Result<(), SendFailure>> {
        future::ready(Err(SendFailure::ThreadNotFound(input.thread_id))).boxed()
    }
}

fn inputs(node: Arc<NodeCalls>) -> NodeInputs {
    let connection = rusqlite::Connection::open_in_memory().expect("database");
    NodeInputs {
        node,
        sql: SqlClient::new(connection),
        local: threads_in_node(),
        runtime: Handle::current(),
    }
}

fn send(fresh_context: bool) -> ThreadManagementSendInput {
    ThreadManagementSendInput {
        project_id: "p".to_owned(),
        command_id: "c".to_owned(),
        thread_id: "t".to_owned(),
        message_id: "m".to_owned(),
        scheduled_task_id: Some("s".to_owned()),
        sender_thread_id: None,
        linked_sender: None,
        text: "Do it".to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        mode: ortres_orchestration::thread_management_service::ThreadManagementSendMode::Queue,
        fresh_context,
        output_schema: None,
        created_by: "user".to_owned(),
        creation_source: "web".to_owned(),
    }
}

#[tokio::test]
async fn a_send_takes_node_s_refusal_as_node_words_it() {
    let inputs = inputs(node_answering(|tag, payload| {
        assert_eq!(tag, "orchestrationDispatch");
        assert_eq!(payload["op"], "scheduledTaskSend");
        let mut expected = dispatch_fixture("send");
        if payload["input"].get("freshContext").is_some() {
            expected["freshContext"] = json!(true);
        }
        assert_eq!(payload["input"], expected);
        match payload["input"].get("freshContext") {
            Some(_) => json!({ "ok": { "error": "gone", "notFound": true } }),
            None => json!({ "ok": {} }),
        }
    }));
    assert_eq!(inputs.send_to_thread(send(false)).await, Ok(()));
    assert_eq!(
        inputs.send_to_thread(send(true)).await,
        Err(SendFailure::ThreadNotFound("gone".to_owned()))
    );
}

#[tokio::test]
async fn a_secret_node_refuses_is_its_message() {
    let inputs = inputs(node_answering(|_, payload| {
        if payload["ref"] == "known" {
            json!({ "secret": "s3cret" })
        } else {
            json!({ "error": "used" })
        }
    }));
    assert_eq!(inputs.consume("known", "p").await, Ok("s3cret".to_owned()));
    assert_eq!(inputs.consume("other", "p").await, Err("used".to_owned()));
}

#[tokio::test]
async fn leaves_a_newer_database_to_node() {
    let tables = tables_expecting(HEAD - 1);
    let host = Host {
        hosted: OnceCell::const_new(),
    };
    let refused = host
        .activate(&tables.owned, Arc::default(), threads_in_node(), &json!({}))
        .await;
    assert_eq!(
        refused,
        Err(Failure::Die(
            json!({ "_tag": "OrtresdDefer", "reason": "db" })
        ))
    );
    assert!(host.get().is_none());
}

#[test]
fn reads_the_webhook_request_node_sends() {
    let request = webhook_request(&json!({
        "hookId": "h", "token": "t", "method": "POST", "path": "/api/hooks/h",
        "query": "a=1", "headers": { "content-type": "text/plain" },
        "body": "aGk", "bodyText": "hi", "relayDeliveryId": "d",
    }))
    .expect("request");
    assert_eq!(request.body, b"hi");
    assert_eq!(request.relay_delivery_id.as_deref(), Some("d"));
    assert_eq!(request.received_at, None);
}

/// Node's end of the socket, answered by hand so that a test decides when a tick runs.
struct StandIn {
    calls: Arc<NodeCalls>,
    requests: ChunkStream,
    queued: VecDeque<Value>,
    /// Ticks that asked whether Node is there and were not told yet.
    waiting_ticks: Vec<u64>,
}

impl StandIn {
    fn new() -> Self {
        let calls = Arc::new(NodeCalls::default());
        let requests = calls.subscribe();
        Self {
            calls,
            requests,
            queued: VecDeque::new(),
            waiting_ticks: Vec::new(),
        }
    }

    /// Subscribes again, which fails what was waiting on the old socket.
    fn reconnect(&mut self) {
        self.requests = self.calls.subscribe();
        self.queued.clear();
        self.waiting_ticks.clear();
    }

    async fn next(&mut self) -> Value {
        loop {
            if let Some(request) = self.queued.pop_front() {
                return request;
            }
            let batch = self.requests.next().await.expect("open").expect("batch");
            self.queued.extend(batch);
        }
    }

    fn answer(&self, id: u64, value: Value) {
        self.calls.answer(id, Exit::Success(value));
    }

    /// Holds back a tick and answers a question about a project or the origin. A dispatch is
    /// the test's to answer.
    fn take(&mut self, request: Value) -> Option<Value> {
        let id = request["id"].as_u64().expect("id");
        match request["tag"].as_str().expect("tag") {
            "scheduledTaskReady" => self.waiting_ticks.push(id),
            "scheduledTaskProjectFolder" => {
                self.answer(id, json!({ "scratch": false, "nonGit": false }));
            }
            "scheduledTaskWebhookOrigin" => self.answer(id, json!({})),
            _ => return Some(request),
        }
        None
    }

    /// Waits until both tick loops are asking again, so that neither is in the middle of one.
    async fn both_ticks_waiting(&mut self) {
        while self.waiting_ticks.len() < 2 {
            let request = self.next().await;
            assert_eq!(self.take(request), None);
        }
    }

    fn let_ticks_run(&mut self) {
        for id in std::mem::take(&mut self.waiting_ticks) {
            self.answer(id, json!(true));
        }
    }

    /// Answers the questions of the service until `event`. It may not dispatch meanwhile.
    async fn answering_until<T>(&mut self, event: impl Future<Output = T>) -> T {
        tokio::pin!(event);
        loop {
            tokio::select! {
                done = &mut event => return done,
                request = self.next() => assert_eq!(self.take(request), None),
            }
        }
    }

    async fn dispatched(&mut self) -> Value {
        loop {
            let request = self.next().await;
            if let Some(dispatch) = self.take(request) {
                return dispatch;
            }
        }
    }
}

/// A database file with every migration, as Node leaves it.
fn database() -> (tempfile::TempDir, Arc<OwnedTables>, rusqlite::Connection) {
    let folder = tempfile::tempdir().expect("folder");
    let path = folder.path().join("statev2.sqlite");
    let connection = rusqlite::Connection::open(&path).expect("open");
    connection
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")
        .expect("wal");
    for (id, _) in MIGRATION_ENTRIES {
        run_migration_module(*id, &connection).expect("migration");
    }
    let head = MIGRATION_ENTRIES.last().expect("a migration").0;
    connection
        .execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS effect_sql_migrations (
               migration_id INTEGER PRIMARY KEY NOT NULL,
               created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP, name VARCHAR(255) NOT NULL
             );
             INSERT INTO effect_sql_migrations (migration_id, name) VALUES ({head}, 'head');"
        ))
        .expect("ledger");
    let owned = Arc::new(OwnedTables::default());
    owned.set_location(path, head);
    (folder, owned, connection)
}

fn new_host() -> Host {
    Host {
        hosted: OnceCell::const_new(),
    }
}

/// Activates a host and gives it one task whose time has come. No tick has run yet.
async fn host_with_a_due_task(
    node: &mut StandIn,
    owned: &OwnedTables,
    database: &rusqlite::Connection,
    local: FindLocalThreads,
) -> Host {
    let host = new_host();
    host.activate(owned, Arc::clone(&node.calls), local, &json!({}))
        .await
        .expect("activated");
    node.both_ticks_waiting().await;
    let input = rpc::read_upsert(&json!({
        "title": "Nightly check",
        "prompt": "Run the check.",
        "enabled": true,
        "schedule": { "type": "interval", "everyMs": 3_600_000 },
        "projectId": "project-1",
        "workspaceStrategy": { "type": "root" },
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
    }))
    .expect("a valid task");
    let hosted = host.get().expect("active");
    let upsert = hosted.run(async move |service| rpc::upsert(&service, input).await);
    let stored = node.answering_until(upsert).await;
    stored.expect("ran").expect("stored");
    make_due(database);
    host
}

fn make_due(database: &rusqlite::Connection) {
    database
        .execute(
            "UPDATE scheduled_tasks SET next_run_at = '2020-01-01T00:00:00.000Z'",
            [],
        )
        .expect("due");
}

/// `(status, error, runs)` of the one task.
fn last_run(database: &rusqlite::Connection) -> (String, Option<String>, i64) {
    database
        .query_row(
            "SELECT last_run_status, last_run_error, run_count FROM scheduled_tasks",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("task")
}

#[tokio::test]
async fn a_due_task_is_launched_once_and_its_result_stored() {
    let (_folder, owned, database) = database();
    let mut node = StandIn::new();
    let _host = host_with_a_due_task(&mut node, &owned, &database, threads_in_node()).await;

    node.let_ticks_run();
    let launch = node.dispatched().await;
    assert_eq!(launch["tag"], "orchestrationDispatch");
    assert_eq!(launch["payload"]["op"], "scheduledTaskLaunch");
    let sent = with_fixed_ids(launch["payload"]["input"].clone());
    assert_eq!(sent, dispatch_fixture("launch"));
    assert_eq!(last_run(&database).0, "running");
    node.answer(
        launch["id"].as_u64().expect("id"),
        json!({ "ok": { "threadId": "thread-1" } }),
    );

    // Two more full ticks of each loop, neither of which may ask for anything else.
    for _ in 0..2 {
        node.both_ticks_waiting().await;
        node.let_ticks_run();
    }
    node.both_ticks_waiting().await;
    assert_eq!(last_run(&database), ("succeeded".to_owned(), None, 1));
}

#[tokio::test]
async fn does_nothing_and_hands_requests_back_before_it_is_activated() {
    let host = new_host();
    assert!(host.get().is_none());

    // The routes use the server's host, which no test activates.
    let scopes = Arc::new(vec!["orchestration:operate".to_owned()]);
    let router = crate::methods::with_scheduled_tasks(Router::new(), &scopes);
    let mut session = Session::new(Arc::new(router), Vec::new());
    let immediate = session.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": "scheduledTasks.delete",
        "payload": { "id": "scheduled-task:one" }, "headers": [],
    }));
    assert!(immediate.is_empty(), "{immediate:?}");
    let FromServer::Exit { exit, .. } = session.next().await else {
        panic!("an exit");
    };
    assert_eq!(
        exit,
        Exit::die(json!({ "_tag": "OrtresdDefer", "reason": "db" }))
    );
}

#[tokio::test]
async fn a_launch_node_never_answers_is_recorded_once_at_the_next_start() {
    let (_folder, owned, database) = database();
    let mut node = StandIn::new();
    let _host = host_with_a_due_task(&mut node, &owned, &database, threads_in_node()).await;
    node.let_ticks_run();
    let launch = node.dispatched().await;
    assert_eq!(launch["payload"]["op"], "scheduledTaskLaunch");

    // Node goes away: the launch is left unanswered and the run stays as it is.
    drop(node);
    assert_eq!(last_run(&database).0, "running");

    let interrupted = (
        "failed".to_owned(),
        Some("Run was interrupted by a server restart.".to_owned()),
        1,
    );
    let updated_at = || -> String {
        database
            .query_row("SELECT updated_at FROM scheduled_tasks", [], |row| {
                row.get(0)
            })
            .expect("updated")
    };
    new_host()
        .activate(&owned, Arc::default(), threads_in_node(), &json!({}))
        .await
        .expect("the next start");
    assert_eq!(last_run(&database), interrupted);
    let recorded_at = updated_at();

    new_host()
        .activate(&owned, Arc::default(), threads_in_node(), &json!({}))
        .await
        .expect("the start after it");
    assert_eq!(last_run(&database), interrupted);
    assert_eq!(updated_at(), recorded_at);
}

#[tokio::test]
async fn a_launch_whose_answer_is_lost_is_asked_again_and_recorded_once() {
    let (_folder, owned, database) = database();
    let mut node = StandIn::new();
    let _host = host_with_a_due_task(&mut node, &owned, &database, threads_in_node()).await;
    node.let_ticks_run();
    let first = node.dispatched().await;

    // The socket goes before the answer, and Node comes back.
    node.reconnect();
    let again = node.dispatched().await;
    assert_eq!(again["payload"], first["payload"]);
    node.answer(
        again["id"].as_u64().expect("id"),
        json!({ "ok": { "threadId": "thread-1" } }),
    );

    for _ in 0..2 {
        node.both_ticks_waiting().await;
        node.let_ticks_run();
    }
    node.both_ticks_waiting().await;
    assert_eq!(last_run(&database), ("succeeded".to_owned(), None, 1));
}

/// Lets the ticks run until none of them can still be about to start something.
async fn two_ticks(node: &mut StandIn) {
    for _ in 0..2 {
        node.both_ticks_waiting().await;
        node.let_ticks_run();
    }
    node.both_ticks_waiting().await;
}

#[tokio::test]
async fn threads_that_run_here_are_not_asked_of_node() {
    let (_folder, owned, database) = database();
    let mut node = StandIn::new();
    let (_here, local, mut launches) = threads_here(1);
    let _host = host_with_a_due_task(&mut node, &owned, &database, local).await;

    // The stand-in fails the test when a tick asks Node for anything else.
    two_ticks(&mut node).await;
    let launch = with_fixed_ids(launch_payload(&launches.recv().await.expect("a launch")));
    assert_eq!(launch, dispatch_fixture("launch"));
    assert!(launches.try_recv().is_err());
    assert_eq!(last_run(&database), ("succeeded".to_owned(), None, 1));
}

#[tokio::test]
async fn a_send_to_a_thread_that_runs_here_keeps_why_it_was_refused() {
    let (_here, local, _launches) = threads_here(0);
    let inputs = NodeInputs {
        local,
        ..inputs(Arc::default())
    };
    assert_eq!(
        inputs.send_to_thread(send(false)).await,
        Err(SendFailure::ThreadNotFound("t".to_owned()))
    );
}

#[tokio::test]
async fn a_stop_waits_for_the_run_under_way_and_starts_no_other() {
    let (_folder, owned, database) = database();
    let mut node = StandIn::new();
    let (here, local, mut launches) = threads_here(0);
    let host = host_with_a_due_task(&mut node, &owned, &database, local).await;
    node.let_ticks_run();
    let launched = node.answering_until(launches.recv()).await;
    launched.expect("a launch");

    let mut stopping = Box::pin(host.stop());
    assert!((&mut stopping).now_or_never().is_none());
    here.gate.add_permits(1);
    node.answering_until(stopping).await;
    assert_eq!(last_run(&database), ("succeeded".to_owned(), None, 1));

    make_due(&database);
    two_ticks(&mut node).await;
    assert!(launches.try_recv().is_err());

    // The next start, on which Node runs the threads again, finds the task still due.
    let mut node = StandIn::new();
    let next = new_host();
    next.activate(
        &owned,
        Arc::clone(&node.calls),
        threads_in_node(),
        &json!({}),
    )
    .await
    .expect("the next start");
    node.both_ticks_waiting().await;
    node.let_ticks_run();
    let launch = node.dispatched().await;
    assert_eq!(launch["payload"]["op"], "scheduledTaskLaunch");
    node.answer(
        launch["id"].as_u64().expect("id"),
        json!({ "ok": { "threadId": "thread-2" } }),
    );
    two_ticks(&mut node).await;
    assert_eq!(last_run(&database), ("succeeded".to_owned(), None, 2));
}

/// The answers of a server without Node whose threads run once `ready` says so. `waiting` hears of
/// each tick.
fn alone(ready: Arc<AtomicBool>, waiting: Arc<AtomicUsize>) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    node.answer_here(Box::new(move |tag, _| {
        if tag != "scheduledTaskReady" {
            return None;
        }
        waiting.fetch_add(1, Ordering::SeqCst);
        let ready = ready.load(Ordering::SeqCst);
        ready.then(|| future::ready(Ok(Value::Null)).boxed())
    }));
    node
}

#[tokio::test]
async fn a_due_task_waits_for_the_threads_and_then_runs_once() {
    let (_folder, owned, database) = database();
    // Written by an earlier server, as a save here asks the threads about the project.
    let mut node = StandIn::new();
    let earlier = host_with_a_due_task(&mut node, &owned, &database, threads_in_node()).await;
    drop((earlier, node));
    let task_id: String = database
        .query_row("SELECT task_id FROM scheduled_tasks", [], |row| row.get(0))
        .expect("task");

    let (ready, ticks) = (Arc::new(AtomicBool::new(false)), Arc::default());
    let (_here, found, mut launches) = threads_here(1);
    let local: FindLocalThreads = {
        let ready = Arc::clone(&ready);
        Arc::new(move || {
            if ready.load(Ordering::SeqCst) {
                found()
            } else {
                None
            }
        })
    };
    let host = new_host();
    let node = alone(Arc::clone(&ready), Arc::clone(&ticks));
    host.activate(&owned, node, local, &json!({}))
        .await
        .expect("activated");
    let several_ticks = async || {
        let until = ticks.load(Ordering::SeqCst) + 6;
        while ticks.load(Ordering::SeqCst) < until {
            tokio::time::sleep(TICK).await;
        }
    };
    several_ticks().await;
    let untouched = ("never".to_owned(), None, 0);
    assert_eq!(last_run(&database), untouched);

    let hosted = host.get().expect("active");
    let by_hand = hosted
        .run(async move |service| service.run_now(&task_id).await.map(|_| ()))
        .await
        .expect("ran");
    assert_eq!(
        by_hand.expect_err("refused").message,
        "Scheduled tasks are not ready yet. Try again shortly."
    );
    assert_eq!(last_run(&database), untouched);
    assert!(launches.try_recv().is_err());

    ready.store(true, Ordering::SeqCst);
    launches.recv().await.expect("a launch");
    while last_run(&database).0 == "running" {
        tokio::time::sleep(TICK).await;
    }
    several_ticks().await;
    assert!(launches.try_recv().is_err());
    assert_eq!(last_run(&database), ("succeeded".to_owned(), None, 1));
}
