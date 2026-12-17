use std::collections::{HashMap, HashSet};

use crate::payload_scalars::iso_millis;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountRun {
    pub ordinal: i64,
    /// Canonical ISO text (`iso_time`), or `None`.
    pub rolled_back_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleCountState {
    pub thread_id: String,
    /// The thread's `createdAt`, canonical ISO text.
    pub created_at: String,
    /// `inheritedRunFork(thread)`: `Some((source thread id, run id))` when `forkedFrom.type` is
    /// `run` and `lineage.sideChat` is not `true`; else `None`.
    pub inherited_run_fork: Option<(String, String)>,
    /// `historyOrigin == "v1_import"`.
    pub v1_import: bool,
    pub item_count: i64,
    pub runless_item_count: i64,
    pub runs_by_id: HashMap<String, CountRun>,
    pub item_count_by_run_id: HashMap<String, i64>,
}

fn is_rolled_back_before_fork(rolled_back_at: Option<&str>, fork_created_at: &str) -> bool {
    let Some(rolled_back_at) = rolled_back_at else {
        return false;
    };
    match (iso_millis(rolled_back_at), iso_millis(fork_created_at)) {
        (Some(rolled_back), Some(fork_created)) => rolled_back < fork_created,
        _ => false,
    }
}

fn item_count_through_run(source: &VisibleCountState, run_id: &str, fork_created_at: &str) -> i64 {
    let Some(fork_run) = source.runs_by_id.get(run_id) else {
        return 0;
    };
    let fork_ordinal = fork_run.ordinal;
    let mut count = if source.v1_import {
        source.runless_item_count
    } else {
        0
    };
    for (item_run_id, item_count) in &source.item_count_by_run_id {
        let Some(item_run) = source.runs_by_id.get(item_run_id) else {
            continue;
        };
        if item_run.ordinal <= fork_ordinal
            && !is_rolled_back_before_fork(item_run.rolled_back_at.as_deref(), fork_created_at)
        {
            count = count.saturating_add(*item_count);
        }
    }
    count
}

/// `shellForkSourceIds`: the non-NULL values, each once, in first-seen order.
pub fn shell_fork_source_ids(forked_from_run_source_thread_ids: &[Option<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for value in forked_from_run_source_thread_ids.iter().flatten() {
        if seen.insert(value.clone()) {
            ids.push(value.clone());
        }
    }
    ids
}

fn visible_item_count_with_seen(
    thread_id: &str,
    states: &HashMap<String, VisibleCountState>,
    seen: &HashSet<String>,
) -> i64 {
    let Some(state) = states.get(thread_id) else {
        return 0;
    };
    let Some((source_thread_id, fork_run_id)) = &state.inherited_run_fork else {
        return state.item_count;
    };
    if seen.contains(&state.thread_id) {
        return state.item_count;
    }
    let Some(source_state) = states.get(source_thread_id) else {
        return state.item_count;
    };
    let inherited_prefix_count = if source_state.inherited_run_fork.is_some() {
        let mut next_seen = seen.clone();
        next_seen.insert(state.thread_id.clone());
        visible_item_count_with_seen(&source_state.thread_id, states, &next_seen)
            .saturating_sub(source_state.item_count)
    } else {
        0
    };
    let through = item_count_through_run(source_state, fork_run_id, &state.created_at);
    inherited_prefix_count
        .saturating_add(through)
        .saturating_add(1)
        .saturating_add(state.item_count)
}

/// `visibleItemCountForShell`; 0 when `thread_id` has no state.
pub fn visible_item_count(thread_id: &str, states: &HashMap<String, VisibleCountState>) -> i64 {
    visible_item_count_with_seen(thread_id, states, &HashSet::new())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const DEFAULT_CREATED_AT: &str = "2026-01-01T00:00:00.000Z";

    fn base(thread_id: &str, item_count: i64) -> VisibleCountState {
        VisibleCountState {
            thread_id: thread_id.to_owned(),
            created_at: DEFAULT_CREATED_AT.to_owned(),
            inherited_run_fork: None,
            v1_import: false,
            item_count,
            runless_item_count: 0,
            runs_by_id: HashMap::new(),
            item_count_by_run_id: HashMap::new(),
        }
    }

    fn add(
        state: &mut VisibleCountState,
        run_id: &str,
        ordinal: i64,
        rolled_back_at: Option<&str>,
        item_count: i64,
    ) {
        state.runs_by_id.insert(
            run_id.to_owned(),
            CountRun {
                ordinal,
                rolled_back_at: rolled_back_at.map(str::to_owned),
            },
        );
        state
            .item_count_by_run_id
            .insert(run_id.to_owned(), item_count);
    }

    fn fork(state: &mut VisibleCountState, source_thread_id: &str, run_id: &str) {
        state.inherited_run_fork = Some((source_thread_id.to_owned(), run_id.to_owned()));
    }

    fn world(states: Vec<VisibleCountState>) -> HashMap<String, VisibleCountState> {
        states
            .into_iter()
            .map(|state| (state.thread_id.clone(), state))
            .collect()
    }

    fn check(world: &HashMap<String, VisibleCountState>, expected: &[(&str, i64)]) {
        for (thread_id, count) in expected {
            assert_eq!(
                visible_item_count(thread_id, world),
                *count,
                "visible item count for {thread_id}"
            );
        }
    }

    #[test]
    fn counts_basic_forks_and_fallbacks() {
        let mut src = base("src", 9);
        src.runless_item_count = 2;
        add(&mut src, "r1", 1, None, 2);
        add(&mut src, "r2", 2, None, 3);
        add(&mut src, "r3", 3, None, 4);
        let mut f = base("f", 1);
        fork(&mut f, "src", "r2");
        let side = base("side", 5);
        let mut lost = base("lost", 4);
        fork(&mut lost, "missing", "r1");
        let mut badrun = base("badrun", 4);
        fork(&mut badrun, "src", "r9");
        let node = base("node", 4);
        let world = world(vec![src, f, side, lost, badrun, node]);
        check(
            &world,
            &[
                ("src", 9),
                ("f", 7),
                ("side", 5),
                ("lost", 4),
                ("badrun", 5),
                ("node", 4),
            ],
        );
    }

    #[test]
    fn includes_runless_items_for_v1_imports() {
        let mut src = base("src", 9);
        src.runless_item_count = 2;
        src.v1_import = true;
        add(&mut src, "r1", 1, None, 2);
        add(&mut src, "r2", 2, None, 3);
        let mut f = base("f", 1);
        fork(&mut f, "src", "r1");
        let world = world(vec![src, f]);
        check(&world, &[("src", 9), ("f", 6)]);
    }

    #[test]
    fn skips_runs_rolled_back_before_the_fork() {
        let mut src = base("src", 9);
        add(&mut src, "r1", 1, Some("2026-01-01T05:00:00.000Z"), 2);
        add(&mut src, "r2", 2, Some("2026-01-01T07:00:00.000Z"), 3);
        add(&mut src, "r3", 3, None, 4);
        let mut f = base("f", 0);
        f.created_at = "2026-01-01T06:00:00.000Z".to_owned();
        fork(&mut f, "src", "r3");
        let mut same = base("same", 0);
        same.created_at = "2026-01-01T05:00:00.000Z".to_owned();
        fork(&mut same, "src", "r3");
        let world = world(vec![src, f, same]);
        check(&world, &[("src", 9), ("f", 8), ("same", 10)]);
    }

    #[test]
    fn includes_the_prefix_inherited_through_a_fork_chain() {
        let mut a = base("a", 3);
        add(&mut a, "a1", 1, None, 2);
        add(&mut a, "a2", 2, None, 1);
        let mut b = base("b", 2);
        fork(&mut b, "a", "a1");
        add(&mut b, "b1", 1, None, 2);
        let mut c = base("c", 1);
        fork(&mut c, "b", "b1");
        let world = world(vec![a, b, c]);
        check(&world, &[("a", 3), ("b", 5), ("c", 7)]);
    }

    #[test]
    fn stops_the_prefix_walk_on_a_fork_cycle() {
        let mut x = base("x", 2);
        fork(&mut x, "y", "y1");
        add(&mut x, "x1", 1, None, 2);
        let mut y = base("y", 3);
        fork(&mut y, "x", "x1");
        add(&mut y, "y1", 1, None, 3);
        let world = world(vec![x, y]);
        check(&world, &[("x", 9), ("y", 10)]);
    }

    #[test]
    fn returns_zero_for_unknown_threads() {
        let world = world(vec![base("a", 3)]);
        assert_eq!(visible_item_count("nobody", &world), 0);
    }

    #[test]
    fn lists_unique_fork_source_ids_in_first_seen_order() {
        assert_eq!(
            shell_fork_source_ids(&[
                None,
                Some("a".to_owned()),
                Some("b".to_owned()),
                Some("a".to_owned()),
            ]),
            vec!["a".to_owned(), "b".to_owned()]
        );
    }
}
