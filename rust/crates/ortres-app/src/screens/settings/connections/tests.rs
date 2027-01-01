use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{RpcError, RpcStream};

use super::*;
use crate::data::{Data, EnvironmentTransport};

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap()
}

fn at(date: &str) -> i64 {
    ortres_shared::date_parse::date_parse(date).unwrap()
}

#[test]
fn a_pairing_link_fills_both_fields() {
    let link = |text: &str| {
        let fields = read_pairing_link(text)?;
        Some((fields.host, fields.code))
    };
    let pair = |host: &str, code: &str| Some((host.to_owned(), code.to_owned()));
    assert_eq!(
        link("http://100.64.0.7:3773/pair#token=ABCD"),
        pair("http://100.64.0.7:3773", "ABCD")
    );
    assert_eq!(
        link("https://app.example.com/pair?host=http%3A%2F%2F100.64.0.7%3A3773#token=ABCD"),
        pair("http://100.64.0.7:3773", "ABCD")
    );
    assert_eq!(link("backend.example.com"), None);
    assert_eq!(link(""), None);
}

#[test]
fn says_which_field_is_missing_before_anything_is_sent() {
    let error = |host: &str, code: &str| pairing_fields(host, code).err();
    assert_eq!(error("  ", "ABCD"), Some(copy::ENTER_HOST));
    assert_eq!(error("backend.example.com", " "), Some(copy::ENTER_CODE));
    assert_eq!(error("backend.example.com", "ABCD"), None);
    assert_eq!(
        address("backend.example.com"),
        "https://backend.example.com"
    );
    assert_eq!(address("http://10.0.0.7:1"), "http://10.0.0.7:1");
}

#[test]
fn a_link_that_pins_a_key_is_refused_outside_this_machine() {
    let fields = |host: &str| PairingFields {
        host: host.to_owned(),
        code: "ABCD".to_owned(),
        label: String::new(),
        is_pinned: true,
    };
    assert!(!can_pair(&fields("http://100.64.0.7:3773")));
    assert!(!can_pair(&fields("backend.example.com")));
    assert!(can_pair(&fields("http://127.0.0.1:3773")));
}

#[test]
fn a_link_warns_before_it_expires() {
    let links: Vec<Link> = serde_json::from_value(recorded()["links"].clone()).unwrap();
    let now = at("2026-09-03T12:00:00.000Z");
    assert_eq!(links[0].health(now), (Health::Good, "Reachable".to_owned()));
    assert_eq!(
        links[1].health(now),
        (
            Health::Expiring,
            "Expires in 2 days. Link it again to renew.".to_owned()
        )
    );
    assert_eq!(links[2].health(now).0, Health::Silent);
    let late = at("2026-12-01T00:00:00.000Z");
    assert_eq!(
        links[0].health(late),
        (Health::Bad, copy::EXPIRED.to_owned())
    );
}

#[test]
fn another_machine_is_never_sent_to_a_loopback_address() {
    let config = &recorded()["configs"][1];
    assert_eq!(
        link_urls(Some(config), Some("http://100.64.0.7:3773")),
        ["http://100.64.0.7:3773", "http://10.0.0.7:3773"]
    );
    assert!(link_urls(None, Some("http://localhost:3773")).is_empty());
    assert_eq!(
        rules::link_destination("https://known.example@other.example/path"),
        "https://other.example"
    );
}

#[test]
fn the_chosen_icon_wins_over_the_detected_one() {
    let configs = &recorded()["configs"];
    assert_eq!(machine_kind(Some(&configs[0])), "desktop");
    assert_eq!(machine_kind(Some(&configs[1])), "cloud");
    assert_eq!(machine_kind(None), "server");
}

#[test]
fn a_failure_names_the_part_that_failed_and_what_to_try() {
    let state = |phase, last_failure| SupervisorConnectionState {
        desired: true,
        network: NetworkStatus::Unknown,
        phase,
        stage: None,
        attempt: 2,
        generation: 0,
        last_failure,
        retry_at: None,
        refused_route_ids: Vec::new(),
    };
    let refused = ConnectionAttemptError::Transient {
        reason: ConnectionTransientReason::Network,
        detail: "Connection refused".to_owned(),
    };
    let waiting = state(SupervisorConnectionPhase::Backoff, Some(refused.clone()));
    let found = diagnose("Lab", &waiting, Some("1.2.3")).unwrap();
    assert_eq!(found.headline, "Ortres on Lab did not answer");
    assert_eq!(
        found.hops.map(|(_, hop)| hop),
        [Hop::Unchecked, Hop::Failed]
    );
    let text = diagnose("Lab", &waiting, None).unwrap().text("Lab");
    assert!(text.starts_with("Ortres connection to Lab: Ortres on Lab did not answer\n"));
    assert!(text.contains("Cause: network\nAttempts: 2\nRoute: Direct\n"));
    assert!(text.ends_with("Error: Connection refused"));

    let offline = state(SupervisorConnectionPhase::Offline, Some(refused));
    let found = diagnose("Lab", &offline, None).unwrap();
    assert_eq!(found.headline, copy::DEVICE_OFFLINE);

    let blocked = |reason| {
        let detail = "No.".to_owned();
        let failure = ConnectionAttemptError::Blocked { reason, detail };
        state(SupervisorConnectionPhase::Blocked, Some(failure))
    };
    use ortres_client::supervisor::reducer::ConnectionBlockedReason as Reason;
    let found = diagnose("Lab", &blocked(Reason::Authentication), None).unwrap();
    assert_eq!(found.steps, [copy::pair_again("Lab")]);
    assert!(is_unsupported(&blocked(Reason::Unsupported)));
    assert!(diagnose("Lab", &blocked(Reason::Unsupported), None).is_none());
    let first = state(SupervisorConnectionPhase::Connecting, None);
    assert!(diagnose("Lab", &first, None).is_none());
}

