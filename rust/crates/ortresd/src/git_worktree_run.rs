#![allow(dead_code)]
//! `createWorktree` and `removeWorktree` from `GitVcsDriverCore.ts`, with
//! `removeLinkedWorktree` from `worktreeRemoval.ts`, assembled from the pieces of
//! P14 (`git_worktree_add`), P15 (`git_worktree_remove`) and S15 (`git_branch_run`).
//!
//! Neither write can be handed to Node once git has written, so every case Rust does
//! not own is answered with `GitFailure::Deferred` before the first write:
//!
//! - a `t3.json` at the ref that the Rust parser may read otherwise than Node's
//!   (`parsers_may_differ`);
//! - paths that are not a plain `C:\…` (Windows) or `/…` root, which `path.resolve`
//!   would read in ways not ported here.
//!
//! Cancellation is the caller's, with [`CreationAttempt`]; the shared-config lock is taken
//! through the caller's `ConfigLock` (S17, `vcs_write`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::Notify;
use tokio::task::JoinHandle;

use ortres_fs::read_file::{
    is_plain_root, node_realpath, resolve_absolute, root_length, separator,
};
use ortres_orchestration::thread_launch_service::CreateWorktreeProgress;
use ortres_shared::js_text::js_trim;
use ortres_shared::t3_project_file::parse_t3_project_file;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::git_branch_run::{create_branch_at, delete_local_branch, prune_worktrees};
use crate::git_command_error::{context_error, message_of, plain_error, utf16_len};
use crate::git_execute::{
    GitFailure, GitResult, GitRun, execute_git, execute_git_watched, retry_while_config_locked,
};
use crate::git_failure_detail::is_missing_worktree_stderr;
use crate::git_failure_reason::is_non_repository_stderr;
use crate::git_switch_ref::{parse_remote_names, parse_remote_ref_with_remote_names};
use crate::git_worktree_add::{
    ADD_FAILED_DETAIL, AddRetry, CHECKOUT_FAILED_DETAIL, OPTION_LIKE_REF_DETAIL, add_args,
    add_help_args, add_retry, check_ref_names, checkout_workers, folder_name, location_detail,
    lock_reason, numbered_folder, sparse_checkout_args, sparse_set_args, supports_lock_reason,
    target_branch,
};
use crate::git_worktree_remove::{
    REMOVE_COMMAND, REMOVE_FAILED_DETAIL, SUBMODULES_DETAIL, absolute_git_dir_args, busy_detail,
    delete_failed_detail, final_remove_args, git_common_dir_args, gitdir_file_text, gitlink_paths,
    lock_unreadable_detail, locked_detail, ls_files_args, modified_detail, not_a_worktree_detail,
    remove_args, replace_failed_detail, status_args, trash_name,
};
use crate::list_refs::{remote_names, trim_ascii};
use crate::project::project_service::blocking;
use crate::workspace::workspace_lease::outlive;
use crate::worktree_checkout_cache::{CacheCreate, WorktreeCheckoutCache};

const CREATE_OPERATION: &str = "GitVcsDriver.createWorktree";
const REMOVE_OPERATION: &str = "GitVcsDriver.removeWorktree";
const ADD_COMMAND: &str = "git worktree add";
const SPAWN_FAILED_DETAIL: &str = "Failed to spawn Git process.";
/// `WORKTREE_REMOVE_TIMEOUT_MS` and `WORKTREE_INDEX_REFRESH_TIMEOUT_MS`: five minutes.
const LONG_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// `INDEX_LIST_MAX_BYTES` in `worktreeRemoval.ts`.
const INDEX_LIST_MAX_BYTES: usize = 64 * 1024 * 1024;

/// `VcsCreateWorktreeInput`.
#[derive(Debug, Clone, Copy)]
pub struct CreateWorktreeInput<'a> {
    pub cwd: &'a str,
    pub ref_name: &'a str,
    pub new_ref_name: Option<&'a str>,
    pub base_ref_name: Option<&'a str>,
    /// `null` on the wire: the managed folder.
    pub path: Option<&'a str>,
}

/// What one creation did, for a caller that may drop it and then clean up after it with
/// [`abandon_worktree`].
pub struct CreationAttempt {
    lock_reason: String,
    branch_made: AtomicBool,
    /// Where the checkout is, once it is done and the caller's.
    claimed: Arc<OnceLock<String>>,
}

impl CreationAttempt {
    /// Tells `claimed` where the checkout is.
    pub fn claiming(claimed: Arc<OnceLock<String>>) -> Self {
        Self {
            lock_reason: lock_reason(&uuid::Uuid::new_v4().to_string()),
            branch_made: AtomicBool::new(false),
            claimed,
        }
    }
}

/// `CreateWorktreeOptions` as `GitManager.createWorktree` fills them.
#[derive(Clone, Copy)]
pub struct CreateWorktreeOptions<'a> {
    /// `settings.worktreesDirectory` (`""` = the default folder).
    pub worktrees_directory: &'a str,
    /// `ServerConfig.worktreesDir`.
    pub default_worktrees_dir: &'a str,
    /// `HostProcess.HomeDirectory`.
    pub home: &'a str,
    /// The resolved `worktreeSubmodules` setting; `None` defers to the checkout's `t3.json`.
    pub submodules: Option<&'a str>,
    /// Set where `settings.fastWorktreeCheckout` is on and the platform can clone a checkout.
    pub checkout_cache: Option<&'a Arc<WorktreeCheckoutCache>>,
    /// Called once the files are checked out. What follows only adds to a worktree that is in use.
    pub on_checked_out: Option<&'a (dyn Fn() + Sync)>,
    pub progress: Option<&'a dyn CreateWorktreeProgress>,
    pub attempt: Option<&'a CreationAttempt>,
}

static CHECKOUT_PROGRESS_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"Updating files:\s+([0-9]+)%\s+\([0-9]+/[0-9]+\)").ok());

/// The `percent` of `parseGitCheckoutProgressLine`.
fn checkout_percent(line: &str) -> Option<i64> {
    let found = CHECKOUT_PROGRESS_LINE.as_ref()?.captures(line)?;
    let percent = found[1].parse::<i64>().unwrap_or(100);
    Some(percent.min(100))
}

/// Runs a checkout, whose percentages Git prints to a pipe only with `GIT_PROGRESS_DELAY=0`.
async fn run_checkout(
    git: &str,
    run: &mut GitRun<'_>,
    progress: Option<&dyn CreateWorktreeProgress>,
) -> Result<GitResult, GitFailure> {
    let Some(progress) = progress else {
        return execute_git(git, run).await;
    };
    (run.env).push(("GIT_PROGRESS_DELAY".to_string(), "0".to_string()));
    let on_line = |line: &str| {
        if let Some(percent) = checkout_percent(line) {
            progress.on_checkout_progress(percent);
        }
    };
    execute_git_watched(git, run, Some(&on_line)).await
}

/// What `createWorktree` does when it is cancelled: before its checkout was claimed it removes the
/// registration that carries the attempt's lock reason, and the branch it made. A claimed worktree
/// only loses the lock.
pub async fn abandon_worktree<L: ConfigLock>(
    git: &str,
    cwd: &str,
    branch: &str,
    attempt: &CreationAttempt,
    config_lock: &L,
) {
    if !attempt.branch_made.load(Ordering::Acquire) {
        return;
    }
    let claimed = attempt.claimed.get().is_some();
    let released = release_worktree_registration(git, cwd, &attempt.lock_reason, !claimed).await;
    let cleaned = match released {
        Ok(()) if claimed => return,
        Ok(()) => under_lock(config_lock, delete_local_branch(git, cwd, branch, true)).await,
        Err(error) => Err(error),
    };
    if let Err(cause) = cleaned {
        tracing::warn!(
            cwd,
            branch,
            ?cause,
            "could not clean up a failed worktree or its branch"
        );
    }
}

/// The repository's shared-config lock (`withSharedConfigLock` in `GitVcsDriverCore.ts`),
/// which Node takes around each `.git/config` write of `createWorktree`: `git branch`,
/// `sparse-checkout set`, `submodule init` and the cleanup `git branch -D`.
pub trait ConfigLock: Sync {
    type Guard: Send;
    /// Holds the lock until `release`; `None` when it could not be taken.
    fn hold(&self) -> impl Future<Output = Option<Self::Guard>> + Send;
    fn release(&self, guard: Self::Guard) -> impl Future<Output = ()> + Send;
    /// Whether a write must be left out when the lock is not given.
    fn required(&self) -> bool {
        false
    }
}

/// No lock, for a caller that is alone with the repository.
pub struct NoConfigLock;

impl ConfigLock for NoConfigLock {
    type Guard = ();
    async fn hold(&self) -> Option<()> {
        Some(())
    }
    async fn release(&self, (): ()) {}
}

/// `under_lock`, or `None` with nothing run where the lock is required and not given.
pub(crate) async fn when_locked<L: ConfigLock, T>(
    lock: &L,
    work: impl Future<Output = T>,
) -> Option<T> {
    let guard = lock.hold().await;
    if guard.is_none() && lock.required() {
        return None;
    }
    let result = work.await;
    if let Some(guard) = guard {
        lock.release(guard).await;
    }
    Some(result)
}

/// Runs `work` under the lock when it can be taken, and without it otherwise: for the writes
/// after the first, which can no longer hand back. Git's own `config.lock` then refuses one of
/// two racing writers rather than letting them corrupt the file.
pub(crate) async fn under_lock<L: ConfigLock, T>(lock: &L, work: impl Future<Output = T>) -> T {
    let guard = lock.hold().await;
    let result = work.await;
    if let Some(guard) = guard {
        lock.release(guard).await;
    }
    result
}

// ---------------------------------------------------------------- paths

fn sep() -> char {
    separator()
}

fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// `path.resolve(base, target)` for the forms this port reads exactly; `None` otherwise.
fn resolve_in(base: &str, target: &str) -> Option<String> {
    if is_plain_root(target) {
        return Some(resolve_absolute(target));
    }
    let rooted = target.starts_with(is_sep) || (cfg!(windows) && target.contains(':'));
    if rooted || !is_plain_root(base) {
        return None;
    }
    Some(resolve_absolute(&format!("{base}{}{target}", sep())))
}

/// `path.join` of an absolute, resolved `base` and plain segments.
fn join(base: &str, name: &str) -> String {
    resolve_absolute(&format!("{base}{}{name}", sep()))
}

/// `path.dirname` of a resolved absolute path.
fn dirname(path: &str) -> String {
    match path.rfind(is_sep) {
        Some(index) => {
            let end = index.max(root_length(path)).min(path.len());
            path[..end].to_string()
        }
        None => path.to_string(),
    }
}

