use std::path::Path;
use std::time::Duration;

use pretty_assertions::assert_eq;

use super::super::CaptureInput;
use super::super::test_repository::{TestRepository, error_of};
use super::*;

const CHECKPOINT_REF: &str = "refs/t3/checkpoints/test";

fn checkpoints() -> GitCheckpoints {
    GitCheckpoints::new("git")
}

async fn capture(checkpoints: &GitCheckpoints, cwd: &str) {
    let input = CaptureInput {
        cwd: cwd.to_owned(),
        checkpoint_ref: CHECKPOINT_REF.to_owned(),
        ..CaptureInput::default()
    };
    checkpoints.capture_checkpoint(&input).await.unwrap();
}

fn input(cwd: &str) -> RestoreInput {
    RestoreInput {
        cwd: cwd.to_owned(),
        checkpoint_ref: CHECKPOINT_REF.to_owned(),
        ..RestoreInput::default()
    }
}

async fn restore(cwd: &str) -> Result<bool, Value> {
    checkpoints().restore_checkpoint(&input(cwd)).await
}

/// `makeCheckpointFixture`: `file.txt` is `initial` in HEAD, `staged` in the index and `unstaged`
/// in the folder.
fn checkpoint_fixture() -> TestRepository {
    let repository = TestRepository::new();
    // Git for Windows would write its own line ends.
    repository.git(&["config", "core.autocrlf", "false"]);
    repository.write("file.txt", "initial\n");
    repository.commit_all("initial");
    repository.write("file.txt", "staged\n");
    repository.git(&["add", "."]);
    repository.write("file.txt", "unstaged\n");
    repository
}

fn staged(repository: &TestRepository) -> String {
    let staged = repository.git(&["diff", "--cached", "--name-only"]);
    staged.trim().to_owned()
}

/// Lets `work` run `commands` Git commands, and drops it while it waits for a permit for the next.
async fn dropped_before_command<T>(
    checkpoints: &GitCheckpoints,
    commands: usize,
    work: impl Future<Output = T>,
) {
    let processes = &checkpoints.processes;
    let mut all = processes.acquire_many(8).await.unwrap();
    let steps = async {
        // The permits go around in the order they are asked for, so after each of its commands
        // `work` waits behind this.
        for _ in 0..commands {
            drop(all.split(1));
            all.merge(processes.acquire().await.unwrap());
        }
    };
    tokio::select! {
        biased;
        _ = work => panic!("a command waits for its permit"),
        () = steps => {}
    }
}

#[tokio::test]
async fn an_interrupted_restore_resets_the_index_only_after_git_restore_ran() {
    // It runs rev-parse, log, ls-files, config, diff-index, restore, clean, reset.
    for (commands, is_reset, file) in [(5, false, "later\n"), (6, true, "unstaged\n")] {
        let repository = checkpoint_fixture();
        let cwd = repository.cwd();
        let checkpoints = checkpoints();
        capture(&checkpoints, &cwd).await;
        repository.write("file.txt", "later\n");
        repository.git(&["add", "file.txt"]);
        let staged_tree = repository.git(&["write-tree"]);

        let input = input(&cwd);
        let restore = checkpoints.restore_checkpoint(&input);
        dropped_before_command(&checkpoints, commands, restore).await;

        let expected = match is_reset {
            true => repository.git(&["rev-parse", "HEAD^{tree}"]),
            false => staged_tree,
        };
        assert_eq!(repository.git(&["write-tree"]), expected, "{commands}");
        assert_eq!(repository.read("file.txt").as_deref(), Some(file));
        assert_eq!(checkpoints.processes.available_permits(), 8);
    }
}

async fn until_exists(path: &Path) {
    let waiting = async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), waiting);
    waited.await.expect("Git gets to the filter");
}

