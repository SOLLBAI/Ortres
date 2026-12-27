#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::testkit::*;
use super::*;
use crate::project::project_service::test_fixture::{git, native, temp_directory};
use crate::workspace::task_folders::testkit::{PROJECT, World};

struct Checkout {
    _folder: tempfile::TempDir,
    root: String,
    /// A clone of `<root>/origin`, on `main`.
    cwd: String,
}

fn checkout() -> Checkout {
    let (folder, root) = temp_directory("server-git-");
    let origin = native(format!("{root}/origin"));
    std::fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    let commit = ["commit", "-q", "--allow-empty", "-m", "initial"];
    git(&origin, &commit);
    git(&root, &["clone", "-q", "origin", "clone"]);
    Checkout {
        cwd: native(format!("{root}/clone")),
        _folder: folder,
        root,
    }
}

fn topic_at<'a>(cwd: &'a str, path: &'a str) -> CreateWorktreeInput<'a> {
    CreateWorktreeInput {
        cwd,
        ref_name: "origin/main",
        new_ref_name: Some("topic"),
        base_ref_name: Some("origin/main"),
        path: Some(path),
    }
}

fn remember_refs(vcs: &VcsState, cwd: &str) {
    let caches = vcs.status_caches();
    caches.remember_common_dir(cwd, "common");
    caches.remember_default_branch("common", Some("main".to_owned()));
    assert!(caches.default_branch("common").is_some());
}

#[tokio::test]
async fn writes_refs_under_nodes_locks_and_forgets_what_was_known_of_them() {
    let Checkout { cwd, root, _folder } = checkout();
    let vcs = vcs_state();
    let node = NodeLocks::serve(&vcs, true);
    let workflow = a_server_git(&vcs, &root);
    let tree = native(format!("{root}/tree"));
    let wrote_under = |lock: &str| {
        assert_eq!(node.take(), [lock, "given back"]);
        assert_eq!(vcs.status_caches().default_branch("common"), None);
        remember_refs(&vcs, &cwd);
    };

    remember_refs(&vcs, &cwd);
    let created = workflow.create_worktree(topic_at(&cwd, &tree)).await;
    let expected = json!({ "worktree": { "path": tree, "refName": "topic" } });
    assert_eq!(created, Ok(expected));
    assert_eq!(
        node.take(),
        [
            "repository",
            "config",
            "given back",
            "config",
            "given back",
            "share topic",
            "given back"
        ]
    );
    assert_eq!(vcs.status_caches().default_branch("common"), None);
    let base = git(&cwd, &["config", "--get", "branch.topic.t3-merge-base"]);
    assert_eq!(base.trim(), "main");

    remember_refs(&vcs, &cwd);
    let commit = git(&cwd, &["rev-parse", "HEAD"]).trim().to_owned();
    let fetched = workflow.fetch_worktree_base_commit(&cwd, "main").await;
    let tracking = RemoteTrackingCommit {
        commit_sha: commit,
        remote_ref_name: "origin/main".to_owned(),
    };
    assert_eq!(fetched, Ok(Some(tracking)));
    wrote_under("repository");

    let renamed = workflow.rename_branch(&cwd, "topic", "renamed").await;
    assert_eq!(renamed, Ok(()));
    wrote_under("config");
    let current = workflow.current_branch(&tree).await;
    assert_eq!(current, Ok(Some("renamed".to_owned())));

    assert_eq!(workflow.remove_worktree(&cwd, &tree, false).await, Ok(()));
    wrote_under("repository");
    assert_eq!(workflow.prune_worktrees(&cwd).await, Ok(()));
    wrote_under("repository");
    let deleted = workflow.delete_local_branch(&cwd, "renamed").await;
    assert_eq!(deleted, Ok(()));
    wrote_under("config");
    let names = workflow.list_local_branch_names(&cwd).await;
    assert_eq!(names, Ok(vec!["main".to_owned()]));
    assert_eq!(node.take(), Vec::<String>::new());
}

/// A rollback must not stop where Node is gone or does not answer.
#[tokio::test]
async fn writes_without_a_lock_that_node_does_not_give() {
    for refusing in [false, true] {
        let Checkout { cwd, root, _folder } = checkout();
        let vcs = vcs_state();
        let node = refusing.then(|| NodeLocks::serve(&vcs, false));
        let workflow = a_server_git(&vcs, &root);
        let tree = native(format!("{root}/tree"));
        let created = workflow.create_worktree(topic_at(&cwd, &tree)).await;
        assert!(created.is_ok(), "{created:?}");
        assert_eq!(workflow.remove_worktree(&cwd, &tree, false).await, Ok(()));
        let deleted = workflow.delete_local_branch(&cwd, "topic").await;
        assert_eq!(deleted, Ok(()));
        if let Some(node) = node {
            let asked = [
                "repository",
                "config",
                "config",
                "share topic",
                "repository",
                "config",
            ];
            assert_eq!(node.take(), asked);
        }
    }
}

