#![allow(dead_code)]

//! Port of `packages/source-control-tanstack-source/src/server/tanStackSourceJson.ts` lines
//! 309–511, with the helpers of lines 236–277 they call, which part 1 does not hold.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;
use ortres_shared::js_text::{is_js_space, js_trim};
use regex::Regex;
use reqwest::Url;
use serde::Serialize;

use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::encode_uri_component;
use crate::forge::source_control_tanstack_source::server_tan_stack_source_json::{
    EpochMillis, SourceCheckRun, SourceCiJob, SourceCommits, SourceStack, SourceThread,
    SourceThreadSide, SourceTimeline, SourceTimelineItem, TimelineEntry,
};
use crate::forge::source_control_tanstack_source::shared_definition::without_owner_mark;
use crate::server_pull_request_checks::{PullRequestCheck as SortedCheck, sort_checks};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestReviewCommentDraft, PullRequestReviewPosition,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequestActivity, ProviderChangeRequestStack, ProviderChangeRequestStackLayer,
    PullRequestActor, PullRequestCheck, PullRequestComment, PullRequestCommit,
    PullRequestReviewThread, PullRequestThreadComment,
};

/// `None` for a time no date holds, where the TypeScript throws.
pub fn iso(millis: EpochMillis) -> Option<String> {
    if !millis.is_finite() {
        return None;
    }
    let at = jiff::Timestamp::from_millisecond(millis.trunc() as i64).ok()?;
    Some(at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

pub fn pull_url(host: &str, repository: &str, number: i64) -> String {
    format!(
        "https://{host}/@{}/pull/{number}",
        without_owner_mark(repository)
    )
}

/// A GitHub-synced pull request from a fork names its head only by its pull ref, and a private
/// one as `owner:branch`. A branch name holds no colon, so the owner is all that one can precede.
pub fn head_branch_name(head: &str) -> String {
    let head = head.strip_prefix("refs/heads/").unwrap_or(head);
    match head.split_once(':') {
        Some((owner, branch)) if !owner.is_empty() && !owner.contains('/') => branch.to_string(),
        _ => head.to_string(),
    }
}

pub fn to_actor(login: Option<&str>, host: &str) -> Option<PullRequestActor> {
    let login = login.filter(|login| !js_trim(login).is_empty())?;
    Some(PullRequestActor {
        is_bot: login.ends_with("[bot]").then_some(true),
        login: login.to_string(),
        name: None,
        avatar_url: Some(format!(
            "https://{host}/avatars/{}",
            encode_uri_component(login)
        )),
    })
}

/// `COMPLETED_STATUS`.
fn completed_status(conclusion: &str) -> Option<&'static str> {
    Some(match conclusion {
        "success" => "success",
        "neutral" | "stale" => "neutral",
        "skipped" => "skipped",
        "cancelled" => "cancelled",
        "action_required" => "action-required",
        _ => return None,
    })
}

fn check_status(run: &SourceCheckRun) -> &'static str {
    match run.status.as_str() {
        "completed" => {
            completed_status(run.conclusion.as_deref().unwrap_or_default()).unwrap_or("failure")
        }
        "waiting" => "action-required",
        _ => "pending",
    }
}

/// A Source CI job's page: its run, scrolled to the job. Also how its log is found again.
fn ci_job_url(job: &SourceCiJob) -> String {
    // A throwaway URL, whose query is written as URLSearchParams writes one.
    let query = Url::parse_with_params("https://localhost/", [("job", &job.key)])
        .ok()
        .and_then(|url| url.query().map(str::to_string))
        .unwrap_or_default();
    format!("{}?{query}", job.run_url)
}

/// The run and job a Source CI check's URL names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCiJobLink {
    pub run_id: String,
    pub job: String,
}

static CI_RUN_PATH: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^/@[^/]+/[^/]+/ci/([0-9a-f-]{8,})/?$").ok());

/// The run and job a Source CI check's URL names.
pub fn parse_ci_job_url(url: Option<&str>, host: &str) -> Option<SourceCiJobLink> {
    let parsed = Url::parse(url?).ok()?;
    if parsed.host_str() != Some(host) {
        return None;
    }
    let run_id = CI_RUN_PATH
        .as_ref()?
        .captures(parsed.path())?
        .get(1)?
        .as_str()
        .to_string();
    let (_, job) = parsed.query_pairs().find(|(name, _)| name == "job")?;
    (!job.is_empty()).then(|| SourceCiJobLink {
        run_id,
        job: job.into_owned(),
    })
}

