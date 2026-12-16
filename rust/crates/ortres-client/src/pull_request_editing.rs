/// `PullRequestEditCapabilities`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestEditCapabilities {
    /// TS `changeRequest`.
    pub change_request: bool,
    pub comment: bool,
    /// TS `maintainerEdits`.
    pub maintainer_edits: Option<bool>,
}

/// The `PullRequestViewerPermissions` fields read here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestViewerPermissions {
    /// `PullRequestAction` values as sent (`"merge"`, `"close"`, ...).
    pub actions: Vec<String>,
    pub resolve: bool,
    /// TS `editChangeRequest`.
    pub edit_change_request: Option<bool>,
    /// TS `maintainerEdits`.
    pub maintainer_edits: Option<bool>,
}

/// TS `EditingSubject`: `Pick<PullRequestDetail, "author" | "capabilities" | "viewer" | "viewerPermissions">`,
/// flattened. `author_login` is `detail.author?.login`; `edit` is `detail.capabilities.edit`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditingSubject {
    pub author_login: Option<String>,
    pub edit: Option<PullRequestEditCapabilities>,
    pub viewer: Option<String>,
    pub viewer_permissions: PullRequestViewerPermissions,
}

/// The fields `canEditPullRequestMaintainerEdits` reads. `open` is `detail.state === "open"`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MaintainerEditsSubject {
    pub open: bool,
    pub edit: Option<PullRequestEditCapabilities>,
    pub viewer_permissions: PullRequestViewerPermissions,
    /// TS `maintainerCanModify`.
    pub maintainer_can_modify: Option<bool>,
}

/// `PullRequestCommentKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestCommentKind {
    IssueComment,
    ReviewComment,
    Review,
}

fn is_js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn same_login(one: Option<&str>, other: Option<&str>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => js_trim(one).to_lowercase() == js_trim(other).to_lowercase(),
        _ => false,
    }
}

pub fn can_edit_pull_request_change_request(detail: &EditingSubject) -> bool {
    if !detail.edit.as_ref().is_some_and(|edit| edit.change_request) {
        return false;
    }
    if let Some(value) = detail.viewer_permissions.edit_change_request {
        return value;
    }
    same_login(detail.viewer.as_deref(), detail.author_login.as_deref())
        || detail
            .viewer_permissions
            .actions
            .iter()
            .any(|action| action == "merge")
}

pub fn can_edit_pull_request_maintainer_edits(detail: &MaintainerEditsSubject) -> bool {
    detail.open
        && detail
            .edit
            .as_ref()
            .is_some_and(|edit| edit.maintainer_edits == Some(true))
        && detail.viewer_permissions.maintainer_edits == Some(true)
        && detail.maintainer_can_modify.is_some()
}

/// `comment_author_login` is `comment.author?.login`; `can_edit` is `comment.canEdit`.
pub fn can_edit_pull_request_comment(
    detail: &EditingSubject,
    comment_kind: PullRequestCommentKind,
    comment_author_login: Option<&str>,
    can_edit: Option<bool>,
) -> bool {
    if !detail.edit.as_ref().is_some_and(|edit| edit.comment) {
        return false;
    }
    if comment_kind == PullRequestCommentKind::Review {
        return false;
    }
    if let Some(value) = can_edit {
        return value;
    }
    same_login(detail.viewer.as_deref(), comment_author_login)
}

/// `resolve` is `detail.viewerPermissions.resolve`; `can_resolve` is `thread.canResolve`.
pub fn can_resolve_pull_request_thread(resolve: bool, can_resolve: Option<bool>) -> bool {
    resolve && can_resolve != Some(false)
}

/// What `maintainerEditsChoiceInForce` needs from its generic `Choice`.
pub trait ObservedChoice: Clone {
    fn key(&self) -> &str;
    fn observed_at(&self) -> Option<f64>;
    fn set_observed_at(&mut self, observed_at: Option<f64>);
}

