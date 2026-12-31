#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]
//! Port of `packages/provider-core/src/server/managedProvider.ts`.
//!
//! `DeferringFailedCheck` is the argument of `check_provider` here instead of a context reference.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::background_activity_settings::{
    BackgroundActivityOverrides, BackgroundActivityProfile, BackgroundActivityProfileSelection,
    BackgroundActivitySettings, DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
    DEFAULT_BACKGROUND_ACTIVITY_PROFILE, DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL, ServerSettings,
    resolve_server_background_activity_settings,
};
use ortres_types::server::{
    ServerProvider, ServerProviderAuthStatus, ServerProviderStatus, ServerProviderUsageLimits,
    ServerProviderUsageLimitsUnavailableReason, ServerSettingsError,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::task::{AbortHandle, JoinHandle};

use crate::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use crate::provider_core::server_provider_host::SettingsStream;
use crate::provider_core::server_snapshot::{ManagedServerProvider, ProviderUsageLimitsReport};
use crate::provider_core::server_usage_limits::{
    self as usage, ApplyUsageLimitsUpdateInput, MakeUsageLimitsInput, ProviderUsageLimitsUpdate,
    ResolveUsageLimitsAfterProbeInput, ServerProviderUnavailable, ServerProviderUsageWindow,
    apply_usage_limits_update, make_usage_limits, resolve_usage_limits_after_probe,
};

const FAILED_CHECK_RECHECK_DELAY: Duration = Duration::from_secs(30);
/// How long the periodic loop waits before it looks at an interval of zero again.
const DISABLED_INTERVAL_DELAY: Duration = Duration::from_secs(60);

struct ProviderSnapshotState {
    snapshot: ServerProvider,
    enrichment_generation: u64,
    /// `Some(None)` preserves an explicitly cleared plan across probes and enrichment.
    usage_auth_label: Option<Option<String>>,
    checked: bool,
    /// Grows with every published usage report, equal ones included.
    usage_revision: u64,
}

/// The parts of `ProviderHost` a managed provider uses.
pub struct ManagedProviderHost {
    pub get_settings: Arc<dyn Fn() -> Result<Value, String> + Send + Sync>,
    pub subscribe_settings: Arc<dyn Fn() -> Result<SettingsStream, String> + Send + Sync>,
    pub should_run_background_work: Arc<dyn Fn(&Value) -> bool + Send + Sync>,
    pub await_server_ready: Option<BoxFuture<'static, ()>>,
    /// Receives what `Effect.ignoreCause({ log: true })` and `Effect.logError` log.
    pub log_error: Arc<dyn Fn(&str) + Send + Sync>,
}

/// What `enrichSnapshot` receives.
pub struct EnrichSnapshotInput<Settings> {
    pub settings: Settings,
    pub snapshot: ServerProvider,
    pub get_snapshot: Arc<dyn Fn() -> ServerProvider + Send + Sync>,
    pub publish_snapshot: Arc<dyn Fn(ServerProvider) + Send + Sync>,
}

/// `refreshOnInterval`; leaving it out is `Always`.
#[derive(Clone, Default)]
pub enum RefreshOnInterval {
    #[default]
    Always,
    Never,
    When(Arc<dyn Fn(&ServerProvider) -> bool + Send + Sync>),
}

/// The input of `makeManagedServerProvider`.
pub struct ManagedServerProviderInput<Settings> {
    /// The argument is `fresh`.
    pub resolve_maintenance:
        Arc<dyn Fn(bool) -> BoxFuture<'static, ProviderMaintenanceCapabilities> + Send + Sync>,
    pub get_settings:
        Arc<dyn Fn() -> BoxFuture<'static, Result<Settings, ServerSettingsError>> + Send + Sync>,
    pub stream_settings: BoxStream<'static, Settings>,
    pub have_settings_changed: Arc<dyn Fn(&Settings, &Settings) -> bool + Send + Sync>,
    pub initial_snapshot:
        Box<dyn FnOnce(Settings) -> BoxFuture<'static, ServerProvider> + Send + Sync>,
    /// The argument is `DeferringFailedCheck`: true when a failure over a ready provider is
    /// discarded for a recheck. A provider that also records check results in its own state must
    /// leave that failure out of it.
    pub check_provider: Arc<
        dyn Fn(bool) -> BoxFuture<'static, Result<ServerProvider, ServerSettingsError>>
            + Send
            + Sync,
    >,
    pub check_usage_limits: Option<
        Arc<dyn Fn() -> BoxFuture<'static, Option<ServerProviderUsageLimits>> + Send + Sync>,
    >,
    pub invalidate_usage_cache: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
    pub enrich_snapshot:
        Option<Arc<dyn Fn(EnrichSnapshotInput<Settings>) -> BoxFuture<'static, ()> + Send + Sync>>,
    pub refresh_interval: Option<Duration>,
    pub refresh_on_interval: RefreshOnInterval,
    pub check_provider_on_settings_change:
        Option<Arc<dyn Fn(&Settings, &Settings) -> bool + Send + Sync>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn texts(value: &Value, key: &str) -> Option<Vec<String>> {
    let items = value.get(key)?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// The usage report as its wire JSON, so fields the usage helpers do not know survive.
fn usage_json(snapshot: &ServerProvider) -> Option<Value> {
    let limits = snapshot.usage_limits.as_ref()?.as_ref()?;
    serde_json::to_value(limits).ok()
}

/// The fields the usage helpers decide on; `resetCredits` and `externalUsage` stay in the JSON.
fn usage_from_json(limits: &Value) -> usage::ServerProviderUsageLimits {
    usage::ServerProviderUsageLimits {
        checked_at: text(limits, "checkedAt").unwrap_or_default(),
        windows: limits
            .get("windows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|window| ServerProviderUsageWindow {
                id: text(window, "id").unwrap_or_default(),
                kind: text(window, "kind").unwrap_or_default(),
                label: text(window, "label").unwrap_or_default(),
                model_ids: texts(window, "modelIds"),
                provider_ids: texts(window, "providerIds"),
                used_percent: window
                    .get("usedPercent")
                    .and_then(Value::as_f64)
                    .unwrap_or_default(),
                resets_at: text(window, "resetsAt"),
                window_duration_mins: window
                    .get("windowDurationMins")
                    .and_then(Value::as_f64)
                    .map(|minutes| minutes as u64),
            })
            .collect(),
        zero_spend_cap: limits.get("zeroSpendCap").and_then(Value::as_bool),
        credential_fingerprint: text(limits, "credentialFingerprint"),
        reset_credits: None,
        external_usage: None,
        unavailable: limits
            .get("unavailable")
            .filter(|unavailable| unavailable.is_object())
            .map(|unavailable| ServerProviderUnavailable {
                reason: text(unavailable, "reason").unwrap_or_default(),
                message: text(unavailable, "message"),
            }),
    }
}

fn insert_some(target: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        target.insert(key.to_owned(), value.into());
    }
}

fn usage_to_json(limits: &usage::ServerProviderUsageLimits, previous: Option<&Value>) -> Value {
    let windows = limits
        .windows
        .iter()
        .map(|window| {
            let mut result = Map::new();
            insert_some(&mut result, "id", Some(window.id.clone()));
            insert_some(&mut result, "kind", Some(window.kind.clone()));
            insert_some(&mut result, "label", Some(window.label.clone()));
            insert_some(&mut result, "modelIds", window.model_ids.clone());
            insert_some(&mut result, "providerIds", window.provider_ids.clone());
            insert_some(&mut result, "usedPercent", Some(window.used_percent));
            insert_some(&mut result, "resetsAt", window.resets_at.clone());
            insert_some(
                &mut result,
                "windowDurationMins",
                window.window_duration_mins,
            );
            Value::Object(result)
        })
        .collect::<Vec<_>>();
    let mut result = Map::new();
    insert_some(&mut result, "checkedAt", Some(limits.checked_at.clone()));
    insert_some(&mut result, "windows", Some(windows));
    insert_some(
        &mut result,
        "resetCredits",
        previous.and_then(|previous| previous.get("resetCredits").cloned()),
    );
    insert_some(&mut result, "zeroSpendCap", limits.zero_spend_cap);
    if let Some(unavailable) = &limits.unavailable {
        let mut value = Map::new();
        insert_some(&mut value, "reason", Some(unavailable.reason.clone()));
        insert_some(&mut value, "message", unavailable.message.clone());
        result.insert("unavailable".to_owned(), Value::Object(value));
    }
    Value::Object(result)
}

/// `resolveUsageLimitsAfterProbe` over wire JSON.
fn resolve_usage(published: Option<&Value>, probed: Option<&Value>) -> Option<Value> {
    let published_limits = published.map(usage_from_json);
    let probed_limits = probed.map(usage_from_json);
    let resolved = resolve_usage_limits_after_probe(ResolveUsageLimitsAfterProbeInput {
        published: published_limits.clone(),
        probed: probed_limits.clone(),
    });
    if resolved == probed_limits {
        return probed.cloned();
    }
    if resolved == published_limits {
        return published.cloned();
    }
    let mut merged = probed?.clone();
    if let (Some(fields), Some(published)) = (merged.as_object_mut(), published) {
        for key in ["checkedAt", "windows"] {
            insert_some(fields, key, published.get(key).cloned());
        }
    }
    Some(merged)
}

fn with_usage_limits(mut snapshot: ServerProvider, limits: Option<Value>) -> ServerProvider {
    snapshot.usage_limits = limits
        .and_then(|limits| serde_json::from_value(limits).ok())
        .map(Some);
    snapshot
}

fn auth_text(value: &Option<Option<String>>) -> Option<&str> {
    value.as_ref()?.as_deref()
}

fn unavailable_reason(
    snapshot: &ServerProvider,
) -> Option<&ServerProviderUsageLimitsUnavailableReason> {
    let limits = snapshot.usage_limits.as_ref()?.as_ref()?;
    Some(&limits.unavailable.as_ref()?.as_ref()?.reason)
}

/// `Equal.equals` of two snapshots.
fn snapshots_equal(left: &ServerProvider, right: &ServerProvider) -> bool {
    matches!(
        (serde_json::to_value(left), serde_json::to_value(right)),
        (Ok(left), Ok(right)) if left == right
    )
}

fn activity_profile(value: Option<&Value>) -> Option<BackgroundActivityProfile> {
    match value?.as_str()? {
        "balanced" => Some(BackgroundActivityProfile::Balanced),
        "performance" => Some(BackgroundActivityProfile::Performance),
        "battery-saver" => Some(BackgroundActivityProfile::BatterySaver),
        _ => None,
    }
}

/// `resolveServerBackgroundActivitySettings(settings).providerHealthRefreshInterval`, in
/// milliseconds; a field the settings leave out takes its decoding default.
fn provider_health_refresh_interval(settings: &Value) -> f64 {
    let activity = settings.get("backgroundActivity");
    let field = |key: &str| activity.and_then(|activity| activity.get(key));
    let number = |key: &str| field("overrides")?.get(key)?.as_f64();
    let flag = |key: &str| field("overrides")?.get(key)?.as_bool();
    let interval =
        |key: &str, default: f64| settings.get(key).and_then(Value::as_f64).unwrap_or(default);
    resolve_server_background_activity_settings(&ServerSettings {
        background_activity: BackgroundActivitySettings {
            schema_version: 1,
            profile: match (
                field("profile").and_then(Value::as_str),
                activity_profile(field("profile")),
            ) {
                (Some("custom"), _) => BackgroundActivityProfileSelection::Custom,
                (_, Some(BackgroundActivityProfile::Performance)) => {
                    BackgroundActivityProfileSelection::Performance
                }
                (_, Some(BackgroundActivityProfile::BatterySaver)) => {
                    BackgroundActivityProfileSelection::BatterySaver
                }
                _ => BackgroundActivityProfileSelection::Balanced,
            },
            base_profile: activity_profile(field("baseProfile")),
            overrides: BackgroundActivityOverrides {
                automatic_git_fetch_interval: number("automaticGitFetchInterval"),
                provider_health_refresh_interval: number("providerHealthRefreshInterval"),
                host_power_monitor_active_interval: number("hostPowerMonitorActiveInterval"),
                host_power_monitor_idle_interval: number("hostPowerMonitorIdleInterval"),
                pause_when_host_locked: flag("pauseWhenHostLocked"),
                pause_when_host_low_power: flag("pauseWhenHostLowPower"),
                pause_when_client_low_power: flag("pauseWhenClientLowPower"),
                pause_when_on_battery: flag("pauseWhenOnBattery"),
            },
        },
        background_activity_profile: activity_profile(settings.get("backgroundActivityProfile"))
            .unwrap_or(DEFAULT_BACKGROUND_ACTIVITY_PROFILE),
        automatic_git_fetch_interval: interval(
            "automaticGitFetchInterval",
            DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
        ),
        provider_health_refresh_interval: interval(
            "providerHealthRefreshInterval",
            DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        ),
    })
    .provider_health_refresh_interval
}

fn describe(error: &ServerSettingsError) -> String {
    serde_json::to_string(error).unwrap_or_else(|_| "ServerSettingsError".to_owned())
}

#[derive(Clone, Copy, Default)]
struct ApplySnapshotOptions {
    force_refresh: bool,
    defer_failure: bool,
}

struct Shared<Settings> {
    input: SharedInput<Settings>,
    host_get_settings: Arc<dyn Fn() -> Result<Value, String> + Send + Sync>,
    should_run_background_work: Arc<dyn Fn(&Value) -> bool + Send + Sync>,
    log_error: Arc<dyn Fn(&str) + Send + Sync>,
    refresh_semaphore: tokio::sync::Mutex<()>,
    /// The claim of the usage refresh waiting for the semaphore, and the last claim made.
    usage_refresh_queued: Mutex<(Option<u64>, u64)>,
    /// `None` once the provider is closed. Boxed: a channel holds room for 32 items before the
    /// first one is sent, and a `ServerProvider` is a few kilobytes.
    changes: Mutex<Option<Vec<mpsc::UnboundedSender<Box<ServerProvider>>>>>,
    state: Mutex<ProviderSnapshotState>,
    settings: Mutex<Settings>,
    recheck_pending: Mutex<bool>,
    enrichment: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    enrichment_abort: Mutex<Option<AbortHandle>>,
    refresh_interval_changes: Notify,
}

/// The input without the parts used only while the provider is made.
struct SharedInput<Settings> {
    resolve_maintenance:
        Arc<dyn Fn(bool) -> BoxFuture<'static, ProviderMaintenanceCapabilities> + Send + Sync>,
    get_settings:
        Arc<dyn Fn() -> BoxFuture<'static, Result<Settings, ServerSettingsError>> + Send + Sync>,
    have_settings_changed: Arc<dyn Fn(&Settings, &Settings) -> bool + Send + Sync>,
    check_provider: Arc<
        dyn Fn(bool) -> BoxFuture<'static, Result<ServerProvider, ServerSettingsError>>
            + Send
            + Sync,
    >,
    check_usage_limits: Option<
        Arc<dyn Fn() -> BoxFuture<'static, Option<ServerProviderUsageLimits>> + Send + Sync>,
    >,
    invalidate_usage_cache: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
    enrich_snapshot:
        Option<Arc<dyn Fn(EnrichSnapshotInput<Settings>) -> BoxFuture<'static, ()> + Send + Sync>>,
    refresh_interval: Option<Duration>,
    refresh_on_interval: RefreshOnInterval,
    check_provider_on_settings_change:
        Option<Arc<dyn Fn(&Settings, &Settings) -> bool + Send + Sync>>,
}

/// Gives up the claim when its refresh starts, or when the waiting caller goes away.
struct UsageRefreshClaim<'a> {
    queued: &'a Mutex<(Option<u64>, u64)>,
    claim: u64,
}

