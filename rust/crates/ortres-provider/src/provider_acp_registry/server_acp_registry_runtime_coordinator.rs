#![allow(dead_code)]
//! Ported from `packages/provider-acp-registry/src/server/AcpRegistryRuntimeCoordinator.ts`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::sync::{Semaphore, mpsc, watch};

use crate::claude_result_failure::iso_from_epoch_ms;

/// Providers advertise these command and skill lists for one runtime instance.
#[derive(Debug, Clone, PartialEq)]
pub struct AvailableCommandsUpdate {
    pub instance_id: String,
    pub commands: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveConfigurationUpdate {
    pub instance_id: String,
    pub configuration: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UrlAuthActionUpdate {
    pub instance_id: String,
    pub action: Option<Value>,
}

pub const URL_AUTH_ACTION_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub struct PendingUrlAuthAction {
    pub action: Value,
    pub consent: watch::Sender<Option<bool>>,
    pub expires_at: SystemTime,
    id: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

struct UpdateBus<T: Clone> {
    subscribers: Mutex<Vec<mpsc::UnboundedSender<T>>>,
}

impl<T: Clone> UpdateBus<T> {
    fn new() -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
        }
    }

    fn subscribe(&self) -> mpsc::UnboundedReceiver<T> {
        let (sender, receiver) = mpsc::unbounded_channel();
        lock(&self.subscribers).push(sender);
        receiver
    }

    fn publish(&self, value: T) {
        lock(&self.subscribers).retain(|sender| sender.send(value.clone()).is_ok());
    }
}

type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

struct Inner {
    foreground_starts: UpdateBus<String>,
    active_foreground_counts: Mutex<HashMap<String, usize>>,
    foreground_ends: watch::Sender<()>,
    available_commands_updates: UpdateBus<AvailableCommandsUpdate>,
    available_commands_by_instance: Mutex<HashMap<String, Value>>,
    live_configuration_updates: UpdateBus<LiveConfigurationUpdate>,
    live_configuration_by_instance: Mutex<HashMap<String, Value>>,
    url_auth_action_updates: UpdateBus<UrlAuthActionUpdate>,
    pending_url_auth_actions: Mutex<HashMap<String, PendingUrlAuthAction>>,
    url_auth_action_permit: Semaphore,
    session_mutation_permit: Semaphore,
    started_agent_ids: Mutex<HashSet<String>>,
    first_startup_permits: Mutex<HashMap<String, Arc<Semaphore>>>,
    now: Clock,
    next_pending_id: AtomicU64,
}

struct ForegroundCountGuard {
    inner: Arc<Inner>,
    agent_id: String,
}

impl Drop for ForegroundCountGuard {
    fn drop(&mut self) {
        let mut counts = lock(&self.inner.active_foreground_counts);
        if let Some(count) = counts.get_mut(&self.agent_id) {
            if *count <= 1 {
                counts.remove(&self.agent_id);
            } else {
                *count -= 1;
            }
        }
        drop(counts);
        self.inner.foreground_ends.send_replace(());
    }
}

struct PendingCleanupGuard {
    inner: Arc<Inner>,
    instance_id: String,
    pending_id: u64,
}

impl Drop for PendingCleanupGuard {
    fn drop(&mut self) {
        let mut pending = lock(&self.inner.pending_url_auth_actions);
        if pending
            .get(&self.instance_id)
            .is_some_and(|item| item.id == self.pending_id)
        {
            pending.remove(&self.instance_id);
            self.inner
                .url_auth_action_updates
                .publish(UrlAuthActionUpdate {
                    instance_id: self.instance_id.clone(),
                    action: None,
                });
        }
    }
}

#[derive(Clone)]
pub struct AcpRegistryRuntimeCoordinator {
    inner: Arc<Inner>,
}

fn iso_from_system_time(time: SystemTime) -> String {
    let millis = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    iso_from_epoch_ms(millis)
}

async fn with_first_startup_alone<A, E, F, Fut>(
    inner: &Arc<Inner>,
    agent_id: &str,
    effect: F,
) -> Result<A, E>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<A, E>>,
{
    if lock(&inner.started_agent_ids).contains(agent_id) {
        return effect().await;
    }
    let permit = {
        let mut permits = lock(&inner.first_startup_permits);
        Arc::clone(
            permits
                .entry(agent_id.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(1))),
        )
    };
    let permit_guard = match permit.acquire().await {
        Ok(guard) => guard,
        Err(_) => return effect().await,
    };
    if lock(&inner.started_agent_ids).contains(agent_id) {
        drop(permit_guard);
        return effect().await;
    }
    let result = effect().await;
    if result.is_ok() {
        lock(&inner.started_agent_ids).insert(agent_id.to_owned());
    }
    drop(permit_guard);
    result
}

