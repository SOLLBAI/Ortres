#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/providerAuthFlow.ts`.
//!
//! An interrupted Effect waits for its finalizers, but a dropped Rust future cannot. So work that
//! can be interrupted gets a [`ProviderAuthScope`]: its future is dropped, then the scope's
//! finalizers run, and the interrupter waits for them.
//!
//! The provider setup contracts (`packages/contracts/src/providerSetup.ts`) are not in
//! `ortres-types`, so the ones this flow passes around are defined here.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use futures::{FutureExt, Stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{oneshot, watch};

use crate::claude_result_failure::iso_from_epoch_ms;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSetupError {
    pub instance_id: String,
    pub operation: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Box<Value>>,
}

impl std::fmt::Display for ProviderSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ProviderSetupError {}

/// `isSetupError`.
pub fn is_setup_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<ProviderSetupError>().is_some()
}

/// `failureMessage`; `None` is any cause other than a `ProviderSetupError`, whose text may hold
/// native token data.
pub fn failure_message(cause: Option<&ProviderSetupError>) -> String {
    match cause {
        Some(error) => error.detail.clone(),
        None => "Sign-in failed. Start again.".to_string(),
    }
}

/// `ProviderAuthMethod`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAuthMethod {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_remove: Option<bool>,
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub method_type: ProviderAuthMethodType,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ProviderAuthMethodType {
    Agent,
    Terminal,
    Credentials,
}

/// `ProviderAuthInteraction`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ProviderAuthInteraction {
    Browser {
        id: String,
        url: String,
        requires_consent: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accepts_callback: Option<bool>,
    },
    DeviceCode {
        id: String,
        url: String,
        user_code: String,
    },
    Terminal {
        id: String,
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_offset: Option<u64>,
    },
    Credentials {
        id: String,
        fields: Vec<ProviderAuthCredentialField>,
    },
}

/// One of `ProviderAuthInteraction`'s credential `fields`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderAuthCredentialField {
    pub name: String,
    pub label: String,
    pub secret: bool,
}

/// Without what signs in: the page's address, the device code and the terminal's text.
impl std::fmt::Debug for ProviderAuthInteraction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let variant = match self {
            Self::Browser { .. } => "Browser",
            Self::DeviceCode { .. } => "DeviceCode",
            Self::Terminal { .. } => "Terminal",
            Self::Credentials { .. } => "Credentials",
        };
        f.debug_struct(variant)
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

impl ProviderAuthInteraction {
    pub fn id(&self) -> &str {
        match self {
            Self::Browser { id, .. }
            | Self::DeviceCode { id, .. }
            | Self::Terminal { id, .. }
            | Self::Credentials { id, .. } => id,
        }
    }

    fn authorization_url(&self) -> Option<&str> {
        match self {
            Self::Browser { url, .. } | Self::DeviceCode { url, .. } => Some(url),
            Self::Terminal { .. } | Self::Credentials { .. } => None,
        }
    }

    /// Whether `response` has this interaction's `type`.
    fn accepts(&self, response: &ProviderAuthResponse) -> bool {
        matches!(
            (self, response),
            (Self::Browser { .. }, ProviderAuthResponse::Browser { .. })
                | (Self::Terminal { .. }, ProviderAuthResponse::Terminal { .. })
                | (
                    Self::Credentials { .. },
                    ProviderAuthResponse::Credentials { .. }
                )
        )
    }
}

/// `ProviderAuthResponse`. It can hold secrets, so it has no `Debug`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ProviderAuthResponse {
    Browser {
        action: ProviderAuthBrowserAction,
    },
    Terminal {
        data: String,
        /// `data` holds one byte per UTF-16 code unit, as in `TerminalWriteInput`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binary: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<ProviderAuthTerminalSize>,
    },
    Credentials {
        values: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ProviderAuthBrowserAction {
    Accept,
    Decline,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderAuthTerminalSize {
    pub cols: u16,
    pub rows: u16,
}

/// `ProviderAuthRespondInput`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAuthRespondInput {
    pub instance_id: String,
    pub flow_id: String,
    pub interaction_id: String,
    pub response: ProviderAuthResponse,
}

/// `ProviderAuthState`.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAuthState {
    pub instance_id: String,
    pub phase: String,
    pub flow_id: Option<String>,
    pub authorization_url: Option<String>,
    pub expires_at: Option<String>,
    pub message: Option<String>,
    pub interaction: Option<ProviderAuthInteraction>,
    pub credential_owner: String,
    /// `None` until the methods are discovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<ProviderAuthMethod>>,
}

/// Without the address to sign in at, which can carry an ID token.
impl std::fmt::Debug for ProviderAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let authorization_url = self.authorization_url.as_ref().map(|_| "<redacted>");
        f.debug_struct("ProviderAuthState")
            .field("instance_id", &self.instance_id)
            .field("phase", &self.phase)
            .field("flow_id", &self.flow_id)
            .field("authorization_url", &authorization_url)
            .field("expires_at", &self.expires_at)
            .field("message", &self.message)
            .field("interaction", &self.interaction)
            .field("credential_owner", &self.credential_owner)
            .field("methods", &self.methods)
            .finish()
    }
}

/// `ProviderAuthController["credentialBinding"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialBinding {
    pub owner: String,
    pub key: String,
}

type SetupResult<T = ()> = Result<T, ProviderSetupError>;
type SetupFuture<T = ()> = BoxFuture<'static, SetupResult<T>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for `true`; never returns if the sender goes away first.
async fn wait_true(mut flag: watch::Receiver<bool>) {
    if flag.wait_for(|set| *set).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// `Scope.Closeable`. Finalizers only run when it is closed, not when it is dropped.
#[derive(Clone)]
pub struct ProviderAuthScope {
    inner: Arc<ScopeInner>,
}

struct ScopeInner {
    /// `None` once closing has begun.
    finalizers: Mutex<Option<Vec<BoxFuture<'static, ()>>>>,
    closed: watch::Sender<bool>,
}

impl ProviderAuthScope {
    /// `Scope.make`.
    pub fn make() -> Self {
        Self {
            inner: Arc::new(ScopeInner {
                finalizers: Mutex::new(Some(Vec::new())),
                closed: watch::channel(false).0,
            }),
        }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// `Scope.addFinalizer`. On a closed scope the finalizer starts at once.
    pub fn add_finalizer(&self, finalizer: impl Future<Output = ()> + Send + 'static) {
        match lock(&self.inner.finalizers).as_mut() {
            Some(finalizers) => finalizers.push(Box::pin(finalizer)),
            None => {
                tokio::spawn(finalizer);
            }
        }
    }

    /// Runs the finalizers, last added first, in their own task: a dropped closer does not stop
    /// them.
    fn start_closing(&self) {
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let Some(finalizers) = lock(&self.inner.finalizers).take() else {
            return;
        };
        let scope = self.clone();
        runtime.spawn(async move {
            for finalizer in finalizers.into_iter().rev() {
                let _ = AssertUnwindSafe(finalizer).catch_unwind().await;
            }
            scope.inner.closed.send_replace(true);
        });
    }

    /// `Scope.close`. Every closer waits for the finalizers.
    pub async fn close(&self) {
        self.start_closing();
        wait_true(self.inner.closed.subscribe()).await;
    }
}

/// Why an operation failed.
enum Failure {
    Setup(ProviderSetupError),
    /// A panic, which is what an Effect defect becomes.
    Defect(Box<dyn Any + Send>),
}

impl Failure {
    fn message(&self) -> String {
        failure_message(match self {
            Self::Setup(error) => Some(error),
            Self::Defect(_) => None,
        })
    }

    /// `Effect.failCause`.
    fn raise(self) -> ProviderSetupError {
        match self {
            Self::Setup(error) => error,
            Self::Defect(panic) => resume_unwind(panic),
        }
    }
}

/// `Effect.exit`.
async fn exit<T>(work: impl Future<Output = SetupResult<T>>) -> Result<T, Failure> {
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(result) => result.map_err(Failure::Setup),
        Err(panic) => Err(Failure::Defect(panic)),
    }
}

/// `Effect.uninterruptible`: runs to its end even if the caller is dropped.
pub(crate) async fn uninterruptible<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> T {
    match tokio::spawn(work).await {
        Ok(value) => value,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => resume_unwind(panic),
            // The runtime is shutting down, so nobody is left to answer.
            Err(_) => std::future::pending().await,
        },
    }
}

