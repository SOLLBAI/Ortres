#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::service::StartSources;
use super::testkit::*;
use super::{
    BranchPullRequest, DAY_MS, LimitRecoverySettings, MergedWorktree, Outcome, Report,
    storage_cleanup_activity_at, storage_cleanup_pull_request_merged, storage_cleanup_thread_idle,
};
use crate::server_settings_codec::default_server_settings;

pub(super) const SHARED_CHANGED: &str = "Thread activity or shared worktree changed since check";
const PENDING_WORK: &str = "Thread is running or has pending work";

fn default_limits() -> LimitRecoverySettings {
    LimitRecoverySettings::read(default_server_settings().as_object().unwrap())
}

fn candidate() -> Value {
    shell(json!({ "branch": "feature", "worktreePath": "/worktrees/feature" }))
}

fn idle(thread: &Value) -> bool {
    storage_cleanup_thread_idle(thread, NOW_MS, default_limits())
}

fn lineage(parent: Option<&str>, root: &str, relationship: Option<&str>) -> Value {
    json!({
        "parentThreadId": parent,
        "rootThreadId": root,
        "relationshipToParent": relationship,
    })
}

pub(super) fn subagent_of(parent: &str) -> Value {
    lineage(Some(parent), "thread-1", Some("subagent"))
}

pub(super) fn pending_task() -> Value {
    json!([{ "taskId": "task", "kind": "command" }])
}

/// `entries[0]`: thread, outcome and reason.
pub(super) fn first(report: &Report) -> (Option<&str>, Outcome, &str) {
    let entry = &report.entries[0];
    (entry.thread_id.as_deref(), entry.outcome, &entry.reason)
}

pub(super) fn thread_branches(fixture: &Fixture) -> Vec<Value> {
    (fixture.state().threads.iter())
        .map(|thread| thread["branch"].clone())
        .collect()
}

/// A folder beside the fixture's repository.
pub(super) fn sibling(fixture: &Fixture, name: &str) -> String {
    let base = std::path::Path::new(&fixture.repo).parent().unwrap();
    base.join(name).to_str().unwrap().to_owned()
}

pub(super) async fn add_remote(fixture: &Fixture, default_branch: &str) -> String {
    let remote = sibling(fixture, "remote");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", default_branch]).await;
    git(&fixture.repo, &["remote", "add", "origin", &remote]).await;
    remote
}

pub(super) async fn show_ref_output(fixture: &Fixture) -> String {
    git(
        &fixture.repo,
        &["show-ref", "--verify", "refs/heads/feature"],
    )
    .await
}

pub(super) fn read(path: String) -> String {
    fs::read_to_string(path).unwrap()
}

/// Runs a sweep, stops it before the worktree is listed for its size, applies `change`, and lets it
/// finish.
pub(super) async fn run_paused(fixture: &Fixture, change: impl FnOnce()) -> Report {
    let root = fixture.worktree.clone();
    let (measuring_tx, measuring) = oneshot::channel();
    let (resume, resumed) = mpsc::channel::<()>();
    let gate = Mutex::new((Some(measuring_tx), resumed));
    fixture
        .service
        .set_on_read_directory(Arc::new(move |directory: &str| {
            if directory == root {
                let mut gate = locked(&gate);
                if let Some(measuring) = gate.0.take() {
                    measuring.send(()).unwrap();
                    let _ = gate.1.recv_timeout(DEADLINE);
                }
            }
        }));
    let service = Arc::clone(&fixture.service);
    let run = tokio::spawn(async move { service.run_now().await });
    tokio::time::timeout(Duration::from_secs(60), measuring)
        .await
        .expect("the worktree was never measured")
        .unwrap();
    change();
    resume.send(()).unwrap();
    within("cleanup", run).await.unwrap().unwrap()
}

// V2 storage cleanup eligibility

#[test]
fn eligibility_allows_an_idle_worktree_and_rejects_the_project_checkout() {
    assert_eq!(idle(&candidate()), true);
    assert_eq!(idle(&shell(json!({}))), false);
}

#[test]
fn eligibility_retains_a_worktree_while_its_thread_is_busy() {
    for status in ["running", "starting", "preparing", "waiting", "queued"] {
        let thread = with(candidate(), json!({ "status": status }));
        assert_eq!((status, idle(&thread)), (status, false));
    }
}

#[test]
fn eligibility_retains_while_background_work_is_pending() {
    for status in ["completed", "interrupted", "cancelled", "rolled_back"] {
        let thread = with(
            candidate(),
            json!({
                "status": status,
                "pendingBackgroundTasks": [{ "taskId": "task-1", "kind": "command" }],
            }),
        );
        assert_eq!((status, idle(&thread)), (status, false));
    }
}

#[test]
fn eligibility_retains_while_a_runtime_request_is_pending() {
    for status in ["completed", "interrupted", "cancelled", "rolled_back"] {
        let thread = with(
            candidate(),
            json!({
                "status": status,
                "pendingRuntimeRequest": {
                    "id": "request-1",
                    "kind": "command",
                    "createdAt": at(0),
                },
            }),
        );
        assert_eq!((status, idle(&thread)), (status, false));
    }
}

