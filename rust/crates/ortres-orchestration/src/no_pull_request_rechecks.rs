#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/noPullRequestRechecks.ts`.

use std::collections::{HashMap, HashSet};

pub const RECHECK_MIN_MS: i64 = 30 * 60 * 1_000;
pub const RECHECK_MAX_MS: i64 = 24 * 60 * 60 * 1_000;
pub const RECHECK_IDLE_DIVISOR: i64 = 12;
pub const RECHECKS_PER_SWEEP: usize = 4;

#[derive(Debug, Clone, PartialEq)]
struct RecheckRead {
    read_at_ms: f64,
    found: bool,
}

/// A branch passed to `select`: `{ key, activityAtMs }`.
#[derive(Debug, Clone, PartialEq)]
pub struct BranchActivity {
    pub key: String,
    pub activity_at_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct DueBranch {
    key: String,
    activity_at_ms: f64,
    read_at_ms: f64,
}

/// The object returned by `makeNoPullRequestRechecks`.
#[derive(Debug, Clone, Default)]
pub struct NoPullRequestRechecks {
    reads: HashMap<String, RecheckRead>,
}

/// `makeNoPullRequestRechecks`.
pub fn make_no_pull_request_rechecks() -> NoPullRequestRechecks {
    NoPullRequestRechecks {
        reads: HashMap::new(),
    }
}

impl NoPullRequestRechecks {
    /// `select(nowMs, branches)`.
    pub fn select(&mut self, now_ms: f64, branches: &[BranchActivity]) -> HashSet<String> {
        let mut selected = HashSet::new();
        let mut due: Vec<DueBranch> = Vec::new();
        for branch in branches {
            let read = self.reads.get(&branch.key);
            if read.is_some_and(|read| read.found) {
                selected.insert(branch.key.clone());
                continue;
            }
            let delay_ms = ((now_ms - branch.activity_at_ms) / RECHECK_IDLE_DIVISOR as f64)
                .max(RECHECK_MIN_MS as f64)
                .min(RECHECK_MAX_MS as f64);
            if let Some(read) = read
                && now_ms - read.read_at_ms < delay_ms
            {
                continue;
            }
            due.push(DueBranch {
                key: branch.key.clone(),
                activity_at_ms: branch.activity_at_ms,
                read_at_ms: read.map_or(f64::NEG_INFINITY, |read| read.read_at_ms),
            });
        }
        due.sort_by(|left, right| {
            if left.read_at_ms == right.read_at_ms {
                right
                    .activity_at_ms
                    .partial_cmp(&left.activity_at_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
            } else {
                left.read_at_ms
                    .partial_cmp(&right.read_at_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }
        });
        // Stamped before the lookup, so one that keeps failing cannot hold a place in every sweep.
        for branch in due.iter().take(RECHECKS_PER_SWEEP) {
            selected.insert(branch.key.clone());
            self.reads.insert(
                branch.key.clone(),
                RecheckRead {
                    read_at_ms: now_ms,
                    found: false,
                },
            );
        }
        selected
    }

    /// `record(key, nowMs, found)`.
    pub fn record(&mut self, key: &str, now_ms: f64, found: bool) {
        self.reads.insert(
            key.to_string(),
            RecheckRead {
                read_at_ms: now_ms,
                found,
            },
        );
    }

    /// `retain(keys)` where TS `keys.has(key)` maps to `has_key(key)`.
    pub fn retain(&mut self, has_key: impl Fn(&str) -> bool) {
        self.reads.retain(|key, _| has_key(key));
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn branch(key: &str, activity_at_ms: f64) -> BranchActivity {
        BranchActivity {
            key: key.to_string(),
            activity_at_ms,
        }
    }

    fn keys(selected: &HashSet<String>) -> Vec<String> {
        let mut keys: Vec<String> = selected.iter().cloned().collect();
        keys.sort();
        keys
    }

    #[test]
    fn found_branches_are_always_selected_and_do_not_take_a_due_slot() {
        let mut rechecks = make_no_pull_request_rechecks();
        rechecks.record("has-pr", 0.0, true);
        let branches = vec![
            branch("has-pr", 0.0),
            branch("a", 0.0),
            branch("b", 0.0),
            branch("c", 0.0),
            branch("d", 0.0),
            branch("e", 0.0),
        ];
        let selected = rechecks.select(1_000_000.0, &branches);
        assert_eq!(selected.len(), 5);
        assert!(selected.contains("has-pr"));
    }

    #[test]
    fn unseen_branches_are_due_and_ordered_by_activity_then_limited_to_four() {
        let mut rechecks = make_no_pull_request_rechecks();
        let branches = vec![
            branch("older", 100.0),
            branch("newest", 500.0),
            branch("middle", 300.0),
            branch("lowest", 50.0),
            branch("second", 400.0),
        ];
        let selected = rechecks.select(0.0, &branches);
        assert_eq!(keys(&selected), ["middle", "newest", "older", "second"]);
        assert!(!selected.contains("lowest"));

        let second_select = rechecks.select(0.0, &branches);
        assert_eq!(keys(&second_select), ["lowest"]);
    }

    #[test]
    fn minimum_delay_skips_until_then_selects_on_boundary() {
        let mut rechecks = make_no_pull_request_rechecks();
        let branches = vec![branch("idle", 0.0)];
        rechecks.record("idle", 1_000.0, false);
        let before = rechecks.select(1_000.0 + RECHECK_MIN_MS as f64 - 1.0, &branches);
        assert!(before.is_empty());
        let at = rechecks.select(1_000.0 + RECHECK_MIN_MS as f64, &branches);
        assert!(at.contains("idle"));
    }

    #[test]
    fn maximum_delay_is_capped_for_long_idle_branches() {
        let mut rechecks = make_no_pull_request_rechecks();
        let now_ms = (RECHECK_IDLE_DIVISOR * RECHECK_MAX_MS) as f64;
        let branches = vec![branch("old", 0.0)];
        rechecks.record("old", now_ms - RECHECK_MAX_MS as f64 + 1.0, false);
        let before = rechecks.select(now_ms, &branches);
        assert!(before.is_empty());
        rechecks.record("old", now_ms - RECHECK_MAX_MS as f64, false);
        let at = rechecks.select(now_ms, &branches);
        assert!(at.contains("old"));
    }

    #[test]
    fn idle_delay_is_activity_difference_divided_by_twelve_between_the_clamps() {
        let now_ms = 72_000_000.0_f64;
        // activity 0, now 72,000,000 ms => 6,000,000 ms delay (between 30 min and 24 h).
        let branches = vec![branch("mid", 0.0)];
        let mut skipped = make_no_pull_request_rechecks();
        skipped.record("mid", now_ms - 5_000_000.0, false);
        assert!(skipped.select(now_ms, &branches).is_empty());

        let mut due = make_no_pull_request_rechecks();
        due.record("mid", now_ms - 6_000_000.0, false);
        assert!(due.select(now_ms, &branches).contains("mid"));
    }

    #[test]
    fn negative_delay_uses_minimum_and_ties_sort_by_activity_descending() {
        let mut rechecks = make_no_pull_request_rechecks();
        // Future activity produces a negative delay, clamped to the minimum.
        let future = vec![branch("future", 10_000.0)];
        rechecks.record("future", 1_000.0, false);
        assert!(
            rechecks
                .select(1_000.0 + RECHECK_MIN_MS as f64 - 1.0, &future)
                .is_empty()
        );
        assert!(
            rechecks
                .select(1_000.0 + RECHECK_MIN_MS as f64, &future)
                .contains("future")
        );

        let mut tied = make_no_pull_request_rechecks();
        tied.record("a", 100.0, false);
        tied.record("b", 100.0, false);
        let branches = vec![branch("a", 50.0), branch("b", 90.0)];
        let selected = tied.select(100.0 + RECHECK_MIN_MS as f64, &branches);
        assert!(selected.contains("a"));
        assert!(selected.contains("b"));
    }

    #[test]
    fn select_stamps_read_at_and_record_updates_found_and_time() {
        let mut rechecks = make_no_pull_request_rechecks();
        let branches = vec![branch("x", 0.0)];
        let first = rechecks.select(500.0, &branches);
        assert!(first.contains("x"));
        assert!(
            rechecks
                .select(500.0 + RECHECK_MIN_MS as f64 - 1.0, &branches)
                .is_empty()
        );

        rechecks.record("x", 600.0, true);
        let found = rechecks.select(0.0, &branches);
        assert!(found.contains("x"));
        rechecks.record("x", 700.0, false);
        assert!(
            rechecks
                .select(700.0 + RECHECK_MIN_MS as f64 - 1.0, &branches)
                .is_empty()
        );
        assert!(
            rechecks
                .select(700.0 + RECHECK_MIN_MS as f64, &branches)
                .contains("x")
        );
    }

    #[test]
    fn retain_drops_keys_not_has_and_removed_keys_become_unseen() {
        let mut rechecks = make_no_pull_request_rechecks();
        rechecks.record("keep", 0.0, true);
        rechecks.record("drop", 0.0, true);
        let keep = HashSet::from(["keep".to_string()]);
        rechecks.retain(|key| keep.contains(key));
        let branches = vec![branch("keep", 0.0), branch("drop", 0.0)];
        let selected = rechecks.select(1.0, &branches);
        assert!(selected.contains("keep"));
        assert!(selected.contains("drop"));
    }
}