/// A forked task that can be interrupted.
struct Fiber {
    interrupted: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

/// `None` when interrupted, `Err` when it panicked.
type FiberExit<T> = Option<Result<T, Box<dyn Any + Send>>>;

impl Fiber {
    /// `Effect.forkIn`; `scope` is closed when `work` ends or is interrupted.
    fn fork<T: Send + 'static>(
        scope: ProviderAuthScope,
        work: impl Future<Output = T> + Send + 'static,
    ) -> (Arc<Self>, oneshot::Receiver<FiberExit<T>>) {
        let interrupted = watch::channel(false).0;
        let (finished, done) = watch::channel(false);
        let (sender, result) = oneshot::channel();
        let interruption = wait_true(interrupted.subscribe());
        tokio::spawn(async move {
            let exit = tokio::select! {
                biased;
                () = interruption => None,
                result = AssertUnwindSafe(work).catch_unwind() => Some(result),
            };
            scope.close().await;
            let _ = sender.send(exit);
            finished.send_replace(true);
        });
        (Arc::new(Self { interrupted, done }), result)
    }

    /// `Fiber.interrupt`.
    async fn interrupt(&self) {
        self.interrupted.send_replace(true);
        wait_true(self.done.clone()).await;
    }
}

/// Handles the owner's response. The scope is its own; see the module comment.
pub type ProviderAuthRespondFn =
    Arc<dyn Fn(ProviderAuthResponse, ProviderAuthScope) -> SetupFuture + Send + Sync>;

/// Handles the callback URL the owner pasted.
pub type ProviderAuthCompleteFn = Arc<dyn Fn(String) -> SetupFuture + Send + Sync>;

/// `ProviderAuthFlowContext`.
#[derive(Clone)]
pub struct ProviderAuthFlowContext {
    pub flow_id: String,
    /// Milliseconds since 1970.
    pub expires_at: i64,
    pub return_url: Option<String>,
    /// `server` or `client`.
    pub callback_mode: Option<String>,
    /// The scope `authenticate` runs in.
    pub scope: ProviderAuthScope,
    inner: Arc<Inner>,
    // The flow keeps the callbacks, and those may keep this context.
    flow: Weak<Flow>,
}

impl ProviderAuthFlowContext {
    /// `setInteraction`. Terminal sign-in calls this for every output chunk.
    pub fn set_interaction(
        &self,
        interaction: ProviderAuthInteraction,
        respond: Option<ProviderAuthRespondFn>,
        complete: Option<ProviderAuthCompleteFn>,
    ) {
        let Some(flow) = self.flow.upgrade() else {
            return;
        };
        let state = lock(&self.inner.state);
        if !state.is_active(&flow) {
            return;
        }
        *lock(&flow.callbacks) = FlowCallbacks { respond, complete };
        self.inner.publish(&state, &flow, |state| {
            state.phase = "waiting".to_string();
            state.authorization_url = interaction.authorization_url().map(str::to_string);
            state.interaction = Some(interaction);
            state.message = Some("Complete sign-in to continue.".to_string());
        });
    }

    pub fn verifying(&self) {
        let Some(flow) = self.flow.upgrade() else {
            return;
        };
        let state = lock(&self.inner.state);
        *lock(&flow.callbacks) = FlowCallbacks::default();
        self.inner.publish(&state, &flow, |state| {
            state.phase = "verifying".to_string();
            state.interaction = None;
            state.authorization_url = None;
            state.message = Some("Checking provider sign-in.".to_string());
        });
    }
}

#[derive(Default)]
struct FlowCallbacks {
    respond: Option<ProviderAuthRespondFn>,
    complete: Option<ProviderAuthCompleteFn>,
}

struct Flow {
    id: String,
    owner: String,
    expires_at: i64,
    callbacks: Mutex<FlowCallbacks>,
    fiber: Mutex<Option<Arc<Fiber>>>,
    response_fiber: Mutex<Option<Arc<Fiber>>>,
}

impl Flow {
    async fn interrupt_response(&self) {
        let fiber = lock(&self.response_fiber).clone();
        if let Some(fiber) = fiber {
            fiber.interrupt().await;
        }
    }

    async fn interrupt(&self) {
        self.interrupt_response().await;
        let fiber = lock(&self.fiber).clone();
        if let Some(fiber) = fiber {
            fiber.interrupt().await;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Idle,
    Auth,
    Stopping,
    Closed,
}

#[derive(Clone)]
struct Snapshot {
    owner: Option<String>,
    state: ProviderAuthState,
}

struct FlowState {
    active: Option<Arc<Flow>>,
    operation: Operation,
    sessions: Vec<(u64, ProviderAuthScope)>,
    next_session: u64,
}

impl FlowState {
    fn is_active(&self, flow: &Arc<Flow>) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, flow))
    }
}

/// The options of `make`.
pub struct ProviderAuthFlowOptions {
    pub instance_id: String,
    pub credential_binding: CredentialBinding,
    pub methods: Arc<dyn Fn() -> SetupFuture<Vec<ProviderAuthMethod>> + Send + Sync>,
    pub default_method_id: Option<String>,
    pub refresh_methods_after_auth: bool,
    /// Fail with a `ProviderSetupError` containing safe text for the user, never native token
    /// data.
    pub authenticate: Arc<dyn Fn(String, ProviderAuthFlowContext) -> SetupFuture + Send + Sync>,
    /// Resolves to the message to show, if it has its own.
    pub logout: Arc<dyn Fn() -> SetupFuture<Option<String>> + Send + Sync>,
    pub remove_method: Option<Arc<dyn Fn(String) -> SetupFuture + Send + Sync>>,
    pub timeout_ms: Option<u64>,
}

/// The optional arguments of `start`.
#[derive(Default)]
pub struct ProviderAuthStartOptions {
    pub stop_sessions: Option<SetupFuture>,
    pub method_id: Option<String>,
    pub return_url: Option<String>,
    pub callback_mode: Option<String>,
}

struct Inner {
    options: ProviderAuthFlowOptions,
    lock: tokio::sync::Mutex<()>,
    timeout_ms: u64,
    empty: ProviderAuthState,
    /// Written only while `state` is locked.
    snapshot: watch::Sender<Snapshot>,
    state: Mutex<FlowState>,
    /// Told when the operation is over.
    freed: tokio::sync::Notify,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

impl Inner {
    fn error(&self, operation: &str, detail: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: self.options.instance_id.clone(),
            operation: operation.to_string(),
            detail: detail.to_string(),
            cause: None,
        }
    }

