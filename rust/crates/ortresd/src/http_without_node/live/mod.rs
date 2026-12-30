//! The routes that carry a live picture, input or a raw connection, for a server without Node:
//! `PreviewTunnel.ts`, `ServerBrowserStream.ts`, `DeviceHubProxy.ts` and `speech/stream.ts` of
//! `apps/server/src`. `access.rs` decides for the first three who may use them.

pub(super) mod access;
mod device_hub;
mod preview_stream;
mod still_frame;
mod tunnel;
mod voice;

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, Response, StatusCode, header};

use super::{Refusal, Request};
use crate::auth::owner::{self, Answering};
use crate::device::device_service::DEVICE_HUB_ROUTE_PREFIX;
use crate::node_calls::NodeCalls;
use crate::preview::own_server_browser;
use crate::preview::server_browser::ServerBrowser;
use crate::proxy::AppState;

const TUNNEL: &str = "/api/preview/tunnel";
/// The largest message that Node's sockets take.
const MAX_MESSAGE_BYTES: usize = 100 << 20;
const CLOSE_LIMIT: Duration = Duration::from_secs(5);

static OWN_PORTS: OnceLock<Vec<u16>> = OnceLock::new();

/// Keeps the preview tunnel away from the ports that this server listens on.
pub fn listens_on(addresses: &[SocketAddr]) {
    let _ = OWN_PORTS.set(addresses.iter().map(SocketAddr::port).collect());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Live {
    Tunnel,
    PreviewStream,
    DeviceHub,
    Voice,
}

/// What comes after the head of a request.
pub enum Rest {
    Body(Body),
    Socket(Box<WebSocketUpgrade>),
}

/// What the routes ask of the rest of this server.
struct Doors {
    sign_in: Answering,
    node: Arc<NodeCalls>,
    hosts: Arc<dyn device_hub::Hosts>,
    own_ports: Vec<u16>,
    /// `None` answers as if every tab were gone.
    browser: Option<Arc<ServerBrowser>>,
}

fn is_below(path: &str, prefix: &str) -> bool {
    let rest = path.strip_prefix(prefix);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Live {
    pub fn of(method: &Method, path: &str) -> Option<Self> {
        let is_read = *method == Method::GET || *method == Method::HEAD;
        if is_below(path, DEVICE_HUB_ROUTE_PREFIX) {
            return (*method != Method::OPTIONS).then_some(Self::DeviceHub);
        }
        if is_below(path, preview_stream::PREFIX) {
            let is_upload = *method == Method::POST && path == preview_stream::UPLOAD;
            return (is_read || is_upload).then_some(Self::PreviewStream);
        }
        match path {
            TUNNEL if is_read => Some(Self::Tunnel),
            voice::PATH if is_read => Some(Self::Voice),
            _ => None,
        }
    }

    /// `peer` is the connection's address.
    pub async fn serve(
        self,
        state: &AppState,
        peer: IpAddr,
        parts: Parts,
        rest: Rest,
    ) -> Response<Body> {
        let doors = Doors {
            sign_in: owner::sign_in(),
            node: Arc::clone(state.vcs.node()),
            hosts: Arc::new(device_hub::OwnHosts),
            own_ports: OWN_PORTS.get().cloned().unwrap_or_default(),
            browser: own_server_browser::running(),
        };
        self.answer(&doors, peer, parts, rest).await
    }

    async fn answer(self, doors: &Doors, peer: IpAddr, parts: Parts, rest: Rest) -> Response<Body> {
        let answer = match (Request::read(parts, peer), self) {
            (Err(_), _) => Ok(text(StatusCode::BAD_REQUEST, "Bad Request")),
            (Ok(request), Self::Tunnel) => tunnel::answer(doors, &request, rest).await,
            (Ok(request), Self::PreviewStream) => {
                preview_stream::answer(doors, &request, rest).await
            }
            (Ok(request), Self::DeviceHub) => device_hub::answer(doors, &request, rest).await,
            (Ok(request), Self::Voice) => voice::answer(doors, &request, rest).await,
        };
        let mut response = answer.unwrap_or_else(|refusal| *refusal);
        if response.status() != StatusCode::SWITCHING_PROTOCOLS {
            // In place of what a device hub said.
            let any = HeaderValue::from_static("*");
            let headers = response.headers_mut();
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, any);
        }
        response
    }
}

type Answer = Result<Response<Body>, Refusal>;

/// `HttpServerResponse.text`.
fn text(status: StatusCode, message: &str) -> Response<Body> {
    let mut response = Response::new(Body::from(message.to_owned()));
    *response.status_mut() = status;
    let kind = HeaderValue::from_static("text/plain");
    response.headers_mut().insert(header::CONTENT_TYPE, kind);
    response
}

/// Ends a socket with a close code, once the client has it or after a while.
async fn close(mut client: WebSocket, code: u16, reason: impl Into<Utf8Bytes>) {
    let ending = async {
        let frame = CloseFrame {
            code,
            reason: reason.into(),
        };
        // Fails when the client closed first; reading on still sends it the answer to that.
        let _ = client.send(Message::Close(Some(frame))).await;
        while let Some(Ok(_)) = client.recv().await {}
    };
    let _ = tokio::time::timeout(CLOSE_LIMIT, ending).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
