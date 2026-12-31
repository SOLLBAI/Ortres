use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use core::prelude::v1::test;

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::live::Live;
use gpui_kit::{VisualTestContext, px, size};
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_mutation)
}

fn ssh(id: &str, label: &str, target: &str, port: u16) -> SshHost {
    SshHost {
        id: id.to_owned(),
        label: label.to_owned(),
        target: target.to_owned(),
        port,
        identity_file: String::new(),
    }
}

#[test]
fn recorded_fixture_lists_device_sources_and_hosts() {
    let model = DevicesModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert_eq!(model.environments.len(), 1);
    assert_eq!(model.environments[0].hosts.len(), 1);
    assert_eq!(model.environments[0].platforms.len(), 2);
    assert_eq!(model.eas_hosts.len(), 1);
    assert_eq!(model.simlock_hosts.len(), 1);
    assert_eq!(
        model.environments[0].platforms[1].reason.as_deref(),
        Some("Not set up on this machine.")
    );
}

#[test]
fn devices_and_agent_access_are_off_until_turned_on() {
    let model = DevicesModel::from_fixture(&json!({}));
    assert!(!model.device_support && !model.agent_access);
}

#[test]
fn grouping_combines_only_identical_hosts_and_rejects_ambiguity() {
    let envs = vec![
        HostEnvironment {
            id: "a".to_owned(),
            label: "A".to_owned(),
            hosts: vec![ssh("h1", "Build", "box", 22)],
        },
        HostEnvironment {
            id: "b".to_owned(),
            label: "B".to_owned(),
            hosts: vec![ssh("h2", "Build", "box", 22)],
        },
    ];
    let groups = group_device_hosts(&envs).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].members.len(), 2);
    let ambiguous = vec![HostEnvironment {
        id: "a".to_owned(),
        label: "A".to_owned(),
        hosts: vec![ssh("h1", "One", "box", 22), ssh("h2", "Two", "box", 22)],
    }];
    assert!(group_device_hosts(&ambiguous).is_none());
    let different_labels = vec![
        envs[0].clone(),
        HostEnvironment {
            id: "b".to_owned(),
            label: "B".to_owned(),
            hosts: vec![ssh("h1", "Other", "box", 22)],
        },
    ];
    assert!(group_device_hosts(&different_labels).is_none());
}

#[test]
fn ssh_update_adds_replaces_and_removes_a_host() {
    let hosts = vec![ssh("h1", "Build", "box", 22)];
    assert_eq!(
        update_device_hosts(&hosts, ssh("h2", "Other", "other", 22), false, None).len(),
        2
    );
    let replaced = update_device_hosts(&hosts, ssh("h9", "Build 2", "box", 22), false, None);
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].id, "h1");
    assert_eq!(replaced[0].label, "Build 2");
    let removed = update_device_hosts(&hosts, ssh("h1", "Build", "box", 22), true, None);
    assert!(removed.is_empty());
}

#[test]
fn eas_update_keeps_or_replaces_the_token_and_removes() {
    let hosts = vec![EasHost {
        id: "e1".to_owned(),
        label: "Expo".to_owned(),
        access_token: "saved-secret".to_owned(),
        max_session_minutes: 30,
        idle_minutes: 10,
        max_concurrent_sessions: 2,
    }];
    let mut next = hosts[0].clone();
    next.label = "Expo 2".to_owned();
    next.access_token = "incoming".to_owned();
    let kept = update_eas_hosts(&hosts, next.clone(), false, true);
    assert_eq!(kept[0].label, "Expo 2");
    assert_eq!(kept[0].access_token, "saved-secret");
    let replaced = update_eas_hosts(&hosts, next.clone(), false, false);
    assert_eq!(replaced[0].access_token, "incoming");
    assert!(update_eas_hosts(&hosts, next, true, false).is_empty());
    assert!(eas_session_limits(&hosts[0]).contains("2 sessions"));
}

