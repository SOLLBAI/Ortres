//! `restoreCheckpoint`, `hasCheckpointRef` and `deleteCheckpointRefs`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::repository::{LONG_PATHS, excluded_pathspecs, stderr_or};
use super::run::{Run, exit_failure};
use super::turn_start::SKIPPED_PATHS_TRAILER;
use super::{GitCheckpoints, RestoreInput};
use crate::git::{command, succeeds_within};
use crate::vcs_process::{DEFAULT_TIMEOUT, host_environment, server_git_env};

const RESTORE_OPERATION: &str = "GitVcsDriver.checkpoints.restoreCheckpoint";
const DELETE_OPERATION: &str = "GitVcsDriver.checkpoints.deleteCheckpointRefs";

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn some_line_starts_with(text: &str, start: &str) -> bool {
    text.lines().any(|line| line.starts_with(start))
}

/// Whether `git clean` removed something and may have uncovered more. Not when it removed the
/// folder itself, as Windows lets it: then it went with everything in it, and once it is made again
/// Git would only remove it again.
fn may_uncover_more(cleaned: &str) -> bool {
    (cleaned.lines())
        .filter_map(|line| line.strip_prefix("Removing "))
        .any(|path| path != "./")
}

/// The files that `ls-files -v -z` tells as skip-worktree, one `S <path>` or `s <path>` after the
/// other. The index can be huge, so only those records are kept.
#[derive(Default)]
struct SkippedFiles {
    /// The start of a record whose end has not come yet; empty for one that is left out.
    record: Vec<u8>,
    in_record: bool,
    is_kept: bool,
    paths: Vec<Vec<u8>>,
}

impl SkippedFiles {
    fn read(&mut self, chunk: &[u8]) {
        for (index, part) in chunk.split(|byte| *byte == 0).enumerate() {
            if index > 0 {
                self.end_record();
            }
            let Some(first) = part.first() else {
                continue;
            };
            if !self.in_record {
                self.in_record = true;
                self.is_kept = matches!(first, b'S' | b's');
            }
            if self.is_kept {
                self.record.extend_from_slice(part);
            }
        }
    }

    fn end_record(&mut self) {
        let record = std::mem::take(&mut self.record);
        self.in_record = false;
        // Sparse directory entries are exclusions.
        if let Some(path) = record.get(2..).filter(|path| !path.ends_with(b"/")) {
            self.paths.push(path.to_vec());
        }
    }
}

/// Resets the index of a restore that is dropped after its Git changed something: the folder's
/// files and the index must not tell different stories. It has to outlive the Git of the restore.
struct ResetWhenDropped<'a> {
    checkpoints: &'a GitCheckpoints,
    cwd: &'a str,
    scope: &'a [String],
    mutation_started: AtomicBool,
}

impl Drop for ResetWhenDropped<'_> {
    fn drop(&mut self) {
        if !*self.mutation_started.get_mut() {
            return;
        }
        // Nothing can wait for a permit here. This Git takes the place of the one that just ended.
        let _permit = self.checkpoints.processes.try_acquire();
        let _ = std::fs::create_dir_all(self.cwd);
        let reset = reset_args(self.scope);
        let args: Vec<&str> = (["-C", self.cwd].into_iter())
            .chain(reset.iter().map(String::as_str))
            .collect();
        let env = server_git_env(&host_environment(), &[], self.checkpoints.platform);
        let mut git = command(&self.checkpoints.git, &args, false);
        git.env_clear().envs(env);
        succeeds_within(git.into_std(), DEFAULT_TIMEOUT);
    }
}

fn reset_args(scope: &[String]) -> Vec<String> {
    [
        owned(LONG_PATHS),
        owned(&["reset", "--quiet", "--"]),
        scope.to_vec(),
    ]
    .concat()
}

impl GitCheckpoints {
    /// `hasCheckpointRef`.
    pub async fn has_checkpoint_ref(&self, cwd: &str, checkpoint_ref: &str) -> Result<bool, Value> {
        let commit = self.resolve_checkpoint_commit(cwd, checkpoint_ref).await?;
        Ok(commit.is_some())
    }