fn first_line_without_heading(summary: &str) -> Option<String> {
    let line = summary.split('\n').next().unwrap_or_default();
    let text = line.trim_start_matches('#');
    let text = if text.len() == line.len() {
        line
    } else {
        text.trim_start_matches(is_js_space)
    };
    (!text.is_empty()).then(|| text.to_string())
}

/// Source lists every run of a commit's checks, so a re-run arrives beside the run it replaced.
/// The newest run of a name is the check's state; an older failure is history.
pub fn to_checks(
    runs: &[SourceCheckRun],
    jobs: &HashMap<String, SourceCiJob>,
    required: &HashSet<String>,
) -> Vec<PullRequestCheck> {
    let job_of = |run: &SourceCheckRun| {
        run.job_id
            .as_ref()
            .filter(|id| !id.is_empty())
            .and_then(|id| jobs.get(id))
    };
    let mut newest: IndexMap<String, (&SourceCheckRun, f64)> = IndexMap::new();
    for run in runs {
        if run.view.as_deref() == Some("superseded") {
            continue;
        }
        let name = match job_of(run) {
            Some(job) => format!("{}/{}", job.workflow, run.name),
            None => run.name.clone(),
        };
        let at = run.started_at.or(run.completed_at).unwrap_or(0.0);
        if newest.get(&name).is_none_or(|(_, held)| at > *held) {
            newest.insert(name, (run, at));
        }
    }
    let checks = newest
        .into_iter()
        .map(|(name, (run, _))| SortedCheck {
            name,
            status: check_status(run).to_string(),
            description: run.summary.as_deref().and_then(first_line_without_heading),
            url: match job_of(run) {
                Some(job) => Some(ci_job_url(job)),
                None => run.url.clone(),
            },
            native_id: None,
        })
        .collect();
    sort_checks(checks)
        .into_iter()
        .map(|check| PullRequestCheck {
            required: required.contains(&check.name).then_some(true),
            name: check.name,
            status: check.status,
            description: check.description,
            url: check.url,
            native_id: None,
            placeholder: None,
        })
        .collect()
}

/// A `PullRequestChecksState`.
pub fn checks_state_of(checks: &[PullRequestCheck]) -> Option<&'static str> {
    let has = |status: &str| checks.iter().any(|check| check.status == status);
    if has("failure") || has("cancelled") {
        Some("failing")
    } else if has("pending") || has("action-required") {
        Some("pending")
    } else {
        has("success").then_some("passing")
    }
}

fn visible(entry: &TimelineEntry) -> bool {
    entry
        .moderation
        .as_deref()
        .is_none_or(|moderation| moderation == "visible")
}

/// The time of an edit made after `at`.
fn edited_at(at: EpochMillis, updated_at: Option<EpochMillis>) -> Option<Option<String>> {
    match updated_at {
        Some(updated_at) if updated_at > at => iso(updated_at).map(Some),
        _ => Some(None),
    }
}

/// `toActivity`'s input.
#[derive(Debug, Clone, Copy)]
pub struct SourceActivityInput<'a> {
    pub timeline: &'a SourceTimeline,
    pub threads: &'a [SourceThread],
    pub commits: &'a SourceCommits,
    pub host: &'a str,
    pub repository: &'a str,
    pub number: i64,
}

