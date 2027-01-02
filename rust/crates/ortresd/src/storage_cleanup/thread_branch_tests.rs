#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::inputs::Answer;
use super::testkit::*;
#[cfg(unix)]
use super::thread_tests::sibling;
use super::thread_tests::{
    SHARED_CHANGED, add_remote, first, read, run_paused, show_ref_output, thread_branches,
};
use super::{DAY_MS, Kind, Outcome, Report};
use crate::git_execute::{GitRun, execute_git};
use crate::usage_scan_cache::SCAN_CACHE_FILE_NAME;
use crate::workspace::restore_missing_worktree::TaskFolderCheckout;
use crate::workspace::task_folders::{Kept, RemoveTaskFolder, TaskFolderRemoval};
use crate::workspace::workspace_folders::TaskFolder;

// branch switching, open sessions, detached worktrees, team members, default branches

#[tokio::test]
async fn follows_a_branch_switched_while_nothing_watched_the_worktree() {
    let fixture = fixture().await;
    git(&fixture.worktree, &["switch", "-c", "renamed"]).await;
    let report = fixture.run().await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Repository or branch changed")
    );
    assert_eq!(thread_branches(&fixture), vec![json!("renamed")]);
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Removed);
}

#[tokio::test]
async fn does_not_measure_a_worktree_kept_for_an_open_provider_session() {
    let fixture = fixture().await;
    let walked = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&walked);
    fixture
        .service
        .set_on_read_directory(Arc::new(move |directory: &str| {
            locked(&seen).push(directory.to_owned());
        }));
    let root = fixture.worktree.clone();
    fixture
        .open_session("session-1", "thread-1", &fixture.worktree)
        .await;
    let kept = fixture.run().await;
    let entry = &kept.entries[0];
    assert_eq!(
        (entry.outcome, entry.reason.as_str(), entry.bytes),
        (Outcome::Kept, "Provider session is still open", None)
    );
    let inside: Vec<String> = (locked(&walked).iter())
        .filter(|directory| directory.starts_with(&root))
        .cloned()
        .collect();
    assert_eq!(inside, Vec::<String>::new());
    fixture.state().live_sessions = false;
    let removed = fixture.run().await;
    assert_eq!(removed.entries[0].outcome, Outcome::Removed);
    assert!(removed.entries[0].bytes.unwrap() > 0);
    assert!(locked(&walked).contains(&root));
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_a_worktree_for_a_live_session_in_a_missing_folder_under_its_stored_alias() {
    let fixture = fixture().await;
    let link = sibling(&fixture, "link");
    fs::create_dir_all(&link).unwrap();
    let linked_parent = format!("{link}/worktrees");
    std::os::unix::fs::symlink(&fixture.config.worktrees_dir, &linked_parent).unwrap();
    fixture.set_threads(vec![shell(json!({
        "branch": "feature",
        "worktreePath": format!("{linked_parent}/feature"),
    }))]);
    let missing = format!("{linked_parent}/feature/removed-folder");
    fixture
        .open_session("session-1", "thread-1", &missing)
        .await;
    let report = fixture.run().await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Provider session is still open")
    );
    assert_eq!(fixture.exists(&fixture.worktree), true);
}

