#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `driver.test.ts`.

use std::time::Duration;

use futures::StreamExt;
use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;

use super::super::host_test_support::{NativeHost, recording_hosts};
use super::super::server_adapter::tools_with_native_rows::MuseProviderHost;
use super::*;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::server_driver_snapshot_test_support::{
    Launches, create_input, recorded, recording_spawner, snapshot_services,
};
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2SessionRuntime,
};
use crate::server_mcp_provider_sessions;

const HANG: Duration = Duration::from_secs(20);

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

pub(crate) fn driver_env(home: &str, create_host: CreateMuseHostFn) -> (MuseDriverEnv, Launches) {
    let (spawn, launches) = recording_spawner(|_| ("muse 1.0.3-R2198.1".to_owned(), 0));
    let mut snapshot = snapshot_services(spawn);
    snapshot.get_settings = Arc::new(|| Ok(json!({ "enableProviderUpdateChecks": false })));
    let provider_host = MuseProviderHost {
        cwd: home.to_owned(),
        base_dir: home.to_owned(),
        resolve_attachment_path: Arc::new(|_| None),
        resolve_extracted_text_path: None,
    };
    let env = MuseDriverEnv {
        adapter: MuseAdapterServices::new(
            provider_host,
            server_mcp_provider_sessions::make(),
            Arc::new(AgentScope),
        ),
        snapshot,
        create_host,
        native_event_logger: None,
        continuation_requests: Arc::new(|_| std::future::ready(()).boxed()),
        host_environment: HashMap::from([
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("META_API_KEY".to_owned(), "inherited".to_owned()),
        ]),
        home: home.to_owned(),
    };
    (env, launches)
}

fn meta_catalog() -> Value {
    json!({
        "providerId": "meta",
        "models": [{
            "modelId": "muse-wonder-1.0",
            "displayLabel": "Muse",
            "providerId": "meta",
            "isDefault": true,
        }],
    })
}

struct Session {
    host: Arc<NativeHost>,
    events: ProviderAdapterV2EventStream,
    _runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
}

impl Session {
    /// The following context event acknowledges that this host has processed the report.
    async fn publish(&mut self, observed_at_ms: i64, used_percent: i64, tier: &str) {
        self.host.emit(
            "usage/changed",
            json!({
                "window": {
                    "usedPercent": used_percent,
                    "windowDurationMins": 300,
                    "resetsAtMs": 1_791_465_557_000_i64,
                },
                "weekly": { "usedPercent": 50, "resetsAtMs": 1_791_763_200_000_i64 },
                "observedAtMs": observed_at_ms,
                "tier": tier,
            }),
        );
        self.host.emit(
            "session/contextUsage",
            json!({ "sessionId": "command", "usedTokens": observed_at_ms }),
        );
        loop {
            let event = within("the context event", self.events.next())
                .await
                .unwrap();
            let event = serde_json::to_value(event.unwrap()).unwrap();
            if event["type"] == "provider_thread.updated"
                && event["providerThread"]["contextUsage"]["usedTokens"] == observed_at_ms
            {
                return;
            }
        }
    }
}

// driver.test.ts:109 "keeps the newest complete account report across late reports and refresh
// without probing for usage"
#[tokio::test]
async fn keeps_the_newest_account_report_across_late_reports_and_refresh() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let (create_host, hosts) = recording_hosts(meta_catalog());
    let (env, launches) = driver_env(home, create_host);
    let (instance, snapshot) =
        create_muse_provider_instance(create_input("muse-test", MuseSettings::default()), env)
            .await
            .unwrap();
    let first = json!(snapshot.refresh().await);
    assert_eq!(first["status"], "ready");
    assert_eq!(first.get("usageLimits"), None);

    let adapter = &instance.orchestration_adapter;
    let selection = json!({ "instanceId": "muse-test", "model": "muse-wonder-1.0", "options": [] });
    let policy = json!({ "runtimeMode": "full-access", "interactionMode": "default", "cwd": null });
    let mut sessions = Vec::new();
    for id in ["one", "two"] {
        let opened = adapter.open_session(ProviderAdapterV2OpenSessionInput {
            thread_id: id.to_owned(),
            provider_session_id: id.to_owned(),
            model_selection: serde_json::from_value(selection.clone()).unwrap(),
            runtime_policy: serde_json::from_value(policy.clone()).unwrap(),
            prompt_suggestions: None,
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
        });
        let runtime = within("the session", opened).await.unwrap();
        let events = runtime.events();
        let ensure = runtime.ensure_thread(
            serde_json::from_value(json!({
                "threadId": id,
                "modelSelection": selection,
                "runtimePolicy": policy,
            }))
            .unwrap(),
        );
        within("the thread", ensure).await.unwrap();
        sessions.push(Session {
            host: Arc::clone(hosts.lock().unwrap().last().unwrap()),
            events,
            _runtime: runtime,
        });
    }

    sessions[1].publish(1_791_447_762_610, 70, "tier-2").await;
    let latest = json!(snapshot.get_snapshot().await);
    let limits = &latest["usageLimits"];
    assert_eq!(limits.get("unavailable"), None);
    let used: Vec<f64> = limits["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|window| window["usedPercent"].as_f64().unwrap())
        .collect();
    assert_eq!(used, [70.0, 50.0]);
    assert_eq!(latest["auth"]["label"], "tier-2");

    sessions[0].publish(1_791_447_761_610, 10, "tier-1").await;
    let current = json!(snapshot.get_snapshot().await);
    assert_eq!(current["usageLimits"], *limits);
    assert_eq!(current["auth"]["label"], "tier-2");

    let calls_before_usage_refresh = recorded(&launches).len();
    assert!(snapshot.refresh_usage().await.unwrap().is_ok());
    assert_eq!(recorded(&launches).len(), calls_before_usage_refresh);
    let refreshed = json!(snapshot.refresh().await);
    assert_eq!(refreshed["usageLimits"], *limits);
    assert_eq!(refreshed["auth"]["label"], "tier-2");
}