/// `path.basename` of a resolved absolute path.
fn basename(path: &str) -> &str {
    match path.rfind(is_sep) {
        Some(index) => &path[index + 1..],
        None => path,
    }
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn realpath(path: &str) -> Option<String> {
    node_realpath(path).ok()
}

/// `resolveWorktreesDirectory`: `Ok(None)` for Node's `null`, `Err(())` to hand back.
fn worktrees_parent(options: &CreateWorktreeOptions<'_>) -> Result<Option<String>, ()> {
    if options.worktrees_directory.is_empty() {
        return Ok(Some(options.default_worktrees_dir.to_string()));
    }
    let expanded = ortres_paths::expand_home_path(options.worktrees_directory, options.home);
    let absolute = if cfg!(windows) {
        expanded.starts_with(['/', '\\'])
            || (expanded.len() >= 3
                && expanded.as_bytes()[0].is_ascii_alphabetic()
                && expanded.as_bytes()[1] == b':'
                && matches!(expanded.as_bytes()[2], b'/' | b'\\'))
    } else {
        expanded.starts_with('/')
    };
    if !absolute {
        return Ok(None);
    }
    if !is_plain_root(&expanded) {
        return Err(());
    }
    let resolved = resolve_absolute(&expanded);
    if dirname(&resolved) == resolved {
        return Ok(None);
    }
    Ok(Some(resolved))
}

// ---------------------------------------------------------------- git runs

fn stable(mut run: GitRun<'_>) -> GitRun<'_> {
    run.env.push(("LANGUAGE".to_string(), "C".to_string()));
    run
}

fn spawn_failed(run: &GitRun<'_>) -> GitFailure {
    GitFailure::Error(context_error(
        run.operation,
        run.cwd,
        &run.args,
        SPAWN_FAILED_DETAIL,
    ))
}

/// `execute_git`, turning a hand-back into Node's spawn error once git has written.
async fn run_git(git: &str, run: &GitRun<'_>, wrote: bool) -> Result<GitResult, GitFailure> {
    match execute_git(git, run).await {
        Err(GitFailure::Deferred) if wrote => Err(spawn_failed(run)),
        other => other,
    }
}

/// `readGitCommonDir` with `resolveGitCommonDirOutput`.
async fn read_git_common_dir(git: &str, cwd: &str) -> Result<Option<String>, GitFailure> {
    let mut run = stable(GitRun::new(
        "GitVcsDriver.resolveRepositoryPaths.commonDir",
        cwd,
        git_common_dir_args(),
    ));
    run.timeout = Some(Duration::from_secs(5));
    run.allow_non_zero_exit = true;
    let result = execute_git(git, &run).await?;
    if result.exit_code != Some(0) {
        if is_non_repository_stderr(result.stderr.trim()) {
            return Ok(None);
        }
        let mut map = match context_error(run.operation, cwd, &run.args, "") {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        map.remove("detail");
        if let Some(code) = result.exit_code {
            map.insert("exitCode".to_string(), Value::from(code));
        }
        map.insert(
            "stdoutLength".to_string(),
            Value::from(utf16_len(&result.stdout)),
        );
        map.insert(
            "stderrLength".to_string(),
            Value::from(utf16_len(&result.stderr)),
        );
        map.insert(
            "detail".to_string(),
            Value::String("Failed to resolve the Git common directory.".to_string()),
        );
        return Err(GitFailure::Error(Value::Object(map)));
    }
    let output = result
        .stdout
        .strip_suffix('\n')
        .unwrap_or(&result.stdout)
        .to_string();
    let physical_cwd = realpath(cwd).unwrap_or_else(|| cwd.to_string());
    let resolved = if is_plain_root(&output) {
        resolve_absolute(&output)
    } else {
        resolve_in(&physical_cwd, &output).unwrap_or(output)
    };
    Ok(Some(realpath(&resolved).unwrap_or(resolved)))
}

fn random_u24() -> u32 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]])
}

// ---------------------------------------------------------------- createWorktree

/// `T3_PROJECT_FILE_PATH_MAX_LENGTH`, the shorter of the two length limits of `t3.json`.
const PATH_MAX_LENGTH: usize = 512;

/// Where the string literal opened at `start` ends.
fn literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => return Some(at + 1),
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
    None
}

/// Node also measures a string before trimming it, so one padded past its limit makes the whole
/// file invalid there.
fn has_padded_long_string(contents: &str) -> bool {
    let bytes = contents.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let next = bytes.get(at + 1);
        if bytes[at] == b'"'
            && let Some(end) = literal_end(bytes, at)
        {
            let literal = &contents[at..end];
            if literal.len() > PATH_MAX_LENGTH
                && serde_json::from_str::<String>(literal)
                    .is_ok_and(|text| utf16_len(&text) > PATH_MAX_LENGTH && js_trim(&text) != text)
            {
                return true;
            }
            at = end;
        } else if bytes[at] == b'/' && next == Some(&b'/') {
            while at < bytes.len() && !matches!(bytes[at], b'\r' | b'\n') {
                at += 1;
            }
        } else if bytes[at] == b'/'
            && next == Some(&b'*')
            && let Some(close) = contents[at + 2..].find("*/")
        {
            at += close + 4;
        } else {
            at += 1;
        }
    }
    false
}

/// What `JSON.parse` reads and `serde_json` refuses: lone surrogates, numbers out of range and
/// nesting from 128 deep. It over-counts, which only hands an invalid file to Node.
fn beyond_serde_json(contents: &str) -> bool {
    let bytes = contents.as_bytes();
    let surrogate = contents.match_indices("\\u").any(|(at, _)| {
        matches!(bytes.get(at + 2), Some(b'd' | b'D'))
            && matches!(
                bytes.get(at + 3),
                Some(b'8' | b'9' | b'a'..=b'f' | b'A'..=b'F')
            )
    });
    let long_number = contents
        .split(|c: char| !c.is_ascii_digit())
        .any(|digits| digits.len() >= 100);
    let large_exponent = bytes.windows(2).enumerate().any(|(at, pair)| {
        if !(pair[0].is_ascii_digit() && matches!(pair[1], b'e' | b'E')) {
            return false;
        }
        let rest = &bytes[at + 2..];
        let rest = match rest.first() {
            Some(b'+' | b'-') => &rest[1..],
            _ => rest,
        };
        rest.len() >= 3 && rest[..3].iter().all(u8::is_ascii_digit)
    });
    let open = bytes.iter().filter(|&&b| matches!(b, b'[' | b'{')).count();
    surrogate || long_number || large_exponent || open > 127
}

/// Whether Node's `parseT3ProjectFile` may answer otherwise than the Rust port, which answered
/// `decoded`.
pub(crate) fn parsers_may_differ(contents: &str, decoded: bool) -> bool {
    if ortres_fs::collation::alone() {
        return false;
    }
    // Node's string pattern stops at a backslash before a line break, so it strips what follows.
    let broken_escape = contents
        .match_indices('\\')
        .any(|(at, _)| contents[at + 1..].starts_with(['\n', '\r', '\u{2028}', '\u{2029}']));
    // With `raw_value`, `serde_json` gives this key a meaning of its own, escaped or not.
    let private_key = contents.contains("serde_json::private")
        || contents
            .match_indices("\\u00")
            .any(|(at, _)| matches!(contents.as_bytes().get(at + 4), Some(b'2'..=b'7')));
    broken_escape
        || private_key
        || if decoded {
            has_padded_long_string(contents)
        } else {
            beyond_serde_json(contents)
        }
}

/// `t3.json` at the ref: `Ok(None)` when git has none or it does not decode, `Err(())` to hand
/// back.
fn decode_project_file(
    cwd: &str,
    git_ref: &str,
    result: &GitResult,
) -> Result<Option<Map<String, Value>>, ()> {
    if result.exit_code != Some(0) {
        return Ok(None);
    }
    let file = parse_t3_project_file(&result.stdout);
    if parsers_may_differ(&result.stdout, file.is_some()) {
        return Err(());
    }
    if file.is_none() {
        tracing::warn!(
            cwd,
            "ref" = git_ref,
            "t3.json is invalid; checking out the full worktree"
        );
    }
    Ok(file)
}

/// Whether `create_worktree_claimed` reads the `t3.json` at `git_ref` as Node does, so that it
/// does not hand back over it.
pub(crate) async fn reads_project_file(git: &str, cwd: &str, git_ref: &str) -> bool {
    let show = vec!["show".to_string(), format!("{git_ref}:t3.json")];
    let mut run = GitRun::new("GitVcsDriver.createWorktree.readProjectFile", cwd, show);
    run.allow_non_zero_exit = true;
    match execute_git(git, &run).await {
        Ok(shown) => decode_project_file(cwd, git_ref, &shown).is_ok(),
        Err(_) => false,
    }
}

/// Whether the folder new worktrees go in is one this server resolves as Node does.
pub(crate) fn plans_plain_parent(options: &CreateWorktreeOptions<'_>) -> bool {
    match worktrees_parent(options) {
        Ok(Some(parent)) => is_plain_root(&parent),
        // Node refuses the setting with the same words.
        Ok(None) => true,
        Err(()) => false,
    }
}

fn strip_dot_slashes(path: &str) -> &str {
    let mut rest = path;
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest
}

/// `readWorktreeSparsePatterns` after the `t3.json` read.
async fn read_sparse_patterns(
    git: &str,
    cwd: &str,
    ref_name: &str,
    file: Option<&Map<String, Value>>,
) -> Result<Option<String>, GitFailure> {
    let Some(named) = file
        .and_then(|file| file.get("worktreeSparsePatternsPath"))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    let git_ref = if ref_name == "-" { "@{-1}" } else { ref_name };
    let patterns_path = strip_dot_slashes(named);
    let patterns = if patterns_path.split('/').any(|segment| segment == "..") {
        None
    } else {
        let mut run = GitRun::new(
            "GitVcsDriver.createWorktree.readSparsePatterns",
            cwd,
            vec![
                "cat-file".to_string(),
                "blob".to_string(),
                format!("{git_ref}:{patterns_path}"),
            ],
        );
        run.allow_non_zero_exit = true;
        Some(execute_git(git, &run).await?)
    };
    match patterns {
        Some(result) if result.exit_code == Some(0) => Ok(Some(result.stdout)),
        _ => Err(GitFailure::Error(plain_error(
            CREATE_OPERATION,
            ADD_COMMAND,
            cwd,
            &format!(
                "t3.json names the sparse-checkout pattern file \"{named}\", which is not a file in {ref_name}."
            ),
        ))),
    }
}

/// `releaseWorktreeRegistration`: unlocks (and with `remove` removes) every worktree whose
/// lock file holds `reason`.
async fn release_worktree_registration(
    git: &str,
    cwd: &str,
    reason: &str,
    remove: bool,
) -> Result<(), GitFailure> {
    let Some(common_dir) = read_git_common_dir(git, cwd).await? else {
        return Ok(());
    };
    let registrations = join(&common_dir, "worktrees");
    let entries = match std::fs::read_dir(&registrations) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            return Err(GitFailure::Error(plain_error(
                CREATE_OPERATION,
                ADD_COMMAND,
                cwd,
                "Could not read the worktree registrations.",
            )));
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let admin_dir = join(&registrations, &name);
        let locked = std::fs::read_to_string(join(&admin_dir, "locked")).unwrap_or_default();
        if strip_line_end(&locked) != reason {
            continue;
        }
        let Ok(gitdir) = std::fs::read_to_string(join(&admin_dir, "gitdir")) else {
            return Err(GitFailure::Error(plain_error(
                CREATE_OPERATION,
                ADD_COMMAND,
                cwd,
                "Could not read a worktree registration.",
            )));
        };
        let Some(gitdir_path) = resolve_in(&admin_dir, strip_line_end(&gitdir)) else {
            continue;
        };
        let registered = dirname(&gitdir_path);
        let unlock = GitRun::new(
            "GitVcsDriver.createWorktree.unlock",
            cwd,
            vec![
                "worktree".to_string(),
                "unlock".to_string(),
                "--".to_string(),
                registered.clone(),
            ],
        );
        run_git(git, &unlock, true).await?;
        if remove {
            remove_worktree(git, cwd, &registered, true).await?;
        }
    }
    Ok(())
}

/// `text.replace(/\r?\n$/, "")`.
fn strip_line_end(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
}

