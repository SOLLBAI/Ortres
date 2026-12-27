//! The pure cases.

use serde_json::{Value, json};

use super::super::{
    AutoSettlementSettings, SettlementPullRequest, auto_settlement_settings_key,
    is_auto_settlement_candidate, is_snoozed, resolve_auto_settlement_at,
};
use super::fixture::{
    DAY_MS, PROJECT_ID, PURE_NOW, at, merged, millis, persisted_link, reference, settings, shell,
};

fn now_ms() -> i64 {
    millis(PURE_NOW)
}

#[derive(Clone)]
struct Input {
    thread: Value,
    pull_request: Option<SettlementPullRequest>,
    now_ms: i64,
    auto_settle_after_days: Option<f64>,
    auto_settle_on_merge: bool,
    auto_settle_keep_pull_requests: bool,
}

impl Input {
    fn of(thread: Value) -> Self {
        Self {
            thread,
            pull_request: None,
            now_ms: now_ms(),
            auto_settle_after_days: None,
            auto_settle_on_merge: true,
            auto_settle_keep_pull_requests: false,
        }
    }

    fn resolve(&self) -> Option<i64> {
        resolve_auto_settlement_at(
            &self.thread,
            self.pull_request.as_ref(),
            self.now_ms,
            AutoSettlementSettings {
                auto_settle_after_days: self.auto_settle_after_days,
                auto_settle_on_merge: self.auto_settle_on_merge,
                auto_settle_keep_pull_requests: self.auto_settle_keep_pull_requests,
            },
        )
    }
}

fn merged_at(merged_at: String) -> Option<SettlementPullRequest> {
    Some(SettlementPullRequest {
        state: "merged".to_owned(),
        closed_at: None,
        merged_at: Some(merged_at),
    })
}

fn ago(offset_ms: i64) -> Option<i64> {
    Some(now_ms() - offset_ms)
}

#[test]
fn settles_a_thread_whose_only_background_work_is_a_command_left_running() {
    let command = shell(json!({
        "pendingBackgroundTasks": [
            { "taskId": "dev", "kind": "command", "description": "vp run dev --share" },
        ],
    }));
    assert!(is_auto_settlement_candidate(&command, now_ms()));
    // A pull request watch whose checks finished holds nothing, yet still keeps the thread.
    let watch = shell(json!({
        "pendingBackgroundTasks": [
            { "taskId": "pull-request-watch:github.com/acme/app#1", "kind": "monitor" },
        ],
    }));
    assert!(!is_auto_settlement_candidate(&watch, now_ms()));
}

#[test]
fn never_settles_or_keeps_snoozed_a_thread_whose_guest_is_waiting_on_the_owner() {
    let waiting = shell(json!({ "pendingGuestMessageCount": 1 }));
    assert!(!is_auto_settlement_candidate(&waiting, now_ms()));
    let snoozed = shell(json!({
        "snoozedUntil": at(60 * 60 * 1_000),
        "snoozedAt": at(-60 * 60 * 1_000),
        "pendingGuestMessageCount": 1,
    }));
    assert!(!is_snoozed(&snoozed, now_ms()));
}

#[test]
fn keeps_snoozed_threads_parked_until_a_fresh_failure_or_timer_wake() {
    let snoozed = shell(json!({
        "snoozedUntil": at(60 * 60 * 1_000),
        "snoozedAt": at(-60 * 60 * 1_000),
    }));
    let is_candidate = |overrides: Value| {
        let thread = shell(merged(snoozed.clone(), overrides));
        is_auto_settlement_candidate(&thread, now_ms())
    };
    let failed =
        |completed_at: Value| json!({ "status": "failed", "latestRunCompletedAt": completed_at });
    assert!(!is_auto_settlement_candidate(&snoozed, now_ms()));
    assert!(is_candidate(failed(json!(at(-30 * 60 * 1_000)))));
    assert!(!is_candidate(failed(json!(at(-2 * 60 * 60 * 1_000)))));
    assert!(!is_candidate(failed(snoozed["snoozedAt"].clone())));
    assert!(!is_candidate(failed(Value::Null)));
    assert!(is_candidate(json!({ "snoozedUntil": at(-1) })));
}

#[test]
fn keeps_threads_with_a_pr_from_inactivity_settlement_only_when_asked() {
    let mut linked = reference("owner/repo", 1);
    linked["projectId"] = json!("project-1");
    linked["url"] = json!("https://example.test/owner/repo/pull/1");
    let input = Input {
        auto_settle_after_days: Some(3.0),
        auto_settle_keep_pull_requests: true,
        ..Input::of(shell(json!({
            "latestUserMessageAt": at(-4 * DAY_MS),
            "linkedPullRequest": linked,
        })))
    };
    assert_eq!(input.resolve(), None);
    let released = Input {
        auto_settle_keep_pull_requests: false,
        ..input.clone()
    };
    assert_eq!(released.resolve(), ago(4 * DAY_MS));
    let merged = Input {
        pull_request: merged_at(at(-1)),
        ..input
    };
    assert_eq!(merged.resolve(), ago(4 * DAY_MS));
}