#[test]
fn eligibility_retains_an_active_run_even_if_the_shell_status_is_idle() {
    let thread = with(candidate(), json!({ "activeRunId": "run" }));
    assert_eq!(idle(&thread), false);
}

#[test]
fn eligibility_retains_a_queued_prompt_before_the_new_run_has_been_projected() {
    let thread = with(candidate(), json!({ "latestUserMessageAt": at(-1_000) }));
    assert_eq!(idle(&thread), false);
}

#[derive(Clone, Copy)]
struct Limited {
    name: &'static str,
    auto_resume: bool,
    snooze: bool,
    armed: bool,
    auto_resume_setting: bool,
    settled: bool,
    settings_off: bool,
    reset_in: i64,
    idle: bool,
}

#[test]
fn eligibility_treats_a_usage_limited_thread_as_idle_or_not() {
    let base = Limited {
        name: "",
        auto_resume: false,
        snooze: false,
        armed: true,
        auto_resume_setting: false,
        settled: false,
        settings_off: false,
        reset_in: DAY_MS,
        idle: false,
    };
    let cases = [
        Limited {
            name: "snoozed until a future reset",
            snooze: true,
            ..base
        },
        Limited {
            name: "set to auto-resume",
            auto_resume: true,
            ..base
        },
        Limited {
            name: "with recovery turned off",
            idle: true,
            ..base
        },
        Limited {
            name: "auto-resuming after the reset",
            auto_resume: true,
            reset_in: -1_000,
            ..base
        },
        Limited {
            name: "snoozed past its reset",
            snooze: true,
            reset_in: -1_000,
            idle: true,
            ..base
        },
        Limited {
            name: "settled with an auto-resume pending",
            auto_resume: true,
            settled: true,
            reset_in: -1_000,
            idle: true,
            ..base
        },
        Limited {
            name: "not yet armed by the recovery worker",
            armed: false,
            ..base
        },
        Limited {
            name: "not yet armed, auto-resume after reset",
            armed: false,
            auto_resume_setting: true,
            reset_in: -1_000,
            ..base
        },
        Limited {
            name: "never armed because its reset is days overdue",
            armed: false,
            auto_resume_setting: true,
            reset_in: -5 * DAY_MS,
            idle: true,
            ..base
        },
        Limited {
            name: "not armed with recovery settings off",
            armed: false,
            settings_off: true,
            idle: true,
            ..base
        },
    ];
    for case in cases {
        let reset_at = at(case.reset_in);
        let recovery = case.armed.then(|| {
            json!({
                "runId": "run-1",
                "resetAt": reset_at,
                "autoResume": case.auto_resume,
                "snooze": case.snooze,
            })
        });
        let thread = with(
            candidate(),
            json!({
                "status": "failed",
                "latestRunId": "run-1",
                "lastErrorClass": "usage_limit",
                "usageLimitResetAt": reset_at,
                "settledOverride": case.settled.then_some("settled"),
                "limitRecovery": recovery,
            }),
        );
        let settings = LimitRecoverySettings {
            auto_resume_limited_threads: case.auto_resume_setting,
            snooze_limited_threads: !case.settings_off,
        };
        assert_eq!(
            (
                case.name,
                storage_cleanup_thread_idle(&thread, NOW_MS, settings)
            ),
            (case.name, case.idle)
        );
    }
}

#[test]
fn eligibility_uses_run_activity_instead_of_metadata_refreshes_for_retention() {
    let thread = with(
        candidate(),
        json!({ "latestRunCompletedAt": at(-3 * DAY_MS), "updatedAt": at(0) }),
    );
    assert_eq!(
        storage_cleanup_activity_at(&thread),
        Some(NOW_MS - 3 * DAY_MS)
    );
}

// merged pull request cleanup

fn head_sha() -> String {
    "a".repeat(40)
}

fn merged_pull_request() -> BranchPullRequest {
    BranchPullRequest {
        state: "merged".into(),
        head_ref: "feature".into(),
        base_ref: "main".into(),
        head_sha: Some(head_sha()),
    }
}

fn merged(pull_request: Option<&BranchPullRequest>, integrated: bool) -> bool {
    let head = head_sha();
    let worktree = MergedWorktree {
        branch: "feature",
        default_branch: "main",
        head_sha: &head,
        integrated,
    };
    storage_cleanup_pull_request_merged(pull_request, worktree)
}

#[test]
fn merged_removes_a_worktree_whose_head_reached_the_default_branch() {
    let pull_request = BranchPullRequest {
        head_sha: None,
        ..merged_pull_request()
    };
    assert_eq!(merged(Some(&pull_request), true), true);
}

#[test]
fn merged_removes_a_squash_merged_worktree_when_the_pull_request_names_its_exact_head() {
    assert_eq!(merged(Some(&merged_pull_request()), false), true);
}