#[tokio::test]
async fn compares_the_checked_out_branch_without_a_full_status() {
    let fixture = fixture().await;
    let worktree = fixture.worktree.as_str();
    let changed = (Outcome::Kept, "Repository or branch changed");
    let outcome_and_reason = |report: &Report| {
        let (_, outcome, reason) = first(report);
        (outcome, reason.to_owned())
    };
    let changed_owned = (changed.0, changed.1.to_owned());
    git(worktree, &["switch", "--orphan", "other"]).await;
    assert_eq!(outcome_and_reason(&fixture.run().await), changed_owned);
    git(worktree, &["tag", "feature", "feature"]).await;
    // Newer Git refuses to create a tag named HEAD, but still reads one.
    git(
        worktree,
        &["update-ref", "refs/tags/HEAD", "refs/heads/feature"],
    )
    .await;
    git(worktree, &["switch", "feature"]).await;
    assert_eq!(outcome_and_reason(&fixture.run().await), changed_owned);
    assert_eq!(thread_branches(&fixture), vec![json!("feature")]);
    let index = git(worktree, &["rev-parse", "--git-path", "index"]).await;
    let lock = format!("{}.lock", index.trim());
    fs::write(&lock, "").unwrap();
    let report = fixture.run().await;
    let entry = &report.entries[0];
    assert_eq!(
        (
            entry.outcome,
            entry.project_path.as_deref(),
            entry.path.as_deref(),
            entry.thread_id.as_deref(),
            entry.thread_title.as_deref(),
        ),
        (
            Outcome::Failed,
            Some(fixture.repo.as_str()),
            Some(worktree),
            Some("thread-1"),
            Some("Thread"),
        )
    );
    assert!(
        entry.reason.contains("Git index is locked"),
        "{}",
        entry.reason
    );
    assert_eq!(read(format!("{worktree}/tracked.txt")), "original\n");
    fs::remove_file(&lock).unwrap();
    let git_file = read(format!("{worktree}/.git"));
    fs::write(
        format!("{worktree}/.git"),
        "gitdir: /missing-git-directory\n",
    )
    .unwrap();
    assert_eq!(outcome_and_reason(&fixture.run().await), changed_owned);
    fs::write(format!("{worktree}/.git"), git_file).unwrap();
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Removed);
}

#[tokio::test]
async fn removes_a_clean_detached_worktree_only_when_every_commit_is_on_a_branch() {
    let fixture = fixture().await;
    let worktree = fixture.worktree.as_str();
    let tracked = format!("{worktree}/tracked.txt");
    git(worktree, &["checkout", "--detach"]).await;
    fs::write(&tracked, "unpushed\n").unwrap();
    git(worktree, &["commit", "-am", "unpushed"]).await;
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    git(worktree, &["checkout", "--detach", "main"]).await;
    let rebase = [
        "-c",
        "sequence.editor=echo break >>",
        "rebase",
        "-i",
        "--root",
    ];
    git(worktree, &rebase).await;
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    git(worktree, &["rebase", "--abort"]).await;
    git(worktree, &["checkout", "-b", "topic", "main"]).await;
    git(worktree, &["commit", "--allow-empty", "-m", "topic"]).await;
    git(worktree, &["checkout", "--detach", "main"]).await;
    fs::write(&tracked, "autostashed\n").unwrap();
    let merge = ["merge", "--autostash", "--no-ff", "--no-commit", "topic"];
    git(worktree, &merge).await;
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    git(worktree, &["merge", "--abort"]).await;
    assert_eq!(read(tracked.clone()), "autostashed\n");
    git(worktree, &["checkout", "--", "tracked.txt"]).await;
    git(worktree, &["bisect", "start"]).await;
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    git(worktree, &["bisect", "reset"]).await;
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Removed);
}

#[tokio::test]
async fn keeps_a_branch_worktree_with_a_paused_cherry_pick() {
    let fixture = fixture().await;
    let worktree = fixture.worktree.clone();
    // A worktree on a branch, not detached, can still be stopped on a clean cherry-pick.
    let mut run = GitRun::new(
        "cleanup-test",
        &worktree,
        vec!["cherry-pick".to_owned(), "main".to_owned()],
    );
    run.allow_non_zero_exit = true;
    let paused = execute_git("git", &run).await.unwrap();
    assert_ne!(paused.exit_code, Some(0));
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    git(&worktree, &["cherry-pick", "--abort"]).await;
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Removed);
}

#[tokio::test]
async fn keeps_a_branch_worktree_with_a_sequencer_folder() {
    let fixture = fixture().await;
    let worktree = fixture.worktree.clone();
    // A multi-commit pick keeps its remaining commits in the sequencer folder.
    let git_dir = git(&worktree, &["rev-parse", "--absolute-git-dir"]).await;
    let sequencer = format!("{}/sequencer", git_dir.trim());
    fs::create_dir_all(&sequencer).unwrap();
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    fs::remove_dir_all(&sequencer).unwrap();
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Removed);
}

