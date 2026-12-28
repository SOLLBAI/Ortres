#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/auth.ts`.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::Stream;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::provider_core::server_provider_auth_flow::{
    CredentialBinding, ProviderAuthInteraction, ProviderAuthMethod, ProviderAuthMethodType,
    ProviderAuthState, ProviderSetupError, uninterruptible,
};
use crate::provider_cursor::server_sdk::{
    CursorSdkError, CursorSdkErrorKind, is_cursor_sdk_error, load_cursor_sdk,
};

pub const AUTH_TIMEOUT_MS: u64 = 300_000;

/// `loginFailureDetail`.
pub fn login_failure_detail(cause: &CursorSdkError) -> String {
    if is_cursor_sdk_error(Some(cause), CursorSdkErrorKind::CursorSdkError) {
        if cause
            .message
            .starts_with("Login succeeded, but creating an SDK API key failed")
        {
            return "Cursor signed you in but could not create an API key. Your team's settings may restrict API keys: ask a team admin, or add CURSOR_API_KEY in provider settings.".to_string();
        }
        if cause.message.starts_with("Login failed or timed out") {
            return "Cursor sign-in failed or timed out. Check that this machine can reach Cursor, then start sign-in again.".to_string();
        }
    }
    "Cursor sign-in failed. Start sign-in again.".to_string()
}

/// `StoredSdkCredentials` from `@cursor/sdk`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSdkCredentials {
    pub version: i64,
    pub backend_url: String,
    pub api_key: String,
    pub created_at_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_expires_at_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// `SdkCredentialStore` from `@cursor/sdk`.
pub trait SdkCredentialStore: Send + Sync {
    fn load(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StoredSdkCredentials>, String>> + Send + '_>>;
    fn save(
        &self,
        credentials: StoredSdkCredentials,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
    fn clear(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>>;
}

/// `AbortSignal` passed to `SdkLoginOptions.signal`.
#[derive(Clone)]
pub struct AbortSignal {
    aborted: Arc<AtomicBool>,
    sender: watch::Sender<bool>,
}

impl AbortSignal {
    fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            aborted: Arc::new(AtomicBool::new(false)),
            sender,
        }
    }

    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        self.sender.send_replace(true);
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// Ends once `abort` was called.
    pub async fn wait(&self) {
        if self.is_aborted() {
            return;
        }
        let mut receiver = self.sender.subscribe();
        while !*receiver.borrow() {
            if receiver.changed().await.is_err() {
                break;
            }
        }
    }
}

/// `SdkLoginOptions` from `@cursor/sdk` (the fields auth.ts sets/reads).
#[derive(Clone)]
pub struct SdkLoginOptions {
    pub open_browser: bool,
    pub store: Arc<dyn SdkCredentialStore>,
    pub signal: AbortSignal,
    pub api_key_name: String,
    pub on_login_url: Arc<dyn Fn(String) + Send + Sync>,
}

/// `SdkLoginResult` from `@cursor/sdk`.
#[derive(Debug, Clone, PartialEq)]
pub struct SdkLoginResult {
    pub api_key: String,
    pub api_key_expires_at_ms: Option<f64>,
    pub email: Option<String>,
}

#[allow(clippy::type_complexity)]
pub type LoginFn = Arc<
    dyn Fn(
            SdkLoginOptions,
        ) -> Pin<Box<dyn Future<Output = Result<SdkLoginResult, CursorSdkError>> + Send>>
        + Send
        + Sync,
>;

/// `CursorAuthOptions["onChanged"]`.
pub type OnCursorAuthChanged =
    Arc<dyn Fn(bool) -> BoxFuture<'static, Result<(), ProviderSetupError>> + Send + Sync>;

/// `CursorAuthOptions`.
#[derive(Clone)]
#[allow(clippy::type_complexity)]
pub struct CursorAuthOptions {
    pub instance_id: String,
    pub display_name: String,
    pub enabled: bool,
    pub api_key: Option<String>,
    pub store: Arc<dyn SdkCredentialStore>,
    pub credential_binding: Option<CredentialBinding>,
    pub on_changed: OnCursorAuthChanged,
    pub login: Option<LoginFn>,
    /// Rust test hook for `Effect.logWarning`; not part of the TS options.
    pub log_warning: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
}

struct PendingCredentialStore {
    value: Mutex<Option<StoredSdkCredentials>>,
}

impl PendingCredentialStore {
    fn new() -> Self {
        Self {
            value: Mutex::new(None),
        }
    }
}

impl SdkCredentialStore for PendingCredentialStore {
    fn load(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<StoredSdkCredentials>, String>> + Send + '_>>
    {
        Box::pin(async move {
            Ok(self
                .value
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone())
        })
    }

    fn save(
        &self,
        credentials: StoredSdkCredentials,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            *self
                .value
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(credentials);
            Ok(())
        })
    }

    fn clear(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            *self
                .value
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Idle,
    Login,
    Stopping,
    Closed,
}

#[derive(Clone)]
struct Snapshot {
    owner: Option<String>,
    state: ProviderAuthState,
}

struct ActiveFlow {
    id: String,
    owner: String,
    signal: AbortSignal,
    fiber: Option<JoinHandle<()>>,
}

struct InnerState {
    operation: Operation,
    active: Option<ActiveFlow>,
    snapshot: Snapshot,
    sender: watch::Sender<Snapshot>,
}

struct Inner {
    options: CursorAuthOptions,
    configured_key: Option<String>,
    state: Mutex<InnerState>,
    gate: tokio::sync::Mutex<()>,
    /// Told each time a change of the sign-in is over.
    idle: tokio::sync::Notify,
    sessions: Mutex<Vec<Arc<AccessSession>>>,
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
}

fn format_iso_from_epoch_ms(ms: f64) -> String {
    let millis = ms.trunc() as i64;
    let days = millis.div_euclid(86_400_000);
    let remainder = millis.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    let hour = remainder / 3_600_000;
    let minute = (remainder / 60_000) % 60;
    let second = (remainder / 1000) % 60;
    let fraction = remainder % 1000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:03}Z")
}

fn log_login_failure(inner: &Inner, detail: &str) {
    if let Some(log_warning) = &inner.options.log_warning {
        log_warning("Cursor sign-in failed", detail);
    }
}

fn setup_error(inner: &Inner, operation: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: inner.options.instance_id.clone(),
        operation: operation.to_string(),
        detail: detail.to_string(),
        cause: None,
    }
}

/// [`setup_error`] with what failed. `cause` must hold no key or token.
fn caused_setup_error(
    inner: &Inner,
    operation: &str,
    detail: &str,
    cause: Value,
) -> ProviderSetupError {
    ProviderSetupError {
        cause: Some(Box::new(cause)),
        ..setup_error(inner, operation, detail)
    }
}

/// A rejected promise of the SDK or the credential store, as `Schema.Defect` encodes an `Error`.
fn thrown(message: &str) -> Value {
    json!({ "name": "Error", "message": message })
}