impl Drop for UsageRefreshClaim<'_> {
    fn drop(&mut self) {
        let mut queued = lock(self.queued);
        if queued.0 == Some(self.claim) {
            queued.0 = None;
        }
    }
}

impl<Settings: Clone + Send + Sync + 'static> Shared<Settings> {
    fn snapshot(&self) -> ServerProvider {
        lock(&self.state).snapshot.clone()
    }

    fn publish(&self, snapshot: &ServerProvider) {
        if let Some(subscribers) = lock(&self.changes).as_mut() {
            subscribers.retain(|subscriber| subscriber.send(Box::new(snapshot.clone())).is_ok());
        }
    }

    fn publish_enriched_snapshot(&self, generation: u64, mut next: ServerProvider) {
        {
            let mut state = lock(&self.state);
            if state.enrichment_generation != generation {
                return;
            }
            // Enrichment must not revert usage updates newer than its input snapshot.
            if let Some(label) = &state.usage_auth_label {
                next.auth.label = label.clone().map(Some);
            }
            next.usage_limits.clone_from(&state.snapshot.usage_limits);
            if snapshots_equal(&state.snapshot, &next) {
                return;
            }
            state.snapshot = next.clone();
        }
        self.publish(&next);
    }

    async fn restart_snapshot_enrichment(
        self: &Arc<Self>,
        settings: Settings,
        snapshot: ServerProvider,
        generation: u64,
    ) {
        let mut enrichment = self.enrichment.lock().await;
        if let Some(previous) = enrichment.take() {
            previous.abort();
            let _ = previous.await;
        }
        let Some(enrich) = &self.input.enrich_snapshot else {
            return;
        };
        if !snapshot.enabled {
            return;
        }
        // Weak, so an enrichment that keeps its callbacks does not keep the provider alive.
        let current = Arc::downgrade(self);
        let publisher = Arc::downgrade(self);
        let fallback = snapshot.clone();
        let task = tokio::spawn(enrich(EnrichSnapshotInput {
            settings,
            snapshot,
            get_snapshot: Arc::new(move || {
                current
                    .upgrade()
                    .map_or_else(|| fallback.clone(), |shared| shared.snapshot())
            }),
            publish_snapshot: Arc::new(move |next| {
                if let Some(shared) = publisher.upgrade() {
                    shared.publish_enriched_snapshot(generation, next);
                }
            }),
        }));
        *lock(&self.enrichment_abort) = Some(task.abort_handle());
        if lock(&self.changes).is_none() {
            task.abort();
        }
        *enrichment = Some(task);
    }

    /// `applySnapshotBase`; the caller holds the refresh semaphore.
    async fn apply_snapshot_base(
        self: &Arc<Self>,
        next_settings: Settings,
        options: ApplySnapshotOptions,
    ) -> Result<ServerProvider, ServerSettingsError> {
        let previous_settings = lock(&self.settings).clone();
        let settings_changed = options.force_refresh
            || (self.input.have_settings_changed)(&previous_settings, &next_settings);
        // Nothing watches credential files, so any settings apply rechecks a failed sign-in.
        let current = self.snapshot();
        let force_refresh = options.force_refresh
            || (current.enabled
                && matches!(
                    current.auth.status,
                    ServerProviderAuthStatus::Unauthenticated
                ));
        if !force_refresh && !settings_changed {
            *lock(&self.settings) = next_settings;
            return Ok(self.snapshot());
        }

        if !force_refresh
            && self
                .input
                .check_provider_on_settings_change
                .as_ref()
                .is_some_and(|should_check| !should_check(&previous_settings, &next_settings))
        {
            let (snapshot, generation) = {
                let mut state = lock(&self.state);
                state.enrichment_generation += 1;
                (state.snapshot.clone(), state.enrichment_generation)
            };
            *lock(&self.settings) = next_settings.clone();
            self.restart_snapshot_enrichment(next_settings, snapshot.clone(), generation)
                .await;
            return Ok(snapshot);
        }

        // A probe without usage must not erase a report published while its I/O was in flight.
        let revision_before_probe = lock(&self.state).usage_revision;
        let probed = (self.input.check_provider)(options.defer_failure).await?;
        // One failed periodic check over a ready provider is often transient; recheck before showing it.
        if options.defer_failure
            && matches!(probed.status, ServerProviderStatus::Error)
            && !matches!(
                probed.auth.status,
                ServerProviderAuthStatus::Unauthenticated
            )
        {
            let snapshot = self.snapshot();
            if snapshot.enabled && matches!(snapshot.status, ServerProviderStatus::Ready) {
                *lock(&self.recheck_pending) = true;
                return Ok(snapshot);
            }
        }
        let (snapshot, generation) = self.merge_probe(probed, revision_before_probe);
        *lock(&self.settings) = next_settings.clone();
        self.publish(&snapshot);
        self.restart_snapshot_enrichment(next_settings, snapshot.clone(), generation)
            .await;
        Ok(snapshot)
    }

    fn merge_probe(
        &self,
        mut probed: ServerProvider,
        revision_before_probe: u64,
    ) -> (ServerProvider, u64) {
        let mut state = lock(&self.state);
        if self.input.enrich_snapshot.is_some() {
            state.enrichment_generation += 1;
        }
        // Failed reads retain limits only for the same account and original workspace.
        let previous = &state.snapshot.auth;
        let emails = auth_text(&probed.auth.email).zip(auth_text(&previous.email));
        let workspace = auth_text(&probed.auth.workspace_id);
        let switched_account = emails
            .is_some_and(|(probed, previous)| probed.to_lowercase() != previous.to_lowercase())
            || (workspace.is_some() && workspace != auth_text(&previous.workspace_id));
        let probed_usage = usage_json(&probed);
        let published_usage = usage_json(&state.snapshot);
        let usage_limits = if switched_account {
            probed_usage.clone()
        } else if probed_usage.is_none() && state.usage_revision != revision_before_probe {
            published_usage.clone()
        } else {
            resolve_usage(published_usage.as_ref(), probed_usage.as_ref())
        };
        let checked_at = |limits: &Option<Value>| text(limits.as_ref()?, "checkedAt");
        let usage_auth_label =
            if !switched_account && checked_at(&usage_limits) == checked_at(&published_usage) {
                state.usage_auth_label.clone()
            } else {
                None
            };
        if let Some(label) = &usage_auth_label {
            probed.auth.label = label.clone().map(Some);
        }
        if usage_limits != probed_usage && workspace_missing(&probed) {
            let retained = auth_text(&state.snapshot.auth.workspace_id)
                .filter(|workspace| !workspace.is_empty());
            if let Some(retained) = retained {
                probed.auth.workspace_id = Some(Some(retained.to_owned()));
            }
        }
        let snapshot = with_usage_limits(probed, usage_limits);
        state.snapshot = snapshot.clone();
        state.usage_auth_label = usage_auth_label;
        state.checked = true;
        state.usage_revision += 1;
        (snapshot, state.enrichment_generation)
    }

    async fn apply_snapshot(
        self: &Arc<Self>,
        next_settings: Settings,
        options: ApplySnapshotOptions,
    ) -> Result<ServerProvider, ServerSettingsError> {
        let _permit = self.refresh_semaphore.lock().await;
        self.apply_snapshot_base(next_settings, options).await
    }

    /// Providers call this on every token-usage tick, usually without changing the snapshot.
    fn apply_usage_limits(&self, update: ProviderUsageLimitsReport) {
        let snapshot = {
            let mut state = lock(&self.state);
            let has_windows = !update.windows.is_empty();
            let complete = update.complete == Some(true) && has_windows;
            let label = update.auth_label.filter(|_| has_windows);
            let previous = usage_json(&state.snapshot);
            let (limits, unchanged) = if complete {
                let made = make_usage_limits(MakeUsageLimitsInput {
                    checked_at: update.checked_at,
                    windows: update.windows,
                });
                (Some(usage_to_json(&made, None)), false)
            } else {
                let previous_limits = previous.as_ref().map(usage_from_json);
                let applied = apply_usage_limits_update(ApplyUsageLimitsUpdateInput {
                    previous: previous_limits.clone(),
                    update: ProviderUsageLimitsUpdate {
                        windows: update.windows,
                    },
                    checked_at: update.checked_at,
                });
                if applied == previous_limits {
                    (previous, true)
                } else {
                    let limits = applied.map(|limits| usage_to_json(&limits, previous.as_ref()));
                    (limits, false)
                }
            };
            let relabel = (label.is_some() || (complete && state.usage_auth_label.is_some()))
                && label.as_deref() != auth_text(&state.snapshot.auth.label);
            if unchanged && !relabel {
                return;
            }
            let mut snapshot = state.snapshot.clone();
            if relabel {
                snapshot.auth.label = label.clone().map(Some);
            }
            if !unchanged {
                snapshot = with_usage_limits(snapshot, limits);
                state.usage_revision += 1;
            }
            state.snapshot = snapshot.clone();
            if label.is_some() || complete {
                state.usage_auth_label = Some(label);
            }
            snapshot
        };
        self.publish(&snapshot);
    }

    async fn refresh_snapshot(self: &Arc<Self>) -> Result<ServerProvider, ServerSettingsError> {
        let next_settings = (self.input.get_settings)().await?;
        self.apply_snapshot(
            next_settings,
            ApplySnapshotOptions {
                force_refresh: true,
                ..Default::default()
            },
        )
        .await
    }

    async fn refresh_usage(self: &Arc<Self>) -> Result<(), ServerSettingsError> {
        let snapshot = self.snapshot();
        let has_usage = matches!(&snapshot.usage_limits, Some(Some(_)));
        if !snapshot.enabled
            || !has_usage
            || matches!(
                unavailable_reason(&snapshot),
                Some(ServerProviderUsageLimitsUnavailableReason::Unsupported)
            )
        {
            return Ok(());
        }
        // An in-flight refresh may have read cached usage, so one refresh waits behind it.
        let claim = {
            let mut queued = lock(&self.usage_refresh_queued);
            if queued.0.is_some() {
                return Ok(());
            }
            queued.1 += 1;
            queued.0 = Some(queued.1);
            UsageRefreshClaim {
                queued: &self.usage_refresh_queued,
                claim: queued.1,
            }
        };
        let _permit = self.refresh_semaphore.lock().await;
        drop(claim);
        if let Some(invalidate) = &self.input.invalidate_usage_cache {
            invalidate().await;
        }
        let settings = (self.input.get_settings)().await?;
        self.apply_snapshot_base(
            settings,
            ApplySnapshotOptions {
                force_refresh: true,
                ..Default::default()
            },
        )
        .await?;
        Ok(())
    }

    fn needs_usage_recovery(&self, snapshot: &ServerProvider) -> bool {
        self.input.check_usage_limits.is_some()
            && snapshot.installed
            && matches!(snapshot.status, ServerProviderStatus::Ready)
            && matches!(
                snapshot.auth.status,
                ServerProviderAuthStatus::Authenticated
            )
            && matches!(
                unavailable_reason(snapshot),
                Some(ServerProviderUsageLimitsUnavailableReason::ProbeFailed)
            )
    }

    fn needs_provider_refresh(&self, snapshot: &ServerProvider) -> bool {
        match &self.input.refresh_on_interval {
            RefreshOnInterval::Always => true,
            RefreshOnInterval::Never => false,
            RefreshOnInterval::When(needs_refresh) => needs_refresh(snapshot),
        }
    }

    /// The caller holds the refresh semaphore.
    async fn refresh_on_interval(
        self: &Arc<Self>,
        defer_failure: bool,
    ) -> Result<(), ServerSettingsError> {
        let snapshot = self.snapshot();
        if !snapshot.enabled {
            return Ok(());
        }
        let check_usage = self
            .input
            .check_usage_limits
            .as_ref()
            .filter(|_| self.needs_usage_recovery(&snapshot));
        let Some(check_usage) = check_usage else {
            if self.needs_provider_refresh(&snapshot) {
                let settings = (self.input.get_settings)().await?;
                self.apply_snapshot_base(
                    settings,
                    ApplySnapshotOptions {
                        force_refresh: true,
                        defer_failure,
                    },
                )
                .await?;
            }
            return Ok(());
        };
        let probed = check_usage().await;
        let probed = probed.and_then(|limits| serde_json::to_value(limits).ok());
        let next = {
            let mut state = lock(&self.state);
            let limits = resolve_usage(usage_json(&state.snapshot).as_ref(), probed.as_ref());
            state.snapshot = with_usage_limits(state.snapshot.clone(), limits);
            state.usage_revision += 1;
            state.snapshot.clone()
        };
        self.publish(&next);
        Ok(())
    }

    fn should_refresh_on_interval(&self) -> bool {
        let snapshot = self.snapshot();
        // A disabled instance has nothing to probe; a periodic check would only
        // republish a snapshot that differs in checkedAt.
        if !snapshot.enabled
            || (!self.needs_usage_recovery(&snapshot) && !self.needs_provider_refresh(&snapshot))
        {
            return false;
        }
        let should_run = &self.should_run_background_work;
        should_run(&json!({ "type": "provider-status" }))
            || should_run(&json!({ "type": "provider-status", "instanceId": snapshot.instance_id }))
    }

    fn refresh_interval(&self) -> Duration {
        self.input.refresh_interval.unwrap_or_else(|| {
            let millis = (self.host_get_settings)()
                .map_or(DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL, |settings| {
                    provider_health_refresh_interval(&settings)
                });
            Duration::try_from_secs_f64(millis / 1000.0).unwrap_or(Duration::ZERO)
        })
    }

    /// One turn of the periodic loop.
    async fn wait_and_refresh(self: &Arc<Self>) -> Result<(), ServerSettingsError> {
        let configured = self.refresh_interval();
        let recheck_pending = std::mem::take(&mut *lock(&self.recheck_pending));
        let interval = if recheck_pending {
            FAILED_CHECK_RECHECK_DELAY
        } else {
            configured
        };
        let delay = if interval.is_zero() {
            DISABLED_INTERVAL_DELAY
        } else {
            interval
        };
        let interval_elapsed = tokio::select! {
            () = tokio::time::sleep(delay) => true,
            () = self.refresh_interval_changes.notified() => false,
        };
        if interval_elapsed && !interval.is_zero() && self.should_refresh_on_interval() {
            let _permit = self.refresh_semaphore.lock().await;
            self.refresh_on_interval(!recheck_pending).await?;
        }
        Ok(())
    }

    fn log_failure<T>(&self, result: Result<T, ServerSettingsError>) {
        if let Err(error) = result {
            (self.log_error)(&describe(&error));
        }
    }
}