/// `MaintainerEditsChoice`.
#[derive(Debug, Clone, PartialEq)]
pub struct MaintainerEditsChoice {
    pub key: String,
    pub observed_at: Option<f64>,
    pub value: bool,
}

impl ObservedChoice for MaintainerEditsChoice {
    fn key(&self) -> &str {
        &self.key
    }

    fn observed_at(&self) -> Option<f64> {
        self.observed_at
    }

    fn set_observed_at(&mut self, observed_at: Option<f64>) {
        self.observed_at = observed_at;
    }
}

/// `DescriptionDraft`.
#[derive(Debug, Clone, PartialEq)]
pub struct DescriptionDraft {
    pub key: String,
    pub observed_at: Option<f64>,
    pub body: Option<String>,
    pub saves: u32,
}

impl ObservedChoice for DescriptionDraft {
    fn key(&self) -> &str {
        &self.key
    }

    fn observed_at(&self) -> Option<f64> {
        self.observed_at
    }

    fn set_observed_at(&mut self, observed_at: Option<f64>) {
        self.observed_at = observed_at;
    }
}

pub fn maintainer_edits_choice_in_force<C: ObservedChoice>(
    choice: Option<&C>,
    key: &str,
    observed_at: Option<f64>,
    saving: bool,
) -> Option<C> {
    let choice = choice?;
    if choice.key() != key {
        return None;
    }
    if saving {
        let mut next = choice.clone();
        if next.observed_at() != observed_at {
            next.set_observed_at(observed_at);
        }
        Some(next)
    } else if observed_at.is_some() && choice.observed_at() == observed_at {
        Some(choice.clone())
    } else {
        None
    }
}

pub fn description_draft_in_force(
    draft: Option<&DescriptionDraft>,
    key: &str,
    observed_at: Option<f64>,
) -> Option<DescriptionDraft> {
    let saving = draft.is_some_and(|draft| draft.saves > 0);
    maintainer_edits_choice_in_force(draft, key, observed_at, saving)
}

/// `detail_url` / `detail_observed_at` are `detail.url` / `detail.observedAt`.
pub fn start_description_save(
    draft: Option<&DescriptionDraft>,
    detail_url: &str,
    detail_observed_at: Option<f64>,
    body: &str,
) -> DescriptionDraft {
    let saves = match draft {
        Some(draft) if draft.key == detail_url => draft.saves,
        _ => 0,
    };
    DescriptionDraft {
        key: detail_url.to_owned(),
        observed_at: detail_observed_at,
        body: Some(body.to_owned()),
        saves: saves + 1,
    }
}

