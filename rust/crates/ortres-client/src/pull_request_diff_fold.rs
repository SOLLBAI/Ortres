#![allow(dead_code)]

use std::collections::HashMap;

/// TS `"expanded" | "folded"`. TS `null` is `None` wherever `Option<DiffFoldOverride>` appears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffFoldOverride {
    Expanded,
    Folded,
}

/// TS `FileDiffFoldChoices`: file key → collapsed.
pub type FileDiffFoldChoices = HashMap<String, bool>;

pub fn is_file_diff_collapsed(
    file_key: &str,
    fold_override: Option<DiffFoldOverride>,
    choices: &FileDiffFoldChoices,
    viewed: bool,
) -> bool {
    match choices.get(file_key) {
        Some(&collapsed) => collapsed,
        None => match fold_override {
            None => viewed,
            Some(override_value) => override_value == DiffFoldOverride::Folded,
        },
    }
}

/// TS `withFileDiffFold`. `collapsed: None` is TS `undefined` (clear the choice).
/// Returns `true` when `choices` changed (TS returned a new map), `false` when TS returned the same map.
pub fn with_file_diff_fold(
    choices: &mut FileDiffFoldChoices,
    file_key: &str,
    collapsed: Option<bool>,
) -> bool {
    let current = choices.get(file_key).copied();
    if current == collapsed {
        return false;
    }
    match collapsed {
        None => {
            choices.remove(file_key);
        }
        Some(value) => {
            choices.insert(file_key.to_owned(), value);
        }
    }
    true
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiffFoldGroup {
    /// TS `override` (a reserved word in Rust).
    pub fold_override: Option<DiffFoldOverride>,
    pub choices: FileDiffFoldChoices,
}

/// `Default` is TS `EMPTY_PULL_REQUEST_DIFF_FOLDS`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestDiffFolds {
    pub source: DiffFoldGroup,
    pub test: DiffFoldGroup,
}

/// TS `withPullRequestDiffFold`: run `update` on the `test` group's choices when `test`, else
/// the `source` group's. `update` returns whether it changed anything; the result is that value.
pub fn with_pull_request_diff_fold(
    folds: &mut PullRequestDiffFolds,
    test: bool,
    update: impl FnOnce(&mut FileDiffFoldChoices) -> bool,
) -> bool {
    if test {
        update(&mut folds.test.choices)
    } else {
        update(&mut folds.source.choices)
    }
}