fn workspace_missing(snapshot: &ServerProvider) -> bool {
    auth_text(&snapshot.auth.workspace_id).is_none_or(str::is_empty)
}

/// The provider `makeManagedServerProvider` returns. Dropping it ends its background work, as
/// closing the TypeScript scope does.
pub struct MadeManagedServerProvider<Settings> {
    shared: Arc<Shared<Settings>>,
    tasks: Vec<AbortHandle>,
}

impl<Settings> MadeManagedServerProvider<Settings> {
    /// Ends the background work and every change stream, as closing the scope of
    /// `makeManagedServerProvider` does. Someone may still hold the provider then.
    pub fn close(&self) {
        for task in &self.tasks {
            task.abort();
        }
        *lock(&self.shared.changes) = None;
        if let Some(enrichment) = lock(&self.shared.enrichment_abort).take() {
            enrichment.abort();
        }
    }

    /// `stream_changes`, which does not keep the provider alive.
    pub fn changes(&self) -> BoxStream<'static, ServerProvider> {
        let (sender, receiver) = mpsc::unbounded_channel();
        if let Some(subscribers) = lock(&self.shared.changes).as_mut() {
            subscribers.push(sender);
        }
        futures::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|snapshot| (*snapshot, receiver))
        })
        .boxed()
    }
}