/// `git submodule init` writes the submodule's address into the config of the repository.
#[tokio::test]
async fn sets_up_submodules_as_the_project_at_the_folder_has_it() {
    let world = World::new();
    let shop = world.repository("shop");
    let commit = world.run(&shop, &["rev-parse", "HEAD"]);
    let link = format!("160000,{},lib", commit.trim());
    let modules = "[submodule \"lib\"]\n\tpath = lib\n\turl = ./gone\n";
    std::fs::write(format!("{shop}/.gitmodules"), modules).unwrap();
    world.run(&shop, &["add", ".gitmodules"]);
    world.run(&shop, &["update-index", "--add", "--cacheinfo", &link]);
    world.run(&shop, &["commit", "-q", "-m", "with a submodule"]);
    world.set_project(&shop, &[]).await;
    let settings = Arc::clone(&world.settings) as _;
    let workflow = server_git(&vcs_state(), &world.sql, settings, &world.worktrees_dir);
    let is_set_up = async |branch: &str| {
        let path = world.path(&format!("trees/{branch}"));
        let input = CreateWorktreeInput {
            cwd: &shop,
            ref_name: "main",
            new_ref_name: Some(branch),
            base_ref_name: None,
            path: Some(&path),
        };
        workflow.create_worktree(input).await.unwrap();
        let config = world.run(&shop, &["config", "--list", "--local"]);
        config.contains("submodule.lib.url=")
    };

    (world.settings).update(json!({ "worktreeSubmodules": "none" }));
    assert!(!is_set_up("everywhere").await);
    let of_project = json!({ PROJECT: { "worktreeSubmodules": "top-level" } });
    (world.settings).update(json!({ "projectSettingsOverrides": of_project }));
    let elsewhere = workflow.creation_settings(&world.path("elsewhere")).await;
    assert_eq!(elsewhere.submodules, Some("none".to_owned()));
    assert!(is_set_up("project").await);
}

#[tokio::test]
async fn places_a_worktree_without_a_path_in_the_configured_folder() {
    let world = World::new();
    let shop = world.repository("shop");
    let settings = Arc::clone(&world.settings) as _;
    let workflow = server_git(&vcs_state(), &world.sql, settings, &world.worktrees_dir);
    let place = async |branch: &str| {
        let input = CreateWorktreeInput {
            cwd: &shop,
            ref_name: "main",
            new_ref_name: Some(branch),
            base_ref_name: None,
            path: None,
        };
        let created = workflow.create_worktree(input).await.unwrap();
        created["worktree"]["path"].as_str().unwrap().to_owned()
    };
    let first = place("first").await;
    assert!(first.starts_with(&world.worktrees_dir), "{first}");
    let chosen = world.path("chosen");
    (world.settings).update(json!({ "worktreesDirectory": chosen }));
    let second = place("second").await;
    assert!(second.starts_with(&chosen), "{second}");
}

#[tokio::test]
async fn is_an_error_where_the_driver_leaves_a_request_to_node() {
    let Checkout { cwd, root, _folder } = checkout();
    let mut workflow = a_server_git(&vcs_state(), &root);
    workflow.git = native(format!("{root}/no-git"));
    let told = |method: &str, command: &str| {
        let detail = "Git could not be started, or the project's folder or t3.json is written in a way this server does not read.";
        let operation = format!("GitWorkflowService.{method}");
        plain_error(&operation, command, &cwd, detail)
    };
    let tree = native(format!("{root}/tree"));
    let created = workflow.create_worktree(topic_at(&cwd, &tree)).await;
    assert_eq!(created, Err(told("createWorktree", "git worktree add")));
    let removed = workflow.remove_worktree(&cwd, &tree, true).await;
    assert_eq!(removed, Err(told("removeWorktree", "git worktree remove")));
    let deleted = workflow.delete_local_branch(&cwd, "main").await;
    assert_eq!(deleted, Err(told("deleteLocalBranch", "git branch")));
    let current = workflow.current_branch(&cwd).await;
    assert_eq!(current, Err(told("currentBranch", "git symbolic-ref")));
}

