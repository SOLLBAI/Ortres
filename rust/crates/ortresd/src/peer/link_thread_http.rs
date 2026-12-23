#![allow(dead_code)]

//! `apps/server/src/peer/linkThreadHttp.ts`: what an environment serves of its threads to the
//! environments linked to it. Node still serves these routes; the services here are traits.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};

use crate::mcp::mcp_invocation_context::LINK_EXPIRES_AT_HEADER;
use crate::peer::peer_mcp_client::Sleep;

pub const PEER_LINK_THREAD_STREAM_ROUTE: &str = "/api/links/thread/stream";
pub const PEER_LINK_THREAD_HISTORY_ROUTE: &str = "/api/links/thread/history";
pub const PEER_LINK_THREAD_ITEM_ROUTE: &str = "/api/links/thread/item";

/// How soon an open stream ends after its link is revoked here or the beta is turned off.
const ACCESS_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Cloudflare closes idle streams after about 100 seconds.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

/// What `authenticateMcpClient` says about a request's bearer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkClient {
    /// A session a linking environment signed in to, not an outside agent's.
    pub peer_link: bool,
    /// Epoch milliseconds.
    pub link_expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkThreadShell {
    pub id: String,
    pub deleted: bool,
}

/// What the routes use of `EnvironmentAuth`, the settings and `ThreadManagementService`. Each
/// thread value is already encoded as its contract type writes it.
pub trait LinkThreadServices: Send + Sync {
    /// Verifying renews the link's session, as each `/mcp` call does.
    fn authenticate<'a>(
        &'a self,
        authorization: Option<&'a str>,
    ) -> BoxFuture<'a, Option<LinkClient>>;
    /// `linkedEnvironmentsEnabled`, false when the settings cannot be read.
    fn links_enabled(&self) -> BoxFuture<'_, bool>;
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

#[derive(Clone, Copy)]
pub struct LinkThreadRequest<'a> {
    pub path: &'a str,
    /// The text after the first `?`.
    pub query: &'a str,
    pub origin: Option<&'a str>,
    pub authorization: Option<&'a str>,
}

