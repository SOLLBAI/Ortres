//! The capture cases of `GitVcsDriver.test.ts` that need the whole of it: the private objects, the
//! publication, the reflog and the submodules.

use std::sync::Arc;
use std::time::Duration;

use pretty_assertions::assert_eq;

use super::super::CaptureHeadInput;
use super::super::test_repository::{TestRepository, error_of};
use super::*;

const REF: &str = "refs/t3/checkpoints/test";

fn checkpoints() -> GitCheckpoints {
    GitCheckpoints::new("git")
}

/// `makeCheckpointFixture`: `file.txt` is committed, staged and edited.
fn fixture() -> TestRepository {
    let repository = TestRepository::new();
    stage_and_edit(&repository);
    repository
}

fn stage_and_edit(repository: &TestRepository) {
    repository.write("file.txt", "initial\n");
    repository.commit_all("initial");
    repository.write("file.txt", "staged\n");
    repository.git(&["add", "."]);
    repository.write("file.txt", "unstaged\n");
}

fn input(cwd: &str, checkpoint_ref: &str) -> CaptureInput {
    CaptureInput {
        cwd: cwd.to_owned(),
        checkpoint_ref: checkpoint_ref.to_owned(),
        ..CaptureInput::default()
    }
}

async fn capture(repository: &TestRepository, checkpoint_ref: &str) {
    (checkpoints().capture_checkpoint(&input(&repository.cwd(), checkpoint_ref)))
        .await
        .unwrap();
}

async fn capture_after(repository: &TestRepository, previous: &str, checkpoint_ref: &str) {
    let mut input = input(&repository.cwd(), checkpoint_ref);
    input.previous_checkpoint_ref = Some(previous.to_owned());
    checkpoints().capture_checkpoint(&input).await.unwrap();
}

fn show(repository: &TestRepository, checkpoint_ref: &str, path: &str) -> String {
    repository.git(&["show", &format!("{checkpoint_ref}:{path}")])
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = (std::fs::read_dir(folder).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// What a capture must not leave behind.
fn assert_nothing_left(repository: &TestRepository) {
    let git_dir = repository.path().join(".git");
    let left: Vec<String> = (names(&git_dir).into_iter())
        .chain(names(&git_dir.join("objects")))
        .filter(|name| name.contains("t3-checkpoint"))
        .collect();
    assert_eq!(left, [""; 0]);
}

/// The user's side of a repository, which a capture leaves alone.
#[derive(Debug, PartialEq)]
struct UserState {
    index: Vec<u8>,
    head: String,
    refs: String,
}

fn user_state(repository: &TestRepository) -> UserState {
    UserState {
        index: std::fs::read(repository.path().join(".git/index")).unwrap(),
        head: repository.git(&["symbolic-ref", "HEAD"]),
        refs: repository.git(&["show-ref", "--heads"]),
    }
}

/// A clean filter that says when it runs and waits until it may end.
struct Barrier {
    folder: tempfile::TempDir,
}

impl Barrier {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("closed"), "").unwrap();
        Self { folder }
    }

    /// Runs `before` and then waits. Without the folder nothing waits, so a failed test leaves no
    /// filter behind.
    fn filter(&self, before: &str) -> String {
        let folder = self.folder.path().to_str().unwrap().replace('\\', "/");
        format!(
            "{before} : > '{folder}/reached'; while [ -e '{folder}/closed' ]; do sleep 0.02; done; cat"
        )
    }

    async fn reached(&self) {
        let reached = self.folder.path().join("reached");
        let waiting = async {
            while !reached.exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        (tokio::time::timeout(Duration::from_secs(60), waiting).await).expect("the filter runs");
    }

    fn open(&self) {
        std::fs::remove_file(self.folder.path().join("closed")).unwrap();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stop {
    Interrupt,
    Timeout,
    Success,
}

type Captured = tokio::task::JoinHandle<Result<(), Value>>;

fn start_capture(repository: &TestRepository) -> Captured {
    let input = input(&repository.cwd(), REF);
    tokio::spawn(async move { checkpoints().capture_checkpoint(&input).await })
}

/// A file of 2 MiB that Git writes as a pack.
fn write_media(repository: &TestRepository, path: &str) -> Vec<u8> {
    repository.git(&["config", "core.bigFileThreshold", "1m"]);
    // Git for Windows sets this to true, and what Git may have to convert it does not put in a
    // pack.
    repository.git(&["config", "core.autocrlf", "false"]);
    let mut media = vec![0; 2 * 1024 * 1024];
    getrandom::fill(&mut media).unwrap();
    repository.write(path, &media);
    media
}

/// Ends a capture that waits at the barrier.
async fn end_capture(captured: Captured, barrier: &Barrier, stop: Stop) {
    match stop {
        Stop::Interrupt => {
            captured.abort();
            assert!(captured.await.unwrap_err().is_cancelled());
        }
        Stop::Timeout => {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(30)).await;
            tokio::time::resume();
            let error = error_of(captured.await.unwrap());
            assert_eq!(error["_tag"], "VcsProcessTimeoutError");
        }
        Stop::Success => {
            barrier.open();
            captured.await.unwrap().unwrap();
        }
    }
}

/// Newer versions of Git write the pack in a folder of their own, `tmp_objdir-bulk-fsync-*`.
fn unfinished_packs(objects: &Path) -> Vec<PathBuf> {
    (names(objects).into_iter())
        .map(|name| objects.join(name))
        .flat_map(|folder| [folder.join("pack"), folder])
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap();
            name.to_str().unwrap().starts_with("tmp_pack_")
        })
        .collect()
}

