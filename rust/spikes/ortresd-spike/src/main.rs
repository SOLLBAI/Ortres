//! #977 spike: a Rust server that answers `projects.listEntries` over the
//! effect-rpc WebSocket protocol, within a small memory budget. Not for merging.

mod list_entries;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::mpsc;

const SCHEMA_INDEX: &str = include_str!("../../../schema/index.json");

struct State {
    known_tags: HashSet<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let db = arg("--db").ok_or("--db <copy of statev2.sqlite> is required")?;
    if let Some(source) = arg("--copy-from") {
        copy_database(&source, &db)?;
        println!("copied {source} -> {db}");
        return Ok(());
    }
    let port: u16 = arg("--port").map_or(Ok(38978), |p| p.parse())?;

    let connection = Connection::open_with_flags(
        &db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let projects: i64 =
        connection.query_row("SELECT count(*) FROM projection_projects", [], |row| {
            row.get(0)
        })?;

    let index: Vec<Value> = serde_json::from_str(SCHEMA_INDEX)?;
    let known_tags = index
        .iter()
        .filter_map(|m| m.get("method")?.as_str().map(str::to_string))
        .collect();
    let state = Arc::new(State { known_tags });

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .max_blocking_threads(4)
        .build()?;
    runtime.block_on(async move {
        let app = Router::new().route(
            "/ws",
            get(move |upgrade: WebSocketUpgrade| {
                let state = state.clone();
                async move { upgrade_socket(upgrade, state) }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        println!("ortresd-spike listening on 127.0.0.1:{port} ({projects} projects in db)");
        axum::serve(listener, app).await?;
        Ok::<_, std::io::Error>(())
    })?;
    drop(connection);
    Ok(())
}

fn copy_database(source: &str, destination: &str) -> rusqlite::Result<()> {
    let connection = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.execute("VACUUM INTO ?1", [destination])?;
    Ok(())
}

fn upgrade_socket(upgrade: WebSocketUpgrade, state: Arc<State>) -> Response {
    upgrade.on_upgrade(move |socket| serve_socket(socket, state))
}

async fn serve_socket(mut socket: WebSocket, state: Arc<State>) {
    let (replies, mut outbox) = mpsc::unbounded_channel::<Value>();
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                let Some(Ok(message)) = incoming else { break };
                let text = match message {
                    Message::Text(text) => text.to_string(),
                    Message::Binary(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(decoded) = serde_json::from_str::<Value>(&text) else { continue };
                let messages = match decoded {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                for message in messages {
                    handle_message(message, &state, &replies);
                }
            }
            Some(reply) = outbox.recv() => {
                if socket.send(Message::Text(reply.to_string().into())).await.is_err() {
                    break;
                }
            }
        }
    }
}

fn handle_message(message: Value, state: &State, replies: &mpsc::UnboundedSender<Value>) {
    match message.get("_tag").and_then(Value::as_str) {
        Some("Ping") => {
            let _ = replies.send(json!({ "_tag": "Pong" }));
        }
        Some("Request") => {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            let tag = message.get("tag").and_then(Value::as_str).unwrap_or("");
            if tag != "projects.listEntries" {
                let defect = if state.known_tags.contains(tag) {
                    format!("ortresd-spike does not implement {tag}")
                } else {
                    format!("Unknown request tag: {tag}")
                };
                let _ = replies.send(exit_die(id, &defect));
                return;
            }
            let payload = message.get("payload").cloned().unwrap_or(Value::Null);
            let replies = replies.clone();
            tokio::task::spawn_blocking(move || {
                let _ = replies.send(list_entries_exit(id, &payload));
            });
        }
        _ => {}
    }
}

fn list_entries_exit(id: Value, payload: &Value) -> Value {
    let cwd = match payload.get("cwd") {
        Some(Value::String(cwd)) if !cwd.trim().is_empty() => cwd.as_str(),
        Some(Value::String(_)) => {
            return exit_die(id, "Expected a non-blank string\n  at [\"cwd\"]");
        }
        _ => return exit_die(id, "Missing key\n  at [\"cwd\"]"),
    };
    let directory_path = match payload.get("directoryPath") {
        Some(Value::String(path)) => path.as_str(),
        None => {
            return exit_die(
                id,
                "ortresd-spike only implements projects.listEntries with directoryPath",
            );
        }
        Some(_) => return exit_die(id, "Expected string\n  at [\"directoryPath\"]"),
    };
    let exit = match list_entries::list(cwd, directory_path) {
        Ok(value) => json!({ "_tag": "Success", "value": value }),
        Err(error) => json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] }),
    };
    json!({ "_tag": "Exit", "requestId": id, "exit": exit })
}

fn exit_die(id: Value, defect: &str) -> Value {
    json!({
        "_tag": "Exit",
        "requestId": id,
        "exit": { "_tag": "Failure", "cause": [{ "_tag": "Die", "defect": defect }] },
    })
}
