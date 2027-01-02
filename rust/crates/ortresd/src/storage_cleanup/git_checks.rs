//! What Git says about a checkout before it may be removed: its branch, the changes Git shows and
//! hides, and its submodules.

use std::collections::HashSet;
use std::fs;
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::WorktreeCleanupRules;
use serde_json::json;

use super::inputs::StorageCleanupInputs;
use super::measure::SUBMODULE_FOREACH;
use super::{CleanupError, inside, path_key, resolve};
use crate::git_execute::{GitResult, GitRun};
use crate::git_failure_reason::is_non_repository_stderr;
use crate::project::project_service::blocking;
use crate::workspace_paths::path_resolve;
use crate::worktrees_directory::{basename, dirname, join};

const KIB: usize = 1024;
/// How many `ls-files -s -v` bytes are read before the checkout counts as not inspected.
const FLAGGED_LIST_LIMIT: usize = 256 * KIB * KIB;
const SUBMODULE_LIMIT: &str = "submodule inspection exceeded the limit";
/// What Git keeps while an operation is paused. A status can be clean meanwhile, with local edits
/// only in the operation's autostash.
const PAUSED_OPERATION_STATES: [&str; 8] = [
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "MERGE_AUTOSTASH",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    // Holds the rest of a multi-commit pick or revert after `git commit` ends a conflict.
    "sequencer",
    "BISECT_LOG",
];

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `fs.exists`: only a missing entry is `false`.
pub async fn exists(target: &str) -> Result<bool, CleanupError> {
    let path = target.to_owned();
    (blocking(move || fs::exists(path)).await)
        .map_err(|error| CleanupError::file("access", target, &error))
}

pub async fn real_path(target: &str) -> Result<String, CleanupError> {
    let path = target.to_owned();
    (blocking(move || node_realpath(&path)).await)
        .map_err(|error| CleanupError::file("realPath", target, &error))
}

fn first_error_line(stderr: &str) -> String {
    let line = js_trim(stderr).split('\n').next().unwrap_or_default();
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line: String = line.chars().take(1000).collect();
    if line.is_empty() {
        "command failed".to_owned()
    } else {
        line
    }
}

fn git_command_error(operation: &str, command: &str, cwd: &str, detail: &str) -> CleanupError {
    CleanupError::Git(json!({
        "_tag": "GitCommandError",
        "operation": operation,
        "command": command,
        "cwd": cwd,
        "detail": detail,
    }))
}

/// `git.execute`, with the output capped where one is given.
async fn run(
    inputs: &dyn StorageCleanupInputs,
    operation: &str,
    cwd: &str,
    args: &[&str],
    max_output: Option<usize>,
) -> Result<GitResult, CleanupError> {
    let mut run = GitRun::new(operation, cwd, owned(args));
    if let Some(max_output) = max_output {
        run.max_output = max_output;
    }
    inputs.execute(run).await
}

/// A read whose failure is `None` for a folder that is gone or is no repository.
async fn read_branch(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    args: &[&str],
    allowed_exit_code: Option<i32>,
) -> Result<Option<GitResult>, CleanupError> {
    let mut run = GitRun::new("StorageCleanup.branchChanged", cwd, owned(args));
    // Untranslated diagnostics, so they can be matched.
    run.env = vec![("LC_ALL".to_owned(), "C".to_owned())];
    run.allow_non_zero_exit = true;
    let result = match inputs.execute(run).await {
        Ok(result) => result,
        Err(error) => {
            return if exists(cwd).await? {
                Err(error)
            } else {
                Ok(None)
            };
        }
    };
    if result.exit_code == Some(0)
        || (allowed_exit_code.is_some() && result.exit_code == allowed_exit_code)
    {
        return Ok(Some(result));
    }
    if is_non_repository_stderr(&result.stderr) {
        return Ok(None);
    }
    Err(git_command_error(
        "StorageCleanup.branchChanged",
        "git",
        cwd,
        &first_error_line(&result.stderr),
    ))
}

