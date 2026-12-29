//! `ProviderAuthService.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Error;
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthBrowserAction, ProviderAuthResponse,
};
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use super::super::codex_chat_gpt_auth::CodexChatGptCredentials;
use super::*;

const INSTANCE_ID: &str = "antigravity-personal";
const OTHER_INSTANCE_ID: &str = "antigravity-work";
const UNSUPPORTED_INSTANCE_ID: &str = "codex";
const OWNER: &str = "paired-client-owner";
const OTHER_OWNER: &str = "paired-client-other";
const FLOW_ID: &str = "test-sign-in-flow";
const CALLBACK_URL: &str = "http://127.0.0.1:48123/?state=test-state&code=test-code";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn within<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .expect("timed out")
}

fn idle_auth_state() -> ProviderAuthState {
    ProviderAuthState {
        instance_id: INSTANCE_ID.to_owned(),
        phase: "idle".to_owned(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: "provider".to_owned(),
        methods: None,
    }
}

fn waiting_auth_state() -> ProviderAuthState {
    ProviderAuthState {
        phase: "waiting".to_owned(),
        flow_id: Some(FLOW_ID.to_owned()),
        authorization_url: Some(
            "https://accounts.google.com/o/oauth2/v2/auth?state=test-state".to_owned(),
        ),
        expires_at: Some("2026-09-02T00:05:00.000Z".to_owned()),
        ..idle_auth_state()
    }
}

/// A place a fake stops at until the test lets it go.
#[derive(Default)]
struct Gate {
    entered: Notify,
    proceed: Notify,
}

impl Gate {
    async fn pass(&self) {
        self.entered.notify_one();
        self.proceed.notified().await;
    }
}

#[derive(Default)]
struct Harness {
    actions: Vec<String>,
    released: Vec<String>,
    thread_ids: Vec<String>,
    sessions: Vec<(String, Vec<Value>)>,
    /// `closeInstance` calls.
    closed_instances: Vec<String>,
    instances: Vec<ProviderAuthInstance>,
    state: Option<ProviderAuthState>,
    flow_owner: Option<String>,
    gate_closed: bool,
}

#[derive(Default)]
struct World {
    harness: Mutex<Harness>,
    shell_error: AtomicBool,
    stop_error: AtomicBool,
    close_error: AtomicBool,
    /// The projection still lists a released session.
    stale_projection: bool,
    before_logout: Option<Arc<Gate>>,
    before_stop: Option<Arc<Gate>>,
    before_list_sessions: Option<Arc<Gate>>,
    lookup: Notify,
    observe_lookup: AtomicBool,
    /// Where `start` waits before it changes anything, as for the controller's lock.
    before_start: Option<Arc<Gate>>,
}

impl World {
    fn action(&self, action: impl Into<String>) {
        lock(&self.harness).actions.push(action.into());
    }

    fn actions(&self) -> Vec<String> {
        lock(&self.harness).actions.clone()
    }

    fn state(&self) -> ProviderAuthState {
        lock(&self.harness)
            .state
            .clone()
            .unwrap_or_else(idle_auth_state)
    }

    fn set_state(&self, state: ProviderAuthState) -> ProviderAuthState {
        lock(&self.harness).state = Some(state.clone());
        state
    }

    fn has_sessions(&self, thread_id: &str) -> bool {
        lock(&self.harness)
            .sessions
            .iter()
            .any(|(id, _)| id == thread_id)
    }

    fn check_owner(&self, owner: &str, flow_id: &str, operation: &str) -> SetupResult<()> {
        let flow_owner = lock(&self.harness).flow_owner.clone();
        if flow_owner.as_deref() != Some(owner) || self.state().flow_id.as_deref() != Some(flow_id)
        {
            return Err(setup_error(
                INSTANCE_ID,
                operation,
                "This sign-in belongs to another client or has expired.",
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
enum Changing {
    Absent,
    Answers(bool),
    Blocks(Arc<Gate>),
}

#[derive(Clone)]
struct FakeAuth {
    world: Arc<World>,
    binding: Option<CredentialBinding>,
    responds: bool,
    changing: Changing,
    invalidates: Option<&'static str>,
    /// A replacement's `start` and `logout` only count.
    mutations: Option<Arc<AtomicUsize>>,
}

impl ProviderAuthController for FakeAuth {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        self.binding.clone()
    }

    fn is_changing_credentials(&self) -> Option<BoxFuture<'static, bool>> {
        match self.changing.clone() {
            Changing::Absent => None,
            Changing::Answers(answer) => Some(std::future::ready(answer).boxed()),
            Changing::Blocks(gate) => Some(
                async move {
                    gate.pass().await;
                    // Open from now on.
                    gate.proceed.notify_one();
                    false
                }
                .boxed(),
            ),
        }
    }

    fn invalidate(&self) -> Option<BoxFuture<'static, ()>> {
        let action = self.invalidates?;
        let world = Arc::clone(&self.world);
        Some(async move { world.action(action) }.boxed())
    }

    fn respond(
        &self,
        owner_session_id: String,
        input: ProviderAuthRespondInput,
    ) -> SetupFuture<Option<ProviderAuthState>> {
        if !self.responds {
            return std::future::ready(Ok(None)).boxed();
        }
        let world = Arc::clone(&self.world);
        async move {
            world.check_owner(&owner_session_id, &input.flow_id, "respond")?;
            let kind = match input.response {
                ProviderAuthResponse::Browser { .. } => "browser",
                ProviderAuthResponse::Terminal { .. } => "terminal",
                ProviderAuthResponse::Credentials { .. } => "credentials",
            };
            world.action(format!("respond:{kind}"));
            Ok(Some(world.state()))
        }
        .boxed()
    }

    fn is_logout_prompt(&self, text: &str, has_attachments: bool) -> bool {
        !has_attachments && text.trim() == "/logout"
    }

    fn start(&self, owner_session_id: String, options: ProviderAuthStartOptions) -> SetupFuture {
        let world = Arc::clone(&self.world);
        let mutations = self.mutations.clone();
        async move {
            if let Some(mutations) = mutations {
                mutations.fetch_add(1, Ordering::SeqCst);
                return Ok(waiting_auth_state());
            }
            if let Some(gate) = &world.before_start {
                gate.pass().await;
            }
            lock(&world.harness).gate_closed = true;
            world.action("close-gate");
            if let Some(stop_sessions) = options.stop_sessions {
                stop_sessions.await?;
            }
            lock(&world.harness).flow_owner = Some(owner_session_id);
            let state = world.set_state(waiting_auth_state());
            world.action("start-sign-in");
            Ok(state)
        }
        .boxed()
    }

    fn complete(
        &self,
        owner_session_id: String,
        flow_id: String,
        callback_url: String,
    ) -> SetupFuture {
        let world = Arc::clone(&self.world);
        async move {
            world.check_owner(&owner_session_id, &flow_id, "complete")?;
            if callback_url != CALLBACK_URL {
                return Err(setup_error(
                    INSTANCE_ID,
                    "complete",
                    "The redirect URL does not match this sign-in.",
                ));
            }
            Ok(world.set_state(ProviderAuthState {
                flow_id: Some(FLOW_ID.to_owned()),
                phase: "succeeded".to_owned(),
                ..idle_auth_state()
            }))
        }
        .boxed()
    }

    fn cancel(&self, owner_session_id: String, flow_id: String) -> SetupFuture {
        let world = Arc::clone(&self.world);
        async move {
            world.check_owner(&owner_session_id, &flow_id, "cancel")?;
            Ok(world.set_state(ProviderAuthState {
                flow_id: Some(FLOW_ID.to_owned()),
                phase: "cancelled".to_owned(),
                ..idle_auth_state()
            }))
        }
        .boxed()
    }

    fn logout(&self, stop_sessions: SetupFuture<()>) -> SetupFuture {
        let world = Arc::clone(&self.world);
        let mutations = self.mutations.clone();
        async move {
            if let Some(mutations) = mutations {
                stop_sessions.await?;
                mutations.fetch_add(1, Ordering::SeqCst);
                return Ok(idle_auth_state());
            }
            lock(&world.harness).gate_closed = true;
            world.action("close-gate");
            stop_sessions.await?;
            if let Some(gate) = &world.before_logout {
                gate.pass().await;
            }
            world.action("native-logout");
            lock(&world.harness).flow_owner = None;
            Ok(world.set_state(idle_auth_state()))
        }
        .boxed()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        let owns = lock(&self.world.harness).flow_owner.as_deref() == Some(owner_session_id);
        let state = if owns {
            self.world.state()
        } else {
            idle_auth_state()
        };
        stream::iter([state]).boxed()
    }
}

struct Instances(Arc<World>);

impl ProviderAuthInstances for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderAuthInstance> {
        let found = lock(&self.0.harness)
            .instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .cloned();
        if self.0.observe_lookup.load(Ordering::SeqCst) {
            self.0.lookup.notify_one();
        }
        found
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        lock(&self.0.harness).instances.clone()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        broadcast::channel(1).1
    }
}

struct Projections(Arc<World>);

impl ProviderAuthProjections for Projections {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
    ) -> BoxFuture<'static, Option<Vec<String>>> {
        let world = Arc::clone(&self.0);
        async move {
            assert!(kind == RecoveryKind::Runtime);
            assert!(lock(&world.harness).gate_closed);
            world.action("list-threads");
            if let Some(gate) = &world.before_list_sessions {
                gate.pass().await;
            }
            (!world.shell_error.load(Ordering::SeqCst))
                .then(|| lock(&world.harness).thread_ids.clone())
        }
        .boxed()
    }

    fn get_thread_records(&self, thread_id: &str) -> BoxFuture<'static, Option<Vec<Value>>> {
        self.0.action(format!("sessions:{thread_id}"));
        let sessions = lock(&self.0.harness)
            .sessions
            .iter()
            .find(|(id, _)| id == thread_id)
            .map(|(_, sessions)| sessions.clone())
            .unwrap_or_default();
        std::future::ready(Some(sessions)).boxed()
    }
}

