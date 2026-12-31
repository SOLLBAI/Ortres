use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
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

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_mutation)
}

#[test]
fn recorded_fixture_lists_scheduled_tasks() {
    let model = ScheduledTasksModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert_eq!(model.tasks.len(), 2);
    assert_eq!(model.tasks[0].title, "Daily triage");
    assert!(model.tasks[0].enabled);
    assert!(!model.tasks[1].enabled);
    assert_eq!(model.visible_tasks().len(), 2);
    assert_eq!(
        schedule_label(&model.tasks[0].schedule, None),
        "Weekdays at 09:00"
    );
    assert_eq!(schedule_label(&model.tasks[1].schedule, None), "On webhook");
}

#[test]
fn schedule_labels_cover_daily_weekday_interval_once_and_zone() {
    assert_eq!(
        schedule_label(
            &Schedule::Fixed {
                time_of_day: "08:30".to_owned(),
                weekdays: vec![]
            },
            None
        ),
        "Daily at 08:30"
    );
    assert_eq!(
        schedule_label(
            &Schedule::Fixed {
                time_of_day: "08:30".to_owned(),
                weekdays: vec![]
            },
            Some("UTC")
        ),
        "Daily at 08:30 UTC"
    );
    assert_eq!(
        schedule_label(
            &Schedule::Fixed {
                time_of_day: "09:00".to_owned(),
                weekdays: vec![1, 3]
            },
            None
        ),
        "Mo, We at 09:00"
    );
    assert_eq!(
        schedule_label(&Schedule::Interval { every_ms: 300_000 }, None),
        "Every 5 min"
    );
    assert_eq!(
        schedule_label(&Schedule::Interval { every_ms: 90_000 }, None),
        "Every 90 sec"
    );
    assert_eq!(
        schedule_label(
            &Schedule::Once {
                run_at: "2026-11-02T15:00".to_owned()
            },
            None
        ),
        "Once, 2026-11-02T15:00"
    );
    assert_eq!(weekday_short_label(0), "Su");
    assert_eq!(weekday_short_label(6), "Sa");
    assert_eq!(weekday_short_label(9), "");
}

#[test]
fn saving_pausing_running_and_deleting_send_actions() {
    let mut model = ScheduledTasksModel::recorded();
    let (sent, on_mutation) = sink();
    model.draft_title = "New task".to_owned();
    model.draft_prompt = "Prompt".to_owned();
    model.draft_mode = "interval".to_owned();
    model.draft_interval_minutes = "15".to_owned();
    model.editor = EditorMode::New;
    model.mutate(json!({ "type": "saveDraft" }), &on_mutation);
    assert_eq!(model.tasks.len(), 3);
    assert!(matches!(
        model.tasks[2].schedule,
        Schedule::Interval { every_ms: 900_000 }
    ));
    model.mutate(
        json!({ "type": "togglePause", "id": "task-1" }),
        &on_mutation,
    );
    assert!(!model.tasks[0].enabled);
    model.mutate(json!({ "type": "runNow", "id": "task-1" }), &on_mutation);
    assert_eq!(model.running.as_deref(), Some("task-1"));
    model.mutate(
        json!({ "type": "deleteTask", "id": "task-2" }),
        &on_mutation,
    );
    assert_eq!(model.tasks.len(), 2);
    let sent = sent.lock().unwrap();
    assert_eq!(sent[0]["type"], "scheduledTaskUpsert");
    assert_eq!(sent[1]["type"], "scheduledTaskSetEnabled");
    assert_eq!(sent[2]["type"], "scheduledTaskRunNow");
    assert_eq!(sent[3]["type"], "scheduledTaskDelete");
}

