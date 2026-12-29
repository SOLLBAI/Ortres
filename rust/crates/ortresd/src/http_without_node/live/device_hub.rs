//! `/api/device-hub/*`: the picture and the input of devices, passed to the hub that runs them. A
//! hub listens on loopback without asking who calls and can run commands, so only the paths listed
//! here lead to it.

use std::error::Error;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, header};
use futures::future::BoxFuture;
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use regex::RegexSet;
use reqwest::redirect::Policy;
use reqwest::{Client, Upgraded, Url};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as HubMessage;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

use super::super::{Request, failed};
use super::still_frame::repeat_still_frame;
use super::{Answer, Doors, MAX_MESSAGE_BYTES, Rest, access, close, text};
use crate::device::device_host::{DeviceHubEndpoint, HubUpstream};
use crate::device::device_service::live::DEVICES;
use crate::device::device_service::{DEVICE_HUB_ROUTE_PREFIX, DeviceService};
use crate::net::is_hop_by_hop;
use crate::socket::direct::choose_protocol;

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// As `fetch` follows them.
const MAX_REDIRECTS: usize = 20;
const CACHING: &str = "no-store, no-transform";
const DROPPED_REQUEST_HEADERS: [&str; 13] = [
    "host",
    "connection",
    "upgrade",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-extensions",
    "sec-websocket-protocol",
    "cookie",
    "authorization",
    "dpop",
    "content-length",
    "accept-encoding",
    // The client's own HTTPS makes a hub refuse the loopback `origin`.
    "x-forwarded-proto",
];
/// A cookie, or an order to clear what is stored, would apply to this origin.
const DROPPED_RESPONSE_HEADERS: [&str; 2] = ["set-cookie", "clear-site-data"];

/// Matches no path if its patterns are broken, and is then empty.
fn paths<const COUNT: usize>(patterns: [&str; COUNT]) -> RegexSet {
    RegexSet::new(patterns).unwrap_or_default()
}

static ALLOWED: LazyLock<RegexSet> = LazyLock::new(|| {
    paths([
        r"^/api/devices$",
        r"^/vendor/serve-sim/api$",
        r"^/vendor/serve-sim/api/screenshot$",
        r"^/vendor/serve-sim/api/event-log(/events)?$",
        r"^/vendor/serve-sim/helper/[^/]+/(stream\.mjpeg|stream\.avcc|config|health|ax|foreground)$",
        r"^/vendor/serve-sim/helper/[^/]+/panel/(1|3)/stream\.avcc$",
        r"^/vendor/serve-sim/helper/[^/]+/webrtc/(offer|close)$",
        r"^/vendor/serve-sim/appstate$",
        r"^/vendor/serve-emu/api$",
        r"^/vendor/serve-emu/api/(devices|screenshot|stream-mode|stream-settings|accessibility|fold)$",
        r"^/vendor/serve-emu/health$",
    ])
});
/// The paths that take other methods than `GET`; one that is not in `ALLOWED` takes no `GET`.
static MUTABLE: LazyLock<RegexSet> = LazyLock::new(|| {
    paths([
        r"^/vendor/serve-sim/api/screenshot$",
        // To open and close a view of the picture, which reading allows.
        r"^/vendor/serve-sim/helper/[^/]+/webrtc/(offer|close)$",
        r"^/vendor/serve-emu/webrtc/(offer|close)$",
        r"^/vendor/serve-emu/api/(screenshot|stream-mode|stream-settings)$",
        r"^/vendor/serve-emu/api/fold$",
    ])
});
const WATCH_SOCKET: &str = "/api/devices/ws";
const SOCKETS: [&str; 3] = [
    WATCH_SOCKET,
    "/vendor/serve-sim/helper/ws",
    "/vendor/serve-emu/ws",
];
/// Changing these takes the right to operate.
const TUNING: [&str; 3] = ["/api/stream-mode", "/api/stream-settings", "/api/fold"];
const SCREENSHOTS: [&str; 2] = [
    "/vendor/serve-sim/api/screenshot",
    "/vendor/serve-emu/api/screenshot",
];

type Search = Vec<(String, String)>;
type Routed = Result<Option<HubUpstream>, Box<dyn Error + Send + Sync>>;
type Route = dyn Fn(String, Search) -> BoxFuture<'static, Routed> + Send + Sync;

