//! The loopback listener the Node server dials back into, so it can call what
//! ortresd owns (apps/server/src/ortresd/OrtresdInternal.ts). Only a client
//! presenting the sidecar secret gets a socket; one serves the whole process.

use crate::net::{SIDECAR_HEADER, secret_matches};
use crate::proxy::status;
use crate::vcs_branch::{self, VcsState};
use axum::body::Body;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Response, StatusCode};
use futures::{FutureExt, SinkExt, StreamExt, future, stream};
use ortres_protocol::{Failure, Router, ServerOptions, serve_connection};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;

/// Where Node finds this listener; Node keeps its own code paths without it.
pub const URL_ENV: &str = "ORTRES_ORTRESD_URL";
const PATH: &str = "/internal";
const PING: &str = "internal.ping";
const TICKS: &str = "internal.ticks";
const STREAM_BRANCH_STATUS: &str = "internal.vcs.streamBranchStatus";
const REFRESH_BRANCH_STATUS: &str = "internal.vcs.refreshBranchStatus";
const STREAM_BRANCH_CHANGES: &str = "internal.vcs.streamBranchChanges";
const READ_LOCAL_STATUS: &str = "internal.vcs.readLocalStatus";
const READ_REMOTE_DETAILS: &str = "internal.vcs.readRemoteDetails";
const MAX_MESSAGE_BYTES: usize = 64 << 20;

pub fn url(address: SocketAddr) -> String {
    format!("ws://{address}{PATH}")
}

struct Internal {
    secret: String,
    vcs: Arc<VcsState>,
}

pub async fn serve(
    listener: TcpListener,
    secret: String,
    vcs: Arc<VcsState>,
) -> std::io::Result<()> {
    let app = axum::Router::new()
        .route(PATH, axum::routing::get(upgrade))
        .with_state(Arc::new(Internal { secret, vcs }));
    axum::serve(listener, app).await
}

async fn upgrade(
    State(internal): State<Arc<Internal>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response<Body> {
    let authorized = headers
        .get(SIDECAR_HEADER)
        .is_some_and(|presented| secret_matches(presented.as_bytes(), internal.secret.as_bytes()));
    if !authorized {
        return status(StatusCode::UNAUTHORIZED);
    }
    let vcs = internal.vcs.clone();
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| serve_socket(socket, vcs))
}

async fn serve_socket(socket: WebSocket, vcs: Arc<VcsState>) {
    let (outgoing, incoming) = socket.split();
    let incoming = incoming
        .take_while(|message| future::ready(message.is_ok()))
        .filter_map(|message| {
            future::ready(match message {
                Ok(Message::Text(text)) => Some(text.as_str().to_string()),
                _ => None,
            })
        })
        .boxed();
    let outgoing = outgoing
        .with(|text: String| future::ready(Ok::<_, axum::Error>(Message::Text(text.into()))));
    serve_connection(
        incoming,
        Box::pin(outgoing),
        Arc::new(router(vcs)),
        ServerOptions::default(),
    )
    .await;
}

/// The `cwd` of a `VcsStatusInput` Node already decoded.
fn cwd(payload: &Value) -> Result<String, Failure> {
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Failure::Die(json!("Expected string\n  at [\"cwd\"]")))
}

