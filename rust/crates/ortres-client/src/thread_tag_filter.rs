//! Thread tag filter, ported from
//! `packages/client-runtime/src/state/threadTagFilter.ts`.

use std::collections::{HashMap, HashSet};

/// `threadKey`: `"<environment_id>\u{0}<thread_id>"`.
pub fn thread_key(environment_id: &str, thread_id: &str) -> String {
    format!("{environment_id}\u{0}{thread_id}")
}

fn is_listed_thread_lineage(lineage: &FilterableLineage) -> bool {
    lineage.relationship_to_parent.as_deref() != Some("subagent")
        && lineage.side_chat != Some(true)
        && lineage.workflow_step != Some(true)
}

/// `OrchestrationV2AppThreadLineage`, the fields read here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterableLineage {
    pub parent_thread_id: Option<String>,
    /// `relationshipToParent`: `Some("fork")`, `Some("subagent")` or `None`.
    pub relationship_to_parent: Option<String>,
    pub side_chat: Option<bool>,
    pub workflow_step: Option<bool>,
}

/// `ScopedThreadRef` (`delegatedFrom` carries one plus a title that is not read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedThreadRef {
    pub environment_id: String,
    pub thread_id: String,
}

/// TS `FilterableThread` = `Pick<OrchestrationV2ThreadShell, "id" | "lineage" | "tags" | "delegatedFrom">`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterableThread {
    pub id: String,
    pub lineage: FilterableLineage,
    pub tags: Option<Vec<String>>,
    pub delegated_from: Option<ScopedThreadRef>,
}

/// TS `TagFilteredEnvironment`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagFilteredEnvironment {
    pub environment_id: String,
    pub threads: Vec<FilterableThread>,
    /// `hiddenTags`: `None` while the filter is off.
    pub hidden_tags: Option<Vec<String>>,
}

/// The thread a subagent, side chat or delegated task takes its visibility from, if any.
pub fn visibility_parent_key(
    environment_id: &str,
    lineage: &FilterableLineage,
    delegated_from: Option<&ScopedThreadRef>,
) -> Option<String> {
    if !is_listed_thread_lineage(lineage)
        && let Some(parent_id) = lineage.parent_thread_id.as_deref()
    {
        return Some(thread_key(environment_id, parent_id));
    }
    delegated_from.map(|delegated| thread_key(&delegated.environment_id, &delegated.thread_id))
}

/// Keeps the rows that stay visible, in order. `row_id` reads a row's thread id.
pub fn visible_linked_threads<'a, R>(
    rows: &'a [R],
    row_id: impl Fn(&R) -> &str,
    environment_id: &str,
    loaded_thread_refs: &[ScopedThreadRef],
    hidden_keys: &HashSet<String>,
    hiding_anywhere: bool,
) -> Vec<&'a R> {
    if !hiding_anywhere && hidden_keys.is_empty() {
        return rows.iter().collect();
    }
    let loaded: HashSet<&str> = loaded_thread_refs
        .iter()
        .map(|thread_ref| thread_ref.thread_id.as_str())
        .collect();
    rows.iter()
        .filter(|row| {
            let id = row_id(row);
            if loaded.contains(id) {
                !hidden_keys.contains(&thread_key(environment_id, id))
            } else {
                !hiding_anywhere
            }
        })
        .collect()
}

fn has_hidden_tag(tags: Option<&[String]>, hidden_tags: Option<&[String]>) -> bool {
    hidden_tags.is_some_and(|hidden_tags| {
        hidden_tags
            .iter()
            .any(|tag| tags.is_some_and(|tags| tags.iter().any(|candidate| candidate == tag)))
    })
}

