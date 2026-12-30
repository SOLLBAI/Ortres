//! Against what Node answered (rust/fixtures/golden/link_threads/node.json).

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::net::Ipv4Addr;
use std::sync::Mutex;

use axum::body::to_bytes;
use axum::http::Request;
use flate2::read::GzDecoder;
use pretty_assertions::assert_eq;
use tokio::time::Instant;

use super::*;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::auth::environment_auth::{IssueBearerSessionInput, IssueMcpClientSessionInput};
use crate::peer::peer_links::tests::{BOX, Peer, Session, linking, pairing};
use crate::peer::peer_mcp_client::PeerLinks;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const PING: &str = ": ping\n\n";

fn never() -> Sleep {
    Arc::new(|_| futures::future::pending().boxed())
}

/// The real sign-in over the threads of `rust-link-threads-golden.ts`, told apart by name.
struct Recorded {
    routes: Arc<AuthRoutes>,
    /// What a subscriber of `thread:box` gets.
    items: Vec<Value>,
}

impl LinkThreadServices for Recorded {
    fn authenticate<'a>(&'a self, request: &'a Value) -> BoxFuture<'a, Option<LinkClient>> {
        client_of(&self.routes, request).boxed()
    }

    fn links_enabled(&self) -> bool {
        self.routes.linked_environments()
    }

    fn thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LinkThreadShell>, String>> {
        let shell = LinkThreadShell {
            id: thread_id.to_owned(),
            deleted: thread_id == "thread:deleted",
        };
        ready(match thread_id {
            "thread:unreadable" => Err("unreadable".to_owned()),
            "thread:missing" => Ok(None),
            _ => Ok(Some(shell)),
        })
        .boxed()
    }

    fn subscribe<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<BoxStream<'static, String>, String>> {
        let failed = || Err(json!({ "message": "unreadable" }));
        let snapshot = self.items[0].to_string();
        // The contract trims an id as it encodes it.
        let snapshot = snapshot.replace("thread:box", js_trim(thread_id));
        let snapshot = serde_json::from_str(&snapshot).unwrap();
        let items = match thread_id {
            "thread:broken" => vec![failed()],
            "thread:breaks" => vec![Ok(vec![snapshot]), failed()],
            _ => vec![Ok(vec![snapshot]), Ok(vec![self.items[1].clone()])],
        };
        until_failed(stream::iter(items).boxed()).boxed()
    }

    fn history_page<'a>(
        &'a self,
        thread_id: &'a str,
        cursor: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>> {
        ready(if thread_id == "thread:broken" {
            Err("unreadable".to_owned())
        } else {
            Ok(json!({
                "snapshotSequence": 7,
                "items": [],
                "nextCursor": cursor,
                "hasMoreHistory": false,
            }))
        })
        .boxed()
    }

    fn turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>> {
        ready(if thread_id == "thread:broken" {
            Err("unreadable".to_owned())
        } else {
            Ok(json!({ "item": null }))
        })
        .boxed()
    }
}

fn get(path: &str, headers: &[(&str, &str)]) -> Parts {
    let mut request = Request::get(path).header("host", "127.0.0.1");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.body(()).unwrap().into_parts().0
}

/// The status, the headers and the body without its heartbeats.
async fn read(response: Response<Body>) -> (u16, BTreeMap<String, String>, String) {
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.unwrap();
    let mut headers: BTreeMap<String, String> = parts
        .headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    headers.remove("content-length");
    if let Some(expires) = headers.get_mut(LINK_EXPIRES_AT_HEADER) {
        expires.parse::<jiff::Timestamp>().unwrap();
        expires.clear();
    }
    let mut text = String::new();
    if headers.contains_key("content-encoding") {
        GzDecoder::new(&bytes[..])
            .read_to_string(&mut text)
            .unwrap();
    } else {
        text = String::from_utf8(bytes.to_vec()).unwrap();
    }
    let is_stream = headers.get("content-type").map(String::as_str) == Some("text/event-stream");
    assert_eq!(text.contains(PING), is_stream);
    (parts.status.as_u16(), headers, text.replace(PING, ""))
}