fn allocated_bytes(path: &std::path::Path) -> u64 {
    let metadata = fs::metadata(path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::blocks(&metadata) * 512
    }
    #[cfg(not(unix))]
    {
        metadata.len()
    }
}

#[tokio::test]
async fn applies_each_keep_policy_to_each_kind_of_local_file() {
    let cases = [
        ("any-local-files", ".env", Outcome::Kept),
        ("uncommitted-changes", ".env", Outcome::Removed),
        ("tracked-changes", ".env", Outcome::Removed),
        ("any-local-files", "notes.txt", Outcome::Kept),
        ("uncommitted-changes", "notes.txt", Outcome::Kept),
        ("tracked-changes", "notes.txt", Outcome::Removed),
        ("any-local-files", "tracked.txt", Outcome::Kept),
        ("uncommitted-changes", "tracked.txt", Outcome::Kept),
        ("tracked-changes", "tracked.txt", Outcome::Kept),
    ];
    for (policy, file, outcome) in cases {
        let case = (policy, file);
        let fixture = fixture().await;
        let worktree = fixture.worktree.as_str();
        fixture.set_policy(json!({ "worktreeKeepWhen": policy }));
        assert_eq!((case, fixture.service.latest_report()), (case, None));
        fs::write(format!("{worktree}/{file}"), "local data\n").unwrap();
        let bytes: u64 = (fs::read_dir(worktree).unwrap())
            .map(|entry| allocated_bytes(&entry.unwrap().path()))
            .sum();
        let report = fixture.run().await;
        fixture.service.drain().await;
        assert_eq!(report.trigger, super::Trigger::Manual);
        let entries: Vec<_> = (report.entries.iter())
            .filter(|entry| entry.kind == Kind::Worktree)
            .map(|entry| {
                (
                    entry.outcome,
                    entry.path.as_deref(),
                    entry.thread_id.as_deref(),
                    entry.thread_title.as_deref(),
                    entry.bytes,
                    entry.files,
                )
            })
            .collect();
        let removed = outcome == Outcome::Removed;
        assert_eq!(
            (case, entries),
            (
                case,
                vec![(
                    outcome,
                    Some(worktree),
                    Some("thread-1"),
                    Some("Thread"),
                    removed.then_some(bytes),
                    None,
                )]
            )
        );
        assert_eq!(
            (case, report.bytes_freed),
            (case, if removed { bytes } else { 0 })
        );
        assert_eq!((case, fixture.exists(worktree)), (case, !removed));
        assert_eq!(fixture.service.latest_report(), Some(report.clone()));
        if !removed {
            let expected = if file == ".env" {
                "ignored files (.env)"
            } else {
                "uncommitted changes (1 file)"
            };
            let reason = &report.entries[0].reason;
            assert!(reason.contains(expected), "{case:?}: {reason}");
        }
    }
}

#[tokio::test]
async fn cleans_archived_local_only_worktrees() {
    let cases = [
        (
            "unchanged",
            Outcome::Removed,
            "No commits beyond the project branch",
        ),
        (
            "unmerged",
            Outcome::Kept,
            "Has commits beyond the project branch",
        ),
        ("detached", Outcome::Kept, "Project branch is unavailable"),
        (
            "merged-only",
            Outcome::Kept,
            "No remote is configured for merged-worktree cleanup",
        ),
    ];
    for (state, outcome, reason) in cases {
        let fixture = fixture_with(json!({
            "worktreeUnchanged": state != "merged-only",
            "worktreeOnMerge": true,
        }))
        .await;
        let repo = fixture.repo.as_str();
        let worktree = fixture.worktree.as_str();
        git(repo, &["branch", "-m", "main", "trunk"]).await;
        fixture.set_threads(vec![shell(json!({
            "branch": "feature",
            "worktreePath": worktree,
            "archivedAt": at(-DAY_MS),
        }))]);
        if state == "unmerged" {
            fs::write(format!("{worktree}/tracked.txt"), "unmerged work\n").unwrap();
            git(worktree, &["commit", "-am", "unmerged work"]).await;
        }
        if state == "detached" {
            git(repo, &["checkout", "--detach"]).await;
        }

        let report = fixture.run().await;
        let (_, actual, actual_reason) = first(&report);
        assert_eq!((state, actual, actual_reason), (state, outcome, reason));
        let kept = outcome == Outcome::Kept;
        assert_eq!((state, fixture.exists(worktree)), (state, kept));
        // A full status walks the whole checkout; only a removable worktree pays for it.
        if kept {
            let statuses =
                (fixture.fake.counts.status_commands).load(std::sync::atomic::Ordering::SeqCst);
            assert_eq!((state, statuses), (state, 0));
        }
        assert!(!show_ref_output(&fixture).await.is_empty());
    }
}

