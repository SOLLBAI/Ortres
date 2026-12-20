#![allow(dead_code)]
//! Port of packages/source-control-forgejo/src/server/forgejoIssueJson.ts
//! Declarations: ForgejoIssue, ForgejoIssueRepository, ForgejoTimelineEntry,
//! ForgejoIssueTemplate, ForgejoIssueConfig, toIsoUtc, OPEN, CLOSED,
//! ISSUE_STATES, forgejoIssue, forgejoIssueComment, forgejoIssueEvent,
//! forgejoIssueTemplate

use std::sync::LazyLock;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};

use crate::server_forgejo_pull_request_json::{
    ForgejoComment, ForgejoLabel, ForgejoRepositoryPermissions, ForgejoUser, forgejo_actor,
};
use crate::server_issue_tracker::{
    IssueActor, IssueComment, IssueEvent, IssueEventKind, IssueLabel, IssueState,
    IssueStateCategory, IssueTemplate, TrackerIssueSummary,
};
use crate::server_pull_request_utils::to_iso_utc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoIssuePullRequest {
    pub merged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoIssue {
    pub number: i64,
    pub title: String,
    pub body: Option<String>,
    pub html_url: String,
    pub user: Option<ForgejoUser>,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub assignees: Option<Vec<ForgejoUser>>,
    pub labels: Option<Vec<ForgejoLabel>>,
    pub comments: Option<i64>,
    pub is_locked: Option<bool>,
    /// Present on a row that is really a pull request, which the issue listing also returns.
    pub pull_request: Option<ForgejoIssuePullRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoIssueRepository {
    pub full_name: String,
    pub permissions: Option<ForgejoRepositoryPermissions>,
    pub archived: Option<bool>,
    pub allow_merge_commits: Option<bool>,
    pub allow_squash_merge: Option<bool>,
    pub allow_rebase: Option<bool>,
    pub allow_fast_forward_only_merge: Option<bool>,
    pub allow_rebase_update: Option<bool>,
    pub default_delete_branch_after_merge: Option<bool>,
    pub has_issues: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoTimelineRefIssueRepository {
    pub full_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoTimelineRefIssue {
    pub number: i64,
    pub html_url: String,
    /// Where the citing issue or pull request lives, which need not be this repository.
    pub repository: Option<ForgejoTimelineRefIssueRepository>,
    pub pull_request: Option<ForgejoIssuePullRequest>,
}

/// One row of `/issues/{index}/timeline`, which is a comment with a type and a subject.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoTimelineEntry {
    pub id: i64,
    pub r#type: String,
    pub body: Option<String>,
    pub user: Option<ForgejoUser>,
    pub created_at: String,
    pub html_url: Option<String>,
    pub assignee: Option<ForgejoUser>,
    pub removed_assignee: Option<bool>,
    pub new_title: Option<String>,
    pub label: Option<ForgejoLabel>,
    pub ref_issue: Option<ForgejoTimelineRefIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoIssueTemplate {
    pub file_name: String,
    pub name: Option<String>,
    pub about: Option<String>,
    pub title: Option<String>,
    pub content: Option<String>,
    pub labels: Option<Vec<String>>,
    pub assignees: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoIssueConfig {
    pub blank_issues_enabled: Option<bool>,
}

static OPEN: LazyLock<IssueState> = LazyLock::new(|| IssueState {
    category: IssueStateCategory::Open,
    name: "Open".to_owned(),
    close_reason: None,
});

static CLOSED: LazyLock<IssueState> = LazyLock::new(|| IssueState {
    category: IssueStateCategory::Closed,
    name: "Closed".to_owned(),
    close_reason: None,
});

/// Forgejo has exactly the two states and records no reason for a close.
pub static ISSUE_STATES: LazyLock<Vec<IssueState>> =
    LazyLock::new(|| vec![(*OPEN).clone(), (*CLOSED).clone()]);

fn forgejo_issue_actor(user: Option<&ForgejoUser>) -> Option<IssueActor> {
    forgejo_actor(user).map(|actor| IssueActor {
        is_bot: None,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    })
}

pub fn forgejo_issue(issue: &ForgejoIssue) -> TrackerIssueSummary {
    let closed_at = issue
        .closed_at
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(to_iso_utc);
    let assignees = issue
        .assignees
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|user| forgejo_issue_actor(Some(user)))
        .collect();
    let labels = issue
        .labels
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|label| IssueLabel {
            name: label.name.clone(),
            color: label.color.clone(),
            description: None,
        })
        .collect();
    let comment_count = u32::try_from(issue.comments.unwrap_or(0).max(0)).unwrap_or(u32::MAX);

    TrackerIssueSummary {
        key: issue.number.to_string(),
        display_key: format!("#{}", issue.number),
        title: issue.title.clone(),
        url: issue.html_url.clone(),
        author: forgejo_issue_actor(issue.user.as_ref()),
        state: if issue.state == "closed" {
            (*CLOSED).clone()
        } else {
            (*OPEN).clone()
        },
        created_at: to_iso_utc(&issue.created_at),
        updated_at: to_iso_utc(&issue.updated_at),
        closed_at,
        assignees,
        labels,
        comment_count,
    }
}

pub fn forgejo_issue_comment(comment: &ForgejoComment) -> IssueComment {
    IssueComment {
        id: comment.id.to_string(),
        author: forgejo_issue_actor(comment.user.as_ref()),
        body: comment.body.clone(),
        created_at: to_iso_utc(&comment.created_at),
        url: comment.html_url.clone().filter(|url| !url.is_empty()),
        reactions: None,
    }
}

/// Null for a timeline entry with no kind in the shared vocabulary, which is dropped.
pub fn forgejo_issue_event(entry: &ForgejoTimelineEntry) -> Option<IssueEvent> {
    let actor = forgejo_issue_actor(entry.user.as_ref());
    let created_at = to_iso_utc(&entry.created_at);
    let event = |kind: IssueEventKind, detail: Option<String>| IssueEvent {
        id: entry.id.to_string(),
        kind,
        actor: actor.clone(),
        created_at: created_at.clone(),
        detail,
        reference: None,
    };

    match entry.r#type.as_str() {
        "close" => Some(event(IssueEventKind::Closed, None)),
        "reopen" => Some(event(IssueEventKind::Reopened, None)),
        "assignees" => {
            let kind = if entry.removed_assignee.unwrap_or(false) {
                IssueEventKind::Unassigned
            } else {
                IssueEventKind::Assigned
            };
            let detail = entry
                .assignee
                .as_ref()
                .map(|assignee| assignee.login.as_str())
                .filter(|login| !login.is_empty())
                .map(str::to_owned);
            Some(event(kind, detail))
        }
        "change_title" => {
            let detail = entry.new_title.clone().filter(|title| !title.is_empty());
            Some(event(IssueEventKind::Renamed, detail))
        }
        "label" => {
            // Forgejo writes `1` into the body of a labelling and nothing into a removal.
            let kind = if entry.body.as_deref() == Some("1") {
                IssueEventKind::Labeled
            } else {
                IssueEventKind::Unlabeled
            };
            let detail = entry
                .label
                .as_ref()
                .map(|label| label.name.clone())
                .filter(|name| !name.is_empty());
            Some(event(kind, detail))
        }
        "issue_ref" | "commit_ref" | "comment_ref" | "pull_ref" => {
            let detail = entry
                .ref_issue
                .as_ref()
                .map(|issue| format!("#{}", issue.number));
            Some(event(IssueEventKind::Referenced, detail))
        }
        _ => None,
    }
}

/// Only markdown templates carry a body; a YAML form is a questionnaire this cannot flatten.
pub fn forgejo_issue_template(template: &ForgejoIssueTemplate) -> Option<IssueTemplate> {
    let key = js_trim(&template.file_name).to_owned();
    if key.is_empty() || !key.to_ascii_lowercase().ends_with(".md") {
        return None;
    }
    let name = template
        .name
        .as_deref()
        .map(js_trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| key.clone());

    Some(IssueTemplate {
        key,
        name,
        about: template.about.clone().unwrap_or_default(),
        title: template.title.clone().unwrap_or_default(),
        body: template.content.clone().unwrap_or_default(),
        labels: template.labels.clone().unwrap_or_default(),
        assignees: template.assignees.clone().unwrap_or_default(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn user(login: &str) -> ForgejoUser {
        ForgejoUser {
            login: login.to_owned(),
            full_name: None,
            avatar_url: None,
        }
    }

    fn label(name: &str, color: Option<&str>) -> ForgejoLabel {
        ForgejoLabel {
            id: 1,
            name: name.to_owned(),
            color: color.map(str::to_owned),
            description: None,
        }
    }

    fn issue_fixture() -> ForgejoIssue {
        ForgejoIssue {
            number: 42,
            title: "Fix the parser".to_owned(),
            body: Some("Details".to_owned()),
            html_url: "https://codeberg.org/o/r/issues/42".to_owned(),
            user: Some(user("maria")),
            state: "open".to_owned(),
            created_at: "2026-06-17T12:00:00Z".to_owned(),
            updated_at: "2026-06-18T14:00:00.120+02:00".to_owned(),
            closed_at: None,
            assignees: Some(vec![user("maria"), user("")]),
            labels: Some(vec![label("bug", Some("#d73a4a"))]),
            comments: Some(3),
            is_locked: None,
            pull_request: None,
        }
    }

    fn comment_fixture(html_url: Option<&str>) -> ForgejoComment {
        ForgejoComment {
            id: 7,
            body: "A comment".to_owned(),
            user: Some(user("maria")),
            created_at: "2026-06-17T12:00:00Z".to_owned(),
            updated_at: None,
            html_url: html_url.map(str::to_owned),
        }
    }

    fn timeline_fixture(entry_type: &str) -> ForgejoTimelineEntry {
        ForgejoTimelineEntry {
            id: 9,
            r#type: entry_type.to_owned(),
            body: None,
            user: Some(user("maria")),
            created_at: "2026-06-17T12:00:00Z".to_owned(),
            html_url: None,
            assignee: None,
            removed_assignee: None,
            new_title: None,
            label: None,
            ref_issue: None,
        }
    }

    fn template_fixture(file_name: &str) -> ForgejoIssueTemplate {
        ForgejoIssueTemplate {
            file_name: file_name.to_owned(),
            name: None,
            about: None,
            title: None,
            content: None,
            labels: None,
            assignees: None,
        }
    }

    #[test]
    fn issue_states_are_open_and_closed_without_close_reason() {
        assert_eq!(
            *ISSUE_STATES,
            vec![
                IssueState {
                    category: IssueStateCategory::Open,
                    name: "Open".to_owned(),
                    close_reason: None,
                },
                IssueState {
                    category: IssueStateCategory::Closed,
                    name: "Closed".to_owned(),
                    close_reason: None,
                },
            ]
        );
        assert_eq!(OPEN.name, "Open");
        assert_eq!(CLOSED.name, "Closed");
        assert_eq!(OPEN.close_reason, None);
        assert_eq!(CLOSED.close_reason, None);
    }

    #[test]
    fn forgejo_issue_maps_fields_assignees_labels_and_comment_count() {
        let issue = issue_fixture();
        let mapped = forgejo_issue(&issue);
        assert_eq!(mapped.key, "42");
        assert_eq!(mapped.display_key, "#42");
        assert_eq!(mapped.title, "Fix the parser");
        assert_eq!(mapped.url, "https://codeberg.org/o/r/issues/42");
        assert_eq!(
            mapped.author.as_ref().map(|actor| actor.login.as_str()),
            Some("maria")
        );
        assert_eq!(mapped.state, *OPEN);
        assert_eq!(mapped.created_at, "2026-06-17T12:00:00.000Z");
        assert_eq!(mapped.updated_at, "2026-06-18T12:00:00.120Z");
        assert_eq!(mapped.closed_at, None);
        assert_eq!(mapped.assignees.len(), 1);
        assert_eq!(mapped.assignees[0].login, "maria");
        assert_eq!(mapped.labels.len(), 1);
        assert_eq!(mapped.labels[0].name, "bug");
        assert_eq!(mapped.labels[0].color, Some("#d73a4a".to_owned()));
        assert_eq!(mapped.labels[0].description, None);
        assert_eq!(mapped.comment_count, 3);
    }

    #[test]
    fn forgejo_issue_maps_closed_state_and_normalizes_closed_at() {
        let mut issue = issue_fixture();
        issue.state = "closed".to_owned();
        issue.closed_at = Some("2026-06-19T00:00:00Z".to_owned());
        let mapped = forgejo_issue(&issue);
        assert_eq!(mapped.state, *CLOSED);
        assert_eq!(
            mapped.closed_at,
            Some("2026-06-19T00:00:00.000Z".to_owned())
        );
    }

    #[test]
    fn forgejo_issue_treats_empty_closed_at_as_absent() {
        let mut issue = issue_fixture();
        issue.closed_at = Some(String::new());
        let mapped = forgejo_issue(&issue);
        assert_eq!(mapped.closed_at, None);
    }

    #[test]
    fn forgejo_issue_handles_missing_optionals_and_negative_comments() {
        let issue = ForgejoIssue {
            number: 1,
            title: "Bare".to_owned(),
            body: None,
            html_url: "https://codeberg.org/o/r/issues/1".to_owned(),
            user: None,
            state: "Open".to_owned(),
            created_at: "not a date".to_owned(),
            updated_at: "not a date".to_owned(),
            closed_at: None,
            assignees: None,
            labels: None,
            comments: Some(-3),
            is_locked: None,
            pull_request: None,
        };
        let mapped = forgejo_issue(&issue);
        assert_eq!(mapped.author, None);
        assert_eq!(mapped.state, *OPEN);
        assert_eq!(mapped.created_at, "not a date");
        assert_eq!(mapped.updated_at, "not a date");
        assert_eq!(mapped.assignees, Vec::new());
        assert_eq!(mapped.labels, Vec::new());
        assert_eq!(mapped.comment_count, 0);
    }

    #[test]
    fn forgejo_issue_treats_absent_comments_as_zero() {
        let mut issue = issue_fixture();
        issue.comments = None;
        assert_eq!(forgejo_issue(&issue).comment_count, 0);
    }

    #[test]
    fn forgejo_issue_comment_keeps_non_empty_url() {
        let mapped = forgejo_issue_comment(&comment_fixture(Some(
            "https://codeberg.org/o/r/issues/42#issuecomment-7",
        )));
        assert_eq!(mapped.id, "7");
        assert_eq!(
            mapped.author.as_ref().map(|actor| actor.login.as_str()),
            Some("maria")
        );
        assert_eq!(mapped.body, "A comment");
        assert_eq!(mapped.created_at, "2026-06-17T12:00:00.000Z");
        assert_eq!(
            mapped.url,
            Some("https://codeberg.org/o/r/issues/42#issuecomment-7".to_owned())
        );
        assert_eq!(mapped.reactions, None);
    }

    #[test]
    fn forgejo_issue_comment_maps_empty_or_absent_url_to_none() {
        assert_eq!(forgejo_issue_comment(&comment_fixture(Some(""))).url, None);
        assert_eq!(forgejo_issue_comment(&comment_fixture(None)).url, None);
    }

    #[test]
    fn forgejo_issue_event_maps_close_and_reopen() {
        let closed = forgejo_issue_event(&timeline_fixture("close")).unwrap();
        assert_eq!(closed.id, "9");
        assert_eq!(closed.kind, IssueEventKind::Closed);
        assert_eq!(closed.created_at, "2026-06-17T12:00:00.000Z");
        assert_eq!(closed.detail, None);
        assert_eq!(closed.reference, None);
        assert_eq!(
            forgejo_issue_event(&timeline_fixture("reopen"))
                .unwrap()
                .kind,
            IssueEventKind::Reopened
        );
    }

    #[test]
    fn forgejo_issue_event_maps_assignment_and_removal() {
        let mut added = timeline_fixture("assignees");
        added.assignee = Some(user("maria"));
        let mapped = forgejo_issue_event(&added).unwrap();
        assert_eq!(mapped.kind, IssueEventKind::Assigned);
        assert_eq!(mapped.detail, Some("maria".to_owned()));

        let mut removed = timeline_fixture("assignees");
        removed.assignee = Some(user("maria"));
        removed.removed_assignee = Some(true);
        assert_eq!(
            forgejo_issue_event(&removed).unwrap().kind,
            IssueEventKind::Unassigned
        );

        let mut unassigned_flag_false = timeline_fixture("assignees");
        unassigned_flag_false.assignee = Some(user("maria"));
        unassigned_flag_false.removed_assignee = Some(false);
        assert_eq!(
            forgejo_issue_event(&unassigned_flag_false).unwrap().kind,
            IssueEventKind::Assigned
        );

        let mut blank = timeline_fixture("assignees");
        blank.assignee = Some(user(""));
        assert_eq!(forgejo_issue_event(&blank).unwrap().detail, None);
        assert_eq!(
            forgejo_issue_event(&timeline_fixture("assignees"))
                .unwrap()
                .detail,
            None
        );
    }

    #[test]
    fn forgejo_issue_event_maps_title_change_with_blank_as_none() {
        let mut renamed = timeline_fixture("change_title");
        renamed.new_title = Some("New title".to_owned());
        let mapped = forgejo_issue_event(&renamed).unwrap();
        assert_eq!(mapped.kind, IssueEventKind::Renamed);
        assert_eq!(mapped.detail, Some("New title".to_owned()));

        let mut blank = timeline_fixture("change_title");
        blank.new_title = Some(String::new());
        assert_eq!(forgejo_issue_event(&blank).unwrap().detail, None);
        assert_eq!(
            forgejo_issue_event(&timeline_fixture("change_title"))
                .unwrap()
                .detail,
            None
        );
    }

    #[test]
    fn forgejo_issue_event_maps_label_body_one_as_labeled() {
        let mut labeled = timeline_fixture("label");
        labeled.body = Some("1".to_owned());
        labeled.label = Some(label("bug", None));
        let mapped = forgejo_issue_event(&labeled).unwrap();
        assert_eq!(mapped.kind, IssueEventKind::Labeled);
        assert_eq!(mapped.detail, Some("bug".to_owned()));

        let mut unlabeled = timeline_fixture("label");
        unlabeled.body = Some("0".to_owned());
        unlabeled.label = Some(label("bug", None));
        assert_eq!(
            forgejo_issue_event(&unlabeled).unwrap().kind,
            IssueEventKind::Unlabeled
        );

        let mut blank_name = timeline_fixture("label");
        blank_name.body = Some("1".to_owned());
        blank_name.label = Some(label("", None));
        assert_eq!(forgejo_issue_event(&blank_name).unwrap().detail, None);
    }

    #[test]
    fn forgejo_issue_event_maps_each_reference_type() {
        for entry_type in ["issue_ref", "commit_ref", "comment_ref", "pull_ref"] {
            let mut entry = timeline_fixture(entry_type);
            entry.ref_issue = Some(ForgejoTimelineRefIssue {
                number: 12,
                html_url: "https://codeberg.org/o/r/issues/12".to_owned(),
                repository: Some(ForgejoTimelineRefIssueRepository {
                    full_name: "o/r".to_owned(),
                }),
                pull_request: None,
            });
            let mapped = forgejo_issue_event(&entry).unwrap();
            assert_eq!(mapped.kind, IssueEventKind::Referenced);
            assert_eq!(mapped.detail, Some("#12".to_owned()));
        }
        let mapped = forgejo_issue_event(&timeline_fixture("issue_ref")).unwrap();
        assert_eq!(mapped.kind, IssueEventKind::Referenced);
        assert_eq!(mapped.detail, None);
    }

    #[test]
    fn forgejo_issue_event_drops_unknown_type() {
        assert_eq!(forgejo_issue_event(&timeline_fixture("unrelated")), None);
    }

    #[test]
    fn forgejo_issue_template_rejects_blank_or_non_markdown_file_name() {
        assert_eq!(forgejo_issue_template(&template_fixture("   ")), None);
        assert_eq!(forgejo_issue_template(&template_fixture("bug.yml")), None);
        assert_eq!(forgejo_issue_template(&template_fixture("bug.yaml")), None);
    }

    #[test]
    fn forgejo_issue_template_trims_key_and_falls_back_to_key_for_name() {
        let template = template_fixture("  bug_report.md  ");
        let mapped = forgejo_issue_template(&template).unwrap();
        assert_eq!(mapped.key, "bug_report.md");
        assert_eq!(mapped.name, "bug_report.md");
        assert_eq!(mapped.about, "");
        assert_eq!(mapped.title, "");
        assert_eq!(mapped.body, "");
        assert_eq!(mapped.labels, Vec::new());
        assert_eq!(mapped.assignees, Vec::new());
    }

    #[test]
    fn forgejo_issue_template_accepts_uppercase_extension_and_optional_fields() {
        let mut template = template_fixture("BUG.MD");
        template.name = Some("  Bug report  ".to_owned());
        template.about = Some("Something broke".to_owned());
        template.title = Some("[Bug]: ".to_owned());
        template.content = Some("Describe the bug".to_owned());
        template.labels = Some(vec!["bug".to_owned()]);
        template.assignees = Some(vec!["maria".to_owned()]);
        let mapped = forgejo_issue_template(&template).unwrap();
        assert_eq!(mapped.key, "BUG.MD");
        assert_eq!(mapped.name, "Bug report");
        assert_eq!(mapped.about, "Something broke");
        assert_eq!(mapped.title, "[Bug]: ");
        assert_eq!(mapped.body, "Describe the bug");
        assert_eq!(mapped.labels, vec!["bug".to_owned()]);
        assert_eq!(mapped.assignees, vec!["maria".to_owned()]);
    }

    #[test]
    fn forgejo_issue_template_blank_name_falls_back_to_key() {
        let mut template = template_fixture("bug.md");
        template.name = Some("   ".to_owned());
        assert_eq!(forgejo_issue_template(&template).unwrap().name, "bug.md");
    }
}
