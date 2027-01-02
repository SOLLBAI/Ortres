//! The one background policy of this server, which holds the leases of every client.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use jiff::Timestamp;
use ortres_protocol::Failure;
use ortres_shared::background_activity_settings::ResolvedBackgroundActivitySettings;
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    BackgroundPolicy, BackgroundScope, ClientActivityReportInput, ShouldRunOpportunisticWork,
};
use crate::background::host_power_monitor::{self, HostPowerMonitor, HostPowerSnapshot};
use crate::methods::{Deferred, hand_back_because, is_untrimmed};
use crate::server_settings_codec::schema::{is_slug, longer_than};
use crate::usage::usage_limit_sources::ShouldRunScopeWork;

/// Above every client id that counts up from 0.
const FIRST_CLIENT_ID: u64 = 1 << 40;
/// Leases are keyed by session too; here the client id alone is unique.
const SESSION_ID: &str = "ortresd";

pub struct LivePolicy {
    policy: BackgroundPolicy,
    host_power: Arc<HostPowerMonitor>,
    settings: Arc<Mutex<Option<ResolvedBackgroundActivitySettings>>>,
    next_client_id: AtomicU64,
}

impl LivePolicy {
    /// Until the settings and power state are read: the balanced profile on a host whose power is unknown.
    pub fn new() -> Arc<Self> {
        Self::with_clock(Arc::new(|| Timestamp::now().as_millisecond()))
    }

    fn with_clock(now_ms: super::Clock) -> Arc<Self> {
        // The monitor drops states older than its own, and what the desktop reports can be older
        // than this process: it reports only changes.
        let unknown = HostPowerSnapshot {
            updated_at: "1970-01-01T00:00:00.000Z".to_owned(),
            ..host_power_monitor::make(None).snapshot()
        };
        let host_power = Arc::new(host_power_monitor::make(Some(unknown)));
        let settings: Arc<Mutex<Option<ResolvedBackgroundActivitySettings>>> = Arc::default();
        let read = settings.clone();
        let policy = super::make(
            host_power.clone(),
            Arc::new(move || {
                let settings = *read.lock().unwrap_or_else(PoisonError::into_inner);
                async move { settings }.boxed()
            }),
            now_ms,
        );
        Arc::new(Self {
            policy,
            host_power,
            settings,
            next_client_id: AtomicU64::new(FIRST_CLIENT_ID),
        })
    }

    pub fn should_run_opportunistic_work(self: &Arc<Self>) -> ShouldRunOpportunisticWork {
        let live = self.clone();
        Arc::new(move || {
            let live = live.clone();
            async move { live.policy.should_run_opportunistic_work().await }.boxed()
        })
    }

    pub fn should_run_scope_work(self: &Arc<Self>) -> ShouldRunScopeWork {
        let live = self.clone();
        Arc::new(move |scope| {
            let live = live.clone();
            async move { live.policy.should_run_scope_work(&scope).await }.boxed()
        })
    }

    /// For one client connection; its leases end when the last clone is dropped.
    pub fn connection(self: &Arc<Self>) -> Arc<ClientConnection> {
        Arc::new(ClientConnection {
            live: self.clone(),
            id: self.next_client_id.fetch_add(1, Ordering::Relaxed),
            reports_to_node: AtomicBool::new(false),
        })
    }

    pub fn apply_settings(&self, settings: ResolvedBackgroundActivitySettings) {
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = Some(settings);
    }

    pub fn report_host_power(&self, power: HostPowerSnapshot) {
        self.host_power.report(power);
    }
}

pub struct ClientConnection {
    live: Arc<LivePolicy>,
    id: u64,
    reports_to_node: AtomicBool,
}