/// TS `foldAllPullRequestDiffs`. `hidden_tests_shown_keys: None` is TS `hiddenTests === null`;
/// `Some(keys)` is `hiddenTests.shownKeys`.
pub fn fold_all_pull_request_diffs(
    folds: &PullRequestDiffFolds,
    fold_override: DiffFoldOverride,
    hidden_tests_shown_keys: Option<&[String]>,
) -> PullRequestDiffFolds {
    let all = DiffFoldGroup {
        fold_override: Some(fold_override),
        choices: FileDiffFoldChoices::new(),
    };
    let Some(shown_keys) = hidden_tests_shown_keys else {
        return PullRequestDiffFolds {
            source: all.clone(),
            test: all,
        };
    };
    let mut test_choices = folds.test.choices.clone();
    let collapsed = Some(fold_override == DiffFoldOverride::Folded);
    for key in shown_keys {
        with_file_diff_fold(&mut test_choices, key, collapsed);
    }
    PullRequestDiffFolds {
        source: all,
        test: DiffFoldGroup {
            fold_override: folds.test.fold_override,
            choices: test_choices,
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn choices(entries: &[(&str, bool)]) -> FileDiffFoldChoices {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), *value))
            .collect()
    }

    fn collapsed(group: &DiffFoldGroup, key: &str, viewed: bool) -> bool {
        is_file_diff_collapsed(key, group.fold_override, &group.choices, viewed)
    }

    #[test]
    fn falls_back_to_viewed_when_there_is_no_choice_or_bulk_override() {
        let empty = FileDiffFoldChoices::new();
        assert!(!is_file_diff_collapsed("a.ts", None, &empty, false));
        assert!(is_file_diff_collapsed("a.ts", None, &empty, true));
        assert!(!is_file_diff_collapsed("a.ts", None, &empty, false));
    }

    #[test]
    fn individual_choices_win_over_viewed_state() {
        let overrides = choices(&[("a.ts", false), ("b.ts", true)]);
        assert!(!is_file_diff_collapsed("a.ts", None, &overrides, true));
        assert!(is_file_diff_collapsed("b.ts", None, &overrides, false));
        assert!(is_file_diff_collapsed("c.ts", None, &overrides, true));
        assert!(!is_file_diff_collapsed("d.ts", None, &overrides, false));
    }

    #[test]
    fn bulk_overrides_cover_unlisted_files_and_yield_to_exceptions() {
        let empty = FileDiffFoldChoices::new();
        assert!(!is_file_diff_collapsed(
            "a.ts",
            Some(DiffFoldOverride::Expanded),
            &empty,
            true
        ));
        assert!(is_file_diff_collapsed(
            "b.ts",
            Some(DiffFoldOverride::Folded),
            &empty,
            false
        ));
        assert!(!is_file_diff_collapsed(
            "c.ts",
            Some(DiffFoldOverride::Folded),
            &choices(&[("c.ts", false)]),
            true
        ));
        assert!(is_file_diff_collapsed(
            "d.ts",
            Some(DiffFoldOverride::Expanded),
            &choices(&[("d.ts", true)]),
            false
        ));
    }

    #[test]
    fn records_or_clears_a_choice_and_reports_whether_it_changed() {
        let mut map = FileDiffFoldChoices::new();
        assert!(with_file_diff_fold(&mut map, "a.ts", Some(true)));
        assert_eq!(map.get("a.ts"), Some(&true));
        assert!(!with_file_diff_fold(&mut map, "a.ts", Some(true)));
        assert!(with_file_diff_fold(&mut map, "a.ts", Some(false)));
        assert_eq!(map.get("a.ts"), Some(&false));
        assert!(with_file_diff_fold(&mut map, "a.ts", None));
        assert!(!map.contains_key("a.ts"));
        assert!(!with_file_diff_fold(&mut map, "x", None));
    }

    #[test]
    fn folds_all_files_for_each_override_and_hidden_tests_state() {
        for (override_value, tests_hidden) in [
            (DiffFoldOverride::Expanded, false),
            (DiffFoldOverride::Expanded, true),
            (DiffFoldOverride::Folded, false),
            (DiffFoldOverride::Folded, true),
        ] {
            let bulk = override_value == DiffFoldOverride::Folded;
            let mut folds = PullRequestDiffFolds::default();
            with_pull_request_diff_fold(&mut folds, false, |choices| {
                with_file_diff_fold(choices, "source", Some(!bulk))
            });
            with_pull_request_diff_fold(&mut folds, true, |choices| {
                with_file_diff_fold(choices, "hidden-test", Some(!bulk));
                with_file_diff_fold(choices, "revealed-test", Some(!bulk))
            });
            let shown = vec!["revealed-test".to_owned()];
            let next = fold_all_pull_request_diffs(
                &folds,
                override_value,
                if tests_hidden { Some(&shown) } else { None },
            );

            assert_eq!(collapsed(&next.source, "source", false), bulk);
            assert_eq!(collapsed(&next.source, "later-source", !bulk), bulk);
            assert_eq!(collapsed(&next.test, "revealed-test", false), bulk);
            assert_eq!(
                collapsed(&next.test, "hidden-test", false),
                if tests_hidden { !bulk } else { bulk }
            );
            assert_eq!(
                collapsed(&next.test, "later-test", !bulk),
                if tests_hidden { !bulk } else { bulk }
            );
        }
    }

    #[test]
    fn leaves_folds_untouched_when_the_update_reports_no_change() {
        let mut folds = PullRequestDiffFolds::default();
        with_file_diff_fold(&mut folds.source.choices, "source", Some(true));
        let before = folds.clone();
        let changed = with_pull_request_diff_fold(&mut folds, true, |_| false);
        assert!(!changed);
        assert_eq!(folds, before);
    }
}