#[test]
fn simlock_update_problem_and_limits_match_the_web_rules() {
    let host = SimlockHost {
        id: "s1".to_owned(),
        label: "Simlock".to_owned(),
        gateway_url: "https://gateway.example.ts.net:4700".to_owned(),
        agent_token: String::new(),
        max_leases: 2,
        max_lease_minutes: 60,
    };
    assert_eq!(simlock_host_problem(&host), None);
    let mut labelled = host.clone();
    labelled.label = "  ".to_owned();
    assert_eq!(simlock_host_problem(&labelled), Some(copy::GIVE_LABEL));
    let mut bad_gateway = host.clone();
    bad_gateway.gateway_url = "not a url".to_owned();
    assert_eq!(
        simlock_host_problem(&bad_gateway),
        Some(copy::GATEWAY_ORIGIN)
    );
    let mut bad_limits = host.clone();
    bad_limits.max_leases = 0;
    assert_eq!(simlock_host_problem(&bad_limits), Some(copy::KEEP_LIMITS));
    assert!(simlock_lease_limits(&host).contains("2 devices"));
    assert_eq!(update_simlock_hosts(&[], host.clone(), false).len(), 1);
    assert!(
        update_simlock_hosts(
            &[host],
            SimlockHost {
                id: "s1".to_owned(),
                label: "Simlock".to_owned(),
                gateway_url: String::new(),
                agent_token: String::new(),
                max_leases: 2,
                max_lease_minutes: 60
            },
            true
        )
        .is_empty()
    );
}

#[test]
fn actions_update_model_and_read_once_states_block_mutation() {
    let mut model = DevicesModel::recorded();
    let (sent, on_mutation) = sink();
    assert!(model.device_support && !model.agent_access);
    model.mutate(
        json!({ "type": "configure", "input": { "enabled": false, "agentAccessEnabled": false } }),
        &on_mutation,
    );
    assert!(!model.device_support);
    model.mutate(
        json!({ "type": "removeSshHost", "id": "ssh-1" }),
        &on_mutation,
    );
    assert!(model.environments[0].hosts.is_empty());
    model.mutate(
        json!({ "type": "updateEasHost", "remove": true, "host": { "id": "eas-1", "label": "Expo Simulators" } }),
        &on_mutation,
    );
    assert!(model.eas_hosts.is_empty());
    assert_eq!(sent.lock().unwrap().len(), 3);
    for (fixture, state) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canManageAccess": false }), LoadState::NoPermission),
    ] {
        let mut model = DevicesModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(
            json!({ "type": "configure", "input": { "enabled": true } }),
            &on_mutation,
        );
        assert!(sent.lock().unwrap().is_empty());
    }
}

#[test]
fn source_copy_exists_in_the_web_device_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/DeviceSourcesSettings.tsx",
        "apps/web/src/components/settings/DeviceHostEditor.tsx",
        "apps/web/src/components/settings/EasDeviceHostEditor.tsx",
        "apps/web/src/components/settings/SimlockDeviceHostEditor.tsx",
        "apps/web/src/components/settings/deviceHostsSettings.logic.ts",
        "apps/web/src/components/settings/useHostConnectionChecks.ts",
        "apps/web/src/components/settings/easDeviceHostsSettings.logic.ts",
        "apps/web/src/components/settings/simlockDeviceHostsSettings.logic.ts",
        "apps/web/src/components/settings/IntegrationsSettings.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::DEVICES,
        copy::DEVICE_SOURCES,
        copy::LOCAL_SIMULATORS,
        copy::REMOVE,
        copy::LOADING,
        copy::USE_DEVICES,
        copy::USE_DEVICES_DESCRIPTION,
        copy::AGENTS_USE_DEVICES,
        copy::AGENTS_DESCRIPTION,
        copy::AGENT_DEVICE_ACCESS,
        copy::ONE_MACHINE,
        copy::EACH_MACHINE,
        copy::FAILED,
        copy::NOT_AVAILABLE,
        copy::DEVICE_HUB,
        copy::GIVE_LABEL,
        copy::GATEWAY_ORIGIN,
        copy::KEEP_LIMITS,
        copy::ADD_SOURCE,
        copy::ADD_DEVICE_HOST,
        copy::EDIT_DEVICE_HOST,
        copy::SSH_TARGET,
        copy::TARGET_PLACEHOLDER,
        copy::SSH_OPTIONS,
        copy::IDENTITY_FILE,
        copy::IDENTITY_PLACEHOLDER,
        copy::RESOLVED_SEPARATELY,
        copy::SAME_MACHINE_SKIPPED,
        copy::CHECK_BEFORE_SAVING,
        copy::CHECKING_ENVIRONMENTS,
        copy::CHECKS_PASSED,
        copy::TEST_CONNECTION,
        copy::TESTING_CONNECTION,
        copy::ALREADY_LOCAL,
        copy::SAVE_HOST,
        copy::HOST_NOT_SAVED,
        copy::HOST_NOT_SAVED_EVERYWHERE,
        copy::SEVERAL_HOSTS_MATCH,
        copy::CANNOT_TEST,
        copy::HOST_PASSED_DETAIL,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_devices_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let model = DevicesModel::recorded();
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let opening = cx.update(|cx| open_screen(cx, theme, model, Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the devices window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the devices screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[core::prelude::v1::test]
fn removing_a_host_keeps_the_other_entries_as_sent() {
    let settings = serde_json::json!({ "easDeviceHosts": [
        { "id": "a", "accessToken": { "valueRedacted": true } },
        { "id": "b" }
    ] });
    assert_eq!(
        view::without_host(&settings, "easDeviceHosts", &serde_json::json!("b")),
        serde_json::json!({ "easDeviceHosts": [
            { "id": "a", "accessToken": { "valueRedacted": true } }
        ] })
    );
}

/// A server with one saved SSH host that remembers what was asked of it.
struct Recorded {
    config: Arc<Value>,
    calls: Mutex<Vec<(String, Value)>>,
}

type Reply<T> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, RpcError>> + Send>>;

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({ "kind": "ssh", "platforms": [] })) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn click(id: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click(SharedString::from(id.to_owned()), cx);
    });
    cx.run_until_parked();
}