#[tokio::test]
async fn keeps_a_team_members_unchanged_worktree_for_a_day_then_removes_it_unsettled() {
    // Like the defaults most people keep: no unchanged rule, so only the team rule applies.
    let fixture = fixture_with(json!({ "worktreeOnMerge": true })).await;
    let worktree = fixture.worktree.as_str();
    let member = shell(json!({
        "branch": "feature",
        "worktreePath": worktree,
        "status": "completed",
        "tags": [super::TEAM_SESSION_THREAD_TAG],
    }));
    fixture.set_threads(vec![member.clone()]);
    fs::write(format!("{worktree}/tracked.txt"), "member work\n").unwrap();
    git(worktree, &["commit", "-am", "member work"]).await;

    let with_work = fixture.run().await;
    let (_, outcome, reason) = first(&with_work);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Has commits beyond the project branch")
    );
    assert_eq!(read(format!("{worktree}/tracked.txt")), "member work\n");

    git(worktree, &["reset", "--hard", "HEAD~1"]).await;
    // A user's own thread in the same checkout still waits to settle.
    fixture.set_threads(vec![with(member.clone(), json!({ "tags": [] }))]);
    assert_eq!(fixture.run().await.entries[0].outcome, Outcome::Kept);
    assert_eq!(fixture.exists(worktree), true);

    // Between hand-offs the member keeps it for its next task, even with its work merged.
    let recent = json!({ "latestRunCompletedAt": at(-60 * 60 * 1_000) });
    fixture.set_threads(vec![with(member.clone(), recent)]);
    let between_tasks = fixture.run().await;
    let (_, outcome, reason) = first(&between_tasks);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Team member may take its next task here")
    );
    assert_eq!(fixture.exists(worktree), true);

    fixture.set_threads(vec![member]);
    let idle = fixture.run().await;
    let (_, outcome, reason) = first(&idle);
    assert_eq!(
        (outcome, reason),
        (Outcome::Removed, "No commits beyond the project branch")
    );
    assert_eq!(fixture.exists(worktree), false);
    assert!(!show_ref_output(&fixture).await.is_empty());
}

#[tokio::test]
async fn keeps_an_unsettled_new_threads_unchanged_worktree_after_its_first_turn() {
    let fixture = fixture_with(json!({
        "worktreeSettledAfterDays": 11,
        "worktreeOnMerge": true,
        "worktreeUnchanged": true,
    }))
    .await;
    let minutes_ago = |minutes: i64| at(-minutes * 60 * 1_000);
    let thread = shell(json!({
        "branch": "feature",
        "worktreePath": fixture.worktree,
        "status": "completed",
        "createdAt": minutes_ago(40),
        "latestUserMessageAt": minutes_ago(40),
        "latestRunRequestedAt": minutes_ago(40),
        "latestRunStartedAt": minutes_ago(40),
        "latestRunCompletedAt": minutes_ago(20),
        "updatedAt": minutes_ago(20),
    }));
    fixture.set_threads(vec![thread.clone()]);

    let report = fixture.run().await;
    assert_eq!(report.entries[0].outcome, Outcome::Kept);
    assert_eq!(fixture.exists(&fixture.worktree), true);

    let settle = json!({ "settledAt": minutes_ago(10), "updatedAt": minutes_ago(10) });
    fixture.set_threads(vec![with(thread, settle)]);
    let settled = fixture.run().await;
    let (_, outcome, reason) = first(&settled);
    assert_eq!(
        (outcome, reason),
        (Outcome::Removed, "No commits beyond the project branch")
    );
}

