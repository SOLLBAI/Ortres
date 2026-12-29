#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityAuth.ts` lines 1–491 (part 1): the sign-in flow, its
//! hints and deadlines, and the processes a flow must stop. `pending` holds the controller's other
//! methods and the scope finalizer.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use reqwest::Url;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, Notify, oneshot, watch};
use tokio::task::AbortHandle;

use crate::antigravity_auth_support::rule_copies_json::{
    AntigravityAuthorizationKind, OnAuthorizationUrlFn, parse_antigravity_authorization_url,
};
use crate::antigravity_auth_support::{
    AcpErrorSurface, AcpTransportError, AntigravityAuthorizationUrl,
};
use crate::antigravity_callback::ProviderSetupError;

pub mod pending;

const AUTH_TIMEOUT_MS: u64 = 300_000;
/// Once initialized, a healthy agent shows the Google link within seconds; its bundled Python has no
/// IPv4 fallback, so broken IPv6 stalls each Google request. Startup is timed separately: the
/// one-file runtime unpacks on every launch (about a minute on Windows) before it answers
/// initialize.
const NO_RESPONSE_HINT_MS: u64 = 30_000;
const STARTUP_HINT_MS: u64 = 90_000;
const NOT_STARTED_MESSAGE: &str = "Antigravity has not started after 90 seconds. Its runtime may be stuck starting on this machine.";
const NOT_RESPONDING_MESSAGE: &str =
    "Antigravity did not respond. Its runtime may not run on this machine.";
const NO_RESPONSE_MESSAGE: &str = "Antigravity has not reached Google after 30 seconds. Check this machine's network connection. Broken IPv6 is a common cause.";
const UNREACHABLE_MESSAGE: &str = "Antigravity could not reach Google. Check this machine's network connection, then start sign-in again.";
pub const FORWARDING_FAILED_MESSAGE: &str =
    "Could not deliver the sign-in response. Start sign-in again.";
pub const LOGIN_CODE_FIELD: &str = "code";
const EXPIRED_MESSAGE: &str = "Google sign-in expired. Start sign-in again.";

/// `ProviderAuthState["phase"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderAuthPhase {
    Idle,
    Starting,
    Waiting,
    Verifying,
    Succeeded,
    Failed,
    Cancelled,
}

/// The `ProviderAuthState` fields this provider sets. `interaction` is left out while `None` and is
/// JSON `null` for `Some(Value::Null)`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAuthState {
    pub instance_id: String,
    pub phase: ProviderAuthPhase,
    pub flow_id: Option<String>,
    pub authorization_url: Option<String>,
    pub expires_at: Option<String>,
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_owner: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interaction: Option<Value>,
}

/// What a sign-in can fail with: `AcpError | ProviderSetupError`, with the fields the messages
/// read.
#[derive(Debug, Clone, PartialEq)]
pub enum AntigravityAuthFailure {
    Setup(ProviderSetupError),
    AcpRequest {
        code: i64,
        error_message: String,
        method: Option<String>,
    },
    AcpProcessExited {
        code: Option<i64>,
        signal: Option<String>,
    },
    /// Any other `AcpError`; its details never reach the client.
    Other,
}

impl AntigravityAuthFailure {
    /// Reads an encoded `AcpError`.
    pub fn from_acp_error(error: &Value) -> Self {
        let text = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_owned);
        let code = error.get("code").and_then(Value::as_i64);
        match error.get("_tag").and_then(Value::as_str) {
            Some("AcpRequestError") => Self::AcpRequest {
                code: code.unwrap_or_default(),
                error_message: text("errorMessage").unwrap_or_default(),
                method: text("method"),
            },
            Some("AcpProcessExitedError") => Self::AcpProcessExited {
                code,
                signal: text("signal"),
            },
            _ => Self::Other,
        }
    }
}

impl From<ProviderSetupError> for AntigravityAuthFailure {
    fn from(error: ProviderSetupError) -> Self {
        Self::Setup(error)
    }
}

impl From<AcpErrorSurface> for AntigravityAuthFailure {
    fn from(error: AcpErrorSurface) -> Self {
        match error {
            AcpErrorSurface::Request(error) => Self::AcpRequest {
                code: error.code,
                error_message: error.error_message,
                method: None,
            },
            AcpErrorSurface::Transport(_) => Self::Other,
            AcpErrorSurface::Other(error) => Self::from_acp_error(&error),
        }
    }
}

/// `AuthSnapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthSnapshot {
    pub owner_session_id: Option<String>,
    pub state: ProviderAuthState,
    pub code_login: bool,
}

/// A running task that finishes its own cleanup when interrupted. Dropping it leaves the task
/// running.
#[derive(Debug)]
pub struct AuthFiber {
    interrupt: Option<oneshot::Sender<()>>,
    done: watch::Receiver<()>,
}