/// `branchChanged`. Two small reads: a status of its own walks the whole checkout.
pub async fn branch_changed(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    branch: Option<&str>,
) -> Result<bool, CleanupError> {
    let mut path_args = vec![
        "rev-parse".to_owned(),
        "--git-path".to_owned(),
        "index".to_owned(),
        "--git-path".to_owned(),
        "reftable".to_owned(),
    ];
    for state in PAUSED_OPERATION_STATES {
        path_args.push("--git-path".to_owned());
        path_args.push(state.to_owned());
    }
    let borrowed_args: Vec<&str> = path_args.iter().map(String::as_str).collect();
    let Some(paths) = read_branch(inputs, cwd, &borrowed_args, None).await? else {
        return Ok(true);
    };
    let text = js_trim(&paths.stdout);
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    let Some(index) = lines.next() else {
        return Ok(true);
    };
    let Some(reftable) = lines.next() else {
        return Ok(true);
    };
    let states: Vec<&str> = lines.collect();
    if index.is_empty() || reftable.is_empty() || states.len() != PAUSED_OPERATION_STATES.len() {
        return Ok(true);
    }
    let index = path_resolve(&[cwd, index]);
    if exists(&format!("{index}.lock")).await? {
        return Err(git_command_error(
            "StorageCleanup.branchChanged",
            "git",
            cwd,
            "Git index is locked. Status will resume when the index lock is removed.",
        ));
    }
    // Even on a branch, a paused operation can have clean status and hold edits only in its
    // autostash.
    for state in states {
        if exists(&path_resolve(&[cwd, state])).await? {
            return Ok(true);
        }
    }
    // Reftable repositories store a single stopped pick or revert as a ref, with no file.
    if exists(&path_resolve(&[cwd, reftable])).await?
        && paused_operation_ref(inputs, cwd, &[]).await?
    {
        return Ok(true);
    }
    // Detached HEAD exits 1; full refs avoid shortening when a tag shares the branch name.
    let head = read_branch(inputs, cwd, &["symbolic-ref", "--quiet", "HEAD"], Some(1)).await?;
    let Some(head) = head else {
        return Ok(true);
    };
    // Removal keeps branches but drops a detached HEAD, so only commits held elsewhere are safe.
    if head.exit_code != Some(0) {
        let unreachable = [
            "rev-list",
            "--max-count=1",
            "HEAD",
            "--not",
            "--branches",
            "--remotes",
        ];
        let unreachable = read_branch(inputs, cwd, &unreachable, None).await?;
        return Ok(unreachable.is_none_or(|result| !js_trim(&result.stdout).is_empty()));
    }
    let reference = js_trim(&head.stdout);
    let name = reference.strip_prefix("refs/heads/").map(js_trim);
    Ok(name != branch)
}