#[test]
fn draft_validation_search_and_capping_match_the_web_rules() {
    let mut model = ScheduledTasksModel::recorded();
    model.draft_mode = "interval".to_owned();
    model.draft_interval_minutes = "0".to_owned();
    assert!(model.schedule_from_draft().is_none());
    model.draft_interval_minutes = "5".to_owned();
    assert_eq!(
        model.schedule_from_draft(),
        Some(Schedule::Interval { every_ms: 300_000 })
    );
    model.draft_mode = "once".to_owned();
    model.draft_run_at = "".to_owned();
    assert!(model.schedule_from_draft().is_none());
    model.draft_run_at = "2026-11-02T15:00".to_owned();
    assert_eq!(
        model.schedule_from_draft(),
        Some(Schedule::Once {
            run_at: "2026-11-02T15:00".to_owned()
        })
    );
    assert_eq!(
        validate_scheduled_tasks_search(Some(" env-1 "), Some("  ")),
        (Some("env-1".to_owned()), None)
    );
    assert_eq!(
        to_date_time_local_value(2026, 1, 2, 3, 4),
        "2026-01-02T03:04"
    );
    model.visible_rows = 1;
    assert_eq!(model.visible_tasks().len(), 1);
}

#[test]
fn states_and_read_only_block_mutation() {
    for (fixture, state) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canManageAccess": false }), LoadState::NoPermission),
    ] {
        let mut model = ScheduledTasksModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(json!({ "type": "runNow", "id": "task-1" }), &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
    let mut model = ScheduledTasksModel::from_fixture(&json!({ "canWrite": false }));
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "deleteTask", "id": "task-1" }),
        &on_mutation,
    );
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn source_copy_exists_in_the_web_scheduled_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/ScheduledTasksSettings.tsx",
        "apps/web/src/components/settings/scheduledTasksSettings.logic.ts",
        "apps/web/src/components/settings/settingsSearch.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::TITLE,
        copy::NEW_TASK,
        copy::EDIT_TASK,
        copy::NO_TASKS,
        copy::NO_TASKS_MATCH,
        copy::ENV_DISCONNECTED,
        copy::RECONNECT_ENV,
        copy::COULD_NOT_LOAD,
        copy::LOADING_TASKS,
        copy::TASK_UNAVAILABLE,
        copy::PAUSED,
        copy::LISTENING,
        copy::NOT_SCHEDULED,
        copy::RUNNING,
        copy::SUCCEEDED,
        copy::FAILED,
        copy::EDIT,
        copy::RUN_NOW,
        copy::DELETE_TASK,
        copy::DELETE_TITLE,
        copy::CANNOT_UNDO,
        copy::ENABLE_TASK,
        copy::ACTIONS_FOR,
        copy::ON_WEBHOOK,
        copy::NAME,
        copy::NAME_PLACEHOLDER,
        copy::PROMPT,
        copy::PROMPT_PLACEHOLDER,
        copy::SCHEDULE,
        copy::SCHEDULE_TYPE,
        copy::AT_A_TIME,
        copy::ONCE_LABEL,
        copy::EVERY_INTERVAL,
        copy::RUN_EVERY,
        copy::MINUTES,
        copy::RUN_AT,
        copy::DAYS_TO_RUN,
        copy::ENABLED,
        copy::DISABLED_TASKS,
        copy::CANCEL,
        copy::SAVE_TASK,
        copy::CREATE_TASK,
        copy::INCOMPLETE,
        copy::INTERVAL_TOO_SHORT,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[test]
fn editing_a_task_keeps_its_schedule_and_sends_it() {
    let mut model = ScheduledTasksModel::recorded();
    let (sent, on_mutation) = sink();
    let before = model.tasks[0].schedule.clone();
    model.open_edit("task-1");
    model.mutate(json!({ "type": "saveDraft" }), &on_mutation);
    assert_eq!(model.tasks[0].schedule, before);
    assert_eq!(
        sent.lock().unwrap()[0]["input"]["schedule"],
        json!({ "type": "fixed", "timeOfDay": "09:00", "weekdays": [1, 2, 3, 4, 5] })
    );
    model.open_new();
    assert_eq!(model.draft_weekdays, Vec::<u8>::new());
    assert!(model.draft_title.is_empty());
}

#[test]
fn a_task_line_says_when_it_runs_and_whether_it_waits() {
    let model = ScheduledTasksModel::recorded();
    assert_eq!(
        view::status_line(&model.tasks[0]),
        "Weekdays at 09:00 · Not scheduled"
    );
    assert_eq!(view::status_line(&model.tasks[1]), "On webhook · Paused");
}

#[gpui_kit::test]
fn renders_scheduled_tasks_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let opening = cx
            .update(|cx| open_screen(cx, theme, ScheduledTasksModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the scheduled tasks window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the scheduled tasks screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