impl AcpRegistryRuntimeCoordinator {
    fn from_clock(now: Clock) -> Self {
        Self {
            inner: Arc::new(Inner {
                foreground_starts: UpdateBus::new(),
                active_foreground_counts: Mutex::new(HashMap::new()),
                foreground_ends: watch::Sender::new(()),
                available_commands_updates: UpdateBus::new(),
                available_commands_by_instance: Mutex::new(HashMap::new()),
                live_configuration_updates: UpdateBus::new(),
                live_configuration_by_instance: Mutex::new(HashMap::new()),
                url_auth_action_updates: UpdateBus::new(),
                pending_url_auth_actions: Mutex::new(HashMap::new()),
                url_auth_action_permit: Semaphore::new(1),
                session_mutation_permit: Semaphore::new(1),
                started_agent_ids: Mutex::new(HashSet::new()),
                first_startup_permits: Mutex::new(HashMap::new()),
                now,
                next_pending_id: AtomicU64::new(0),
            }),
        }
    }

    // Agents such as Kilo migrate their own database on startup, and two processes
    // migrating at once crash (SOLLBAI/Ortres#1042), so a team's members start one at a
    // time until one start has succeeded; after that they start in parallel.
    pub async fn with_foreground_startup<A, E, F, Fut>(
        &self,
        agent_id: &str,
        effect: F,
    ) -> Result<A, E>
    where
        A: Send + 'static,
        E: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
    {
        {
            let mut counts = lock(&self.inner.active_foreground_counts);
            *counts.entry(agent_id.to_owned()).or_insert(0) += 1;
        }
        let guard = ForegroundCountGuard {
            inner: Arc::clone(&self.inner),
            agent_id: agent_id.to_owned(),
        };
        self.inner.foreground_starts.publish(agent_id.to_owned());
        let result = with_first_startup_alone(&self.inner, agent_id, effect).await;
        drop(guard);
        result
    }

    pub async fn run_background_probe<A, E, F, Fut>(
        &self,
        agent_id: &str,
        effect: F,
    ) -> Result<Option<A>, E>
    where
        A: Send + 'static,
        E: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
    {
        // Subscribe first so foreground starts cannot slip between the state check and probe.
        let mut subscription = self.inner.foreground_starts.subscribe();
        if lock(&self.inner.active_foreground_counts).contains_key(agent_id) {
            return Ok(None);
        }
        let effect_future = effect();
        tokio::pin!(effect_future);
        loop {
            tokio::select! {
                result = &mut effect_future => return result.map(Some),
                message = subscription.recv() => match message {
                    Some(candidate) if candidate.as_str() == agent_id => return Ok(None),
                    Some(_) => {}
                    None => return Ok(None),
                },
            }
        }
    }

    /// Has no counterpart in Node, where a probe that gave way is lost until the next refresh, and
    /// until then the agent seems to support no sessions.
    pub async fn run_background_probe_between_startups<A, E, F, Fut>(
        &self,
        agent_id: &str,
        effect: F,
    ) -> Result<A, E>
    where
        A: Send + 'static,
        E: Send + 'static,
        F: Fn() -> Fut + Clone + Send + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
    {
        let mut ends = self.inner.foreground_ends.subscribe();
        loop {
            if let Some(probed) = self.run_background_probe(agent_id, effect.clone()).await? {
                return Ok(probed);
            }
            // The sender lives as long as `self`.
            let _ = ends
                .wait_for(|()| !lock(&self.inner.active_foreground_counts).contains_key(agent_id))
                .await;
        }
    }

    pub async fn with_session_mutation<A, E, F, Fut>(&self, effect: F) -> Result<A, E>
    where
        A: Send + 'static,
        E: Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<A, E>> + Send + 'static,
    {
        let permit = self.inner.session_mutation_permit.acquire().await.ok();
        let result = effect().await;
        drop(permit);
        result
    }

    pub async fn clear_available_commands(&self, instance_id: &str) {
        lock(&self.inner.available_commands_by_instance).remove(instance_id);
    }

    pub async fn publish_available_commands(&self, instance_id: &str, commands: Value) {
        let mut commands_by_instance = lock(&self.inner.available_commands_by_instance);
        commands_by_instance.insert(instance_id.to_owned(), commands.clone());
        self.inner
            .available_commands_updates
            .publish(AvailableCommandsUpdate {
                instance_id: instance_id.to_owned(),
                commands,
            });
    }

    pub async fn get_available_commands(&self, instance_id: &str) -> Option<Value> {
        lock(&self.inner.available_commands_by_instance)
            .get(instance_id)
            .cloned()
    }

