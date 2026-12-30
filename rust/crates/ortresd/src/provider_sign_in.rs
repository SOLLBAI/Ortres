//! `provider.auth.*` and `server.logoutAcpRegistry` for the providers whose sign-in this process
//! owns: the ACP agents and, in `chat_gpt`, managed Codex. Credentials and redirect addresses pass
//! through: never log a payload.
//!
//! Node registers each instance on a stream (`apps/server/src/ortresd/OrtresdProviderAuth.ts`) and
//! keeps no sign-in of its own for it: what reaches Node, as from an encrypted client, comes here
//! over `internal.providerAuth.*`. Node still runs the sessions, so on the same stream this process
//! asks it to admit none while the sign-in changes (`Begin`, until its `Release`), to stop those
//! that run, and to take up the change. The end of the stream ends the sign-in and what it asked.
//!
//! A request for any other instance is handed back to Node before anything starts. Without Node
//! there is no registration, and the sign-ins of the instances here answer every request.

pub(crate) mod antigravity;
pub(crate) mod chat_gpt;
mod cursor;
pub(crate) mod own_chat_gpt;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, join_all, ready};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use ortres_provider::provider_acp_registry::server_auth::{
    AcpAuthStartups, AcpRegistryAuthCatalog, AcpRegistryAuthOptions, AcpRegistryAuthServices,
    make_acp_registry_auth,
};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryCatalog;
use ortres_provider::provider_acp_registry::server_runtime_factories::AcpRegistryRuntimes;
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthMethod, ProviderAuthRespondInput, ProviderAuthScope,
    ProviderAuthStartOptions, ProviderAuthState, ProviderSetupError,
};
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::settings::AcpRegistrySettings;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{OwnedMutexGuard, broadcast, mpsc};