/// The managed folder for `target_branch`, numbered past folders that already exist.
fn managed_worktree_path(parent: &str, repo_name: &str, common_dir: &str, branch: &str) -> String {
    let base = join(&join(parent, repo_name), &folder_name(common_dir, branch));
    let mut attempt = 0;
    loop {
        let candidate = numbered_folder(&base, attempt);
        if !exists(&candidate) {
            return candidate;
        }
        attempt += 1;
    }
}

/// `GitVcsDriver.createWorktree`: `VcsCreateWorktreeResult` JSON or the error.
pub async fn create_worktree(
    git: &str,
    input: CreateWorktreeInput<'_>,
    options: CreateWorktreeOptions<'_>,
) -> Result<Value, GitFailure> {
    create_worktree_locked(git, input, options, &NoConfigLock).await
}

/// `create_worktree` with Node's shared-config lock around its config writes. The first
/// write, `git branch` (or `worktree add` with sparse patterns), waits for the lock and hands
/// back when it is not given.
pub async fn create_worktree_locked<L: ConfigLock>(
    git: &str,
    input: CreateWorktreeInput<'_>,
    options: CreateWorktreeOptions<'_>,
    config_lock: &L,
) -> Result<Value, GitFailure> {
    let unclaimed = None::<fn(String) -> std::future::Ready<()>>;
    create_worktree_claimed(git, input, options, config_lock, unclaimed).await
}

/// `create_worktree_locked` with Node's `progress.onWorktreeClaimed`, awaited once the files are
/// checked out and before submodules. Node makes it uninterruptible: `claim` must see to that.
pub async fn create_worktree_claimed<L, C, F>(
    git: &str,
    input: CreateWorktreeInput<'_>,
    options: CreateWorktreeOptions<'_>,
    config_lock: &L,
    claim: Option<C>,
) -> Result<Value, GitFailure>
where
    L: ConfigLock,
    C: FnOnce(String) -> F + Send,
    F: Future<Output = ()> + Send,
{
    let cwd = input.cwd;
    if let Err(detail) = check_ref_names(input.ref_name, input.new_ref_name) {
        debug_assert_eq!(detail, OPTION_LIKE_REF_DETAIL);
        return Err(GitFailure::Error(plain_error(
            CREATE_OPERATION,
            "git",
            cwd,
            detail,
        )));
    }
    // Git reports the prefix from its physical cwd, so aliases and 8.3 names need no comparison.
    let mut prefix_run = stable(GitRun::new(
        "GitVcsDriver.createWorktree.checkRoot",
        cwd,
        vec!["rev-parse".to_string(), "--show-prefix".to_string()],
    ));
    prefix_run.timeout = Some(Duration::from_secs(5));
    let prefix = execute_git(git, &prefix_run).await?;
    // A tracked subfolder is a monorepo package; an untracked one only sits inside the repository.
    if !prefix.stdout.trim().is_empty() {
        let mut tracked_run = stable(GitRun::new(
            "GitVcsDriver.createWorktree.checkTracked",
            cwd,
            vec![
                "rev-parse".to_string(),
                "--verify".to_string(),
                "--quiet".to_string(),
                "HEAD:./".to_string(),
            ],
        ));
        tracked_run.timeout = Some(Duration::from_secs(5));
        tracked_run.allow_non_zero_exit = true;
        let tracked = execute_git(git, &tracked_run).await?;
        if tracked.exit_code != Some(0) {
            let mut root_run = stable(GitRun::new(
                "GitVcsDriver.createWorktree.findRoot",
                cwd,
                vec!["rev-parse".to_string(), "--show-toplevel".to_string()],
            ));
            root_run.timeout = Some(Duration::from_secs(5));
            root_run.allow_non_zero_exit = true;
            let repository_root = execute_git(git, &root_run)
                .await
                .ok()
                .filter(|result| result.exit_code == Some(0))
                .map(|result| result.stdout.trim().to_owned())
                .filter(|root| !root.is_empty())
                .unwrap_or_else(|| "an ancestor folder".to_owned());
            return Err(GitFailure::Error(plain_error(
                CREATE_OPERATION,
                ADD_COMMAND,
                cwd,
                &format!(
                    "Cannot create a worktree from \"{cwd}\" because it is not tracked by the Git repository at \"{repository_root}\" that contains it. Add the repository root as a project to create a worktree of that repository, or run git init in the project folder to give it its own repository."
                ),
            )));
        }
    }
    if !is_plain_root(cwd) {
        return Err(GitFailure::Deferred);
    }
    let branch = target_branch(input.ref_name, input.new_ref_name);
    let resolved_cwd = resolve_absolute(cwd);
    let repo_name = basename(&resolved_cwd).to_string();

    let worktree_path = match input.path {
        Some(path) => resolve_in(cwd, path).ok_or(GitFailure::Deferred)?,
        None => {
            let parent = match worktrees_parent(&options) {
                Ok(Some(parent)) => parent,
                Ok(None) => {
                    return Err(GitFailure::Error(plain_error(
                        CREATE_OPERATION,
                        ADD_COMMAND,
                        cwd,
                        &location_detail(options.worktrees_directory),
                    )));
                }
                Err(()) => return Err(GitFailure::Deferred),
            };
            if !is_plain_root(&parent) {
                return Err(GitFailure::Deferred);
            }
            let common_dir = read_git_common_dir(git, cwd)
                .await?
                .unwrap_or_else(|| "null".to_string());
            managed_worktree_path(&parent, &repo_name, &common_dir, branch)
        }
    };

    // t3.json at the ref: its sparse patterns now, its `worktreeSubmodules` after the checkout
    // (Node reads the same commit again as the new worktree's HEAD).
    let git_ref = if input.ref_name == "-" {
        "@{-1}"
    } else {
        input.ref_name
    };
    let mut project_run = GitRun::new(
        "GitVcsDriver.createWorktree.readProjectFile",
        cwd,
        vec!["show".to_string(), format!("{git_ref}:t3.json")],
    );
    project_run.allow_non_zero_exit = true;
    let project = execute_git(git, &project_run).await?;
    let file = decode_project_file(cwd, git_ref, &project).map_err(|()| GitFailure::Deferred)?;
    let sparse_patterns = read_sparse_patterns(git, cwd, input.ref_name, file.as_ref()).await?;

    let lock = match input.new_ref_name {
        Some(_) => {
            let mut help = GitRun::new(
                "GitVcsDriver.createWorktree.capabilities",
                cwd,
                add_help_args(),
            );
            help.allow_non_zero_exit = true;
            let help = execute_git(git, &help).await?;
            supports_lock_reason(&help.stdout, &help.stderr).then(|| match options.attempt {
                Some(attempt) => attempt.lock_reason.clone(),
                None => lock_reason(&uuid::Uuid::new_v4().to_string()),
            })
        }
        None => None,
    };

    // Taken before the first write, so a lock not given hands back with nothing written. With
    // sparse patterns it is held through `sparse-checkout set`: the `worktree add --no-checkout`
    // in between is quick, and a second wait there could no longer hand back.
    let mut config = if input.new_ref_name.is_some() || sparse_patterns.is_some() {
        Some(config_lock.hold().await.ok_or(GitFailure::Deferred)?)
    } else {
        None
    };

    let mut wrote = false;
    if let Some(new_ref_name) = input.new_ref_name {
        let created = create_branch_at(
            git,
            "GitVcsDriver.createWorktree.createBranch",
            cwd,
            new_ref_name,
            input.ref_name,
            "git branch failed",
        )
        .await;
        if let Some(attempt) = options.attempt {
            attempt
                .branch_made
                .store(created.is_ok(), Ordering::Release);
        }
        if (created.is_err() || sparse_patterns.is_none())
            && let Some(guard) = config.take()
        {
            config_lock.release(guard).await;
        }
        created?;
        wrote = true;
    }
    let checkout_ref = input.new_ref_name.unwrap_or(input.ref_name);

    let mut config_run = GitRun::new(
        "GitVcsDriver.readConfigValue",
        cwd,
        vec![
            "config".to_string(),
            "--get".to_string(),
            "checkout.workers".to_string(),
        ],
    );
    config_run.allow_non_zero_exit = true;
    let configured = run_git(git, &config_run, wrote).await;
    // Read beside `checkout.workers` in Node, once the branch exists.
    let base = match (input.new_ref_name, input.base_ref_name) {
        (Some(_), Some(base_ref_name)) => resolve_branch_base(git, cwd, base_ref_name).await,
        _ => Ok(None),
    };
    let (configured, base) = match (configured, base) {
        (Ok(configured), Ok(base)) => (configured, base),
        (Err(error), _) | (_, Err(error)) => {
            if let Some(guard) = config.take() {
                config_lock.release(guard).await;
            }
            return Err(error);
        }
    };
    let configured = trim_ascii(&configured.stdout);
    let workers = checkout_workers((!configured.is_empty()).then_some(configured));

    // The cache clones a full checkout, so a sparse worktree uses Git's own checkout.
    let cache = options
        .checkout_cache
        .filter(|_| sparse_patterns.is_none())
        .map(|cache| (cache, cache.current_generation()));
    let cloned = match cache {
        Some((cache, _)) => {
            let create = CacheCreate {
                git,
                cwd,
                worktree_path: &worktree_path,
                ref_name: checkout_ref,
                checkout_workers: &workers,
                lock_reason: lock.as_deref(),
                clean_if_dropped: options.attempt.is_none(),
            };
            cache.create(create).await.map_err(GitFailure::Error)
        }
        None => Ok(false),
    };
    let mut checked_out = match cloned {
        Ok(true) => Ok(()),
        Err(error) => Err(error),
        Ok(false) => {
            stock_checkout(
                git,
                cwd,
                &add_args(
                    &workers,
                    sparse_patterns.is_some(),
                    lock.as_deref(),
                    &worktree_path,
                    checkout_ref,
                ),
                &worktree_path,
                wrote,
                options.progress.filter(|_| sparse_patterns.is_none()),
            )
            .await
        }
    };
    if checked_out.is_ok()
        && let Some(patterns) = &sparse_patterns
    {
        let set = sparse_set(git, &worktree_path, patterns).await;
        if let Some(guard) = config.take() {
            config_lock.release(guard).await;
        }
        let sparse = match set {
            Ok(()) => sparse_checkout(git, &worktree_path, &workers, options.progress).await,
            Err(error) => Err(error),
        };
        if let Err(error) = sparse {
            // A worktree without its files is no use; a locked one is unlocked first.
            let _ = match &lock {
                Some(reason) => release_worktree_registration(git, cwd, reason, true).await,
                None => remove_worktree(git, cwd, &worktree_path, true).await,
            };
            checked_out = Err(error);
        }
    }
    if let Some(guard) = config.take() {
        config_lock.release(guard).await;
    }
    if checked_out.is_err()
        && let Some(new_ref_name) = input.new_ref_name
    {
        // Logged and ignored in Node ("could not clean up a failed worktree or its branch").
        let _ = under_lock(
            config_lock,
            delete_local_branch(git, cwd, new_ref_name, true),
        )
        .await;
    }
    if checked_out.is_ok()
        && let Some((cache, generation)) = cache
    {
        cache.schedule(git, &worktree_path, generation);
    }
    // Before the unlock: a cancel in between would leave a worktree that nobody claimed and that
    // its lock reason no longer names.
    if checked_out.is_ok() {
        if let Some(attempt) = options.attempt {
            let _ = attempt.claimed.set(worktree_path.clone());
        }
        if let Some(progress) = options.progress {
            progress.on_worktree_claimed(&worktree_path);
        }
    }
    if let Some(reason) = &lock {
        // Logged and ignored in Node ("could not unlock a created worktree").
        let _ = release_worktree_registration(git, cwd, reason, false).await;
    }
    checked_out?;
    if let Some(on_checked_out) = options.on_checked_out {
        on_checked_out();
    }
    if let Some(claim) = claim {
        claim(worktree_path.clone()).await;
    }

    let submodules = options.submodules.map(str::to_string).unwrap_or_else(|| {
        file.as_ref()
            .and_then(|file| file.get("worktreeSubmodules"))
            .and_then(Value::as_str)
            .unwrap_or("recursive")
            .to_string()
    });
    let disabled_in = match options.submodules {
        Some(_) => "settings",
        None => "t3.json",
    };
    let mode = SubmoduleMode {
        value: &submodules,
        disabled_in,
    };
    init_submodules(git, &worktree_path, mode, config_lock, options.progress).await;

    // Logged and ignored in Node ("worktree index refresh failed; …").
    let _ = refresh_new_worktree_index(git, &worktree_path).await;

    if let (Some(new_ref_name), Some(base)) = (input.new_ref_name, &base) {
        // Logged and ignored in Node ("worktree base-ref configuration failed; …").
        let _ = under_lock(
            config_lock,
            record_branch_base(git, cwd, new_ref_name, base),
        )
        .await;
    }

    Ok(json!({
        "worktree": {
            "path": worktree_path,
            "refName": branch,
        }
    }))
}

