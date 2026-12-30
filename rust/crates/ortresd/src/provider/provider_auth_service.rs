#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderAuthService.ts`.
//!
//! What the service asks of the provider instance registry, the projection store and the provider
//! session manager comes in as the narrow traits below.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::resume_unwind;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream};
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2Result, ProviderSessionManagerV2Shape, ProviderSessionReleaseReason,
    ReleaseProviderSessionInput,
};
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthRespondInput, ProviderAuthStartOptions,
    ProviderAuthState, ProviderSetupError,
};
use ortres_provider::provider_cursor::server_auth::ProviderAuthController as CursorController;
use ortres_store::recovery_thread_ids::RecoveryKind;
use serde_json::Value;
use tokio::sync::{OwnedMutexGuard, broadcast};

use super::codex_chat_gpt_auth::address::ChatGptAuth;
use super::codex_chat_gpt_auth::{ChatGptReconnectProfile, ChatGptTransferredProfile};

type SetupResult<T = ProviderAuthState> = Result<T, ProviderSetupError>;
type SetupFuture<T = ProviderAuthState> = BoxFuture<'static, SetupResult<T>>;

/// `ProviderAuthController` (`packages/provider-core/src/server/auth.ts`), the members the service
/// calls. A default answers for a member the provider does not have.
pub trait ProviderAuthController: Send + Sync {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        None
    }

    fn reconnect_profile(
        &self,
        _method_id: String,
    ) -> Option<SetupFuture<Option<ChatGptReconnectProfile>>> {
        None
    }

    /// `held` keeps the next change of credentials out: drop it only once a change that cannot be
    /// taken back has ended. Dropping the returned future before that change begins must leave
    /// everything as it was.
    fn import_profile(
        &self,
        _profile: ChatGptTransferredProfile,
        _stop_sessions: SetupFuture<()>,
        _held: OwnedMutexGuard<()>,
    ) -> Option<SetupFuture> {
        None
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        None
    }

    fn invalidate(&self) -> Option<BoxFuture<'static, ()>> {
        None
    }

    /// Stops the sessions this credential signs in, for a provider whose sessions this process does
    /// not run. `None` when the service finds and stops them.
    fn stop_sessions(&self) -> Option<SetupFuture<()>> {
        None
    }

    /// `None` when the provider cannot remove saved sign-in methods.
    fn remove_method(&self, _method_id: String) -> SetupFuture<Option<ProviderAuthState>> {
        std::future::ready(Ok(None)).boxed()
    }

    /// `None` when the provider takes no interaction.
    fn respond(
        &self,
        _owner_session_id: String,
        _input: ProviderAuthRespondInput,
    ) -> SetupFuture<Option<ProviderAuthState>> {
        std::future::ready(Ok(None)).boxed()
    }

    fn is_logout_prompt(&self, _text: &str, _has_attachments: bool) -> bool {
        false
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture;

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture;

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture;

    fn logout(&self, stop_sessions: SetupFuture<()>) -> SetupFuture;

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState>;
}

impl ProviderAuthController for Controller {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        Some(Controller::credential_binding(self).clone())
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        let controller = self.clone();
        Some(async move { Controller::is_changing_credentials(&controller) }.boxed())
    }

    fn invalidate(&self) -> Option<BoxFuture<'static, ()>> {
        let controller = self.clone();
        Some(async move { Controller::invalidate(&controller).await }.boxed())
    }

    fn remove_method(&self, method_id: String) -> SetupFuture<Option<ProviderAuthState>> {
        let controller = self.clone();
        async move {
            Controller::remove_method(&controller, &method_id)
                .await
                .transpose()
        }
        .boxed()
    }

    fn respond(
        &self,
        owner_session_id: String,
        input: ProviderAuthRespondInput,
    ) -> SetupFuture<Option<ProviderAuthState>> {
        let controller = self.clone();
        async move {
            Controller::respond(&controller, &owner_session_id, input)
                .await
                .map(Some)
        }
        .boxed()
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        let controller = self.clone();
        async move { Controller::start(&controller, &owner_session_id, options).await }.boxed()
    }

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture {
        let controller = self.clone();
        async move {
            Controller::complete(&controller, &owner_session_id, &flow_id, callback_url).await
        }
        .boxed()
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        let controller = self.clone();
        async move { Controller::cancel(&controller, &owner_session_id, &flow_id).await }.boxed()
    }

    fn logout(&self, stop_sessions: SetupFuture<()>) -> SetupFuture {
        let controller = self.clone();
        async move { Controller::logout(&controller, stop_sessions).await }.boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        Controller::subscribe(self, owner_session_id).boxed()
    }
}

