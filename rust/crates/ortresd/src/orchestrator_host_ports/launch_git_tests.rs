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

fn record_submodule(world: &World, cwd: &str, name: &str, url: &str, commit: &str) {
    let key = |field: &str| format!("submodule.{name}.{field}");
    for (field, value) in [("path", name), ("url", url)] {
        world.run(cwd, &["config", "-f", ".gitmodules", &key(field), value]);
    }
    let link = format!("160000,{commit},{name}");
    world.run(cwd, &["add", ".gitmodules"]);
    world.run(cwd, &["update-index", "--add", "--cacheinfo", &link]);
    world.run(cwd, &["commit", "-q", "-m", "with a submodule"]);
}

/// The submodule's repository is gone, so its checkout fails and the worktree stays.
#[tokio::test]
async fn reports_what_became_of_the_submodules() {
    let world = World::new();
    let shop = world.repository("shop");
    let commit = world.run(&shop, &["rev-parse", "HEAD"]);
    record_submodule(&world, &shop, "lib", "./gone", commit.trim());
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

/// Serves the repositories in `root` like a remote: Git refuses submodules by file path. Answers
/// the start of their address.
#[cfg(unix)]
fn serve_repositories(root: &str) -> String {
    use std::os::fd::OwnedFd;
    use std::process::Stdio;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("git://{}", listener.local_addr().unwrap());
    let base = format!("--base-path={root}");
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let socket = OwnedFd::from(socket.unwrap());
            let output = socket.try_clone().unwrap();
            let served = std::process::Command::new("git")
                .args(["daemon", "--inetd", "--export-all", &base])
                .stdin(Stdio::from(socket))
                .stdout(Stdio::from(output))
                .status();
            assert!(served.is_ok());
        }
    });
    address
}

#[cfg(unix)]
#[tokio::test]
async fn checks_out_the_recorded_commit_of_a_submodule_and_reports_the_transfer() {
    let world = World::new();
    let (shop, lib) = (world.repository("shop"), world.repository("lib"));
    let recorded = world.run(&lib, &["rev-parse", "HEAD"]);
    world.run(&lib, &["commit", "-q", "--allow-empty", "-m", "newer"]);
    let url = format!("{}/lib", serve_repositories(&world.root));
    record_submodule(&world, &shop, "lib", &url, recorded.trim());
    let reported = Arc::new(Reported::default());
    let git = launched(&world);
    let created = git.create_worktree(topic(&shop, "main"), reported.clone());
    let path = created.await.expect("the worktree is made").path;
    let told = reported.take();
    assert_eq!(told.last().unwrap(), "submodules finished true None");
    assert!(told.contains(&"submodule received".to_owned()), "{told:?}");
    let checked_out = world.run(&format!("{path}/lib"), &["rev-parse", "HEAD"]);
    assert_eq!(checked_out, recorded);
    assert_eq!(world.run(&path, &["status", "--porcelain"]), "");
}