pub fn settle_description_save(
    draft: Option<&DescriptionDraft>,
    key: &str,
    saved: bool,
) -> Option<DescriptionDraft> {
    let draft = draft?;
    if draft.key != key || draft.saves == 0 {
        return Some(draft.clone());
    }
    let saves = draft.saves - 1;
    Some(DescriptionDraft {
        key: draft.key.clone(),
        observed_at: draft.observed_at,
        body: if saved || saves > 0 {
            draft.body.clone()
        } else {
            None
        },
        saves,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn subject() -> EditingSubject {
        EditingSubject {
            author_login: Some("octocat".to_owned()),
            edit: Some(PullRequestEditCapabilities {
                change_request: true,
                comment: true,
                maintainer_edits: None,
            }),
            viewer: Some("octocat".to_owned()),
            viewer_permissions: PullRequestViewerPermissions {
                actions: Vec::new(),
                resolve: true,
                edit_change_request: None,
                maintainer_edits: None,
            },
        }
    }

    #[test]
    fn decides_who_may_edit_the_change_request() {
        let mut detail = subject();
        detail.viewer = Some("OctoCat".to_owned());
        assert!(can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.author_login = Some("someone-else".to_owned());
        detail.viewer_permissions.actions = vec!["merge".to_owned()];
        assert!(can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.author_login = Some("someone-else".to_owned());
        detail.viewer_permissions.edit_change_request = Some(true);
        assert!(can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.viewer_permissions.actions = vec!["merge".to_owned()];
        detail.viewer_permissions.edit_change_request = Some(false);
        assert!(!can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.edit.as_mut().unwrap().change_request = false;
        detail.viewer_permissions.edit_change_request = Some(true);
        assert!(!can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.author_login = Some("someone-else".to_owned());
        detail.viewer_permissions.actions = vec!["close".to_owned()];
        assert!(!can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.edit.as_mut().unwrap().change_request = false;
        assert!(!can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.edit = None;
        assert!(!can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.viewer = None;
        detail.viewer_permissions.actions = vec!["merge".to_owned()];
        assert!(can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.author_login = Some("OctoCat ".to_owned());
        detail.viewer = Some(" octocat".to_owned());
        assert!(can_edit_pull_request_change_request(&detail));

        let mut detail = subject();
        detail.author_login = None;
        detail.viewer = Some(" octocat ".to_owned());
        assert!(!can_edit_pull_request_change_request(&detail));
    }

    #[test]
    fn decides_who_may_edit_a_comment() {
        let detail = subject();
        let edit = |detail: &EditingSubject, kind, author, can_edit| {
            can_edit_pull_request_comment(detail, kind, author, can_edit)
        };
        assert!(edit(
            &detail,
            PullRequestCommentKind::IssueComment,
            Some("octocat"),
            None
        ));
        assert!(edit(
            &detail,
            PullRequestCommentKind::ReviewComment,
            Some("octocat"),
            None
        ));
        let mut uppercase = subject();
        uppercase.viewer = Some("OCTOCAT".to_owned());
        assert!(edit(
            &uppercase,
            PullRequestCommentKind::IssueComment,
            Some("octocat"),
            None
        ));
        assert!(!edit(
            &detail,
            PullRequestCommentKind::IssueComment,
            Some("someone-else"),
            None
        ));
        assert!(!edit(
            &detail,
            PullRequestCommentKind::IssueComment,
            Some("octocat"),
            Some(false)
        ));
        assert!(edit(
            &detail,
            PullRequestCommentKind::IssueComment,
            Some("someone-else"),
            Some(true)
        ));
        let mut no_comment = subject();
        no_comment.edit.as_mut().unwrap().comment = false;
        assert!(!edit(
            &no_comment,
            PullRequestCommentKind::IssueComment,
            Some("octocat"),
            Some(true)
        ));
        assert!(!edit(
            &detail,
            PullRequestCommentKind::Review,
            Some("octocat"),
            None
        ));
    }

    #[test]
    fn decides_who_may_resolve_a_thread() {
        assert!(can_resolve_pull_request_thread(true, None));
        assert!(!can_resolve_pull_request_thread(false, None));
        assert!(!can_resolve_pull_request_thread(true, Some(false)));
        assert!(!can_resolve_pull_request_thread(false, Some(true)));
    }

    #[test]
    fn keeps_a_saved_description_until_the_next_host_reading() {
        let url = "https://github.com/owner/repo/pull/1";
        let ticked = "- [x] Ship it";
        let unticked = "- [ ] Ship it";

        let mut draft = start_description_save(None, url, Some(1.0), ticked);
        draft = start_description_save(Some(&draft), url, Some(1.0), unticked);
        let in_force = description_draft_in_force(Some(&draft), url, Some(2.0)).unwrap();
        assert_eq!(in_force.body.as_deref(), Some(unticked));
        draft = in_force;
        draft = settle_description_save(Some(&draft), url, true).unwrap();
        let in_force = description_draft_in_force(Some(&draft), url, Some(2.0)).unwrap();
        assert_eq!(in_force.body.as_deref(), Some(unticked));
        draft = settle_description_save(Some(&draft), url, true).unwrap();
        assert_eq!(
            description_draft_in_force(Some(&draft), url, Some(2.0))
                .unwrap()
                .body
                .as_deref(),
            Some(unticked)
        );
        assert_eq!(
            description_draft_in_force(Some(&draft), url, Some(3.0)),
            None
        );
    }

    #[test]
    fn clears_a_failed_last_save_only_when_no_later_save_is_running() {
        let url = "https://github.com/owner/repo/pull/1";
        let ticked = "- [x] Ship it";
        let unticked = "- [ ] Ship it";

        let mut draft = start_description_save(None, url, Some(1.0), ticked);
        draft = start_description_save(Some(&draft), url, Some(1.0), unticked);
        draft = settle_description_save(Some(&draft), url, false).unwrap();
        let kept = description_draft_in_force(Some(&draft), url, Some(2.0)).unwrap();
        assert_eq!(kept.body.as_deref(), Some(unticked));
        assert_eq!(kept.saves, 1);
        draft = kept;
        draft = settle_description_save(Some(&draft), url, false).unwrap();
        let empty = description_draft_in_force(Some(&draft), url, Some(2.0)).unwrap();
        assert_eq!(empty.body, None);
        assert_eq!(empty.saves, 0);
        assert_eq!(
            settle_description_save(Some(&draft), url, true),
            Some(draft.clone())
        );
        assert_eq!(
            description_draft_in_force(Some(&draft), url, Some(3.0)),
            None
        );
    }

    #[test]
    fn ignores_a_draft_for_another_pull_request() {
        let url = "https://github.com/owner/repo/pull/1";
        let other = "https://github.com/owner/repo/pull/2";
        let draft = start_description_save(None, url, Some(1.0), "- [x] Ship it");
        assert_eq!(
            description_draft_in_force(Some(&draft), other, Some(1.0)),
            None
        );
        assert_eq!(
            settle_description_save(Some(&draft), other, false),
            Some(draft.clone())
        );
        assert_eq!(
            start_description_save(Some(&draft), other, Some(5.0), "- [ ] Ship it").saves,
            1
        );
    }

    #[test]
    fn decides_who_may_toggle_maintainer_edits() {
        let edit = Some(PullRequestEditCapabilities {
            change_request: false,
            comment: false,
            maintainer_edits: Some(true),
        });
        let permissions = |maintainer_edits| PullRequestViewerPermissions {
            maintainer_edits,
            ..PullRequestViewerPermissions::default()
        };
        let subject = |open, maintainer_edits, maintainer_can_modify| MaintainerEditsSubject {
            open,
            edit: edit.clone(),
            viewer_permissions: permissions(maintainer_edits),
            maintainer_can_modify,
        };
        assert!(can_edit_pull_request_maintainer_edits(&subject(
            true,
            Some(true),
            Some(false)
        )));
        assert!(!can_edit_pull_request_maintainer_edits(&subject(
            true,
            Some(true),
            None
        )));
        assert!(!can_edit_pull_request_maintainer_edits(&subject(
            false,
            Some(true),
            Some(true)
        )));
        assert!(!can_edit_pull_request_maintainer_edits(&subject(
            true,
            None,
            Some(false)
        )));
    }

    #[test]
    fn keeps_a_maintainer_edits_choice_until_a_host_reading() {
        let choice = MaintainerEditsChoice {
            key: "k".to_owned(),
            observed_at: Some(5.0),
            value: true,
        };
        assert_eq!(
            maintainer_edits_choice_in_force(Some(&choice), "k", Some(5.0), false),
            Some(choice.clone())
        );
        assert_eq!(
            maintainer_edits_choice_in_force(Some(&choice), "k", Some(6.0), false),
            None
        );
        assert_eq!(
            maintainer_edits_choice_in_force(Some(&choice), "k", Some(6.0), true),
            Some(MaintainerEditsChoice {
                observed_at: Some(6.0),
                ..choice.clone()
            })
        );
        assert_eq!(
            maintainer_edits_choice_in_force(Some(&choice), "x", Some(5.0), true),
            None
        );

        let unobserved = MaintainerEditsChoice {
            observed_at: None,
            ..choice
        };
        assert_eq!(
            maintainer_edits_choice_in_force(Some(&unobserved), "k", None, false),
            None
        );
        assert_eq!(
            maintainer_edits_choice_in_force(Some(&unobserved), "k", None, true),
            Some(unobserved.clone())
        );
    }
}