#[derive(Default)]
struct StatePatch {
    phase: Option<String>,
    flow_id: Option<Option<String>>,
    authorization_url: Option<Option<String>>,
    expires_at: Option<Option<String>>,
    message: Option<Option<String>>,
}

fn empty_state(inner: &Inner) -> ProviderAuthState {
    ProviderAuthState {
        instance_id: inner.options.instance_id.clone(),
        phase: "idle".to_string(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: "t3".to_string(),
        methods: None,
    }
}

impl Inner {
    fn active_matches(&self, id: &str, owner: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            .as_ref()
            .is_some_and(|flow| flow.id == id && flow.owner == owner)
    }

    fn publish(&self, owner: &str, patch: StatePatch) -> Result<(), ProviderSetupError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut snapshot = state.snapshot.clone();
        snapshot.owner = Some(owner.to_string());
        if let Some(phase) = patch.phase {
            snapshot.state.phase = phase;
        }
        if let Some(flow_id) = patch.flow_id {
            snapshot.state.flow_id = flow_id;
        }
        if let Some(authorization_url) = patch.authorization_url {
            snapshot.state.authorization_url = authorization_url;
        }
        if let Some(expires_at) = patch.expires_at {
            snapshot.state.expires_at = expires_at;
        }
        if let Some(message) = patch.message {
            snapshot.state.message = message;
        }
        state.snapshot = snapshot.clone();
        state.sender.send_replace(snapshot);
        Ok(())
    }

    async fn close_all_sessions(&self) {
        // Each leaves the list once it has closed, so a later caller waits for it too.
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        futures::future::join_all(sessions.iter().map(|session| session.close())).await;
    }
}

type Finalizer = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

pub struct AccessSession {
    inner: Weak<Inner>,
    closed_sender: watch::Sender<bool>,
    closed_receiver: watch::Receiver<bool>,
    /// `None` once the session closes.
    finalizers: Mutex<Option<Vec<Finalizer>>>,
}

impl AccessSession {
    pub fn on_close(&self, finalizer: impl FnOnce() + Send + 'static) {
        self.add_finalizer(move || {
            finalizer();
            std::future::ready(()).boxed()
        });
    }

    /// `Scope.addFinalizer`: closing waits for `finalizer`. It runs at once when the session has
    /// already closed.
    pub fn add_finalizer(
        &self,
        finalizer: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static,
    ) {
        {
            let mut finalizers = self
                .finalizers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(finalizers) = finalizers.as_mut() {
                finalizers.push(Box::new(finalizer));
                return;
            }
        }
        tokio::spawn(finalizer());
    }

    pub async fn closed(&self) {
        if *self.closed_receiver.borrow() {
            return;
        }
        let mut receiver = self.closed_receiver.clone();
        while !*receiver.borrow() {
            if receiver.changed().await.is_err() {
                break;
            }
        }
    }

    /// `Scope.close(child, Exit.void)`. The finalizers run in their own task, so a closer that goes
    /// away does not stop them; every closer waits for them.
    pub async fn close(self: &Arc<Self>) {
        let finalizers = self
            .finalizers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(finalizers) = finalizers {
            let session = Arc::clone(self);
            tokio::spawn(async move {
                for finalizer in finalizers.into_iter().rev() {
                    // A finalizer that panics must not keep the others from running.
                    let run = AssertUnwindSafe(async move { finalizer().await });
                    let _ = run.catch_unwind().await;
                }
                if let Some(inner) = session.inner.upgrade() {
                    inner
                        .sessions
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .retain(|listed| !Arc::ptr_eq(listed, &session));
                }
                session.closed_sender.send_replace(true);
            });
        }
        self.closed().await;
    }
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// `CursorAuth`.
#[derive(Clone)]
pub struct CursorAuth {
    inner: Arc<Inner>,
    pub controller: ProviderAuthController,
}

impl CursorAuth {
    pub async fn read_api_key(&self) -> Result<Option<String>, ProviderSetupError> {
        self.inner.read_api_key().await
    }

    pub async fn require_api_key(&self) -> Result<String, ProviderSetupError> {
        self.inner.require_api_key().await
    }

    pub fn uses_api_key(&self) -> bool {
        self.inner.configured_key.is_some()
    }

    pub async fn with_access<T, E, F, Fut>(
        &self,
        task: F,
    ) -> Result<T, Box<dyn std::error::Error + Send + Sync>>
    where
        E: std::error::Error + Send + Sync + 'static,
        F: FnOnce(Arc<AccessSession>) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let inner = &self.inner;
        {
            let state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.operation != Operation::Idle {
                return Err(Box::new(setup_error(
                    inner,
                    "session",
                    "Cursor sign-in or sign-out is in progress. Try again after it finishes.",
                )));
            }
        }
        let (closed_sender, closed_receiver) = watch::channel(false);
        let session = Arc::new(AccessSession {
            inner: Arc::downgrade(inner),
            closed_sender,
            closed_receiver,
            finalizers: Mutex::new(Some(Vec::new())),
        });
        let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::SeqCst);
        let _ = session_id;
        inner
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Arc::clone(&session));
        let future = task(Arc::clone(&session));
        tokio::pin!(future);
        let closed = session.closed();
        tokio::pin!(closed);
        tokio::select! {
            result = &mut future => match result {
                Ok(value) => Ok(value),
                Err(error) => {
                    session.close().await;
                    Err(Box::new(error))
                }
            },
            _ = &mut closed => {
                session.close().await;
                Err(Box::new(setup_error(
                    inner,
                    "session",
                    "Cursor sign-in or sign-out is in progress. Try again after it finishes.",
                )))
            }
        }
    }
}

impl Inner {
    async fn read_api_key(&self) -> Result<Option<String>, ProviderSetupError> {
        if let Some(configured) = &self.configured_key {
            return Ok(Some(configured.clone()));
        }
        let credentials = self.options.store.load().await.map_err(|error| {
            caused_setup_error(
                self,
                "credentials",
                "Could not read the Cursor sign-in. Try signing in again.",
                thrown(&error),
            )
        })?;
        let now = now_ms();
        Ok(credentials.and_then(|credentials| {
            (credentials
                .api_key_expires_at_ms
                .is_none_or(|expires| expires > now))
            .then_some(credentials.api_key)
        }))
    }

    async fn require_api_key(&self) -> Result<String, ProviderSetupError> {
        let operation = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .operation;
        if operation != Operation::Idle {
            return Err(setup_error(
                self,
                "credentials",
                "Cursor sign-in or sign-out is in progress. Try again after it finishes.",
            ));
        }
        let api_key = self.read_api_key().await?;
        match api_key {
            Some(api_key) => Ok(api_key),
            None => Err(setup_error(
                self,
                "credentials",
                "Sign in with Cursor or add CURSOR_API_KEY in provider settings.",
            )),
        }
    }
}

