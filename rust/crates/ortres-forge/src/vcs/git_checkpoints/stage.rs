//! `captureCheckpoint` up to `git write-tree`: fills the scratch index with the folder's files.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::checkpoint_untracked_blobs::{Nothing, RememberInput, ReuseInput, set_index_time};
use super::file_work::off_thread;
use super::repository::{
    DURABLE_WRITE, INDEX_CONFIG, LONG_PATHS, excluded_pathspecs, split_null_separated_paths,
};
use super::run::{Output, Run, exit_failure};
use super::{CAPTURE_OPERATION, Capture, WORKSPACE_FILES_MAX_OUTPUT_BYTES};

const FLAGGED_INDEX_ENTRIES_MAX_BYTES: usize = 1024 * 1024;
const CHECKPOINT_RECOVERY_MAX_CANDIDATES: usize = 64;
const CHECKPOINT_RECOVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// What a filled index tells the rest of a capture.
pub(super) struct Staged {
    /// `None`: this capture does not remember the blobs of its untracked files.
    untracked: Option<Nothing>,
    staging_ms: i64,
    /// Untracked paths the size limit left out of the checkpoint.
    pub(super) skipped_paths: Vec<String>,
}

/// What `git add` has to know about the folder.
#[derive(Debug, Clone, Copy)]
struct Workspace {
    sparse_checkout: bool,
    ignored: bool,
}