impl AuthFiber {
    /// `run` must stop once its argument resolves.
    pub fn fork<Run>(run: impl FnOnce(BoxFuture<'static, ()>) -> Run) -> Self
    where
        Run: Future<Output = ()> + Send + 'static,
    {
        let (interrupt, interrupted) = oneshot::channel();
        let (running, done) = watch::channel(());
        let task = run(Box::pin(async move {
            if interrupted.await.is_err() {
                std::future::pending::<()>().await;
            }
        }));
        tokio::spawn(async move {
            let _running = running;
            task.await;
        });
        Self {
            interrupt: Some(interrupt),
            done,
        }
    }

    /// `Fiber.interrupt`: returns once the task ended.
    pub async fn interrupt(&mut self) {
        if let Some(interrupt) = self.interrupt.take() {
            let _ = interrupt.send(());
        }
        while self.done.changed().await.is_ok() {}
    }
}

/// Writes the pasted code to the login process.
pub type SubmitCodeFn = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// `AuthFlow`.
pub struct AuthFlow {
    pub id: String,
    pub owner_session_id: String,
    pub expires_at_millis: i64,
    pub state: ProviderAuthState,
    pub pending: Option<AntigravityAuthorizationUrl>,
    pub initialized: bool,
    pub callback_sent: bool,
    pub code_login: bool,
    pub submit_code: Option<SubmitCodeFn>,
    pub fiber: Option<AuthFiber>,
    pub forwarding: Option<AuthFiber>,
}

/// Stops the process a session owns. A sign-in may call it more than once.
pub type StopProcessFn = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

struct ProcessStartup {
    abort: AbortHandle,
    done: watch::Receiver<()>,
}

/// `OwnedProcess`.
struct OwnedProcess {
    stop: StopProcessFn,
    startup: StdMutex<Option<ProcessStartup>>,
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type OwnedProcesses = Arc<StdMutex<Vec<Arc<OwnedProcess>>>>;

struct Registration {
    processes: OwnedProcesses,
    owned: Arc<OwnedProcess>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        lock(&self.processes).retain(|owned| !Arc::ptr_eq(owned, &self.owned));
    }
}

/// The scope `withProcess` ran in: keep it while the process lives, so sign-in and sign-out stop it.
#[must_use = "dropping the lease hides the process from sign-in and sign-out"]
pub struct ProcessLease(#[allow(dead_code)] Arc<Registration>);

/// Why `withProcess` did not return its task's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WithProcessError<E> {
    Setup(ProviderSetupError),
    Task(E),
    /// Sign-in or sign-out stopped the task while it started.
    Interrupted,
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `AntigravityCodeLogin`: `agy acp --login` prints a Google link and reads the code the
/// Antigravity page shows.
pub struct AntigravityCodeLogin {
    pub submit: SubmitCodeFn,
    /// Succeeds once the runtime has stored the sign-in.
    pub completed: BoxFuture<'static, Result<(), ProviderSetupError>>,
    /// Closes the scope the login ran in.
    pub close: BoxFuture<'static, ()>,
}

/// `AcpSessionRuntimeStartResult`; the ACP responses stay decoded JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpSessionRuntimeStartResult {
    pub session_id: String,
    pub initialize_result: Value,
    pub session_setup_result: Value,
}

/// `AntigravityAuthRuntime`.
pub trait AntigravityAuthRuntime: Send + Sync + 'static {
    /// Memoized: `start` reuses the handshake.
    fn initialize(&self) -> BoxFuture<'_, Result<Value, AntigravityAuthFailure>>;
    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AntigravityAuthFailure>>;
    fn request<'a>(
        &'a self,
        method: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, AntigravityAuthFailure>>;
    /// Closes the scope the runtime was made in, which ends its process.
    fn close(&self) -> BoxFuture<'_, ()>;
}

/// Time as the flow sees it. `sleep` counts from the call, not from the first poll.
#[derive(Clone)]
pub struct AntigravityAuthClock {
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl AntigravityAuthClock {
    pub fn system() -> Self {
        Self {
            now_ms: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
            sleep: Arc::new(|duration| {
                let deadline = tokio::time::Instant::now() + duration;
                Box::pin(tokio::time::sleep_until(deadline))
            }),
        }
    }
}

type CodeLoginResult = Result<Option<AntigravityCodeLogin>, AntigravityAuthFailure>;

/// `AntigravityAuthOptions`. A future that is dropped before it answers must clean up after itself.
#[allow(clippy::type_complexity)]
pub struct AntigravityAuthOptions<Runtime> {
    pub instance_id: String,
    pub make_runtime: Arc<
        dyn Fn(
                Option<OnAuthorizationUrlFn>,
            ) -> BoxFuture<'static, Result<Arc<Runtime>, AntigravityAuthFailure>>
            + Send
            + Sync,
    >,
    pub on_authenticated: Arc<
        dyn Fn(AcpSessionRuntimeStartResult, Arc<Runtime>) -> BoxFuture<'static, ()> + Send + Sync,
    >,
    pub on_signed_out: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    /// `None` is `forwardAntigravityCallback`.
    pub forward_callback: Option<
        Arc<dyn Fn(Url) -> BoxFuture<'static, Result<(), ProviderSetupError>> + Send + Sync>,
    >,
    pub uses_browser: bool,
    /// Answers `None` when the runtime signs in through ACP `authenticate` and T3's browser helper.
    pub code_login: Option<
        Arc<dyn Fn(OnAuthorizationUrlFn) -> BoxFuture<'static, CodeLoginResult> + Send + Sync>,
    >,
    pub clock: AntigravityAuthClock,
}

/// `visibleSnapshot`.
pub fn visible_snapshot(snapshot: &AuthSnapshot, owner_session_id: &str) -> ProviderAuthState {
    let mut state = snapshot.state.clone();
    if snapshot
        .owner_session_id
        .as_deref()
        .is_none_or(|owner| owner == owner_session_id)
    {
        return state;
    }
    state.flow_id = None;
    state.authorization_url = None;
    state.interaction = Some(Value::Null);
    state.expires_at = None;
    if matches!(
        state.phase,
        ProviderAuthPhase::Starting | ProviderAuthPhase::Waiting | ProviderAuthPhase::Verifying
    ) {
        state.message = Some("Sign-in is in progress in another client.".to_owned());
    }
    state
}

/// `safeAuthFailure`: what the client may read about a failure.
fn safe_auth_failure(error: &AntigravityAuthFailure, uses_browser: bool) -> String {
    match error {
        AntigravityAuthFailure::Setup(error) => return error.detail.clone(),
        AntigravityAuthFailure::AcpProcessExited { code, signal } => {
            let reason = match (signal, code) {
                (Some(signal), _) => format!(" after signal {signal}"),
                (None, Some(code)) => format!(" with code {code}"),
                (None, None) => String::new(),
            };
            return format!("Antigravity exited unexpectedly{reason}. Start sign-in again.");
        }
        AntigravityAuthFailure::AcpRequest {
            code,
            error_message,
            method,
        } => {
            let lower = error_message.to_lowercase();
            let known = if error_message.contains("SUBSCRIPTION_REQUIRED") {
                Some("Google requires an eligible Antigravity subscription for this account.")
            } else if ["access_denied", "denied access", "cancelled"]
                .iter()
                .any(|text| lower.contains(text))
            {
                Some("Google sign-in was not approved. Start sign-in again.")
            } else if method.as_deref() == Some("session/new") && *code == -32603 {
                Some(
                    "Antigravity authenticated, but could not initialize a session or load models.",
                )
            } else if !uses_browser && *code == -32602 {
                Some(
                    "Antigravity rejected the configured credentials. Check the provider settings.",
                )
            } else {
                None
            };
            if let Some(known) = known {
                return known.to_owned();
            }
        }
        AntigravityAuthFailure::Other => {}
    }
    if uses_browser {
        "Google sign-in failed. Start sign-in again.".to_owned()
    } else {
        "Antigravity could not authenticate with the configured credentials.".to_owned()
    }
}

/// `operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthOperation {
    Idle,
    Auth,
    Logout,
    Cancel,
    Closed,
}

/// What `lock` guards.
pub struct AuthControl {
    pub active_flow: Option<AuthFlow>,
    pub operation: AuthOperation,
    /// The running sign-out, which closing interrupts.
    pub logout: Option<AuthFiber>,
}

impl AuthControl {
    fn flow(&mut self, flow_id: &str) -> Option<&mut AuthFlow> {
        self.active_flow.as_mut().filter(|flow| flow.id == flow_id)
    }

    fn take_flow(&mut self, flow_id: &str) -> Option<AuthFlow> {
        self.active_flow.take_if(|flow| flow.id == flow_id)
    }
}

enum SignInFailure {
    TimedOut,
    Failed(AntigravityAuthFailure),
}

/// What a sign-in still has to close, whether it finished, failed, expired or was interrupted.
struct SignInScope<Runtime> {
    owned_processes_stopped: bool,
    login: Option<BoxFuture<'static, ()>>,
    runtime: Option<Arc<Runtime>>,
}

struct Inner<Runtime> {
    options: AntigravityAuthOptions<Runtime>,
    lock: Mutex<AuthControl>,
    snapshot: watch::Sender<AuthSnapshot>,
    closed: watch::Sender<bool>,
    processes: OwnedProcesses,
    /// Told whenever a sign-in or sign-out is over, its processes included.
    freed: Notify,
}

/// `AntigravityAuth`, made by `makeAntigravityAuth`.
pub struct AntigravityAuth<Runtime>(Arc<Inner<Runtime>>);

impl<Runtime> Clone for AntigravityAuth<Runtime> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<Runtime> fmt::Debug for AntigravityAuth<Runtime> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AntigravityAuth")
            .field("instance_id", &self.0.options.instance_id)
            .finish_non_exhaustive()
    }
}