/// `ProviderAuthController` from `@ortres/provider-core/server/auth`.
#[derive(Clone)]
pub struct ProviderAuthController {
    inner: Arc<Inner>,
}

impl ProviderAuthController {
    pub fn credential_binding(&self) -> CredentialBinding {
        self.inner
            .options
            .credential_binding
            .clone()
            .unwrap_or_else(|| CredentialBinding {
                owner: "t3".to_string(),
                key: format!("cursor:{}", self.inner.options.instance_id),
            })
    }

    pub fn is_changing_credentials(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .operation
            != Operation::Idle
    }

    /// Ends once no sign-in or sign-out runs.
    pub async fn until_idle(&self) {
        loop {
            let told = self.inner.idle.notified();
            tokio::pin!(told);
            told.as_mut().enable();
            let operation = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .operation;
            if matches!(operation, Operation::Idle | Operation::Closed) {
                return;
            }
            told.await;
        }
    }

    /// The finalizer `makeCursorAuth` adds: ends the sign-in and the sessions it let in.
    pub async fn close(&self) {
        // As `cancel_flow`: a key being saved or removed is not left half done.
        let _gate = self.inner.gate.lock().await;
        let flow = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.operation = Operation::Closed;
            state.active.take()
        };
        if let Some(flow) = flow {
            flow.signal.abort();
            if let Some(fiber) = flow.fiber {
                fiber.abort();
                let _ = fiber.await;
            }
        }
        self.inner.close_all_sessions().await;
        self.inner.idle.notify_waiters();
    }

    pub async fn start(
        &self,
        owner: &str,
        stop_sessions: Option<BoxFuture<'static, Result<(), ProviderSetupError>>>,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let inner = &self.inner;
        let _gate = inner.gate.lock().await;
        if !inner.options.enabled {
            return Err(setup_error(
                inner,
                "start",
                "Enable Cursor before signing in.",
            ));
        }
        if inner.configured_key.is_some() {
            return Err(setup_error(
                inner,
                "start",
                "Remove CURSOR_API_KEY from this provider's environment before using browser sign-in.",
            ));
        }
        {
            let state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(active) = &state.active
                && active.owner == owner
                && state.operation == Operation::Login
            {
                return Ok(state.snapshot.state.clone());
            }
            if state.operation != Operation::Idle {
                return Err(setup_error(
                    inner,
                    "start",
                    "Cursor setup is already in progress.",
                ));
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let expires_at = format_iso_from_epoch_ms(now_ms() + AUTH_TIMEOUT_MS as f64);
        let signal = AbortSignal::new();
        let state = ProviderAuthState {
            phase: "starting".to_string(),
            flow_id: Some(id.clone()),
            expires_at: Some(expires_at),
            message: Some("Starting Cursor sign-in.".to_string()),
            ..empty_state(inner)
        };
        {
            let mut inner_state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner_state.active = Some(ActiveFlow {
                id: id.clone(),
                owner: owner.to_string(),
                signal: signal.clone(),
                fiber: None,
            });
            inner_state.operation = Operation::Login;
            let snapshot = Snapshot {
                owner: Some(owner.to_string()),
                state: state.clone(),
            };
            inner_state.snapshot = snapshot.clone();
            inner_state.sender.send_replace(snapshot);
        }
        let inner_arc = Arc::clone(inner);
        let flow_id = id.clone();
        let flow_owner = owner.to_string();
        let task_signal = signal.clone();
        let handle = tokio::spawn(async move {
            run_login(inner_arc, flow_id, flow_owner, task_signal, stop_sessions).await;
        });
        {
            let mut inner_state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(active) = inner_state.active.as_mut()
                && active.id == id
            {
                active.fiber = Some(handle);
            }
        }
        Ok(state)
    }

    pub fn complete(&self, _owner: &str) -> Result<ProviderAuthState, ProviderSetupError> {
        Err(setup_error(
            &self.inner,
            "complete",
            "Finish signing in on the Cursor website. No redirect URL is needed.",
        ))
    }

    pub async fn cancel(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let (controller, owner, id) = (self.clone(), owner.to_owned(), id.to_owned());
        uninterruptible(async move { controller.cancel_flow(&owner, &id).await }).await
    }

    async fn cancel_flow(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let inner = &self.inner;
        let flow = {
            let _gate = inner.gate.lock().await;
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(active) = state.active.as_ref() else {
                return Err(setup_error(
                    inner,
                    "cancel",
                    "This sign-in is no longer active in this client.",
                ));
            };
            if active.owner != owner || active.id != id {
                return Err(setup_error(
                    inner,
                    "cancel",
                    "This sign-in is no longer active in this client.",
                ));
            }
            let Some(flow) = state.active.take() else {
                return Err(setup_error(
                    inner,
                    "cancel",
                    "This sign-in is no longer active in this client.",
                ));
            };
            state.operation = Operation::Stopping;
            let mut snapshot = state.snapshot.clone();
            snapshot.owner = Some(flow.owner.clone());
            snapshot.state.phase = "cancelled".to_string();
            snapshot.state.authorization_url = None;
            snapshot.state.expires_at = None;
            snapshot.state.message = Some("Cursor sign-in was cancelled.".to_string());
            state.snapshot = snapshot.clone();
            state.sender.send_replace(snapshot);
            flow
        };
        flow.signal.abort();
        if let Some(fiber) = flow.fiber {
            fiber.abort();
            let _ = fiber.await;
        }
        // The sign-in may have ended while it waited for `stop_sessions`, before it closed these.
        inner.close_all_sessions().await;
        let cancelled_state = {
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.operation = Operation::Idle;
            state.snapshot.state.clone()
        };
        inner.idle.notify_waiters();
        Ok(cancelled_state)
    }

    pub async fn logout<F, Fut>(
        &self,
        stop_sessions: F,
    ) -> Result<ProviderAuthState, ProviderSetupError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), ProviderSetupError>> + Send,
    {
        let controller = self.clone();
        uninterruptible(async move { controller.clear_credentials(stop_sessions).await }).await
    }

    async fn clear_credentials<F, Fut>(
        &self,
        stop_sessions: F,
    ) -> Result<ProviderAuthState, ProviderSetupError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<(), ProviderSetupError>>,
    {
        let inner = &self.inner;
        let flow = {
            let _gate = inner.gate.lock().await;
            if inner.configured_key.is_some() {
                return Err(setup_error(
                    inner,
                    "logout",
                    "Remove CURSOR_API_KEY from this provider's environment to disconnect it.",
                ));
            }
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.operation != Operation::Idle && state.operation != Operation::Login {
                return Err(setup_error(
                    inner,
                    "logout",
                    "Cursor setup is already stopping.",
                ));
            }
            state.operation = Operation::Stopping;
            state.active.take()
        };
        if let Some(flow) = flow {
            flow.signal.abort();
            if let Some(fiber) = flow.fiber {
                fiber.abort();
                let _ = fiber.await;
            }
        }
        const FAILED: &str = "Cursor sign-out failed. Try again.";
        let stop_result = or_failure(inner, "logout", FAILED, stop_sessions()).await;
        inner.close_all_sessions().await;
        let result = or_failure(inner, "logout", FAILED, async {
            stop_result?;
            inner.options.store.clear().await.map_err(|error| {
                caused_setup_error(
                    inner,
                    "logout",
                    "Could not clear the Cursor sign-in. Try again.",
                    thrown(&error),
                )
            })?;
            (inner.options.on_changed)(false).await?;
            Ok(())
        })
        .await;
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.operation = Operation::Idle;
        let mut snapshot_state = empty_state(inner);
        snapshot_state.phase = if result.is_ok() {
            "idle".to_string()
        } else {
            "failed".to_string()
        };
        snapshot_state.message = Some(if result.is_ok() {
            "Signed out of Cursor.".to_string()
        } else {
            FAILED.to_string()
        });
        let snapshot = Snapshot {
            owner: None,
            state: snapshot_state.clone(),
        };
        state.snapshot = snapshot.clone();
        state.sender.send_replace(snapshot);
        drop(state);
        inner.idle.notify_waiters();
        match result {
            Ok(()) => Ok(snapshot_state),
            Err(error) => Err(error),
        }
    }

    pub fn is_logout_prompt(&self, text: &str, has_attachments: bool) -> bool {
        !has_attachments && js_trim(text) == "/logout"
    }

    pub fn subscribe(&self, owner: &str) -> impl Stream<Item = ProviderAuthState> + Send + 'static {
        let inner = Arc::clone(&self.inner);
        let receiver = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sender
            .subscribe();
        let owner = owner.to_string();
        futures::stream::unfold(
            (receiver, owner, true, inner),
            |(mut receiver, owner, first, inner)| async move {
                if !first && receiver.changed().await.is_err() {
                    return None;
                }
                let snapshot = receiver.borrow_and_update().clone();
                let state = map_state(&inner, &owner, &snapshot);
                Some((state, (receiver, owner, false, inner)))
            },
        )
    }
}

