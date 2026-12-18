//! The git runs of `checkpoints.listAuthoredPaths` (`GitVcsDriver.ts`) and of
//! `retainedFilePaths` (`CheckpointDiffQuery.ts`), joined from the argv builders and parsers in
//! `checkpoint_authored_paths` and `checkpoint_diff`.
//!
//! Every run is a read. Each failure is copied where Node's outcome is fixed by it (a non-zero
//! exit or an output over the limit fails the list, which `retainedFilePaths` reads as `null`);
//! a run that cannot start, has no exit code or cannot be read hands the request back, since a
//! Rust spawn can fail where Node's does not (an inherited `GIT_CONFIG_COUNT`, for one).

use std::collections::HashSet;
use std::time::Duration;

use crate::checkpoint_authored_paths::{
    CONTAINS_CHUNK, HEAD_MOVES_SCAN_LIMIT, HEAD_MOVES_TIMEOUT_MS, Heads, MAX_OUTPUT_BYTES,
    commit_paths_args, contains_args, end_paths_args, fetched_commits_args, head_moves_args,
    heads_args, is_local_reflog_creation, local_walk_revision_args, lost_range, merge_base_args,
    merge_parents, merge_shared_paths, merges_args, namespace_revision_arg, own_range,
    parent_diff_args, parents_args, parse_heads, parse_lines, parse_paths, parse_reflog_entry,
    recent_commits_args, root_commits, start_paths_args, stdin_text, supports_remerge_diff,
    version_args, walk_reflogs_args,
};
use crate::checkpoint_diff::{TurnDiffFile, diff_args, is_git_import, parse_numstat};
use crate::git::{Collect, collect};

/// `VcsProcess`'s `DEFAULT_TIMEOUT_MS`.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// `VcsProcess`'s `DEFAULT_MAX_OUTPUT_BYTES`.
const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;

/// How one run ended, as the flow reads it.
#[derive(Debug)]
pub enum Run {
    /// Exit 0: stdout, and whether it was valid UTF-8.
    Ok { stdout: String, valid_utf8: bool },
    /// A typed Node failure: a non-zero exit, or output over `maxOutputBytes` in `"error"` mode.
    Failed,
    /// Rust cannot tell what Node would see: no start, no exit code, a timeout or a read error.
    Unknown,
}

/// Which `VcsProcess` output mode the run uses.
#[derive(Clone, Copy)]
enum Mode {
    /// `outputMode: "error"` with `CHECKPOINT_DIFF_MAX_OUTPUT_BYTES`.
    Error,
    /// The default: `"truncate"` at `DEFAULT_MAX_OUTPUT_BYTES`. Output that was cut is
    /// `Unknown` here, since the flow would parse a cut list.
    Truncate,
}

/// `execute` without `allowNonZeroExit`.
async fn execute(
    git: &str,
    cwd: &str,
    args: &[String],
    stdin: Option<String>,
    timeout: Duration,
    mode: Mode,
) -> Run {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (max_output, keep_first) = match mode {
        Mode::Error => (MAX_OUTPUT_BYTES, false),
        Mode::Truncate => (DEFAULT_MAX_OUTPUT_BYTES, true),
    };
    let done = match collect(
        git,
        &args,
        cwd,
        &[],
        stdin.map(String::into_bytes),
        Some(timeout),
        max_output,
        keep_first,
    )
    .await
    {
        Collect::Done(done) => done,
        Collect::OutputExceeded { .. } => return Run::Failed,
        Collect::SpawnFailed | Collect::TimedOut | Collect::ReadFailed => return Run::Unknown,
    };
    match done.code {
        None => Run::Unknown,
        Some(0) if done.stdout_truncated => Run::Unknown,
        Some(0) => {
            let valid_utf8 = std::str::from_utf8(&done.stdout).is_ok();
            Run::Ok {
                stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
                valid_utf8,
            }
        }
        Some(_) => Run::Failed,
    }
}

/// A failed step: `Failed` ends `listAuthoredPaths` with an error; `Unknown` hands back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Failed,
    Unknown,
}