#[test]
fn merged_keeps_a_squash_worktree_whose_pull_request_does_not_cover_it() {
    let base = merged_pull_request;
    let cases = [
        (
            "has a later commit than the merged head",
            BranchPullRequest {
                head_sha: Some("c".repeat(40)),
                ..base()
            },
        ),
        (
            "was merged into a release branch",
            BranchPullRequest {
                base_ref: "release".into(),
                ..base()
            },
        ),
        (
            "was merged into its stack parent",
            BranchPullRequest {
                base_ref: "stack-parent".into(),
                ..base()
            },
        ),
        (
            "was merged without a reported head commit",
            BranchPullRequest {
                head_sha: None,
                ..base()
            },
        ),
        (
            "belongs to a different branch",
            BranchPullRequest {
                head_ref: "other".into(),
                ..base()
            },
        ),
        (
            "is still open",
            BranchPullRequest {
                state: "open".into(),
                ..base()
            },
        ),
        (
            "was closed without merging",
            BranchPullRequest {
                state: "closed".into(),
                ..base()
            },
        ),
    ];
    for (name, pull_request) in cases {
        assert_eq!((name, merged(Some(&pull_request), false)), (name, false));
    }
}

#[test]
fn merged_keeps_a_worktree_with_no_pull_request_or_one_that_is_not_merged() {
    assert_eq!(merged(None, false), false);
    assert_eq!(merged(None, true), false);
    let open = BranchPullRequest {
        state: "open".into(),
        ..merged_pull_request()
    };
    assert_eq!(merged(Some(&open), true), false);
}

// subagent worktree ownership

#[tokio::test]
async fn ownership_checks_isolated_subagent_settlement() {
    for scenario in [
        "child",
        "grandchild",
        "immediate",
        "active-parent",
        "recent-settle",
        "settle-grace",
        "recent-child-activity",
        "running-child",
        "pending-child",
        "running-parent",
        "pending-parent",
        "unsettled-child",
        "pinned-child",
        "fork",
        "missing-parent",
        "cycle",
    ] {
        let days = if scenario == "immediate" { 0 } else { 8 };
        let fixture = fixture_with(json!({ "worktreeSettledAfterDays": days })).await;
        let settled_at = match scenario {
            "active-parent" => None,
            "recent-settle" | "settle-grace" => Some(at(-30_000)),
            "immediate" => Some(at(-120_000)),
            _ => Some(at(-20 * DAY_MS)),
        };
        let updated_at = if scenario == "settle-grace" {
            at(-30_000)
        } else {
            at(-10 * DAY_MS)
        };
        let root = shell(json!({
            "settledAt": settled_at,
            "settledOverride": (scenario != "active-parent").then_some("settled"),
            "updatedAt": updated_at,
        }));
        let parent = match scenario {
            "missing-parent" => "missing",
            "cycle" => "child",
            "grandchild" | "running-parent" | "pending-parent" => "middle",
            _ => "thread-1",
        };
        let relationship = if scenario == "fork" {
            "fork"
        } else {
            "subagent"
        };
        let child = shell(json!({
            "id": "child",
            "branch": "feature",
            "worktreePath": fixture.worktree,
            "lineage": lineage(Some(parent), "thread-1", Some(relationship)),
            "status": if scenario == "running-child" { "running" } else { "completed" },
            "pendingBackgroundTasks":
                if scenario == "pending-child" { pending_task() } else { json!([]) },
            "latestRunCompletedAt":
                (scenario == "recent-child-activity").then(|| at(-2 * DAY_MS)),
            "settledOverride": (scenario == "unsettled-child").then_some("active"),
            "pinnedAt": (scenario == "pinned-child").then(|| at(-DAY_MS)),
        }));
        let middle = shell(json!({
            "id": "middle",
            "status": if scenario == "running-parent" { "running" } else { "idle" },
            "pendingBackgroundTasks":
                if scenario == "pending-parent" { pending_task() } else { json!([]) },
            "lineage": subagent_of("thread-1"),
        }));
        fixture.set_threads(vec![child, middle, root]);
        let report = fixture.run().await;
        let removed = matches!(scenario, "child" | "grandchild" | "immediate");
        assert_eq!(
            (scenario, fixture.exists(&fixture.worktree)),
            (scenario, !removed)
        );
        let reason = match scenario {
            "immediate" => "Settled for 0 days",
            "child" | "grandchild" => "Settled for 20 days",
            "settle-grace" => "Settled moments ago",
            "recent-settle" => "Settled for 0 of 8 days",
            "recent-child-activity" => "Settled for 2 of 8 days",
            "running-child" | "pending-child" => PENDING_WORK,
            _ => "Not settled",
        };
        let outcome = if removed {
            Outcome::Removed
        } else {
            Outcome::Kept
        };
        assert_eq!(
            (scenario, first(&report)),
            (scenario, (Some("child"), outcome, reason))
        );
    }
}