fn map_state(inner: &Arc<Inner>, owner: &str, current: &Snapshot) -> ProviderAuthState {
    let mut state = current.state.clone();
    state.credential_owner = "t3".to_string();
    state.methods = Some(vec![ProviderAuthMethod {
        id: "browser".to_string(),
        account_email: None,
        can_remove: None,
        name: "Sign in with Cursor".to_string(),
        description: None,
        method_type: ProviderAuthMethodType::Agent,
    }]);
    state.interaction = match (&state.flow_id, &state.authorization_url) {
        (Some(id), Some(url)) if state.phase == "waiting" => {
            Some(ProviderAuthInteraction::Browser {
                id: id.clone(),
                url: url.clone(),
                requires_consent: false,
                accepts_callback: None,
            })
        }
        _ => None,
    };
    if current.owner.is_some() && current.owner.as_deref() != Some(owner) {
        state.interaction = None;
        state.flow_id = None;
        state.authorization_url = None;
        state.expires_at = None;
        let active = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
            .is_some();
        if active {
            state.message = Some("Sign-in is in progress in another client.".to_string());
        }
    }
    state
}

const LOGIN_FAILED: &str = "Cursor sign-in failed or expired. Start sign-in again.";

/// `work`, whose panic, an Effect defect, becomes a failure with `detail`.
async fn or_failure<T>(
    inner: &Inner,
    operation: &str,
    detail: &str,
    work: impl Future<Output = Result<T, ProviderSetupError>>,
) -> Result<T, ProviderSetupError> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(setup_error(inner, operation, detail)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginOutcome {
    Aborted,
    Committed,
}

async fn run_login(
    inner: Arc<Inner>,
    flow_id: String,
    owner: String,
    signal: AbortSignal,
    stop_sessions: Option<BoxFuture<'static, Result<(), ProviderSetupError>>>,
) {
    let login = run_login_inner(&inner, &flow_id, &owner, &signal, stop_sessions);
    if let Err(error) = or_failure(&inner, "start", LOGIN_FAILED, login).await {
        // The SDK may still wait for the browser.
        signal.abort();
        let _gate = inner.gate.lock().await;
        if inner.active_matches(&flow_id, &owner) {
            {
                let mut state = inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.active = None;
                state.operation = Operation::Idle;
            }
            inner.idle.notify_waiters();
            let _ = inner.publish(
                &owner,
                StatePatch {
                    phase: Some("failed".to_string()),
                    authorization_url: Some(None),
                    expires_at: Some(None),
                    message: Some(Some(error.detail)),
                    ..StatePatch::default()
                },
            );
        }
    }
}

async fn run_login_inner(
    inner: &Arc<Inner>,
    flow_id: &str,
    owner: &str,
    signal: &AbortSignal,
    stop_sessions: Option<BoxFuture<'static, Result<(), ProviderSetupError>>>,
) -> Result<LoginOutcome, ProviderSetupError> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(AUTH_TIMEOUT_MS);
    let expired = || {
        setup_error(
            inner,
            "start",
            "Cursor sign-in expired. Start sign-in again.",
        )
    };
    let stop_result = match stop_sessions {
        Some(stop_sessions) => {
            let stopped = or_failure(inner, "start", LOGIN_FAILED, stop_sessions);
            tokio::time::timeout_at(deadline, stopped)
                .await
                .unwrap_or_else(|_| Err(expired()))
        }
        None => Ok(()),
    };
    inner.close_all_sessions().await;
    if let Err(error) = stop_result {
        log_login_failure(inner, &error.detail);
        return Err(error);
    }
    let options = &inner.options;
    let Some(login_fn) = options.login.clone() else {
        return match load_cursor_sdk() {
            Err(cause) => {
                log_login_failure(inner, &cause.message);
                Err(caused_setup_error(
                    inner,
                    "start",
                    "Could not load the Cursor SDK. Try signing in again.",
                    thrown(&cause.message),
                ))
            }
            Ok(_) => {
                let error =
                    setup_error(inner, "start", "Could not start Cursor sign-in. Try again.");
                log_login_failure(inner, &error.detail);
                Err(error)
            }
        };
    };
    let pending_store: Arc<dyn SdkCredentialStore> = Arc::new(PendingCredentialStore::new());
    let (url_sender, mut url_receiver) = mpsc::unbounded_channel::<String>();
    let weak = Arc::downgrade(inner);
    let callback_flow_id = flow_id.to_string();
    let callback_owner = owner.to_string();
    let callback_signal = signal.clone();
    let url_sender_callback = url_sender.clone();
    let on_login_url = Arc::new(move |url: String| {
        if callback_signal.is_aborted() {
            return;
        }
        if let Some(inner) = weak.upgrade()
            && inner.active_matches(&callback_flow_id, &callback_owner)
        {
            let _ = url_sender_callback.send(url);
        }
    });
    let login_options = SdkLoginOptions {
        open_browser: false,
        store: Arc::clone(&pending_store),
        signal: signal.clone(),
        api_key_name: format!("Ortres - {}", options.display_name),
        on_login_url,
    };
    let login_future = login_fn(login_options);
    let mut login_handle = tokio::spawn(login_future);
    drop(url_sender);
    loop {
        if signal.is_aborted() {
            return Ok(LoginOutcome::Aborted);
        }
        tokio::select! {
            biased;
            _ = signal.wait() => {
                return Ok(LoginOutcome::Aborted);
            }
            Some(url) = url_receiver.recv() => {
                let _gate = inner.gate.lock().await;
                if !inner.active_matches(flow_id, owner) {
                    return Ok(LoginOutcome::Aborted);
                }
                inner.publish(
                    owner,
                    StatePatch {
                        phase: Some("waiting".to_string()),
                        authorization_url: Some(Some(url)),
                        message: Some(Some(
                            "Open the Cursor sign-in page and finish signing in. This page updates automatically.".to_string(),
                        )),
                        ..StatePatch::default()
                    },
                )?;
            }
            result = &mut login_handle => {
                match result {
                    Ok(Ok(_result)) => break,
                    Ok(Err(cause)) => {
                        log_login_failure(inner, &cause.message);
                        return Err(caused_setup_error(
                            inner,
                            "start",
                            &login_failure_detail(&cause),
                            thrown(&cause.message),
                        ));
                    }
                    Err(_) => {
                        let error = setup_error(
                            inner,
                            "start",
                            "Cursor sign-in failed. Start sign-in again.",
                        );
                        log_login_failure(inner, &error.detail);
                        return Err(error);
                    }
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                let error = expired();
                log_login_failure(inner, &error.detail);
                return Err(error);
            }
        }
    }
    let _gate = inner.gate.lock().await;
    if !inner.active_matches(flow_id, owner) {
        return Ok(LoginOutcome::Aborted);
    }
    inner.publish(
        owner,
        StatePatch {
            phase: Some("verifying".to_string()),
            authorization_url: Some(None),
            message: Some(Some("Checking Cursor sign-in.".to_string())),
            ..StatePatch::default()
        },
    )?;
    let Some(credentials) = pending_store.load().await.ok().flatten() else {
        return Err(setup_error(
            inner,
            "start",
            "Could not save the Cursor sign-in. Try again.",
        ));
    };
    if let Err(error) = options.store.save(credentials).await {
        return Err(caused_setup_error(
            inner,
            "start",
            "Could not save the Cursor sign-in. Try again.",
            thrown(&error),
        ));
    }
    let verified = or_failure(inner, "start", LOGIN_FAILED, (options.on_changed)(true)).await;
    if let Err(error) = verified {
        if let Err(error) = options.store.clear().await {
            return Err(caused_setup_error(
                inner,
                "start",
                "Could not clear the rejected Cursor sign-in. Try signing out.",
                thrown(&error),
            ));
        }
        return Err(error);
    }
    {
        let mut state = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = None;
        state.operation = Operation::Idle;
    }
    inner.idle.notify_waiters();
    inner.publish(
        owner,
        StatePatch {
            phase: Some("succeeded".to_string()),
            authorization_url: Some(None),
            expires_at: Some(None),
            message: Some(Some("Signed in with Cursor.".to_string())),
            ..StatePatch::default()
        },
    )?;
    Ok(LoginOutcome::Committed)
}

/// `makeCursorAuth`.
pub fn make_cursor_auth(options: CursorAuthOptions) -> CursorAuth {
    let configured_key = options
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string);
    let instance_id = options.instance_id.clone();
    let initial_state = ProviderAuthState {
        instance_id,
        phase: "idle".to_string(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: "t3".to_string(),
        methods: None,
    };
    let snapshot = Snapshot {
        owner: None,
        state: initial_state,
    };
    let (sender, _receiver) = watch::channel(snapshot.clone());
    let inner = Arc::new(Inner {
        options,
        configured_key,
        state: Mutex::new(InnerState {
            operation: Operation::Idle,
            active: None,
            snapshot,
            sender,
        }),
        gate: tokio::sync::Mutex::new(()),
        idle: tokio::sync::Notify::new(),
        sessions: Mutex::new(Vec::new()),
    });
    let controller = ProviderAuthController {
        inner: Arc::clone(&inner),
    };
    CursorAuth { inner, controller }
}

// NOT DONE: default `Cursor.auth.login` from the JS `@cursor/sdk` module. Injected `login`
// callbacks are fully supported; `loadCursorSdk` is still called and its load error is surfaced.
// The JS module invocation itself has no Rust equivalent until the SDK bridge exposes it.

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::type_complexity
)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::Notify;

    struct TestStore {
        value: Mutex<Option<StoredSdkCredentials>>,
        clear_error: Mutex<Option<&'static str>>,
    }

    impl TestStore {
        fn new() -> Self {
            Self {
                value: Mutex::new(None),
                clear_error: Mutex::new(None),
            }
        }
    }

    impl SdkCredentialStore for TestStore {
        fn load(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<Option<StoredSdkCredentials>, String>> + Send + '_>>
        {
            Box::pin(async move {
                Ok(self
                    .value
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone())
            })
        }

        fn save(
            &self,
            credentials: StoredSdkCredentials,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            Box::pin(async move {
                *self
                    .value
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(credentials);
                Ok(())
            })
        }

        fn clear(&self) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
            Box::pin(async move {
                if let Some(error) = *self.clear_error.lock().unwrap() {
                    return Err(error.to_string());
                }
                *self
                    .value
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                Ok(())
            })
        }
    }

    struct Completion {
        done: AtomicBool,
        notify: Notify,
    }

    impl Completion {
        fn new() -> Self {
            Self {
                done: AtomicBool::new(false),
                notify: Notify::new(),
            }
        }

        fn resolve(&self) {
            self.done.store(true, Ordering::SeqCst);
            self.notify.notify_waiters();
        }

        async fn wait(&self) {
            while !self.done.load(Ordering::SeqCst) {
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.done.load(Ordering::SeqCst) {
                    break;
                }
                notified.await;
            }
        }
    }

    struct TestHarness {
        auth: CursorAuth,
        store: Arc<TestStore>,
        complete: Arc<Completion>,
        returned: Arc<Completion>,
        credentials: StoredSdkCredentials,
        changes: Arc<Mutex<Vec<bool>>>,
        login_options: Arc<Mutex<Option<SdkLoginOptions>>>,
    }

    #[derive(Default)]
    struct HarnessOverrides {
        instance_id: Option<&'static str>,
        enabled: Option<bool>,
        api_key: Option<&'static str>,
        on_changed: Option<OnCursorAuthChanged>,
        login: Option<LoginFn>,
        log_warning: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
    }

    fn test_credentials(now: f64) -> StoredSdkCredentials {
        StoredSdkCredentials {
            version: 1,
            backend_url: "https://api2.cursor.sh".to_string(),
            api_key: "browser-key".to_string(),
            created_at_ms: now,
            api_key_expires_at_ms: Some(now + 86_400_000.0),
            email: Some("cursor@example.com".to_string()),
        }
    }

    fn make_harness(overrides: HarnessOverrides) -> TestHarness {
        let store = Arc::new(TestStore::new());
        let complete = Arc::new(Completion::new());
        let returned = Arc::new(Completion::new());
        let now = now_ms();
        let credentials = test_credentials(now);
        let changes: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let login_options: Arc<Mutex<Option<SdkLoginOptions>>> = Arc::new(Mutex::new(None));
        let authorization_url =
            "https://cursor.com/loginDeepControl?challenge=test-challenge".to_string();
        let changes_for_callback = Arc::clone(&changes);
        let on_changed = overrides.on_changed.unwrap_or_else(|| {
            Arc::new(move |signed_in| {
                changes_for_callback.lock().unwrap().push(signed_in);
                std::future::ready(Ok(())).boxed()
            })
        });
        let login = overrides.login.or_else(|| {
            let complete = Arc::clone(&complete);
            let returned = Arc::clone(&returned);
            let credentials = credentials.clone();
            let login_options = Arc::clone(&login_options);
            let authorization_url = authorization_url.clone();
            Some(Arc::new(move |options: SdkLoginOptions| {
                let complete = Arc::clone(&complete);
                let returned = Arc::clone(&returned);
                let credentials = credentials.clone();
                let login_options = Arc::clone(&login_options);
                let authorization_url = authorization_url.clone();
                Box::pin(async move {
                    *login_options
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(options.clone());
                    (options.on_login_url)(authorization_url);
                    complete.wait().await;
                    let _ = options.store.save(credentials.clone()).await;
                    returned.resolve();
                    Ok(SdkLoginResult {
                        api_key: credentials.api_key.clone(),
                        api_key_expires_at_ms: credentials.api_key_expires_at_ms,
                        email: credentials.email.clone(),
                    })
                })
                    as Pin<Box<dyn Future<Output = Result<SdkLoginResult, CursorSdkError>> + Send>>
            }) as LoginFn)
        });
        let auth = make_cursor_auth(CursorAuthOptions {
            instance_id: overrides
                .instance_id
                .unwrap_or("cursor-personal")
                .to_string(),
            display_name: "Personal Cursor".to_string(),
            enabled: overrides.enabled.unwrap_or(true),
            api_key: overrides.api_key.map(str::to_string),
            store: store.clone(),
            credential_binding: None,
            on_changed,
            login,
            log_warning: overrides.log_warning,
        });
        TestHarness {
            auth,
            store,
            complete,
            returned,
            credentials,
            changes,
            login_options,
        }
    }

    async fn wait_phase(auth: &CursorAuth, phase: &str, owner: &str) -> ProviderAuthState {
        let mut stream = Box::pin(auth.controller.subscribe(owner));
        while let Some(state) = stream.next().await {
            if state.phase == phase {
                return state;
            }
        }
        panic!("auth stream ended before phase {phase}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closes_sdk_sessions_and_interrupts_in_flight_credential_work_before_signing_out() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        let closed_session = Arc::new(AtomicBool::new(false));
        let closed_for_session = Arc::clone(&closed_session);
        harness
            .auth
            .with_access(move |session| {
                let closed_session = Arc::clone(&closed_for_session);
                session.on_close(move || closed_session.store(true, Ordering::SeqCst));
                async move { Ok::<&str, ProviderSetupError>("session") }
            })
            .await
            .unwrap();
        let closed_request = Arc::new(AtomicBool::new(false));
        let closed_for_request = Arc::clone(&closed_request);
        let acquired = Arc::new(Notify::new());
        let acquired_for_request = Arc::clone(&acquired);
        let auth_clone = harness.auth.clone();
        let request = tokio::spawn(async move {
            auth_clone
                .with_access(move |session| {
                    let closed_request = Arc::clone(&closed_for_request);
                    let acquired = Arc::clone(&acquired_for_request);
                    session.on_close(move || closed_request.store(true, Ordering::SeqCst));
                    async move {
                        acquired.notify_one();
                        std::future::pending::<Result<(), ProviderSetupError>>().await
                    }
                })
                .await
        });
        acquired.notified().await;
        harness
            .auth
            .controller
            .logout(|| async { Ok::<(), ProviderSetupError>(()) })
            .await
            .unwrap();
        assert!(closed_session.load(Ordering::SeqCst));
        assert!(closed_request.load(Ordering::SeqCst));
        assert!(request.await.unwrap().is_err());
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn completes_a_remote_browser_login_saves_its_key_and_refreshes_provider_status() {
        let harness = make_harness(HarnessOverrides::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_for_start = Arc::clone(&stopped);
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
        let starting = harness
            .auth
            .controller
            .start(
                "owner-client",
                Some(
                    async move {
                        tokio::task::yield_now().await;
                        stopped_for_start.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                    .boxed(),
                ),
            )
            .await
            .unwrap();
        let waiting = wait_phase(&harness.auth, "waiting", "owner-client").await;
        assert!(stopped.load(Ordering::SeqCst));
        assert_eq!(
            waiting.authorization_url.as_deref(),
            Some("https://cursor.com/loginDeepControl?challenge=test-challenge")
        );
        assert_eq!(waiting.flow_id, starting.flow_id);
        let options = harness
            .login_options
            .lock()
            .unwrap()
            .clone()
            .expect("login options");
        assert!(!options.open_browser);
        assert_eq!(
            harness
                .auth
                .controller
                .start("owner-client", None)
                .await
                .unwrap()
                .flow_id,
            starting.flow_id
        );
        assert!(harness.auth.require_api_key().await.is_err());
        harness.complete.resolve();
        let succeeded = wait_phase(&harness.auth, "succeeded", "owner-client").await;
        assert_eq!(succeeded.authorization_url, None);
        assert_eq!(harness.auth.require_api_key().await.unwrap(), "browser-key");
        assert_eq!(*harness.changes.lock().unwrap(), vec![true]);
        let serialized = serde_json::to_string(&succeeded).unwrap();
        assert!(!serialized.contains("browser-key"));
        assert_eq!(
            harness.store.load().await.unwrap(),
            Some(harness.credentials)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn keeps_the_login_link_private_to_its_owner_and_rejects_other_clients_mutations() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        let waiting = wait_phase(&harness.auth, "waiting", "owner-client").await;
        let foreign = wait_phase(&harness.auth, "waiting", "other-client").await;
        assert_eq!(foreign.flow_id, None);
        assert_eq!(foreign.authorization_url, None);
        assert_eq!(foreign.expires_at, None);
        assert!(
            harness
                .auth
                .controller
                .start("other-client", None)
                .await
                .is_err()
        );
        assert!(
            harness
                .auth
                .controller
                .cancel("other-client", waiting.flow_id.as_deref().unwrap())
                .await
                .is_err()
        );
        assert!(harness.auth.controller.complete("owner-client").is_err());
        assert_eq!(
            wait_phase(&harness.auth, "waiting", "owner-client")
                .await
                .authorization_url
                .as_deref(),
            Some("https://cursor.com/loginDeepControl?challenge=test-challenge")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn aborts_cancellation_and_ignores_a_late_successful_sdk_login() {
        let warnings: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let warnings_for_log = Arc::clone(&warnings);
        let harness = make_harness(HarnessOverrides {
            log_warning: Some(Arc::new(move |label, cause| {
                warnings_for_log
                    .lock()
                    .unwrap()
                    .push(format!("{label} {cause}"));
            })),
            ..HarnessOverrides::default()
        });
        harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        let waiting = wait_phase(&harness.auth, "waiting", "owner-client").await;
        let cancelled = harness
            .auth
            .controller
            .cancel("owner-client", waiting.flow_id.as_deref().unwrap())
            .await
            .unwrap();
        assert_eq!(cancelled.phase, "cancelled");
        assert_eq!(cancelled.authorization_url, None);
        let options = harness
            .login_options
            .lock()
            .unwrap()
            .clone()
            .expect("login options");
        assert!(options.signal.is_aborted());
        harness.complete.resolve();
        harness.returned.wait().await;
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
        assert!(harness.changes.lock().unwrap().is_empty());
        assert!(warnings.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closes_sdk_sessions_when_a_sign_in_is_cancelled_while_sessions_stop() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_for_session = Arc::clone(&closed);
        harness
            .auth
            .with_access(move |session| {
                let closed = Arc::clone(&closed_for_session);
                session.on_close(move || closed.store(true, Ordering::SeqCst));
                async move { Ok::<&str, ProviderSetupError>("session") }
            })
            .await
            .unwrap();
        let stopping = Arc::new(Notify::new());
        let stopping_for_start = Arc::clone(&stopping);
        let starting = harness
            .auth
            .controller
            .start(
                "owner-client",
                Some(
                    async move {
                        stopping_for_start.notify_one();
                        std::future::pending().await
                    }
                    .boxed(),
                ),
            )
            .await
            .unwrap();
        stopping.notified().await;
        assert!(!closed.load(Ordering::SeqCst));
        harness
            .auth
            .controller
            .cancel("owner-client", starting.flow_id.as_deref().unwrap())
            .await
            .unwrap();
        assert!(closed.load(Ordering::SeqCst));
        assert!(!harness.auth.controller.is_changing_credentials());
        assert!(harness.login_options.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_sign_out_whose_caller_goes_away_still_ends() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        let (stopped, stopping) = tokio::sync::oneshot::channel::<()>();
        let mut leaving = Box::pin(harness.auth.controller.logout(|| async {
            let _ = stopping.await;
            Ok(())
        }));
        assert!(futures::poll!(&mut leaving).is_pending());
        tokio::task::yield_now().await;
        assert!(harness.auth.controller.is_changing_credentials());
        drop(leaving);
        stopped.send(()).unwrap();
        wait_phase(&harness.auth, "idle", "owner-client").await;
        while harness.auth.controller.is_changing_credentials() {
            tokio::task::yield_now().await;
        }
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_cancel_waits_for_sdk_sessions_that_are_already_closing() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        let closing = Arc::new(Notify::new());
        let closing_for_session = Arc::clone(&closing);
        let session = harness
            .auth
            .with_access(move |session| async move {
                session.add_finalizer(move || {
                    async move {
                        closing_for_session.notify_one();
                        let _ = released.await;
                    }
                    .boxed()
                });
                Ok::<_, ProviderSetupError>(session)
            })
            .await
            .unwrap();
        let starting = harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        closing.notified().await;
        let mut cancel = Box::pin(
            harness
                .auth
                .controller
                .cancel("owner-client", starting.flow_id.as_deref().unwrap()),
        );
        for _ in 0..20 {
            assert!(futures::poll!(&mut cancel).is_pending());
            tokio::task::yield_now().await;
        }
        release.send(()).unwrap();
        cancel.await.unwrap();
        session.closed().await;
        assert!(!harness.auth.controller.is_changing_credentials());
    }

    #[tokio::test]
    async fn a_panic_while_sessions_stop_ends_the_sign_in_and_the_sign_out() {
        let harness = make_harness(HarnessOverrides::default());
        let panics = || async { std::panic::resume_unwind(Box::new("boom")) };
        let controller = &harness.auth.controller;
        controller
            .start("owner-client", Some(panics().boxed()))
            .await
            .unwrap();
        let failed = wait_phase(&harness.auth, "failed", "owner-client").await;
        assert_eq!(failed.message.as_deref(), Some(LOGIN_FAILED));
        let error = controller.logout(panics).await.unwrap_err();
        assert_eq!(error.detail, "Cursor sign-out failed. Try again.");
        assert!(!controller.is_changing_credentials());
    }

    #[tokio::test]
    async fn a_panic_while_a_sign_in_is_verified_clears_its_key() {
        let harness = make_harness(HarnessOverrides {
            on_changed: Some(Arc::new(|_| {
                async { std::panic::resume_unwind(Box::new("boom")) }.boxed()
            })),
            ..HarnessOverrides::default()
        });
        let controller = &harness.auth.controller;
        controller.start("owner-client", None).await.unwrap();
        wait_phase(&harness.auth, "waiting", "owner-client").await;
        harness.complete.resolve();
        let failed = wait_phase(&harness.auth, "failed", "owner-client").await;
        assert_eq!(failed.message.as_deref(), Some(LOGIN_FAILED));
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_sign_in_whose_sessions_never_stop_expires() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .auth
            .controller
            .start("owner-client", Some(std::future::pending().boxed()))
            .await
            .unwrap();
        let failed = wait_phase(&harness.auth, "failed", "owner-client").await;
        assert_eq!(
            failed.message.as_deref(),
            Some("Cursor sign-in expired. Start sign-in again.")
        );
        assert!(!harness.auth.controller.is_changing_credentials());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn discards_a_credential_rejected_by_verification_and_permits_a_fresh_login() {
        let rejected = Arc::new(AtomicBool::new(true));
        let rejected_for_change = Arc::clone(&rejected);
        let rejection_message = "Cursor needs a paid plan to run in Ortres. Upgrade this account or sign in with a different one.";
        let harness = make_harness(HarnessOverrides {
            on_changed: Some(Arc::new(move |signed_in| {
                if signed_in && rejected_for_change.load(Ordering::SeqCst) {
                    let error = ProviderSetupError {
                        instance_id: "cursor-personal".to_string(),
                        operation: "start".to_string(),
                        detail: rejection_message.to_string(),
                        cause: None,
                    };
                    return std::future::ready(Err(error)).boxed();
                }
                std::future::ready(Ok(())).boxed()
            })),
            ..HarnessOverrides::default()
        });
        harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        wait_phase(&harness.auth, "waiting", "owner-client").await;
        harness.complete.resolve();
        let failed = wait_phase(&harness.auth, "failed", "owner-client").await;
        assert_eq!(failed.message.as_deref(), Some(rejection_message));
        assert_eq!(harness.store.load().await.unwrap(), None);
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
        assert!(harness.auth.require_api_key().await.is_err());
        rejected.store(false, Ordering::SeqCst);
        harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        wait_phase(&harness.auth, "succeeded", "owner-client").await;
        assert_eq!(harness.auth.require_api_key().await.unwrap(), "browser-key");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shows_a_fixed_reason_when_browser_login_fails_and_logs_the_sdk_cause() {
        let warnings: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let warnings_for_log = Arc::clone(&warnings);
        let sdk_message = "Login succeeded, but creating an SDK API key failed: [permission_denied] user API keys are disabled for this team (your team's settings may restrict user API keys — ask a team admin, or pass an existing API key directly)";
        let sdk_message_for_login = sdk_message.to_string();
        let harness = make_harness(HarnessOverrides {
            login: Some(Arc::new(move |_options: SdkLoginOptions| {
                let sdk_message = sdk_message_for_login.clone();
                Box::pin(async move {
                    Err(CursorSdkError {
                        message: sdk_message,
                        kind: Some(CursorSdkErrorKind::AuthenticationError),
                        class: Some(CursorSdkErrorKind::AuthenticationError),
                    })
                })
                    as Pin<Box<dyn Future<Output = Result<SdkLoginResult, CursorSdkError>> + Send>>
            }) as LoginFn),
            log_warning: Some(Arc::new(move |label, cause| {
                warnings_for_log
                    .lock()
                    .unwrap()
                    .push(format!("{label}: {cause}"));
            })),
            ..HarnessOverrides::default()
        });
        harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        let failed = wait_phase(&harness.auth, "failed", "owner-client").await;
        let message = failed.message.unwrap_or_default();
        assert!(message.contains("could not create an API key"));
        assert!(!message.contains("permission_denied"));
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
        let warnings = warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(sdk_message));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn keeps_the_stores_error_as_the_cause_of_a_failed_sign_out() {
        let harness = make_harness(HarnessOverrides::default());
        *harness.store.clear_error.lock().unwrap() = Some("keychain is locked");
        let error = harness
            .auth
            .controller
            .logout(|| async { Ok::<(), ProviderSetupError>(()) })
            .await
            .unwrap_err();
        assert_eq!(error.operation, "logout");
        assert_eq!(
            error.detail,
            "Could not clear the Cursor sign-in. Try again."
        );
        assert_eq!(
            error.cause.as_deref(),
            Some(&json!({ "name": "Error", "message": "keychain is locked" }))
        );
        assert!(harness.changes.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn clears_only_this_instances_credential_after_its_sessions_stop() {
        let harness = make_harness(HarnessOverrides::default());
        let other = make_harness(HarnessOverrides {
            instance_id: Some("cursor-work"),
            ..HarnessOverrides::default()
        });
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        other
            .store
            .save(StoredSdkCredentials {
                api_key: "other-key".to_string(),
                ..other.credentials.clone()
            })
            .await
            .unwrap();
        let auth_for_stop = harness.auth.clone();
        let state = harness
            .auth
            .controller
            .logout(move || async move {
                assert_eq!(
                    auth_for_stop.read_api_key().await.unwrap().as_deref(),
                    Some("browser-key")
                );
                assert!(auth_for_stop.require_api_key().await.is_err());
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(state.message.as_deref(), Some("Signed out of Cursor."));
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
        assert_eq!(other.auth.require_api_key().await.unwrap(), "other-key");
        assert_eq!(*harness.changes.lock().unwrap(), vec![false]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancels_a_pending_sign_in_on_logout_without_saving_its_eventual_key() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .auth
            .controller
            .start("owner-client", None)
            .await
            .unwrap();
        wait_phase(&harness.auth, "waiting", "owner-client").await;
        harness
            .auth
            .controller
            .logout(|| async { Ok::<(), ProviderSetupError>(()) })
            .await
            .unwrap();
        let options = harness
            .login_options
            .lock()
            .unwrap()
            .clone()
            .expect("login options");
        assert!(options.signal.is_aborted());
        harness.complete.resolve();
        harness.returned.wait().await;
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn retains_credentials_if_sessions_cannot_be_stopped_for_logout() {
        let harness = make_harness(HarnessOverrides::default());
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        let result = harness
            .auth
            .controller
            .logout(|| async {
                Err(ProviderSetupError {
                    instance_id: "cursor-personal".to_string(),
                    operation: "stop".to_string(),
                    detail: "Unable to stop sessions".to_string(),
                    cause: None,
                })
            })
            .await;
        assert!(result.is_err());
        assert_eq!(harness.auth.require_api_key().await.unwrap(), "browser-key");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn prefers_explicit_api_keys_and_prevents_browser_login_from_silently_overriding_them() {
        let harness = make_harness(HarnessOverrides {
            api_key: Some(" explicit-key "),
            ..HarnessOverrides::default()
        });
        harness
            .store
            .save(harness.credentials.clone())
            .await
            .unwrap();
        assert_eq!(
            harness.auth.require_api_key().await.unwrap(),
            "explicit-key"
        );
        assert!(
            harness
                .auth
                .controller
                .start("owner-client", None)
                .await
                .is_err()
        );
        assert!(
            harness
                .auth
                .controller
                .logout(|| async { Ok::<(), ProviderSetupError>(()) })
                .await
                .is_err()
        );
        assert_eq!(
            harness
                .login_options
                .lock()
                .unwrap()
                .as_ref()
                .map(|options| options.open_browser),
            None
        );
        assert_eq!(
            harness
                .store
                .load()
                .await
                .unwrap()
                .map(|credentials| credentials.api_key),
            Some("browser-key".to_string())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ignores_expired_browser_credentials_and_rejects_disabled_sign_in() {
        let harness = make_harness(HarnessOverrides {
            enabled: Some(false),
            ..HarnessOverrides::default()
        });
        harness
            .store
            .save(StoredSdkCredentials {
                api_key_expires_at_ms: Some(0.0),
                ..harness.credentials.clone()
            })
            .await
            .unwrap();
        assert_eq!(harness.auth.read_api_key().await.unwrap(), None);
        assert!(
            harness
                .auth
                .controller
                .start("owner-client", None)
                .await
                .is_err()
        );
    }

    fn _unused_json() -> serde_json::Value {
        json!({})
    }
}
