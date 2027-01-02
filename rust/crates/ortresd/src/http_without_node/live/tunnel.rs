//! `/api/preview/tunnel`: one TCP connection to a loopback port of this machine per socket, for the
//! previews of a remote desktop app.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket};
use axum::http::{HeaderValue, Response, StatusCode};
use futures::stream::BoxStream;
use futures::{SinkExt as _, StreamExt as _};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use super::super::Request;
use super::{Answer, Doors, MAX_MESSAGE_BYTES, Rest, access, close, text};
use crate::node_calls::NodeCalls;
use crate::orchestrator_host_ports::host_events;
use crate::socket::direct::choose_protocol;
use crate::subscribe_server_config::SETTINGS_CHANGES;

/// `PREVIEW_TUNNEL_PORT_REFUSED_HEADER` and `PREVIEW_TUNNEL_DISABLED_HEADER`.
const PORT_REFUSED: &str = "x-t3-tunnel-port-refused";
const DISABLED: &str = "x-t3-tunnel-disabled";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SETTINGS_TIMEOUT: Duration = Duration::from_secs(10);
const CHUNK_BYTES: usize = 64 * 1024;

/// `Number(text)` where that is a port.
fn port_of(text: &str) -> Option<u16> {
    let text = js_trim(text).to_ascii_lowercase();
    let radix = [("0x", 16), ("0o", 8), ("0b", 2)];
    let digits = radix
        .iter()
        .find_map(|(prefix, radix)| Some((text.strip_prefix(prefix)?, *radix)));
    let port = match digits {
        Some((digits, _)) if digits.starts_with('+') => return None,
        Some((digits, radix)) => u16::from_str_radix(digits, radix).ok()?,
        None => {
            let number: f64 = text.parse().ok()?;
            let is_port = number.fract() == 0.0 && (1.0..=65_535.0).contains(&number);
            // In range, so nothing is cut off.
            is_port.then_some(number as u16)?
        }
    };
    (port > 0).then_some(port)
}

/// `allowsPreviewTunnel`; a policy that limits the tunnel keeps the server from
/// starting. Off where it cannot be told, as
/// the tunnel leads into this machine.
async fn is_on(node: &NodeCalls) -> bool {
    let settings = node.call("orchestrationSettings", json!({}), SETTINGS_TIMEOUT);
    let settings = settings.await;
    settings.is_ok_and(|settings| settings["enablePreviewTunnel"] == true)
}

/// Ends once the tunnel is switched off after `changes` was made.
async fn turned_off(node: Arc<NodeCalls>, mut changes: BoxStream<'static, Value>) {
    while changes.next().await.is_some() {
        if !is_on(&node).await {
            return;
        }
    }
    std::future::pending().await
}

async fn dial(port: u16) -> Option<TcpStream> {
    let hosts: [SocketAddr; 2] = [
        (Ipv4Addr::LOCALHOST, port).into(),
        (Ipv6Addr::LOCALHOST, port).into(),
    ];
    for host in hosts {
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(host)).await;
        if let Ok(Ok(connected)) = connected {
            return Some(connected);
        }
    }
    None
}

fn refused(mark: &'static str, message: &str) -> Response<Body> {
    let mut response = text(StatusCode::FORBIDDEN, message);
    let headers = response.headers_mut();
    headers.insert(mark, HeaderValue::from_static("1"));
    response
}

pub(super) async fn answer(doors: &Doors, request: &Request, rest: Rest) -> Answer {
    let port = request.url.query_pairs().find(|(name, _)| name == "port");
    let port = port.and_then(|(_, port)| port_of(&port));
    let (Some(port), Rest::Socket(upgrade)) = (port, rest) else {
        return Ok(text(StatusCode::BAD_REQUEST, "Bad Request"));
    };
    let signed = access::admit(&doors.sign_in, &request.read, "terminal:operate").await?;
    // From before the setting is read, so that switching it off while this connects is not missed.
    let changes = host_events::follow(&doors.node, json!({ "topic": SETTINGS_CHANGES }));
    if !is_on(&doors.node).await {
        let message = "The preview tunnel is turned off on this Ortres server.";
        return Ok(refused(DISABLED, message));
    }
    // Tunnelling to this server would hand the page an unauthenticated loopback client.
    if doors.own_ports.contains(&port) {
        let message = format!("Port {port} is this Ortres server's own port.");
        return Ok(refused(PORT_REFUSED, &message));
    }
    // Before the upgrade, so that a dead port fails the handshake instead of an open socket.
    let Some(upstream) = dial(port).await else {
        let message = format!("Nothing accepted a connection on loopback port {port}.");
        return Ok(refused(PORT_REFUSED, &message));
    };
    let is_over = {
        let (ended, node) = (signed.ended(true), Arc::clone(&doors.node));
        async move {
            tokio::select! {
                () = ended => {}
                () = turned_off(node, changes) => {}
            }
        }
    };
    Ok(choose_protocol(&request.parts.headers, *upgrade)
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |client| carry(client, upstream, is_over)))
}

/// Passes bytes both ways until a side ends. Once `is_over` nothing more passes.
async fn carry(client: WebSocket, upstream: TcpStream, is_over: impl Future<Output = ()>) {
    let (mut received, mut sent) = upstream.into_split();
    let (mut to_client, mut from_client) = client.split();
    let to_the_client = async {
        let mut buffer = vec![0; CHUNK_BYTES];
        while let Ok(count @ 1..) = received.read(&mut buffer).await {
            let bytes = Bytes::copy_from_slice(&buffer[..count]);
            if to_client.send(Message::Binary(bytes)).await.is_err() {
                return;
            }
        }
    };
    let from_the_client = async {
        while let Some(Ok(message)) = from_client.next().await {
            let written = match message {
                Message::Binary(bytes) => sent.write_all(&bytes).await,
                Message::Text(text) => sent.write_all(text.as_bytes()).await,
                Message::Close(_) => return,
                Message::Ping(_) | Message::Pong(_) => Ok(()),
            };
            if written.is_err() {
                return;
            }
        }
    };
    let is_cut_off = tokio::select! {
        biased;
        () = is_over => true,
        () = to_the_client => false,
        () = from_the_client => false,
    };
    if !is_cut_off && let Ok(client) = to_client.reunite(from_client) {
        close(client, 1000, "").await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::port_of;

    #[test]
    fn reads_a_port_as_javascript_does() {
        for (text, port) in [
            ("80", 80),
            (" 80 ", 80),
            ("+80", 80),
            ("8e1", 80),
            ("80.0", 80),
            ("0x50", 80),
            ("0B1", 1),
            ("65535", 65_535),
        ] {
            assert_eq!(port_of(text), Some(port), "{text}");
        }
        for text in [
            "", " ", "0", "-1", "65536", "1.5", "x", "80x", "0x+50", "0x10000", "-0x1", "infinity",
            "nan",
        ] {
            assert_eq!(port_of(text), None, "{text}");
        }
    }
}