#[test]
fn settles_an_idle_thread_with_an_open_persisted_link_only_while_retention_is_off() {
    let input = Input {
        auto_settle_after_days: Some(3.0),
        ..Input::of(shell(json!({
            "latestUserMessageAt": at(-4 * DAY_MS),
            "pullRequests": [persisted_link(Some("open"), &at(-5 * DAY_MS))],
        })))
    };
    assert_eq!(input.resolve(), ago(4 * DAY_MS));
    let kept = Input {
        auto_settle_keep_pull_requests: true,
        ..input.clone()
    };
    assert_eq!(kept.resolve(), None);
    // The open link outranks a merged lookup, so only inactivity can settle it.
    let outranked = Input {
        pull_request: merged_at(at(-1)),
        auto_settle_after_days: None,
        ..input
    };
    assert_eq!(outranked.resolve(), None);
}

#[test]
fn keeps_an_idle_thread_whose_persisted_link_was_never_synced() {
    let input = Input {
        auto_settle_after_days: Some(3.0),
        ..Input::of(shell(json!({
            "latestUserMessageAt": at(-4 * DAY_MS),
            "pullRequests": [persisted_link(None, &at(-5 * DAY_MS))],
        })))
    };
    assert_eq!(input.resolve(), None);
}

#[test]
fn uses_the_latest_activity_time_when_the_inactivity_window_elapses() {
    let idle = shell(json!({
        "latestUserMessageAt": at(-4 * DAY_MS),
        "latestRunRequestedAt": at(-4 * DAY_MS),
        "latestRunStartedAt": at(-4 * DAY_MS),
        "latestRunCompletedAt": at(-3 * DAY_MS),
    }));
    let input = Input {
        auto_settle_after_days: Some(2.0),
        ..Input::of(idle)
    };
    assert_eq!(input.resolve(), ago(3 * DAY_MS));
    let longer = Input {
        auto_settle_after_days: Some(5.0),
        ..input.clone()
    };
    assert_eq!(longer.resolve(), None);
    let never = Input {
        auto_settle_after_days: None,
        ..input
    };
    assert_eq!(never.resolve(), None);
}

#[test]
fn anchors_an_empty_threads_inactivity_at_its_creation_time() {
    let input = Input {
        auto_settle_after_days: Some(2.0),
        auto_settle_on_merge: false,
        ..Input::of(shell(json!({ "createdAt": at(-3 * DAY_MS) })))
    };
    assert_eq!(input.resolve(), ago(3 * DAY_MS));
    let young = Input {
        thread: shell(json!({ "createdAt": at(-DAY_MS) })),
        ..input.clone()
    };
    assert_eq!(young.resolve(), None);
    let woken = Input {
        thread: merged(
            input.thread.clone(),
            json!({ "lastSnoozeWakeAt": at(-DAY_MS) }),
        ),
        ..input
    };
    assert_eq!(woken.resolve(), None);
}

#[test]
fn restarts_inactivity_on_a_snooze_wake() {
    for wake in ["manual", "timer"] {
        let woken = if wake == "manual" {
            json!({ "lastSnoozeWakeAt": at(-1_000) })
        } else {
            json!({ "snoozedAt": at(-3 * DAY_MS), "snoozedUntil": at(-1_000) })
        };
        let thread = shell(json!({ "latestRunCompletedAt": at(-4 * DAY_MS) }));
        let input = Input {
            auto_settle_after_days: Some(1.0),
            auto_settle_on_merge: false,
            ..Input::of(merged(thread, woken))
        };
        assert_eq!(input.resolve(), None, "{wake}");
        let later = Input {
            now_ms: now_ms() + DAY_MS,
            ..input
        };
        assert_eq!(later.resolve(), ago(1_000), "{wake}");
    }
}

#[test]
fn settles_on_merge_only_after_the_users_last_action_and_preserves_the_activity_time() {
    let thread = shell(json!({
        "latestUserMessageAt": at(-2 * 60 * 60 * 1_000),
        "latestRunCompletedAt": at(-90 * 60 * 1_000),
    }));
    let input = Input {
        pull_request: merged_at(at(-60 * 60 * 1_000)),
        ..Input::of(thread)
    };
    assert_eq!(input.resolve(), ago(90 * 60 * 1_000));
    let off = Input {
        auto_settle_on_merge: false,
        ..input.clone()
    };
    assert_eq!(off.resolve(), None);
    let earlier = Input {
        pull_request: merged_at(at(-3 * 60 * 60 * 1_000)),
        ..input.clone()
    };
    assert_eq!(earlier.resolve(), None);
    let closed = Input {
        thread: shell(json!({})),
        pull_request: Some(SettlementPullRequest {
            state: "closed".to_owned(),
            closed_at: Some(at(-1)),
            merged_at: None,
        }),
        auto_settle_on_merge: false,
        ..input
    };
    assert_eq!(closed.resolve(), ago(30 * DAY_MS));
}