impl Capture<'_> {
    pub(super) async fn stage(&self) -> Result<Staged, Value> {
        let sparse_checkout = self.sparse_checkout().await?;
        if self.repository.head_exists && self.reuse_user_index(sparse_checkout).await.is_none() {
            self.read_head_into_index(sparse_checkout).await?;
        }
        let ignored = self.workspace_ignored().await?;
        if ignored {
            self.add_staged_files_of_ignored_workspace().await?;
        } else {
            self.add_staged_ignored_files().await?;
        }
        let skipped_paths = if ignored {
            Vec::new()
        } else {
            self.skipped_untracked_paths().await?
        };
        // Untracked files have no stat data in a new index, so git add would rehash every one.
        let mut untracked = match (&self.repository.top_level, &self.repository.head) {
            (Some(top_level), Some(head)) if !sparse_checkout && !ignored => {
                let input = ReuseInput {
                    cwd: &self.input.cwd,
                    top_level,
                    head,
                    env: &self.env,
                };
                let blobs = &self.checkpoints.untracked_blobs;
                Some(blobs.reuse(self.checkpoints, input).await)
            }
            _ => None,
        };
        if let Some(nothing) = untracked.as_mut()
            && !skipped_paths.is_empty()
        {
            let mut removed = Vec::new();
            nothing.reused.retain(|blob| {
                let keep = !skipped_paths.contains(&blob.path);
                if !keep {
                    removed.push(blob.path.clone());
                }
                keep
            });
            if !removed.is_empty() {
                self.remove_from_scratch_index(&removed).await?;
            }
        }
        let started_at = (self.checkpoints.now_ms)();
        let workspace = Workspace {
            sparse_checkout,
            ignored,
        };
        self.stage_files(workspace, CHECKPOINT_RECOVERY_TIMEOUT, &skipped_paths)
            .await?;
        Ok(Staged {
            untracked,
            staging_ms: (self.checkpoints.now_ms)() - started_at,
            skipped_paths,
        })
    }

    /// Untracked files that stay out of this checkpoint: one over the file limit or the rest over
    /// the per-checkpoint total. Untracked files are listed, never read, before `git add`.
    async fn skipped_untracked_paths(&self) -> Result<Vec<String>, Value> {
        let mut args: Vec<&str> = LONG_PATHS.to_vec();
        args.extend([
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ]);
        args.extend(self.exclusion_pathspecs.iter().map(String::as_str));
        let mut run = self.on_user_index(&args);
        run.env = &self.env;
        run.max_output = WORKSPACE_FILES_MAX_OUTPUT_BYTES;
        let untracked = self.checkpoints.execute(run).await?;
        if untracked.stdout_truncated {
            return Ok(Vec::new());
        }
        let paths: Vec<String> = split_null_separated_paths(&untracked.stdout, false)
            .into_iter()
            .filter(|entry| !entry.ends_with(b"/"))
            .map(|entry| String::from_utf8_lossy(entry).into_owned())
            .filter(|path| !path.contains('\u{FFFD}'))
            .collect();
        let root = PathBuf::from(&self.input.cwd);
        let file_limit = self.checkpoints.untracked_file_limit;
        let total_limit = self.checkpoints.untracked_total_limit;
        Ok(off_thread(move || {
            let mut total = 0u64;
            let mut skipped = Vec::new();
            for path in paths {
                let size = std::fs::symlink_metadata(root.join(&path))
                    .ok()
                    .filter(|metadata| metadata.is_file())
                    .map_or(0, |metadata| metadata.len());
                if size > file_limit || total.saturating_add(size) > total_limit {
                    skipped.push(path);
                } else {
                    total += size;
                }
            }
            skipped
        })
        .await
        .unwrap_or_default())
    }

    /// Drops untracked blobs that the quota leaves out when reuse put them in the scratch index.
    async fn remove_from_scratch_index(&self, paths: &[String]) -> Result<(), Value> {
        let args = ["update-index", "--force-remove", "-z", "--stdin"];
        let mut run = self.on_scratch_index(&args);
        run.stdin = Some(null_terminated(paths.iter().map(String::as_bytes)));
        self.checkpoints.execute(run).await.map(drop)
    }

    /// Records the untracked files that the published checkpoint `tree` holds, for the next capture.
    /// `started_at` is when this capture began, in milliseconds.
    pub(super) async fn remember_untracked(&self, staged: &Staged, tree: &str, started_at: i64) {
        let (Some(untracked), Some(top_level), Some(head)) = (
            &staged.untracked,
            &self.repository.top_level,
            &self.repository.head,
        ) else {
            return;
        };
        let input = RememberInput {
            cwd: &self.input.cwd,
            top_level,
            head,
            tree,
            env: &self.env,
            started_at,
            staging_ms: staged.staging_ms,
            reused: &untracked.reused,
            before: untracked.before.as_ref(),
        };
        let blobs = &self.checkpoints.untracked_blobs;
        blobs.remember(self.checkpoints, input).await;
    }

    /// `git <args>` in the folder, on the user's own index.
    fn on_user_index<'a>(&'a self, args: &[&str]) -> Run<'a> {
        Run::new(CAPTURE_OPERATION, &self.input.cwd, args)
    }

    /// `git <args>` in the folder, on the scratch index.
    fn on_scratch_index<'a>(&'a self, args: &[&str]) -> Run<'a> {
        let args: Vec<&str> = INDEX_CONFIG.iter().chain(args).copied().collect();
        let mut run = self.on_user_index(&args);
        run.env = &self.env;
        run
    }

    /// The folder is a sparse checkout, and this Git has `add --sparse`.
    async fn sparse_checkout(&self) -> Result<bool, Value> {
        let mut run = self.on_user_index(&["config", "--bool", "core.sparseCheckout"]);
        run.allow_non_zero_exit = true;
        if self.checkpoints.execute(run).await?.text().trim() != "true" {
            return Ok(false);
        }
        let mut run = self.on_user_index(&["add", "-h"]);
        run.allow_non_zero_exit = true;
        let help = self.checkpoints.execute(run).await?;
        Ok(names_sparse_option(&format!(
            "{}{}",
            help.text(),
            help.stderr
        )))
    }

    /// Fills the scratch index with HEAD and keeps the file stats of the user's index, so that
    /// `git add` reads only files that changed. `None`: it cannot, or a step failed.
    async fn reuse_user_index(&self, sparse_checkout: bool) -> Option<()> {
        let user_index = match &self.repository.index_path {
            Some(path) => path.clone(),
            None => {
                let args = ["rev-parse", "--path-format=absolute", "--git-path", "index"];
                let output = self
                    .checkpoints
                    .execute(self.on_user_index(&args))
                    .await
                    .ok()?;
                js_trim(&output.text()).to_owned()
            }
        };
        let modified = std::fs::metadata(&user_index).ok()?.modified().ok()?;
        let modified_ms = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
        // Stay below the source timestamp, preserving Git's racy check.
        let index_time = u64::try_from(modified_ms.checked_sub(1)? / 1000).ok()?;
        if index_time == 0 {
            return None;
        }
        let index = self.index.clone();
        off_thread(move || std::fs::copy(user_index, index))
            .await
            .ok()?
            .ok()?;
        let reset = self.on_scratch_index(&["read-tree", "--reset", "HEAD"]);
        self.checkpoints.execute(reset).await.ok()?;
        // read-tree can rewrite the index, so restore its racy timestamp afterward.
        set_index_time(&self.index, index_time).ok()?;

        // Manually flagged entries hide edits from add -A, so they are re-added below with no stat
        // cache. Every other entry keeps its stat data and is not rehashed.
        let mut entries = FlaggedEntries::new(sparse_checkout);
        let mut scan = |chunk: &[u8]| entries.push(chunk);
        let mut run =
            self.on_scratch_index(&["ls-files", "--full-name", "--sparse", "--stage", "-v", "-z"]);
        run.max_output = 4_096;
        run.on_stdout_chunk = Some(&mut scan);
        self.checkpoints.execute(run).await.ok()?;
        if entries.fallback {
            return None;
        }
        let mut flagged = entries.flagged;
        if !entries.skipped.is_empty() {
            flagged.extend(self.inside_sparse_rules(entries.skipped).await?);
        }
        if flagged.is_empty() {
            return Some(());
        }
        // Flagged gitlinks keep the fresh-index behaviour rather than a guessed one.
        if flagged.iter().any(|entry| entry.starts_with(b"160000 ")) {
            return None;
        }
        // core.ignorestat would mark these assume-unchanged, hiding edits from add -A.
        let mut run = self.on_scratch_index(&[
            "-c",
            "core.ignorestat=false",
            "update-index",
            "-z",
            "--index-info",
        ]);
        run.stdin = Some(null_terminated(flagged.iter().map(Vec::as_slice)));
        self.checkpoints.execute(run).await.ok()?;
        set_index_time(&self.index, index_time).ok()
    }

    /// The entries whose paths the sparse checkout includes. `None`: Git could not say.
    async fn inside_sparse_rules(&self, mut entries: Vec<Vec<u8>>) -> Option<Vec<Vec<u8>>> {
        let stdin = null_terminated(entries.iter().map(|entry| path_of(entry)));
        let mut run = self.on_scratch_index(&["sparse-checkout", "check-rules", "-z"]);
        // check-rules echoes a subset of its input, so the input size bounds its output.
        run.max_output = stdin.len();
        run.truncate = false;
        run.stdin = Some(stdin);
        let rules = self.checkpoints.execute(run).await.ok()?;
        let selected: HashSet<&[u8]> = rules.stdout.split(|byte| *byte == 0).collect();
        entries.retain(|entry| selected.contains(path_of(entry)));
        Some(entries)
    }

    /// Fills a new scratch index with HEAD.
    async fn read_head_into_index(&self, sparse_checkout: bool) -> Result<(), Value> {
        if sparse_checkout {
            let mut run = self.on_user_index(&["config", "--bool", "core.sparseCheckoutCone"]);
            run.allow_non_zero_exit = true;
            // Rebuilding a non-cone index loses exclusions; do not publish false deletions.
            if self.checkpoints.execute(run).await?.text().trim() != "true" {
                return Err(exit_failure(
                    CAPTURE_OPERATION,
                    "git read-tree",
                    &self.input.cwd,
                    1,
                    "Cannot rebuild a checkpoint index for non-cone sparse checkout.",
                ));
            }
        }
        let _ = std::fs::remove_file(&self.index);
        let _ = std::fs::remove_file(format!("{}.lock", self.index));
        let args: &[&str] = if sparse_checkout {
            &["-c", "index.sparse=true", "read-tree", "--reset", "HEAD"]
        } else {
            &["read-tree", "HEAD"]
        };
        self.checkpoints
            .execute(self.on_scratch_index(args))
            .await?;
        Ok(())
    }

    /// The working-tree root is never ignored. Probes a subdirectory without the trailing slash Git
    /// adds to ".", which a blank or whitespace-only ignore line matches as an empty pattern.
    async fn workspace_ignored(&self) -> Result<bool, Value> {
        let prefix = &self.repository.prefix;
        let Some(name) = prefix
            .strip_suffix('/')
            .and_then(|path| path.rsplit('/').next())
        else {
            return Ok(false);
        };
        let probe = [format!("../{name}")];
        let paths = self
            .checkpoints
            .filter_ignored_paths(&self.input.cwd, &probe);
        Ok(paths.await?.is_empty())
    }

    /// HEAD omits staged-only paths. Seeds just this workspace's additions, keeping unrelated staged
    /// changes and the scratch index's sparse flags untouched. An error when Git tracks no file here.
    async fn add_staged_files_of_ignored_workspace(&self) -> Result<(), Value> {
        let mut run = self.on_user_index(&[
            "-c",
            "core.quotePath=true",
            "diff",
            "--cached",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ita-visible-in-index",
            "--diff-filter=A",
            "--",
            ".",
        ]);
        run.max_output = WORKSPACE_FILES_MAX_OUTPUT_BYTES;
        run.truncate = false;
        let additions = self.checkpoints.execute(run).await?;
        if !additions.stdout.is_empty() {
            // Git's quoted paths round-trip through index-info, including non-UTF-8 names.
            let mut run = self.on_scratch_index(&[
                "-c",
                "index.sparse=false",
                "update-index",
                "--index-info",
            ]);
            run.stdin = Some(index_info(&additions.text()).into_bytes());
            self.checkpoints.execute(run).await?;
        }
        let mut run = self.on_scratch_index(&["ls-files", "--cached", "-z", "--", "."]);
        run.max_output = 1;
        if self.checkpoints.execute(run).await?.stdout.is_empty() {
            return Err(json!({
                "_tag": "VcsUnsupportedOperationError",
                "operation": CAPTURE_OPERATION,
                "kind": "git",
                "detail": "The workspace directory is ignored by its Git repository.",
            }));
        }
        Ok(())
    }

    /// HEAD omits staged-only paths. Seeds just the ignored additions (`git add -f`), which
    /// `git add -A` skips, so a checkpoint keeps them and a restore does not delete them.
    async fn add_staged_ignored_files(&self) -> Result<(), Value> {
        let exclusions: Vec<&str> = (self.exclusion_pathspecs.iter())
            .map(String::as_str)
            .collect();
        let ls_args: Vec<&str> = [
            "-c",
            "core.quotePath=true",
            "ls-files",
            "--cached",
            "--ignored",
            "--exclude-standard",
            "--full-name",
            "--",
            ".",
        ]
        .into_iter()
        .chain(exclusions.iter().copied())
        .collect();
        let mut run = self.on_user_index(&ls_args);
        run.allow_non_zero_exit = true;
        let ignored = self.checkpoints.execute(run).await?;
        // An index that Git cannot read names no staged files; HEAD and the folder still fill the
        // checkpoint.
        if ignored.exit_code != 0 {
            tracing::warn!(
                exit_code = ignored.exit_code,
                "Git could not read the index, so a checkpoint leaves out ignored staged files."
            );
            return Ok(());
        }
        if ignored.stdout.is_empty() {
            return Ok(());
        }
        let ignored: HashSet<String> = ignored.text().lines().map(str::to_owned).collect();
        let diff_args: Vec<&str> = [
            "-c",
            "core.quotePath=true",
            "-c",
            "diff.relative=false",
            "diff",
            "--cached",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--ignore-submodules=none",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ita-visible-in-index",
            "--diff-filter=A",
            "--",
            ".",
        ]
        .into_iter()
        .chain(exclusions.iter().copied())
        .collect();
        let additions = self
            .checkpoints
            .execute(self.on_user_index(&diff_args))
            .await?;
        let kept: String = (additions.text().lines())
            .filter(|line| {
                line.split_once('\t')
                    .is_some_and(|(_, path)| ignored.contains(path))
            })
            .map(|line| format!("{line}\n"))
            .collect();
        if kept.is_empty() {
            return Ok(());
        }
        // Git's quoted paths round-trip through index-info, including non-UTF-8 names.
        let mut run =
            self.on_scratch_index(&["-c", "index.sparse=false", "update-index", "--index-info"]);
        run.stdin = Some(index_info(&kept).into_bytes());
        self.checkpoints.execute(run).await?;
        Ok(())
    }

    /// `git add`, and once more without the repositories in the folder that have no commit when it
    /// fails. A recovery that takes longer than `recovery_timeout` answers the first error.
    async fn stage_files(
        &self,
        workspace: Workspace,
        recovery_timeout: Duration,
        skipped_paths: &[String],
    ) -> Result<(), Value> {
        let Err(error) = self.add_files(workspace, None, skipped_paths).await else {
            return Ok(());
        };
        if error["_tag"] != "VcsProcessExitError" {
            return Err(error);
        }
        let deadline = Instant::now() + recovery_timeout;
        match self
            .recover_staging(workspace, &error, deadline, skipped_paths)
            .await
        {
            Err(_) if Instant::now() >= deadline => Err(error),
            recovered => recovered,
        }
    }

    /// Git cannot stage uncommitted embedded repos; scans for them only after staging fails.
    async fn recover_staging(
        &self,
        workspace: Workspace,
        error: &Value,
        deadline: Instant,
        skipped_paths: &[String],
    ) -> Result<(), Value> {
        let args = [
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ];
        let args: Vec<&str> = LONG_PATHS.iter().chain(&args).copied().collect();
        let mut run = self.on_user_index(&args);
        run.env = &self.env;
        run.max_output = WORKSPACE_FILES_MAX_OUTPUT_BYTES;
        run.deadline = Some(deadline);
        let untracked = self.checkpoints.execute(run).await?;
        let Some(candidates) = nested_repository_candidates(&untracked) else {
            return Err(error.clone());
        };
        let mut exclusions = Vec::new();
        for entry in candidates {
            let nested = (entry.trim_end_matches('/').split('/'))
                .fold(PathBuf::from(&self.input.cwd), |path, name| path.join(name));
            if !(nested.join(".git").try_exists()).map_err(|_| error.clone())? {
                continue;
            }
            let nested = nested.to_string_lossy();
            let has_commit = self.checkpoints.has_head_commit(&nested, &[]);
            let has_commit = tokio::time::timeout_at(deadline, has_commit).await;
            if !has_commit.map_err(|_| error.clone())?? {
                exclusions.push(format!(":(exclude,literal){entry}"));
            }
        }
        let recovery = Recovery {
            exclusions,
            deadline,
        };
        self.add_files(workspace, Some(recovery), skipped_paths)
            .await
    }

    async fn add_files(
        &self,
        workspace: Workspace,
        recovery: Option<Recovery>,
        skipped_paths: &[String],
    ) -> Result<(), Value> {
        let mut args = [DURABLE_WRITE, LONG_PATHS].concat();
        // safecrlf=true refuses LF files under CRLF conversion; capture them as Git's default does.
        args.extend(["-c", "core.safecrlf=false", "add"]);
        // Unreadable files keep their indexed version and unreadable new files are left out.
        args.extend(recovery.is_some().then_some("--ignore-errors"));
        args.extend(workspace.sparse_checkout.then_some("--sparse"));
        // add -A rejects ignored directories even when they contain tracked files.
        args.extend([if workspace.ignored { "-u" } else { "-A" }, "--", "."]);
        args.extend(self.exclusion_pathspecs.iter().map(String::as_str));
        let skipped = excluded_pathspecs(skipped_paths);
        args.extend(skipped.iter().map(String::as_str));
        let exclusions = recovery.iter().flat_map(|recovery| &recovery.exclusions);
        args.extend(exclusions.map(String::as_str));
        let mut run = self.on_scratch_index(&args);
        run.deadline = recovery.as_ref().map(|recovery| recovery.deadline);
        match self.checkpoints.execute(run).await {
            // With --ignore-errors, exit 1 only reports the files it skipped.
            Err(error)
                if recovery.is_some()
                    && error["_tag"] == "VcsProcessExitError"
                    && error["exitCode"] == 1 =>
            {
                Ok(())
            }
            added => added.map(drop),
        }
    }
}