/// A host whose hub runs.
pub(super) struct Hub {
    pub host_id: String,
    pub endpoint: DeviceHubEndpoint,
    /// Where a host with several upstreams sends a request itself.
    pub upstream: Option<Arc<Route>>,
}

pub(super) trait Hosts: Send + Sync {
    /// The host with this id, or the usual one, if its hub runs.
    fn ready(&self, host_id: Option<String>) -> BoxFuture<'_, Option<Hub>>;
    /// The PNG of a device's screen.
    fn screenshot(&self, host_id: String, device_id: String) -> BoxFuture<'_, Option<Vec<u8>>>;
}

/// The hosts of the device service of this process.
pub(super) struct OwnHosts;

async fn service() -> Option<impl DeviceService> {
    DEVICES.get()?.started().await.ok()
}

impl Hosts for OwnHosts {
    fn ready(&self, host_id: Option<String>) -> BoxFuture<'_, Option<Hub>> {
        async move {
            let service = service().await?;
            let readiness = service.current_readiness(host_id.as_deref()).await?;
            Some(Hub {
                host_id: readiness.host_id,
                endpoint: readiness.ready.hub,
                upstream: readiness.ready.upstream,
            })
        }
        .boxed()
    }

    fn screenshot(&self, host_id: String, device_id: String) -> BoxFuture<'_, Option<Vec<u8>>> {
        async move {
            let service = service().await?;
            let screenshot = service.screenshot(Some(&host_id), &device_id).await;
            screenshot.ok().map(|screenshot| screenshot.png)
        }
        .boxed()
    }
}

/// The scope that a request to `path` of the hub takes, or the answer that there is none for it.
fn required_scope(
    method: &Method,
    path: &str,
    is_socket: bool,
) -> Result<&'static str, StatusCode> {
    let is_allowed = if is_socket {
        SOCKETS.contains(&path)
    } else {
        ALLOWED.is_match(path) || MUTABLE.is_match(path)
    };
    if !is_allowed {
        return Err(StatusCode::NOT_FOUND);
    }
    let is_read = *method == Method::GET || *method == Method::HEAD;
    let takes = if is_read { &ALLOWED } else { &MUTABLE };
    if !is_socket && !takes.is_match(path) {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let controls = if is_socket {
        path != WATCH_SOCKET
    } else {
        !is_read && TUNING.iter().any(|tuning| path.ends_with(tuning))
    };
    Ok(if controls {
        "orchestration:operate"
    } else {
        "orchestration:read"
    })
}

pub(super) async fn answer(doors: &Doors, request: &Request, rest: Rest) -> Answer {
    // Of the address as it was read, where `..` leads nowhere any more.
    let path = request.url.path().get(DEVICE_HUB_ROUTE_PREFIX.len()..);
    let path = path.filter(|path| !path.is_empty()).unwrap_or("/");
    let is_socket = matches!(rest, Rest::Socket(_));
    let scope = match required_scope(&request.parts.method, path, is_socket) {
        Ok(scope) => scope,
        Err(StatusCode::NOT_FOUND) => return Ok(text(StatusCode::NOT_FOUND, "Not Found")),
        Err(status) => return Ok(text(status, "Method Not Allowed")),
    };
    let signed = access::admit(&doors.sign_in, &request.read, scope).await?;

    let mut search: Search = request.url.query_pairs().into_owned().collect();
    let host_id = search.iter().find(|(name, _)| name == "hostId");
    let host_id = host_id.map(|(_, id)| id.clone());
    // The ticket is for this server alone.
    search.retain(|(name, _)| name != "wsTicket" && name != "hostId");
    let Some(hub) = doors.hosts.ready(host_id).await else {
        let message = "Device hub is not running";
        return Ok(text(StatusCode::SERVICE_UNAVAILABLE, message));
    };
    if SCREENSHOTS.contains(&path)
        && let Some((_, device)) = search.iter().find(|(name, _)| name == "device")
        && !device.is_empty()
    {
        let png = doors.hosts.screenshot(hub.host_id, device.clone()).await;
        return png.map(picture).ok_or_else(failed);
    }

    let upstream = match &hub.upstream {
        Some(route) => {
            let routed = route(path.to_owned(), search).await;
            let Some(upstream) = routed.map_err(|_| failed())? else {
                return Ok(text(StatusCode::NOT_FOUND, "Not Found"));
            };
            upstream
        }
        None => {
            let address = format!("{}{path}", hub.endpoint.origin);
            let mut address = Url::parse(&address).map_err(|_| failed())?;
            if !search.is_empty() {
                address.query_pairs_mut().extend_pairs(&search);
            }
            let token = hub.endpoint.token.iter();
            HubUpstream {
                url: address.into(),
                headers: token
                    .map(|token| ("authorization".to_owned(), format!("Bearer {token}")))
                    .collect(),
                protocols: Vec::new(),
            }
        }
    };
    let ended = signed.ended(false);
    match rest {
        Rest::Socket(upgrade) => Ok(choose_protocol(&request.parts.headers, *upgrade)
            .max_message_size(MAX_MESSAGE_BYTES)
            .max_frame_size(MAX_MESSAGE_BYTES)
            .on_upgrade(move |client| async move {
                tokio::select! {
                    biased;
                    () = ended => {}
                    () = pass_messages(client, upstream) => {}
                }
            })),
        Rest::Body(body) => pass(request, body, upstream, ended).await,
    }
}