struct Sessions(Arc<World>);

impl ProviderAuthSessions for Sessions {
    fn release(
        &self,
        input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        let world = Arc::clone(&self.0);
        async move {
            assert!(lock(&world.harness).gate_closed);
            let id = input.provider_session_id;
            world.action(format!("stop:{id}"));
            if let Some(gate) = &world.before_stop {
                gate.pass().await;
                gate.proceed.notify_one();
            }
            if world.stop_error.load(Ordering::SeqCst) {
                return Err(ProviderSessionManagerV2Error::Release {
                    provider_session_id: id,
                    reason: input.reason,
                    cause: None,
                });
            }
            let mut harness = lock(&world.harness);
            harness.released.push(id.clone());
            if world.stale_projection {
                return Ok(());
            }
            for (_, sessions) in &mut harness.sessions {
                sessions.retain(|session| session["id"] != id.as_str());
            }
            harness
                .sessions
                .retain(|(_, sessions)| !sessions.is_empty());
            Ok(())
        }
        .boxed()
    }

    fn close_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        let world = Arc::clone(&self.0);
        let instance_id = instance_id.to_owned();
        async move {
            if world.close_error.load(Ordering::SeqCst) {
                return Err(ProviderSessionManagerV2Error::Close {
                    provider_session_id: format!(
                        "provider-session:provider-instance:{instance_id}"
                    ),
                    cause: None,
                });
            }
            lock(&world.harness).closed_instances.push(instance_id);
            Ok(())
        }
        .boxed()
    }
}

fn session(id: &str, status: &str, provider_instance_id: &str) -> Value {
    json!({ "id": id, "status": status, "providerInstanceId": provider_instance_id })
}

#[derive(Default)]
struct HarnessInput {
    world: World,
    shared_credentials: bool,
    shared_busy: bool,
    shared_busy_gate: Option<Arc<Gate>>,
    responds: bool,
}