impl ClientConnection {
    /// `server.reportClientActivity`. A report that [`is_valid_report`] does not take ends the lease
    /// of this connection, and every report after it is refused.
    pub fn report(&self, payload: &Value) -> Result<Value, Failure> {
        if !is_valid_report(payload) {
            self.reports_to_node.store(true, Ordering::SeqCst);
            self.live.policy.remove_rpc_client(SESSION_ID, self.id);
        }
        if self.reports_to_node.load(Ordering::SeqCst) {
            return Err(hand_back_because(Deferred::Gate));
        }
        let input = ClientActivityReportInput::deserialize(payload)
            .map_err(|error| Failure::Die(json!(error.to_string())))?;
        self.live
            .policy
            .report_client_activity(SESSION_ID, self.id, input);
        Ok(Value::Null)
    }
}

impl Drop for ClientConnection {
    fn drop(&mut self) {
        self.live.policy.remove_rpc_client(SESSION_ID, self.id);
    }
}

/// A `ClientActivityReportInput` whose decode changes nothing the policy reads.
fn is_valid_report(payload: &Value) -> bool {
    let kept = |id: &str| !id.is_empty() && is_untrimmed(id);
    // Absent is allowed, `null` is not, which serde reads alike.
    let is_absent_or = |key: &str, valid: fn(&Value) -> bool| payload.get(key).is_none_or(valid);
    let Ok(input) = ClientActivityReportInput::deserialize(payload) else {
        return false;
    };
    kept(&input.client_id)
        && !longer_than(&input.client_id, 128)
        && is_absent_or("environmentId", |id| {
            id.as_str().is_some_and(|id| !js_trim(id).is_empty())
        })
        && is_absent_or("appState", Value::is_string)
        && is_absent_or("lowPowerMode", Value::is_string)
        && input
            .observed_at
            .parse::<Timestamp>()
            .is_ok_and(|at| format!("{at:.3}") == input.observed_at)
        && payload["scopes"].as_array().is_some_and(|scopes| {
            scopes
                .iter()
                .all(|scope| scope.get("instanceId").is_none_or(Value::is_string))
        })
        && input.scopes.iter().all(|scope| match scope {
            BackgroundScope::Thread { thread_id } => kept(thread_id),
            BackgroundScope::ProviderStatus {
                instance_id: Some(id),
            } => is_slug(id, 64, |first| first.is_ascii_alphabetic()),
            _ => true,
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::AtomicI64;

    use ortres_shared::background_activity_settings::{
        BackgroundActivityProfile, get_background_activity_preset_settings,
    };
    use pretty_assertions::assert_eq;

    use super::*;

    fn report() -> Value {
        json!({
            "environmentId": "env-1",
            "clientId": "client-1",
            "clientKind": "web",
            "visible": true,
            "focused": true,
            "recentlyInteracted": true,
            "appState": "active",
            "scopes": [
                { "type": "vcs-status", "cwd": "/repo" },
                { "type": "provider-status", "instanceId": "codex" }
            ],
            "ttlMs": 45_000,
            "observedAt": "2026-05-13T00:00:00.000Z"
        })
    }

    fn configuration(suspended: bool, profile: &str) -> Value {
        json!({
            "hostPower": {
                "source": "electron-main", "idle": "false", "idleSeconds": null,
                "locked": "false", "suspended": suspended, "onBattery": "true",
                "lowPowerMode": "false", "thermalState": "nominal", "stale": false,
                "updatedAt": "2999-01-01T00:00:00.000Z"
            },
            "settings": {
                "profile": profile, "pauseWhenHostLocked": false,
                "pauseWhenHostLowPower": false, "pauseWhenClientLowPower": false,
                "pauseWhenOnBattery": profile == "battery-saver"
            }
        })
    }

    async fn asks(live: &LivePolicy, payload: Value) -> bool {
        match payload.get("scope") {
            None => live.policy.should_run_opportunistic_work().await,
            Some(scope) => {
                let scope = BackgroundScope::deserialize(scope).unwrap();
                live.policy.should_run_scope_work(&scope).await
            }
        }
    }

    fn configure(live: &LivePolicy, configuration: &Value) {
        let settings = &configuration["settings"];
        let profile = match settings["profile"].as_str().unwrap() {
            "balanced" => BackgroundActivityProfile::Balanced,
            "performance" => BackgroundActivityProfile::Performance,
            "battery-saver" => BackgroundActivityProfile::BatterySaver,
            other => panic!("unknown profile {other}"),
        };
        let flag = |name: &str| settings[name].as_bool().unwrap();
        live.apply_settings(ResolvedBackgroundActivitySettings {
            pause_when_host_locked: flag("pauseWhenHostLocked"),
            pause_when_host_low_power: flag("pauseWhenHostLowPower"),
            pause_when_client_low_power: flag("pauseWhenClientLowPower"),
            pause_when_on_battery: flag("pauseWhenOnBattery"),
            ..get_background_activity_preset_settings(profile)
        });
        let power = HostPowerSnapshot::deserialize(&configuration["hostPower"]).unwrap();
        live.report_host_power(power);
    }

    fn report_of(live: &LivePolicy, session_id: &str, client_id: u64, input: &Value) {
        let input = ClientActivityReportInput::deserialize(input).unwrap();
        live.policy
            .report_client_activity(session_id, client_id, input);
    }

    async fn snapshot_of(live: &LivePolicy) -> Value {
        serde_json::to_value(live.policy.snapshot().await).unwrap()
    }

    fn vcs() -> Value {
        json!({ "scope": { "type": "vcs-status", "cwd": "/repo" } })
    }

    #[tokio::test]
    async fn leases_last_until_the_connection_closes() {
        let live = LivePolicy::new();
        let may_poll = live.should_run_opportunistic_work();
        assert!(!may_poll().await);
        let (first, second) = (live.connection(), live.connection());
        assert_eq!(first.report(&report()), Ok(Value::Null));
        assert_eq!(second.report(&report()), Ok(Value::Null));
        assert!(may_poll().await);
        assert!(asks(&live, json!({})).await);
        assert!(asks(&live, vcs()).await);
        assert!(!asks(&live, json!({ "scope": { "type": "diagnostics" } })).await);

        // A request still running keeps its connection.
        let running = first.clone();
        drop(first);
        drop(second);
        assert!(may_poll().await);
        drop(running);
        assert!(!may_poll().await);
        assert!(!asks(&live, vcs()).await);
    }

    #[tokio::test]
    async fn follows_the_power_state_and_settings() {
        let live = LivePolicy::new();
        let connection = live.connection();
        connection.report(&report()).unwrap();
        for (suspended, profile, runs) in [
            (false, "balanced", true),
            (true, "balanced", false),
            (false, "performance", true),
            (false, "battery-saver", false),
        ] {
            configure(&live, &configuration(suspended, profile));
            assert_eq!(asks(&live, json!({})).await, runs, "{suspended} {profile}");
            assert_eq!(asks(&live, vcs()).await, runs, "{suspended} {profile}");
        }
        // Only the performance profile runs scoped work for a hidden client.
        let mut hidden = report();
        hidden["visible"] = json!(false);
        connection.report(&hidden).unwrap();
        for (profile, runs) in [("balanced", false), ("performance", true)] {
            configure(&live, &configuration(false, profile));
            assert_eq!(asks(&live, vcs()).await, runs, "{profile}");
        }
    }

    #[tokio::test]
    async fn a_client_with_a_refused_report_has_no_lease() {
        let live = LivePolicy::new();
        let connection = live.connection();
        connection.report(&report()).unwrap();
        assert!(asks(&live, json!({})).await);

        let handed_back = Err(hand_back_because(Deferred::Gate));
        let mut unusual = report();
        unusual["observedAt"] = json!("2026-05-13");
        assert_eq!(connection.report(&unusual), handed_back);
        assert!(!asks(&live, json!({})).await);
        assert_eq!(connection.report(&report()), handed_back);
        assert!(!asks(&live, json!({})).await);

        // Another connection still reports here.
        assert_eq!(live.connection().report(&report()), Ok(Value::Null));
    }

    #[tokio::test]
    async fn takes_a_power_state_older_than_the_policy() {
        let live = LivePolicy::new();
        let connection = live.connection();
        connection.report(&report()).unwrap();
        assert!(asks(&live, json!({})).await);
        let mut older = configuration(true, "balanced");
        older["hostPower"]["updatedAt"] = json!("2026-05-13T00:00:00.000Z");
        configure(&live, &older);
        assert!(!asks(&live, json!({})).await);
        let snapshot = snapshot_of(&live).await;
        assert_eq!(snapshot["hostPower"]["suspended"], true);
        assert_eq!(snapshot["hostPower"]["stale"], false);
    }

    #[tokio::test]
    async fn a_client_that_stops_reporting_lapses() {
        let now = Arc::new(AtomicI64::new(0));
        let clock = now.clone();
        let live = LivePolicy::with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
        let connection = live.connection();
        connection.report(&report()).unwrap();
        now.store(44_999, Ordering::SeqCst);
        assert!(asks(&live, json!({})).await);
        now.store(45_000, Ordering::SeqCst);
        assert!(!asks(&live, json!({})).await);
    }

    fn golden(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/server.reportClientActivity")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn overridden(overrides: &Value) -> Value {
        let mut input = json!({
            "clientId": "client-1", "clientKind": "web", "visible": true, "focused": true,
            "recentlyInteracted": true, "scopes": [{ "type": "vcs-status", "cwd": "/repo" }],
            "observedAt": "2026-05-13T00:00:00.000Z"
        });
        for (key, value) in overrides.as_object().unwrap() {
            input[key] = value.clone();
        }
        input
    }

    #[test]
    fn takes_only_reports_node_takes() {
        let (cases, node) = (golden("cases.json"), golden("node.json"));
        let inputs = cases["inputs"].as_array().unwrap();
        let taken = node["inputs"].as_array().unwrap();
        assert_eq!(inputs.len(), taken.len());
        for (input, taken) in inputs.iter().zip(taken) {
            // Node trims the client id, and reads more dates than ortresd does.
            let changed = input["clientId"].is_string() || input["observedAt"].is_string();
            let expected = taken == &json!(true) && !changed;
            assert_eq!(is_valid_report(&overridden(input)), expected, "{input}");
        }
    }

    #[tokio::test]
    async fn answers_as_nodes_policy_does() {
        let (cases, node) = (golden("cases.json"), golden("node.json"));
        let now = Arc::new(AtomicI64::new(0));
        let clock = now.clone();
        let live = LivePolicy::with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
        // The recording starts at 1970, before the time an unknown power state is given.
        let recorded = |mut configuration: Value| {
            configuration["hostPower"]["updatedAt"] = json!("2999-01-01T00:00:00.000Z");
            configuration
        };
        configure(&live, &recorded(node["start"].clone()));
        let steps = cases["steps"].as_array().unwrap();
        let answers = node["steps"].as_array().unwrap();
        assert_eq!(steps.len(), answers.len());
        for (step, expected) in steps.iter().zip(answers) {
            now.store(step["at"].as_i64().unwrap(), Ordering::SeqCst);
            if let Some(report) = step["report"].as_array() {
                let client = report[0].as_u64().unwrap();
                report_of(&live, "session-1", client, &overridden(&report[1]));
            }
            if let Some(client) = step["remove"].as_u64() {
                live.policy.remove_rpc_client("session-1", client);
            }
            if expected["configuration"].is_object() {
                configure(&live, &recorded(expected["configuration"].clone()));
            }
            assert_eq!(
                asks(&live, json!({})).await,
                expected["opportunistic"],
                "{step}"
            );
            for (scope, runs) in node["scopes"]
                .as_array()
                .unwrap()
                .iter()
                .zip(expected["scope"].as_array().unwrap())
            {
                let answer = asks(&live, json!({ "scope": scope })).await;
                assert_eq!(&json!(answer), runs, "{step} {scope}");
            }
            let mut snapshot = snapshot_of(&live).await;
            snapshot["hostPower"]["updatedAt"] =
                expected["snapshot"]["hostPower"]["updatedAt"].clone();
            assert_eq!(snapshot, expected["snapshot"], "{step}");
        }
    }
}
