//! What a new worktree starts from: the fetched base, the base that replaces one which is gone,
//! and the check before a launch.
//!
//! The TypeScript cases that run a real repository have `FakeGit` answer what Git answers there.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;

use super::fixture::{
    FakeGit, Harness, Options, PROJECT, ROOT, WORKTREE, existing, fails, input, now, ok, worktree,
    worktree_from_origin,
};
use crate::orchestrator::prelude::{list, text};
use crate::thread_launch_service::*;

const FETCH_DIAGNOSIS: &str = "Git could not authenticate with the remote. Check Git credentials or SSH access on the server, then retry.";

fn remote(remote_name: &str, branch_name: &str) -> WorktreeBaseRemote {
    WorktreeBaseRemote {
        remote_name: remote_name.to_owned(),
        branch_name: branch_name.to_owned(),
    }
}

fn base_commit(commit_sha: &str, remote_ref_name: &str) -> WorktreeBaseCommit {
    WorktreeBaseCommit {
        commit_sha: commit_sha.to_owned(),
        remote_ref_name: remote_ref_name.to_owned(),
    }
}

/// What `createWorktree` was asked for, on the branch `feature`.
fn asked_worktree(ref_name: &str, base_ref_name: &str) -> CreateWorktreeInput {
    CreateWorktreeInput {
        cwd: ROOT.to_owned(),
        ref_name: ref_name.to_owned(),
        new_ref_name: "feature".to_owned(),
        base_ref_name: base_ref_name.to_owned(),
    }
}

fn created_worktrees(harness: &Harness) -> Vec<CreateWorktreeInput> {
    harness.calls.created_worktrees.lock().unwrap().clone()
}

/// The `cwd`, the ref and the remote of every fetch.
fn fetched(harness: &Harness) -> Vec<(String, String, WorktreeBaseRemote)> {
    harness.calls.fetched_bases.lock().unwrap().clone()
}

fn fetch_of(ref_name: &str, from: WorktreeBaseRemote) -> (String, String, WorktreeBaseRemote) {
    (ROOT.to_owned(), ref_name.to_owned(), from)
}

fn turn_item<'a>(projection: &'a Value, kind: &str) -> Option<&'a Value> {
    let mut items = list(projection, "turnItems").iter();
    items.find(|item| text(item, "type") == Some(kind))
}