use self::own_chat_gpt::OwnChatGpt;
use crate::acp_registry_routes::sign_in::pty::SignInPty;
use crate::methods::{HandBack, gate, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::peer::rpc::SessionClient;
use crate::provider::codex_chat_gpt_auth::ChatGptTransferredProfile;
use crate::provider::codex_chat_gpt_auth::address::ChatGptAuth;
use crate::provider::provider_auth_rpc::{self, read_instance};
use crate::provider::provider_auth_service::{
    ProviderAuthController, ProviderAuthInstance, ProviderAuthInstances, ProviderAuthService,
    holding, make_remote_sessions_auth_service,
};

const START: &str = "provider.auth.start";
const RESPOND: &str = "provider.auth.respond";
const COMPLETE: &str = "provider.auth.complete";
const CANCEL: &str = "provider.auth.cancel";
const REMOVE_METHOD: &str = "provider.auth.removeMethod";
const LOGOUT: &str = "provider.auth.logout";
const SUBSCRIBE: &str = "provider.auth.subscribe";
const LOGOUT_ACP_REGISTRY: &str = "server.logoutAcpRegistry";
/// Its payload holds a refresh token, which never crosses the link to Node: one that reaches Node
/// is imported there.
const IMPORT_PROFILE: &str = "provider.chatgpt.import-profile";
/// `provider_chatgpt_reconnect_profile` answers it where Node words its errors.
const RECONNECT_PROFILE: &str = "provider.chatgpt.reconnect-profile";

const SCOPE: &str = "providers:manage";
/// Those that Node passes on as `internal.providerAuth.<name>` with the session that asks.
static PASSED_ON: [(&str, &str); 6] = [
    (START, "internal.providerAuth.start"),
    (RESPOND, "internal.providerAuth.respond"),
    (COMPLETE, "internal.providerAuth.complete"),
    (CANCEL, "internal.providerAuth.cancel"),
    (REMOVE_METHOD, "internal.providerAuth.removeMethod"),
    (LOGOUT, "internal.providerAuth.logout"),
];
const REGISTER: &str = "internal.providerAuth.register";
const ANSWER: &str = "internal.providerAuth.answer";
const WATCH: &str = "internal.providerAuth.subscribe";
const INVALIDATE: &str = "internal.providerAuth.invalidate";
const REFRESH_METHODS: &str = "internal.providerAuth.refreshMethods";

const INSTANCE: &str = "acpManagementInstance";
const REFRESH_INSTANCE: &str = "acpManagementRefresh";
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// A probe may first install the agent.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(150);
/// How long an instance may be gone, as while Node rebuilds it with new settings, before those who
/// watch its sign-in are told.
const REBUILD_GRACE: Duration = Duration::from_secs(5);

type SetupResult<T = ProviderAuthState> = Result<T, ProviderSetupError>;
type SetupFuture<T = ProviderAuthState> = BoxFuture<'static, SetupResult<T>>;

pub fn handles(tag: &str) -> bool {
    matches!(tag, SUBSCRIBE | LOGOUT_ACP_REGISTRY | IMPORT_PROFILE)
        || PASSED_ON.iter().any(|(own, _)| *own == tag)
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

/// Why Node did not do what it was asked, in words for the user.
#[derive(Debug, Deserialize)]
struct Refusal {
    #[serde(default)]
    operation: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    detail: String,
}

impl Refusal {
    fn lost() -> Self {
        Self {
            operation: None,
            reason: None,
            detail: "The connection to the server that runs this provider ended. Try again."
                .to_owned(),
        }
    }

    fn setup(self, instance_id: &str, operation: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: instance_id.to_owned(),
            operation: self.operation.unwrap_or_else(|| operation.to_owned()),
            detail: self.detail,
            cause: None,
        }
    }

    fn registry(self) -> AcpRegistryError {
        AcpRegistryError {
            reason: self
                .reason
                .unwrap_or_else(|| "runner_unavailable".to_owned()),
            detail: self.detail,
        }
    }
}

type Answer = Result<Value, Refusal>;

/// What one registration asks of Node.
struct Link {
    requests: mpsc::UnboundedSender<Value>,
    next: AtomicU64,
    /// Who waits for an answer, by the id of the request; `None` once the registration is over.
    waiting: Mutex<Option<HashMap<u64, mpsc::UnboundedSender<Answer>>>>,
}

impl Link {
    fn new(requests: mpsc::UnboundedSender<Value>) -> Arc<Self> {
        Arc::new(Self {
            requests,
            next: AtomicU64::new(1),
            waiting: Mutex::new(Some(HashMap::new())),
        })
    }

    fn ask(self: &Arc<Self>, tag: &str, mut request: Value) -> Asked {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, answers) = mpsc::unbounded_channel();
        if let Some(waiting) = lock(&self.waiting).as_mut() {
            waiting.insert(id, answer);
        }
        request["_tag"] = json!(tag);
        request["id"] = json!(id);
        // It fails once Node is gone, and then nobody answers either.
        let _ = self.requests.send(request);
        Asked {
            id,
            link: Arc::clone(self),
            answers,
        }
    }

    fn answer(&self, id: u64, answer: Answer) {
        if let Some(waiting) = lock(&self.waiting).as_ref()
            && let Some(asker) = waiting.get(&id)
        {
            // The asker may have just gone.
            let _ = asker.send(answer);
        }
    }

    fn close(&self) {
        lock(&self.waiting).take();
    }

    fn is_closed(&self) -> bool {
        lock(&self.waiting).is_none()
    }
}

/// One request to Node. Node keeps what it did for it, such as a lock, until this is dropped.
struct Asked {
    id: u64,
    link: Arc<Link>,
    answers: mpsc::UnboundedReceiver<Answer>,
}

impl Asked {
    async fn answer(&mut self) -> Answer {
        let answer = self.answers.recv().await;
        answer.unwrap_or_else(|| Err(Refusal::lost()))
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        if let Some(waiting) = lock(&self.link.waiting).as_mut() {
            waiting.remove(&self.id);
        }
        let release = json!({ "_tag": "Release", "id": self.id });
        let _ = self.link.requests.send(release);
    }
}

