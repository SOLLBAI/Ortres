#![allow(dead_code)]

//! Orchestration V2 timeline visibility, ported from
//! `packages/shared/src/orchestrationV2Timeline.ts`.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineRun {
    pub id: String,
    pub status: String,
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineRunAttempt {
    pub run_id: String,
    pub root_node_id: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineTurnItem {
    pub r#type: String,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
    pub input_intent: Option<String>,
}

/// `isOrchestrationV2SupersededInterrupt`.
pub fn is_orchestration_v2_superseded_interrupt(
    item: &TimelineTurnItem,
    attempts: &[TimelineRunAttempt],
    items: &[TimelineTurnItem],
) -> bool {
    if item.r#type != "run_interrupt_result" || item.run_id.is_none() || item.node_id.is_none() {
        return false;
    }
    let is_superseded = attempts.iter().any(|attempt| {
        Some(attempt.run_id.as_str()) == item.run_id.as_deref()
            && Some(attempt.root_node_id.as_str()) == item.node_id.as_deref()
            && attempt.status == "superseded"
    });
    if !is_superseded {
        return false;
    }
    let has_matching_request = items.iter().any(|candidate| {
        candidate.r#type == "run_interrupt_request"
            && candidate.run_id.as_deref() == item.run_id.as_deref()
    });
    !has_matching_request
}

/// `isHeldRun`.
pub fn is_held_run(run: &TimelineRun) -> bool {
    run.status == "queued" || (run.status == "cancelled" && run.started_at.is_none())
}

/// `isOrchestrationV2TurnItemVisible`.
pub fn is_orchestration_v2_turn_item_visible(
    item: &TimelineTurnItem,
    runs: &[TimelineRun],
    attempts: &[TimelineRunAttempt],
    items: &[TimelineTurnItem],
) -> bool {
    if let Some(run_id) = &item.run_id
        && runs
            .iter()
            .any(|run| &run.id == run_id && run.status == "rolled_back")
    {
        return false;
    }
    if item.r#type == "user_message"
        && item.input_intent.as_deref() == Some("queued_turn")
        && let Some(run_id) = &item.run_id
        && runs.iter().any(|run| &run.id == run_id && is_held_run(run))
    {
        return false;
    }
    !is_orchestration_v2_superseded_interrupt(item, attempts, items)
}