fn is_hidden(
    key: &str,
    already_hidden: &HashSet<String>,
    loaded_elsewhere: &HashSet<String>,
    hiding: bool,
    by_key: &HashMap<String, (&FilterableThread, &TagFilteredEnvironment)>,
    memo: &mut HashMap<String, bool>,
) -> bool {
    if already_hidden.contains(key) {
        return true;
    }
    if let Some(&known) = memo.get(key) {
        return known;
    }
    let Some((thread, environment)) = by_key.get(key) else {
        return false;
    };
    let parent_key = visibility_parent_key(
        &environment.environment_id,
        &thread.lineage,
        thread.delegated_from.as_ref(),
    );
    let follows_parent = parent_key
        .as_ref()
        .is_some_and(|parent| by_key.contains_key(parent) || already_hidden.contains(parent));
    if let Some(parent) = parent_key.as_ref()
        && !follows_parent
    {
        if loaded_elsewhere.contains(parent) {
            memo.insert(key.to_string(), false);
            return false;
        }
        if hiding {
            memo.insert(key.to_string(), true);
            return true;
        }
    }
    if !follows_parent {
        let hidden = has_hidden_tag(thread.tags.as_deref(), environment.hidden_tags.as_deref());
        memo.insert(key.to_string(), hidden);
        return hidden;
    }
    // Seed before following the parent so a malformed cycle ends visible.
    memo.insert(key.to_string(), false);
    let Some(parent) = parent_key.as_deref() else {
        return false;
    };
    let hidden = is_hidden(
        parent,
        already_hidden,
        loaded_elsewhere,
        hiding,
        by_key,
        memo,
    );
    memo.insert(key.to_string(), hidden);
    hidden
}

