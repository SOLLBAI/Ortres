//! What Node asks of Ortres Connect while ortresd owns sign-in
//! (`apps/server/src/ortresd/OrtresdConnect.ts`), over the connection that only the Node process
//! this one started can open.

use std::sync::Arc;

use futures::stream::{self, BoxStream, StreamExt as _};
use futures::{FutureExt as _, future};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use super::owner::{Answering, AuthOwner};
use crate::cloud::connect_owner::ConnectOwner;

const START: &str = "internal.connect.start";
const STOP: &str = "internal.connect.stop";
const INSPECT: &str = "internal.connect.inspectConnector";
const TUNNEL_CONNECTED: &str = "internal.connect.tunnelConnected";
const CATCH_UPS: &str = "internal.connect.catchUps";

fn connect(owner: &AuthOwner) -> Result<Arc<ConnectOwner>, Failure> {
    match owner.answering() {
        Answering::Ortresd(routes) => Ok(Arc::clone(routes.connect())),
        Answering::Node | Answering::Nobody => {
            Err(Failure::Die(json!("ortresd does not own Ortres Connect")))
        }
    }
}

fn events(events: BoxStream<'static, ()>) -> ChunkStream {
    events.map(|()| Ok(vec![Value::Null])).boxed()
}

fn refused(failure: Failure) -> ChunkStream {
    stream::once(future::ready(Err(failure))).boxed()
}

/// Its own task, so that a Node that is killed meanwhile does not stop it halfway.
async fn stop(connect: Arc<ConnectOwner>) -> Result<Value, Failure> {
    tokio::spawn(async move { connect.close(true).await })
        .await
        .map(|()| Value::Null)
        .map_err(|_| Failure::Die(json!("Ortres Connect did not stop")))
}

pub(super) fn routes(router: Router, owner: &Arc<AuthOwner>) -> Router {
    let (starting, stopping) = (Arc::clone(owner), Arc::clone(owner));
    let (asked, connected, caught_up) = (Arc::clone(owner), Arc::clone(owner), Arc::clone(owner));
    router
        .unary(START, move |payload, _| {
            let started = connect(&starting).and_then(|connect| {
                let origin = payload["localOrigin"]
                    .as_str()
                    .ok_or_else(|| Failure::Die(json!(format!("Invalid payload for {START}"))))?;
                connect.start(origin.to_owned());
                Ok(Value::Null)
            });
            future::ready(started).boxed()
        })
        .unary(STOP, move |_, _| {
            let connect = connect(&stopping);
            async move { stop(connect?).await }.boxed()
        })
        .unary(INSPECT, move |_, _| {
            let connect = connect(&asked);
            async move { Ok(json!(connect?.inspect_connector().await)) }.boxed()
        })
        .stream(TUNNEL_CONNECTED, move |_, _| match connect(&connected) {
            Ok(connect) => events(connect.tunnel_connected()),
            Err(failure) => refused(failure),
        })
        .stream(CATCH_UPS, move |_, _| match connect(&caught_up) {
            Ok(connect) => events(connect.catch_ups()),
            Err(failure) => refused(failure),
        })
}
