//! Local git status, as `GitManager.localStatus` answers it: `readStatusDetailsLocal`
//! in apps/server/src/vcs/GitVcsDriverCore.ts (with `includeDivergence: false`, as
//! GitManager always asks) and `readLocalStatus` in apps/server/src/git/GitManager.ts.
//!
//! Node's caches on this path live in [`Caches`] (see caches.rs); GitManager's 1 s
//! result cache is not kept, since the broadcaster drops it before most reads.
//! `None` hands the call back to Node.

use super::caches::{Base, Caches};
use crate::git::{GitOutput, capture_input};
use crate::list_refs::{default_branch_from_head_ref, has_project_vcs_config, probe, remote_names};
use crate::list_refs::{same_path, sep, trim_ascii};
pub(crate) use ortres_forge::scp_host::userless_scp_host;
use ortres_fs::collation::alone;
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::time::Duration;

/// `gitProcesses` in GitVcsDriverCore.ts: the git status reads run at once.
static GIT_PROCESSES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
/// `DEFAULT_TIMEOUT_MS` in GitVcsDriverCore.ts.
const TIMEOUT: Duration = Duration::from_secs(30);
const BRANCH_EXISTS_TIMEOUT: Duration = Duration::from_secs(5);
/// `DEFAULT_MAX_OUTPUT_BYTES`.
const DEFAULT_MAX: usize = 1_000_000;
/// `REVIEW_METADATA_MAX_OUTPUT_BYTES`.
const BIG: usize = 16 * 1024 * 1024;
/// `REVIEW_UNTRACKED_MAX_FILES` and `REVIEW_UNTRACKED_MAX_BYTES`.
const UNTRACKED_MAX_FILES: usize = 5_000;
const UNTRACKED_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Why a read stopped: Node would answer something this port cannot match, or a
/// git command failed the way Node turns into an error its caller may absorb.
#[derive(Debug, PartialEq)]
pub(super) enum Stop {
    Deferred,
    Failed,
}

pub(super) type Read<T> = Result<T, Stop>;

pub fn non_repository() -> Value {
    json!({
        "isRepo": false,
        "hasPrimaryRemote": false,
        "isDefaultRef": false,
        "refName": null,
        "hasWorkingTreeChanges": false,
        "workingTree": { "files": [], "insertions": 0, "deletions": 0 },
    })
}

/// The `VcsStatusLocalResult` Node sends for `cwd`. Callers must also hold Node's
/// collation to be ported (file paths sort by `localeCompare`).
pub async fn read_local_status(
    caches: &Caches,
    git: &str,
    cwd: &str,
    include_branch_changes: bool,
) -> Option<Value> {
    if !is_plain_root(cwd) || has_project_vcs_config(cwd) {
        return None;
    }
    let cwd = resolve_absolute(cwd);
    // Node reads a cwd that is gone, or a link to nowhere, as no repository. Any other failure, such
    // as a network drive that hangs, does not say that the folder is gone, so Node answers.
    match std::fs::metadata(&cwd) {
        Ok(_) => {}
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Some(non_repository());
        }
        Err(_) => return None,
    }
    // GitManager reads from the realpath; through a link git would print other paths.
    let real = node_realpath(&cwd).ok()?;
    if !alone() && !same_path(&real, &cwd) {
        return None;
    }
    let cwd = if alone() {
        resolve_absolute(&real)
    } else {
        cwd
    };
    if !caches.is_detected(&cwd) {
        let Some(layout) = probe(git, &cwd).await? else {
            return Some(non_repository());
        };
        caches.remember_detection(&cwd, &layout.toplevel, &layout.common_dir_output);
    }
    let runner = Runner { git, caches };
    read(&runner, &cwd, include_branch_changes).await.ok()
}

/// Environment GitVcsDriverCore's `executeRaw` adds to every git it runs.
fn driver_env() -> Vec<(&'static str, &'static str)> {
    let mut env = vec![("GIT_OPTIONAL_LOCKS", "0")];
    if cfg!(windows) {
        // `windowsLongPathConfigEnv`, after the three `SERVER_GIT_CONFIG` entries.
        env.extend([
            ("GIT_CONFIG_COUNT", "4"),
            ("GIT_CONFIG_KEY_3", "core.longpaths"),
            ("GIT_CONFIG_VALUE_3", "true"),
        ]);
    }
    env
}

pub(super) struct Runner<'a> {
    pub(super) git: &'a str,
    pub(super) caches: &'a Caches,
}

impl Runner<'_> {
    pub(super) async fn exec(
        &self,
        cwd: &str,
        args: &[&str],
        extra_env: &[(&str, &str)],
        stdin: Option<Vec<u8>>,
        max: usize,
        timeout: Duration,
    ) -> Read<GitOutput> {
        let mut env = driver_env();
        env.extend_from_slice(extra_env);
        let _permit = GIT_PROCESSES.acquire().await.map_err(|_| Stop::Deferred)?;
        capture_input(self.git, args, cwd, &env, stdin, timeout, max)
            .await
            .ok_or(Stop::Deferred)
    }

    /// `executeGit` with `allowNonZeroExit`.
    pub(super) async fn run(&self, cwd: &str, args: &[&str]) -> Read<GitOutput> {
        self.exec(cwd, args, &[], None, DEFAULT_MAX, TIMEOUT).await
    }

    /// `runGitStdout`: a non-zero exit fails.
    pub(super) async fn stdout(&self, cwd: &str, args: &[&str]) -> Read<String> {
        let output = self.run(cwd, args).await?;
        if output.success {
            Ok(output.stdout)
        } else {
            Err(Stop::Failed)
        }
    }

    async fn exit_ok(&self, cwd: &str, args: &[&str]) -> Read<bool> {
        Ok(self.run(cwd, args).await?.success)
    }

    /// `readConfigValue`.
    async fn config(&self, cwd: &str, key: &str) -> Read<Option<String>> {
        let output = self.run(cwd, &["config", "--get", key]).await?;
        let value = trim_ascii(&output.stdout);
        Ok((!value.is_empty()).then(|| value.to_string()))
    }

    /// `branchExists`.
    async fn branch_exists(&self, cwd: &str, name: &str) -> Read<bool> {
        let full = format!("refs/heads/{name}");
        let args = ["show-ref", "--verify", "--quiet", full.as_str()];
        let output = self
            .exec(cwd, &args, &[], None, DEFAULT_MAX, BRANCH_EXISTS_TIMEOUT)
            .await?;
        Ok(output.success)
    }

    async fn remote_branch_exists(&self, cwd: &str, remote: &str, name: &str) -> Read<bool> {
        let full = format!("refs/remotes/{remote}/{name}");
        self.exit_ok(cwd, &["show-ref", "--verify", "--quiet", &full])
            .await
    }

    /// `readEmptyTreeHash`.
    async fn empty_tree(&self, cwd: &str) -> Read<String> {
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        let stdout = self
            .stdout(cwd, &["hash-object", "-t", "tree", null])
            .await?;
        Ok(stdout.trim().to_string())
    }

    /// `diff-index -M --numstat -z <tree> --`, as both numstat reads run it.
    async fn numstat(&self, cwd: &str, tree: &str, env: &[(&str, &str)]) -> Read<GitOutput> {
        let args = ["diff-index", "-M", "--numstat", "-z", tree, "--"];
        self.exec(cwd, &args, env, None, BIG, TIMEOUT).await
    }
}