#[tokio::test]
async fn a_restore_dropped_while_git_writes_files_ends_it_and_resets_the_index() {
    let repository = checkpoint_fixture();
    let cwd = repository.cwd();
    repository.write(".gitattributes", "*.slow filter=slow\n");
    repository.write("a.slow", "original\n");
    let checkpoints = checkpoints();
    capture(&checkpoints, &cwd).await;
    // It ends by itself when the test has failed and its folder is gone.
    let filter = ": > .git/started; while [ -e .git/started ]; do sleep 0.01; done; cat";
    repository.git(&["config", "filter.slow.smudge", filter]);
    repository.write("file.txt", "later\n");
    repository.write("a.slow", "later\n");
    repository.git(&["-c", "filter.slow.smudge=cat", "add", "."]);

    let input = input(&cwd);
    let mut restore = checkpoints.restore_checkpoint(&input);
    let started = repository.path().join(".git/started");
    tokio::select! {
        _ = &mut restore => panic!("the filter waits"),
        () = until_exists(&started) => {}
    }
    drop(restore);

    // Windows ends Git at once, so it leaves index.lock there, as it does under Node.
    if cfg!(unix) {
        assert!(!repository.path().join(".git/index.lock").exists());
        assert_eq!(
            repository.git(&["write-tree"]),
            repository.git(&["rev-parse", "HEAD^{tree}"])
        );
        repository.git(&["config", "--unset", "filter.slow.smudge"]);
        assert_eq!(super::tests::restore(&cwd).await, Ok(true));
        assert_eq!(repository.read("file.txt").as_deref(), Some("unstaged\n"));
        assert_eq!(repository.read("a.slow").as_deref(), Some("original\n"));
    }
}

#[tokio::test]
async fn restores_empty_checkpoints_without_changing_paths_outside_the_workspace() {
    for nested in [false, true] {
        let repository = TestRepository::new();
        repository.git(&["config", "core.autocrlf", "false"]);
        if nested {
            repository.write("outside.txt", "original\n");
        }
        repository.commit_all("initial");
        let at = |path: &str| match nested {
            true => format!("nested/{path}"),
            false => path.to_owned(),
        };
        let folder = repository.path().join(at(""));
        std::fs::create_dir_all(&folder).unwrap();
        let cwd = folder.to_str().unwrap().to_owned();
        let checkpoints = checkpoints();
        capture(&checkpoints, &cwd).await;
        if nested {
            repository.write("outside.txt", "changed\n");
            repository.git(&["add", "outside.txt"]);
        }
        for is_staged in [false, true] {
            repository.write(&at("added.txt"), "new\n");
            if is_staged {
                repository.git(&["add", &at("added.txt")]);
            }
            assert_eq!(restore(&cwd).await, Ok(true));
            assert!(folder.exists());
            assert_eq!(repository.read(&at("added.txt")), None);
        }
        repository.write(".git/info/exclude", "ignored.txt\n");
        repository.write(&at("ignored.txt"), "keep\n");
        repository.write(&at("untracked/file.txt"), "remove\n");
        repository.write(&at("untracked/.gitignore"), "hidden.txt\n");
        repository.write(&at("untracked/hidden.txt"), "remove\n");
        assert_eq!(restore(&cwd).await, Ok(true));
        let ignored = repository.read(&at("ignored.txt"));
        assert_eq!(ignored.as_deref(), Some("keep\n"));
        assert!(!folder.join("untracked").exists());
        if nested {
            let outside = repository.read("outside.txt");
            assert_eq!(outside.as_deref(), Some("changed\n"));
            assert_eq!(staged(&repository), "outside.txt");
        }

        repository.write(&at("checkpoint.txt"), "checkpoint\n");
        capture(&checkpoints, &cwd).await;
        repository.write(&at("checkpoint.txt"), "later\n");
        let mut deepest = String::new();
        for _ in 0..4 {
            repository.write(&at(&format!("{deepest}.gitignore")), "d/.gitignore\n");
            deepest.push_str("d/");
        }
        repository.write(&at(&format!("{deepest}.gitignore")), "hidden.txt\n");
        repository.write(&at(&format!("{deepest}hidden.txt")), "remove\n");
        let incomplete = error_of(restore(&cwd).await);
        assert_eq!(
            incomplete,
            serde_json::json!({
                "_tag": "VcsProcessExitError",
                "operation": RESTORE_OPERATION,
                "command": "git clean",
                "cwd": cwd,
                "exitCode": 0,
                "detail": "Could not clean the checkpoint workspace: untracked files remain.",
            })
        );
        let checkpoint = repository.read(&at("checkpoint.txt"));
        assert_eq!(checkpoint.as_deref(), Some("checkpoint\n"));
        let expected = if nested { "outside.txt" } else { "" };
        assert_eq!(staged(&repository), expected);
    }
}

