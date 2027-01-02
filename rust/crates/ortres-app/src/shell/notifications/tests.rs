use core::prelude::v1::test;

use gpui_kit::{AppContext as _, SystemNotificationResponse, TestAppContext};
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::*;
use crate::shell::notifications::shared;

const NOW: i64 = 1_798_675_200_000;

fn thread(more: Value) -> Seen {
    let mut thread = json!({
        "id": "t",
        "title": "Fix the build",
        "status": "running",
        "latestRunId": "run-1",
    });
    if let (Some(thread), Some(more)) = (thread.as_object_mut(), more.as_object()) {
        thread.extend(more.clone());
    }
    see(&Row::from(thread), None, NOW)
}

fn finished() -> Value {
    json!({ "status": "completed", "latestRunCompletedAt": "2026-12-30T10:00:00.000Z" })
}

/// What the gate says when a thread seen as `before` is seen as `after`.
fn told(before: &Seen, after: &Seen) -> Option<Kind> {
    let mut gate = Gate::default();
    assert_eq!(gate.observe("t", None, before, NOW), None);
    gate.observe("t", Some(before), after, NOW)
}

#[test]
fn tells_a_completion_once() {
    let (running, done) = (thread(json!({})), thread(finished()));
    let mut gate = Gate::default();
    gate.observe("t", None, &running, NOW);
    assert_eq!(
        gate.observe("t", Some(&running), &done, NOW),
        Some(Kind::Completion)
    );
    assert_eq!(gate.observe("t", Some(&done), &done, NOW), None);
}

#[test]
fn says_nothing_of_what_it_first_finds_or_what_the_user_stopped() {
    let done = thread(finished());
    assert_eq!(told(&done, &done), None);
    let mut stopped = finished();
    stopped["latestRunStopRequested"] = json!(true);
    assert_eq!(told(&thread(json!({})), &thread(stopped)), None);
    let mut archived = finished();
    archived["archivedAt"] = json!("2026-12-30T11:00:00.000Z");
    assert_eq!(told(&thread(json!({})), &thread(archived)), None);
}

#[test]
fn asks_once_for_each_request() {
    let running = thread(json!({}));
    let asking = thread(json!({
        "pendingRuntimeRequest": { "id": "r-1", "kind": "command" }
    }));
    assert_eq!(asking.status, Status::Approval);
    let mut gate = Gate::default();
    gate.observe("t", None, &running, NOW);
    assert_eq!(
        gate.observe("t", Some(&running), &asking, NOW),
        Some(Kind::Input)
    );
    assert_eq!(gate.observe("t", Some(&asking), &asking, NOW), None);
    assert_eq!(alert_title(Kind::Input, asking.status), "Approval needed");
}

#[test]
fn holds_a_wake_completion_until_the_grace_is_over() {
    let running = thread(json!({}));
    let mut woken = finished();
    woken["latestRunBackgroundWake"] = json!(true);
    let woken = thread(woken);
    let mut gate = Gate::default();
    gate.observe("t", None, &running, NOW);
    assert_eq!(gate.observe("t", Some(&running), &woken, NOW), None);
    assert!(gate.take_due(NOW).is_empty());
    assert_eq!(gate.next_due(), Some(NOW + RELEASED_COMPLETION_GRACE_MS));
    // Stale rows stop the grace; the next sighting starts it again.
    gate.pause();
    assert_eq!(gate.next_due(), None);
    gate.observe("t", Some(&woken), &woken, NOW + 1);
    assert_eq!(gate.take_due(NOW + 1 + RELEASED_COMPLETION_GRACE_MS), ["t"]);
}

#[test]
fn reads_the_settings_values_of_the_web() {
    assert!(shows_on_desktop("notifications"));
    assert!(shows_on_desktop("notifications-and-sound"));
    assert!(!shows_on_desktop("sound"));
    assert!(!shows_on_desktop("off"));
    assert!(plays_sound("sound"));
    assert!(plays_sound("notifications-and-sound"));
    assert!(!plays_sound("notifications"));
    assert!(!plays_sound("off"));
}