pub(crate) fn is_non_repository_stderr(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("not a git repository")
        || lower.contains("gitfile does not point to a valid repository")
}

pub(crate) fn is_unborn_head_stderr(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("bad revision 'head'")
        || (lower.contains("unknown revision") && lower.contains("path not in the working tree"))
}

fn untracked_files_hidden(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        !["normal", "all", "true", "yes", "on", "1"].contains(&value.to_lowercase().as_str())
    })
}

/// `path.isAbsolute` on the host.
pub(super) fn is_absolute(path: &str) -> bool {
    is_plain_root(path) || (cfg!(windows) && path.starts_with(['/', '\\']))
}

pub(super) fn native(path: &str) -> String {
    resolve_absolute(&native_relative(path))
}

pub(super) fn native_relative(path: &str) -> String {
    path.replace('/', &sep())
}

async fn read(runner: &Runner<'_>, cwd: &str, include_branch_changes: bool) -> Read<Value> {
    let (config, paths) = tokio::join!(
        runner.config(cwd, "status.showUntrackedFiles"),
        runner.run(
            cwd,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "index",
                "--git-common-dir",
                "--show-toplevel",
            ],
        ),
    );
    let paths = paths?;
    if !paths.success && is_non_repository_stderr(&paths.stderr) {
        return Ok(non_repository());
    }
    let fields: Vec<&str> = paths
        .stdout
        .strip_suffix('\n')
        .unwrap_or(&paths.stdout)
        .split('\n')
        .collect();
    // Node falls back to separate lookups here; they are not ported.
    let [index, common_dir, root] = fields.as_slice() else {
        return Err(Stop::Deferred);
    };
    if !paths.success || !fields.iter().all(|field| is_absolute(field)) {
        return Err(Stop::Deferred);
    }
    // Node fails while the index is locked.
    if std::path::Path::new(&format!("{}.lock", native(index))).exists() {
        return Err(Stop::Deferred);
    }
    let untracked_hidden = untracked_files_hidden(config?.as_deref());
    let mut status_args = vec!["status", "--porcelain=2", "--branch", "-z"];
    if untracked_hidden {
        status_args.push("--untracked-files=normal");
    }
    status_args.push("--no-ahead-behind");
    let common_dir = node_realpath(common_dir).unwrap_or_else(|_| native(common_dir));
    let worktree_root = native(root);

    let (status, numstat, primary) = tokio::join!(
        runner.exec(cwd, &status_args, &[], None, BIG, TIMEOUT),
        read_numstat(runner, cwd),
        primary_remote(runner, &common_dir),
    );
    let status = status?;
    if !status.success {
        if is_non_repository_stderr(&status.stderr) {
            return Ok(non_repository());
        }
        return Err(Stop::Deferred);
    }
    let numstat = numstat.map_err(|_| Stop::Deferred)?;
    let (has_primary_remote, default_branch) = primary?;
    let parsed = parse_status(&status.stdout);
    let ref_name = parsed.ref_name.clone();

    let is_default_ref = ref_name
        .as_deref()
        .is_some_and(|name| match &default_branch {
            Some(default) => name == default,
            None => name == "main" || name == "master",
        });

    let branch_changes = if include_branch_changes {
        match branch_change_totals(
            runner,
            &worktree_root,
            &common_dir,
            ref_name.as_deref(),
            has_primary_remote,
            &parsed,
            index,
        )
        .await
        {
            Ok(totals) => Some(totals),
            Err(Stop::Failed) => None,
            Err(Stop::Deferred) => return Err(Stop::Deferred),
        }
    } else {
        None
    };

    let mut stats: Vec<(String, u64, u64)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for entry in numstat {
        match positions.get(&entry.path) {
            Some(&at) => {
                let stat = stats.get_mut(at).ok_or(Stop::Deferred)?;
                stat.1 += entry.additions;
                stat.2 += entry.deletions;
            }
            None => {
                positions.insert(entry.path.clone(), stats.len());
                stats.push((entry.path, entry.additions, entry.deletions));
            }
        }
    }
    let insertions: u64 = stats.iter().map(|stat| stat.1).sum();
    let deletions: u64 = stats.iter().map(|stat| stat.2).sum();
    for path in parsed.changed_files {
        if !positions.contains_key(&path) {
            stats.push((path, 0, 0));
        }
    }
    let collator = ortres_fs::browse::COLLATOR.as_ref().ok_or(Stop::Deferred)?;
    if !stats
        .iter()
        .all(|stat| ortres_fs::collation::sortable(&stat.0))
    {
        return Err(Stop::Deferred);
    }
    stats.sort_by(|left, right| collator.compare(&left.0, &right.0));
    let files: Vec<Value> = stats
        .into_iter()
        .map(|(path, insertions, deletions)| {
            json!({ "path": path, "insertions": insertions, "deletions": deletions })
        })
        .collect();

    let provider = if has_primary_remote {
        hosting_provider(runner, cwd, ref_name.as_deref()).await?
    } else {
        None
    };

    let mut result = Map::new();
    result.insert("isRepo".into(), json!(true));
    if let Some(provider) = provider {
        result.insert("sourceControlProvider".into(), provider);
    }
    result.insert("hasPrimaryRemote".into(), json!(has_primary_remote));
    result.insert("isDefaultRef".into(), json!(is_default_ref));
    result.insert("refName".into(), json!(ref_name));
    if ref_name.is_none()
        && let Some(oid) = parsed.head_oid.as_deref().filter(|oid| !oid.is_empty())
    {
        result.insert("headCommit".into(), json!(oid));
    }
    result.insert(
        "hasWorkingTreeChanges".into(),
        json!(parsed.has_working_tree_changes),
    );
    let mut working_tree = Map::new();
    working_tree.insert("rootPath".into(), json!(worktree_root));
    working_tree.insert("files".into(), Value::Array(files));
    working_tree.insert("insertions".into(), json!(insertions));
    working_tree.insert("deletions".into(), json!(deletions));
    result.insert("workingTree".into(), Value::Object(working_tree));
    if let Some((base_ref, insertions, deletions)) = branch_changes {
        result.insert(
            "branchChanges".into(),
            json!({ "baseRef": base_ref, "insertions": insertions, "deletions": deletions }),
        );
    }
    if ref_name
        .as_deref()
        .is_some_and(|name| trim_ascii(name).is_empty())
    {
        return Err(Stop::Deferred);
    }
    Ok(Value::Object(result))
}

