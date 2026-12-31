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
