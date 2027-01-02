#![allow(dead_code)]

//! Port of `apps/server/src/background/BackgroundPolicy.ts`.
//!
//! The settings come in as a closure, already resolved: Node sends them (`live_policy`).

pub mod live_policy;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::background_activity_settings::{
    BackgroundActivityProfile, ResolvedBackgroundActivitySettings,
    get_background_activity_preset_settings,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::task::JoinSet;

use crate::background::host_power_monitor::{HostPowerMonitor, HostPowerSnapshot};
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    BackgroundBooleanState, HostPowerThermalState,
};

const DEFAULT_LEASE_TTL_MS: f64 = 45_000.0;
const MAX_LEASE_TTL_MS: f64 = 120_000.0;
pub const MAX_CLIENT_ACTIVITY_LEASES_PER_RPC_CLIENT: usize = 16;

/// The contract's `BackgroundScope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum BackgroundScope {
    ServerConfig,
    ProviderStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
    },
    VcsStatus {
        cwd: String,
    },
    GitRefs {
        cwd: String,
    },
    Diagnostics,
    Thread {
        thread_id: String,
    },
}

/// The contract's `ClientKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientKind {
    Web,
    DesktopRenderer,
    Mobile,
    Unknown,
}

/// The contract's `appState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientAppState {
    Active,
    Inactive,
    Background,
    Unknown,
}

/// The contract's `ClientActivityReportInput`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientActivityReportInput {
    pub client_id: String,
    pub client_kind: ClientKind,
    pub visible: bool,
    pub focused: bool,
    pub recently_interacted: bool,
    #[serde(default)]
    pub app_state: Option<ClientAppState>,
    #[serde(default)]
    pub low_power_mode: Option<BackgroundBooleanState>,
    pub scopes: Vec<BackgroundScope>,
    #[serde(default, deserialize_with = "number")]
    pub ttl_ms: Option<f64>,
    pub observed_at: String,
}

/// `Schema.Number`, whose JSON writes what JSON numbers cannot be as text.
fn number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    match (&value, value.as_str()) {
        (_, Some("Infinity")) => Ok(f64::INFINITY),
        (_, Some("-Infinity")) => Ok(f64::NEG_INFINITY),
        (_, Some("NaN")) => Ok(f64::NAN),
        (value, _) => value
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("Expected number")),
    }
    .map(Some)
}

fn iso<S: Serializer>(millis: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    match crate::iso::format(*millis as f64) {
        Some(text) => serializer.serialize_str(&text),
        None => Err(serde::ser::Error::custom("Invalid time value")),
    }
}

/// The contract's `ClientActivityLease`; times are Unix milliseconds, written as ISO text.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientActivityLease {
    pub session_id: String,
    pub rpc_client_id: u64,
    pub client_id: String,
    pub client_kind: ClientKind,
    pub visible: bool,
    pub focused: bool,
    pub recently_interacted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_state: Option<ClientAppState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_power_mode: Option<BackgroundBooleanState>,
    pub scopes: Vec<BackgroundScope>,
    #[serde(serialize_with = "iso")]
    pub updated_at: i64,
    #[serde(serialize_with = "iso")]
    pub expires_at: i64,
}

/// The contract's `BackgroundPolicySnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundPolicySnapshot {
    pub host_power: HostPowerSnapshot,
    pub leases: Vec<ClientActivityLease>,
    pub active_foreground_lease_count: usize,
    pub active_scope_keys: Vec<String>,
    pub should_run_opportunistic_work: bool,
    #[serde(serialize_with = "iso")]
    pub updated_at: i64,
}

type Leases = IndexMap<String, ClientActivityLease>;

fn scope_key(scope: &BackgroundScope) -> String {
    match scope {
        BackgroundScope::ServerConfig => "server-config".to_owned(),
        BackgroundScope::Diagnostics => "diagnostics".to_owned(),
        BackgroundScope::ProviderStatus { instance_id } => match instance_id.as_deref() {
            Some(instance_id) if !instance_id.is_empty() => {
                format!("provider-status:{instance_id}")
            }
            _ => "provider-status".to_owned(),
        },
        BackgroundScope::VcsStatus { cwd } => format!("vcs-status:{cwd}"),
        BackgroundScope::GitRefs { cwd } => format!("git-refs:{cwd}"),
        BackgroundScope::Thread { thread_id } => format!("thread:{thread_id}"),
    }
}

