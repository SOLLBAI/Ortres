#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::SystemTime;

use pretty_assertions::assert_eq;

use super::super::CaptureInput;
use super::super::GitCheckpoints;
use super::super::test_repository::{TestRepository, error_of};
use super::*;

/// `makeCheckpointFixture`: `file.txt` is committed, staged and changed again.
fn fixture() -> TestRepository {
    let repository = TestRepository::new();
    repository.git(&["config", "core.autocrlf", "false"]);
    repository.write("file.txt", "initial\n");
    repository.commit_all("initial");
    repository.write("file.txt", "staged\n");
    repository.git(&["add", "."]);
    repository.write("file.txt", "unstaged\n");
    repository
}

fn checkpoints() -> GitCheckpoints {
    GitCheckpoints::new("git")
}

/// Removed with the test's capture.
struct ScratchIndex(String);

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}.lock", self.0));
    }
}

/// Calls `$then` with a capture of the folder `$cwd` that has a scratch index of its own.
macro_rules! with_capture {
    ($checkpoints:expr, $cwd:expr, |$capture:ident| $then:expr) => {{
        let input = CaptureInput {
            cwd: $cwd.to_str().unwrap().to_owned(),
            ..CaptureInput::default()
        };
        let repository = $checkpoints.capture_repository(&input.cwd).await.unwrap();
        let name = format!("t3-checkpoint-index-{}", uuid::Uuid::new_v4());
        let index = Path::new(&repository.git_common_dir).join(name);
        let index = ScratchIndex(index.to_str().unwrap().to_owned());
        let $capture = Capture {
            checkpoints: $checkpoints,
            input: &input,
            repository: &repository,
            exclusion_pathspecs: Vec::new(),
            index: index.0.clone(),
            env: vec![("GIT_INDEX_FILE".to_owned(), index.0.clone())],
        };
        $then
    }};
}

struct Captured {
    tree: String,
    /// How many untracked files `git add` did not read again.
    reused: usize,
}

/// A capture without its commit: its files as a tree. `published` is called before the capture
/// remembers its untracked files.
async fn capture_then(
    checkpoints: &GitCheckpoints,
    cwd: &Path,
    published: impl FnOnce(),
) -> Result<Captured, Value> {
    let started_at = (checkpoints.now_ms)();
    with_capture!(checkpoints, cwd, |capture| {
        let staged = capture.stage().await?;
        let write_tree = capture.on_scratch_index(&["write-tree"]);
        let tree = checkpoints.execute(write_tree).await?.text();
        let tree = tree.trim().to_owned();
        published();
        capture.remember_untracked(&staged, &tree, started_at).await;
        let reused = staged.untracked.map_or(0, |blobs| blobs.reused.len());
        Ok(Captured { tree, reused })
    })
}

async fn capture(cwd: &Path) -> Result<String, Value> {
    let captured = capture_then(&checkpoints(), cwd, || {}).await?;
    Ok(captured.tree)
}

/// The scratch index of a capture of `cwd` keeps the file stats of the user's index.
async fn reuses_user_index(cwd: &Path) -> bool {
    let checkpoints = checkpoints();
    with_capture!(&checkpoints, cwd, |capture| {
        let sparse_checkout = capture.sparse_checkout().await.unwrap();
        capture.reuse_user_index(sparse_checkout).await.is_some()
    })
}

fn show(repository: &TestRepository, tree: &str, path: &str) -> String {
    repository.git(&["show", &format!("{tree}:{path}")])
}

fn files(repository: &TestRepository, tree: &str) -> Vec<String> {
    let files = repository.git(&["ls-tree", "-r", "-z", "--name-only", tree]);
    files.split_terminator('\0').map(str::to_owned).collect()
}

fn user_index(repository: &TestRepository) -> Vec<u8> {
    std::fs::read(repository.path().join(".git/index")).unwrap()
}

/// A moment in 2023, `nanos` after the full second.
fn moment(nanos: u32) -> SystemTime {
    UNIX_EPOCH + Duration::new(1_700_000_000, nanos)
}

fn set_time(path: impl AsRef<Path>, time: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let times = std::fs::FileTimes::new();
    file.set_times(times.set_accessed(time).set_modified(time))
        .unwrap();
}

fn modified(path: impl AsRef<Path>) -> SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

/// A checkpoint skips hashing an untracked file only while a fresh hash would match.
async fn assert_untracked_reuse(
    reuses: bool,
    during: impl FnOnce(&TestRepository),
    change: impl FnOnce(&TestRepository),
) {
    // Only files left alone for a few seconds before a capture are remembered, and only by a
    // capture whose staging took real time.
    let now = AtomicI64::new((super::super::now_ms)() + 36_500 * 86_400_000);
    let mut checkpoints = checkpoints();
    checkpoints.now_ms = Box::new(move || now.fetch_add(1_000, Ordering::Relaxed));
    let repository = fixture();
    let cwd = repository.path();
    repository.write("nested/large.txt", "line\r\n".repeat(3 * 1024 * 1024));

    let first = capture_then(&checkpoints, cwd, || {}).await.unwrap();
    // A file is remembered by the first capture that read its conversion rules before hashing it.
    let second = capture_then(&checkpoints, cwd, || during(&repository))
        .await
        .unwrap();
    assert_eq!((first.reused, second.reused), (0, 0));
    change(&repository);
    let third = capture_then(&checkpoints, cwd, || {}).await.unwrap();
    // One that has never captured this workspace hashes every file, as a first capture does.
    let fresh = capture(cwd).await.unwrap();
    assert_eq!(third.reused, usize::from(reuses));
    assert_eq!(third.tree, fresh);
    repository.git(&["fsck", "--connectivity-only"]);
}

