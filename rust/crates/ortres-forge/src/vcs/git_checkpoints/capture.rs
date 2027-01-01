//! `captureCheckpoint` around the staging: the private object store, the checkpoint commit, its ref
//! and the submodules.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::git_patch_path::quote_git_patch_path;
use ortres_shared::js_text::js_trim;
use serde_json::Value;
use tempfile::TempDir;

use super::clean_head::CHECKPOINT_IDENTITY;
use super::file_work::off_thread;
use super::publish::{FileError, list_lfs_objects, move_lfs_objects, publish_objects};
use super::repository::{CaptureRepository, DURABLE_WRITE, INDEX_CONFIG, excluded_pathspecs};
use super::run::{Output, Run, exit_failure};
use super::turn_start::{HeadMove, checkpoint_message, head_mark};
use super::{CAPTURE_OPERATION, Capture, CaptureInput, CaptureOutcome, GitCheckpoints};
use crate::vcs_process::{git_config_env, host_environment};

/// The object store of one capture, so that cleaning up cannot remove objects of another Git
/// writer. It goes with the capture, also when that is dropped: the drop of a run ends its Git
/// first.
struct PrivateObjects(Option<TempDir>);

const PRIVATE_OBJECTS_PREFIX: &str = "tmp_objdir-t3-checkpoint-";
const SCRATCH_REMOVE_RETRIES: u32 = 4;
const SCRATCH_REMOVE_PAUSE: Duration = Duration::from_millis(50);

/// A killed Git's handles outlive it for a moment on Windows: access denied, or 32,
/// `ERROR_SHARING_VIOLATION`.
fn is_held_scratch(error: &io::Error) -> bool {
    cfg!(windows)
        && (error.kind() == io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(32))
}

impl PrivateObjects {
    fn create(shared_objects: &Path) -> Result<Self, FileError> {
        let mut folder = tempfile::Builder::new();
        folder.prefix(PRIVATE_OBJECTS_PREFIX);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            folder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let path = shared_objects.join(PRIVATE_OBJECTS_PREFIX);
        (folder.tempdir_in(shared_objects))
            .map(|folder| Self(Some(folder)))
            .map_err(FileError::of("makeTempDirectory", &path))
    }

    fn path(&self) -> &Path {
        self.0.as_ref().map_or(Path::new(""), TempDir::path)
    }
}

impl Drop for PrivateObjects {
    fn drop(&mut self) {
        let Some(folder) = self.0.take() else {
            return;
        };
        let path = folder.path().to_owned();
        let mut error = match folder.close() {
            Ok(()) => return,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => error,
        };
        if is_held_scratch(&error) {
            for attempt in 1..=SCRATCH_REMOVE_RETRIES {
                std::thread::sleep(SCRATCH_REMOVE_PAUSE * attempt);
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => return,
                    Err(next) if next.kind() == io::ErrorKind::NotFound => return,
                    Err(next) => {
                        error = next;
                        if !is_held_scratch(&error) {
                            break;
                        }
                    }
                }
            }
        }
        tracing::warn!(%error, "Could not remove private checkpoint objects");
    }
}

/// `cleanupTempIndex`. [`Self::remove`] ends a capture; the drop is for one that is cut off.
struct ScratchIndex(Option<String>);

impl ScratchIndex {
    async fn remove(mut self) {
        if let Some(index) = self.0.take() {
            let _ = off_thread(move || remove_scratch_index(&index)).await;
        }
    }
}

impl Drop for ScratchIndex {
    fn drop(&mut self) {
        if let Some(index) = self.0.take() {
            remove_scratch_index(&index);
        }
    }
}