/// `resolveBranchBase`'s answer: the full ref a new branch is cut from, and the branch name on
/// the host it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchBase {
    pub base_ref: String,
    pub branch_name: String,
}

/// `resolvePrimaryRemoteName`, with its failure read as no remote (`orElseSucceed(null)`):
/// `origin` when it exists, else the first remote in git's order.
async fn primary_remote_name(git: &str, cwd: &str) -> Option<String> {
    let mut list = GitRun::new(
        "GitVcsDriver.listRemoteNames",
        cwd,
        vec!["remote".to_string()],
    );
    list.allow_non_zero_exit = true;
    let listed = execute_git(git, &list).await.ok()?;
    if listed.exit_code != Some(0) {
        return None;
    }
    let names = remote_names(&listed.stdout);
    let first = names.first()?.clone();
    let mut origin = GitRun::new(
        "GitVcsDriver.remoteExists",
        cwd,
        ["remote", "get-url", "--", "origin"]
            .map(str::to_string)
            .to_vec(),
    );
    origin.allow_non_zero_exit = true;
    if execute_git(git, &origin).await.ok()?.exit_code == Some(0) {
        return Some("origin".to_string());
    }
    Some(first)
}

/// `resolveBranchBase` (`GitVcsDriverCore.ts`): `ref_name` as a local branch, a remote-tracking
/// ref, or a branch name the primary remote has. Runs after `git branch`, so a git that cannot
/// spawn fails rather than hands back.
pub async fn resolve_branch_base(
    git: &str,
    cwd: &str,
    ref_name: &str,
) -> Result<Option<BranchBase>, GitFailure> {
    let mut resolve = GitRun::new(
        "GitVcsDriver.resolveBranchName.resolveRef",
        cwd,
        [
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--end-of-options",
            ref_name,
        ]
        .map(str::to_string)
        .to_vec(),
    );
    resolve.allow_non_zero_exit = true;
    let resolved = run_git(git, &resolve, true).await?;
    if resolved.exit_code != Some(0) {
        let Some(remote) = primary_remote_name(git, cwd).await else {
            return Ok(None);
        };
        let base_ref = format!("refs/remotes/{remote}/{ref_name}");
        let mut exists = GitRun::new(
            "GitVcsDriver.remoteBranchExists",
            cwd,
            vec![
                "show-ref".to_string(),
                "--verify".to_string(),
                "--quiet".to_string(),
                base_ref.clone(),
            ],
        );
        exists.allow_non_zero_exit = true;
        let exists = run_git(git, &exists, true).await?;
        return Ok((exists.exit_code == Some(0)).then(|| BranchBase {
            base_ref,
            branch_name: ref_name.to_string(),
        }));
    }
    let full = trim_ascii(&resolved.stdout);
    if let Some(branch_name) = full.strip_prefix("refs/heads/") {
        return Ok(Some(BranchBase {
            base_ref: full.to_string(),
            branch_name: branch_name.to_string(),
        }));
    }
    let Some(remote_ref) = full.strip_prefix("refs/remotes/") else {
        return Ok(None);
    };
    let list = GitRun::new(
        "GitVcsDriver.listRemoteNames",
        cwd,
        vec!["remote".to_string()],
    );
    let listed = run_git(git, &list, true).await?;
    let names = parse_remote_names(&listed.stdout);
    Ok(
        parse_remote_ref_with_remote_names(remote_ref, &names).map(|branch_name| BranchBase {
            base_ref: full.to_string(),
            branch_name,
        }),
    )
}

/// `writeConfigValue`: `git config <key> <value>`, retried while the config is locked.
async fn write_config_value(
    git: &str,
    cwd: &str,
    key: &str,
    value: &str,
) -> Result<(), GitFailure> {
    let args = vec!["config".to_string(), key.to_string(), value.to_string()];
    retry_while_config_locked(|| {
        let run = stable(GitRun::new(
            "GitVcsDriver.writeConfigValue",
            cwd,
            args.clone(),
        ));
        async move { run_git(git, &run, true).await }
    })
    .await
    .map(|_| ())
}

/// The base a new worktree branch was cut from, for `readBranchBase` and the host's tools:
/// `branch.<b>.t3-merge-base`, and for a remote-tracking base `branch.<b>.t3-merge-base-ref`.
async fn record_branch_base(
    git: &str,
    cwd: &str,
    branch: &str,
    base: &BranchBase,
) -> Result<(), GitFailure> {
    write_config_value(
        git,
        cwd,
        &format!("branch.{branch}.t3-merge-base"),
        &base.branch_name,
    )
    .await?;
    if base.base_ref.starts_with("refs/remotes/") {
        write_config_value(
            git,
            cwd,
            &format!("branch.{branch}.t3-merge-base-ref"),
            &base.base_ref,
        )
        .await?;
    }
    Ok(())
}

/// `stockCheckout`: `stockCheckoutOnce`, retried once when git left nothing behind.
async fn stock_checkout(
    git: &str,
    cwd: &str,
    args: &[String],
    worktree_path: &str,
    wrote: bool,
    progress: Option<&dyn CreateWorktreeProgress>,
) -> Result<(), GitFailure> {
    let mut run = stable(GitRun::new(CREATE_OPERATION, cwd, args.to_vec()));
    run.timeout = None;
    run.append_truncation_marker = true;
    run.fallback_error_detail = Some(ADD_FAILED_DETAIL);
    let error = match run_checkout(git, &mut run, progress).await {
        Ok(_) => return Ok(()),
        Err(GitFailure::Deferred) if !wrote => return Err(GitFailure::Deferred),
        Err(GitFailure::Deferred) => spawn_failed(&run),
        Err(error) => error,
    };
    let reason = match &error {
        GitFailure::Error(value) => value.get("reason").and_then(Value::as_str),
        GitFailure::Deferred => None,
    };
    match add_retry(reason, !exists(worktree_path)) {
        AddRetry::No => Err(error),
        AddRetry::Retry => again(git, &mut run, progress).await,
        AddRetry::PruneThenRetry => {
            let _ = prune_worktrees(git, cwd).await;
            again(git, &mut run, progress).await
        }
    }
}

/// A checkout after Git has written.
async fn again(
    git: &str,
    run: &mut GitRun<'_>,
    progress: Option<&dyn CreateWorktreeProgress>,
) -> Result<(), GitFailure> {
    match run_checkout(git, run, progress).await {
        Ok(_) => Ok(()),
        Err(GitFailure::Deferred) => Err(spawn_failed(run)),
        Err(error) => Err(error),
    }
}

/// The first sparse step, `sparse-checkout set --no-cone --stdin`, which may write the shared
/// config (`extensions.worktreeConfig`).
async fn sparse_set(git: &str, worktree_path: &str, patterns: &str) -> Result<(), GitFailure> {
    let mut set = GitRun::new(
        "GitVcsDriver.createWorktree.sparseCheckout",
        worktree_path,
        sparse_set_args(),
    );
    set.stdin = Some(patterns.to_string());
    run_git(git, &set, true).await.map(|_| ())
}

/// The second sparse step, `checkout`.
async fn sparse_checkout(
    git: &str,
    worktree_path: &str,
    workers: &str,
    progress: Option<&dyn CreateWorktreeProgress>,
) -> Result<(), GitFailure> {
    let mut checkout = stable(GitRun::new(
        "GitVcsDriver.createWorktree.checkout",
        worktree_path,
        sparse_checkout_args(workers),
    ));
    checkout.timeout = None;
    checkout.append_truncation_marker = true;
    checkout.fallback_error_detail = Some(CHECKOUT_FAILED_DETAIL);
    again(git, &mut checkout, progress).await
}

fn update_submodules_args(mode: &str, reports: bool, paths: &[String]) -> Vec<String> {
    let mut args = vec![
        "submodule".to_string(),
        "update".to_string(),
        "--init".to_string(),
    ];
    if mode == "recursive" {
        args.push("--recursive".to_string());
    }
    if reports {
        // Git reports transfer progress to a pipe only when forced.
        args.push("--progress".to_string());
    }
    if !paths.is_empty() {
        args.push("--force".to_string());
        args.push("--".to_string());
        args.extend(paths.iter().cloned());
    }
    args
}

async fn update_submodules(
    git: &str,
    worktree_path: &str,
    mode: &str,
    paths: &[String],
    progress: Option<&dyn CreateWorktreeProgress>,
) -> Result<(), GitFailure> {
    let mut run = GitRun::new(
        "GitVcsDriver.createWorktree.updateSubmodules",
        worktree_path,
        update_submodules_args(mode, progress.is_some(), paths),
    );
    run.timeout = None;
    let Some(progress) = progress else {
        return run_git(git, &run, true).await.map(|_| ());
    };
    let mut run = stable(run);
    run.append_truncation_marker = true;
    let on_line = |line: &str| progress.on_submodule_line(line);
    match execute_git_watched(git, &run, Some(&on_line)).await {
        Ok(_) => Ok(()),
        Err(GitFailure::Deferred) => Err(spawn_failed(&run)),
        Err(error) => Err(error),
    }
}

/// Submodule paths from `config -z --blob HEAD:.gitmodules --get-regexp` output.
fn submodule_paths(stdout: &str) -> Vec<String> {
    stdout
        .split('\0')
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            record
                .find('\n')
                .map(|index| record[index + 1..].to_string())
        })
        .collect()
}

/// `worktreeSubmodules`, and where it is set when it is `none`.
struct SubmoduleMode<'a> {
    value: &'a str,
    disabled_in: &'a str,
}