/// The second `git add` of a capture.
struct Recovery {
    exclusions: Vec<String>,
    deadline: Instant,
}

/// `None`: there may be more than the list says, or more than is worth asking about.
fn nested_repository_candidates(untracked: &Output) -> Option<Vec<String>> {
    if untracked.stdout_truncated {
        return None;
    }
    let candidates: Vec<String> = split_null_separated_paths(&untracked.stdout, false)
        .into_iter()
        .filter(|entry| entry.ends_with(b"/"))
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect();
    (candidates.len() <= CHECKPOINT_RECOVERY_MAX_CANDIDATES).then_some(candidates)
}

/// `/--(?:\[no-\])?sparse\b/`
fn names_sparse_option(help: &str) -> bool {
    ["--sparse", "--[no-]sparse"].iter().any(|option| {
        help.match_indices(option).any(|(at, _)| {
            let next = help.as_bytes().get(at + option.len());
            !next.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        })
    })
}

/// `git diff --raw` lines of added files as `git update-index --index-info` reads them:
/// `:000000 <mode> <zeros> <oid> A\t<path>` becomes `<mode> <oid>\t<path>`.
fn index_info(additions: &str) -> String {
    (additions.split_inclusive('\n'))
        .map(|line| {
            let entry = line.strip_prefix(":000000 ").and_then(|rest| {
                let (mode, rest) = rest.split_once(' ')?;
                let (_, rest) = rest.split_once(' ')?;
                let (oid, path) = rest.split_once(" A\t")?;
                Some(format!("{mode} {oid}\t{path}"))
            });
            entry.unwrap_or_else(|| line.to_owned())
        })
        .collect()
}

