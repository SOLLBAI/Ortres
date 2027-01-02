use core::prelude::v1::test;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use super::view::{port_of, remote_denial};
use super::*;
use crate::app::local_server::Exposure;

fn recorded() -> Access {
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut access = Access::default();
    for event in recorded["events"].as_array().unwrap() {
        access.apply(event);
    }
    access
}

#[test]
fn the_stream_keeps_the_lists() {
    let mut access = recorded();
    assert_eq!(access.pairing_links(0).count(), 1);
    assert_eq!(access.requests().count(), 1);
    assert!(!access.revokes_devices());
    access.apply(&json!({
        "type": "clientUpserted",
        "payload": { "sessionId": "session-2", "subject": "cloud-connect", "current": false }
    }));
    assert_eq!(access.sessions.len(), 2);
    assert!(access.revokes_devices());
    access.apply(&json!({ "type": "clientRemoved", "payload": { "sessionId": "session-2" } }));
    access.apply(&json!({ "type": "pairingLinkRemoved", "payload": { "id": "link-1" } }));
    assert_eq!(access.sessions.len(), 1);
    assert_eq!(access.pairing_links(0).count(), 0);
}

#[test]
fn times_names_and_addresses() {
    let now = from_local("2026-01-01T00:00:00Z").unwrap();
    assert_eq!(expires_in("2026-01-01T00:05:00Z", now), "Expires in 5m");
    assert_eq!(expires_in("2026-01-02T01:00:00Z", now), "Expires in 1d 1h");
    assert_eq!(expires_in("2025-01-01T00:00:00Z", now), "Expired");
    assert_eq!(summary(1, 2), "1 client · 2 pairing links");
    assert_eq!(client_name(&json!({ "os": "Linux" })), "Linux");
    assert_eq!(
        pairing_url("ws://10.0.0.2:3773/", "CODE"),
        "http://10.0.0.2:3773/pair#token=CODE"
    );
    assert!(is_loopback("http://localhost:3773"));
    assert!(!is_loopback("https://machine.example"));
}

#[gpui_kit::test]
fn the_recorded_page_draws_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [crate::theme::Theme::light(), crate::theme::Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let (_, window) = cx.add_window_view(|_, cx| AccessScreen::recorded(cx));
        window.run_until_parked();
        window.update(|window, cx| window.render_frame(cx));
    }
}

fn saved(cx: &App) -> Exposure {
    Exposure::saved(crate::live::Live::get(cx).unwrap().preferences().values())
}

#[gpui_kit::test]
fn only_a_confirmed_question_changes_who_is_let_in(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(crate::live::Live::offline());
        let theme = crate::theme::Theme::light();
        crate::theme::apply_to_gpui_kit(&theme, cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| AccessScreen::new(cx));
    window.update(|window, cx| {
        screen.update(cx, |screen, cx| screen.choose_network(true, cx));
        assert!(saved(cx).network);

        screen.update(cx, |screen, cx| screen.ask_serve_port(443, window, cx));
        screen.update(cx, |screen, cx| screen.dismiss(cx));
        assert!(!saved(cx).serve);

        screen.update(cx, |screen, cx| {
            screen.ask_serve_port(8443, window, cx);
            screen.set_up_serve(cx);
        });
        let up = saved(cx);
        assert!(up.network && up.serve);
        assert_eq!(up.serve_port, 8443);

        screen.update(cx, |screen, cx| screen.disable_serve(cx));
        let off = saved(cx);
        assert!(off.network && !off.serve);
        assert_eq!(off.serve_port, 8443);
    });
}

#[test]
fn a_port_and_a_policy_are_read_strictly() {
    assert_eq!(port_of(" 8443 "), Some(8443));
    for bad in ["", "0", "-1", "+5", "65536", "443a"] {
        assert_eq!(port_of(bad), None, "{bad}");
    }
    let policy = |clients: Value| json!({ "managedPolicy": { "organization": "Acme", "limits": { "clients": clients } } });
    assert_eq!(remote_denial(&json!({})), None);
    assert_eq!(remote_denial(&policy(json!(["desktop", "remote"]))), None);
    assert_eq!(
        remote_denial(&policy(json!(["desktop"]))).unwrap(),
        "Acme's policy does not allow connecting from other devices."
    );
}