impl ProviderAuthController for CursorController {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        Some(CursorController::credential_binding(self))
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        let controller = self.clone();
        Some(async move { CursorController::is_changing_credentials(&controller) }.boxed())
    }

    fn is_logout_prompt(&self, text: &str, has_attachments: bool) -> bool {
        CursorController::is_logout_prompt(self, text, has_attachments)
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        let controller = self.clone();
        async move {
            CursorController::start(&controller, &owner_session_id, options.stop_sessions).await
        }
        .boxed()
    }

    fn complete(
        &self,
        owner_session_id: String,
        _flow_id: String,
        _callback_url: String,
    ) -> SetupFuture {
        std::future::ready(CursorController::complete(self, &owner_session_id)).boxed()
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        let controller = self.clone();
        async move { CursorController::cancel(&controller, &owner_session_id, &flow_id).await }
            .boxed()
    }

    fn logout(&self, stop_sessions: SetupFuture<()>) -> SetupFuture {
        let controller = self.clone();
        async move { CursorController::logout(&controller, || stop_sessions).await }.boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        CursorController::subscribe(self, owner_session_id).boxed()
    }
}

impl ProviderAuthController for ChatGptAuth {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        ProviderAuthController::credential_binding(&self.controller)
    }

    fn reconnect_profile(
        &self,
        method_id: String,
    ) -> Option<SetupFuture<Option<ChatGptReconnectProfile>>> {
        let auth = self.clone();
        Some(async move { ChatGptAuth::reconnect_profile(&auth, &method_id).await }.boxed())
    }

    fn import_profile(
        &self,
        profile: ChatGptTransferredProfile,
        stop_sessions: SetupFuture<()>,
        held: OwnedMutexGuard<()>,
    ) -> Option<SetupFuture> {
        let auth = self.clone();
        Some(
            async move { ChatGptAuth::import_profile(&auth, profile, stop_sessions, held).await }
                .boxed(),
        )
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        ProviderAuthController::is_changing_credentials(&self.controller)
    }

    fn invalidate(&self) -> Option<BoxFuture<'static, ()>> {
        ProviderAuthController::invalidate(&self.controller)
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

/// The members of a `ProviderInstance` the service reads.
#[derive(Clone)]
pub struct ProviderAuthInstance {
    pub instance_id: String,
    /// The same `Arc` for as long as the instance keeps its controller: a subscription moves to
    /// another one only when this changes.
    pub auth: Option<Arc<dyn ProviderAuthController>>,
}

/// The members of `ProviderInstanceRegistry` the service reads.
pub trait ProviderAuthInstances: Send + Sync {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance>;
    fn list_instances(&self) -> Vec<ProviderAuthInstance>;
    fn subscribe_changes(&self) -> broadcast::Receiver<()>;
}

/// The reads of `ProjectionStoreV2` the service makes; `None` when the read fails.
pub trait ProviderAuthProjections: Send + Sync {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
    ) -> BoxFuture<'static, Option<Vec<String>>>;

    /// `getThreadRecords(threadId, ["providerSessions"]).providerSessions`.
    fn get_thread_records(&self, thread_id: &str) -> BoxFuture<'static, Option<Vec<Value>>>;
}