pub enum LinkThreadBody {
    Json(Value),
    /// Server-sent events, each chunk complete.
    Events(BoxStream<'static, String>),
}

pub struct LinkThreadResponse {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: LinkThreadBody,
}

fn no_store() -> Vec<(&'static str, String)> {
    vec![("cache-control", "no-store".to_owned())]
}

fn refusal(status: u16, error: &str) -> LinkThreadResponse {
    LinkThreadResponse {
        status,
        headers: no_store(),
        body: LinkThreadBody::Json(json!({ "error": error })),
    }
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
    request: LinkThreadRequest<'_>,
) -> Result<Admitted, LinkThreadResponse> {
    if request.origin.is_some() {
        return Err(refusal(403, "origin_not_allowed"));
    }
    let Some(client) = services.authenticate(request.authorization).await else {
        return Err(refusal(401, "unauthorized"));
    };
    if !client.peer_link {
        return Err(refusal(403, "not_a_link_session"));
    }
    if !services.links_enabled().await {
        return Err(refusal(403, "linked_environments_off"));
    }
    // `split("?", 2)[1]` stops at a second `?`.
    let query = request.query.split('?').next().unwrap_or_default();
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
async fn revoked(
    services: Arc<dyn LinkThreadServices>,
    authorization: Option<String>,
    sleep: Sleep,
) {
    loop {
        let current = services.authenticate(authorization.as_deref()).await;
        let enabled = services.links_enabled().await;
        if current.is_none() || !enabled {
            return;
        }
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
        .take_while(|chunk| futures::future::ready(chunk.is_some()))
        .filter_map(futures::future::ready)
        .boxed()
}

/// The three routes; `None` for any other path.
pub async fn handle(
    services: Arc<dyn LinkThreadServices>,
    request: LinkThreadRequest<'_>,
    sleep: Sleep,
) -> Option<LinkThreadResponse> {
    let route = [
        PEER_LINK_THREAD_STREAM_ROUTE,
        PEER_LINK_THREAD_HISTORY_ROUTE,
        PEER_LINK_THREAD_ITEM_ROUTE,
    ]
    .into_iter()
    .find(|route| *route == request.path)?;
    let admitted = match admit_link(services.as_ref(), request).await {
        Ok(admitted) => admitted,
        Err(refused) => return Some(refused),
    };
    let body = if route == PEER_LINK_THREAD_STREAM_ROUTE {
        let Ok(items) = services.subscribe(&admitted.thread_id).await else {
            return Some(refusal(500, "thread_read_failed"));
        };
        let authorization = request.authorization.map(str::to_owned);
        let items = items
            .take_until(revoked(services.clone(), authorization, sleep.clone()).boxed())
            .boxed();
        LinkThreadResponse {
            status: 200,
            headers: vec![
                ("content-type", "text/event-stream".to_owned()),
                ("cache-control", "no-store, no-transform".to_owned()),
                ("x-accel-buffering", "no".to_owned()),
            ],
            body: LinkThreadBody::Events(events(items, sleep)),
        }
    } else {
        let history = route == PEER_LINK_THREAD_HISTORY_ROUTE;
        let Some(key) = admitted.param(if history { "cursor" } else { "item" }) else {
            return Some(refusal(400, "invalid_request"));
        };
        let read = if history {
            services.history_page(&admitted.thread_id, key).await
        } else {
            services.turn_item(&admitted.thread_id, key).await
        };
        let Ok(body) = read else {
            return Some(refusal(500, "thread_read_failed"));
        };
        LinkThreadResponse {
            status: 200,
            headers: no_store(),
            body: LinkThreadBody::Json(body),
        }
    };
    Some(with_link_expiry(body, admitted.link_expires_at))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::peer::peer_links::tests::{BOX, Peer, Session, linking, pairing};
    use crate::peer::peer_mcp_client::PeerLinks;

    const THREAD: &str = "thread:box";

    /// The linked environment's services, on the peer's own sessions.
    struct LinkedBox {
        peer: Arc<Peer>,
        enabled: Mutex<bool>,
    }

    impl LinkThreadServices for LinkedBox {
        fn authenticate<'a>(
            &'a self,
            authorization: Option<&'a str>,
        ) -> BoxFuture<'a, Option<LinkClient>> {
            let client = self
                .peer
                .authenticate(authorization)
                .map(|(peer_link, ends)| LinkClient {
                    peer_link,
                    link_expires_at: Some(ends),
                });
            async move { client }.boxed()
        }

        fn links_enabled(&self) -> BoxFuture<'_, bool> {
            let enabled = *self.enabled.lock().unwrap();
            async move { enabled }.boxed()
        }

        fn thread_shell<'a>(
            &'a self,
            thread_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<LinkThreadShell>, String>> {
            let shell = (thread_id == THREAD).then(|| LinkThreadShell {
                id: thread_id.to_owned(),
                deleted: false,
            });
            async move { Ok(shell) }.boxed()
        }

        fn subscribe<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<BoxStream<'static, String>, String>> {
            async { Ok(stream::pending().boxed()) }.boxed()
        }

        fn history_page<'a>(
            &'a self,
            _: &'a str,
            cursor: &'a str,
        ) -> BoxFuture<'a, Result<Value, String>> {
            async move { Ok(json!({ "nextCursor": cursor })) }.boxed()
        }

        fn turn_item<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<Value, String>> {
            async { Ok(json!({ "item": null })) }.boxed()
        }
    }

    fn never() -> Sleep {
        Arc::new(|_| futures::future::pending().boxed())
    }

    #[tokio::test]
    async fn serves_a_thread_only_to_a_links_own_session() {
        let peer = Peer::new(true);
        let here = linking(&peer);
        here.links.link(&pairing()).await.unwrap();
        let link_bearer = format!("Bearer {}", here.links.resolve(BOX).await.unwrap().token);
        peer.sessions.lock().unwrap().push(Session {
            token: "agent".to_owned(),
            peer_link: false,
            expires_at: i64::MAX,
        });
        let there = Arc::new(LinkedBox {
            peer: peer.clone(),
            enabled: Mutex::new(true),
        });
        let status_of = |authorization: Option<String>, origin: Option<&'static str>| {
            let there = there.clone();
            async move {
                let request = LinkThreadRequest {
                    path: PEER_LINK_THREAD_STREAM_ROUTE,
                    query: "thread=thread%3Abox",
                    origin,
                    authorization: authorization.as_deref(),
                };
                handle(there, request, never()).await.unwrap().status
            }
        };
        assert_eq!(status_of(None, None).await, 401);
        // An outside agent's session reads through `/mcp`, never here.
        assert_eq!(status_of(Some("Bearer agent".to_owned()), None).await, 403);
        // A browser page never holds a link's token, so no page's request is served.
        assert_eq!(
            status_of(Some(link_bearer.clone()), Some("https://app.t3.codes")).await,
            403
        );
        *there.enabled.lock().unwrap() = false;
        assert_eq!(status_of(Some(link_bearer), None).await, 403);
    }
}
