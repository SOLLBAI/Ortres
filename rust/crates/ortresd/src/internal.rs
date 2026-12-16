//! The loopback listener the Node server dials back into, so it can call what
//! ortresd owns (apps/server/src/ortresd/OrtresdInternal.ts). Only a client
//! presenting the sidecar secret gets a socket; one serves the whole process.

use crate::net::{SIDECAR_HEADER, secret_matches};
use crate::proxy::status;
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
const MAX_MESSAGE_BYTES: usize = 64 << 20;

pub fn url(address: SocketAddr) -> String {
    format!("ws://{address}{PATH}")
}

pub async fn serve(listener: TcpListener, secret: String) -> std::io::Result<()> {
    let app = axum::Router::new()
        .route(PATH, axum::routing::get(upgrade))
        .with_state(Arc::new(secret));
    axum::serve(listener, app).await
}

async fn upgrade(
    State(secret): State<Arc<String>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response<Body> {
    let authorized = headers
        .get(SIDECAR_HEADER)
        .is_some_and(|presented| secret_matches(presented.as_bytes(), secret.as_bytes()));
    if !authorized {
        return status(StatusCode::UNAUTHORIZED);
    }
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .on_upgrade(serve_socket)
}

async fn serve_socket(socket: WebSocket) {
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
        Arc::new(router()),
        ServerOptions::default(),
    )
    .await;
}

fn router() -> Router {
    Router::new()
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
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        tokio::spawn(serve(listener, "secret".into()));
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
    async fn refuses_a_socket_without_the_secret() -> Result<(), String> {
        let url = listen().await.map_err(|e| e.to_string())?;
        for secret in [None, Some("guess!"), Some("secreT")] {
            let refused = connect(&url, secret).await.err().unwrap_or_default();
            assert!(refused.contains("401"), "{secret:?}: {refused}");
        }
        Ok(())
    }
}
