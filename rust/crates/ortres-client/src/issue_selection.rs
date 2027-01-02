use std::collections::HashSet;
use std::rc::Rc;

use crate::pull_request_selection::{SelectionChanges, SelectionDraft, selection_changes};

/// `IssueLabelCandidate` (only `name` is read; keep the others for callers).
#[derive(Debug, Clone, PartialEq)]
pub struct IssueLabelCandidate {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

/// `IssueAssigneeCandidate`.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueAssigneeCandidate {
    pub login: String,
    pub id: String,
    pub name: Option<String>,
    /// TS `avatarUrl`.
    pub avatar_url: Option<String>,
}

/// `IssueLabelUpdate` with the replacement set older servers read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueLabelWrite {
    pub values: Vec<String>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

/// One person in an `assigneeChanges.add`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueAssigneeAdd {
    pub id: String,
    pub login: String,
}

/// `IssueAssigneeUpdate` with the replacement set older servers read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueAssigneeWrite {
    pub values: Vec<String>,
    pub add: Vec<IssueAssigneeAdd>,
    pub remove: Vec<String>,
}

fn label_pick_changes(
    detail_label_names: &[String],
    draft: &SelectionDraft<IssueLabelCandidate>,
) -> SelectionChanges<IssueLabelCandidate> {
    selection_changes(draft, |name, _| {
        detail_label_names
            .iter()
            .any(|detail_name| detail_name == name)
    })
}

fn labels_after_changes(
    detail_label_names: &[String],
    changes: &SelectionChanges<IssueLabelCandidate>,
) -> Vec<String> {
    let removed: HashSet<&str> = changes
        .remove
        .iter()
        .map(|label| label.name.as_str())
        .collect();
    let mut result: Vec<String> = detail_label_names
        .iter()
        .filter(|name| !removed.contains(name.as_str()))
        .cloned()
        .collect();
    result.extend(changes.add.iter().map(|label| label.name.clone()));
    result
}

/// `detail_label_names` is `detail.labels.map((label) => label.name)`.
pub fn issue_labels_after_picks(
    detail_label_names: &[String],
    draft: &SelectionDraft<IssueLabelCandidate>,
) -> Option<Vec<String>> {
    let changes = label_pick_changes(detail_label_names, draft);
    if changes.add.is_empty() && changes.remove.is_empty() {
        return None;
    }
    Some(labels_after_changes(detail_label_names, &changes))
}

/// `issueLabelUpdate`: the set to fall back to plus the changes the server applies to the issue's
/// current labels.
pub fn issue_label_write(
    detail_label_names: &[String],
    draft: &SelectionDraft<IssueLabelCandidate>,
) -> Option<IssueLabelWrite> {
    let changes = label_pick_changes(detail_label_names, draft);
    if changes.add.is_empty() && changes.remove.is_empty() {
        return None;
    }
    Some(IssueLabelWrite {
        values: labels_after_changes(detail_label_names, &changes),
        add: changes.add.iter().map(|label| label.name.clone()).collect(),
        remove: changes
            .remove
            .iter()
            .map(|label| label.name.clone())
            .collect(),
    })
}

/// `assignee_logins` is `detail.assignees.map((actor) => actor.login)`. `diff` is the display
/// label of an assignee row.
pub fn issue_assignee_held(assignee_logins: &[String], candidate: &IssueAssigneeCandidate) -> bool {
    let login = candidate.login.to_lowercase();
    assignee_logins
        .iter()
        .any(|assignee| assignee.to_lowercase() == login)
}

fn assignee_pick_changes(
    assignee_logins: &[String],
    draft: &SelectionDraft<IssueAssigneeCandidate>,
) -> SelectionChanges<IssueAssigneeCandidate> {
    selection_changes(draft, |_, candidate| {
        issue_assignee_held(assignee_logins, candidate)
    })
}

fn assignees_after_changes(
    assignee_logins: &[String],
    changes: &SelectionChanges<IssueAssigneeCandidate>,
) -> Vec<String> {
    let removed: HashSet<String> = changes
        .remove
        .iter()
        .map(|candidate| candidate.login.to_lowercase())
        .collect();
    let mut result: Vec<String> = assignee_logins
        .iter()
        .filter(|login| !removed.contains(&login.to_lowercase()))
        .cloned()
        .collect();
    result.extend(changes.add.iter().map(|candidate| candidate.id.clone()));
    result
}

