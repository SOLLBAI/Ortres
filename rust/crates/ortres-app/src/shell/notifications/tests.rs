use core::prelude::v1::test;

use super::*;

#[derive(Default)]
struct Calls {
    log: Vec<Callback>,
}

impl Callbacks for Calls {
    fn dispatch(&mut self, callback: Callback) {
        self.log.push(callback);
    }
}

fn thread(id: &str) -> Thread {
    Thread {
        id: id.into(),
        title: format!("Thread {id}"),
        ..Thread::default()
    }
}

fn attention(id: &str, request: Option<&str>) -> Thread {
    Thread {
        id: id.into(),
        title: format!("Thread {id}"),
        status: "approval".into(),
        attention: Some(format!("approval:{}", request.unwrap_or("none"))),
        request_id: request.map(str::to_owned),
        ..Thread::default()
    }
}

#[test]
fn first_sighting_attends_without_notifying() {
    let mut gate = Gate::default();
    let prior = attention("t", Some("r1"));
    assert_eq!(gate.observe("t", None, &prior, false, false, false), None);
    assert_eq!(
        gate.observe("t", Some(&prior), &prior, false, false, false),
        None
    );
}

#[test]
fn new_request_attention_notifies_once_per_request() {
    let mut gate = Gate::default();
    let start = attention("t", Some("r1"));
    gate.observe("t", None, &start, false, false, false);
    let next = attention("t", Some("r2"));
    assert_eq!(
        gate.observe("t", Some(&start), &next, false, false, false),
        Some(NotificationKind::Input)
    );
    assert_eq!(
        gate.observe("t", Some(&next), &next, false, false, false),
        None
    );
    let back = attention("t", Some("r1"));
    assert_eq!(
        gate.observe("t", Some(&next), &back, false, false, false),
        None
    );
    let cleared = Thread {
        id: "t".into(),
        ..Thread::default()
    };
    assert_eq!(
        gate.observe("t", Some(&back), &cleared, false, false, false),
        None
    );
    assert_eq!(
        gate.observe(
            "t",
            Some(&cleared),
            &attention("t", Some("r1")),
            false,
            false,
            false
        ),
        Some(NotificationKind::Input)
    );
}

#[test]
fn attention_without_request_id_notifies_on_change() {
    let mut gate = Gate::default();
    let first = attention("t", None);
    gate.observe("t", None, &first, false, false, false);
    assert_eq!(
        gate.observe("t", Some(&first), &first, false, false, false),
        None
    );
    let mut second = attention("t", None);
    second.attention = Some("other".into());
    assert_eq!(
        gate.observe("t", Some(&first), &second, false, false, false),
        Some(NotificationKind::Input)
    );
}

#[test]
fn completion_notifies_once_and_only_when_settled_with_new_time() {
    let mut gate = Gate::default();
    let start = thread("t");
    gate.observe("t", None, &start, false, false, false);
    let done = Thread {
        settled: true,
        completed_at: Some(1000),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&start), &done, false, false, false),
        Some(NotificationKind::Completion)
    );
    assert_eq!(
        gate.observe("t", Some(&done), &done, false, false, false),
        None
    );
    let older = Thread {
        settled: true,
        completed_at: Some(500),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&done), &older, false, false, false),
        None
    );
    let rerun = Thread {
        settled: true,
        completed_at: Some(2000),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&done), &rerun, false, false, false),
        Some(NotificationKind::Completion)
    );
    let unfinished = Thread {
        settled: false,
        completed_at: Some(3000),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&rerun), &unfinished, false, false, false),
        None
    );
}

#[test]
fn archived_quiet_and_snoozed_silence_completion() {
    let mut gate = Gate::default();
    let start = thread("t");
    gate.observe("t", None, &start, false, false, false);
    let done = Thread {
        settled: true,
        completed_at: Some(1000),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&start), &done, true, false, false),
        None
    );
    assert_eq!(
        gate.observe("t", Some(&start), &done, false, true, false),
        None
    );
    assert_eq!(
        gate.observe("t", Some(&start), &done, false, false, true),
        None
    );
    let later = Thread {
        settled: true,
        completed_at: Some(2000),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&done), &later, false, false, false),
        Some(NotificationKind::Completion)
    );
}

