#![allow(dead_code)]

//! The functions of `GitVcsDriver.ts` and `GitVcsDriverCore.ts` that `SourceControlHost.git`
//! asks for, over the ported `executeGit`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::git_command_error::{context_error, exit_error, option_like_ref_error, plain_error};
use crate::git_execute::{
    DEFAULT_TIMEOUT, GitFailure, GitResult, GitRun, execute_git, retry_while_config_locked,
};
use crate::git_failure_detail::fetch_failure_detail;
use crate::git_switch_ref::is_option_like_ref_name;
use crate::git_worktree_run::ConfigLock;
use crate::node_calls::NodeCalls;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlProcessInput,
};
use crate::source_control::server_source_control_host::process::VcsProcess;
use crate::vcs_driver_registry::VcsDriverRegistry;
use crate::vcs_project_config::VcsProjectConfigResolveInput;
use crate::vcs_write::{WriteLease, WriteLock};

const PROBE_TIMEOUT: Duration = Duration::from_millis(5_000);
const FETCH_REMOTE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub const LOCK_REFUSED: &str = "The server did not give the repository's config lock.";
pub const LEASE_LOST: &str = "The server's lock on this checkout was lost.";

/// Asks whether a lease of Node's is still held, and keeps it from lapsing.
pub type LeaseCheck = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

tokio::task_local! {
    static CHECKOUT: LeaseCheck;
}

/// Runs `work` for the holder of a checkout lease: every Git run of a [`HostGit`] in it asks
/// `held` first, and runs nothing once the lease is gone.
pub async fn under_checkout<T>(held: LeaseCheck, work: impl Future<Output = T>) -> T {
    CHECKOUT.scope(held, work).await
}

/// `false` only under a checkout lease that is gone.
pub async fn checkout_still_held() -> bool {
    let Ok(held) = CHECKOUT.try_with(Arc::clone) else {
        return true;
    };
    held().await
}

static REMOTE_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(\S+)\t(.+) \((fetch|push)\)(?:\s+\[[^\]]+\])?$").ok());
static NOT_A_BRANCH: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^fatal: cannot set up tracking information; starting point '.+' is not a branch$",
    )
    .ok()
});

/// One lock for each repository's shared config, so writers in sibling worktrees take turns.
#[derive(Default)]
struct ConfigLocks {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

struct RepositoryLock<'a> {
    host: &'a HostGit,
    cwd: &'a str,
}

/// The shared-config lock, as long as it is held.
pub enum SharedConfigGuard {
    Node(WriteLease),
    /// Without Node, as in tests. Empty where the repository cannot be resolved.
    Local {
        _lock: Option<OwnedMutexGuard<()>>,
    },
}

impl SharedConfigGuard {
    async fn release(self) {
        if let Self::Node(lease) = self {
            lease.release().await;
        }
    }
}

impl ConfigLock for RepositoryLock<'_> {
    type Guard = SharedConfigGuard;

    async fn hold(&self) -> Option<Self::Guard> {
        self.host.lock_shared_config(self.cwd).await
    }

    async fn release(&self, guard: Self::Guard) {
        guard.release().await;
    }

    fn required(&self) -> bool {
        self.host.node.is_some()
    }
}

/// What `refreshCheckedOutBranch` answers, without the head commit no caller here reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshedBranch {
    pub moved: bool,
    pub on_target: bool,
}

pub struct HostGit {
    git: String,
    definitions: Arc<SourceControlDefinitionRegistry>,
    config_locks: ConfigLocks,
    /// Whose shared-config lock the writes take.
    node: Option<Arc<NodeCalls>>,
}

/// Every name in `git remote -v` with its fetch and push URLs, in Git's order.
fn parse_remotes(stdout: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let mut remotes: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    let Some(line_pattern) = REMOTE_LINE.as_ref() else {
        return remotes;
    };
    for line in stdout.lines() {
        let Some(found) = line_pattern.captures(line) else {
            continue;
        };
        let name = &found[1];
        let index = match remotes.iter().position(|remote| remote.0 == name) {
            Some(index) => index,
            None => {
                remotes.push((name.to_string(), None, None));
                remotes.len() - 1
            }
        };
        let url = Some(found[2].to_string());
        if &found[3] == "fetch" {
            remotes[index].1 = url;
        } else {
            remotes[index].2 = url;
        }
    }
    remotes
}