pub fn issue_assignees_after_picks(
    assignee_logins: &[String],
    draft: &SelectionDraft<IssueAssigneeCandidate>,
) -> Option<Vec<String>> {
    let changes = assignee_pick_changes(assignee_logins, draft);
    if changes.add.is_empty() && changes.remove.is_empty() {
        return None;
    }
    Some(assignees_after_changes(assignee_logins, &changes))
}

/// `issueAssigneeUpdate`: the set to fall back to plus the changes the server applies to the
/// issue's current assignees.
pub fn issue_assignee_write(
    assignee_logins: &[String],
    draft: &SelectionDraft<IssueAssigneeCandidate>,
) -> Option<IssueAssigneeWrite> {
    let changes = assignee_pick_changes(assignee_logins, draft);
    if changes.add.is_empty() && changes.remove.is_empty() {
        return None;
    }
    Some(IssueAssigneeWrite {
        values: assignees_after_changes(assignee_logins, &changes),
        add: changes
            .add
            .iter()
            .map(|candidate| IssueAssigneeAdd {
                id: candidate.id.clone(),
                login: candidate.login.clone(),
            })
            .collect(),
        remove: changes
            .remove
            .iter()
            .map(|candidate| candidate.login.clone())
            .collect(),
    })
}

/// TS `IssuePicks<T>`. `D` is the issue detail type; only its identity is used.
#[derive(Debug)]
pub struct IssuePicks<T, D> {
    pub basis: Option<Rc<D>>,
    pub draft: Rc<SelectionDraft<T>>,
    pub written: Option<Rc<Vec<String>>>,
}

impl<T, D> Clone for IssuePicks<T, D> {
    fn clone(&self) -> Self {
        Self {
            basis: self.basis.clone(),
            draft: self.draft.clone(),
            written: self.written.clone(),
        }
    }
}

pub fn no_issue_picks<T, D>() -> IssuePicks<T, D> {
    IssuePicks {
        basis: None,
        draft: Rc::new(SelectionDraft::default()),
        written: None,
    }
}

/// Returns a clone of `picks` (same `Rc`s) when `basis` is `detail`.
pub fn issue_picks_for<T, D>(
    picks: &IssuePicks<T, D>,
    detail: &Rc<D>,
    open: bool,
) -> IssuePicks<T, D> {
    if let Some(basis) = &picks.basis
        && Rc::ptr_eq(basis, detail)
    {
        return picks.clone();
    }
    IssuePicks {
        basis: Some(detail.clone()),
        draft: if open {
            picks.draft.clone()
        } else {
            Rc::new(SelectionDraft::default())
        },
        written: None,
    }
}

pub fn issue_picks_after_failed_write<T, D>(
    latest: &IssuePicks<T, D>,
    sent: &IssuePicks<T, D>,
) -> IssuePicks<T, D> {
    let same_written = match (&latest.written, &sent.written) {
        (Some(latest), Some(sent)) => Rc::ptr_eq(latest, sent),
        (None, None) => true,
        _ => false,
    };
    if !same_written {
        return latest.clone();
    }
    if Rc::ptr_eq(&latest.draft, &sent.draft) {
        return no_issue_picks();
    }
    let mut result = latest.clone();
    result.written = None;
    result
}