fn is_lease_active(lease: &ClientActivityLease, now: i64) -> bool {
    lease.expires_at > now
}

fn lease_key(session_id: &str, rpc_client_id: u64, client_id: &str) -> String {
    serde_json::json!([session_id, rpc_client_id, client_id]).to_string()
}

fn upsert_client_activity_lease(leases: &mut Leases, lease: ClientActivityLease, now: i64) {
    leases.retain(|_, current| is_lease_active(current, now));

    let key = lease_key(&lease.session_id, lease.rpc_client_id, &lease.client_id);
    if !leases.contains_key(&key) {
        let mut connection_lease_count = 0;
        let mut oldest_connection_lease: Option<(&String, i64)> = None;
        for (current_key, current) in leases.iter() {
            if current.session_id != lease.session_id
                || current.rpc_client_id != lease.rpc_client_id
            {
                continue;
            }
            connection_lease_count += 1;
            if oldest_connection_lease.is_none_or(|(_, oldest)| current.updated_at < oldest) {
                oldest_connection_lease = Some((current_key, current.updated_at));
            }
        }
        if connection_lease_count >= MAX_CLIENT_ACTIVITY_LEASES_PER_RPC_CLIENT
            && let Some(oldest) = oldest_connection_lease.map(|(key, _)| key.clone())
        {
            leases.shift_remove(&oldest);
        }
    }

    leases.insert(key, lease);
}

fn is_foreground_lease(lease: &ClientActivityLease, now: i64) -> bool {
    is_lease_active(lease, now) && lease.visible && (lease.focused || lease.recently_interacted)
}

fn lease_has_scope(lease: &ClientActivityLease, scope: &BackgroundScope) -> bool {
    let key = scope_key(scope);
    lease
        .scopes
        .iter()
        .any(|lease_scope| scope_key(lease_scope) == key)
}

fn has_thermal_pressure(host_power: &HostPowerSnapshot) -> bool {
    matches!(
        host_power.thermal_state,
        HostPowerThermalState::Serious | HostPowerThermalState::Critical
    )
}

fn is_host_constrained(
    host_power: &HostPowerSnapshot,
    settings: &ResolvedBackgroundActivitySettings,
) -> bool {
    if host_power.stale {
        return false;
    }
    if host_power.suspended
        || (settings.pause_when_host_locked && host_power.locked == BackgroundBooleanState::True)
        || has_thermal_pressure(host_power)
    {
        return true;
    }
    if settings.pause_when_host_low_power
        && host_power.low_power_mode == BackgroundBooleanState::True
    {
        return true;
    }
    settings.pause_when_on_battery && host_power.on_battery == BackgroundBooleanState::True
}

fn is_client_constrained(
    lease: &ClientActivityLease,
    settings: &ResolvedBackgroundActivitySettings,
) -> bool {
    settings.pause_when_client_low_power
        && lease.low_power_mode == Some(BackgroundBooleanState::True)
}

fn lease_may_run_scoped_work(
    lease: &ClientActivityLease,
    scope: &BackgroundScope,
    now: i64,
    settings: &ResolvedBackgroundActivitySettings,
) -> bool {
    let active_with_scope = is_lease_active(lease, now) && lease_has_scope(lease, scope);
    if !active_with_scope || is_client_constrained(lease, settings) {
        return false;
    }
    if settings.profile == BackgroundActivityProfile::Performance {
        return true;
    }
    is_foreground_lease(lease, now)
}