/// The working tree's numstat against HEAD, or the empty tree while HEAD is unborn.
async fn read_numstat(runner: &Runner<'_>, cwd: &str) -> Read<Vec<NumstatEntry>> {
    let mut result = runner.numstat(cwd, "HEAD", &[]).await?;
    if !result.success && is_unborn_head_stderr(&result.stderr) {
        let tree = runner.empty_tree(cwd).await?;
        result = runner.numstat(cwd, &tree, &[]).await?;
    }
    if !result.success {
        return Err(Stop::Failed);
    }
    parse_numstat(&result.stdout).ok_or(Stop::Deferred)
}

/// `primaryRemoteExistsCache` and, when a remote exists, `defaultBranchCache`.
async fn primary_remote(runner: &Runner<'_>, common_dir: &str) -> Read<(bool, Option<String>)> {
    if !primary_remote_exists(runner, common_dir).await? {
        return Ok((false, None));
    }
    let fetch_cwd = crate::list_refs::parent_if_dot_git(common_dir);
    let git_dir = ["--git-dir", common_dir];
    let caches = runner.caches;
    if let Some(default_branch) = caches.default_branch(common_dir) {
        return Ok((true, default_branch));
    }
    let default_branch = match primary_default_branch(runner, &fetch_cwd, &git_dir).await {
        Ok(branch) => {
            caches.remember_default_branch(common_dir, branch.clone());
            branch
        }
        Err(Stop::Failed) => None,
        Err(Stop::Deferred) => return Err(Stop::Deferred),
    };
    Ok((true, default_branch))
}

/// `primaryRemoteExistsCache`.
pub(super) async fn primary_remote_exists(runner: &Runner<'_>, common_dir: &str) -> Read<bool> {
    if runner.caches.has_primary_remote(common_dir) {
        return Ok(true);
    }
    let fetch_cwd = crate::list_refs::parent_if_dot_git(common_dir);
    let remotes = runner
        .run(&fetch_cwd, &["--git-dir", common_dir, "remote"])
        .await?;
    if !remotes.success || remotes.stdout.trim().is_empty() {
        return Ok(false);
    }
    runner.caches.remember_primary_remote(common_dir);
    Ok(true)
}

/// `resolveDefaultBranchName`.
async fn default_branch_of(
    runner: &Runner<'_>,
    cwd: &str,
    git_dir: &[&str],
    remote: &str,
) -> Read<Option<String>> {
    let head = format!("refs/remotes/{remote}/HEAD");
    let args = [
        git_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--symbolic-full-name",
            &head,
        ],
    ]
    .concat();
    let output = runner.run(cwd, &args).await?;
    Ok(if output.success {
        default_branch_from_head_ref(&output.stdout, remote)
    } else {
        None
    })
}

/// `resolvePrimaryDefaultBranchName`.
pub(super) async fn primary_default_branch(
    runner: &Runner<'_>,
    cwd: &str,
    git_dir: &[&str],
) -> Read<Option<String>> {
    if let Some(branch) = default_branch_of(runner, cwd, git_dir, "origin").await? {
        return Ok(Some(branch));
    }
    let names = remote_names(&runner.stdout(cwd, &[git_dir, &["remote"]].concat()).await?);
    match names.first() {
        Some(first) if !names.iter().any(|name| name == "origin") => {
            default_branch_of(runner, cwd, git_dir, first).await
        }
        _ => Ok(None),
    }
}

#[derive(Debug, Default, PartialEq)]
struct ParsedStatus {
    ref_name: Option<String>,
    head_oid: Option<String>,
    has_working_tree_changes: bool,
    /// Insertion-ordered and unique, like Node's `Set`.
    changed_files: Vec<String>,
    untracked_roots: Vec<String>,
}

/// The record loop of `readStatusDetailsLocal`, keeping what local status reads.
fn parse_status(stdout: &str) -> ParsedStatus {
    let mut parsed = ParsedStatus::default();
    let mut seen = HashSet::new();
    let mut add = |parsed: &mut ParsedStatus, path: &str| {
        // A lossily decoded name cannot be handed back to Git; skip it rather than break status.
        if path.contains('\u{FFFD}') {
            return;
        }
        if seen.insert(path.to_string()) {
            parsed.changed_files.push(path.to_string());
        }
    };
    let records: Vec<&str> = stdout.split('\0').collect();
    let mut index = 0;
    while let Some(line) = records.get(index).copied() {
        index += 1;
        if line == "# branch.oid (initial)" {
            continue;
        }
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            parsed.head_oid = Some(oid.trim().to_string());
            continue;
        }
        if let Some(head) = line.strip_prefix("# branch.head ") {
            let value = trim_ascii(head);
            parsed.ref_name =
                (value != "(detached)" && value != "(unknown)").then(|| value.to_string());
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        parsed.has_working_tree_changes = true;
        if let Some(path) = porcelain_path(line) {
            add(&mut parsed, path);
            if line.starts_with("? ") {
                parsed.untracked_roots.push(path.to_string());
            }
        }
        if line.starts_with("2 ") {
            let original = records.get(index).copied();
            index += 1;
            if let Some(original) = original.filter(|original| !original.is_empty()) {
                add(&mut parsed, original);
            }
        }
    }
    parsed
}

