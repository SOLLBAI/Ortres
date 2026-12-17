/// `PULL_REQUEST_CHANGE_BATCH_LIMIT` from `packages/contracts/src/pullRequest.ts`.
pub const PULL_REQUEST_CHANGE_BATCH_LIMIT: usize = 25;

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionEntry<T> {
    pub item: T,
    pub selected: bool,
}

/// TS `SelectionDraft<T>`, a `Map` keyed by candidate. JS `Map` keeps insertion order, so this
/// is a `Vec` of `(key, entry)` in insertion order, with at most one entry per key.
/// `SelectionDraft::default()` is TS `emptySelection()`.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionDraft<T> {
    pub entries: Vec<(String, SelectionEntry<T>)>,
}

impl<T> Default for SelectionDraft<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T> SelectionDraft<T> {
    /// TS `Map.size`.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// TS `Map.get(key)`.
    pub fn get(&self, key: &str) -> Option<&SelectionEntry<T>> {
        self.entries
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, entry)| entry)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionChanges<T> {
    pub add: Vec<T>,
    pub remove: Vec<T>,
}

pub fn is_selected<T>(draft: &SelectionDraft<T>, key: &str, host_selected: bool) -> bool {
    draft.get(key).map_or(host_selected, |entry| entry.selected)
}

pub fn toggle_selection<T: Clone>(
    draft: &SelectionDraft<T>,
    key: &str,
    item: T,
    host_selected: bool,
) -> SelectionDraft<T> {
    let mut next = draft.clone();
    let selected = !is_selected(draft, key, host_selected);
    let entry = SelectionEntry { item, selected };
    if selected == host_selected {
        if let Some(index) = next
            .entries
            .iter()
            .position(|(entry_key, _)| entry_key == key)
        {
            next.entries.remove(index);
        }
    } else if let Some(index) = next
        .entries
        .iter()
        .position(|(entry_key, _)| entry_key == key)
    {
        if let Some(existing) = next.entries.get_mut(index) {
            existing.1 = entry;
        }
    } else {
        next.entries.push((key.to_string(), entry));
    }
    next
}

pub fn selection_changes<T: Clone>(
    draft: &SelectionDraft<T>,
    host_selected: impl Fn(&str, &T) -> bool,
) -> SelectionChanges<T> {
    let mut add = Vec::new();
    let mut remove = Vec::new();
    for (key, entry) in &draft.entries {
        if entry.selected == host_selected(key, &entry.item) {
            continue;
        }
        if entry.selected {
            add.push(entry.item.clone());
        } else {
            remove.push(entry.item.clone());
        }
    }
    SelectionChanges { add, remove }
}

pub fn change_batches<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    items
        .chunks(PULL_REQUEST_CHANGE_BATCH_LIMIT)
        .map(<[T]>::to_vec)
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn host_selected(key: &str) -> bool {
        key == "bug"
    }

    fn pick(draft: &SelectionDraft<String>, key: &str) -> SelectionDraft<String> {
        toggle_selection(draft, key, key.to_string(), host_selected(key))
    }

    #[test]
    fn collapses_several_picks_into_one_add_and_one_remove() {
        let mut draft = SelectionDraft::<String>::default();
        for key in ["docs", "bug", "feature", "chore", "chore"] {
            draft = pick(&draft, key);
        }
        assert!(!is_selected(&draft, "bug", true));
        assert!(is_selected(&draft, "docs", false));
        assert_eq!(
            selection_changes(&draft, |key, _| host_selected(key)),
            SelectionChanges {
                add: vec!["docs".to_string(), "feature".to_string()],
                remove: vec!["bug".to_string()],
            }
        );
    }

    #[test]
    fn sends_nothing_for_a_pick_toggled_back() {
        let draft = pick(&pick(&SelectionDraft::<String>::default(), "bug"), "bug");
        assert_eq!(draft.len(), 0);
        assert!(draft.is_empty());
        assert_eq!(
            selection_changes(&draft, |key, _| host_selected(key)),
            SelectionChanges {
                add: Vec::<String>::new(),
                remove: Vec::<String>::new(),
            }
        );
    }

    #[test]
    fn diffs_against_host_state_at_close_not_at_pick() {
        let draft = pick(&pick(&SelectionDraft::<String>::default(), "docs"), "bug");
        assert_eq!(
            selection_changes(&draft, |key, _| key == "docs"),
            SelectionChanges {
                add: Vec::<String>::new(),
                remove: Vec::<String>::new(),
            }
        );
    }

    #[test]
    fn splits_a_change_into_contract_batches() {
        let labels: Vec<String> = (0..26).map(|index| format!("label-{index}")).collect();
        let lengths: Vec<usize> = change_batches(&labels).iter().map(Vec::len).collect();
        assert_eq!(lengths, [25, 1]);
        assert_eq!(change_batches::<String>(&[]), Vec::<Vec<String>>::new());
    }

    #[test]
    fn preserves_insertion_order_and_replaces_or_removes_in_place() {
        let mut draft = SelectionDraft::<String>::default();
        draft = toggle_selection(&draft, "a", "a1".to_string(), false);
        draft = toggle_selection(&draft, "b", "b".to_string(), false);
        draft = toggle_selection(&draft, "a", "a2".to_string(), true);
        assert_eq!(
            draft.entries,
            vec![
                (
                    "a".to_string(),
                    SelectionEntry {
                        item: "a2".to_string(),
                        selected: false
                    }
                ),
                (
                    "b".to_string(),
                    SelectionEntry {
                        item: "b".to_string(),
                        selected: true
                    }
                ),
            ]
        );

        draft = toggle_selection(&draft, "c", "c".to_string(), true);
        draft = toggle_selection(&draft, "b", "b2".to_string(), false);
        assert_eq!(
            draft.entries,
            vec![
                (
                    "a".to_string(),
                    SelectionEntry {
                        item: "a2".to_string(),
                        selected: false
                    }
                ),
                (
                    "c".to_string(),
                    SelectionEntry {
                        item: "c".to_string(),
                        selected: false
                    }
                ),
            ]
        );
    }
}