    pub async fn watch_available_commands<F, Fut>(&self, instance_id: &str, on_update: F)
    where
        F: Fn(Value) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        // Subscribe before reading to avoid missing publications.
        let (mut subscription, current) = {
            let commands_by_instance = lock(&self.inner.available_commands_by_instance);
            let subscription = self.inner.available_commands_updates.subscribe();
            let current = commands_by_instance.get(instance_id).cloned();
            (subscription, current)
        };
        if let Some(commands) = current {
            on_update(commands).await;
        }
        while let Some(update) = subscription.recv().await {
            if update.instance_id == instance_id {
                on_update(update.commands).await;
            }
        }
    }

    pub async fn clear_live_configuration(&self, instance_id: &str) {
        lock(&self.inner.live_configuration_by_instance).remove(instance_id);
    }

    pub async fn publish_live_configuration(&self, instance_id: &str, configuration: Value) {
        let mut configuration_by_instance = lock(&self.inner.live_configuration_by_instance);
        configuration_by_instance.insert(instance_id.to_owned(), configuration.clone());
        self.inner
            .live_configuration_updates
            .publish(LiveConfigurationUpdate {
                instance_id: instance_id.to_owned(),
                configuration,
            });
    }

    pub async fn get_live_configuration(&self, instance_id: &str) -> Option<Value> {
        lock(&self.inner.live_configuration_by_instance)
            .get(instance_id)
            .cloned()
    }

    pub async fn watch_live_configuration<F, Fut>(&self, instance_id: &str, on_update: F)
    where
        F: Fn(Value) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (mut subscription, current) = {
            let configuration_by_instance = lock(&self.inner.live_configuration_by_instance);
            let subscription = self.inner.live_configuration_updates.subscribe();
            let current = configuration_by_instance.get(instance_id).cloned();
            (subscription, current)
        };
        if let Some(configuration) = current {
            on_update(configuration).await;
        }
        while let Some(update) = subscription.recv().await {
            if update.instance_id == instance_id {
                on_update(update.configuration).await;
            }
        }
    }

    pub async fn request_url_authentication(&self, instance_id: &str, action: Value) -> bool {
        let pending_id = self.inner.next_pending_id.fetch_add(1, Ordering::SeqCst);
        let (consent, mut consent_receiver) = watch::channel::<Option<bool>>(None);
        let now = (self.inner.now)();
        let expires_at = now + URL_AUTH_ACTION_TTL;
        let mut published_action = action;
        if let Some(object) = published_action.as_object_mut() {
            object.insert(
                "createdAt".to_owned(),
                Value::String(iso_from_system_time(now)),
            );
            object.insert(
                "expiresAt".to_owned(),
                Value::String(iso_from_system_time(expires_at)),
            );
        }
        let _cleanup = PendingCleanupGuard {
            inner: Arc::clone(&self.inner),
            instance_id: instance_id.to_owned(),
            pending_id,
        };
        let permit = self.inner.url_auth_action_permit.acquire().await.ok();
        {
            let mut pending = lock(&self.inner.pending_url_auth_actions);
            let previous = pending.insert(
                instance_id.to_owned(),
                PendingUrlAuthAction {
                    action: published_action.clone(),
                    consent: consent.clone(),
                    expires_at,
                    id: pending_id,
                },
            );
            if let Some(previous) = previous {
                let _ = previous.consent.send_replace(Some(false));
            }
            self.inner
                .url_auth_action_updates
                .publish(UrlAuthActionUpdate {
                    instance_id: instance_id.to_owned(),
                    action: Some(published_action),
                });
        }
        drop(permit);
        tokio::time::timeout(URL_AUTH_ACTION_TTL, async {
            match consent_receiver.wait_for(|value| value.is_some()).await {
                Ok(value) => (*value).unwrap_or(false),
                Err(_) => false,
            }
        })
        .await
        .unwrap_or(false)
    }

    pub async fn accept_url_authentication(&self, input: &Value) -> bool {
        self.settle_url_authentication(input, true)
    }

    /// Has no counterpart in Node, where only a later action or the expiry declines one: ortresd
    /// asks Node for the consent, and Node may answer no.
    pub fn decline_url_authentication(&self, input: &Value) -> bool {
        self.settle_url_authentication(input, false)
    }

    fn settle_url_authentication(&self, input: &Value, accepted: bool) -> bool {
        let instance_id = input
            .get("instanceId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let elicitation_id = input
            .get("elicitationId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let pending = lock(&self.inner.pending_url_auth_actions)
            .get(instance_id)
            .cloned();
        let Some(pending) = pending else {
            return false;
        };
        if pending.action.get("elicitationId").and_then(Value::as_str) != Some(elicitation_id) {
            return false;
        }
        if (self.inner.now)() >= pending.expires_at {
            let _ = pending.consent.send_replace(Some(false));
            return false;
        }
        pending.consent.send_replace(Some(accepted)).is_none()
    }

    pub async fn get_url_auth_action(&self, instance_id: &str) -> Option<Value> {
        lock(&self.inner.pending_url_auth_actions)
            .get(instance_id)
            .map(|pending| pending.action.clone())
    }

    pub async fn watch_url_auth_action<F, Fut>(&self, instance_id: &str, on_update: F)
    where
        F: Fn(Option<Value>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (mut subscription, current) = {
            let pending = lock(&self.inner.pending_url_auth_actions);
            let subscription = self.inner.url_auth_action_updates.subscribe();
            let current = pending
                .get(instance_id)
                .map(|pending| pending.action.clone());
            (subscription, current)
        };
        if let Some(action) = current {
            on_update(Some(action)).await;
        }
        while let Some(update) = subscription.recv().await {
            if update.instance_id == instance_id {
                on_update(update.action).await;
            }
        }
    }
}

pub fn make() -> AcpRegistryRuntimeCoordinator {
    AcpRegistryRuntimeCoordinator::from_clock(Arc::new(SystemTime::now))
}

pub fn layer() -> AcpRegistryRuntimeCoordinator {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use test_helpers::*;
    use tokio::sync::Notify;

    use super::*;

    mod test_helpers {
        use std::time::UNIX_EPOCH;

        use super::*;

        pub fn test_coordinator() -> AcpRegistryRuntimeCoordinator {
            AcpRegistryRuntimeCoordinator::from_clock(Arc::new(|| UNIX_EPOCH))
        }

        pub fn lock_vec<T>(mutex: &Mutex<Vec<T>>) -> MutexGuard<'_, Vec<T>> {
            mutex.lock().unwrap()
        }

        pub fn lock_bool(flag: &AtomicBool) -> bool {
            flag.load(Ordering::SeqCst)
        }

        pub fn set_bool(flag: &AtomicBool, value: bool) {
            flag.store(value, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn starts_an_agents_processes_one_at_a_time_until_one_start_succeeds() {
        let coordinator = test_coordinator();
        let started = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let first_started = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());
        let coordinator_first = coordinator.clone();
        let started_first = Arc::clone(&started);
        let first_started_first = Arc::clone(&first_started);
        let release_first_first = Arc::clone(&release_first);
        let first = tokio::spawn(async move {
            coordinator_first
                .with_foreground_startup("kilo", move || async move {
                    lock_vec(&started_first).push("first");
                    first_started_first.notify_one();
                    release_first_first.notified().await;
                    Err::<(), &'static str>("migration race")
                })
                .await
        });
        first_started.notified().await;

        let second_started = Arc::new(Notify::new());
        let release_second = Arc::new(Notify::new());
        let coordinator_second = coordinator.clone();
        let started_second = Arc::clone(&started);
        let second_started_second = Arc::clone(&second_started);
        let release_second_second = Arc::clone(&release_second);
        let second = tokio::spawn(async move {
            coordinator_second
                .with_foreground_startup("kilo", move || async move {
                    lock_vec(&started_second).push("second");
                    second_started_second.notify_one();
                    release_second_second.notified().await;
                    Ok::<(), &'static str>(())
                })
                .await
        });

        let started_other = Arc::clone(&started);
        let other = coordinator
            .with_foreground_startup("cline", move || async move {
                let len = {
                    let mut values = lock_vec(&started_other);
                    values.push("other agent");
                    values.len()
                };
                Ok::<usize, &'static str>(len)
            })
            .await
            .expect("other agent start");
        assert_eq!(other, 2);
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(*lock_vec(&started), vec!["first", "other agent"]);

        release_first.notify_one();
        let first_error = first
            .await
            .expect("first task")
            .expect_err("first start fails");
        assert_eq!(first_error, "migration race");
        second_started.notified().await;
        assert_eq!(*lock_vec(&started), vec!["first", "other agent", "second"]);

        // Once one start has succeeded, the agent's later starts run alongside each other.
        release_second.notify_one();
        second.await.expect("second task").expect("second start");
        let third_started = Arc::new(Notify::new());
        let release_third = Arc::new(Notify::new());
        let coordinator_third = coordinator.clone();
        let third_started_third = Arc::clone(&third_started);
        let release_third_third = Arc::clone(&release_third);
        let third = tokio::spawn(async move {
            coordinator_third
                .with_foreground_startup("kilo", move || async move {
                    third_started_third.notify_one();
                    release_third_third.notified().await;
                    Ok::<(), &'static str>(())
                })
                .await
        });
        third_started.notified().await;
        assert_eq!(
            coordinator
                .with_foreground_startup("kilo", || async { Ok::<&str, &str>("fourth") })
                .await
                .expect("fourth start"),
            "fourth"
        );
        release_third.notify_one();
        third.await.expect("third task").expect("third start");
    }

    #[tokio::test]
    async fn suppresses_a_background_probe_while_foreground_startup_is_active() {
        let coordinator = test_coordinator();
        let foreground_started = Arc::new(Notify::new());
        let release_foreground = Arc::new(Notify::new());
        let coordinator_foreground = coordinator.clone();
        let foreground_started_foreground = Arc::clone(&foreground_started);
        let release_foreground_foreground = Arc::clone(&release_foreground);
        let foreground = tokio::spawn(async move {
            coordinator_foreground
                .with_foreground_startup("kilo", move || async move {
                    foreground_started_foreground.notify_one();
                    release_foreground_foreground.notified().await;
                    Ok::<(), &'static str>(())
                })
                .await
        });
        foreground_started.notified().await;

        let probed = coordinator
            .run_background_probe("kilo", || async { Ok::<&str, &str>("unexpected") })
            .await
            .expect("background probe");
        assert!(probed.is_none());

        release_foreground.notify_one();
        foreground
            .await
            .expect("foreground task")
            .expect("foreground start");
    }

    struct FinalizeOnDrop(Arc<Notify>);
    impl Drop for FinalizeOnDrop {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    #[tokio::test]
    async fn interrupts_an_active_background_probe_when_foreground_startup_begins() {
        let coordinator = test_coordinator();
        let probe_started = Arc::new(Notify::new());
        let probe_finalized = Arc::new(Notify::new());
        let release_foreground = Arc::new(Notify::new());
        let coordinator_probe = coordinator.clone();
        let probe_started_probe = Arc::clone(&probe_started);
        let probe_finalized_probe = Arc::clone(&probe_finalized);
        let probe = tokio::spawn(async move {
            coordinator_probe
                .run_background_probe("kilo", move || async move {
                    let _finalize = FinalizeOnDrop(probe_finalized_probe);
                    probe_started_probe.notify_one();
                    std::future::pending::<Result<(), &'static str>>().await
                })
                .await
        });
        probe_started.notified().await;

        let coordinator_foreground = coordinator.clone();
        let release_foreground_foreground = Arc::clone(&release_foreground);
        let foreground = tokio::spawn(async move {
            coordinator_foreground
                .with_foreground_startup("kilo", move || async move {
                    release_foreground_foreground.notified().await;
                    Ok::<(), &'static str>(())
                })
                .await
        });
        let probe_result = probe.await.expect("probe task").expect("probe result");
        assert!(probe_result.is_none());
        probe_finalized.notified().await;

        release_foreground.notify_one();
        foreground
            .await
            .expect("foreground task")
            .expect("foreground start");
    }

    #[tokio::test]
    async fn serializes_native_session_mutations_across_callers() {
        let coordinator = test_coordinator();
        let first_entered = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());
        let second_entered = Arc::new(AtomicBool::new(false));
        let coordinator_first = coordinator.clone();
        let first_entered_first = Arc::clone(&first_entered);
        let release_first_first = Arc::clone(&release_first);
        let first = tokio::spawn(async move {
            coordinator_first
                .with_session_mutation(move || async move {
                    first_entered_first.notify_one();
                    release_first_first.notified().await;
                    Ok::<(), &'static str>(())
                })
                .await
        });
        first_entered.notified().await;

        let coordinator_second = coordinator.clone();
        let second_entered_second = Arc::clone(&second_entered);
        let second = tokio::spawn(async move {
            coordinator_second
                .with_session_mutation(move || async move {
                    set_bool(&second_entered_second, true);
                    Ok::<(), &'static str>(())
                })
                .await
        });
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(!lock_bool(&second_entered));

        release_first.notify_one();
        first.await.expect("first mutation").expect("first result");
        second
            .await
            .expect("second mutation")
            .expect("second result");
        assert!(lock_bool(&second_entered));
    }

    #[tokio::test]
    async fn replays_and_replaces_late_command_advertisements_per_provider_instance() {
        let coordinator = test_coordinator();
        let codex = "acpRegistry_codex".to_string();
        let kilo = "acpRegistry_kilo".to_string();
        let first_seen = Arc::new(Notify::new());
        let replacement_seen = Arc::new(Notify::new());
        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let first_payload = json!({
            "slashCommands": [{"name": "status"}],
            "skills": [{"name": "workspace-skill", "path": "acp://skill/workspace-skill", "enabled": true}],
        });
        let replacement_payload = json!({"slashCommands": [], "skills": []});
        coordinator
            .publish_available_commands(&codex, first_payload.clone())
            .await;

        let coordinator_watch = coordinator.clone();
        let codex_watch = codex.clone();
        let received_watch = Arc::clone(&received);
        let first_seen_watch = Arc::clone(&first_seen);
        let replacement_seen_watch = Arc::clone(&replacement_seen);
        let consumer = tokio::spawn(async move {
            coordinator_watch
                .watch_available_commands(&codex_watch, move |commands| {
                    let received = Arc::clone(&received_watch);
                    let first_seen = Arc::clone(&first_seen_watch);
                    let replacement_seen = Arc::clone(&replacement_seen_watch);
                    async move {
                        let len = {
                            let mut values = lock_vec(&received);
                            values.push(commands);
                            values.len()
                        };
                        if len == 1 {
                            first_seen.notify_one();
                        } else {
                            replacement_seen.notify_one();
                        }
                    }
                })
                .await;
        });
        first_seen.notified().await;

        coordinator
            .publish_available_commands(
                &kilo,
                json!({"slashCommands": [{"name": "review"}], "skills": []}),
            )
            .await;
        coordinator
            .publish_available_commands(&codex, replacement_payload.clone())
            .await;
        replacement_seen.notified().await;
        consumer.abort();
        let _ = consumer.await;

        assert_eq!(
            *lock_vec(&received),
            vec![first_payload, replacement_payload]
        );
        assert_eq!(
            coordinator.get_available_commands(&kilo).await,
            Some(json!({"slashCommands": [{"name": "review"}], "skills": []}))
        );
        coordinator.clear_available_commands(&codex).await;
        assert_eq!(coordinator.get_available_commands(&codex).await, None);
    }

    #[tokio::test]
    async fn requires_matching_user_consent_before_accepting_url_authentication() {
        let coordinator = test_coordinator();
        let instance_id = "acpRegistry_antigravity".to_string();
        let action = json!({
            "elicitationId": "login-1",
            "url": "https://accounts.example.com/login",
            "message": "Continue in your browser",
        });
        let action_seen = Arc::new(Notify::new());
        let coordinator_watch = coordinator.clone();
        let instance_watch = instance_id.clone();
        let action_seen_watch = Arc::clone(&action_seen);
        let consumer = tokio::spawn(async move {
            coordinator_watch
                .watch_url_auth_action(&instance_watch, move |current| {
                    let action_seen = Arc::clone(&action_seen_watch);
                    async move {
                        if current.is_some() {
                            action_seen.notify_one();
                        }
                    }
                })
                .await;
        });
        let coordinator_request = coordinator.clone();
        let instance_request = instance_id.clone();
        let action_request = action.clone();
        let request = tokio::spawn(async move {
            coordinator_request
                .request_url_authentication(&instance_request, action_request)
                .await
        });
        action_seen.notified().await;

        assert_eq!(
            coordinator.get_url_auth_action(&instance_id).await,
            Some(json!({
                "elicitationId": "login-1",
                "url": "https://accounts.example.com/login",
                "message": "Continue in your browser",
                "createdAt": "1970-01-01T00:00:00.000Z",
                "expiresAt": "1970-01-01T00:10:00.000Z",
            }))
        );
        assert!(
            !coordinator
                .accept_url_authentication(&json!({
                    "instanceId": instance_id,
                    "elicitationId": "stale",
                }))
                .await
        );
        assert!(
            coordinator
                .accept_url_authentication(&json!({
                    "instanceId": instance_id,
                    "elicitationId": "login-1",
                }))
                .await
        );
        assert!(request.await.expect("request task"));
        assert_eq!(coordinator.get_url_auth_action(&instance_id).await, None);
        consumer.abort();
        let _ = consumer.await;
    }

    #[tokio::test]
    async fn publishes_a_replacement_url_action_before_retiring_the_previous_request() {
        let coordinator = test_coordinator();
        let instance_id = "acpRegistry_replacement".to_string();
        let received = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let first_seen = Arc::new(Notify::new());
        let replacement_seen = Arc::new(Notify::new());
        let coordinator_watch = coordinator.clone();
        let instance_watch = instance_id.clone();
        let received_watch = Arc::clone(&received);
        let first_seen_watch = Arc::clone(&first_seen);
        let replacement_seen_watch = Arc::clone(&replacement_seen);
        let consumer = tokio::spawn(async move {
            coordinator_watch
                .watch_url_auth_action(&instance_watch, move |current| {
                    let received = Arc::clone(&received_watch);
                    let first_seen = Arc::clone(&first_seen_watch);
                    let replacement_seen = Arc::clone(&replacement_seen_watch);
                    async move {
                        let elicitation_id = current
                            .as_ref()
                            .and_then(|value| value.get("elicitationId"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        {
                            let mut values = lock_vec(&received);
                            values.push(elicitation_id.clone());
                        }
                        match elicitation_id.as_deref() {
                            Some("login-1") => first_seen.notify_one(),
                            Some("login-2") => replacement_seen.notify_one(),
                            _ => {}
                        }
                    }
                })
                .await;
        });
        let coordinator_first = coordinator.clone();
        let instance_first = instance_id.clone();
        let first = tokio::spawn(async move {
            coordinator_first
                .request_url_authentication(
                    &instance_first,
                    json!({
                        "elicitationId": "login-1",
                        "url": "https://accounts.example.com/first",
                        "message": "Continue with the first login",
                    }),
                )
                .await
        });
        first_seen.notified().await;
        let coordinator_replacement = coordinator.clone();
        let instance_replacement = instance_id.clone();
        let replacement = tokio::spawn(async move {
            coordinator_replacement
                .request_url_authentication(
                    &instance_replacement,
                    json!({
                        "elicitationId": "login-2",
                        "url": "https://accounts.example.com/replacement",
                        "message": "Continue with the replacement login",
                    }),
                )
                .await
        });
        replacement_seen.notified().await;

        assert!(!first.await.expect("first request"));
        let current = coordinator
            .get_url_auth_action(&instance_id)
            .await
            .expect("current action");
        assert_eq!(
            current.get("elicitationId").and_then(Value::as_str),
            Some("login-2")
        );
        assert_eq!(
            lock_vec(&received)[..2].to_vec(),
            vec![Some("login-1".to_string()), Some("login-2".to_string())]
        );
        assert!(
            coordinator
                .accept_url_authentication(&json!({
                    "instanceId": instance_id,
                    "elicitationId": "login-2",
                }))
                .await
        );
        assert!(replacement.await.expect("replacement request"));
        consumer.abort();
        let _ = consumer.await;
    }

    #[tokio::test]
    async fn clears_a_published_url_action_when_its_request_is_interrupted() {
        let coordinator = test_coordinator();
        let instance_id = "acpRegistry_interrupted".to_string();
        let action_seen = Arc::new(Notify::new());
        let cleared = Arc::new(Notify::new());
        let coordinator_watch = coordinator.clone();
        let instance_watch = instance_id.clone();
        let action_seen_watch = Arc::clone(&action_seen);
        let cleared_watch = Arc::clone(&cleared);
        let consumer = tokio::spawn(async move {
            coordinator_watch
                .watch_url_auth_action(&instance_watch, move |current| {
                    let action_seen = Arc::clone(&action_seen_watch);
                    let cleared = Arc::clone(&cleared_watch);
                    async move {
                        if current.is_none() {
                            cleared.notify_one();
                        } else {
                            action_seen.notify_one();
                        }
                    }
                })
                .await;
        });
        let coordinator_request = coordinator.clone();
        let instance_request = instance_id.clone();
        let request = tokio::spawn(async move {
            coordinator_request
                .request_url_authentication(
                    &instance_request,
                    json!({
                        "elicitationId": "interrupted-login",
                        "url": "https://accounts.example.com/interrupted",
                        "message": "Continue with login",
                    }),
                )
                .await
        });
        action_seen.notified().await;

        request.abort();
        let _ = request.await;
        cleared.notified().await;
        assert_eq!(coordinator.get_url_auth_action(&instance_id).await, None);
        consumer.abort();
        let _ = consumer.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_publishes_keep_watcher_and_snapshot_consistent() {
        let coordinator = test_coordinator();
        let instance = "acpRegistry_concurrent_publish".to_string();
        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let update_added = Arc::new(Notify::new());
        let coordinator_watch = coordinator.clone();
        let instance_watch = instance.clone();
        let received_watch = Arc::clone(&received);
        let update_added_watch = Arc::clone(&update_added);
        let watcher = tokio::spawn(async move {
            coordinator_watch
                .watch_available_commands(&instance_watch, move |commands| {
                    let received = Arc::clone(&received_watch);
                    let update_added = Arc::clone(&update_added_watch);
                    async move {
                        lock_vec(&received).push(commands);
                        update_added.notify_one();
                    }
                })
                .await;
        });
        let seed = json!({"slashCommands": [{"name": "v0"}], "skills": []});
        coordinator
            .publish_available_commands(&instance, seed)
            .await;
        while lock_vec(&received).is_empty() {
            update_added.notified().await;
        }
        for round in 1..=100 {
            let first = json!({"slashCommands": [{"name": format!("a{round}")}], "skills": []});
            let second = json!({"slashCommands": [{"name": format!("b{round}")}], "skills": []});
            let coordinator_first = coordinator.clone();
            let instance_first = instance.clone();
            let first_value = first.clone();
            let publisher_first = tokio::spawn(async move {
                coordinator_first
                    .publish_available_commands(&instance_first, first_value)
                    .await;
            });
            let coordinator_second = coordinator.clone();
            let instance_second = instance.clone();
            let second_value = second.clone();
            let publisher_second = tokio::spawn(async move {
                coordinator_second
                    .publish_available_commands(&instance_second, second_value)
                    .await;
            });
            publisher_first.await.expect("first publisher");
            publisher_second.await.expect("second publisher");
            let snapshot = coordinator
                .get_available_commands(&instance)
                .await
                .expect("snapshot");
            let expected_len = 1 + 2 * round;
            while lock_vec(&received).len() < expected_len {
                update_added.notified().await;
            }
            let received_snapshot = lock_vec(&received);
            assert_eq!(
                received_snapshot.last().cloned(),
                Some(snapshot),
                "watcher's last update must match the stored snapshot"
            );
            let tail = &received_snapshot[received_snapshot.len() - 2..];
            assert_ne!(tail[0], tail[1]);
            assert!(tail.contains(&first) && tail.contains(&second));
        }
        watcher.abort();
        let _ = watcher.await;

        let live_instance = "acpRegistry_concurrent_live".to_string();
        let received_live = Arc::new(Mutex::new(Vec::<Value>::new()));
        let live_update_added = Arc::new(Notify::new());
        let coordinator_live_watch = coordinator.clone();
        let live_instance_watch = live_instance.clone();
        let received_live_watch = Arc::clone(&received_live);
        let live_update_added_watch = Arc::clone(&live_update_added);
        let live_watcher = tokio::spawn(async move {
            coordinator_live_watch
                .watch_live_configuration(&live_instance_watch, move |configuration| {
                    let received_live = Arc::clone(&received_live_watch);
                    let live_update_added = Arc::clone(&live_update_added_watch);
                    async move {
                        lock_vec(&received_live).push(configuration);
                        live_update_added.notify_one();
                    }
                })
                .await;
        });
        let seed_live = json!({"version": 0});
        coordinator
            .publish_live_configuration(&live_instance, seed_live)
            .await;
        while lock_vec(&received_live).is_empty() {
            live_update_added.notified().await;
        }
        for round in 1..=100 {
            let first = json!({"version": format!("a{round}")});
            let second = json!({"version": format!("b{round}")});
            let coordinator_first = coordinator.clone();
            let instance_first = live_instance.clone();
            let first_value = first.clone();
            let publisher_first = tokio::spawn(async move {
                coordinator_first
                    .publish_live_configuration(&instance_first, first_value)
                    .await;
            });
            let coordinator_second = coordinator.clone();
            let instance_second = live_instance.clone();
            let second_value = second.clone();
            let publisher_second = tokio::spawn(async move {
                coordinator_second
                    .publish_live_configuration(&instance_second, second_value)
                    .await;
            });
            publisher_first.await.expect("first live publisher");
            publisher_second.await.expect("second live publisher");
            let snapshot = coordinator
                .get_live_configuration(&live_instance)
                .await
                .expect("live snapshot");
            let expected_len = 1 + 2 * round;
            while lock_vec(&received_live).len() < expected_len {
                live_update_added.notified().await;
            }
            let received_snapshot = lock_vec(&received_live);
            assert_eq!(
                received_snapshot.last().cloned(),
                Some(snapshot),
                "live watcher's last update must match the stored snapshot"
            );
            let tail = &received_snapshot[received_snapshot.len() - 2..];
            assert_ne!(tail[0], tail[1]);
            assert!(tail.contains(&first) && tail.contains(&second));
        }
        live_watcher.abort();
        let _ = live_watcher.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn watch_subscriptions_never_replay_older_queued_updates_after_snapshot() {
        let coordinator = test_coordinator();
        for round in 0..30 {
            let instance = format!("acpRegistry_watch_race_{round}");
            let received = Arc::new(Mutex::new(Vec::<u64>::new()));
            let update_added = Arc::new(Notify::new());
            let final_seen = Arc::new(Notify::new());
            let coordinator_watch = coordinator.clone();
            let instance_watch = instance.clone();
            let received_watch = Arc::clone(&received);
            let update_added_watch = Arc::clone(&update_added);
            let final_seen_watch = Arc::clone(&final_seen);
            let watcher = tokio::spawn(async move {
                coordinator_watch
                    .watch_available_commands(&instance_watch, move |commands| {
                        let received = Arc::clone(&received_watch);
                        let update_added = Arc::clone(&update_added_watch);
                        let final_seen = Arc::clone(&final_seen_watch);
                        async move {
                            let version =
                                commands.get("version").and_then(Value::as_u64).unwrap_or(0);
                            lock_vec(&received).push(version);
                            update_added.notify_one();
                            if version == 20 {
                                final_seen.notify_one();
                            }
                        }
                    })
                    .await;
            });
            let coordinator_publish = coordinator.clone();
            let instance_publish = instance.clone();
            let publisher = tokio::spawn(async move {
                for version in 1..=20u64 {
                    coordinator_publish
                        .publish_available_commands(&instance_publish, json!({"version": version}))
                        .await;
                    tokio::task::yield_now().await;
                }
            });
            publisher.await.expect("publisher");
            tokio::time::timeout(Duration::from_secs(5), final_seen.notified())
                .await
                .expect("final update delivered");
            watcher.abort();
            let _ = watcher.await;
            let versions = lock_vec(&received).clone();
            assert!(!versions.is_empty());
            for pair in versions.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "watch replay must not move backwards: {versions:?}"
                );
            }
            assert_eq!(versions.last().copied(), Some(20));
        }

        for round in 0..30 {
            let instance = format!("acpRegistry_live_watch_race_{round}");
            let received = Arc::new(Mutex::new(Vec::<u64>::new()));
            let update_added = Arc::new(Notify::new());
            let final_seen = Arc::new(Notify::new());
            let coordinator_watch = coordinator.clone();
            let instance_watch = instance.clone();
            let received_watch = Arc::clone(&received);
            let update_added_watch = Arc::clone(&update_added);
            let final_seen_watch = Arc::clone(&final_seen);
            let watcher = tokio::spawn(async move {
                coordinator_watch
                    .watch_live_configuration(&instance_watch, move |configuration| {
                        let received = Arc::clone(&received_watch);
                        let update_added = Arc::clone(&update_added_watch);
                        let final_seen = Arc::clone(&final_seen_watch);
                        async move {
                            let version = configuration
                                .get("version")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            lock_vec(&received).push(version);
                            update_added.notify_one();
                            if version == 20 {
                                final_seen.notify_one();
                            }
                        }
                    })
                    .await;
            });
            let coordinator_publish = coordinator.clone();
            let instance_publish = instance.clone();
            let publisher = tokio::spawn(async move {
                for version in 1..=20u64 {
                    coordinator_publish
                        .publish_live_configuration(&instance_publish, json!({"version": version}))
                        .await;
                    tokio::task::yield_now().await;
                }
            });
            publisher.await.expect("live publisher");
            tokio::time::timeout(Duration::from_secs(5), final_seen.notified())
                .await
                .expect("final live update delivered");
            watcher.abort();
            let _ = watcher.await;
            let versions = lock_vec(&received).clone();
            assert!(!versions.is_empty());
            for pair in versions.windows(2) {
                assert!(
                    pair[0] < pair[1],
                    "live watch replay must not move backwards: {versions:?}"
                );
            }
            assert_eq!(versions.last().copied(), Some(20));
        }
    }
}
