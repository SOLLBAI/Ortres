#![allow(dead_code)]

//! Port of `gitLabMergeRequestJson.ts` lines 615–919: list, detail, trigger jobs, users,
//! references, labels, merge capabilities, discussions and diff refs.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use super::to_changed_files::{
    DecodeFailure, decode, entry, text, to_detail, to_list_item, to_pipeline_status,
};
use super::{
    GitLabDiffRefs, GitLabLabel, GitLabMergeRequestDetail, GitLabMergeRequestListItem,
    RawDiffRefs, RawDiffRefsEnvelope, RawDiscussion, RawMergeRequest, RawProjectMergeSettings,
    RawTriggerJob, RawUser, RawViewer, merge_blocker, to_actor,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::js_trim;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_actor::{
    PullRequestCheck, PullRequestCheckStatus,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_conversation_thread::{
    PullRequestActor, PullRequestConversationThread, PullRequestDiffSide,
    PullRequestOverviewThread, PullRequestReviewThread, PullRequestReviewerCandidate,
    PullRequestReviewerKind, PullRequestThreadComment,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_label::{
    PullRequestMergeCapabilities, PullRequestReferenceCandidate,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabProjectUsers {
    pub candidates: Vec<PullRequestReviewerCandidate>,
    /// Count before decoding to avoid ending pagination on skipped rows.
    pub raw_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabMergeRequestListBatch {
    pub items: Vec<GitLabMergeRequestListItem>,
    pub raw_indexes: Vec<usize>,
    pub raw_count: usize,
}

pub fn decode_merge_request_list_json(
    raw: &str,
) -> Result<GitLabMergeRequestListBatch, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut items = Vec::new();
    let mut raw_indexes = Vec::new();
    for (raw_index, row) in rows.iter().enumerate() {
        if let Some(item) = entry::<RawMergeRequest>(row) {
            items.push(to_list_item(&item));
            raw_indexes.push(raw_index);
        }
    }
    Ok(GitLabMergeRequestListBatch {
        items,
        raw_indexes,
        raw_count: rows.len(),
    })
}

pub fn decode_merge_request_detail_json(
    raw: &str,
) -> Result<GitLabMergeRequestDetail, DecodeFailure> {
    decode::<RawMergeRequest>(raw).map(|raw| to_detail(&raw))
}

/// `decodeMergeBlockerJson`: why GitLab refuses the merge, when its detailed status says.
pub fn decode_merge_blocker_json(raw: &str) -> Result<Option<String>, DecodeFailure> {
    decode::<RawMergeRequest>(raw)
        .map(|raw| merge_blocker(text(&raw.detailed_merge_status)).map(str::to_owned))
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabTriggerJobChecks {
    pub checks: Vec<PullRequestCheck>,
    pub raw_count: usize,
}

/// Without `strategy: depend` a trigger job succeeds as soon as it starts its downstream
/// pipeline, so the head pipeline stays green when that pipeline fails. Each row carries the
/// downstream pipeline's own status instead of the trigger job's.
pub fn decode_trigger_job_checks_json(raw: &str) -> Result<GitLabTriggerJobChecks, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut checks = Vec::new();
    for job in rows.iter().filter_map(entry::<RawTriggerJob>) {
        let Some(name) = trimmed(Some(&job.name)) else {
            continue;
        };
        let Some(downstream) = job.downstream_pipeline.flatten() else {
            continue;
        };
        let status = to_pipeline_status(text(&downstream.status));
        // The same reading as `manual`: GitLab was told this failure does not fail the pipeline.
        let status = super::to_changed_files::with_allowed_failure(
            status,
            job.allow_failure == Some(Some(true)),
        );
        checks.push(PullRequestCheck {
            name,
            status,
            description: Some("Downstream pipeline".to_string()),
            url: trimmed(text(&downstream.web_url)),
            required: None,
            native_id: None,
            placeholder: None,
        });
    }
    Ok(GitLabTriggerJobChecks {
        checks,
        raw_count: rows.len(),
    })
}

pub fn decode_viewer_json(raw: &str) -> Result<Option<String>, DecodeFailure> {
    decode::<RawViewer>(raw).map(|viewer| trimmed(text(&viewer.username)))
}

pub fn decode_project_users_json(raw: &str) -> Result<GitLabProjectUsers, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut candidates = Vec::new();
    for user in rows.iter().filter_map(entry::<RawUser>) {
        let Some(id) = user.id else { continue };
        let Some(actor) = to_actor(Some(&user)) else {
            continue;
        };
        candidates.push(PullRequestReviewerCandidate {
            is_bot: None,
            login: actor.login,
            name: actor.name,
            avatar_url: actor.avatar_url,
            id: id.to_string(),
            kind: PullRequestReviewerKind::User,
            is_requested: false,
        });
    }
    Ok(GitLabProjectUsers {
        candidates,
        raw_count: rows.len(),
    })
}

#[derive(Deserialize)]
struct RawReference {
    iid: f64,
    title: String,
    state: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabReferenceCandidates {
    pub items: Vec<PullRequestReferenceCandidate>,
    pub raw_count: usize,
}

/// A list of issues (`#`) or merge requests (`!`), as composers reference them.
pub fn decode_reference_candidates_json(
    raw: &str,
    kind: &str,
) -> Result<GitLabReferenceCandidates, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut items = Vec::new();
    for reference in rows.iter().filter_map(entry::<RawReference>) {
        if reference.iid.fract() != 0.0 || reference.iid < 1.0 {
            continue;
        }
        let iid = reference.iid as i64;
        let prefix = if kind == "issue" { "#" } else { "!" };
        items.push(PullRequestReferenceCandidate {
            reference: format!("{prefix}{iid}"),
            kind: kind.to_string(),
            number: iid,
            title: reference.title,
            state: match reference.state.as_str() {
                "merged" => "merged",
                "opened" => "open",
                _ => "closed",
            }
            .to_string(),
        });
    }
    Ok(GitLabReferenceCandidates {
        items,
        raw_count: rows.len(),
    })
}

#[derive(Deserialize)]
struct RawLabel {
    name: String,
    color: Option<String>,
    description: Option<String>,
    archived: Option<bool>,
}

pub fn decode_label_name_json(raw: &str) -> Result<Option<String>, DecodeFailure> {
    decode::<RawLabel>(raw).map(|label| trimmed(Some(&label.name)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabProjectLabel {
    pub label: GitLabLabel,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabProjectLabels {
    pub labels: Vec<GitLabProjectLabel>,
    pub raw_count: usize,
}

pub fn decode_project_labels_json(raw: &str) -> Result<GitLabProjectLabels, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let labels = rows
        .iter()
        .filter_map(entry::<RawLabel>)
        .filter_map(|label| {
            Some(GitLabProjectLabel {
                label: GitLabLabel {
                    name: trimmed(Some(&label.name))?,
                    color: trimmed(label.color.as_deref()),
                    description: Some(trimmed(label.description.as_deref())),
                },
                archived: label.archived == Some(true),
            })
        })
        .collect();
    Ok(GitLabProjectLabels {
        labels,
        raw_count: rows.len(),
    })
}

pub fn decode_project_merge_capabilities_json(
    raw: &str,
) -> Result<PullRequestMergeCapabilities, DecodeFailure> {
    let settings: RawProjectMergeSettings = decode(raw)?;
    let lower =
        |value: &Option<Option<String>>| text(value).map(|value| js_trim(value).to_lowercase());
    let merge_method = lower(&settings.merge_method);
    let squash_option = lower(&settings.squash_option);
    Ok(PullRequestMergeCapabilities {
        merge: merge_method.as_deref() == Some("merge"),
        rebase: matches!(merge_method.as_deref(), Some("rebase_merge" | "ff")),
        squash: matches!(
            squash_option.as_deref(),
            Some("always" | "default_on" | "default_off")
        ),
        fast_forward: None,
        merge_trains_enabled: (settings.merge_trains_enabled.flatten() == Some(true))
            .then_some(true),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitLabDiscussions {
    pub threads: Vec<PullRequestConversationThread>,
    /// GitLab moves a thread onto each new diff that still has its line; this is the last one.
    pub diff_refs_by_thread_id: HashMap<String, GitLabDiffRefs>,
    /// First notes of unresolved discussions on the MR itself rather than a diff line.
    pub overview_finding_ids: Vec<String>,
    pub raw_count: usize,
}

pub(super) fn to_diff_refs(raw: RawDiffRefs) -> GitLabDiffRefs {
    GitLabDiffRefs {
        base_sha: raw.base_sha,
        head_sha: raw.head_sha,
        start_sha: raw.start_sha,
    }
}

pub fn decode_discussions_json(raw: &str) -> Result<GitLabDiscussions, DecodeFailure> {
    let rows: Vec<Value> = decode(raw)?;
    let mut threads = Vec::new();
    let mut diff_refs_by_thread_id = HashMap::new();
    let mut overview_finding_ids = Vec::new();
    for discussion in rows.iter().filter_map(entry::<RawDiscussion>) {
        let notes: Vec<_> = discussion
            .notes
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .filter(|note| note.system != Some(true))
            .collect();
        let Some(root) = notes.first().cloned() else {
            continue;
        };
        let comments: Vec<PullRequestThreadComment> = notes
            .iter()
            .map(|note| PullRequestThreadComment {
                id: note.id.to_string(),
                author: to_actor(note.author.as_ref().and_then(Option::as_ref)).map(|actor| {
                    PullRequestActor {
                        is_bot: None,
                        login: actor.login,
                        name: actor.name,
                        avatar_url: actor.avatar_url,
                    }
                }),
                body: text(&note.body).unwrap_or("").to_string(),
                created_at: note.created_at.clone(),
                edited_at: None,
                url: None,
                review_url: None,
                reactions: None,
                can_edit: None,
            })
            .collect();
        let is_resolved = root.resolved == Some(Some(true));
        let Some(position) = root.position.flatten() else {
            // A thread started on the overview: resolvable, unlike a single comment.
            if root.resolvable != Some(true) {
                continue;
            }
            if !is_resolved {
                overview_finding_ids.push(root.id.to_string());
            }
            threads.push(PullRequestConversationThread::Overview(
                PullRequestOverviewThread {
                    id: discussion.id,
                    path: None,
                    line: None,
                    side: PullRequestDiffSide::Right,
                    is_resolved,
                    is_outdated: false,
                    comments,
                    comment_count: None,
                    next_comments_cursor: None,
                    can_resolve: None,
                },
            ));
            continue;
        };
        let (side, path, line) = match text(&position.position_type) {
            Some("text") => {
                if position.new_line.flatten().is_none() {
                    (
                        PullRequestDiffSide::Left,
                        trimmed(text(&position.old_path)),
                        position.old_line.flatten(),
                    )
                } else {
                    (
                        PullRequestDiffSide::Right,
                        trimmed(text(&position.new_path)),
                        position.new_line.flatten(),
                    )
                }
            }
            Some("file" | "image") => (
                PullRequestDiffSide::Right,
                trimmed(text(&position.new_path)).or_else(|| trimmed(text(&position.old_path))),
                None,
            ),
            _ => continue,
        };
        let Some(path) = path else { continue };
        let sha = |value: &Option<Option<String>>| {
            text(value)
                .filter(|sha| !sha.is_empty())
                .map(str::to_string)
        };
        if let (Some(base_sha), Some(start_sha), Some(head_sha)) = (
            sha(&position.base_sha),
            sha(&position.start_sha),
            sha(&position.head_sha),
        ) {
            diff_refs_by_thread_id.insert(
                discussion.id.clone(),
                GitLabDiffRefs {
                    base_sha,
                    head_sha,
                    start_sha,
                },
            );
        }
        threads.push(PullRequestConversationThread::Review(
            PullRequestReviewThread {
                id: discussion.id,
                path,
                line: line.filter(|line| *line > 0),
                side,
                is_resolved,
                is_outdated: false,
                comments,
                comment_count: None,
                next_comments_cursor: None,
                can_resolve: None,
            },
        ));
    }
    Ok(GitLabDiscussions {
        threads,
        diff_refs_by_thread_id,
        overview_finding_ids,
        raw_count: rows.len(),
    })
}

pub fn decode_diff_refs_json(raw: &str) -> Result<Option<GitLabDiffRefs>, DecodeFailure> {
    decode::<RawDiffRefsEnvelope>(raw)
        .map(|envelope| envelope.diff_refs.flatten().map(to_diff_refs))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry_json(entry: Value) -> Value {
        let mut row = json!({
            "iid": 1,
            "title": "Add the merge requests page",
            "web_url": "https://gitlab.com/acme/web/-/merge_requests/1",
            "source_branch": "feat/page",
            "target_branch": "main",
            "created_at": "2026-07-01T00:00:00Z",
            "updated_at": "2026-07-02T00:00:00Z",
        });
        for (key, value) in entry.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    fn list(rows: &[Value]) -> GitLabMergeRequestListBatch {
        let rows: Vec<Value> = rows.iter().cloned().map(entry_json).collect();
        decode_merge_request_list_json(&json!(rows).to_string()).unwrap()
    }

    fn detail(entry: Value) -> GitLabMergeRequestDetail {
        decode_merge_request_detail_json(&entry_json(entry).to_string()).unwrap()
    }

    #[test]
    fn reads_a_merge_request_as_a_change_request() {
        let batch = list(&[
            json!({
                "iid": 42,
                "author": { "username": "bilal", "name": "Bilal" },
                "state": "opened",
                "merge_status": "can_be_merged",
                "draft": false,
                "reviewers": [{ "username": "julius" }],
                "labels": ["backend", "  "],
            }),
            json!({
                "iid": 43,
                "labels": [
                    { "name": "bug", "color": "#E24329", "description": "Something is broken" },
                    { "name": " ", "color": "#000000" },
                ],
            }),
        ]);
        assert_eq!(batch.items.len(), 2);
        let first = &batch.items[0];
        assert_eq!(first.number, 42);
        let author = first.author.as_ref().unwrap();
        assert_eq!(
            (author.login.as_str(), author.name.as_deref()),
            ("bilal", Some("Bilal"))
        );
        assert_eq!(first.head_branch, "feat/page");
        assert_eq!(first.base_branch, "main");
        assert_eq!(first.state, "open");
        assert!(!first.is_draft);
        assert_eq!(first.mergeability, "mergeable");
        assert_eq!(first.review_request_logins, ["julius"]);
        assert_eq!(
            serde_json::to_value(&first.labels).unwrap(),
            json!([{ "name": "backend", "color": null }])
        );
        assert_eq!(
            serde_json::to_value(&batch.items[1].labels).unwrap(),
            json!([{ "name": "bug", "color": "#E24329", "description": "Something is broken" }])
        );
    }

    #[test]
    fn carries_assignees_only_when_gitlab_sends_them() {
        let batch = list(&[
            json!({ "assignees": [{ "username": "julius" }, { "username": " " }] }),
            json!({ "assignees": [] }),
            json!({ "assignees": null }),
        ]);
        let logins: Vec<Option<Vec<&str>>> = batch
            .items
            .iter()
            .map(|item| {
                item.assignees
                    .as_ref()
                    .map(|actors| actors.iter().map(|a| a.login.as_str()).collect())
            })
            .collect();
        assert_eq!(logins, [Some(vec!["julius"]), Some(vec![]), None]);
    }

    #[test]
    fn reads_state_draft_and_conflicts_of_a_row() {
        let merged = list(&[json!({ "state": "opened", "merged_at": "2026-07-03T00:00:00Z" })]);
        assert_eq!(merged.items[0].state, "merged");
        assert!(list(&[json!({ "work_in_progress": true })]).items[0].is_draft);
        let conflicted = list(&[json!({ "merge_status": "checking", "has_conflicts": true })]);
        assert_eq!(conflicted.items[0].mergeability, "conflicting");
    }

    #[test]
    fn skips_a_malformed_row_but_still_counts_it() {
        let raw = json!([{ "iid": "not a number" }, entry_json(json!({}))]).to_string();
        let batch = decode_merge_request_list_json(&raw).unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.raw_indexes, [1]);
        assert_eq!(batch.raw_count, 2);
    }

    #[test]
    fn reads_the_rebase_blocker() {
        for status in ["running", "success"] {
            let detail = detail(json!({
                "merge_status": "can_be_merged",
                "detailed_merge_status": "need_rebase",
                "has_conflicts": false,
                "head_pipeline": { "status": status },
            }));
            assert_eq!(detail.list_item.rebase_required, Some(true));
            assert_eq!(detail.list_item.mergeability, "mergeable");
        }
        let cleared = detail(json!({ "detailed_merge_status": "mergeable" }));
        assert_eq!(cleared.list_item.rebase_required, Some(false));
        for entry in [
            json!({}),
            json!({ "detailed_merge_status": "checking" }),
            json!({ "detailed_merge_status": "ci_still_running" }),
        ] {
            assert_eq!(detail(entry).list_item.rebase_required, None);
        }
    }

    #[test]
    fn reads_the_description_file_count_and_pipeline() {
        let read = detail(json!({
            "description": "Ships the page.",
            "changes_count": "3",
            "reviewers": [{ "username": "julius", "name": "Julius" }],
            "head_pipeline": {
                "status": "success",
                "web_url": "https://gitlab.com/acme/web/-/pipelines/9",
                "source": "merge_request_event",
            },
        }));
        assert_eq!(read.body, "Ships the page.");
        assert_eq!(read.changed_files, 3);
        assert_eq!(
            serde_json::to_value(&read.reviewers).unwrap(),
            json!([{ "login": "julius", "name": "Julius", "avatarUrl": null }])
        );
        assert_eq!(
            json!(read.checks),
            json!([{
                "name": "Pipeline",
                "status": "success",
                "description": "merge_request_event",
                "url": "https://gitlab.com/acme/web/-/pipelines/9",
            }])
        );
        assert_eq!(
            detail(json!({ "changes_count": "1000+" })).changed_files,
            1000
        );
    }

    #[test]
    fn maps_pipeline_statuses() {
        for (status, expected) in [
            ("canceled", "cancelled"),
            ("canceling", "cancelled"),
            ("scheduled", "pending"),
            (" SCHEDULED ", "pending"),
            ("manual", "neutral"),
        ] {
            let read = detail(json!({ "head_pipeline": { "status": status } }));
            assert_eq!(read.checks[0]["status"], expected, "{status}");
        }
    }

    #[test]
    fn reads_the_head_commit_and_diff_refs() {
        let sha = "afce4da4d5fe7d2fd0647b5b864526ea0a2827cb";
        for entry in [
            json!({ "sha": sha }),
            json!({ "sha": sha, "diff_refs": null }),
            json!({ "sha": sha, "merge_commit_sha": "0".repeat(40) }),
        ] {
            assert_eq!(detail(entry).head_sha.as_deref(), Some(sha));
        }
        for entry in [json!({}), json!({ "sha": null }), json!({ "sha": "  " })] {
            assert_eq!(detail(entry).head_sha, None);
        }
        let refs = detail(json!({
            "diff_refs": { "base_sha": "b", "start_sha": "s", "head_sha": "h" }
        }));
        assert_eq!(
            refs.diff_refs,
            Some(GitLabDiffRefs {
                base_sha: "b".into(),
                head_sha: "h".into(),
                start_sha: "s".into(),
            })
        );
        for entry in [
            json!({ "diff_refs": null }),
            json!({ "diff_refs": { "base_sha": null, "start_sha": "s", "head_sha": "h" } }),
        ] {
            assert_eq!(detail(entry).diff_refs, None);
        }
    }

    #[test]
    fn reads_auto_merge_divergence_and_merge_permission() {
        let armed = |entry| detail(entry).auto_merge_enabled;
        assert_eq!(
            armed(json!({ "merge_when_pipeline_succeeds": true })),
            Some(true)
        );
        assert_eq!(armed(json!({ "auto_merge_enabled": true })), Some(true));
        assert_eq!(
            armed(json!({ "merge_when_pipeline_succeeds": false })),
            Some(false)
        );
        assert_eq!(armed(json!({})), None);
        let squashed = detail(json!({ "auto_merge_enabled": true, "squash_on_merge": true }));
        assert_eq!(squashed.auto_merge_method.as_deref(), Some("squash"));
        let plain = detail(json!({
            "auto_merge_enabled": true, "squash": true, "squash_on_merge": false
        }));
        assert_eq!(plain.auto_merge_method, None);
        let behind = |entry| detail(entry).diverged_commits;
        assert_eq!(behind(json!({ "diverged_commits_count": 3 })), Some(3));
        assert_eq!(behind(json!({ "diverged_commits_count": 0 })), Some(0));
        assert_eq!(behind(json!({})), None);
        assert_eq!(behind(json!({ "diverged_commits_count": null })), None);
        assert!(detail(json!({})).viewer_can_merge);
        assert!(detail(json!({ "user": null })).viewer_can_merge);
    }

    #[test]
    fn reads_an_allowed_downstream_failure_as_neutral() {
        let raw = json!([
            { "name": "e2e", "allow_failure": true, "downstream_pipeline": { "status": "failed" } },
            { "name": "flaky", "allow_failure": true, "downstream_pipeline": { "status": "canceled" } },
            { "name": "must", "allow_failure": false, "downstream_pipeline": { "status": "canceled" } },
            { "name": "deploy", "allow_failure": false,
              "downstream_pipeline": { "status": "running" } },
            { "name": 7 },
        ])
        .to_string();
        let result = decode_trigger_job_checks_json(&raw).unwrap();
        let rows: Vec<_> = result
            .checks
            .iter()
            .map(|c| (c.name.as_str(), c.status.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("e2e", "neutral"),
                ("flaky", "neutral"),
                ("must", "cancelled"),
                ("deploy", "pending")
            ]
        );
        assert_eq!(result.raw_count, 5);
    }

    #[test]
    fn prefixes_merge_requests_and_skips_malformed_references() {
        let raw = json!([
            { "iid": 5, "title": "Ship it", "state": "merged" },
            { "iid": 6, "title": "Draft", "state": "opened" },
            { "iid": 7, "title": "Locked", "state": "locked" },
            { "title": "No iid", "state": "opened" },
        ])
        .to_string();
        let decoded = decode_reference_candidates_json(&raw, "change-request").unwrap();
        let rows: Vec<_> = decoded
            .items
            .iter()
            .map(|i| (i.reference.as_str(), i.number, i.state.as_str()))
            .collect();
        assert_eq!(
            rows,
            [("!5", 5, "merged"), ("!6", 6, "open"), ("!7", 7, "closed")]
        );
        assert_eq!(decoded.raw_count, 4);
        let issues = decode_reference_candidates_json(&raw, "issue").unwrap();
        assert_eq!(issues.items[0].reference, "#5");
    }

    #[test]
    fn decodes_why_gitlab_refuses_a_merge_from_its_detailed_status() {
        let blocker = |status: &str| {
            let raw = entry_json(json!({ "detailed_merge_status": status })).to_string();
            decode_merge_blocker_json(&raw).unwrap()
        };
        assert_eq!(
            blocker("discussions_not_resolved").as_deref(),
            Some("all threads must be resolved first")
        );
        assert_eq!(
            blocker(" DRAFT_STATUS ").as_deref(),
            Some("this merge request is a draft")
        );
        assert_eq!(
            blocker("not_approved").as_deref(),
            Some("this merge request needs approval first")
        );
        assert_eq!(
            blocker("need_rebase").as_deref(),
            Some("this merge request must be rebased first")
        );
        assert_eq!(blocker("mergeable"), None);
        assert_eq!(blocker("not_a_gitlab_status"), None);
        assert_eq!(
            detail(json!({ "detailed_merge_status": "discussions_not_resolved" }))
                .unresolved_threads_block_merge,
            Some(true)
        );
        assert_eq!(
            detail(json!({ "detailed_merge_status": "mergeable" })).unresolved_threads_block_merge,
            None
        );
    }
}
