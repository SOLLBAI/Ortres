//! `apps/server/src/peer/linkThreadHttp.ts`: what an environment serves of its threads to the
//! environments linked to it. [`serve`] answers while ortresd owns both sign-in and the threads;
//! otherwise Node does.

use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::request::Parts;
use axum::http::{Method, Response, StatusCode};
use futures::future::{BoxFuture, ready};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, stream};
use ortres_orchestration::runtime_layer::{ThreadItems, ThreadSubscription};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::peer_mcp_client::{Sleep, tokio_sleep};
use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::assets::asset_route::send;
use crate::auth::environment_auth::http_routes::AuthRoutes;
use crate::auth::node_request::node_request;
use crate::auth::owner::Answering;
use crate::mcp::mcp_invocation_context::LINK_EXPIRES_AT_HEADER;
use crate::orchestrator_runtime::run;
use crate::proxy::status;

const STREAM_ROUTE: &str = "/api/links/thread/stream";
const HISTORY_ROUTE: &str = "/api/links/thread/history";
const ITEM_ROUTE: &str = "/api/links/thread/item";

/// How soon an open stream ends after its link is revoked here or the beta is turned off.
const ACCESS_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Cloudflare closes idle streams after about 100 seconds.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

/// What `authenticateMcpClient` says about a request's bearer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LinkClient {
    /// A session a linking environment signed in to, not an outside agent's.
    peer_link: bool,
    /// Epoch milliseconds.
    link_expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkThreadShell {
    id: String,
    deleted: bool,
}

/// What the routes use of `EnvironmentAuth`, the settings and `ThreadManagementService`. Each
/// thread value is already encoded as its contract type writes it. A `request` is what
/// `node_request` read, so it holds the caller's credential.
trait LinkThreadServices: Send + Sync {
    /// Verifying renews the link's session, as each `/mcp` call does.
    fn authenticate<'a>(&'a self, request: &'a Value) -> BoxFuture<'a, Option<LinkClient>>;
    /// `linkedEnvironmentsEnabled`, false when the settings cannot be read.
    fn links_enabled(&self) -> bool;
    fn thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LinkThreadShell>, String>>;
    /// The owner's thread subscription with a bounded snapshot; it ends when a read fails.
    fn subscribe<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<BoxStream<'static, String>, String>>;
    fn history_page<'a>(
        &'a self,
        thread_id: &'a str,
        cursor: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>>;
    fn turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        item_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>>;
}

/// The sign-in and the threads of this process. The threads are looked up for each read, so that an
/// open stream does not keep them.
struct Here(Arc<AuthRoutes>);

async fn client_of(routes: &AuthRoutes, request: &Value) -> Option<LinkClient> {
    let session = routes.auth().authenticate_mcp_client(request).await.ok()?;
    Some(LinkClient {
        peer_link: session.peer_link,
        link_expires_at: session.link_expires_at_ms,
    })
}

/// The first chunk holds the snapshot, without which the request is refused. Whoever reads the rest
/// reconnects when a failed read ends it.
async fn until_failed(mut items: ThreadItems) -> Result<BoxStream<'static, String>, String> {
    let first = match items.next().await {
        Some(Ok(first)) => first,
        Some(Err(_)) => return Err("the thread could not be read".to_owned()),
        None => return Err("the thread has no snapshot".to_owned()),
    };
    let rest = items
        .take_while(|chunk| ready(chunk.is_ok()))
        .filter_map(|chunk| ready(chunk.ok()));
    Ok(stream::once(ready(first))
        .chain(rest)
        .flat_map(stream::iter)
        .map(|item| item.to_string())
        .boxed())
}

impl LinkThreadServices for Here {
    fn authenticate<'a>(&'a self, request: &'a Value) -> BoxFuture<'a, Option<LinkClient>> {
        client_of(&self.0, request).boxed()
    }

    fn links_enabled(&self) -> bool {
        self.0.linked_environments()
    }

    fn thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LinkThreadShell>, String>> {
        async move {
            let running = run::running()?;
            let threads = &running.runtime.threads;
            let shell = threads.get_thread_shell(thread_id).await;
            let shell = shell.map_err(|error| error.to_string())?;
            Ok(shell.map(|shell| LinkThreadShell {
                id: thread_id.to_owned(),
                deleted: !shell["deletedAt"].is_null(),
            }))
        }
        .boxed()
    }