/// Reftable repositories store a single stopped pick or revert as a ref, with no file.
async fn paused_operation_ref(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    repository_args: &[&str],
) -> Result<bool, CleanupError> {
    for reference in ["CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        let mut args = owned(repository_args);
        args.extend(owned(&["show-ref", "--exists", reference]));
        let mut run = GitRun::new("StorageCleanup.pausedOperationRef", cwd, args);
        run.allow_non_zero_exit = true;
        let result = inputs.execute(run).await?;
        // Exit code 2 means the ref is missing. Keep the worktree on any other failure.
        if result.exit_code != Some(2) {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Flagged {
    mode: String,
    id: String,
    file: String,
}

/// A line of `ls-files -s -v` whose tag hides the file from `git status`, submodules aside.
fn flagged(line: &str, sparse: bool) -> Option<Flagged> {
    let mut characters = line.chars();
    let tag = characters.next()?;
    // Sparse checkouts flag every file outside the cone; Git 2.37+ unflags those it finds on disk.
    let hidden = tag.is_ascii_lowercase() || (!sparse && tag == 'S');
    if !hidden {
        return None;
    }
    let rest = characters.as_str().strip_prefix(' ')?;
    let (entry, file) = rest.split_once('\t')?;
    let mut parts = entry.split(' ');
    let (mode, id, stage) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    let hex = |text: &str| !text.is_empty() && text.chars().all(|c| "0123456789abcdef".contains(c));
    if parts.next().is_some() || !digits(mode) || !hex(id) || stage.len() != 1 || !digits(stage) {
        return None;
    }
    (mode != "160000").then(|| Flagged {
        mode: mode.to_owned(),
        id: id.to_owned(),
        file: file.to_owned(),
    })
}

enum OnDisk {
    Missing,
    Link(String),
    File,
    Other,
}

fn on_disk(file: &str) -> Result<OnDisk, CleanupError> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let found = fs::symlink_metadata(file).and_then(|metadata| {
        Ok(if metadata.is_symlink() {
            OnDisk::Link(fs::read_link(file)?.to_string_lossy().into_owned())
        } else if metadata.is_file() {
            OnDisk::File
        } else {
            OnDisk::Other
        })
    });
    match found {
        Ok(found) => Ok(found),
        Err(error) if matches!(error.kind(), NotFound | NotADirectory) => Ok(OnDisk::Missing),
        Err(error) => Err(CleanupError::file("stat", file, &error)),
    }
}

/// `hiddenTrackedChange`: Git status and non-forced worktree removal both skip assume-unchanged and
/// skip-worktree files.
pub async fn hidden_tracked_change(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
) -> Result<Option<String>, CleanupError> {
    const OPERATION: &str = "StorageCleanup.hiddenTrackedChanges";
    let inspect = |args: Vec<&'static str>, stdin: Option<String>| {
        let mut run = GitRun::new(OPERATION, cwd, owned(&args));
        run.stdin = stdin;
        run.max_output = KIB * KIB;
        inputs.execute(run)
    };
    let sparse = [
        "config",
        "--type=bool",
        "--default=false",
        "core.sparseCheckout",
    ];
    let sparse = js_trim(&inspect(sparse.to_vec(), None).await?.stdout) == "true";
    let mut list = GitRun::new(
        OPERATION,
        cwd,
        owned(&["-c", "core.quotePath=false", "ls-files", "-s", "-v"]),
    );
    list.max_output = FLAGGED_LIST_LIMIT;
    list.append_truncation_marker = true;
    let list = inputs.execute(list).await?;
    let mut hidden = Vec::new();
    for line in list.stdout.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(entry) = flagged(line, sparse) {
            if hidden.len() >= 10_000 {
                return Ok(Some(
                    "hidden tracked files exceed the inspection limit".to_owned(),
                ));
            }
            hidden.push(entry);
        }
    }
    if list.stdout_truncated {
        return Ok(Some(
            "hidden tracked files exceed the inspection limit".to_owned(),
        ));
    }
    let reason = |file: &str| format!("has uncommitted changes hidden from git status ({file})");
    // Quoted names (control characters, quotes, backslashes) and names that are not valid UTF-8
    // decode to text that is not the path on disk.
    let unreadable = hidden
        .iter()
        .find(|entry| entry.file.starts_with('"') || entry.file.contains('\u{FFFD}'));
    if let Some(entry) = unreadable {
        return Ok(Some(reason(&entry.file)));
    }
    let root = cwd.to_owned();
    let found = blocking(move || {
        hidden
            .into_iter()
            .map(|entry| Ok((on_disk(&join(&root, &entry.file))?, entry)))
            .collect::<Result<Vec<_>, CleanupError>>()
    })
    .await?;
    let mut files = Vec::new();
    // Without core.symlinks a tracked link is a regular file holding its target, compared
    // unfiltered.
    let mut link_files = Vec::new();
    for (kind, entry) in found {
        match kind {
            OnDisk::Missing => {}
            OnDisk::File if entry.mode == "120000" => link_files.push(entry),
            OnDisk::File => files.push(entry),
            OnDisk::Link(target) if entry.mode == "120000" => {
                // Hashing a link's path would hash the file it points to.
                let args = vec!["hash-object", "--stdin"];
                if js_trim(&inspect(args, Some(target)).await?.stdout) != entry.id {
                    return Ok(Some(reason(&entry.file)));
                }
            }
            OnDisk::Link(_) | OnDisk::Other => return Ok(Some(reason(&entry.file))),
        }
    }
    for (entries, no_filters) in [(files, false), (link_files, true)] {
        if entries.is_empty() {
            continue;
        }
        let mut args = vec!["hash-object"];
        if no_filters {
            args.push("--no-filters");
        }
        args.push("--stdin-paths");
        let stdin = entries
            .iter()
            .map(|entry| format!("{}\n", entry.file))
            .collect();
        let ids = inspect(args, Some(stdin)).await?.stdout;
        let ids: Vec<&str> = ids.split('\n').collect();
        for (index, entry) in entries.iter().enumerate() {
            if ids.get(index) != Some(&entry.id.as_str()) {
                return Ok(Some(reason(&entry.file)));
            }
        }
    }
    Ok(None)
}