/// `parsePorcelainPath`: everything after the record type's leading fields.
fn porcelain_path(record: &str) -> Option<&str> {
    let fields_before_path = match record.chars().next()? {
        '1' => 8,
        '2' => 9,
        'u' => 10,
        '?' | '!' => 1,
        _ => return None,
    };
    let mut rest = record;
    for _ in 0..fields_before_path {
        rest = rest.split_once(' ')?.1;
    }
    (!rest.is_empty()).then_some(rest)
}

#[derive(Debug, PartialEq)]
struct NumstatEntry {
    path: String,
    additions: u64,
    deletions: u64,
}

/// `parseReviewNumstat`, keeping path and counts. `None` hands back.
fn parse_numstat(stdout: &str) -> Option<Vec<NumstatEntry>> {
    let fields: Vec<&str> = stdout.split('\0').collect();
    let mut files = Vec::new();
    let mut index = 0;
    while let Some(field) = fields.get(index).copied() {
        if field.starts_with(':') {
            let status = field.rsplit(' ').next().unwrap_or_default();
            if status.starts_with(['R', 'C']) {
                index += 1;
            }
            index += 2;
            continue;
        }
        index += 1;
        let mut parts = field.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let count = |text: &str| -> Option<Option<u64>> {
            if text == "-" {
                Some(Some(0))
            } else if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
                Some(text.parse().ok())
            } else {
                None
            }
        };
        let (Some(additions), Some(deletions)) = (count(added), count(deleted)) else {
            continue;
        };
        let path = if path.is_empty() {
            // A rename: the previous path, then the path.
            let path = fields.get(index + 1).copied()?;
            index += 2;
            path
        } else {
            path
        };
        if path.contains('\u{FFFD}') {
            continue;
        }
        files.push(NumstatEntry {
            path: path.to_string(),
            additions: additions?,
            deletions: deletions?,
        });
    }
    Some(files)
}

/// `resolveComparisonBaseRef`.
async fn comparison_base(runner: &Runner<'_>, cwd: &str, base_ref: &str) -> Read<Option<Base>> {
    let comparison_ref =
        if base_ref.starts_with("refs/heads/") || base_ref.starts_with("refs/remotes/") {
            base_ref.to_string()
        } else if base_ref.contains('/') && !base_ref.starts_with("refs/") {
            format!("refs/remotes/{base_ref}")
        } else {
            return Ok(None);
        };
    let exists = runner
        .exit_ok(cwd, &["show-ref", "--verify", "--quiet", &comparison_ref])
        .await?;
    Ok(exists.then(|| Base {
        base_ref: base_ref.to_string(),
        comparison_ref,
    }))
}

/// `resolveTrackedRemoteBaseRef`.
async fn tracked_remote_base(runner: &Runner<'_>, cwd: &str, name: &str) -> Read<Option<Base>> {
    let upstream = format!("{name}@{{upstream}}");
    let output = runner
        .run(cwd, &["rev-parse", "--symbolic-full-name", &upstream])
        .await?;
    let comparison_ref = trim_ascii(&output.stdout);
    Ok(match comparison_ref.strip_prefix("refs/remotes/") {
        Some(base_ref) if output.success => Some(Base {
            base_ref: base_ref.to_string(),
            comparison_ref: comparison_ref.to_string(),
        }),
        _ => None,
    })
}

/// `findPrimaryRemoteName`, given whether any remote exists.
async fn primary_remote_name(
    runner: &Runner<'_>,
    cwd: &str,
    has_remote: bool,
) -> Read<Option<String>> {
    if !has_remote {
        return Ok(None);
    }
    if runner
        .exit_ok(cwd, &["remote", "get-url", "--", "origin"])
        .await?
    {
        return Ok(Some("origin".into()));
    }
    let names = remote_names(&runner.stdout(cwd, &["remote"]).await?);
    Ok(names.into_iter().next())
}

/// What a base lookup tells its cache (`trace` in Node).
#[derive(Default)]
struct Trace {
    depends_on_remote_of_current: bool,
    degraded: bool,
}