/// The members of `ProviderSessionManagerV2` the service calls.
pub trait ProviderAuthSessions: Send + Sync {
    fn release(
        &self,
        input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>>;

    /// Releases every live session of the instance, whatever the projection says of it.
    fn close_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>>;
}

impl ProviderAuthSessions for Arc<dyn ProviderSessionManagerV2Shape> {
    fn release(
        &self,
        input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        (**self).release(input)
    }

    fn close_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        (**self).close_instance(instance_id)
    }
}

/// Before anything here can start a session.
struct NoSessions;

impl ProviderAuthProjections for NoSessions {
    fn get_recovery_thread_ids(
        &self,
        _kind: RecoveryKind,
    ) -> BoxFuture<'static, Option<Vec<String>>> {
        std::future::ready(Some(Vec::new())).boxed()
    }

    fn get_thread_records(&self, _thread_id: &str) -> BoxFuture<'static, Option<Vec<Value>>> {
        std::future::ready(Some(Vec::new())).boxed()
    }
}

impl ProviderAuthSessions for NoSessions {
    fn release(
        &self,
        _input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        std::future::ready(Ok(())).boxed()
    }

    fn close_instance(
        &self,
        _instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        std::future::ready(Ok(())).boxed()
    }
}

/// `ProviderAuthStartInput` (`packages/contracts/src/providerSetup.ts`).
pub struct ProviderAuthStartInput {
    pub instance_id: String,
    pub method_id: Option<String>,
    pub return_url: Option<String>,
    pub callback_mode: Option<String>,
}

/// The input of `complete`. The redirect URL signs in, so it has no `Debug`.
pub struct ProviderAuthCompleteInput {
    pub instance_id: String,
    pub flow_id: String,
    pub callback_url: String,
}

/// The input of `tryHandlePromptCommand`.
pub struct PromptCommandInput {
    pub instance_id: String,
    pub text: String,
    pub has_attachments: bool,
    /// False for agent, system and scheduled messages: no RPC scope check covered them.
    pub sent_by_person: bool,
}

fn setup_error(instance_id: &str, operation: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: operation.to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn same_binding(
    auth: Option<&Arc<dyn ProviderAuthController>>,
    binding: &CredentialBinding,
) -> bool {
    auth.and_then(|auth| auth.credential_binding())
        .is_some_and(|peer| peer.key == binding.key && peer.owner == binding.owner)
}

/// Runs a change of credentials to its end, keeping `held`, even when its caller goes away: for
/// what a controller does not give up once it is called, so the next change must wait for it.
pub(crate) async fn holding<T: Send + 'static>(
    held: impl Send + 'static,
    work: impl Future<Output = T> + Send + 'static,
) -> T {
    let task = tokio::spawn(async move {
        let _held = held;
        work.await
    });
    match task.await {
        Ok(value) => value,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => resume_unwind(panic),
            // The runtime is shutting down, so nobody is left to answer.
            Err(_) => std::future::pending().await,
        },
    }
}

type RunningSessions = (
    Arc<dyn ProviderAuthProjections>,
    Arc<dyn ProviderAuthSessions>,
);

/// Who runs the sessions that a change of credentials stops.
#[derive(Clone)]
enum SessionOwner {
    /// Another process, for every provider here.
    Elsewhere,
    /// This process. Empty until it can start one, so there is none to stop before that.
    Here(Arc<OnceLock<RunningSessions>>),
}

/// `ProviderAuthService`
#[derive(Clone)]
pub struct ProviderAuthService {
    registry: Arc<dyn ProviderAuthInstances>,
    sessions: SessionOwner,
    /// How often the sessions of an instance were stopped for a change.
    session_stops: Arc<Mutex<HashMap<String, u64>>>,
    credential_changes: Arc<tokio::sync::Mutex<()>>,
}

/// `makeProviderAuthService`
pub fn make_provider_auth_service(
    registry: Arc<dyn ProviderAuthInstances>,
    projections: Arc<dyn ProviderAuthProjections>,
    provider_sessions: Arc<dyn ProviderAuthSessions>,
) -> ProviderAuthService {
    let running = OnceLock::from((projections, provider_sessions));
    with_sessions(registry, SessionOwner::Here(Arc::new(running)))
}

