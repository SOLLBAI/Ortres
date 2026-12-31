use core::prelude::v1::test;

use ortres_client::store::Row;
use serde_json::{Value, json};

use super::*;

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
}

#[test]
fn keeps_one_tag_per_thread() {
    assert_eq!(tag("env", "a"), tag("env", "a"));
    assert_ne!(tag("env", "a"), tag("env", "b"));
    assert_eq!(tag("env", "a").len(), 16);
}