/// `findBaseBranchForNoUpstream`; the review merge base allows the remote of the branch itself.
async fn base_for_no_upstream(
    runner: &Runner<'_>,
    cwd: &str,
    ref_name: &str,
    has_remote: bool,
    allow_remote_of_current: bool,
    trace: &mut Trace,
) -> Read<Option<Base>> {
    let configured_ref = runner
        .config(cwd, &format!("branch.{ref_name}.t3-merge-base-ref"))
        .await?;
    let configured_branch = match runner
        .config(cwd, &format!("branch.{ref_name}.t3-merge-base"))
        .await?
    {
        Some(base) => Some(base),
        None => {
            runner
                .config(cwd, &format!("branch.{ref_name}.gh-merge-base"))
                .await?
        }
    };
    if let Some(configured_ref) = configured_ref
        .as_deref()
        .filter(|r| r.starts_with("refs/heads/") || r.starts_with("refs/remotes/"))
        && let Some(base) = comparison_base(runner, cwd, configured_ref).await?
    {
        let short = configured_ref
            .strip_prefix("refs/remotes/")
            .unwrap_or(configured_ref);
        let base_ref = if runner.branch_exists(cwd, short).await? {
            configured_ref.to_string()
        } else {
            short.to_string()
        };
        return Ok(Some(Base { base_ref, ..base }));
    }

    let configured_branch = configured_branch.unwrap_or_default();
    let configured_base = comparison_base(runner, cwd, &configured_branch).await?;
    if configured_base.is_some()
        && configured_branch.contains('/')
        && !configured_branch.starts_with("refs/")
        && runner.branch_exists(cwd, &configured_branch).await?
    {
        let comparison_ref = format!("refs/heads/{configured_branch}");
        return Ok(Some(Base {
            base_ref: comparison_ref.clone(),
            comparison_ref,
        }));
    }
    if configured_base.is_some() {
        return Ok(configured_base);
    }
    if !configured_branch.is_empty()
        && configured_branch != ref_name
        && let Some(base) = tracked_remote_base(runner, cwd, &configured_branch).await?
    {
        return Ok(Some(base));
    }

    let primary = match primary_remote_name(runner, cwd, has_remote).await {
        Ok(primary) => primary,
        Err(Stop::Failed) => {
            trace.degraded = true;
            None
        }
        Err(Stop::Deferred) => return Err(Stop::Deferred),
    };
    let remote_prefix = primary
        .as_deref()
        .filter(|primary| *primary != "origin")
        .map(|primary| format!("{primary}/"));
    for slot in 0..4 {
        let candidate = match slot {
            0 => Some(configured_branch.clone()),
            1 => match &primary {
                Some(primary) => default_branch_of(runner, cwd, &[], primary).await?,
                None => None,
            },
            2 => Some("main".to_string()),
            _ => Some("master".to_string()),
        };
        let Some(candidate) = candidate.filter(|candidate| !candidate.is_empty()) else {
            continue;
        };
        let normalized = if let Some(rest) = candidate.strip_prefix("origin/") {
            rest
        } else if let Some(rest) = remote_prefix
            .as_deref()
            .and_then(|prefix| candidate.strip_prefix(prefix))
        {
            rest
        } else {
            candidate.as_str()
        };
        if normalized.is_empty() {
            continue;
        }
        let remote_base = |primary: &str| Base {
            base_ref: format!("{primary}/{normalized}"),
            comparison_ref: format!("refs/remotes/{primary}/{normalized}"),
        };
        if normalized == ref_name {
            trace.depends_on_remote_of_current = true;
            if !allow_remote_of_current {
                continue;
            }
            if let Some(base) = tracked_remote_base(runner, cwd, ref_name).await? {
                return Ok(Some(base));
            }
            trace.depends_on_remote_of_current = false;
            if let Some(primary) = &primary
                && runner
                    .remote_branch_exists(cwd, primary, normalized)
                    .await?
            {
                trace.depends_on_remote_of_current = true;
                return Ok(Some(remote_base(primary)));
            }
            continue;
        }
        if let Some(primary) = &primary
            && runner
                .remote_branch_exists(cwd, primary, normalized)
                .await?
        {
            return Ok(Some(remote_base(primary)));
        }
        if runner.branch_exists(cwd, normalized).await? {
            return Ok(Some(Base {
                base_ref: normalized.to_string(),
                comparison_ref: format!("refs/heads/{normalized}"),
            }));
        }
    }
    Ok(None)
}

/// `resolveBaseBranchForNoUpstream`'s cache: kept while `readBaseBranchInputsStamp`
/// reads the same config and ref names, and never for a degraded or unstamped read.
pub(super) async fn cached_base(
    runner: &Runner<'_>,
    cwd: &str,
    common_dir: &str,
    branch: &str,
    has_remote: bool,
    allow_remote_of_current: bool,
) -> Read<Option<Base>> {
    let caches = runner.caches;
    let config = runner
        .run(cwd, &["config", "--list", "-z"])
        .await
        .ok()
        .filter(|output| output.success);
    let stamp = config.map(|config| caches.base_inputs_stamp(&config.stdout, common_dir));
    if let Some(stamp) = &stamp
        && let Some(base) = caches.base_branch(cwd, branch, allow_remote_of_current, stamp)
    {
        return Ok(base);
    }
    let mut trace = Trace::default();
    let base = base_for_no_upstream(
        runner,
        cwd,
        branch,
        has_remote,
        allow_remote_of_current,
        &mut trace,
    )
    .await?;
    if let Some(stamp) = stamp
        && !trace.degraded
    {
        let key = (cwd, branch, allow_remote_of_current);
        let shared = !trace.depends_on_remote_of_current;
        caches.remember_base_branch(key, shared, stamp, base.clone());
    }
    Ok(base)
}