/// `makeAntigravityAuth`.
pub fn make_antigravity_auth<Runtime: AntigravityAuthRuntime>(
    options: AntigravityAuthOptions<Runtime>,
) -> AntigravityAuth<Runtime> {
    let snapshot = AuthSnapshot {
        owner_session_id: None,
        state: empty_state(&options.instance_id),
        code_login: false,
    };
    AntigravityAuth(Arc::new(Inner {
        options,
        lock: Mutex::new(AuthControl {
            active_flow: None,
            operation: AuthOperation::Idle,
            logout: None,
        }),
        snapshot: watch::Sender::new(snapshot),
        closed: watch::Sender::new(false),
        processes: OwnedProcesses::default(),
        freed: Notify::new(),
    }))
}

/// `emptyState`.
fn empty_state(instance_id: &str) -> ProviderAuthState {
    ProviderAuthState {
        instance_id: instance_id.to_owned(),
        phase: ProviderAuthPhase::Idle,
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        credential_owner: None,
        interaction: None,
    }
}

fn format_iso(epoch_millis: i64) -> Option<String> {
    let timestamp = jiff::Timestamp::from_millisecond(epoch_millis).ok()?;
    Some(timestamp.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string())
}

fn uuid_v4() -> Option<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(
        uuid::Builder::from_random_bytes(bytes)
            .into_uuid()
            .to_string(),
    )
}