struct Made {
    world: Arc<World>,
    service: ProviderAuthService,
    auth: FakeAuth,
}

fn binding(key: &str) -> CredentialBinding {
    CredentialBinding {
        owner: "provider".to_owned(),
        key: key.to_owned(),
    }
}

fn instance(instance_id: &str, auth: Option<FakeAuth>) -> ProviderAuthInstance {
    ProviderAuthInstance {
        instance_id: instance_id.to_owned(),
        auth: auth.map(|auth| Arc::new(auth) as Arc<dyn ProviderAuthController>),
    }
}

fn make_harness(input: HarnessInput) -> Made {
    let world = Arc::new(input.world);
    let auth = FakeAuth {
        world: Arc::clone(&world),
        binding: input.shared_credentials.then(|| binding("shared")),
        responds: input.responds,
        changing: Changing::Absent,
        invalidates: None,
        mutations: None,
    };
    {
        let mut harness = lock(&world.harness);
        harness.instances = vec![
            instance(INSTANCE_ID, Some(auth.clone())),
            instance(UNSUPPORTED_INSTANCE_ID, None),
        ];
        if input.shared_credentials {
            harness.instances.push(instance(
                OTHER_INSTANCE_ID,
                Some(FakeAuth {
                    changing: match input.shared_busy_gate {
                        Some(gate) => Changing::Blocks(gate),
                        None => Changing::Answers(input.shared_busy),
                    },
                    invalidates: Some("invalidate-shared"),
                    ..auth.clone()
                }),
            ));
        }
    }
    let service = make_provider_auth_service(
        Arc::new(Instances(Arc::clone(&world))),
        Arc::new(Projections(Arc::clone(&world))),
        Arc::new(Sessions(Arc::clone(&world))),
    );
    Made {
        world,
        service,
        auth,
    }
}

/// One thread per session, named after it.
fn session_threads(world: &World, sessions: &[(&str, &str, &str)]) {
    let mut harness = lock(&world.harness);
    for (id, status, provider_instance_id) in sessions {
        harness.thread_ids.push((*id).to_owned());
        harness.sessions.push((
            (*id).to_owned(),
            vec![session(id, status, provider_instance_id)],
        ));
    }
}

impl Made {
    fn replace_instance(&self, replacement: ProviderAuthInstance) {
        let mut harness = lock(&self.world.harness);
        let found = harness
            .instances
            .iter_mut()
            .find(|instance| instance.instance_id == replacement.instance_id)
            .expect("the instance to replace");
        *found = replacement;
    }

    fn start(&self, instance_id: &str) -> BoxFuture<'static, SetupResult> {
        let service = self.service.clone();
        let input = ProviderAuthStartInput {
            instance_id: instance_id.to_owned(),
            method_id: None,
            return_url: None,
            callback_mode: None,
        };
        async move { service.start(input, OWNER).await }.boxed()
    }

    fn logout(&self) -> JoinHandle<SetupResult> {
        let service = self.service.clone();
        tokio::spawn(async move { service.logout(INSTANCE_ID).await })
    }

    fn prompt(&self, text: &str, sent_by_person: bool) -> BoxFuture<'static, SetupResult<bool>> {
        let service = self.service.clone();
        let input = PromptCommandInput {
            instance_id: INSTANCE_ID.to_owned(),
            text: text.to_owned(),
            has_attachments: false,
            sent_by_person,
        };
        async move { service.try_handle_prompt_command(input).await }.boxed()
    }

    async fn complete(&self, instance_id: &str, owner: &str) -> SetupResult {
        self.service
            .complete(
                ProviderAuthCompleteInput {
                    instance_id: instance_id.to_owned(),
                    flow_id: FLOW_ID.to_owned(),
                    callback_url: CALLBACK_URL.to_owned(),
                },
                owner,
            )
            .await
    }

    async fn first_state(&self, owner: &str) -> ProviderAuthState {
        within(self.service.subscribe(INSTANCE_ID, owner).next())
            .await
            .expect("a state")
            .expect("no error")
    }
}

struct StreamingController {
    auth: Arc<StreamingAuth>,
    state: Arc<watch::Sender<ProviderAuthState>>,
    closed_subscriptions: mpsc::UnboundedReceiver<String>,
    close: watch::Sender<bool>,
}

struct StreamingAuth {
    flow_owner: &'static str,
    state: Arc<watch::Sender<ProviderAuthState>>,
    close: watch::Receiver<bool>,
    closed: mpsc::UnboundedSender<String>,
}

struct Closed(mpsc::UnboundedSender<String>, String);

impl Drop for Closed {
    fn drop(&mut self) {
        let _ = self.0.send(self.1.clone());
    }
}

fn unused() -> SetupFuture {
    async { panic!("Unexpected auth operation in a subscription test.") }.boxed()
}

impl ProviderAuthController for StreamingAuth {
    fn start(&self, _owner: String, _options: ProviderAuthStartOptions) -> SetupFuture {
        unused()
    }

    fn complete(&self, _owner: String, _flow_id: String, _callback_url: String) -> SetupFuture {
        unused()
    }

    fn cancel(&self, _owner: String, _flow_id: String) -> SetupFuture {
        unused()
    }

    fn logout(&self, _stop_sessions: SetupFuture<()>) -> SetupFuture {
        unused()
    }

    fn subscribe(&self, owner_session_id: &str) -> BoxStream<'static, ProviderAuthState> {
        let owns = owner_session_id == self.flow_owner;
        let closed = Closed(self.closed.clone(), owner_session_id.to_owned());
        let start = (self.state.subscribe(), self.close.clone(), closed, true);
        stream::unfold(
            start,
            move |(mut state, mut close, closed, first)| async move {
                if !first {
                    tokio::select! {
                        biased;
                        _ = close.wait_for(|closed| *closed) => return None,
                        changed = state.changed() => changed.ok()?,
                    }
                }
                let current = state.borrow_and_update().clone();
                let current = if owns { current } else { idle_auth_state() };
                Some((current, (state, close, closed, false)))
            },
        )
        .boxed()
    }
}

