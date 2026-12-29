//! The `authAccess` feed of a server without Node (OrtresdAuthAccessFeed.ts), for
//! `auth/access_stream.rs`: the sessions with a live socket, then each change.

use futures::{FutureExt as _, Stream, StreamExt as _, stream};
use serde_json::{Value, json};

use super::feeds::Events;
use crate::auth::environment_auth::exchange_bootstrap_credential_for_access_token::marked_client_sessions;
use crate::auth::environment_auth::{EnvironmentAuth, WithPermissions, auth_scope_response};
use crate::auth::owner::{self, Answering};
use crate::auth::pairing_grant_store::BootstrapCredentialChange;
use crate::auth::session_store::SessionCredentialChange;

/// `None` while nobody can sign in here.
pub fn events() -> Option<Events> {
    match owner::sign_in() {
        Answering::Ortresd(routes) => Some(events_of(routes.auth())),
        Answering::Node | Answering::Nobody => None,
    }
}

fn events_of(auth: &EnvironmentAuth) -> Events {
    // Before the sessions are read, so that no change falls between them.
    let changes = stream::select(
        auth.pairing_link_changes().map(of_link),
        auth.sessions().stream_changes().map(of_session),
    );
    let auth = auth.clone();
    async move { ready(&auth, changes).await }
        .flatten_stream()
        .boxed()
}

async fn ready(
    auth: &EnvironmentAuth,
    changes: impl Stream<Item = Value> + Send + 'static,
) -> Events {
    match auth.sessions().list_active().await {
        Ok(active) => {
            let connected = active.into_iter().filter(|session| session.connected);
            let ids: Vec<String> = connected.map(|session| session.session_id).collect();
            stream::iter([json!({ "type": "ready", "connectedSessionIds": ids })])
                .chain(changes)
                .boxed()
        }
        Err(_) => {
            tracing::warn!("the signed-in clients cannot be read, so nobody is told of them");
            stream::empty().boxed()
        }
    }
}

/// Whoever asked numbers the events and marks its own session.
fn event(kind: &str, payload: &impl serde::Serialize) -> Value {
    json!({ "version": 1, "revision": 0, "type": kind, "payload": payload })
}

fn of_link(change: BootstrapCredentialChange) -> Value {
    match change {
        BootstrapCredentialChange::PairingLinkUpserted { mut pairing_link } => {
            let response = auth_scope_response(std::mem::take(&mut pairing_link.scopes));
            pairing_link.scopes = response.scopes;
            let payload = WithPermissions {
                listed: pairing_link,
                permissions: response.permissions,
            };
            event("pairingLinkUpserted", &payload)
        }
        BootstrapCredentialChange::PairingLinkRemoved { id } => {
            event("pairingLinkRemoved", &json!({ "id": id }))
        }
        BootstrapCredentialChange::ConnectDevicesChanged => {
            json!({ "type": "connectDevicesChanged" })
        }
    }
}

fn of_session(change: SessionCredentialChange) -> Value {
    match change {
        SessionCredentialChange::ClientUpserted { client_session } => {
            let marked = marked_client_sessions(vec![client_session], "ortresd");
            event("clientUpserted", &marked.first())
        }
        SessionCredentialChange::ClientRemoved { session_id } => {
            event("clientRemoved", &json!({ "sessionId": session_id }))
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::auth::environment_auth::http_routes::tests::server;
    use crate::auth::pairing_grant_store::{AuthConnectDeviceRequest, AuthPairingLink};
    use crate::auth::session_store::AuthClientSession;

    const GOLDEN: &str = include_str!("../../../../fixtures/golden/server_answers/node.json");

    fn scopes() -> Vec<String> {
        ["orchestration:read", "settings:write"]
            .map(str::to_owned)
            .to_vec()
    }

    fn millis(time: &str) -> i64 {
        time.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    fn session(id: &str, connected: bool) -> SessionCredentialChange {
        let at = millis("2027-01-15T07:00:00.000Z");
        SessionCredentialChange::ClientUpserted {
            client_session: AuthClientSession {
                session_id: id.to_owned(),
                subject: "owner".to_owned(),
                scopes: scopes(),
                method: "bearer-access-token".to_owned(),
                client: json!({ "deviceType": "desktop", "label": "Laptop" }),
                issued_at_ms: at,
                expires_at_ms: millis("2027-01-15T07:05:00.250Z"),
                last_connected_at_ms: connected.then_some(at),
                connected,
                current: true,
            },
        }
    }

    #[test]
    fn tells_each_change_as_node_does() {
        let link = AuthPairingLink {
            id: "link-1".to_owned(),
            scopes: scopes(),
            subject: "one-time-token".to_owned(),
            label: None,
            created_at: "2027-01-15T07:00:00.000Z".to_owned(),
            expires_at: "2027-01-15T07:05:00.250Z".to_owned(),
            connect_device_request: None,
        };
        let asked = AuthPairingLink {
            label: Some("Phone".to_owned()),
            connect_device_request: Some(AuthConnectDeviceRequest {
                verification_code: "1234".to_owned(),
                client: Some(json!({ "deviceType": "mobile" })),
            }),
            ..link.clone()
        };
        let links = [
            BootstrapCredentialChange::PairingLinkUpserted { pairing_link: link },
            BootstrapCredentialChange::PairingLinkUpserted {
                pairing_link: asked,
            },
            BootstrapCredentialChange::PairingLinkRemoved {
                id: "link-1".to_owned(),
            },
            BootstrapCredentialChange::ConnectDevicesChanged,
        ];
        let sessions = [
            session("one", true),
            session("two", false),
            SessionCredentialChange::ClientRemoved {
                session_id: "two".to_owned(),
            },
        ];
        let told = links.map(of_link).into_iter();
        let told: Vec<Value> = told.chain(sessions.map(of_session)).collect();
        let golden: Value = serde_json::from_str(GOLDEN).unwrap();
        // The first is that the feed is ready.
        assert_eq!(told, golden["access"].as_array().unwrap()[1..]);
    }

    #[tokio::test]
    async fn is_ready_first_and_then_tells_of_a_new_pairing_link() {
        let server = server().await;
        let auth = server.routes.auth();
        let mut events = events_of(auth);
        let issued = auth.issue_startup_pairing_credential().await.unwrap();
        let ready = json!({ "type": "ready", "connectedSessionIds": [] });
        assert_eq!(events.next().await, Some(ready));
        let told = events.next().await.unwrap();
        assert_eq!(told["type"], "pairingLinkUpserted");
        assert_eq!(told["payload"]["id"], issued.id.as_str());
        assert!(!told.to_string().contains(issued.credential.value()));
    }
}