type Step<T> = Result<T, Stop>;

fn ok(run: Run) -> Step<(String, bool)> {
    match run {
        Run::Ok { stdout, valid_utf8 } => Ok((stdout, valid_utf8)),
        Run::Failed => Err(Stop::Failed),
        Run::Unknown => Err(Stop::Unknown),
    }
}

/// Joins concurrent steps like `Effect.all`: any failure fails the whole, and a run Rust
/// cannot read wins over a typed failure, since Node might have seen either first.
fn both<A, B>(left: Step<A>, right: Step<B>) -> Step<(A, B)> {
    match (left, right) {
        (Ok(left), Ok(right)) => Ok((left, right)),
        (Err(Stop::Unknown), _) | (_, Err(Stop::Unknown)) => Err(Stop::Unknown),
        _ => Err(Stop::Failed),
    }
}

fn unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

struct Flow<'a> {
    git: &'a str,
    cwd: &'a str,
    heads: Heads,
}

impl Flow<'_> {
    async fn lines(&self, args: Vec<String>, stdin: Option<String>) -> Step<Vec<String>> {
        self.lines_within(args, stdin, DEFAULT_TIMEOUT).await
    }

    async fn lines_within(
        &self,
        args: Vec<String>,
        stdin: Option<String>,
        timeout: Duration,
    ) -> Step<Vec<String>> {
        let run = execute(self.git, self.cwd, &args, stdin, timeout, Mode::Error).await;
        ok(run).map(|(stdout, _)| parse_lines(&stdout))
    }

    async fn paths(&self, args: Vec<String>, stdin: Option<String>) -> Step<Vec<String>> {
        let run = execute(
            self.git,
            self.cwd,
            &args,
            stdin,
            DEFAULT_TIMEOUT,
            Mode::Error,
        )
        .await;
        ok(run).map(|(stdout, _)| parse_paths(&stdout))
    }

    /// `listMergeSharedPaths` (git before 2.36).
    async fn merge_shared(&self, range: &[String], stdin: Option<String>) -> Step<Vec<String>> {
        let range: Vec<&str> = range.iter().map(String::as_str).collect();
        let merges = self.lines(merges_args(&range), stdin).await?;
        let mut shared = Vec::new();
        for merge in merges {
            let parents = merge_parents(&merge);
            // Unrelated histories have no merge base (`orElseSucceed(() => [])`).
            let base = match self.lines(merge_base_args(&parents), None).await {
                Ok(lines) => lines.into_iter().next(),
                Err(Stop::Failed) => None,
                Err(Stop::Unknown) => return Err(Stop::Unknown),
            };
            let Some(base) = base else { continue };
            let mut changed: Step<Vec<Vec<String>>> = Ok(Vec::with_capacity(parents.len()));
            for parent in &parents {
                let paths = self.paths(parent_diff_args(&base, parent), None).await;
                changed = both(changed, paths).map(|(mut changed, paths)| {
                    changed.push(paths);
                    changed
                });
            }
            shared.extend(merge_shared_paths(&changed?));
        }
        Ok(shared)
    }

    /// `listCommitPaths`.
    async fn commit_paths(
        &self,
        remerge: bool,
        range: &[String],
        stdin: Option<String>,
    ) -> Step<Vec<String>> {
        let range_args: Vec<&str> = range.iter().map(String::as_str).collect();
        let listed = self
            .paths(commit_paths_args(remerge, &range_args), stdin.clone())
            .await;
        if remerge {
            return listed;
        }
        let shared = self.merge_shared(range, stdin).await;
        both(listed, shared).map(|(mut listed, shared)| {
            listed.extend(shared);
            listed
        })
    }

    /// `listRefsContaining`: `(revisionArgs, refs)`.
    async fn refs_containing(
        &self,
        commits: &[String],
        namespace: &str,
    ) -> Step<(Vec<String>, Vec<String>)> {
        let set: HashSet<String> = commits.iter().cloned().collect();
        let lines = self
            .lines(parents_args(), Some(stdin_text(commits)))
            .await?;
        let roots = root_commits(&lines, &set);
        let mut outputs = Vec::new();
        for chunk in roots.chunks(CONTAINS_CHUNK) {
            let run = execute(
                self.git,
                self.cwd,
                &contains_args(chunk, namespace),
                None,
                DEFAULT_TIMEOUT,
                Mode::Error,
            )
            .await;
            outputs.push(ok(run)?);
        }
        if outputs.iter().any(|(_, valid_utf8)| !valid_utf8) {
            return Ok((vec![namespace_revision_arg(namespace).to_string()], vec![]));
        }
        let refs = unique(
            outputs
                .iter()
                .flat_map(|(stdout, _)| stdout.split('\n'))
                .filter(|line| !line.is_empty())
                .map(str::to_string),
        );
        Ok((vec![], refs))
    }

    /// `walkReflogs`.
    async fn walk_reflogs(
        &self,
        revision_args: &[String],
        refs: &[String],
    ) -> Step<Vec<crate::checkpoint_authored_paths::ReflogEntry>> {
        let lines = self
            .lines(
                walk_reflogs_args(revision_args, &self.heads.captured_at),
                Some(stdin_text(refs)),
            )
            .await?;
        Ok(lines.iter().map(|line| parse_reflog_entry(line)).collect())
    }

    /// `listImportedCommits`.
    async fn imported_commits(&self, candidates: &[String]) -> Step<HashSet<String>> {
        let candidate_set: HashSet<&str> = candidates.iter().map(String::as_str).collect();
        let (remote_args, remote_refs) = self.refs_containing(candidates, "refs/remotes").await?;
        if remote_args.is_empty() && remote_refs.is_empty() {
            return Ok(HashSet::new());
        }
        let fetched_tips = unique(
            self.walk_reflogs(&remote_args, &remote_refs)
                .await?
                .into_iter()
                .filter(|entry| entry.fetched && entry.subject != "update by push")
                .map(|entry| entry.commit),
        );
        if fetched_tips.is_empty() {
            return Ok(HashSet::new());
        }
        let mut stdin = fetched_tips;
        stdin.push(format!("^{}", self.heads.start_head));
        let fetched = unique(
            self.lines(
                fetched_commits_args(&self.heads.captured_at),
                Some(stdin_text(&stdin)),
            )
            .await?
            .into_iter()
            .filter(|commit| candidate_set.contains(commit.as_str())),
        );
        if fetched.is_empty() {
            return Ok(HashSet::new());
        }
        let (local_args, local_refs) = self.refs_containing(&fetched, "refs/heads").await?;
        let created_here: HashSet<String> = self
            .walk_reflogs(&local_walk_revision_args(&local_args), &local_refs)
            .await?
            .into_iter()
            .filter(is_local_reflog_creation)
            .map(|entry| entry.commit)
            .collect();
        Ok(fetched
            .into_iter()
            .filter(|commit| !created_here.contains(commit))
            .collect())
    }
}

