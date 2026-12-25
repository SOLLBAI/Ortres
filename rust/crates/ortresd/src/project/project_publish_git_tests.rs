#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::project::project_clone_node::test_node::{FakeNode, died, start};

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A bare remote beside a checkout of `main` with one commit.
fn repositories() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let folder = tempfile::tempdir().expect("tempdir");
    let (bare, work) = (folder.path().join("bare.git"), folder.path().join("work"));
    git(folder.path(), &["init", "--quiet", "--bare", "bare.git"]);
    git(folder.path(), &["init", "--quiet", "-b", "main", "work"]);
    git(
        &work,
        &["commit", "--quiet", "--allow-empty", "-m", "first"],
    );
    (folder, bare, work)
}

fn publisher(fake: &FakeNode) -> HostPublishGit {
    let definitions = Arc::new(built_in_source_control_definitions().expect("definitions"));
    let host = Arc::new(HostGit::new("git".to_owned(), definitions));
    HostPublishGit::new("git".to_owned(), host, Arc::clone(&fake.node))
}

fn lending() -> FakeNode {
    start(|_, _| Exit::Success(json!(null)))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn adds_the_remote_and_pushes_the_branch_under_nodes_config_lock() {
    let (_folder, bare, work) = repositories();
    let fake = lending();
    let publish = publisher(&fake);
    let remote = publish
        .ensure_remote(text(&work), "origin".to_owned(), text(&bare))
        .await
        .expect("remote");
    assert_eq!(remote, "origin");
    let branch = publish
        .push_current_branch(text(&work), remote)
        .await
        .expect("push");
    assert_eq!(branch, "main");
    assert_eq!(
        git(&bare, &["rev-parse", "refs/heads/main"]),
        git(&work, &["rev-parse", "HEAD"])
    );
    assert_eq!(git(&work, &["config", "branch.main.remote"]), "origin");
    assert_eq!(
        git(&work, &["config", "branch.main.merge"]),
        "refs/heads/main"
    );
    let locks: Vec<_> = fake
        .asked()
        .into_iter()
        .filter_map(|(_, payload)| payload["lock"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(locks, ["config", "config"]);
}

#[tokio::test]
async fn publishes_a_branch_named_after_the_remote_without_the_prefix() {
    let (_folder, bare, work) = repositories();
    git(&work, &["switch", "--quiet", "-c", "origin/topic"]);
    git(&work, &["remote", "add", "origin", &text(&bare)]);
    let fake = lending();
    let branch = publisher(&fake)
        .push_current_branch(text(&work), "origin".to_owned())
        .await
        .expect("push");
    assert_eq!(branch, "origin/topic");
    git(&bare, &["rev-parse", "refs/heads/topic"]);
}

#[tokio::test]
async fn refuses_to_push_a_detached_head() {
    let (_folder, bare, work) = repositories();
    git(&work, &["remote", "add", "origin", &text(&bare)]);
    git(&work, &["switch", "--quiet", "--detach"]);
    let fake = lending();
    let publish = publisher(&fake);
    assert_eq!(publish.status_branch(text(&work)).await, Ok(None));
    let error = publish
        .push_current_branch(text(&work), "origin".to_owned())
        .await
        .expect_err("detached");
    assert_eq!(error["detail"], "Cannot push from detached HEAD.");
}

#[tokio::test]
async fn a_refused_lock_adds_no_remote() {
    let (_folder, bare, work) = repositories();
    let fake = start(|_, _| died());
    let error = publisher(&fake)
        .ensure_remote(text(&work), "origin".to_owned(), text(&bare))
        .await
        .expect_err("refused");
    assert_eq!(error["_tag"], "GitCommandError");
    assert_eq!(git(&work, &["remote"]), "");
}

#[tokio::test]
async fn a_push_the_remote_cannot_take_is_a_git_error() {
    let (folder, _bare, work) = repositories();
    let missing = text(&folder.path().join("missing.git"));
    git(&work, &["remote", "add", "origin", &missing]);
    let fake = lending();
    let error = publisher(&fake)
        .push_current_branch(text(&work), "origin".to_owned())
        .await
        .expect_err("no remote");
    assert_eq!(error["_tag"], "GitCommandError");
}

#[tokio::test]
async fn invalidating_returns_a_lease_to_node_and_forgets_here() {
    let fake = lending();
    let forgotten = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&forgotten);
    let forget: ForgetRefs = Arc::new(move |cwd| log.lock().unwrap().push(cwd.to_owned()));
    invalidate_refs(Arc::clone(&fake.node), forget)("/work/repo".to_owned()).await;
    let asked = fake.asked();
    assert_eq!(asked[0].1["lock"], "repository");
    assert_eq!(asked[1].1["leaseId"], asked[0].1["leaseId"]);
    assert_eq!(*forgotten.lock().unwrap(), ["/work/repo"]);
}