/// The path of `<mode> <oid> <stage>\t<path>`.
fn path_of(entry: &[u8]) -> &[u8] {
    let tab = entry.iter().position(|byte| *byte == b'\t');
    tab.and_then(|tab| entry.get(tab + 1..)).unwrap_or(entry)
}

fn null_terminated<'a>(entries: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    entries.flat_map(|entry| [entry, b"\0"].concat()).collect()
}

/// What `git ls-files --stage -v -z` says about entries that hide edits from `git add -A`. Only tags
/// and flagged or skip-worktree records matter; scans NUL-delimited records in chunks of any size.
struct FlaggedEntries {
    sparse_checkout: bool,
    /// Set where a new index is needed.
    fallback: bool,
    /// `<mode> <oid> <stage>\t<path>`, as `--index-info` reads it.
    flagged: Vec<Vec<u8>>,
    /// Sparse skip-worktree bits are expected; only in-cone ones are manual.
    skipped: Vec<Vec<u8>>,
    flagged_bytes: usize,
    record: Record,
    kept: Vec<u8>,
}

/// The record that is being read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Record {
    Start,
    Other,
    Flagged,
    Skipped,
}

impl FlaggedEntries {
    fn new(sparse_checkout: bool) -> Self {
        Self {
            sparse_checkout,
            fallback: false,
            flagged: Vec::new(),
            skipped: Vec::new(),
            flagged_bytes: 0,
            record: Record::Start,
            kept: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let mut rest = chunk;
        while let Some(tag) = rest.first()
            && !self.fallback
        {
            if self.record == Record::Start {
                self.record = match tag {
                    // index-info cannot keep skip-worktree while dropping assume-unchanged.
                    b's' if self.sparse_checkout => {
                        self.fallback = true;
                        return;
                    }
                    b'S' if self.sparse_checkout => Record::Skipped,
                    b'S' | b'a'..=b'z' => Record::Flagged,
                    _ => Record::Other,
                };
            }
            let end = rest.iter().position(|byte| *byte == 0);
            let (piece, after) = match end {
                Some(end) => (rest.get(..end), rest.get(end + 1..)),
                None => (Some(rest), None),
            };
            if self.record != Record::Other {
                self.keep(piece.unwrap_or_default());
            }
            let Some(after) = after else {
                return;
            };
            self.finish();
            rest = after;
        }
    }

    fn keep(&mut self, piece: &[u8]) {
        if self.record == Record::Flagged {
            self.flagged_bytes += piece.len();
            self.fallback = self.flagged_bytes > FLAGGED_INDEX_ENTRIES_MAX_BYTES;
        }
        self.kept.extend_from_slice(piece);
    }

    fn finish(&mut self) {
        let record = std::mem::replace(&mut self.record, Record::Start);
        let kept = std::mem::take(&mut self.kept);
        // The record is "<tag> <entry>".
        let entry = || kept.get(2..).unwrap_or_default().to_vec();
        match record {
            Record::Flagged => self.flagged.push(entry()),
            // Sparse directory entries stay collapsed.
            Record::Skipped if !kept.ends_with(b"/") => self.skipped.push(entry()),
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;