/// `None` when Source sends a time no date holds, where the TypeScript throws.
pub fn to_activity(input: SourceActivityInput<'_>) -> Option<ProviderChangeRequestActivity> {
    let host = input.host;
    let page = pull_url(host, input.repository, input.number);
    let comments = input
        .timeline
        .timeline
        .iter()
        .filter_map(|item| match item {
            SourceTimelineItem::Entry(entry) if visible(entry) => Some(entry),
            _ => None,
        })
        .map(|entry| {
            let kind = if entry.review.is_some() {
                "review"
            } else if entry.path.is_some() {
                "review-comment"
            } else {
                "issue-comment"
            };
            Some(PullRequestComment {
                id: entry.id.to_string(),
                kind: kind.to_string(),
                author: to_actor(entry.author.as_deref(), host),
                body: entry.comment.clone().unwrap_or_default(),
                created_at: iso(entry.at)?,
                edited_at: edited_at(entry.at, entry.updated_at)?,
                url: Some(format!("{page}#comment-{}", entry.id)),
                path: entry.path.clone(),
                // `REVIEW_STATES` maps every state to itself, and any other passes through.
                review_state: entry.review.clone(),
                reactions: None,
                can_edit: None,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let review_threads = input
        .threads
        .iter()
        .filter(|thread| !js_trim(&thread.path).is_empty() && !thread.comments.is_empty())
        .map(|thread| {
            let comments = thread
                .comments
                .iter()
                .map(|comment| {
                    Some(PullRequestThreadComment {
                        id: comment.id.to_string(),
                        author: to_actor(comment.author.as_deref(), host),
                        body: comment.comment.clone().unwrap_or_default(),
                        created_at: iso(comment.at)?,
                        edited_at: edited_at(comment.at, comment.updated_at)?,
                        url: Some(format!("{page}#comment-{}", comment.id)),
                        review_url: None,
                        reactions: None,
                        can_edit: None,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(PullRequestReviewThread {
                id: thread.id.to_string(),
                path: thread.path.clone(),
                line: thread.line.filter(|line| *line > 0),
                side: match thread.side {
                    SourceThreadSide::Old => "left",
                    SourceThreadSide::New => "right",
                }
                .to_string(),
                is_resolved: thread.resolved,
                is_outdated: thread.outdated,
                comments,
                comment_count: None,
                next_comments_cursor: None,
                can_resolve: None,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let commits = input
        .commits
        .commits
        .iter()
        .flatten()
        .map(|commit| {
            Some(PullRequestCommit {
                oid: commit.sha.clone(),
                message_headline: commit.title.clone(),
                committed_date: iso(commit.author.timestamp * 1_000.0)?,
                additions: None,
                deletions: None,
                authors: None,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ProviderChangeRequestActivity {
        author: None,
        reviewers: None,
        comment_count: comments.len() as i64,
        comments,
        comments_truncated: input.timeline.next.is_some(),
        review_threads_truncated: None,
        review_threads,
        overview_threads: None,
        commits,
        reactions: None,
    })
}

/// `states` holds the `PullRequestState` of each layer read.
pub fn to_stack(
    stack: &SourceStack,
    host: &str,
    repository: &str,
    states: &HashMap<i64, String>,
) -> Option<ProviderChangeRequestStack> {
    let [bottom, _, ..] = stack.members.as_slice() else {
        return None;
    };
    Some(ProviderChangeRequestStack {
        id: format!("{repository}#{}", bottom.number),
        number: bottom.number,
        url: pull_url(host, repository, bottom.number),
        base: bottom.base_ref.clone(),
        layers: stack
            .members
            .iter()
            .map(|member| ProviderChangeRequestStackLayer {
                title: Some(member.title.clone()),
                is_draft: Some(member.draft),
                head_sha: None,
                number: member.number,
                head_branch: head_branch_name(&member.head_ref),
                state: states
                    .get(&member.number)
                    .cloned()
                    .unwrap_or_else(|| "open".to_string()),
            })
            .collect(),
    })
}

/// What `toReviewComment` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceReviewComment {
    pub path: String,
    pub side: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    pub commit_id: String,
    pub body: String,
}

/// The line comment a review draft names, as Source's review takes it.
pub fn to_review_comment(
    draft: &PullRequestReviewCommentDraft,
    commit_id: &str,
) -> SourceReviewComment {
    let line = |position: &PullRequestReviewPosition| {
        let is_old = match position.kind.as_str() {
            "added" => false,
            "deleted" => true,
            _ => position.side.as_deref() == Some("left"),
        };
        if is_old {
            ("old", position.old_line)
        } else {
            ("new", position.new_line)
        }
    };
    let (side, end) = line(&draft.position);
    let start_line = draft
        .start_position
        .as_ref()
        .map(line)
        .filter(|(start_side, _)| *start_side == side)
        .and_then(|(_, start)| start)
        .filter(|start| end.is_some_and(|end| *start < end));
    SourceReviewComment {
        path: draft.path.clone(),
        side,
        line: end,
        start_line,
        commit_id: commit_id.to_string(),
        body: draft.body.clone(),
    }
}

// The classes leave out what JavaScript's `.` does, so the last one ends where its `$` matches.
static SECTION_START: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?mR)^diff --git a/[^\n\r\u{2028}\u{2029}]* b/([^\n\r\u{2028}\u{2029}]*)").ok()
});

/// The sections of a unified patch, by the path each one changes.
pub fn patch_sections(patch: &str) -> IndexMap<String, String> {
    let starts: Vec<(usize, &str)> = SECTION_START
        .iter()
        .flat_map(|pattern| pattern.captures_iter(patch))
        .filter_map(|found| Some((found.get(0)?.start(), found.get(1)?.as_str())))
        .collect();
    let mut sections = IndexMap::new();
    for (index, (start, path)) in starts.iter().enumerate() {
        let end = starts.get(index + 1).map_or(patch.len(), |(next, _)| *next);
        let section = &patch[*start..end];
        let newline = if section.ends_with('\n') { "" } else { "\n" };
        sections.insert((*path).to_string(), format!("{section}{newline}"));
    }
    sections
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    const HOST: &str = "source.tanstack.com";

    fn run(fields: Value) -> SourceCheckRun {
        let mut run = json!({
            "view": "full",
            "status": "completed",
            "conclusion": "success",
            "startedAt": 1,
            "completedAt": 2,
            "summary": null,
        });
        run.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        serde_json::from_value(run).unwrap()
    }

    // Shapes from `GET /check-runs?sha=` on TanStack/ai: Source CI jobs carry a job id, checks
    // synced from GitHub a url and a source.
    fn job() -> SourceCiJob {
        SourceCiJob {
            run_id: "b524c952-431d-885f-255c-bf2fbf8addb2".to_string(),
            workflow: "pr".to_string(),
            key: "test (shard: 1)".to_string(),
            run_url: format!("https://{HOST}/@TanStack/ai/ci/b524c952-431d-885f-255c-bf2fbf8addb2"),
        }
    }

    #[test]
    fn names_source_ci_jobs_by_workflow_links_their_log_and_keeps_a_re_runs_newest_result() {
        let job = job();
        let runs = [
            run(json!({
                "jobId": "old", "name": "test (shard: 1)", "conclusion": "failure", "startedAt": 1,
            })),
            // A job Source CI has not reported a run for yet still shows, under its own name.
            run(json!({
                "jobId": "unread", "name": "lint", "conclusion": "failure", "startedAt": 0,
            })),
            run(json!({
                "jobId": "new", "name": "test (shard: 1)", "startedAt": 5,
                "summary": "### Passed\nmore",
            })),
            run(json!({
                "jobId": "", "name": "CodeRabbit", "status": "in_progress", "conclusion": null,
                "url": "https://coderabbit.ai", "source": "github",
            })),
        ];
        let jobs = HashMap::from([
            ("old".to_string(), job.clone()),
            ("new".to_string(), job.clone()),
        ]);
        let required = HashSet::from(["pr/test (shard: 1)".to_string()]);
        let checks = to_checks(&runs, &jobs, &required);
        assert_eq!(
            serde_json::to_value(&checks).unwrap(),
            json!([
                { "name": "lint", "status": "failure", "description": null, "url": null },
                {
                    "name": "pr/test (shard: 1)",
                    "status": "success",
                    "description": "Passed",
                    "url": format!("{}?job=test+%28shard%3A+1%29", job.run_url),
                    "required": true,
                },
                {
                    "name": "CodeRabbit",
                    "status": "pending",
                    "description": null,
                    "url": "https://coderabbit.ai",
                },
            ])
        );
        assert_eq!(checks_state_of(&checks), Some("failing"));
        let required = checks
            .iter()
            .find(|check| check.required == Some(true))
            .unwrap();
        assert_eq!(
            parse_ci_job_url(required.url.as_deref(), HOST),
            Some(SourceCiJobLink {
                run_id: job.run_id,
                job: job.key,
            })
        );
        assert_eq!(parse_ci_job_url(Some("https://coderabbit.ai"), HOST), None);
        assert_eq!(parse_ci_job_url(None, HOST), None);
        let no_job = format!("{}?job=", job.run_url);
        assert_eq!(parse_ci_job_url(Some(&no_job), HOST), None);
    }

    #[test]
    fn reads_each_run_status_and_leaves_out_superseded_runs() {
        for (status, conclusion, expected) in [
            ("completed", Some("success"), "success"),
            ("completed", Some("neutral"), "neutral"),
            ("completed", Some("stale"), "neutral"),
            ("completed", Some("skipped"), "skipped"),
            ("completed", Some("cancelled"), "cancelled"),
            ("completed", Some("action_required"), "action-required"),
            ("completed", Some("timed_out"), "failure"),
            ("completed", None, "failure"),
            ("waiting", None, "action-required"),
            ("queued", None, "pending"),
        ] {
            let run = run(json!({ "name": "a", "status": status, "conclusion": conclusion }));
            assert_eq!(check_status(&run), expected);
        }
        let superseded = [run(json!({ "name": "a", "view": "superseded" }))];
        assert!(to_checks(&superseded, &HashMap::new(), &HashSet::new()).is_empty());
    }

    #[test]
    fn a_checks_state_is_its_worst_status() {
        let state = |statuses: &[&str]| {
            let checks: Vec<PullRequestCheck> = statuses
                .iter()
                .map(|status| {
                    serde_json::from_value(json!({
                        "name": "a", "status": status, "description": null, "url": null,
                    }))
                    .unwrap()
                })
                .collect();
            checks_state_of(&checks)
        };
        assert_eq!(state(&["success", "cancelled", "pending"]), Some("failing"));
        assert_eq!(state(&["success", "action-required"]), Some("pending"));
        assert_eq!(state(&["skipped", "success"]), Some("passing"));
        assert_eq!(state(&["skipped", "neutral"]), None);
    }

    fn draft(fields: Value) -> SourceReviewComment {
        let mut draft = json!({ "path": "a.ts", "body": "x" });
        draft
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        to_review_comment(&serde_json::from_value(draft).unwrap(), "sha")
    }

    #[test]
    fn anchors_added_and_right_side_lines_on_new_deleted_and_left_side_lines_on_old() {
        let at = |position: Value| {
            let comment = draft(json!({ "position": position }));
            (comment.side, comment.line)
        };
        assert_eq!(
            at(json!({ "kind": "added", "newLine": 4 })),
            ("new", Some(4))
        );
        assert_eq!(
            at(json!({ "kind": "deleted", "oldLine": 3 })),
            ("old", Some(3))
        );
        let context =
            |side: &str| at(json!({ "kind": "context", "oldLine": 3, "newLine": 5, "side": side }));
        assert_eq!(context("left"), ("old", Some(3)));
        assert_eq!(context("right"), ("new", Some(5)));
        let range = draft(json!({
            "startPosition": { "kind": "added", "newLine": 2 },
            "position": { "kind": "added", "newLine": 4 },
        }));
        assert_eq!(
            serde_json::to_value(range).unwrap(),
            json!({
                "path": "a.ts",
                "side": "new",
                "line": 4,
                "startLine": 2,
                "commitId": "sha",
                "body": "x",
            })
        );
        for start in [
            json!({ "kind": "deleted", "oldLine": 2 }),
            json!({ "kind": "added", "newLine": 4 }),
        ] {
            let comment = draft(json!({
                "startPosition": start,
                "position": { "kind": "added", "newLine": 4 },
            }));
            assert_eq!(comment.start_line, None);
        }
    }

    #[test]
    fn splits_a_unified_patch_by_the_path_each_section_changes() {
        let patch = "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n-a\n+b\n\
                     diff --git a/old.ts b/new.ts\nsimilarity index 100%\n";
        let sections = patch_sections(patch);
        assert_eq!(sections.keys().collect::<Vec<_>>(), ["a.ts", "new.ts"]);
        assert_eq!(
            sections["new.ts"],
            "diff --git a/old.ts b/new.ts\nsimilarity index 100%\n"
        );
        assert!(patch_sections("").is_empty());
        let unended = patch_sections("diff --git a/a.ts b/a.ts\r\nindex 1");
        assert_eq!(unended["a.ts"], "diff --git a/a.ts b/a.ts\r\nindex 1\n");
    }

    #[test]
    fn tells_conversation_comments_line_comments_and_reviews_apart_and_hides_held_ones() {
        let timeline: SourceTimeline = serde_json::from_value(json!({
            "timeline": [
                { "id": 1, "comment": "hi", "author": "alice", "at": 1_000, "moderation": "visible" },
                {
                    "id": 2, "comment": null, "author": "spam", "at": 2_000,
                    "moderation": "quarantined",
                },
                { "id": 3, "comment": "LGTM", "author": "bob", "at": 3_000, "review": "approved" },
                {
                    "id": 4, "comment": "nit", "author": "bob", "at": 3_000, "path": "a.ts",
                    "reviewId": 3,
                },
            ],
            "next": null,
        }))
        .unwrap();
        let threads: Vec<SourceThread> = serde_json::from_value(json!([{
            "id": 4,
            "path": "a.ts",
            "side": "old",
            "line": 2,
            "outdated": false,
            "resolved": true,
            "comments": [{ "id": 4, "comment": "nit", "author": "bob", "at": 3_000 }],
        }]))
        .unwrap();
        let commits: SourceCommits = serde_json::from_value(json!({
            "baseSha": null,
            "headSha": null,
            "mergeBaseSha": null,
            "available": true,
            "commitsTruncated": false,
            "commits": [{
                "sha": "abc", "title": "fix", "author": { "name": "Bob", "timestamp": 3 },
            }],
        }))
        .unwrap();
        let activity = to_activity(SourceActivityInput {
            timeline: &timeline,
            threads: &threads,
            commits: &commits,
            host: HOST,
            repository: "TanStack/ai",
            number: 9,
        })
        .unwrap();
        let comments: Vec<_> = activity
            .comments
            .iter()
            .map(|comment| {
                (
                    comment.id.as_str(),
                    comment.kind.as_str(),
                    comment.review_state.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            comments,
            [
                ("1", "issue-comment", None),
                ("3", "review", Some("approved")),
                ("4", "review-comment", None),
            ]
        );
        assert_eq!(
            activity.comments[0].url,
            Some(format!("https://{HOST}/@TanStack/ai/pull/9#comment-1"))
        );
        assert_eq!(
            pull_url(HOST, "%40TanStack/ai", 9),
            format!("https://{HOST}/@TanStack/ai/pull/9")
        );
        let [thread] = activity.review_threads.as_slice() else {
            panic!("one thread");
        };
        assert_eq!(
            (thread.id.as_str(), thread.path.as_str(), thread.line),
            ("4", "a.ts", Some(2))
        );
        assert_eq!((thread.side.as_str(), thread.is_resolved), ("left", true));
        assert_eq!(
            serde_json::to_value(&activity.commits).unwrap(),
            json!([{
                "oid": "abc",
                "messageHeadline": "fix",
                "committedDate": "1970-01-01T00:00:03.000Z",
            }])
        );
        assert_eq!(
            (activity.comment_count, activity.comments_truncated),
            (3, false)
        );
    }

    #[test]
    fn an_edit_is_a_later_update_and_an_impossible_time_is_no_activity() {
        assert_eq!(edited_at(1.0, Some(1.0)), Some(None));
        assert_eq!(
            edited_at(1.0, Some(2.0)),
            Some(Some("1970-01-01T00:00:00.002Z".to_string()))
        );
        assert_eq!(edited_at(1.0, Some(f64::MAX)), None);
        assert_eq!(iso(1.9).as_deref(), Some("1970-01-01T00:00:00.001Z"));
    }

    #[test]
    fn a_stack_has_two_layers_or_more() {
        let member = |number: i64| {
            json!({
                "number": number,
                "title": format!("t{number}"),
                "headRef": format!("refs/heads/b{number}"),
                "baseRef": "main",
                "draft": number == 2,
            })
        };
        let stack = |members: Vec<Value>| {
            let stack = serde_json::from_value(json!({ "members": members })).unwrap();
            let states = HashMap::from([(1, "merged".to_string())]);
            to_stack(&stack, HOST, "TanStack/ai", &states)
        };
        assert_eq!(stack(vec![]), None);
        assert_eq!(stack(vec![member(1)]), None);
        assert_eq!(
            serde_json::to_value(stack(vec![member(1), member(2)])).unwrap(),
            json!({
                "id": "TanStack/ai#1",
                "number": 1,
                "url": format!("https://{HOST}/@TanStack/ai/pull/1"),
                "base": "main",
                "layers": [
                    {
                        "title": "t1", "isDraft": false, "number": 1, "headBranch": "b1",
                        "state": "merged",
                    },
                    {
                        "title": "t2", "isDraft": true, "number": 2, "headBranch": "b2",
                        "state": "open",
                    },
                ],
            })
        );
    }

    #[test]
    fn reads_head_names_and_actors() {
        for (head, name) in [
            ("refs/heads/feat/a", "feat/a"),
            ("alice:fix", "fix"),
            ("refs/pull/3/head", "refs/pull/3/head"),
            (":fix", ":fix"),
        ] {
            assert_eq!(head_branch_name(head), name);
        }
        assert_eq!(to_actor(None, HOST), None);
        assert_eq!(to_actor(Some(" "), HOST), None);
        let bot = to_actor(Some("renovate[bot]"), HOST).unwrap();
        assert_eq!(bot.is_bot, Some(true));
        assert_eq!(
            bot.avatar_url,
            Some(format!("https://{HOST}/avatars/renovate%5Bbot%5D"))
        );
        assert_eq!(to_actor(Some("alice"), HOST).unwrap().is_bot, None);
    }
}