    /// `restoreCheckpoint`. `false`: there is no such checkpoint.
    ///
    /// Dropping it ends the Git it is in, and resets the index if one has changed the folder,
    /// before the drop returns. That blocks the thread, for up to a minute.
    pub fn restore_checkpoint<'a>(
        &'a self,
        input: &'a RestoreInput,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        async move {
            let cwd = input.cwd.as_str();
            let mut commit = (self.resolve_checkpoint_commit(cwd, &input.checkpoint_ref)).await?;
            let is_checkpoint = commit.is_some();
            if commit.is_none() && input.fallback_to_head {
                commit = self.resolve_head_commit(cwd).await?;
            }
            let Some(commit) = commit else {
                return Ok(false);
            };
            // Folders with checkpoints of their own are another restore's to change, and files the
            // capture left out for their size stay where they are.
            let skipped_paths = self.skipped_paths(cwd, &commit).await;
            let scope = [
                owned(&["."]),
                excluded_pathspecs(&input.exclude_paths),
                excluded_pathspecs(&skipped_paths),
            ]
            .concat();
            let mut reset = ResetWhenDropped {
                checkpoints: self,
                cwd,
                scope: &scope,
                mutation_started: AtomicBool::new(false),
            };
            let restored = async {
                self.restore_folder(cwd, &commit, &scope, &reset.mutation_started, is_checkpoint)
                    .await?;
                self.restore_submodules(cwd, &input.checkpoint_ref).await;
                Ok(true)
            };
            let restored = restored.await;
            *reset.mutation_started.get_mut() = false;
            restored
        }
        .boxed()
    }

    /// The untracked paths a checkpoint's capture left out for their size.
    async fn skipped_paths(&self, cwd: &str, commit: &str) -> Vec<String> {
        let args = [
            "-c",
            "log.showSignature=false",
            "log",
            "--no-walk",
            "--format=%B",
            commit,
            "--",
        ];
        let mut run = Run::new(RESTORE_OPERATION, cwd, &args);
        run.allow_non_zero_exit = true;
        let Ok(output) = self.execute(run).await else {
            return Vec::new();
        };
        if output.exit_code != 0 {
            return Vec::new();
        }
        output
            .text()
            .lines()
            .find_map(|line| {
                line.strip_prefix(SKIPPED_PATHS_TRAILER)?
                    .strip_prefix(": ")
                    .and_then(|paths| serde_json::from_str::<Vec<String>>(paths).ok())
            })
            .unwrap_or_default()
    }

    async fn restore_folder(
        &self,
        cwd: &str,
        commit: &str,
        scope: &[String],
        mutation_started: &AtomicBool,
        is_checkpoint: bool,
    ) -> Result<(), Value> {
        // Queued commands preserve user staging.
        let on_spawn = || mutation_started.store(true, Ordering::Relaxed);
        let run = |args: &[&str]| {
            let mut run = Run::new(RESTORE_OPERATION, cwd, args);
            run.args.extend_from_slice(scope);
            run
        };

        let with_tree = format!("--with-tree={commit}");
        let tracked = run(&["ls-files", "--cached", &with_tree, "-z", "--"]);
        let tracked = self.execute(tracked).await?;
        // An empty index and checkpoint have nothing for git restore's pathspec to match.
        if !tracked.stdout.is_empty() {
            let args = ["config", "--bool", "core.sparseCheckout"];
            let sparse = self.execute(Run {
                allow_non_zero_exit: true,
                ..Run::new(RESTORE_OPERATION, cwd, &args)
            });
            let is_sparse = js_trim(&sparse.await?.text()) == "true";
            // `git restore` deletes indexed files the checkpoint lacks, even an ignored file from
            // before the turn that the turn staged. Untracking those first leaves them on disk like
            // any ignored file. A new .gitignore must still go, and a path the checkpoint deleted
            // was tracked before, so the turn wrote it again. A failed listing stops the restore.
            let added = self
                .execute(run(&[
                    "-c",
                    "core.quotePath=true",
                    "-c",
                    "diff.relative=false",
                    "diff-index",
                    "--cached",
                    "--name-only",
                    "--diff-filter=A",
                    commit,
                    "--",
                ]))
                .await?;
            let added = added.text();
            if !added.trim().is_empty() {
                let ignored = self
                    .execute(run(&[
                        "-c",
                        "core.quotePath=true",
                        "ls-files",
                        "--cached",
                        "--ignored",
                        "--exclude-standard",
                        "--full-name",
                        "--",
                    ]))
                    .await?;
                let ignored: HashSet<String> = ignored.text().lines().map(str::to_owned).collect();
                let mut staged_ignored: HashSet<String> = (added.lines())
                    .map(str::to_owned)
                    .filter(|path| !path.is_empty())
                    .filter(|path| ignored.contains(path) && !is_git_metadata(path))
                    .collect();
                if is_checkpoint && !staged_ignored.is_empty() {
                    let deleted = self
                        .execute(Run::new(
                            RESTORE_OPERATION,
                            cwd,
                            &[
                                "-c",
                                "core.quotePath=true",
                                "-c",
                                "diff.relative=false",
                                "-c",
                                "log.showSignature=false",
                                "log",
                                "--no-walk",
                                "--format=",
                                "--first-parent",
                                "-m",
                                "--no-renames",
                                "--name-only",
                                "--diff-filter=D",
                                commit,
                            ],
                        ))
                        .await?;
                    let deleted = deleted.text();
                    for path in deleted.lines() {
                        staged_ignored.remove(path);
                    }
                }
                if !staged_ignored.is_empty() {
                    let zeros = "0".repeat(commit.len());
                    let mut paths: Vec<&str> = staged_ignored.iter().map(String::as_str).collect();
                    paths.sort_unstable();
                    let stdin: String = (paths.into_iter())
                        .map(|path| format!("0 {zeros}\t{path}\n"))
                        .collect();
                    let args = [LONG_PATHS, &["update-index", "--index-info"]].concat();
                    self.execute(Run {
                        stdin: Some(stdin.into_bytes()),
                        on_spawn: Some(&on_spawn),
                        ..Run::new(RESTORE_OPERATION, cwd, &args)
                    })
                    .await?;
                }
            }
            let restore = [
                LONG_PATHS,
                &["restore", "--source", commit, "--worktree", "--staged"],
            ]
            .concat();
            // restore leaves skip-worktree paths alone. Outside a sparse checkout every such bit
            // was set by hand and capture recorded the file, so override them all.
            let skipped: &[&str] = match is_sparse {
                true => &["--"],
                false => &["--ignore-skip-worktree-bits", "--"],
            };
            self.execute(Run {
                on_spawn: Some(&on_spawn),
                ..run(&[&restore, skipped].concat())
            })
            .await?;
            if is_sparse {
                self.restore_manually_skipped(cwd, &restore, scope).await?;
            }
        }

        recreate_workspace(cwd)?;
        let lc_all = [("LC_ALL".to_owned(), "C".to_owned())];
        let clean_args = [LONG_PATHS, &["clean", "-fd", "--"]].concat();
        let clean = || {
            self.execute(Run {
                env: &lc_all,
                allow_non_zero_exit: true,
                on_spawn: Some(&on_spawn),
                ..run(&clean_args)
            })
        };
        let mut cleaned = clean().await?;
        // Removing a new .gitignore exposes the files it hid; clean again until nothing is left.
        for _ in 1..4 {
            if cleaned.exit_code != 0 || !may_uncover_more(&cleaned.text()) {
                break;
            }
            recreate_workspace(cwd)?;
            cleaned = clean().await?;
        }
        if cleaned.exit_code == 0 && may_uncover_more(&cleaned.text()) {
            recreate_workspace(cwd)?;
            let args = [LONG_PATHS, &["clean", "-dn", "--"]].concat();
            let remaining = self.execute(Run {
                env: &lc_all,
                ..run(&args)
            });
            if some_line_starts_with(&remaining.await?.text(), "Would remove ") {
                self.reset_index(cwd, scope).await?;
                let detail = "Could not clean the checkpoint workspace: untracked files remain.";
                return Err(exit_failure(RESTORE_OPERATION, "git clean", cwd, 0, detail));
            }
        }
        if cleaned.exit_code != 0 && !is_emptied(cwd, cleaned.exit_code, &cleaned.stderr) {
            self.reset_index(cwd, scope).await?;
            return Err(exit_failure(
                RESTORE_OPERATION,
                "git clean",
                cwd,
                cleaned.exit_code,
                &stderr_or(&cleaned.stderr, "Could not clean the checkpoint workspace."),
            ));
        }
        self.reset_index(cwd, scope).await
    }

    /// Sparse exclusions stay excluded; only skip-worktree paths the rules select are manual.
    async fn restore_manually_skipped(
        &self,
        cwd: &str,
        restore: &[&str],
        scope: &[String],
    ) -> Result<(), Value> {
        // A Git without ls-files --sparse or check-rules keeps the plain restore's result.
        let manual = (self.manually_skipped(cwd, scope).await).unwrap_or_default();
        if manual.is_empty() {
            return Ok(());
        }
        let from_stdin = [
            "--ignore-skip-worktree-bits",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        let mut stdin = Vec::new();
        for path in manual {
            stdin.extend_from_slice(b":(top,literal)");
            stdin.extend_from_slice(&path);
            stdin.push(0);
        }
        self.execute(Run {
            stdin: Some(stdin),
            ..Run::new(RESTORE_OPERATION, cwd, &[restore, &from_stdin].concat())
        })
        .await?;
        Ok(())
    }

    async fn manually_skipped(&self, cwd: &str, scope: &[String]) -> Result<Vec<Vec<u8>>, Value> {
        let mut skipped = SkippedFiles::default();
        let mut on_chunk = |chunk: &[u8]| skipped.read(chunk);
        let args = ["ls-files", "--full-name", "--sparse", "-v", "-z", "--"];
        let mut list = Run {
            max_output: 4_096,
            on_stdout_chunk: Some(&mut on_chunk),
            ..Run::new(RESTORE_OPERATION, cwd, &args)
        };
        list.args.extend_from_slice(scope);
        self.execute(list).await?;
        if skipped.paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut stdin = skipped.paths.join(&0);
        stdin.push(0);
        let rules = self.execute(Run {
            // check-rules echoes a subset of its input, so the input size bounds its output.
            max_output: stdin.len(),
            truncate: false,
            stdin: Some(stdin),
            ..Run::new(
                RESTORE_OPERATION,
                cwd,
                &["sparse-checkout", "check-rules", "-z"],
            )
        });
        let rules = rules.await?;
        Ok((rules.stdout.split(|byte| *byte == 0))
            .filter(|path| !path.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    /// `resetIndex`.
    async fn reset_index(&self, cwd: &str, scope: &[String]) -> Result<(), Value> {
        // On Windows clean can remove './' and exit 0.
        recreate_workspace(cwd)?;
        let mut reset = Run::new(RESTORE_OPERATION, cwd, &[]);
        reset.args = reset_args(scope);
        self.execute(reset).await?;
        Ok(())
    }

    /// A submodule without this ref was not captured, and restoring it to HEAD would lose edits.
    /// The root is already restored, so a failing submodule must not hide that from the caller.
    async fn restore_submodules(&self, cwd: &str, checkpoint_ref: &str) {
        let warn = |cwd: &str, cause: Value| {
            tracing::warn!(cwd, %cause, "submodule checkpoint restore failed");
        };
        let submodules = match self.list_submodules(cwd).await {
            Ok(submodules) => submodules,
            Err(cause) => return warn(cwd, cause),
        };
        for cwd in submodules {
            let submodule = RestoreInput {
                cwd,
                checkpoint_ref: checkpoint_ref.to_owned(),
                ..RestoreInput::default()
            };
            if let Err(cause) = self.restore_checkpoint(&submodule).await {
                warn(&submodule.cwd, cause);
            }
        }
    }

    /// `deleteCheckpointRefs`.
    pub fn delete_checkpoint_refs<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_refs: &'a [String],
    ) -> BoxFuture<'a, Result<(), Value>> {
        async move {
            for checkpoint_ref in checkpoint_refs {
                let args = ["update-ref", "-d", checkpoint_ref];
                self.execute(Run {
                    allow_non_zero_exit: true,
                    ..Run::new(DELETE_OPERATION, cwd, &args)
                })
                .await?;
            }
            for submodule in self.list_submodules(cwd).await.unwrap_or_default() {
                self.delete_checkpoint_refs(&submodule, checkpoint_refs)
                    .await?;
            }
            Ok(())
        }
        .boxed()
    }
}

/// A `.gitignore`, `.gitattributes` or `.gitmodules` the turn wrote still belongs to the restore.
fn is_git_metadata(path: &str) -> bool {
    let path = path.trim_start_matches('"');
    let name = path.rsplit('/').next().unwrap_or(path);
    name.to_ascii_lowercase().starts_with(".git")
}

/// `recreateWorkspace`. Restoring away the last tracked file can remove a nested workspace
/// directory.
fn recreate_workspace(cwd: &str) -> Result<(), Value> {
    std::fs::create_dir_all(cwd).map_err(|cause| {
        let detail = format!("Could not recreate the checkpoint workspace: {cause}");
        exit_failure(RESTORE_OPERATION, "git restore", cwd, 0, &detail)
    })
}

/// `emptiedWorkspace`: Git can remove every child, then fail trying to remove './' itself.
fn is_emptied(cwd: &str, exit_code: i32, stderr: &str) -> bool {
    exit_code == 1
        && js_trim(stderr)
            .strip_prefix("warning: failed to remove ./: ")
            .is_some_and(|reason| !reason.is_empty() && !reason.contains('\n'))
        && std::fs::read_dir(cwd).is_ok_and(|mut entries| entries.next().is_none())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "restore_tests.rs"]
mod tests;