async fn bulk_staging_cleans_operation_owned_packs(stop: Stop) {
    let repository = fixture();
    capture(&repository, REF).await;
    let original = repository.git(&["rev-parse", REF]);
    let user = user_state(&repository);
    let payload = write_media(&repository, "a-media.bin");

    // Git keeps bulk-checkin's pack open while the next path's clean filter runs.
    let barrier = Barrier::new();
    let filter = barrier.filter("");
    repository.git(&["config", "filter.barrier.clean", &filter]);
    repository.git(&["config", "filter.barrier.required", "true"]);
    repository.write(".gitattributes", "z-gate filter=barrier\n");
    repository.write("z-gate", "gate\n");
    let objects = repository.path().join(".git/objects");
    let other_pack = objects.join("pack/tmp_pack_other_operation");
    std::fs::write(&other_pack, "owned by another Git operation").unwrap();

    let captured = start_capture(&repository);
    barrier.reached().await;
    let private = (names(&objects).into_iter())
        .find(|name| name.starts_with("tmp_objdir-t3-checkpoint-"))
        .map(|name| objects.join(name))
        .unwrap();
    let packs = unfinished_packs(&private);
    assert_eq!(packs.len(), 1);
    assert!(std::fs::metadata(&packs[0]).unwrap().len() > 1024 * 1024);

    // An overlapping capture publishes the same large blob while the first still owns an
    // unfinished pack. Its objects and its ref must survive either exit.
    repository.git(&["config", "filter.barrier.clean", "cat"]);
    let concurrent_ref = "refs/t3/checkpoints/concurrent";
    capture(&repository, concurrent_ref).await;
    let concurrent = repository.git(&["rev-parse", concurrent_ref]);
    let shared_packs = names(&objects.join("pack"));
    let shared_pack = shared_packs.iter().find(|name| name.ends_with(".pack"));
    let shared_pack = objects.join("pack").join(shared_pack.unwrap());
    let shared_bytes = std::fs::read(&shared_pack).unwrap();

    end_capture(captured, &barrier, stop).await;

    assert_eq!(names(&objects.join("pack")), shared_packs);
    assert_eq!(std::fs::read(&shared_pack).unwrap(), shared_bytes);
    assert_eq!(repository.git(&["rev-parse", concurrent_ref]), concurrent);
    assert!(!private.exists(), "{:?}", names(&private));
    assert_nothing_left(&repository);
    let other = std::fs::read_to_string(&other_pack).unwrap();
    assert_eq!(other, "owned by another Git operation");
    let is_original = repository.git(&["rev-parse", REF]) == original;
    assert_eq!(is_original, stop != Stop::Success);
    assert_eq!(user_state(&repository), user);
    let media = std::fs::read(repository.path().join("a-media.bin")).unwrap();
    assert!(media == payload);

    capture(&repository, REF).await;
    assert_nothing_left(&repository);
    assert_eq!(
        repository.git(&["rev-parse", &format!("{REF}:a-media.bin")]),
        repository.git(&["hash-object", "a-media.bin"])
    );
    std::fs::remove_file(&other_pack).unwrap();
    repository.git(&["fsck", "--full"]);
}

#[tokio::test]
async fn checkpoint_bulk_staging_cleans_operation_owned_packs_after_interrupt_and_can_retry() {
    bulk_staging_cleans_operation_owned_packs(Stop::Interrupt).await;
}

#[tokio::test]
async fn checkpoint_bulk_staging_cleans_operation_owned_packs_after_timeout_and_can_retry() {
    bulk_staging_cleans_operation_owned_packs(Stop::Timeout).await;
}

#[tokio::test]
async fn checkpoint_bulk_staging_cleans_operation_owned_packs_after_success_and_can_retry() {
    bulk_staging_cleans_operation_owned_packs(Stop::Success).await;
}

/// Not "lfs": a machine-wide git-lfs install sets filter.lfs.process, which wins over clean.
fn use_lfs_filter(repository: &TestRepository, clean: &str) {
    repository.git(&["config", "filter.lfs-standin.clean", clean]);
    repository.git(&["config", "filter.lfs-standin.required", "true"]);
    repository.write(".gitattributes", "*.npz filter=lfs-standin\n");
    repository.write("weights.npz", "large untracked data\n");
}

/// Where git-lfs finds its storage.
const LFS_STORAGE: &str = "s=$(git config --default .git/lfs lfs.storage);";

async fn staging_removes_the_git_lfs_temp_files(stop: Stop) {
    let repository = fixture();
    capture(&repository, REF).await;
    repository.write(".git/lfs/tmp/owned-by-another-git-lfs", "hashing");
    // Like git-lfs clean: copy the content into <lfs.storage>/tmp while hashing. A killed filter
    // strands that copy.
    let barrier = Barrier::new();
    let before = format!("{LFS_STORAGE} mkdir -p \"$s/tmp\"; echo data > \"$s/tmp/$$\";");
    use_lfs_filter(&repository, &barrier.filter(&before));

    let captured = start_capture(&repository);
    barrier.reached().await;
    repository.write(".git/lfs/tmp/started-during-capture", "hashing");
    end_capture(captured, &barrier, stop).await;

    assert_eq!(
        names(&repository.path().join(".git/lfs/tmp")),
        ["owned-by-another-git-lfs", "started-during-capture"]
    );
    assert_nothing_left(&repository);
}

#[tokio::test]
async fn checkpoint_staging_interrupt_removes_the_git_lfs_temp_files_its_clean_filter_wrote() {
    staging_removes_the_git_lfs_temp_files(Stop::Interrupt).await;
}

#[tokio::test]
async fn checkpoint_staging_timeout_removes_the_git_lfs_temp_files_its_clean_filter_wrote() {
    staging_removes_the_git_lfs_temp_files(Stop::Timeout).await;
}

