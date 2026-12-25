#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};

pub const MAX_TRACKED_LISTS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedListDelta<Entry, Removed> {
    pub version: i64,
    pub reset: bool,
    pub added: Vec<Entry>,
    pub updated: Vec<Entry>,
    pub removed: Vec<Removed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedListSnapshot<Entry, Removed> {
    pub version: i64,
    pub not_modified: bool,
    /// Full rows for a first read or a reset; empty when the caller already holds them.
    pub entries: Vec<Entry>,
    pub delta: TrackedListDelta<Entry, Removed>,
}

#[derive(Debug, Clone)]
struct Snapshot<Entry, Removed> {
    version: i64,
    entries: HashMap<String, (Entry, Removed)>,
    order: Vec<String>,
}

/// `ListDeltaTracker`: compares successive reads of one list and answers with only what changed.
pub struct ListDeltaTracker<Entry, Removed> {
    /// Least recently read first, so the oldest key is the one evicted.
    current: Vec<(String, Snapshot<Entry, Removed>)>,
    history: HashMap<String, BTreeMap<i64, Snapshot<Entry, Removed>>>,
    key_of: Box<dyn Fn(&Entry) -> String + Send + Sync>,
    removed_of: Box<dyn Fn(&Entry) -> Removed + Send + Sync>,
    fingerprint_of: Box<dyn Fn(&Entry) -> String + Send + Sync>,
    history_size: usize,
    last_version: i64,
}

impl<Entry: Clone, Removed: Clone> ListDeltaTracker<Entry, Removed> {
    /// TypeScript's constructor parameters, in the same order.
    pub fn new(
        key_of: impl Fn(&Entry) -> String + Send + Sync + 'static,
        removed_of: impl Fn(&Entry) -> Removed + Send + Sync + 'static,
        version_base: i64,
        fingerprint_of: impl Fn(&Entry) -> String + Send + Sync + 'static,
        history_size: usize,
    ) -> Self {
        Self {
            current: Vec::new(),
            history: HashMap::new(),
            key_of: Box::new(key_of),
            removed_of: Box::new(removed_of),
            fingerprint_of: Box::new(fingerprint_of),
            history_size,
            last_version: version_base,
        }
    }

    fn snapshot(&self, version: i64, entries: &[Entry]) -> Snapshot<Entry, Removed> {
        let mut by_key: HashMap<String, (Entry, Removed)> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for entry in entries {
            let key = (self.key_of)(entry);
            if !by_key.contains_key(&key) {
                order.push(key.clone());
            }
            by_key.insert(key, (entry.clone(), (self.removed_of)(entry)));
        }
        Snapshot {
            version,
            entries: by_key,
            order,
        }
    }

    fn delta_between(
        &self,
        version: i64,
        from: Option<&Snapshot<Entry, Removed>>,
        to: &Snapshot<Entry, Removed>,
    ) -> TrackedListDelta<Entry, Removed> {
        let Some(from) = from else {
            let mut added = Vec::with_capacity(to.order.len());
            for key in &to.order {
                if let Some((entry, _)) = to.entries.get(key) {
                    added.push(entry.clone());
                }
            }
            return TrackedListDelta {
                version,
                reset: true,
                added,
                updated: Vec::new(),
                removed: Vec::new(),
            };
        };
        let mut added = Vec::new();
        let mut updated = Vec::new();
        for key in &to.order {
            let Some((next_entry, _)) = to.entries.get(key) else {
                continue;
            };
            match from.entries.get(key) {
                None => added.push(next_entry.clone()),
                Some((previous_entry, _)) => {
                    if (self.fingerprint_of)(previous_entry) != (self.fingerprint_of)(next_entry) {
                        updated.push(next_entry.clone());
                    }
                }
            }
        }
        let mut removed = Vec::new();
        for key in &from.order {
            if !to.entries.contains_key(key)
                && let Some((_, removed_entry)) = from.entries.get(key)
            {
                removed.push(removed_entry.clone());
            }
        }
        TrackedListDelta {
            version,
            reset: false,
            added,
            updated,
            removed,
        }
    }

    pub fn observe(
        &mut self,
        key: &str,
        entries: &[Entry],
        since: Option<i64>,
    ) -> TrackedListSnapshot<Entry, Removed> {
        let previous = self
            .current
            .iter()
            .position(|(candidate, _)| candidate == key)
            .map(|index| self.current.remove(index).1);
        if let Some(previous) = &previous {
            self.current.push((key.to_owned(), previous.clone()));
        }

        let next = self.snapshot(self.last_version + 1, entries);
        let changes = self.delta_between(next.version, previous.as_ref(), &next);
        let changed = previous.is_none()
            || !changes.added.is_empty()
            || !changes.updated.is_empty()
            || !changes.removed.is_empty();

        if let Some(previous) = previous
            && !changed
        {
            let version = previous.version;
            let Some(since) = since else {
                return TrackedListSnapshot {
                    version,
                    not_modified: false,
                    entries: entries.to_vec(),
                    delta: TrackedListDelta {
                        version,
                        reset: true,
                        added: entries.to_vec(),
                        updated: Vec::new(),
                        removed: Vec::new(),
                    },
                };
            };
            if since == version {
                return TrackedListSnapshot {
                    version,
                    not_modified: true,
                    entries: Vec::new(),
                    delta: TrackedListDelta {
                        version,
                        reset: false,
                        added: Vec::new(),
                        updated: Vec::new(),
                        removed: Vec::new(),
                    },
                };
            }
            let from = self
                .history
                .get(key)
                .and_then(|versions| versions.get(&since));
            let Some(from) = from else {
                return TrackedListSnapshot {
                    version,
                    not_modified: false,
                    entries: entries.to_vec(),
                    delta: TrackedListDelta {
                        version,
                        reset: true,
                        added: entries.to_vec(),
                        updated: Vec::new(),
                        removed: Vec::new(),
                    },
                };
            };
            let delta = self.delta_between(version, Some(from), &previous);
            let full_entries = if delta.reset {
                entries.to_vec()
            } else {
                Vec::new()
            };
            return TrackedListSnapshot {
                version,
                not_modified: false,
                entries: full_entries,
                delta,
            };
        }

        let version = self.last_version + 1;
        self.last_version = version;
        // The key was moved to the most-recent end above; its new snapshot replaces the old one.
        if let Some(slot) = self
            .current
            .iter_mut()
            .find(|(candidate, _)| candidate == key)
        {
            slot.1 = next.clone();
        } else {
            self.current.push((key.to_owned(), next.clone()));
        }
        let evicted: Vec<String> = if self.current.len() > MAX_TRACKED_LISTS {
            self.current
                .drain(..self.current.len() - MAX_TRACKED_LISTS)
                .map(|(key, _)| key)
                .collect()
        } else {
            Vec::new()
        };
        for evicted in evicted {
            self.history.remove(&evicted);
        }

        let mut versions = self.history.remove(key).unwrap_or_default();
        versions.insert(version, next.clone());
        if self.history_size > 0 {
            while versions.len() > self.history_size {
                if versions.pop_first().is_none() {
                    break;
                }
            }
        }
        let from = since.and_then(|since| versions.get(&since).cloned());
        self.history.insert(key.to_owned(), versions);

        let delta = self.delta_between(version, from.as_ref(), &next);
        let full_entries = if delta.reset {
            entries.to_vec()
        } else {
            Vec::new()
        };
        TrackedListSnapshot {
            version,
            not_modified: false,
            entries: full_entries,
            delta,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Row {
        id: String,
        value: String,
    }

    fn rows(entries: &[(&str, &str)]) -> Vec<Row> {
        entries
            .iter()
            .map(|(id, value)| Row {
                id: (*id).to_owned(),
                value: (*value).to_owned(),
            })
            .collect()
    }

    fn tracker(version_base: i64) -> ListDeltaTracker<Row, String> {
        ListDeltaTracker::new(
            |row: &Row| row.id.clone(),
            |row: &Row| row.id.clone(),
            version_base,
            |row: &Row| row.value.clone(),
            8,
        )
    }

    #[test]
    fn answers_a_first_read_in_full_and_names_it_version_1() {
        let mut deltas = tracker(0);
        let first = deltas.observe("list", &rows(&[("a", "one")]), None);
        assert_eq!(first.version, 1);
        assert_eq!(first.entries, rows(&[("a", "one")]));
        assert_eq!(first.delta.version, 1);
        assert!(first.delta.reset);
        assert_eq!(first.delta.added, rows(&[("a", "one")]));
    }

    #[test]
    fn answers_an_unchanged_poll_with_no_rows() {
        let mut deltas = tracker(0);
        deltas.observe("list", &rows(&[("a", "one")]), None);
        let same = deltas.observe("list", &rows(&[("a", "one")]), Some(1));
        assert!(same.not_modified);
        assert_eq!(same.entries, Vec::<Row>::new());
        assert_eq!(same.delta.version, 1);
        assert!(!same.delta.reset);
        assert_eq!(same.delta.added, Vec::<Row>::new());
        assert_eq!(same.delta.updated, Vec::<Row>::new());
    }

    #[test]
    fn sends_only_the_rows_that_changed() {
        let mut deltas = tracker(0);
        deltas.observe("list", &rows(&[("a", "one"), ("b", "two")]), None);
        let next = deltas.observe(
            "list",
            &rows(&[("a", "one"), ("b", "changed"), ("c", "three")]),
            Some(1),
        );
        assert_eq!(next.version, 2);
        assert_eq!(next.entries, Vec::<Row>::new());
        assert_eq!(next.delta.added, rows(&[("c", "three")]));
        assert_eq!(next.delta.updated, rows(&[("b", "changed")]));
        assert_eq!(next.delta.removed, Vec::<String>::new());
    }

    #[test]
    fn names_removed_rows_and_resets_a_caller_that_fell_out_of_history() {
        let mut deltas = ListDeltaTracker::<Row, String>::new(
            |row: &Row| row.id.clone(),
            |row: &Row| row.id.clone(),
            0,
            |row: &Row| row.value.clone(),
            1,
        );
        deltas.observe("list", &rows(&[("a", "one")]), None);
        deltas.observe("list", &rows(&[("b", "two")]), Some(1));
        let stale = deltas.observe("list", &rows(&[("b", "two")]), Some(1));
        assert!(stale.delta.reset);
        assert_eq!(stale.entries, rows(&[("b", "two")]));
        let current = deltas.observe("list", &rows(&[("b", "two")]), Some(2));
        assert!(current.not_modified);
    }

    #[test]
    fn resets_a_caller_holding_a_version_from_before_a_restart() {
        let held = tracker(0)
            .observe("list", &rows(&[("a", "one")]), None)
            .version;
        let rows = rows(&[("b", "two")]);

        let mut restarted = tracker(1_000);
        let first_read = restarted.observe("list", &rows, Some(held));
        assert!(first_read.delta.reset);
        assert_eq!(first_read.entries, rows);

        let mut after_other_reader = tracker(1_000);
        after_other_reader.observe("list", &rows, None);
        let later_read = after_other_reader.observe("list", &rows, Some(held));
        assert!(!later_read.not_modified);
        assert!(later_read.delta.reset);
        assert_eq!(later_read.entries, rows);
    }

    #[test]
    fn forgets_the_least_recently_read_lists_and_resets_their_callers() {
        let mut deltas = tracker(0);
        let rows = rows(&[("a", "one")]);
        let evicted = deltas.observe("evicted", &rows, None).version;
        let polled = deltas.observe("polled", &rows, None).version;
        for search in 0..100 {
            deltas.observe(&format!("search {search}"), &rows, None);
            assert!(deltas.observe("polled", &rows, Some(polled)).not_modified);
        }
        let stale = deltas.observe("evicted", &rows, Some(evicted));
        assert!(stale.delta.reset);
        assert_eq!(stale.entries, rows);
    }

    #[test]
    fn keeps_history_when_history_size_is_zero() {
        let mut deltas = ListDeltaTracker::<Row, String>::new(
            |row: &Row| row.id.clone(),
            |row: &Row| row.id.clone(),
            0,
            |row: &Row| row.value.clone(),
            0,
        );
        deltas.observe("list", &rows(&[("a", "one")]), None);
        let changed = deltas.observe("list", &rows(&[("b", "two")]), None);
        assert_eq!(changed.version, 2);
        let known = deltas.observe("list", &rows(&[("b", "two")]), Some(1));
        assert!(!known.delta.reset);
        assert_eq!(known.entries, Vec::<Row>::new());
        assert_eq!(known.delta.added, rows(&[("b", "two")]));
        assert_eq!(known.delta.removed, vec!["a".to_string()]);
    }
}