#[test]
fn keeps_one_tag_per_thread() {
    assert_eq!(tag("env", "a"), tag("env", "a"));
    assert_ne!(tag("env", "a"), tag("env", "b"));
    assert_eq!(tag("env", "a").len(), 16);
}

fn finish(id: &str, cx: &mut TestAppContext) {
    finish_with_mode(id, "notifications", cx);
}

fn finish_with_mode(id: &str, mode: &str, cx: &mut TestAppContext) {
    cx.update(|cx| {
        shared(cx).update(cx, |this, cx| {
            this.mode = mode.to_owned();
            this.sound = plays_sound(mode);
            this.environment_id = "env".to_owned();
            this.seen.insert(id.to_owned(), thread(finished()));
            this.present(id, Kind::Completion, cx);
        });
    });
}

#[gpui_kit::test]
fn sound_only_chimes_without_a_banner_and_with_sound_does_both(cx: &mut TestAppContext) {
    use crate::shell::notifications::sound::{self, Chime};

    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_app_identity("com.example.app", "Example");
    });
    let _ = cx.update(shared);
    cx.update(|_| drop(sound::take_played()));

    finish_with_mode("a", "sound", cx);
    cx.run_until_parked();
    assert_eq!(sound::take_played(), [Chime::Completion]);
    assert!(cx.shown_system_notifications().is_empty());

    finish_with_mode("b", "notifications-and-sound", cx);
    cx.run_until_parked();
    assert_eq!(sound::take_played(), [Chime::Completion]);
    assert_eq!(cx.shown_system_notifications().len(), 1);
}

#[gpui_kit::test]
fn tells_while_the_window_is_closed_and_after_it_was_opened_again(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_app_identity("com.example.app", "Example");
    });
    let coordinator = cx.update(shared);
    for (count, id) in [(1, "a"), (2, "b")] {
        cx.update(crate::app::window::open);
        cx.run_until_parked();
        let window = cx
            .update(|cx| cx.windows().first().copied())
            .expect("a window");
        cx.update_window(window, |_, window, _| window.remove_window())
            .expect("the window closes");
        cx.run_until_parked();
        cx.update(crate::app::window::release);
        finish(id, cx);
        assert_eq!(cx.shown_system_notifications().len(), count);
    }
    assert_eq!(cx.update(shared), coordinator);
    let tag = cx.shown_system_notifications()[1].tag.clone();
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag,
        action_id: None,
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
}

#[gpui_kit::test]
fn a_clicked_notification_opens_its_page_after_the_window_came_back(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_app_identity("com.example.app", "Example");
    });
    let _opening = cx.update(crate::open_app_window);
    cx.run_until_parked();
    let window = cx.update(|cx| cx.windows().first().copied());
    let window = window.expect("a window");
    gpui_kit::VisualTestContext::from_window(window, cx).deactivate_window();
    cx.run_until_parked();
    cx.update(|cx| {
        shared(cx).update(cx, |this, cx| {
            this.mode = "notifications".to_owned();
            this.team_finished("Crew", None, Some("g1"), cx);
        });
    });
    let tag = cx.shown_system_notifications()[0].tag.clone();
    // The click brings the app to the front before its answer arrives.
    cx.update_window(window, |_, window, _| window.activate_window())
        .expect("the window is open");
    cx.run_until_parked();
    cx.simulate_system_notification_response(SystemNotificationResponse {
        tag,
        action_id: None,
    });
    // The test platform answers outside an update; this one runs what the answer deferred.
    cx.update(|_| {});
    cx.run_until_parked();
    let route = cx.update(|cx| crate::shell::notifications::open_route(cx));
    assert_eq!(route.expect("a shell").pathname(), "/agents");
}
