//! `provider.auth.*` and `server.logoutAcpRegistry`. Credentials and redirect addresses pass
//! through: never log a payload.

pub(crate) mod antigravity;
pub(crate) mod chat_gpt;
pub(crate) mod own_chat_gpt;

use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use futures::future::{FutureExt as _, join_all, ready};
use futures::stream::{self, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use serde_json::{Value, json};

use self::own_chat_gpt::OwnChatGpt;
use crate::methods::{HandBack, gate, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::peer::rpc::SessionClient;
use crate::provider::provider_auth_rpc::{self, read_instance};
use crate::provider::provider_auth_service::ProviderAuthService;

const START: &str = "provider.auth.start";
const RESPOND: &str = "provider.auth.respond";
const COMPLETE: &str = "provider.auth.complete";
const CANCEL: &str = "provider.auth.cancel";
const REMOVE_METHOD: &str = "provider.auth.removeMethod";
const LOGOUT: &str = "provider.auth.logout";
const SUBSCRIBE: &str = "provider.auth.subscribe";
const LOGOUT_ACP_REGISTRY: &str = "server.logoutAcpRegistry";
const IMPORT_PROFILE: &str = "provider.chatgpt.import-profile";
const RECONNECT_PROFILE: &str = "provider.chatgpt.reconnect-profile";

const SCOPE: &str = "providers:manage";
const UNARY: [&str; 6] = [START, RESPOND, COMPLETE, CANCEL, REMOVE_METHOD, LOGOUT];

const INSTANCE: &str = "acpManagementInstance";
const REFRESH_INSTANCE: &str = "acpManagementRefresh";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// A probe may first install the agent.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(150);

pub fn handles(tag: &str) -> bool {
    matches!(tag, SUBSCRIBE | LOGOUT_ACP_REGISTRY | IMPORT_PROFILE) || UNARY.contains(&tag)
}

pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        START => provider_auth_rpc::read_start(payload).is_some(),
        RESPOND => provider_auth_rpc::read_respond(payload).is_some(),
        COMPLETE => provider_auth_rpc::read_complete(payload).is_some(),
        CANCEL => provider_auth_rpc::read_cancel(payload).is_some(),
        REMOVE_METHOD => provider_auth_rpc::read_remove_method(payload).is_some(),
        IMPORT_PROFILE => provider_auth_rpc::read_import_profile(payload).is_some(),
        _ => read_instance(payload).is_some(),
    }
}

#[derive(Default)]
struct Own {
    service: OnceLock<ProviderAuthService>,
    chat_gpt: OnceLock<OwnChatGpt>,
}

/// The sign-ins of this process.
#[derive(Clone, Default)]
struct SignIns {
    own: Arc<Own>,
}

static SIGN_INS: LazyLock<SignIns> = LazyLock::new(SignIns::default);

fn failed(failure: Failure) -> ChunkStream {
    stream::once(ready(Err(failure))).boxed()
}

fn operation_refusal(reason: &str, message: &str) -> Value {
    json!({ "_tag": "AcpRegistryOperationError", "reason": reason, "message": message })
}

impl SignIns {
    /// Waits until the tokens that were being renewed are saved.
    async fn close(&self) {
        if let Some(chat_gpt) = self.own.chat_gpt.get() {
            chat_gpt.settled().await;
        }
    }

    async fn answer(
        service: &ProviderAuthService,
        tag: &str,
        payload: &Value,
        session_id: &str,
    ) -> Result<Value, Failure> {
        match tag {
            START => {
                let input = provider_auth_rpc::read_start(payload).ok_or_else(gate)?;
                provider_auth_rpc::start(service, input, session_id).await
            }
            RESPOND => {
                let input = provider_auth_rpc::read_respond(payload).ok_or_else(gate)?;
                provider_auth_rpc::respond(service, input, session_id).await
            }
            COMPLETE => {
                let input = provider_auth_rpc::read_complete(payload).ok_or_else(gate)?;
                provider_auth_rpc::complete(service, input, session_id).await
            }
            CANCEL => {
                let input = provider_auth_rpc::read_cancel(payload).ok_or_else(gate)?;
                provider_auth_rpc::cancel(service, input, session_id).await
            }
            REMOVE_METHOD => {
                let input = provider_auth_rpc::read_remove_method(payload).ok_or_else(gate)?;
                provider_auth_rpc::remove_method(service, input).await
            }
            LOGOUT => {
                let instance_id = read_instance(payload).ok_or_else(gate)?;
                provider_auth_rpc::logout(service, instance_id).await
            }
            IMPORT_PROFILE => {
                let input = provider_auth_rpc::read_import_profile(payload).ok_or_else(gate)?;
                provider_auth_rpc::import_profile(service, input).await
            }
            RECONNECT_PROFILE => {
                let input = provider_auth_rpc::read_reconnect_profile(payload).ok_or_else(gate)?;
                provider_auth_rpc::reconnect_profile(service, input).await
            }
            _ => Err(gate()),
        }
    }

