#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::super::test_repository::TestRepository;
use super::*;

const CHECKPOINT_REF: &str = "refs/t3/test/clean/head";

fn head(repository: &TestRepository) -> String {
    repository.git(&["rev-parse", "HEAD"]).trim().to_owned()
}

fn message(repository: &TestRepository) -> String {
    let format = ["log", "-1", "--format=%B", CHECKPOINT_REF];
    repository.git(&format).trim_end().to_owned()
}

/// A repository with one commit, which was made at `at` (seconds).
fn committed_at(at: i64) -> TestRepository {
    let repository = TestRepository::new();
    repository.write("pinned.txt", "committed\n");
    repository.commit_all("pinned");
    let entry = repository.read(".git/logs/HEAD").unwrap();
    let (before, reason) = entry.split_once('\t').unwrap();
    let who = before.split_once('>').unwrap().0;
    repository.write(".git/logs/HEAD", format!("{who}> {at} +0000\t{reason}"));
    repository
}

fn input(repository: &TestRepository, seen_at: Option<i64>) -> CaptureHeadInput {
    CaptureHeadInput {
        cwd: repository.cwd(),
        checkpoint_ref: CHECKPOINT_REF.to_owned(),
        head: head(repository),
        seen_at,
    }
}

#[test]
fn clean_head_status_does_not_count_upstream_commits() {
    assert!(CLEAN_HEAD_STATUS_ARGS.contains(&"--no-ahead-behind"));
}

#[tokio::test]
async fn a_branch_ahead_of_its_upstream_is_still_clean() {
    let repository = TestRepository::new();
    repository.write("a.txt", "first\n");
    repository.commit_all("first");
    repository.git(&["branch", "upstream-base"]);
    let branch = repository
        .git(&["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_owned();
    repository.write("b.txt", "ahead\n");
    repository.commit_all("ahead");
    repository.git(&["config", &format!("branch.{branch}.remote"), "."]);
    repository.git(&[
        "config",
        &format!("branch.{branch}.merge"),
        "refs/heads/upstream-base",
    ]);
    let checkpoints = GitCheckpoints::new("git");
    assert_eq!(
        checkpoints.resolve_clean_head(&repository.cwd()).await,
        Ok(Some(head(&repository)))
    );
}

#[tokio::test]
async fn reads_a_folder_as_clean_only_when_nothing_in_it_differs_from_head() {
    let repository = committed_at(1_000);
    let checkpoints = GitCheckpoints::new("git");
    let cwd = repository.cwd();
    let clean = Ok(Some(head(&repository)));

    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, clean);
    let input = input(&repository, Some(1));
    checkpoints.capture_head_checkpoint(&input).await.unwrap();
    assert_eq!(
        repository.git(&["ls-tree", "-r", CHECKPOINT_REF]),
        repository.git(&["ls-tree", "-r", "HEAD"]),
    );
    // HEAD is the parent and the date is when the folder was seen, as authored paths expect.
    assert_eq!(
        repository.git(&["log", "-1", "--format=%P %ct", CHECKPOINT_REF]),
        format!("{} 1\n", input.head),
    );
    assert_eq!(
        repository.git(&["log", "-1", "--format=%an <%ae>, %cn <%ce>", CHECKPOINT_REF]),
        "Ortres <t3code@users.noreply.github.com>, Ortres <t3code@users.noreply.github.com>\n",
    );

    repository.write("untracked.txt", "new\n");
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, Ok(None));
    repository.git(&["clean", "-fdq"]);
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, clean);
    // Status does not report an edit behind this flag; a capture would still record it.
    repository.git(&["update-index", "--assume-unchanged", "pinned.txt"]);
    repository.write("pinned.txt", "edited behind the flag\n");
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, Ok(None));
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, Ok(None));
    repository.write("pinned.txt", "committed\n");
    repository.git(&["update-index", "--no-assume-unchanged", "pinned.txt"]);
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, clean);
    repository.git(&["update-index", "--skip-worktree", "pinned.txt"]);
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, Ok(None));
}

#[tokio::test]
async fn a_folder_without_a_commit_or_with_many_changes_is_not_clean() {
    let repository = TestRepository::new();
    let checkpoints = GitCheckpoints::new("git");
    let cwd = repository.cwd();
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, Ok(None));
    repository.write("committed.txt", "committed\n");
    repository.commit_all("initial");
    for index in 0..100 {
        repository.write(&format!("{index:0>60}"), "new\n");
    }
    assert_eq!(checkpoints.resolve_clean_head(&cwd).await, Ok(None));
}

#[tokio::test]
async fn an_unflagged_index_is_not_scanned_again_until_it_changes() {
    let repository = committed_at(1_000);
    let checkpoints = GitCheckpoints::new("git");
    let cwd = repository.cwd();
    let index = repository.path().join(".git").join("index");
    let stat = || {
        let index = std::fs::metadata(&index).unwrap();
        (index.modified().unwrap(), index.len())
    };
    assert!(!checkpoints.unflagged_indexes.knows(&cwd, stat()));
    let flagged = checkpoints.has_flagged_index_entries(&cwd).await;
    assert_eq!(flagged, Ok(false));
    assert!(checkpoints.unflagged_indexes.knows(&cwd, stat()));
    let unflagged = stat();
    repository.git(&["update-index", "--assume-unchanged", "pinned.txt"]);
    let flagged = checkpoints.has_flagged_index_entries(&cwd).await;
    assert_eq!(flagged, Ok(true));
    assert!(!checkpoints.unflagged_indexes.knows(&cwd, unflagged));
}

#[tokio::test]
async fn a_head_checkpoint_marks_where_head_stood_when_the_folder_was_seen() {
    let repository = committed_at(1_000);
    let checkpoints = GitCheckpoints::new("git");
    let plain = format!("t3 checkpoint ref={CHECKPOINT_REF}");
    let marked = format!("{plain}\n\nT3-Head-Moved-At: 1000 1");
    for (seen_at, expected) in [(None, &marked), (Some(1_000), &marked), (Some(999), &plain)] {
        let input = input(&repository, seen_at);
        checkpoints.capture_head_checkpoint(&input).await.unwrap();
        assert_eq!(&message(&repository), expected, "{seen_at:?}");
    }
    // HEAD has moved on since.
    let seen = input(&repository, None);
    repository.write("later.txt", "later\n");
    repository.commit_all("later");
    checkpoints.capture_head_checkpoint(&seen).await.unwrap();
    assert_eq!(message(&repository), plain);
}

#[test]
fn only_the_first_byte_of_a_record_is_a_flag() {
    let scan = |output: &[u8], chunk: usize| {
        let mut scan = FlagScan {
            flagged: false,
            record_start: true,
        };
        output.chunks(chunk).for_each(|chunk| scan.push(chunk));
        scan.flagged
    };
    for chunk in [1, 3, 4096] {
        assert!(!scan(b"H Some/file\0M other\0", chunk));
        assert!(scan(b"H Some/file\0h other\0", chunk));
        assert!(scan(b"H Some/file\0S other\0", chunk));
        assert!(!scan(b"", chunk));
    }
}
