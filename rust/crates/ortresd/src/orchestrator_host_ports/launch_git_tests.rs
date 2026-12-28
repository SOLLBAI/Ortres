#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::super::launch_testkit::Reported;
use super::*;
use crate::server_git_workflow::testkit::{server_git, vcs_state};
use crate::workspace::task_folders::testkit::{PROJECT, World};

fn launched(world: &World) -> LaunchedGit {
    let settings = Arc::clone(&world.settings) as _;
    let git = server_git(&vcs_state(), &world.sql, settings, &world.worktrees_dir);
    LaunchedGit::new(Arc::new(git))
}

fn topic(cwd: &str, ref_name: &str) -> CreateWorktreeInput {
    CreateWorktreeInput {
        cwd: cwd.to_owned(),
        ref_name: ref_name.to_owned(),
        new_ref_name: "topic".to_owned(),
        base_ref_name: ref_name.to_owned(),
    }
}

fn branches(world: &World, cwd: &str) -> Vec<String> {
    let listed = world.run(cwd, &["branch", "--format=%(refname:short)"]);
    listed.lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn makes_renames_and_removes_the_worktree_of_a_launch() {
    let world = World::new();
    let shop = world.repository("shop");
    let git = launched(&world);
    let reported = Arc::new(Reported::default());
    let created = git.create_worktree(topic(&shop, "main"), reported.clone());
    let created = created.await.expect("the worktree is made");
    assert_eq!(created.ref_name, "topic");
    let mut told = reported.take();
    told.dedup();
    let claimed = format!("claimed {}", created.path);
    assert_eq!(told, ["checkout 100".to_owned(), claimed]);

    assert!(git.has_ref_named(&shop, "topic").await.unwrap());
    assert!(!git.has_ref_named(&shop, "top*").await.unwrap());
    assert!(!git.has_ref_named(&shop, "gone").await.unwrap());
    let rename = |old: &str, new: &str, exact_name| RenameBranchInput {
        cwd: created.path.clone(),
        old_branch: old.to_owned(),
        new_branch: new.to_owned(),
        exact_name,
    };
    let renamed = git.rename_branch(rename("topic", "main", false)).await;
    assert_eq!(renamed.unwrap(), "main-1");
    let renamed = git.rename_branch(rename("main-1", "login", true)).await;
    assert_eq!(renamed.unwrap(), "login");

    git.remove_worktree(&shop, &created.path).await.unwrap();
    git.delete_local_branch(&shop, "login").await.unwrap();
    assert_eq!(branches(&world, &shop), ["main"]);
    assert_eq!(world.worktree_count(&shop), 1);
}

#[tokio::test]
async fn tells_a_missing_base_from_other_failures() {
    let world = World::new();
    let shop = world.repository("shop");
    let git = launched(&world);
    let missing = git.create_worktree(topic(&shop, "gone"), Arc::new(Reported::default()));
    let missing = missing.await.unwrap_err();
    assert!(matches!(missing, CreateWorktreeError::RefNotFound(_)));
    world.run(&shop, &["branch", "topic"]);
    let taken = git.create_worktree(topic(&shop, "main"), Arc::new(Reported::default()));
    let taken = taken.await.unwrap_err();
    assert!(matches!(taken, CreateWorktreeError::Other(_)));
    assert_eq!(branches(&world, &shop), ["main", "topic"]);
}

#[tokio::test]
async fn fetches_the_base_from_the_remote_that_serves_it() {
    let world = World::new();
    let origin = world.repository("origin");
    let clone = world.path("clone");
    world.run(&world.root, &["clone", "-q", &origin, &clone]);
    let git = launched(&world);
    let remote = git.resolve_worktree_base_remote(&clone, "main").await;
    let remote = remote.unwrap().expect("a remote");
    let expected = WorktreeBaseRemote {
        remote_name: "origin".to_owned(),
        branch_name: "main".to_owned(),
    };
    assert_eq!(remote, expected);
    world.run(&origin, &["commit", "-q", "--allow-empty", "-m", "next"]);
    let base = git.fetch_worktree_base_commit(&clone, "main", &remote);
    let base = base.await.unwrap().expect("a commit");
    assert_eq!(base.remote_ref_name, "origin/main");
    let next = world.run(&origin, &["rev-parse", "main"]);
    assert_eq!(base.commit_sha, next.trim());
}

/// The submodule's repository is gone, so its checkout fails and the worktree stays.
#[tokio::test]
async fn reports_what_became_of_the_submodules() {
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
    let git = launched(&world);
    let reported = Arc::new(Reported::default());
    let created = git.create_worktree(topic(&shop, "main"), reported.clone());
    created.await.expect("the worktree is made");
    let told = reported.take();
    let after: Vec<_> = (told.iter())
        .skip_while(|line| !line.starts_with("claimed"))
        .skip(1)
        .collect();
    assert_eq!(after[0], "submodules started");
    let failed = "submodules finished false Some(\"Git command failed in GitVcsDriver.createWorktree.updateSubmodules";
    assert!(after[1].starts_with(failed), "{after:?}");

    let none = serde_json::json!({ PROJECT: { "worktreeSubmodules": "none" } });
    (world.settings).update(serde_json::json!({ "projectSettingsOverrides": none }));
    let mut other = topic(&shop, "main");
    other.new_ref_name = "other".to_owned();
    git.create_worktree(other, reported.clone()).await.unwrap();
    let told = reported.take();
    assert_eq!(told.last().unwrap(), "submodules disabled in settings");
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_creation_ends_git_and_leaves_no_worktree_or_branch() {
    use crate::workspace::workspace_lease::with_workspace_lease;

    let world = World::new();
    let shop = world.repository("shop");
    let (started, hooks) = (world.path("started"), world.path("hooks"));
    let made = std::process::Command::new("mkfifo").arg(&started).status();
    assert!(made.unwrap().success());
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = format!("#!/bin/sh\necho started > \"{started}\"\nexec sleep 600\n");
    crate::test_program::write_program(&format!("{hooks}/post-checkout"), hook);
    world.run(&shop, &["config", "core.hooksPath", &hooks]);

    let git = launched(&world);
    let input = topic(&shop, "main");
    let lease = world.path("lease");
    // The lease around the creation is given up once its clean-up has ended.
    let creating = tokio::spawn({
        let lease = lease.clone();
        async move {
            let created = git.create_worktree(input, Arc::new(Reported::default()));
            with_workspace_lease(&lease, created).await.is_ok()
        }
    });
    let hung = tokio::task::spawn_blocking(move || std::fs::read_to_string(started));
    assert_eq!(hung.await.unwrap().unwrap(), "started\n");
    creating.abort();
    assert!(creating.await.is_err_and(|error| error.is_cancelled()));
    with_workspace_lease(&lease, async {}).await;
    assert_eq!(world.worktree_count(&shop), 1);
    assert_eq!(branches(&world, &shop), ["main"]);
}
