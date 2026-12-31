use core::prelude::v1::test;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;

use super::*;

fn tasks() -> Vec<Value> {
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    recorded["tasks"].as_array().unwrap().clone()
}

#[test]
fn a_row_says_when_the_task_runs_and_whether_it_waits() {
    let tasks = tasks();
    assert_eq!(
        status_line(&tasks[0], 0, true),
        "Weekdays at 9:00 AM · Not scheduled"
    );
    assert_eq!(status_line(&tasks[1], 0, true), "On webhook · Paused");
    let now = from_local("2026-01-01T09:00:00Z").unwrap();
    assert_eq!(relative_label("2026-01-01T09:30:00Z", now), "in 30m");
    assert_eq!(relative_label("2026-01-03T09:00:00Z", now), "in 2d");
    assert_eq!(relative_label("2026-01-01T07:00:00Z", now), "2h ago");
}

#[test]
fn an_unchanged_task_is_saved_as_it_was() {
    let tasks = tasks();
    let first = Draft::of(&tasks[0]).upsert().unwrap();
    assert_eq!(first["schedule"], tasks[0]["schedule"]);
    assert_eq!(first["workspaceStrategy"], tasks[0]["workspaceStrategy"]);
    assert_eq!(first["threadMode"], "new_thread");
    assert_eq!(first["id"], "task-1");
    let second = Draft::of(&tasks[1]).upsert().unwrap();
    // Filters that were not edited are left out, so the server keeps them.
    assert!(second["schedule"].get("filters").is_none());
    assert!(second.get("unbindThread").is_none());
}

#[test]
fn edits_change_what_is_sent_and_mistakes_are_told() {
    let tasks = tasks();
    let mut draft = Draft::of(&tasks[1]);
    draft.thread_id.clear();
    draft.filters[0].value = "closed, merged".to_owned();
    let input = draft.upsert().unwrap();
    assert_eq!(input["unbindThread"], true);
    assert_eq!(
        input["schedule"]["filters"][0]["value"],
        json!(["closed", "merged"])
    );
    draft.filters[0].path = "action".to_owned();
    assert_eq!(
        draft.upsert(),
        Err((copy::INVALID_FILTER, copy::FILTER_PATH))
    );
    let mut draft = Draft::new("project-1".to_owned(), json!({ "model": "m" }));
    assert_eq!(
        draft.upsert(),
        Err((copy::TASK_INCOMPLETE, copy::INCOMPLETE))
    );
    draft.title = "T".to_owned();
    draft.prompt = "P".to_owned();
    draft.mode = "interval".to_owned();
    draft.minutes = "0.5".to_owned();
    assert!(draft.upsert().is_err());
    draft.mode = "once".to_owned();
    draft.run_at = "2030-05-05 10:30".to_owned();
    let run_at = draft.upsert().unwrap()["schedule"]["runAt"].clone();
    assert_eq!(local_wall(run_at.as_str().unwrap()), "2030-05-05T10:30");
}

#[gpui_kit::test]
fn the_recorded_page_and_dialog_draw_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [crate::theme::Theme::light(), crate::theme::Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let (screen, window) = cx.add_window_view(|_, cx| ScheduledTasksScreen::recorded(cx));
        window.run_until_parked();
        window.update(|window, cx| window.render_frame(cx));
        screen.update_in(window, |screen, window, cx| {
            screen.open_recorded(window, cx)
        });
        window.run_until_parked();
        window.update(|window, cx| window.render_frame(cx));
    }
}

#[test]
fn a_row_says_why_the_last_run_failed() {
    let mut task = tasks()[0].clone();
    task["lastRunError"] = json!("The model is not available.");
    assert_eq!(
        status_line(&task, 0, true),
        "Weekdays at 9:00 AM · Not scheduled · The model is not available."
    );
}

