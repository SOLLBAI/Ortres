//! `subscribeAuthAccess` from the sign-in of this process, where `auth/access_stream.rs` waits for
//! what Node tells.

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use serde::Serialize;
use serde_json::{Value, json};

use crate::auth::access_stream::SUBSCRIBE_AUTH_ACCESS;
use crate::auth::environment_auth::exchange_bootstrap_credential_for_access_token::marked_client_sessions;
use crate::auth::environment_auth::{
    EnvironmentAuth, ServerAuthInternalError, WithPermissions, auth_scope_response,
};
use crate::auth::pairing_grant_store::BootstrapCredentialChange;
use crate::auth::session_store::SessionCredentialChange;
use crate::methods::{hand_back, require_scope};
use crate::peer::rpc::SessionClient;

pub(super) fn routes(router: Router, client: &SessionClient, auth: &EnvironmentAuth) -> Router {
    let (client, auth) = (client.clone(), auth.clone());
    router.stream(SUBSCRIBE_AUTH_ACCESS, move |_, _| {
        let session_id = require_scope(&client.scopes, "access:read")
            .and_then(|()| client.id.clone().ok_or_else(hand_back));
        match session_id {
            Ok(session_id) => follow(auth.clone(), session_id),
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        }
    })
}

enum Change {
    Session(SessionCredentialChange),
    PairingLink(BootstrapCredentialChange),
}

struct Access {
    auth: EnvironmentAuth,
    session_id: String,
    changes: BoxStream<'static, Change>,
    /// That of the last event sent.
    revision: u64,
}

fn follow(auth: EnvironmentAuth, session_id: String) -> ChunkStream {
    // Both before the snapshot is read, so that no change is missed.
    let sessions = auth.sessions().stream_changes().map(Change::Session);
    let links = auth.pairing_link_changes().map(Change::PairingLink);
    let access = Access {
        changes: stream::select(sessions, links).boxed(),
        auth,
        session_id,
        revision: 0,
    };
    stream::unfold(Some(access), |access| async move {
        let mut access = access?;
        match access.next().await? {
            Ok(event) => Some((Ok(vec![event]), Some(access))),
            Err(failure) => Some((Err(failure), None)),
        }
    })
    .boxed()
}

impl Access {
    async fn next(&mut self) -> Option<Result<Value, Failure>> {
        let event = if self.revision == 0 {
            snapshot(&self.auth, &self.session_id).await
        } else {
            match self.changes.next().await? {
                Change::Session(change) => self.of_session(change),
                Change::PairingLink(BootstrapCredentialChange::PairingLinkUpserted {
                    pairing_link: mut link,
                }) => {
                    let response = auth_scope_response(std::mem::take(&mut link.scopes));
                    link.scopes = response.scopes;
                    let link = WithPermissions {
                        listed: link,
                        permissions: response.permissions,
                    };
                    encoded(&link).map(|link| ("pairingLinkUpserted", link))
                }
                Change::PairingLink(BootstrapCredentialChange::PairingLinkRemoved { id }) => {
                    Ok(("pairingLinkRemoved", json!({ "id": id })))
                }
                // Device trust has no event of its own that older clients could read.
                Change::PairingLink(BootstrapCredentialChange::ConnectDevicesChanged) => {
                    snapshot(&self.auth, &self.session_id).await
                }
            }
        };
        self.revision += 1;
        Some(event.map(|(kind, payload)| {
            json!({
                "version": 1,
                "revision": self.revision,
                "type": kind,
                "payload": payload,
            })
        }))
    }

    fn of_session(
        &self,
        change: SessionCredentialChange,
    ) -> Result<(&'static str, Value), Failure> {
        match change {
            SessionCredentialChange::ClientUpserted { client_session } => {
                let marked = marked_client_sessions(vec![client_session], &self.session_id);
                let session = marked.first().map(encoded).transpose()?;
                Ok(("clientUpserted", session.unwrap_or_default()))
            }
            SessionCredentialChange::ClientRemoved { session_id } => {
                Ok(("clientRemoved", json!({ "sessionId": session_id })))
            }
        }
    }
}

/// `loadAuthAccessSnapshot`.
async fn snapshot(
    auth: &EnvironmentAuth,
    session_id: &str,
) -> Result<(&'static str, Value), Failure> {
    let links = auth.list_pairing_links(None).await.map_err(failed)?;
    let sessions = auth.list_client_sessions(session_id).await;
    let sessions = sessions.map_err(failed)?;
    let devices = auth.list_connect_devices().await.map_err(failed)?;
    let payload = json!({
        "pairingLinks": encoded(&links)?,
        "clientSessions": encoded(&sessions)?,
        "connectDevices": encoded(&devices)?,
    });
    Ok(("snapshot", payload))
}

fn failed(error: ServerAuthInternalError) -> Failure {
    Failure::Fail(json!({ "_tag": "AuthAccessStreamError", "message": error.to_string() }))
}

fn encoded(value: &impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::Die(json!(error.to_string())))
}