    fn current(&self) -> ProviderAuthState {
        self.snapshot.borrow().state.clone()
    }

    fn known_methods(&self) -> Option<Vec<ProviderAuthMethod>> {
        Some(
            self.snapshot
                .borrow()
                .state
                .methods
                .clone()
                .unwrap_or_default(),
        )
    }

    fn set_snapshot(&self, owner: Option<String>, state: ProviderAuthState) {
        let _guard = lock(&self.state);
        self.snapshot.send_replace(Snapshot { owner, state });
    }

    fn publish(
        &self,
        state: &FlowState,
        flow: &Arc<Flow>,
        patch: impl FnOnce(&mut ProviderAuthState),
    ) {
        if state.is_active(flow) {
            self.snapshot.send_modify(|current| {
                current.owner = Some(flow.owner.clone());
                patch(&mut current.state);
            });
        }
    }

    /// Fails unless the operation is idle, else begins `next`.
    fn begin(&self, next: Operation, operation: &str, detail: &str) -> SetupResult {
        let mut state = lock(&self.state);
        if state.operation != Operation::Idle {
            return Err(self.error(operation, detail));
        }
        state.operation = next;
        Ok(())
    }

    async fn stop_owned_sessions(&self) {
        let sessions: Vec<ProviderAuthScope> = lock(&self.state)
            .sessions
            .iter()
            .map(|(_, session)| session.clone())
            .collect();
        futures::future::join_all(sessions.iter().map(ProviderAuthScope::close)).await;
    }

    fn require_flow(&self, owner: &str, id: &str) -> SetupResult<Arc<Flow>> {
        let state = lock(&self.state);
        state
            .active
            .as_ref()
            .filter(|flow| {
                state.operation == Operation::Auth
                    && flow.owner == owner
                    && flow.id == id
                    && now_ms() < flow.expires_at
            })
            .cloned()
            .ok_or_else(|| {
                self.error(
                    "respond",
                    "This sign-in is no longer active in this client.",
                )
            })
    }

    async fn refresh_methods(&self) {
        let methods = (self.options.methods)().await;
        let _guard = lock(&self.state);
        self.snapshot.send_modify(|current| match methods {
            Ok(methods) => current.state.methods = Some(methods),
            Err(error) => {
                current.state.methods.get_or_insert_default();
                current.state.message = Some(error.detail);
            }
        });
    }

    /// The body of the flow's fiber.
    async fn run_flow(
        self: Arc<Self>,
        flow: Arc<Flow>,
        scope: ProviderAuthScope,
        start: ProviderAuthStartOptions,
    ) {
        let work = tokio::time::timeout(
            Duration::from_millis(self.timeout_ms),
            exit(self.sign_in(&flow, &scope, start)),
        );
        let result = work.await.unwrap_or_else(|_| {
            Err(Failure::Setup(
                self.error("start", "Sign-in expired. Start again."),
            ))
        });
        scope.close().await;

        {
            let _permit = self.lock.lock().await;
            let mut state = lock(&self.state);
            if !state.is_active(&flow) {
                return;
            }
            state.operation = Operation::Stopping;
        }
        flow.interrupt_response().await;
        let _permit = self.lock.lock().await;
        if !lock(&self.state).is_active(&flow) {
            return;
        }
        if self.options.refresh_methods_after_auth {
            self.refresh_methods().await;
        }
        let mut state = lock(&self.state);
        self.publish(&state, &flow, |state| {
            let (phase, message) = match &result {
                Ok(()) => ("succeeded", "Sign-in complete.".to_string()),
                Err(failure) => ("failed", failure.message()),
            };
            state.phase = phase.to_string();
            state.interaction = None;
            state.authorization_url = None;
            state.expires_at = None;
            state.message = Some(message);
        });
        state.active = None;
        state.operation = Operation::Idle;
        self.freed.notify_waiters();
    }

    async fn sign_in(
        self: &Arc<Self>,
        flow: &Arc<Flow>,
        scope: &ProviderAuthScope,
        start: ProviderAuthStartOptions,
    ) -> SetupResult {
        let methods = (self.options.methods)().await?;
        self.publish(&lock(&self.state), flow, |state| {
            state.methods = Some(methods.clone());
        });
        let method_id = start
            .method_id
            .or_else(|| self.options.default_method_id.clone())
            .or_else(|| methods.first().map(|method| method.id.clone()))
            .filter(|id| !id.is_empty() && methods.iter().any(|method| method.id == *id))
            .ok_or_else(|| {
                self.error(
                    "start",
                    "The provider did not advertise this sign-in method.",
                )
            })?;
        // Owned sessions stop even if `stop_sessions` fails, panics or is interrupted.
        let inner = Arc::clone(self);
        scope.add_finalizer(async move { inner.stop_owned_sessions().await });
        if let Some(stop_sessions) = start.stop_sessions {
            stop_sessions.await?;
        }
        self.stop_owned_sessions().await;
        let context = ProviderAuthFlowContext {
            flow_id: flow.id.clone(),
            expires_at: flow.expires_at,
            return_url: start.return_url.filter(|url| !url.is_empty()),
            callback_mode: start.callback_mode,
            scope: scope.clone(),
            inner: Arc::clone(self),
            flow: Arc::downgrade(flow),
        };
        (self.options.authenticate)(method_id, context).await
    }
}

/// Closes a session's scope if the caller of `with_access` fails or is dropped.
struct CloseOnDrop(Option<ProviderAuthScope>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        if let Some(scope) = &self.0 {
            scope.start_closing();
        }
    }
}

/// Interrupts a response whose caller was dropped.
struct InterruptOnDrop(Option<(Arc<Inner>, Arc<Flow>, Arc<Fiber>)>);

async fn forget_response(inner: &Inner, flow: &Flow, fiber: &Arc<Fiber>) {
    let _permit = inner.lock.lock().await;
    let mut current = lock(&flow.response_fiber);
    if current
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, fiber))
    {
        *current = None;
    }
}

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        if let Some((inner, flow, fiber)) = self.0.take()
            && let Ok(runtime) = Handle::try_current()
        {
            runtime.spawn(async move {
                fiber.interrupt().await;
                forget_response(&inner, &flow, &fiber).await;
            });
        }
    }
}

/// `controller`.
#[derive(Clone)]
pub struct Controller {
    inner: Arc<Inner>,
}