#[tokio::test]
async fn restores_a_force_added_ignored_file_and_removes_a_turn_created_one() {
    let repository = TestRepository::new();
    repository.git(&["config", "core.autocrlf", "false"]);
    repository.write("file.txt", "original\n");
    repository.commit_all("initial");
    repository.write(".git/info/exclude", "*.env\n");
    repository.write(".env", "[]\n");
    repository.git(&["add", "-f", ".env"]);
    let cwd = repository.cwd();
    capture(&checkpoints(), &cwd).await;

    repository.write("file.txt", "later\n");
    repository.write("added.txt", "new\n");
    repository.git(&["add", "added.txt"]);

    assert_eq!(restore(&cwd).await, Ok(true));
    assert_eq!(repository.read(".env").as_deref(), Some("[]\n"));
    assert_eq!(repository.read("added.txt"), None);
    assert_eq!(repository.read("file.txt").as_deref(), Some("original\n"));
}

#[test]
fn a_clean_that_removed_the_folder_itself_uncovers_nothing() {
    assert!(!may_uncover_more("Removing ./\n"));
    assert!(!may_uncover_more("Skipping repository ./own\n"));
    assert!(may_uncover_more(
        "Skipping repository ./own\nRemoving ./d/\n"
    ));
    assert!(may_uncover_more("Removing .gitignore\n"));
}