/// `makeProviderAuthService` before the sessions can run: [`ProviderAuthService::run_sessions`]
/// has to come before the first of them starts.
pub fn make_auth_service_before_sessions(
    registry: Arc<dyn ProviderAuthInstances>,
) -> ProviderAuthService {
    with_sessions(registry, SessionOwner::Here(Arc::default()))
}

/// `makeProviderAuthService` for controllers that all have `stop_sessions`.
pub fn make_remote_sessions_auth_service(
    registry: Arc<dyn ProviderAuthInstances>,
) -> ProviderAuthService {
    with_sessions(registry, SessionOwner::Elsewhere)
}

fn with_sessions(
    registry: Arc<dyn ProviderAuthInstances>,
    sessions: SessionOwner,
) -> ProviderAuthService {
    ProviderAuthService {
        registry,
        sessions,
        session_stops: Arc::default(),
        credential_changes: Arc::default(),
    }
}

impl ProviderAuthService {
    /// Has every change of credentials from now on stop these sessions. `false` when it
    /// already has some, which stay.
    #[must_use]
    pub fn run_sessions(
        &self,
        projections: Arc<dyn ProviderAuthProjections>,
        provider_sessions: Arc<dyn ProviderAuthSessions>,
    ) -> bool {
        match &self.sessions {
            SessionOwner::Elsewhere => false,
            SessionOwner::Here(running) => running.set((projections, provider_sessions)).is_ok(),
        }
    }

    /// How often the sessions of the instance were stopped for a change of credentials. A session
    /// that was starting meanwhile may have been missed.
    pub fn session_stops(&self, instance_id: &str) -> u64 {
        let stops = self.session_stops.lock();
        let stops = stops.unwrap_or_else(PoisonError::into_inner);
        stops.get(instance_id).copied().unwrap_or_default()
    }

    fn count_session_stops(&self, instance_ids: &HashSet<String>) {
        let stops = self.session_stops.lock();
        let mut stops = stops.unwrap_or_else(PoisonError::into_inner);
        for instance_id in instance_ids {
            *stops.entry(instance_id.clone()).or_default() += 1;
        }
    }

    fn get_controller(
        &self,
        instance_id: &str,
        operation: &str,
    ) -> SetupResult<Arc<dyn ProviderAuthController>> {
        let instance = self.registry.get_instance(instance_id);
        let detail = if instance.is_some() {
            "This provider does not support sign-in in Ortres."
        } else {
            "This provider instance is no longer available."
        };
        instance
            .and_then(|instance| instance.auth)
            .ok_or_else(|| setup_error(instance_id, operation, detail))
    }