/// worktree add leaves submodules empty; fill them per the setting or `t3.json`. Failures are
/// logged in Node and never fail the worktree.
async fn init_submodules<L: ConfigLock>(
    git: &str,
    worktree_path: &str,
    mode: SubmoduleMode<'_>,
    lock: &L,
    progress: Option<&dyn CreateWorktreeProgress>,
) {
    let find = GitRun::new(
        "GitVcsDriver.createWorktree.findSubmodules",
        worktree_path,
        vec![
            "cat-file".to_string(),
            "-e".to_string(),
            "HEAD:.gitmodules".to_string(),
        ],
    );
    if execute_git(git, &find).await.is_err() {
        return;
    }
    if mode.value == "none" {
        if let Some(progress) = progress {
            progress.on_submodules_disabled(mode.disabled_in);
        }
        return;
    }
    if let Some(progress) = progress {
        progress.on_submodules_started();
    }
    let init = GitRun::new(
        "GitVcsDriver.createWorktree.initSubmodules",
        worktree_path,
        vec!["submodule".to_string(), "init".to_string()],
    );
    // Registering submodule URLs writes the shared config; the clones that follow do not.
    let Some(initialized) = when_locked(lock, run_git(git, &init, true)).await else {
        tracing::warn!(
            worktree_path,
            "submodules left out: the config lock was not given"
        );
        if let Some(progress) = progress {
            progress.on_submodules_finished(false, Some("The repository is locked."));
        }
        return;
    };
    let updated = match initialized {
        Ok(_) => update_submodules(git, worktree_path, mode.value, &[], progress).await,
        Err(error) => Err(error),
    };
    let Err(error) = updated else {
        if let Some(progress) = progress {
            progress.on_submodules_finished(true, None);
        }
        return;
    };
    check_out_cloned_submodules(git, worktree_path, mode.value, progress).await;
    if let Some(progress) = progress {
        let detail = match &error {
            GitFailure::Error(error) => message_of(error),
            GitFailure::Deferred => SPAWN_FAILED_DETAIL.to_string(),
        };
        progress.on_submodules_finished(false, Some(&detail));
    }
}

/// One failed clone stops Git before it checks out any submodule; this checks those out alone.
async fn check_out_cloned_submodules(
    git: &str,
    worktree_path: &str,
    mode: &str,
    progress: Option<&dyn CreateWorktreeProgress>,
) {
    let list = GitRun::new(
        "GitVcsDriver.createWorktree.listSubmodules",
        worktree_path,
        vec![
            "config".to_string(),
            "-z".to_string(),
            "--blob".to_string(),
            "HEAD:.gitmodules".to_string(),
            "--get-regexp".to_string(),
            "^submodule\\..*\\.path$".to_string(),
        ],
    );
    let Ok(listed) = run_git(git, &list, true).await else {
        return;
    };
    let cloned: Vec<String> = submodule_paths(&listed.stdout)
        .into_iter()
        .filter(|path| {
            resolve_in(worktree_path, path).is_some_and(|folder| exists(&join(&folder, ".git")))
        })
        .collect();
    if !cloned.is_empty() {
        let _ = update_submodules(git, worktree_path, mode, &cloned, progress).await;
    }
}

fn index_second(index_path: &str) -> Option<i64> {
    let modified = std::fs::metadata(index_path).ok()?.modified().ok()?;
    let millis = match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).ok()?,
        Err(before) => -i64::try_from(before.duration().as_millis()).ok()?,
    };
    Some(millis.div_euclid(1000))
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

/// Size, inode (Unix only) and modification time: changes when git rewrites the index.
fn index_stamp(index_path: &str) -> Option<String> {
    let metadata = std::fs::metadata(index_path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0u64;
    Some(format!("{}:{inode}:{modified}", metadata.len()))
}

fn refresh_run<'a>(worktree_path: &'a str, index_file: Option<&str>) -> GitRun<'a> {
    let mut run = GitRun::new(
        "GitVcsDriver.createWorktree.refreshIndex",
        worktree_path,
        vec![
            "update-index".to_string(),
            "-q".to_string(),
            "--refresh".to_string(),
            "--force-write-index".to_string(),
        ],
    );
    run.timeout = Some(LONG_TIMEOUT);
    if let Some(index_file) = index_file {
        run.env
            .push(("GIT_INDEX_FILE".to_string(), index_file.to_string()));
    }
    run
}

struct IndexRefresh {
    id: u64,
    cancel: Arc<Notify>,
    handle: JoinHandle<()>,
}

fn index_refreshes() -> &'static Mutex<HashMap<String, IndexRefresh>> {
    static REFRESHES: OnceLock<Mutex<HashMap<String, IndexRefresh>>> = OnceLock::new();
    REFRESHES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn refresh_key(worktree_path: &str) -> String {
    #[cfg(windows)]
    return worktree_path.to_lowercase();
    #[cfg(not(windows))]
    worktree_path.to_string()
}

async fn stop_index_refresh(worktree_path: &str) {
    let refresh = {
        let mut refreshes = index_refreshes()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        refreshes.remove(&refresh_key(worktree_path))
    };
    if let Some(refresh) = refresh {
        refresh.cancel.notify_one();
        let _ = refresh.handle.await;
    }
}

static NEXT_REFRESH_ID: AtomicU64 = AtomicU64::new(0);

/// `refreshNewWorktreeIndex`: rewrite the new index once so its files are not racily clean.
async fn refresh_new_worktree_index(git: &str, worktree_path: &str) -> Result<(), GitFailure> {
    let index_run = GitRun::new(
        "GitVcsDriver.createWorktree.indexPath",
        worktree_path,
        vec![
            "rev-parse".to_string(),
            "--git-path".to_string(),
            "index".to_string(),
        ],
    );
    let output = run_git(git, &index_run, true).await?;
    let Some(index_path) = resolve_in(worktree_path, output.stdout.trim()) else {
        return Ok(());
    };
    let checkout_second = index_second(&index_path);
    run_git(git, &refresh_run(worktree_path, None), true).await?;
    let refreshed_second = index_second(&index_path);
    let (Some(checkout_time), Some(refreshed)) = (checkout_second, refreshed_second) else {
        return Ok(());
    };
    if refreshed > checkout_time {
        return Ok(());
    }
    let delay = (checkout_time + 1) * 1000 + 50 - now_millis();
    if delay >= 2_000 {
        return Ok(());
    }
    if delay <= 0 {
        run_git(git, &refresh_run(worktree_path, None), true).await?;
        return Ok(());
    }
    // Refresh a copy in the background and take the lock only to swap it in.
    let refresh_id = NEXT_REFRESH_ID.fetch_add(1, Ordering::Relaxed);
    let cancel = Arc::new(Notify::new());
    let task_cancel = cancel.clone();
    let key = refresh_key(worktree_path);
    let task_key = key.clone();
    let git = git.to_string();
    let worktree_path = worktree_path.to_string();
    let mut refreshes = index_refreshes()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    // Register under the lock so the task cannot finish before its entry exists.
    let handle = tokio::spawn(async move {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(u64::try_from(delay).unwrap_or(0))) => {}
            () = task_cancel.notified() => return,
        }
        let copy_path = format!("{index_path}.t3-refresh");
        let _ =
            refresh_index_copy(&git, &worktree_path, &index_path, &copy_path, checkout_time).await;
        let _ = std::fs::remove_file(&copy_path);
        let mut refreshes = index_refreshes()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if refreshes
            .get(&task_key)
            .is_some_and(|entry| entry.id == refresh_id)
        {
            refreshes.remove(&task_key);
        }
    });
    refreshes.insert(
        key,
        IndexRefresh {
            id: refresh_id,
            cancel,
            handle,
        },
    );
    Ok(())
}

async fn refresh_index_copy(
    git: &str,
    worktree_path: &str,
    index_path: &str,
    copy_path: &str,
    checkout_time: i64,
) -> Option<()> {
    let lock_path = format!("{index_path}.lock");
    let copied = index_stamp(index_path)?;
    std::fs::copy(index_path, copy_path).ok()?;
    // Keep the checkout's timestamp so this refresh still re-reads the files stamped in it.
    let stamp = UNIX_EPOCH + Duration::from_secs(u64::try_from(checkout_time).ok()?);
    std::fs::OpenOptions::new()
        .write(true)
        .open(copy_path)
        .ok()?
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(stamp)
                .set_modified(stamp),
        )
        .ok()?;
    execute_git(git, &refresh_run(worktree_path, Some(copy_path)))
        .await
        .ok()?;
    // link fails when the lock exists; once it is ours, release it on any failure.
    std::fs::hard_link(copy_path, &lock_path).ok()?;
    let swapped = if index_stamp(index_path).as_deref() == Some(copied.as_str()) {
        std::fs::rename(&lock_path, index_path)
    } else {
        std::fs::remove_file(&lock_path)
    };
    if swapped.is_err() {
        let _ = std::fs::remove_file(&lock_path);
    }
    Some(())
}

// ---------------------------------------------------------------- removeWorktree

/// `refuse(...)`.
fn refuse(cwd: &str, detail: &str) -> GitFailure {
    GitFailure::Error(plain_error(REMOVE_OPERATION, REMOVE_COMMAND, cwd, detail))
}

/// `annexedAdminDir`: the admin directory a git-annex `.git` symlink points to.
pub(crate) fn annexed_admin_dir(worktree_path: &str) -> Option<String> {
    let link = std::fs::read_link(join(worktree_path, ".git")).ok()?;
    let admin_dir = resolve_in(worktree_path, &link.to_string_lossy())?;
    let gitdir = std::fs::read_to_string(join(&admin_dir, "gitdir")).ok()?;
    let points_back_to = dirname(&resolve_in(&admin_dir, gitdir.trim())?);
    (realpath(&points_back_to)? == realpath(worktree_path)?).then_some(admin_dir)
}

/// Restores an annexed worktree's `.git` symlink, or a gitdir file when it cannot be made.
fn restore_annexed_git_file(worktree_path: &str, admin_dir: &str) {
    if !exists(worktree_path) {
        return;
    }
    let git_file = join(worktree_path, ".git");
    let _ = std::fs::remove_file(&git_file);
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(admin_dir, &git_file);
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(admin_dir, &git_file);
    #[cfg(not(any(unix, windows)))]
    let linked: std::io::Result<()> = Err(std::io::Error::other("no symlinks"));
    if linked.is_err() {
        let _ = std::fs::write(&git_file, gitdir_file_text(admin_dir));
    }
}

/// The removal's git result with the args it ran.
struct Removal {
    result: GitResult,
    args: Vec<String>,
}

async fn run_removal(git: &str, cwd: &str, args: Vec<String>) -> Result<Removal, GitFailure> {
    let mut run = stable(GitRun::new(REMOVE_OPERATION, cwd, args));
    run.timeout = Some(LONG_TIMEOUT);
    run.allow_non_zero_exit = true;
    let result = execute_git(git, &run).await?;
    Ok(Removal {
        result,
        args: run.args,
    })
}

/// Whether the caller's lease on the workspace still holds.
pub(crate) type StillHeld<'a> = &'a (dyn Fn() -> bool + Send + Sync);

/// `removeLinkedWorktree`.
async fn remove_linked_worktree(
    git: &str,
    cwd: &str,
    worktree_path: &str,
    force: bool,
    still_held: StillHeld<'_>,
) -> Result<Removal, GitFailure> {
    let git_file = join(worktree_path, ".git");
    let annexed = annexed_admin_dir(worktree_path);
    let result = remove_linked_worktree_inner(
        git,
        cwd,
        worktree_path,
        &git_file,
        force,
        annexed.as_deref(),
        still_held,
    )
    .await;
    if let Some(admin_dir) = &annexed {
        restore_annexed_git_file(worktree_path, admin_dir);
    }
    result
}