/// An archived thread's worktree under the unchanged rule, with `origin` defaulting to `trunk`.
async fn archived_with_trunk_remote() -> Fixture {
    let fixture = fixture_with(json!({ "worktreeUnchanged": true })).await;
    fixture.set_threads(vec![shell(json!({
        "branch": "feature",
        "worktreePath": fixture.worktree,
        "archivedAt": at(-DAY_MS),
    }))]);
    add_remote(&fixture, "trunk").await;
    fixture
}

#[tokio::test]
async fn removes_a_settled_worktree_whose_commits_landed_by_cherry_pick() {
    let fixture = fixture_with(json!({
        "worktreeOnMerge": true,
        "worktreeUnchanged": true,
        "worktreeAfterDays": null,
    }))
    .await;
    let repo = fixture.repo.as_str();
    let worktree = fixture.worktree.as_str();
    add_remote(&fixture, "main").await;
    git(repo, &["push", "origin", "main"]).await;
    fs::write(format!("{repo}/other.txt"), "someone else's work\n").unwrap();
    git(repo, &["add", "other.txt"]).await;
    git(repo, &["commit", "-m", "other work"]).await;
    git(repo, &["push", "origin", "main"]).await;
    fs::write(format!("{worktree}/tracked.txt"), "landed work\n").unwrap();
    git(worktree, &["commit", "-am", "landed work"]).await;
    git(repo, &["cherry-pick", "feature"]).await;
    git(repo, &["push", "origin", "main"]).await;
    fixture.set_threads(vec![shell(json!({
        "branch": "feature",
        "worktreePath": worktree,
        "status": "completed",
        "settledAt": at(-DAY_MS),
    }))]);

    let report = fixture.run().await;

    assert_eq!(first(&report).1, Outcome::Removed);
    assert!(!fixture.exists(worktree));
}

#[tokio::test]
async fn keeps_a_worktree_with_a_commit_missing_from_the_default_branch() {
    let fixture = fixture_with(json!({
        "worktreeOnMerge": true,
        "worktreeUnchanged": true,
        "worktreeAfterDays": null,
    }))
    .await;
    let repo = fixture.repo.as_str();
    let worktree = fixture.worktree.as_str();
    add_remote(&fixture, "main").await;
    git(repo, &["push", "origin", "main"]).await;
    fs::write(format!("{worktree}/tracked.txt"), "landed work\n").unwrap();
    git(worktree, &["commit", "-am", "landed work"]).await;
    let landed = git(worktree, &["rev-parse", "HEAD"]).await;
    fs::write(format!("{worktree}/missing.txt"), "missing work\n").unwrap();
    git(worktree, &["add", "missing.txt"]).await;
    git(worktree, &["commit", "-m", "missing work"]).await;
    git(repo, &["cherry-pick", landed.trim()]).await;
    git(repo, &["push", "origin", "main"]).await;
    fixture.set_threads(vec![shell(json!({
        "branch": "feature",
        "worktreePath": worktree,
        "status": "completed",
        "settledAt": at(-DAY_MS),
    }))]);

    let report = fixture.run().await;

    assert_eq!(first(&report).1, Outcome::Kept);
    assert!(fixture.exists(worktree));
}

