#![allow(dead_code)]
//! The sign-ins of the built-in drivers as `ProviderAuthService` reads them.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{BoxStream, StreamExt};
use ortres_provider::provider_acp_registry::server_driver::AcpRegistryAuthController;
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthRespondInput, ProviderAuthResponse,
    ProviderAuthStartOptions, ProviderAuthState, ProviderSetupError,
};
use ortres_provider::provider_cursor::server_auth::ProviderAuthController as CursorController;
use serde_json::Value;
use tokio::sync::broadcast;

use super::antigravity_auth::pending::{
    ProviderAuthCompleteInput as AntigravityCompleteInput,
    ProviderAuthRespondInput as AntigravityRespondInput,
    ProviderAuthResponse as AntigravityResponse, is_logout_prompt,
};
use super::antigravity_auth::{
    AntigravityAuth, AntigravityAuthRuntime, ProviderAuthState as AntigravityState,
};
use super::built_in_drivers::BuiltInDriverMembers;
use super::drivers::antigravity_driver::code::DisposableRuntime;
use super::provider_auth_service::{
    ProviderAuthController, ProviderAuthInstance, ProviderAuthInstances,
};
use super::provider_instance_registry::{ProviderInstance, ProviderInstanceRegistry};
use crate::antigravity_callback::ProviderSetupError as AntigravitySetupError;
use crate::provider_sign_in::chat_gpt::ChatGptOwners;

type SetupFuture<T = ProviderAuthState> = BoxFuture<'static, Result<T, ProviderSetupError>>;

impl ProviderAuthController for AcpRegistryAuthController {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        ProviderAuthController::credential_binding(&self.controller)
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        ProviderAuthController::is_changing_credentials(&self.controller)
    }

    fn invalidate(&self) -> Option<BoxFuture<'static, ()>> {
        let auth = self.clone();
        Some(async move { AcpRegistryAuthController::invalidate(&auth).await }.boxed())
    }

    fn remove_method(&self, method_id: String) -> SetupFuture<Option<ProviderAuthState>> {
        ProviderAuthController::remove_method(&self.controller, method_id)
    }

    fn respond(
        &self,
        owner_session_id: String,
        input: ProviderAuthRespondInput,
    ) -> SetupFuture<Option<ProviderAuthState>> {
        ProviderAuthController::respond(&self.controller, owner_session_id, input)
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        ProviderAuthController::start(&self.controller, owner_session_id, options)
    }

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture {
        ProviderAuthController::complete(&self.controller, owner_session_id, flow_id, callback_url)
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        ProviderAuthController::cancel(&self.controller, owner_session_id, flow_id)
    }

    fn logout(&self, stop_sessions: SetupFuture<()>) -> SetupFuture {
        ProviderAuthController::logout(&self.controller, stop_sessions)
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        ProviderAuthController::subscribe(&self.controller, owner_session_id)
    }
}

/// Node leaves out `credentialOwner` and `interaction` in what `start` and the others answer; the
/// states of `subscribe` have both.
fn state_of(state: AntigravityState) -> ProviderAuthState {
    let phase = match serde_json::to_value(state.phase) {
        Ok(Value::String(phase)) => phase,
        _ => String::new(),
    };
    ProviderAuthState {
        instance_id: state.instance_id,
        phase,
        flow_id: state.flow_id,
        authorization_url: state.authorization_url,
        expires_at: state.expires_at,
        message: state.message,
        interaction: (state.interaction)
            .and_then(|interaction| serde_json::from_value(interaction).ok()),
        credential_owner: "provider".to_owned(),
        methods: None,
    }
}

fn setup_error_of(error: AntigravitySetupError) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: error.instance_id,
        operation: error.operation,
        detail: error.detail,
        cause: None,
    }
}

fn stop_for_antigravity(
    stop_sessions: SetupFuture<()>,
) -> BoxFuture<'static, Result<(), AntigravitySetupError>> {
    async move {
        stop_sessions.await.map_err(|error| AntigravitySetupError {
            instance_id: error.instance_id,
            operation: error.operation,
            detail: error.detail,
        })
    }
    .boxed()
}

