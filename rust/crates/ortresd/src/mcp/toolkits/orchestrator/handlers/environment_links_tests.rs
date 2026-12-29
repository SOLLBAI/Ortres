use std::collections::HashMap;
use std::sync::Mutex;

use futures::StreamExt as _;
use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::mcp_tool_access::check_here;
use crate::mcp::orchestrator_mcp_service::tests::{World, scope};
use crate::peer::peer_links::tests::{BOX, Peer, linking, pairing};
use crate::peer::peer_mcp_client::{PeerRequest, PeerResponse};

async fn world(runtime_mode: &str) -> World {
    let world = World::new().await;
    world.thread("parent", "Parent", runtime_mode).await;
    world.start_run("parent", "go").await;
    world
}

#[tokio::test]
async fn a_linked_environment_is_listed_and_then_forgotten() {
    let world = world("full-access").await;
    let peer = Peer::new(false);
    let revoked = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::clone(&revoked);
    *peer.routes.lock().unwrap() = Some(Arc::new(move |request: PeerRequest| {
        asked.lock().unwrap().push(request.url);
        PeerResponse {
            status: 200,
            headers: HashMap::new(),
            body: futures::stream::empty().boxed(),
        }
    }));
    let here = linking(&peer);
    here.links.link(&pairing()).await.unwrap();
    let threads = world.service.threads.as_ref();
    let listed = list_links(threads, &here.links, &scope(Some("parent")))
        .await
        .unwrap();
    assert_eq!(listed["environmentId"], "environment-1");
    assert_eq!(listed["notListed"], NOT_LISTED);
    assert_eq!(listed["links"][0]["environmentId"], BOX);
    assert_eq!(listed["links"][0]["status"], "reachable");
    assert_eq!(listed["links"][0].get("urls"), None);
    let forgotten = forget(Arc::clone(&here.links), BOX.to_owned())
        .await
        .unwrap();
    assert_eq!(forgotten["removed"], true);
    assert_eq!(forgotten["environmentId"], BOX);
    assert_eq!(forgotten["endedThere"], true);
    let revoked = revoked.lock().unwrap().clone();
    assert!(!revoked.is_empty());
    assert!(revoked.iter().all(|url| url.ends_with("/oauth/mcp/revoke")));
}

#[tokio::test]
async fn nothing_is_listed_while_linked_environments_are_off() {
    let world = world("full-access").await;
    let here = linking(&Peer::new(false));
    *here.enabled.lock().unwrap() = false;
    let threads = world.service.threads.as_ref();
    let refused = list_links(threads, &here.links, &scope(Some("parent"))).await;
    assert_eq!(refused.unwrap_err(), linked_environments_off());
}

#[tokio::test]
async fn a_thread_below_full_access_neither_links_nor_unlinks() {
    let world = world("auto").await;
    let threads = world.service.threads.as_ref();
    let caller = scope(Some("parent"));
    let refused = check_here(&WRITES, &caller, threads).await;
    assert_eq!(refused.unwrap_err().code, "capability_denied");
}

#[test]
fn an_access_the_schema_does_not_name_is_left_to_node() {
    let arguments = json!({ "requestedAccess": "root" });
    assert_eq!(decode_link(arguments.as_object().unwrap()), None);
    let arguments = json!({ "hint": " vps ", "requestedAccess": "auto" });
    let decoded = decode_link(arguments.as_object().unwrap()).unwrap();
    assert_eq!(decoded.hint.as_deref(), Some("vps"));
}