fn make_streaming_controller(flow_owner: &'static str) -> StreamingController {
    let state = Arc::new(watch::channel(idle_auth_state()).0);
    let (close, closing) = watch::channel(false);
    let (closed, closed_subscriptions) = mpsc::unbounded_channel();
    StreamingController {
        auth: Arc::new(StreamingAuth {
            flow_owner,
            state: Arc::clone(&state),
            close: closing,
            closed,
        }),
        state,
        closed_subscriptions,
        close,
    }
}

struct ChangingRegistry {
    current: Mutex<Option<ProviderAuthInstance>>,
    pending_replacement: Mutex<Option<ProviderAuthInstance>>,
    changes: broadcast::Sender<()>,
    subscribed: AtomicBool,
}

impl ChangingRegistry {
    fn replace(&self, replacement: Option<ProviderAuthInstance>) {
        *lock(&self.current) = replacement;
        let _ = self.changes.send(());
    }
}

impl ProviderAuthInstances for ChangingRegistry {
    fn get_instance(&self, _instance_id: &str) -> Option<ProviderAuthInstance> {
        let instance = lock(&self.current).clone();
        if let Some(replacement) = lock(&self.pending_replacement).take() {
            assert!(
                self.subscribed.load(Ordering::SeqCst),
                "Registry changes must be subscribed before lookup."
            );
            self.replace(Some(replacement));
        }
        instance
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        panic!("Unexpected registry read in a subscription test.")
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.subscribed.store(true, Ordering::SeqCst);
        self.changes.subscribe()
    }
}

fn streaming_instance(controller: &StreamingController) -> ProviderAuthInstance {
    ProviderAuthInstance {
        instance_id: INSTANCE_ID.to_owned(),
        auth: Some(Arc::clone(&controller.auth) as Arc<dyn ProviderAuthController>),
    }
}

fn make_subscription_harness(
    initial: ProviderAuthInstance,
    replace_during_first_lookup: Option<ProviderAuthInstance>,
) -> (ProviderAuthService, Arc<ChangingRegistry>) {
    let registry = Arc::new(ChangingRegistry {
        current: Mutex::new(Some(initial)),
        pending_replacement: Mutex::new(replace_during_first_lookup),
        changes: broadcast::channel(16).0,
        subscribed: AtomicBool::new(false),
    });
    let world = Arc::new(World::default());
    let service = make_provider_auth_service(
        Arc::clone(&registry) as Arc<dyn ProviderAuthInstances>,
        Arc::new(Projections(Arc::clone(&world))),
        Arc::new(Sessions(world)),
    );
    (service, registry)
}

struct Observed {
    states: mpsc::UnboundedReceiver<ProviderAuthState>,
    fiber: JoinHandle<SetupResult<()>>,
}

fn observe_auth(mut stream: BoxStream<'static, SetupResult>) -> Observed {
    let (sender, states) = mpsc::unbounded_channel();
    let fiber = tokio::spawn(async move {
        while let Some(state) = stream.next().await {
            let _ = sender.send(state?);
        }
        Ok(())
    });
    Observed { states, fiber }
}

async fn take<T>(receiver: &mut mpsc::UnboundedReceiver<T>) -> T {
    within(receiver.recv()).await.expect("an item")
}

async fn closed_pair(receiver: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut closed = vec![take(receiver).await, take(receiver).await];
    closed.sort();
    closed
}

fn position(actions: &[String], action: &str) -> usize {
    actions
        .iter()
        .position(|found| found == action)
        .unwrap_or_else(|| panic!("no {action} in {actions:?}"))
}

#[tokio::test]
async fn stops_sessions_sharing_credentials_and_invalidates_their_processes_before_logout() {
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        ..Default::default()
    });
    session_threads(
        &made.world,
        &[
            ("target", "ready", INSTANCE_ID),
            ("shared", "ready", OTHER_INSTANCE_ID),
            ("unrelated", "ready", UNSUPPORTED_INSTANCE_ID),
        ],
    );
    within(made.logout()).await.unwrap().unwrap();
    assert!(!made.world.has_sessions("target"));
    assert!(!made.world.has_sessions("shared"));
    assert!(made.world.has_sessions("unrelated"));
    let actions = made.world.actions();
    assert!(position(&actions, "stop:shared") < position(&actions, "invalidate-shared"));
    assert!(position(&actions, "invalidate-shared") < position(&actions, "native-logout"));
}

#[tokio::test]
async fn counts_the_stops_of_every_instance_that_shares_the_credentials() {
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        ..Default::default()
    });
    let stops = || {
        [INSTANCE_ID, OTHER_INSTANCE_ID, UNSUPPORTED_INSTANCE_ID]
            .map(|instance_id| made.service.session_stops(instance_id))
    };
    assert_eq!(stops(), [0, 0, 0]);
    within(made.logout()).await.unwrap().unwrap();
    assert_eq!(stops(), [1, 1, 0]);
    // A session that starts meanwhile may be missed by a stop that fails, too.
    made.world.shell_error.store(true, Ordering::SeqCst);
    within(made.logout()).await.unwrap().unwrap_err();
    assert_eq!(stops(), [2, 2, 0]);
}

#[tokio::test]
async fn stops_nothing_before_the_sessions_run_here() {
    let mut made = make_harness(HarnessInput::default());
    session_threads(&made.world, &[("running", "ready", INSTANCE_ID)]);
    made.service = make_auth_service_before_sessions(Arc::new(Instances(Arc::clone(&made.world))));
    within(made.logout()).await.unwrap().unwrap();
    assert_eq!(made.world.actions(), ["close-gate", "native-logout"]);
    assert_eq!(made.service.session_stops(INSTANCE_ID), 1);

    let run_sessions = || {
        let projections = Arc::new(Projections(Arc::clone(&made.world)));
        let sessions = Arc::new(Sessions(Arc::clone(&made.world)));
        made.service.run_sessions(projections, sessions)
    };
    assert!(run_sessions());
    assert!(!run_sessions());
    within(made.logout()).await.unwrap().unwrap();
    assert!(!made.world.has_sessions("running"));
}