#[test]
fn the_row_counts_down_and_says_how_the_route_is_protected() {
    assert_eq!(retrying(5_001, 0), "retrying in 6s");
    assert_eq!(retrying(5_000, 5_000), "retrying");
    let kinds = [
        "http://127.0.0.1:3773",
        "http://100.64.0.7:3773",
        "https://backend.example.com",
        "http://192.168.1.20:3773",
    ];
    assert_eq!(
        kinds.map(security),
        [
            Some("Local"),
            Some("E2EE (Tailscale / SSH)"),
            Some("TLS only"),
            Some("Unencrypted")
        ]
    );
}

#[test]
fn weights_read_as_the_four_preferences() {
    let weights = json!({ "a": 100, "b": 10, "c": 0, "d": 50 });
    let words = ["a", "b", "c", "d", "e"].map(|id| load_preference(&weights, id));
    assert_eq!(words, ["100", "25", "0", "50", "50"]);
}

#[test]
fn a_rejected_session_grants_nothing() {
    assert!(matches!(
        session_scopes(&json!({ "authenticated": false })),
        Scopes::Rejected
    ));
    let Scopes::Granted(scopes) = session_scopes(&recorded()["session"]) else {
        panic!("the recorded session is authenticated");
    };
    assert_eq!(scopes.len(), 7);
}

struct Recorded {
    config: Arc<Value>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let answer = match method.as_str() {
            "peerLinks.list" => json!({ "links": recorded()["links"] }),
            "peerLinks.unlink" => json!({ "removed": true, "endedThere": false }),
            _ => json!({}),
        };
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async move { Ok(answer) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn links_are_listed_once_and_forgotten_after_a_question(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        config: Arc::new(recorded()["configs"][0].clone()),
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        cx.set_global(Live::with_data(Arc::new(data)));
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| ConnectionsScreen::new(cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        assert!(matches!(
            screen.links.get(LOCAL_ENVIRONMENT),
            Some(Links::Loaded(links)) if links.len() == 3
        ));
        screen.question = Some(Question::Forget {
            key: LOCAL_ENVIRONMENT.to_owned(),
            environment_id: "environment-lab".to_owned(),
            label: "Lab".to_owned(),
        });
        cx.notify();
    });
    window.run_until_parked();
    assert_eq!(server.calls.lock().unwrap().len(), 1);
    screen.update(window, |screen, cx| screen.answer(cx));
    window.run_until_parked();
    let calls = server.calls.lock().unwrap();
    assert_eq!(
        calls[1],
        (
            "peerLinks.unlink".to_owned(),
            json!({ "environmentId": "environment-lab" })
        )
    );
    assert_eq!(calls[2].0, "peerLinks.list");
    screen.update(window, |screen, _| {
        assert_eq!(screen.notice.as_ref().unwrap().title, "Lab did not answer");
    });
}

#[gpui_kit::test]
fn both_dialogs_draw(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| ConnectionsScreen::recorded(cx));
    window.run_until_parked();
    screen.update_in(window, |screen, window, cx| {
        screen.show_add(None, None, window, cx)
    });
    window.run_until_parked();
    screen.update_in(window, |screen, window, cx| {
        screen.adding = None;
        let source = screen.places(cx).remove(0);
        screen.show_link(&source, None, window, cx);
    });
    window.run_until_parked();
}

#[test]
fn a_computer_over_ssh_shows_its_host_and_why_it_is_not_reached() {
    let over = |is_enabled: bool, problem: &str| {
        let mut place = Place {
            key: "box".to_owned(),
            environment_id: "box".to_owned(),
            label: "Box".to_owned(),
            address: Some("http://127.0.0.1:4100".to_owned()),
            routes: vec!["http://127.0.0.1:4100".to_owned()],
            active: None,
            refused: Vec::new(),
            is_saved: true,
            status: None,
            state: None,
            config: None,
            permission: PermissionStatus::Unknown,
        };
        over_ssh(&mut place, "dev@box.example.test", is_enabled, problem);
        place
    };
    let waiting = over(true, "");
    assert_eq!(waiting.routes, ["ssh://dev@box.example.test"]);
    assert_eq!(waiting.address, None);
    assert!(matches!(phase(&waiting), Phase::Connecting));
    let (said, is_fault) = status(over(true, "Permission denied").status.as_ref());
    assert!(is_fault && said.contains("Permission denied"));
    assert_eq!(over(false, "").status, None);
    assert_eq!(diagnosis::route_label("ssh://dev@box.example.test"), "SSH");
}