#[tokio::test]
async fn checkpoint_staging_moves_git_lfs_objects_its_clean_filter_wrote_into_lfs_storage() {
    let oid = format!("abcd{}", "0".repeat(60));
    for (configured, storage) in [(None, ".git/lfs"), (Some("../own-lfs"), "own-lfs")] {
        let repository = fixture();
        if let Some(configured) = configured {
            repository.git(&["config", "lfs.storage", configured]);
        }
        // Like git-lfs clean: hash through <lfs.storage>/tmp, then move the copy into objects.
        use_lfs_filter(
            &repository,
            &format!(
                "{LFS_STORAGE} mkdir -p \"$s/tmp\" \"$s/objects/ab/cd\"; cat > \"$s/tmp/$$\"; \
                 mv \"$s/tmp/$$\" \"$s/objects/ab/cd/{oid}\"; echo 'oid sha256:{oid}'"
            ),
        );

        capture(&repository, REF).await;

        let pointer = show(&repository, REF, "weights.npz");
        assert_eq!(pointer, format!("oid sha256:{oid}\n"));
        let object = repository.read(&format!("{storage}/objects/ab/cd/{oid}"));
        assert_eq!(object.as_deref(), Some("large untracked data\n"));
        assert!(!repository.path().join(storage).join("tmp").exists());
    }
}

#[tokio::test]
async fn checkpoint_capture_fails_instead_of_dropping_git_lfs_objects_it_cannot_list() {
    let repository = fixture();
    // A file where git-lfs keeps its objects makes the store unreadable without being absent.
    use_lfs_filter(
        &repository,
        &format!(
            "{LFS_STORAGE} cat > /dev/null; mkdir -p \"$s\"; echo x > \"$s/objects\"; echo pointer"
        ),
    );

    let checkpoints = checkpoints();
    let input = input(&repository.cwd(), REF);
    let error = error_of(checkpoints.capture_checkpoint(&input).await);

    assert_eq!(error["_tag"], "VcsCheckpointStorageError");
    assert_eq!(error["stage"], "publish");
    assert_eq!(repository.git(&["for-each-ref", "refs/t3"]), "");
    assert_nothing_left(&repository);
}

#[tokio::test]
async fn checkpoint_publication_failure_preserves_existing_refs_and_permits_retry() {
    let repository = fixture();
    capture(&repository, REF).await;
    let previous = repository.git(&["show-ref"]);
    repository.write("new.txt", "new checkpoint content\n");
    let mut failing = checkpoints();
    failing.link = Arc::new(|from, to| {
        std::fs::hard_link(from, to)?;
        Err(std::io::ErrorKind::NotADirectory.into())
    });

    let input = input(&repository.cwd(), REF);
    let error = error_of(failing.capture_checkpoint(&input).await);

    assert_eq!(error["_tag"], "VcsCheckpointStorageError");
    assert_eq!(error["stage"], "publish");
    assert_eq!(repository.git(&["show-ref"]), previous);
    assert_nothing_left(&repository);
    capture(&repository, REF).await;
    assert_eq!(
        show(&repository, REF, "new.txt"),
        "new checkpoint content\n"
    );
    repository.git(&["fsck", "--full"]);
}

#[tokio::test]
async fn checkpoint_publication_interrupt_preserves_existing_refs_and_permits_retry() {
    let repository = fixture();
    capture(&repository, REF).await;
    let previous = repository.git(&["show-ref"]);
    repository.write("new.txt", "new checkpoint content\n");
    let (published, mut links) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let mut waiting = checkpoints();
    waiting.link = Arc::new(move |from, to| {
        std::fs::hard_link(from, to)?;
        let _ = published.send(());
        let _ = released.lock().unwrap().recv();
        Ok(())
    });
    let input = input(&repository.cwd(), REF);
    let mut captured = waiting.capture_checkpoint(&input);
    tokio::select! {
        _ = &mut captured => panic!("the links wait"),
        link = links.recv() => link.unwrap(),
    }

    let release = std::thread::spawn(move || drop(release));
    drop(captured);
    release.join().unwrap();

    assert_eq!(repository.git(&["show-ref"]), previous);
    assert_nothing_left(&repository);
    capture(&repository, REF).await;
    assert_eq!(
        show(&repository, REF, "new.txt"),
        "new checkpoint content\n"
    );
    repository.git(&["fsck", "--full"]);
}

#[tokio::test]
async fn checkpoint_publication_falls_back_to_rename_where_hardlinks_are_unavailable() {
    let repository = fixture();
    write_media(&repository, "media.bin");
    let mut unlinked = checkpoints();
    unlinked.link = Arc::new(|_, _| Err(std::io::ErrorKind::PermissionDenied.into()));

    (unlinked.capture_checkpoint(&input(&repository.cwd(), REF)))
        .await
        .unwrap();

    let packs = names(&repository.path().join(".git/objects/pack"));
    assert!(packs.iter().any(|name| name.ends_with(".pack")));
    repository.git(&["rev-parse", "--verify", REF]);
    let counted = repository.git(&["count-objects", "-v"]);
    assert!(
        counted.lines().any(|line| line == "garbage: 0"),
        "{counted}"
    );
    repository.git(&["fsck", "--full"]);
}

#[cfg(unix)] // Windows has no permission bits.
#[tokio::test]
async fn checkpoint_publication_preserves_gits_shared_object_directory_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let repository = TestRepository::new();
    repository.git(&["init", "-q", "--shared=0660"]);
    repository.write("shared.txt", "new shared object\n");
    let blob = repository.git(&["hash-object", "-w", "shared.txt"]);
    let directory = repository.path().join(".git/objects").join(&blob[..2]);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let expected = mode(&directory);
    std::fs::remove_dir_all(&directory).unwrap();

    capture(&repository, REF).await;

    assert_eq!(mode(&directory), expected);
    assert_eq!(expected & 0o060, 0o060);
    repository.git(&["fsck", "--full"]);
}

