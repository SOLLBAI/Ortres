//! `authenticateMediaRequest` of `apps/server/src/auth/http.ts`: a ticket in the address, else what
//! signs any request in, and then one scope.

use serde_json::Value;

use super::super::Refusal;
use crate::auth::environment_auth::http_routes::Caller;
use crate::auth::environment_auth::{AuthenticatedSession, EnvironmentAuth};
use crate::auth::owner::Answering;
use crate::auth::session_store::AuthWebSocketTicketUse;
use crate::proxy::status;
use crate::socket::direct::refused_credential;
use axum::http::StatusCode;

/// Who a request came from. No `Debug`, like what it holds.
pub(in crate::http_without_node) struct Signed {
    auth: EnvironmentAuth,
    session: AuthenticatedSession,
}

/// `request` is what `node_request` read. Fails unless it is signed in and may do `scope`.
pub(in crate::http_without_node) async fn admit(
    sign_in: &Answering,
    request: &Value,
    scope: &str,
) -> Result<Signed, Refusal> {
    let Answering::Ortresd(routes) = sign_in else {
        return Err(Box::new(status(StatusCode::SERVICE_UNAVAILABLE)));
    };
    let auth = routes.auth().clone();
    let session = auth
        .authenticate_web_socket_upgrade(request, AuthWebSocketTicketUse::Media)
        .await
        .map_err(|error| refused_credential(&error))?;
    Caller::of(&session).require(scope)?;
    Ok(Signed { auth, session })
}

impl Signed {
    pub(super) fn may(&self, scope: &str) -> bool {
        Caller::of(&self.session).require(scope).is_ok()
    }

    /// Ends once the session is no longer valid, or that cannot be told. With `keeps_key` also once
    /// the session has another key than the one this request was signed with.
    pub(super) fn ended(
        &self,
        keeps_key: bool,
    ) -> impl Future<Output = ()> + Send + 'static + use<> {
        let (auth, id) = (self.auth.clone(), self.session.session_id.clone());
        let key = self.session.proof_key_thumbprint.clone();
        let key = key.filter(|_| keeps_key);
        async move {
            let ended = auth.sessions().await_invalidation(&id, key.as_deref());
            if let Err(error) = ended.await {
                tracing::error!(error = error.tag(), "could not check a stream's session");
            }
        }
    }
}