/// `worktreeRepository`: a worktree can outlive its project moving to another clone, and Git removes
/// it through the repository that registered it.
pub async fn worktree_repository(
    inputs: &dyn StorageCleanupInputs,
    worktree_path: &str,
) -> Result<String, CleanupError> {
    let common_dir = run(
        inputs,
        "StorageCleanup.worktreeRepository",
        worktree_path,
        &["rev-parse", "--git-common-dir"],
        None,
    )
    .await?;
    let resolved = path_resolve(&[worktree_path, js_trim(&common_dir.stdout)]);
    Ok(if basename(&resolved) == ".git" {
        dirname(&resolved)
    } else {
        resolved
    })
}

/// `worktreeAdminDir`.
pub async fn worktree_admin_dir(
    inputs: &dyn StorageCleanupInputs,
    worktree_path: &str,
) -> Result<String, CleanupError> {
    let git_dir = run(
        inputs,
        "StorageCleanup.worktreeAdminDir",
        worktree_path,
        &["rev-parse", "--absolute-git-dir"],
        None,
    )
    .await?;
    Ok(js_trim(&git_dir.stdout).to_owned())
}

fn is_node_modules_folder(entry: &str) -> bool {
    entry == "node_modules/" || entry.ends_with("/node_modules/")
}

/// `localChangesReason`: why the checkout's files keep it.
pub async fn local_changes_reason(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    rules: &WorktreeCleanupRules,
) -> Result<Option<String>, CleanupError> {
    let untracked = if rules.worktree_keep_when == "tracked-changes" {
        "--untracked-files=no"
    } else {
        "--untracked-files=all"
    };
    let capped = |operation: &'static str, args: &[&str]| {
        let mut run = GitRun::new(operation, cwd, owned(args));
        run.max_output = 64 * KIB;
        run.append_truncation_marker = true;
        inputs.execute(run)
    };
    let status = capped(
        "StorageCleanup.localChanges",
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--ignore-submodules=none",
            untracked,
        ],
    )
    .await?;
    if status.stdout_truncated {
        return Ok(Some("local changes exceed the inspection limit".to_owned()));
    }
    let records: Vec<&str> = (status.stdout.split('\0'))
        .filter(|record| !record.is_empty())
        .collect();
    let mut count = 0;
    let mut index = 0;
    while let Some(record) = records.get(index) {
        count += 1;
        // A rename or copy is followed by the name it came from.
        if record.chars().take(2).any(|c| c == 'R' || c == 'C') {
            index += 1;
        }
        index += 1;
    }
    if count > 0 {
        let files = if count == 1 { "file" } else { "files" };
        return Ok(Some(format!("has uncommitted changes ({count} {files})")));
    }
    if let Some(hidden) = hidden_tracked_change(inputs, cwd).await? {
        return Ok(Some(hidden));
    }
    if rules.worktree_keep_when != "any-local-files" {
        return Ok(None);
    }
    let ignored = capped(
        "StorageCleanup.ignoredFiles",
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ],
    )
    .await?;
    if ignored.stdout_truncated {
        return Ok(Some("ignored files exceed the inspection limit".to_owned()));
    }
    Ok((ignored.stdout.split('\0'))
        .find(|entry| !entry.is_empty() && !is_node_modules_folder(entry))
        .map(|file| format!("has ignored files ({file})")))
}

/// Whether the checkout needs `--force` for its submodules, and why it stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleRemoval {
    pub force: bool,
    pub reason: Option<String>,
}

