use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
use serde_json::json;

use core::prelude::v1::test;

use super::*;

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

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnAction) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_action: OnAction = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_action)
}

#[test]
fn recorded_fixture_covers_every_access_list() {
    let model = AccessModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert_eq!(model.sessions.len(), 2);
    assert_eq!(model.pairing_links.len(), 1);
    assert_eq!(model.guest_links.len(), 1);
    assert_eq!(model.connect_requests.len(), 1);
    assert_eq!(model.connect_devices.len(), 1);
    assert_eq!(model.pairing_links[0].code, "ABCD-EFGH");
    assert!(model.sessions[0].current);
}

#[test]
fn revoking_a_session_or_link_sends_one_action_and_updates_the_list() {
    let mut model = AccessModel::recorded();
    let (sent, on_action) = sink();
    model.mutate(
        json!({ "type": "revokeClientSession", "id": "session-2" }),
        &on_action,
    );
    assert!(
        model
            .sessions
            .iter()
            .all(|session| session.id != "session-2")
    );
    assert_eq!(
        sent.lock().unwrap()[0],
        json!({ "type": "revokeClientSession", "id": "session-2" })
    );
    model.mutate(
        json!({ "type": "revokePairingLink", "id": "link-1" }),
        &on_action,
    );
    assert!(model.pairing_links.is_empty());
    model.mutate(
        json!({ "type": "revokeGuestLink", "id": "guest-1" }),
        &on_action,
    );
    assert!(model.guest_links.is_empty());
    assert_eq!(sent.lock().unwrap().len(), 3);
}

#[test]
fn connect_devices_approve_deny_and_revoke_update_the_lists() {
    let mut model = AccessModel::recorded();
    let (sent, on_action) = sink();
    model.mutate(
        json!({ "type": "approveConnectDevice", "id": "req-1" }),
        &on_action,
    );
    assert!(model.connect_requests.is_empty());
    assert_eq!(model.connect_devices.len(), 2);
    let mut model = AccessModel::recorded();
    model.mutate(
        json!({ "type": "denyConnectDevice", "id": "req-1" }),
        &on_action,
    );
    assert!(model.connect_requests.is_empty());
    model.mutate(
        json!({ "type": "revokeConnectDevice", "id": "dev-1" }),
        &on_action,
    );
    assert!(model.connect_devices.is_empty());
    assert_eq!(sent.lock().unwrap().len(), 3);
}

#[test]
fn creating_a_link_honours_read_only_and_label_and_revokes_others() {
    let mut model = AccessModel::recorded();
    let (sent, on_action) = sink();
    model.draft_label = "Living room iPad".to_owned();
    model.draft_read_only = true;
    model.mutate(
        json!({ "type": "createPairingLink", "label": "Living room iPad", "readOnly": true }),
        &on_action,
    );
    let created = model.pairing_links.last().unwrap();
    assert_eq!(created.label, "Living room iPad");
    assert_eq!(created.scopes, vec!["orchestration:read".to_owned()]);
    assert!(sent.lock().unwrap()[0]["type"] == "createPairingLink");
    model.mutate(json!({ "type": "revokeOtherClients" }), &on_action);
    assert_eq!(model.sessions.len(), 1);
    assert!(model.sessions[0].current);
}

#[test]
fn each_loading_empty_failed_permission_and_disconnected_state_is_represented() {
    for (fixture, expected) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canManageAccess": false }), LoadState::NoPermission),
    ] {
        let model = AccessModel::from_fixture(&fixture);
        assert_eq!(model.state, expected);
        assert!(!model.can_mutate());
    }
    let empty = AccessModel::from_fixture(&json!({}));
    assert!(empty.sessions.is_empty());
    assert!(empty.pairing_links.is_empty());
    assert!(empty.guest_links.is_empty());
    assert!(empty.connect_requests.is_empty());
    assert!(empty.connect_devices.is_empty());
}

#[test]
fn read_only_model_never_dispatches_an_action() {
    let mut model = AccessModel::from_fixture(&json!({
        "canWrite": false,
        "sessions": [{ "id": "s2", "label": "Tablet", "connected": true, "scopes": [] }]
    }));
    let (sent, on_action) = sink();
    model.mutate(
        json!({ "type": "revokeClientSession", "id": "s2" }),
        &on_action,
    );
    assert!(sent.lock().unwrap().is_empty());
    assert_eq!(model.sessions.len(), 1);
}

#[test]
fn source_copy_exists_in_the_web_access_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/AuthorizedClientsSettings.tsx",
        "apps/web/src/components/settings/ConnectDeviceApprovalSettings.tsx",
        "apps/web/src/components/settings/ConnectionsSettings.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::CONNECT_DEVICES,
        copy::CREATE_PAIRING_LINK,
        copy::CREATE_LINK,
        copy::CREATE_LINK_DESCRIPTION,
        copy::CLIENT_LABEL,
        copy::CLIENT_LABEL_PLACEHOLDER,
        copy::PERMISSIONS,
        copy::PERMISSIONS_DESCRIPTION,
        copy::READ_ONLY,
        copy::STANDARD,
        copy::SELECT_PERMISSION,
        copy::SHARE,
        copy::COPY_CODE,
        copy::COPY_LINK,
        copy::COPY_CODE_ONLY,
        copy::SHOW_LINK,
        copy::SHOW_CODE,
        copy::DONE,
        copy::CANCEL,
        copy::APPROVE,
        copy::DENY,
        copy::REVOKE,
        copy::REVOKE_OTHERS,
        copy::REVOKING,
        copy::SAVING,
        copy::CREATING,
        copy::PAIRING_CODE,
        copy::PAIRING_LINK,
        copy::HOSTED_APP_PAIRING_LINK,
        copy::PAIRING_LINK_SCOPES,
        copy::CLIENT_SCOPES,
        copy::GRANTED_SCOPES,
        copy::THIS_DEVICE,
        copy::USE_IN_ANOTHER_APP,
        copy::REACH_THIS_MACHINE,
        copy::REACHABLE_AT,
        copy::DEFAULT,
        copy::NO_LINKS,
        copy::NO_CONNECT_DEVICES,
        copy::NOT_CONNECTED,
        copy::CONNECTED,
        copy::TRUSTED_SINCE,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_all_access_lists_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let model = AccessModel::recorded();
        let screen_theme = theme.clone();
        let opening = cx.update(|cx| open_screen(cx, screen_theme, model, Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the access window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the access screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