#[tokio::test]
async fn rejects_overlapping_changes_to_a_shared_sign_in() {
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        shared_busy: true,
        ..Default::default()
    });
    let start = made.start(INSTANCE_ID).await.unwrap_err();
    assert!(start.detail.contains("shared sign-in"));
    let logout = made.service.logout(INSTANCE_ID).await.unwrap_err();
    assert!(logout.detail.contains("shared sign-in"));
    assert_eq!(made.world.actions(), Vec::<String>::new());
}

#[tokio::test]
async fn routes_typed_interactions_to_the_flow_owner_and_rejects_unsupported_controllers() {
    let made = make_harness(HarnessInput {
        responds: true,
        ..Default::default()
    });
    made.start(INSTANCE_ID).await.unwrap();
    let request = ProviderAuthRespondInput {
        instance_id: INSTANCE_ID.to_owned(),
        flow_id: FLOW_ID.to_owned(),
        interaction_id: "consent".to_owned(),
        response: ProviderAuthResponse::Browser {
            action: ProviderAuthBrowserAction::Accept,
        },
    };
    let rejected = made
        .service
        .respond(request.clone(), OTHER_OWNER)
        .await
        .unwrap_err();
    assert_eq!(rejected.operation, "respond");
    made.service.respond(request.clone(), OWNER).await.unwrap();
    assert_eq!(
        made.world.actions().last().map(String::as_str),
        Some("respond:browser")
    );
    let unsupported = make_harness(HarnessInput::default());
    let error = unsupported
        .service
        .respond(request, OWNER)
        .await
        .unwrap_err();
    assert!(error.detail.contains("does not accept"));
}

#[tokio::test]
async fn keeps_sign_in_state_private_and_accepts_the_owner_s_redirect_url() {
    let made = make_harness(HarnessInput::default());
    let waiting = made.start(INSTANCE_ID).await.unwrap();
    assert_eq!(made.first_state(OWNER).await, waiting);
    let other = made.first_state(OTHER_OWNER).await;
    assert_eq!(other.authorization_url, None);
    assert_eq!(other.flow_id, None);

    let other_error = made.complete(INSTANCE_ID, OTHER_OWNER).await.unwrap_err();
    assert_eq!(other_error.operation, "complete");
    let complete = made.complete(INSTANCE_ID, OWNER).await.unwrap();
    assert_eq!(complete.phase, "succeeded");
    assert_eq!(complete.authorization_url, None);
}

#[tokio::test]
async fn lets_only_the_flow_owner_cancel_sign_in() {
    let made = make_harness(HarnessInput::default());
    made.start(INSTANCE_ID).await.unwrap();
    let error = made
        .service
        .cancel(INSTANCE_ID, FLOW_ID, OTHER_OWNER)
        .await
        .unwrap_err();
    assert_eq!(error.operation, "cancel");

    let cancelled = made
        .service
        .cancel(INSTANCE_ID, FLOW_ID, OWNER)
        .await
        .unwrap();
    assert_eq!(cancelled.phase, "cancelled");
    assert_eq!(cancelled.authorization_url, None);
}

async fn keeps_private_auth_subscriptions_current(close_before_replacement: bool) {
    let mut first = make_streaming_controller(OWNER);
    let replacement = make_streaming_controller(OTHER_OWNER);
    first.state.send_replace(waiting_auth_state());
    let (service, registry) = make_subscription_harness(streaming_instance(&first), None);
    let mut first_client = observe_auth(service.subscribe(INSTANCE_ID, OWNER));
    let mut second_client = observe_auth(service.subscribe(INSTANCE_ID, OTHER_OWNER));
    assert_eq!(take(&mut first_client.states).await, waiting_auth_state());
    assert_eq!(take(&mut second_client.states).await, idle_auth_state());

    let both = vec![OTHER_OWNER.to_owned(), OWNER.to_owned()];
    if close_before_replacement {
        first.close.send_replace(true);
        assert_eq!(closed_pair(&mut first.closed_subscriptions).await, both);
    }
    registry.replace(Some(streaming_instance(&replacement)));
    assert_eq!(take(&mut first_client.states).await, idle_auth_state());
    assert_eq!(take(&mut second_client.states).await, idle_auth_state());
    if !close_before_replacement {
        assert_eq!(closed_pair(&mut first.closed_subscriptions).await, both);
    }

    first.state.send_replace(ProviderAuthState {
        phase: "cancelled".to_owned(),
        ..idle_auth_state()
    });
    let new_waiting = ProviderAuthState {
        flow_id: Some("replacement-flow".to_owned()),
        authorization_url: Some(
            "https://accounts.google.com/o/oauth2/v2/auth?state=replacement-state".to_owned(),
        ),
        ..waiting_auth_state()
    };
    replacement.state.send_replace(new_waiting.clone());
    assert_eq!(take(&mut first_client.states).await, idle_auth_state());
    assert_eq!(take(&mut second_client.states).await, new_waiting);
}

#[tokio::test]
async fn keeps_private_auth_subscriptions_current_after_an_instance_enable_change() {
    keeps_private_auth_subscriptions_current(true).await;
}

#[tokio::test]
async fn keeps_private_auth_subscriptions_current_after_an_instance_config_change() {
    keeps_private_auth_subscriptions_current(false).await;
}

#[tokio::test]
async fn does_not_miss_a_replacement_during_the_first_instance_lookup() {
    let first = make_streaming_controller(OWNER);
    let replacement = make_streaming_controller(OWNER);
    replacement.state.send_replace(waiting_auth_state());
    let (service, _registry) = make_subscription_harness(
        streaming_instance(&first),
        Some(streaming_instance(&replacement)),
    );

    let waiting = within(
        service
            .subscribe(INSTANCE_ID, OWNER)
            .filter(|state| {
                std::future::ready(state.as_ref().is_ok_and(|state| state.phase == "waiting"))
            })
            .next(),
    )
    .await;

    assert_eq!(waiting, Some(Ok(waiting_auth_state())));
}

