//! The one background policy of a server ortresd started. ortresd holds the leases of every
//! client, those Node serves itself included, and Node asks here before its polls
//! (apps/server/src/ortresd/OrtresdBackgroundPolicy.ts). Node sends what only it knows: the
//! host's power state, which the desktop reports to it, and the resolved settings.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use jiff::Timestamp;
use ortres_protocol::{Failure, Router};
use ortres_shared::background_activity_settings::{
    BackgroundActivityProfile, ResolvedBackgroundActivitySettings,
    get_background_activity_preset_settings,
};
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    BackgroundPolicy, BackgroundScope, ClientActivityReportInput, ShouldRunOpportunisticWork,
};
use crate::background::host_power_monitor::{self, HostPowerMonitor, HostPowerSnapshot};
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::server_settings_codec::schema::{is_slug, longer_than};
use crate::usage::usage_limit_sources::ShouldRunScopeWork;

const CONFIGURE: &str = "internal.background.configure";
const REPORT: &str = "internal.background.report";
const REMOVE_CLIENT: &str = "internal.background.removeClient";
const SNAPSHOT: &str = "internal.background.snapshot";
const SHOULD_RUN: &str = "internal.background.shouldRun";

/// Above every client id Node gives, which counts up from 0.
const FIRST_CLIENT_ID: u64 = 1 << 40;
/// Node keys leases by session too; here the client id alone is unique.
const SESSION_ID: &str = "ortresd";

/// The part of `ResolvedBackgroundActivitySettings` the policy reads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSettings {
    profile: String,
    pause_when_host_locked: bool,
    pause_when_host_low_power: bool,
    pause_when_client_low_power: bool,
    pause_when_on_battery: bool,
}