#[test]
fn private_objects_that_cannot_be_made_answer_the_error_of_node() {
    let folder = tempfile::tempdir().unwrap();
    let missing = folder.path().join("missing");
    let Err(error) = PrivateObjects::create(&missing) else {
        panic!("there is no such folder");
    };

    let error = error.storage_error("/repo", "isolate");

    let path = missing.join("tmp_objdir-t3-checkpoint-");
    assert_eq!(error["_tag"], "VcsCheckpointStorageError");
    assert_eq!(error["stage"], "isolate");
    assert_eq!(error["cause"]["name"], "PlatformError");
    assert_eq!(
        error["cause"]["message"],
        format!(
            "NotFound: FileSystem.makeTempDirectory ({})",
            path.display()
        )
    );
    assert_eq!(error["cause"]["cause"]["name"], "Error");
}

#[cfg(unix)] // Windows has no permission bits.
#[test]
fn the_private_objects_are_for_this_user_only() {
    use std::os::unix::fs::PermissionsExt as _;

    let folder = tempfile::tempdir().unwrap();
    let private = PrivateObjects::create(folder.path()).unwrap();
    let mode = std::fs::metadata(private.path()).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);
    drop(private);
    assert_eq!(names(folder.path()), [""; 0]);
}

async fn object_isolation_supports_linked_worktrees(format: &str) {
    // A separator must remain part of the alternate's path, not split the list.
    let name = match cfg!(windows) {
        true => "repo;space",
        false => "repo:space\"\u{1}",
    };
    let sandbox = tempfile::tempdir().unwrap();
    let object_format = format!("--object-format={format}");
    let repository = TestRepository::at(&sandbox.path().join(name), &[&object_format]);
    stage_and_edit(&repository);
    let linked = sandbox.path().join("linked");
    let linked = linked.to_str().unwrap();
    repository.git(&["worktree", "add", "-q", "-b", "linked", linked]);
    std::fs::write(Path::new(linked).join("untracked.txt"), "linked worktree\n").unwrap();
    let user = user_state(&repository);

    (checkpoints().capture_checkpoint(&input(linked, REF)))
        .await
        .unwrap();

    let untracked = show(&repository, REF, "untracked.txt");
    assert_eq!(untracked, "linked worktree\n");
    assert_eq!(user_state(&repository), user);
    assert_nothing_left(&repository);
    repository.git(&["fsck", "--full"]);
}

#[tokio::test]
async fn checkpoint_object_isolation_supports_linked_worktrees_with_sha1_objects() {
    object_isolation_supports_linked_worktrees("sha1").await;
}

#[tokio::test]
async fn checkpoint_object_isolation_supports_linked_worktrees_with_sha256_objects() {
    object_isolation_supports_linked_worktrees("sha256").await;
}

#[tokio::test]
async fn checkpoint_capture_outside_a_repository_fails_with_the_common_dir_lookup_error() {
    let folder = tempfile::tempdir().unwrap();
    let checkpoints = checkpoints();
    let input = input(folder.path().to_str().unwrap(), REF);
    let error = error_of(checkpoints.capture_checkpoint(&input).await);
    assert_eq!(error["_tag"], "VcsProcessExitError");
    assert_eq!(
        error["operation"],
        "GitVcsDriver.checkpoints.resolveGitCommonDir"
    );
    assert_eq!(error["exitCode"], 128);
}

/// What the turn between two checkpoints changed, from where `resolveTurnStart` says it started.
fn changed_since(repository: &TestRepository, from: &str, to: &str) -> String {
    let parents = repository.git(&["rev-list", "--parents", "-n", "1", to]);
    let start = parents.split_whitespace().nth(2).inspect(|start| {
        let start_parents = repository.git(&["rev-list", "--parents", "-n", "1", start]);
        let from = repository.git(&["rev-parse", &format!("{from}^{{commit}}")]);
        assert_eq!(start_parents.split_whitespace().nth(2), Some(from.trim()));
    });
    repository.git(&["diff", start.unwrap_or(from), to])
}

async fn a_switched_turn_starts_on_the_branch_it_landed_on(committed_before: bool) {
    let repository = TestRepository::new();
    repository.write("README.md", "# test\n");
    repository.commit_all("initial commit");
    let [first, second, third] = ["1", "2", "3"].map(|turn| format!("{REF}/{turn}"));
    let commit_on_a = || repository.git(&["commit", "-q", "-am", "work on a"]);

    repository.git(&["branch", "b"]);
    repository.git(&["checkout", "-q", "-b", "a"]);
    repository.write("a.txt", "a\n");
    repository.write("README.md", "# on a\n");
    repository.git(&["add", "."]);
    if committed_before {
        commit_on_a();
    }
    capture(&repository, &first).await;

    if !committed_before {
        commit_on_a();
    }
    repository.git(&["checkout", "-q", "b"]);
    repository.write("README.md", "# on b\n");
    repository.write("b.txt", "b\n");
    capture_after(&repository, &first, &second).await;

    let switched = changed_since(&repository, &first, &second);
    assert!(!switched.contains("a.txt"), "{switched}");
    assert!(switched.contains("-# test\n+# on b\n"), "{switched}");
    assert!(switched.contains("b/b.txt"), "{switched}");
    // listAuthoredPaths reads commits newer than the start as the turn's own.
    assert_eq!(
        repository.git(&["log", "-1", "--format=%ct", &format!("{second}^2")]),
        repository.git(&["log", "-1", "--format=%ct", &first])
    );

    // A reset also moves HEAD off a commit, and what it removed is the turn's doing.
    repository.commit_all("work on b");
    capture_after(&repository, &first, &second).await;
    repository.git(&["reset", "-q", "--hard", "HEAD~1"]);
    capture_after(&repository, &second, &third).await;
    let reset = changed_since(&repository, &second, &third);
    assert!(reset.contains("--- a/b.txt\n+++ /dev/null"), "{reset}");
}