#[tokio::test]
async fn ends_the_subscription_with_a_setup_error_when_the_instance_is_removed() {
    let mut controller = make_streaming_controller(OWNER);
    let (service, registry) = make_subscription_harness(streaming_instance(&controller), None);
    let mut observed = observe_auth(service.subscribe(INSTANCE_ID, OWNER));
    assert_eq!(take(&mut observed.states).await, idle_auth_state());

    registry.replace(None);
    let error = within(observed.fiber).await.unwrap().unwrap_err();

    assert_eq!(error.instance_id, INSTANCE_ID);
    assert_eq!(error.operation, "subscribe");
    assert!(error.detail.contains("no longer available"));
    assert_eq!(take(&mut controller.closed_subscriptions).await, OWNER);
}

async fn rejects_setup_for(id: &str, detail: &str) {
    let made = make_harness(HarnessInput::default());
    let errors = [
        made.start(id).await.unwrap_err(),
        made.complete(id, OWNER).await.unwrap_err(),
        made.service.cancel(id, FLOW_ID, OWNER).await.unwrap_err(),
        made.service.logout(id).await.unwrap_err(),
        within(made.service.subscribe(id, OWNER).next())
            .await
            .expect("an item")
            .unwrap_err(),
    ];
    for error in errors {
        assert_eq!(error.instance_id, id);
        assert!(error.detail.contains(detail), "{}", error.detail);
    }
    assert_eq!(made.world.actions(), Vec::<String>::new());
}

#[tokio::test]
async fn rejects_setup_for_unavailable_or_unsupported_instance_missing() {
    rejects_setup_for("missing", "no longer available").await;
}

#[tokio::test]
async fn rejects_setup_for_unavailable_or_unsupported_instance_codex() {
    rejects_setup_for(UNSUPPORTED_INSTANCE_ID, "does not support sign-in").await;
}

#[tokio::test]
async fn stops_every_live_session_on_the_instance_before_native_logout() {
    let made = make_harness(HarnessInput::default());
    {
        let mut harness = lock(&made.world.harness);
        let threads = ["running", "starting", "idle", "other-instance"];
        harness.thread_ids = threads.map(str::to_owned).to_vec();
        harness.sessions = vec![
            (
                "running".to_owned(),
                vec![
                    session("running-session", "running", INSTANCE_ID),
                    session("stopped-session", "stopped", INSTANCE_ID),
                    session("errored-session", "error", INSTANCE_ID),
                    session("foreign-session", "ready", OTHER_INSTANCE_ID),
                ],
            ),
            (
                "starting".to_owned(),
                vec![session("starting-session", "starting", INSTANCE_ID)],
            ),
            (
                "idle".to_owned(),
                vec![session("idle-session", "ready", INSTANCE_ID)],
            ),
            (
                "other-instance".to_owned(),
                vec![session("other-session", "ready", OTHER_INSTANCE_ID)],
            ),
        ];
    }
    let state = within(made.logout()).await.unwrap().unwrap();

    assert_eq!(state.phase, "idle");
    assert_eq!(
        made.world.actions(),
        [
            "close-gate",
            "list-threads",
            "sessions:running",
            "stop:running-session",
            "sessions:starting",
            "stop:starting-session",
            "sessions:idle",
            "stop:idle-session",
            "sessions:other-instance",
            "native-logout",
        ]
    );
    assert_eq!(
        lock(&made.world.harness).released,
        ["running-session", "starting-session", "idle-session"]
    );
}

#[tokio::test]
async fn releases_a_shared_native_session_once_after_a_thread_s_selected_provider_changes() {
    let made = make_harness(HarnessInput::default());
    {
        let mut harness = lock(&made.world.harness);
        let shared = session("shared-native-session", "ready", INSTANCE_ID);
        for thread_id in ["changed-selection", "same-session"] {
            harness.thread_ids.push(thread_id.to_owned());
            harness
                .sessions
                .push((thread_id.to_owned(), vec![shared.clone()]));
        }
    }

    within(made.logout()).await.unwrap().unwrap();

    assert_eq!(
        lock(&made.world.harness).released,
        ["shared-native-session"]
    );
}

#[tokio::test]
async fn does_not_log_out_when_the_thread_shell_cannot_be_read() {
    let made = make_harness(HarnessInput::default());
    made.world.shell_error.store(true, Ordering::SeqCst);
    let error = within(made.logout()).await.unwrap().unwrap_err();

    assert_eq!(error.instance_id, INSTANCE_ID);
    assert_eq!(error.operation, "stopSessions");
    assert_eq!(
        error.detail,
        "Could not read the provider's active sessions. Try again."
    );
    assert_eq!(made.world.actions(), ["close-gate", "list-threads"]);
}

#[tokio::test]
async fn refuses_a_chat_sign_out_that_no_person_sent() {
    let made = make_harness(HarnessInput::default());
    let error = made.prompt("/logout", false).await.unwrap_err();

    assert_eq!(error.operation, "logout");
    assert_eq!(made.world.actions(), Vec::<String>::new());
    // Any other prompt still goes to the provider.
    assert!(!made.prompt("hello", false).await.unwrap());
}

#[tokio::test]
async fn does_not_log_out_or_consume_the_command_when_stopping_a_session_fails() {
    let made = make_harness(HarnessInput::default());
    session_threads(&made.world, &[("active-session", "ready", INSTANCE_ID)]);
    made.world.stop_error.store(true, Ordering::SeqCst);
    let error = within(made.prompt("/logout", true)).await.unwrap_err();

    assert_eq!(error.operation, "stopSessions");
    assert_eq!(
        error.detail,
        "Could not stop all sessions for this provider. Try again."
    );
    assert_eq!(lock(&made.world.harness).released, Vec::<String>::new());
    assert_eq!(
        made.world.actions(),
        [
            "close-gate",
            "list-threads",
            "sessions:active-session",
            "stop:active-session",
        ]
    );
}

