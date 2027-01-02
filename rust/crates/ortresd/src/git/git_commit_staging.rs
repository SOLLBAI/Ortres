//! `stageCommitChanges` and `prepareCommitContext` of `GitVcsDriverCore.ts`: what a commit takes,
//! staged in the checkout's index or in one of its own, so that a look leaves nothing behind.

use std::collections::HashSet;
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

/// The index of the line of `file` that `git diff --check` reports a conflict marker on.
fn marker_line(report: &str, file: &str) -> Option<usize> {
    let rest = report.strip_prefix(file)?.strip_prefix(':')?;
    let number = rest.strip_suffix(": leftover conflict marker")?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse::<usize>().ok()?.checked_sub(1)
}

/// Whether both ends of a conflict are among the reported lines. Git also reports a lone
/// `=======`, which is valid content such as a heading underline.
fn is_conflicted(diff: &str, markers: &HashSet<usize>) -> bool {
    let hunk = diff.split('\n').position(|line| line.starts_with("@@"));
    let lines = (diff.split('\n'))
        .skip(hunk.map_or(0, |index| index + 1))
        .filter_map(|line| line.strip_prefix('+'));
    let (mut opened, mut closed) = (false, false);
    for (index, line) in lines.enumerate() {
        if markers.contains(&index) {
            opened |= line.starts_with('<');
            closed |= line.starts_with('>');
        }
    }
    opened && closed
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

    /// Runs Git unless the caller left. A run that began is not cut off.
    pub async fn run(&self, run: GitRun<'_>) -> Result<GitResult, Stop> {
        self.progress.still_wanted()?;
        execute_git(self.git, &run).await.map_err(|error| {
            Stop::from(match error {
                GitFailure::Error(error) => error,
                GitFailure::HandBack => context_error(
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
    /// `true`: files outside the selection stay conflicted in the index, so only the selected
    /// paths may be committed.
    pub async fn stage(&self, scratch: Option<&Env>) -> Result<bool, Stop> {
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
            return Ok(false);
        }
        let mut keeps_conflicts = false;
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
            let listed = ["diff", "--cached", "--name-only", "--diff-filter=U", "-z"];
            let args = [&WHOLE_REPOSITORY[..], &listed].concat();
            let mut run = self.command("GitVcsDriver.commit.unmergedPaths", &args);
            run.max_output = MAX_OUTPUT;
            let unmerged = self.run(run).await?.stdout;
            // Reset drops every conflict stage, so the index stays while other files have one.
            keeps_conflicts = (unmerged.split('\0'))
                .any(|file| !file.is_empty() && !self.file_paths.iter().any(|path| path == file));
            if !keeps_conflicts {
                self.read("GitVcsDriver.commit.reset", &["reset", "--quiet"])
                    .await?;
            }
        }
        let pathspecs = self.pathspecs().await?;
        let args = [config, &["add", "-A"]].concat();
        let mut run = self.command("GitVcsDriver.commit.addSelected", &args);
        run.args.extend(pathspecs.args);
        run.stdin = pathspecs.stdin;
        run.env = env;
        self.run(run).await?;
        Ok(keeps_conflicts)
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
        let args = [
            &WHOLE_REPOSITORY[..],
            &["diff", "--check", "--no-color", "--"],
        ]
        .concat();
        let mut run = self.command(OPERATION, &args);
        run.args
            .extend(unmerged.iter().map(|file| format!(":(top,literal){file}")));
        run.env.clone_from(env);
        run.allow_non_zero_exit = true;
        run.max_output = MAX_OUTPUT;
        run.append_truncation_marker = true;
        let check = self.run(run).await?.stdout;
        let mut conflicted = Vec::new();
        let mut empty_tree: Option<String> = None;
        for file in unmerged {
            let markers: HashSet<usize> = (check.split('\n'))
                .filter_map(|report| marker_line(report, file))
                .collect();
            if markers.is_empty() {
                continue;
            }
            if empty_tree.is_none() {
                empty_tree = Some(self.empty_tree().await?);
            }
            let tree = empty_tree.as_deref().unwrap_or_default();
            // --check numbers lines after clean filters; a diff from the empty tree prints that
            // view. It is read in full so large resolved files can still be committed.
            let path = format!(":(top,literal){file}");
            let shown = [
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--text",
                tree,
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
            if is_conflicted(&diff.stdout, &markers) {
                conflicted.push(file);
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

    /// `readEmptyTreeHash`, over an empty stdin: Git for Windows finds no `NUL` in a subfolder.
    async fn empty_tree(&self) -> Result<String, Stop> {
        let args = ["hash-object", "-t", "tree", "--stdin"];
        let mut run = self.command("GitVcsDriver.review.emptyTree", &args);
        run.stdin = Some(String::new());
        let hash = self.run(run).await?.stdout;
        Ok(js_trim(&hash).to_owned())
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
        self.stage(Some(&env)).await?;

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