#[tokio::test]
async fn starts_a_turn_that_switched_branches_from_the_branch_it_landed_on_committed_before() {
    a_switched_turn_starts_on_the_branch_it_landed_on(true).await;
}

#[tokio::test]
async fn starts_a_turn_that_switched_branches_from_the_branch_it_landed_on_committed_during() {
    a_switched_turn_starts_on_the_branch_it_landed_on(false).await;
}

async fn a_turn_that_switched_from_a_clean_folder_starts_where_it_landed(seen_after: bool) {
    let repository = TestRepository::new();
    let at = |seconds, args: &[&str]| git_at(&repository, seconds, args);
    let before = 1_700_000_000;
    repository.write("f.txt", "base\n");
    repository.git(&["add", "."]);
    at(before, &["commit", "-qm", "base"]);
    repository.git(&["branch", "b"]);
    at(before, &["checkout", "-qb", "a"]);
    repository.write("a.txt", "a\n");
    repository.git(&["add", "."]);
    at(before, &["commit", "-qm", "a"]);
    let [first, second] = ["1", "2"].map(|turn| format!("{REF}/{turn}"));
    let mut seen = CaptureHeadInput {
        cwd: repository.cwd(),
        checkpoint_ref: first.clone(),
        head: repository.git(&["rev-parse", "HEAD"]).trim().to_owned(),
        seen_at: None,
    };

    if !seen_after {
        checkpoints().capture_head_checkpoint(&seen).await.unwrap();
    }
    at(1_700_002_000, &["checkout", "-q", "b"]);
    if seen_after {
        seen.seen_at = Some(1_700_001_000);
        checkpoints().capture_head_checkpoint(&seen).await.unwrap();
    }
    repository.write("b.txt", "b\n");
    capture_after(&repository, &first, &second).await;

    let patch = changed_since(&repository, &first, &second);
    assert!(!patch.contains("a.txt"), "{patch}");
    assert!(patch.contains("b/b.txt"), "{patch}");
}

#[tokio::test]
async fn a_turn_that_switched_from_a_clean_folder_starts_where_it_landed_snapshot_before() {
    a_turn_that_switched_from_a_clean_folder_starts_where_it_landed(false).await;
}

#[tokio::test]
async fn a_turn_that_switched_from_a_clean_folder_starts_where_it_landed_snapshot_after() {
    a_turn_that_switched_from_a_clean_folder_starts_where_it_landed(true).await;
}

#[tokio::test]
async fn leaves_nested_checkouts_that_have_their_own_checkpoints_out_of_a_capture() {
    let repository = TestRepository::new();
    repository.write("README.md", "# test\n");
    repository.write(".gitignore", "ignored-clone/\n");
    repository.commit_all("ignore a clone");
    let clones = ["plain-clone", "ignored-clone"].map(|name| {
        let clone = TestRepository::at(&repository.path().join(name), &[]);
        clone.write("README.md", "# test\n");
        clone.commit_all("initial commit");
        clone
    });
    // Captured before the clone was excluded, so this snapshot holds it as a gitlink.
    let [from, to] = ["0", "1"].map(|turn| format!("refs/t3/test/nested/{turn}"));
    capture(&repository, &from).await;
    repository.write("README.md", "# changed\n");
    clones[0].write("README.md", "# clone edit\n");
    clones[0].commit_all("clone commit");
    let mut input = input(&repository.cwd(), &to);
    input.exclude_paths = vec!["plain-clone".to_owned(), "ignored-clone".to_owned()];
    checkpoints().capture_checkpoint(&input).await.unwrap();

    assert_eq!(
        repository.git(&["ls-tree", "-r", "--name-only", &to]),
        ".gitignore\nREADME.md\n"
    );
    assert_eq!(
        repository.git(&["diff", "--name-only", &from, &to]),
        "README.md\nplain-clone\n"
    );
}

#[tokio::test]
async fn leaves_untracked_files_over_the_size_limit_out_of_the_checkpoint() {
    let repository = TestRepository::new();
    repository.write("small.txt", "small\n");
    repository.write("huge.bin", "x".repeat(100));
    let checkpoints = GitCheckpoints::new("git").with_untracked_size_limits(16, 1000);
    let input = input(&repository.cwd(), REF);
    let outcome = checkpoints
        .capture_checkpoint_with_report(&input)
        .await
        .unwrap();
    assert_eq!(outcome.skipped_paths, ["huge.bin"]);
    assert_eq!(
        repository.git(&["ls-tree", "-r", "--name-only", REF]),
        "small.txt\n"
    );
}

#[tokio::test]
async fn leaves_untracked_files_over_the_checkpoint_total_out_of_the_checkpoint() {
    let repository = TestRepository::new();
    repository.write("a.txt", "a".repeat(8));
    repository.write("b.txt", "b".repeat(8));
    let checkpoints = GitCheckpoints::new("git").with_untracked_size_limits(16, 10);
    let outcome = checkpoints
        .capture_checkpoint_with_report(&input(&repository.cwd(), REF))
        .await
        .unwrap();
    assert_eq!(outcome.skipped_paths, ["b.txt"]);
    assert_eq!(
        repository.git(&["ls-tree", "-r", "--name-only", REF]),
        "a.txt\n"
    );
}

