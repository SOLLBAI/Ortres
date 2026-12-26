//! The live sessions, and what one session is made of.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2UnloadThreadInput,
};
use serde_json::Value;
use tokio::sync::watch;

use super::event_subscribers::EventSubscribers;
use super::exposed_runtime::ExposedRuntime;
use super::fibers::Fiber;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A JavaScript `Map` with string keys: it iterates in the order its keys were first added.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct OrderedMap<V>(Vec<(String, V)>);

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> OrderedMap<V> {
    pub(super) fn get(&self, key: &str) -> Option<&V> {
        (self.0.iter()).find_map(|(name, value)| (name == key).then_some(value))
    }

    pub(super) fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        (self.0.iter_mut()).find_map(|(name, value)| (name == key).then_some(value))
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// `set`: a key that is already there keeps its place.
    pub(super) fn insert(&mut self, key: &str, value: V) -> Option<V> {
        match self.get_mut(key) {
            Some(current) => Some(std::mem::replace(current, value)),
            None => {
                self.0.push((key.to_owned(), value));
                None
            }
        }
    }

    pub(super) fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.0.iter().position(|(name, _)| name == key)?;
        Some(self.0.remove(index).1)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(key, value)| (key.as_str(), value))
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &str> {
        self.iter().map(|(key, _)| key)
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// `runtime` with the `scope` it lives in. This holds the only lasting reference to the adapter's
/// runtime: most adapters end a session when it is dropped, so nobody else may keep one.
///
/// Compare two sessions with `Arc::ptr_eq`, as TypeScript compares `entry.runtime`.
pub(super) struct SessionRuntime {
    pub(super) instance_id: String,
    pub(super) driver: String,
    pub(super) provider_session_id: String,
    runtime: Mutex<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>>,
    /// `runtime.providerSession` as it was last seen, for after the release.
    provider_session: Mutex<Value>,
    /// `sessionClosed`: true once the adapter's own clean-up is over.
    closed: watch::Sender<bool>,
}

impl SessionRuntime {
    pub(super) fn new(runtime: Arc<dyn ProviderAdapterV2SessionRuntime>) -> Arc<Self> {
        Arc::new(Self {
            instance_id: runtime.instance_id().to_owned(),
            driver: runtime.driver().to_owned(),
            provider_session_id: runtime.provider_session_id().to_owned(),
            provider_session: Mutex::new(runtime.provider_session().clone()),
            runtime: Mutex::new(Some(runtime)),
            closed: watch::Sender::new(false),
        })
    }

    /// Asks the adapter's runtime; `None` once the session was released. A call returns its future
    /// from here and awaits it outside, so that no call in flight keeps the runtime alive.
    pub(super) fn with<T>(
        &self,
        ask: impl FnOnce(&dyn ProviderAdapterV2SessionRuntime) -> T,
    ) -> Option<T> {
        let runtime = lock(&self.runtime).clone()?;
        Some(ask(&*runtime))
    }

    /// `runtime.providerSession`.
    pub(super) fn provider_session(&self) -> Value {
        if let Some(live) = self.with(|runtime| runtime.provider_session().clone()) {
            *lock(&self.provider_session) = live;
        }
        lock(&self.provider_session).clone()
    }

    /// `providerSession.capabilities.turns.supportsNativeResume === true`.
    pub(super) fn supports_native_resume(&self) -> bool {
        self.provider_session()["capabilities"]["turns"]["supportsNativeResume"] == true
    }

    pub(super) fn shared_process_key(&self) -> Option<String> {
        self.with(|runtime| runtime.shared_process_key().map(str::to_owned))
            .flatten()
    }

    /// `unloadThread !== undefined`.
    pub(super) fn can_unload_thread(&self, provider_thread: &Value) -> bool {
        let input = ProviderAdapterV2UnloadThreadInput {
            provider_thread: provider_thread.clone(),
            archive: None,
        };
        self.with(|runtime| runtime.unload_thread(input).is_some()) == Some(true)
    }

    /// `Scope.close(entry.scope)`: ends the provider, then lets the event pump stop, which has
    /// drained the shutdown events by then.
    pub(super) async fn close(&self) {
        let _ended = SessionEnd(self);
        let closing = self.with(|runtime| runtime.close()).flatten();
        if let Some(closing) = closing {
            closing.await;
        }
        self.provider_session();
    }

    /// `Deferred.await(sessionClosed)`.
    pub(super) fn closed(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut closed = self.closed.subscribe();
        async move {
            let _ = closed.wait_for(|closed| *closed).await;
        }
    }
}

/// The rest of a session's `close`, also when the adapter's own clean-up panics: a run can still
/// hold the session, and the event pump waits for the end.
struct SessionEnd<'a>(&'a SessionRuntime);

impl Drop for SessionEnd<'_> {
    fn drop(&mut self) {
        let runtime = lock(&self.0.runtime).take();
        drop(runtime);
        self.0.closed.send_replace(true);
    }
}

/// `IdleTimer`, shared by every copy of the entry, so activity re-arms it without a change to the
/// session. Its lock may be taken inside the lock of the sessions, never the other way round.
pub(super) struct IdleTimer(Mutex<IdleTimerState>);

#[derive(Debug, Default)]
pub(super) struct IdleTimerState {
    /// Bumped by every activity; an idle release only proceeds for the generation it observed.
    pub(super) generation: u64,
    pub(super) deadline_ms: i64,
    /// Last open or activity: a session between its open and its first turn looks idle but is not.
    pub(super) active_at_ms: i64,
    /// One sleeper per session that wakes at the deadline; activity moves the deadline, not the
    /// fiber.
    pub(super) fiber: Option<Fiber>,
}

