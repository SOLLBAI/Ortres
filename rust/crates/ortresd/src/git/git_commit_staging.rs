//! `stageCommitChanges` and `prepareCommitContext` of `GitVcsDriverCore.ts`: what a commit takes,
//! staged in the checkout's index or in one of its own, so that a look leaves nothing behind.

use std::fs::{File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_fs::read_file::{node_realpath, resolve_absolute};
use ortres_shared::js_text::js_trim;

use crate::git_command_error::{context_error, plain_error};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::git_run_stacked_action::{Progress, Stop};

/// `REVIEW_METADATA_MAX_OUTPUT_BYTES`.
pub const MAX_OUTPUT: usize = 16 * 1024 * 1024;
/// `PREPARED_COMMIT_PATCH_MAX_OUTPUT_BYTES`.
const MAX_PATCH: usize = 49_000;
const TRUNCATED: &str = "\n\n[truncated]";
const COMMIT: &str = "GitVcsDriver.commit";
const PREPARE: &str = "GitVcsDriver.prepareCommitContext";
const SCRATCH_CONFIG: [&str; 4] = [
    "-c",
    "core.splitIndex=false",
    "-c",
    "splitIndex.sharedIndexExpire=never",
];
const WHOLE_REPOSITORY: [&str; 2] = ["-c", "diff.relative=false"];
const FROM_STDIN: [&str; 2] = ["--pathspec-from-file=-", "--pathspec-file-nul"];
/// What a commit of selected files would lose. A conflicted multi-commit `cherry-pick --no-commit`
/// writes only the sequencer.
const IN_PROGRESS: [(&str, &str); 4] = [
    ("MERGE_HEAD", "merge"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("sequencer", "cherry-pick or revert"),
];

type Env = Vec<(String, String)>;

/// What a commit would hold.
pub struct CommitContext {
    pub summary: String,
    pub patch: String,
}

/// Pathspecs as Git takes them: arguments, and what goes to its stdin.
pub struct Pathspecs {
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

/// The Git of the checkout that is committed.
pub struct CommitGit<'a> {
    pub git: &'a str,
    pub cwd: &'a str,
    /// Empty: every change.
    pub file_paths: &'a [String],
    pub progress: &'a Progress,
}

pub fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `gitSupportsPathspecFromFile`.
pub fn supports_pathspec_from_file(version: &str) -> bool {
    let Some(version) = version.strip_prefix("git version ") else {
        return false;
    };
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    let mut number = || parts.next()?.parse::<u32>().ok();
    match (number(), number()) {
        (Some(major), Some(minor)) => (major, minor) >= (2, 25),
        _ => false,
    }
}

/// The width of a conflict marker from a `conflict-marker-size` attribute, read as Git reads it:
/// `atoi` clamped to a `long`, cut to an `int`, and 7 unless positive.
fn conflict_marker_size(attribute: &str) -> usize {
    let bytes = attribute.as_bytes();
    let mut end = usize::from(
        bytes
            .first()
            .is_some_and(|byte| *byte == b'+' || *byte == b'-'),
    );
    let digits = end;
    while bytes.get(end).is_some_and(|byte| byte.is_ascii_digit()) {
        end += 1;
    }
    if end == digits {
        return 7;
    }
    attribute[..end]
        .parse::<i64>()
        .ok()
        .map(|long| long as i32)
        .filter(|size| *size > 0)
        .map_or(7, |size| size as usize)
}

/// Whether both ends of a conflict were added to "ours". Git also reports a lone `=======`,
/// which is valid content such as a heading underline. `--output-indicator-new=~` marks added
/// lines; records end at LF alone, and a bare CR closes the marker run as Git takes it.
fn is_conflicted(diff: &str, marker_size: usize) -> bool {
    let (mut opened, mut closed) = (false, false);
    for line in diff.split_inclusive('\n') {
        let Some(rest) = line.strip_prefix('~') else {
            continue;
        };
        let marker = match rest.as_bytes().first() {
            Some(&b'<') => b'<',
            Some(&b'>') => b'>',
            _ => continue,
        };
        let run = rest.bytes().take_while(|byte| *byte == marker).count();
        let ends = matches!(
            rest.as_bytes().get(run).copied(),
            Some(b' ' | b'\t' | b'\r' | b'\n')
        );
        if run != marker_size || !ends {
            continue;
        }
        if marker == b'<' {
            opened = true;
        } else {
            closed = true;
        }
        if opened && closed {
            return true;
        }
    }
    false
}

/// `privateObjectDirectoryEnv`: new objects go to `private`, and the repository's are still read.
fn private_objects(private: &Path, repository: &str, counted: &str) -> Env {
    // Git prints an entry C-quoted when it needs quoting; quote the rest the same way, so a path
    // holding the list separator stays one entry.
    let quoted = |entry: &str| {
        if entry.starts_with('"') {
            entry.to_owned()
        } else {
            format!("\"{}\"", entry.replace('\\', "\\\\").replace('"', "\\\""))
        }
    };
    let alternates = (counted.split('\n')).filter_map(|line| line.strip_prefix("alternate: "));
    let alternates: Vec<String> = std::iter::once(repository)
        .chain(alternates)
        .map(quoted)
        .collect();
    let separator = if cfg!(windows) { ";" } else { ":" };
    vec![
        (
            "GIT_OBJECT_DIRECTORY".to_owned(),
            private.to_string_lossy().into_owned(),
        ),
        (
            "GIT_ALTERNATE_OBJECT_DIRECTORIES".to_owned(),
            alternates.join(separator),
        ),
    ]
}

/// The copy keeps the index's time in whole seconds, so Git still reads files as fresh as it is.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let modified = std::fs::metadata(from)?.modified()?;
    std::fs::copy(from, to)?;
    let seconds = modified.duration_since(UNIX_EPOCH).unwrap_or_default();
    let time: SystemTime = UNIX_EPOCH + Duration::from_secs(seconds.as_secs());
    let times = FileTimes::new().set_accessed(time).set_modified(time);
    File::options().write(true).open(to)?.set_times(times)
}

impl CommitGit<'_> {
    pub fn command<'a>(&'a self, operation: &'a str, args: &[&str]) -> GitRun<'a> {
        GitRun::new(operation, self.cwd, strings(args))
    }

    pub async fn config(&self, key: &str) -> Result<Option<String>, Stop> {
        let mut run = self.command("GitVcsDriver.commit.config", &["config", "--get", key]);
        run.allow_non_zero_exit = true;
        let result = self.run(run).await?;
        Ok((result.exit_code == Some(0))
            .then(|| result.stdout.trim().to_owned())
            .filter(|value| !value.is_empty()))
    }

    /// Runs Git unless the caller left. A run that began is not cut off.
    pub async fn run(&self, run: GitRun<'_>) -> Result<GitResult, Stop> {
        self.progress.still_wanted()?;
        execute_git(self.git, &run).await.map_err(|error| {
            Stop::from(match error {
                GitFailure::Error(error) => error,
                GitFailure::Deferred => context_error(
                    run.operation,
                    self.cwd,
                    &run.args,
                    "Failed to spawn Git process.",
                ),
            })
        })
    }

    async fn read(&self, operation: &str, args: &[&str]) -> Result<String, Stop> {
        Ok(self.run(self.command(operation, args)).await?.stdout)
    }

    fn refused(&self, operation: &str, detail: &str) -> Stop {
        Stop::from(plain_error(operation, "git commit", self.cwd, detail))
    }

    /// A patch that only feeds a model: try `--minimal` briefly, then the faster default algorithm.
    async fn context_patch(
        &self,
        operation: &str,
        tail: &[&str],
        env: &[(String, String)],
        max_output: usize,
    ) -> Result<GitResult, Stop> {
        let run_patch = |algorithm: &str, timeout: Option<std::time::Duration>| {
            let mut run = GitRun::new(operation, self.cwd, context_patch_args(algorithm, tail));
            run.env = env.to_vec();
            run.max_output = max_output;
            run.append_truncation_marker = true;
            if let Some(timeout) = timeout {
                run.timeout = Some(timeout);
            }
            run
        };
        let minimal = run_patch("--minimal", Some(std::time::Duration::from_millis(2_000)));
        match self.run(minimal).await {
            Err(stop @ Stop::Failed(_)) if is_git_timeout(&stop) => {
                self.run(run_patch("--diff-algorithm=myers", None)).await
            }
            result => result,
        }
    }

    fn not_prepared(&self) -> Stop {
        let detail = "Failed to prepare the temporary commit index.";
        Stop::from(plain_error(PREPARE, "git", self.cwd, detail))
    }

    /// Status paths are repository-relative, while cwd can be a subdirectory.
    pub async fn pathspecs(&self) -> Result<Pathspecs, Stop> {
        let version = match self.read("GitVcsDriver.version", &["version"]).await {
            Err(Stop::Cancelled) => return Err(Stop::Cancelled),
            version => version.unwrap_or_default(),
        };
        let paths = (self.file_paths.iter()).map(|path| format!(":(top,literal){path}"));
        Ok(if supports_pathspec_from_file(&version) {
            Pathspecs {
                args: strings(&FROM_STDIN),
                stdin: Some(paths.map(|path| path + "\0").collect()),
            }
        } else {
            Pathspecs {
                args: std::iter::once("--".to_owned()).chain(paths).collect(),
                stdin: None,
            }
        })
    }

    /// The merge, cherry-pick or revert under way.
    async fn in_progress(&self) -> Result<Option<&'static str>, Stop> {
        let mut args = vec!["rev-parse"];
        for (head, _) in IN_PROGRESS {
            args.extend(["--git-path", head]);
        }
        let paths = self.read("GitVcsDriver.commit.mergeHead", &args).await?;
        let mut paths = js_trim(&paths).split('\n');
        let unknown = || {
            let detail = "Could not check whether a merge, cherry-pick or revert is in progress.";
            self.refused("GitVcsDriver.commit.mergeHead", detail)
        };
        for (head, operation) in IN_PROGRESS {
            let path = Path::new(self.cwd).join(paths.next().unwrap_or_default());
            if path.try_exists().map_err(|_| unknown())? {
                return Ok(Some(operation));
            }
            if !matches!(head, "CHERRY_PICK_HEAD" | "REVERT_HEAD") {
                continue;
            }
            // Reftable keeps these as refs, with no file. A branch of that name resolves to its
            // full name, and an ambiguity warning would blank stdout.
            let mut run = self.command(
                "GitVcsDriver.commit.operationRef",
                &[
                    "-c",
                    "core.warnAmbiguousRefs=false",
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--symbolic-full-name",
                    head,
                ],
            );
            run.allow_non_zero_exit = true;
            let found = self.run(run).await.map_err(|stop| match stop {
                Stop::Cancelled => Stop::Cancelled,
                Stop::Failed(_) => unknown(),
            })?;
            if js_trim(&found.stdout) == head {
                return Ok(Some(operation));
            }
        }
        Ok(None)
    }

    /// Stages what the commit takes, in the index `scratch` names or in the checkout's own.
    /// `Some`: the selected paths and how Git takes them, for `--only` and the index sync.
    pub async fn stage(&self, scratch: Option<&Env>) -> Result<Option<Pathspecs>, Stop> {
        let config: &[&str] = if scratch.is_some() {
            &SCRATCH_CONFIG
        } else {
            &[]
        };
        let env = scratch.cloned().unwrap_or_default();
        if self.file_paths.is_empty() {
            self.refuse_conflicts(&env).await?;
            let args = [config, &["add", "-A"]].concat();
            let mut run = self.command("GitVcsDriver.commit.addAll", &args);
            run.env = env;
            self.run(run).await?;
            return Ok(None);
        }
        let selection = self.pathspecs().await?;
        if scratch.is_some() {
            let mut head = self.command(
                "GitVcsDriver.prepareCommitContext.head",
                &["rev-parse", "--verify", "--quiet", "HEAD"],
            );
            head.allow_non_zero_exit = true;
            let has_head = self.run(head).await?.exit_code == Some(0);
            // Even with GIT_INDEX_FILE, reset clears the repository's merge state.
            let tree = if has_head { "HEAD" } else { "--empty" };
            let args = [config, &["read-tree", tree]].concat();
            let mut run = self.command("GitVcsDriver.prepareCommitContext.readTree", &args);
            run.env.clone_from(&env);
            self.run(run).await?;
        } else {
            // Like git commit --only, refuse before reset can discard the state.
            if let Some(operation) = self.in_progress().await? {
                let detail = format!(
                    "Cannot commit selected files during a {operation}. Commit all files to finish the {operation}."
                );
                return Err(self.refused(COMMIT, &detail));
            }
            // Only the selection is reset: other staged files and conflicts stay as they were.
            // Reset first so a deletion already staged still matches `add -A`.
            let mut reset = self.command("GitVcsDriver.commit.reset", &["reset", "--quiet"]);
            reset.args.extend(selection.args.iter().cloned());
            reset.stdin.clone_from(&selection.stdin);
            self.run(reset).await?;
        }
        let args = [config, &["add", "-A"]].concat();
        let mut run = self.command("GitVcsDriver.commit.addSelected", &args);
        run.args.extend(selection.args.iter().cloned());
        run.stdin.clone_from(&selection.stdin);
        run.env = env;
        self.run(run).await?;
        Ok(Some(selection))
    }

    /// `add -A` marks unmerged paths resolved, so this refuses while one has conflict markers.
    async fn refuse_conflicts(&self, env: &Env) -> Result<(), Stop> {
        let listed = ["diff", "--name-only", "--diff-filter=U", "-z"];
        let args = [&WHOLE_REPOSITORY[..], &listed].concat();
        let mut run = self.command("GitVcsDriver.commit.unmergedPaths", &args);
        run.env.clone_from(env);
        let unmerged = self.run(run).await?.stdout;
        let unmerged: Vec<&str> = (unmerged.split('\0'))
            .filter(|file| !file.is_empty())
            .collect();
        if unmerged.is_empty() {
            return Ok(());
        }
        const OPERATION: &str = "GitVcsDriver.commit.conflictMarkers";
        // check-attr reads paths from its own directory; unmerged paths start at the root.
        let toplevel = self
            .read(OPERATION, &["rev-parse", "--show-toplevel"])
            .await?;
        let root = toplevel.strip_suffix('\n').unwrap_or(&toplevel);
        let mut check_attr = GitRun::new(
            OPERATION,
            root,
            strings(&["check-attr", "-z", "--stdin", "conflict-marker-size"]),
        );
        check_attr.env.clone_from(env);
        let mut input = unmerged.join("\0");
        input.push('\0');
        check_attr.stdin = Some(input);
        check_attr.max_output = usize::MAX;
        let attributes = self.run(check_attr).await?.stdout;
        let attributes: Vec<&str> = attributes.split('\0').collect();
        let mut conflicted = Vec::new();
        for (index, file) in unmerged.iter().enumerate() {
            // Git merges text under -diff, yet diff --check skips whatever it calls binary. Read the
            // lines added to "ours" as text, after working-tree-encoding and clean filters. Marker
            // lines "ours" already holds are content.
            let path = format!(":(top,literal){file}");
            let shown = [
                "diff",
                "--ours",
                "--text",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--submodule=short",
                "--unified=0",
                "--output-indicator-new=~",
                "--",
                &path,
            ];
            let args = [&WHOLE_REPOSITORY[..], &shown].concat();
            let mut run = self.command(OPERATION, &args);
            run.env.clone_from(env);
            run.max_output = usize::MAX;
            let diff = self.run(run).await.map_err(|stop| match stop {
                Stop::Cancelled => Stop::Cancelled,
                Stop::Failed(_) => {
                    let detail = format!("Could not check {file} for conflict markers.");
                    self.refused(OPERATION, &detail)
                }
            })?;
            let attribute = attributes.get(index * 3 + 2).copied().unwrap_or_default();
            if is_conflicted(&diff.stdout, conflict_marker_size(attribute)) {
                conflicted.push(*file);
            }
        }
        if conflicted.is_empty() {
            return Ok(());
        }
        let detail = format!(
            "Cannot commit with unresolved merge conflicts in {}. Resolve them, then commit.",
            conflicted.join(", ")
        );
        Err(self.refused(COMMIT, &detail))
    }

    /// Whether a merge is under way: like git commit, one resolved to HEAD's tree still records
    /// its merge commit.
    pub async fn is_merging(&self, operation: &str) -> Result<bool, Stop> {
        let args = ["rev-parse", "--git-path", "MERGE_HEAD"];
        let path = self.read(operation, &args).await?;
        (Path::new(self.cwd).join(js_trim(&path)).try_exists()).map_err(|_| {
            if operation.starts_with(PREPARE) {
                self.not_prepared()
            } else {
                self.refused(operation, "Could not check whether a merge is in progress.")
            }
        })
    }

    /// What the commit would hold, staged in an index of its own. `None`: nothing.
    pub async fn prepare(&self, with_patch: bool) -> Result<Option<CommitContext>, Stop> {
        let args = ["rev-parse", "--git-path", "index", "--git-path", "objects"];
        let operation = "GitVcsDriver.prepareCommitContext.gitPaths";
        let paths = self.read(operation, &args).await?;
        // Git's relative paths use the physical cwd, even when the project uses a symlink.
        let physical = node_realpath(self.cwd).map_err(|_| self.not_prepared())?;
        let mut paths = (paths.split('\n')).map(|path| {
            let path = Path::new(&physical).join(js_trim(path));
            resolve_absolute(&path.to_string_lossy())
        });
        let (index, objects) = (
            PathBuf::from(paths.next().unwrap_or_default()),
            paths.next().unwrap_or_default(),
        );
        let folder = tempfile::Builder::new()
            .prefix("ortres-commit-index-")
            .tempdir()
            .map_err(|_| self.not_prepared())?;
        let scratch_index = folder.path().join("index");
        let counted = self
            .read(
                "GitVcsDriver.prepareCommitContext.alternates",
                &["count-objects", "-v"],
            )
            .await?;
        // Staging writes blobs; here, so a look leaves nothing behind.
        let scratch_objects = folder.path().join("objects");
        std::fs::create_dir(&scratch_objects).map_err(|_| self.not_prepared())?;
        let mut env = private_objects(&scratch_objects, &objects, &counted);
        env.push((
            "GIT_INDEX_FILE".to_owned(),
            scratch_index.to_string_lossy().into_owned(),
        ));

        let (operation, made) = if index.try_exists().map_err(|_| self.not_prepared())? {
            let copied = tokio::task::spawn_blocking(move || copy_index(&index, &scratch_index));
            let copied = copied.await.map_err(|_| self.not_prepared())?;
            copied.map_err(|_| self.not_prepared())?;
            (
                "GitVcsDriver.prepareCommitContext.expandSplitIndex",
                ["update-index", "--no-split-index"],
            )
        } else {
            (
                "GitVcsDriver.prepareCommitContext.emptyIndex",
                ["read-tree", "--empty"],
            )
        };
        let args = [&SCRATCH_CONFIG[..], &made].concat();
        let mut run = self.command(operation, &args);
        run.env.clone_from(&env);
        self.run(run).await?;
        let _ = self.stage(Some(&env)).await?;

        // cwd can be a subdirectory; diff.relative would hide changes outside it.
        let args = [
            &WHOLE_REPOSITORY[..],
            &["diff", "--cached", "--name-status"],
        ]
        .concat();
        let operation = "GitVcsDriver.prepareCommitContext.stagedSummary";
        let mut run = self.command(operation, &args);
        run.env.clone_from(&env);
        run.max_output = MAX_OUTPUT;
        let summary = js_trim(&self.run(run).await?.stdout).to_owned();
        if summary.is_empty()
            && !self
                .is_merging("GitVcsDriver.prepareCommitContext.mergeHead")
                .await?
        {
            return Ok(None);
        }
        let mut patch = String::new();
        if with_patch {
            let operation = "GitVcsDriver.prepareCommitContext.stagedPatch";
            let shown = self.context_patch(operation, &[], &env, MAX_PATCH).await?;
            patch = shown.stdout;
            if shown.stdout_truncated {
                patch.push_str(TRUNCATED);
            }
        }
        Ok(Some(CommitContext { summary, patch }))
    }
}

fn context_patch_args(algorithm: &str, tail: &[&str]) -> Vec<String> {
    let mut args = strings(&WHOLE_REPOSITORY);
    for arg in [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--cached",
        "--patch",
        algorithm,
    ] {
        args.push(arg.to_owned());
    }
    args.extend(tail.iter().map(|arg| (*arg).to_owned()));
    args
}

fn is_git_timeout(stop: &Stop) -> bool {
    matches!(
        stop,
        Stop::Failed(error) if error.error["detail"].as_str() == Some("Git command timed out.")
    )
}

#[cfg(test)]
#[path = "git_commit_staging_tests.rs"]
mod tests;