fn fetch_urls(stdout: &str) -> Vec<(String, String)> {
    parse_remotes(stdout)
        .into_iter()
        .filter_map(|(name, fetch, _)| fetch.map(|url| (name, url)))
        .collect()
}

fn sanitize_remote_name(value: &str) -> String {
    let mut sanitized = String::new();
    for character in js_trim(value).chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            sanitized.push(character);
        } else if !sanitized.ends_with('\u{0}') {
            sanitized.push('\u{0}');
        }
    }
    let sanitized = sanitized.replace('\u{0}', "-");
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "fork".to_string()
    } else {
        trimmed.to_string()
    }
}

fn trimmed_lines(stdout: &str) -> Vec<String> {
    stdout
        .split('\n')
        .map(|line| line.trim_matches(|c: char| c.is_ascii_whitespace()))
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn paths_meet(added: &str, ignored: &str) -> bool {
    added == ignored
        || added
            .strip_prefix(ignored)
            .is_some_and(|rest| rest.starts_with('/'))
        || ignored
            .strip_prefix(added)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// A run that never started is a `GitCommandError` too: there is no Node to hand it to.
fn failure(failure: GitFailure, operation: &str, cwd: &str, args: &[String]) -> Value {
    match failure {
        GitFailure::Error(error) => error,
        GitFailure::HandBack => context_error(operation, cwd, args, "Failed to spawn Git process."),
    }
}

/// `VcsDriverRegistry.resolve`, for its failure when `cwd` is no repository.
pub async fn resolve_repository(vcs: &VcsDriverRegistry, cwd: &str) -> Result<(), Value> {
    let input = VcsProjectConfigResolveInput {
        cwd: cwd.to_string(),
        requested_kind: None,
    };
    vcs.resolve(&input)
        .await
        .map(|_| ())
        .map_err(|error| json!({ "_tag": error.tag(), "message": error.message() }))
}

/// `GitVcsDriver.listRemotes`.
pub async fn list_remotes(processes: &VcsProcess, cwd: String) -> Result<Value, Value> {
    let output = processes
        .run(SourceControlProcessInput {
            operation: "GitVcsDriver.listRemotes".to_string(),
            command: "git".to_string(),
            args: strings(&["remote", "-v"]),
            cwd: cwd.clone(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: None,
            allow_non_zero_exit: Some(true),
            timeout_ms: Some(5_000),
            max_output_bytes: Some(64 * 1024),
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await?;
    if output.exit_code != json!(0) {
        let stderr = js_trim(&output.stderr);
        return Err(json!({
            "_tag": "VcsProcessExitError",
            "operation": "GitVcsDriver.listRemotes",
            "command": "git remote -v",
            "cwd": cwd,
            "exitCode": output.exit_code,
            "detail": if stderr.is_empty() { "git remote -v failed" } else { stderr },
        }));
    }
    let remotes: Vec<Value> = parse_remotes(&output.stdout)
        .into_iter()
        .filter_map(|(name, url, push_url)| {
            let push_url = match push_url {
                Some(value) => json!({ "_tag": "Some", "value": value }),
                None => json!({ "_tag": "None" }),
            };
            let is_primary = name == "origin";
            url.map(|url| {
                json!({ "name": name, "url": url, "pushUrl": push_url, "isPrimary": is_primary })
            })
        })
        .collect();
    Ok(json!({
        "remotes": remotes,
        "freshness": {
            "source": "live-local",
            "observedAt": jiff::Timestamp::now().to_string(),
            "expiresAt": { "_tag": "None" },
        },
    }))
}

impl HostGit {
    pub fn new(git: String, definitions: Arc<SourceControlDefinitionRegistry>) -> Self {
        Self {
            git,
            definitions,
            config_locks: ConfigLocks::default(),
            node: None,
        }
    }

    /// Takes Node's shared-config lock instead of its own, and writes nothing without it.
    pub fn locked_by(mut self, node: Arc<NodeCalls>) -> Self {
        self.node = Some(node);
        self
    }

    async fn still_held(&self, operation: &str, cwd: &str) -> Result<(), Value> {
        if checkout_still_held().await {
            return Ok(());
        }
        Err(context_error(operation, cwd, &[], LEASE_LOST))
    }

    pub(crate) fn executable(&self) -> &str {
        &self.git
    }

    pub(crate) fn config_lock<'a>(&'a self, cwd: &'a str) -> impl ConfigLock + 'a {
        RepositoryLock { host: self, cwd }
    }

    pub(crate) async fn run(&self, run: GitRun<'_>) -> Result<GitResult, Value> {
        self.still_held(run.operation, run.cwd).await?;
        execute_git(&self.git, &run)
            .await
            .map_err(|cause| failure(cause, run.operation, run.cwd, &run.args))
    }

    /// `runGitStdout`.
    async fn stdout(
        &self,
        operation: &str,
        cwd: &str,
        args: &[&str],
        allow_non_zero_exit: bool,
    ) -> Result<String, Value> {
        let mut run = GitRun::new(operation, cwd, strings(args));
        run.allow_non_zero_exit = allow_non_zero_exit;
        Ok(self.run(run).await?.stdout)
    }

    /// `executeGitWithStableDiagnostics`, retried while another Git process holds the config.
    async fn write(&self, operation: &str, cwd: &str, args: Vec<String>) -> Result<(), Value> {
        self.still_held(operation, cwd).await?;
        let outcome = retry_while_config_locked(|| {
            let mut run = GitRun::new(operation, cwd, args.clone());
            run.env = vec![("LANGUAGE".to_string(), "C".to_string())];
            async move { execute_git(&self.git, &run).await }
        })
        .await;
        outcome
            .map(|_| ())
            .map_err(|cause| failure(cause, operation, cwd, &args))
    }

    /// `withSharedConfigLock`; `None` when Node does not give its lock, or no longer holds it.
    async fn lock_shared_config(&self, cwd: &str) -> Option<SharedConfigGuard> {
        if let Some(node) = &self.node {
            let lease = WriteLease::acquire(node, cwd, WriteLock::SharedConfig).await?;
            // The wait may have used up the lease's time.
            if !lease.renews().await {
                return None;
            }
            return Some(SharedConfigGuard::Node(lease));
        }
        Some(SharedConfigGuard::Local {
            _lock: self.lock_in_process(cwd).await,
        })
    }

    /// No lock where the repository cannot be resolved.
    async fn lock_in_process(&self, cwd: &str) -> Option<OwnedMutexGuard<()>> {
        let common_dir = self
            .stdout(
                "GitVcsDriver.resolveRepositoryPaths",
                cwd,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                false,
            )
            .await
            .ok()?;
        let lock = Arc::clone(
            self.config_locks
                .locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(js_trim(&common_dir).to_string())
                .or_default(),
        );
        Some(lock.lock_owned().await)
    }

    async fn shared_config(&self, operation: &str, cwd: &str) -> Result<SharedConfigGuard, Value> {
        let guard = self.lock_shared_config(cwd).await;
        guard.ok_or_else(|| context_error(operation, cwd, &[], LOCK_REFUSED))
    }

    pub async fn execute(
        &self,
        operation: &str,
        cwd: &str,
        args: Vec<String>,
        max_output_bytes: Option<usize>,
        append_truncation_marker: bool,
    ) -> Result<SourceControlGitOutput, Value> {
        let mut run = GitRun::new(operation, cwd, args);
        if let Some(max_output) = max_output_bytes {
            run.max_output = max_output;
        }
        run.append_truncation_marker = append_truncation_marker;
        let result = self.run(run).await?;
        Ok(SourceControlGitOutput {
            exit_code: json!(result.exit_code),
            stdout: result.stdout,
            stderr: result.stderr,
            stdout_truncated: result.stdout_truncated,
            stderr_truncated: result.stderr_truncated,
        })
    }

    pub async fn resolve_commit(&self, cwd: &str, revision: &str) -> Result<String, Value> {
        let commit = format!("{revision}^{{commit}}");
        let stdout = self
            .stdout(
                "GitVcsDriver.resolveCommit",
                cwd,
                &["rev-parse", "--verify", &commit],
                false,
            )
            .await?;
        Ok(js_trim(&stdout).to_string())
    }

    /// `runGit` with a `fallbackErrorDetail`.
    async fn checked(
        &self,
        operation: &str,
        cwd: &str,
        args: &[&str],
        timeout: Option<Duration>,
        fallback: &str,
    ) -> Result<(), Value> {
        let mut run = GitRun::new(operation, cwd, strings(args));
        run.timeout = timeout;
        run.fallback_error_detail = Some(fallback);
        self.run(run).await.map(|_| ())
    }

    pub async fn fetch_ref_into_branch(
        &self,
        cwd: &str,
        git_ref: &str,
        branch: &str,
    ) -> Result<(), Value> {
        let remote = self.resolve_primary_remote_name(cwd).await?;
        let refspec = format!("+{git_ref}:refs/heads/{branch}");
        self.checked(
            "GitVcsDriver.fetchRefIntoBranch",
            cwd,
            &["fetch", "--quiet", "--no-tags", "--", &remote, &refspec],
            Some(DEFAULT_TIMEOUT),
            "git fetch ref into branch failed",
        )
        .await
    }

    /// Without a destination the ref lands in the worktree's `FETCH_HEAD`, so it can be read while
    /// its branch is checked out somewhere.
    pub async fn fetch_ref_commit(&self, cwd: &str, git_ref: &str) -> Result<String, Value> {
        let remote = self.resolve_primary_remote_name(cwd).await?;
        self.checked(
            "GitVcsDriver.fetchRefCommit",
            cwd,
            &["fetch", "--quiet", "--no-tags", "--", &remote, git_ref],
            Some(DEFAULT_TIMEOUT),
            "git fetch ref failed",
        )
        .await?;
        self.resolve_commit(cwd, "FETCH_HEAD").await
    }

    /// `refreshCheckedOutBranch`: moves a clean checkout to `target`, and resets it only where its
    /// head is `reset_when_head`.
    pub async fn refresh_checked_out_branch(
        &self,
        cwd: &str,
        target: &str,
        reset_when_head: Option<&str>,
    ) -> Result<RefreshedBranch, Value> {
        let unmoved = |on_target| RefreshedBranch {
            moved: false,
            on_target,
        };
        let head = self.resolve_commit(cwd, "HEAD").await?;
        if head == target {
            return Ok(unmoved(true));
        }
        let changes = self
            .stdout(
                "GitVcsDriver.refreshCheckedOutBranch.status",
                cwd,
                &["status", "--porcelain"],
                false,
            )
            .await?;
        if !js_trim(&changes).is_empty() {
            return Ok(unmoved(false));
        }
        let mut ancestor = GitRun::new(
            "GitVcsDriver.refreshCheckedOutBranch.isAncestor",
            cwd,
            strings(&["merge-base", "--is-ancestor", &head, target]),
        );
        ancestor.allow_non_zero_exit = true;
        let is_ancestor = self.run(ancestor).await?.exit_code == Some(0);
        if !is_ancestor && Some(head.as_str()) != reset_when_head {
            return Ok(unmoved(false));
        }
        // The new commit must not replace an ignored local file (or need its path as a folder);
        // Git treats ignored files as expendable when moving the checkout.
        let blocked = self
            .ignored_paths_meeting_added_paths(cwd, &head, target)
            .await?;
        if !blocked.is_empty() {
            return Err(context_error(
                "GitVcsDriver.refreshCheckedOutBranch.ignoredFiles",
                cwd,
                &[],
                &format!(
                    "Leaving the checkout where it is: the new commit would replace ignored local files: {}. Move or remove them before refreshing.",
                    blocked.join(", ")
                ),
            ));
        }
        if !is_ancestor {
            // A rewritten head leaves no other way back to the commit reset away from.
            self.checked(
                "GitVcsDriver.refreshCheckedOutBranch.keepPrevious",
                cwd,
                &["update-ref", "refs/t3code/pre-refresh", &head],
                Some(DEFAULT_TIMEOUT),
                "git failed to record the previous checkout commit",
            )
            .await?;
        }
        // `reset --merge` refuses a tracked edit made since the check above. No timeout: a killed
        // checkout leaves a half-written tree.
        let move_args = if is_ancestor {
            ["merge", "--ff-only", target]
        } else {
            ["reset", "--merge", target]
        };
        self.checked(
            "GitVcsDriver.refreshCheckedOutBranch.move",
            cwd,
            &move_args,
            None,
            "git failed to move the checkout onto the pull request head",
        )
        .await?;
        Ok(RefreshedBranch {
            moved: true,
            on_target: true,
        })
    }

    /// Ignored local paths that the move to `target` would overwrite or need as folders.
    async fn ignored_paths_meeting_added_paths(
        &self,
        cwd: &str,
        head: &str,
        target: &str,
    ) -> Result<Vec<String>, Value> {
        let added = self
            .stdout(
                "GitVcsDriver.refreshCheckedOutBranch.addedPaths",
                cwd,
                &[
                    "diff",
                    "--name-only",
                    "--diff-filter=A",
                    "--no-renames",
                    "-z",
                    head,
                    target,
                ],
                false,
            )
            .await?;
        if added.is_empty() {
            return Ok(Vec::new());
        }
        let ignored = self
            .stdout(
                "GitVcsDriver.refreshCheckedOutBranch.ignoredPaths",
                cwd,
                &[
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z",
                ],
                false,
            )
            .await?;
        let added_paths: Vec<&str> = added.split('\0').filter(|path| !path.is_empty()).collect();
        let ignored_paths: Vec<&str> = ignored
            .split('\0')
            .filter(|path| !path.is_empty())
            .collect();
        let mut blocked: Vec<String> = ignored_paths
            .iter()
            .filter(|path| added_paths.iter().any(|added| paths_meet(added, path)))
            .map(|path| (*path).to_owned())
            .collect();
        blocked.sort();
        blocked.dedup();
        Ok(blocked)
    }

    pub async fn read_config_value(&self, cwd: &str, key: &str) -> Result<Option<String>, Value> {
        let stdout = self
            .stdout(
                "GitVcsDriver.readConfigValue",
                cwd,
                &["config", "--get", key],
                true,
            )
            .await?;
        let value = stdout.trim_matches(|c: char| c.is_ascii_whitespace());
        Ok((!value.is_empty()).then(|| value.to_string()))
    }

    pub async fn resolve_primary_remote_name(&self, cwd: &str) -> Result<String, Value> {
        let stdout = self
            .stdout("GitVcsDriver.listRemoteNames", cwd, &["remote"], false)
            .await?;
        let names = trimmed_lines(&stdout);
        if names.iter().any(|name| name == "origin") {
            return Ok("origin".to_string());
        }
        names.into_iter().next().ok_or_else(|| {
            context_error(
                "GitVcsDriver.resolvePrimaryRemoteName",
                cwd,
                &strings(&["remote"]),
                "No git remote is configured for this repository.",
            )
        })
    }

    async fn remote_urls(&self, cwd: &str) -> Result<Vec<(String, String)>, Value> {
        let stdout = self
            .stdout(
                "GitVcsDriver.ensureRemote.listRemoteUrls",
                cwd,
                &["remote", "-v"],
                false,
            )
            .await?;
        Ok(fetch_urls(&stdout))
    }

    pub async fn ensure_remote(
        &self,
        cwd: &str,
        preferred_name: &str,
        url: &str,
    ) -> Result<String, Value> {
        let preferred = sanitize_remote_name(preferred_name);
        let target = self.definitions.repository_key_from_remote(url);
        let matching = |remotes: &[(String, String)]| {
            remotes
                .iter()
                .find(|(_, remote)| self.definitions.repository_key_from_remote(remote) == target)
                .map(|(name, _)| name.clone())
        };
        let remotes = self.remote_urls(cwd).await?;
        if let Some(existing) = matching(&remotes) {
            return Ok(existing);
        }
        let mut name = preferred.clone();
        let mut suffix = 1;
        while remotes.iter().any(|(taken, _)| *taken == name) {
            name = format!("{preferred}-{suffix}");
            suffix += 1;
        }
        let guard = self
            .shared_config("GitVcsDriver.ensureRemote.add", cwd)
            .await?;
        let added = self
            .write(
                "GitVcsDriver.ensureRemote.add",
                cwd,
                strings(&["remote", "add", "--", &name, url]),
            )
            .await;
        guard.release().await;
        match added {
            Ok(()) => Ok(name),
            // A parallel launch for the same fork may have added it since the listing above.
            Err(error) => matching(&self.remote_urls(cwd).await?).ok_or(error),
        }
    }

    pub async fn list_local_branch_names(&self, cwd: &str) -> Result<Vec<String>, Value> {
        let stdout = self
            .stdout(
                "GitVcsDriver.listLocalBranchNames",
                cwd,
                &[
                    "branch",
                    "--list",
                    "--no-column",
                    "--format=%(refname:lstrip=2)",
                ],
                false,
            )
            .await?;
        Ok(trimmed_lines(&stdout))
    }

    pub async fn create_branch(
        &self,
        cwd: &str,
        branch: &str,
        start_point: &str,
    ) -> Result<(), Value> {
        // A new branch's tracking is written to the shared config.
        let _guard = self.shared_config("GitVcsDriver.createBranch", cwd).await?;
        self.still_held("GitVcsDriver.createBranch", cwd).await?;
        crate::git_branch_run::create_branch(&self.git, cwd, branch, start_point)
            .await
            .map_err(|cause| failure(cause, "GitVcsDriver.createBranch", cwd, &[]))
    }

    pub async fn fetch_remote_branch(
        &self,
        input: &SourceControlGitRemoteBranch,
        local_branch: &str,
    ) -> Result<(), Value> {
        let cwd = input.cwd.as_str();
        let refspec = format!(
            "+refs/heads/{branch}:refs/remotes/{remote}/{branch}",
            branch = input.remote_branch,
            remote = input.remote_name,
        );
        self.run(GitRun::new(
            "GitVcsDriver.fetchRemoteBranch.fetch",
            cwd,
            strings(&[
                "fetch",
                "--quiet",
                "--no-tags",
                "--",
                &input.remote_name,
                &refspec,
            ]),
        ))
        .await?;
        let local_ref = format!("refs/heads/{local_branch}");
        let mut exists = GitRun::new(
            "GitVcsDriver.branchExists",
            cwd,
            strings(&["show-ref", "--verify", "--quiet", &local_ref]),
        );
        exists.allow_non_zero_exit = true;
        exists.timeout = Some(PROBE_TIMEOUT);
        let target = format!("{}/{}", input.remote_name, input.remote_branch);
        const OPERATION: &str = "GitVcsDriver.fetchRemoteBranch.materialize";
        if self.run(exists).await?.exit_code != Some(0) {
            let _guard = self.shared_config(OPERATION, cwd).await?;
            self.still_held(OPERATION, cwd).await?;
            return crate::git_branch_run::create_branch_at(
                &self.git,
                OPERATION,
                cwd,
                local_branch,
                &target,
                "git branch create failed",
            )
            .await
            .map_err(|cause| failure(cause, OPERATION, cwd, &[]));
        }
        let guard = self.shared_config(OPERATION, cwd).await?;
        let forced = self
            .run(GitRun::new(
                OPERATION,
                cwd,
                strings(&["branch", "--force", "--", local_branch, &target]),
            ))
            .await;
        guard.release().await;
        forced.map(|_| ())
    }

    pub async fn fetch_remote_tracking_branch(
        &self,
        input: &SourceControlGitRemoteBranch,
    ) -> Result<(), Value> {
        const OPERATION: &str = "GitVcsDriver.fetchRemoteTrackingBranch";
        let refspec = format!(
            "+refs/heads/{branch}:refs/remotes/{remote}/{branch}",
            branch = input.remote_branch,
            remote = input.remote_name,
        );
        let args = strings(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            &input.remote_name,
            &refspec,
        ]);
        let mut run = GitRun::new(OPERATION, &input.cwd, args.clone());
        run.env = vec![("LANGUAGE".to_string(), "C".to_string())];
        run.timeout = Some(FETCH_REMOTE_TIMEOUT);
        run.allow_non_zero_exit = true;
        let result = self.run(run).await?;
        if result.exit_code == Some(0) {
            return Ok(());
        }
        Err(exit_error(
            OPERATION,
            &input.cwd,
            &args,
            result.exit_code,
            &result.stdout,
            &result.stderr,
            fetch_failure_detail(&result.stderr),
        ))
    }

    pub async fn set_branch_upstream(
        &self,
        input: &SourceControlGitRemoteBranch,
        branch: &str,
    ) -> Result<(), Value> {
        const OPERATION: &str = "GitVcsDriver.setBranchUpstream";
        let cwd = input.cwd.as_str();
        let upstream = format!("refs/remotes/{}/{}", input.remote_name, input.remote_branch);
        let args = strings(&["branch", "--set-upstream-to", &upstream, "--", branch]);
        // Both writes of a missing fetch mapping stay under one lock across sibling worktrees.
        let guard = self.shared_config(OPERATION, cwd).await?;
        let written = self.write_upstream(input, args).await;
        guard.release().await;
        written
    }

    async fn write_upstream(
        &self,
        input: &SourceControlGitRemoteBranch,
        args: Vec<String>,
    ) -> Result<(), Value> {
        const OPERATION: &str = "GitVcsDriver.setBranchUpstream";
        let cwd = input.cwd.as_str();
        let mut probe = GitRun::new(OPERATION, cwd, args.clone());
        probe.env = vec![("LANGUAGE".to_string(), "C".to_string())];
        probe.allow_non_zero_exit = true;
        let result = self.run(probe).await?;
        if result.exit_code == Some(0) {
            return Ok(());
        }
        // Git wants a fetch mapping even when the tracking ref exists. It is a glob because an
        // exact source fails every later fetch once the branch is deleted.
        if NOT_A_BRANCH
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(&result.stderr))
        {
            let key = format!("remote.{}.fetch", input.remote_name);
            let mapping = format!(
                "+refs/heads/{branch}*:refs/remotes/{remote}/{branch}*",
                branch = input.remote_branch,
                remote = input.remote_name,
            );
            self.write(
                "GitVcsDriver.setBranchUpstream.addFetchMapping",
                cwd,
                strings(&["config", "--add", &key, &mapping]),
            )
            .await?;
        }
        self.write(OPERATION, cwd, args).await
    }

    pub async fn write_config_value(&self, cwd: &str, key: &str, value: &str) -> Result<(), Value> {
        const OPERATION: &str = "GitVcsDriver.writeConfigValue";
        let guard = self.shared_config(OPERATION, cwd).await?;
        let written = self
            .write(OPERATION, cwd, strings(&["config", key, value]))
            .await;
        guard.release().await;
        written
    }

    pub async fn switch_ref(&self, input: &Value) -> Result<Value, Value> {
        const OPERATION: &str = "GitVcsDriver.switchRef";
        let (Some(cwd), Some(ref_name)) = (input["cwd"].as_str(), input["refName"].as_str()) else {
            return Err(plain_error(
                OPERATION,
                "git",
                "",
                "A ref to switch to is required.",
            ));
        };
        if is_option_like_ref_name(ref_name) {
            return Err(option_like_ref_error(OPERATION, cwd));
        }
        self.still_held(OPERATION, cwd).await?;
        let lock = RepositoryLock { host: self, cwd };
        crate::git_switch_ref_run::switch_ref_locked(&self.git, cwd, ref_name, &lock, false)
            .await
            .map_err(|cause| failure(cause, OPERATION, cwd, &[]))
    }
}