/// `supportsRemergeDiff` (not cached: Node caches the first successful read per process).
async fn remerge_supported(git: &str, cwd: &str) -> Step<bool> {
    match execute(
        git,
        cwd,
        &version_args(),
        None,
        DEFAULT_TIMEOUT,
        Mode::Truncate,
    )
    .await
    {
        Run::Ok { stdout, .. } => Ok(supports_remerge_diff(&stdout)),
        // `Effect.option`: a failed read is `false`.
        Run::Failed => Ok(false),
        Run::Unknown => Err(Stop::Unknown),
    }
}

/// `listAuthoredPaths`: `Ok(None)` is its `null`, `Err(Stop::Failed)` its failure.
async fn list_authored_paths_inner(
    git: &str,
    cwd: &str,
    turn_start: &str,
    to_checkpoint_ref: &str,
) -> Step<Option<HashSet<String>>> {
    let run = execute(
        git,
        cwd,
        &heads_args(turn_start, to_checkpoint_ref),
        None,
        DEFAULT_TIMEOUT,
        Mode::Truncate,
    )
    .await;
    let (stdout, _) = ok(run)?;
    let Some(heads) = parse_heads(&stdout) else {
        return Ok(None);
    };
    let flow = Flow { git, cwd, heads };
    let remerge = remerge_supported(git, cwd).await?;

    let lost = lost_range(&flow.heads);
    // Node runs these four at once; the results do not depend on the order.
    let (recent, start_paths, end_paths, lost_paths) = tokio::join!(
        flow.lines(recent_commits_args(&flow.heads), None),
        flow.paths(start_paths_args(&flow.heads, turn_start), None),
        flow.paths(end_paths_args(&flow.heads, to_checkpoint_ref), None),
        flow.commit_paths(remerge, &lost, None),
    );
    let (recent, (start_paths, (end_paths, lost_paths))) =
        both(recent, both(start_paths, both(end_paths, lost_paths)))?;

    let mut unproven: Vec<String> = unique(recent.iter().cloned());
    if !recent.is_empty() && recent.len() <= HEAD_MOVES_SCAN_LIMIT {
        // Any failure of this probe is logged and ignored, a timeout included.
        if let Ok(lines) = flow
            .lines_within(
                head_moves_args(&flow.heads.captured_at),
                None,
                Duration::from_millis(HEAD_MOVES_TIMEOUT_MS),
            )
            .await
        {
            let created: HashSet<String> = lines
                .iter()
                .map(|line| parse_reflog_entry(line))
                .filter(is_local_reflog_creation)
                .map(|entry| entry.commit)
                .collect();
            unproven.retain(|commit| !created.contains(commit));
        }
    }
    let imported = if unproven.is_empty() {
        HashSet::new()
    } else {
        match flow.imported_commits(&unproven).await {
            Ok(imported) => imported,
            // `orElseSucceed(() => new Set())`.
            Err(Stop::Failed) => HashSet::new(),
            Err(Stop::Unknown) => return Err(Stop::Unknown),
        }
    };
    let own: Vec<String> = recent
        .into_iter()
        .filter(|commit| !imported.contains(commit))
        .collect();
    let own_paths = if own.is_empty() {
        Vec::new()
    } else {
        flow.commit_paths(remerge, &own_range(), Some(stdin_text(&own)))
            .await?
    };
    Ok(Some(
        start_paths
            .into_iter()
            .chain(end_paths)
            .chain(lost_paths)
            .chain(own_paths)
            .filter(|path| !path.is_empty())
            .collect(),
    ))
}

