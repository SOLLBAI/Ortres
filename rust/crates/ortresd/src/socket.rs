//! WebSocket upgrades. `direct` serves the RPC socket (`/ws`), and `http_without_node/live` the
//! others.

pub mod direct;

use crate::http_without_node::live::{Live, Rest};
use crate::methods;
use crate::peer::rpc::SessionClient;
use crate::proxy::{self, AppState};
use crate::rpc_log::{self, Outcome};
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::Response;
use axum::http::request::Parts;
use ortres_protocol::{Exit, FromServer, Router};
use serde_json::Value;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

pub async fn handle(
    state: Arc<AppState>,
    peer: SocketAddr,
    parts: Parts,
    upgrade: WebSocketUpgrade,
) -> Response<Body> {
    let path = parts.uri.path();
    if path == "/ws" {
        return direct::handle(state, peer, parts, upgrade).await;
    }
    if let Some(live) = Live::of(&parts.method, path) {
        let rest = Rest::Socket(Box::new(upgrade));
        return live.serve(&state, peer.ip(), parts, rest).await;
    }
    proxy::web_app(&state, peer.ip(), parts, Body::empty(), true).await
}

/// The requests of one connection, for the local RPC log (`rpc_log`).
#[derive(Default)]
struct Calls {
    /// The methods answered here; a refused request of one was turned away by `is_local`.
    routed: Option<Arc<Router>>,
    /// Local requests not logged yet: their method tag and when they came, by request id.
    started: HashMap<String, (String, Instant)>,
}

impl Calls {
    /// `gate` when `is_local` turned away a method answered here, else `not_ported`.
    fn forward_reason(&self, tag: &str) -> &'static str {
        if self
            .routed
            .as_ref()
            .is_some_and(|router| router.handles(tag))
        {
            "gate"
        } else {
            "not_ported"
        }
    }

    fn start(&mut self, message: &Value) {
        if message.get("_tag").and_then(Value::as_str) != Some("Request") {
            return;
        }
        let (Some(id), Some(tag)) = (
            message
                .get("id")
                .and_then(ortres_protocol::RequestId::from_value),
            message.get("tag").and_then(Value::as_str),
        ) else {
            return;
        };
        self.started
            .insert(id.to_string(), (tag.to_string(), Instant::now()));
    }

    /// Logs a request once, at its first reply: a stream's first `Chunk`, or its `Exit`.
    fn finish(&mut self, id: &str, outcome: Outcome, reason: Option<&str>) {
        if let Some((tag, started)) = self.started.remove(id) {
            let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            rpc_log::record(&tag, outcome, reason, ms);
        }
    }

    /// Logs the request that a local reply belongs to.
    fn log(&mut self, reply: &FromServer) {
        match reply {
            FromServer::Chunk { request_id, .. } => {
                self.finish(&request_id.to_string(), Outcome::Answered, None);
            }
            FromServer::Exit { request_id, exit } => {
                let outcome = match exit {
                    Exit::Success(_) => Outcome::Answered,
                    Exit::Failure(_) => Outcome::Failed,
                };
                let reason = methods::deferred_reason(reply);
                self.finish(&request_id.to_string(), outcome, reason);
            }
            _ => {}
        }
    }
}

/// The methods ported to Rust, for the client of one socket.
fn client_router(
    state: &AppState,
    session: &SessionClient,
    settings_client: crate::server_settings::SettingsClient,
) -> Router {
    let router = methods::router(session.scopes.as_ref().clone(), state, settings_client);
    let router = crate::peer::rpc::routes(router, session);
    let router = crate::provider_sign_in::routes(router, session, state.vcs.node());
    crate::auth::access_stream::routes(router, session, &state.db, state.vcs.node())
}