#[tokio::test]
async fn tells_a_folder_outside_a_repository_as_node_does() {
    let (_folder, cwd) = temp_directory("server-git-plain-");
    let vcs = vcs_state();
    let node = NodeLocks::serve(&vcs, true);
    let workflow = a_server_git(&vcs, &cwd);
    assert_eq!(workflow.repository_root(&cwd).await, Ok(None));
    assert_eq!(workflow.current_branch(&cwd).await, Ok(None));
    let status = workflow.local_status(&cwd).await;
    assert_eq!(status, Ok(local::non_repository()));

    let cause = resolve_repository(&workflow.registry, &cwd).await;
    let cause = cause.unwrap_err();
    let refused = |method: &str| {
        let operation = format!("GitWorkflowService.{method}");
        let detail = "Failed to resolve the VCS driver for this Git command.";
        let mut error = plain_error(&operation, "vcs-route", &cwd, detail);
        error["cause"] = cause.clone();
        error
    };
    let created = workflow.create_worktree(topic_at(&cwd, "/tree")).await;
    assert_eq!(created, Err(refused("createWorktree")));
    let removed = workflow.remove_worktree(&cwd, "/tree", true).await;
    assert_eq!(removed, Err(refused("removeWorktree")));
    let deleted = workflow.delete_local_branch(&cwd, "main").await;
    assert_eq!(deleted, Err(refused("deleteLocalBranch")));
    let pruned = workflow.prune_worktrees(&cwd).await;
    assert_eq!(pruned, Err(refused("pruneWorktrees")));
    let fetched = workflow.fetch_worktree_base_commit(&cwd, "main").await;
    assert_eq!(fetched, Err(refused("fetchWorktreeBaseCommit")));
    let has_commit = workflow.has_commit(&cwd, "HEAD").await;
    assert_eq!(has_commit, Err(refused("hasCommit")));
    let names = workflow.list_local_branch_names(&cwd).await;
    assert_eq!(names, Err(refused("listLocalBranchNames")));
    let primary = workflow.resolve_primary_remote_name(&cwd).await;
    assert_eq!(primary, Err(refused("resolvePrimaryRemoteName")));
    let tracking = workflow.resolve_remote_tracking_commit(&cwd, "main", "origin");
    let tracking = tracking.await;
    assert_eq!(tracking, Err(refused("resolveRemoteTrackingCommit")));
    let renamed = workflow.rename_branch(&cwd, "a", "b").await;
    let expected = json!({
        "_tag": "GitManagerError",
        "operation": "GitWorkflowService.renameBranch",
        "cwd": cwd,
        "detail": "Failed to resolve the VCS driver for this Git workflow.",
        "cause": cause,
    });
    assert_eq!(renamed, Err(expected));
    assert_eq!(node.take(), Vec::<String>::new());
}

#[tokio::test]
async fn resolves_the_commit_a_remote_was_last_seen_at() {
    let Checkout { cwd, root, _folder } = checkout();
    let workflow = a_server_git(&vcs_state(), &root);
    let commit = git(&cwd, &["rev-parse", "HEAD"]).trim().to_owned();
    let seen = |remote_ref_name: &str| {
        Ok(RemoteTrackingCommit {
            commit_sha: commit.clone(),
            remote_ref_name: remote_ref_name.to_owned(),
        })
    };
    let resolve = |name| workflow.resolve_remote_tracking_commit(&cwd, name, "origin");
    assert_eq!(resolve("main").await, seen("origin/main"));
    assert_eq!(resolve(" origin/main ").await, seen("origin/main"));
    // No remote is called `other`, so the whole name is a branch of the fallback's.
    let refused = resolve("other/main").await.unwrap_err();
    let operation = "GitVcsDriver.resolveRemoteTrackingCommit";
    assert_eq!(refused["operation"], operation, "{refused}");

    assert_eq!(workflow.has_commit(&cwd, "origin/main").await, Ok(true));
    assert_eq!(workflow.has_commit(&cwd, "other/main").await, Ok(false));
    let primary = workflow.resolve_primary_remote_name(&cwd).await;
    assert_eq!(primary, Ok("origin".to_owned()));
    let default = workflow.resolve_default_branch_name(&cwd, "origin").await;
    assert_eq!(default, Ok(Some("main".to_owned())));
}

// Links need a privilege on Windows.
#[cfg(unix)]
#[tokio::test]
async fn reads_the_status_behind_a_link_after_each_checkout() {
    let Checkout { cwd, root, _folder } = checkout();
    let link = format!("{root}/link");
    std::os::unix::fs::symlink(&cwd, &link).unwrap();
    let workflow = a_server_git(&vcs_state(), &root);
    let found = workflow.repository_root(&link).await;
    assert_eq!(found, Ok(Some(cwd.clone())));
    for branch in ["main", "other"] {
        git(&cwd, &["checkout", "-q", "-B", branch]);
        workflow.invalidate_local_status(&link).await;
        let status = workflow.local_status(&link).await.unwrap();
        assert_eq!(status["refName"], branch, "{status}");
    }
}