#[cfg(unix)]
#[tokio::test]
async fn checks_out_the_other_submodules_when_one_cannot_be_cloned() {
    let world = World::new();
    let (shop, lib) = (world.repository("shop"), world.repository("lib"));
    let commit = world.run(&lib, &["rev-parse", "HEAD"]);
    let url = format!("{}/lib", serve_repositories(&world.root));
    record_submodule(&world, &shop, "lib", &url, commit.trim());
    record_submodule(
        &world,
        &shop,
        "missing",
        "/nonexistent/repo.git",
        commit.trim(),
    );
    let reported = Arc::new(Reported::default());
    let git = launched(&world);
    let created = git.create_worktree(topic(&shop, "main"), reported.clone());
    let path = created.await.expect("the worktree is made").path;
    let told = reported.take();
    let finished: Vec<_> = (told.iter())
        .filter(|line| line.starts_with("submodules finished"))
        .collect();
    assert_eq!(finished.len(), 1, "{told:?}");
    assert!(finished[0].contains("false"), "{told:?}");
    assert!(finished[0].contains("GitVcsDriver.createWorktree.updateSubmodules"));
    // One that was cloned must not stay a bare Git folder that reads as modified.
    assert_eq!(world.run(&path, &["status", "--porcelain"]), "");
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn reports_the_checkout_of_a_hook_that_writes_over_a_megabyte() {
    let world = World::new();
    let shop = world.repository("shop");
    let hooks = world.path("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = "#!/bin/sh\nhead -c 1100000 /dev/zero | tr '\\0' x >&2\n";
    crate::test_program::write_program(format!("{hooks}/post-checkout"), hook);
    world.run(&shop, &["config", "core.hooksPath", &hooks]);
    let reported = Arc::new(Reported::default());
    let git = launched(&world);
    let created = git.create_worktree(topic(&shop, "main"), reported.clone());
    let path = created.await.expect("the worktree is made").path;
    assert!(reported.take().contains(&format!("claimed {path}")));
    let heads = [&path, &shop].map(|cwd| world.run(cwd, &["rev-parse", "HEAD"]));
    assert_eq!(heads[0], heads[1]);
}

/// The worktree at `path` is whole and free for its owner, who can remove it.
async fn assert_left_to_its_owner(world: &World, git: &LaunchedGit, shop: &str, path: &str) {
    let listed = world.run(shop, &["worktree", "list", "--porcelain"]);
    // Git lists it with `/` on Windows too.
    assert!(listed.contains(&path.replace('\\', "/")), "{listed}");
    assert!(!listed.contains("locked"), "{listed}");
    let branch = world.run(path, &["branch", "--show-current"]);
    assert_eq!(branch.trim(), "topic");
    git.remove_worktree(shop, path).await.unwrap();
    assert_eq!(world.worktree_count(shop), 1);
    assert_eq!(branches(world, shop), ["main", "topic"]);
}

/// Aborts its caller as soon as the worktree is claimed, which is before Git unlocks it.
#[derive(Default)]
struct AbortedByClaim {
    caller: OnceLock<tokio::task::AbortHandle>,
    claimed: OnceLock<String>,
}

impl CreateWorktreeProgress for AbortedByClaim {
    fn on_worktree_claimed(&self, path: &str) {
        self.claimed.set(path.to_owned()).unwrap();
        self.caller.get().unwrap().abort();
    }

    fn on_checkout_progress(&self, _percent: i64) {}
    fn on_submodules_started(&self) {}
    fn on_submodules_disabled(&self, _source: &str) {}
    fn on_submodule_line(&self, _line: &str) {}
    fn on_submodules_finished(&self, _ok: bool, _detail: Option<&str>) {}
    fn on_task_folder_claimed(&self, _root: &str, _project_path: &str, _branch: &str) {}
    fn on_repository(&self, _name: &str, _done: usize, _total: usize) {}
}

#[tokio::test]
async fn a_creation_dropped_at_its_claim_leaves_an_unlocked_worktree_to_its_owner() {
    use crate::workspace::workspace_lease::with_workspace_lease;

    let world = World::new();
    let shop = world.repository("shop");
    let git = Arc::new(launched(&world));
    let progress = Arc::new(AbortedByClaim::default());
    let lease = world.path("lease");
    let creating = tokio::spawn({
        let (git, progress) = (Arc::clone(&git), Arc::clone(&progress));
        let (input, lease) = (topic(&shop, "main"), lease.clone());
        async move {
            let created = git.create_worktree(input, progress);
            with_workspace_lease(&lease, created).await.is_ok()
        }
    });
    progress.caller.set(creating.abort_handle()).unwrap();
    assert!(creating.await.is_err_and(|error| error.is_cancelled()));
    with_workspace_lease(&lease, async {}).await;
    let path = progress.claimed.get().expect("a claimed worktree");
    assert_left_to_its_owner(&world, &git, &shop, path).await;
}

/// The submodule's remote takes the connection and never answers.
#[tokio::test]
async fn a_creation_dropped_in_its_submodules_ends_git_and_keeps_the_worktree() {
    use crate::workspace::workspace_lease::with_workspace_lease;
    use tokio::io::AsyncReadExt as _;

    let world = World::new();
    let shop = world.repository("shop");
    let remote = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("git://{}/lib", remote.local_addr().unwrap());
    let commit = world.run(&shop, &["rev-parse", "HEAD"]);
    record_submodule(&world, &shop, "lib", &url, commit.trim());
    let git = Arc::new(launched(&world));
    let reported = Arc::new(Reported::default());
    let lease = world.path("lease");
    let creating = tokio::spawn({
        let (git, reported) = (Arc::clone(&git), Arc::clone(&reported));
        let (input, lease) = (topic(&shop, "main"), lease.clone());
        async move {
            let created = git.create_worktree(input, reported);
            with_workspace_lease(&lease, created).await.is_ok()
        }
    });
    let limit = std::time::Duration::from_secs(60);
    let connected = tokio::time::timeout(limit, remote.accept()).await;
    let (mut socket, _) = connected.expect("Git asks the remote").unwrap();
    creating.abort();
    assert!(creating.await.is_err_and(|error| error.is_cancelled()));
    with_workspace_lease(&lease, async {}).await;
    // Closed or reset, once Git has ended.
    let closed = tokio::time::timeout(limit, socket.read_to_end(&mut Vec::new())).await;
    assert!(closed.is_ok(), "Git still runs");
    let told = reported.take();
    assert_eq!(told.last().unwrap(), "submodules started");
    let path = told.iter().find_map(|line| line.strip_prefix("claimed "));
    assert_left_to_its_owner(&world, &git, &shop, path.unwrap()).await;
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_creation_ends_git_and_leaves_no_worktree_or_branch() {
    let world = World::new();
    let shop = world.repository("shop");
    drop_in_the_checkout(&world, &shop, &shop).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_creation_dropped_in_a_linked_checkout_leaves_no_worktree_or_branch() {
    let world = World::new();
    let shop = world.repository("shop");
    let linked = world.path("linked ü");
    world.run(&shop, &["config", "worktree.useRelativePaths", "true"]);
    world.run(&shop, &["worktree", "add", "-q", "--detach", &linked]);
    drop_in_the_checkout(&world, &shop, &linked).await;
}

#[cfg(unix)]
async fn drop_in_the_checkout(world: &World, shop: &str, cwd: &str) {
    use crate::workspace::workspace_lease::with_workspace_lease;

    let before = world.worktree_count(shop);
    let (started, hooks) = (world.path("started"), world.path("hooks"));
    let made = std::process::Command::new("mkfifo").arg(&started).status();
    assert!(made.unwrap().success());
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = format!("#!/bin/sh\necho started > \"{started}\"\nexec sleep 600\n");
    crate::test_program::write_program(format!("{hooks}/post-checkout"), hook);
    world.run(shop, &["config", "core.hooksPath", &hooks]);

    let git = Arc::new(launched(world));
    let reported = Arc::new(Reported::default());
    let lease = world.path("lease");
    // The lease around the creation is given up once its clean-up has ended.
    let creating = tokio::spawn({
        let (git, reported) = (Arc::clone(&git), Arc::clone(&reported));
        let (input, lease) = (topic(cwd, "main"), lease.clone());
        async move {
            let created = git.create_worktree(input, reported);
            with_workspace_lease(&lease, created).await.is_ok()
        }
    });
    let hung = tokio::task::spawn_blocking(move || std::fs::read_to_string(started));
    assert_eq!(hung.await.unwrap().unwrap(), "started\n");
    creating.abort();
    assert!(creating.await.is_err_and(|error| error.is_cancelled()));
    with_workspace_lease(&lease, async {}).await;
    let told = reported.take();
    assert!(!told.iter().any(|line| line.starts_with("claimed")));
    assert_eq!(world.worktree_count(shop), before);
    assert!(!branches(world, shop).contains(&"topic".to_owned()));

    world.run(shop, &["config", "--unset", "core.hooksPath"]);
    let again = git.create_worktree(topic(cwd, "main"), reported).await;
    assert_eq!(again.expect("the same branch again").ref_name, "topic");
}