/// Windows does not let Git remove a folder that a terminal is in.
#[tokio::test]
async fn restores_an_empty_checkpoint_of_a_nested_folder_that_a_program_is_in() {
    let repository = checkpoint_fixture();
    let folder = repository.path().join("nested");
    std::fs::create_dir(&folder).unwrap();
    let cwd = folder.to_str().unwrap();
    capture(&checkpoints(), cwd).await;
    // It reads its stdin until that is closed.
    let mut program = std::process::Command::new("sort")
        .current_dir(&folder)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    for is_staged in [false, true] {
        repository.write("nested/added.txt", "new\n");
        if is_staged {
            repository.git(&["add", "nested/added.txt"]);
        }
        assert_eq!(restore(cwd).await, Ok(true), "{is_staged}");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    drop(program.stdin.take());
    program.wait().unwrap();
}

#[tokio::test]
async fn restores_a_checkpoint_before_the_first_commit_without_staging_its_files() {
    for nested in [false, true] {
        let repository = TestRepository::new();
        repository.git(&["config", "core.autocrlf", "false"]);
        if nested {
            repository.write("outside.txt", "staged\n");
            repository.git(&["add", "outside.txt"]);
        }
        let folder = if nested { "nested/" } else { "" };
        let at = |path: &str| format!("{folder}{path}");
        repository.write(&at("file.txt"), "original\n");
        let cwd = repository.path().join(folder);
        let cwd = cwd.to_str().unwrap();
        capture(&checkpoints(), cwd).await;
        repository.write(&at("file.txt"), "changed\n");
        repository.write(&at("added.txt"), "new\n");

        assert_eq!(restore(cwd).await, Ok(true));

        let file = repository.read(&at("file.txt"));
        assert_eq!(file.as_deref(), Some("original\n"));
        assert_eq!(repository.read(&at("added.txt")), None);
        let expected = if nested { "outside.txt" } else { "" };
        assert_eq!(staged(&repository), expected);
    }
}

#[tokio::test]
async fn restores_edits_to_skip_worktree_files_whose_checkpoint_content_matches_head() {
    let repository = checkpoint_fixture();
    let cwd = repository.cwd();
    repository.write("skipped.txt", "original\n");
    repository.git(&["add", "skipped.txt"]);
    repository.git(&["commit", "-q", "-m", "add skipped file"]);
    repository.git(&["update-index", "--skip-worktree", "skipped.txt"]);
    capture(&checkpoints(), &cwd).await;
    repository.write("skipped.txt", "later\n");

    assert_eq!(restore(&cwd).await, Ok(true));

    let skipped = repository.read("skipped.txt");
    assert_eq!(skipped.as_deref(), Some("original\n"));
}

#[tokio::test]
async fn sparse_restore_rewrites_manual_skip_worktree_files_and_keeps_exclusions_absent() {
    let repository = checkpoint_fixture();
    for name in [
        "in/normal",
        "in/skipped",
        "in/s space",
        "out/deep/absent",
        "out/stray",
    ] {
        repository.write(name, "original\n");
    }
    repository.commit_all("sparse fixture");
    repository.git(&["sparse-checkout", "set", "--cone", "--sparse-index", "in"]);
    // Keeps Git from clearing the bit on files that are present.
    repository.git(&["config", "sparse.expectFilesOutsideOfPatterns", "true"]);
    repository.git(&[
        "update-index",
        "--skip-worktree",
        "in/skipped",
        "in/s space",
    ]);
    let inside = repository.path().join("in");
    let inside = inside.to_str().unwrap();
    capture(&checkpoints(), inside).await;
    for name in ["in/skipped", "in/s space", "in/normal"] {
        repository.write(name, "later\n");
    }

    for cwd in [inside, &repository.cwd()] {
        assert_eq!(restore(cwd).await, Ok(true));
        for name in ["in/skipped", "in/s space", "in/normal"] {
            let file = repository.read(name);
            assert_eq!(file.as_deref(), Some("original\n"), "{name}");
        }
        assert!(!repository.path().join("out").exists());
    }
}

#[test]
fn an_index_listing_may_split_inside_every_record() {
    let listing = b"H in/normal\0S in/skipped\0s in/s space\0S out/\0H x\0S \xff\0S cut";
    for size in [1, 2, 3, 7, listing.len()] {
        let mut skipped = SkippedFiles::default();
        for chunk in listing.chunks(size) {
            skipped.read(chunk);
        }
        let expected: [&[u8]; 3] = [b"in/skipped", b"in/s space", b"\xff"];
        assert_eq!(skipped.paths, expected, "{size}");
    }
}

#[tokio::test]
async fn restores_and_deletes_checkpoints_inside_populated_submodules() {
    let make_repository = || {
        let repository = TestRepository::new();
        repository.write("file.txt", "original\n");
        repository.commit_all("initial");
        repository
    };
    let allow = ["-c", "protocol.file.allow=always", "submodule"];
    let add_submodule = |repository: &TestRepository, url: &str, name: &str| {
        repository.git(&[&allow[..], &["add", "-q", url, name]].concat());
        repository.git(&["commit", "-q", "-m", &format!("add {name}")]);
    };
    let nested = make_repository();
    let library = make_repository();
    add_submodule(&library, &nested.cwd(), "nested");
    let root = make_repository();
    add_submodule(&root, &library.cwd(), "library");
    root.git(&[&allow[..], &["update", "-q", "--init", "--recursive"]].concat());
    let files = ["file.txt", "library/file.txt", "library/nested/file.txt"];
    let checkpoints = checkpoints();
    root.write(files[1], "captured\n");
    capture(&checkpoints, &root.cwd()).await;
    for file in files {
        root.write(file, "changed\n");
        root.write(&format!("{file}.added"), "new\n");
    }

    assert_eq!(restore(&root.cwd()).await, Ok(true));

    let restored = files.map(|file| root.read(file).unwrap().replace('\r', ""));
    assert_eq!(restored, ["original\n", "captured\n", "original\n"]);
    for file in files {
        assert_eq!(root.read(&format!("{file}.added")), None);
    }

    let refs = [CHECKPOINT_REF.to_owned()];
    let deleted = checkpoints.delete_checkpoint_refs(&root.cwd(), &refs).await;
    assert_eq!(deleted, Ok(()));
    for folder in ["", "library", "library/nested"] {
        let folder = root.path().join(folder);
        let refs = root.git(&["-C", folder.to_str().unwrap(), "for-each-ref", "refs/t3"]);
        assert_eq!(refs, "");
    }
}

#[tokio::test]
async fn a_submodule_that_fails_does_not_hide_that_the_folder_is_restored() {
    let library = checkpoint_fixture();
    let repository = checkpoint_fixture();
    let allow = "protocol.file.allow=always";
    let url = library.cwd();
    repository.git(&["-c", allow, "submodule", "add", "-q", &url, "library"]);
    let checkpoints = checkpoints();
    capture(&checkpoints, &repository.cwd()).await;
    repository.write("file.txt", "later\n");
    repository.write("library/file.txt", "later\n");
    let lock = repository.git(&["-C", "library", "rev-parse", "--git-path", "index.lock"]);
    let lock = repository.path().join("library").join(lock.trim());
    std::fs::write(&lock, "held").unwrap();

    assert_eq!(restore(&repository.cwd()).await, Ok(true));

    assert_eq!(repository.read("file.txt").as_deref(), Some("unstaged\n"));
    let library = repository.read("library/file.txt");
    assert_eq!(library.as_deref(), Some("later\n"));
}

#[tokio::test]
async fn leaves_folders_with_checkpoints_of_their_own_as_they_are() {
    // As a pattern the folder's name is that of the two files. Windows allows no `*` in a name.
    let own = "own [ab]";
    let in_own = |name: &str| format!("{own}/{name}");
    let repository = checkpoint_fixture();
    let cwd = repository.cwd();
    for path in [&in_own("file.txt"), "own a"] {
        repository.write(path, "captured\n");
    }
    capture(&checkpoints(), &cwd).await;
    for path in [&in_own("file.txt"), "own a"] {
        repository.write(path, "later\n");
    }
    for path in [&in_own("added.txt"), "own b"] {
        repository.write(path, "new\n");
    }
    repository.git(&["add", "."]);

    let input = RestoreInput {
        exclude_paths: vec![own.to_owned()],
        ..input(&cwd)
    };
    let restored = checkpoints().restore_checkpoint(&input).await;

    assert_eq!(restored, Ok(true));
    let read = |path: &str| repository.read(path);
    assert_eq!(read(&in_own("file.txt")).as_deref(), Some("later\n"));
    assert_eq!(read(&in_own("added.txt")).as_deref(), Some("new\n"));
    assert_eq!(read("own a").as_deref(), Some("captured\n"));
    assert_eq!(read("own b"), None);
    assert_eq!(staged(&repository), "own [ab]/added.txt\nown [ab]/file.txt");
}

#[tokio::test]
async fn restores_head_for_an_absent_checkpoint_only_when_asked() {
    let repository = checkpoint_fixture();
    let cwd = repository.cwd();
    assert_eq!(restore(&cwd).await, Ok(false));
    assert_eq!(repository.read("file.txt").as_deref(), Some("unstaged\n"));
    assert_eq!(staged(&repository), "file.txt");

    let input = RestoreInput {
        fallback_to_head: true,
        ..input(&cwd)
    };
    let restored = checkpoints().restore_checkpoint(&input).await;
    assert_eq!(restored, Ok(true));
    assert_eq!(repository.read("file.txt").as_deref(), Some("initial\n"));
    assert_eq!(staged(&repository), "");
}

#[tokio::test]
async fn restoring_a_checkpoint_keeps_the_large_files_its_capture_skipped() {
    let repository = TestRepository::new();
    repository.write("small.txt", "small\n");
    let large = "x".repeat(100);
    repository.write("huge.bin", &large);
    let checkpoints = GitCheckpoints::new("git").with_untracked_size_limits(16, 1000);
    capture(&checkpoints, &repository.cwd()).await;
    assert_eq!(
        repository.git(&["ls-tree", "-r", "--name-only", CHECKPOINT_REF]),
        "small.txt\n"
    );
    assert_eq!(
        checkpoints
            .restore_checkpoint(&input(&repository.cwd()))
            .await,
        Ok(true)
    );
    assert_eq!(repository.read("huge.bin").as_deref(), Some(large.as_str()));
}

#[tokio::test]
async fn finds_a_checkpoint_ref() {
    let repository = checkpoint_fixture();
    let cwd = repository.cwd();
    let checkpoints = checkpoints();
    let has = || checkpoints.has_checkpoint_ref(&cwd, CHECKPOINT_REF);
    assert_eq!(has().await, Ok(false));
    capture(&checkpoints, &cwd).await;
    assert_eq!(has().await, Ok(true));
}
