#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Ports of `GitLabPullRequestProvider.test.ts` and `GitLabPullRequestProvider.rateLimit.test.ts`.
//! TS mocks the CLI service; here the real CLI runs over a fake `glab`.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::ExecuteInput;
use crate::forge::source_control_gitlab::server_git_lab_cli::{
    ExecutionContext, GitLabCliAuthenticationError, GitLabCliCommandError,
    GitLabCliRateLimitError, GitLabCliUnavailableError,
};
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::git_lab_unknown_label_error::Execute;
use crate::server_source_control_host::SourceControlProcessOutput;

const DETAIL: &str = "projects/acme%2Fweb/merge_requests/7?include_diverged_commits_count=true";
const CAPABILITIES: &str = "projects/acme%2Fweb?license=false";
const WEB_URL: &str = "https://gitlab.com/acme/web/-/merge_requests/7";
const CREATED: &str = "2026-07-01T00:00:00Z";

#[derive(Clone, Copy, PartialEq)]
enum Failure {
    Authentication,
    Unavailable,
    RateLimit,
    Command,
}

impl Failure {
    fn error(self) -> GitLabCliError {
        let context = ExecutionContext {
            operation: "execute",
            command: "glab",
            cwd: "/w".to_string(),
            cause: None,
        };
        match self {
            Self::Authentication => {
                GitLabCliError::Authentication(GitLabCliAuthenticationError { context })
            }
            Self::Unavailable => GitLabCliError::Unavailable(GitLabCliUnavailableError { context }),
            Self::RateLimit => GitLabCliError::RateLimit(GitLabCliRateLimitError { context }),
            Self::Command => GitLabCliError::Command(GitLabCliCommandError {
                context,
                user_facing_detail: None,
            }),
        }
    }
}

/// Which call an override answers: a REST path, or words of a GraphQL query.
type Matcher = fn(&str, &str) -> bool;

#[derive(Default)]
struct Glab {
    calls: Mutex<Vec<ExecuteInput>>,
    failures: Mutex<Vec<(Matcher, Failure)>>,
    answers: Mutex<Vec<(Matcher, Value)>>,
    raw_answers: Mutex<Vec<(Matcher, String)>>,
    detail: Mutex<Value>,
    can_merge: AtomicBool,
    clock: AtomicI64,
}

impl Glab {
    fn new() -> Arc<Self> {
        let glab = Self::default();
        glab.can_merge.store(true, Ordering::SeqCst);
        *glab.detail.lock().unwrap() = json!({});
        Arc::new(glab)
    }

    fn fail(&self, matcher: Matcher, failure: Failure) {
        self.failures.lock().unwrap().push((matcher, failure));
    }

    fn answer(&self, matcher: Matcher, value: Value) {
        self.answers.lock().unwrap().push((matcher, value));
    }

    fn answer_raw(&self, matcher: Matcher, value: String) {
        self.raw_answers.lock().unwrap().push((matcher, value));
    }

    fn set_detail(&self, fields: Value) {
        *self.detail.lock().unwrap() = fields;
    }

    fn respond(&self, input: &ExecuteInput) -> Result<String, GitLabCliError> {
        let path = input.args.get(1).cloned().unwrap_or_default();
        let query = input.stdin.clone().unwrap_or_default();
        for (matcher, failure) in self.failures.lock().unwrap().iter() {
            if matcher(&path, &query) {
                return Err(failure.error());
            }
        }
        for (matcher, value) in self.answers.lock().unwrap().iter() {
            if matcher(&path, &query) {
                return Ok(value.to_string());
            }
        }
        for (matcher, value) in self.raw_answers.lock().unwrap().iter() {
            if matcher(&path, &query) {
                return Ok(value.clone());
            }
        }
        let value = if path == "graphql" {
            json!({ "data": {
                "metadata": { "enterprise": false, "version": "16.0.0" },
                "project": {
                    "mergeRequests": { "nodes": [
                        { "iid": "7", "diffStatsSummary": { "additions": 2, "deletions": 1 } },
                    ] },
                    "mergeRequest": {
                        "userPermissions": { "adminMergeRequest": true },
                        "diffStatsSummary": { "fileCount": 1 },
                        "diffStats": [{ "path": "src/a.ts", "additions": 2, "deletions": 1 }],
                    },
                },
            } })
        } else if path.contains("/notes?")
            || path.contains("/commits?")
            || path.contains("/discussions?")
            || path.contains("/labels?")
            || path.contains("/users?")
        {
            json!([])
        } else if path.contains("merge_requests/") {
            let host = input.host.clone().unwrap_or_default();
            let mut detail = json!({
                "iid": 7,
                "title": "Merge request 7",
                "web_url": format!("https://{host}/acme/web/-/merge_requests/7"),
                "source_branch": "feat/page",
                "target_branch": "main",
                "created_at": CREATED,
                "updated_at": CREATED,
                "user": { "can_merge": self.can_merge.load(Ordering::SeqCst) },
                "diff_refs": refs("2"),
            });
            for (key, value) in self.detail.lock().unwrap().as_object().unwrap() {
                detail[key.as_str()] = value.clone();
            }
            detail
        } else if path == "user" {
            json!({ "username": "reviewer" })
        } else {
            json!({ "merge_method": "merge", "squash_option": "default_off" })
        };
        Ok(value.to_string())
    }