async fn remove_linked_worktree_inner(
    git: &str,
    cwd: &str,
    worktree_path: &str,
    git_file: &str,
    force: bool,
    annexed: Option<&str>,
    still_held: StillHeld<'_>,
) -> Result<Removal, GitFailure> {
    stop_index_refresh(worktree_path).await;
    let wrote = annexed.is_some();
    if let Some(admin_dir) = annexed {
        let replaced = std::fs::remove_file(git_file)
            .and_then(|()| std::fs::write(git_file, gitdir_file_text(admin_dir)));
        if replaced.is_err() {
            return Err(refuse(cwd, &replace_failed_detail(git_file)));
        }
    }
    let linked = std::fs::metadata(git_file).is_ok_and(|metadata| metadata.is_file());
    if !linked {
        return match run_removal(git, cwd, remove_args(worktree_path, force)).await {
            Err(GitFailure::Deferred) if wrote => {
                let args = remove_args(worktree_path, force);
                Err(GitFailure::Error(context_error(
                    REMOVE_OPERATION,
                    cwd,
                    &args,
                    SPAWN_FAILED_DETAIL,
                )))
            }
            other => other,
        };
    }

    // `gitOutput`: the driver's `execute` (non-zero exits fail), bound to the worktree for
    // the index and status checks so `core.worktree` cannot point them elsewhere.
    let output = |run_cwd: String, args: Vec<String>, bound: bool| async move {
        let mut run = GitRun::new(REMOVE_OPERATION, &run_cwd, args);
        run.max_output = INDEX_LIST_MAX_BYTES;
        if bound {
            run.env
                .push(("GIT_DIR".to_string(), join(worktree_path, ".git")));
            run.env
                .push(("GIT_WORK_TREE".to_string(), worktree_path.to_string()));
        }
        match execute_git(git, &run).await {
            Ok(result) => Ok(result.stdout),
            Err(GitFailure::Deferred) if wrote => Err(spawn_failed(&run)),
            Err(failure) => Err(failure),
        }
    };
    let same_path = |left: &str, right: &str| match (realpath(left), realpath(right)) {
        (Some(left), Some(right)) => left.to_lowercase() == right.to_lowercase(),
        _ => false,
    };

    let not_a_worktree = || refuse(cwd, &not_a_worktree_detail(worktree_path));
    let admin_output = output(worktree_path.to_string(), absolute_git_dir_args(), false)
        .await
        .map_err(|_| not_a_worktree())?;
    let admin_dir = resolve_in(worktree_path, admin_output.trim()).ok_or_else(not_a_worktree)?;
    let common_output = output(cwd.to_string(), git_common_dir_args(), false).await?;
    let Some(common_dir) = resolve_in(cwd, common_output.trim()) else {
        return Err(not_a_worktree());
    };
    let points_back = std::fs::read_to_string(join(&admin_dir, "gitdir"))
        .ok()
        .and_then(|gitdir| resolve_in(&admin_dir, gitdir.trim()))
        .is_some_and(|gitdir| same_path(&gitdir, git_file));
    if !points_back || !same_path(&dirname(&admin_dir), &join(&common_dir, "worktrees")) {
        return Err(not_a_worktree());
    }

    let lock_file = join(&admin_dir, "locked");
    match std::fs::metadata(&lock_file) {
        Ok(_) => {
            let text = std::fs::read_to_string(&lock_file).ok();
            return Err(refuse(cwd, &locked_detail(text.as_deref())));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(refuse(cwd, &lock_unreadable_detail(worktree_path))),
    }

    if !force {
        // An unreadable path counts as present, so a doubt refuses.
        let present = |target: &str| std::fs::exists(target).unwrap_or(true);
        if present(&join(&admin_dir, "modules")) {
            return Err(refuse(cwd, SUBMODULES_DETAIL));
        }
        let index = output(worktree_path.to_string(), ls_files_args(), true).await?;
        for submodule in gitlink_paths(&index) {
            let has_git = resolve_in(worktree_path, &submodule)
                .is_none_or(|folder| present(&join(&folder, ".git")));
            if has_git {
                return Err(refuse(cwd, SUBMODULES_DETAIL));
            }
        }
        let status = output(worktree_path.to_string(), status_args(), true).await?;
        if !status.is_empty() {
            return Err(refuse(cwd, &modified_detail(worktree_path)));
        }
    }

    let stale = worktree_path.to_owned();
    let _ = outlive(blocking(move || {
        crate::worktree_trash::clean_trash_siblings(&stale);
    }))
    .await;
    let trash = join(
        &dirname(worktree_path),
        &trash_name(basename(worktree_path), random_u24()),
    );
    if std::fs::rename(worktree_path, &trash).is_err() {
        return Err(refuse(cwd, &busy_detail(worktree_path)));
    }
    let doomed = std::path::PathBuf::from(&trash);
    let deleted = outlive(blocking(move || {
        crate::worktree_trash::remove_tree(&doomed)
    }))
    .await;
    let deleted = matches!(deleted, Ok(Ok(())));
    // Deleting takes time, and Node may have given the workspace to someone else meanwhile.
    if !still_held() {
        return Err(refuse(cwd, "The workspace lease was lost."));
    }
    let args = final_remove_args(worktree_path);
    let removal = match run_removal(git, cwd, args.clone()).await {
        Err(GitFailure::Deferred) => Err(GitFailure::Error(context_error(
            REMOVE_OPERATION,
            cwd,
            &args,
            SPAWN_FAILED_DETAIL,
        ))),
        other => other,
    }?;
    if !deleted {
        return Err(refuse(cwd, &delete_failed_detail(&trash)));
    }
    Ok(removal)
}

fn remove_link(target: &str) -> std::io::Result<()> {
    std::fs::remove_file(target).or_else(|_| std::fs::remove_dir(target))
}

/// `removeLeftoverLinks`: unlinks links under `target` without following them and removes the
/// directories that leaves empty. `Ok(false)` when anything else remains.
fn remove_leftover_links(target: &str) -> std::io::Result<bool> {
    if std::fs::read_link(target).is_ok() {
        remove_link(target)?;
        return Ok(true);
    }
    if !std::fs::metadata(target)?.is_dir() {
        return Ok(false);
    }
    let mut empty = true;
    for entry in std::fs::read_dir(target)? {
        let name = entry?.file_name();
        if !remove_leftover_links(&join(target, &name.to_string_lossy()))? {
            empty = false;
        }
    }
    if !empty {
        return Ok(false);
    }
    // Only an empty directory goes, so files written since the listing stay.
    match std::fs::remove_dir(target) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(error) => Err(error),
    }
}

/// `removeLinkedWorktree` as storage cleanup runs it: a refusal by Git is an error.
pub(crate) async fn remove_linked_worktree_for_cleanup(
    git: &str,
    cwd: &str,
    worktree_path: &str,
    force: bool,
    still_held: StillHeld<'_>,
) -> Result<(), GitFailure> {
    let removed = remove_linked_worktree(git, cwd, worktree_path, force, still_held);
    let Removal { result, .. } = removed.await?;
    if result.exit_code == Some(0) {
        return Ok(());
    }
    let line = result.stderr.trim().lines().next().unwrap_or_default();
    let detail: String = if line.is_empty() {
        "command failed".to_owned()
    } else {
        line.chars().take(1000).collect()
    };
    Err(GitFailure::Error(serde_json::json!({
        "_tag": "GitCommandError",
        "operation": "StorageCleanup.cleanupGit",
        "command": "git worktree remove",
        "cwd": cwd,
        "detail": detail,
    })))
}