/// Keys of threads the tag filter hides. Children (subagents, side chats, delegated tasks) follow
/// their parent; while any environment hides tags, a child whose parent is not loaded stays hidden.
/// For a partial list such as an archive page, `already_hidden` and `loaded_elsewhere` give the
/// hidden and loaded keys of live threads, and `hiding_anywhere` the global flag.
pub fn hidden_thread_keys(
    environments: &[TagFilteredEnvironment],
    already_hidden: &HashSet<String>,
    loaded_elsewhere: &HashSet<String>,
    hiding_anywhere: Option<bool>,
) -> HashSet<String> {
    let hiding = hiding_anywhere.unwrap_or_else(|| {
        environments
            .iter()
            .any(|environment| environment.hidden_tags.is_some())
    });
    if already_hidden.is_empty() && !hiding {
        return HashSet::new();
    }

    let mut order = Vec::new();
    let mut by_key = HashMap::new();
    for environment in environments {
        for thread in &environment.threads {
            let key = thread_key(&environment.environment_id, &thread.id);
            if !by_key.contains_key(&key) {
                order.push(key.clone());
            }
            by_key.insert(key, (thread, environment));
        }
    }

    let mut memo = HashMap::new();
    let mut hidden = HashSet::new();
    for key in &order {
        if is_hidden(
            key,
            already_hidden,
            loaded_elsewhere,
            hiding,
            &by_key,
            &mut memo,
        ) {
            hidden.insert(key.clone());
        }
    }
    hidden
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const LOCAL: &str = "local";
    const LINKED: &str = "linked";

    fn thread(
        id: &str,
        tags: &[&str],
        parent: Option<(&str, &str)>,
        delegated_from: Option<(&str, &str)>,
    ) -> FilterableThread {
        FilterableThread {
            id: id.to_string(),
            lineage: FilterableLineage {
                parent_thread_id: parent.map(|(parent_id, _)| parent_id.to_string()),
                relationship_to_parent: parent.map(|(_, relationship)| relationship.to_string()),
                side_chat: None,
                workflow_step: None,
            },
            tags: Some(tags.iter().map(|tag| (*tag).to_string()).collect()),
            delegated_from: delegated_from.map(|(environment_id, thread_id)| ScopedThreadRef {
                environment_id: environment_id.to_string(),
                thread_id: thread_id.to_string(),
            }),
        }
    }

    fn local_threads() -> Vec<FilterableThread> {
        vec![
            thread("private", &["private"], None, None),
            thread("private-subagent", &[], Some(("private", "subagent")), None),
            thread("private-fork", &[], Some(("private", "fork")), None),
            thread("plain", &[], None, None),
            thread(
                "plain-private-side-chat",
                &["private"],
                Some(("plain", "subagent")),
                None,
            ),
        ]
    }

    fn linked_threads() -> Vec<FilterableThread> {
        vec![
            thread(
                "delegated-from-private",
                &[],
                None,
                Some((LOCAL, "private")),
            ),
            thread("linked-client", &["client"], None, None),
        ]
    }

    fn environment(
        environment_id: &str,
        threads: Vec<FilterableThread>,
        hidden_tags: Option<&[&str]>,
    ) -> TagFilteredEnvironment {
        TagFilteredEnvironment {
            environment_id: environment_id.to_string(),
            threads,
            hidden_tags: hidden_tags
                .map(|tags| tags.iter().map(|tag| (*tag).to_string()).collect()),
        }
    }

    fn local_env(hidden_tags: Option<&[&str]>) -> TagFilteredEnvironment {
        environment(LOCAL, local_threads(), hidden_tags)
    }

    fn linked_env(hidden_tags: Option<&[&str]>) -> TagFilteredEnvironment {
        environment(LINKED, linked_threads(), hidden_tags)
    }

    fn hidden_ids(local_tags: Option<&[&str]>, linked_tags: Option<&[&str]>) -> Vec<String> {
        let mut ids: Vec<String> = hidden_thread_keys(
            &[local_env(local_tags), linked_env(linked_tags)],
            &HashSet::new(),
            &HashSet::new(),
            None,
        )
        .into_iter()
        .collect();
        ids.sort();
        ids
    }

    fn sorted(mut values: Vec<String>) -> Vec<String> {
        values.sort();
        values
    }

    fn key(environment_id: &str, id: &str) -> String {
        thread_key(environment_id, id)
    }

    #[test]
    fn hides_nothing_while_every_filter_is_off() {
        assert_eq!(hidden_ids(None, None), Vec::<String>::new());
        assert_eq!(
            hidden_thread_keys(&[local_env(None)], &HashSet::new(), &HashSet::new(), None,),
            HashSet::new()
        );
    }

    #[test]
    fn hides_a_tagged_thread_with_its_subagents_and_linked_tasks_but_not_fork() {
        assert_eq!(
            hidden_ids(Some(&["private"]), None),
            sorted(vec![
                key(LOCAL, "private"),
                key(LOCAL, "private-subagent"),
                key(LINKED, "delegated-from-private"),
            ])
        );
    }

    #[test]
    fn judges_an_archive_page_against_live_hidden_parents() {
        let linked = linked_threads();
        let archived = hidden_thread_keys(
            &[environment(LINKED, vec![linked[0].clone()], None)],
            &HashSet::from([key(LOCAL, "private")]),
            &HashSet::new(),
            None,
        );
        assert_eq!(
            archived,
            HashSet::from([key(LINKED, "delegated-from-private")])
        );
    }

    #[test]
    fn hides_a_child_whose_parent_is_not_loaded_while_any_environment_hides_tags() {
        let orphan = thread("orphan-task", &[], None, Some((LOCAL, "archived")));
        let keys = |local_tags: Option<&[&str]>, linked_tags: Option<&[&str]>| {
            hidden_thread_keys(
                &[
                    environment(LOCAL, Vec::new(), local_tags),
                    environment(LINKED, vec![orphan.clone()], linked_tags),
                ],
                &HashSet::new(),
                &HashSet::new(),
                None,
            )
        };
        assert_eq!(
            keys(Some(&["private"]), None),
            HashSet::from([key(LINKED, "orphan-task")])
        );
        assert_eq!(
            keys(None, Some(&["client"])),
            HashSet::from([key(LINKED, "orphan-task")])
        );
        assert_eq!(keys(None, None), HashSet::new());
    }

    #[test]
    fn applies_each_environments_own_tags() {
        assert_eq!(
            hidden_ids(None, Some(&["client", "private"])),
            vec![key(LINKED, "linked-client")]
        );
    }

    #[test]
    fn judges_loaded_pr_rows_by_visibility_and_leaves_out_unloaded_rows_while_hiding() {
        let hidden = hidden_thread_keys(
            &[local_env(Some(&["private"]))],
            &HashSet::new(),
            &HashSet::new(),
            None,
        );
        let rows = vec![
            thread("private-subagent", &[], None, None),
            thread("plain-private-side-chat", &[], None, None),
            thread("off-shell", &[], None, None),
        ];
        let loaded: Vec<ScopedThreadRef> = local_threads()
            .into_iter()
            .map(|entry| ScopedThreadRef {
                environment_id: LOCAL.to_string(),
                thread_id: entry.id,
            })
            .collect();
        let visible = |hiding: bool| -> Vec<String> {
            visible_linked_threads(
                &rows,
                |row| row.id.as_str(),
                LOCAL,
                &loaded,
                &hidden,
                hiding,
            )
            .into_iter()
            .map(|row| row.id.clone())
            .collect()
        };
        assert_eq!(visible(true), vec!["plain-private-side-chat".to_string()]);
        let empty_hidden = HashSet::new();
        assert_eq!(
            visible_linked_threads(
                &rows,
                |row| row.id.as_str(),
                LOCAL,
                &loaded,
                &empty_hidden,
                true,
            )
            .into_iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>(),
            vec![
                "private-subagent".to_string(),
                "plain-private-side-chat".to_string(),
            ]
        );
        assert_eq!(
            visible_linked_threads(
                &rows,
                |row| row.id.as_str(),
                LOCAL,
                &loaded,
                &empty_hidden,
                false,
            )
            .into_iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>(),
            vec![
                "private-subagent".to_string(),
                "plain-private-side-chat".to_string(),
                "off-shell".to_string(),
            ]
        );
    }

    #[test]
    fn lets_a_live_hidden_parent_win_over_the_same_parent_being_loaded_elsewhere() {
        let parent_key = key(LOCAL, "private");
        let linked = linked_threads();
        let archived = hidden_thread_keys(
            &[environment(LINKED, vec![linked[0].clone()], None)],
            &HashSet::from([parent_key.clone()]),
            &HashSet::from([parent_key]),
            None,
        );
        assert_eq!(
            archived,
            HashSet::from([key(LINKED, "delegated-from-private")])
        );
    }

    #[test]
    fn malformed_cycles_end_visible() {
        for reversed in [false, true] {
            let a = thread("a", &["x"], Some(("b", "subagent")), None);
            let b = thread("b", &[], Some(("a", "subagent")), None);
            let threads = if reversed { vec![b, a] } else { vec![a, b] };
            let hidden = hidden_thread_keys(
                &[environment("e", threads, Some(&["x"]))],
                &HashSet::new(),
                &HashSet::new(),
                None,
            );
            assert_eq!(hidden, HashSet::new());
        }
    }

    #[test]
    fn side_chat_and_workflow_step_follow_the_parent() {
        let mut side_chat = thread("s", &[], Some(("p", "fork")), None);
        side_chat.lineage.side_chat = Some(true);
        let mut workflow_step = thread("w", &[], Some(("p", "fork")), None);
        workflow_step.lineage.relationship_to_parent = None;
        workflow_step.lineage.workflow_step = Some(true);
        let threads = vec![thread("p", &["x"], None, None), side_chat, workflow_step];
        let hidden = hidden_thread_keys(
            &[environment("e", threads, Some(&["x"]))],
            &HashSet::new(),
            &HashSet::new(),
            None,
        );
        assert_eq!(
            hidden,
            HashSet::from([key("e", "p"), key("e", "s"), key("e", "w")])
        );
    }

    #[test]
    fn missing_tags_hold_nothing() {
        let mut entry = thread("t", &[], None, None);
        entry.tags = None;
        let hidden = hidden_thread_keys(
            &[environment("e", vec![entry], Some(&["x"]))],
            &HashSet::new(),
            &HashSet::new(),
            None,
        );
        assert_eq!(hidden, HashSet::new());
    }

    #[test]
    fn visibility_parent_key_prefers_listed_parent_relationships() {
        let fork = FilterableLineage {
            parent_thread_id: Some("p".to_string()),
            relationship_to_parent: Some("fork".to_string()),
            side_chat: None,
            workflow_step: None,
        };
        let delegated = ScopedThreadRef {
            environment_id: "o".to_string(),
            thread_id: "q".to_string(),
        };
        assert_eq!(
            visibility_parent_key("e", &fork, Some(&delegated)),
            Some(key("o", "q"))
        );
        let subagent = FilterableLineage {
            parent_thread_id: Some("p".to_string()),
            relationship_to_parent: Some("subagent".to_string()),
            side_chat: None,
            workflow_step: None,
        };
        assert_eq!(
            visibility_parent_key("e", &subagent, None),
            Some(key("e", "p"))
        );
        let orphan_subagent = FilterableLineage {
            parent_thread_id: None,
            relationship_to_parent: Some("subagent".to_string()),
            side_chat: None,
            workflow_step: None,
        };
        assert_eq!(visibility_parent_key("e", &orphan_subagent, None), None);
    }

    #[test]
    fn loaded_elsewhere_wins_when_the_parent_is_not_hidden() {
        let child = thread("c", &[], None, Some(("e", "p")));
        let hidden = hidden_thread_keys(
            &[environment("l", vec![child], None)],
            &HashSet::new(),
            &HashSet::from([key("e", "p")]),
            Some(true),
        );
        assert_eq!(hidden, HashSet::new());
    }
}