    /// `server.logoutAcpRegistry`. Node says what the agent's last probe found, and probes again.
    async fn logout_acp_registry(
        service: &ProviderAuthService,
        node: &NodeCalls,
        instance_id: String,
    ) -> Result<Value, Failure> {
        let payload = json!({ "instanceId": instance_id });
        let instance = node.call(INSTANCE, payload.clone(), CALL_TIMEOUT).await;
        let instance = instance.map_err(|_| hand_back_because(HandBack::NodeCall))?;
        if let Some(refused) = instance.get("refused") {
            return Err(Failure::Fail(refused.clone()));
        }
        if instance["canLogout"] != true {
            return Err(Failure::Fail(operation_refusal(
                "logout_unsupported",
                "The ACP agent does not advertise logout.",
            )));
        }
        service.logout(&instance_id).await.map_err(|error| {
            let mut cause = json!({ "name": "ProviderSetupError", "message": error.detail });
            if let Some(reason) = error.cause {
                cause["cause"] = *reason;
            }
            let message = "Could not sign out of the ACP agent.";
            let mut refusal = operation_refusal("logout_failed", message);
            refusal["cause"] = cause;
            Failure::Fail(refusal)
        })?;
        // Signed out all the same: the next probe finds it.
        if node
            .call(REFRESH_INSTANCE, payload, REFRESH_TIMEOUT)
            .await
            .is_err()
        {
            eprintln!("ortresd: Node did not refresh a provider that signed out");
        }
        Ok(json!({ "loggedOut": true }))
    }

    /// Hands back a request of no session.
    async fn answer_client(
        &self,
        node: &NodeCalls,
        tag: &str,
        payload: &Value,
        client: &SessionClient,
    ) -> Result<Value, Failure> {
        require_scope(&client.scopes, SCOPE)?;
        let (service, instance_id, session_id) = self.client_target(payload, client)?;
        if tag == LOGOUT_ACP_REGISTRY {
            return Self::logout_acp_registry(service, node, instance_id).await;
        }
        Self::answer(service, tag, payload, session_id).await
    }

    fn client_target<'a>(
        &'a self,
        payload: &Value,
        client: &'a SessionClient,
    ) -> Result<(&'a ProviderAuthService, String, &'a str), Failure> {
        let instance_id = read_instance(payload).ok_or_else(gate)?;
        match (self.own.service.get(), &client.id) {
            (Some(service), Some(session_id)) => Ok((service, instance_id, session_id.as_str())),
            _ => Err(hand_back_because(HandBack::Unsupported)),
        }
    }

    fn subscribe_client(&self, payload: &Value, client: &SessionClient) -> ChunkStream {
        let target =
            require_scope(&client.scopes, SCOPE).and_then(|()| self.client_target(payload, client));
        match target {
            Ok((service, instance_id, session_id)) => {
                provider_auth_rpc::subscribe(service, &instance_id, session_id)
            }
            Err(failure) => failed(failure),
        }
    }

    fn routes(&self, router: Router, client: &SessionClient, node: &Arc<NodeCalls>) -> Router {
        let alone = self.own.service.get().map(|_| RECONNECT_PROFILE);
        let router = UNARY
            .into_iter()
            .chain([IMPORT_PROFILE, LOGOUT_ACP_REGISTRY])
            .chain(alone)
            .fold(router, |router, tag| {
                let (sign_ins, client, node) = (self.clone(), client.clone(), Arc::clone(node));
                router.unary(tag, move |payload, _| {
                    let (sign_ins, client, node) =
                        (sign_ins.clone(), client.clone(), Arc::clone(&node));
                    async move { sign_ins.answer_client(&node, tag, &payload, &client).await }
                        .boxed()
                })
            });
        let (sign_ins, client) = (self.clone(), client.clone());
        router.stream(SUBSCRIBE, move |payload, _| {
            sign_ins.subscribe_client(&payload, &client)
        })
    }
}

/// The methods of one client, whose session owns the sign-ins it starts.
pub fn routes(router: Router, client: &SessionClient, node: &Arc<NodeCalls>) -> Router {
    SIGN_INS.routes(router, client, node)
}

/// Has `service`, which has the instances of this process, answer every client from now on.
pub fn answer_alone(service: ProviderAuthService) {
    if SIGN_INS.own.service.set(service).is_err() {
        tracing::error!("The sign-ins of this process already answer the clients");
    }
}

/// Has [`close_all`] wait for the tokens that these connections renew. Before any of them is made.
pub fn settle_at_end(chat_gpt: OwnChatGpt) {
    if SIGN_INS.own.chat_gpt.set(chat_gpt).is_err() {
        tracing::error!("This process already keeps its ChatGPT connections");
    }
}

/// Ends the sign-ins of this process; see `SignIns::close`.
pub async fn close_all() {
    SIGN_INS.close().await;
}

#[cfg(test)]
#[path = "provider_sign_in_tests.rs"]
mod tests;