#[tokio::test]
async fn queued_logout_prompts_resolve_the_current_controller_after_provider_replacement() {
    let gate = Arc::new(Gate::default());
    let made = make_harness(HarnessInput {
        world: World {
            before_logout: Some(Arc::clone(&gate)),
            ..Default::default()
        },
        ..Default::default()
    });
    let first = made.logout();
    within(gate.entered.notified()).await;
    made.world.observe_lookup.store(true, Ordering::SeqCst);
    let queued = tokio::spawn(made.prompt("/logout", true));
    within(made.world.lookup.notified()).await;
    let replacement_logged_out = Arc::new(AtomicUsize::new(0));
    made.replace_instance(instance(
        INSTANCE_ID,
        Some(FakeAuth {
            mutations: Some(Arc::clone(&replacement_logged_out)),
            ..made.auth.clone()
        }),
    ));
    gate.proceed.notify_one();
    within(first).await.unwrap().unwrap();
    assert!(within(queued).await.unwrap().unwrap());
    assert_eq!(replacement_logged_out.load(Ordering::SeqCst), 1);
    let logouts = made
        .world
        .actions()
        .into_iter()
        .filter(|action| action == "native-logout")
        .count();
    assert_eq!(logouts, 1);
    let listed = made
        .world
        .actions()
        .into_iter()
        .filter(|action| action == "list-threads")
        .count();
    assert_eq!(listed, 2);
}

async fn uses_the_same_credential_controller(action: &str) {
    const PEER: &str = "replacement-shared-peer";
    let checked = Arc::new(Gate::default());
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        shared_busy_gate: Some(Arc::clone(&checked)),
        ..Default::default()
    });
    session_threads(
        &made.world,
        &[
            ("old-shared", "ready", OTHER_INSTANCE_ID),
            ("replacement-shared", "ready", PEER),
        ],
    );
    lock(&made.world.harness).instances.push(instance(
        PEER,
        Some(FakeAuth {
            binding: Some(binding("replacement-binding")),
            changing: Changing::Answers(true),
            invalidates: Some("invalidate-unrelated"),
            ..made.auth.clone()
        }),
    ));
    let running = match action {
        "start" => {
            let start = made.start(INSTANCE_ID);
            tokio::spawn(async move { start.await.map(drop) })
        }
        "logout" => {
            let logout = made.logout();
            tokio::spawn(async move { logout.await.unwrap().map(drop) })
        }
        _ => {
            let prompt = made.prompt("/logout", true);
            tokio::spawn(async move { prompt.await.map(drop) })
        }
    };
    within(checked.entered.notified()).await;
    let replacement_mutations = Arc::new(AtomicUsize::new(0));
    made.replace_instance(instance(
        INSTANCE_ID,
        Some(FakeAuth {
            binding: Some(binding("replacement-binding")),
            mutations: Some(Arc::clone(&replacement_mutations)),
            ..made.auth.clone()
        }),
    ));
    checked.proceed.notify_one();
    within(running).await.unwrap().unwrap();
    assert_eq!(replacement_mutations.load(Ordering::SeqCst), 0);
    let ran = if action == "start" {
        "start-sign-in"
    } else {
        "native-logout"
    };
    let actions = made.world.actions();
    assert!(actions.iter().any(|found| found == ran), "{actions:?}");
    assert!(!actions.iter().any(|found| found == "invalidate-unrelated"));
    assert!(!made.world.has_sessions("old-shared"));
    assert!(made.world.has_sessions("replacement-shared"));
    let blocked = made.service.logout(INSTANCE_ID).await.unwrap_err();
    assert!(blocked.detail.contains("shared sign-in"));
    assert_eq!(replacement_mutations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn start_uses_the_same_credential_controller_for_shared_exclusion_and_mutation_during_replacement()
 {
    uses_the_same_credential_controller("start").await;
}

#[tokio::test]
async fn logout_uses_the_same_credential_controller_for_shared_exclusion_and_mutation_during_replacement()
 {
    uses_the_same_credential_controller("logout").await;
}

#[tokio::test]
async fn prompt_uses_the_same_credential_controller_for_shared_exclusion_and_mutation_during_replacement()
 {
    uses_the_same_credential_controller("prompt").await;
}

async fn preserves_replacement_peer_sessions(draining: bool) {
    let gate = Arc::new(Gate::default());
    let blocked = Some(Arc::clone(&gate));
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        world: if draining {
            World {
                before_stop: blocked,
                ..Default::default()
            }
        } else {
            World {
                before_list_sessions: blocked,
                ..Default::default()
            }
        },
        ..Default::default()
    });
    session_threads(
        &made.world,
        &[
            ("target-draining", "ready", INSTANCE_ID),
            ("peer-replacement", "ready", OTHER_INSTANCE_ID),
            ("peer-persisted", "running", OTHER_INSTANCE_ID),
        ],
    );
    let logout = made.logout();
    within(gate.entered.notified()).await;
    made.replace_instance(instance(
        OTHER_INSTANCE_ID,
        Some(FakeAuth {
            binding: Some(binding("replacement-credentials")),
            invalidates: Some("invalidate-replacement"),
            ..made.auth.clone()
        }),
    ));
    gate.proceed.notify_one();
    within(logout).await.unwrap().unwrap();
    let actions = made.world.actions();
    assert!(made.world.has_sessions("peer-replacement"));
    for unwanted in [
        "stop:peer-replacement",
        "stop:peer-persisted",
        "invalidate-replacement",
    ] {
        assert!(
            !actions.iter().any(|action| action == unwanted),
            "{unwanted}"
        );
    }
    assert!(!made.world.has_sessions("target-draining"));
    assert!(actions.iter().any(|action| action == "native-logout"));
}

#[tokio::test]
async fn preserves_replacement_peer_sessions_when_credentials_change_during_session_selection() {
    preserves_replacement_peer_sessions(false).await;
}