    /// Invalidates credentials using session bindings; model selection may already point to another
    /// provider. Nothing happens until the controller runs it.
    fn stop_sessions(
        &self,
        instance_id: &str,
        auth: &Arc<dyn ProviderAuthController>,
    ) -> SetupFuture<()> {
        if let Some(stop) = auth.stop_sessions() {
            return stop;
        }
        let binding = auth.credential_binding();
        let service = self.clone();
        let instance_id = instance_id.to_owned();
        async move {
            let failure = |detail: &str| setup_error(&instance_id, "stopSessions", detail);
            let stop_failure =
                || failure("Could not stop all sessions for this provider. Try again.");
            let SessionOwner::Here(running) = &service.sessions else {
                return Err(stop_failure());
            };
            let mut affected_ids = HashSet::from([instance_id.clone()]);
            if let Some(binding) = &binding {
                affected_ids.extend(
                    service
                        .registry
                        .list_instances()
                        .into_iter()
                        .filter(|instance| same_binding(instance.auth.as_ref(), binding))
                        .map(|instance| instance.instance_id),
                );
            }
            // Before the look at who runs them, so that no session starts unseen in between.
            service.count_session_stops(&affected_ids);
            let running = running.get().cloned();
            let (projections, provider_sessions) =
                running.unwrap_or_else(|| (Arc::new(NoSessions), Arc::new(NoSessions)));
            let thread_ids = projections
                .get_recovery_thread_ids(RecoveryKind::Runtime)
                .await
                .ok_or_else(|| {
                    failure("Could not read the provider's active sessions. Try again.")
                })?;
            let mut released: HashSet<String> = HashSet::new();
            for thread_id in thread_ids {
                let sessions = projections
                    .get_thread_records(&thread_id)
                    .await
                    .ok_or_else(stop_failure)?;
                let text = |session: &Value, key: &str| {
                    session[key].as_str().unwrap_or_default().to_owned()
                };
                let live: Vec<(String, String)> = sessions
                    .iter()
                    .filter(|session| {
                        !matches!(session["status"].as_str(), Some("stopped" | "error"))
                    })
                    .map(|session| (text(session, "id"), text(session, "providerInstanceId")))
                    .filter(|(id, provider_instance_id)| {
                        affected_ids.contains(provider_instance_id) && !released.contains(id)
                    })
                    .collect();
                for (id, provider_instance_id) in live {
                    if provider_instance_id != instance_id {
                        // The peer may have changed its sign-in since `affected_ids` was read.
                        let current = service.registry.get_instance(&provider_instance_id);
                        let shares = binding.as_ref().is_some_and(|binding| {
                            same_binding(
                                current.as_ref().and_then(|current| current.auth.as_ref()),
                                binding,
                            )
                        });
                        if !shares {
                            continue;
                        }
                    }
                    provider_sessions
                        .release(ReleaseProviderSessionInput {
                            provider_session_id: id.clone(),
                            reason: ProviderSessionReleaseReason::ManualShutdown,
                            detail: Some("Provider sign-in changed.".to_owned()),
                        })
                        .await
                        .map_err(|_| stop_failure())?;
                    released.insert(id);
                }
            }
            // Node does not: a session that its thread detached, or that is not stored yet, is in no
            // thread's records and would run on with the old credentials.
            let close = |instance_id: &str| {
                let closed = provider_sessions.close_instance(instance_id);
                async move { closed.await.map_err(|_| stop_failure()) }
            };
            close(&instance_id).await?;
            if let Some(binding) = &binding {
                let peers = service.registry.list_instances();
                for peer in peers {
                    if peer.instance_id != instance_id
                        && affected_ids.contains(&peer.instance_id)
                        && same_binding(peer.auth.as_ref(), binding)
                    {
                        close(&peer.instance_id).await?;
                        if let Some(invalidate) =
                            peer.auth.as_ref().and_then(|auth| auth.invalidate())
                        {
                            invalidate.await;
                        }
                    }
                }
            }
            Ok(())
        }
        .boxed()
    }

    async fn check_shared_binding(
        &self,
        instance_id: &str,
        operation: &str,
        auth: &Arc<dyn ProviderAuthController>,
    ) -> SetupResult<()> {
        let Some(binding) = auth.credential_binding() else {
            return Ok(());
        };
        for instance in self.registry.list_instances() {
            if instance.instance_id == instance_id
                || !same_binding(instance.auth.as_ref(), &binding)
            {
                continue;
            }
            let Some(changing) = instance
                .auth
                .as_ref()
                .and_then(|auth| auth.is_changing_credentials())
            else {
                continue;
            };
            if changing.await {
                return Err(setup_error(
                    instance_id,
                    operation,
                    "Another provider instance is changing this shared sign-in. Finish or cancel it first.",
                ));
            }
        }
        Ok(())
    }

    pub async fn reconnect_profile(
        &self,
        instance_id: &str,
        method_id: &str,
    ) -> SetupResult<Option<ChatGptReconnectProfile>> {
        let auth = self.get_controller(instance_id, "export")?;
        let Some(profile) = auth.reconnect_profile(method_id.to_owned()) else {
            return Err(setup_error(
                instance_id,
                "export",
                "This provider does not support ChatGPT profile transfer.",
            ));
        };
        profile.await
    }

