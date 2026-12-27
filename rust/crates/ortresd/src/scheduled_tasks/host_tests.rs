#![allow(clippy::expect_used, clippy::panic)]
use std::collections::VecDeque;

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

fn inputs(node: Arc<NodeCalls>) -> NodeInputs {
    let connection = rusqlite::Connection::open_in_memory().expect("database");
    NodeInputs {
        node,
        sql: SqlClient::new(connection),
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
        .activate(&tables.owned, Arc::default(), &json!({}))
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
) -> Host {
    let host = new_host();
    host.activate(owned, Arc::clone(&node.calls), &json!({}))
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
    tokio::pin!(upsert);
    loop {
        tokio::select! {
            done = &mut upsert => {
                done.expect("ran").expect("stored");
                break;
            }
            request = node.next() => assert_eq!(node.take(request), None),
        }
    }
    database
        .execute(
            "UPDATE scheduled_tasks SET next_run_at = '2020-01-01T00:00:00.000Z'",
            [],
        )
        .expect("due");
    host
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
    let _host = host_with_a_due_task(&mut node, &owned, &database).await;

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
    let _host = host_with_a_due_task(&mut node, &owned, &database).await;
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
        .activate(&owned, Arc::default(), &json!({}))
        .await
        .expect("the next start");
    assert_eq!(last_run(&database), interrupted);
    let recorded_at = updated_at();

    new_host()
        .activate(&owned, Arc::default(), &json!({}))
        .await
        .expect("the start after it");
    assert_eq!(last_run(&database), interrupted);
    assert_eq!(updated_at(), recorded_at);
}

#[tokio::test]
async fn a_launch_whose_answer_is_lost_is_asked_again_and_recorded_once() {
    let (_folder, owned, database) = database();
    let mut node = StandIn::new();
    let _host = host_with_a_due_task(&mut node, &owned, &database).await;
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