impl SubmoduleRemoval {
    fn keep(reason: &str) -> Self {
        Self {
            force: false,
            reason: Some(reason.to_owned()),
        }
    }
}

fn list_names(directory: &str) -> std::io::Result<Vec<String>> {
    fs::read_dir(directory)?
        .map(|entry| {
            (entry?.file_name().into_string())
                .map_err(|_| std::io::Error::other("a name that is not text"))
        })
        .collect()
}

async fn submodule_checks(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    rules: &WorktreeCleanupRules,
) -> Result<SubmoduleRemoval, CleanupError> {
    const OPERATION: &str = "StorageCleanup.submodules";
    let inspect = |args: Vec<String>, max_output: usize| {
        let mut run = GitRun::new(OPERATION, cwd, args);
        run.max_output = max_output;
        inputs.execute(run)
    };
    let truncated = |result: &GitResult| result.stdout_truncated || result.stderr_truncated;
    let trim_newline = |text: &str| text.strip_suffix('\n').unwrap_or(text).to_owned();
    let admin = inspect(owned(&["rev-parse", "--absolute-git-dir"]), 64 * KIB).await?;
    if truncated(&admin) {
        return Ok(SubmoduleRemoval::keep(SUBMODULE_LIMIT));
    }
    let modules = join(&trim_newline(&admin.stdout), "modules");
    let stored = exists(&modules).await?;
    if !stored && !exists(&join(cwd, ".gitmodules")).await? {
        return Ok(SubmoduleRemoval {
            force: false,
            reason: None,
        });
    }
    let populated = inspect(owned(SUBMODULE_FOREACH), 64 * KIB).await?;
    if truncated(&populated) {
        return Ok(SubmoduleRemoval::keep(SUBMODULE_LIMIT));
    }
    let paths: Vec<String> = (populated.stdout.split('\0'))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    let mut pending = vec![modules];
    for submodule in &paths {
        let args = ["-C", submodule, "rev-parse", "--absolute-git-dir"];
        let directory = inspect(owned(&args), 64 * KIB).await?;
        if truncated(&directory) {
            return Ok(SubmoduleRemoval::keep(SUBMODULE_LIMIT));
        }
        pending.push(trim_newline(&directory.stdout));
    }
    let mut visited = HashSet::new();
    while let Some(directory) = pending.pop() {
        if !exists(&directory).await? {
            continue;
        }
        if !visited.insert(real_path(&directory).await?) {
            continue;
        }
        if visited.len() > 10_000 {
            return Ok(SubmoduleRemoval::keep(SUBMODULE_LIMIT));
        }
        let path = directory.clone();
        let metadata = (blocking(move || fs::metadata(path)).await)
            .map_err(|error| CleanupError::file("stat", &directory, &error))?;
        if !metadata.is_dir() {
            return Ok(SubmoduleRemoval::keep(
                "submodule repository could not be inspected",
            ));
        }
        if exists(&join(&directory, "HEAD")).await? {
            let args = [
                "--git-dir",
                &directory,
                "--work-tree",
                cwd,
                "rev-list",
                "--max-count=1",
                "HEAD",
                // Checkpoint refs hold workspace snapshots, not commits a user could lose.
                "--exclude=refs/t3/*",
                "--all",
                "--reflog",
                "--not",
                "--remotes",
            ];
            let unpushed = inspect(owned(&args), 64 * KIB).await?;
            if truncated(&unpushed) {
                return Ok(SubmoduleRemoval::keep(SUBMODULE_LIMIT));
            }
            if !js_trim(&unpushed.stdout).is_empty() {
                return Ok(SubmoduleRemoval::keep(
                    "submodule has commits not on a remote-tracking ref",
                ));
            }
            for state in PAUSED_OPERATION_STATES {
                if exists(&join(&directory, state)).await? {
                    return Ok(SubmoduleRemoval::keep(
                        "submodule has a git operation in progress",
                    ));
                }
            }
            if exists(&join(&directory, "reftable")).await?
                && paused_operation_ref(
                    inputs,
                    cwd,
                    &["--git-dir", directory.as_str(), "--work-tree", cwd],
                )
                .await?
            {
                return Ok(SubmoduleRemoval::keep(
                    "submodule has a git operation in progress",
                ));
            }
            pending.push(join(&directory, "modules"));
        } else {
            let path = directory.clone();
            let names = (blocking(move || list_names(&path)).await)
                .map_err(|error| CleanupError::file("readDirectory", &directory, &error))?;
            pending.extend(names.iter().map(|name| join(&directory, name)));
        }
    }
    // Check files after walking stored history to shorten the gap before forced removal.
    for submodule in &paths {
        if let Some(changes) = local_changes_reason(inputs, submodule, rules).await? {
            return Ok(SubmoduleRemoval::keep(&format!("submodule {changes}")));
        }
    }
    let force = stored || !paths.is_empty();
    if force && rules.worktree_keep_when != "tracked-changes" {
        let root = real_path(cwd).await?;
        // Git status and foreach omit files inside deinitialized gitlink directories.
        let populated_paths: HashSet<String> = paths.iter().map(|path| path_key(path)).collect();
        let mut unchecked = Vec::new();
        for repository in std::iter::once(&root).chain(&paths) {
            let args = ["-C", repository, "ls-files", "--stage", "-z"];
            let index = inspect(owned(&args), 16 * KIB * KIB).await?;
            if truncated(&index) {
                return Ok(SubmoduleRemoval::keep(SUBMODULE_LIMIT));
            }
            for entry in index.stdout.split('\0') {
                if !entry.starts_with("160000 ") {
                    continue;
                }
                let name = entry.split_once('\t').map_or(entry, |(_, name)| name);
                let submodule = path_resolve(&[repository, name]);
                if !inside(&root, &submodule) {
                    return Ok(SubmoduleRemoval::keep("submodules could not be inspected"));
                }
                if !populated_paths.contains(&path_key(&submodule)) && exists(&submodule).await? {
                    unchecked.push(submodule);
                }
            }
        }
        let holds_files = blocking(move || unchecked_files(unchecked)).await;
        match holds_files {
            Ok(None) => {}
            Ok(Some(reason)) => return Ok(SubmoduleRemoval::keep(reason)),
            Err(error) => return Err(CleanupError::file("stat", cwd, &error)),
        }
    }
    Ok(SubmoduleRemoval {
        force,
        reason: None,
    })
}