    pub async fn import_profile(
        &self,
        instance_id: &str,
        profile: ChatGptTransferredProfile,
    ) -> SetupResult {
        let permit = Arc::clone(&self.credential_changes).lock_owned().await;
        let auth = self.get_controller(instance_id, "import")?;
        self.check_shared_binding(instance_id, "start", &auth)
            .await?;
        let stop_sessions = self.stop_sessions(instance_id, &auth);
        let Some(imported) = auth.import_profile(profile, stop_sessions, permit) else {
            return Err(setup_error(
                instance_id,
                "import",
                "This provider does not support ChatGPT profile transfer.",
            ));
        };
        imported.await
    }

    pub async fn start(
        &self,
        input: ProviderAuthStartInput,
        owner_session_id: &str,
    ) -> SetupResult {
        // A caller that goes away while `start` waits for the controller begins no sign-in.
        let _permit = Arc::clone(&self.credential_changes).lock_owned().await;
        let auth = self.get_controller(&input.instance_id, "start")?;
        self.check_shared_binding(&input.instance_id, "start", &auth)
            .await?;
        let options = ProviderAuthStartOptions {
            stop_sessions: Some(self.stop_sessions(&input.instance_id, &auth)),
            method_id: input.method_id,
            return_url: input.return_url,
            callback_mode: input.callback_mode,
        };
        auth.start(owner_session_id.to_owned(), options).await
    }

    pub async fn respond(
        &self,
        input: ProviderAuthRespondInput,
        owner_session_id: &str,
    ) -> SetupResult {
        let instance_id = input.instance_id.clone();
        let auth = self.get_controller(&instance_id, "respond")?;
        auth.respond(owner_session_id.to_owned(), input)
            .await?
            .ok_or_else(|| {
                setup_error(
                    &instance_id,
                    "respond",
                    "This provider does not accept this sign-in interaction.",
                )
            })
    }

    pub async fn complete(
        &self,
        input: ProviderAuthCompleteInput,
        owner_session_id: &str,
    ) -> SetupResult {
        let auth = self.get_controller(&input.instance_id, "complete")?;
        auth.complete(
            owner_session_id.to_owned(),
            input.flow_id,
            input.callback_url,
        )
        .await
    }

    pub async fn cancel(
        &self,
        instance_id: &str,
        flow_id: &str,
        owner_session_id: &str,
    ) -> SetupResult {
        let auth = self.get_controller(instance_id, "cancel")?;
        auth.cancel(owner_session_id.to_owned(), flow_id.to_owned())
            .await
    }

    pub async fn remove_method(&self, instance_id: &str, method_id: &str) -> SetupResult {
        let permit = Arc::clone(&self.credential_changes).lock_owned().await;
        let auth = self.get_controller(instance_id, "removeMethod")?;
        self.check_shared_binding(instance_id, "removeMethod", &auth)
            .await?;
        holding(permit, auth.remove_method(method_id.to_owned()))
            .await?
            .ok_or_else(|| {
                setup_error(
                    instance_id,
                    "removeMethod",
                    "This provider does not support removing saved sign-in methods.",
                )
            })
    }

    pub async fn logout(&self, instance_id: &str) -> SetupResult {
        let permit = Arc::clone(&self.credential_changes).lock_owned().await;
        let auth = self.get_controller(instance_id, "logout")?;
        self.check_shared_binding(instance_id, "logout", &auth)
            .await?;
        let stop_sessions = self.stop_sessions(instance_id, &auth);
        holding(permit, auth.logout(stop_sessions)).await
    }