#[tokio::test]
async fn ownership_removes_a_subagent_worktree_shipped_through_its_parents_pull_request() {
    for strategy in ["merge", "squash"] {
        let fixture = fixture_with(json!({
            "worktreeOnMerge": true,
            "worktreeOnDelete": true,
            "worktreeAfterDays": 30,
        }))
        .await;
        let repo = fixture.repo.as_str();
        let worktree = fixture.worktree.as_str();
        add_remote(&fixture, "main").await;
        git(repo, &["push", "origin", "main"]).await;
        fs::write(format!("{worktree}/tracked.txt"), "subagent work\n").unwrap();
        git(worktree, &["commit", "-am", "subagent work"]).await;
        // The parent merges the subagent's branch into its own and ships one pull request.
        git(repo, &["branch", "parent-branch", "main"]).await;
        git(repo, &["checkout", "parent-branch"]).await;
        git(
            repo,
            &["merge", "--no-ff", "-m", "merge subagent", "feature"],
        )
        .await;
        git(repo, &["checkout", "main"]).await;
        if strategy == "merge" {
            let args = [
                "merge",
                "--no-ff",
                "-m",
                "merge parent pull request",
                "parent-branch",
            ];
            git(repo, &args).await;
        } else {
            git(repo, &["merge", "--squash", "parent-branch"]).await;
            git(repo, &["commit", "-m", "squash parent pull request"]).await;
        }
        git(repo, &["push", "origin", "main"]).await;
        let parent_head = git(repo, &["rev-parse", "parent-branch"]).await;
        fixture.state().pull_requests.insert(
            "parent-branch".into(),
            BranchPullRequest {
                state: "merged".into(),
                head_ref: "parent-branch".into(),
                base_ref: "main".into(),
                head_sha: Some(parent_head.trim().to_owned()),
            },
        );
        let parent = shell(json!({
            "branch": "parent-branch",
            "status": "completed",
            "settledAt": at(-DAY_MS),
            "createdAt": at(-3 * DAY_MS),
            "updatedAt": at(-DAY_MS),
        }));
        let child = shell(json!({
            "id": "child",
            "branch": "feature",
            "worktreePath": worktree,
            "status": "completed",
            "createdAt": at(-3 * DAY_MS),
            "latestRunCompletedAt": at(-2 * DAY_MS),
            "updatedAt": at(-2 * DAY_MS),
            "lineage": subagent_of("thread-1"),
        }));
        fixture.set_threads(vec![child, parent]);
        if strategy == "squash" {
            // A lookup Node does not answer is never "no pull request": everything stays. Merged
            // commits are on the default branch, so nothing is looked up for them.
            *fixture.fake.questions.lock().unwrap() = Some(Arc::default());
            fixture.run().await;
            assert!(fixture.exists(worktree));
            *fixture.fake.questions.lock().unwrap() = None;
        }

        let report = fixture.run().await;
        let outcome = (report.entries.iter())
            .find(|entry| entry.thread_id.as_deref() == Some("child"))
            .map(|entry| entry.outcome);
        assert_eq!((strategy, outcome), (strategy, Some(Outcome::Removed)));
        assert_eq!((strategy, fixture.exists(worktree)), (strategy, false));
    }
}

#[tokio::test]
async fn ownership_cancels_inherited_settlement_during_measurement() {
    for change in [
        "parent-unsettled",
        "parent-resettled",
        "child-unsettled",
        "intermediate-running",
        "intermediate-pending",
    ] {
        let fixture = fixture_with(json!({ "worktreeSettledAfterDays": 0 })).await;
        let root = shell(json!({ "settledAt": at(-20 * DAY_MS), "settledOverride": "settled" }));
        let middle = shell(json!({ "id": "middle", "lineage": subagent_of("thread-1") }));
        let child = shell(json!({
            "id": "child",
            "branch": "feature",
            "worktreePath": fixture.worktree,
            "lineage": subagent_of("middle"),
        }));
        fixture.set_threads(vec![child.clone(), middle.clone(), root.clone()]);
        let report = run_paused(&fixture, || {
            let child = with(
                child,
                json!({
                    "settledOverride": (change == "child-unsettled").then_some("active"),
                }),
            );
            let middle = with(
                middle,
                json!({
                    "status":
                        if change == "intermediate-running" { "running" } else { "idle" },
                    "pendingBackgroundTasks":
                        if change == "intermediate-pending" { pending_task() } else { json!([]) },
                }),
            );
            let root = if change == "child-unsettled" || change.starts_with("intermediate-") {
                root
            } else {
                let resettled = change == "parent-resettled";
                with(
                    root,
                    json!({
                        "settledAt": resettled.then(|| at(0)),
                        "settledOverride": if resettled { "settled" } else { "active" },
                        "updatedAt": at(0),
                    }),
                )
            };
            fixture.set_threads(vec![child, middle, root]);
        })
        .await;
        let (_, outcome, reason) = first(&report);
        assert_eq!(
            (change, outcome, reason),
            (
                change,
                Outcome::Kept,
                "Parent settlement changed since check"
            )
        );
        assert_eq!((change, fixture.exists(&fixture.worktree)), (change, true));
    }
}