/// Why the folders of gitlinks Git did not look into keep the checkout: anything but folders.
fn unchecked_files(mut unchecked: Vec<String>) -> std::io::Result<Option<&'static str>> {
    let mut inspected = unchecked.len();
    while let Some(target) = unchecked.pop() {
        if inspected > 10_000 {
            return Ok(Some(SUBMODULE_LIMIT));
        }
        if node_realpath(&target)? != resolve(&target) || !fs::metadata(&target)?.is_dir() {
            return Ok(Some("submodule has local files"));
        }
        if basename(&target) == "node_modules" {
            continue;
        }
        let names = list_names(&target)?;
        inspected += names.len();
        unchecked.extend(names.iter().map(|name| join(&target, name)));
    }
    Ok(None)
}

/// `submoduleRemoval`.
pub async fn submodule_removal(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    rules: &WorktreeCleanupRules,
) -> SubmoduleRemoval {
    Box::pin(submodule_checks(inputs, cwd, rules))
        .await
        .unwrap_or_else(|_| SubmoduleRemoval::keep("submodules could not be inspected"))
}

/// `cleanupGit`.
pub async fn cleanup_git(
    inputs: &dyn StorageCleanupInputs,
    cwd: &str,
    args: &[&str],
    command: &str,
) -> Result<(), CleanupError> {
    let mut run = GitRun::new("StorageCleanup.cleanupGit", cwd, owned(args));
    run.allow_non_zero_exit = true;
    run.timeout = Some(Duration::from_secs(300));
    let result = inputs.execute(run).await?;
    if result.exit_code != Some(0) {
        return Err(git_command_error(
            "StorageCleanup.cleanupGit",
            command,
            cwd,
            &first_error_line(&result.stderr),
        ));
    }
    Ok(())
}
