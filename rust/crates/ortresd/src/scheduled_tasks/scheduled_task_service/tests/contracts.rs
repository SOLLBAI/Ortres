//! The schedule cases of `packages/contracts/src/scheduledTask.test.ts`.

use super::super::types::decode_schedule;
use super::*;
use crate::scheduled_tasks::schedule::ScheduledTaskSchedule;

fn upsert_accepts(schedule: Value) -> bool {
    ScheduledTaskUpsertInput::from_value(&payload(json!({ "schedule": schedule }))).is_some()
}

#[test]
fn keeps_legacy_sub_minute_persisted_schedules_readable() {
    assert_eq!(
        decode_schedule(&json!({"type": "interval", "everyMs": 59_999})),
        Some(ScheduledTaskSchedule::Interval { every_ms: 59_999 })
    );
}

#[test]
fn accepts_a_one_time_run_only_with_an_offset() {
    for run_at in ["2026-11-03T09:00Z", "2026-11-03T09:00:00.000-08:00"] {
        assert!(
            upsert_accepts(json!({"type": "once", "runAt": run_at})),
            "{run_at}"
        );
    }
    for run_at in [
        "2026-11-03T09:00",
        "2026-13-03T09:00Z",
        "2026-02-30T09:00Z",
        "9999-12-31T23:30-01:00",
        "0000-01-01T00:00+00:01",
        "tomorrow",
    ] {
        assert!(
            !upsert_accepts(json!({"type": "once", "runAt": run_at})),
            "{run_at}"
        );
    }
}

#[test]
fn rejects_invalid_dedupe_template() {
    for template in ["literal", " ", "\t\n", "{{body.bad", "{{unknown.field}}"] {
        for key in ["replayKey", "coalesceKey"] {
            let mut dedupe = json!({});
            dedupe[key] = json!(template);
            assert!(
                !upsert_accepts(json!({"type": "webhook", "dedupe": dedupe})),
                "{key} {template:?}"
            );
        }
    }
}

#[test]
fn rejects_empty_or_unknown_paths_unknown_ops_and_values_that_do_not_fit_the_op() {
    let accepts = |filter: Value| upsert_accepts(json!({"type": "webhook", "filters": [filter]}));
    for refused in [
        json!({"path": "", "op": "exists"}),
        json!({"path": "  ", "op": "exists"}),
        json!({"path": "request", "op": "exists"}),
        json!({"path": "header.x-github-event", "op": "exists"}),
        json!({"path": "body.action", "op": "in", "value": "opened"}),
        json!({"path": "body.action", "op": "in", "value": []}),
        json!({"path": "body.action", "op": "in", "value": [""]}),
        json!({"path": "body.action", "op": "in", "value": [" opened"]}),
        json!({"path": "body.action", "op": "in", "value": ["opened "]}),
        json!({"path": "body.action", "op": "in", "value": ["a,b"]}),
        json!({"path": "body.action", "op": "equals"}),
        json!({"path": "body.action", "op": "matches", "value": "^opened$"}),
    ] {
        assert!(!accepts(refused.clone()), "{refused}");
    }
    assert!(accepts(
        json!({"path": "body.label.name", "op": "in", "value": ["needs review"]})
    ));
}

#[test]
fn reads_integers_as_the_schema_does() {
    for every in [json!(60_000.0), json!(6e4)] {
        assert_eq!(
            decode_schedule(&json!({"type": "interval", "everyMs": every})),
            Some(ScheduledTaskSchedule::Interval { every_ms: 60_000 })
        );
    }
    assert_eq!(
        decode_schedule(&json!({"type": "interval", "everyMs": 9_007_199_254_740_992_i64})),
        None
    );
}

#[test]
fn refuses_null_in_a_workspace_strategy() {
    for strategy in [
        json!({"type": "root", "branch": null}),
        json!({"type": "worktree", "baseRef": "main", "startFromOrigin": null}),
    ] {
        let changes = json!({ "workspaceStrategy": strategy });
        assert!(ScheduledTaskUpsertInput::from_value(&payload(changes)).is_none());
    }
}

#[test]
fn writes_times_as_to_iso_string_does() {
    for (millis, written) in [
        (0, "1970-01-01T00:00:00.000Z"),
        (-68_400_000, "1969-12-31T05:00:00.000Z"),
        (253_402_300_800_000, "+010000-01-01T00:00:00.000Z"),
        (-62_198_755_200_000, "-000001-01-01T00:00:00.000Z"),
        (8_640_000_000_000_000, "+275760-09-13T00:00:00.000Z"),
    ] {
        assert_eq!(format_iso(millis).as_deref(), Some(written));
    }
    assert_eq!(format_iso(8_640_000_000_000_001), None);
}
