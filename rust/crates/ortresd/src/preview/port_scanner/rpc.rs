//! `preview.stopLocalServer` and `subscribeDiscoveredLocalServers`, as apps/server/src/ws.ts
//! answers them, and `internal.previewPorts.*`, with which Node's `PortDiscovery` reaches this
//! scanner (apps/server/src/ortresd/OrtresdPortDiscovery.ts).
//!
//! Node must never run a scanner beside this one, so every input the contract takes is answered
//! here, and Node passes on what reaches it, as from an encrypted client.

use std::sync::{Arc, OnceLock};

use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::discovery::{NodeRegistrations, PortDiscovery, TerminalProcesses};
use super::parse::{
    CONFIGURED_URLS_MAX_ITEMS, MAX_SAFE_INTEGER, PREVIEW_URL_MAX_LENGTH, Server, TerminalOwner,
};
use crate::methods::{HandBack, hand_back_because};
use crate::provider::unavailable_provider_snapshot::now_iso;

pub const STOP_LOCAL_SERVER: &str = "preview.stopLocalServer";
pub const SUBSCRIBE_LOCAL_SERVERS: &str = "subscribeDiscoveredLocalServers";
pub const STOP_LOCAL_SERVER_SCOPE: &str = "terminal:operate";
pub const SUBSCRIBE_LOCAL_SERVERS_SCOPE: &str = "orchestration:read";

const REGISTER: &str = "internal.previewPorts.register";
const SCAN: &str = "internal.previewPorts.scan";
const RETAIN: &str = "internal.previewPorts.retain";
const SUBSCRIBE: &str = "internal.previewPorts.subscribe";
const STOP: &str = "internal.previewPorts.stop";

/// Set once Node has reported its listener, before a client can connect.
pub static PORT_DISCOVERY: OnceLock<Arc<PortDiscovery>> = OnceLock::new();

type Discovery = Result<Arc<PortDiscovery>, Failure>;

fn discovery() -> Discovery {
    let discovery = PORT_DISCOVERY.get().cloned();
    discovery.ok_or_else(|| hand_back_because(HandBack::Gate))
}

/// An integer from 1 to `max`.
fn positive_int(value: &Value, max: i64) -> Option<i64> {
    let number = match value.as_i64() {
        Some(number) => number,
        // JavaScript reads `1.0` as an integer.
        None => {
            let number = value.as_f64().filter(|number| number.fract() == 0.0)?;
            (number.abs() <= MAX_SAFE_INTEGER as f64).then_some(number as i64)?
        }
    };
    (1..=max).contains(&number).then_some(number)
}

/// `PreviewStopLocalServerInput`.
fn stop_input(payload: &Value) -> Option<(i64, u16)> {
    let pid = positive_int(payload.get("pid")?, MAX_SAFE_INTEGER)?;
    let port = positive_int(payload.get("port")?, i64::from(u16::MAX))?;
    Some((pid, u16::try_from(port).ok()?))
}

/// `ConfiguredLocalServerUrls`, which may be left out.
fn configured_urls(payload: &Value) -> Option<Vec<String>> {
    let urls = match payload.as_object()?.get("configuredUrls") {
        None | Some(Value::Null) => return Some(Vec::new()),
        Some(urls) => urls.as_array()?,
    };
    if urls.len() > CONFIGURED_URLS_MAX_ITEMS {
        return None;
    }
    urls.iter()
        .map(|url| {
            let url = js_trim(url.as_str()?);
            let length = url.encode_utf16().count();
            (1..=PREVIEW_URL_MAX_LENGTH)
                .contains(&length)
                .then(|| url.to_owned())
        })
        .collect()
}

/// Node answers what these refuse with its own decoding error.
pub fn is_valid_stop(payload: &Value) -> bool {
    stop_input(payload).is_some()
}

pub fn is_valid_subscribe(payload: &Value) -> bool {
    configured_urls(payload).is_some()
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

async fn stop_with(discovery: Discovery, payload: &Value) -> Result<Value, Failure> {
    let (pid, port) = stop_input(payload).ok_or_else(|| invalid(STOP_LOCAL_SERVER))?;
    let discovery = discovery?;
    // On its own task, so a client that leaves cannot end it between telling an agent's CLI about
    // the stop and the signal.
    let stopped = tokio::spawn(async move { discovery.stop_server(pid, port).await }).await;
    match stopped {
        Ok(Ok(())) => Ok(Value::Null),
        Ok(Err(error)) => Err(Failure::Fail(error.to_json())),
        Err(error) => Err(Failure::Die(json!(error.to_string()))),
    }
}

/// `preview.stopLocalServer`.
pub async fn stop_local_server(payload: Value) -> Result<Value, Failure> {
    stop_with(discovery(), &payload).await
}

fn to_json(servers: &[Server]) -> Value {
    servers.iter().map(Server::to_json).collect()
}

/// `DiscoveredLocalServerList`, stamped now.
fn server_list(servers: &[Server]) -> Value {
    json!({
        "servers": to_json(servers),
        "scannedAt": now_iso(),
        "configuredUrlProbing": true,
    })
}

fn failed(failure: Failure) -> ChunkStream {
    stream::once(async { Err(failure) }).boxed()
}

/// Each value of `receiver` as its own chunk. `held` lives as long as the stream.
fn chunks<T: Send + 'static>(
    receiver: mpsc::UnboundedReceiver<Value>,
    held: T,
) -> impl futures::Stream<Item = Result<Vec<Value>, Failure>> + Send {
    stream::unfold((receiver, held), |(mut receiver, held)| async move {
        let value = receiver.recv().await?;
        Some((Ok(vec![value]), (receiver, held)))
    })
}