#[tokio::test]
async fn preserves_replacement_peer_sessions_when_credentials_change_during_session_drain() {
    preserves_replacement_peer_sessions(true).await;
}

#[tokio::test]
async fn a_dropped_logout_still_holds_back_the_next_change() {
    let gate = Arc::new(Gate::default());
    let made = make_harness(HarnessInput {
        world: World {
            before_logout: Some(Arc::clone(&gate)),
            ..Default::default()
        },
        ..Default::default()
    });
    let dropped = made.logout();
    within(gate.entered.notified()).await;
    dropped.abort();
    assert!(within(dropped).await.is_err());
    let mut next = made.start(INSTANCE_ID);
    assert!(futures::poll!(&mut next).is_pending());
    gate.proceed.notify_one();
    within(next).await.unwrap();
    let actions = made.world.actions();
    assert!(position(&actions, "native-logout") < position(&actions, "start-sign-in"));
}

#[tokio::test]
async fn releases_a_session_once_while_the_projection_still_lists_it() {
    let made = make_harness(HarnessInput {
        world: World {
            stale_projection: true,
            ..Default::default()
        },
        ..Default::default()
    });
    {
        let mut harness = lock(&made.world.harness);
        for thread_id in ["first", "second"] {
            harness.thread_ids.push(thread_id.to_owned());
            harness.sessions.push((
                thread_id.to_owned(),
                vec![session("shared-native-session", "ready", INSTANCE_ID)],
            ));
        }
    }

    within(made.logout()).await.unwrap().unwrap();

    assert_eq!(
        lock(&made.world.harness).released,
        ["shared-native-session"]
    );
}

#[tokio::test]
async fn closes_live_sessions_that_no_thread_lists_before_logout() {
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        ..Default::default()
    });
    within(made.logout()).await.unwrap().unwrap();
    assert_eq!(
        lock(&made.world.harness).closed_instances,
        [INSTANCE_ID, OTHER_INSTANCE_ID]
    );
}

#[tokio::test]
async fn does_not_log_out_when_an_unlisted_session_cannot_be_closed() {
    let made = make_harness(HarnessInput::default());
    made.world.close_error.store(true, Ordering::SeqCst);
    let error = within(made.logout()).await.unwrap().unwrap_err();
    assert_eq!(
        error.detail,
        "Could not stop all sessions for this provider. Try again."
    );
    let actions = made.world.actions();
    assert!(!actions.contains(&"native-logout".to_owned()));
}

#[tokio::test]
async fn a_start_dropped_while_it_waits_for_the_controller_does_not_begin() {
    let gate = Arc::new(Gate::default());
    let made = make_harness(HarnessInput {
        world: World {
            before_start: Some(Arc::clone(&gate)),
            ..Default::default()
        },
        ..Default::default()
    });
    let mut abandoned = made.start(INSTANCE_ID);
    assert!(futures::poll!(&mut abandoned).is_pending());
    drop(abandoned);
    tokio::task::yield_now().await;
    gate.proceed.notify_one();
    within(made.logout()).await.unwrap().unwrap();
    assert!(
        !made
            .world
            .actions()
            .iter()
            .any(|action| action == "start-sign-in")
    );
}

#[tokio::test]
async fn rejects_what_a_controller_does_not_support() {
    let made = make_harness(HarnessInput::default());
    let exported = made
        .service
        .reconnect_profile(INSTANCE_ID, "method")
        .await
        .map(drop)
        .unwrap_err();
    assert_eq!(
        (exported.operation.as_str(), exported.detail.as_str()),
        (
            "export",
            "This provider does not support ChatGPT profile transfer."
        )
    );
    let imported = made
        .service
        .import_profile(INSTANCE_ID, transferred_profile())
        .await
        .unwrap_err();
    assert_eq!(
        (imported.operation.as_str(), imported.detail.as_str()),
        (
            "import",
            "This provider does not support ChatGPT profile transfer."
        )
    );
    let removed = made
        .service
        .remove_method(INSTANCE_ID, "method")
        .await
        .unwrap_err();
    assert_eq!(
        (removed.operation.as_str(), removed.detail.as_str()),
        (
            "removeMethod",
            "This provider does not support removing saved sign-in methods."
        )
    );
}

#[tokio::test]
async fn its_own_credential_change_does_not_count_as_a_peers() {
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        ..Default::default()
    });
    made.replace_instance(instance(
        INSTANCE_ID,
        Some(FakeAuth {
            changing: Changing::Answers(true),
            ..made.auth.clone()
        }),
    ));
    within(made.logout()).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_binding_of_another_owner_is_not_shared() {
    let made = make_harness(HarnessInput {
        shared_credentials: true,
        ..Default::default()
    });
    made.replace_instance(instance(
        OTHER_INSTANCE_ID,
        Some(FakeAuth {
            binding: Some(CredentialBinding {
                owner: "t3".to_owned(),
                key: "shared".to_owned(),
            }),
            changing: Changing::Answers(true),
            invalidates: Some("invalidate-shared"),
            ..made.auth.clone()
        }),
    ));
    session_threads(&made.world, &[("other", "ready", OTHER_INSTANCE_ID)]);
    within(made.logout()).await.unwrap().unwrap();
    assert!(made.world.has_sessions("other"));
    assert!(
        !made
            .world
            .actions()
            .iter()
            .any(|action| action == "invalidate-shared")
    );
}

fn transferred_profile() -> ChatGptTransferredProfile {
    ChatGptTransferredProfile {
        registration: ChatGptReconnectProfile {
            client_id: "client".to_owned(),
            subject: None,
            email: None,
            redirect_uri: None,
            connection_label: None,
            sharing_enabled: None,
            id_token_hint: None,
        },
        credentials: CodexChatGptCredentials {
            client_id: "client".to_owned(),
            subject: "subject".to_owned(),
            access_token: "access".to_owned(),
            refresh_token: None,
            id_token: None,
            expires_at: 0.0,
            earliest_refresh_at: None,
            scopes: Vec::new(),
            issuer: None,
            email: None,
        },
    }
}