#[tokio::test]
async fn discovers_trunk_without_a_remote_head_or_tracking_ref() {
    let fixture = archived_with_trunk_remote().await;
    let repo = fixture.repo.as_str();
    git(repo, &["push", "origin", "main:trunk"]).await;
    git(repo, &["update-ref", "-d", "refs/remotes/origin/trunk"]).await;
    assert_eq!(
        git(repo, &["for-each-ref", "refs/remotes/origin"]).await,
        ""
    );

    let report = fixture.run().await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Removed, "No commits beyond the default branch")
    );
    assert_eq!(fixture.exists(&fixture.worktree), false);
}

#[tokio::test]
async fn keeps_commits_present_on_nondefault_main_but_absent_from_advertised_trunk() {
    let fixture = archived_with_trunk_remote().await;
    let repo = fixture.repo.as_str();
    let worktree = fixture.worktree.as_str();
    git(repo, &["push", "origin", "main:trunk"]).await;
    fs::write(format!("{worktree}/tracked.txt"), "unmerged work\n").unwrap();
    git(worktree, &["commit", "-am", "unmerged work"]).await;
    git(repo, &["push", "origin", "feature:main"]).await;
    let mut head = GitRun::new(
        "cleanup-test",
        repo,
        vec!["symbolic-ref".into(), "refs/remotes/origin/HEAD".into()],
    );
    head.allow_non_zero_exit = true;
    let head = execute_git("git", &head).await.expect("git did not run");
    assert_ne!(head.exit_code, Some(0));

    let report = fixture.run().await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Has commits beyond the default branch")
    );
    assert_eq!(read(format!("{worktree}/tracked.txt")), "unmerged work\n");
}

#[tokio::test]
async fn keeps_the_worktree_when_the_remote_default_is_unavailable_even_if_main_exists() {
    let fixture = archived_with_trunk_remote().await;
    // The remote HEAD names an unborn trunk; main exists but is not its default.
    git(&fixture.repo, &["push", "origin", "main"]).await;

    let report = fixture.run().await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Default branch is unavailable")
    );
    assert_eq!(fixture.exists(&fixture.worktree), true);
}