#[test]
fn background_wake_waits_out_grace_and_pause_restarts_it() {
    let mut gate = Gate::default();
    let start = thread("t");
    gate.observe("t", None, &start, false, false, false);
    let progress = Thread {
        settled: true,
        completed_at: Some(10_000),
        background_wake: true,
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&start), &progress, false, false, false),
        None
    );
    assert!(gate.pending_release("t").unwrap().due);
    assert_eq!(gate.release_due("t", 14_999), None);
    gate.pause();
    assert!(!gate.pending_release("t").unwrap().due);
    assert_eq!(gate.release_due("t", 20_000), None);
    assert_eq!(
        gate.observe("t", Some(&progress), &progress, false, false, false),
        None
    );
    assert!(gate.pending_release("t").unwrap().due);
    assert_eq!(
        gate.release_due("t", 20_000),
        Some(NotificationKind::Completion)
    );
    assert!(gate.pending_release("t").is_none());
    assert_eq!(gate.release_due("t", 20_000), None);
}

#[test]
fn background_wake_is_dropped_by_silence_or_different_completion() {
    let mut gate = Gate::default();
    let start = thread("t");
    gate.observe("t", None, &start, false, false, false);
    let progress = Thread {
        settled: true,
        completed_at: Some(10_000),
        background_wake: true,
        ..thread("t")
    };
    gate.observe("t", Some(&start), &progress, false, false, false);
    assert_eq!(
        gate.observe("t", Some(&progress), &progress, false, false, true),
        None
    );
    assert!(gate.pending_release("t").is_none());
    let later = Thread {
        settled: true,
        completed_at: Some(11_000),
        background_wake: true,
        ..thread("t")
    };
    gate.observe("t", Some(&progress), &later, false, false, false);
    let other = Thread {
        settled: true,
        completed_at: Some(12_000),
        ..thread("t")
    };
    assert_eq!(
        gate.observe("t", Some(&later), &other, false, false, true),
        None
    );
    assert!(gate.pending_release("t").is_none());
}

#[test]
fn retain_and_clear_forget_removed_threads() {
    let mut gate = Gate::default();
    let start = thread("a");
    gate.observe("a", None, &start, false, false, false);
    let done = Thread {
        settled: true,
        completed_at: Some(10),
        ..thread("a")
    };
    gate.observe("a", Some(&start), &done, false, false, false);
    let b = thread("b");
    gate.observe("b", None, &b, false, false, false);
    gate.retain(&["b".into()]);
    let newer = Thread {
        settled: true,
        completed_at: Some(20),
        ..thread("a")
    };
    gate.retain(&["a".into(), "b".into()]);
    assert_eq!(
        gate.observe("a", Some(&done), &newer, false, false, false),
        Some(NotificationKind::Completion)
    );
    gate.clear();
    let newer2 = Thread {
        settled: true,
        completed_at: Some(30),
        ..thread("a")
    };
    assert_eq!(
        gate.observe("a", Some(&newer), &newer2, false, false, false),
        Some(NotificationKind::Completion)
    );
}

#[test]
fn snooze_suppresses_completion_at_completion_time_or_now() {
    let thread = Thread {
        snoozed_until: Some(2000),
        ..Thread::default()
    };
    assert!(is_snoozed_for_notification(&thread, None, 1000));
    assert!(!is_snoozed_for_notification(&thread, None, 3000));
    assert!(is_snoozed_for_notification(&thread, Some(1500), 3000));
    assert!(!is_snoozed_for_notification(&thread, Some(500), 3000));
    assert!(!is_snoozed_for_notification(&Thread::default(), None, 1000));
}

#[test]
fn titles_and_presentation_follow_mode_focus_and_permission() {
    assert_eq!(
        alert_title(&NotificationKind::Completion, "failed"),
        "Thread completed"
    );
    assert_eq!(
        alert_title(&NotificationKind::Input, "approval"),
        "Approval needed"
    );
    assert_eq!(
        alert_title(&NotificationKind::Input, "limited"),
        "Usage limit reached"
    );
    assert_eq!(
        alert_title(&NotificationKind::Input, "failed"),
        "Thread failed"
    );
    assert_eq!(
        alert_title(&NotificationKind::Input, "request"),
        "Guest request"
    );
    assert_eq!(
        alert_title(&NotificationKind::Input, "running"),
        "Input needed"
    );
    assert_eq!(toast_type(&NotificationKind::Input, "failed"), "error");
    assert_eq!(toast_type(&NotificationKind::Input, "approval"), "warning");
    assert_eq!(
        toast_type(&NotificationKind::Completion, "failed"),
        "success"
    );

    let mut screen = Screen::new(load_fixture());
    let alert = screen.alert_for(&attention("thread-1", Some("r1")), NotificationKind::Input);
    assert!(matches!(
        alert.presentation,
        Presentation::InAppToast {
            sound: Some(Sound::Input)
        }
    ));
    assert!(alert.toast_type == "warning");
    assert_eq!(alert.title, "Approval needed");
    assert!(!alert.active);
    screen.fixture.focused = false;
    let alert = screen.alert_for(&attention("thread-1", Some("r1")), NotificationKind::Input);
    assert!(matches!(
        alert.presentation,
        Presentation::Desktop {
            sound: Some(Sound::Input)
        }
    ));
    screen.fixture.permission = "denied".into();
    let alert = screen.alert_for(&attention("thread-1", Some("r1")), NotificationKind::Input);
    assert!(matches!(
        alert.presentation,
        Presentation::Silent {
            sound: Some(Sound::Input)
        }
    ));
    assert!(screen.desktop_blocked());
    screen.fixture.settings.notification_mode = "off".into();
    let alert = screen.alert_for(&attention("thread-1", Some("r1")), NotificationKind::Input);
    assert!(matches!(
        alert.presentation,
        Presentation::Silent { sound: None }
    ));
    screen.fixture.settings.in_app_notifications_enabled = false;
    screen.fixture.focused = true;
    let alert = screen.alert_for(&thread("thread-2"), NotificationKind::Completion);
    assert!(alert.active);
    assert!(matches!(
        alert.presentation,
        Presentation::Silent { sound: None }
    ));
}