impl<Runtime: AntigravityAuthRuntime> AntigravityAuth<Runtime> {
    fn setup_error(&self, name: &str, detail: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: self.0.options.instance_id.clone(),
            operation: name.to_owned(),
            detail: detail.to_owned(),
        }
    }

    /// `currentState`.
    pub fn current_state(&self, owner_session_id: &str) -> ProviderAuthState {
        visible_snapshot(&self.0.snapshot.borrow(), owner_session_id)
    }

    fn publish_flow(&self, flow: &mut AuthFlow, change: impl FnOnce(&mut ProviderAuthState)) {
        change(&mut flow.state);
        self.0.snapshot.send_replace(AuthSnapshot {
            owner_session_id: Some(flow.owner_session_id.clone()),
            state: flow.state.clone(),
            code_login: flow.code_login,
        });
    }

    /// `stopOwnedProcesses`.
    async fn stop_owned_processes(&self) {
        let processes = lock(&self.0.processes).clone();
        join_all(processes.into_iter().map(|owned| async move {
            let startup = lock(&owned.startup)
                .as_ref()
                .map(|startup| (startup.abort.clone(), startup.done.clone()));
            if let Some((abort, mut done)) = startup {
                abort.abort();
                while done.changed().await.is_ok() {}
            }
            (owned.stop)().await;
        }))
        .await;
    }

    /// Whether no sign-in or sign-out runs.
    pub async fn is_idle(&self) -> bool {
        let operation = self.0.lock.lock().await.operation;
        matches!(operation, AuthOperation::Idle | AuthOperation::Closed)
    }

    /// Waits for `is_idle`.
    pub async fn until_idle(&self) {
        loop {
            let mut freed = std::pin::pin!(self.0.freed.notified());
            // Before the look, so an end between the two is not missed.
            freed.as_mut().enable();
            if self.is_idle().await {
                return;
            }
            freed.await;
        }
    }

    /// `withProcess`. Dropping the future interrupts `task`.
    pub async fn with_process<A, E, Task>(
        &self,
        stop: StopProcessFn,
        task: Task,
    ) -> Result<(A, ProcessLease), WithProcessError<E>>
    where
        A: Send + 'static,
        E: Send + 'static,
        Task: Future<Output = Result<A, E>> + Send + 'static,
    {
        let (child, _interrupt, registration) = {
            let control = self.0.lock.lock().await;
            if control.operation != AuthOperation::Idle {
                return Err(WithProcessError::Setup(self.setup_error(
                    "startProcess",
                    "Antigravity sign-in or sign-out is in progress. Try again after it finishes.",
                )));
            }
            let owned = Arc::new(OwnedProcess {
                stop,
                startup: StdMutex::new(None),
            });
            lock(&self.0.processes).push(Arc::clone(&owned));
            let registration = Arc::new(Registration {
                processes: Arc::clone(&self.0.processes),
                owned,
            });
            let (running, done) = watch::channel(());
            let child = tokio::spawn({
                // The process stays registered until an interrupted start has unwound.
                let registration = Arc::clone(&registration);
                async move {
                    let _registration = registration;
                    let _running = running;
                    task.await
                }
            });
            let abort = child.abort_handle();
            *lock(&registration.owned.startup) = Some(ProcessStartup {
                abort: abort.clone(),
                done,
            });
            (child, AbortOnDrop(abort), registration)
        };
        let result = child.await;
        *lock(&registration.owned.startup) = None;
        match result {
            Ok(Ok(value)) => Ok((value, ProcessLease(registration))),
            Ok(Err(error)) => Err(WithProcessError::Task(error)),
            Err(_) => Err(WithProcessError::Interrupted),
        }
    }

    /// `finishFlow`.
    async fn finish_flow(&self, flow_id: &str, result: Result<(), SignInFailure>) {
        let uses_browser = self.0.options.uses_browser;
        let mut control = self.0.lock.lock().await;
        let Some(mut flow) = control.take_flow(flow_id) else {
            return;
        };
        control.operation = AuthOperation::Idle;
        self.0.freed.notify_waiters();
        flow.pending = None;
        let (phase, message) = match result {
            Ok(()) if uses_browser => (
                ProviderAuthPhase::Succeeded,
                "Signed in with Google.".to_owned(),
            ),
            Ok(()) => (
                ProviderAuthPhase::Succeeded,
                "Connected to Antigravity.".to_owned(),
            ),
            Err(SignInFailure::TimedOut) => {
                let message = if flow.state.phase != ProviderAuthPhase::Starting {
                    EXPIRED_MESSAGE
                } else if flow.initialized {
                    UNREACHABLE_MESSAGE
                } else {
                    NOT_RESPONDING_MESSAGE
                };
                (ProviderAuthPhase::Failed, message.to_owned())
            }
            Err(SignInFailure::Failed(error)) => (
                ProviderAuthPhase::Failed,
                safe_auth_failure(&error, uses_browser),
            ),
        };
        self.publish_flow(&mut flow, |state| {
            state.phase = phase;
            state.authorization_url = None;
            state.expires_at = None;
            state.message = Some(message);
        });
    }

    /// `receiveAuthorizationUrl`.
    async fn receive_authorization_url(
        &self,
        flow_id: &str,
        url: &str,
        redirect: AntigravityAuthorizationKind,
    ) -> Result<(), AcpErrorSurface> {
        let transport_error =
            |detail: String| AcpErrorSurface::Transport(AcpTransportError { detail });
        let authorization = parse_antigravity_authorization_url(url, redirect)
            .map_err(|error| transport_error(error.detail))?;
        let mut control = self.0.lock.lock().await;
        if control.operation != AuthOperation::Auth {
            return Ok(());
        }
        let Some(flow) = control.flow(flow_id) else {
            return Ok(());
        };
        if let Some(pending) = &flow.pending {
            if pending.authorization_url == authorization.authorization_url {
                return Ok(());
            }
            return Err(transport_error(
                "Antigravity started more than one Google sign-in request.".to_owned(),
            ));
        }
        let authorization_url = authorization.authorization_url.clone();
        flow.pending = Some(authorization);
        flow.code_login = redirect == AntigravityAuthorizationKind::Code;
        let message = if flow.code_login {
            "Open the Google sign-in link, then paste the code from the Antigravity page here."
        } else {
            "Open the Google sign-in link. If you are remote, paste the redirect URL here."
        };
        self.publish_flow(flow, |state| {
            state.phase = ProviderAuthPhase::Waiting;
            state.authorization_url = Some(authorization_url);
            state.message = Some(message.to_owned());
        });
        Ok(())
    }

    fn on_authorization_url(
        &self,
        flow_id: &str,
        redirect: AntigravityAuthorizationKind,
    ) -> OnAuthorizationUrlFn {
        let auth = self.clone();
        let flow_id = flow_id.to_owned();
        Arc::new(move |url| {
            let auth = auth.clone();
            let flow_id = flow_id.clone();
            Box::pin(async move {
                auth.receive_authorization_url(&flow_id, &url, redirect)
                    .await
            })
        })
    }

    /// `publishStartingHint`, for as long as `step` runs.
    async fn with_starting_hint<T>(
        &self,
        flow_id: &str,
        delay_ms: u64,
        message: &str,
        step: impl Future<Output = T>,
    ) -> T {
        let delay = (self.0.options.clock.sleep)(Duration::from_millis(delay_ms));
        let hint = async {
            delay.await;
            let mut control = self.0.lock.lock().await;
            if let Some(flow) = control.flow(flow_id)
                && flow.state.phase == ProviderAuthPhase::Starting
            {
                self.publish_flow(flow, |state| state.message = Some(message.to_owned()));
            }
        };
        tokio::pin!(step, hint);
        let mut hinted = false;
        loop {
            tokio::select! {
                biased;
                result = &mut step => return result,
                () = &mut hint, if !hinted => hinted = true,
            }
        }
    }

    async fn sign_in(
        &self,
        flow_id: &str,
        stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>,
        scope: &mut SignInScope<Runtime>,
    ) -> Result<(), AntigravityAuthFailure> {
        let stopped = stop_sessions.await;
        self.stop_owned_processes().await;
        scope.owned_processes_stopped = true;
        stopped?;

        let options = &self.0.options;
        let login = match &options.code_login {
            Some(code_login) => {
                code_login(self.on_authorization_url(flow_id, AntigravityAuthorizationKind::Code))
                    .await?
            }
            None => None,
        };
        let signed_in = login.is_some();
        if let Some(login) = login {
            scope.login = Some(login.close);
            if let Some(flow) = self.0.lock.lock().await.flow(flow_id) {
                flow.submit_code = Some(login.submit);
            }
            login.completed.await?;
            scope.close_login().await;
        }

        let on_authorization_url = (!signed_in)
            .then(|| self.on_authorization_url(flow_id, AntigravityAuthorizationKind::Loopback));
        let runtime = (options.make_runtime)(on_authorization_url).await?;
        scope.runtime = Some(Arc::clone(&runtime));
        self.with_starting_hint(
            flow_id,
            STARTUP_HINT_MS,
            NOT_STARTED_MESSAGE,
            runtime.initialize(),
        )
        .await?;
        if let Some(flow) = self.0.lock.lock().await.flow(flow_id) {
            flow.initialized = true;
        }
        let started = self
            .with_starting_hint(
                flow_id,
                NO_RESPONSE_HINT_MS,
                NO_RESPONSE_MESSAGE,
                runtime.start(),
            )
            .await?;
        if let Some(flow) = self.0.lock.lock().await.flow(flow_id) {
            flow.pending = None;
            self.publish_flow(flow, |state| {
                state.phase = ProviderAuthPhase::Verifying;
                state.authorization_url = None;
                state.message = Some("Checking Antigravity access and models.".to_owned());
            });
        }
        (options.on_authenticated)(started, runtime).await;
        Ok(())
    }

    /// `runSignIn`.
    async fn run_sign_in(
        self,
        flow_id: String,
        stop_sessions: BoxFuture<'static, Result<(), ProviderSetupError>>,
        interrupted: BoxFuture<'static, ()>,
    ) {
        let expired = (self.0.options.clock.sleep)(Duration::from_millis(AUTH_TIMEOUT_MS));
        let mut scope = SignInScope {
            owned_processes_stopped: false,
            login: None,
            runtime: None,
        };
        let result = tokio::select! {
            biased;
            () = interrupted => None,
            result = self.sign_in(&flow_id, stop_sessions, &mut scope) => {
                Some(result.map_err(SignInFailure::Failed))
            }
            () = expired => Some(Err(SignInFailure::TimedOut)),
        };
        if !scope.owned_processes_stopped {
            self.stop_owned_processes().await;
        }
        scope.close_login().await;
        if let Some(runtime) = scope.runtime.take() {
            runtime.close().await;
        }
        if let Some(result) = result {
            self.finish_flow(&flow_id, result).await;
        }
    }

    /// `stopFlow`: the flow's last state, or `None` when it is no longer active. It finishes even if
    /// the caller goes away.
    pub async fn stop_flow(
        &self,
        flow_id: &str,
        phase: ProviderAuthPhase,
        message: &str,
    ) -> Option<ProviderAuthState> {
        let auth = self.clone();
        let flow_id = flow_id.to_owned();
        let message = message.to_owned();
        let stopping = tokio::spawn(async move {
            let mut flow = {
                let mut control = auth.0.lock.lock().await;
                let mut flow = control.take_flow(&flow_id)?;
                control.operation = AuthOperation::Cancel;
                flow.pending = None;
                auth.publish_flow(&mut flow, |state| {
                    state.phase = phase;
                    state.authorization_url = None;
                    state.expires_at = None;
                    state.message = Some(message);
                });
                flow
            };
            if let Some(mut forwarding) = flow.forwarding.take() {
                forwarding.interrupt().await;
            }
            if let Some(mut fiber) = flow.fiber.take() {
                fiber.interrupt().await;
            }
            let mut control = auth.0.lock.lock().await;
            if control.operation == AuthOperation::Cancel {
                control.operation = AuthOperation::Idle;
                auth.0.freed.notify_waiters();
            }
            Some(flow.state)
        });
        stopping.await.ok().flatten()
    }

    /// `requireFlow`; `control` is the value `lock` guards.
    pub fn require_flow<'a>(
        &self,
        control: &'a mut AuthControl,
        owner_session_id: &str,
        flow_id: &str,
        name: &str,
    ) -> Result<&'a mut AuthFlow, ProviderSetupError> {
        let flow = control
            .flow(flow_id)
            .filter(|flow| flow.owner_session_id == owner_session_id)
            .ok_or_else(|| {
                self.setup_error(name, "This sign-in is no longer active in this client.")
            })?;
        if (self.0.options.clock.now_ms)() >= flow.expires_at_millis {
            return Err(self.setup_error(name, EXPIRED_MESSAGE));
        }
        Ok(flow)
    }

    /// `controller.start`. `stop_sessions` defaults to nothing to stop.
    pub async fn start(
        &self,
        owner_session_id: &str,
        stop_sessions: Option<BoxFuture<'static, Result<(), ProviderSetupError>>>,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let options = &self.0.options;
        let mut control = self.0.lock.lock().await;
        if control.operation == AuthOperation::Auth
            && let Some(flow) = &control.active_flow
            && flow.owner_session_id == owner_session_id
        {
            return Ok(flow.state.clone());
        }
        if control.operation != AuthOperation::Idle {
            return Err(self.setup_error("start", "Antigravity setup is already in progress."));
        }
        let expires_at_millis = (options.clock.now_ms)().saturating_add_unsigned(AUTH_TIMEOUT_MS);
        let (Some(flow_id), Some(expires_at)) = (uuid_v4(), format_iso(expires_at_millis)) else {
            return Err(self.setup_error("start", "Could not start Google sign-in. Try again."));
        };
        let mut flow = AuthFlow {
            id: flow_id.clone(),
            owner_session_id: owner_session_id.to_owned(),
            expires_at_millis,
            state: empty_state(&options.instance_id),
            pending: None,
            initialized: false,
            callback_sent: false,
            code_login: false,
            submit_code: None,
            fiber: None,
            forwarding: None,
        };
        let message = if options.uses_browser {
            "Starting Google sign-in."
        } else {
            "Checking credentials."
        };
        self.publish_flow(&mut flow, |state| {
            state.phase = ProviderAuthPhase::Starting;
            state.flow_id = Some(flow_id.clone());
            state.expires_at = Some(expires_at);
            state.message = Some(message.to_owned());
        });
        let state = flow.state.clone();
        let stop_sessions = stop_sessions.unwrap_or_else(|| Box::pin(async { Ok(()) }));
        flow.fiber = Some(AuthFiber::fork(|interrupted| {
            self.clone()
                .run_sign_in(flow_id, stop_sessions, interrupted)
        }));
        control.active_flow = Some(flow);
        control.operation = AuthOperation::Auth;
        Ok(state)
    }
}