/// `listAuthoredPaths` as `retainedFilePaths` reads it (`orElseSucceed(() => null)`):
/// `Some(None)` keeps every file, `None` hands the request back.
pub async fn list_authored_paths(
    git: &str,
    cwd: &str,
    turn_start: &str,
    to_checkpoint_ref: &str,
) -> Option<Option<HashSet<String>>> {
    match list_authored_paths_inner(git, cwd, turn_start, to_checkpoint_ref).await {
        Ok(paths) => Some(paths),
        Err(Stop::Failed) => Some(None),
        Err(Stop::Unknown) => None,
    }
}

/// `diffCheckpoints` with `format: "numstat"` from `turn_start`: `"error"` mode, so a non-zero
/// exit or output over `CHECKPOINT_DIFF_MAX_OUTPUT_BYTES` is `Failed`.
pub async fn numstat(
    git: &str,
    cwd: &str,
    turn_start: &str,
    to_checkpoint_ref: &str,
    ignore_whitespace: bool,
    exclude_paths: &[String],
) -> Run {
    let Some(args) = diff_args(
        turn_start,
        to_checkpoint_ref,
        true,
        ignore_whitespace,
        None,
        exclude_paths,
    ) else {
        return Run::Unknown;
    };
    execute(git, cwd, &args, None, DEFAULT_TIMEOUT, Mode::Error).await
}