#[test]
fn observe_adds_and_replaces_items_and_closes_active_read() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    let mut next = screen.fixture.threads[0].clone();
    next.request_id = Some("r2".into());
    next.attention = Some("request:r2".into());
    screen.observe("thread-1", next, &mut calls);
    assert_eq!(screen.items.len(), 1);
    assert_eq!(screen.items[0].id, "env-1:thread-1");
    assert_eq!(screen.items[0].title, "Guest request");
    assert_eq!(screen.unread_count(), 1);
    // Active thread is inserted already read.
    let mut active = screen.fixture.threads[1].clone();
    active.attention = Some("needs:1".into());
    screen.observe("thread-2", active, &mut calls);
    assert_eq!(screen.unread_count(), 1);
    assert!(screen.items[0].read);
    assert_eq!(calls.log.len(), 2);
    assert!(
        calls
            .log
            .iter()
            .all(|c| *c == Callback::PlaySound(Sound::Input))
    );
    // Hidden thread suppresses and removes later items.
    screen.fixture.hidden_threads.push("thread-3".into());
    let hidden = screen.fixture.threads[2].clone();
    let mut changed = hidden.clone();
    changed.request_id = Some("a2".into());
    changed.attention = Some("approval:a2".into());
    screen.observe("thread-3", changed, &mut calls);
    assert_eq!(screen.items.len(), 2);
}

#[test]
fn release_due_and_workspace_events() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    let start = thread("thread-9");
    screen.fixture.threads.push(start.clone());
    screen.observe("thread-9", start.clone(), &mut calls);
    let wake = Thread {
        settled: true,
        completed_at: Some(1000),
        background_wake: true,
        ..start.clone()
    };
    screen.observe("thread-9", wake.clone(), &mut calls);
    assert!(
        screen
            .items
            .iter()
            .all(|i| i.thread_id.as_deref() != Some("thread-9"))
    );
    screen.release_due("thread-9", 5999, &mut calls);
    assert!(
        screen
            .items
            .iter()
            .all(|i| i.thread_id.as_deref() != Some("thread-9"))
    );
    screen.release_due("thread-9", 6000, &mut calls);
    let item = screen
        .items
        .iter()
        .find(|i| i.thread_id.as_deref() == Some("thread-9"))
        .unwrap();
    assert_eq!(item.title, "Thread completed");
    assert_eq!(item.kind, "completion");

    let event = WorkspaceEvent {
        kind: "team".into(),
        environment_id: "env-1".into(),
        team_id: Some("team-1".into()),
        ..WorkspaceEvent::default()
    };
    screen.present_workspace(event.clone(), &mut calls);
    screen.present_workspace(event, &mut calls);
    let workspace: Vec<_> = screen
        .items
        .iter()
        .filter(|i| i.id.starts_with("workspace:"))
        .collect();
    assert_eq!(workspace.len(), 1);
    assert!(matches!(
        workspace_target(&WorkspaceEvent {
            kind: "agent".into(),
            environment_id: "env-1".into(),
            agent_id: Some("a".into()),
            ..WorkspaceEvent::default()
        }),
        Some(OpenTarget::Agent { .. })
    ));
    assert!(
        workspace_target(&WorkspaceEvent {
            kind: "team".into(),
            environment_id: "env-1".into(),
            ..WorkspaceEvent::default()
        })
        .is_none()
    );
}