/// Blocks its thread for about a second while Windows still holds a file.
fn remove_scratch_index(index: &str) {
    for path in [index.to_owned(), format!("{index}.lock")] {
        let mut retries = 20;
        while let Err(error) = std::fs::remove_file(&path) {
            if !is_held_scratch(&error) || retries == 0 {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(%error, path, "Could not remove a temporary checkpoint index");
                }
                break;
            }
            retries -= 1;
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// What a capture knows when it starts to look at the folder.
struct Start<'a> {
    input: &'a CaptureInput,
    repository: &'a CaptureRepository,
    exclusion_pathspecs: Vec<String>,
    head_moves: Vec<HeadMove>,
    head_mark: Option<String>,
    started_at: i64,
}

/// Git ended well and named no object.
fn empty_oid(cwd: &str, command: &str, detail: &str) -> Value {
    exit_failure(CAPTURE_OPERATION, command, cwd, 0, detail)
}

impl GitCheckpoints {
    /// `captureCheckpoint`.
    pub fn capture_checkpoint<'a>(
        &'a self,
        input: &'a CaptureInput,
    ) -> BoxFuture<'a, Result<(), Value>> {
        async move { self.capture_checkpoint_with_report(input).await.map(drop) }.boxed()
    }

    /// `captureCheckpoint`, also naming the untracked paths its size limit left out.
    pub fn capture_checkpoint_with_report<'a>(
        &'a self,
        input: &'a CaptureInput,
    ) -> BoxFuture<'a, Result<CaptureOutcome, Value>> {
        async move {
            // git add rejects a pathspec naming an ignored folder, and skips that folder anyway.
            let exclude_paths = match input.exclude_paths.as_slice() {
                [] => Vec::new(),
                paths => self.filter_ignored_paths(&input.cwd, paths).await?,
            };
            let repository = self.capture_repository(&input.cwd).await?;
            // Read before the snapshot and pinned to the same HEAD: a switch that lands while files
            // are being staged then belongs to the next checkpoint instead of being applied to this
            // one.
            let (head_moves, head_mark) = match &repository.head {
                Some(head) => {
                    let moves = self.read_head_moves(&input.cwd).await;
                    let mark = head_mark(&moves, head);
                    (moves, mark)
                }
                None => (Vec::new(), None),
            };
            let start = Start {
                input,
                repository: &repository,
                exclusion_pathspecs: excluded_pathspecs(&exclude_paths),
                head_moves,
                head_mark,
                started_at: (self.now_ms)(),
            };
            let shared_objects = Path::new(&repository.git_common_dir).join("objects");
            let private_objects = PrivateObjects::create(&shared_objects)
                .map_err(|error| error.storage_error(&input.cwd, "isolate"))?;
            let captured =
                (self.capture_folder(start, &shared_objects, private_objects.path())).await;
            if captured.is_ok() {
                self.capture_submodules(input, &repository).await;
            }
            let _ = off_thread(move || drop(private_objects)).await;
            captured
        }
        .boxed()
    }

    async fn capture_folder(
        &self,
        start: Start<'_>,
        shared_objects: &Path,
        private_objects: &Path,
    ) -> Result<CaptureOutcome, Value> {
        let Start {
            input,
            repository,
            exclusion_pathspecs,
            head_moves,
            head_mark,
            started_at,
        } = start;
        let id = uuid::Uuid::new_v4().to_string();
        let common_dir = Path::new(&repository.git_common_dir);
        let index = (common_dir.join(format!("t3-checkpoint-index-{started_at}-{id}")))
            .to_string_lossy()
            .into_owned();
        // git-lfs's clean filter copies each file into <lfs.storage>/tmp while hashing it and
        // strands that copy when killed. Give it storage that is removed with the capture's private
        // objects.
        let private_lfs = private_objects.join("lfs");
        let capture = Capture {
            checkpoints: self,
            input,
            repository,
            exclusion_pathspecs,
            env: self.commit_env(&index, shared_objects, private_objects, &private_lfs),
            index: index.clone(),
        };
        let scratch_index = ScratchIndex(Some(index));

        let captured = async {
            let staged = capture.stage().await?;
            let tree = capture.write_tree().await?;
            if tree.is_empty() {
                return Err::<CaptureOutcome, Value>(empty_oid(
                    &input.cwd,
                    "git write-tree",
                    "git write-tree returned an empty tree oid.",
                ));
            }
            let turn_start = match (&head_mark, &input.previous_checkpoint_ref) {
                (Some(_), Some(previous)) => capture.turn_start(previous, &head_moves).await,
                _ => None,
            };
            let commit = capture
                .commit_checkpoint(
                    &tree,
                    turn_start.as_deref(),
                    head_mark.as_deref(),
                    &staged.skipped_paths,
                )
                .await?;
            if commit.is_empty() {
                return Err::<CaptureOutcome, Value>(empty_oid(
                    &input.cwd,
                    "git commit-tree",
                    "git commit-tree returned an empty commit oid.",
                ));
            }

            self.publish_lfs(&input.cwd, common_dir, &private_lfs.join("objects"), &id)
                .await?;
            (publish_objects(private_objects, shared_objects, self.link.clone()).await)
                .map_err(|error| error.storage_error(&input.cwd, "publish"))?;

            let mut args = DURABLE_WRITE.to_vec();
            args.extend(["update-ref", &input.checkpoint_ref, &commit]);
            self.execute(Run::new(CAPTURE_OPERATION, &input.cwd, &args))
                .await?;
            capture.remember_untracked(&staged, &tree, started_at).await;
            Ok(CaptureOutcome {
                skipped_paths: staged.skipped_paths,
            })
        }
        .await;
        scratch_index.remove().await;
        captured
    }

    /// `commitEnv`. The user's repository is only read: new objects go to the private store.
    fn commit_env(
        &self,
        index: &str,
        shared_objects: &Path,
        private_objects: &Path,
        private_lfs: &Path,
    ) -> Vec<(String, String)> {
        let private_objects = private_objects.to_string_lossy();
        // Git accepts C-quoted alternate paths, including path-list separators.
        let quoted = quote_git_patch_path(&shared_objects.to_string_lossy());
        let alternates = match quoted.starts_with('"') {
            true => quoted,
            false => format!("\"{quoted}\""),
        };
        let mut env: Vec<(String, String)> = [
            ("GIT_INDEX_FILE", index),
            ("GIT_OBJECT_DIRECTORY", &private_objects),
            // A filter must not publish refs that depend on our disposable store.
            ("GIT_QUARANTINE_PATH", &private_objects),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", &alternates),
        ]
        .into_iter()
        .chain(CHECKPOINT_IDENTITY)
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        // Any command on the scratch index can run the clean filter, not just add.
        let lfs = git_config_env(
            &host_environment(),
            "lfs.storage",
            &private_lfs.to_string_lossy(),
            self.platform,
        );
        env.extend(lfs.into_iter().map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        }));
        env
    }

    /// `publishLfsObjects`.
    async fn publish_lfs(
        &self,
        cwd: &str,
        common_dir: &Path,
        source: &Path,
        id: &str,
    ) -> Result<(), Value> {
        let failed = |error: FileError| error.storage_error(cwd, "publish");
        let objects = list_lfs_objects(source).await.map_err(failed)?;
        if objects.is_empty() {
            return Ok(());
        }
        let mut run = Run::new(CAPTURE_OPERATION, cwd, &["config", "--get", "lfs.storage"]);
        run.allow_non_zero_exit = true;
        let configured = self.execute(run).await?.text();
        // git-lfs resolves a relative lfs.storage against the common Git directory.
        let storage: PathBuf = match js_trim(&configured) {
            "" => common_dir.join("lfs"),
            storage => common_dir.join(storage),
        };
        move_lfs_objects(objects, source, storage.join("objects"), id.to_owned())
            .await
            .map_err(failed)
    }

    /// The tree records only each submodule's HEAD, so submodules keep their own ref. What fails
    /// here does not fail the checkpoint.
    async fn capture_submodules(&self, input: &CaptureInput, repository: &CaptureRepository) {
        let has_submodules = repository.top_level.as_ref().is_none_or(|top_level| {
            (Path::new(top_level).join(".gitmodules").try_exists()).unwrap_or(true)
        });
        if !has_submodules {
            return;
        }
        let submodules = match self.list_submodules(&input.cwd).await {
            Ok(submodules) => submodules,
            Err(cause) => {
                tracing::warn!(cwd = %input.cwd, %cause, "submodule checkpoint capture failed");
                return;
            }
        };
        for cwd in submodules {
            let submodule = CaptureInput {
                cwd,
                checkpoint_ref: input.checkpoint_ref.clone(),
                ..CaptureInput::default()
            };
            let Err(cause) = self.capture_checkpoint(&submodule).await else {
                continue;
            };
            let cwd = &submodule.cwd;
            tracing::warn!(%cwd, %cause, "submodule checkpoint capture failed");
            // A submodule that cannot be captured drops its ref, so restore leaves it alone.
            let refs = std::slice::from_ref(&submodule.checkpoint_ref);
            let _ = self.delete_checkpoint_refs(cwd, refs).await;
        }
    }
}