    fn calls(&self) -> Vec<ExecuteInput> {
        self.calls.lock().unwrap().clone()
    }

    fn count(&self, path: &str) -> usize {
        (self.calls().iter())
            .filter(|call| call.args.get(1).is_some_and(|arg| arg == path))
            .count()
    }

    fn provider(self: &Arc<Self>) -> GitLabPullRequestProvider {
        let glab = Arc::clone(self);
        let execute: Execute = Arc::new(move |input| {
            let answered = glab
                .respond(&input)
                .map(|stdout| SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: Some(false),
                    stderr_invalid_utf8: None,
                });
            glab.calls.lock().unwrap().push(input);
            Box::pin(async move { answered })
        });
        let clock = Arc::clone(self);
        make(
            Arc::new(GitLabPullRequestCli::make(execute)),
            Arc::new(move || clock.clock.load(Ordering::SeqCst)),
        )
    }
}

fn refs(revision: &str) -> Value {
    json!({
        "base_sha": format!("base{revision}"),
        "start_sha": format!("start{revision}"),
        "head_sha": format!("head{revision}"),
    })
}

#[tokio::test]
async fn queues_merge_requests_in_a_merge_train_project_and_reports_the_car() {
    let glab = Glab::new();
    glab.set_detail(json!({
        "state": "opened",
        "auto_merge_enabled": true,
        "target_branch": "main",
    }));
    glab.answer(
        |path, _| path == CAPABILITIES,
        json!({
            "merge_method": "merge",
            "squash_option": "default_off",
            "merge_trains_enabled": true,
        }),
    );
    glab.answer(
        |path, _| path.starts_with("projects/acme%2Fweb/merge_trains/main?"),
        json!([{ "merge_request": { "iid": 7 }, "status": "idle" }]),
    );
    let provider = glab.provider();

    let detail = provider
        .get_change_request_json(&reference(), 7)
        .await
        .unwrap();
    assert_eq!(
        detail["mergeQueue"],
        json!({ "state": "queued", "position": 1 })
    );
    assert_eq!(detail["autoMergeEnabled"], json!(true));
    assert!(
        detail["mergeCapabilities"]
            .get("mergeTrainsEnabled")
            .is_none()
    );

    let summary = provider
        .run_action_json(&reference(), 7, PullRequestAction::Merge, None, false, None)
        .await
        .unwrap();
    assert_eq!(
        summary["mergeQueue"],
        json!({ "state": "queued", "position": 1 })
    );
    let merge = glab
        .calls()
        .into_iter()
        .find(|call| {
            call.args.first().map(String::as_str) == Some("mr")
                && call.args.get(1).map(String::as_str) == Some("merge")
        })
        .unwrap();
    assert!(
        merge.args.iter().any(|arg| arg == "--auto-merge=true"),
        "{:?}",
        merge.args
    );
}

fn reference() -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/w".to_string(),
        repository: "acme/web".to_string(),
        host: "gitlab.com".to_string(),
    }
}

fn listing() -> ListChangeRequestsInput {
    ListChangeRequestsInput {
        repository: reference(),
        state: "open".to_string(),
        involvement: PullRequestInvolvement::All,
        viewer: "julius".to_string(),
        limit: 2,
        query: None,
        cursor: None,
        filters: None,
    }
}