/// `make`. Closing `scope` ends a running sign-in; sessions it admitted keep their own scopes.
pub fn make(options: ProviderAuthFlowOptions, scope: &ProviderAuthScope) -> Controller {
    let empty = ProviderAuthState {
        instance_id: options.instance_id.clone(),
        phase: "idle".to_string(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: options.credential_binding.owner.clone(),
        methods: None,
    };
    let inner = Arc::new(Inner {
        lock: tokio::sync::Mutex::new(()),
        timeout_ms: options.timeout_ms.unwrap_or(300_000),
        snapshot: watch::channel(Snapshot {
            owner: None,
            state: empty.clone(),
        })
        .0,
        empty,
        state: Mutex::new(FlowState {
            active: None,
            operation: Operation::Idle,
            sessions: Vec::new(),
            next_session: 0,
        }),
        freed: tokio::sync::Notify::new(),
        options,
    });
    let discovering = Arc::clone(&inner);
    let (discovery, _) = Fiber::fork(ProviderAuthScope::make(), async move {
        discovering.refresh_methods().await;
    });
    let closing = Arc::clone(&inner);
    scope.add_finalizer(async move {
        let flow = {
            let mut state = lock(&closing.state);
            state.operation = Operation::Closed;
            state.active.take()
        };
        closing.freed.notify_waiters();
        if let Some(flow) = flow {
            flow.interrupt().await;
        }
        discovery.interrupt().await;
    });
    Controller { inner }
}

impl Controller {
    pub fn credential_binding(&self) -> &CredentialBinding {
        &self.inner.options.credential_binding
    }

    /// `adoptCredentials`.
    pub async fn adopt_credentials(
        &self,
        update: SetupFuture,
        stop_sessions: SetupFuture,
    ) -> SetupResult<ProviderAuthState> {
        let inner = Arc::clone(&self.inner);
        uninterruptible(async move {
            {
                let _permit = inner.lock.lock().await;
                inner.begin(
                    Operation::Stopping,
                    "import",
                    "Finish or cancel the existing sign-in first.",
                )?;
            }
            let result = exit(async {
                inner.stop_owned_sessions().await;
                stop_sessions.await?;
                update.await?;
                inner.refresh_methods().await;
                Ok(())
            })
            .await;
            let state = ProviderAuthState {
                methods: inner.known_methods(),
                phase: if result.is_ok() {
                    "succeeded"
                } else {
                    "failed"
                }
                .to_string(),
                message: result.as_ref().err().map(Failure::message),
                ..inner.empty.clone()
            };
            inner.settle(state, result).await.map(|(state, ())| state)
        })
        .await
    }

    /// `refreshMethods`.
    pub async fn refresh_methods(&self) {
        self.inner.refresh_methods().await;
    }

    /// `removeMethod`; `None` when the provider has none.
    pub async fn remove_method(&self, method_id: &str) -> Option<SetupResult<ProviderAuthState>> {
        let remove = Arc::clone(self.inner.options.remove_method.as_ref()?);
        let inner = Arc::clone(&self.inner);
        let method_id = method_id.to_string();
        let removed = uninterruptible(async move {
            let _permit = inner.lock.lock().await;
            if lock(&inner.state).operation != Operation::Idle {
                return Err(inner.error(
                    "removeMethod",
                    "Finish or cancel the existing sign-in first.",
                ));
            }
            remove(method_id).await?;
            let methods = (inner.options.methods)().await?;
            let state = ProviderAuthState {
                methods: Some(methods),
                ..inner.empty.clone()
            };
            inner.set_snapshot(None, state.clone());
            Ok(state)
        });
        Some(removed.await)
    }

    pub async fn invalidate(&self) {
        let inner = &self.inner;
        let _permit = inner.lock.lock().await;
        if lock(&inner.state).operation != Operation::Idle {
            return;
        }
        inner.stop_owned_sessions().await;
        inner.set_snapshot(
            None,
            ProviderAuthState {
                methods: inner.known_methods(),
                message: Some("This provider's shared sign-in changed.".to_string()),
                ..inner.empty.clone()
            },
        );
    }

    /// `isChangingCredentials`.
    pub fn is_changing_credentials(&self) -> bool {
        lock(&self.inner.state).operation != Operation::Idle
    }

    /// Waits until no sign-in, sign-out or import runs, or the controller is closed.
    pub async fn until_idle(&self) {
        loop {
            let mut freed = std::pin::pin!(self.inner.freed.notified());
            // Before the look, so an end between the two is not missed.
            freed.as_mut().enable();
            if matches!(
                lock(&self.inner.state).operation,
                Operation::Idle | Operation::Closed
            ) {
                return;
            }
            freed.await;
        }
    }

    /// `withAccess`. `task` gets the session's scope, which closes with `parent`, when the task
    /// fails, or when the credentials change.
    pub async fn with_access<A, E, Work>(
        &self,
        parent: &ProviderAuthScope,
        task: impl FnOnce(ProviderAuthScope) -> Work,
    ) -> Result<A, E>
    where
        A: Send + 'static,
        E: From<ProviderSetupError> + Send + 'static,
        Work: Future<Output = Result<A, E>> + Send + 'static,
    {
        let changing = || {
            self.inner.error(
                "session",
                "Provider sign-in is changing. Try again after it finishes.",
            )
        };
        // Held until the task can be interrupted, so whoever stops the sessions waits for it.
        let permit = self.inner.lock.lock().await;
        let child = {
            let mut state = lock(&self.inner.state);
            if state.operation != Operation::Idle {
                return Err(changing().into());
            }
            let child = ProviderAuthScope::make();
            let id = state.next_session;
            state.next_session += 1;
            state.sessions.push((id, child.clone()));
            let inner = Arc::clone(&self.inner);
            child.add_finalizer(async move {
                lock(&inner.state)
                    .sessions
                    .retain(|(session, _)| *session != id);
            });
            child
        };
        let session = child.clone();
        parent.add_finalizer(async move { session.close().await });
        let mut guard = CloseOnDrop(Some(child.clone()));
        let (fiber, result) = Fiber::fork(ProviderAuthScope::make(), task(child.clone()));
        child.add_finalizer(async move { fiber.interrupt().await });
        drop(permit);
        match result.await {
            Ok(Some(Ok(Ok(value)))) => {
                guard.0 = None;
                Ok(value)
            }
            failed => {
                child.close().await;
                match failed {
                    Ok(Some(Ok(Err(error)))) => Err(error),
                    Ok(Some(Err(panic))) => resume_unwind(panic),
                    _ => Err(changing().into()),
                }
            }
        }
    }

    pub async fn start(
        &self,
        owner: &str,
        options: ProviderAuthStartOptions,
    ) -> SetupResult<ProviderAuthState> {
        let inner = &self.inner;
        let _permit = inner.lock.lock().await;
        {
            let state = lock(&inner.state);
            if state.operation == Operation::Auth
                && state
                    .active
                    .as_ref()
                    .is_some_and(|flow| flow.owner == owner)
            {
                return Ok(inner.current());
            }
        }
        inner.begin(
            Operation::Auth,
            "start",
            "Provider setup is already in progress.",
        )?;
        let expires_at =
            now_ms().saturating_add(i64::try_from(inner.timeout_ms).unwrap_or(i64::MAX));
        let flow = Arc::new(Flow {
            id: uuid::Uuid::new_v4().to_string(),
            owner: owner.to_string(),
            expires_at,
            callbacks: Mutex::new(FlowCallbacks::default()),
            fiber: Mutex::new(None),
            response_fiber: Mutex::new(None),
        });
        let state = ProviderAuthState {
            methods: inner.known_methods(),
            phase: "starting".to_string(),
            flow_id: Some(flow.id.clone()),
            expires_at: Some(iso_from_epoch_ms(expires_at)),
            message: Some("Starting sign-in.".to_string()),
            ..inner.empty.clone()
        };
        lock(&inner.state).active = Some(Arc::clone(&flow));
        inner.set_snapshot(Some(owner.to_string()), state.clone());
        let scope = ProviderAuthScope::make();
        let work = Arc::clone(inner).run_flow(Arc::clone(&flow), scope.clone(), options);
        let (fiber, _) = Fiber::fork(scope, work);
        *lock(&flow.fiber) = Some(fiber);
        Ok(state)
    }

    pub async fn respond(
        &self,
        owner: &str,
        input: ProviderAuthRespondInput,
    ) -> SetupResult<ProviderAuthState> {
        let inner = &self.inner;
        let (flow, fiber, result) = {
            let _permit = inner.lock.lock().await;
            let flow = inner.require_flow(owner, &input.flow_id)?;
            let respond = lock(&flow.callbacks).respond.clone();
            let respond = inner
                .current()
                .interaction
                .filter(|interaction| {
                    interaction.id() == input.interaction_id && interaction.accepts(&input.response)
                })
                .and(respond)
                .ok_or_else(|| {
                    inner.error(
                        "respond",
                        "This sign-in interaction is no longer available.",
                    )
                })?;
            let mut response_fiber = lock(&flow.response_fiber);
            if response_fiber.is_some() {
                return Err(inner.error("respond", "A sign-in response is already in progress."));
            }
            let scope = ProviderAuthScope::make();
            let response = input.response;
            let (fiber, result) =
                Fiber::fork(scope.clone(), async move { respond(response, scope).await });
            *response_fiber = Some(Arc::clone(&fiber));
            drop(response_fiber);
            (flow, fiber, result)
        };
        let mut guard = InterruptOnDrop(Some((
            Arc::clone(inner),
            Arc::clone(&flow),
            Arc::clone(&fiber),
        )));
        let result = result.await;
        forget_response(inner, &flow, &fiber).await;
        guard.0 = None;
        match result {
            Ok(Some(Ok(result))) => result.map(|()| inner.current()),
            Ok(Some(Err(panic))) => resume_unwind(panic),
            _ => Err(inner.error(
                "respond",
                "This sign-in is no longer active in this client.",
            )),
        }
    }

    pub async fn complete(
        &self,
        owner: &str,
        flow_id: &str,
        callback_url: String,
    ) -> SetupResult<ProviderAuthState> {
        let inner = &self.inner;
        let _permit = inner.lock.lock().await;
        let flow = inner.require_flow(owner, flow_id)?;
        let state = inner.current();
        let accepts_callback = state.phase == "waiting"
            && matches!(
                state.interaction,
                Some(ProviderAuthInteraction::Browser {
                    accepts_callback: Some(true),
                    ..
                })
            );
        let complete = lock(&flow.callbacks)
            .complete
            .clone()
            .filter(|_| accepts_callback)
            .ok_or_else(|| {
                inner.error("complete", "This sign-in does not accept a redirect URL.")
            })?;
        complete(callback_url).await?;
        Ok(inner.current())
    }

    pub async fn cancel(&self, owner: &str, flow_id: &str) -> SetupResult<ProviderAuthState> {
        let inner = Arc::clone(&self.inner);
        let (owner, flow_id) = (owner.to_string(), flow_id.to_string());
        uninterruptible(async move {
            let flow = {
                let _permit = inner.lock.lock().await;
                let flow = inner.require_flow(&owner, &flow_id)?;
                let mut state = lock(&inner.state);
                inner.publish(&state, &flow, |state| {
                    state.phase = "cancelled".to_string();
                    state.interaction = None;
                    state.authorization_url = None;
                    state.expires_at = None;
                    state.message = Some("Sign-in cancelled.".to_string());
                });
                state.active = None;
                state.operation = Operation::Stopping;
                flow
            };
            flow.interrupt().await;
            lock(&inner.state).operation = Operation::Idle;
            inner.freed.notify_waiters();
            Ok(inner.current())
        })
        .await
    }

    pub async fn logout(&self, stop_sessions: SetupFuture) -> SetupResult<ProviderAuthState> {
        let inner = Arc::clone(&self.inner);
        uninterruptible(async move {
            let flow = {
                let _permit = inner.lock.lock().await;
                let mut state = lock(&inner.state);
                if !matches!(state.operation, Operation::Idle | Operation::Auth) {
                    return Err(inner.error("logout", "Provider setup is already stopping."));
                }
                state.operation = Operation::Stopping;
                state.active.take()
            };
            let result = exit(async {
                if let Some(flow) = flow {
                    flow.interrupt().await;
                }
                let stopped = exit(stop_sessions).await;
                inner.stop_owned_sessions().await;
                stopped.map_err(Failure::raise)?;
                let message = (inner.options.logout)().await?;
                if inner.options.refresh_methods_after_auth {
                    inner.refresh_methods().await;
                }
                Ok(message)
            })
            .await;
            let (phase, message) = match &result {
                Ok(message) => ("idle", message.as_deref().unwrap_or("Signed out.")),
                Err(_) => ("failed", "Could not sign out. Try again."),
            };
            let state = ProviderAuthState {
                methods: inner.known_methods(),
                phase: phase.to_string(),
                message: Some(message.to_string()),
                ..inner.empty.clone()
            };
            inner.settle(state, result).await.map(|(state, _)| state)
        })
        .await
    }

    /// The current state, then each later one. Other clients do not see the owner's sign-in.
    pub fn subscribe(&self, owner: &str) -> impl Stream<Item = ProviderAuthState> + Send + 'static {
        let receiver = self.inner.snapshot.subscribe();
        let start = (receiver, Arc::clone(&self.inner), owner.to_string(), true);
        futures::stream::unfold(start, |(mut receiver, inner, owner, first)| async move {
            if !first && receiver.changed().await.is_err() {
                return None;
            }
            let Snapshot {
                owner: current,
                mut state,
            } = receiver.borrow_and_update().clone();
            if current.is_some_and(|current| current != owner) {
                state.flow_id = None;
                state.authorization_url = None;
                state.interaction = None;
                state.expires_at = None;
                if lock(&inner.state).active.is_some() {
                    state.message = Some("Sign-in is in progress in another client.".to_string());
                }
            }
            Some((state, (receiver, inner, owner, false)))
        })
    }
}