pub fn issue_write_after_picks(
    after: Option<&[String]>,
    held: &[String],
    written: Option<&[String]>,
) -> Option<Vec<String>> {
    let target = after.unwrap_or(held);
    let sent = written.unwrap_or(held);
    let same = target.len() == sent.len() && target.iter().all(|value| sent.contains(value));
    if same { None } else { Some(target.to_vec()) }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::pull_request_selection::toggle_selection;

    fn label(name: &str) -> IssueLabelCandidate {
        IssueLabelCandidate {
            name: name.to_string(),
            color: None,
            description: None,
        }
    }

    fn person(login: &str, id: &str) -> IssueAssigneeCandidate {
        IssueAssigneeCandidate {
            login: login.to_string(),
            id: id.to_string(),
            name: None,
            avatar_url: None,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    type LabelPicks = IssuePicks<IssueLabelCandidate, Vec<String>>;

    fn pick(picks: &LabelPicks, detail: &Rc<Vec<String>>, name: &str) -> LabelPicks {
        let current = issue_picks_for(picks, detail, true);
        let held = detail.iter().any(|entry| entry == name);
        let mut next = current;
        next.draft = Rc::new(toggle_selection(&next.draft, name, label(name), held));
        next
    }

    fn close(picks: &LabelPicks, detail: &Rc<Vec<String>>) -> (Option<Vec<String>>, LabelPicks) {
        let current = issue_picks_for(picks, detail, true);
        let after = issue_labels_after_picks(detail, &current.draft);
        let write = issue_write_after_picks(
            after.as_deref(),
            detail,
            current.written.as_deref().map(|written| written.as_slice()),
        );
        let next = match &write {
            None => current,
            Some(written) => {
                let mut updated = current;
                updated.written = Some(Rc::new(written.clone()));
                updated
            }
        };
        (write, next)
    }

    #[test]
    fn writes_the_whole_label_set_once_and_nothing_when_the_picks_cancel_out() {
        let names = strings(&["bug", "ui"]);
        let mut draft = SelectionDraft::<IssueLabelCandidate>::default();
        draft = toggle_selection(&draft, "docs", label("docs"), false);
        draft = toggle_selection(&draft, "bug", label("bug"), true);
        assert_eq!(
            issue_labels_after_picks(&names, &draft),
            Some(strings(&["ui", "docs"]))
        );
        draft = toggle_selection(&draft, "docs", label("docs"), false);
        draft = toggle_selection(&draft, "bug", label("bug"), true);
        assert_eq!(issue_labels_after_picks(&names, &draft), None);
    }

    #[test]
    fn keeps_assignees_by_login_and_adds_new_ones_by_id() {
        let logins = strings(&["Julius", "theo"]);
        let mut draft = SelectionDraft::<IssueAssigneeCandidate>::default();
        draft = toggle_selection(&draft, "u1", person("julius", "u1"), true);
        draft = toggle_selection(&draft, "u3", person("mark", "u3"), false);
        assert_eq!(
            issue_assignees_after_picks(&logins, &draft),
            Some(strings(&["theo", "u3"]))
        );
    }

    #[test]
    fn builds_a_second_write_on_the_first_while_the_detail_has_not_caught_up() {
        let stale = Rc::new(strings(&["bug"]));

        let first = close(&pick(&no_issue_picks(), &stale, "docs"), &stale);
        assert_eq!(first.0, Some(strings(&["bug", "docs"])));

        let second = close(&pick(&first.1, &stale, "ui"), &stale);
        assert_eq!(second.0, Some(strings(&["bug", "docs", "ui"])));

        assert_eq!(close(&second.1, &stale).0, None);

        let undone = close(
            &pick(&pick(&second.1, &stale, "docs"), &stale, "ui"),
            &stale,
        );
        assert_eq!(undone.0, Some(strings(&["bug"])));

        let fresh = Rc::new(strings(&["bug", "docs", "ui"]));
        assert_eq!(
            issue_picks_for(&second.1, &fresh, false)
                .draft
                .entries
                .len(),
            0
        );
        let refreshed = close(&pick(&second.1, &fresh, "p1"), &fresh);
        assert_eq!(refreshed.0, Some(strings(&["bug", "docs", "ui", "p1"])));
    }

    type SentPicks = IssuePicks<IssueLabelCandidate, Vec<String>>;

    fn sent_fixture() -> (Rc<Vec<String>>, SentPicks) {
        let detail = Rc::new(strings(&["bug"]));
        let picked = issue_picks_for(&no_issue_picks(), &detail, true);
        let mut sent = picked;
        sent.draft = Rc::new(toggle_selection(&sent.draft, "docs", label("docs"), false));
        sent.written = Some(Rc::new(strings(&["bug", "docs"])));
        (detail, sent)
    }

    #[test]
    fn keeps_picks_made_after_a_failed_write_and_forgets_the_failed_ones_otherwise() {
        let (detail, sent) = sent_fixture();
        assert_eq!(
            issue_picks_after_failed_write(&sent, &sent)
                .draft
                .entries
                .len(),
            0
        );

        let mut later = sent.clone();
        later.draft = Rc::new(toggle_selection(&sent.draft, "ui", label("ui"), false));
        let kept = issue_picks_after_failed_write(&later, &sent);
        assert_eq!(kept.written, None);
        assert_eq!(
            issue_labels_after_picks(&detail, &kept.draft),
            Some(strings(&["bug", "docs", "ui"]))
        );

        let mut rewritten = later.clone();
        rewritten.written = Some(Rc::new(strings(&["bug", "docs", "ui"])));
        let after = issue_picks_after_failed_write(&rewritten, &sent);
        assert!(Rc::ptr_eq(&after.draft, &rewritten.draft));
        assert!(Rc::ptr_eq(
            after.written.as_ref().unwrap(),
            rewritten.written.as_ref().unwrap()
        ));
    }

    #[test]
    fn issue_write_after_picks_cases() {
        let b_a = strings(&["b", "a"]);
        let a_b = strings(&["a", "b"]);
        let a = strings(&["a"]);
        let a_c = strings(&["a", "c"]);
        let a_a = strings(&["a", "a"]);
        let x = strings(&["x"]);
        assert_eq!(issue_write_after_picks(Some(&b_a), &a_b, None), None);
        assert_eq!(
            issue_write_after_picks(None, &a, Some(&a_c)),
            Some(a.clone())
        );
        assert_eq!(issue_write_after_picks(None, &a, None), None);
        assert_eq!(issue_write_after_picks(Some(&a_a), &a_b, None), None);
        assert_eq!(issue_write_after_picks(Some(&x), &a, Some(&x)), None);
        assert_eq!(issue_write_after_picks(Some(&x), &a, None), Some(x.clone()));
    }

    #[test]
    fn failed_write_compares_identity_not_value() {
        let (detail, sent) = sent_fixture();
        let toggled = toggle_selection(&sent.draft, "ui", label("ui"), false);
        let toggled = toggle_selection(&toggled, "ui", label("ui"), false);
        let mut later2 = sent.clone();
        later2.draft = Rc::new(toggled);
        let kept = issue_picks_after_failed_write(&later2, &sent);
        assert_eq!(kept.draft.entries.len(), 1);
        assert_eq!(kept.written, None);
        assert!(Rc::ptr_eq(kept.basis.as_ref().unwrap(), &detail));
    }

    #[test]
    fn issue_picks_for_keeps_the_same_draft_rc_when_open() {
        let (detail, picked) = sent_fixture();
        let reopened = issue_picks_for(&picked, &detail, false);
        assert!(Rc::ptr_eq(&reopened.draft, &picked.draft));
    }

    #[test]
    fn assignees_ignore_case_and_bail_when_picks_cancel_out() {
        let logins = strings(&["A"]);
        let draft = toggle_selection(
            &SelectionDraft::<IssueAssigneeCandidate>::default(),
            "1",
            person("a", "1"),
            false,
        );
        assert_eq!(issue_assignees_after_picks(&logins, &draft), None);
        assert!(issue_assignee_held(
            &strings(&["\u{c4}"]),
            &person("\u{e4}", "9")
        ));
    }

    #[test]
    fn label_and_assignee_writes_carry_changes_for_the_servers_current_set() {
        let labels = strings(&["bug", "needs-triage"]);
        let draft = toggle_selection(
            &SelectionDraft::<IssueLabelCandidate>::default(),
            "needs-triage",
            label("needs-triage"),
            true,
        );
        let draft = toggle_selection(&draft, "area:web", label("area:web"), false);
        assert_eq!(
            issue_label_write(&labels, &draft),
            Some(IssueLabelWrite {
                values: strings(&["bug", "area:web"]),
                add: strings(&["area:web"]),
                remove: strings(&["needs-triage"]),
            })
        );

        let logins = strings(&["Sam", "4321", "1234", "Alex"]);
        let draft = toggle_selection(
            &SelectionDraft::<IssueAssigneeCandidate>::default(),
            "4321",
            person("4321", "4321"),
            true,
        );
        let draft = toggle_selection(&draft, "Alex", person("Alex", "alex-id"), true);
        let draft = toggle_selection(&draft, "99", person("Pat", "99"), false);
        assert_eq!(
            issue_assignee_write(&logins, &draft),
            Some(IssueAssigneeWrite {
                values: strings(&["Sam", "1234", "99"]),
                add: vec![IssueAssigneeAdd {
                    id: "99".to_string(),
                    login: "Pat".to_string(),
                }],
                remove: strings(&["4321", "Alex"]),
            })
        );
    }
}