#[tokio::test]
async fn ownership_checks_the_whole_owner_group() {
    for scenario in [
        "idle",
        "grandchild",
        "branchless",
        "branchless-running",
        "null-branch",
        "stale-branch",
        "isolated-owner",
        "fork-owner",
        "missing-parent",
        "cycle",
        "two-tops",
        "wrong-root",
        "running",
        "pending",
        "unrelated",
        "fork",
        "side-chat",
        "recent-activity",
        "recent-inactive",
        "recent-grace",
        "recent-settle",
        "child-settled-now",
        "child-settled-only",
    ] {
        let fixture = fixture_with(json!({})).await;
        let inactive_rule = scenario == "recent-inactive";
        fixture.set_policy(json!({
            "worktreeSettledAfterDays": (!inactive_rule).then_some(8),
            "worktreeAfterDays": inactive_rule.then_some(8),
        }));
        let branchless = matches!(scenario, "branchless" | "branchless-running");
        let mut root = shell(json!({
            "branch": (!branchless).then_some("feature"),
            "worktreePath": fixture.worktree,
            "settledAt": (scenario != "child-settled-only").then(|| at(-20 * DAY_MS)),
        }));
        if matches!(scenario, "isolated-owner" | "fork-owner") {
            let relationship = if scenario == "fork-owner" {
                "fork"
            } else {
                "subagent"
            };
            root["lineage"] = lineage(Some("ancestor"), "ancestor", Some(relationship));
        }
        let child_branch = match scenario {
            "null-branch" => None,
            "stale-branch" => Some("t3/15a6e5ae"),
            _ => Some("feature"),
        };
        let parent = match scenario {
            "missing-parent" => Some("missing"),
            "cycle" => Some("child"),
            "two-tops" => None,
            _ => Some("thread-1"),
        };
        let root_id = if scenario == "wrong-root" {
            json!("other-root")
        } else {
            root["lineage"]["rootThreadId"].clone()
        };
        let relationship = match scenario {
            "fork" | "side-chat" => Some("fork"),
            "unrelated" => None,
            _ => Some("subagent"),
        };
        let mut child_lineage = lineage(parent, root_id.as_str().unwrap(), relationship);
        if scenario == "side-chat" {
            child_lineage["sideChat"] = json!(true);
        }
        let activity = match scenario {
            "recent-activity" | "recent-inactive" => Some(at(-2 * DAY_MS)),
            "recent-grace" => Some(at(-30_000)),
            _ => None,
        };
        let running = matches!(scenario, "running" | "branchless-running");
        let child = shell(json!({
            "id": "child",
            "branch": child_branch,
            "worktreePath": fixture.worktree,
            "lineage": child_lineage,
            "status": if running { "running" } else { "completed" },
            "pendingBackgroundTasks":
                if scenario == "pending" { pending_task() } else { json!([]) },
            "latestRunCompletedAt": activity,
            "settledAt": (scenario == "child-settled-only").then(|| at(-20 * DAY_MS)),
        }));
        let mut grandchild = child.clone();
        grandchild["id"] = json!("grandchild");
        grandchild["lineage"]["parentThreadId"] = json!("child");
        fixture.set_threads(match scenario {
            "grandchild" => vec![grandchild, child.clone(), root.clone()],
            "isolated-owner" | "fork-owner" => vec![
                child.clone(),
                root.clone(),
                shell(json!({ "id": "ancestor" })),
            ],
            _ => vec![child.clone(), root.clone()],
        });
        if matches!(scenario, "recent-settle" | "child-settled-now") {
            let settled_at = if scenario == "recent-settle" {
                at(0)
            } else {
                at(-20 * DAY_MS)
            };
            fixture.set_threads(vec![
                with(
                    child,
                    json!({ "settledAt": settled_at, "updatedAt": at(0) }),
                ),
                root,
            ]);
        }
        let report = fixture.run().await;
        let removed = matches!(
            scenario,
            "idle" | "grandchild" | "isolated-owner" | "fork-owner" | "side-chat"
        );
        let shared = matches!(
            scenario,
            "unrelated" | "fork" | "missing-parent" | "cycle" | "two-tops" | "wrong-root"
        );
        assert_eq!(
            (scenario, fixture.exists(&fixture.worktree)),
            (scenario, !removed)
        );
        let reason = match scenario {
            _ if removed => "Settled for 20 days",
            "running" | "pending" | "branchless-running" => PENDING_WORK,
            _ if shared => "Shared by 2 threads",
            "null-branch" | "stale-branch" => {
                "A subagent thread's branch differs from this worktree's branch"
            }
            "recent-activity" => "Settled for 2 of 8 days",
            "recent-inactive" => "Inactive for 2 of 8 days",
            "recent-grace" | "recent-settle" | "child-settled-now" => "Settled moments ago",
            "branchless" => "Thread has no branch",
            _ => "Not settled",
        };
        let outcome = if removed {
            Outcome::Removed
        } else {
            Outcome::Kept
        };
        let thread = if shared { "child" } else { "thread-1" };
        assert_eq!(
            (scenario, first(&report)),
            (scenario, (Some(thread), outcome, reason))
        );
    }
}

/// Both top-level threads are settled long ago and name one checkout.
fn share_checkout(fixture: &Fixture, other_path: &str) {
    let settled = json!({ "branch": "feature", "settledAt": at(-20 * DAY_MS) });
    fixture.set_threads(vec![
        with(
            shell(settled.clone()),
            json!({ "worktreePath": fixture.worktree }),
        ),
        with(
            shell(settled),
            json!({ "id": "other", "worktreePath": other_path }),
        ),
    ]);
}

async fn assert_kept_as_shared(fixture: &Fixture) {
    let report = fixture.run().await;
    let entries: Vec<_> = (report.entries.iter())
        .map(|entry| (entry.outcome, entry.reason.as_str()))
        .collect();
    assert_eq!(entries, vec![(Outcome::Kept, "Shared by 2 threads")]);
    assert_eq!(fixture.exists(&fixture.worktree), true);
}