/// It has no binding and does not tell whether its credentials change, as in Node: a session start
/// goes through `with_process`, which refuses during a change and is stopped by one.
impl<Runtime: AntigravityAuthRuntime> ProviderAuthController for AntigravityAuth<Runtime> {
    fn is_logout_prompt(&self, text: &str, has_attachments: bool) -> bool {
        is_logout_prompt(text, has_attachments)
    }

    fn respond(
        &self,
        owner_session_id: String,
        input: ProviderAuthRespondInput,
    ) -> SetupFuture<Option<ProviderAuthState>> {
        let auth = self.clone();
        let input = AntigravityRespondInput {
            flow_id: input.flow_id,
            interaction_id: input.interaction_id,
            response: match input.response {
                ProviderAuthResponse::Credentials { values } => AntigravityResponse::Credentials {
                    values: values.into_iter().collect(),
                },
                _ => AntigravityResponse::Other,
            },
        };
        async move {
            let state = AntigravityAuth::respond(&auth, &owner_session_id, &input).await;
            state
                .map(|state| Some(state_of(state)))
                .map_err(setup_error_of)
        }
        .boxed()
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        let auth = self.clone();
        async move {
            let stop_sessions = options.stop_sessions.map(stop_for_antigravity);
            AntigravityAuth::start(&auth, &owner_session_id, stop_sessions)
                .await
                .map(state_of)
                .map_err(setup_error_of)
        }
        .boxed()
    }

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture {
        let auth = self.clone();
        let input = AntigravityCompleteInput {
            flow_id,
            callback_url,
        };
        async move {
            AntigravityAuth::complete(&auth, &owner_session_id, &input)
                .await
                .map(state_of)
                .map_err(setup_error_of)
        }
        .boxed()
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        let auth = self.clone();
        async move {
            AntigravityAuth::cancel(&auth, &owner_session_id, &flow_id)
                .await
                .map(state_of)
                .map_err(setup_error_of)
        }
        .boxed()
    }

    fn logout(&self, stop_sessions: SetupFuture<()>) -> SetupFuture {
        let auth = self.clone();
        async move {
            AntigravityAuth::logout(&auth, stop_for_antigravity(stop_sessions))
                .await
                .map(state_of)
                .map_err(setup_error_of)
        }
        .boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        AntigravityAuth::subscribe(self, owner_session_id)
            .map(state_of)
            .boxed()
    }
}

/// `BuiltInDriverMembers::auth` with the type its driver gave it.
#[derive(Clone)]
pub enum BuiltInAuth {
    Flow(Controller),
    AcpRegistry(AcpRegistryAuthController),
    Cursor(CursorController),
    Antigravity(AntigravityAuth<DisposableRuntime>),
}

/// A sign-in of a type that no built-in driver makes.
#[derive(Debug)]
pub struct UnknownAuth;

impl BuiltInAuth {
    /// `None` for an instance without sign-in.
    pub fn of(members: &BuiltInDriverMembers) -> Result<Option<Self>, UnknownAuth> {
        let Some(auth) = &members.auth else {
            return Ok(None);
        };
        let known = if let Some(auth) = auth.downcast_ref::<Controller>() {
            Self::Flow(auth.clone())
        } else if let Some(auth) = auth.downcast_ref::<AcpRegistryAuthController>() {
            Self::AcpRegistry(auth.clone())
        } else if let Some(auth) = auth.downcast_ref::<CursorController>() {
            Self::Cursor(auth.clone())
        } else if let Some(auth) = auth.downcast_ref::<AntigravityAuth<DisposableRuntime>>() {
            Self::Antigravity(auth.clone())
        } else {
            return Err(UnknownAuth);
        };
        Ok(Some(known))
    }

    /// Of the account, which other instances can share.
    pub fn credential_binding(&self) -> Option<CredentialBinding> {
        self.clone().controller().credential_binding()
    }