impl<Settings> Drop for MadeManagedServerProvider<Settings> {
    fn drop(&mut self) {
        self.close();
    }
}

impl<Settings: Clone + Send + Sync + 'static> MadeManagedServerProvider<Settings> {
    /// `refresh`, with the settings error that TypeScript turns into a defect.
    pub async fn try_refresh(&self) -> Result<ServerProvider, ServerSettingsError> {
        (self.shared.input.resolve_maintenance)(true).await;
        self.shared.refresh_snapshot().await
    }
}

impl<Settings: Clone + Send + Sync + 'static> ManagedServerProvider
    for MadeManagedServerProvider<Settings>
{
    async fn resolve_maintenance(&self, fresh: bool) -> ProviderMaintenanceCapabilities {
        (self.shared.input.resolve_maintenance)(fresh).await
    }

    async fn get_snapshot(&self) -> ServerProvider {
        self.shared.snapshot()
    }

    async fn is_awaiting_first_check(&self) -> Option<bool> {
        Some(!lock(&self.shared.state).checked)
    }

    /// Logs a failed refresh and returns the snapshot it left; `try_refresh` returns the error.
    async fn refresh(&self) -> ServerProvider {
        match self.try_refresh().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                (self.shared.log_error)(&describe(&error));
                self.shared.snapshot()
            }
        }
    }

    async fn refresh_usage(&self) -> Option<Result<(), ServerSettingsError>> {
        Some(self.shared.refresh_usage().await)
    }

    /// Carries every snapshot published after this call.
    fn stream_changes(&self) -> BoxStream<'_, ServerProvider> {
        self.changes()
    }

    async fn apply_usage_limits(&self, update: ProviderUsageLimitsReport) {
        self.shared.apply_usage_limits(update);
    }
}