fn subscribe_with(discovery: Discovery, payload: &Value) -> ChunkStream {
    let discovery = match discovery {
        Ok(discovery) => discovery,
        Err(failure) => return failed(failure),
    };
    let Some(urls) = configured_urls(payload) else {
        return failed(invalid(SUBSCRIBE_LOCAL_SERVERS));
    };
    stream::once(async move {
        let retention = discovery.retain().await;
        let initial = discovery.scan(&urls).await;
        let (sender, changes) = mpsc::unbounded_channel();
        // Received only while this stream lives, so a failed send has nobody to reach.
        let _ = sender.send(server_list(&initial));
        let subscription = discovery.subscribe(&urls, initial, move |servers| {
            let _ = sender.send(server_list(&servers));
        });
        chunks(changes, (subscription, retention))
    })
    .flatten()
    .boxed()
}

/// `subscribeDiscoveredLocalServers`.
pub fn subscribe_local_servers(payload: &Value) -> ChunkStream {
    subscribe_with(discovery(), payload)
}

/// `PortDiscovery.subscribe` for Node: the lists that differ from `initialSnapshot` and then from
/// each other.
fn node_subscribe(discovery: Discovery, payload: &Value) -> ChunkStream {
    let discovery = match discovery {
        Ok(discovery) => discovery,
        Err(failure) => return failed(failure),
    };
    let snapshot = payload.get("initialSnapshot").and_then(Value::as_array);
    let snapshot: Option<Vec<Server>> =
        snapshot.and_then(|servers| servers.iter().map(Server::from_json).collect());
    let (Some(urls), Some(snapshot)) = (configured_urls(payload), snapshot) else {
        return failed(invalid(SUBSCRIBE));
    };
    let (sender, changes) = mpsc::unbounded_channel();
    let subscription = discovery.subscribe(&urls, snapshot, move |servers| {
        let _ = sender.send(to_json(&servers));
    });
    chunks(changes, subscription).boxed()
}

/// One value once the scanner is retained, and then none until the stream ends.
fn node_retain(discovery: Discovery) -> ChunkStream {
    let discovery = match discovery {
        Ok(discovery) => discovery,
        Err(failure) => return failed(failure),
    };
    stream::once(async move {
        let retention = discovery.retain().await;
        let first = stream::once(async { Ok(vec![Value::Null]) });
        first.chain(stream::once(async move {
            let _retention = retention;
            std::future::pending().await
        }))
    })
    .flatten()
    .boxed()
}

/// All that Node registered, by `internal.previewPorts.register`.
fn registrations(payload: &Value) -> Option<NodeRegistrations> {
    let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
    let terminals = payload.get("terminals")?.as_array()?.iter();
    let terminals: Option<Vec<TerminalProcesses>> = terminals
        .map(|terminal| {
            let process_ids = terminal.get("processIds")?.as_array()?.iter();
            let process_ids = process_ids.map(|pid| positive_int(pid, MAX_SAFE_INTEGER));
            Some(TerminalProcesses {
                owner: TerminalOwner {
                    thread_id: text(terminal, "threadId")?,
                    terminal_id: text(terminal, "terminalId")?,
                },
                process_ids: process_ids.collect::<Option<_>>()?,
            })
        })
        .collect();
    Some(NodeRegistrations {
        terminals: terminals?,
        running_agents: payload.get("runningAgents")?.as_u64()?,
        ended_agents: payload.get("endedAgents")?.as_u64()?,
    })
}

type GetDiscovery = Arc<dyn Fn() -> Discovery + Send + Sync>;

fn routes_with(router: Router, discovery: GetDiscovery) -> Router {
    let (scan, retain, subscribe, stop) = (
        Arc::clone(&discovery),
        Arc::clone(&discovery),
        Arc::clone(&discovery),
        Arc::clone(&discovery),
    );
    router
        .unary(REGISTER, move |payload, _| {
            let registered = discovery().and_then(|discovery| {
                let all = registrations(&payload).ok_or_else(|| invalid(REGISTER))?;
                discovery.set_node_registrations(all);
                Ok(Value::Null)
            });
            std::future::ready(registered).boxed()
        })
        .unary(SCAN, move |payload, _| {
            let discovery = scan();
            async move {
                let urls = configured_urls(&payload).ok_or_else(|| invalid(SCAN))?;
                Ok(to_json(&discovery?.scan(&urls).await))
            }
            .boxed()
        })
        .stream(RETAIN, move |_, _| node_retain(retain()))
        .stream(SUBSCRIBE, move |payload, _| {
            node_subscribe(subscribe(), &payload)
        })
        .unary(STOP, move |payload, _| {
            let discovery = stop();
            async move { stop_with(discovery, &payload).await }.boxed()
        })
}

/// The internal methods of Node's `PortDiscovery`.
pub fn routes(router: Router) -> Router {
    routes_with(router, Arc::new(discovery))
}

#[cfg(test)]
pub(super) mod for_tests {
    use super::*;

    pub async fn stop(discovery: Arc<PortDiscovery>, payload: Value) -> Result<Value, Failure> {
        stop_with(Ok(discovery), &payload).await
    }

    pub fn subscribe(discovery: Arc<PortDiscovery>, payload: &Value) -> ChunkStream {
        subscribe_with(Ok(discovery), payload)
    }

    pub fn routes(discovery: Arc<PortDiscovery>) -> Router {
        routes_with(Router::new(), Arc::new(move || Ok(Arc::clone(&discovery))))
    }
}