fn picture(png: Vec<u8>) -> Response<Body> {
    let mut response = Response::new(Body::from(png));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(CACHING));
    response
}

/// A hub is on this machine or named by its host, so no proxy; and sockets need HTTP/1.
fn client(redirects: Policy) -> Option<Client> {
    let client = Client::builder().no_proxy().http1_only().referer(false);
    client.redirect(redirects).build().ok()
}

/// `None` for a header that cannot be sent. Marked, so that no log shows it.
fn upstream_headers(upstream: &HubUpstream) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in &upstream.headers {
        let mut value = HeaderValue::from_str(value).ok()?;
        value.set_sensitive(true);
        headers.insert(HeaderName::from_bytes(name.as_bytes()).ok()?, value);
    }
    Some(headers)
}

fn forwarded_headers(incoming: &HeaderMap, target: &Url) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in incoming {
        if !DROPPED_REQUEST_HEADERS.contains(&name.as_str()) && !is_hop_by_hop(name) {
            headers.append(name.clone(), value.clone());
        }
    }
    // serve-emu refuses a change whose `origin` is not its own.
    if headers.contains_key(header::ORIGIN) {
        headers.remove(header::ORIGIN);
        let origin = target.origin().ascii_serialization();
        if let Ok(origin) = HeaderValue::from_str(&origin) {
            headers.insert(header::ORIGIN, origin);
        }
    }
    headers
}