#[test]
fn open_mark_dismiss_clear_and_close_hidden() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.open("n-1", &mut calls);
    assert!(screen.items[0].read);
    assert_eq!(
        calls.log,
        vec![Callback::Open(OpenTarget::Thread {
            environment_id: "env-1".into(),
            thread_id: "thread-1".into()
        })]
    );
    screen.mark_read("n-1", &mut calls);
    screen.mark_all_read(&mut calls);
    assert_eq!(screen.unread_count(), 0);
    let mut screen = Screen::new(load_fixture());
    screen.fixture.existing.push(NotificationItem {
        id: "n-2".into(),
        environment_id: "env-1".into(),
        thread_id: Some("thread-7".into()),
        created_at: 1,
        ..NotificationItem::default()
    });
    screen.fixture.existing.push(NotificationItem {
        id: "n-3".into(),
        environment_id: "env-1".into(),
        thread_id: Some("thread-2".into()),
        created_at: 2,
        ..NotificationItem::default()
    });
    let removed = screen.close_hidden_and_active();
    assert_eq!(removed, 2);
    assert_eq!(screen.items.len(), 1);
    let mut screen = Screen::new(load_fixture());
    screen.dismiss("n-1");
    assert!(screen.items.is_empty());
    assert_eq!(screen.view_state(), ViewState::Empty);
    let mut fixture = load_fixture();
    fixture.existing.clear();
    fixture.connection = "ready".into();
    let mut screen = Screen::new(fixture);
    screen.fixture.existing.push(NotificationItem {
        id: "x".into(),
        created_at: 1,
        ..NotificationItem::default()
    });
    screen.clear_all(&mut calls);
    assert!(screen.items.is_empty());
    assert_eq!(calls.log.last(), Some(&Callback::ClearAll));
}

#[test]
fn states_and_retry_settings_callbacks() {
    for (mutate, expected) in [
        (
            Box::new(|f: &mut Fixture| f.connection = "loading".into())
                as Box<dyn Fn(&mut Fixture)>,
            ViewState::Loading,
        ),
        (
            Box::new(|f| f.connection = "disconnected".into()),
            ViewState::Disconnected,
        ),
        (Box::new(|f| f.can_read = false), ViewState::NoPermission),
        (
            Box::new(|f| f.connection = "failed".into()),
            ViewState::Failed("Could not load notifications".into()),
        ),
        (Box::new(|f| f.existing.clear()), ViewState::Empty),
    ] {
        let mut fixture = load_fixture();
        mutate(&mut fixture);
        assert_eq!(Screen::new(fixture).view_state(), expected);
    }
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.open_settings(&mut calls);
    screen.request_desktop(&mut calls);
    screen.error = Some("x".into());
    screen.fixture.connection = "failed".into();
    screen.retry(&mut calls);
    assert!(screen.error.is_none());
    assert_eq!(
        calls.log,
        vec![
            Callback::OpenSettings,
            Callback::RequestDesktopPermission,
            Callback::Retry
        ]
    );
}

#[test]
fn grouping_search_and_visible_window() {
    let mut screen = Screen::new(load_fixture());
    screen.fixture.existing.insert(
        0,
        NotificationItem {
            id: "old".into(),
            title: "Old item".into(),
            created_at: screen.fixture.now - 200_000_000,
            ..NotificationItem::default()
        },
    );
    let groups = screen.grouped();
    assert_eq!(groups[0].0, "Today");
    assert_eq!(groups[0].1.len(), 1);
    assert_eq!(groups[1].1.len(), 1);
    screen.search = "guest".into();
    assert_eq!(screen.visible_items().len(), 1);
    let mut fixture = load_fixture();
    for n in 0..2000 {
        fixture.existing.push(NotificationItem {
            id: format!("bulk-{n}"),
            title: "Bulk".into(),
            created_at: 1,
            ..NotificationItem::default()
        });
    }
    let screen = Screen::new(fixture);
    assert_eq!(screen.visible_items().len(), VISIBLE_ITEMS);
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        ("ThreadNotificationCoordinator.tsx", "Approval needed"),
        ("ThreadNotificationCoordinator.tsx", "Usage limit reached"),
        ("ThreadNotificationCoordinator.tsx", "Input needed"),
        ("ThreadNotificationCoordinator.tsx", "Guest request"),
        ("ThreadNotificationCoordinator.tsx", "Open thread"),
        ("ThreadNotificationCoordinator.tsx", "Agent completed"),
        ("ThreadNotificationCoordinator.tsx", "Team completed"),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components");
    if !root.join("ThreadNotificationCoordinator.tsx").exists() {
        return;
    }
    for (file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "string no longer matches {file}");
    }
}