impl Inner {
    /// Publishes how `adoptCredentials` or `logout` ended and frees the controller.
    async fn settle<T>(
        &self,
        state: ProviderAuthState,
        result: Result<T, Failure>,
    ) -> SetupResult<(ProviderAuthState, T)> {
        {
            let _permit = self.lock.lock().await;
            self.set_snapshot(None, state.clone());
            lock(&self.state).operation = Operation::Idle;
        }
        self.freed.notify_waiters();
        result.map(|value| (state, value)).map_err(Failure::raise)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use tokio::task::JoinHandle;

    use super::*;

    const INSTANCE_ID: &str = "auth-flow-test";
    /// Only bounds a hanging test.
    const HANG: Duration = Duration::from_secs(20);

    /// `Deferred<void>`.
    #[derive(Clone)]
    struct Gate(watch::Sender<bool>);

    impl Gate {
        fn new() -> Self {
            Self(watch::channel(false).0)
        }
        fn open(&self) {
            self.0.send_replace(true);
        }
        fn is_open(&self) -> bool {
            *self.0.borrow()
        }
        async fn wait(&self) {
            within(wait_true(self.0.subscribe())).await;
        }
    }

    async fn within<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(HANG, future)
            .await
            .expect("the test hangs")
    }

    #[test]
    fn debug_output_leaves_out_what_signs_in() {
        let secret = || "https://auth.test/?id_token_hint=secret".to_string();
        let interactions = [
            ProviderAuthInteraction::Browser {
                id: "flow".to_string(),
                url: secret(),
                requires_consent: false,
                accepts_callback: Some(true),
            },
            ProviderAuthInteraction::DeviceCode {
                id: "flow".to_string(),
                url: secret(),
                user_code: "secret-code".to_string(),
            },
            ProviderAuthInteraction::Terminal {
                id: "flow".to_string(),
                output: "secret output".to_string(),
                output_offset: None,
            },
        ];
        for interaction in interactions {
            let state = ProviderAuthState {
                instance_id: INSTANCE_ID.to_string(),
                phase: "waiting".to_string(),
                flow_id: Some("flow".to_string()),
                authorization_url: Some(secret()),
                expires_at: None,
                message: None,
                interaction: Some(interaction),
                credential_owner: "t3".to_string(),
                methods: None,
            };
            let shown = format!("{state:?}");
            assert!(!shown.contains("secret"), "{shown}");
            assert!(shown.contains("waiting") && shown.contains("<redacted>"));
        }
    }

