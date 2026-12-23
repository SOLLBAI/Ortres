#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[allow(dead_code)]
mod support;

use ortres_client::composer_dispatch::ComposerDispatchMode;
use ortres_client::connection::{Connection, ConnectionStatus, RpcError};
use ortres_client::thread_commands::{
    CommandError, RequestResponse, StartTurn, StopTurn, ThreadCommands,
};
use serde_json::{Value, json};
use support::{Changes, FakeServer, Socket, TOKEN, connect, within};

const DISPATCH: &str = "orchestration.dispatchCommand";

fn turn() -> StartTurn {
    StartTurn {
        thread_id: "thread".to_owned(),
        text: "chào".to_owned(),
        attachments: Vec::new(),
        title_seed: "chào".to_owned(),
        model_selection: json!({"instanceId": "codex", "model": "m"}),
        mode: ComposerDispatchMode::Auto,
        context: Vec::new(),
        fresh_context: false,
    }
}

async fn connected(server: &mut FakeServer, changes: &Changes, connection: &Connection) -> Socket {
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes
        .until(|| connection.status() == ConnectionStatus::Connected)
        .await;
    socket
}

#[tokio::test]
async fn resends_the_same_command_after_the_socket_drops() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = connected(&mut server, &changes, &connection).await;
    let commands = ThreadCommands::new(&connection);
    let sending = tokio::spawn(async move { commands.start_turn(turn()).await });
    let (_, first) = socket.request(DISPATCH).await;
    drop(socket);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    let (id, second) = socket.request(DISPATCH).await;
    assert_eq!(first, second);
    assert_eq!(first["text"], "chào");
    socket
        .exit(&id, json!({"_tag": "Success", "value": {"sequence": 1}}))
        .await;
    assert_eq!(within(sending).await.unwrap(), Ok(()));
}

#[tokio::test]
async fn reports_the_servers_refusal_and_does_not_resend_it() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let commands = ThreadCommands::new(&connection);
    assert_eq!(
        commands.start_turn(turn()).await,
        Err(CommandError::NotConnected)
    );
    let mut socket = connected(&mut server, &changes, &connection).await;
    let sending = tokio::spawn(async move { commands.start_turn(turn()).await });
    let (id, _) = socket.request(DISPATCH).await;
    let refusal = json!({"message": "Thread is archived."});
    socket
        .exit(
            &id,
            json!({"_tag": "Failure", "cause": [{"_tag": "Fail", "error": refusal}]}),
        )
        .await;
    let result = within(sending).await.unwrap();
    assert_eq!(
        result,
        Err(CommandError::Rpc(RpcError::Fail(
            json!({"message": "Thread is archived."})
        )))
    );
    assert_eq!(result.unwrap_err().to_string(), "Thread is archived.");
}

#[tokio::test]
async fn interrupts_a_run_and_holds_its_queue() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = connected(&mut server, &changes, &connection).await;
    let commands = ThreadCommands::new(&connection);
    let stopping = tokio::spawn(async move {
        commands
            .stop_turn("thread", StopTurn::Run("run".to_owned()))
            .await
    });
    let (id, mut command) = socket.request(DISPATCH).await;
    assert!(command["commandId"].take().is_string());
    assert_eq!(
        command,
        json!({"type": "run.interrupt", "commandId": Value::Null, "threadId": "thread",
            "runId": "run", "holdQueue": true})
    );
    socket
        .exit(&id, json!({"_tag": "Success", "value": {"sequence": 1}}))
        .await;
    assert_eq!(within(stopping).await.unwrap(), Ok(()));
}

#[tokio::test]
async fn a_decision_goes_out_once_even_when_the_socket_drops() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = connected(&mut server, &changes, &connection).await;
    let commands = ThreadCommands::new(&connection);
    let deciding = tokio::spawn(async move {
        let decision = RequestResponse::Approval {
            decision: "accept".to_owned(),
            feedback: None,
        };
        commands.respond("thread", "request", decision).await
    });
    let (_, first) = socket.request(DISPATCH).await;
    assert_eq!(first["type"], "runtime-request.respond");
    assert_eq!(first["requestId"], "request");
    assert_eq!(first["decision"], "accept");
    drop(socket);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    let (id, second) = socket.request(DISPATCH).await;
    assert_eq!(first, second);
    socket
        .exit(&id, json!({"_tag": "Success", "value": {"sequence": 1}}))
        .await;
    assert_eq!(within(deciding).await.unwrap(), Ok(()));
}