#[cfg(unix)]
#[tokio::test]
async fn ownership_keeps_a_checkout_two_threads_store_through_a_symlinked_parent() {
    let fixture = fixture_with(json!({ "worktreeSettledAfterDays": 8 })).await;
    let link = sibling(&fixture, "link");
    fs::create_dir_all(&link).unwrap();
    let linked_parent = format!("{link}/worktrees");
    std::os::unix::fs::symlink(&fixture.config.worktrees_dir, &linked_parent).unwrap();
    share_checkout(&fixture, &format!("{linked_parent}/feature"));
    assert_kept_as_shared(&fixture).await;
}

// The TypeScript case overrides the host platform; path keys here follow the build's own.
#[cfg(windows)]
#[tokio::test]
async fn ownership_keeps_a_checkout_two_threads_store_in_different_case_on_windows() {
    let fixture = fixture_with(json!({ "worktreeSettledAfterDays": 8 })).await;
    share_checkout(&fixture, &fixture.worktree.to_uppercase());
    assert_kept_as_shared(&fixture).await;
}

#[tokio::test]
async fn ownership_cancels_removal_when_a_child_changes_during_measurement() {
    for change in [
        "running",
        "pending",
        "activity",
        "unrelated",
        "settled",
        "resettled",
        "null-branch",
        "stale-branch",
    ] {
        let fixture = fixture().await;
        let root = shell(json!({ "branch": "feature", "worktreePath": fixture.worktree }));
        let child = with(
            root.clone(),
            json!({
                "id": "child",
                "settledAt": (change == "resettled").then(|| at(-20 * DAY_MS)),
                "lineage": subagent_of("thread-1"),
            }),
        );
        fixture.set_threads(vec![child.clone(), root.clone()]);
        let report = run_paused(&fixture, || {
            let branch = match change {
                "null-branch" => Value::Null,
                "stale-branch" => json!("t3/15a6e5ae"),
                _ => child["branch"].clone(),
            };
            let settled_at = if change == "settled" {
                json!(at(-20 * DAY_MS))
            } else {
                child["settledAt"].clone()
            };
            let updated_at = if matches!(change, "settled" | "resettled") {
                json!(at(0))
            } else {
                child["updatedAt"].clone()
            };
            let changed = with(
                child,
                json!({
                    "branch": branch,
                    "settledAt": settled_at,
                    "updatedAt": updated_at,
                    "status": if change == "running" { "running" } else { "idle" },
                    "pendingBackgroundTasks":
                        if change == "pending" { pending_task() } else { json!([]) },
                    "latestRunCompletedAt": (change == "activity").then(|| at(-DAY_MS)),
                }),
            );
            let mut threads = vec![root.clone(), changed];
            if change == "unrelated" {
                threads.push(with(root, json!({ "id": "other" })));
            }
            fixture.set_threads(threads);
        })
        .await;
        let (_, outcome, reason) = first(&report);
        assert_eq!(
            (change, outcome, reason),
            (change, Outcome::Kept, SHARED_CHANGED)
        );
        assert_eq!((change, fixture.exists(&fixture.worktree)), (change, true));
    }
}

// deleted thread worktrees

fn owner(fixture: &Fixture) -> Value {
    shell(json!({ "branch": "feature", "worktreePath": fixture.worktree }))
}

/// A native subagent thread of the deleted owner.
fn subagent(fixture: &Fixture, over: Value) -> Value {
    let base = shell(json!({
        "id": "child",
        "title": "Subagent",
        "branch": "feature",
        "worktreePath": fixture.worktree,
        "status": "completed",
        "createdBy": "agent",
        "creationSource": "provider",
        "lineage": subagent_of("thread-1"),
    }));
    with(base, over)
}

async fn deletion_fixture() -> Fixture {
    fixture_with(json!({ "worktreeOnDelete": true })).await
}

/// `deletedThreads = [owner]; threads = []`.
async fn delete_owner(fixture: &Fixture) {
    fixture.delete_thread(owner(fixture)).await;
    fixture.set_threads(Vec::new());
}

#[tokio::test]
async fn deleted_removes_a_deleted_threads_worktree_with_and_without_subagents() {
    for scenario in ["no subagents", "native subagent"] {
        let fixture = deletion_fixture().await;
        delete_owner(&fixture).await;
        if scenario == "native subagent" {
            fixture.set_threads(vec![subagent(&fixture, json!({}))]);
        }
        let report = fixture.run().await;
        assert_eq!(
            (scenario, first(&report)),
            (
                scenario,
                (Some("thread-1"), Outcome::Removed, "Thread was deleted")
            )
        );
        assert_eq!(
            (scenario, fixture.exists(&fixture.worktree)),
            (scenario, false)
        );
    }
}

#[tokio::test]
async fn deleted_leaves_a_deleted_owners_subagent_on_the_owners_saved_branch() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    fixture.set_threads(vec![subagent(&fixture, json!({}))]);
    git(&fixture.worktree, &["switch", "-c", "renamed"]).await;
    let report = fixture.run().await;
    assert_eq!(
        first(&report),
        (
            Some("thread-1"),
            Outcome::Kept,
            "Repository or branch changed"
        )
    );
    // The deleted owner cannot follow, so moving its subagent would split their records.
    assert_eq!(thread_branches(&fixture), vec![json!("feature")]);
}