    fn method() -> ProviderAuthMethod {
        ProviderAuthMethod {
            id: "browser".to_string(),
            account_email: None,
            can_remove: None,
            name: "Browser".to_string(),
            description: None,
            method_type: ProviderAuthMethodType::Agent,
        }
    }

    fn setup_error(operation: &str, detail: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: INSTANCE_ID.to_string(),
            operation: operation.to_string(),
            detail: detail.to_string(),
            cause: None,
        }
    }

    fn ready<T: Send + 'static>(result: SetupResult<T>) -> SetupFuture<T> {
        Box::pin(std::future::ready(result))
    }

    fn options<Work>(
        owner: &str,
        key: &str,
        authenticate: impl Fn(ProviderAuthFlowContext) -> Work + Send + Sync + 'static,
    ) -> ProviderAuthFlowOptions
    where
        Work: Future<Output = SetupResult> + Send + 'static,
    {
        ProviderAuthFlowOptions {
            instance_id: INSTANCE_ID.to_string(),
            credential_binding: CredentialBinding {
                owner: owner.to_string(),
                key: key.to_string(),
            },
            methods: Arc::new(|| ready(Ok(vec![method()]))),
            default_method_id: None,
            refresh_methods_after_auth: false,
            authenticate: Arc::new(move |_, context| Box::pin(authenticate(context))),
            logout: Arc::new(|| ready(Ok(None))),
            remove_method: None,
            timeout_ms: None,
        }
    }

    async fn first(
        controller: &Controller,
        owner: &str,
        matches: impl Fn(&ProviderAuthState) -> bool,
    ) -> ProviderAuthState {
        let mut states = std::pin::pin!(controller.subscribe(owner));
        within(async {
            loop {
                let state = states.next().await.expect("the state stream ended");
                if matches(&state) {
                    return state;
                }
            }
        })
        .await
    }

    async fn phase(controller: &Controller, phase: &str, owner: &str) -> ProviderAuthState {
        first(controller, owner, |state| state.phase == phase).await
    }

    async fn start(controller: &Controller, owner: &str) -> SetupResult<ProviderAuthState> {
        within(controller.start(owner, ProviderAuthStartOptions::default())).await
    }

    async fn access(controller: &Controller, scope: &ProviderAuthScope) -> SetupResult {
        within(controller.with_access(scope, |_| std::future::ready(Ok(())))).await
    }

    /// Admits a session and returns whether its scope was closed.
    async fn admit(controller: &Controller, scope: &ProviderAuthScope) -> Arc<AtomicBool> {
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        let admitted: SetupResult = within(controller.with_access(scope, |session| async move {
            session.add_finalizer(async move { flag.store(true, Ordering::SeqCst) });
            Ok(())
        }))
        .await;
        admitted.unwrap();
        closed
    }

    fn respond_input(
        flow_id: &str,
        interaction_id: &str,
        response: ProviderAuthResponse,
    ) -> ProviderAuthRespondInput {
        ProviderAuthRespondInput {
            instance_id: INSTANCE_ID.to_string(),
            flow_id: flow_id.to_string(),
            interaction_id: interaction_id.to_string(),
            response,
        }
    }

    fn accept() -> ProviderAuthResponse {
        ProviderAuthResponse::Browser {
            action: ProviderAuthBrowserAction::Accept,
        }
    }

    fn consent(id: &str) -> ProviderAuthInteraction {
        ProviderAuthInteraction::Browser {
            id: id.to_string(),
            url: "https://example.com/login".to_string(),
            requires_consent: true,
            accepts_callback: None,
        }
    }

    struct Harness {
        controller: Controller,
        started: Gate,
        verified: Gate,
        attempts: Arc<AtomicUsize>,
    }

    fn make_harness(scope: &ProviderAuthScope) -> Harness {
        let (approved, verified, started) = (Gate::new(), Gate::new(), Gate::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        let (verify, begin, count) = (verified.clone(), started.clone(), Arc::clone(&attempts));
        let controller = make(
            options("provider", "shared-agent", move |context| {
                let (approved, verified) = (approved.clone(), verify.clone());
                let (started, attempts) = (begin.clone(), Arc::clone(&count));
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    let approve = approved.clone();
                    context.set_interaction(
                        consent("consent"),
                        Some(Arc::new(move |response, _| {
                            if response == accept() {
                                approve.open();
                            }
                            ready(Ok(()))
                        })),
                        None,
                    );
                    started.open();
                    approved.wait().await;
                    context.verifying();
                    verified.wait().await;
                    Ok(())
                }
            }),
            scope,
        );
        Harness {
            controller,
            started,
            verified,
            attempts,
        }
    }

    #[tokio::test]
    async fn distinguishes_pending_method_discovery_from_an_agent_with_no_sign_in_methods() {
        let scope = ProviderAuthScope::make();
        let discovered = Gate::new();
        let discovery = discovered.clone();
        let controller = make(
            ProviderAuthFlowOptions {
                methods: Arc::new(move || {
                    let discovery = discovery.clone();
                    Box::pin(async move {
                        discovery.wait().await;
                        Ok(Vec::new())
                    })
                }),
                ..options("provider", "shared-agent", |_| std::future::ready(Ok(())))
            },
            &scope,
        );
        let pending = first(&controller, "owner", |_| true).await;
        assert_eq!(pending.methods, None);
        discovered.open();
        let ready = first(&controller, "owner", |state| state.methods.is_some()).await;
        assert_eq!(ready.methods, Some(Vec::new()));
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn requires_owner_consent_and_provider_verification_before_success() {
        let scope = ProviderAuthScope::make();
        let harness = make_harness(&scope);
        let controller = &harness.controller;
        let state = start(controller, "owner").await.unwrap();
        harness.started.wait().await;
        let flow_id = state.flow_id.unwrap();
        let other = phase(controller, "waiting", "other").await;
        assert_eq!(other.interaction, None);
        assert_eq!(other.flow_id, None);
        let response = respond_input(&flow_id, "consent", accept());
        within(controller.respond("other", response.clone()))
            .await
            .unwrap_err();
        within(controller.respond("owner", respond_input(&flow_id, "stale", accept())))
            .await
            .unwrap_err();
        start(controller, "owner").await.unwrap();
        assert_eq!(harness.attempts.load(Ordering::SeqCst), 1);
        within(controller.respond("owner", response)).await.unwrap();
        phase(controller, "verifying", "owner").await;
        harness.verified.open();
        phase(controller, "succeeded", "owner").await;
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn cancellation_rejects_late_consent_and_permits_another_login() {
        let scope = ProviderAuthScope::make();
        let harness = make_harness(&scope);
        let controller = &harness.controller;
        let flow_id = start(controller, "owner").await.unwrap().flow_id.unwrap();
        harness.started.wait().await;
        within(controller.cancel("owner", &flow_id)).await.unwrap();
        phase(controller, "cancelled", "owner").await;
        within(controller.respond("owner", respond_input(&flow_id, "consent", accept())))
            .await
            .unwrap_err();
        let next = start(controller, "other").await.unwrap();
        assert_ne!(next.flow_id, Some(flow_id));
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn closes_admitted_provider_processes_and_blocks_new_ones_while_login_is_pending() {
        let scope = ProviderAuthScope::make();
        let harness = make_harness(&scope);
        let closed = admit(&harness.controller, &scope).await;
        start(&harness.controller, "owner").await.unwrap();
        harness.started.wait().await;
        assert!(closed.load(Ordering::SeqCst));
        access(&harness.controller, &scope).await.unwrap_err();
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn shared_credential_invalidation_closes_admitted_processes_before_permitting_reuse() {
        let scope = ProviderAuthScope::make();
        let harness = make_harness(&scope);
        let closed = admit(&harness.controller, &scope).await;
        within(harness.controller.invalidate()).await;
        assert!(closed.load(Ordering::SeqCst));
        let reused: SetupResult<&str> = within(
            harness
                .controller
                .with_access(&scope, |_| std::future::ready(Ok("new process"))),
        )
        .await;
        assert_eq!(reused.unwrap(), "new process");
        within(scope.close()).await;
    }

    async fn keeps_responses_private(
        interaction: ProviderAuthInteraction,
        response: ProviderAuthResponse,
    ) {
        let scope = ProviderAuthScope::make();
        let received: watch::Sender<Option<ProviderAuthResponse>> = watch::channel(None).0;
        let (sender, asked) = (received.clone(), interaction.clone());
        let controller = make(
            options("t3", "binding", move |context| {
                let (sender, asked) = (sender.clone(), asked.clone());
                async move {
                    let mut answered = sender.subscribe();
                    context.set_interaction(
                        asked,
                        Some(Arc::new(move |response, _| {
                            sender.send_replace(Some(response));
                            ready(Ok(()))
                        })),
                        None,
                    );
                    answered.wait_for(Option::is_some).await.unwrap();
                    context.verifying();
                    std::future::pending().await
                }
            }),
            &scope,
        );
        let flow_id = start(&controller, "owner").await.unwrap().flow_id.unwrap();
        let pending = phase(&controller, "waiting", "owner").await;
        assert_eq!(pending.interaction.as_ref(), Some(&interaction));
        let hidden = first(&controller, "other", |_| true).await;
        assert_eq!(hidden.interaction, None);
        let input = respond_input(&flow_id, interaction.id(), response.clone());
        within(controller.respond("owner", input)).await.unwrap();
        assert!(*received.borrow() == Some(response));
        let verifying = phase(&controller, "verifying", "owner").await;
        assert_eq!(verifying.interaction, None);
        assert!(!verifying.message.unwrap().contains("private-token"));
        within(controller.cancel("owner", &flow_id)).await.unwrap();
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn keeps_terminal_responses_private_and_waits_for_adapter_verification() {
        keeps_responses_private(
            ProviderAuthInteraction::Terminal {
                id: "terminal".to_string(),
                output: "Log in".to_string(),
                output_offset: None,
            },
            ProviderAuthResponse::Terminal {
                data: "input".to_string(),
                binary: None,
                size: Some(ProviderAuthTerminalSize { cols: 80, rows: 24 }),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn keeps_credentials_responses_private_and_waits_for_adapter_verification() {
        keeps_responses_private(
            ProviderAuthInteraction::Credentials {
                id: "credentials".to_string(),
                fields: vec![ProviderAuthCredentialField {
                    name: "token".to_string(),
                    label: "Token".to_string(),
                    secret: true,
                }],
            },
            ProviderAuthResponse::Credentials {
                values: BTreeMap::from([("token".to_string(), "private-token".to_string())]),
            },
        )
        .await;
    }

    #[tokio::test]
    async fn shows_a_device_code_only_to_its_owner_without_treating_it_as_authenticated() {
        let scope = ProviderAuthScope::make();
        let controller = make(
            options("provider", "device", |context| async move {
                context.set_interaction(
                    ProviderAuthInteraction::DeviceCode {
                        id: "code".to_string(),
                        url: "https://example.com/device".to_string(),
                        user_code: "ABCD-EFGH".to_string(),
                    },
                    None,
                    None,
                );
                std::future::pending().await
            }),
            &scope,
        );
        let flow_id = start(&controller, "owner").await.unwrap().flow_id.unwrap();
        let waiting = phase(&controller, "waiting", "owner").await;
        assert!(matches!(
            waiting.interaction,
            Some(ProviderAuthInteraction::DeviceCode { .. })
        ));
        assert_eq!(
            waiting.authorization_url.as_deref(),
            Some("https://example.com/device")
        );
        let other = first(&controller, "other", |_| true).await;
        assert_eq!(other.interaction, None);
        assert_eq!(other.authorization_url, None);
        within(controller.cancel("owner", &flow_id)).await.unwrap();
        within(scope.close()).await;
    }

    async fn failure_text(authenticate: fn() -> SetupResult) -> Option<String> {
        let scope = ProviderAuthScope::make();
        let controller = make(
            options("t3", "failure", move |_| async move { authenticate() }),
            &scope,
        );
        start(&controller, "owner").await.unwrap();
        let failed = phase(&controller, "failed", "owner").await;
        within(scope.close()).await;
        failed.message
    }

    #[tokio::test]
    async fn publishes_the_text_of_a_setup_error() {
        let message = failure_text(|| {
            Err(setup_error(
                "authenticate",
                "This account cannot sign in. Choose another account.",
            ))
        })
        .await;
        assert_eq!(
            message.as_deref(),
            Some("This account cannot sign in. Choose another account.")
        );
    }

    #[tokio::test]
    async fn publishes_only_safe_text_for_an_unexpected_failure() {
        let message = failure_text(|| panic!("private-token in native diagnostics")).await;
        assert_eq!(message.as_deref(), Some("Sign-in failed. Start again."));
    }

    struct BlockingHarness {
        controller: Controller,
        input: ProviderAuthRespondInput,
        response: JoinHandle<SetupResult<ProviderAuthState>>,
        cleanup_started: Gate,
        cleanup_released: Gate,
        cleanup_finished: Gate,
        authentication_finished: Gate,
        responses: Arc<AtomicUsize>,
    }

    async fn make_blocking_response_harness(scope: &ProviderAuthScope) -> BlockingHarness {
        let entered = Gate::new();
        let (cleanup_started, cleanup_released) = (Gate::new(), Gate::new());
        let (cleanup_finished, authentication_finished) = (Gate::new(), Gate::new());
        let responses = Arc::new(AtomicUsize::new(0));
        let respond: ProviderAuthRespondFn = {
            let (entered, responses) = (entered.clone(), Arc::clone(&responses));
            let (started, released) = (cleanup_started.clone(), cleanup_released.clone());
            let finished = cleanup_finished.clone();
            Arc::new(move |_, scope| {
                let (entered, responses) = (entered.clone(), Arc::clone(&responses));
                let (started, released) = (started.clone(), released.clone());
                let finished = finished.clone();
                Box::pin(async move {
                    scope.add_finalizer(async move {
                        started.open();
                        released.wait().await;
                        finished.open();
                    });
                    responses.fetch_add(1, Ordering::SeqCst);
                    entered.open();
                    std::future::pending().await
                })
            })
        };
        let authenticated = authentication_finished.clone();
        let controller = make(
            options("t3", "blocked-response", move |context| {
                let (respond, authenticated) = (Arc::clone(&respond), authenticated.clone());
                async move {
                    context.set_interaction(consent("blocked"), Some(respond), None);
                    authenticated.wait().await;
                    Ok(())
                }
            }),
            scope,
        );
        let flow_id = start(&controller, "owner").await.unwrap().flow_id.unwrap();
        phase(&controller, "waiting", "owner").await;
        let input = respond_input(&flow_id, "blocked", accept());
        let (responder, asked) = (controller.clone(), input.clone());
        let response = tokio::spawn(async move { responder.respond("owner", asked).await });
        entered.wait().await;
        BlockingHarness {
            controller,
            input,
            response,
            cleanup_started,
            cleanup_released,
            cleanup_finished,
            authentication_finished,
            responses,
        }
    }

    async fn stops_a_blocked_response(cancel: bool) {
        let scope = ProviderAuthScope::make();
        let harness = make_blocking_response_harness(&scope).await;
        let controller = &harness.controller;
        let duplicate = within(controller.respond("owner", harness.input.clone()))
            .await
            .unwrap_err();
        assert!(duplicate.detail.contains("already in progress"));
        assert_eq!(harness.responses.load(Ordering::SeqCst), 1);
        let (stopper, flow_id) = (controller.clone(), harness.input.flow_id.clone());
        let stopping = tokio::spawn(async move {
            if cancel {
                stopper.cancel("owner", &flow_id).await
            } else {
                stopper.logout(ready(Ok(()))).await
            }
        });
        harness.cleanup_started.wait().await;
        assert!(controller.is_changing_credentials());
        assert!(!stopping.is_finished());
        let premature = start(controller, "other").await.unwrap_err();
        assert!(premature.detail.contains("in progress"));
        harness.cleanup_released.open();
        within(stopping).await.unwrap().unwrap();
        assert!(harness.cleanup_finished.is_open());
        within(harness.response).await.unwrap().unwrap_err();
        assert!(!controller.is_changing_credentials());
        let next = start(controller, "other").await.unwrap();
        assert_ne!(next.flow_id, Some(harness.input.flow_id));
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn cancel_interrupts_and_awaits_a_blocked_adapter_response_before_admitting_another_sign_in()
     {
        stops_a_blocked_response(true).await;
    }

    #[tokio::test]
    async fn logout_interrupts_and_awaits_a_blocked_adapter_response_before_admitting_another_sign_in()
     {
        stops_a_blocked_response(false).await;
    }

    #[tokio::test]
    async fn successful_authentication_drains_a_still_running_response_before_admitting_provider_access()
     {
        let scope = ProviderAuthScope::make();
        let harness = make_blocking_response_harness(&scope).await;
        harness.authentication_finished.open();
        harness.cleanup_started.wait().await;
        let denied = access(&harness.controller, &scope).await.unwrap_err();
        assert!(denied.detail.contains("changing"));
        harness.cleanup_released.open();
        phase(&harness.controller, "succeeded", "owner").await;
        assert!(harness.cleanup_finished.is_open());
        within(harness.response).await.unwrap().unwrap_err();
        access(&harness.controller, &scope).await.unwrap();
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn closing_the_controller_scope_interrupts_and_drains_its_adapter_response() {
        let scope = ProviderAuthScope::make();
        let harness = make_blocking_response_harness(&scope).await;
        let closer = scope.clone();
        let closing = tokio::spawn(async move { closer.close().await });
        harness.cleanup_started.wait().await;
        assert!(!closing.is_finished());
        harness.cleanup_released.open();
        within(closing).await.unwrap();
        assert!(harness.cleanup_finished.is_open());
        within(harness.response).await.unwrap().unwrap_err();
    }

    #[tokio::test]
    async fn a_failed_method_refresh_keeps_the_last_discovered_methods() {
        let scope = ProviderAuthScope::make();
        let fail = Arc::new(AtomicBool::new(false));
        let removed = Arc::new(AtomicBool::new(false));
        let (failing, gone, remove) = (
            Arc::clone(&fail),
            Arc::clone(&removed),
            Arc::clone(&removed),
        );
        let controller = make(
            ProviderAuthFlowOptions {
                methods: Arc::new(move || {
                    ready(if failing.load(Ordering::SeqCst) {
                        Err(setup_error("status", "interrupted"))
                    } else if gone.load(Ordering::SeqCst) {
                        Ok(Vec::new())
                    } else {
                        Ok(vec![method()])
                    })
                }),
                remove_method: Some(Arc::new(move |_| {
                    remove.store(true, Ordering::SeqCst);
                    ready(Ok(()))
                })),
                ..options("provider", "shared-agent", |_| std::future::ready(Ok(())))
            },
            &scope,
        );
        controller.refresh_methods().await;
        fail.store(true, Ordering::SeqCst);
        controller.refresh_methods().await;
        let state = first(&controller, "owner", |_| true).await;
        assert_eq!(state.methods, Some(vec![method()]));
        assert_eq!(state.message.as_deref(), Some("interrupted"));
        let error = within(controller.remove_method("browser"))
            .await
            .unwrap()
            .unwrap_err();
        assert!(removed.load(Ordering::SeqCst));
        assert_eq!(error.detail, "interrupted");
        fail.store(false, Ordering::SeqCst);
        controller.refresh_methods().await;
        let refreshed = first(&controller, "owner", |_| true).await;
        assert_eq!(refreshed.methods, Some(Vec::new()));
        within(scope.close()).await;
    }

    #[tokio::test]
    async fn rebuilding_a_controller_leaves_sessions_it_admitted_to_their_owners() {
        let (scope, session_owner) = (ProviderAuthScope::make(), ProviderAuthScope::make());
        let harness = make_harness(&scope);
        let closed = admit(&harness.controller, &session_owner).await;
        within(scope.close()).await;
        assert!(!closed.load(Ordering::SeqCst));
        within(session_owner.close()).await;
        assert!(closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn profile_import_stops_owned_sessions_and_gates_access_until_credentials_are_saved() {
        let scope = ProviderAuthScope::make();
        let controller = make(
            options("t3", "handoff-binding", |_| std::future::ready(Ok(()))),
            &scope,
        );
        let closed = admit(&controller, &scope).await;
        let (writing, release) = (Gate::new(), Gate::new());
        let (begin, finish) = (writing.clone(), release.clone());
        let importer = controller.clone();
        let imported = tokio::spawn(async move {
            importer
                .adopt_credentials(
                    Box::pin(async move {
                        begin.open();
                        finish.wait().await;
                        Ok(())
                    }),
                    Box::pin(async move {
                        assert!(closed.load(Ordering::SeqCst));
                        Ok(())
                    }),
                )
                .await
        });
        writing.wait().await;
        access(&controller, &scope).await.unwrap_err();
        release.open();
        let state = within(imported).await.unwrap().unwrap();
        assert_eq!(state.phase, "succeeded");
        access(&controller, &scope).await.unwrap();
        within(scope.close()).await;
    }
}