/// `git <args>` at `seconds`, so that the reflog and the commits are the same in every run.
fn git_at(repository: &TestRepository, seconds: u32, args: &[&str]) -> String {
    let date = format!("{seconds} +0000");
    let output = std::process::Command::new("git")
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(repository.path())
        .env("GIT_CONFIG_GLOBAL", repository.path().join(".no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs([("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t")])
        .envs([("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t")])
        .envs([("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {error}");
    String::from_utf8(output.stdout).unwrap()
}

/// The expected text is what `captureCheckpoint` of `GitVcsDriver.ts` wrote for the same folder.
/// Running it here would need the installed node_modules of `apps/server`.
#[tokio::test]
async fn writes_the_tree_the_parents_and_the_message_that_node_writes() {
    let repository = TestRepository::new();
    repository.git(&["config", "core.autocrlf", "false"]);
    repository.write("README.md", "readme\n");
    repository.write(".gitignore", "node_modules/\n*.log\n");
    repository.write("src/kept.txt", "kept\n");
    repository.write("src/removed.txt", "removed\n");
    repository.git(&["add", "-A"]);
    git_at(&repository, 1_700_000_000, &["commit", "-qm", "initial"]);
    repository.git(&["branch", "b"]);
    git_at(&repository, 1_700_000_001, &["checkout", "-qb", "a"]);
    repository.write("a.txt", "on a\n");
    repository.git(&["add", "-A"]);
    git_at(&repository, 1_700_000_001, &["commit", "-qm", "a"]);
    repository.write("src/kept.txt", "staged\n");
    repository.git(&["add", "-A"]);
    repository.write("src/kept.txt", "edited\n");
    std::fs::remove_file(repository.path().join("src/removed.txt")).unwrap();
    repository.write("src/caf\u{e9}.txt", "new\n");
    repository.write("debug.log", "ignored\n");
    let [first, second] = ["1", "2"].map(|turn| format!("refs/t3/checkpoints/node/{turn}"));

    capture(&repository, &first).await;
    let captured = repository.git(&["log", "-1", "--format=%T %P%n%B", &first, "--"]);
    let (objects, message) = captured.split_once('\n').unwrap();
    let (tree, head) = objects.split_once(' ').unwrap();
    let args = ["commit-tree", tree, "-p", head, "-m", message.trim_end()];
    // The same checkpoint, made long before the next one.
    let earlier = format!("{first}-earlier");
    let commit = git_at(&repository, 1_700_000_002, &args);
    repository.git(&["update-ref", &earlier, commit.trim()]);
    repository.write("src/kept.txt", "staged\n");
    git_at(&repository, 1_700_000_060, &["checkout", "-q", "b"]);
    repository.write("b.txt", "written in the turn\n");
    capture_after(&repository, &earlier, &second).await;

    let written = |commit: &str| {
        let format = "--format=%T%n%an %ae %cn %ce%n%B";
        repository.git(&["log", "-1", format, commit, "--"])
    };
    let identity = "Ortres t3code@users.noreply.github.com Ortres t3code@users.noreply.github.com";
    assert_eq!(
        written(&first),
        format!(
            "bb3afd6d00025b76bc25163f7aefcc20f7b12f13\n{identity}\n\
             t3 checkpoint ref=refs/t3/checkpoints/node/1\n\nT3-Head-Moved-At: 1700000001 2\n\n"
        )
    );
    assert_eq!(
        written(&second),
        format!(
            "c963dff3a14ddd19116e7f5cb4cba0d5516be74f\n{identity}\n\
             t3 checkpoint ref=refs/t3/checkpoints/node/2\n\nT3-Head-Moved-At: 1700000060 1\n\n"
        )
    );
    assert_eq!(
        written(&format!("{second}^2")),
        format!(
            "ff057f6545a1dfb8c4a622a1e9cfd429e519df31\n{identity}\n\
             t3 checkpoint turn start ref=refs/t3/checkpoints/node/2\n\n"
        )
    );
    let parents = |commit: &str| repository.git(&["log", "-1", "--format=%P", commit, "--"]);
    assert_eq!(
        parents(&first),
        "265c28c6e6914908a4c5b4596f472ae3736b444d\n"
    );
    let start = repository.git(&["rev-parse", &format!("{second}^2")]);
    let landed = "85767fd9813b4ad604605b7c4ade1b8970e7b0c5";
    assert_eq!(parents(&second), format!("{landed} {start}"));
    assert_eq!(parents(start.trim()), format!("{landed} {commit}"));
    // listAuthoredPaths reads commits newer than the start as the turn's own.
    let date = repository.git(&["log", "-1", "--format=%ct", start.trim(), "--"]);
    assert_eq!(date, "1700000002\n");
}

/// Adds `library` as the submodule `lib`.
fn add_submodule(repository: &TestRepository, library: &TestRepository) {
    let library = library.cwd();
    repository.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        &library,
        "lib",
    ]);
    repository.commit_all("initial");
}

#[tokio::test]
async fn a_submodule_that_cannot_be_captured_drops_its_ref_and_not_the_checkpoint() {
    let library = TestRepository::new();
    library.write("file.txt", "library\n");
    library.commit_all("initial");
    let repository = TestRepository::new();
    add_submodule(&repository, &library);
    let lib = |args: &[&str]| {
        let args: Vec<&str> = ["-C", "lib"].iter().chain(args).copied().collect();
        repository.git(&args)
    };
    repository.write("lib/file.txt", "edited\n");
    capture(&repository, REF).await;
    assert_eq!(lib(&["show", &format!("{REF}:file.txt")]), "edited\n");

    lib(&["config", "filter.reject.clean", "false"]);
    lib(&["config", "filter.reject.required", "true"]);
    // `git add` in the parent runs `git status` here, which does not read an untracked file.
    repository.write("lib/.gitattributes", "refused.txt filter=reject\n");
    repository.write("lib/refused.txt", "refused\n");
    repository.write("new.txt", "new\n");
    capture(&repository, REF).await;

    assert_eq!(show(&repository, REF, "new.txt"), "new\n");
    assert_eq!(lib(&["for-each-ref", "refs/t3"]), "");
}

/// A Git that notes the commands it is asked for, with the index of each.
#[cfg(unix)] // A script cannot stand in for git on Windows.
mod with_a_script_as_git {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::test_program::write_program;

    struct Script {
        folder: tempfile::TempDir,
    }

    impl Script {
        /// Runs `body` with `$command`, `$log` (its folder) and the arguments of Git.
        fn new(body: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let log = folder.path().display();
            let script = format!(
                r#"#!/bin/sh
log='{log}'
name() {{ while [ "$1" = -c ] || [ "$1" = -C ]; do shift 2; done; echo "$1"; }}
command=$(name "$@")
echo "$command" >> "$log/commands"
[ -z "$GIT_INDEX_FILE" ] || echo "$GIT_INDEX_FILE" >> "$log/indexes"
{body}
exec git "$@"
"#
            );
            write_program(folder.path().join("git"), script);
            Self { folder }
        }

        fn checkpoints(&self) -> GitCheckpoints {
            let git = self.folder.path().join("git");
            let mut checkpoints = GitCheckpoints::new(git.to_str().unwrap());
            // After a staging that took 100 ms or more, a capture asks Git for the new files too.
            checkpoints.now_ms = Box::new(|| 0);
            checkpoints
        }

        fn lines(&self, name: &str) -> Vec<String> {
            let lines = std::fs::read_to_string(self.folder.path().join(name));
            (lines.unwrap_or_default().lines())
                .map(str::to_owned)
                .collect()
        }

        /// The scratch indexes, without the name that no index has.
        fn indexes(&self) -> Vec<String> {
            let mut indexes = self.lines("indexes");
            indexes.retain(|index| !index.ends_with(".none"));
            indexes.sort();
            indexes.dedup();
            indexes
        }
    }

    #[tokio::test]
    async fn checkpoint_capture_reads_the_repository_with_one_rev_parse() {
        for committed in [true, false] {
            let repository = TestRepository::new();
            match committed {
                true => stage_and_edit(&repository),
                false => repository.write("file.txt", "unstaged\n"),
            }
            let script = Script::new("");

            (script.checkpoints())
                .capture_checkpoint(&input(&repository.cwd(), REF))
                .await
                .unwrap();

            let expected: &[&str] = match committed {
                true => &[
                    "rev-parse",
                    "log",
                    "config",
                    "read-tree",
                    "ls-files",
                    // The ignored staged files, and the untracked ones over the size limit.
                    "ls-files",
                    "ls-files",
                    "add",
                    "write-tree",
                    "commit-tree",
                    "update-ref",
                ],
                false => &[
                    "rev-parse",
                    "config",
                    "ls-files",
                    "ls-files",
                    "add",
                    "write-tree",
                    "commit-tree",
                    "update-ref",
                ],
            };
            assert_eq!(script.lines("commands"), expected);
            assert_eq!(show(&repository, REF, "file.txt"), "unstaged\n");
            let parents = repository.git(&["log", "-1", "--format=%P", REF]);
            match committed {
                true => assert_eq!(parents, repository.git(&["rev-parse", "HEAD"])),
                false => assert_eq!(parents, "\n"),
            }
        }
    }

    #[tokio::test]
    async fn checkpoint_capture_handles_a_repository_path_containing_a_newline() {
        let sandbox = tempfile::tempdir().unwrap();
        let repository = TestRepository::at(&sandbox.path().join("new\nline"), &[]);
        stage_and_edit(&repository);
        let user = user_state(&repository);
        let script = Script::new("");

        (script.checkpoints())
            .capture_checkpoint(&input(&repository.cwd(), REF))
            .await
            .unwrap();

        assert_eq!(
            script.lines("commands"),
            [
                "rev-parse",
                "rev-parse",
                "rev-parse",
                "config",
                "rev-parse",
                "read-tree",
                "ls-files",
                "ls-files",
                "ls-files",
                "add",
                "write-tree",
                "commit-tree",
                "update-ref",
                // Without a parsed top level, capture cannot rule out submodules.
                "submodule",
            ]
        );
        assert_eq!(show(&repository, REF, "file.txt"), "unstaged\n");
        assert_eq!(user_state(&repository), user);
        assert_nothing_left(&repository);
    }

    #[tokio::test]
    async fn checkpoint_capture_keeps_whitespace_at_the_end_of_git_paths() {
        let library = TestRepository::new();
        library.commit_all("initial");
        // The newline name takes the per-path fallback; the other takes the one-spawn answer.
        for name in ["repo ", "multi\nline "] {
            let sandbox = tempfile::tempdir().unwrap();
            let git_dir = sandbox.path().join(format!("{} git ", name.trim()));
            let git_dir = format!("--separate-git-dir={}", git_dir.display());
            let repository = TestRepository::at(&sandbox.path().join(name), &[&git_dir]);
            add_submodule(&repository, &library);
            repository.write("dirty.txt", "pending\n");
            repository.write("lib/dirty.txt", "nested\n");

            capture(&repository, REF).await;

            assert_eq!(show(&repository, REF, "dirty.txt"), "pending\n");
            assert_eq!(
                repository.git(&["-C", "lib", "show", &format!("{REF}:dirty.txt")]),
                "nested\n"
            );
        }
    }

    #[tokio::test]
    async fn checkpoint_capture_writes_its_index_into_the_real_git_dir_when_cwd_is_a_symlink() {
        let sandbox = tempfile::tempdir().unwrap();
        // Git returns ../../.git from the target; resolving it against the link reaches the decoy.
        let _decoy = TestRepository::at(sandbox.path(), &[]);
        let repository = TestRepository::at(&sandbox.path().join("repo"), &[]);
        stage_and_edit(&repository);
        repository.write("sub/dir/nested.txt", "from-link\n");
        let link = sandbox.path().join("nest/link");
        std::fs::create_dir(sandbox.path().join("nest")).unwrap();
        std::os::unix::fs::symlink(repository.path().join("sub/dir"), &link).unwrap();
        let script = Script::new("");

        (script.checkpoints())
            .capture_checkpoint(&input(link.to_str().unwrap(), REF))
            .await
            .unwrap();

        let indexes = script.indexes();
        assert_eq!(indexes.len(), 1);
        let folder = Path::new(&indexes[0]).parent().unwrap();
        assert_eq!(
            folder.canonicalize().unwrap(),
            repository.path().join(".git").canonicalize().unwrap()
        );
        let nested = show(&repository, REF, "sub/dir/nested.txt");
        assert_eq!(nested, "from-link\n");
    }

    /// Another writer holds the lock that `phase` needs while its first run goes on.
    async fn handles_a_lock(phase: &str, nested_recovery: bool, expire_recovery: bool) {
        let repository = fixture();
        if nested_recovery {
            repository.git(&["init", "-q", "empty"]);
        }
        let user = user_state(&repository);
        let ref_lock = repository.path().join(format!(".git/{REF}.lock"));
        let lock = match phase {
            "add" => "$GIT_INDEX_FILE.lock".to_owned(),
            _ => ref_lock.display().to_string(),
        };
        // Only the staging of the recovery excludes a folder.
        let is_raced = match (phase, nested_recovery) {
            ("add", true) => "case \"$*\" in *':(exclude,literal)'*) true;; *) false;; esac",
            _ => "true",
        };
        let stay = match expire_recovery {
            true => ": > \"$log/reached\"; while [ -e \"$log/git\" ]; do sleep 0.02; done",
            false => "",
        };
        let script = Script::new(&format!(
            r#"case "$*" in *' --others '*) echo x >> "$log/discoveries";; esac
if [ "$command" = {phase} ] && {is_raced}; then
  echo x >> "$log/attempts"
  if [ ! -e "$log/raced" ]; then
    : > "$log/raced"
    mkdir -p "$(dirname "{lock}")"
    echo 'concurrent ref writer' > "{lock}"
    git "$@"
    code=$?
    rm "{lock}"
    {stay}
    exit $code
  fi
fi"#
        ));
        let checkpoints = script.checkpoints();
        let input = input(&repository.cwd(), REF);
        let mut captured = checkpoints.capture_checkpoint(&input);
        if expire_recovery {
            let reached = script.folder.path().join("reached");
            let reached = async {
                while !reached.exists() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            };
            tokio::select! {
                _ = &mut captured => panic!("the recovery waits"),
                () = reached => {}
            }
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::time::resume();
            // The answer is why staging failed, not that the recovery took too long.
            let error = error_of(captured.await);
            assert_eq!(error["_tag"], "VcsProcessExitError");
            assert_eq!(error["exitCode"], 128);
        } else {
            captured.await.unwrap();
        }

        let count = |name: &str| script.lines(name).len();
        assert_eq!(count("attempts"), if expire_recovery { 1 } else { 2 });
        // Every capture lists the untracked files once for their sizes.
        assert_eq!(count("discoveries"), 1 + usize::from(nested_recovery));
        assert_eq!(script.indexes().len(), 1);
        let refs = repository.git(&["for-each-ref", "refs/t3"]);
        assert_eq!(refs.is_empty(), expire_recovery);
        assert_nothing_left(&repository);
        assert_eq!(user_state(&repository), user);
    }

    #[tokio::test]
    async fn checkpoint_handles_an_add_lock() {
        handles_a_lock("add", false, false).await;
    }

    #[tokio::test]
    async fn checkpoint_handles_an_update_ref_lock() {
        handles_a_lock("update-ref", false, false).await;
    }

    #[tokio::test]
    async fn checkpoint_handles_an_update_ref_lock_with_nested_recovery() {
        handles_a_lock("update-ref", true, false).await;
    }

    #[tokio::test]
    async fn checkpoint_handles_an_add_lock_with_nested_recovery() {
        handles_a_lock("add", true, false).await;
    }

    #[tokio::test]
    async fn checkpoint_handles_an_add_lock_with_an_expired_recovery() {
        handles_a_lock("add", true, true).await;
    }

    #[tokio::test]
    async fn a_branch_switch_landing_after_the_snapshot_belongs_to_the_next_checkpoint() {
        let repository = TestRepository::new();
        repository.write("f.txt", "A\n");
        repository.commit_all("a");
        repository.git(&["checkout", "-q", "-b", "b"]);
        repository.write("f.txt", "B\n");
        repository.commit_all("b");
        repository.git(&["checkout", "-q", "main"]);
        let [first, second, third] = ["1", "2", "3"].map(|turn| format!("{REF}/{turn}"));
        let raced = Script::new(
            r#"if [ "$command" = write-tree ]; then
  git "$@" || exit
  unset GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_QUARANTINE_PATH GIT_ALTERNATE_OBJECT_DIRECTORIES
  exec git "$1" "$2" checkout -q b
fi"#,
        );

        capture(&repository, &first).await;
        let mut input = input(&repository.cwd(), &second);
        input.previous_checkpoint_ref = Some(first.clone());
        (raced.checkpoints().capture_checkpoint(&input))
            .await
            .unwrap();
        capture_after(&repository, &second, &third).await;

        assert_eq!(repository.git(&["symbolic-ref", "HEAD"]), "refs/heads/b\n");
        assert_eq!(show(&repository, &second, "f.txt"), "A\n");
        assert_eq!(show(&repository, &third, "f.txt"), "B\n");
        assert_eq!(changed_since(&repository, &first, &second), "");
        assert_eq!(changed_since(&repository, &second, &third), "");
    }
}
