use core::prelude::v1::test;

use super::*;

fn rows() -> Vec<Related> {
    let recorded = fixture();
    rules::related(
        &recorded_threads(&recorded),
        Some(&recorded_projection(&recorded)),
        "thread-1",
    )
}

#[test]
fn the_parent_comes_first_and_then_the_newest() {
    let rows = rows();
    let ids: Vec<&str> = rows.iter().map(|row| row.thread_id.as_str()).collect();
    assert_eq!(
        ids,
        ["thread-0", "thread-5", "thread-4", "thread-3", "thread-2"]
    );
    let groups: Vec<Group> = rows.iter().map(group_of).collect();
    use Group::{Active, Previous, Related, SideChats};
    assert_eq!(groups, [Related, Related, SideChats, Active, Previous]);
}

#[test]
fn a_child_that_works_again_shows_its_new_run_and_not_its_old_failure() {
    let rows = rows();
    let row = rows.iter().find(|row| row.thread_id == "thread-3");
    let row = row.expect("the child");
    assert_eq!(row.status.as_deref(), Some("running"));
    let threads = recorded_threads(&fixture());
    let child = threads.iter().find(|thread| thread.id() == "thread-3");
    let agent = row.agent.as_ref().expect("its task");
    let (status, started, completed) = rules::timing(agent, child);
    assert_eq!(status.as_deref(), Some("running"));
    let now = started.expect("a start") + 90_000;
    let elapsed = rules::elapsed(status.as_deref(), started, completed, now);
    assert_eq!(elapsed.as_deref(), Some("1m"));
}

#[test]
fn a_fork_merges_its_last_finished_run() {
    let mut recorded = fixture();
    let run = |recorded: &Value| {
        rules::merge_run(&recorded_projection(recorded)).map(|run| run.id().to_owned())
    };
    let own = recorded_projection(&recorded);
    assert_eq!(rules::merge_target(&own.thread), Some("thread-0"));
    assert_eq!(run(&recorded).as_deref(), Some("run-1"));
    recorded["projection"]["runs"][1]["status"] = json!("running");
    assert_eq!(run(&recorded), None);
}

#[test]
fn agents_have_readable_names() {
    assert_eq!(
        rules::agent_title("Subagent: /root/ui/read_rain_gauge"),
        "Read Rain Gauge"
    );
    assert_eq!(rules::agent_title("Fix the login"), "Fix the login");
    assert_eq!(child_work::step_label("RUN_COMMAND"), "Run command");
}

#[test]
fn only_a_task_that_runs_and_can_be_reached_has_a_stop() {
    let mut task = json!({
        "id": "task-3", "origin": "app_owned", "status": "running",
        "startedAt": "2026-05-04T10:00:00.000Z", "runId": "run-1",
    });
    let can_stop = |task: &Value| rules::can_stop(&Row::from(task.clone()));
    assert!(can_stop(&task));
    task["origin"] = json!("provider_native");
    assert!(!can_stop(&task));
    task["driver"] = json!("claudeAgent");
    task["nativeTaskRef"] = json!({ "strength": "strong", "nativeId": "a1" });
    assert!(can_stop(&task));
    task["status"] = json!("completed");
    assert!(!can_stop(&task));
}

#[test]
fn an_automation_says_when_it_runs() {
    let now = 1_777_888_800_000;
    let line = |task: &Value| rules::schedule_line(task, now, true);
    let tasks = fixture()["tasks"].clone();
    assert_eq!(line(&tasks[0]), "Every 30 min");
    assert_eq!(line(&tasks[1]), "Mon, Thu at 9:30 AM · paused");
    let mut task = tasks[0].clone();
    task["nextRunAt"] = json!(crate::screens::snooze::iso_from_ms(now + 12 * 60_000));
    assert_eq!(line(&task), "Every 30 min · next in 12m");
    task["blockedByPolicy"] = json!("Blocked by the server");
    assert_eq!(line(&task), "Every 30 min · Blocked by the server");
}