impl IdleTimer {
    pub(super) fn new(active_at_ms: i64) -> Arc<Self> {
        Arc::new(Self(Mutex::new(IdleTimerState {
            active_at_ms,
            ..Default::default()
        })))
    }

    pub(super) fn with<T>(&self, change: impl FnOnce(&mut IdleTimerState) -> T) -> T {
        change(&mut lock(&self.0))
    }

    pub(super) fn generation(&self) -> u64 {
        self.with(|idle| idle.generation)
    }

    pub(super) fn active_at_ms(&self) -> i64 {
        self.with(|idle| idle.active_at_ms)
    }

    /// `cancelIdleTimer`.
    pub(super) async fn cancel(&self) {
        let fiber = self.with(|idle| idle.fiber.take());
        if let Some(fiber) = fiber {
            fiber.interrupt().await;
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct IdleThreadUnload {
    pub(super) thread_id: String,
    pub(super) provider_thread: Value,
    pub(super) generation: u64,
    pub(super) fiber: Option<Fiber>,
}

/// `boolean | null | undefined`: what a session or thread was loaded with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinkedEnvironments {
    /// `undefined`: MCP refresh is not configured.
    NotConfigured,
    /// `null`: the settings could not be read.
    Unknown,
    Enabled(bool),
}

/// A snapshot of a live session. Read [`Sessions`] again after every `await` for what can change.
#[derive(Clone)]
pub(super) struct LiveSessionEntry {
    /// Bumped by every change, to tell this copy from a later one of the same session.
    pub(super) revision: u64,
    /// In the order they attached.
    pub(super) attached_thread_ids: Vec<String>,
    pub(super) loaded_provider_thread_key_by_thread: OrderedMap<String>,
    pub(super) opened_with_linked_environments: LinkedEnvironments,
    /// Never holds [`LinkedEnvironments::NotConfigured`].
    pub(super) linked_environments_by_thread: OrderedMap<LinkedEnvironments>,
    /// Scope revocation to recorded credential ids so superseded sessions cannot revoke
    /// replacements opened before detach.
    pub(super) mcp_credential_id_by_thread: OrderedMap<String>,
    pub(super) supports_multiple_provider_threads: bool,
    /// With `scope`.
    pub(super) runtime: Arc<SessionRuntime>,
    pub(super) exposed_runtime: Arc<ExposedRuntime>,
    pub(super) event_subscribers: Arc<EventSubscribers>,
    /// `Semaphore.make(1)`.
    pub(super) request_event_permit: Arc<tokio::sync::Mutex<()>>,
    pub(super) idle: Arc<IdleTimer>,
    pub(super) busy_turns: HashSet<String>,
    pub(super) pinned_since_ms: Option<i64>,
    /// Keyed by native thread: a fresh session leaves the replaced one to unload on its own timer.
    pub(super) idle_thread_unloads: OrderedMap<IdleThreadUnload>,
}

impl LiveSessionEntry {
    pub(super) fn is_attached(&self, thread_id: &str) -> bool {
        self.attached_thread_ids.iter().any(|id| id == thread_id)
    }

    pub(super) fn is_same_session(&self, runtime: &Arc<SessionRuntime>) -> bool {
        Arc::ptr_eq(&self.runtime, runtime)
    }
}

/// `sessions`, by provider session id. Its lock is never held across an `await`, and the closures
/// that run under it take no other lock than that of an [`IdleTimer`].
#[derive(Default)]
pub(super) struct Sessions(Mutex<OrderedMap<LiveSessionEntry>>);

impl Sessions {
    pub(super) fn get(&self, provider_session_id: &str) -> Option<LiveSessionEntry> {
        lock(&self.0).get(provider_session_id).cloned()
    }

    pub(super) fn contains(&self, provider_session_id: &str) -> bool {
        lock(&self.0).contains(provider_session_id)
    }

    pub(super) fn values(&self) -> Vec<LiveSessionEntry> {
        lock(&self.0).values().cloned().collect()
    }

    pub(super) fn insert(&self, entry: LiveSessionEntry) {
        let id = entry.runtime.provider_session_id.clone();
        lock(&self.0).insert(&id, entry);
    }

    /// `Ref.modify(sessions, …)` of one entry; `None` when the session is not live. Decide inside
    /// `change` what an earlier read of the entry suggested.
    pub(super) fn update<T>(
        &self,
        provider_session_id: &str,
        change: impl FnOnce(&mut LiveSessionEntry) -> T,
    ) -> Option<T> {
        let mut sessions = lock(&self.0);
        let entry = sessions.get_mut(provider_session_id)?;
        entry.revision += 1;
        Some(change(entry))
    }

    /// [`Self::update`], only while the session is still this one and not a replacement under its
    /// id.
    pub(super) fn update_same<T>(
        &self,
        runtime: &Arc<SessionRuntime>,
        change: impl FnOnce(&mut LiveSessionEntry) -> T,
    ) -> Option<T> {
        let mut sessions = lock(&self.0);
        let entry = sessions.get_mut(&runtime.provider_session_id)?;
        if !entry.is_same_session(runtime) {
            return None;
        }
        entry.revision += 1;
        Some(change(entry))
    }

    pub(super) fn modify<T>(
        &self,
        change: impl FnOnce(&mut OrderedMap<LiveSessionEntry>) -> T,
    ) -> T {
        change(&mut lock(&self.0))
    }

    /// Lets go of every session without its records, for a service that is dropped.
    pub(super) fn abandon(&self) {
        let sessions = std::mem::take(&mut *lock(&self.0));
        drop(sessions);
    }
}