#[test]
fn a_webhooks_limits_keys_and_signature_are_edited() {
    let mut task = tasks()[1].clone();
    task["schedule"] = json!({
        "type": "webhook",
        "signature": { "header": "x-signature", "encoding": "base64", "prefix": "" },
        "maxDeliveryAgeMinutes": 30,
        "dedupe": { "replayKey": "{{headers.delivery-id}}", "coalesceWindowSeconds": 60 },
    });
    task["webhook"]["hasSecret"] = json!(true);
    let mut draft = Draft::of(&task);
    assert_eq!(draft.max_age, "30");
    assert_eq!(draft.signature_secret, "");
    // Left alone, everything goes back as it came, and the stored secret is not sent.
    assert_eq!(draft.upsert().unwrap()["schedule"], task["schedule"]);

    draft.max_age.clear();
    draft.coalesce_key = "{{ body.issue.id }}".to_owned();
    draft.coalesce_window.clear();
    draft.signature_header = "x-new".to_owned();
    draft.signature_secret = "example-secret".to_owned();
    let schedule = draft.upsert().unwrap()["schedule"].clone();
    assert_eq!(schedule["maxDeliveryAgeMinutes"], json!(null));
    assert_eq!(
        schedule["dedupe"],
        json!({ "replayKey": "{{headers.delivery-id}}", "coalesceKey": "{{ body.issue.id }}" })
    );
    assert_eq!(schedule["signature"]["header"], "x-new");
    assert_eq!(schedule["signature"]["secret"], "example-secret");

    draft.replay_key = "no placeholder".to_owned();
    assert_eq!(
        draft.upsert(),
        Err((copy::INVALID_WEBHOOK, copy::REPLAY_PLACEHOLDER))
    );
    draft.replay_key = "{{request}} {{other}}".to_owned();
    assert!(draft.upsert().is_err());
    draft.replay_key.clear();
    draft.coalesce_window = "5".to_owned();
    assert_eq!(
        draft.upsert(),
        Err((copy::INVALID_WEBHOOK, copy::WINDOW_RANGE))
    );
    draft.coalesce_window.clear();
    draft.max_age = "1441".to_owned();
    assert_eq!(draft.upsert(), Err((copy::INVALID_AGE, copy::AGE_RANGE)));
    draft.max_age.clear();
    draft.task["webhook"]["hasSecret"] = json!(false);
    draft.signature_secret.clear();
    assert_eq!(
        draft.upsert(),
        Err((copy::SECRET_REQUIRED, copy::HEADER_AND_SECRET))
    );
    draft.signature_enabled = false;
    assert_eq!(
        draft.upsert().unwrap()["schedule"]["signature"],
        json!(null)
    );
}

#[gpui_kit::test]
fn what_is_typed_in_a_webhooks_dialog_is_kept(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| crate::theme::apply_to_gpui_kit(&crate::theme::Theme::light(), cx));
    let (screen, window) = cx.add_window_view(|_, cx| ScheduledTasksScreen::recorded(cx));
    window.simulate_resize(size(px(900.), px(2400.)));
    screen.update_in(window, |screen, window, cx| {
        screen.open_recorded(window, cx)
    });
    screen.update(window, |screen, cx| screen.require_signature(cx));
    window.run_until_parked();
    window.update(|window, cx| window.render_frame(cx));
    let typed = [
        ("task-max-age", "15"),
        ("task-replay-key", "{{request}}"),
        ("task-coalesce-key", "{{body.id}}"),
        ("task-coalesce-window", "90"),
        ("task-signature-header", "x-example"),
        ("task-signature-prefix", "v1="),
        ("task-signature-secret", "example-secret"),
    ];
    let draft = screen
        .update_in(window, |screen, window, cx| {
            screen.typed_draft(&typed, window, cx)
        })
        .unwrap();
    assert!(draft.signature_enabled);
    let kept = [
        draft.max_age,
        draft.replay_key,
        draft.coalesce_key,
        draft.coalesce_window,
        draft.signature_header,
        draft.signature_prefix,
        draft.signature_secret,
    ];
    assert_eq!(kept, typed.map(|(_, value)| value.to_owned()));
}