    fn subscribe<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<BoxStream<'static, String>, String>> {
        async move {
            let items = run::running()?
                .runtime
                .subscribe_thread(ThreadSubscription {
                    thread_id: thread_id.to_owned(),
                    accept_bounded_snapshot: true,
                    ..ThreadSubscription::default()
                });
            until_failed(items).await
        }
        .boxed()
    }

    fn history_page<'a>(
        &'a self,
        thread_id: &'a str,
        cursor: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>> {
        async move {
            let running = run::running()?;
            let threads = &running.runtime.threads;
            let page = threads.get_thread_history_page(thread_id, cursor, None, false, None);
            page.await.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        item_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>> {
        async move {
            let running = run::running()?;
            let threads = &running.runtime.threads;
            let item = threads.get_turn_item(thread_id, item_id).await;
            item.map_err(|error| error.to_string())
        }
        .boxed()
    }
}

enum LinkThreadBody {
    /// What a request gets that Node's branded ids refuse with a defect.
    Empty,
    Json(Value),
    /// Server-sent events, each chunk complete.
    Events(BoxStream<'static, String>),
}

struct LinkThreadResponse {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: LinkThreadBody,
}

impl LinkThreadResponse {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            headers: vec![
                ("cache-control", "no-store".to_owned()),
                ("content-type", "application/json".to_owned()),
            ],
            body: LinkThreadBody::Json(body),
        }
    }

    /// With the headers that Node's CORS and compression middleware give the same answer.
    fn into_http(self, accept_encoding: Option<&str>) -> Response<Body> {
        let (body, events) = match self.body {
            LinkThreadBody::Empty => (AssetBody::Empty, None),
            LinkThreadBody::Json(body) => (AssetBody::Bytes(body.to_string().into_bytes()), None),
            LinkThreadBody::Events(events) => (AssetBody::Empty, Some(events)),
        };
        let answer = AssetResponse {
            status: self.status,
            headers: self.headers,
            body,
        };
        let mut answer = send(answer, false, accept_encoding);
        if let Some(events) = events {
            *answer.body_mut() = Body::from_stream(events.map(Ok::<_, Infallible>));
        }
        answer
    }
}

fn refusal(status: u16, error: &str) -> LinkThreadResponse {
    LinkThreadResponse::json(status, json!({ "error": error }))
}

/// `ThreadId.make` and `TurnItemId.make`, which throw for a blank id.
fn check_id(id: &str) -> Result<(), LinkThreadResponse> {
    if js_trim(id).is_empty() {
        return Err(LinkThreadResponse {
            status: 500,
            headers: Vec::new(),
            body: LinkThreadBody::Empty,
        });
    }
    Ok(())
}

fn request_header<'a>(request: &'a Value, name: &str) -> Option<&'a str> {
    request["headers"][name].as_str()
}

struct Admitted {
    thread_id: String,
    params: Vec<(String, String)>,
    link_expires_at: Option<i64>,
}

impl Admitted {
    /// `URLSearchParams.get`, with an empty value counted as missing.
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.is_empty())
    }
}

/// Admits a peer link's session, as `/mcp` does: no browser origin, the link's own bearer, and the
/// Linked environments beta on here. Every access level may read, as each reads through `/mcp`.
async fn admit_link(
    services: &dyn LinkThreadServices,
    request: &Value,
) -> Result<Admitted, LinkThreadResponse> {
    if request_header(request, "origin").is_some() {
        return Err(refusal(403, "origin_not_allowed"));
    }
    let Some(client) = services.authenticate(request).await else {
        return Err(refusal(401, "unauthorized"));
    };
    if !client.peer_link {
        return Err(refusal(403, "not_a_link_session"));
    }
    if !services.links_enabled() {
        return Err(refusal(403, "linked_environments_off"));
    }
    // `split("?", 2)[1]` stops at a second `?`.
    let url = request["url"].as_str().unwrap_or_default();
    let query = url.split('?').nth(1).unwrap_or_default();
    let params = reqwest::Url::parse(&format!("http://link/?{query}"))
        .map(|url| url.query_pairs().into_owned().collect())
        .unwrap_or_default();
    let mut admitted = Admitted {
        thread_id: String::new(),
        params,
        link_expires_at: client.link_expires_at,
    };
    let Some(thread_id) = admitted.param("thread") else {
        return Err(refusal(400, "invalid_request"));
    };
    check_id(thread_id)?;
    let shell = services
        .thread_shell(thread_id)
        .await
        .map_err(|_| refusal(500, "thread_read_failed"))?;
    match shell {
        Some(shell) if !shell.deleted => {
            admitted.thread_id = shell.id;
            Ok(admitted)
        }
        _ => Err(refusal(404, "thread_not_found")),
    }
}