/// What Node's `VcsStatusBroadcaster` asks of ortresd. A read that fails with
/// `OrtresdDefer` (a stream's only ever before its first value) is Node's to run.
fn router(vcs: Arc<VcsState>) -> Router {
    let status_vcs = vcs.clone();
    let refresh_vcs = vcs.clone();
    let local_vcs = vcs.clone();
    let remote_vcs = vcs.clone();
    Router::new()
        .stream(STREAM_BRANCH_STATUS, move |payload, _| {
            match cwd(&payload) {
                Ok(cwd) => vcs_branch::stream_branch_status(status_vcs.clone(), cwd),
                Err(failure) => stream::once(async { Err(failure) }).boxed(),
            }
        })
        .unary(REFRESH_BRANCH_STATUS, move |payload, _| {
            let vcs = refresh_vcs.clone();
            async move {
                let branch = vcs_branch::refresh_branch(vcs, cwd(&payload)?).await?;
                Ok(branch.to_json())
            }
            .boxed()
        })
        .stream(STREAM_BRANCH_CHANGES, move |_, _| {
            vcs_branch::stream_branch_changes(vcs.clone())
        })
        .unary(READ_LOCAL_STATUS, move |payload, _| {
            let vcs = local_vcs.clone();
            async move { crate::vcs_status::read_local(&vcs, &payload).await }.boxed()
        })
        .unary(READ_REMOTE_DETAILS, move |payload, _| {
            let vcs = remote_vcs.clone();
            async move { crate::vcs_status::read_remote(&vcs, &payload).await }.boxed()
        })
        .unary(PING, |_, _| async { Ok(json!("pong")) }.boxed())
        .stream(TICKS, |payload, _| {
            let Some(count) = payload.get("count").and_then(Value::as_u64) else {
                let defect = json!("Expected a non-negative integer\n  at [\"count\"]");
                return stream::once(async { Err(Failure::Die(defect)) }).boxed();
            };
            // One tick per Chunk, so each waits for the client's Ack.
            stream::iter(0..count)
                .then(|tick| async move {
                    tokio::task::yield_now().await;
                    Ok(vec![json!(tick)])
                })
                .boxed()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ortres_protocol::{CallError, Client, ClientOptions};
    use pretty_assertions::assert_eq;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    async fn listen() -> std::io::Result<String> {
        listen_with(Arc::default()).await
    }

    async fn listen_with(vcs: Arc<VcsState>) -> std::io::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(serve(listener, "secret".into(), vcs));
        Ok(url(address))
    }

    async fn connect(url: &str, secret: Option<&str>) -> Result<Client, String> {
        let mut request = url.into_client_request().map_err(|e| e.to_string())?;
        if let Some(secret) = secret {
            request.headers_mut().insert(
                SIDECAR_HEADER,
                secret.parse().map_err(|_| "bad header".to_string())?,
            );
        }
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| e.to_string())?;
        let (outgoing, incoming) = socket.split();
        let incoming = incoming
            .filter_map(|message| {
                future::ready(match message {
                    Ok(WsMessage::Text(text)) => Some(text.as_str().to_string()),
                    _ => None,
                })
            })
            .boxed();
        let outgoing = outgoing.with(|text: String| {
            future::ready(Ok::<_, tokio_tungstenite::tungstenite::Error>(
                WsMessage::Text(text.into()),
            ))
        });
        let (client, driver) =
            Client::connect(incoming, Box::pin(outgoing), ClientOptions::default());
        tokio::spawn(driver);
        Ok(client)
    }

    #[tokio::test]
    async fn serves_the_internal_methods_to_the_sidecar() -> Result<(), String> {
        let url = listen().await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        assert_eq!(client.call(PING, Value::Null).await, Ok(json!("pong")));
        let ticks: Vec<_> = client
            .subscribe(TICKS, json!({ "count": 3 }))
            .collect()
            .await;
        assert_eq!(ticks, vec![Ok(json!(0)), Ok(json!(1)), Ok(json!(2))]);
        let invalid: Vec<_> = client.subscribe(TICKS, json!({})).collect().await;
        assert_eq!(
            invalid,
            vec![Err(CallError::Die(json!(
                "Expected a non-negative integer\n  at [\"count\"]"
            )))]
        );
        Ok(())
    }

    #[tokio::test]
    async fn serves_branches_and_their_changes_to_node() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        vcs.set_git(Some("git".into()));
        let url = listen_with(vcs).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let mut changes = client.subscribe(STREAM_BRANCH_CHANGES, json!({}));
        let none = json!({ "refName": null, "isRepo": false });
        assert_eq!(
            client
                .call(REFRESH_BRANCH_STATUS, json!({ "cwd": cwd }))
                .await,
            Ok(none.clone())
        );
        assert_eq!(
            changes.next().await,
            Some(Ok(json!({ "cwd": cwd, "refName": null })))
        );
        let mut branches = client.subscribe(STREAM_BRANCH_STATUS, json!({ "cwd": cwd }));
        assert_eq!(branches.next().await, Some(Ok(none)));
        Ok(())
    }

    #[tokio::test]
    async fn reads_local_status_for_node_or_hands_it_back() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        vcs.set_git(Some("git".into()));
        let url = listen_with(vcs.clone()).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let read = json!({ "cwd": cwd, "includeBranchChanges": true });
        let deferred = Err(CallError::Die(json!({ "_tag": "OrtresdDefer" })));
        // Paths sort by Node's localeCompare, which only an English collation matches.
        assert_eq!(client.call(READ_LOCAL_STATUS, read.clone()).await, deferred);
        vcs.set_english_collation(true);
        assert_eq!(
            client.call(READ_LOCAL_STATUS, read).await,
            Ok(crate::vcs_status::local::non_repository())
        );
        assert_eq!(
            client.call(READ_LOCAL_STATUS, json!({ "cwd": cwd })).await,
            deferred
        );
        Ok(())
    }

    #[tokio::test]
    async fn reads_remote_details_for_node_without_its_collation() -> Result<(), String> {
        let vcs = Arc::new(VcsState::default());
        let url = listen_with(vcs.clone()).await.map_err(|e| e.to_string())?;
        let client = connect(&url, Some("secret")).await?;
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy())
            .map_err(|e| e.to_string())?;
        let read = json!({ "cwd": cwd, "includeAheadOfDefault": true });
        let deferred = Err(CallError::Die(json!({ "_tag": "OrtresdDefer" })));
        // Without the git Node runs there is nothing to read with.
        assert_eq!(
            client.call(READ_REMOTE_DETAILS, read.clone()).await,
            deferred
        );
        vcs.set_git(Some("git".into()));
        assert_eq!(
            client.call(READ_REMOTE_DETAILS, read).await,
            Ok(crate::vcs_status::remote::non_repository())
        );
        assert_eq!(
            client
                .call(READ_REMOTE_DETAILS, json!({ "cwd": cwd }))
                .await,
            deferred
        );
        Ok(())
    }

    #[tokio::test]
    async fn refuses_a_socket_without_the_secret() -> Result<(), String> {
        let url = listen().await.map_err(|e| e.to_string())?;
        for secret in [None, Some("guess!"), Some("secreT")] {
            let refused = connect(&url, secret).await.err().unwrap_or_default();
            assert!(refused.contains("401"), "{secret:?}: {refused}");
        }
        Ok(())
    }
}