impl WireSettings {
    fn resolved(&self) -> Option<ResolvedBackgroundActivitySettings> {
        let profile = match self.profile.as_str() {
            "balanced" => BackgroundActivityProfile::Balanced,
            "performance" => BackgroundActivityProfile::Performance,
            "battery-saver" => BackgroundActivityProfile::BatterySaver,
            _ => return None,
        };
        Some(ResolvedBackgroundActivitySettings {
            pause_when_host_locked: self.pause_when_host_locked,
            pause_when_host_low_power: self.pause_when_host_low_power,
            pause_when_client_low_power: self.pause_when_client_low_power,
            pause_when_on_battery: self.pause_when_on_battery,
            ..get_background_activity_preset_settings(profile)
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Configuration {
    host_power: HostPowerSnapshot,
    settings: WireSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeClient {
    session_id: String,
    rpc_client_id: u64,
}

pub struct LivePolicy {
    policy: BackgroundPolicy,
    host_power: Arc<HostPowerMonitor>,
    settings: Arc<Mutex<Option<ResolvedBackgroundActivitySettings>>>,
    next_client_id: AtomicU64,
}

impl LivePolicy {
    /// Until Node has sent its state: the balanced profile on a host whose power is unknown.
    pub fn new() -> Arc<Self> {
        Self::with_clock(Arc::new(|| Timestamp::now().as_millisecond()))
    }

    fn with_clock(now_ms: super::Clock) -> Arc<Self> {
        // The monitor drops states older than its own, and what Node knows can be older than this
        // process: the desktop reports only changes.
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

    fn configure(&self, payload: Value) -> Option<Value> {
        let configuration: Configuration = serde_json::from_value(payload).ok()?;
        self.apply_settings(configuration.settings.resolved()?);
        self.report_host_power(configuration.host_power);
        Some(Value::Null)
    }

    pub fn apply_settings(&self, settings: ResolvedBackgroundActivitySettings) {
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = Some(settings);
    }

    pub fn report_host_power(&self, power: HostPowerSnapshot) {
        self.host_power.report(power);
    }

    fn report_for_node(&self, payload: &Value) -> Option<Value> {
        let client = NodeClient::deserialize(payload).ok()?;
        let input = ClientActivityReportInput::deserialize(payload.get("input")?).ok()?;
        self.policy
            .report_client_activity(&client.session_id, client.rpc_client_id, input);
        Some(Value::Null)
    }

    fn remove_client(&self, payload: &Value) -> Option<Value> {
        let client = NodeClient::deserialize(payload).ok()?;
        self.policy
            .remove_rpc_client(&client.session_id, client.rpc_client_id);
        Some(Value::Null)
    }

    /// Scope work when a scope is given, opportunistic work otherwise.
    async fn should_run(&self, payload: &Value) -> Option<Value> {
        let run = match payload.get("scope") {
            None => self.policy.should_run_opportunistic_work().await,
            Some(scope) => {
                let scope = BackgroundScope::deserialize(scope).ok()?;
                self.policy.should_run_scope_work(&scope).await
            }
        };
        Some(json!(run))
    }

    async fn answer(&self, tag: &str, payload: Value) -> Result<Value, Failure> {
        let answer = match tag {
            CONFIGURE => self.configure(payload),
            REPORT => self.report_for_node(&payload),
            REMOVE_CLIENT => self.remove_client(&payload),
            SHOULD_RUN => self.should_run(&payload).await,
            SNAPSHOT => serde_json::to_value(self.policy.snapshot().await).ok(),
            _ => None,
        };
        answer.ok_or_else(|| Failure::Die(json!(format!("Invalid payload for {tag}"))))
    }

    /// What Node calls.
    pub fn routes(self: &Arc<Self>, router: Router) -> Router {
        [CONFIGURE, REPORT, REMOVE_CLIENT, SNAPSHOT, SHOULD_RUN]
            .into_iter()
            .fold(router, |router, tag| {
                let live = self.clone();
                router.unary(tag, move |payload, _| {
                    let live = live.clone();
                    async move { live.answer(tag, payload).await }.boxed()
                })
            })
    }
}

pub struct ClientConnection {
    live: Arc<LivePolicy>,
    id: u64,
    reports_to_node: AtomicBool,
}

impl ClientConnection {
    /// `server.reportClientActivity`. Node reads what [`is_valid_report`] does not take, and from
    /// then on every report of this connection: Node keeps its lease under another id, so one here
    /// beside it would go on counting a client that has since been hidden.
    pub fn report(&self, payload: &Value) -> Result<Value, Failure> {
        if !is_valid_report(payload) {
            self.reports_to_node.store(true, Ordering::SeqCst);
            self.live.policy.remove_rpc_client(SESSION_ID, self.id);
        }
        if self.reports_to_node.load(Ordering::SeqCst) {
            return Err(hand_back_because(HandBack::Gate));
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
        let answer = live.answer(SHOULD_RUN, payload).await.unwrap();
        answer.as_bool().unwrap()
    }

    fn vcs() -> Value {
        json!({ "scope": { "type": "vcs-status", "cwd": "/repo" } })
    }

    #[tokio::test]
    async fn node_and_ortresd_ask_the_same_leases_until_the_connection_closes() {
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
    async fn holds_the_leases_of_the_clients_node_serves() {
        let live = LivePolicy::new();
        let here = live.connection();
        here.report(&report()).unwrap();
        let client = json!({ "sessionId": "session-1", "rpcClientId": 0 });
        let mut reported = client.clone();
        reported["input"] = report();
        reported["input"]["ttlMs"] = json!("Infinity");
        live.answer(REPORT, reported).await.unwrap();
        let snapshot = live.answer(SNAPSHOT, json!({})).await.unwrap();
        assert_eq!(snapshot["activeForegroundLeaseCount"], 2);

        live.answer(REMOVE_CLIENT, client).await.unwrap();
        let snapshot = live.answer(SNAPSHOT, json!({})).await.unwrap();
        assert_eq!(snapshot["activeForegroundLeaseCount"], 1);
        assert_eq!(snapshot["leases"][0]["sessionId"], SESSION_ID);
    }

    #[tokio::test]
    async fn follows_the_power_state_and_settings_node_sends() {
        let live = LivePolicy::new();
        let connection = live.connection();
        connection.report(&report()).unwrap();
        for (suspended, profile, runs) in [
            (false, "balanced", true),
            (true, "balanced", false),
            (false, "performance", true),
            (false, "battery-saver", false),
        ] {
            live.answer(CONFIGURE, configuration(suspended, profile))
                .await
                .unwrap();
            assert_eq!(asks(&live, json!({})).await, runs, "{suspended} {profile}");
            assert_eq!(asks(&live, vcs()).await, runs, "{suspended} {profile}");
        }
        // Only the performance profile runs scoped work for a hidden client.
        let mut hidden = report();
        hidden["visible"] = json!(false);
        connection.report(&hidden).unwrap();
        for (profile, runs) in [("balanced", false), ("performance", true)] {
            live.answer(CONFIGURE, configuration(false, profile))
                .await
                .unwrap();
            assert_eq!(asks(&live, vcs()).await, runs, "{profile}");
        }
        for broken in [json!({}), configuration(false, "other")] {
            assert!(live.answer(CONFIGURE, broken).await.is_err());
        }
        assert!(asks(&live, vcs()).await);
    }

    #[tokio::test]
    async fn a_client_whose_report_node_reads_has_no_second_lease() {
        let live = LivePolicy::new();
        let connection = live.connection();
        connection.report(&report()).unwrap();
        assert!(asks(&live, json!({})).await);

        let handed_back = Err(hand_back_because(HandBack::Gate));
        let mut unusual = report();
        unusual["observedAt"] = json!("2026-05-13");
        assert_eq!(connection.report(&unusual), handed_back);
        assert!(!asks(&live, json!({})).await);

        // Node's lease stands for the client until Node hears that it is hidden.
        let client = json!({ "sessionId": "session-1", "rpcClientId": 0, "input": report() });
        live.answer(REPORT, client.clone()).await.unwrap();
        let mut hidden = report();
        hidden["visible"] = json!(false);
        assert_eq!(connection.report(&hidden), handed_back);
        let mut told = client;
        told["input"] = hidden;
        live.answer(REPORT, told).await.unwrap();
        assert!(!asks(&live, json!({})).await);
        let snapshot = live.answer(SNAPSHOT, json!({})).await.unwrap();
        assert_eq!(snapshot["leases"].as_array().unwrap().len(), 1);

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
        live.answer(CONFIGURE, older).await.unwrap();
        assert!(!asks(&live, json!({})).await);
        let snapshot = live.answer(SNAPSHOT, json!({})).await.unwrap();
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
        let configure = |mut configuration: Value| {
            configuration["hostPower"]["updatedAt"] = json!("2999-01-01T00:00:00.000Z");
            configuration
        };
        live.answer(CONFIGURE, configure(node["start"].clone()))
            .await
            .unwrap();
        let steps = cases["steps"].as_array().unwrap();
        let answers = node["steps"].as_array().unwrap();
        assert_eq!(steps.len(), answers.len());
        for (step, expected) in steps.iter().zip(answers) {
            now.store(step["at"].as_i64().unwrap(), Ordering::SeqCst);
            if let Some(report) = step["report"].as_array() {
                let payload = json!({
                    "sessionId": "session-1",
                    "rpcClientId": report[0],
                    "input": overridden(&report[1])
                });
                live.answer(REPORT, payload).await.unwrap();
            }
            if step["remove"].is_u64() {
                let payload = json!({ "sessionId": "session-1", "rpcClientId": step["remove"] });
                live.answer(REMOVE_CLIENT, payload).await.unwrap();
            }
            if expected["configuration"].is_object() {
                live.answer(CONFIGURE, configure(expected["configuration"].clone()))
                    .await
                    .unwrap();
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
            let mut snapshot = live.answer(SNAPSHOT, json!({})).await.unwrap();
            snapshot["hostPower"]["updatedAt"] =
                expected["snapshot"]["hostPower"]["updatedAt"].clone();
            assert_eq!(snapshot, expected["snapshot"], "{step}");
        }
    }
}