/// `resolveReviewMergeBase` without an explicit base: `(baseRef, mergeBase)`.
async fn review_merge_base(
    runner: &Runner<'_>,
    cwd: &str,
    common_dir: &str,
    branch: Option<&str>,
    has_remote: bool,
) -> Read<(Option<String>, String)> {
    let base = match branch {
        Some(branch) => {
            match cached_base(runner, cwd, common_dir, branch, has_remote, true).await {
                Ok(base) => base,
                Err(Stop::Failed) => None,
                Err(Stop::Deferred) => return Err(Stop::Deferred),
            }
        }
        None => None,
    };
    let Some(Base {
        base_ref,
        comparison_ref,
    }) = base
    else {
        return Ok((None, "HEAD".into()));
    };
    let output = runner
        .run(
            cwd,
            &["merge-base", "--end-of-options", &comparison_ref, "HEAD"],
        )
        .await?;
    let merge_base = output.stdout.trim();
    if !output.success || merge_base.is_empty() {
        let head = runner
            .run(cwd, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .await?;
        if !head.success {
            return Ok((None, "HEAD".into()));
        }
        return Err(Stop::Failed);
    }
    Ok((Some(base_ref), merge_base.to_string()))
}

/// `readBranchChangeTotals`: `(baseRef, insertions, deletions)`.
async fn branch_change_totals(
    runner: &Runner<'_>,
    cwd: &str,
    common_dir: &str,
    branch: Option<&str>,
    has_remote: bool,
    parsed: &ParsedStatus,
    index_path: &str,
) -> Read<(Option<String>, u64, u64)> {
    let caches = runner.caches;
    let roots = &parsed.untracked_roots;
    let resolved = review_merge_base(runner, cwd, common_dir, branch, has_remote).await?;
    let (base_ref, merge_base) = match branch {
        Some(branch) if !runner.branch_exists(cwd, branch).await? => (None, "HEAD".to_string()),
        _ => resolved,
    };
    // A moved HEAD or merge base skips the backoff and diffs again.
    let diff_key = parsed
        .head_oid
        .as_deref()
        .filter(|oid| !oid.is_empty())
        .map(|oid| format!("{oid}\0{merge_base}"));
    if caches.diff_backing_off(cwd, diff_key.as_deref()) {
        return Err(Stop::Failed);
    }
    // Changed untracked roots skip the backoff and scan again.
    let roots_key = roots.join("\0");
    if caches.untracked_backing_off(cwd, &roots_key) {
        return Err(Stop::Failed);
    }
    let pathspec_length: usize = roots
        .iter()
        .map(|root| root.encode_utf16().count() + 16)
        .sum();
    let pathspecs: Vec<String> = if roots.len() <= 128 && pathspec_length < 8_000 {
        roots
            .iter()
            .map(|root| format!(":(top,literal){root}"))
            .collect()
    } else {
        Vec::new()
    };
    let index = if roots.is_empty() {
        None
    } else {
        match untracked_index(runner, cwd, &pathspecs, index_path).await? {
            Untracked::Index(index) => index,
            Untracked::Unavailable => {
                caches.untracked_failed(cwd, &roots_key);
                return Err(Stop::Failed);
            }
        }
    };
    caches.untracked_succeeded(cwd);
    let env: Vec<(&str, &str)> = index
        .as_ref()
        .map(|index| vec![("GIT_INDEX_FILE", index.path.as_str())])
        .unwrap_or_default();
    let mut result = match runner.numstat(cwd, &merge_base, &env).await {
        Ok(result) => result,
        Err(_) => {
            if let Some(key) = &diff_key {
                caches.diff_failed(cwd, key);
            }
            return Err(Stop::Failed);
        }
    };
    caches.diff_succeeded(cwd);
    if !result.success && merge_base == "HEAD" && is_unborn_head_stderr(&result.stderr) {
        let tree = runner.empty_tree(cwd).await?;
        result = runner.numstat(cwd, &tree, &env).await?;
    }
    drop(index);
    if !result.success {
        return Err(Stop::Failed);
    }
    let entries = parse_numstat(&result.stdout).ok_or(Stop::Deferred)?;
    let insertions = entries.iter().map(|entry| entry.additions).sum();
    let deletions = entries.iter().map(|entry| entry.deletions).sum();
    Ok((base_ref, insertions, deletions))
}

/// The untracked files as an index to diff, or `unavailable` (Node then backs off).
enum Untracked {
    Index(Option<TempIndex>),
    Unavailable,
}

/// A disposable index file, removed when dropped.
struct TempIndex {
    path: String,
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `prepareUntrackedReviewIndexOrReason` then `prepareReviewIndex`, not isolated and
/// without partial results: an index with the untracked files added as intent-to-add.
async fn untracked_index(
    runner: &Runner<'_>,
    cwd: &str,
    pathspecs: &[String],
    index_path: &str,
) -> Read<Untracked> {
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    args.extend(pathspecs.iter().map(String::as_str));
    let Ok(listed) = runner.exec(cwd, &args, &[], None, BIG, TIMEOUT).await else {
        return Ok(Untracked::Unavailable);
    };
    if !listed.success {
        return Ok(Untracked::Unavailable);
    }
    let paths: Vec<&str> = listed
        .stdout
        .split('\0')
        .filter(|p| !p.is_empty())
        .collect();
    if paths.is_empty() {
        return Ok(Untracked::Index(None));
    }
    if paths.len() > UNTRACKED_MAX_FILES {
        return Ok(Untracked::Unavailable);
    }
    let deletions = runner
        .exec(
            cwd,
            &[
                "diff",
                "--cached",
                "--no-renames",
                "--name-only",
                "--diff-filter=D",
                "-z",
                "HEAD",
                "--",
            ],
            &[],
            None,
            BIG,
            TIMEOUT,
        )
        .await?;
    let staged_deletions: HashSet<&str> = deletions
        .stdout
        .split('\0')
        .filter(|p| !p.is_empty())
        .collect();
    let mut candidates = Vec::new();
    for path in paths {
        if staged_deletions.contains(path) {
            continue;
        }
        if path.ends_with('/') {
            // A nested repository with no commits cannot be indexed.
            let nested = native(&format!("{cwd}{}{path}", sep()));
            let head = runner
                .run(&nested, &["rev-parse", "--verify", "--quiet", "HEAD"])
                .await?;
            if head.code == Some(1) {
                continue;
            }
        }
        candidates.push(path);
    }
    let mut sizes: Vec<(&str, u64)> = candidates
        .iter()
        .map(|path| {
            let full = native(&format!("{cwd}{}{path}", sep()));
            let size = std::fs::symlink_metadata(full)
                .ok()
                .filter(|meta| meta.is_file())
                .map_or(0, |meta| meta.len());
            (*path, size)
        })
        .collect();
    sizes.sort_by_key(|(_, size)| *size);
    let mut to_add = Vec::new();
    let mut bytes = 0u64;
    for (path, size) in sizes {
        bytes = bytes.saturating_add(size);
        if bytes > UNTRACKED_MAX_BYTES {
            break;
        }
        to_add.push(path);
    }
    if to_add.len() < candidates.len() {
        return Ok(Untracked::Unavailable);
    }
    if to_add.is_empty() {
        return Ok(Untracked::Index(None));
    }

    let temp = std::env::temp_dir().join(format!(
        "ortres-review-index-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let index = TempIndex {
        path: temp.to_str().ok_or(Stop::Deferred)?.to_string(),
    };
    std::fs::File::create(&index.path).map_err(|_| Stop::Deferred)?;
    let env = [("GIT_INDEX_FILE", index.path.as_str())];
    let real_index = native(index_path);
    match std::fs::metadata(&real_index) {
        Ok(meta) => {
            std::fs::copy(&real_index, &index.path).map_err(|_| Stop::Deferred)?;
            // Node floors the index's mtime to seconds, so no entry turns racy.
            let seconds = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_secs());
            let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&index.path)
                .map_err(|_| Stop::Deferred)?;
            file.set_times(
                std::fs::FileTimes::new()
                    .set_accessed(time)
                    .set_modified(time),
            )
            .map_err(|_| Stop::Deferred)?;
        }
        Err(_) => {
            let output = runner
                .exec(
                    cwd,
                    &["read-tree", "--empty"],
                    &env,
                    None,
                    DEFAULT_MAX,
                    TIMEOUT,
                )
                .await?;
            if !output.success {
                return Err(Stop::Failed);
            }
        }
    }
    let split_config = [
        "-c",
        "core.splitIndex=false",
        "-c",
        "splitIndex.sharedIndexExpire=never",
    ];
    let expand = [&split_config[..], &["update-index", "--no-split-index"]].concat();
    if !runner
        .exec(cwd, &expand, &env, None, DEFAULT_MAX, TIMEOUT)
        .await?
        .success
    {
        return Err(Stop::Failed);
    }
    let add = [
        &split_config[..],
        &[
            "-c",
            "core.preloadIndex=false",
            "-c",
            "core.sparseCheckout=false",
            "--literal-pathspecs",
            "add",
            "--intent-to-add",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
    ]
    .concat();
    let mut stdin = to_add.join("\0").into_bytes();
    stdin.push(0);
    if !runner
        .exec(cwd, &add, &env, Some(stdin), DEFAULT_MAX, TIMEOUT)
        .await?
        .success
    {
        return Err(Stop::Failed);
    }
    Ok(Untracked::Index(Some(index)))
}

/// `resolveHostingProvider` for hosts every definition recognizes without asking
/// its provider; anything else hands back.
async fn hosting_provider(
    runner: &Runner<'_>,
    cwd: &str,
    branch: Option<&str>,
) -> Read<Option<Value>> {
    let preferred = match branch {
        Some(branch) => runner
            .config(cwd, &format!("branch.{branch}.remote"))
            .await?
            .unwrap_or_else(|| "origin".into()),
        None => "origin".into(),
    };
    let remote_url = match remote_url(runner, cwd, &preferred).await? {
        Some(url) => Some(url),
        None => remote_url(runner, cwd, "origin").await?,
    };
    let Some(remote_url) = remote_url else {
        return Ok(None);
    };
    recognize_remote(&remote_url).ok_or(Stop::Deferred)
}

/// GitManager's `readRemoteUrl`: the first configured url, trimmed.
async fn remote_url(runner: &Runner<'_>, cwd: &str, remote: &str) -> Read<Option<String>> {
    let output = runner
        .run(
            cwd,
            &["config", "--get-all", &format!("remote.{remote}.url")],
        )
        .await?;
    let line = output.stdout.split('\n').next().unwrap_or_default();
    // JavaScript's `trim` strips more than ASCII whitespace.
    if !line.is_ascii() {
        return Err(Stop::Deferred);
    }
    let line = line.trim();
    Ok((!line.is_empty()).then(|| line.to_string()))
}

/// `sourceControlDefinitions.recognizeRemote`. `None` hands back; `Some(None)` is a
/// remote that names no host.
fn recognize_remote(remote_url: &str) -> Option<Option<Value>> {
    let Some(remote) = remote_host(remote_url)? else {
        return Some(None);
    };
    let RemoteHost { trimmed, host } = remote;
    let hostname = host.as_str();
    // `new URL` reads a numeric last label as IPv4 and rewrites it.
    let last = hostname.rsplit('.').next().unwrap_or_default();
    if hostname.is_empty()
        || last.starts_with(|c: char| c.is_ascii_digit())
        || !hostname
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        || hostname.starts_with(['.', '-'])
        || hostname.contains("..")
    {
        return None;
    }
    let labels: Vec<&str> = hostname.split('.').collect();
    let has_label = |label: &str| labels.contains(&label);
    let provider = |kind: &str, name: &str, base_url: String| {
        Some(Some(
            json!({ "kind": kind, "name": name, "baseUrl": base_url }),
        ))
    };
    if hostname == "git.cafe" || hostname == "staging.git.cafe" {
        return provider("gitcafe", "GitCafe", format!("https://{hostname}"));
    }
    if hostname == "source.tanstack.com" {
        return provider(
            "tanstack-source",
            "TanStack Source",
            "https://source.tanstack.com".into(),
        );
    }
    if hostname == "origin.cursor.com" {
        return provider(
            "cursor-origin",
            "Cursor Origin",
            "https://cursor.com/codebase".into(),
        );
    }
    if hostname == "codeberg.org" || has_label("forgejo") || has_label("gitea") {
        let lower = trimmed.to_ascii_lowercase();
        let base_url = if lower.starts_with("https:") || lower.starts_with("http:") {
            // `new URL(remoteUrl).origin`: only the plain `scheme://host` form is matched.
            let scheme = if lower.starts_with("https:") {
                "https"
            } else {
                "http"
            };
            if !lower.starts_with(&format!("{scheme}://")) {
                return None;
            }
            format!("{scheme}://{hostname}")
        } else {
            format!("https://{hostname}")
        };
        return provider("forgejo", "Forgejo", base_url);
    }
    if hostname == "github.com" || hostname.ends_with(".ghe.com") || has_label("github") {
        let name = if hostname == "github.com" {
            "GitHub"
        } else {
            "GitHub Self-Hosted"
        };
        return provider("github", name, format!("https://{hostname}"));
    }
    if hostname == "gitlab.com" || has_label("gitlab") {
        let name = if hostname == "gitlab.com" {
            "GitLab"
        } else {
            "GitLab Self-Hosted"
        };
        return provider("gitlab", name, format!("https://{hostname}"));
    }
    if hostname == "dev.azure.com"
        || hostname.ends_with(".dev.azure.com")
        || hostname.ends_with(".visualstudio.com")
    {
        return provider(
            "azure-devops",
            "Azure DevOps",
            format!("https://{hostname}"),
        );
    }
    if hostname == "bitbucket.org" || hostname.ends_with(".bitbucket.org") {
        return provider("bitbucket", "Bitbucket", "https://bitbucket.org".into());
    }
    if has_label("bitbucket") {
        return provider(
            "bitbucket",
            "Bitbucket Self-Hosted",
            format!("https://{hostname}"),
        );
    }
    // Node asks the provider registry about unknown hosts.
    None
}

struct RemoteHost {
    trimmed: String,
    /// Lower case, without a port (ports hand back).
    host: String,
}

/// `parseGitRemoteHost` for the forms this port matches. `None` hands back.
fn remote_host(remote_url: &str) -> Option<Option<RemoteHost>> {
    if !remote_url.is_ascii() {
        return None;
    }
    let trimmed = remote_url.trim();
    if trimmed.is_empty() {
        return Some(None);
    }
    let found = |host: &str| {
        Some(Some(RemoteHost {
            trimmed: trimmed.to_string(),
            host: host.to_ascii_lowercase(),
        }))
    };
    if let Some(host) = scp_host(trimmed).or_else(|| userless_scp_host(trimmed)) {
        return found(host);
    }
    // `new URL` throws without a scheme: a path.
    let Some((scheme, rest)) = trimmed.split_once(':') else {
        return Some(None);
    };
    let valid_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid_scheme {
        return Some(None);
    }
    let scheme = scheme.to_ascii_lowercase();
    let special = matches!(
        scheme.as_str(),
        "http" | "https" | "ftp" | "ws" | "wss" | "file"
    );
    if special && (rest.contains('\\') || !rest.starts_with("//")) {
        return None;
    }
    let Some(after) = rest.strip_prefix("//") else {
        // A non-special scheme without an authority, such as a drive letter, has no host.
        return Some(None);
    };
    let authority = after.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if host.is_empty() {
        return if scheme == "file" || !special {
            Some(None)
        } else {
            None
        };
    }
    if scheme == "file" || host.contains([':', '[', '%']) {
        return None;
    }
    found(host)
}

/// `^[a-zA-Z0-9._-]+@([^:/]+):`.
fn scp_host(text: &str) -> Option<&str> {
    let (user, rest) = text.split_once('@')?;
    if user.is_empty()
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    let end = rest.find([':', '/'])?;
    let host = rest.get(..end)?;
    (!host.is_empty() && rest.get(end..)?.starts_with(':')).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_porcelain_records() {
        let stdout = [
            "# branch.oid 1234",
            "# branch.head feature",
            "1 .M N... 100644 100644 100644 aaa bbb src/a b.ts",
            "2 R. N... 100644 100644 100644 aaa bbb R100 new.ts",
            "old.ts",
            "? untracked dir/",
            "u UU N... 100644 100644 100644 100644 a b c conflict.ts",
            "",
        ]
        .join("\0");
        let parsed = parse_status(&stdout);
        assert_eq!(parsed.ref_name.as_deref(), Some("feature"));
        assert_eq!(parsed.head_oid.as_deref(), Some("1234"));
        assert!(parsed.has_working_tree_changes);
        assert_eq!(
            parsed.changed_files,
            [
                "src/a b.ts",
                "new.ts",
                "old.ts",
                "untracked dir/",
                "conflict.ts"
            ]
        );
        assert_eq!(parsed.untracked_roots, ["untracked dir/"]);
    }

    #[test]
    fn status_skips_lossy_names_and_lists_the_other_changes() {
        let stdout = "# branch.oid 1\0# branch.head main\0? changed.txt\0? bad-\u{FFFD}.txt\0";
        let parsed = parse_status(stdout);
        assert!(parsed.has_working_tree_changes);
        assert_eq!(parsed.changed_files, ["changed.txt"]);
    }

    #[test]
    fn reads_detached_and_unborn_heads() {
        let detached = parse_status("# branch.oid abc\0# branch.head (detached)\0");
        assert_eq!(detached.ref_name, None);
        assert_eq!(detached.head_oid.as_deref(), Some("abc"));
        let unborn = parse_status("# branch.oid (initial)\0# branch.head main\0");
        assert_eq!(unborn.ref_name.as_deref(), Some("main"));
        assert_eq!(unborn.head_oid, None);
        assert!(!unborn.has_working_tree_changes);
    }

    #[test]
    fn parses_numstat_with_renames_and_binaries() {
        let stdout = "3\t1\ta.ts\0-\t-\tbin.png\0\x32\t0\t\0old.ts\0new.ts\0";
        let entries = parse_numstat(stdout).unwrap_or_default();
        let simple: Vec<(&str, u64, u64)> = entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.additions, entry.deletions))
            .collect();
        assert_eq!(
            simple,
            [("a.ts", 3, 1), ("bin.png", 0, 0), ("new.ts", 2, 0)]
        );
    }

    #[test]
    fn recognizes_known_hosts_and_hands_back_unknown_ones() {
        let github = json!({ "kind": "github", "name": "GitHub", "baseUrl": "https://github.com" });
        for url in [
            "git@github.com:owner/repo.git",
            "https://github.com/owner/repo.git",
            "https://user@GitHub.com/owner/repo",
            "ssh://git@github.com/owner/repo.git",
            "github.com:owner/repo",
        ] {
            assert_eq!(recognize_remote(url), Some(Some(github.clone())), "{url}");
        }
        for url in [
            "C:/repos/origin.git",
            "/srv/repo.git",
            "../origin",
            "C:\\x\\y",
        ] {
            assert_eq!(recognize_remote(url), Some(None), "{url}");
        }
        for url in [
            "https://example.com/owner/repo",
            "https://github.com:8443/owner/repo",
            "file://server/share/repo",
            "https://1.2.3.4/repo",
        ] {
            assert_eq!(recognize_remote(url), None, "{url}");
        }
        assert_eq!(
            recognize_remote("http://gitea.example.com/o/r"),
            Some(Some(json!({
                "kind": "forgejo",
                "name": "Forgejo",
                "baseUrl": "http://gitea.example.com",
            })))
        );
    }

    /// Prints `read_local_status` for each directory listed in the file named by
    /// `ORTRES_VCS_LOCAL_CWDS`, one `cwd<TAB>json` line each, for the Node comparison.
    #[tokio::test]
    #[ignore = "comparison harness"]
    async fn print_local_status() {
        let Ok(list) = std::env::var("ORTRES_VCS_LOCAL_CWDS") else {
            return;
        };
        let include = std::env::var("ORTRES_VCS_LOCAL_BRANCH_CHANGES").as_deref() != Ok("0");
        let git = std::env::var("ORTRES_GIT").unwrap_or_else(|_| "git".into());
        let text = std::fs::read_to_string(list).unwrap_or_default();
        for cwd in text.lines().filter(|line| !line.is_empty()) {
            let value = read_local_status(&Caches::default(), &git, cwd, include).await;
            let json = value.map_or_else(|| "null".to_string(), |value| value.to_string());
            println!("VCSLOCAL\t{cwd}\t{json}");
        }
    }
}