/// Node finds the agents, and keeps what it made for one until neither a startup nor a change of
/// the sign-in is left.
struct NodeAgents(Arc<Link>);

impl NodeAgents {
    async fn read<T: DeserializeOwned>(&self, tag: &str) -> Result<T, AcpRegistryError> {
        let answer = self.0.ask(tag, json!({})).answer().await;
        let answer = answer.map_err(Refusal::registry)?;
        serde_json::from_value(answer).map_err(|_| AcpRegistryError {
            reason: "runner_unavailable".to_owned(),
            detail: "The server did not resolve the ACP agent.".to_owned(),
        })
    }
}

impl AcpRegistryCatalog for NodeAgents {
    fn resolve<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _cwd: &'a str,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        self.read("Agent").boxed()
    }
}

impl AcpRegistryAuthCatalog for NodeAgents {
    fn inspect<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>> {
        self.read("Inspect").boxed()
    }
}

/// The turns Node's coordinator gives the agents of sign-in, sessions and probes.
struct NodeStartups {
    link: Arc<Link>,
    instance_id: String,
}

impl AcpAuthStartups for NodeStartups {
    fn foreground(&self, _agent_key: &str, work: SetupFuture<()>) -> SetupFuture<()> {
        let mut turn = self.link.ask("Foreground", json!({}));
        let instance_id = self.instance_id.clone();
        async move {
            let given = turn.answer().await;
            given.map_err(|refusal| refusal.setup(&instance_id, "start"))?;
            work.await
        }
        .boxed()
    }

    fn background_probe(
        &self,
        _agent_key: &str,
        work: SetupFuture<Vec<ProviderAuthMethod>>,
    ) -> SetupFuture<Option<Vec<ProviderAuthMethod>>> {
        let mut turn = self.link.ask("Probe", json!({}));
        let instance_id = self.instance_id.clone();
        async move {
            let refused = |refusal: Refusal| refusal.setup(&instance_id, "methods");
            if turn.answer().await.map_err(refused)? != true {
                return Ok(None);
            }
            tokio::select! {
                biased;
                // A second answer takes the turn back.
                taken = turn.answer() => taken.map(|_| None).map_err(refused),
                found = work => found.map(Some),
            }
        }
        .boxed()
    }
}

/// `Begin` while Node admits no session of the instance.
type Gate = Arc<tokio::sync::Mutex<Option<Asked>>>;

/// A sign-in of this process, whose sessions Node runs.
#[derive(Clone)]
struct RemoteSessionsAuth {
    instance_id: String,
    controller: Controller,
    /// The same sign-in, when it is one with ChatGPT.
    chat_gpt: Option<ChatGptAuth>,
    link: Arc<Link>,
    gate: Gate,
}

impl RemoteSessionsAuth {
    /// Fails when another instance changes a sign-in it shares with this one.
    async fn close_gate(&self, gate: &mut Option<Asked>, operation: &str) -> SetupResult<()> {
        if gate.is_none() {
            let mut closed = self.link.ask("Begin", json!({ "operation": operation }));
            let answer = closed.answer().await;
            answer.map_err(|refusal| refusal.setup(&self.instance_id, operation))?;
            *gate = Some(closed);
        }
        Ok(())
    }

    async fn open_gate(&self) {
        self.controller.until_idle().await;
        let mut gate = self.gate.lock().await;
        if !self.controller.is_changing_credentials() {
            *gate = None;
        }
    }

    fn stop(&self, operation: &'static str) -> SetupFuture<()> {
        let auth = self.clone();
        async move {
            // The change before this one may have opened it meanwhile.
            let mut gate = auth.gate.lock().await;
            auth.close_gate(&mut gate, operation).await?;
            drop(gate);
            let stopped = auth.link.ask("StopSessions", json!({})).answer().await;
            stopped
                .map(|_| ())
                .map_err(|refusal| refusal.setup(&auth.instance_id, "stopSessions"))
        }
        .boxed()
    }
}