    /// The sign-in state of the instance's controller, following it when the instance gets another.
    pub fn subscribe(
        &self,
        instance_id: &str,
        owner_session_id: &str,
    ) -> BoxStream<'static, SetupResult> {
        let service = self.clone();
        let instance_id = instance_id.to_owned();
        let owner_session_id = owner_session_id.to_owned();
        stream::once(async move {
            // Before the lookup, so a replacement during it is not missed.
            let changes = service.registry.subscribe_changes();
            match service.get_controller(&instance_id, "subscribe") {
                Ok(auth) => Subscription {
                    states: Some(auth.subscribe(&owner_session_id)),
                    changes: Some(changes),
                    auth,
                    service,
                    instance_id,
                    owner_session_id,
                }
                .into_stream(),
                Err(error) => stream::iter([Err(error)]).boxed(),
            }
        })
        .flatten()
        .boxed()
    }

    pub async fn try_handle_prompt_command(&self, input: PromptCommandInput) -> SetupResult<bool> {
        let is_logout = |auth: &Arc<dyn ProviderAuthController>| {
            auth.is_logout_prompt(&input.text, input.has_attachments)
        };
        let instance = self.registry.get_instance(&input.instance_id);
        if !instance
            .and_then(|instance| instance.auth)
            .is_some_and(|auth| is_logout(&auth))
        {
            return Ok(false);
        }
        if !input.sent_by_person {
            return Err(setup_error(
                &input.instance_id,
                "logout",
                "Only a person can sign out of a provider from chat. Sign out in Settings.",
            ));
        }
        let permit = Arc::clone(&self.credential_changes).lock_owned().await;
        let auth = self.get_controller(&input.instance_id, "logout")?;
        if !is_logout(&auth) {
            return Ok(false);
        }
        self.check_shared_binding(&input.instance_id, "logout", &auth)
            .await?;
        let stop_sessions = self.stop_sessions(&input.instance_id, &auth);
        holding(permit, auth.logout(stop_sessions)).await?;
        Ok(true)
    }
}

/// One `subscribe`: the states of the current controller, and the registry's changes.
struct Subscription {
    service: ProviderAuthService,
    instance_id: String,
    owner_session_id: String,
    auth: Arc<dyn ProviderAuthController>,
    /// `None` once the current controller's stream has ended.
    states: Option<BoxStream<'static, ProviderAuthState>>,
    /// `None` once the registry is gone.
    changes: Option<broadcast::Receiver<()>>,
}

/// Never answers for what has ended.
async fn registry_changed(
    changes: &mut Option<broadcast::Receiver<()>>,
) -> Result<(), broadcast::error::RecvError> {
    match changes {
        Some(changes) => changes.recv().await,
        None => std::future::pending().await,
    }
}

async fn next_state(
    states: &mut Option<BoxStream<'static, ProviderAuthState>>,
) -> Option<ProviderAuthState> {
    match states {
        Some(states) => states.next().await,
        None => std::future::pending().await,
    }
}

impl Subscription {
    fn into_stream(self) -> BoxStream<'static, SetupResult> {
        stream::unfold(Some(self), |subscription| async {
            let mut subscription = subscription?;
            loop {
                if subscription.states.is_none() && subscription.changes.is_none() {
                    return None;
                }
                tokio::select! {
                    biased;
                    changed = registry_changed(&mut subscription.changes) => {
                        if matches!(changed, Err(broadcast::error::RecvError::Closed)) {
                            subscription.changes = None;
                        } else if let Err(error) = subscription.follow() {
                            return Some((Err(error), None));
                        }
                    }
                    state = next_state(&mut subscription.states) => match state {
                        Some(state) => return Some((Ok(state), Some(subscription))),
                        None => subscription.states = None,
                    },
                }
            }
        })
        .boxed()
    }

    /// Moves to the instance's controller if it is another one now.
    fn follow(&mut self) -> SetupResult<()> {
        let auth = self
            .service
            .get_controller(&self.instance_id, "subscribe")?;
        if !std::ptr::addr_eq(Arc::as_ptr(&auth), Arc::as_ptr(&self.auth)) {
            // The old controller's stream ends before the new one starts.
            self.states = None;
            self.states = Some(auth.subscribe(&self.owner_session_id));
            self.auth = auth;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "provider_auth_service_tests.rs"]
mod tests;