fn compute_snapshot(
    host_power: HostPowerSnapshot,
    leases: &Leases,
    now: i64,
    settings: &ResolvedBackgroundActivitySettings,
) -> BackgroundPolicySnapshot {
    let active_leases: Vec<ClientActivityLease> = leases
        .values()
        .filter(|lease| is_lease_active(lease, now))
        .cloned()
        .collect();
    let foreground_leases: Vec<&ClientActivityLease> = active_leases
        .iter()
        .filter(|lease| is_foreground_lease(lease, now))
        .collect();
    let mut active_scope_keys: Vec<String> = active_leases
        .iter()
        .flat_map(|lease| lease.scopes.iter().map(scope_key))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // `toSorted` orders by UTF-16 code unit.
    active_scope_keys.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    let should_run_opportunistic_work = foreground_leases
        .iter()
        .any(|lease| !is_client_constrained(lease, settings))
        && !is_host_constrained(&host_power, settings);
    let active_foreground_lease_count = foreground_leases.len();
    BackgroundPolicySnapshot {
        host_power,
        leases: active_leases,
        active_foreground_lease_count,
        active_scope_keys,
        should_run_opportunistic_work,
        updated_at: now,
    }
}

/// `resolveServerBackgroundActivitySettings` of the settings; `None` is a failed read.
pub type GetSettings =
    Arc<dyn Fn() -> BoxFuture<'static, Option<ResolvedBackgroundActivitySettings>> + Send + Sync>;

/// "May I poll now?", asked before every scheduled poll.
pub type ShouldRunOpportunisticWork = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// The clock, in Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn lock(leases: &Mutex<Leases>) -> MutexGuard<'_, Leases> {
    leases.lock().unwrap_or_else(PoisonError::into_inner)
}

fn prune_expired(leases: &mut Leases, now: i64) {
    leases.retain(|_, lease| is_lease_active(lease, now));
}

/// `BackgroundPolicy`.
pub struct BackgroundPolicy {
    host_power_monitor: Arc<HostPowerMonitor>,
    get_settings: GetSettings,
    now_ms: Clock,
    leases: Arc<Mutex<Leases>>,
    _prune: JoinSet<()>,
}

/// `make`.
pub fn make(
    host_power_monitor: Arc<HostPowerMonitor>,
    get_settings: GetSettings,
    now_ms: Clock,
) -> BackgroundPolicy {
    let leases = Arc::new(Mutex::new(Leases::new()));
    let mut prune = JoinSet::new();
    let pruned = Arc::clone(&leases);
    let clock = Arc::clone(&now_ms);
    prune.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let now = clock();
            prune_expired(&mut lock(&pruned), now);
        }
    });
    BackgroundPolicy {
        host_power_monitor,
        get_settings,
        now_ms,
        leases,
        _prune: prune,
    }
}

/// `layer`.
pub fn layer(
    host_power_monitor: Arc<HostPowerMonitor>,
    get_settings: GetSettings,
    now_ms: Clock,
) -> BackgroundPolicy {
    make(host_power_monitor, get_settings, now_ms)
}

impl BackgroundPolicy {
    async fn background_activity_settings(&self) -> ResolvedBackgroundActivitySettings {
        (self.get_settings)().await.unwrap_or_else(|| {
            get_background_activity_preset_settings(BackgroundActivityProfile::Balanced)
        })
    }

    pub async fn snapshot(&self) -> BackgroundPolicySnapshot {
        let settings = self.background_activity_settings().await;
        let host_power = self.host_power_monitor.snapshot();
        let now = (self.now_ms)();
        compute_snapshot(host_power, &lock(&self.leases), now, &settings)
    }

    pub fn report_client_activity(
        &self,
        session_id: &str,
        rpc_client_id: u64,
        input: ClientActivityReportInput,
    ) {
        let requested = input.ttl_ms.unwrap_or(DEFAULT_LEASE_TTL_MS);
        // A NaN lifetime leaves an invalid expiry, which is never in the future.
        let ttl_ms = if requested.is_nan() {
            0
        } else {
            requested.clamp(1_000.0, MAX_LEASE_TTL_MS) as i64
        };
        let now = (self.now_ms)();
        let lease = ClientActivityLease {
            session_id: session_id.to_owned(),
            rpc_client_id,
            client_id: input.client_id,
            client_kind: input.client_kind,
            visible: input.visible,
            focused: input.focused,
            recently_interacted: input.recently_interacted,
            app_state: input.app_state,
            low_power_mode: input.low_power_mode,
            scopes: input.scopes,
            updated_at: now,
            expires_at: now.saturating_add(ttl_ms),
        };
        upsert_client_activity_lease(&mut lock(&self.leases), lease, now);
    }