/// `GitVcsDriver.removeWorktree`.
pub async fn remove_worktree(
    git: &str,
    cwd: &str,
    path: &str,
    force: bool,
) -> Result<(), GitFailure> {
    let target = resolve_in(cwd, path).ok_or(GitFailure::Deferred)?;
    // The caller holds no lease of its own to lose.
    let removed = remove_linked_worktree(git, cwd, &target, force, &|| true);
    let Removal { result, args } = removed.await?;
    if result.exit_code == Some(0) {
        // Git for Windows reports success without removing NTFS junctions or their parents.
        if exists(&target) {
            let _ = remove_leftover_links(&target);
        }
        return Ok(());
    }
    // Threads share paths and outside Git can remove worktrees; already-gone removals are no-ops.
    if is_missing_worktree_stderr(&result.stderr) && !exists(&target) {
        return match prune_worktrees(git, cwd).await {
            Err(GitFailure::Deferred) => Err(GitFailure::Error(context_error(
                "GitVcsDriver.pruneWorktrees",
                cwd,
                &crate::git_worktree_remove::prune_args(),
                SPAWN_FAILED_DETAIL,
            ))),
            other => other,
        };
    }
    let mut map = match context_error(REMOVE_OPERATION, cwd, &args, "") {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    map.remove("detail");
    if let Some(code) = result.exit_code {
        map.insert("exitCode".to_string(), Value::from(code));
    }
    map.insert(
        "stdoutLength".to_string(),
        Value::from(utf16_len(&result.stdout)),
    );
    map.insert(
        "stderrLength".to_string(),
        Value::from(utf16_len(&result.stderr)),
    );
    map.insert(
        "detail".to_string(),
        Value::String(REMOVE_FAILED_DETAIL.to_string()),
    );
    Err(GitFailure::Error(Value::Object(map)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::process::Command;

    fn git_in(cwd: &str, args: &[&str]) -> (bool, String) {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    fn run(cwd: &str, args: &[&str]) {
        let (ok, _) = git_in(cwd, args);
        assert!(ok, "git {args:?} failed");
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: String,
        repo: String,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = node_realpath(&dir.path().to_string_lossy()).expect("realpath");
        let repo = join(&root, "repo");
        std::fs::create_dir(&repo).expect("repo dir");
        run(&repo, &["init", "-q", "-b", "main"]);
        run(&repo, &["config", "user.name", "T"]);
        run(&repo, &["config", "user.email", "t@example.test"]);
        run(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(join(&repo, "a.txt"), "a\n").expect("a.txt");
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "init"]);
        Fixture {
            _dir: dir,
            root,
            repo,
        }
    }

    fn options<'a>(default_dir: &'a str) -> CreateWorktreeOptions<'a> {
        CreateWorktreeOptions {
            worktrees_directory: "",
            default_worktrees_dir: default_dir,
            home: "",
            submodules: None,
            checkout_cache: None,
            on_checked_out: None,
            progress: None,
            attempt: None,
        }
    }

    fn input<'a>(
        cwd: &'a str,
        ref_name: &'a str,
        new_ref_name: Option<&'a str>,
        path: Option<&'a str>,
    ) -> CreateWorktreeInput<'a> {
        CreateWorktreeInput {
            cwd,
            ref_name,
            new_ref_name,
            base_ref_name: None,
            path,
        }
    }

    fn error_value(failure: GitFailure) -> Value {
        match failure {
            GitFailure::Error(value) => value,
            GitFailure::Deferred => Value::Null,
        }
    }

    /// The error without `stderrLength`, which must be a number greater than 0.
    fn without_stderr_length(failure: GitFailure) -> Value {
        let mut value = error_value(failure);
        let length = value
            .as_object_mut()
            .expect("error object")
            .remove("stderrLength")
            .expect("stderrLength");
        assert!(length.as_u64().is_some_and(|length| length > 0));
        value
    }

    fn branch_exists(repo: &str, branch: &str) -> bool {
        git_in(
            repo,
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{branch}"),
            ],
        )
        .0
    }

    fn worktree_count(repo: &str) -> usize {
        let (_, list) = git_in(repo, &["worktree", "list", "--porcelain"]);
        list.lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
    }

    fn config_value(repo: &str, key: &str) -> Option<String> {
        let (ok, value) = git_in(repo, &["config", "--get", key]);
        ok.then(|| value.trim().to_string())
    }

    /// `resolveBranchBase` and the base config writes that follow a new branch with a base.
    #[tokio::test]
    async fn records_the_base_a_new_worktree_branch_was_cut_from() {
        let f = fixture();
        run(&f.repo, &["remote", "add", "origin", "../nowhere.git"]);
        run(&f.repo, &["update-ref", "refs/remotes/origin/dev", "HEAD"]);
        run(&f.repo, &["update-ref", "refs/remotes/origin/feat", "HEAD"]);
        run(&f.repo, &["tag", "v1"]);
        let managed = join(&f.root, "managed");
        // (new branch, base, t3-merge-base, t3-merge-base-ref)
        let cases = [
            ("b-local", "main", Some("main"), None),
            (
                "b-remote",
                "origin/dev",
                Some("dev"),
                Some("refs/remotes/origin/dev"),
            ),
            // Not a ref git resolves, but a branch the primary remote has.
            (
                "b-bare",
                "feat",
                Some("feat"),
                Some("refs/remotes/origin/feat"),
            ),
            ("b-tag", "v1", None, None),
            ("b-none", "nope", None, None),
        ];
        for (branch, base, merge_base, merge_base_ref) in cases {
            let mut based = input(&f.repo, "main", Some(branch), None);
            based.base_ref_name = Some(base);
            create_worktree("git", based, options(&managed))
                .await
                .expect("created");
            assert_eq!(
                config_value(&f.repo, &format!("branch.{branch}.t3-merge-base")).as_deref(),
                merge_base,
                "{branch}"
            );
            assert_eq!(
                config_value(&f.repo, &format!("branch.{branch}.t3-merge-base-ref")).as_deref(),
                merge_base_ref,
                "{branch}"
            );
        }
        let primary = |remotes: &[&str]| {
            let f = fixture();
            for remote in remotes {
                run(&f.repo, &["remote", "add", remote, "../nowhere.git"]);
            }
            f
        };
        // No remote at all, and a primary remote that is not `origin`.
        let none = primary(&[]);
        assert_eq!(primary_remote_name("git", &none.repo).await, None);
        let others = primary(&["zeta", "alpha"]);
        let (_, listed) = git_in(&others.repo, &["remote"]);
        let first = listed.lines().next().map(str::to_string);
        assert_eq!(primary_remote_name("git", &others.repo).await, first);
        let both = primary(&["zeta", "origin"]);
        assert_eq!(
            primary_remote_name("git", &both.repo).await.as_deref(),
            Some("origin")
        );
    }

    #[tokio::test]
    async fn creates_a_managed_worktree_with_a_new_branch_and_unlocks_it() {
        let f = fixture();
        let managed = join(&f.root, "managed");
        let created = create_worktree(
            "git",
            input(&f.repo, "main", Some("feature/x"), None),
            options(&managed),
        )
        .await
        .expect("created");
        let (_, common) = git_in(&f.repo, &["rev-parse", "--git-common-dir"]);
        let common_dir = node_realpath(&join(&f.repo, common.trim())).expect("common dir realpath");
        let expected = join(
            &join(&managed, "repo"),
            &folder_name(&common_dir, "feature/x"),
        );
        assert_eq!(
            created,
            json!({"worktree": {"path": expected, "refName": "feature/x"}})
        );
        assert!(exists(&join(&expected, "a.txt")));
        assert!(branch_exists(&f.repo, "feature/x"));
        let (_, list) = git_in(&f.repo, &["worktree", "list", "--porcelain"]);
        assert!(!list.contains("locked"), "{list}");

        // The same branch name again: the stable folder is taken, so `-2` is used, and the
        // branch already exists.
        let failure = create_worktree(
            "git",
            input(&f.repo, "main", Some("feature/x"), None),
            options(&managed),
        )
        .await
        .expect_err("branch exists");
        assert_eq!(
            without_stderr_length(failure),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createWorktree.createBranch",
                "command": "git",
                "cwd": f.repo,
                "argumentCount": 5,
                "exitCode": 128,
                "stdoutLength": 0,
                "reason": "branch_already_exists",
                "detail": "git branch failed"
            })
        );

        // An existing branch, no new branch: the second folder gets the `-2` suffix.
        run(&f.repo, &["branch", "other"]);
        std::fs::create_dir_all(join(
            &join(&managed, "repo"),
            &folder_name(&common_dir, "other"),
        ))
        .expect("taken folder");
        let created = create_worktree(
            "git",
            input(&f.repo, "other", None, None),
            options(&managed),
        )
        .await
        .expect("created other");
        let other = format!(
            "{}-2",
            join(&join(&managed, "repo"), &folder_name(&common_dir, "other"))
        );
        assert_eq!(
            created,
            json!({"worktree": {"path": other, "refName": "other"}})
        );
    }

    #[tokio::test]
    async fn refuses_worktrees_from_folders_the_repository_does_not_track() {
        let f = fixture();
        let nested = join(&f.repo, "nested");
        std::fs::create_dir(&nested).expect("nested dir");
        std::fs::write(join(&nested, "b.txt"), "b\n").expect("b.txt");
        let target = join(&f.root, "cold");

        let failure = create_worktree(
            "git",
            input(&nested, "main", Some("feature/cold"), Some(&target)),
            options(&f.root),
        )
        .await
        .expect_err("untracked folder refused");
        let value = error_value(failure);
        assert_eq!(value["operation"], "GitVcsDriver.createWorktree");
        assert_eq!(value["command"], "git worktree add");
        assert_eq!(value["cwd"], nested);
        let detail = value["detail"].as_str().expect("detail");
        assert!(detail.contains(&nested), "{detail}");
        assert!(detail.contains(&f.repo), "{detail}");
        assert!(!exists(&target));
        assert!(!branch_exists(&f.repo, "feature/cold"));

        let package = join(&f.repo, "packages/pkg");
        std::fs::create_dir_all(&package).expect("package dir");
        std::fs::write(join(&package, "p.txt"), "p\n").expect("p.txt");
        run(&f.repo, &["add", "."]);
        run(&f.repo, &["commit", "-q", "-m", "package"]);
        let tracked_target = join(&f.root, "tracked");
        create_worktree(
            "git",
            input(&package, "main", Some("feature/pkg"), Some(&tracked_target)),
            options(&f.root),
        )
        .await
        .expect("tracked subfolder creates a worktree");
        assert!(exists(&join(&tracked_target, "packages/pkg/p.txt")));
        assert!(branch_exists(&f.repo, "feature/pkg"));
    }

    #[tokio::test]
    async fn refuses_option_like_refs_and_unusable_locations() {
        let f = fixture();
        let failure = create_worktree(
            "git",
            input(&f.repo, "main", Some("--force"), None),
            options(&f.root),
        )
        .await
        .expect_err("refused");
        assert_eq!(
            error_value(failure),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createWorktree",
                "command": "git",
                "cwd": f.repo,
                "detail": "Ref names cannot start with '-'."
            })
        );

        let mut relative = options(&f.root);
        relative.worktrees_directory = "relative/folder";
        let failure = create_worktree("git", input(&f.repo, "main", Some("x"), None), relative)
            .await
            .expect_err("refused");
        assert_eq!(
            error_value(failure),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createWorktree",
                "command": "git worktree add",
                "cwd": f.repo,
                "detail": "The worktree location \"relative/folder\" must be an absolute folder on this machine, not a drive root. Change it in Settings → Worktrees."
            })
        );
        assert!(!branch_exists(&f.repo, "x"));
    }

    #[tokio::test]
    async fn hands_back_what_it_does_not_own_before_git_writes() {
        let f = fixture();

        // Node's string pattern does not match this comment's quote the way the Rust port does.
        std::fs::write(join(&f.repo, "t3.json"), "{\"$schema\": \"/*\\\n*/\"}").expect("t3.json");
        run(&f.repo, &["add", "."]);
        run(&f.repo, &["commit", "-q", "-m", "t3"]);
        assert_eq!(
            create_worktree(
                "git",
                input(&f.repo, "main", Some("b2"), None),
                options(&f.root)
            )
            .await,
            Err(GitFailure::Deferred)
        );
        assert!(!branch_exists(&f.repo, "b2"));
    }

    #[test]
    fn hands_back_only_the_project_files_node_may_read_otherwise() {
        let differs = |contents: &str| {
            parsers_may_differ(contents, parse_t3_project_file(contents).is_some())
        };
        let padded = format!("{{\"iconPath\": \"{}a\"}}", " ".repeat(512));
        let deep = format!("{{\"x\": {}{}}}", "[".repeat(200), "]".repeat(200));
        let long_number = format!("{{\"x\": {}}}", "9".repeat(400));
        for contents in [
            padded.as_str(),
            deep.as_str(),
            long_number.as_str(),
            r#"{"x": 1e400}"#,
            r#"{"x": "\ud800"}"#,
            "{\"x\": \"/*\\\n*/\"}",
            r#"{"$serde_json::private::RawValue": "{}"}"#,
            r#"{"$\u0073erde_json::private::RawValue": "{}"}"#,
        ] {
            assert!(differs(contents), "{contents}");
        }
        let long_command = format!(
            "// \"\n{{\"scripts\": [{{\"name\": \"a\", \"command\": \"{}\"}}]}}",
            "c".repeat(600)
        );
        let commented = format!("/* \"{}\" */ {{}}", " ".repeat(600));
        for contents in [
            long_command.as_str(),
            commented.as_str(),
            "{ // c\n \"iconPath\": \" a \", }",
            r#"{"x": 1e40, "iconPath": "a", "iconPath": "b"}"#,
            "\u{feff}{}",
            "{\"x\": \"\u{fffd}\"}",
            "not json",
        ] {
            assert!(!differs(contents), "{contents}");
        }
    }

    /// Commits `t3.json` and a pattern file that keeps only `keep/`, and answers whether a new
    /// worktree on a branch `name` left the rest out.
    async fn checks_out_sparsely_with(f: &Fixture, name: &str, project_file: &str) -> bool {
        std::fs::create_dir_all(join(&f.repo, "keep")).expect("keep dir");
        std::fs::write(join(&join(&f.repo, "keep"), "k.txt"), "k\n").expect("k.txt");
        std::fs::write(join(&f.repo, "sparse"), "/keep/\n").expect("sparse");
        std::fs::write(join(&f.repo, "t3.json"), project_file).expect("t3.json");
        run(&f.repo, &["add", "."]);
        run(&f.repo, &["commit", "-q", "-m", name]);
        let path = join(&f.root, name);
        create_worktree(
            "git",
            input(&f.repo, "main", Some(name), Some(&path)),
            options(&f.root),
        )
        .await
        .expect("worktree");
        assert!(exists(&join(&join(&path, "keep"), "k.txt")));
        !exists(&join(&path, "a.txt"))
    }

    #[tokio::test]
    async fn reads_a_t3_json_with_a_comment() {
        let f = fixture();
        let file = "{\n  // only keep/\n  \"worktreeSparsePatternsPath\": \"sparse\"\n}\n";
        assert!(checks_out_sparsely_with(&f, "commented", file).await);
    }

    #[tokio::test]
    async fn reads_a_t3_json_with_a_trailing_comma() {
        let f = fixture();
        let file = "{ \"worktreeSparsePatternsPath\": \"sparse\", }\n";
        assert!(checks_out_sparsely_with(&f, "comma", file).await);
    }

    #[tokio::test]
    async fn checks_out_everything_when_t3_json_is_invalid() {
        let f = fixture();
        let file = "{ \"worktreeSparsePatternsPath\": \"sparse\", \"defaultThreadEnvMode\": 1 }";
        assert!(!checks_out_sparsely_with(&f, "invalid", file).await);
    }

    #[tokio::test]
    async fn trims_the_sparse_patterns_path() {
        let f = fixture();
        let file = "{ \"worktreeSparsePatternsPath\": \"  ./sparse\\t\" }";
        assert!(checks_out_sparsely_with(&f, "untrimmed", file).await);
    }

    #[tokio::test]
    async fn rolls_back_the_branch_when_worktree_add_fails() {
        let f = fixture();
        let occupied = join(&f.root, "occupied");
        std::fs::create_dir(&occupied).expect("occupied");
        std::fs::write(join(&occupied, "keep.txt"), "keep\n").expect("keep");
        let failure = create_worktree(
            "git",
            input(&f.repo, "main", Some("rolled"), Some(&occupied)),
            options(&f.root),
        )
        .await
        .expect_err("add fails");
        let value = without_stderr_length(failure);
        assert_eq!(value["operation"], "GitVcsDriver.createWorktree");
        assert_eq!(value["exitCode"], 128);
        assert_eq!(value["detail"], "git worktree add failed");
        assert!(!branch_exists(&f.repo, "rolled"));
        assert!(exists(&join(&occupied, "keep.txt")));
        assert_eq!(worktree_count(&f.repo), 1);
    }

    #[tokio::test]
    async fn prunes_and_retries_a_missing_but_registered_worktree() {
        let f = fixture();
        let path = join(&f.root, "stale");
        run(&f.repo, &["worktree", "add", "-q", "-b", "stale", &path]);
        std::fs::remove_dir_all(&path).expect("delete folder");
        run(&f.repo, &["branch", "fresh"]);
        let created = create_worktree(
            "git",
            input(&f.repo, "fresh", None, Some("../stale")),
            options(&f.root),
        )
        .await
        .expect("created after prune");
        assert_eq!(
            created,
            json!({"worktree": {"path": path, "refName": "fresh"}})
        );
        assert!(exists(&join(&path, "a.txt")));
    }

    #[tokio::test]
    async fn checks_out_sparse_patterns_from_t3_json_and_reports_a_missing_pattern_file() {
        let f = fixture();
        std::fs::create_dir(join(&f.repo, "keep")).expect("keep dir");
        std::fs::write(join(&join(&f.repo, "keep"), "k.txt"), "k\n").expect("k.txt");
        std::fs::write(join(&f.repo, "sparse"), "/keep/\n").expect("sparse");
        std::fs::write(
            join(&f.repo, "t3.json"),
            "{\"worktreeSparsePatternsPath\": \"./sparse\"}",
        )
        .expect("t3.json");
        run(&f.repo, &["add", "."]);
        run(&f.repo, &["commit", "-q", "-m", "sparse"]);
        let path = join(&f.root, "sparse-wt");
        create_worktree(
            "git",
            input(&f.repo, "main", Some("sp"), Some(&path)),
            options(&f.root),
        )
        .await
        .expect("sparse worktree");
        assert!(exists(&join(&join(&path, "keep"), "k.txt")));
        assert!(!exists(&join(&path, "a.txt")));

        std::fs::write(
            join(&f.repo, "t3.json"),
            "{\"worktreeSparsePatternsPath\": \"missing\"}",
        )
        .expect("t3.json");
        run(&f.repo, &["commit", "-q", "-am", "missing"]);
        let failure = create_worktree(
            "git",
            input(&f.repo, "main", Some("sp2"), None),
            options(&f.root),
        )
        .await
        .expect_err("missing pattern file");
        assert_eq!(
            error_value(failure),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createWorktree",
                "command": "git worktree add",
                "cwd": f.repo,
                "detail": "t3.json names the sparse-checkout pattern file \"missing\", which is not a file in main."
            })
        );
        assert!(!branch_exists(&f.repo, "sp2"));
    }

    #[tokio::test]
    async fn removes_worktrees_and_treats_gone_ones_as_removed() {
        let f = fixture();
        let path = join(&f.root, "wt");
        run(&f.repo, &["worktree", "add", "-q", "-b", "wt", &path]);
        remove_worktree("git", &f.repo, &path, false)
            .await
            .expect("removed");
        assert!(!exists(&path));
        assert_eq!(worktree_count(&f.repo), 1);

        // Already gone: the folder was deleted outside git; prune and succeed.
        let gone = join(&f.root, "gone");
        run(&f.repo, &["worktree", "add", "-q", "-b", "gone", &gone]);
        std::fs::remove_dir_all(&gone).expect("delete");
        remove_worktree("git", &f.repo, &gone, false)
            .await
            .expect("already gone");
        assert_eq!(worktree_count(&f.repo), 1);
    }

    #[tokio::test]
    async fn refuses_modified_locked_and_unregistered_worktrees() {
        let f = fixture();
        let path = join(&f.root, "dirty");
        run(&f.repo, &["worktree", "add", "-q", "-b", "dirty", &path]);
        std::fs::write(join(&path, "new.txt"), "n\n").expect("untracked");
        let failure = remove_worktree("git", &f.repo, &path, false)
            .await
            .expect_err("modified");
        assert_eq!(
            error_value(failure),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.removeWorktree",
                "command": "git worktree remove",
                "cwd": f.repo,
                "detail": format!("fatal: '{path}' contains modified or untracked files, use --force to delete it")
            })
        );
        assert!(exists(&join(&path, "new.txt")));

        run(&f.repo, &["worktree", "lock", "--reason", "in use", &path]);
        let failure = remove_worktree("git", &f.repo, &path, true)
            .await
            .expect_err("locked");
        assert_eq!(
            error_value(failure)["detail"],
            "fatal: cannot remove a locked working tree, lock reason: in use\nuse 'remove -f -f' to override or unlock first"
        );
        run(&f.repo, &["worktree", "unlock", &path]);
        run(&f.repo, &["worktree", "lock", &path]);
        let failure = remove_worktree("git", &f.repo, &path, true)
            .await
            .expect_err("locked");
        assert_eq!(
            error_value(failure)["detail"],
            "fatal: cannot remove a locked working tree;\nuse 'remove -f -f' to override or unlock first"
        );
        run(&f.repo, &["worktree", "unlock", &path]);
        remove_worktree("git", &f.repo, &path, true)
            .await
            .expect("forced");
        assert!(!exists(&path));

        let plain = join(&f.root, "plain");
        std::fs::create_dir(&plain).expect("plain");
        std::fs::write(join(&plain, ".git"), "gitdir: ../nowhere\n").expect(".git");
        let failure = remove_worktree("git", &f.repo, &plain, true)
            .await
            .expect_err("not a worktree");
        assert_eq!(
            error_value(failure)["detail"],
            format!("fatal: '{plain}' is not a working tree")
        );
        assert!(exists(&plain));
    }

    #[tokio::test]
    async fn removes_a_worktree_holding_a_read_only_folder_or_leaves_it_untouched() {
        let f = fixture();
        let path = join(&f.root, "readonly");
        run(&f.repo, &["worktree", "add", "-q", "-b", "readonly", &path]);
        let locked = join(&path, "locked");
        let file = join(&locked, "file.txt");
        std::fs::create_dir(&locked).expect("locked folder");
        std::fs::write(&file, "kept\n").expect("file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let probe = tempfile::tempdir().expect("probe");
            let probe_path = probe.path().to_string_lossy().into_owned();
            std::fs::set_permissions(&probe_path, std::fs::Permissions::from_mode(0o555))
                .expect("probe mode");
            let ignored = std::fs::read_dir(&probe_path).is_err();
            std::fs::set_permissions(&probe_path, std::fs::Permissions::from_mode(0o755))
                .expect("probe restore");
            if ignored {
                return;
            }
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555))
                .expect("read-only folder");
        }
        #[cfg(windows)]
        {
            let mut permissions = std::fs::metadata(&file).expect("file").permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(&file, permissions).expect("read-only file");
        }
        let failure = remove_worktree("git", &f.repo, &path, true).await;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if exists(&locked) {
                std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
                    .expect("restore mode");
            }
        }
        #[cfg(windows)]
        if exists(&file) {
            let mut permissions = std::fs::metadata(&file).expect("file").permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(&file, permissions).expect("restore file");
        }
        match failure {
            Ok(()) => assert!(!exists(&path)),
            Err(_) => {
                assert_eq!(std::fs::read_to_string(&file).expect("kept"), "kept\n");
                assert_eq!(
                    std::fs::read_to_string(join(&path, "a.txt")).expect("a"),
                    "a\n"
                );
            }
        }
    }

    #[tokio::test]
    async fn refuses_worktrees_with_submodule_metadata() {
        let f = fixture();
        let path = join(&f.root, "sub");
        run(&f.repo, &["worktree", "add", "-q", "-b", "sub", &path]);
        let (_, admin) = git_in(&path, &["rev-parse", "--absolute-git-dir"]);
        let modules = join(&resolve_absolute(admin.trim()), "modules");
        std::fs::create_dir(&modules).expect("modules");
        let failure = remove_worktree("git", &f.repo, &path, false)
            .await
            .expect_err("submodules");
        assert_eq!(
            error_value(failure)["detail"],
            "fatal: working trees containing submodules cannot be moved or removed"
        );
        std::fs::remove_dir(&modules).expect("rm modules");
        remove_worktree("git", &f.repo, &path, true)
            .await
            .expect("removed");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn refuses_busy_folders() {
        use std::os::windows::fs::OpenOptionsExt;

        let f = fixture();
        let path = join(&f.root, "busy");
        run(&f.repo, &["worktree", "add", "-q", "-b", "busy", &path]);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(join(&path, "a.txt"))
            .expect("hold a.txt");
        let failure = remove_worktree("git", &f.repo, &path, true)
            .await
            .expect_err("busy");
        assert_eq!(
            error_value(failure)["detail"],
            format!("fatal: cannot remove '{path}' while a program is using it")
        );
        drop(held);
        assert!(exists(&join(&path, "a.txt")));
        remove_worktree("git", &f.repo, &path, true)
            .await
            .expect("removed");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn removal_leaves_an_ntfs_junction_target_untouched() {
        let f = fixture();
        let outside = join(&f.root, "outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(join(&outside, "precious.txt"), "p\n").expect("precious");
        let path = join(&f.root, "junction-wt");
        run(&f.repo, &["worktree", "add", "-q", "-b", "jw", &path]);
        let link = join(&path, "link");
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J", &link, &outside])
            .output()
            .expect("mklink");
        assert!(status.status.success());
        remove_worktree("git", &f.repo, &path, true)
            .await
            .expect("removed");
        assert!(!exists(&path));
        assert_eq!(
            std::fs::read_to_string(join(&outside, "precious.txt")).expect("kept"),
            "p\n"
        );
        assert_eq!(worktree_count(&f.repo), 1);
    }

    #[test]
    fn reads_the_percentage_of_a_checkout() {
        for (line, percent) in [
            ("Updating files:  78% (2104/2700)", Some(78)),
            ("Updating files: 100% (2700/2700), done.", Some(100)),
            ("Preparing worktree (new branch 'x')", None),
        ] {
            assert_eq!(checkout_percent(line), percent, "{line}");
        }
    }

    #[test]
    fn reads_submodule_paths_and_update_args() {
        assert_eq!(
            submodule_paths("submodule.a.path\nlibs/a\0submodule.b c.path\nb c\0"),
            vec!["libs/a".to_string(), "b c".to_string()]
        );
        assert_eq!(
            update_submodules_args("recursive", false, &[]),
            ["submodule", "update", "--init", "--recursive"]
        );
        assert_eq!(
            update_submodules_args("top-level", false, &["x".to_string()]),
            ["submodule", "update", "--init", "--force", "--", "x"]
        );
        assert_eq!(strip_line_end("t3-create-1\r\n"), "t3-create-1");
        assert_eq!(strip_dot_slashes("././a/b"), "a/b");
    }
}