impl Capture<'_> {
    /// Runs `git <args>` on the scratch index and the private objects.
    pub(super) async fn git(&self, args: &[&str]) -> Result<Output, Value> {
        let mut run = Run::new(CAPTURE_OPERATION, &self.input.cwd, args);
        run.env = &self.env;
        self.checkpoints.execute(run).await
    }

    /// The tree of what the scratch index holds; empty when Git names none.
    pub(super) async fn write_tree(&self) -> Result<String, Value> {
        let mut args = INDEX_CONFIG.to_vec();
        args.extend(DURABLE_WRITE);
        args.push("write-tree");
        Ok(js_trim(&self.git(&args).await?.text()).to_owned())
    }

    async fn commit_checkpoint(
        &self,
        tree: &str,
        turn_start: Option<&str>,
        head_mark: Option<&str>,
        skipped_paths: &[String],
    ) -> Result<String, Value> {
        let message = checkpoint_message(&self.input.checkpoint_ref, head_mark, skipped_paths);
        let mut args = DURABLE_WRITE.to_vec();
        args.extend(["commit-tree", tree]);
        // HEAD is the first parent so listAuthoredPaths can see how HEAD moved between checkpoints.
        if self.repository.head_exists {
            args.extend(["-p", self.repository.head.as_deref().unwrap_or("HEAD")]);
        }
        if let Some(turn_start) = turn_start {
            args.extend(["-p", turn_start]);
        }
        args.extend(["-m", &message]);
        Ok(js_trim(&self.git(&args).await?.text()).to_owned())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "capture_tests.rs"]
mod tests;