#[tokio::test]
async fn fetches_a_failing_default_branch_once_per_sweep_and_names_the_broken_local_ref() {
    let fixture = fixture_with(json!({ "worktreeUnchanged": true })).await;
    let repo = fixture.repo.as_str();
    let worktree = fixture.worktree.as_str();
    let second = format!("{worktree}-2");
    git(repo, &["worktree", "add", "-b", "feature-2", &second]).await;
    let archived = at(-DAY_MS);
    fixture.set_threads(vec![
        shell(json!({ "branch": "feature", "worktreePath": worktree, "archivedAt": archived })),
        shell(json!({
            "id": "thread-2",
            "branch": "feature-2",
            "worktreePath": second,
            "archivedAt": archived,
        })),
    ]);
    let remote = add_remote(&fixture, "main").await;
    git(repo, &["push", "origin", "main"]).await;
    git(repo, &["remote", "set-head", "origin", "main"]).await;
    git(repo, &["commit", "--allow-empty", "-m", "remote only"]).await;
    git(repo, &["push", "origin", "main"]).await;
    git(repo, &["reset", "--hard", "HEAD~1"]).await;
    git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]).await;
    let tracking_ref = read(format!("{repo}/.git/refs/remotes/origin/main"));
    fs::write(
        format!("{repo}/.git/refs/remotes/origin/main 2"),
        tracking_ref,
    )
    .unwrap();
    // Git hands `uploadpack` to a shell, which eats the backslashes of a Windows path.
    let slashed = remote.replace('\\', "/");
    let fetch_log = format!("{slashed}/fetches.log");
    let upload_pack = format!("{slashed}/upload-pack.sh");
    fs::write(
        &upload_pack,
        format!("#!/bin/sh\necho fetch >> '{fetch_log}'\nexec git-upload-pack \"$@\"\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&upload_pack, fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(repo, &["config", "remote.origin.uploadpack", &upload_pack]).await;

    let report = fixture.run().await;
    assert_eq!(read(fetch_log).trim().split('\n').count(), 1);
    assert_eq!(report.entries.len(), 2);
    for entry in &report.entries {
        assert_ne!(entry.outcome, Outcome::Removed);
        assert!(
            entry.reason.contains("broken local ref"),
            "{}",
            entry.reason
        );
    }
    assert_eq!(fixture.exists(worktree), true);
    assert_eq!(fixture.exists(&second), true);
}

#[tokio::test]
async fn preserves_tracked_edits_written_after_the_final_status_check() {
    let fixture = fixture().await;
    let worktree = fixture.worktree.as_str();
    fixture.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    (fixture.fake.edit_before_removal).store(true, std::sync::atomic::Ordering::SeqCst);
    fs::write(format!("{worktree}/notes.txt"), "untracked\n").unwrap();
    let report = fixture.run().await;
    let entry = &report.entries[0];
    assert_eq!(
        (entry.outcome, entry.bytes, entry.files),
        (Outcome::Failed, None, None)
    );
    assert_eq!(report.bytes_freed, 0);
    assert!(
        entry
            .reason
            .contains("contains modified or untracked files"),
        "{}",
        entry.reason
    );
    assert_eq!(read(format!("{worktree}/tracked.txt")), "late edit\n");
    assert_eq!(fixture.exists(&format!("{worktree}/notes.txt")), false);
}

#[tokio::test]
async fn serializes_concurrent_requests_and_returns_each_runs_report() {
    let fixture = fixture().await;
    let (first_report, second_report) = tokio::join!(fixture.run(), fixture.run());
    fixture.service.drain().await;
    let outcomes: Vec<Outcome> = (first_report.entries.iter())
        .chain(&second_report.entries)
        .filter(|entry| entry.kind == Kind::Worktree)
        .map(|entry| entry.outcome)
        .collect();
    assert_eq!(outcomes, vec![Outcome::Removed]);
    assert_eq!(fixture.service.latest_report(), Some(second_report));
}

// settled worktree rechecks

#[tokio::test]
async fn rechecks_keep_a_usage_limited_checkout_when_recovery_is_enabled_during_measurement() {
    for preference in ["autoResumeLimitedThreads", "snoozeLimitedThreads"] {
        let fixture = fixture().await;
        fixture.set_setting("autoResumeLimitedThreads", json!(false));
        fixture.set_setting("snoozeLimitedThreads", json!(false));
        fixture.set_threads(vec![shell(json!({
            "branch": "feature",
            "worktreePath": fixture.worktree,
            "status": "failed",
            "latestRunId": "limited-run",
            "lastErrorClass": "usage_limit",
            "usageLimitResetAt": at(DAY_MS),
        }))]);
        let report = run_paused(&fixture, || fixture.set_setting(preference, json!(true))).await;
        let (_, outcome, reason) = first(&report);
        assert_eq!(
            (preference, outcome, reason),
            (preference, Outcome::Kept, "Settings changed since check")
        );
        assert_eq!(
            (preference, fixture.exists(&fixture.worktree)),
            (preference, true)
        );
    }
}

/// A fixture whose one thread just settled, under the settled rule with no delay.
async fn just_settled() -> (Fixture, Value) {
    let fixture = fixture_with(json!({})).await;
    fixture.set_policy(json!({ "worktreeSettledAfterDays": 0 }));
    let thread = shell(json!({
        "branch": "feature",
        "worktreePath": fixture.worktree,
        "settledAt": at(0),
    }));
    fixture.set_threads(vec![thread.clone()]);
    (fixture, thread)
}

fn task_folder(worktree: &str, repo: &str) -> TaskFolder {
    TaskFolder {
        root: worktree.to_owned(),
        project_id: "project-1".into(),
        project_root: repo.to_owned(),
        anchor: repo.to_owned(),
        project_path: worktree.to_owned(),
        project_is_worktree: true,
        repositories: Vec::new(),
    }
}

/// `find` can turn on auto-resume; `remove` counts its calls.
struct ChangingFolders {
    folder: TaskFolder,
    change_on_find: std::sync::Weak<Fake>,
    removals: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeTaskFolders for ChangingFolders {
    fn find<'a>(&'a self, _target: &'a str) -> BoxFuture<'a, Option<TaskFolder>> {
        Box::pin(async {
            if let Some(fake) = self.change_on_find.upgrade() {
                locked(&fake.state)
                    .settings
                    .insert("autoResumeLimitedThreads".into(), json!(true));
            }
            Some(self.folder.clone())
        })
    }
    fn remove<'a>(
        &'a self,
        _root: &'a str,
        _input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        self.removals
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(TaskFolderRemoval::default()) })
    }
}