impl<Runtime> SignInScope<Runtime> {
    async fn close_login(&mut self) {
        if let Some(close) = self.login.take() {
            close.await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::OnceCell;

    use super::*;

    pub(super) const OWNER: &str = "t3-auth-session-owner";
    pub(super) const OTHER_OWNER: &str = "t3-auth-session-other";
    pub(super) const AUTHORIZATION_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A51234%2F&state=test-state";
    pub(super) const CALLBACK_URL: &str = "http://127.0.0.1:51234/?state=test-state&code=test-code";
    pub(super) const LOGIN_URL: &str = "https://accounts.google.com/o/oauth2/auth?response_type=code&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=login-state";

    /// A value set once that any number of tasks can wait for.
    #[derive(Clone)]
    pub(super) struct Deferred<T>(watch::Sender<Option<T>>);

    impl<T: Clone + Send + Sync + 'static> Deferred<T> {
        pub(super) fn new() -> Self {
            Self(watch::Sender::new(None))
        }
        pub(super) fn set(&self, value: T) {
            self.0.send_replace(Some(value));
        }
        pub(super) async fn wait(&self) -> T {
            let mut receiver = self.0.subscribe();
            let value = receiver.wait_for(Option::is_some).await.unwrap();
            value.clone().unwrap()
        }
    }

    pub(super) type Outcome = Deferred<Result<(), AntigravityAuthFailure>>;

    #[derive(Clone, Default)]
    pub(super) struct Events(watch::Sender<Vec<String>>);

    impl Events {
        pub(super) fn push(&self, event: &str) {
            self.0.send_modify(|events| events.push(event.to_owned()));
        }
        pub(super) fn all(&self) -> Vec<String> {
            self.0.borrow().clone()
        }
        pub(super) async fn reach(&self, count: usize) {
            let mut events = self.0.subscribe();
            events
                .wait_for(|events| events.len() >= count)
                .await
                .unwrap();
        }
    }

    pub(super) struct FakeRuntime {
        events: Events,
        on_authorization_url: Option<OnAuthorizationUrlFn>,
        authorization_urls: Vec<String>,
        initialized: OnceCell<()>,
        initializing: Deferred<()>,
        ready: Deferred<()>,
        authenticate_called: Deferred<()>,
        authenticated: Outcome,
        discovered: Outcome,
        closed: Deferred<()>,
        supports_logout: bool,
    }

    impl AntigravityAuthRuntime for FakeRuntime {
        fn initialize(&self) -> BoxFuture<'_, Result<Value, AntigravityAuthFailure>> {
            Box::pin(async {
                self.initialized
                    .get_or_init(|| async {
                        self.events.push("initialize");
                        self.initializing.set(());
                        self.ready.wait().await;
                    })
                    .await;
                Ok(json!({
                    "protocolVersion": 1,
                    "agentCapabilities": if self.supports_logout {
                        json!({ "auth": { "logout": {} } })
                    } else {
                        json!({})
                    },
                }))
            })
        }
        fn start(
            &self,
        ) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AntigravityAuthFailure>> {
            Box::pin(async {
                let initialize_result = self.initialize().await?;
                self.events.push("authenticate");
                self.authenticate_called.set(());
                if let Some(on_authorization_url) = &self.on_authorization_url {
                    for url in &self.authorization_urls {
                        on_authorization_url(url.clone()).await?;
                    }
                }
                self.authenticated.wait().await?;
                self.events.push("session-new");
                self.discovered.wait().await?;
                Ok(AcpSessionRuntimeStartResult {
                    session_id: "native-session".to_owned(),
                    initialize_result,
                    session_setup_result: json!({ "sessionId": "native-session" }),
                })
            })
        }
        fn request<'a>(
            &'a self,
            method: &'a str,
            _payload: Value,
        ) -> BoxFuture<'a, Result<Value, AntigravityAuthFailure>> {
            self.events.push(method);
            Box::pin(async { Ok(json!({})) })
        }
        fn close(&self) -> BoxFuture<'_, ()> {
            Box::pin(async {
                self.events.push("process-close");
                self.closed.set(());
            })
        }
    }

    pub(super) type ForwardFn =
        Arc<dyn Fn() -> BoxFuture<'static, Result<(), ProviderSetupError>> + Send + Sync>;

    pub(super) struct HarnessOptions {
        pub(super) authorization_urls: Vec<String>,
        pub(super) waits_for_ready: bool,
        pub(super) code_login: bool,
        pub(super) uses_browser: bool,
        pub(super) supports_logout: bool,
        pub(super) forward_callback: Option<ForwardFn>,
    }

    impl Default for HarnessOptions {
        fn default() -> Self {
            Self {
                authorization_urls: vec![AUTHORIZATION_URL.to_owned()],
                waits_for_ready: false,
                code_login: false,
                uses_browser: true,
                supports_logout: true,
                forward_callback: None,
            }
        }
    }

    pub(super) fn not_interactive() -> HarnessOptions {
        HarnessOptions {
            authorization_urls: Vec::new(),
            ..HarnessOptions::default()
        }
    }

    pub(super) struct Harness {
        pub(super) auth: AntigravityAuth<FakeRuntime>,
        pub(super) events: Events,
        pub(super) initializing: Deferred<()>,
        ready: Deferred<()>,
        pub(super) authenticate_called: Deferred<()>,
        pub(super) authenticated: Outcome,
        pub(super) discovered: Outcome,
        /// Set once a process closed.
        pub(super) closed: Deferred<()>,
        pub(super) login_ready: Deferred<()>,
        pub(super) login_code: Deferred<String>,
        clock_ms: watch::Sender<u64>,
        forwarded: Arc<StdMutex<usize>>,
        catalog: Arc<StdMutex<Vec<&'static str>>>,
        receive_authorization_url: Arc<StdMutex<Option<OnAuthorizationUrlFn>>>,
    }

    pub(super) fn harness(options: HarnessOptions) -> Harness {
        let events = Events::default();
        let initializing = Deferred::new();
        let ready = Deferred::new();
        if !options.waits_for_ready {
            ready.set(());
        }
        let authenticate_called = Deferred::new();
        let authenticated = Outcome::new();
        let discovered = Outcome::new();
        let closed = Deferred::new();
        let login_ready = Deferred::new();
        let login_code = Deferred::<String>::new();
        let forwarded = Arc::new(StdMutex::new(0));
        let catalog = Arc::new(StdMutex::new(vec!["previous-account-model"]));
        let receive_authorization_url = Arc::new(StdMutex::new(None));
        let clock_ms = watch::Sender::new(0_u64);
        let clock = AntigravityAuthClock {
            now_ms: Arc::new({
                let clock_ms = clock_ms.clone();
                move || i64::try_from(*clock_ms.borrow()).unwrap()
            }),
            sleep: Arc::new({
                let clock_ms = clock_ms.clone();
                move |duration| {
                    let mut now = clock_ms.subscribe();
                    let deadline = *now.borrow() + u64::try_from(duration.as_millis()).unwrap();
                    Box::pin(async move {
                        now.wait_for(|now| *now >= deadline).await.unwrap();
                    })
                }
            }),
        };
        let auth = make_antigravity_auth(AntigravityAuthOptions {
            instance_id: "antigravity-auth-test".to_owned(),
            make_runtime: Arc::new({
                let events = events.clone();
                let initializing = initializing.clone();
                let ready = ready.clone();
                let authenticate_called = authenticate_called.clone();
                let authenticated = authenticated.clone();
                let discovered = discovered.clone();
                let closed = closed.clone();
                let supports_logout = options.supports_logout;
                let receive_authorization_url = Arc::clone(&receive_authorization_url);
                let authorization_urls = options.authorization_urls;
                move |on_authorization_url| {
                    events.push("process-open");
                    lock(&receive_authorization_url).clone_from(&on_authorization_url);
                    let runtime = Arc::new(FakeRuntime {
                        events: events.clone(),
                        on_authorization_url,
                        authorization_urls: authorization_urls.clone(),
                        initialized: OnceCell::new(),
                        initializing: initializing.clone(),
                        ready: ready.clone(),
                        authenticate_called: authenticate_called.clone(),
                        authenticated: authenticated.clone(),
                        discovered: discovered.clone(),
                        closed: closed.clone(),
                        supports_logout,
                    });
                    Box::pin(async { Ok(runtime) })
                }
            }),
            on_authenticated: Arc::new({
                let events = events.clone();
                let catalog = Arc::clone(&catalog);
                move |_, _| {
                    *lock(&catalog) = vec!["gemini-test"];
                    events.push("catalog-published");
                    Box::pin(async {})
                }
            }),
            on_signed_out: Arc::new({
                let events = events.clone();
                let catalog = Arc::clone(&catalog);
                move || {
                    lock(&catalog).clear();
                    events.push("catalog-cleared");
                    Box::pin(async {})
                }
            }),
            forward_callback: Some(Arc::new({
                let forwarded = Arc::clone(&forwarded);
                let forward_callback = options.forward_callback;
                move |_| match &forward_callback {
                    Some(forward_callback) => forward_callback(),
                    None => {
                        *lock(&forwarded) += 1;
                        Box::pin(async { Ok(()) })
                    }
                }
            })),
            uses_browser: options.uses_browser,
            code_login: Some(Arc::new({
                let events = events.clone();
                let login_code = login_code.clone();
                let login_ready = login_ready.clone();
                let enabled = options.code_login;
                move |on_authorization_url| {
                    let events = events.clone();
                    let login_code = login_code.clone();
                    let login_ready = login_ready.clone();
                    Box::pin(async move {
                        if !enabled {
                            return Ok(None);
                        }
                        events.push("login-open");
                        on_authorization_url(LOGIN_URL.to_owned()).await?;
                        let submitted = login_code.clone();
                        Ok(Some(AntigravityCodeLogin {
                            submit: Arc::new(move |code| {
                                submitted.set(code);
                                Box::pin(async {})
                            }),
                            completed: Box::pin(async move {
                                login_ready.set(());
                                login_code.wait().await;
                                Ok(())
                            }),
                            close: Box::pin(async move { events.push("login-close") }),
                        }))
                    })
                }
            })),
            clock,
        });
        Harness {
            auth,
            events,
            initializing,
            ready,
            authenticate_called,
            authenticated,
            discovered,
            closed,
            login_ready,
            login_code,
            clock_ms,
            forwarded,
            catalog,
            receive_authorization_url,
        }
    }

    impl Harness {
        pub(super) fn forwarded(&self) -> usize {
            *lock(&self.forwarded)
        }

        pub(super) fn catalog(&self) -> Vec<&'static str> {
            lock(&self.catalog).clone()
        }

        pub(super) async fn receive_authorization_url(
            &self,
            url: &str,
        ) -> Result<(), AcpErrorSurface> {
            let receive = lock(&self.receive_authorization_url).clone().unwrap();
            receive(url.to_owned()).await
        }

        pub(super) async fn start(&self) -> ProviderAuthState {
            self.auth.start(OWNER, None).await.unwrap()
        }

        async fn state_where(
            &self,
            owner: &str,
            matches: impl Fn(&ProviderAuthState) -> bool,
        ) -> ProviderAuthState {
            let mut snapshots = self.auth.0.snapshot.subscribe();
            let snapshot = snapshots
                .wait_for(|snapshot| matches(&visible_snapshot(snapshot, owner)))
                .await
                .unwrap();
            visible_snapshot(&snapshot, owner)
        }

        pub(super) async fn phase(&self, phase: ProviderAuthPhase) -> ProviderAuthState {
            self.state_where(OWNER, |state| state.phase == phase).await
        }

        pub(super) async fn advance(&self, seconds: u64) {
            self.clock_ms.send_modify(|now| *now += seconds * 1_000);
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }

        fn has_network_hint(&self) -> bool {
            message(&self.auth.current_state(OWNER)).contains("Broken IPv6")
        }
    }

    pub(super) fn message(state: &ProviderAuthState) -> &str {
        state.message.as_deref().unwrap_or_default()
    }

    pub(super) fn idle_stop() -> StopProcessFn {
        Arc::new(|| Box::pin(async {}))
    }

    #[tokio::test]
    async fn rejects_a_different_second_authorization_url() {
        let harness = harness(HarnessOptions {
            authorization_urls: vec![
                AUTHORIZATION_URL.to_owned(),
                format!("{AUTHORIZATION_URL}&scope=another-request"),
            ],
            ..HarnessOptions::default()
        });
        harness.start().await;
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert_eq!(failed.authorization_url, None);
        assert!(
            !harness
                .events
                .all()
                .contains(&"catalog-published".to_owned())
        );
    }

    #[tokio::test]
    async fn accepts_the_same_authorization_url_twice() {
        let harness = harness(HarnessOptions {
            authorization_urls: vec![AUTHORIZATION_URL.to_owned(); 2],
            ..HarnessOptions::default()
        });
        harness.start().await;
        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        let succeeded = harness.phase(ProviderAuthPhase::Succeeded).await;
        assert_eq!(message(&succeeded), "Signed in with Google.");
        assert_eq!(succeeded.authorization_url, None);
        assert_eq!(succeeded.expires_at, None);
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
    }

    #[tokio::test]
    async fn keeps_a_remote_flow_private() {
        let harness = harness(HarnessOptions::default());
        let state = harness.start().await;
        assert!(state.flow_id.is_some());
        assert_eq!(
            state.expires_at.as_deref(),
            Some("1970-01-01T00:05:00.000Z")
        );
        let waiting = harness.phase(ProviderAuthPhase::Waiting).await;
        assert_eq!(
            waiting.authorization_url.as_deref(),
            Some(AUTHORIZATION_URL)
        );
        assert_eq!(
            serde_json::to_value(harness.auth.current_state(OTHER_OWNER)).unwrap(),
            json!({
                "instanceId": "antigravity-auth-test",
                "phase": "waiting",
                "flowId": null,
                "authorizationUrl": null,
                "expiresAt": null,
                "message": "Sign-in is in progress in another client.",
                "interaction": null,
            })
        );
    }

    #[tokio::test]
    async fn distinguishes_a_session_failure_after_authentication() {
        let harness = harness(HarnessOptions::default());
        harness.start().await;
        harness.phase(ProviderAuthPhase::Waiting).await;
        harness.authenticated.set(Ok(()));
        harness
            .discovered
            .set(Err(AntigravityAuthFailure::from_acp_error(&json!({
                "_tag": "AcpRequestError",
                "code": -32603,
                "errorMessage": format!("Internal error {CALLBACK_URL}"),
                "method": "session/new",
            }))));
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert_eq!(
            message(&failed),
            "Antigravity authenticated, but could not initialize a session or load models."
        );
        assert_eq!(failed.authorization_url, None);
        assert_eq!(
            harness.events.all(),
            [
                "process-open",
                "initialize",
                "authenticate",
                "session-new",
                "process-close"
            ]
        );
    }

    #[tokio::test]
    async fn says_antigravity_exited_when_its_process_dies() {
        let harness = harness(not_interactive());
        harness.start().await;
        harness.authenticate_called.wait().await;
        harness
            .authenticated
            .set(Err(AntigravityAuthFailure::from_acp_error(&json!({
                "_tag": "AcpProcessExitedError",
                "signal": "SIGILL",
                "stderr": format!("runtime crashed {CALLBACK_URL}"),
            }))));
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert_eq!(
            message(&failed),
            "Antigravity exited unexpectedly after signal SIGILL. Start sign-in again."
        );
    }

    #[tokio::test]
    async fn tells_the_user_when_the_agent_cannot_reach_google() {
        let harness = harness(not_interactive());
        harness.start().await;
        harness.authenticate_called.wait().await;
        harness.advance(30).await;
        let stalled = harness
            .state_where(OWNER, |state| message(state).contains("Broken IPv6"))
            .await;
        assert_eq!(stalled.phase, ProviderAuthPhase::Starting);
        harness.advance(270).await;
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert!(message(&failed).contains("could not reach Google"));
    }

    #[tokio::test]
    async fn does_not_blame_the_network_while_the_runtime_is_still_starting() {
        let harness = harness(HarnessOptions {
            waits_for_ready: true,
            ..not_interactive()
        });
        harness.start().await;
        harness.initializing.wait().await;
        // A one-file runtime can take about a minute to unpack before it answers initialize.
        harness.advance(60).await;
        assert!(!harness.has_network_hint());
        harness.ready.set(());
        harness.authenticate_called.wait().await;
        harness.advance(29).await;
        assert!(!harness.has_network_hint());
        harness.advance(1).await;
        let stalled = harness
            .state_where(OWNER, |state| message(state).contains("Broken IPv6"))
            .await;
        assert_eq!(stalled.phase, ProviderAuthPhase::Starting);
    }

    #[tokio::test]
    async fn does_not_blame_the_network_when_the_runtime_never_answers_initialize() {
        let harness = harness(HarnessOptions {
            waits_for_ready: true,
            ..HarnessOptions::default()
        });
        harness.start().await;
        harness.initializing.wait().await;
        harness.advance(90).await;
        let stalled = harness
            .state_where(OWNER, |state| message(state) != "Starting Google sign-in.")
            .await;
        assert_eq!(stalled.phase, ProviderAuthPhase::Starting);
        assert_eq!(message(&stalled), NOT_STARTED_MESSAGE);
        harness.advance(210).await;
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert_eq!(message(&failed), NOT_RESPONDING_MESSAGE);
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
    }

    #[tokio::test]
    async fn keeps_the_expired_message_once_the_google_link_was_shown() {
        let harness = harness(HarnessOptions::default());
        harness.start().await;
        harness.phase(ProviderAuthPhase::Waiting).await;
        harness.advance(300).await;
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert_eq!(
            message(&failed),
            "Google sign-in expired. Start sign-in again."
        );
    }

    #[tokio::test]
    async fn accepts_direct_completion_without_a_callback() {
        let harness = harness(not_interactive());
        harness.start().await;
        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        harness.phase(ProviderAuthPhase::Succeeded).await;
        assert!(
            harness
                .events
                .all()
                .contains(&"catalog-published".to_owned())
        );
    }

    #[tokio::test]
    async fn does_not_replace_a_competing_clients_flow() {
        let harness = harness(HarnessOptions::default());
        let first = harness.start().await;
        harness.phase(ProviderAuthPhase::Waiting).await;
        let second = harness.start().await;
        assert_eq!(first.flow_id, second.flow_id);
        let competing = harness.auth.start(OTHER_OWNER, None).await.unwrap_err();
        assert_eq!(
            competing.detail,
            "Antigravity setup is already in progress."
        );
        let resumed = harness.phase(ProviderAuthPhase::Waiting).await;
        assert_eq!(resumed.flow_id, first.flow_id);
        assert_eq!(
            harness.events.all(),
            ["process-open", "initialize", "authenticate"]
        );
    }

    #[tokio::test]
    async fn closes_the_code_login_before_a_fresh_process_authenticates() {
        let harness = harness(HarnessOptions {
            code_login: true,
            ..HarnessOptions::default()
        });
        harness.start().await;
        let waiting = harness.phase(ProviderAuthPhase::Waiting).await;
        assert_eq!(waiting.authorization_url.as_deref(), Some(LOGIN_URL));
        assert!(harness.auth.0.snapshot.borrow().code_login);
        harness.login_code.set("4/0Ab-code".to_owned());
        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        harness.phase(ProviderAuthPhase::Succeeded).await;
        assert_eq!(
            harness.events.all(),
            [
                "login-open",
                "login-close",
                "process-open",
                "initialize",
                "authenticate",
                "session-new",
                "catalog-published",
                "process-close",
            ]
        );
    }

    #[tokio::test]
    async fn stopping_a_flow_closes_its_process_once() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.start().await.flow_id.unwrap();
        harness.phase(ProviderAuthPhase::Waiting).await;
        let stop = || {
            harness.auth.stop_flow(
                &flow_id,
                ProviderAuthPhase::Cancelled,
                "Google sign-in was cancelled.",
            )
        };
        let stopped = stop().await.unwrap();
        assert_eq!(stopped.phase, ProviderAuthPhase::Cancelled);
        assert_eq!(stopped.authorization_url, None);
        assert_eq!(harness.events.all().last().unwrap(), "process-close");
        assert_eq!(stop().await, None);
        assert_eq!(
            harness.auth.current_state(OWNER).phase,
            ProviderAuthPhase::Cancelled
        );
        harness.start().await;
    }

    #[tokio::test]
    async fn requires_the_owners_unexpired_flow() {
        let harness = harness(HarnessOptions::default());
        let flow_id = harness.start().await.flow_id.unwrap();
        let auth = &harness.auth;
        let mut control = auth.0.lock.lock().await;
        assert!(
            auth.require_flow(&mut control, OWNER, &flow_id, "complete")
                .is_ok()
        );
        for (owner, id) in [(OTHER_OWNER, flow_id.as_str()), (OWNER, "other-flow")] {
            let error = auth
                .require_flow(&mut control, owner, id, "complete")
                .err()
                .unwrap();
            assert_eq!(
                (error.operation.as_str(), error.detail.as_str()),
                (
                    "complete",
                    "This sign-in is no longer active in this client."
                )
            );
        }
        harness.clock_ms.send_replace(AUTH_TIMEOUT_MS);
        let error = auth
            .require_flow(&mut control, OWNER, &flow_id, "cancel")
            .err()
            .unwrap();
        assert_eq!(error.detail, EXPIRED_MESSAGE);
    }

    #[tokio::test]
    async fn sign_in_stops_owned_processes_and_refuses_new_ones() {
        let harness = harness(HarnessOptions::default());
        let events = harness.events.clone();
        let stop: StopProcessFn = Arc::new({
            let events = events.clone();
            move || {
                events.push("chat-close");
                Box::pin(async {})
            }
        });
        let ((), lease) = harness
            .auth
            .with_process(stop.clone(), async { Ok::<_, ()>(()) })
            .await
            .unwrap();
        let ((), dropped) = harness
            .auth
            .with_process(stop, async { Ok::<_, ()>(()) })
            .await
            .unwrap();
        drop(dropped);
        let stop_sessions = Box::pin(async move {
            events.push("sessions-stop");
            Err(ProviderSetupError {
                instance_id: "antigravity-auth-test".to_owned(),
                operation: "stopSessions".to_owned(),
                detail: "Stop failed.".to_owned(),
            })
        });
        harness
            .auth
            .start(OWNER, Some(stop_sessions))
            .await
            .unwrap();
        let denied = harness
            .auth
            .with_process(idle_stop(), async { Ok::<_, ()>(()) })
            .await
            .err()
            .unwrap();
        assert!(matches!(
            denied,
            WithProcessError::Setup(error) if error.operation == "startProcess"
        ));
        let failed = harness.phase(ProviderAuthPhase::Failed).await;
        assert_eq!(message(&failed), "Stop failed.");
        assert_eq!(harness.events.all(), ["sessions-stop", "chat-close"]);
        drop(lease);
        assert!(lock(&harness.auth.0.processes).is_empty());
    }

    #[tokio::test]
    async fn sign_in_interrupts_a_process_that_is_starting() {
        let harness = harness(not_interactive());
        let entering = Deferred::new();
        let starting = tokio::spawn({
            let auth = harness.auth.clone();
            let entering = entering.clone();
            async move {
                auth.with_process(idle_stop(), async move {
                    entering.set(());
                    std::future::pending::<Result<(), ()>>().await
                })
                .await
                .err()
            }
        });
        entering.wait().await;
        harness.start().await;
        assert_eq!(starting.await.unwrap(), Some(WithProcessError::Interrupted));
        harness.authenticate_called.wait().await;
        assert!(lock(&harness.auth.0.processes).is_empty());
    }

    #[tokio::test]
    async fn with_process_returns_its_tasks_result() {
        let harness = harness(HarnessOptions::default());
        let (value, _lease) = harness
            .auth
            .with_process(idle_stop(), async { Ok::<_, ()>(3) })
            .await
            .unwrap();
        assert_eq!(value, 3);
        let failed = harness
            .auth
            .with_process(idle_stop(), async { Err::<(), _>("spawn failed") })
            .await
            .err();
        assert_eq!(failed, Some(WithProcessError::Task("spawn failed")));
    }

    #[tokio::test]
    async fn says_connected_without_a_browser() {
        let harness = harness(HarnessOptions {
            uses_browser: false,
            ..not_interactive()
        });
        assert_eq!(message(&harness.start().await), "Checking credentials.");
        harness.authenticated.set(Ok(()));
        harness.discovered.set(Ok(()));
        let succeeded = harness.phase(ProviderAuthPhase::Succeeded).await;
        assert_eq!(message(&succeeded), "Connected to Antigravity.");
    }

    #[test]
    fn hides_failure_details_from_the_client() {
        let request = |code: i64, error_message: &str| AntigravityAuthFailure::AcpRequest {
            code,
            error_message: error_message.to_owned(),
            method: None,
        };
        let exited =
            |code: Option<i64>| AntigravityAuthFailure::AcpProcessExited { code, signal: None };
        let cases = [
            (
                request(-32603, "SUBSCRIPTION_REQUIRED"),
                true,
                "Google requires an eligible Antigravity subscription for this account.",
            ),
            (
                request(-32603, "Access_Denied token"),
                true,
                "Google sign-in was not approved. Start sign-in again.",
            ),
            (
                request(-32602, "bad key"),
                false,
                "Antigravity rejected the configured credentials. Check the provider settings.",
            ),
            (
                request(-32602, "bad key"),
                true,
                "Google sign-in failed. Start sign-in again.",
            ),
            (
                AntigravityAuthFailure::Other,
                false,
                "Antigravity could not authenticate with the configured credentials.",
            ),
            (
                exited(Some(3)),
                true,
                "Antigravity exited unexpectedly with code 3. Start sign-in again.",
            ),
            (
                exited(None),
                true,
                "Antigravity exited unexpectedly. Start sign-in again.",
            ),
        ];
        for (error, uses_browser, expected) in cases {
            assert_eq!(safe_auth_failure(&error, uses_browser), expected);
        }
    }
}