/// `makeManagedServerProvider`. Needs a running tokio runtime for its background work.
pub async fn make_managed_server_provider<Settings: Clone + Send + Sync + 'static>(
    input: ManagedServerProviderInput<Settings>,
    host: ManagedProviderHost,
) -> Result<MadeManagedServerProvider<Settings>, ServerSettingsError> {
    let initial_settings = (input.get_settings)().await?;
    let initial_snapshot = (input.initial_snapshot)(initial_settings.clone()).await;
    let follows_host_interval = input.refresh_interval.is_none();
    let shared = Arc::new(Shared {
        input: SharedInput {
            resolve_maintenance: input.resolve_maintenance,
            get_settings: input.get_settings,
            have_settings_changed: input.have_settings_changed,
            check_provider: input.check_provider,
            check_usage_limits: input.check_usage_limits,
            invalidate_usage_cache: input.invalidate_usage_cache,
            enrich_snapshot: input.enrich_snapshot,
            refresh_interval: input.refresh_interval,
            refresh_on_interval: input.refresh_on_interval,
            check_provider_on_settings_change: input.check_provider_on_settings_change,
        },
        host_get_settings: host.get_settings,
        should_run_background_work: host.should_run_background_work,
        log_error: host.log_error,
        refresh_semaphore: tokio::sync::Mutex::new(()),
        usage_refresh_queued: Mutex::new((None, 0)),
        changes: Mutex::new(Some(Vec::new())),
        state: Mutex::new(ProviderSnapshotState {
            snapshot: initial_snapshot,
            enrichment_generation: 0,
            usage_auth_label: None,
            checked: false,
            usage_revision: 0,
        }),
        settings: Mutex::new(initial_settings),
        recheck_pending: Mutex::new(false),
        enrichment: tokio::sync::Mutex::new(None),
        enrichment_abort: Mutex::new(None),
        refresh_interval_changes: Notify::new(),
    });
    let mut tasks = Vec::new();

    if follows_host_interval {
        match (host.subscribe_settings)() {
            Ok(mut changes) => {
                let shared = Arc::clone(&shared);
                let task = tokio::spawn(async move {
                    let mut last = None;
                    while let Some(settings) = changes.next().await {
                        let interval = Some(provider_health_refresh_interval(&settings));
                        if interval != last {
                            last = interval;
                            shared.refresh_interval_changes.notify_one();
                        }
                    }
                });
                tasks.push(task.abort_handle());
            }
            Err(error) => (shared.log_error)(&error),
        }
    }

    // A failed check must not end this subscription: the next settings change
    // retries, like the periodic and initial checks below.
    let mut stream_settings = input.stream_settings;
    let task = tokio::spawn({
        let shared = Arc::clone(&shared);
        async move {
            while let Some(next_settings) = stream_settings.next().await {
                let applied = shared
                    .apply_snapshot(next_settings, ApplySnapshotOptions::default())
                    .await;
                shared.log_failure(applied);
            }
        }
    });
    tasks.push(task.abort_handle());

    let task = tokio::spawn({
        let shared = Arc::clone(&shared);
        async move {
            loop {
                let refreshed = shared.wait_and_refresh().await;
                shared.log_failure(refreshed);
            }
        }
    });
    tasks.push(task.abort_handle());

    // Probes spawn provider CLIs; starting them during server startup slows the first client load.
    let await_server_ready = host.await_server_ready;
    let task = tokio::spawn({
        let shared = Arc::clone(&shared);
        async move {
            if let Some(ready) = await_server_ready {
                ready.await;
            }
            // Read under the lock, so a settings check in flight cannot be overwritten with older settings.
            let _permit = shared.refresh_semaphore.lock().await;
            let settings = lock(&shared.settings).clone();
            let applied = shared
                .apply_snapshot_base(
                    settings,
                    ApplySnapshotOptions {
                        force_refresh: true,
                        ..Default::default()
                    },
                )
                .await;
            shared.log_failure(applied);
        }
    });
    tasks.push(task.abort_handle());

    Ok(MadeManagedServerProvider { shared, tasks })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use pretty_assertions::assert_eq;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Semaphore;

    /// A gate that opens once and stays open (`Deferred<void>`).
    #[derive(Clone)]
    struct Gate(Arc<Semaphore>);

    impl Gate {
        fn new() -> Self {
            Self(Arc::new(Semaphore::new(0)))
        }

        fn open(&self) {
            self.0.add_permits(1);
        }

        async fn wait(&self) {
            drop(self.0.acquire().await.unwrap());
        }
    }

    type Input = ManagedServerProviderInput<bool>;
    type Check = Arc<
        dyn Fn(usize) -> BoxFuture<'static, Result<ServerProvider, ServerSettingsError>>
            + Send
            + Sync,
    >;

    fn provider(fields: Value) -> ServerProvider {
        let mut value = json!({
            "instanceId": "codex", "driver": "codex", "enabled": true, "installed": true,
            "version": "1.0.0", "status": "ready", "auth": { "status": "authenticated" },
            "checkedAt": "2026-04-10T00:00:01.000Z",
            "models": [], "slashCommands": [], "skills": [],
        });
        for (key, field) in fields.as_object().unwrap() {
            value[key] = field.clone();
        }
        serde_json::from_value(value).unwrap()
    }

    fn initial() -> ServerProvider {
        provider(json!({
            "version": null, "status": "warning", "auth": { "status": "unknown" },
            "checkedAt": "2026-04-10T00:00:00.000Z",
            "message": "Checking provider availability...",
        }))
    }

    fn refreshed() -> ServerProvider {
        provider(json!({}))
    }

    fn refreshed_second() -> ServerProvider {
        provider(json!({
            "checkedAt": "2026-04-10T00:00:03.000Z",
            "message": "Refreshed provider availability again.",
        }))
    }

    fn model(slug: &str) -> Value {
        json!([{ "slug": slug, "name": slug, "isCustom": false, "capabilities": { "optionDescriptors": [] } }])
    }

    fn wire(snapshot: &ServerProvider) -> Value {
        serde_json::to_value(snapshot).unwrap()
    }

    fn windows(snapshot: &ServerProvider) -> Vec<(String, f64)> {
        usage_json(snapshot)
            .map(|limits| {
                usage_from_json(&limits)
                    .windows
                    .into_iter()
                    .map(|window| (window.id, window.used_percent))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn window(id: &str, kind: &str, used_percent: f64) -> ServerProviderUsageWindow {
        ServerProviderUsageWindow {
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: kind.to_owned(),
            model_ids: None,
            provider_ids: None,
            used_percent,
            resets_at: None,
            window_duration_mins: None,
        }
    }

    fn report(
        checked_at: &str,
        auth_label: Option<&str>,
        complete: bool,
        windows: Vec<ServerProviderUsageWindow>,
    ) -> ProviderUsageLimitsReport {
        ProviderUsageLimitsReport {
            windows,
            checked_at: checked_at.to_owned(),
            auth_label: auth_label.map(str::to_owned),
            complete: complete.then_some(true),
        }
    }

    fn maintenance() -> ProviderMaintenanceCapabilities {
        ProviderMaintenanceCapabilities {
            provider: "codex".to_owned(),
            package_name: Some("@openai/codex".to_owned()),
            update: None,
            latest_version: None,
            lookup_latest_version: None,
            latest_version_cache_key: None,
            compare_versions: None,
            install_path: None,
            manual_command: None,
        }
    }

    /// `check` receives the number of the check, from 1.
    fn input(check: Check) -> (Input, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let input = ManagedServerProviderInput {
            resolve_maintenance: Arc::new(|_| async { maintenance() }.boxed()),
            get_settings: Arc::new(|| async { Ok(true) }.boxed()),
            stream_settings: futures::stream::pending().boxed(),
            have_settings_changed: Arc::new(|previous, next| previous != next),
            initial_snapshot: Box::new(|_| async { initial() }.boxed()),
            check_provider: Arc::new(move |_| check(counter.fetch_add(1, Ordering::SeqCst) + 1)),
            check_usage_limits: None,
            invalidate_usage_cache: None,
            enrich_snapshot: None,
            refresh_interval: Some(Duration::from_secs(3600)),
            refresh_on_interval: RefreshOnInterval::Always,
            check_provider_on_settings_change: None,
        };
        (input, calls)
    }

    fn always(snapshot: ServerProvider) -> Check {
        Arc::new(move |_| {
            let snapshot = snapshot.clone();
            async move { Ok(snapshot) }.boxed()
        })
    }

    fn host() -> ManagedProviderHost {
        ManagedProviderHost {
            get_settings: Arc::new(|| Ok(json!({}))),
            subscribe_settings: Arc::new(|| Ok(futures::stream::pending().boxed())),
            should_run_background_work: Arc::new(|_| true),
            await_server_ready: None,
            log_error: Arc::new(|_| {}),
        }
    }

    async fn make(input: Input) -> MadeManagedServerProvider<bool> {
        make_managed_server_provider(input, host()).await.unwrap()
    }

    /// Makes the provider and waits for its first check to publish.
    async fn make_checked(input: Input) -> MadeManagedServerProvider<bool> {
        let provider = make(input).await;
        let mut changes = provider.stream_changes();
        changes.next().await.unwrap();
        drop(changes);
        provider
    }

    async fn label(provider: &MadeManagedServerProvider<bool>) -> Option<String> {
        auth_text(&provider.get_snapshot().await.auth.label).map(str::to_owned)
    }

    fn usage_snapshot(used_percent: f64) -> ServerProvider {
        provider(json!({ "usageLimits": {
            "checkedAt": "2026-04-10T00:00:01.000Z",
            "windows": [{ "id": "five_hour", "kind": "session", "label": "Session", "usedPercent": used_percent }],
        } }))
    }

    #[tokio::test]
    async fn queues_one_usage_refresh_behind_an_in_flight_refresh() {
        let started = Gate::new();
        let release = Gate::new();
        let (started_probe, release_probe) = (started.clone(), release.clone());
        let (mut input, calls) = input(Arc::new(move |count| {
            let (started, release) = (started_probe.clone(), release_probe.clone());
            async move {
                if count == 2 {
                    started.open();
                    release.wait().await;
                }
                Ok(usage_snapshot(if count == 1 { 20.0 } else { 100.0 }))
            }
            .boxed()
        }));
        let invalidated = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&invalidated);
        input.invalidate_usage_cache = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async {}.boxed()
        }));
        input.refresh_on_interval = RefreshOnInterval::Never;
        let provider = make_checked(input).await;
        let shared = &provider.shared;
        let running = tokio::spawn({
            let shared = Arc::clone(shared);
            async move { shared.refresh_usage().await }
        });
        started.wait().await;
        let mut queued = Box::pin(shared.refresh_usage());
        assert!(futures::poll!(&mut queued).is_pending());
        // The queued refresh covers this one.
        shared.refresh_usage().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(windows(&shared.snapshot())[0].1, 20.0);
        release.open();
        running.await.unwrap().unwrap();
        queued.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(invalidated.load(Ordering::SeqCst), 2);
        assert_eq!(windows(&shared.snapshot())[0].1, 100.0);
    }

    #[tokio::test]
    async fn keeps_the_waiting_usage_refreshs_claim_when_the_running_one_is_interrupted() {
        let usage_started = Gate::new();
        let status_started = Gate::new();
        let release_status = Gate::new();
        let gates = (
            usage_started.clone(),
            status_started.clone(),
            release_status.clone(),
        );
        let (mut input, calls) = input(Arc::new(move |count| {
            let (usage_started, status_started, release_status) = gates.clone();
            async move {
                if count == 2 {
                    usage_started.open();
                    futures::future::pending::<()>().await;
                }
                if count == 3 {
                    status_started.open();
                    release_status.wait().await;
                }
                Ok(usage_snapshot(1.0))
            }
            .boxed()
        }));
        input.refresh_on_interval = RefreshOnInterval::Never;
        let provider = make_checked(input).await;
        let shared = &provider.shared;
        let running = tokio::spawn({
            let shared = Arc::clone(shared);
            async move { shared.refresh_usage().await }
        });
        usage_started.wait().await;
        let mut status = Box::pin(provider.refresh());
        assert!(futures::poll!(&mut status).is_pending());
        let mut waiting = Box::pin(shared.refresh_usage());
        assert!(futures::poll!(&mut waiting).is_pending());
        running.abort();
        let _ = running.await;
        assert!(futures::poll!(&mut status).is_pending());
        status_started.wait().await;
        // The waiting refresh still holds the claim, so this one returns at once.
        shared.refresh_usage().await.unwrap();
        release_status.open();
        status.await;
        waiting.await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn runs_the_initial_check_in_the_background_and_streams_the_refreshed_snapshot() {
        let release = Gate::new();
        let gate = release.clone();
        let (input, calls) = input(Arc::new(move |_| {
            let gate = gate.clone();
            async move {
                gate.wait().await;
                Ok(refreshed())
            }
            .boxed()
        }));
        let provider = make(input).await;
        assert_eq!(wire(&provider.get_snapshot().await), wire(&initial()));
        assert_eq!(provider.is_awaiting_first_check().await, Some(true));
        let mut changes = provider.stream_changes();
        release.open();
        assert_eq!(wire(&changes.next().await.unwrap()), wire(&refreshed()));
        assert_eq!(wire(&provider.get_snapshot().await), wire(&refreshed()));
        assert_eq!(provider.is_awaiting_first_check().await, Some(false));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn holds_the_first_provider_check_until_server_startup_finishes() {
        let ready = Gate::new();
        let gate = ready.clone();
        let mut host = host();
        host.await_server_ready = Some(async move { gate.wait().await }.boxed());
        let (input, calls) = input(always(refreshed()));
        let provider = make_managed_server_provider(input, host).await.unwrap();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(provider.is_awaiting_first_check().await, Some(true));
        let mut changes = provider.stream_changes();
        ready.open();
        changes.next().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn skips_periodic_refreshes_without_foreground_provider_status_demand() {
        let (asked, mut asks) = mpsc::unbounded_channel();
        let mut host = host();
        host.should_run_background_work = Arc::new(move |scope| {
            let _ = asked.send(scope.clone());
            false
        });
        let (mut input, calls) = input(always(refreshed()));
        input.refresh_interval = Some(Duration::from_millis(1));
        let provider = make_managed_server_provider(input, host).await.unwrap();
        let mut changes = provider.stream_changes();
        changes.next().await.unwrap();
        while asks.try_recv().is_ok() {}
        for expected in [
            json!({ "type": "provider-status" }),
            json!({ "type": "provider-status", "instanceId": "codex" }),
            json!({ "type": "provider-status" }),
        ] {
            assert_eq!(asks.recv().await.unwrap(), expected);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stops_periodic_recovery_checks_once_the_snapshot_is_ready() {
        let (mut input, calls) = input(Arc::new(|count| {
            async move {
                Ok(if count == 1 {
                    provider(json!({ "status": "error" }))
                } else {
                    refreshed()
                })
            }
            .boxed()
        }));
        input.refresh_interval = Some(Duration::from_millis(1));
        input.refresh_on_interval = RefreshOnInterval::When(Arc::new(|snapshot| {
            matches!(snapshot.status, ServerProviderStatus::Error)
        }));
        let provider = make(input).await;
        let mut changes = provider.stream_changes();
        let statuses = [
            changes.next().await.unwrap().status,
            changes.next().await.unwrap().status,
        ];
        assert!(matches!(
            statuses,
            [ServerProviderStatus::Error, ServerProviderStatus::Ready]
        ));
        provider.shared.wait_and_refresh().await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn rechecks_a_ready_provider_after_one_failed_periodic_check_before_publishing_it() {
        let failed = provider(json!({ "status": "error", "auth": { "status": "unknown" } }));
        let (mut input, _) = input(Arc::new(move |count| {
            let snapshot = if count == 1 {
                refreshed()
            } else {
                failed.clone()
            };
            async move { Ok(snapshot) }.boxed()
        }));
        let deferrals: Arc<Mutex<Vec<bool>>> = Arc::default();
        let check = Arc::clone(&input.check_provider);
        input.check_provider = Arc::new({
            let deferrals = Arc::clone(&deferrals);
            move |deferring| {
                lock(&deferrals).push(deferring);
                check(deferring)
            }
        });
        let provider = make_checked(input).await;
        let shared = &provider.shared;
        let mut changes = provider.stream_changes();
        shared.refresh_on_interval(true).await.unwrap();
        assert!(*lock(&shared.recheck_pending));
        assert!(matches!(
            shared.snapshot().status,
            ServerProviderStatus::Ready
        ));
        assert!(futures::poll!(changes.next()).is_pending());
        // The recheck shows a failure that persists.
        shared.refresh_on_interval(false).await.unwrap();
        assert!(matches!(
            changes.next().await.unwrap().status,
            ServerProviderStatus::Error
        ));
        assert_eq!(*lock(&deferrals), [false, true, false]);
    }

    fn settings_error() -> ServerSettingsError {
        serde_json::from_value(json!({
            "_tag": "ServerSettingsError",
            "settingsPath": "/t3/userdata/settings.json",
            "operation": "read-file",
        }))
        .unwrap()
    }

    fn settings_channel(input: &mut Input) -> mpsc::UnboundedSender<bool> {
        let (sender, receiver) = mpsc::unbounded_channel();
        input.stream_settings = futures::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|settings| (settings, receiver))
        })
        .boxed();
        sender
    }

    // Covers "reruns the provider check when streamed settings change" and "keeps consuming
    // settings changes after a provider check fails".
    #[tokio::test]
    async fn streamed_settings_changes_recheck_the_provider_even_after_a_failed_check() {
        let (mut input, calls) = input(Arc::new(|count| {
            async move {
                match count {
                    1 => Ok(refreshed()),
                    2 => Err(settings_error()),
                    _ => Ok(refreshed_second()),
                }
            }
            .boxed()
        }));
        let settings = settings_channel(&mut input);
        let (logged, mut logs) = mpsc::unbounded_channel();
        let mut host = host();
        host.log_error = Arc::new(move |message| {
            let _ = logged.send(message.to_owned());
        });
        let provider = make_managed_server_provider(input, host).await.unwrap();
        let mut changes = provider.stream_changes();
        assert_eq!(wire(&changes.next().await.unwrap()), wire(&refreshed()));
        // The failed application never advances the stored settings, so the same change still
        // differs next time.
        settings.send(false).unwrap();
        assert!(logs.recv().await.unwrap().contains("read-file"));
        settings.send(false).unwrap();
        assert_eq!(
            wire(&changes.next().await.unwrap()),
            wire(&refreshed_second())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            wire(&provider.get_snapshot().await),
            wire(&refreshed_second())
        );
    }

    #[tokio::test]
    async fn rechecks_an_auth_failure_when_unrelated_settings_are_applied() {
        let (mut input, calls) = input(Arc::new(|count| {
            async move {
                Ok(if count == 1 {
                    provider(json!({ "status": "error", "auth": { "status": "unauthenticated" } }))
                } else {
                    refreshed()
                })
            }
            .boxed()
        }));
        let settings = settings_channel(&mut input);
        let provider = make_checked(input).await;
        let mut changes = provider.stream_changes();
        settings.send(true).unwrap();
        assert_eq!(wire(&changes.next().await.unwrap()), wire(&refreshed()));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Signed in: the same settings no longer cause a check.
        provider
            .shared
            .apply_snapshot(true, ApplySnapshotOptions::default())
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn streams_enrichment_after_the_base_check_and_ignores_stale_callbacks() {
        let (sent, mut callbacks) = mpsc::unbounded_channel();
        let (mut input, _) = input(Arc::new(|count| {
            async move {
                Ok(if count == 1 {
                    refreshed()
                } else {
                    refreshed_second()
                })
            }
            .boxed()
        }));
        input.enrich_snapshot = Some(Arc::new(move |input| {
            let _ = sent.send(input.publish_snapshot);
            async {}.boxed()
        }));
        let enriched = provider(json!({ "models": model("composer-2") }));
        let enriched_second = provider(json!({ "models": model("gpt-5.4") }));
        let provider = make(input).await;
        let mut changes = provider.stream_changes();
        assert_eq!(wire(&changes.next().await.unwrap()), wire(&refreshed()));
        let first = callbacks.recv().await.unwrap();
        first(enriched.clone());
        assert_eq!(wire(&changes.next().await.unwrap()), wire(&enriched));
        // An equal snapshot is not published again.
        first(enriched.clone());

        provider.refresh().await;
        let second = callbacks.recv().await.unwrap();
        first(enriched);
        second(enriched_second.clone());
        assert_eq!(
            wire(&changes.next().await.unwrap()),
            wire(&refreshed_second())
        );
        assert_eq!(wire(&changes.next().await.unwrap()), wire(&enriched_second));
        assert_eq!(wire(&provider.get_snapshot().await), wire(&enriched_second));
    }

    #[tokio::test]
    async fn ends_its_work_and_its_changes_once_closed_while_someone_still_holds_it() {
        let (started, mut enriching) = mpsc::unbounded_channel();
        let (mut input, calls) = input(always(refreshed()));
        input.enrich_snapshot = Some(Arc::new(move |_| {
            let held = Gate::new();
            let _ = started.send(Arc::downgrade(&held.0));
            async move { held.wait().await }.boxed()
        }));
        let provider = make(input).await;
        let mut changes = provider.stream_changes();
        changes.next().await.unwrap();
        let held = enriching.recv().await.unwrap();
        provider.close();
        assert!(changes.next().await.is_none());
        assert!(provider.stream_changes().next().await.is_none());
        while held.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
        assert_eq!(wire(&provider.get_snapshot().await), wire(&refreshed()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn applies_runtime_usage_updates_onto_the_published_snapshot() {
        let (input, _) = input(always(provider(json!({ "usageLimits": {
            "checkedAt": "2026-04-10T00:00:01.000Z",
            "windows": [
                { "id": "five_hour", "kind": "session", "label": "Session", "usedPercent": 10 },
                { "id": "seven_day", "kind": "weekly", "label": "Weekly", "usedPercent": 20, "resetsAt": "2026-04-17T00:00:00.000Z" },
            ],
            "resetCredits": { "availableCount": 2 },
        } }))));
        let provider = make_checked(input).await;
        let mut changes = provider.stream_changes();
        let mut weekly = window("seven_day", "weekly", 25.0);
        weekly.label = "Weekly".to_owned();
        provider
            .apply_usage_limits(report(
                "2026-04-10T00:05:00.000Z",
                Some("tier-1"),
                false,
                vec![weekly],
            ))
            .await;
        provider
            .apply_usage_limits(report(
                "2026-04-10T00:06:00.000Z",
                Some("tier-2"),
                false,
                Vec::new(),
            ))
            .await;
        let update = changes.next().await.unwrap();
        assert!(futures::poll!(changes.next()).is_pending());
        assert_eq!(auth_text(&update.auth.label), Some("tier-1"));
        assert_eq!(
            usage_json(&update).unwrap(),
            json!({
                "checkedAt": "2026-04-10T00:05:00.000Z",
                "windows": [
                    { "id": "five_hour", "kind": "session", "label": "Session", "usedPercent": 10.0 },
                    { "id": "seven_day", "kind": "weekly", "label": "Weekly", "usedPercent": 25.0, "resetsAt": "2026-04-17T00:00:00.000Z" },
                ],
                "resetCredits": { "availableCount": 2 },
            })
        );
        assert_eq!(wire(&provider.get_snapshot().await), wire(&update));
    }

    #[tokio::test]
    async fn keeps_the_plan_and_usage_across_a_failed_probe_and_stale_enrichment() {
        for clear_plan in [false, true] {
            let (sent, mut enrichments) = mpsc::unbounded_channel();
            let (mut input, _) = input(Arc::new(|count| {
                let failed = json!({
                    "checkedAt": "2026-04-10T00:00:03.000Z", "windows": [],
                    "unavailable": { "reason": "probeFailed" },
                });
                let snapshot = match count {
                    1 => provider(json!({
                        "auth": { "status": "authenticated", "workspaceId": "ws-a", "label": "tier-1" },
                        "usageLimits": {
                            "checkedAt": "2026-04-10T00:00:01.000Z",
                            "windows": [{ "id": "primary", "kind": "session", "label": "Session", "usedPercent": 10 }],
                        },
                    })),
                    2 => provider(json!({ "message": "second", "usageLimits": failed })),
                    _ => provider(json!({
                        "auth": { "status": "authenticated", "workspaceId": "ws-b" },
                        "usageLimits": failed,
                    })),
                };
                async move { Ok(snapshot) }.boxed()
            }));
            input.enrich_snapshot = Some(Arc::new(move |input| {
                let _ = sent.send((input.snapshot, input.publish_snapshot));
                async {}.boxed()
            }));
            let provider = make_checked(input).await;
            let (mut stale, publish) = enrichments.recv().await.unwrap();
            let live = vec![window("primary", "session", 60.0)];
            let at = "2026-04-10T00:00:02.000Z";
            provider
                .apply_usage_limits(report(at, Some("tier-2"), false, live.clone()))
                .await;
            if clear_plan {
                provider
                    .apply_usage_limits(report(at, None, true, live))
                    .await;
            }
            let expected_label = (!clear_plan).then_some("tier-2");
            let live = [("primary".to_owned(), 60.0)];

            stale.models = serde_json::from_value(model("composer-2")).unwrap();
            publish(stale);
            let enriched = provider.get_snapshot().await;
            assert_eq!(enriched.models.len(), 1);
            assert_eq!(windows(&enriched), live);
            assert_eq!(auth_text(&enriched.auth.label), expected_label);

            let refreshed = provider.refresh().await;
            assert_eq!(auth_text(&refreshed.message), Some("second"));
            assert_eq!(windows(&refreshed), live);
            assert_eq!(auth_text(&refreshed.auth.workspace_id), Some("ws-a"));
            assert_eq!(auth_text(&refreshed.auth.label), expected_label);

            let switched = provider.refresh().await;
            assert_eq!(auth_text(&switched.auth.workspace_id), Some("ws-b"));
            assert!(matches!(
                unavailable_reason(&switched),
                Some(ServerProviderUsageLimitsUnavailableReason::ProbeFailed)
            ));
        }
    }

    #[tokio::test]
    async fn keeps_the_live_plan_and_limits_after_an_empty_or_missing_reading() {
        for (has_usage, clear_plan) in [(true, false), (false, false), (true, true), (false, true)]
        {
            let started = Gate::new();
            let release = Gate::new();
            let gates = (started.clone(), release.clone());
            let (input, _) = input(Arc::new(move |count| {
                let (started, release) = gates.clone();
                let mut fields =
                    json!({ "auth": { "status": "authenticated", "label": "tier-1" } });
                if has_usage {
                    fields["usageLimits"] =
                        json!({ "checkedAt": "2026-04-10T00:00:01.000Z", "windows": [] });
                }
                async move {
                    if count > 1 {
                        started.open();
                        release.wait().await;
                    }
                    Ok(provider(fields))
                }
                .boxed()
            }));
            let provider = make_checked(input).await;
            let refresh = tokio::spawn({
                let shared = Arc::clone(&provider.shared);
                async move { shared.refresh_snapshot().await }
            });
            started.wait().await;
            let at = "2026-04-10T00:00:04.000Z";
            let live = vec![window("session", "session", 70.0)];
            provider
                .apply_usage_limits(report(at, Some("tier-2"), true, live.clone()))
                .await;
            if clear_plan {
                provider
                    .apply_usage_limits(report(at, None, true, live))
                    .await;
            }
            release.open();
            let refreshed = refresh.await.unwrap().unwrap();
            assert_eq!(
                auth_text(&refreshed.auth.label),
                (!clear_plan).then_some("tier-2")
            );
            assert_eq!(windows(&refreshed), [("session".to_owned(), 70.0)]);
            assert!(unavailable_reason(&refreshed).is_none());
        }
    }

    #[tokio::test]
    async fn drops_an_earlier_plan_override_after_a_complete_reading_without_a_label() {
        let at = "2026-04-10T00:00:04.000Z";
        let (input, _) = input(always(provider(json!({ "usageLimits": {
            "checkedAt": at,
            "windows": [{ "id": "session", "kind": "session", "label": "session", "usedPercent": 70 }],
        } }))));
        let provider = make_checked(input).await;
        let live = vec![window("session", "session", 70.0)];
        provider
            .apply_usage_limits(report(at, Some("tier-2"), true, live.clone()))
            .await;
        provider.refresh().await;
        assert_eq!(label(&provider).await.as_deref(), Some("tier-2"));
        provider
            .apply_usage_limits(report(at, None, true, live))
            .await;
        assert_eq!(label(&provider).await, None);
        let refreshed = provider.refresh().await;
        assert_eq!(auth_text(&refreshed.auth.label), None);
        assert_eq!(windows(&refreshed), [("session".to_owned(), 70.0)]);
    }

    #[tokio::test]
    async fn keeps_sparse_usage_unavailable_after_probe_failure_until_a_full_probe_recovers() {
        let failed = json!({
            "checkedAt": "2026-04-10T00:00:01.000Z", "windows": [],
            "unavailable": { "reason": "probeFailed", "message": "Usage probe timed out." },
        });
        let complete = json!({
            "checkedAt": "2026-04-10T00:00:04.000Z",
            "windows": [
                { "id": "five_hour", "kind": "session", "label": "session", "usedPercent": 10.0 },
                { "id": "seven_day", "kind": "weekly", "label": "weekly", "usedPercent": 25.0 },
            ],
        });
        let probes = (failed.clone(), complete.clone());
        let (mut input, _) = input(Arc::new(move |count| {
            let limits = if count < 3 { &probes.0 } else { &probes.1 };
            let snapshot = provider(json!({ "usageLimits": limits }));
            async move { Ok(snapshot) }.boxed()
        }));
        input.refresh_on_interval = RefreshOnInterval::Never;
        let provider = make_checked(input).await;
        let mut changes = provider.stream_changes();
        for second in [2, 3] {
            provider
                .apply_usage_limits(report(
                    &format!("2026-04-10T00:00:0{second}.000Z"),
                    None,
                    false,
                    vec![window("seven_day", "weekly", 20.0)],
                ))
                .await;
        }
        let partial = changes.next().await.unwrap();
        assert!(futures::poll!(changes.next()).is_pending());
        assert_eq!(
            usage_json(&partial).unwrap(),
            json!({
                "checkedAt": "2026-04-10T00:00:02.000Z",
                "windows": [{ "id": "seven_day", "kind": "weekly", "label": "weekly", "usedPercent": 20.0 }],
                "unavailable": failed["unavailable"],
            })
        );
        assert_eq!(usage_json(&provider.refresh().await).unwrap(), failed);
        assert_eq!(usage_json(&provider.refresh().await).unwrap(), complete);
    }

    #[tokio::test]
    async fn a_periodic_usage_check_recovers_usage_without_a_provider_check() {
        let (mut input, calls) = input(always(provider(json!({ "usageLimits": {
            "checkedAt": "2026-04-10T00:00:01.000Z", "windows": [],
            "unavailable": { "reason": "probeFailed" },
        } }))));
        input.check_usage_limits = Some(Arc::new(|| {
            async { usage_snapshot(33.0).usage_limits.flatten() }.boxed()
        }));
        let provider = make_checked(input).await;
        provider.shared.refresh_on_interval(true).await.unwrap();
        let snapshot = provider.get_snapshot().await;
        assert_eq!(windows(&snapshot), [("five_hour".to_owned(), 33.0)]);
        assert!(unavailable_reason(&snapshot).is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn reads_the_refresh_interval_from_host_settings() {
        assert_eq!(provider_health_refresh_interval(&json!({})), 300_000.0);
        assert_eq!(
            provider_health_refresh_interval(
                &json!({ "backgroundActivity": { "profile": "battery-saver" } })
            ),
            900_000.0
        );
        assert_eq!(
            provider_health_refresh_interval(&json!({ "backgroundActivity": {
                "profile": "custom", "baseProfile": "balanced",
                "overrides": { "providerHealthRefreshInterval": 1000 },
            } })),
            1000.0
        );
        assert_eq!(
            provider_health_refresh_interval(&json!({ "providerHealthRefreshInterval": 0 })),
            0.0
        );
    }
}