#[test]
fn settles_on_merge_after_automatic_agent_wakes_but_not_after_the_thread_is_resumed() {
    let woken = shell(json!({
        "latestUserMessageAt": at(-30 * 60 * 1_000),
        "latestResumingMessageAt": at(-2 * 60 * 60 * 1_000),
        "latestRunRequestedAt": at(-30 * 60 * 1_000),
        "latestRunCompletedAt": at(-29 * 60 * 1_000),
    }));
    let input = Input {
        pull_request: merged_at(at(-60 * 60 * 1_000)),
        ..Input::of(woken.clone())
    };
    assert_eq!(input.resolve(), ago(29 * 60 * 1_000));
    let resumed = Input {
        thread: merged(
            woken,
            json!({ "latestResumingMessageAt": at(-30 * 60 * 1_000) }),
        ),
        ..input
    };
    assert_eq!(resumed.resolve(), None);
}

#[test]
fn does_not_settle_on_pull_requests_that_were_already_merged_when_linked() {
    let link = |number: u64, linked_at: String, merged_at: String| {
        json!({
            "host": "example.test",
            "repository": "owner/repository",
            "number": number,
            "url": format!("https://example.test/owner/repository/pull/{number}"),
            "source": "agent",
            "linkedAt": linked_at,
            "snapshot": {
                "state": "merged",
                "title": "Pull request",
                "headBranch": format!("feature-{number}"),
                "baseBranch": "main",
                "isDraft": false,
                "updatedAt": merged_at,
                "syncedAt": linked_at,
                "mergedAt": merged_at,
            },
            "stack": null,
        })
    };
    let recorded = link(1, at(-50 * 60 * 1_000), at(-55 * 60 * 1_000));
    let input = Input::of(shell(json!({
        "latestUserMessageAt": at(-2 * 60 * 60 * 1_000),
        "latestRunCompletedAt": at(-45 * 60 * 1_000),
        "pullRequests": [recorded],
    })));
    assert_eq!(input.resolve(), None);
    let awaited = link(2, at(-90 * 60 * 1_000), at(-40 * 60 * 1_000));
    let both = Input {
        thread: merged(
            input.thread.clone(),
            json!({ "pullRequests": [recorded, awaited] }),
        ),
        ..input
    };
    assert_eq!(both.resolve(), ago(45 * 60 * 1_000));
}

#[test]
fn distinguishes_a_project_that_inherits_the_threshold_from_one_that_disables_it() {
    let inherits = auto_settlement_settings_key(&settings(json!({
        "projectSettingsOverrides": { PROJECT_ID: { "sidebarAutoSettleOnMerge": true } },
    })));
    let never = auto_settlement_settings_key(&settings(json!({
        "projectSettingsOverrides": {
            PROJECT_ID: { "sidebarAutoSettleOnMerge": true, "sidebarAutoSettleAfterDays": null },
        },
    })));
    assert_ne!(inherits, never);
}

fn snoozed() -> Value {
    json!({ "snoozedAt": at(-2 * DAY_MS), "snoozedUntil": at(DAY_MS) })
}

#[test]
fn defers_existing_input_while_new_questions_and_approvals_wake_the_thread() {
    let request = json!({
        "id": "question",
        "kind": "user_input",
        "createdAt": snoozed()["snoozedAt"],
    });
    let is_parked = |overrides: Value| {
        let thread = shell(merged(snoozed(), overrides));
        is_snoozed(&thread, now_ms())
    };
    assert!(is_parked(json!({ "pendingRuntimeRequest": request })));
    let newer = merged(request.clone(), json!({ "createdAt": at(-DAY_MS) }));
    assert!(!is_parked(json!({ "pendingRuntimeRequest": newer })));
    let approval = merged(request.clone(), json!({ "kind": "command" }));
    assert!(!is_parked(json!({ "pendingRuntimeRequest": approval })));
    assert!(!is_parked(
        json!({ "snoozedAt": null, "pendingRuntimeRequest": request })
    ));
}

#[test]
fn keeps_a_run_requested_and_completed_after_snoozing_parked_until_the_timer() {
    let thread = shell(merged(
        snoozed(),
        json!({
            "status": "completed",
            "latestRunRequestedAt": at(-2 * DAY_MS + 1),
            "latestRunStartedAt": at(-DAY_MS - 1),
            "latestRunCompletedAt": at(-DAY_MS),
        }),
    ));

    assert!(is_snoozed(&thread, now_ms()));
    assert!(!is_auto_settlement_candidate(&thread, now_ms()));
    let input = Input {
        pull_request: merged_at(at(-1)),
        ..Input::of(thread)
    };
    assert_eq!(input.resolve(), None);
}