impl ProviderAuthController for RemoteSessionsAuth {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        ProviderAuthController::credential_binding(&self.controller)
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        ProviderAuthController::is_changing_credentials(&self.controller)
    }

    fn invalidate(&self) -> Option<BoxFuture<'static, ()>> {
        ProviderAuthController::invalidate(&self.controller)
    }

    fn stop_sessions(&self) -> Option<SetupFuture<()>> {
        Some(self.stop("start"))
    }

    fn import_profile(
        &self,
        profile: ChatGptTransferredProfile,
        _stop_sessions: SetupFuture<()>,
        held: OwnedMutexGuard<()>,
    ) -> Option<SetupFuture> {
        let chat_gpt = self.chat_gpt.clone()?;
        let auth = self.clone();
        let stopping = self.clone();
        // It runs only once the profile is found good, and from then on the import goes on without
        // its caller.
        let stop = async move {
            let stopped = stopping.stop("start").await;
            tokio::spawn(async move { stopping.open_gate().await });
            stopped
        };
        let import = async move {
            let imported = chat_gpt.import_profile(profile, stop.boxed(), held).await;
            // Before the answer, after which the user may start a session.
            auth.open_gate().await;
            imported
        };
        Some(import.boxed())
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
        let auth = self.clone();
        // To its end, so that a caller that goes away does not leave the gate closed.
        holding((), async move {
            let mut gate = auth.gate.lock().await;
            auth.close_gate(&mut gate, "start").await?;
            let started = auth.controller.start(&owner_session_id, options).await;
            drop(gate);
            tokio::spawn(async move { auth.open_gate().await });
            started
        })
        .boxed()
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
        let auth = self.clone();
        async move {
            let cancelled = auth.controller.cancel(&owner_session_id, &flow_id).await?;
            // Before the answer, after which the user may start a session.
            auth.open_gate().await;
            Ok(cancelled)
        }
        .boxed()
    }

    fn logout(&self, _stop_sessions: SetupFuture<()>) -> SetupFuture {
        let auth = self.clone();
        async move {
            let mut gate = auth.gate.lock().await;
            auth.close_gate(&mut gate, "logout").await?;
            drop(gate);
            let signed_out = auth.controller.logout(auth.stop("logout")).await;
            auth.open_gate().await;
            signed_out
        }
        .boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        ProviderAuthController::subscribe(&self.controller, owner_session_id)
    }
}

/// One instance of Node's, as long as its stream.
struct Registration {
    id: String,
    instance_id: String,
    link: Arc<Link>,
    /// Of a sign-in built on the shared auth flow; Cursor and Antigravity have their own.
    controller: Option<Controller>,
    antigravity: Option<antigravity::Auth>,
    chat_gpt: Option<ChatGptAuth>,
    auth: Arc<dyn ProviderAuthController>,
    scope: ProviderAuthScope,
}

impl Registration {
    /// Waits for what must not be cut off once the sign-in is over.
    async fn settled(&self) {
        if let Some(chat_gpt) = &self.chat_gpt {
            chat_gpt.settled().await;
        }
    }
}

#[derive(Default)]
struct Table {
    /// This process is stopping.
    closed: bool,
    /// By when they came. While Node rebuilds an instance it can have two, and the last counts.
    registrations: Vec<Arc<Registration>>,
    /// Those that are over but whose agent may still run, or whose token is being renewed.
    ending: Vec<Arc<Registration>>,
}

impl Table {
    fn of_instance(&self, instance_id: &str) -> Option<&Arc<Registration>> {
        let mut newest_first = self.registrations.iter().rev();
        newest_first.find(|registration| registration.instance_id == instance_id)
    }
}

struct Instances {
    table: Mutex<Table>,
    changes: broadcast::Sender<()>,
}