/// Sessions that the server starts itself report through the snapshot.
#[tokio::test]
async fn takes_a_report_through_the_snapshot_as_the_whole_account() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    let (create_host, _hosts) = recording_hosts(meta_catalog());
    let (env, _launches) = driver_env(home, create_host);
    let input = create_input("muse-test", MuseSettings::default());
    let (_instance, snapshot) = create_muse_provider_instance(input, env).await.unwrap();
    snapshot.refresh().await;
    let report = |checked_at: &str, used_percent: f64| ProviderUsageLimitsReport {
        windows: serde_json::from_value(json!([{
            "id": "session",
            "kind": "session",
            "label": "Session",
            "usedPercent": used_percent,
        }]))
        .unwrap(),
        checked_at: checked_at.to_owned(),
        auth_label: Some("tier-2".to_owned()),
        complete: None,
    };
    let newest = report("2026-10-08T10:00:01.000Z", 70.0);
    snapshot.apply_usage_limits(newest).await;
    let late = report("2026-10-08T10:00:00.000Z", 10.0);
    snapshot.apply_usage_limits(late).await;
    for current in [snapshot.get_snapshot().await, snapshot.refresh().await] {
        let current = json!(current);
        let limits = &current["usageLimits"];
        assert_eq!(limits.get("unavailable"), None);
        assert_eq!(limits["windows"][0]["usedPercent"].as_f64(), Some(70.0));
        assert_eq!(current["auth"]["label"], "tier-2");
    }
}

#[tokio::test]
async fn runs_muse_without_the_inherited_api_key() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path().to_str().unwrap();
    for (environment, api_key) in [
        (Vec::new(), None),
        (
            vec![json!({ "name": "META_API_KEY", "value": "own", "sensitive": true })],
            Some("own"),
        ),
    ] {
        let (env, launches) = driver_env(home, recording_hosts(meta_catalog()).0);
        let input = ProviderDriverCreateInput {
            environment,
            ..create_input("muse", MuseSettings::default())
        };
        let (_, snapshot) = create_muse_provider_instance(input, env).await.unwrap();
        snapshot.refresh().await;
        let launch = recorded(&launches).remove(0);
        assert_eq!(launch.env.get("META_API_KEY").map(String::as_str), api_key);
        assert_eq!(launch.env["MUSE_NO_AUTO_UPDATE"], "1");
        assert_eq!(launch.cwd.as_deref(), Some(home));
    }
}

#[tokio::test]
async fn names_the_driver_and_keeps_a_disabled_instance_idle() {
    let home = tempfile::tempdir().unwrap();
    let (create_host, hosts) = recording_hosts(meta_catalog());
    let (env, launches) = driver_env(home.path().to_str().unwrap(), create_host);
    let driver = muse_driver(env);
    assert_eq!(driver.metadata.display_name, "Muse Code");
    let input = ProviderDriverCreateInput {
        enabled: false,
        ..create_input("muse", MuseSettings::default())
    };
    let instance = (driver.create)(input).await.unwrap();
    assert_eq!(instance.snapshot["status"], "disabled");
    assert!(recorded(&launches).is_empty());
    assert!(hosts.lock().unwrap().is_empty());
}