/// `createOrchestrationV2TurnItemVisibility`.
pub fn create_orchestration_v2_turn_item_visibility(
    runs: &[TimelineRun],
    attempts: &[TimelineRunAttempt],
    items: &[TimelineTurnItem],
) -> impl Fn(&TimelineTurnItem) -> bool + 'static {
    let mut statuses: HashMap<String, String> = HashMap::new();
    for run in runs {
        if run.status == "rolled_back" || is_held_run(run) {
            statuses.insert(run.id.clone(), run.status.clone());
        } else {
            statuses.remove(&run.id);
        }
    }
    let mut superseded_roots: HashMap<String, HashSet<String>> = HashMap::new();
    for attempt in attempts {
        if attempt.status != "superseded" {
            continue;
        }
        superseded_roots
            .entry(attempt.run_id.clone())
            .or_default()
            .insert(attempt.root_node_id.clone());
    }
    let fast_path = statuses.is_empty() && superseded_roots.is_empty();
    let mut interrupt_runs: HashSet<Option<String>> = HashSet::new();
    if !superseded_roots.is_empty() {
        for item in items {
            if item.r#type == "run_interrupt_request" {
                interrupt_runs.insert(item.run_id.clone());
            }
        }
    }
    move |item: &TimelineTurnItem| -> bool {
        if fast_path {
            return true;
        }
        let status = item
            .run_id
            .as_ref()
            .and_then(|run_id| statuses.get(run_id))
            .map(String::as_str);
        if status == Some("rolled_back") {
            return false;
        }
        if (status == Some("queued") || status == Some("cancelled"))
            && item.r#type == "user_message"
            && item.input_intent.as_deref() == Some("queued_turn")
        {
            return false;
        }
        if item.r#type == "run_interrupt_result"
            && let Some(run_id) = &item.run_id
            && let Some(node_id) = &item.node_id
            && superseded_roots
                .get(run_id)
                .is_some_and(|roots| roots.contains(node_id))
            && !interrupt_runs.contains(&item.run_id)
        {
            return false;
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const ORDINARY_STATUSES: [&str; 7] = [
        "preparing",
        "starting",
        "running",
        "waiting",
        "completed",
        "interrupted",
        "failed",
    ];
    const RUN_ID: &str = "run:timeline-visibility";
    const NODE_ID: &str = "node:timeline-visibility";
    const OTHER_RUN_ID: &str = "run:timeline-visibility:other";
    const OTHER_NODE_ID: &str = "node:timeline-visibility:other";

    fn run(id: &str, status: &str, started_at: Option<&str>) -> TimelineRun {
        TimelineRun {
            id: id.to_string(),
            status: status.to_string(),
            started_at: started_at.map(str::to_string),
        }
    }

    fn attempt(run_id: &str, root_node_id: &str, status: &str) -> TimelineRunAttempt {
        TimelineRunAttempt {
            run_id: run_id.to_string(),
            root_node_id: root_node_id.to_string(),
            status: status.to_string(),
        }
    }

    fn item(
        item_type: &str,
        run_id: Option<&str>,
        node_id: Option<&str>,
        input_intent: Option<&str>,
    ) -> TimelineTurnItem {
        TimelineTurnItem {
            r#type: item_type.to_string(),
            run_id: run_id.map(str::to_string),
            node_id: node_id.map(str::to_string),
            input_intent: input_intent.map(str::to_string),
        }
    }

    fn visible(
        indexed: bool,
        target: &TimelineTurnItem,
        runs: &[TimelineRun],
        attempts: &[TimelineRunAttempt],
        items: &[TimelineTurnItem],
    ) -> bool {
        if indexed {
            create_orchestration_v2_turn_item_visibility(runs, attempts, items)(target)
        } else {
            is_orchestration_v2_turn_item_visible(target, runs, attempts, items)
        }
    }

    #[test]
    fn hides_unpaired_interruption_results_from_superseded_attempts() {
        let target = item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None);
        let runs = [run(RUN_ID, "running", None)];
        let attempts = [attempt(RUN_ID, NODE_ID, "superseded")];
        let items = [target.clone()];
        for indexed in [false, true] {
            assert!(!visible(indexed, &target, &runs, &attempts, &items));
        }
    }

    #[test]
    fn keeps_paired_superseded_results_unless_the_run_is_rolled_back() {
        let target = item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None);
        let attempts = [attempt(RUN_ID, NODE_ID, "superseded")];
        for (status, expected) in [
            ("running", true),
            ("cancelled", true),
            ("rolled_back", false),
        ] {
            let runs = [run(RUN_ID, status, None)];
            let items = [
                item("run_interrupt_request", Some(RUN_ID), Some(NODE_ID), None),
                target.clone(),
            ];
            for indexed in [false, true] {
                assert_eq!(
                    visible(indexed, &target, &runs, &attempts, &items),
                    expected
                );
            }
        }
    }

    #[test]
    fn keeps_interruption_results_from_terminal_attempts_without_a_request() {
        let target = item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None);
        let runs = [run(RUN_ID, "interrupted", None)];
        let attempts = [attempt(RUN_ID, NODE_ID, "interrupted")];
        let items = [target.clone()];
        for indexed in [false, true] {
            assert!(visible(indexed, &target, &runs, &attempts, &items));
        }
    }

    #[test]
    fn does_not_hide_an_interruption_because_another_attempt_was_superseded() {
        let target = item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None);
        let runs = [run(RUN_ID, "interrupted", None)];
        let attempts = [
            attempt(RUN_ID, "node:timeline-visibility:older", "superseded"),
            attempt(RUN_ID, NODE_ID, "interrupted"),
        ];
        let items = [target.clone()];
        for indexed in [false, true] {
            assert!(visible(indexed, &target, &runs, &attempts, &items));
        }
    }

    #[test]
    fn keeps_the_correct_transcript_rows_for_run_statuses() {
        let mut cases: Vec<(String, Option<&str>, Vec<&str>)> = ORDINARY_STATUSES
            .iter()
            .map(|status| ((*status).to_string(), None, Vec::new()))
            .collect();
        cases.push(("queued".to_string(), None, vec!["queued"]));
        cases.push(("cancelled".to_string(), None, vec!["queued"]));
        cases.push((
            "cancelled".to_string(),
            Some("2026-11-23T06:11:54.535Z"),
            Vec::new(),
        ));
        cases.push((
            "rolled_back".to_string(),
            None,
            vec![
                "queued",
                "start",
                "steer",
                "promoted",
                "legacy",
                "assistant",
                "request",
                "result",
            ],
        ));
        let all_ids = [
            "queued",
            "start",
            "steer",
            "promoted",
            "legacy",
            "assistant",
            "request",
            "result",
            "null",
            "missing",
        ];
        for (status, started_at, hidden) in cases {
            let runs = [run(RUN_ID, &status, started_at)];
            let attempts: [TimelineRunAttempt; 0] = [];
            let rows = vec![
                (
                    "queued",
                    item(
                        "user_message",
                        Some(RUN_ID),
                        Some(NODE_ID),
                        Some("queued_turn"),
                    ),
                ),
                (
                    "start",
                    item(
                        "user_message",
                        Some(RUN_ID),
                        Some(NODE_ID),
                        Some("turn_start"),
                    ),
                ),
                (
                    "steer",
                    item("user_message", Some(RUN_ID), Some(NODE_ID), Some("steer")),
                ),
                (
                    "promoted",
                    item(
                        "user_message",
                        Some(RUN_ID),
                        Some(NODE_ID),
                        Some("promoted_queued_to_steer"),
                    ),
                ),
                (
                    "legacy",
                    item("user_message", Some(RUN_ID), Some(NODE_ID), None),
                ),
                (
                    "assistant",
                    item(
                        "assistant_message",
                        Some(RUN_ID),
                        Some(NODE_ID),
                        Some("queued_turn"),
                    ),
                ),
                (
                    "request",
                    item("run_interrupt_request", Some(RUN_ID), Some(NODE_ID), None),
                ),
                (
                    "result",
                    item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None),
                ),
                (
                    "null",
                    item("user_message", None, Some(NODE_ID), Some("queued_turn")),
                ),
                (
                    "missing",
                    item(
                        "user_message",
                        Some(OTHER_RUN_ID),
                        Some(NODE_ID),
                        Some("queued_turn"),
                    ),
                ),
            ];
            let items: Vec<TimelineTurnItem> = rows.iter().map(|(_, row)| row.clone()).collect();
            for indexed in [false, true] {
                let visible_ids: Vec<&str> = rows
                    .iter()
                    .filter(|(_, row)| visible(indexed, row, &runs, &attempts, &items))
                    .map(|(id, _)| *id)
                    .collect();
                let expected: Vec<&str> = all_ids
                    .iter()
                    .copied()
                    .filter(|id| !hidden.contains(id))
                    .collect();
                assert_eq!(
                    visible_ids, expected,
                    "status {status} started {started_at:?}"
                );
            }
        }
    }

    #[test]
    fn keeps_all_rows_with_empty_history_or_ordinary_attempts() {
        let cases: [(&str, Vec<TimelineRun>, Vec<TimelineRunAttempt>); 2] = [
            ("empty history", Vec::new(), Vec::new()),
            (
                "ordinary attempts",
                vec![run(RUN_ID, "completed", None)],
                vec![attempt(RUN_ID, NODE_ID, "completed")],
            ),
        ];
        for (name, runs, attempts) in cases {
            let items = [
                item(
                    "user_message",
                    Some(RUN_ID),
                    Some(NODE_ID),
                    Some("queued_turn"),
                ),
                item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None),
                item("assistant_message", None, None, None),
            ];
            for indexed in [false, true] {
                for target in &items {
                    assert!(visible(indexed, target, &runs, &attempts, &items), "{name}");
                }
            }
        }
    }

    /// Name, run id, node id, request ids, expected match.
    type SupersededCase<'a> = (
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Vec<Option<&'a str>>,
        bool,
    );

    #[test]
    fn matches_superseded_roots_and_requests_for_results() {
        let cases: [SupersededCase; 9] = [
            ("unpaired", Some(RUN_ID), Some(NODE_ID), Vec::new(), false),
            (
                "second root",
                Some(RUN_ID),
                Some(OTHER_NODE_ID),
                Vec::new(),
                false,
            ),
            (
                "other run",
                Some(OTHER_RUN_ID),
                Some(NODE_ID),
                Vec::new(),
                true,
            ),
            (
                "unknown root",
                Some(RUN_ID),
                Some("node:unknown"),
                Vec::new(),
                true,
            ),
            ("null run", None, Some(NODE_ID), Vec::new(), true),
            ("null node", Some(RUN_ID), None, Vec::new(), true),
            (
                "other request",
                Some(RUN_ID),
                Some(NODE_ID),
                vec![Some(OTHER_RUN_ID)],
                false,
            ),
            (
                "null request",
                Some(RUN_ID),
                Some(NODE_ID),
                vec![None],
                false,
            ),
            (
                "paired request",
                Some(RUN_ID),
                Some(NODE_ID),
                vec![Some(RUN_ID)],
                true,
            ),
        ];
        let attempts = [
            attempt(RUN_ID, NODE_ID, "superseded"),
            attempt(RUN_ID, OTHER_NODE_ID, "superseded"),
        ];
        let runs: [TimelineRun; 0] = [];
        for (name, run_id, node_id, requests, expected) in cases {
            let target = item("run_interrupt_result", run_id, node_id, None);
            let request_items: Vec<TimelineTurnItem> = requests
                .into_iter()
                .map(|request_run_id| {
                    item(
                        "run_interrupt_request",
                        request_run_id,
                        Some(OTHER_NODE_ID),
                        None,
                    )
                })
                .collect();
            let mut order_a = request_items.clone();
            order_a.push(target.clone());
            let mut order_b = vec![target.clone()];
            order_b.extend(request_items);
            for items in [order_a, order_b] {
                for indexed in [false, true] {
                    assert_eq!(
                        visible(indexed, &target, &runs, &attempts, &items),
                        expected,
                        "{name}"
                    );
                }
            }
        }
    }

    #[test]
    fn uses_the_last_duplicate_run_status() {
        let statuses: Vec<&str> = ORDINARY_STATUSES
            .iter()
            .chain(["queued"].iter())
            .copied()
            .collect();
        let mut cases: Vec<(Vec<&str>, bool, bool)> = Vec::new();
        for status in &statuses {
            cases.push((vec!["rolled_back", *status], *status != "queued", true));
            cases.push((vec!["cancelled", *status], *status != "queued", true));
            cases.push((vec![*status, "rolled_back"], false, false));
            cases.push((vec![*status, "cancelled"], false, true));
        }
        cases.push((vec!["rolled_back", "cancelled"], false, true));
        cases.push((vec!["cancelled", "rolled_back"], false, false));
        cases.push((
            vec!["rolled_back", "running", "cancelled", "completed"],
            true,
            true,
        ));
        for (statuses, expected_queued, expected_ordinary) in cases {
            let runs: Vec<TimelineRun> = statuses
                .iter()
                .map(|status| run(RUN_ID, status, None))
                .collect();
            let queued = item(
                "user_message",
                Some(RUN_ID),
                Some(NODE_ID),
                Some("queued_turn"),
            );
            let ordinary = item("assistant_message", Some(RUN_ID), Some(NODE_ID), None);
            let is_visible = create_orchestration_v2_turn_item_visibility(
                &runs,
                &[],
                &[queued.clone(), ordinary.clone()],
            );
            assert_eq!(is_visible(&queued), expected_queued, "{statuses:?}");
            assert_eq!(is_visible(&ordinary), expected_ordinary, "{statuses:?}");
        }
    }

    #[test]
    fn preserves_frozen_rows_and_reads_fresh_status_and_attempt_snapshots() {
        let result = item("run_interrupt_result", Some(RUN_ID), Some(NODE_ID), None);
        let queued = item(
            "user_message",
            Some(RUN_ID),
            Some(NODE_ID),
            Some("queued_turn"),
        );
        let items = vec![result.clone(), queued.clone()];
        let attempts = vec![attempt(RUN_ID, NODE_ID, "superseded")];
        let runs = vec![run(RUN_ID, "running", None)];
        let before_items = items.clone();
        let before_attempts = attempts.clone();
        let before_runs = runs.clone();
        let is_visible = create_orchestration_v2_turn_item_visibility(&runs, &attempts, &items);
        let visible: Vec<TimelineTurnItem> = items
            .iter()
            .filter(|row| is_visible(row))
            .cloned()
            .collect();
        assert_eq!(visible, vec![queued.clone()]);
        assert_eq!(items, before_items);
        assert_eq!(attempts, before_attempts);
        assert_eq!(runs, before_runs);

        let without_attempts = create_orchestration_v2_turn_item_visibility(&runs, &[], &items);
        let filtered: Vec<TimelineTurnItem> = items
            .iter()
            .filter(|row| without_attempts(row))
            .cloned()
            .collect();
        assert_eq!(filtered, items);

        let cancelled_runs = vec![run(RUN_ID, "cancelled", None)];
        let cancelled =
            create_orchestration_v2_turn_item_visibility(&cancelled_runs, &attempts, &items);
        let filtered: Vec<TimelineTurnItem> =
            items.iter().filter(|row| cancelled(row)).cloned().collect();
        assert!(filtered.is_empty());

        let mut with_request = items.clone();
        with_request.push(item("run_interrupt_request", Some(RUN_ID), None, None));
        let with_request_visible =
            create_orchestration_v2_turn_item_visibility(&runs, &attempts, &with_request);
        let filtered: Vec<TimelineTurnItem> = items
            .iter()
            .filter(|row| with_request_visible(row))
            .cloned()
            .collect();
        assert_eq!(filtered, items);
    }
}
