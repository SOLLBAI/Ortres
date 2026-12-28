//! `subscribeAuthAccess` (apps/server/src/ws.ts). The snapshot is read from the database, which
//! Node writes. Node tells of each change, and of the sessions with a live socket, which only it
//! knows (the `authAccess` feed of OrtresdHostFeeds.ts). Nothing is written here.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use jiff::Timestamp;
use ortres_forge::node_calls::NodeCalls;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_store::auth_pairing_links::{self, ListActiveAuthPairingLinksInput, get_active_by_id};
use ortres_store::auth_sessions::{self, ListActiveAuthSessionsInput};
use ortres_store::{auth_connect_devices, payload_scalars::format_iso_millis};
use serde_json::{Value, json};

use crate::auth::environment_auth::bootstrap_exchange_result::by_session_priority;
use crate::auth::environment_auth::exchange_bootstrap_credential_for_access_token::{
    listed_pairing_links, marked_client_sessions,
};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::{
    active_pairing_links, to_connect_devices,
};
use crate::auth::session_store::web_socket_token_issue_error::to_auth_client_session;
use crate::db::Store;
use crate::methods::{hand_back, require_scope};
use crate::orchestrator_host_ports::host_events;
use crate::peer::rpc::SessionClient;

pub const SUBSCRIBE_AUTH_ACCESS: &str = "subscribeAuthAccess";
/// How long Node has to say it follows, before it gets the whole request.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

pub fn routes(
    router: Router,
    session: &SessionClient,
    db: &Arc<Store>,
    node: &Arc<NodeCalls>,
) -> Router {
    let (scopes, id) = (Arc::clone(&session.scopes), session.id.clone());
    let (db, node) = (Arc::clone(db), Arc::clone(node));
    router.stream(SUBSCRIBE_AUTH_ACCESS, move |_, _| {
        if let Err(failure) = require_scope(&scopes, "access:read") {
            return stream::once(async { Err(failure) }).boxed();
        }
        let Some(current_session_id) = id.clone() else {
            return stream::once(async { Err(hand_back()) }).boxed();
        };
        let feed = host_events::follow(&node, json!({ "topic": "authAccess" }));
        subscribe(Access {
            db: Arc::clone(&db),
            feed,
            current_session_id,
            now: Timestamp::now,
            ready_timeout: READY_TIMEOUT,
            connected: HashSet::new(),
            revision: 0,
        })
    })
}

pub(super) struct Access {
    pub db: Arc<Store>,
    pub feed: BoxStream<'static, Value>,
    pub current_session_id: String,
    pub now: fn() -> Timestamp,
    pub ready_timeout: Duration,
    /// Sessions with a live socket, as Node last told it.
    pub connected: HashSet<String>,
    /// That of the last event sent; none before the first snapshot.
    pub revision: u64,
}

pub(super) fn subscribe(access: Access) -> ChunkStream {
    stream::unfold(Some(access), |access| {
        async move {
            let mut access = access?;
            match access.next().await? {
                Ok(event) => Some((Ok(vec![event]), Some(access))),
                Err(failure) => Some((Err(failure), None)),
            }
        }
        .boxed()
    })
    .boxed()
}

impl Access {
    async fn next(&mut self) -> Option<Result<Value, Failure>> {
        loop {
            let message = if self.revision == 0 {
                match tokio::time::timeout(self.ready_timeout, self.feed.next()).await {
                    Ok(Some(message)) => message,
                    _ => return Some(Err(hand_back())),
                }
            } else {
                self.feed.next().await?
            };
            match message["type"].as_str() {
                // Sent again when Node had to start the feed again: what it did not tell in
                // between is in a new snapshot.
                Some("ready") => {
                    let ids = message["connectedSessionIds"].as_array();
                    self.connected = ids
                        .into_iter()
                        .flatten()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect();
                    return Some(self.snapshot().await);
                }
                // Nothing to add to before the first snapshot.
                _ if self.revision == 0 => {}
                // Device trust has no incremental event older clients could decode.
                Some("connectDevicesChanged") => return Some(self.snapshot().await),
                _ => return Some(Ok(self.change(message))),
            }
        }
    }

    fn change(&mut self, mut event: Value) -> Value {
        self.revision += 1;
        event["revision"] = json!(self.revision);
        let kind = event["type"].as_str().unwrap_or_default().to_owned();
        let session_id = event["payload"]["sessionId"].as_str().map(str::to_owned);
        if let Some(session_id) = session_id {
            if kind == "clientUpserted" {
                event["payload"]["current"] = json!(session_id == self.current_session_id);
            }
            if event["payload"]["connected"] == json!(true) {
                self.connected.insert(session_id);
            } else {
                self.connected.remove(&session_id);
            }
        }
        event
    }

    /// Before the first event a failed read hands the request to Node, which words its own.
    async fn snapshot(&mut self) -> Result<Value, Failure> {
        let db = Arc::clone(&self.db);
        let current = self.current_session_id.clone();
        let connected: Vec<String> = self.connected.iter().cloned().collect();
        let now = (self.now)();
        let read = tokio::task::spawn_blocking(move || {
            db.read(|connection| Some(read_snapshot(connection, &current, &connected, now)))
        })
        .await
        .ok()
        .flatten();
        let first = self.revision == 0;
        match read {
            Some(Ok(payload)) => {
                self.revision += 1;
                Ok(json!({
                    "version": 1,
                    "revision": self.revision,
                    "type": "snapshot",
                    "payload": payload,
                }))
            }
            Some(Err(message)) if !first => Err(access_error(message)),
            None if !first => Err(access_error("Failed to list sessions.")),
            _ => Err(hand_back()),
        }
    }
}

fn access_error(message: &str) -> Failure {
    Failure::Fail(json!({ "_tag": "AuthAccessStreamError", "message": message }))
}

/// `loadAuthAccessSnapshot`, with the messages of `ServerAuthInternalError`.
fn read_snapshot(
    connection: &rusqlite::Connection,
    current_session_id: &str,
    connected: &[String],
    now: Timestamp,
) -> Result<Value, &'static str> {
    const LINKS: &str = "Failed to list pairing links.";
    const SESSIONS: &str = "Failed to list sessions.";
    const DEVICES: &str = "Failed to update Ortres Connect devices.";
    let now_ms = now.as_millisecond();

    let repository = auth_pairing_links::make(connection);
    let links = get_active_by_id::make(&repository)
        .list_active(&ListActiveAuthPairingLinksInput {
            now: format_iso_millis(now_ms),
        })
        .map_err(|_| LINKS)?;
    let links = listed_pairing_links(active_pairing_links(links), None);

    let mut sessions: Vec<_> = auth_sessions::make(connection)
        .list_active(&ListActiveAuthSessionsInput {
            now_ms,
            connected_session_ids: Some(connected.to_vec()),
        })
        .map_err(|_| SESSIONS)?
        .into_iter()
        .map(|row| {
            let is_connected = connected.contains(&row.session_id);
            to_auth_client_session(row, is_connected)
        })
        .collect();
    sessions.sort_by(by_session_priority);
    let sessions = marked_client_sessions(sessions, current_session_id);

    let devices = auth_connect_devices::make(connection)
        .list()
        .map_err(|_| DEVICES)?;

    Ok(json!({
        "pairingLinks": serde_json::to_value(links).map_err(|_| LINKS)?,
        "clientSessions": serde_json::to_value(sessions).map_err(|_| SESSIONS)?,
        "connectDevices": serde_json::to_value(to_connect_devices(devices)).map_err(|_| DEVICES)?,
    }))
}