fn with_link_expiry(
    mut response: LinkThreadResponse,
    link_expires_at: Option<i64>,
) -> LinkThreadResponse {
    if let Some(ends) = link_expires_at.and_then(|at| crate::iso::format(at as f64)) {
        response.headers.push((LINK_EXPIRES_AT_HEADER, ends));
    }
    response
}

/// Completes once the link's session or the beta no longer admits it.
async fn revoked(services: Arc<dyn LinkThreadServices>, request: Value, sleep: Sleep) {
    while services.authenticate(&request).await.is_some() && services.links_enabled() {
        sleep(ACCESS_RECHECK_INTERVAL).await;
    }
}

/// `eventStreamResponse`'s body: the items as events, a heartbeat at once and then every 20
/// seconds, until the items end.
fn events(items: BoxStream<'static, String>, sleep: Sleep) -> BoxStream<'static, String> {
    let data = items
        .map(|json| Some(format!("data: {json}\n\n")))
        .chain(stream::once(async { None }));
    let heartbeat = stream::unfold((sleep, true), |(sleep, first)| async move {
        if !first {
            sleep(HEARTBEAT_INTERVAL).await;
        }
        Some((Some(": ping\n\n".to_owned()), (sleep, false)))
    });
    stream::select(data, heartbeat)
        .take_while(|chunk| ready(chunk.is_some()))
        .filter_map(ready)
        .boxed()
}

/// One of the three routes, for a request that `node_request` read.
async fn handle(
    services: Arc<dyn LinkThreadServices>,
    route: &str,
    request: Value,
    sleep: Sleep,
) -> Result<LinkThreadResponse, LinkThreadResponse> {
    let admitted = admit_link(services.as_ref(), &request).await?;
    let thread_id = admitted.thread_id.as_str();
    let failed = |_: String| refusal(500, "thread_read_failed");
    let key = |name: &str| {
        let value = admitted.param(name);
        value.ok_or_else(|| refusal(400, "invalid_request"))
    };
    let response = match route {
        STREAM_ROUTE => {
            let items = services.subscribe(thread_id).await.map_err(failed)?;
            let revoked = revoked(Arc::clone(&services), request, Arc::clone(&sleep));
            LinkThreadResponse {
                status: 200,
                headers: vec![
                    ("content-type", "text/event-stream".to_owned()),
                    ("cache-control", "no-store, no-transform".to_owned()),
                    ("x-accel-buffering", "no".to_owned()),
                ],
                body: LinkThreadBody::Events(events(
                    items.take_until(revoked.boxed()).boxed(),
                    sleep,
                )),
            }
        }
        HISTORY_ROUTE => {
            let page = services.history_page(thread_id, key("cursor")?).await;
            LinkThreadResponse::json(200, page.map_err(failed)?)
        }
        _ => {
            let item_id = key("item")?;
            check_id(item_id)?;
            let item = services.turn_item(thread_id, item_id).await;
            LinkThreadResponse::json(200, item.map_err(failed)?)
        }
    };
    Ok(with_link_expiry(response, admitted.link_expires_at))
}

async fn answer(
    services: Arc<dyn LinkThreadServices>,
    peer: IpAddr,
    parts: &Parts,
    sleep: Sleep,
) -> Response<Body> {
    let Ok(request) = node_request(parts, peer, false) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let accept_encoding = request_header(&request, "accept-encoding").map(str::to_owned);
    let answered = handle(services, parts.uri.path(), request, sleep).await;
    let (Ok(response) | Err(response)) = answered;
    response.into_http(accept_encoding.as_deref())
}

/// `None` leaves the request to Node.
pub async fn serve(sign_in: &Answering, peer: IpAddr, parts: &Parts) -> Option<Response<Body>> {
    let is_route = [STREAM_ROUTE, HISTORY_ROUTE, ITEM_ROUTE].contains(&parts.uri.path());
    let Answering::Ortresd(routes) = sign_in else {
        return None;
    };
    if parts.method != Method::GET || !is_route || run::running().is_err() {
        return None;
    }
    let services = Arc::new(Here(Arc::clone(routes)));
    Some(answer(services, peer, parts, tokio_sleep()).await)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "link_thread_http_tests.rs"]
mod tests;