fn crlf_attributes(repository: &TestRepository) {
    repository.write(".gitattributes", "*.txt text eol=lf\n");
}

fn crlf_config(repository: &TestRepository) {
    repository.git(&["config", "core.autocrlf", "true"]);
}

#[tokio::test]
async fn reuses_an_untracked_blob_while_nothing_changed() {
    assert_untracked_reuse(true, |_| {}, |_| {}).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_whose_attributes_changed_while_it_was_being_captured() {
    assert_untracked_reuse(false, crlf_attributes, |_| {}).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_whose_config_changed_while_it_was_being_captured() {
    assert_untracked_reuse(false, crlf_config, |_| {}).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_whose_conversion_attributes_changed() {
    assert_untracked_reuse(false, |_| {}, crlf_attributes).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_with_a_clean_filter_named_like_an_unset_attribute() {
    let change = |repository: &TestRepository| {
        repository.write(".git/info/attributes", "*.txt filter=unspecified\n");
        repository.git(&["config", "filter.unspecified.clean", "tr a-z A-Z"]);
    };
    assert_untracked_reuse(false, |_| {}, change).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_whose_conversion_config_changed() {
    assert_untracked_reuse(false, |_| {}, crlf_config).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_that_was_rewritten_at_the_same_size() {
    let change = |repository: &TestRepository| {
        repository.write("nested/large.txt", "LINE\r\n".repeat(3 * 1024 * 1024));
    };
    assert_untracked_reuse(false, |_| {}, change).await;
}

/// As a program does that unpacks or copies a file with its time.
#[tokio::test]
async fn hashes_an_untracked_file_that_was_rewritten_at_the_same_size_and_time() {
    let change = |repository: &TestRepository| {
        let file = repository.path().join("nested/large.txt");
        let time = modified(&file);
        repository.write("nested/large.txt", "LINE\r\n".repeat(3 * 1024 * 1024));
        set_time(&file, time);
        assert_eq!(modified(&file), time);
    };
    assert_untracked_reuse(false, |_| {}, change).await;
}

#[tokio::test]
async fn does_not_reuse_an_untracked_blob_that_became_ignored() {
    let change = |repository: &TestRepository| repository.write(".gitignore", "nested/\n");
    assert_untracked_reuse(false, |_| {}, change).await;
}

#[tokio::test]
async fn does_not_reuse_an_untracked_blob_that_head_now_tracks() {
    let change = |repository: &TestRepository| {
        repository.git(&["add", "nested/large.txt"]);
        repository.git(&["commit", "-q", "-m", "track"]);
    };
    assert_untracked_reuse(false, |_| {}, change).await;
}

#[tokio::test]
async fn does_not_reuse_an_untracked_blob_whose_directory_became_a_repository() {
    let change = |repository: &TestRepository| {
        repository.git(&["init", "-q", "nested"]);
        let commit = ["commit", "-q", "--allow-empty", "-m", "nested"];
        repository.git(&[&["-C", "nested"], &commit[..]].concat());
    };
    assert_untracked_reuse(false, |_| {}, change).await;
}

#[tokio::test]
async fn hashes_an_untracked_file_whose_blob_was_pruned() {
    let change = |repository: &TestRepository| {
        repository.git(&["prune", "--expire=now"]);
    };
    assert_untracked_reuse(false, |_| {}, change).await;
}

#[tokio::test]
async fn skips_untracked_nested_repositories_without_a_commit() {
    let repository = fixture();
    let nested = "scratch/empty [repo]";
    repository.git(&["init", "-q", nested]);
    repository.git(&["init", "-q", "another empty"]);
    repository.write(&format!("{nested}/private.txt"), "nested\n");
    repository.git(&["init", "-q", "committed"]);
    let commit = ["commit", "-q", "--allow-empty", "-m", "initial"];
    repository.git(&[&["-C", "committed"], &commit[..]].concat());
    let nested_head = repository.git(&["-C", "committed", "rev-parse", "HEAD"]);
    repository.write("untracked.txt", "new\n");
    let original_index = user_index(&repository);

    let tree = capture(repository.path()).await.unwrap();

    assert_eq!(show(&repository, &tree, "file.txt"), "unstaged\n");
    assert_eq!(show(&repository, &tree, "untracked.txt"), "new\n");
    assert_eq!(repository.git(&["ls-tree", "-r", &tree, "--", nested]), "");
    let unborn = repository.git(&["ls-tree", &tree, "--", "another empty"]);
    assert_eq!(unborn, "");
    assert_eq!(
        repository.git(&["ls-tree", &tree, "--", "committed"]),
        format!("160000 commit {}\tcommitted\n", nested_head.trim()),
    );
    assert_eq!(user_index(&repository), original_index);
    let private = repository.read(&format!("{nested}/private.txt"));
    assert_eq!(private.as_deref(), Some("nested\n"));
}

// Windows has no mode that keeps the owner from reading a file.
#[cfg(unix)]
#[tokio::test]
async fn keeps_the_indexed_version_of_files_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt;

    // Root reads mode-000 files, so the permission failure only exists for other users.
    if rustix::process::getuid().is_root() {
        return;
    }
    let repository = fixture();
    repository.write("locked.txt", "committed\n");
    repository.git(&["add", "locked.txt"]);
    repository.git(&["commit", "-q", "-m", "locked"]);
    repository.write("locked.txt", "changed\n");
    repository.write("secret.txt", "untracked\n");
    repository.write("untracked.txt", "new\n");
    for name in ["locked.txt", "secret.txt"] {
        let closed = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(repository.path().join(name), closed).unwrap();
    }

    let tree = capture(repository.path()).await.unwrap();

    assert_eq!(show(&repository, &tree, "file.txt"), "unstaged\n");
    assert_eq!(show(&repository, &tree, "untracked.txt"), "new\n");
    assert_eq!(show(&repository, &tree, "locked.txt"), "committed\n");
    let secret = repository.git(&["ls-tree", &tree, "--", "secret.txt"]);
    assert_eq!(secret, "");
}

#[tokio::test]
async fn keeps_the_shared_index_a_split_index_still_uses() {
    let repository = fixture();
    repository.git(&["config", "core.splitIndex", "true"]);
    repository.git(&["config", "splitIndex.sharedIndexExpire", "now"]);
    repository.git(&["update-index", "--split-index"]);
    repository.write("untracked.txt", "new\n");

    let tree = capture(repository.path()).await.unwrap();

    assert_eq!(show(&repository, &tree, "untracked.txt"), "new\n");
    assert_eq!(repository.git(&["ls-files", "--cached"]), "file.txt\n");
    let staged = repository.git(&["diff", "--cached", "--name-only"]);
    assert_eq!(staged, "file.txt\n");
}

#[tokio::test]
async fn still_fails_when_a_clean_filter_rejects_a_file() {
    let repository = fixture();
    repository.write(".gitattributes", "file.txt filter=reject\n");
    repository.git(&["config", "filter.reject.clean", "false"]);
    repository.git(&["config", "filter.reject.required", "true"]);
    let original_index = user_index(&repository);

    let error = error_of(capture(repository.path()).await);

    assert_eq!(error["_tag"], "VcsProcessExitError");
    assert_eq!(user_index(&repository), original_index);
}

#[tokio::test]
async fn keeps_lf_files_that_core_safecrlf_would_refuse_to_commit() {
    let repository = fixture();
    repository.write(".gitattributes", "*.txt text eol=crlf\n");
    repository.git(&["config", "core.safecrlf", "true"]);
    repository.write("untracked.txt", "new\n");
    let original_index = user_index(&repository);

    let tree = capture(repository.path()).await.unwrap();

    assert_eq!(show(&repository, &tree, "file.txt"), "unstaged\n");
    assert_eq!(show(&repository, &tree, "untracked.txt"), "new\n");
    assert_eq!(user_index(&repository), original_index);
}

#[test]
fn refuses_a_truncated_or_very_long_nested_repository_listing() {
    let output = |entries: usize, stdout_truncated: bool| Output {
        exit_code: 0,
        stdout: ["file.txt\0".to_owned(), "a repo/\0".repeat(entries)]
            .concat()
            .into_bytes(),
        stderr: String::new(),
        stdout_truncated,
        stderr_truncated: false,
    };
    let candidates = |output| nested_repository_candidates(&output).map(|found| found.len());
    assert_eq!(candidates(output(1, true)), None);
    assert_eq!(candidates(output(1, false)), Some(1));
    assert_eq!(candidates(output(64, false)), Some(64));
    assert_eq!(candidates(output(65, false)), None);
}

#[tokio::test]
async fn skips_an_ignored_project_while_keeping_its_allowed_sibling() {
    let repository = fixture();
    let ignore = "*\n!.gitignore\n!file.txt\n!keep/\n!keep/**\n";
    repository.write(".gitignore", ignore);
    repository.write("ignored/secret.txt", "private\n");
    repository.write("keep/new.txt", "new\n");
    let original_index = user_index(&repository);

    let ignored = capture(&repository.path().join("ignored")).await;
    let kept = capture(&repository.path().join("keep")).await.unwrap();

    assert_eq!(show(&repository, &kept, "keep/new.txt"), "new\n");
    let others = repository.git(&["ls-tree", "-r", &kept, "--", "ignored"]);
    assert_eq!(others, "");
    assert_eq!(user_index(&repository), original_index);
    assert_eq!(
        ignored,
        Err(json!({
            "_tag": "VcsUnsupportedOperationError",
            "operation": "GitVcsDriver.checkpoints.captureCheckpoint",
            "kind": "git",
            "detail": "The workspace directory is ignored by its Git repository.",
        })),
    );
}

#[tokio::test]
async fn keeps_new_files_when_the_root_gitignore_has_a_blank_crlf_line() {
    for (folder, notes) in [("", "notes.md"), ("sub", "sub/notes.md")] {
        let repository = fixture();
        repository.write(".gitignore", "a.txt\r\n\r\nb.txt\r\n");
        repository.write(notes, "notes\n");
        let tree = capture(&repository.path().join(folder)).await.unwrap();
        assert!(files(&repository, &tree).contains(&notes.to_owned()));
    }
}

#[tokio::test]
async fn keeps_tracked_edits_but_excludes_new_files_in_a_project_ignored_later() {
    let cases: [(&[&str], &[&str]); 3] = [
        (&["committed.txt"], &[]),
        (&[], &["staged.txt"]),
        (&["committed.txt"], &["staged.txt", "tab\tbed é.txt"]),
    ];
    // Windows allows no tab in a file name.
    let allowed = |name: &&&str| cfg!(unix) || !name.contains('\t');
    for (committed, staged) in cases {
        let repository = fixture();
        for name in committed {
            repository.write(&format!("sub/{name}"), "committed\n");
            repository.git(&["add", &format!("sub/{name}")]);
        }
        if !committed.is_empty() {
            repository.git(&["commit", "-q", "-m", "track project"]);
        }
        repository.write("outside.txt", "staged outside\n");
        repository.git(&["add", "outside.txt"]);
        let staged: Vec<&&str> = staged.iter().filter(allowed).collect();
        for name in &staged {
            repository.write(&format!("sub/{name}"), "staged\n");
            repository.git(&["add", &format!("sub/{name}")]);
        }
        let tracked: Vec<String> = (committed.iter().chain(staged))
            .map(|name| format!("sub/{name}"))
            .collect();
        repository.write(".gitignore", "sub/\n");
        for name in &tracked {
            repository.write(name, format!("{name} working\n"));
        }
        repository.write("sub/secret.txt", "private\n");
        let original_index = user_index(&repository);

        let tree = capture(&repository.path().join("sub")).await.unwrap();

        assert_eq!(user_index(&repository), original_index);
        let captured = files(&repository, &tree);
        // Staged outside of the project, so not its to capture.
        assert!(!captured.contains(&"outside.txt".to_owned()));
        let in_project = captured.iter().filter(|name| name.starts_with("sub/"));
        assert_eq!(
            in_project.collect::<Vec<_>>(),
            tracked.iter().collect::<Vec<_>>()
        );
        for name in &tracked {
            assert_eq!(show(&repository, &tree, name), format!("{name} working\n"));
        }
        // Without the recovery, which `add -A` would need here.
        let workspace = Workspace {
            ignored: true,
            ..PLAIN
        };
        let checkpoints = checkpoints();
        with_capture!(&checkpoints, repository.path().join("sub"), |capture| {
            capture.read_head_into_index(false).await.unwrap();
            capture
                .add_staged_files_of_ignored_workspace()
                .await
                .unwrap();
            assert_eq!(capture.add_files(workspace, None, &[]).await, Ok(()));
        });
    }
}

const PLAIN: Workspace = Workspace {
    sparse_checkout: false,
    ignored: false,
};

/// Staging fails once, because of the repository `empty`, and the second `git add` waits in its
/// clean filter for as long as `.git/hold` is there. The filter says so with `.git/entered`.
fn recovery_that_waits() -> TestRepository {
    let repository = fixture();
    repository.git(&["init", "-q", "empty"]);
    repository.write(".gitattributes", "file.txt filter=wait\n");
    repository.write(".git/hold", "");
    let clean = "echo run >> .git/runs; \
        if test $(wc -l < .git/runs) -ge 2; then \
        echo entered > .git/entered; while test -e .git/hold; do sleep 0.05; done; fi; cat";
    repository.git(&["config", "filter.wait.clean", clean]);
    repository
}

#[tokio::test]
async fn an_expired_recovery_answers_the_error_of_the_first_staging() {
    let repository = recovery_that_waits();
    let checkpoints = checkpoints();
    with_capture!(&checkpoints, repository.path(), |capture| {
        capture.read_head_into_index(false).await.unwrap();
        let first = error_of(capture.add_files(PLAIN, None, &[]).await);
        assert_eq!(first["_tag"], "VcsProcessExitError");
        assert_eq!(first["exitCode"], 128);
        // Over before the recovery starts, and over while Git waits for the filter.
        for recovery_timeout in [Duration::ZERO, Duration::from_millis(1_500)] {
            repository.write(".git/runs", "");
            let started = std::time::Instant::now();
            let error = error_of(capture.stage_files(PLAIN, recovery_timeout, &[]).await);
            assert_eq!(error, first);
            // The limit of a Git run, 30 s, would answer the same error.
            assert!(started.elapsed() < Duration::from_secs(20));
            // Git gives its lock up when it is asked to end. Windows can only kill it.
            let lock = format!("{}.lock", capture.index);
            assert!(cfg!(windows) || !Path::new(&lock).exists());
        }
    });
    std::fs::remove_file(repository.path().join(".git/hold")).unwrap();
}

// Windows has no named pipes in the file system, and a killed Git leaves its lock there.
#[cfg(unix)]
#[tokio::test]
async fn an_interrupted_recovery_ends_its_git() {
    let repository = recovery_that_waits();
    let entered = repository.path().join(".git/entered");
    let status = std::process::Command::new("mkfifo").arg(&entered).status();
    assert!(status.unwrap().success());
    let original_index = user_index(&repository);
    let checkpoints = checkpoints();
    with_capture!(&checkpoints, repository.path(), |capture| {
        let lock = format!("{}.lock", capture.index);
        {
            let mut stage = Box::pin(capture.stage());
            // The filter's `echo` waits for this reader, so this is over only once it runs.
            let entered = tokio::task::spawn_blocking(move || std::fs::read(entered));
            tokio::select! {
                _ = &mut stage => panic!("the filter waits"),
                entered = entered => assert_eq!(entered.unwrap().unwrap(), b"entered\n"),
            }
            assert!(Path::new(&lock).exists());
        }
        // Git gives its lock up as it ends, and it has ended when the drop returns.
        assert!(!Path::new(&lock).exists());
    });
    assert_eq!(user_index(&repository), original_index);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sparse {
    Plain,
    Flags,
    ManualSkip,
    /// `ManualSkip` with an entry for each file that the sparse checkout leaves out.
    FullIndex,
    Missing,
    NonConeMissing,
}

async fn assert_sparse_captures(nested: bool, state: Sparse) {
    let repository = fixture();
    for name in [
        "scope/in/edit",
        "scope/in/delete",
        "scope/out/deep/absent",
        "scope/out/present",
        "elsewhere/file",
    ] {
        repository.write(name, "original\n");
    }
    repository.commit_all("sparse fixture");
    let set = ["sparse-checkout", "set"];
    let index = match state {
        Sparse::FullIndex => "--no-sparse-index",
        _ => "--sparse-index",
    };
    let cone = ["--cone", index, "scope/in", "elsewhere"];
    repository.git(&[&set[..], &cone].concat());
    if state == Sparse::NonConeMissing {
        let patterns = ["--no-cone", "/scope/in/", "/elsewhere/"];
        repository.git(&[&set[..], &patterns].concat());
    }
    repository.write("scope/in/edit", "staged\n");
    repository.write("elsewhere/file", "staged outside\n");
    repository.git(&["add", "."]);
    match state {
        Sparse::Flags => {
            repository.git(&["update-index", "--assume-unchanged", "scope/in/delete"]);
        }
        Sparse::ManualSkip | Sparse::FullIndex => {
            repository.git(&["update-index", "--skip-worktree", "scope/in/delete"]);
        }
        _ => {}
    }
    repository.git(&["config", "sparse.expectFilesOutsideOfPatterns", "true"]);
    repository.write("scope/in/edit", "working\n");
    repository.write("scope/out/present", "modified skipped\n");
    repository.write("scope/out/new file", "new outside cone\n");
    repository.write("elsewhere/file", "working outside\n");
    std::fs::remove_file(repository.path().join("scope/in/delete")).unwrap();
    let index = repository.path().join(".git/index");
    let is_missing = matches!(state, Sparse::Missing | Sparse::NonConeMissing);
    if is_missing {
        std::fs::remove_file(&index).unwrap();
    }
    let original_index = std::fs::read(&index).ok();
    let cwd = match nested {
        true => repository.path().join("scope"),
        false => repository.path().to_owned(),
    };
    for turn in [1, 2] {
        if turn == 2 {
            repository.write("scope/in/edit", "second\n");
            std::fs::remove_file(repository.path().join("scope/out/new file")).unwrap();
            repository.write("scope/out/second", "second addition\n");
        }
        assert_eq!(reuses_user_index(&cwd).await, !is_missing);
        let captured = capture(&cwd).await;
        if state == Sparse::NonConeMissing {
            let error = error_of(captured);
            assert_eq!(
                error,
                json!({
                    "_tag": "VcsProcessExitError",
                    "operation": "GitVcsDriver.checkpoints.captureCheckpoint",
                    "command": "git read-tree",
                    "cwd": cwd.to_str().unwrap(),
                    "exitCode": 1,
                    "detail": "Cannot rebuild a checkpoint index for non-cone sparse checkout.",
                }),
            );
            assert!(!index.exists());
            return;
        }
        let tree = captured.unwrap();
        let (new_file, new_text, edit) = match turn {
            1 => ("scope/out/new file", "new outside cone\n", "working\n"),
            _ => ("scope/out/second", "second addition\n", "second\n"),
        };
        let elsewhere = match nested {
            true => "original\n",
            false => "working outside\n",
        };
        for (name, text) in [
            ("scope/out/deep/absent", "original\n"),
            ("scope/out/present", "modified skipped\n"),
            ("scope/in/edit", edit),
            ("elsewhere/file", elsewhere),
            (new_file, new_text),
        ] {
            assert_eq!(show(&repository, &tree, name), text, "{name}");
        }
        let files = files(&repository, &tree);
        assert!(!files.contains(&"scope/in/delete".to_owned()));
        let has_first_file = files.contains(&"scope/out/new file".to_owned());
        assert_eq!(has_first_file, turn == 1);
        assert_eq!(std::fs::read(&index).ok(), original_index);
        assert_eq!(repository.read("scope/out/deep/absent"), None);
        let elsewhere = repository.read("elsewhere/file");
        assert_eq!(elsewhere.as_deref(), Some("working outside\n"));
    }
}

#[tokio::test]
async fn sparse_checkpoint_preserves_two_captures() {
    assert_sparse_captures(false, Sparse::Plain).await;
    assert_sparse_captures(true, Sparse::Plain).await;
}

#[tokio::test]
async fn sparse_checkpoint_preserves_two_captures_with_flags() {
    assert_sparse_captures(false, Sparse::Flags).await;
    assert_sparse_captures(true, Sparse::Flags).await;
}

#[tokio::test]
async fn sparse_checkpoint_preserves_two_captures_with_a_manual_skip() {
    assert_sparse_captures(false, Sparse::ManualSkip).await;
    assert_sparse_captures(true, Sparse::ManualSkip).await;
    assert_sparse_captures(false, Sparse::FullIndex).await;
    assert_sparse_captures(true, Sparse::FullIndex).await;
}

#[tokio::test]
async fn sparse_checkpoint_preserves_two_captures_without_an_index() {
    assert_sparse_captures(false, Sparse::Missing).await;
    assert_sparse_captures(true, Sparse::Missing).await;
}

#[tokio::test]
async fn sparse_checkpoint_fails_without_an_index_outside_of_cone_mode() {
    assert_sparse_captures(false, Sparse::NonConeMissing).await;
    assert_sparse_captures(true, Sparse::NonConeMissing).await;
}

/// Enough entries that the flagged ones are beyond the 4 KB of output that a run keeps.
async fn assert_inspection(mode: &str) {
    let repository = fixture();
    repository.write(".gitattributes", "stable filter=probe\n");
    repository.write("stable", "unchanged\n");
    for index in 0..60 {
        repository.write(&format!("filler/{index:0>40}"), "filler\n");
    }
    repository.write("z-skipped", "original\n");
    repository.write("z-deleted", "original\n");
    repository.write("excluded/file", "absent\n");
    let probe = "echo read >> .git/reads; cat";
    repository.git(&["config", "filter.probe.clean", probe]);
    repository.git(&["config", "core.trustctime", "false"]);
    let skipped = repository.path().join("z-skipped");
    set_time(repository.path().join("stable"), moment(0));
    set_time(&skipped, moment(0));
    repository.commit_all("inspection fixture");
    let flagged = matches!(mode, "skip-worktree" | "assume-unchanged");
    if flagged {
        let flag = format!("--{mode}");
        repository.git(&["update-index", &flag, "z-skipped", "z-deleted"]);
        repository.git(&["config", "core.ignorestat", "true"]);
        std::fs::remove_file(repository.path().join("z-deleted")).unwrap();
    }
    if mode == "sparse" {
        let set = ["sparse-checkout", "set", "--cone", "--sparse-index"];
        repository.git(&[&set[..], &["included"]].concat());
    }
    repository.write("z-skipped", "modified\n");
    if flagged {
        // A flagged edit with the indexed size and mtime is invisible to Git's stat check.
        set_time(&skipped, moment(0));
    }
    repository.write(".git/reads", "");
    let original_index = user_index(&repository);

    assert!(reuses_user_index(repository.path()).await);
    let tree = capture(repository.path()).await.unwrap();

    assert_eq!(show(&repository, &tree, "z-skipped"), "modified\n");
    let has_deleted = files(&repository, &tree).contains(&"z-deleted".to_owned());
    assert_eq!(has_deleted, !flagged);
    assert_eq!(repository.read(".git/reads").as_deref(), Some(""));
    assert_eq!(user_index(&repository), original_index);
}

#[tokio::test]
async fn index_inspection_handles_entries_beyond_the_output_cap() {
    assert_inspection("normal").await;
}

#[tokio::test]
async fn index_inspection_handles_skip_worktree_entries_beyond_the_output_cap() {
    assert_inspection("skip-worktree").await;
}

#[tokio::test]
async fn index_inspection_handles_assume_unchanged_entries_beyond_the_output_cap() {
    assert_inspection("assume-unchanged").await;
}

#[tokio::test]
async fn index_inspection_handles_sparse_entries_beyond_the_output_cap() {
    assert_inspection("sparse").await;
}

fn inspect(sparse_checkout: bool, output: &[u8], chunk: usize) -> FlaggedEntries {
    let mut entries = FlaggedEntries::new(sparse_checkout);
    for chunk in output.chunks(chunk) {
        entries.push(chunk);
    }
    entries
}

#[test]
fn flagged_entries_are_found_in_chunks_of_any_size() {
    let entry = |path: &str| format!("100644 {} 0\t{path}", "a".repeat(40)).into_bytes();
    let output = [
        "H plain",
        "S skipped",
        "h assumed",
        "S folder/",
        "s both",
        "H last",
    ]
    .map(|line| {
        let (tag, path) = line.split_once(' ').unwrap();
        [tag.as_bytes(), b" ", &entry(path), b"\0"].concat()
    });
    for chunk in [1, 3, 4096] {
        let found = inspect(false, &output.concat(), chunk);
        assert!(!found.fallback);
        let flagged = ["skipped", "assumed", "folder/", "both"].map(entry);
        assert_eq!(found.flagged, flagged);
        assert!(found.skipped.is_empty());

        let found = inspect(true, &output[..4].concat(), chunk);
        assert!(!found.fallback);
        assert_eq!(found.flagged, [entry("assumed")]);
        assert_eq!(found.skipped, [entry("skipped")]);
        // index-info cannot keep skip-worktree while dropping assume-unchanged.
        assert!(inspect(true, &output.concat(), chunk).fallback);
    }
}

#[test]
fn too_many_flagged_entries_need_a_new_index() {
    let entry = |bytes: usize| [&vec![b'h'; bytes][..], b"\0"].concat();
    let limit = FLAGGED_INDEX_ENTRIES_MAX_BYTES;
    assert!(!inspect(false, &entry(limit), 4096).fallback);
    assert!(inspect(false, &entry(limit + 1), 4096).fallback);
}

#[tokio::test]
async fn preserves_same_size_edits_with_racy_index_timestamps() {
    for nanos in [0, 999_900_000] {
        let repository = fixture();
        let file = repository.path().join("file.txt");
        let index = repository.path().join(".git/index");
        repository.git(&["config", "core.trustctime", "false"]);
        repository.write("file.txt", "before\n");
        set_time(&file, moment(nanos));
        repository.git(&["add", "file.txt"]);
        repository.git(&["commit", "-q", "-m", "record racy file"]);
        set_time(&index, moment(nanos));
        let original_index = user_index(&repository);
        let original_modified = modified(&index);
        repository.write("file.txt", "after!\n");
        set_time(&file, moment(nanos));

        assert!(reuses_user_index(repository.path()).await);
        let tree = capture(repository.path()).await.unwrap();

        assert_eq!(show(&repository, &tree, "file.txt"), "after!\n");
        assert_eq!(user_index(&repository), original_index);
        assert_eq!(modified(&index), original_modified);
    }
}

/// `racy.txt` is edited after the capture's Git command `step`, at the same size and time. With
/// `flagged` the index holds a flagged entry too, so that it is written once more.
#[cfg(unix)]
async fn assert_racy_edit_after(step: &str, flagged: bool) {
    let repository = fixture();
    let index = repository.path().join(".git/index");
    repository.git(&["config", "core.trustctime", "false"]);
    repository.write("racy.txt", "before\n");
    repository.write("flagged.txt", "original\n");
    set_time(repository.path().join("racy.txt"), moment(0));
    repository.commit_all("record racy file");
    repository.write("file.txt", "staged\n");
    repository.git(&["add", "file.txt"]);
    if flagged {
        repository.git(&["update-index", "--assume-unchanged", "flagged.txt"]);
    }
    set_time(&index, moment(0));
    let original_index = user_index(&repository);
    let original_modified = modified(&index);
    let git = repository.path().join(".git/edits-after-a-step");
    let racy = repository.path().join("racy.txt");
    let racy = racy.to_str().unwrap();
    let script = format!(
        "#!/bin/sh\ngit \"$@\"; code=$?\n\
         case \"$*\" in *'{step}'*)\n\
         printf 'after!\\n' > '{racy}'; TZ=UTC touch -t 202311142213.20 '{racy}';;\n\
         esac\nexit $code\n"
    );
    crate::test_program::write_program(&git, script);

    let checkpoints = GitCheckpoints::new(git.to_str().unwrap());
    let captured = capture_then(&checkpoints, repository.path(), || {}).await;
    let tree = captured.unwrap().tree;

    assert_eq!(modified(racy), moment(0));
    assert_eq!(show(&repository, &tree, "racy.txt"), "after!\n");
    assert_eq!(show(&repository, &tree, "file.txt"), "staged\n");
    assert_eq!(user_index(&repository), original_index);
    assert_eq!(modified(&index), original_modified);
}

// The edit is made by a script that stands in for Git, which Windows cannot run.
#[cfg(unix)]
#[tokio::test]
async fn preserves_racy_edits_made_after_resetting_the_index() {
    assert_racy_edit_after("read-tree --reset", false).await;
    assert_racy_edit_after("update-index -z --index-info", true).await;
}

async fn assert_two_turns(nested: bool, mode: &str) {
    let repository = fixture();
    for name in [
        "scope/staged",
        "scope/deleted",
        "scope/assumed",
        "scope/skipped",
        "outside",
    ] {
        repository.write(name, "original\n");
    }
    repository.commit_all("initial scoped files");
    repository.write("scope/staged", "staged\n");
    repository.write("scope/new-deleted", "staged then deleted\n");
    repository.write("outside", "staged outside\n");
    repository.git(&["add", "."]);
    if mode == "flags" {
        repository.git(&["update-index", "--assume-unchanged", "scope/assumed"]);
        repository.git(&["update-index", "--skip-worktree", "scope/skipped"]);
    }
    if mode == "split" {
        repository.git(&["update-index", "--split-index"]);
    }
    let original_index = user_index(&repository);
    let edited = ["scope/staged", "scope/assumed", "scope/skipped"];
    for name in edited.iter().chain(&["outside"]) {
        repository.write(name, "working\n");
    }
    repository.write("scope/new", "first\n");
    for name in ["scope/deleted", "scope/new-deleted"] {
        std::fs::remove_file(repository.path().join(name)).unwrap();
    }
    let cwd = match nested {
        true => repository.path().join("scope"),
        false => repository.path().to_owned(),
    };
    assert!(reuses_user_index(&cwd).await);
    let first = capture(&cwd).await.unwrap();
    for name in edited {
        assert_eq!(show(&repository, &first, name), "working\n", "{name}");
    }
    let outside = match nested {
        true => "original\n",
        false => "working\n",
    };
    assert_eq!(show(&repository, &first, "outside"), outside);
    let files = files(&repository, &first);
    assert!(!files.contains(&"scope/deleted".to_owned()));
    assert!(!files.contains(&"scope/new-deleted".to_owned()));
    assert!(files.contains(&"scope/new".to_owned()));

    repository.write("scope/staged", "second\n");
    std::fs::remove_file(repository.path().join("scope/new")).unwrap();
    repository.write("scope/second", "added in second turn\n");
    let second = capture(&cwd).await.unwrap();
    assert_eq!(
        repository.git(&["diff", "--name-only", &first, &second]),
        "scope/new\nscope/second\nscope/staged\n",
    );
    assert_eq!(show(&repository, &second, "scope/staged"), "second\n");
    let added = show(&repository, &second, "scope/second");
    assert_eq!(added, "added in second turn\n");
    assert_eq!(user_index(&repository), original_index);
}

#[tokio::test]
async fn index_reuse_preserves_two_turns() {
    assert_two_turns(false, "normal").await;
    assert_two_turns(true, "normal").await;
}

#[tokio::test]
async fn index_reuse_preserves_two_turns_with_flags() {
    assert_two_turns(false, "flags").await;
    assert_two_turns(true, "flags").await;
}

#[tokio::test]
async fn index_reuse_preserves_two_turns_with_a_split_index() {
    assert_two_turns(false, "split").await;
    assert_two_turns(true, "split").await;
}

#[tokio::test]
async fn falls_back_when_the_user_index_is_missing_or_invalid() {
    for contents in [None, Some("invalid index")] {
        let repository = fixture();
        std::fs::remove_file(repository.path().join(".git/index")).unwrap();
        if let Some(contents) = contents {
            repository.write(".git/index", contents);
        }
        let tree = capture(repository.path()).await.unwrap();
        assert_eq!(show(&repository, &tree, "file.txt"), "unstaged\n");
        assert_eq!(repository.read(".git/index").as_deref(), contents);
    }
}

#[tokio::test]
async fn a_flagged_gitlink_needs_a_new_index() {
    let repository = fixture();
    let commit = ["commit", "-q", "--allow-empty", "-m", "initial"];
    repository.git(&["init", "-q", "nested"]);
    repository.git(&[&["-C", "nested"], &commit[..]].concat());
    repository.git(&["add", "nested"]);
    repository.git(&["commit", "-q", "-m", "nested"]);
    assert!(reuses_user_index(repository.path()).await);
    repository.git(&["update-index", "--assume-unchanged", "nested"]);
    repository.git(&[&["-C", "nested"], &commit[..]].concat());
    let head = repository.git(&["-C", "nested", "rev-parse", "HEAD"]);

    assert!(!reuses_user_index(repository.path()).await);
    let tree = capture(repository.path()).await.unwrap();
    assert_eq!(
        repository.git(&["ls-tree", &tree, "--", "nested"]),
        format!("160000 commit {}\tnested\n", head.trim()),
    );
}

#[tokio::test]
async fn captures_a_folder_without_a_commit() {
    let repository = TestRepository::new();
    repository.write("file.txt", "new\n");
    let tree = capture(repository.path()).await.unwrap();
    assert_eq!(files(&repository, &tree), ["file.txt"]);
}

#[test]
fn the_sparse_option_is_read_from_the_help_of_git_add() {
    assert!(names_sparse_option("    --[no-]sparse  allow updating"));
    assert!(names_sparse_option("    --sparse    allow updating"));
    assert!(names_sparse_option("--sparse"));
    assert!(!names_sparse_option(
        "--sparse_index --sparsely --no-sparse"
    ));
}