#[tokio::test]
async fn deleted_applies_the_remaining_subagents_rules_when_deletion_cleanup_is_off() {
    let fixture = fixture_with(json!({ "worktreeAfterDays": 8, "worktreeOnDelete": false })).await;
    delete_owner(&fixture).await;
    fixture.set_threads(vec![subagent(&fixture, json!({}))]);
    let report = fixture.run().await;
    assert_eq!(
        first(&report),
        (Some("child"), Outcome::Removed, "Inactive for 30 days")
    );
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

fn stopped_event(thread_id: &str, cwd: &str) -> Value {
    json!({
        "id": "event:session-stopped",
        "type": "provider-session.updated",
        "threadId": thread_id,
        "occurredAt": at(0),
        "payload": { "id": "session-1", "cwd": cwd, "status": "stopped" },
    })
}

async fn start(fixture: &Fixture, domain_events: BoxStream<'static, Value>) {
    let mut reports = fixture.service.reports();
    fixture
        .service
        .start(StartSources {
            activated: Box::pin(async {}),
            settings_changes: stream::empty().boxed(),
            domain_events,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), reports.wait_for(Option::is_some))
        .await
        .expect("no startup sweep")
        .unwrap();
    fixture.service.drain().await;
}

/// A stopped-session event held back until [`Stop::deliver`].
struct Stop {
    release: oneshot::Sender<()>,
    delivered: oneshot::Receiver<()>,
}

/// Starts the service and returns once its startup sweep is done.
async fn start_before_stop(fixture: &Fixture, thread_id: &str, cwd: &str) -> Stop {
    let (release, released) = oneshot::channel::<()>();
    let (delivering, delivered) = oneshot::channel::<()>();
    let stopped = stopped_event(thread_id, cwd);
    let events = stream::once(async move {
        released.await.unwrap();
        stopped
    })
    // The service asks for the next event once it has handled the last one.
    .chain(
        stream::once(async move { delivering.send(()).unwrap() })
            .filter_map(|()| futures::future::ready(None::<Value>)),
    )
    .chain(stream::pending())
    .boxed();
    start(fixture, events).await;
    Stop { release, delivered }
}

impl Stop {
    /// Releases the event and returns the snapshot reads it caused.
    async fn deliver(self, fixture: &Fixture) -> usize {
        let reads = || fixture.fake.counts.snapshot_reads.load(Ordering::SeqCst);
        let before = reads();
        self.release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(60), self.delivered)
            .await
            .expect("the event was not handled")
            .unwrap();
        fixture.service.drain().await;
        reads() - before
    }
}

fn latest_first(fixture: &Fixture) -> (Option<String>, Outcome, String) {
    let report = fixture.service.latest_report().unwrap();
    let (thread, outcome, reason) = first(&report);
    (thread.map(str::to_owned), outcome, reason.to_owned())
}

fn kept_owner(reason: &str) -> (Option<String>, Outcome, String) {
    (Some("thread-1".into()), Outcome::Kept, reason.into())
}

/// A stored session in `cwd`; its thread is not a deleted one, so harness cleanup leaves it.
async fn open_session(fixture: &Fixture, cwd: &str) {
    fixture
        .open_session("session-1", "thread-elsewhere", cwd)
        .await;
}

#[tokio::test]
async fn deleted_does_not_sweep_when_a_live_threads_session_stops_and_none_waits() {
    let fixture = fixture().await;
    let stop = start_before_stop(&fixture, "thread-1", &fixture.worktree).await;
    assert_eq!(
        stop.deliver(&fixture).await,
        0,
        "a live thread's stopped session re-read every thread"
    );
}

#[tokio::test]
async fn deleted_removes_a_deleted_threads_worktree_once_its_session_stops() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    open_session(&fixture, &fixture.worktree).await;
    let stop = start_before_stop(&fixture, "thread-1", &fixture.worktree).await;
    fixture.state().live_sessions = false;
    assert!(stop.deliver(&fixture).await > 0);
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

#[tokio::test]
async fn deleted_removes_a_deleted_threads_worktree_once_a_live_threads_session_in_it_stops() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    fixture.set_threads(vec![subagent(&fixture, json!({}))]);
    open_session(&fixture, &fixture.worktree).await;
    let stop = start_before_stop(&fixture, "child", &fixture.worktree).await;
    assert_eq!(
        latest_first(&fixture),
        kept_owner("Provider session is still open")
    );
    fixture.state().live_sessions = false;
    assert!(stop.deliver(&fixture).await > 0);
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

#[tokio::test]
async fn deleted_removes_a_deleted_threads_worktree_once_its_terminal_closes_and_session_stops() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    fixture.service.note_terminal_event(&json!({
        "type": "snapshot",
        "terminals": [{
            "threadId": "thread-1",
            "terminalId": "terminal-1",
            "cwd": fixture.worktree,
            "worktreePath": fixture.worktree,
            "status": "running",
        }],
    }));
    let stop = start_before_stop(&fixture, "thread-1", &fixture.repo).await;
    assert_eq!(latest_first(&fixture), kept_owner("Open terminal"));
    fixture
        .service
        .note_terminal_event(&json!({ "type": "snapshot", "terminals": [] }));
    assert!(stop.deliver(&fixture).await > 0);
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