fn row(number: i64) -> Value {
    json!({
        "iid": number,
        "title": format!("Merge request {number}"),
        "web_url": format!("https://gitlab.com/acme/web/-/merge_requests/{number}"),
        "source_branch": "feat/page",
        "target_branch": "main",
        "created_at": CREATED,
        "updated_at": CREATED,
    })
}

fn rest_list(path: &str, _: &str) -> bool {
    path.starts_with("projects/acme%2Fweb/merge_requests?")
}

fn list_states(path: &str, query: &str) -> bool {
    path == "graphql" && query.contains("approvedBy") && !query.contains("sourceBranch")
}

fn notes(path: &str, _: &str) -> bool {
    path.contains("/notes?")
}

fn discussions(path: &str, _: &str) -> bool {
    path.contains("/discussions?")
}

fn commits(path: &str, _: &str) -> bool {
    path.contains("/commits?")
}

fn awards(path: &str, query: &str) -> bool {
    path == "graphql" && query.contains("awardEmoji")
}

fn graphql(path: &str, _: &str) -> bool {
    path == "graphql"
}

fn detail_path(path: &str, _: &str) -> bool {
    path == DETAIL
}

fn note(id: i64, author: &str) -> Value {
    json!({
        "id": id, "body": "Keep this comment", "created_at": CREATED,
        "author": { "username": author },
    })
}

fn file_discussion(id: &str, note_id: i64, revision: Option<&str>) -> Value {
    let mut position = json!({ "position_type": "text", "new_path": "src/a.ts", "new_line": 3 });
    if let Some(revision) = revision {
        for (key, value) in refs(revision).as_object().unwrap() {
            position[key.as_str()] = value.clone();
        }
    }
    let mut first = note(note_id, "julius");
    first["position"] = position;
    json!({ "id": id, "notes": [first] })
}

fn ids(value: &Value) -> Vec<&str> {
    (value.as_array().unwrap().iter())
        .map(|item| item["id"].as_str().unwrap())
        .collect()
}

async fn activity(provider: &GitLabPullRequestProvider) -> Value {
    json!(
        provider
            .get_change_request_activity(&reference(), 7)
            .await
            .unwrap()
    )
}

// GitLabPullRequestProvider.test.ts:13
#[tokio::test]
async fn keeps_reads_and_writes_on_the_selected_host() {
    for (action, reads) in [
        // A merge reads again whether the project has merge trains on.
        (PullRequestAction::Merge, 15),
        (PullRequestAction::DisableAutoMerge, 13),
    ] {
        let glab = Glab::new();
        let provider = glab.provider();
        let selected = "gitlab.example.test:8443";
        let reference = ProviderRepositoryRef {
            host: selected.to_string(),
            ..reference()
        };
        let detail = provider.get_change_request(&reference, 7).await.unwrap();
        let detail = json!(detail);
        assert_eq!(
            (&detail["additions"], &detail["deletions"]),
            (&json!(2), &json!(1))
        );
        let summary = provider.get_change_request_summary(&reference, 7).await;
        assert_eq!(json!(summary.unwrap())["additions"], 2);
        let stats = provider
            .list_change_request_stats("/w", selected, &[("acme/web".to_string(), 7)])
            .await
            .unwrap();
        assert_eq!(
            (stats[0].number, stats[0].additions, stats[0].deletions),
            (7, 2, 1)
        );
        let files = provider.get_file_stats(&reference, 7).await.unwrap();
        assert_eq!(files.files[0].path, "src/a.ts");
        assert!(!files.truncated);
        let viewer = provider.get_viewer("/w", Some(selected)).await.unwrap();
        assert_eq!(viewer, "reviewer");
        provider
            .list_repository_labels(&reference, None)
            .await
            .unwrap();
        provider
            .search_repository_authors(&reference, None)
            .await
            .unwrap();
        provider
            .run_action(&reference, 7, action, None, false, None)
            .await
            .unwrap();

        let calls = glab.calls();
        assert!(
            calls
                .iter()
                .all(|call| call.host.as_deref() == Some(selected))
        );
        let (writes, read): (Vec<_>, Vec<_>) = calls.iter().partition(|call| {
            call.args[0] == "mr"
                || (call.args.iter().any(|arg| arg == "POST") && call.args[1] != "graphql")
        });
        assert_eq!((read.len(), writes.len()), (reads, 1));
        assert_eq!(
            detail["url"],
            format!("https://{selected}/acme/web/-/merge_requests/7")
        );
    }
}