fn type_into(
    screen: &gpui_kit::Entity<DevicesScreen>,
    field: &str,
    words: &str,
    cx: &mut VisualTestContext,
) {
    screen.update_in(cx, |screen, window, cx| {
        screen.type_in_editor(field, words, window, cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_device_host_is_added_tested_and_edited(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        config: Arc::new(json!({
            "environment": { "environmentId": "env-1", "label": "Studio" },
            "settings": { "deviceHosts": [
                { "kind": "ssh", "id": "a", "label": "Old", "target": "old.example.invalid" }
            ] },
        })),
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let (screen, cx) = cx.add_window_view(|_, cx| DevicesScreen::connected(cx));
    cx.simulate_resize(size(px(900.), px(1000.)));
    cx.run_until_parked();
    let last = |server: &Recorded| server.calls.lock().unwrap().last().cloned().unwrap();

    click("devices-add-source", cx);
    type_into(&screen, "name", "Build box", cx);
    type_into(&screen, "target", "me@build.example.invalid", cx);
    type_into(&screen, "port", "2222", cx);
    click("device-host-test", cx);
    let (method, host) = last(&server);
    assert_eq!(method, "device.testHost");
    assert_eq!(host["target"], "me@build.example.invalid");
    assert_eq!(host["port"], 2222);
    click("device-host-save", cx);
    let (method, sent) = last(&server);
    assert_eq!(method, "server.updateSettings");
    let hosts = sent["patch"]["deviceHosts"].as_array().unwrap().clone();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[0]["id"], "a");
    assert_eq!(hosts[1]["label"], "Build box");
    assert_eq!(hosts[1].get("identityFile"), None);

    click("devices-ssh-a-edit", cx);
    type_into(&screen, "name", " box", cx);
    click("device-host-save", cx);
    let hosts = last(&server).1["patch"]["deviceHosts"].clone();
    assert_eq!(hosts.as_array().unwrap().len(), 1);
    assert_eq!(hosts[0]["id"], "a");
    assert!(hosts[0]["label"].as_str().unwrap().contains("box"));
    assert_eq!(hosts[0].get("port"), None);

    click("devices-ssh-a-test", cx);
    assert_eq!(last(&server).0, "device.testHost");
}

#[test]
fn a_host_draft_follows_the_contract() {
    use super::editor::{draft_host, with_host};
    for (target, port) in [
        ("", ""),
        ("-oProxy", ""),
        ("a b", ""),
        ("h", "0"),
        ("h", "70000"),
    ] {
        assert_eq!(
            draft_host("a", "", target, "", port),
            None,
            "{target} {port}"
        );
    }
    assert_eq!(
        draft_host("a", " ", " h ", " ", "").unwrap(),
        json!({ "kind": "ssh", "id": "a", "label": "h", "target": "h" })
    );
    let twins = [
        json!({ "id": "x", "target": "h" }),
        json!({ "id": "y", "target": "h" }),
    ];
    let added = draft_host("z", "n", "h", "", "").unwrap();
    assert_eq!(
        with_host(&twins, added, None),
        Err(copy::SEVERAL_HOSTS_MATCH)
    );
}