#[tokio::test]
async fn deleted_retries_a_worktree_kept_for_another_reason_when_a_session_in_it_stops() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    let tracked = format!("{}/tracked.txt", fixture.worktree);
    fs::write(&tracked, "agent edit\n").unwrap();
    let stop = start_before_stop(&fixture, "thread-1", &fixture.worktree).await;
    assert_eq!(
        latest_first(&fixture),
        kept_owner("Has uncommitted changes (1 file)")
    );
    fs::write(&tracked, "original\n").unwrap();
    assert!(stop.deliver(&fixture).await > 0);
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

#[tokio::test]
async fn deleted_does_not_sweep_for_a_kept_worktree_when_a_session_elsewhere_stops() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    fs::write(format!("{}/tracked.txt", fixture.worktree), "agent edit\n").unwrap();
    let stop = start_before_stop(&fixture, "thread-elsewhere", &fixture.repo).await;
    assert_eq!(stop.deliver(&fixture).await, 0);
    assert_eq!(fixture.exists(&fixture.worktree), true);
}

#[tokio::test]
async fn deleted_does_not_sweep_for_a_failed_cleanup_effect_when_a_session_elsewhere_stops() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    fixture.set_outbox("thread-1", "failed").await;
    let stop = start_before_stop(&fixture, "thread-elsewhere", &fixture.repo).await;
    assert_eq!(
        latest_first(&fixture),
        kept_owner("Thread deletion is still pending")
    );
    assert_eq!(stop.deliver(&fixture).await, 0);
}

// The live check blocks its thread until the stop has been handled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_removes_a_worktree_when_its_session_stops_during_the_deletions_sweep() {
    let fixture = deletion_fixture().await;
    fixture.set_threads(Vec::new());
    let (release, released) = oneshot::channel::<()>();
    let (checking, checked) = oneshot::channel::<()>();
    let (handled_by_check, check_resumes) = mpsc::channel::<()>();
    let (handled, delivered) = oneshot::channel::<()>();
    let deleted = json!({
        "id": "event:thread-deleted",
        "type": "thread.deleted",
        "threadId": "thread-1",
        "occurredAt": at(0),
        "payload": owner(&fixture),
    });
    let stopped = stopped_event("thread-1", &fixture.worktree);
    let events = stream::once(async move {
        released.await.unwrap();
        deleted
    })
    .chain(stream::once(async move {
        checked.await.unwrap();
        stopped
    }))
    .chain(
        stream::once(async move {
            handled_by_check.send(()).unwrap();
            handled.send(()).unwrap();
        })
        .filter_map(|()| futures::future::ready(None::<Value>)),
    )
    .chain(stream::pending())
    .boxed();
    start(&fixture, events).await;
    fixture.delete_thread(owner(&fixture)).await;
    open_session(&fixture, &fixture.worktree).await;
    // The deletion's sweep sees the session live; it stops before that sweep publishes its result.
    let gate = Mutex::new(Some((checking, check_resumes)));
    let fake = Arc::downgrade(&fixture.fake);
    fixture.state().on_live_check = Some(Arc::new(move || {
        let Some((checking, resumes)) = locked(&gate).take() else {
            return;
        };
        checking.send(()).unwrap();
        tokio::task::block_in_place(|| resumes.recv_timeout(Duration::from_secs(60))).unwrap();
        locked(&fake.upgrade().unwrap().state).live_sessions = false;
    }));
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(60), delivered)
        .await
        .expect("the stop was not handled")
        .unwrap();
    fixture.service.drain().await;
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

#[tokio::test]
async fn deleted_waits_out_the_settle_grace_of_a_subagent_that_just_settled() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    let over = json!({ "settledAt": at(0), "updatedAt": at(0) });
    fixture.set_threads(vec![subagent(&fixture, over)]);
    let report = fixture.run().await;
    assert_eq!(
        first(&report),
        (Some("thread-1"), Outcome::Kept, "Settled moments ago")
    );
    assert_eq!(fixture.exists(&fixture.worktree), true);
}

#[tokio::test]
async fn keeps_a_worktree_without_nodes_lease_and_under_one_that_was_lost() {
    for lost in [false, true] {
        let fixture = fixture().await;
        if lost {
            fixture.fake.leases_lost.store(true, Ordering::SeqCst);
        } else {
            fixture.fake.leases_refused.store(true, Ordering::SeqCst);
        }
        let report = fixture.run().await;
        assert!(fixture.exists(&fixture.worktree), "lost: {lost}");
        assert_eq!(report.counts.removed, 0, "lost: {lost}");
    }
}

#[tokio::test]
async fn keeps_a_worktree_while_node_does_not_answer_whether_its_session_lives() {
    let fixture = deletion_fixture().await;
    delete_owner(&fixture).await;
    open_session(&fixture, &fixture.worktree).await;
    fixture.state().live_sessions = false;
    *fixture.fake.questions.lock().unwrap() = Some(Arc::default());
    fixture.run().await;
    assert!(fixture.exists(&fixture.worktree));
    *fixture.fake.questions.lock().unwrap() = None;
    fixture.run().await;
    assert!(!fixture.exists(&fixture.worktree));
}