    /// `isChangingCredentials`, which Antigravity does not tell.
    pub async fn is_changing_credentials(&self) -> bool {
        match self.clone().controller().is_changing_credentials() {
            Some(changing) => changing.await,
            None => false,
        }
    }

    /// Whether `antigravitySessions.processRefusal` refuses. Its adapter then says so itself.
    pub async fn refuses_processes(&self) -> bool {
        let Self::Antigravity(auth) = self else {
            return false;
        };
        let nothing_to_stop = Arc::new(|| std::future::ready(()).boxed());
        let started = auth.with_process(nothing_to_stop, async { Ok::<_, Infallible>(()) });
        started.await.is_err()
    }

    fn controller(self) -> Arc<dyn ProviderAuthController> {
        match self {
            Self::Flow(auth) => Arc::new(auth),
            Self::AcpRegistry(auth) => Arc::new(auth),
            Self::Cursor(auth) => Arc::new(auth),
            Self::Antigravity(auth) => Arc::new(auth),
        }
    }
}

/// A controller handed out, and the instance it is of.
struct HandedOut {
    members: Weak<dyn std::any::Any + Send + Sync>,
    controller: Weak<dyn ProviderAuthController>,
}

/// `ProviderInstanceRegistry` as `ProviderAuthService` reads it.
pub struct BuiltInAuthInstances {
    registry: Arc<dyn ProviderInstanceRegistry>,
    /// By instance. A subscription tells a replaced controller by its address, so an instance
    /// answers the same one while anybody holds it.
    handed_out: Mutex<HashMap<String, HandedOut>>,
    /// Those that can also take over and give away a whole ChatGPT connection.
    chat_gpt: Option<ChatGptOwners>,
}

impl BuiltInAuthInstances {
    pub fn new(registry: Arc<dyn ProviderInstanceRegistry>) -> Self {
        Self {
            registry,
            handed_out: Mutex::default(),
            chat_gpt: None,
        }
    }

    pub fn with_chat_gpt(self, owners: ChatGptOwners) -> Self {
        Self {
            chat_gpt: Some(owners),
            ..self
        }
    }

    fn read(&self, instance: ProviderInstance) -> ProviderAuthInstance {
        ProviderAuthInstance {
            auth: self.controller(&instance),
            instance_id: instance.instance_id,
        }
    }

    fn controller(&self, instance: &ProviderInstance) -> Option<Arc<dyn ProviderAuthController>> {
        let mut handed_out = self
            .handed_out
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let known = handed_out
            .get(&instance.instance_id)
            .filter(|known| {
                let members = Arc::as_ptr(&instance.driver_members);
                std::ptr::addr_eq(known.members.as_ptr(), members)
            })
            .and_then(|known| known.controller.upgrade());
        if known.is_some() {
            return known;
        }
        let members = instance
            .driver_members
            .downcast_ref::<BuiltInDriverMembers>();
        let Some(Ok(auth)) = members.map(BuiltInAuth::of) else {
            tracing::error!(
                instance_id = %instance.instance_id,
                driver = %instance.driver_kind,
                "Provider instance has a sign-in of an unknown type"
            );
            return None;
        };
        let auth = auth?;
        let owners = self.chat_gpt.as_ref();
        let chat_gpt = owners.and_then(|owners| owners(&instance.instance_id));
        let controller: Arc<dyn ProviderAuthController> = match (&auth, chat_gpt) {
            (BuiltInAuth::Flow(_), Some(chat_gpt)) => Arc::new(chat_gpt),
            _ => auth.controller(),
        };
        handed_out.retain(|_, known| known.controller.strong_count() > 0);
        handed_out.insert(
            instance.instance_id.clone(),
            HandedOut {
                members: Arc::downgrade(&instance.driver_members),
                controller: Arc::downgrade(&controller),
            },
        );
        Some(controller)
    }
}

impl ProviderAuthInstances for BuiltInAuthInstances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance> {
        self.registry
            .get_instance(instance_id)
            .map(|instance| self.read(instance))
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        let instances = self.registry.list_instances().into_iter();
        instances.map(|instance| self.read(instance)).collect()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.registry.subscribe_changes()
    }
}