/// `remove` asks `inspect` about the one checkout and keeps it when told to.
struct InspectingFolders(TaskFolder);

impl FakeTaskFolders for InspectingFolders {
    fn find<'a>(&'a self, _target: &'a str) -> BoxFuture<'a, Option<TaskFolder>> {
        Box::pin(async { Some(self.0.clone()) })
    }
    fn remove<'a>(
        &'a self,
        _root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        Box::pin(async move {
            let inspect = input.inspect.expect("no inspection");
            let verdict = inspect(TaskFolderCheckout {
                worktree_path: self.0.root.clone(),
                repository_path: self.0.anchor.clone(),
            })
            .await;
            let kept = verdict.keep.map(|reason| Kept {
                path: self.0.root.clone(),
                reason,
            });
            Ok(TaskFolderRemoval {
                removed: Vec::new(),
                kept: kept.into_iter().collect(),
            })
        })
    }
}

#[tokio::test]
async fn rechecks_keep_a_task_folder_when_settings_change_after_its_checks_began() {
    let (fixture, _) = just_settled().await;
    fixture.set_setting("autoResumeLimitedThreads", json!(false));
    let removals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let folders = ChangingFolders {
        folder: task_folder(&fixture.worktree, &fixture.repo),
        change_on_find: Arc::downgrade(&fixture.fake),
        removals: Arc::clone(&removals),
    };
    assert!(fixture.fake.task_folders.set(Arc::new(folders)).is_ok());
    let report = fixture.run().await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Settings changed since check")
    );
    assert_eq!(removals.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn rechecks_keep_a_task_folders_checkout_when_settings_change_while_it_is_measured() {
    let (fixture, _) = just_settled().await;
    fixture.set_setting("autoResumeLimitedThreads", json!(false));
    let folder = task_folder(&fixture.worktree, &fixture.repo);
    assert!(
        fixture
            .fake
            .task_folders
            .set(Arc::new(InspectingFolders(folder)))
            .is_ok()
    );
    let report = run_paused(&fixture, || {
        fixture.set_setting("autoResumeLimitedThreads", json!(true));
    })
    .await;
    let (_, outcome, reason) = first(&report);
    assert_eq!(
        (outcome, reason),
        (Outcome::Kept, "Settings changed since check")
    );
}

#[tokio::test]
async fn rechecks_keep_a_checkout_changed_during_measurement() {
    for change in [
        json!({ "settledAt": null }),
        json!({ "settledAt": at(DAY_MS) }),
    ] {
        let (fixture, thread) = just_settled().await;
        let changed = with(thread, change.clone());
        let report = run_paused(&fixture, || fixture.set_threads(vec![changed])).await;
        assert_eq!(
            (&change, report.entries[0].reason.as_str()),
            (&change, SHARED_CHANGED)
        );
        assert_eq!(
            (&change, fixture.exists(&fixture.worktree)),
            (&change, true)
        );
    }
}

#[tokio::test]
async fn keeps_saved_usage_data_when_removing_a_settled_checkout() {
    let (fixture, _) = just_settled().await;
    fs::create_dir_all(&fixture.config.state_dir).unwrap();
    let cache_path = format!("{}/{SCAN_CACHE_FILE_NAME}", fixture.config.state_dir);
    let saved_usage = json!({ "tokens": 12345, "cost": 1.25 }).to_string();
    fs::write(&cache_path, &saved_usage).unwrap();
    assert_eq!(fixture.run().await.counts.removed, 1);
    assert_eq!(read(cache_path), saved_usage);
}