/// `proxyHttp`.
async fn pass(
    request: &Request,
    body: Body,
    upstream: HubUpstream,
    ended: impl Future<Output = ()> + Send + 'static,
) -> Answer {
    static HTTP: LazyLock<Option<Client>> =
        LazyLock::new(|| client(Policy::limited(MAX_REDIRECTS)));
    let method = &request.parts.method;
    let is_known = [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
    ]
    .contains(method);
    if !is_known {
        let message = "Method Not Allowed";
        return Ok(text(StatusCode::METHOD_NOT_ALLOWED, message));
    }
    let target = Url::parse(&upstream.url).map_err(|_| failed())?;
    let mut headers = forwarded_headers(&request.parts.headers, &target);
    let has_body = *method != Method::GET && *method != Method::HEAD;
    let bytes = HeaderValue::from_static("application/octet-stream");
    if has_body {
        let kind = headers.entry(header::CONTENT_TYPE);
        kind.or_insert_with(|| bytes.clone());
    }
    headers.extend(upstream_headers(&upstream).ok_or_else(failed)?);
    let http = HTTP.as_ref().ok_or_else(failed)?;
    let mut sent = http.request(method.clone(), target).headers(headers);
    if has_body {
        sent = sent.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let answer = sent.send().await.map_err(|error| {
        // Without the address, whose query can hold what a host signs in with.
        tracing::warn!(error = %error.without_url(), "a device hub did not answer");
        failed()
    })?;

    let mut response = Response::new(());
    *response.status_mut() = answer.status();
    let headers = response.headers_mut();
    for (name, value) in answer.headers() {
        if !DROPPED_RESPONSE_HEADERS.contains(&name.as_str()) && !is_hop_by_hop(name) {
            headers.append(name.clone(), value.clone());
        }
    }
    // Data and streams: none of it may act as a page of this origin.
    for (name, value) in [
        (header::CACHE_CONTROL, CACHING),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    let kind = headers.entry(header::CONTENT_TYPE).or_insert(bytes);
    let is_motion = kind.as_bytes().starts_with(b"multipart/x-mixed-replace");
    let stream = answer.bytes_stream();
    let body = if is_motion {
        // Longer than the hub said, once a frame is sent again.
        headers.remove(header::CONTENT_LENGTH);
        let frames = repeat_still_frame(stream.boxed());
        Body::from_stream(frames.take_until(ended))
    } else {
        Body::from_stream(stream.take_until(ended))
    };
    Ok(response.map(|()| body))
}

/// Whether a hub answered this handshake, with a protocol only if it was asked for one.
fn agrees(answer: &HeaderMap, key: &str, protocols: &[String]) -> bool {
    let said = |name: HeaderName| answer.get(name)?.to_str().ok();
    let accepted = derive_accept_key(key.as_bytes());
    let is_known = match said(header::SEC_WEBSOCKET_PROTOCOL) {
        Some(protocol) => protocols.iter().any(|known| known == protocol),
        None => protocols.is_empty(),
    };
    is_known && said(header::SEC_WEBSOCKET_ACCEPT) == Some(accepted.as_str())
}

/// The WebSocket handshake through the HTTP client, which can also reach a hub over TLS.
async fn connect(upstream: &HubUpstream) -> Option<WebSocketStream<Upgraded>> {
    static HTTP: LazyLock<Option<Client>> = LazyLock::new(|| client(Policy::none()));
    let address = upstream.url.strip_prefix("ws");
    let address = address.map_or_else(|| upstream.url.clone(), |rest| format!("http{rest}"));
    let key = generate_key();
    let mut request = HTTP
        .as_ref()?
        .get(address)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, &key)
        .headers(upstream_headers(upstream)?);
    if !upstream.protocols.is_empty() {
        let protocols = upstream.protocols.join(", ");
        request = request.header(header::SEC_WEBSOCKET_PROTOCOL, protocols);
    }
    let answer = request.send().await.ok()?;
    if answer.status() != StatusCode::SWITCHING_PROTOCOLS
        || !agrees(answer.headers(), &key, &upstream.protocols)
    {
        return None;
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let upgraded = answer.upgrade().await.ok()?;
    Some(WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await)
}

/// `proxyWebSocket`: the messages of both sides until one ends, which Node tells a client with 1011
/// however the hub ended.
async fn pass_messages(client: WebSocket, upstream: HubUpstream) {
    let connected = tokio::time::timeout(OPEN_TIMEOUT, connect(&upstream)).await;
    let Ok(Some(hub)) = connected else {
        return close(client, 1011, "").await;
    };
    let (mut to_client, mut from_client) = client.split();
    let (mut to_hub, mut from_hub) = hub.split();
    let to_the_client = async {
        while let Some(Ok(message)) = from_hub.next().await {
            let message = match message {
                HubMessage::Text(text) => Message::Text(text.as_str().into()),
                HubMessage::Binary(bytes) => Message::Binary(bytes),
                HubMessage::Close(_) => return,
                HubMessage::Ping(_) | HubMessage::Pong(_) | HubMessage::Frame(_) => continue,
            };
            if to_client.send(message).await.is_err() {
                return;
            }
        }
    };
    let from_the_client = async {
        while let Some(Ok(message)) = from_client.next().await {
            let message = match message {
                Message::Text(text) => HubMessage::Text(text.as_str().into()),
                Message::Binary(bytes) => HubMessage::Binary(bytes),
                Message::Close(_) => return,
                Message::Ping(_) | Message::Pong(_) => continue,
            };
            if to_hub.send(message).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = to_the_client => {}
        () = from_the_client => {}
    }
    if let Ok(client) = to_client.reunite(from_client) {
        let end_hub = tokio::time::timeout(OPEN_TIMEOUT, to_hub.close());
        let _ = tokio::join!(close(client, 1011, ""), end_hub);
    }
}