// GitLabPullRequestProvider.test.ts:125
#[test]
fn offers_everything_to_a_viewer_who_can_merge() {
    let permissions = git_lab_viewer_permissions(GitLabViewerPermissionsInput {
        viewer_can_merge: true,
        viewer_can_delete_branch: Some(true),
        viewer_can_edit_labels: Some(true),
        ..Default::default()
    });
    assert_eq!(
        json!(permissions.actions),
        json!([
            "merge",
            "ready",
            "draft",
            "close",
            "reopen",
            "update-branch",
            "enable-auto-merge",
            "disable-auto-merge",
            "revert",
            "delete-branch",
        ])
    );
    assert!(permissions.comment && permissions.resolve && permissions.request_reviewers);
    assert_eq!(
        permissions.verdicts,
        ["comment", "approve", "request-changes"]
    );
    assert_eq!(permissions.maintainer_edits, Some(false));
    assert_eq!(permissions.labels, Some(true));
    assert_eq!(permissions.update_methods, Some(vec!["rebase".to_string()]));
}

// GitLabPullRequestProvider.test.ts:156
#[test]
fn keeps_merge_from_a_viewer_who_cannot() {
    let permissions = git_lab_viewer_permissions(GitLabViewerPermissionsInput::default());
    assert_eq!(permissions.actions, ["ready", "draft", "close", "reopen"]);
    assert_eq!(permissions.labels, Some(false));
    assert_eq!(permissions.update_methods, None);
}

// GitLabPullRequestProvider.test.ts:197
#[tokio::test]
async fn preview_and_summary_skip_project_settings_and_fork_permissions() {
    for preview in [true, false] {
        let glab = Glab::new();
        glab.set_detail(
            json!({ "allow_collaboration": false, "source_project_id": 2,
            "target_project_id": 1 }),
        );
        let provider = glab.provider();
        if preview {
            let read = provider.get_change_request_preview(&reference(), 7).await;
            assert_eq!(json!(read.unwrap())["url"], WEB_URL);
        } else {
            let read = provider.get_change_request_summary(&reference(), 7).await;
            assert_eq!(json!(read.unwrap())["url"], WEB_URL);
        }
        assert_eq!(glab.count(CAPABILITIES), 0);
        assert!(!glab.calls().iter().any(|call| {
            call.stdin
                .as_deref()
                .is_some_and(|query| query.contains("allowCollaboration"))
        }));
    }
}

// GitLabPullRequestProvider.test.ts:246 and :255
#[tokio::test]
async fn reads_how_far_a_branch_has_fallen_behind() {
    for (diverged, comparison) in [
        (Some(3), "behind"),
        (Some(0), "up-to-date"),
        (None, "unknown"),
    ] {
        let glab = Glab::new();
        if let Some(count) = diverged {
            glab.set_detail(json!({ "diverged_commits_count": count }));
        }
        let detail = glab.provider().get_change_request(&reference(), 7).await;
        let detail = json!(detail.unwrap());
        assert_eq!(detail["baseComparison"], comparison);
        assert_eq!(detail["behindBy"].as_i64(), diverged);
    }
}