    pub fn remove_rpc_client(&self, session_id: &str, rpc_client_id: u64) {
        lock(&self.leases).retain(|_, lease| {
            lease.session_id != session_id || lease.rpc_client_id != rpc_client_id
        });
    }

    pub async fn should_run_scope_work(&self, scope: &BackgroundScope) -> bool {
        let current = self.snapshot().await;
        let settings = self.background_activity_settings().await;
        if is_host_constrained(&current.host_power, &settings) {
            return false;
        }
        current
            .leases
            .iter()
            .any(|lease| lease_may_run_scoped_work(lease, scope, current.updated_at, &settings))
    }

    pub async fn should_run_opportunistic_work(&self) -> bool {
        self.snapshot().await.should_run_opportunistic_work
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::FutureExt as _;
    use ortres_shared::background_activity_settings::{
        BackgroundActivityOverrides, BackgroundActivityProfileSelection,
        BackgroundActivitySettings, DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
        DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL, ServerSettings,
        resolve_server_background_activity_settings,
    };
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::background::host_power_monitor;
    use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::HostPowerSource;

    // 2026-05-13T00:00:00.000Z
    const TEST_NOW: i64 = 1_778_630_400_000;

    fn nominal_host_power() -> HostPowerSnapshot {
        HostPowerSnapshot {
            source: HostPowerSource::Unknown,
            idle: BackgroundBooleanState::Unknown,
            idle_seconds: None,
            locked: BackgroundBooleanState::Unknown,
            suspended: false,
            on_battery: BackgroundBooleanState::Unknown,
            low_power_mode: BackgroundBooleanState::Unknown,
            thermal_state: HostPowerThermalState::Unknown,
            stale: true,
            updated_at: "2026-05-13T00:00:00.000Z".to_owned(),
        }
    }

    fn vcs_scope() -> BackgroundScope {
        BackgroundScope::VcsStatus {
            cwd: "/repo".to_owned(),
        }
    }

    fn make_report() -> ClientActivityReportInput {
        ClientActivityReportInput {
            client_id: "client-1".to_owned(),
            client_kind: ClientKind::Web,
            visible: true,
            focused: true,
            recently_interacted: true,
            app_state: None,
            low_power_mode: None,
            scopes: vec![vcs_scope()],
            ttl_ms: Some(45_000.0),
            observed_at: "2026-05-13T00:00:00.000Z".to_owned(),
        }
    }

    fn policy_for(
        host_power: HostPowerSnapshot,
        profile: BackgroundActivityProfile,
    ) -> BackgroundPolicy {
        let settings = ServerSettings {
            background_activity: BackgroundActivitySettings {
                schema_version: 1,
                profile: BackgroundActivityProfileSelection::Balanced,
                base_profile: None,
                overrides: BackgroundActivityOverrides::default(),
            },
            background_activity_profile: profile,
            automatic_git_fetch_interval: DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
            provider_health_refresh_interval: DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        };
        make(
            Arc::new(host_power_monitor::make(Some(host_power))),
            Arc::new(move || {
                let settings = resolve_server_background_activity_settings(&settings);
                async move { Some(settings) }.boxed()
            }),
            Arc::new(|| TEST_NOW),
        )
    }

    fn balanced(host_power: HostPowerSnapshot) -> BackgroundPolicy {
        policy_for(host_power, BackgroundActivityProfile::Balanced)
    }

    // BackgroundPolicy.test.ts:76 "removes all leases for a disconnected websocket connection"
    #[tokio::test]
    async fn removes_all_leases_for_a_disconnected_websocket_connection() {
        let policy = balanced(nominal_host_power());
        policy.report_client_activity("session-1", 1, make_report());
        policy.remove_rpc_client("session-1", 1);

        let snapshot = policy.snapshot().await;
        assert_eq!(snapshot.active_foreground_lease_count, 0);
        assert_eq!(snapshot.active_scope_keys, Vec::<String>::new());
        assert!(!snapshot.should_run_opportunistic_work);
    }

    // BackgroundPolicy.test.ts:92 "keeps leases from another session when rpc client ids are
    // reused"
    #[tokio::test]
    async fn keeps_leases_from_another_session_when_rpc_client_ids_are_reused() {
        let policy = balanced(nominal_host_power());
        policy.report_client_activity("session-1", 1, make_report());
        policy.report_client_activity(
            "session-2",
            1,
            ClientActivityReportInput {
                client_id: "client-2".to_owned(),
                ..make_report()
            },
        );

        policy.remove_rpc_client("session-1", 1);

        let snapshot = policy.snapshot().await;
        assert_eq!(snapshot.active_foreground_lease_count, 1);
        assert_eq!(snapshot.leases[0].session_id, "session-2");
        assert_eq!(snapshot.leases[0].client_id, "client-2");
    }

    // BackgroundPolicy.test.ts:117 "bounds client-id churn for one websocket connection"
    #[tokio::test]
    async fn bounds_client_id_churn_for_one_websocket_connection() {
        let policy = balanced(nominal_host_power());
        for index in 0..=MAX_CLIENT_ACTIVITY_LEASES_PER_RPC_CLIENT {
            policy.report_client_activity(
                "session-1",
                1,
                ClientActivityReportInput {
                    client_id: format!("client-{index}"),
                    ..make_report()
                },
            );
        }

        let snapshot = policy.snapshot().await;
        assert_eq!(
            snapshot.leases.len(),
            MAX_CLIENT_ACTIVITY_LEASES_PER_RPC_CLIENT
        );
        let newest = format!("client-{MAX_CLIENT_ACTIVITY_LEASES_PER_RPC_CLIENT}");
        assert!(
            snapshot
                .leases
                .iter()
                .any(|lease| lease.client_id == newest)
        );
    }

    // BackgroundPolicy.test.ts:151 "host suspension disables scoped and opportunistic work"
    #[tokio::test]
    async fn host_suspension_disables_scoped_and_opportunistic_work() {
        let policy = balanced(HostPowerSnapshot {
            suspended: true,
            stale: false,
            ..nominal_host_power()
        });
        policy.report_client_activity("session-1", 1, make_report());

        let snapshot = policy.snapshot().await;
        assert_eq!(snapshot.active_foreground_lease_count, 1);
        assert!(!snapshot.should_run_opportunistic_work);
        assert!(!policy.should_run_scope_work(&vcs_scope()).await);
    }

    // BackgroundPolicy.test.ts:175 "keeps background demand visible while preventing scoped work"
    #[tokio::test]
    async fn keeps_background_demand_visible_while_preventing_scoped_work() {
        let policy = balanced(nominal_host_power());
        policy.report_client_activity(
            "session-1",
            1,
            ClientActivityReportInput {
                focused: false,
                visible: false,
                ..make_report()
            },
        );

        let snapshot = policy.snapshot().await;
        assert_eq!(snapshot.active_foreground_lease_count, 0);
        assert_eq!(snapshot.active_scope_keys, ["vcs-status:/repo"]);
        assert!(!policy.should_run_scope_work(&vcs_scope()).await);
    }

    // BackgroundPolicy.test.ts:191 "keeps scoped work active after a recently used visible window
    // loses focus"
    #[tokio::test]
    async fn keeps_scoped_work_active_after_a_recently_used_window_loses_focus() {
        let policy = balanced(nominal_host_power());
        policy.report_client_activity(
            "session-1",
            1,
            ClientActivityReportInput {
                focused: false,
                recently_interacted: true,
                ..make_report()
            },
        );

        let snapshot = policy.snapshot().await;
        assert_eq!(snapshot.active_foreground_lease_count, 1);
        assert!(snapshot.should_run_opportunistic_work);
        assert!(policy.should_run_scope_work(&vcs_scope()).await);
    }

    // BackgroundPolicy.test.ts:207 "battery saver profile pauses scoped work on battery"
    #[tokio::test]
    async fn battery_saver_profile_pauses_scoped_work_on_battery() {
        let policy = policy_for(
            HostPowerSnapshot {
                on_battery: BackgroundBooleanState::True,
                stale: false,
                ..nominal_host_power()
            },
            BackgroundActivityProfile::BatterySaver,
        );
        policy.report_client_activity("session-1", 1, make_report());

        assert!(!policy.should_run_scope_work(&vcs_scope()).await);
    }

    // BackgroundPolicy.test.ts:231 "does not gate work on stale host power values"
    #[tokio::test]
    async fn pauses_scoped_work_from_a_platform_power_report() {
        let monitor = host_power_monitor::make_with_platform_probe(Arc::new(|| {
            Some(HostPowerSnapshot {
                source: HostPowerSource::NodeLinux,
                on_battery: BackgroundBooleanState::True,
                stale: false,
                ..nominal_host_power()
            })
        }));
        let snapshot = monitor.snapshot();
        let settings = ServerSettings {
            background_activity: BackgroundActivitySettings {
                schema_version: 1,
                profile: BackgroundActivityProfileSelection::Balanced,
                base_profile: None,
                overrides: BackgroundActivityOverrides::default(),
            },
            background_activity_profile: BackgroundActivityProfile::BatterySaver,
            automatic_git_fetch_interval: DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
            provider_health_refresh_interval: DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        };
        let policy = make(
            Arc::new(monitor),
            Arc::new(move || {
                let settings = resolve_server_background_activity_settings(&settings);
                async move { Some(settings) }.boxed()
            }),
            Arc::new(|| TEST_NOW),
        );
        assert_eq!(snapshot.on_battery, BackgroundBooleanState::True);
        policy.report_client_activity("session-1", 1, make_report());
        assert!(!policy.should_run_scope_work(&vcs_scope()).await);
    }

    #[tokio::test]
    async fn does_not_gate_work_on_stale_host_power_values() {
        let policy = policy_for(
            HostPowerSnapshot {
                locked: BackgroundBooleanState::True,
                on_battery: BackgroundBooleanState::True,
                low_power_mode: BackgroundBooleanState::True,
                thermal_state: HostPowerThermalState::Critical,
                stale: true,
                ..nominal_host_power()
            },
            BackgroundActivityProfile::BatterySaver,
        );
        policy.report_client_activity("session-1", 1, make_report());

        assert!(policy.should_run_scope_work(&vcs_scope()).await);
    }

    #[tokio::test]
    async fn bounds_lease_lifetimes_and_drops_expired_leases() {
        let policy = balanced(nominal_host_power());
        for (client_id, ttl_ms, expires_at) in [
            ("default", None, Some(TEST_NOW + 45_000)),
            ("short", Some(0.0), Some(TEST_NOW + 1_000)),
            ("long", Some(1_000_000.0), Some(TEST_NOW + 120_000)),
            ("never", Some(f64::NAN), None),
        ] {
            policy.report_client_activity(
                "session-1",
                1,
                ClientActivityReportInput {
                    client_id: client_id.to_owned(),
                    ttl_ms,
                    ..make_report()
                },
            );
            let found = policy
                .snapshot()
                .await
                .leases
                .iter()
                .find(|lease| lease.client_id == client_id)
                .map(|lease| lease.expires_at);
            assert_eq!(found, expires_at, "{client_id}");
        }
        let mut leases = lock(&policy.leases).clone();
        prune_expired(&mut leases, TEST_NOW + 45_000);
        assert_eq!(leases.len(), 1);
    }

    #[tokio::test]
    async fn writes_the_snapshot_as_the_contract_does() {
        let policy = balanced(nominal_host_power());
        policy.report_client_activity(
            "session-1",
            1,
            ClientActivityReportInput {
                scopes: vec![
                    BackgroundScope::ProviderStatus { instance_id: None },
                    BackgroundScope::Thread {
                        thread_id: "thread-1".to_owned(),
                    },
                ],
                ..make_report()
            },
        );
        let value = serde_json::to_value(policy.snapshot().await).unwrap();
        assert_eq!(value["updatedAt"], "2026-05-13T00:00:00.000Z");
        assert_eq!(
            value["activeScopeKeys"],
            serde_json::json!(["provider-status", "thread:thread-1"])
        );
        assert_eq!(
            value["leases"][0],
            serde_json::json!({
                "sessionId": "session-1",
                "rpcClientId": 1,
                "clientId": "client-1",
                "clientKind": "web",
                "visible": true,
                "focused": true,
                "recentlyInteracted": true,
                "scopes": [
                    {"type": "provider-status"},
                    {"type": "thread", "threadId": "thread-1"},
                ],
                "updatedAt": "2026-05-13T00:00:00.000Z",
                "expiresAt": "2026-05-13T00:00:45.000Z",
            })
        );
    }
}