/// `retainedFilePaths`: `Some(None)` keeps every file (one unfiltered patch), `Some(Some(files))`
/// the files to patch, `None` hands back (git unreadable, or a path the collation may sort
/// unlike Node).
pub async fn retained_files(
    git: &str,
    cwd: &str,
    turn_start: &str,
    to_checkpoint_ref: &str,
    ignore_whitespace: bool,
    exclude_paths: &[String],
) -> Option<Option<Vec<TurnDiffFile>>> {
    let Some(authored) = list_authored_paths(git, cwd, turn_start, to_checkpoint_ref).await? else {
        return Some(None);
    };
    // `diffCheckpoints` with `allowNonZeroExit`: a non-zero exit fails, and so does output over
    // the limit; `orElseSucceed(() => [])` reads both as no files.
    let files = match numstat(
        git,
        cwd,
        turn_start,
        to_checkpoint_ref,
        ignore_whitespace,
        exclude_paths,
    )
    .await
    {
        Run::Ok { stdout, .. } => parse_numstat(&stdout)?,
        Run::Failed => Vec::new(),
        Run::Unknown => return None,
    };
    let total = files.len();
    let retained: Vec<TurnDiffFile> = files
        .into_iter()
        .filter(|file| !is_git_import(file, Some(&authored)))
        .collect();
    Some((retained.len() != total).then_some(retained))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use std::process::Command;

    fn git_status(cwd: &Path, args: &[&str]) -> (bool, String) {
        let output = Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        (
            output.status.success(),
            String::from_utf8(output.stdout)
                .expect("utf-8")
                .trim()
                .to_string(),
        )
    }

    fn git(cwd: &Path, args: &[&str]) -> String {
        let (success, stdout) = git_status(cwd, args);
        assert!(success, "git {args:?} failed");
        stdout
    }

    fn write(cwd: &Path, file: &str, contents: &str) {
        std::fs::write(cwd.join(file), contents).expect("write");
    }

    fn commit_file(cwd: &Path, file: &str, contents: &str) {
        write(cwd, file, contents);
        git(cwd, &["add", "."]);
        git(cwd, &["commit", "-q", "-m", file]);
    }

    /// A checkpoint as capture records it: the work tree's tree, with HEAD as first parent.
    fn checkpoint(cwd: &Path, reference: &str) {
        git(cwd, &["add", "-A"]);
        let tree = git(cwd, &["write-tree"]);
        let commit = git(
            cwd,
            &["commit-tree", &tree, "-p", "HEAD", "-m", "checkpoint"],
        );
        git(cwd, &["update-ref", reference, &commit]);
    }

    pub(crate) const FROM: &str = "refs/t3/checkpoints/authored/from";
    pub(crate) const TO: &str = "refs/t3/checkpoints/authored/to";

    /// The scenarios Node's `listAuthoredPaths` was recorded on (see
    /// `rust/fixtures/golden/checkpoint.listAuthoredPaths/README.md`). Each leaves `FROM` and `TO`
    /// in `<root>/work`.
    pub(crate) fn scenario(root: &Path, name: &str) -> std::path::PathBuf {
        let upstream = root.join("upstream");
        let work = root.join("work");
        std::fs::create_dir_all(&upstream).expect("mkdir");
        git(&upstream, &["init", "-q"]);
        commit_file(&upstream, "base.txt", "base\n");
        commit_file(&upstream, "shared.txt", "1\n");
        git(root, &["clone", "-q", "upstream", "work"]);
        match name {
            // A fast-forward pull brings `up.txt`; the turn commits `mine.txt` and leaves `wip.txt`.
            "imported" => {
                write(&work, "early.txt", "dirty before the turn\n");
                checkpoint(&work, FROM);
                commit_file(&upstream, "up.txt", "up\n");
                git(&work, &["fetch", "-q", "origin"]);
                git(&work, &["stash", "-q", "-u"]);
                git(&work, &["merge", "-q", "--ff-only", "origin/main"]);
                git(&work, &["stash", "pop", "-q"]);
                commit_file(&work, "mine.txt", "mine\n");
                write(&work, "wip.txt", "wip\n");
                checkpoint(&work, TO);
            }
            // A local commit, then a merge of upstream with a conflict resolved by hand.
            "merge" => {
                checkpoint(&work, FROM);
                commit_file(&upstream, "up.txt", "up\n");
                commit_file(&upstream, "shared.txt", "up\n");
                commit_file(&work, "shared.txt", "mine\n");
                git(&work, &["fetch", "-q", "origin"]);
                let (merged, _) = git_status(&work, &["merge", "-q", "--no-edit", "origin/main"]);
                assert!(!merged, "the merge conflicts");
                write(&work, "shared.txt", "resolved\n");
                git(&work, &["add", "shared.txt"]);
                git(&work, &["commit", "-q", "--no-edit"]);
                checkpoint(&work, TO);
            }
            // HEAD did not move: `null`.
            "unmoved" => {
                checkpoint(&work, FROM);
                write(&work, "wip.txt", "wip\n");
                checkpoint(&work, TO);
            }
            // A reset to an older commit: HEAD lost `shared.txt`'s commit.
            "reset" => {
                checkpoint(&work, FROM);
                git(&work, &["reset", "-q", "--hard", "HEAD~1"]);
                write(&work, "wip.txt", "wip\n");
                checkpoint(&work, TO);
            }
            other => unreachable!("unknown scenario {other}"),
        }
        work
    }

    /// Node's `listAuthoredPaths` on each scenario (`record.mts`), sorted; `None` is `null`.
    const NODE: [(&str, Option<&[&str]>); 4] = [
        ("imported", Some(&["early.txt", "mine.txt", "wip.txt"])),
        ("merge", Some(&["shared.txt"])),
        ("unmoved", None),
        ("reset", Some(&["shared.txt", "wip.txt"])),
    ];

    async fn authored(work: &Path) -> Option<Option<Vec<String>>> {
        let cwd = work.to_string_lossy();
        let paths = list_authored_paths("git", &cwd, FROM, TO).await?;
        Some(paths.map(|paths| {
            let mut paths: Vec<String> = paths.into_iter().collect();
            paths.sort();
            paths
        }))
    }

    #[tokio::test]
    async fn authored_paths_match_node() {
        for (name, expected) in NODE {
            let dir = tempfile::tempdir().expect("tempdir");
            let work = scenario(dir.path(), name);
            let expected =
                expected.map(|paths| paths.iter().map(|path| (*path).to_string()).collect());
            assert_eq!(authored(&work).await, Some(expected), "{name}");
        }
    }

    #[tokio::test]
    async fn retained_files_drop_what_a_pull_brought() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = scenario(dir.path(), "imported");
        let cwd = work.to_string_lossy();
        let files = retained_files("git", &cwd, FROM, TO, true, &[])
            .await
            .expect("read")
            .expect("filtered");
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["mine.txt", "wip.txt"]);

        let dir = tempfile::tempdir().expect("tempdir");
        let work = scenario(dir.path(), "unmoved");
        let cwd = work.to_string_lossy();
        assert_eq!(
            retained_files("git", &cwd, FROM, TO, true, &[]).await,
            Some(None)
        );
    }

    #[tokio::test]
    async fn a_missing_ref_fails_the_list_and_keeps_every_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = scenario(dir.path(), "imported");
        let cwd = work.to_string_lossy();
        assert_eq!(
            list_authored_paths("git", &cwd, FROM, "refs/t3/none").await,
            Some(None)
        );
    }

    /// Builds the scenarios into `ORTRES_AUTHORED_RECORD_DIR` for `record.mts`.
    #[test]
    #[ignore = "recording helper"]
    fn build_scenarios_for_recording() {
        let root = std::env::var("ORTRES_AUTHORED_RECORD_DIR").expect("record dir");
        for (name, _) in NODE {
            let dir = Path::new(&root).join(name);
            std::fs::create_dir_all(&dir).expect("mkdir");
            scenario(&dir, name);
        }
    }
}