// GitLabPullRequestProvider.test.ts:266 and :297
#[tokio::test]
async fn fills_in_line_counts_without_merge_settings_for_summaries() {
    let glab = Glab::new();
    let provider = glab.provider();
    let summary = provider.get_change_request_summary(&reference(), 7).await;
    let summary = json!(summary.unwrap());
    assert_eq!(
        (&summary["additions"], &summary["deletions"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(glab.count(CAPABILITIES), 0);
    let detail = provider.get_change_request(&reference(), 7).await;
    assert_eq!(json!(detail.unwrap())["additions"], 2);
}

// GitLabPullRequestProvider.test.ts:276
#[tokio::test]
async fn reports_an_unauthenticated_line_count_read() {
    let glab = Glab::new();
    glab.fail(
        |path, query| path == "graphql" && !query.contains("adminMergeRequest"),
        Failure::Authentication,
    );
    let error = glab
        .provider()
        .get_change_request(&reference(), 7)
        .await
        .unwrap_err();
    assert_eq!(error.reason, "unauthenticated");
}

// GitLabPullRequestProvider.test.ts:384
#[tokio::test]
async fn asks_for_a_projects_merge_methods_once() {
    let glab = Glab::new();
    let provider = glab.provider();
    for number in [7, 7, 8] {
        provider
            .get_change_request(&reference(), number)
            .await
            .unwrap();
    }
    assert_eq!(glab.count(CAPABILITIES), 1);
}

// GitLabPullRequestProvider.test.ts:396
#[tokio::test]
async fn answers_checks_from_the_merge_request_just_read() {
    let glab = Glab::new();
    let provider = glab.provider();
    provider.get_change_request(&reference(), 7).await.unwrap();
    provider
        .get_change_request_checks(&reference(), 7)
        .await
        .unwrap();
    assert_eq!(glab.count(DETAIL), 1);
    provider
        .get_change_request_summary(&reference(), 7)
        .await
        .unwrap();
    assert_eq!(glab.count(DETAIL), 2);
}

// GitLabPullRequestProvider.test.ts:413
#[tokio::test]
async fn reads_a_merge_request_again_after_a_write() {
    for labels in [false, true] {
        let glab = Glab::new();
        let provider = glab.provider();
        provider.get_change_request(&reference(), 7).await.unwrap();
        // The write itself may fail on the fake's answers; the cached read is dropped either way.
        if labels {
            let _ = provider
                .set_labels(&reference(), 7, &["bug".to_string()], true)
                .await;
        } else {
            let _ = provider
                .run_action(&reference(), 7, PullRequestAction::Ready, None, false, None)
                .await;
        }
        let before = glab.count(DETAIL);
        provider
            .get_change_request_checks(&reference(), 7)
            .await
            .unwrap();
        assert_eq!(glab.count(DETAIL), before + 1);
    }
}

// GitLabPullRequestProvider.test.ts:439
#[tokio::test]
async fn does_not_share_reads_across_checkouts_or_hosts() {
    let others = [
        ProviderRepositoryRef {
            cwd: "/other".to_string(),
            ..reference()
        },
        ProviderRepositoryRef {
            host: "other.gitlab.test".to_string(),
            ..reference()
        },
    ];
    for other in others {
        let glab = Glab::new();
        let provider = glab.provider();
        for input in [&reference(), &other, &reference(), &other] {
            provider.get_change_request(input, 7).await.unwrap();
        }
        assert_eq!((glab.count(DETAIL), glab.count(CAPABILITIES)), (2, 2));
    }
}

// GitLabPullRequestProvider.test.ts:454
#[tokio::test]
async fn reads_a_merge_request_again_once_a_minute_has_passed() {
    let glab = Glab::new();
    let provider = glab.provider();
    provider.get_change_request(&reference(), 7).await.unwrap();
    glab.clock.store(61_000, Ordering::SeqCst);
    provider.get_change_request(&reference(), 7).await.unwrap();
    assert_eq!(glab.count(DETAIL), 2);
}

// GitLabPullRequestProvider.test.ts:466
#[tokio::test]
async fn answers_viewer_permissions_from_the_host() {
    let glab = Glab::new();
    let provider = glab.provider();
    glab.can_merge.store(false, Ordering::SeqCst);
    provider.get_change_request(&reference(), 7).await.unwrap();
    glab.can_merge.store(true, Ordering::SeqCst);
    let granted = provider.get_viewer_permissions(&reference(), 7).await;
    glab.can_merge.store(false, Ordering::SeqCst);
    let revoked = provider.get_viewer_permissions(&reference(), 7).await;
    assert!(granted.unwrap().actions.contains(&"merge".to_string()));
    assert!(!revoked.unwrap().actions.contains(&"merge".to_string()));
}

#[tokio::test]
async fn reads_gitlab_job_log_tails_and_retries_jobs() {
    let glab = Glab::new();
    glab.answer_raw(
        |path, _| path == "projects/42/jobs/11/trace",
        "line1\nline2\n".to_owned(),
    );
    glab.answer(|path, _| path == "projects/42/jobs/11/retry", json!({}));
    let provider = glab.provider();
    let check = ProviderCheckReference {
        name: "test / unit".to_owned(),
        url: Some("https://gitlab.example.test/acme/web/-/jobs/11".to_owned()),
        native_id: Some("42/11".to_owned()),
    };
    let not_a_job = ProviderCheckReference {
        name: "test / aggregate".to_owned(),
        url: None,
        native_id: None,
    };

    let logs = provider
        .get_check_logs(&reference(), &[check.clone(), not_a_job.clone()], 1)
        .await
        .unwrap();
    assert_eq!(logs[0].log.as_deref(), Some("line2"));
    assert_eq!(logs[0].detail, None);
    assert_eq!(logs[1].log, None);
    assert_eq!(
        logs[1].detail.as_deref(),
        Some("This check is not a GitLab job.")
    );

    let reruns = provider
        .rerun_checks(&reference(), &[check, not_a_job])
        .await
        .unwrap();
    assert!(reruns[0].rerun);
    assert_eq!(reruns[0].detail, None);
    assert!(!reruns[1].rerun);
    assert_eq!(
        reruns[1].detail.as_deref(),
        Some("This check is not a GitLab job.")
    );
    assert!(glab.calls().iter().any(|call| {
        call.args
            .iter()
            .any(|arg| arg.as_str() == "projects/42/jobs/11/retry")
            && call.args.iter().any(|arg| arg.as_str() == "POST")
    }));
}

// GitLabPullRequestProvider.test.ts:479
#[tokio::test]
async fn reads_a_merge_request_again_once_its_reads_are_forgotten() {
    let glab = Glab::new();
    let provider = glab.provider();
    let other = ProviderRepositoryRef {
        repository: "acme/api".to_string(),
        ..reference()
    };
    let reads = || glab.count(DETAIL) + glab.count(&DETAIL.replace("acme%2Fweb", "acme%2Fapi"));
    provider.get_change_request(&reference(), 7).await.unwrap();
    provider.get_change_request(&other, 7).await.unwrap();
    provider.forget_change_request_reads(Some("ACME/web"), Some(7));
    for input in [&reference(), &other] {
        provider.get_change_request_checks(input, 7).await.unwrap();
    }
    assert_eq!(reads(), 3);
    provider.forget_change_request_reads(Some("acme/web"), None);
    provider
        .get_change_request_checks(&reference(), 7)
        .await
        .unwrap();
    provider.forget_change_request_reads(None, None);
    provider.get_change_request_checks(&other, 7).await.unwrap();
    assert_eq!(reads(), 5);
}

// GitLabPullRequestProvider.test.ts:571
#[tokio::test]
async fn reports_an_unusable_cli_instead_of_partial_activity() {
    let cases: [(Matcher, Failure, &str); 2] = [
        (notes, Failure::Authentication, "unauthenticated"),
        (commits, Failure::Unavailable, "missing-tool"),
    ];
    for (matcher, failure, reason) in cases {
        let glab = Glab::new();
        glab.fail(matcher, failure);
        let error = glab
            .provider()
            .get_change_request_activity(&reference(), 7)
            .await
            .unwrap_err();
        assert_eq!(
            (
                error.provider.as_str(),
                error.operation.as_str(),
                error.reason.as_str()
            ),
            ("gitlab", "getChangeRequestActivity", reason)
        );
        assert!(error.cause.is_some());
    }
}

// GitLabPullRequestProvider.test.ts:600
#[tokio::test]
async fn keeps_an_open_overview_thread_apart_from_file_threads() {
    let glab = Glab::new();
    glab.answer(
        notes,
        json!([note(42, "julius"), note(10, "julius"), note(11, "julius")]),
    );
    let mut overview = note(10, "julius");
    overview["resolvable"] = json!(true);
    overview["resolved"] = json!(false);
    glab.answer(
        discussions,
        json!([{ "id": "overview", "notes": [overview] }, file_discussion("file", 11, None)]),
    );
    let activity = activity(&glab.provider()).await;
    assert_eq!(ids(&activity["reviewThreads"]), ["file"]);
    assert_eq!(ids(&activity["overviewThreads"]), ["overview"]);
    let kinds: Vec<(&str, &str)> = (activity["comments"].as_array().unwrap().iter())
        .map(|item| (item["id"].as_str().unwrap(), item["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("42", "issue-comment"),
            ("10", "review-comment"),
            ("11", "issue-comment")
        ]
    );
}

// GitLabPullRequestProvider.test.ts:648, :691, :812 and the bot case
#[tokio::test]
async fn dates_links_and_flags_comments_and_thread_comments() {
    let glab = Glab::new();
    let edited_at = "2026-07-02T00:00:00Z";
    glab.answer(
        notes,
        json!([note(42, "project_1_bot_abc"), note(43, "julius")]),
    );
    let mut thread = file_discussion("d1", 42, None);
    thread["notes"][0]["author"]["username"] = json!("project_1_bot_abc");
    glab.answer(discussions, json!([thread]));
    glab.answer(
        awards,
        json!({ "data": { "project": { "mergeRequest": { "notes": { "nodes": [{
            "id": "gid://gitlab/Note/42",
            "author": { "username": "PROJECT_1_BOT_ABC", "bot": true },
            "lastEditedAt": edited_at,
            "lastEditedBy": { "username": "julius" },
        }] } } } } }),
    );
    // `awards` only matches the reactions query, so the permission reads keep their answers.
    let activity = activity(&glab.provider()).await;
    for comment in [
        &activity["comments"][0],
        &activity["reviewThreads"][0]["comments"][0],
    ] {
        assert_eq!(comment["editedAt"], edited_at);
        assert_eq!(comment["url"], format!("{WEB_URL}#note_42"));
        assert_eq!(comment["author"]["isBot"], true);
    }
    assert_eq!(activity["comments"][1]["author"]["isBot"], Value::Null);
}

// GitLabPullRequestProvider.test.ts:728
#[tokio::test]
async fn marks_a_thread_outdated_once_the_diff_moves_past_it() {
    let glab = Glab::new();
    glab.set_detail(json!({ "diff_refs": refs("1") }));
    let provider = glab.provider();
    provider
        .get_change_request_checks(&reference(), 7)
        .await
        .unwrap();
    glab.set_detail(json!({ "diff_refs": refs("2") }));
    glab.answer(
        discussions,
        json!([
            file_discussion("current", 1, Some("2")),
            file_discussion("moved", 2, Some("1")),
            file_discussion("unplaced", 3, None),
        ]),
    );
    let activity = activity(&provider).await;
    let outdated: Vec<(&str, bool)> = (activity["reviewThreads"].as_array().unwrap().iter())
        .map(|thread| {
            (
                thread["id"].as_str().unwrap(),
                thread["isOutdated"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        outdated,
        [("current", false), ("moved", true), ("unplaced", false)]
    );
}

// GitLabPullRequestProvider.test.ts:772
#[tokio::test]
async fn keeps_comments_and_commits_when_optional_reads_fail() {
    let glab = Glab::new();
    glab.answer(notes, json!([note(42, "julius")]));
    glab.answer(
        commits,
        json!([{ "id": "abc", "title": "Keep this commit", "committed_date": CREATED }]),
    );
    glab.answer(discussions, json!("not a list"));
    glab.fail(awards, Failure::Command);
    glab.fail(detail_path, Failure::Command);
    let activity = activity(&glab.provider()).await;
    assert_eq!(ids(&activity["comments"]), ["42"]);
    assert_eq!(activity["comments"][0]["url"], Value::Null);
    assert_eq!(activity["comments"][0]["reactions"], json!([]));
    assert_eq!(activity["commentCount"], 1);
    assert_eq!(activity["commentsTruncated"], true);
    assert_eq!(activity["reviewThreads"], json!([]));
    assert_eq!(activity["overviewThreads"], json!([]));
    assert_eq!(activity["reactions"], json!([]));
    assert_eq!(activity["commits"][0]["oid"], "abc");
}

// GitLabPullRequestProvider.rateLimit.test.ts:12
#[tokio::test]
async fn reports_activity_as_rate_limited_when_only_graphql_is() {
    let glab = Glab::new();
    glab.fail(graphql, Failure::RateLimit);
    let error = glab
        .provider()
        .get_change_request_activity(&reference(), 7)
        .await
        .unwrap_err();
    assert_eq!(error.reason, "rate-limited");
}

// GitLabPullRequestProvider.test.ts:954
#[tokio::test]
async fn puts_approval_and_pipeline_state_on_listed_and_summarized_requests() {
    let glab = Glab::new();
    glab.answer(rest_list, json!([row(7), row(8)]));
    glab.answer(
        list_states,
        json!({ "data": { "metadata": { "enterprise": false }, "project": { "mergeRequests": {
            "nodes": [
                { "iid": "7", "approved": true, "approvedBy": { "nodes": [{}] },
                  "headPipeline": { "status": "FAILED" } },
                { "iid": "8", "approved": false, "approvedBy": { "nodes": [] } },
            ] } } } }),
    );
    let provider = glab.provider();
    let listed = provider.list_change_requests(&listing()).await.unwrap();
    let listed = json!(listed.items);
    assert_eq!(listed[0]["reviewDecision"], "approved");
    assert_eq!(listed[0]["checksState"], "failing");
    assert_eq!(listed[1]["reviewDecision"], Value::Null);
    assert_eq!(listed[1]["checksState"], Value::Null);
    let summary = provider.get_change_request_summary(&reference(), 7).await;
    let summary = json!(summary.unwrap());
    assert_eq!(summary["reviewDecision"], "approved");
    assert_eq!(summary["checksState"], "failing");
}

// GitLabPullRequestProvider.test.ts:980
#[tokio::test]
async fn lists_through_graphql_using_the_states_that_read_carried() {
    let glab = Glab::new();
    glab.answer(
        |path, query| path == "graphql" && query.contains("sourceBranch"),
        json!({ "data": { "metadata": { "enterprise": true }, "project": { "mergeRequests": {
            "pageInfo": { "hasNextPage": true, "endCursor": "eyJpZCI6IjcifQ" },
            "nodes": [{
                "iid": "7", "title": "Merge request 7", "webUrl": WEB_URL,
                "createdAt": CREATED, "updatedAt": CREATED,
                "sourceBranch": "feat/page", "targetBranch": "main",
                "approved": false, "approvedBy": { "nodes": [] },
                "reviewers": { "nodes": [
                    { "mergeRequestInteraction": { "reviewState": "REQUESTED_CHANGES" } },
                ] },
            }],
        } } } }),
    );
    glab.answer(
        |path, query| path == "graphql" && query.contains("version"),
        json!({ "data": { "metadata": { "version": "17.9.0" } } }),
    );
    let input = ListChangeRequestsInput {
        limit: 1,
        ..listing()
    };
    let listed = glab.provider().list_change_requests(&input).await.unwrap();
    assert!(listed.truncated);
    assert!(listed.resume_after.is_some());
    assert_eq!(
        json!(listed.items)[0]["reviewDecision"],
        "changes-requested"
    );
    assert!(!glab.calls().iter().any(|call| {
        call.stdin
            .as_deref()
            .is_some_and(|query| list_states("graphql", query))
    }));
}

// GitLabPullRequestProvider.test.ts:980, the unreadable version
#[tokio::test]
async fn remembers_rest_for_a_host_whose_version_cannot_be_read() {
    let glab = Glab::new();
    glab.answer(rest_list, json!([row(7)]));
    glab.fail(
        |path, query| path == "graphql" && query.contains("version") && !query.contains("iids"),
        Failure::Command,
    );
    let provider = glab.provider();
    for _ in 0..2 {
        let listed = provider.list_change_requests(&listing()).await.unwrap();
        assert_eq!(listed.items.len(), 1);
    }
    let versions = (glab.calls().iter())
        .filter(|call| {
            call.stdin
                .as_deref()
                .is_some_and(|query| query.contains("version") && !query.contains("iids"))
        })
        .count();
    assert_eq!(versions, 1);
}

// GitLabPullRequestProvider.test.ts:1033
#[tokio::test]
async fn keeps_rows_and_summaries_with_an_unknown_decision_after_a_failure() {
    for failure in [Failure::Command, Failure::RateLimit] {
        let glab = Glab::new();
        glab.answer(rest_list, json!([row(7), row(8)]));
        glab.fail(list_states, failure);
        let provider = glab.provider();
        let listed = provider.list_change_requests(&listing()).await.unwrap();
        assert_eq!(listed.items.len(), 2);
        assert!(
            listed
                .items
                .iter()
                .all(|item| item.review_decision.is_none())
        );
        let summary = provider.get_change_request_summary(&reference(), 7).await;
        assert_eq!(summary.unwrap().review_decision, None);
    }
}