async fn launch_from_base(harness: &Harness, base_ref: &str) {
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin(base_ref, Some("feature")),
        ..input(
            "command:launch:base-fallback",
            "thread:launch:base-fallback",
            Some("Build the feature"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    harness.settled().await;
    assert_eq!(
        harness.run(&launched.thread_id).await["status"],
        json!("starting")
    );
}

fn check_input(
    workspace_strategy: ThreadLaunchWorkspaceStrategy,
    command_id: Option<&str>,
) -> CheckWorktreeBaseInput {
    CheckWorktreeBaseInput {
        project_id: PROJECT.to_owned(),
        workspace_strategy,
        command_id: command_id.map(str::to_owned),
    }
}

/// `{ type: "worktree", baseRef, startFromOrigin }`.
fn unnamed_worktree(base_ref: &str, start_from_origin: bool) -> ThreadLaunchWorkspaceStrategy {
    ThreadLaunchWorkspaceStrategy::Worktree {
        base_ref: base_ref.to_owned(),
        branch: None,
        start_from_origin: Some(start_from_origin),
        repositories: None,
    }
}

#[tokio::test]
async fn launches_from_with_the_fetched_commit_and_remote_pr_base() {
    for base_ref in ["stable", "upstream/release"] {
        let setup_started = Arc::new(Notify::new());
        let harness = Harness::with(Options {
            git: FakeGit {
                // The tracking ref `upstream/release` was deleted; `stable` is local.
                has_commit: Box::new(|_, ref_name| ok(ref_name == "stable")),
                has_ref_named: Box::new(|_, _| ok(false)),
                local_branch_names: Box::new(|_| ok(vec!["stable".to_owned()])),
                worktree_base_remote: Box::new(|_, _| ok(Some(remote("upstream", "release")))),
                fetch_worktree_base_commit: Box::new(|_, _| {
                    ok(Some(base_commit("remote-head-sha", "upstream/release")))
                }),
                ..FakeGit::default()
            },
            run_setup: Box::new({
                let setup_started = Arc::clone(&setup_started);
                move |_| {
                    setup_started.notify_one();
                    ok(None)
                }
            }),
            ..Options::default()
        })
        .await;
        let workspace = worktree_from_origin(base_ref, Some("feature"));
        let check = check_input(workspace.clone(), None);
        let checked = harness.launches.check_worktree_base(&check).await;
        assert!(checked.is_ok(), "{base_ref}: {checked:?}");
        let launch = ThreadLaunchInput {
            workspace_strategy: workspace,
            ..input(
                "command:launch:remote-base",
                "thread:launch:remote-base",
                None,
            )
        };
        let launched = harness.launch(launch).await.unwrap();
        harness.world.ends(setup_started.notified()).await;
        let thread = harness.thread(&launched.thread_id).await;
        assert_eq!(thread["worktreePath"], json!(WORKTREE), "{base_ref}");
        assert_eq!(
            created_worktrees(&harness),
            [asked_worktree(
                "remote-head-sha",
                "refs/remotes/upstream/release"
            )],
            "{base_ref}"
        );
        let asked = fetched(&harness);
        assert_eq!(
            asked.last(),
            Some(&fetch_of(base_ref, remote("upstream", "release"))),
            "{base_ref}"
        );
    }
}

#[tokio::test]
async fn re_bases_a_stored_base_that_no_longer_exists_on_the_remote_default_branch() {
    let harness = Harness::with(Options {
        git: FakeGit {
            default_branch_name: Box::new(|_, _| ok(Some("beta".to_owned()))),
            // The remote has `beta` alone.
            fetch_worktree_base_commit: Box::new(|ref_name, _| {
                let on_remote = ref_name == "beta";
                ok(on_remote.then(|| base_commit("remote-head-sha", "origin/beta")))
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;

    // Tasks saved before the base followed the default branch still record "main".
    launch_from_base(&harness, "main").await;
    assert_eq!(
        created_worktrees(&harness),
        [asked_worktree(
            "remote-head-sha",
            "refs/remotes/origin/beta"
        )]
    );
}

#[tokio::test]
async fn keeps_a_commit_search_base_instead_of_re_basing() {
    let harness = Harness::with(Options {
        git: FakeGit {
            // The repository has no remote.
            worktree_base_remote: Box::new(|_, _| ok(None)),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;

    launch_from_base(&harness, ":/searched").await;
    assert_eq!(
        created_worktrees(&harness),
        [asked_worktree(":/searched", ":/searched")]
    );
}

#[tokio::test]
async fn skips_a_stale_tracking_ref_when_the_remote_reports_the_base_branch_is_gone() {
    let harness = Harness::with(Options {
        git: FakeGit {
            // The deleted remote branch leaves its tracking ref (and origin/HEAD) behind.
            has_commit: Box::new(|_, ref_name| ok(ref_name == "refs/remotes/origin/gone")),
            default_branch_name: Box::new(|_, _| ok(Some("gone".to_owned()))),
            current_branch: Box::new(|_| ok(Some("beta".to_owned()))),
            worktree_base_remote: Box::new(|_, _| ok(None)),
            // A completed fetch that found no branch, as when the branch was deleted.
            fetch_worktree_base_commit: Box::new(|_, _| ok(None)),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;

    launch_from_base(&harness, "main").await;
    assert_eq!(
        fetched(&harness),
        [fetch_of("gone", remote("origin", "gone"))]
    );
    assert_eq!(
        created_worktrees(&harness),
        [asked_worktree("beta", "beta")]
    );
}

#[tokio::test]
async fn fetches_the_origin_base_from_the_remote_it_already_resolved() {
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new(|_, _| ok(None)),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("main", None),
        ..input(
            "command:launch:resolved-remote",
            "thread:launch:resolved-remote",
            None,
        )
    };
    harness.launch(launch).await.unwrap();
    harness.settled().await;
    assert_eq!(
        fetched(&harness).first(),
        Some(&fetch_of("main", remote("origin", "main")))
    );
}

#[tokio::test]
async fn shows_the_fetch_diagnosis_when_preparing_a_worktree_from_origin_fails() {
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new(|_, _| fails(FETCH_DIAGNOSIS)),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("main", None),
        ..input(
            "command:launch:fetch-failure",
            "thread:launch:fetch-failure",
            Some("Start from origin"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    harness.settled().await;
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(
        projection["messages"][0]["text"],
        json!("Start from origin")
    );
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    assert_eq!(projection["thread"].get("worktreePath"), Some(&Value::Null));
    assert_eq!(
        turn_item(&projection, "command_execution").unwrap()["status"],
        json!("failed")
    );
    let error = turn_item(&projection, "error").unwrap();
    let message = text(&error["failure"], "message").unwrap();
    assert!(message.contains(FETCH_DIAGNOSIS), "{message}");
    assert!(created_worktrees(&harness).is_empty());
    assert!(harness.calls.setups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn names_the_missing_base_branch_when_a_worktree_cannot_be_created_from_it() {
    let harness = Harness::with(Options {
        git: FakeGit {
            worktree_base_remote: Box::new(|_, _| ok(Some(remote("origin", "master")))),
            // The remote has `dev` alone.
            fetch_worktree_base_commit: Box::new(|_, _| ok(None)),
            create_worktree: Box::new(|_, _| {
                now(Err(CreateWorktreeError::RefNotFound(
                    "invalid reference: master".into(),
                )))
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("master", None),
        ..input(
            "command:launch:missing-base",
            "thread:launch:missing-base",
            Some("Start from master"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    harness.settled().await;
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    let error = turn_item(&projection, "error").unwrap();
    let message = text(&error["failure"], "message").unwrap();
    let expected =
        r#"Base ref "master" does not resolve to a commit in project "Project" (/repo)."#;
    assert!(message.contains(expected), "{message}");
    assert_eq!(created_worktrees(&harness)[0].ref_name, "master");
}

#[tokio::test]
async fn refuses_a_worktree_in_a_non_git_project_before_checking_base() {
    for base_ref in ["origin/master", ":/initial"] {
        let harness = Harness::with(Options {
            git: FakeGit {
                repository_root: Box::new(|_| ok(None)),
                ..FakeGit::default()
            },
            ..Options::default()
        })
        .await;
        let check = async |strategy: ThreadLaunchWorkspaceStrategy| {
            let input = check_input(strategy, None);
            harness.launches.check_worktree_base(&input).await
        };
        let result = check(unnamed_worktree(base_ref, true)).await;
        let Err(WorktreeBaseError::NotRepository {
            project_id,
            project_title,
            workspace_root,
        }) = result
        else {
            panic!("{base_ref}: expected ThreadLaunchNotRepositoryError, got {result:?}");
        };
        assert_eq!(project_id, PROJECT, "{base_ref}");
        assert_eq!(project_title, "Project", "{base_ref}");
        assert_eq!(workspace_root, ROOT, "{base_ref}");
        let root = check(ThreadLaunchWorkspaceStrategy::Root { branch: None }).await;
        assert!(root.is_ok(), "{base_ref}: {root:?}");
        let existing = check(existing("/existing-worktree", None)).await;
        assert!(existing.is_ok(), "{base_ref}: {existing:?}");
    }
}

#[tokio::test]
async fn leaves_uncertain_git_detection_failures_to_workspace_preparation() {
    let harness = Harness::with(Options {
        git: FakeGit {
            repository_root: Box::new(|_| fails("Detection failed.")),
            has_commit: Box::new(|_, _| ok(true)),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let input = check_input(worktree_from_origin("main", None), None);
    let checked = harness.launches.check_worktree_base(&input).await;
    assert!(checked.is_ok(), "{checked:?}");
}

#[tokio::test]
async fn refuses_a_new_worktree_whose_base_ref() {
    for (name, base_ref, start_from_origin, origin) in [
        ("is missing", "t3/renamed", false, true),
        ("has no origin to come from", "t3/renamed", true, false),
        (
            "was deleted on its remote",
            "origin/development",
            true,
            true,
        ),
        ("is a previous checkout there never was", "-", false, true),
    ] {
        let harness = Harness::with(Options {
            git: FakeGit {
                has_commit: Box::new(|_, ref_name| ok(ref_name == "HEAD")),
                fetch_worktree_base_commit: Box::new(|_, _| ok(None)),
                worktree_base_remote: Box::new(move |_, _| {
                    ok(origin.then(|| remote("origin", "main")))
                }),
                has_ref_named: Box::new(|_, _| ok(false)),
                ..FakeGit::default()
            },
            ..Options::default()
        })
        .await;
        let input = check_input(unnamed_worktree(base_ref, start_from_origin), None);
        let error = harness.launches.check_worktree_base(&input).await;
        let error = error.expect_err(name);
        assert_eq!(error.tag(), "ThreadLaunchBaseRefError", "{name}");
        assert_eq!(
            error.to_string(),
            format!(
                "Base ref \"{base_ref}\" does not resolve to a commit in project \"Project\" (/repo)."
            ),
            "{name}"
        );
        let WorktreeBaseError::BaseRef {
            project_id,
            base_ref: refused,
            ..
        } = error
        else {
            panic!("{name}: expected ThreadLaunchBaseRefError");
        };
        assert_eq!(project_id, PROJECT, "{name}");
        assert_eq!(refused, base_ref, "{name}");
    }
}

#[tokio::test]
async fn refuses_a_new_worktree_whose_explicit_branch_already_exists() {
    const TEMPORARY: &str = "t3code/0b5e7a1c-3f2d-4e8a-9b6c-1d2e3f4a5b6c";
    let harness = Harness::with(Options {
        git: FakeGit {
            has_commit: Box::new(|_, ref_name| ok(ref_name == "main")),
            // `refs/heads/feature/tagged` is a tag, so no branch has that name.
            local_branch_names: Box::new(|_| {
                ok(["feature/idle", "feature/taken", "main", TEMPORARY]
                    .map(str::to_owned)
                    .to_vec())
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let check = async |branch: &str, base_ref: &str| {
        let input = check_input(worktree(base_ref, Some(branch)), None);
        match harness.launches.check_worktree_base(&input).await {
            Ok(()) => "accepted",
            Err(error) => error.tag(),
        }
    };
    for (branch, expected) in [
        ("feature/idle", "ThreadLaunchBranchExistsError"),
        ("feature/taken", "ThreadLaunchBranchExistsError"),
        (TEMPORARY, "ThreadLaunchBranchExistsError"),
        ("feature/fresh", "accepted"),
        ("feature/tagged", "accepted"),
    ] {
        assert_eq!(check(branch, "main").await, expected, "{branch}");
    }
    // A `:/text` base skips the base check but not the branch check.
    assert_eq!(
        check("feature/taken", ":/initial").await,
        "ThreadLaunchBranchExistsError"
    );
}

#[tokio::test]
async fn refuses_a_new_worktree_branch_that_collides_with_branch() {
    for (requested, blocking) in [("werkstatt/baseline", "werkstatt"), ("foo", "foo/bar")] {
        let harness = Harness::with(Options {
            git: FakeGit {
                has_commit: Box::new(|_, _| ok(true)),
                local_branch_names: Box::new(|_| {
                    ok(["main", "werkstatt", "foo/bar"].map(str::to_owned).to_vec())
                }),
                ..FakeGit::default()
            },
            ..Options::default()
        })
        .await;
        let command_id = "launch:branch-conflict";
        let check = async |branch: &str| {
            let input = check_input(worktree("main", Some(branch)), Some(command_id));
            harness.launches.check_worktree_base(&input).await
        };
        let free = check("werkstatt-baseline").await;
        assert!(free.is_ok(), "{requested}: {free:?}");
        let error = check(requested).await;
        let Err(WorktreeBaseError::BranchConflict {
            branch,
            conflicting_branch,
            ..
        }) = error
        else {
            panic!("{requested}: expected ThreadLaunchBranchConflictError, got {error:?}");
        };
        assert_eq!(branch, requested);
        assert_eq!(conflicting_branch, blocking, "{requested}");
        let launch = ThreadLaunchInput {
            workspace_strategy: worktree("main", Some(requested)),
            ..input(command_id, "thread:branch-conflict", None)
        };
        harness.launch(launch).await.unwrap();
        let repeated = check(requested).await;
        assert!(repeated.is_ok(), "{requested}: {repeated:?}");
        harness.settled().await;
    }
}