fn instance_of(registration: &Registration) -> ProviderAuthInstance {
    ProviderAuthInstance {
        instance_id: registration.instance_id.clone(),
        auth: Some(Arc::clone(&registration.auth)),
    }
}

impl ProviderAuthInstances for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance> {
        lock(&self.table)
            .of_instance(instance_id)
            .map(|registration| instance_of(registration))
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        let table = lock(&self.table);
        let current = table.registrations.iter().filter(|registration| {
            table
                .of_instance(&registration.instance_id)
                .is_some_and(|newest| Arc::ptr_eq(newest, registration))
        });
        current
            .map(|registration| instance_of(registration))
            .collect()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
}

/// Of a server without Node.
#[derive(Default)]
struct Own {
    service: OnceLock<ProviderAuthService>,
    chat_gpt: OnceLock<OwnChatGpt>,
}

/// The sign-ins of this process.
#[derive(Clone)]
struct SignIns {
    instances: Arc<Instances>,
    service: ProviderAuthService,
    own: Arc<Own>,
    process: fn() -> AcpProcessHost,
}

static SIGN_INS: LazyLock<SignIns> =
    LazyLock::new(|| SignIns::new(crate::acp_registry_host::agent_process_host));

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterPayload {
    registration_id: String,
    instance_id: String,
    settings: AcpRegistrySettings,
    cwd: String,
    /// The server's own, merged with the instance's.
    environment: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerPayload {
    registration_id: String,
    id: u64,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    error: Option<Refusal>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistrationPayload {
    registration_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WatchPayload {
    registration_id: String,
    owner_session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PassedOnPayload {
    owner_session_id: String,
    input: Value,
}

/// The payload can hold secrets, so only its method is named.
fn decode<T: DeserializeOwned>(tag: &str, payload: Value) -> Result<T, Failure> {
    serde_json::from_value(payload).map_err(|_| Failure::Die(json!(format!("Invalid {tag}"))))
}

fn failed(failure: Failure) -> ChunkStream {
    stream::once(ready(Err(failure))).boxed()
}

fn operation_refusal(reason: &str, message: &str) -> Value {
    json!({ "_tag": "AcpRegistryOperationError", "reason": reason, "message": message })
}

/// Ends a registration when Node drops its stream.
struct Registered {
    sign_ins: SignIns,
    registration: Arc<Registration>,
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.sign_ins.end(&self.registration);
    }
}

impl SignIns {
    fn new(process: fn() -> AcpProcessHost) -> Self {
        let instances = Arc::new(Instances {
            table: Mutex::default(),
            changes: broadcast::Sender::new(16),
        });
        Self {
            service: make_remote_sessions_auth_service(
                Arc::clone(&instances) as Arc<dyn ProviderAuthInstances>
            ),
            instances,
            own: Arc::default(),
            process,
        }
    }

    fn owns(&self, instance_id: &str) -> bool {
        lock(&self.instances.table)
            .of_instance(instance_id)
            .is_some()
    }

    fn signs_in_an_acp_agent(&self, instance_id: &str) -> bool {
        let table = lock(&self.instances.table);
        let registration = table.of_instance(instance_id);
        registration.is_some_and(|registration| {
            registration.controller.is_some() && registration.chat_gpt.is_none()
        })
    }

    fn registration(&self, id: &str) -> Result<Arc<Registration>, Failure> {
        let table = lock(&self.instances.table);
        let found = table.registrations.iter().find(|known| known.id == id);
        found
            .cloned()
            .ok_or_else(|| Failure::Die(json!("This provider instance is not registered")))
    }

    /// `Registered`, then what is asked of Node.
    fn register(&self, payload: Value) -> ChunkStream {
        let payload: RegisterPayload = match decode(REGISTER, payload) {
            Ok(payload) => payload,
            Err(failure) => return failed(failure),
        };
        let (requests, asked) = mpsc::unbounded_channel();
        let _ = requests.send(json!({ "_tag": "Registered" }));
        let link = Link::new(requests);
        let gate = Gate::default();
        let scope = ProviderAuthScope::make();
        let controller = make_acp_registry_auth(
            AcpRegistryAuthOptions {
                instance_id: payload.instance_id.clone(),
                settings: payload.settings,
                cwd: payload.cwd,
                environment: payload.environment,
                on_changed: {
                    let (link, gate) = (Arc::clone(&link), Arc::clone(&gate));
                    Arc::new(move |authenticated| {
                        let (link, gate) = (Arc::clone(&link), Arc::clone(&gate));
                        async move {
                            let changed = json!({ "authenticated": authenticated });
                            // Node says itself what went wrong, and the sign-in did change.
                            let _ = link.ask("Changed", changed).answer().await;
                            *gate.lock().await = None;
                        }
                        .boxed()
                    })
                },
            },
            AcpRegistryAuthServices {
                catalog: Arc::new(NodeAgents(Arc::clone(&link))),
                runtimes: Arc::new(AcpRegistryRuntimes::new((self.process)())),
                pty: Some(Arc::new(SignInPty::native(&scope))),
                coordinator: Some(Arc::new(NodeStartups {
                    link: Arc::clone(&link),
                    instance_id: payload.instance_id.clone(),
                })),
            },
            &scope,
        );
        let registration = Arc::new(Registration {
            id: payload.registration_id,
            instance_id: payload.instance_id.clone(),
            auth: Arc::new(RemoteSessionsAuth {
                instance_id: payload.instance_id,
                controller: controller.clone(),
                chat_gpt: None,
                link: Arc::clone(&link),
                gate,
            }),
            link,
            controller: Some(controller),
            antigravity: None,
            chat_gpt: None,
            scope,
        });
        self.enter(registration, asked)
    }

    fn enter(
        &self,
        registration: Arc<Registration>,
        asked: mpsc::UnboundedReceiver<Value>,
    ) -> ChunkStream {
        let registered = Registered {
            sign_ins: self.clone(),
            registration: Arc::clone(&registration),
        };
        {
            let mut table = lock(&self.instances.table);
            if table.closed {
                drop(table);
                return failed(Failure::Die(json!("ortresd is stopping")));
            }
            table.registrations.push(registration);
        }
        // It fails when nobody watches.
        let _ = self.instances.changes.send(());
        stream::unfold((asked, registered), |(mut asked, registered)| async move {
            let request = asked.recv().await?;
            Some((Ok(vec![request]), (asked, registered)))
        })
        .boxed()
    }

    fn end(&self, registration: &Arc<Registration>) {
        registration.link.close();
        {
            let mut table = lock(&self.instances.table);
            table
                .registrations
                .retain(|known| !Arc::ptr_eq(known, registration));
            table.ending.push(Arc::clone(registration));
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (sign_ins, registration) = (self.clone(), Arc::clone(registration));
        runtime.spawn(async move {
            registration.scope.close().await;
            let settled = async {
                registration.settled().await;
                lock(&sign_ins.instances.table)
                    .ending
                    .retain(|ending| !Arc::ptr_eq(ending, &registration));
            };
            let told = async {
                if !sign_ins.owns(&registration.instance_id) {
                    tokio::time::sleep(REBUILD_GRACE).await;
                }
                let _ = sign_ins.instances.changes.send(());
            };
            tokio::join!(settled, told);
        });
    }

    /// Ends every sign-in and waits until their agents are gone and renewed tokens are saved.
    async fn close(&self) {
        let registrations: Vec<Arc<Registration>> = {
            let mut table = lock(&self.instances.table);
            table.closed = true;
            let running = table.registrations.iter();
            running.chain(table.ending.iter()).cloned().collect()
        };
        // As when Node goes: a sign-in that waits for its answer would never end.
        for known in &registrations {
            known.link.close();
        }
        // All scopes first: a sign-in that waits for its user keeps the others from settling.
        join_all(registrations.iter().map(|known| known.scope.close())).await;
        join_all(registrations.iter().map(|known| known.settled())).await;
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

    /// Hands back a request for an instance that Node signs in, and one of a Node too old to say
    /// which session asks.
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
            // Without Node, what says whether the agent can sign out refuses the others.
            if self.own.service.get().is_none() && !self.signs_in_an_acp_agent(&instance_id) {
                return Err(hand_back_because(HandBack::Unsupported));
            }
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
        let registered = || self.owns(&instance_id).then_some(&self.service);
        let service = self.own.service.get().or_else(registered);
        match (service, &client.id) {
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
        let unary = PASSED_ON.iter().map(|(own, _)| *own);
        let alone = self.own.service.get().map(|_| RECONNECT_PROFILE);
        let router = unary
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

    async fn answer_node(&self, tag: &str, payload: Value) -> Result<Value, Failure> {
        match tag {
            ANSWER => {
                let answer: AnswerPayload = decode(tag, payload)?;
                // One that comes after the end of its registration is dropped.
                if let Ok(registration) = self.registration(&answer.registration_id) {
                    let given = answer.error.map_or(Ok(answer.value), Err);
                    registration.link.answer(answer.id, given);
                }
            }
            INVALIDATE => {
                let RegistrationPayload { registration_id } = decode(tag, payload)?;
                let registration = self.registration(&registration_id)?;
                if let Some(controller) = &registration.controller {
                    controller.invalidate().await;
                }
            }
            REFRESH_METHODS => {
                let RegistrationPayload { registration_id } = decode(tag, payload)?;
                let registration = self.registration(&registration_id)?;
                if let Some(controller) = &registration.controller {
                    controller.refresh_methods().await;
                }
            }
            _ => return Err(Failure::Die(json!(format!("Unknown request {tag}")))),
        }
        Ok(Value::Null)
    }

    fn internal_routes(&self, mut router: Router) -> Router {
        for (own, internal) in PASSED_ON {
            let sign_ins = self.clone();
            router = router.unary(internal, move |payload, _| {
                let sign_ins = sign_ins.clone();
                async move {
                    let passed: PassedOnPayload = decode(internal, payload)?;
                    let (input, session_id) = (&passed.input, &passed.owner_session_id);
                    SignIns::answer(&sign_ins.service, own, input, session_id).await
                }
                .boxed()
            });
        }
        for tag in [ANSWER, INVALIDATE, REFRESH_METHODS] {
            let sign_ins = self.clone();
            router = router.unary(tag, move |payload, _| {
                let sign_ins = sign_ins.clone();
                async move { sign_ins.answer_node(tag, payload).await }.boxed()
            });
        }
        let sign_ins = self.clone();
        router = router.stream(REGISTER, move |payload, _| sign_ins.register(payload));
        router = chat_gpt::internal_routes(router, self);
        router = cursor::internal_routes(router, self);
        router = antigravity::internal_routes(router, self);
        let sign_ins = self.clone();
        router.stream(WATCH, move |payload, _| {
            let watched = decode::<WatchPayload>(WATCH, payload).and_then(|watch| {
                let registration = sign_ins.registration(&watch.registration_id)?;
                Ok(registration.auth.subscribe(&watch.owner_session_id))
            });
            match watched {
                Ok(states) => provider_auth_rpc::encode_states(states.map(Ok)),
                Err(failure) => failed(failure),
            }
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

/// `internal.providerAuth.*`, for Node.
pub fn internal_routes(router: Router) -> Router {
    SIGN_INS.internal_routes(router)
}

/// Ends the sign-ins of this process; see `SignIns::close`.
pub async fn close_all() {
    SIGN_INS.close().await;
}

#[cfg(test)]
#[path = "provider_sign_in_tests.rs"]
mod tests;