#[tokio::test]
async fn answers_as_node_does() {
    let golden = include_str!("../../../../fixtures/golden/link_threads/node.json");
    let golden: Value = serde_json::from_str(golden).unwrap();
    let server = server().await;
    server.switches.lock().unwrap().linked_environments = true;
    let switches = Arc::clone(&server.switches);
    let routes = Arc::new(server.routes);
    let services = Arc::new(Recorded {
        routes: Arc::clone(&routes),
        items: golden["items"].as_array().unwrap().clone(),
    });
    let person = routes
        .auth()
        .issue_session(IssueBearerSessionInput::default());
    let person = person.await.unwrap().token.value().to_owned();
    let mut tokens = HashMap::from([
        ("person".to_owned(), person),
        ("forged".to_owned(), "aaaa.bbbb".to_owned()),
    ]);
    for step in golden["steps"].as_array().unwrap() {
        if let Some(enabled) = step["linkedEnvironments"].as_bool() {
            switches.lock().unwrap().linked_environments = enabled;
            continue;
        }
        if let Some(name) = step["session"].as_str() {
            let input = IssueMcpClientSessionInput {
                label: name.to_owned(),
                access: serde_json::from_value(step["access"].clone()).unwrap(),
                peer_link: step["peerLink"].as_bool().unwrap(),
                client: json!({ "deviceType": "bot" }),
                approved_at_revocation_count: None,
            };
            let issued = routes.auth().issue_mcp_client_session(input).await.unwrap();
            tokens.insert(name.to_owned(), issued.token.value().to_owned());
            continue;
        }
        let bearer = tokens.get(step["as"].as_str().unwrap());
        let bearer = bearer.map(|token| format!("Bearer {token}"));
        let mut headers: Vec<(&str, &str)> = step["headers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str().unwrap()))
            .collect();
        headers.extend(bearer.as_deref().map(|bearer| ("authorization", bearer)));
        let parts = get(step["path"].as_str().unwrap(), &headers);
        let answered = answer(services.clone(), LOCAL, &parts, never()).await;
        let expected = (
            u16::try_from(step["status"].as_u64().unwrap()).unwrap(),
            serde_json::from_value(step["answered"].clone()).unwrap(),
            step["body"].as_str().unwrap().to_owned(),
        );
        assert_eq!(read(answered).await, expected, "{}", step["step"]);
    }
}

#[tokio::test]
async fn leaves_to_node_what_it_does_not_own() {
    let routes = Arc::new(server().await.routes);
    let item = "/api/links/thread/item?thread=a&item=b";
    // The threads are Node's here.
    let own = Answering::Ortresd(routes);
    assert!(serve(&own, LOCAL, &get(item, &[])).await.is_none());
    for sign_in in [Answering::Node, Answering::Nobody] {
        assert!(serve(&sign_in, LOCAL, &get(item, &[])).await.is_none());
    }
}

const THREAD: &str = "thread:box";

/// The linked environment's services, on the peer's own sessions, with a thread that stays quiet.
struct LinkedBox {
    peer: Arc<Peer>,
    enabled: Mutex<bool>,
}

impl LinkThreadServices for LinkedBox {
    fn authenticate<'a>(&'a self, request: &'a Value) -> BoxFuture<'a, Option<LinkClient>> {
        let client = self
            .peer
            .authenticate(request_header(request, "authorization"));
        ready(client.map(|(peer_link, ends)| LinkClient {
            peer_link,
            link_expires_at: Some(ends),
        }))
        .boxed()
    }

    fn links_enabled(&self) -> bool {
        *self.enabled.lock().unwrap()
    }

    fn thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LinkThreadShell>, String>> {
        let shell = (thread_id == THREAD).then(|| LinkThreadShell {
            id: thread_id.to_owned(),
            deleted: false,
        });
        ready(Ok(shell)).boxed()
    }

    fn subscribe<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<BoxStream<'static, String>, String>> {
        ready(Ok(stream::pending().boxed())).boxed()
    }

    fn history_page<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<Value, String>> {
        ready(Err("unused".to_owned())).boxed()
    }

    fn turn_item<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<Value, String>> {
        ready(Err("unused".to_owned())).boxed()
    }
}

/// A linked environment, and the bearer of its link.
async fn linked_box() -> (Arc<LinkedBox>, String) {
    let peer = Peer::new(true);
    let here = linking(&peer);
    here.links.link(&pairing()).await.unwrap();
    let bearer = format!("Bearer {}", here.links.resolve(BOX).await.unwrap().token);
    let enabled = Mutex::new(true);
    (Arc::new(LinkedBox { peer, enabled }), bearer)
}

const QUIET: &str = "/api/links/thread/stream?thread=thread%3Abox";

#[tokio::test]
async fn serves_a_thread_only_to_a_links_own_session() {
    let (there, link) = linked_box().await;
    there.peer.sessions.lock().unwrap().push(Session {
        token: "agent".to_owned(),
        peer_link: false,
        expires_at: i64::MAX,
    });
    let status_of = |headers: Vec<(&'static str, String)>| {
        let there = there.clone();
        async move {
            let headers: Vec<_> = headers.iter().map(|(name, it)| (*name, &**it)).collect();
            let answered = answer(there, LOCAL, &get(QUIET, &headers), never()).await;
            answered.status().as_u16()
        }
    };
    let as_link = ("authorization", link);
    let origin = ("origin", "https://app.t3.codes".to_owned());
    assert_eq!(status_of(vec![]).await, 401);
    // An outside agent's session reads through `/mcp`, never here.
    let agent = ("authorization", "Bearer agent".to_owned());
    assert_eq!(status_of(vec![agent]).await, 403);
    // A browser page never holds a link's token, so no page's request is served.
    assert_eq!(status_of(vec![as_link.clone(), origin]).await, 403);
    assert_eq!(status_of(vec![as_link.clone()]).await, 200);
    *there.enabled.lock().unwrap() = false;
    assert_eq!(status_of(vec![as_link]).await, 403);
}

#[tokio::test(start_paused = true)]
async fn an_open_stream_ends_soon_after_its_link_or_the_beta_does() {
    for revokes in [true, false] {
        let (there, link) = linked_box().await;
        let parts = get(QUIET, &[("authorization", &link)]);
        let opened = answer(there.clone(), LOCAL, &parts, tokio_sleep()).await;
        let mut chunks = opened.into_body().into_data_stream();
        let began = Instant::now();
        assert_eq!(chunks.next().await.unwrap().unwrap(), PING);
        // Still admitted at the first check, which goes with the first chunk.
        assert_eq!(chunks.next().await.unwrap().unwrap(), PING);
        assert_eq!(began.elapsed().as_secs(), HEARTBEAT_INTERVAL.as_secs());
        if revokes {
            there.peer.sessions.lock().unwrap().clear();
        } else {
            *there.enabled.lock().unwrap() = false;
        }
        assert!(chunks.next().await.is_none());
        assert_eq!(began.elapsed().as_secs(), ACCESS_RECHECK_INTERVAL.as_secs());
    }
}
