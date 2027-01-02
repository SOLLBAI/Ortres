#![allow(dead_code)]

//! Port of `apps/server/src/vcs/VcsDriverRegistry.ts`, with the parts of `GitVcsDriver.ts`
//! (`probeWorkTree`, `detectRepository`) and `VcsProcess.ts` (`run`) that detection goes through.
//! `VcsProcess`'s permits are shared by all of the server's processes and are not taken here.

use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::Command;
use tokio::sync::OnceCell;

use crate::vcs_process::{
    self, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT, GIT_INDEX_LOCKED_DETAIL, has_stderr_line,
    host_environment, is_index_locked, is_transient_git_exit, server_git_env,
};
use crate::vcs_project_config::{self, VcsProjectConfigResolveInput};
use crate::workspace_paths::{path_is_absolute, path_relative, path_resolve};

const DETECTION_CACHE_CAPACITY: usize = 2_048;
// Detection costs three git processes per cwd; cached hits still stat disk, so TTL bounds only
// undetectable changes.
const DETECTION_CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// Operation of the error raised when Git cannot say whether a cwd is a work tree.
pub const WORK_TREE_PROBE_OPERATION: &str = "GitVcsDriver.probeWorkTree";
const DETECT_OPERATION: &str = "GitVcsDriver.detectRepository";
/// A network drive, cold cache or loaded machine can take seconds to start Git.
const REPOSITORY_DETECTION_TIMEOUT: Duration = Duration::from_secs(60);

// ---- `packages/contracts/src/vcs.ts` ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsProcessErrorContext {
    pub operation: String,
    pub command: String,
    pub cwd: String,
    pub argument_count: Option<usize>,
}

impl VcsProcessErrorContext {
    fn encode(&self, tag: &str) -> Value {
        let mut error = json!({
            "_tag": tag,
            "operation": self.operation,
            "command": self.command,
            "cwd": self.cwd,
        });
        if let Some(argument_count) = self.argument_count {
            error["argumentCount"] = json!(argument_count);
        }
        error
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcsProcessExitFailureKind {
    Authentication,
    RateLimited,
    CommandFailed,
}

impl VcsProcessExitFailureKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Authentication => "authentication",
            Self::RateLimited => "rate-limited",
            Self::CommandFailed => "command-failed",
        }
    }
}

/// The `VcsError` members detection can raise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VcsError {
    ProcessSpawn {
        context: Box<VcsProcessErrorContext>,
        /// The executable does not exist, as opposed to one that cannot be started.
        not_found: bool,
        cause: String,
    },
    ProcessExit {
        context: Box<VcsProcessErrorContext>,
        exit_code: i32,
        detail: String,
        failure_kind: Option<VcsProcessExitFailureKind>,
        retryable: bool,
        stderr_length: Option<usize>,
        stderr_truncated: Option<bool>,
    },
    ProcessTimeout {
        context: Box<VcsProcessErrorContext>,
        timeout_ms: u128,
    },
    ProcessOutputRead {
        context: Box<VcsProcessErrorContext>,
        stream: &'static str,
        cause: String,
    },
    ProcessMissingExitCode {
        context: Box<VcsProcessErrorContext>,
    },
    UnsupportedOperation {
        operation: String,
        kind: String,
        detail: String,
    },
}

impl VcsError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::ProcessSpawn { .. } => "VcsProcessSpawnError",
            Self::ProcessExit { .. } => "VcsProcessExitError",
            Self::ProcessTimeout { .. } => "VcsProcessTimeoutError",
            Self::ProcessOutputRead { .. } => "VcsProcessOutputReadError",
            Self::ProcessMissingExitCode { .. } => "VcsProcessMissingExitCodeError",
            Self::UnsupportedOperation { .. } => "VcsUnsupportedOperationError",
        }
    }

    pub fn message(&self) -> String {
        let place = |context: &VcsProcessErrorContext| {
            format!(
                "{}: {} ({})",
                context.operation, context.command, context.cwd
            )
        };
        match self {
            Self::ProcessSpawn { context, .. } => {
                format!("VCS process failed to spawn in {}", place(context))
            }
            Self::ProcessExit {
                context,
                exit_code,
                detail,
                ..
            } => format!(
                "VCS process failed in {} exited with {exit_code} - {detail}",
                place(context)
            ),
            Self::ProcessTimeout {
                context,
                timeout_ms,
            } => format!(
                "VCS process timed out in {} after {timeout_ms}ms",
                place(context)
            ),
            Self::ProcessOutputRead {
                context, stream, ..
            } => format!("VCS process failed to read {stream} in {}", place(context)),
            Self::ProcessMissingExitCode { context } => format!(
                "VCS process completed without an exit code in {}",
                place(context)
            ),
            Self::UnsupportedOperation {
                operation,
                kind,
                detail,
            } => format!("VCS operation is unsupported for {kind} in {operation}: {detail}"),
        }
    }
}

impl VcsError {
    /// The error as its schema encodes it.
    pub fn encode(&self) -> Value {
        match self {
            Self::ProcessSpawn { context, cause, .. } => {
                let mut error = context.encode(self.tag());
                error["cause"] = vcs_process::defect(cause);
                error
            }
            Self::ProcessExit {
                context,
                exit_code,
                detail,
                failure_kind,
                retryable,
                stderr_length,
                stderr_truncated,
            } => {
                let mut error = context.encode(self.tag());
                error["exitCode"] = json!(exit_code);
                error["detail"] = json!(detail);
                if let Some(failure_kind) = failure_kind {
                    error["failureKind"] = json!(failure_kind.as_str());
                }
                if *retryable {
                    error["retryable"] = json!(true);
                }
                if let Some(stderr_length) = stderr_length {
                    error["stderrLength"] = json!(stderr_length);
                }
                if let Some(stderr_truncated) = stderr_truncated {
                    error["stderrTruncated"] = json!(stderr_truncated);
                }
                error
            }
            Self::ProcessTimeout {
                context,
                timeout_ms,
            } => {
                let mut error = context.encode(self.tag());
                error["timeoutMs"] = json!(u64::try_from(*timeout_ms).unwrap_or(u64::MAX));
                error
            }
            Self::ProcessOutputRead {
                context,
                stream,
                cause,
            } => {
                let mut error = context.encode(self.tag());
                error["stream"] = json!(stream);
                error["cause"] = vcs_process::defect(cause);
                error
            }
            Self::ProcessMissingExitCode { context } => context.encode(self.tag()),
            Self::UnsupportedOperation {
                operation,
                kind,
                detail,
            } => json!({
                "_tag": self.tag(),
                "operation": operation,
                "kind": kind,
                "detail": detail,
            }),
        }
    }
}

impl fmt::Display for VcsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for VcsError {}

/// `VcsFreshness` as a live local read reports it: its source is `live-local` and it never expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsFreshness {
    pub source: &'static str,
    pub observed_at: jiff::Timestamp,
    pub expires_at: Option<jiff::Timestamp>,
}

fn now_freshness() -> VcsFreshness {
    VcsFreshness {
        source: "live-local",
        observed_at: jiff::Timestamp::now(),
        expires_at: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsRepositoryIdentity {
    pub kind: &'static str,
    pub root_path: String,
    pub metadata_path: Option<String>,
    pub freshness: VcsFreshness,
}

// ---- `VcsProcess` ----

#[derive(Debug, Clone)]
pub struct VcsProcessInput {
    pub operation: &'static str,
    pub command: String,
    pub args: Vec<String>,
    /// Names the repository in errors. The process itself starts in the server's own directory.
    pub cwd: String,
    pub env: Vec<(&'static str, &'static str)>,
    pub allow_non_zero_exit: bool,
    pub timeout: Duration,
    /// Output past this is dropped.
    pub max_output_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsProcessOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// `VcsProcess.run`.
pub type VcsProcessRun = Arc<
    dyn Fn(VcsProcessInput) -> BoxFuture<'static, Result<VcsProcessOutput, VcsError>> + Send + Sync,
>;

fn failure_kind(stderr: &str) -> VcsProcessExitFailureKind {
    match vcs_process::classify_non_zero_exit(stderr, None).as_str() {
        "authentication" => VcsProcessExitFailureKind::Authentication,
        "rate-limited" => VcsProcessExitFailureKind::RateLimited,
        _ => VcsProcessExitFailureKind::CommandFailed,
    }
}

// Classify before discarding stderr; keep paths and process output out of errors.
pub(crate) fn exit_error(
    context: Box<VcsProcessErrorContext>,
    output: &VcsProcessOutput,
) -> VcsError {
    let failure_kind = failure_kind(&output.stderr);
    let detail = if is_index_locked(&output.stderr) {
        GIT_INDEX_LOCKED_DETAIL
    } else {
        match failure_kind {
            VcsProcessExitFailureKind::Authentication => "Authentication failed.",
            VcsProcessExitFailureKind::RateLimited => "API rate limit exceeded.",
            VcsProcessExitFailureKind::CommandFailed => "Process exited with a non-zero status.",
        }
    };
    VcsError::ProcessExit {
        context,
        exit_code: output.exit_code,
        detail: detail.to_owned(),
        failure_kind: Some(failure_kind),
        retryable: failure_kind == VcsProcessExitFailureKind::CommandFailed
            && is_transient_git_exit(&output.stderr),
        stderr_length: Some(output.stderr.encode_utf16().count()),
        stderr_truncated: Some(output.stderr_truncated),
    }
}

/// Reads to the end so the process never blocks, keeping the first `max` bytes.
async fn read_truncated(
    stream: Option<impl AsyncRead + Unpin>,
    max: usize,
) -> std::io::Result<(String, bool)> {
    let mut output = Vec::new();
    let mut truncated = false;
    if let Some(mut stream) = stream {
        let mut chunk = [0_u8; 8192];
        loop {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            let kept = read.min(max - output.len());
            truncated |= kept < read;
            output.extend_from_slice(&chunk[..kept]);
        }
    }
    Ok((String::from_utf8_lossy(&output).into_owned(), truncated))
}

async fn run_git(
    input: VcsProcessInput,
    env: Vec<(OsString, OsString)>,
) -> Result<VcsProcessOutput, VcsError> {
    let context = Box::new(VcsProcessErrorContext {
        operation: input.operation.to_owned(),
        command: input.command.clone(),
        cwd: input.cwd.clone(),
        argument_count: Some(input.args.len()),
    });
    let mut command = Command::new(&input.command);
    command
        .args(&input.args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|cause| VcsError::ProcessSpawn {
        context: context.clone(),
        not_found: cause.kind() == std::io::ErrorKind::NotFound,
        cause: cause.to_string(),
    })?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (stdout, stderr, status) = tokio::time::timeout(input.timeout, async {
        tokio::join!(
            read_truncated(stdout, input.max_output_bytes),
            read_truncated(stderr, input.max_output_bytes),
            child.wait(),
        )
    })
    .await
    .map_err(|_| VcsError::ProcessTimeout {
        context: context.clone(),
        timeout_ms: input.timeout.as_millis(),
    })?;
    let read_error = |stream| {
        let context = context.clone();
        move |cause: std::io::Error| VcsError::ProcessOutputRead {
            context,
            stream,
            cause: cause.to_string(),
        }
    };
    let (stdout, stdout_truncated) = stdout.map_err(read_error("stdout"))?;
    let (stderr, stderr_truncated) = stderr.map_err(read_error("stderr"))?;
    let Some(exit_code) = status.map_err(read_error("exitCode"))?.code() else {
        return Err(VcsError::ProcessMissingExitCode { context });
    };
    let output = VcsProcessOutput {
        exit_code,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    };
    if exit_code != 0 && !input.allow_non_zero_exit {
        return Err(exit_error(context, &output));
    }
    Ok(output)
}

/// `VcsProcess.make` for Git commands, started with this process's environment.
pub fn vcs_process() -> VcsProcessRun {
    Arc::new(|input| {
        let env = server_git_env(&host_environment(), &input.env, host_process::platform());
        run_git(input, env).boxed()
    })
}

// ---- `GitVcsDriver` ----

/// `VcsDriver`, as far as the registry uses it.
pub trait VcsDriver: Send + Sync {
    fn detect_repository<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<VcsRepositoryIdentity>, VcsError>>;
}

pub struct GitVcsDriver {
    run: VcsProcessRun,
}

/// Git's answer without the newline that ends it; a path may itself end in whitespace.
fn without_final_newline(stdout: &str) -> &str {
    stdout.strip_suffix('\n').unwrap_or(stdout)
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

impl GitVcsDriver {
    pub fn new(run: VcsProcessRun) -> Self {
        Self { run }
    }

    fn git_command(&self, cwd: &str, args: &[&str]) -> VcsProcessInput {
        VcsProcessInput {
            operation: DETECT_OPERATION,
            command: "git".to_owned(),
            args: ["-C", cwd]
                .iter()
                .chain(args)
                .map(|arg| (*arg).to_owned())
                .collect(),
            cwd: cwd.to_owned(),
            env: Vec::new(),
            allow_non_zero_exit: false,
            timeout: DEFAULT_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    /// Returns stdout, or `None` when there is no work tree. A non-repository exits 128 like a
    /// broken one, so only Git's message (pinned to the C locale) or a missing cwd tells them
    /// apart.
    async fn probe_work_tree(
        &self,
        cwd: &str,
        args: &[&str],
        max_output_bytes: usize,
    ) -> Result<Option<String>, VcsError> {
        let result = (self.run)(VcsProcessInput {
            env: vec![("LC_ALL", "C")],
            allow_non_zero_exit: true,
            timeout: REPOSITORY_DETECTION_TIMEOUT,
            max_output_bytes,
            ..self.git_command(cwd, args)
        })
        .await;
        let result = match result {
            Err(VcsError::ProcessSpawn {
                not_found: true, ..
            }) => return Ok(None),
            result => result?,
        };
        if result.exit_code == 0 {
            return Ok(Some(result.stdout));
        }
        // Git before 2.38 answers "false" for a bare repo, then fails on --show-toplevel.
        // Match line prefixes only: a path inside a diagnostic may contain the same words.
        if result.stdout.starts_with("false")
            || has_stderr_line(
                &result.stderr,
                &[
                    "fatal: not a git repository",
                    "fatal: cannot use bare repository",
                ],
            )
            || !tokio::fs::try_exists(cwd).await.unwrap_or(true)
        {
            return Ok(None);
        }
        let detail = js_trim(&result.stderr);
        Err(VcsError::ProcessExit {
            context: Box::new(VcsProcessErrorContext {
                operation: WORK_TREE_PROBE_OPERATION.to_owned(),
                command: "git rev-parse".to_owned(),
                cwd: cwd.to_owned(),
                argument_count: None,
            }),
            exit_code: result.exit_code,
            detail: if detail.is_empty() {
                "git rev-parse failed".to_owned()
            } else {
                detail.to_owned()
            },
            failure_kind: None,
            retryable: false,
            stderr_length: None,
            stderr_truncated: None,
        })
    }

    async fn detect(&self, cwd: &str) -> Result<Option<VcsRepositoryIdentity>, VcsError> {
        // One spawn answers all three; outside a work tree it exits non-zero or prints "false".
        let Some(stdout) = self
            .probe_work_tree(
                cwd,
                &[
                    "rev-parse",
                    "--is-inside-work-tree",
                    "--show-toplevel",
                    "--git-common-dir",
                ],
                16_384,
            )
            .await?
        else {
            return Ok(None);
        };
        let lines: Vec<&str> = without_final_newline(&stdout).split('\n').collect();
        if lines.first().map(|line| js_trim(line)) != Some("true") {
            return Ok(None);
        }
        let (root_path, metadata_path) = if let [_, root, git_common_dir] = lines[..] {
            (root.to_owned(), non_empty(git_common_dir))
        } else {
            // A newline inside a path breaks the line framing; ask for each path on its own.
            let root = (self.run)(self.git_command(cwd, &["rev-parse", "--show-toplevel"])).await?;
            let git_common_dir =
                (self.run)(self.git_command(cwd, &["rev-parse", "--git-common-dir"]))
                    .await
                    .ok();
            (
                without_final_newline(&root.stdout).to_owned(),
                git_common_dir.and_then(|output| non_empty(without_final_newline(&output.stdout))),
            )
        };
        Ok(Some(VcsRepositoryIdentity {
            kind: "git",
            root_path,
            metadata_path,
            freshness: now_freshness(),
        }))
    }
}

impl VcsDriver for GitVcsDriver {
    fn detect_repository<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<VcsRepositoryIdentity>, VcsError>> {
        self.detect(cwd).boxed()
    }
}

// ---- `VcsProvisioningService` ----

/// `resolveRequestedKind` and the registry's `get`: only Git repositories can be made.
pub fn check_requested_kind(kind: Option<&str>) -> Result<(), VcsError> {
    match kind.unwrap_or("git") {
        "git" => Ok(()),
        "unknown" => Err(VcsError::UnsupportedOperation {
            operation: "VcsProvisioningService.resolveRequestedKind".to_owned(),
            kind: "unknown".to_owned(),
            detail: "A concrete VCS driver kind is required for repository provisioning."
                .to_owned(),
        }),
        kind => Err(unregistered(kind)),
    }
}

/// `initRepository`.
pub async fn init_repository(cwd: &str) -> Result<(), VcsError> {
    let git = GitVcsDriver::new(vcs_process());
    let input = VcsProcessInput {
        operation: "GitVcsDriver.initRepository",
        timeout: Duration::from_millis(10_000),
        max_output_bytes: 64 * 1024,
        ..git.git_command(cwd, &["init"])
    };
    (git.run)(input).await.map(|_| ())
}

// ---- `VcsDriverRegistry` ----

fn unregistered(kind: &str) -> VcsError {
    VcsError::UnsupportedOperation {
        operation: "VcsDriverRegistry.get".to_owned(),
        kind: kind.to_owned(),
        detail: format!("No {kind} VCS driver is registered."),
    }
}

/// `requested_kind` is a `VcsDriverKind` or `auto`.
pub type VcsDriverResolveInput = VcsProjectConfigResolveInput;

#[derive(Clone)]
pub struct VcsDriverHandle {
    pub kind: String,
    pub repository: VcsRepositoryIdentity,
    pub driver: Arc<dyn VcsDriver>,
}

/// `VcsProjectConfig.resolveKind`.
pub type ResolveKind = Arc<dyn Fn(&VcsDriverResolveInput) -> String + Send + Sync>;

#[derive(Clone, PartialEq, Eq, Hash)]
struct DetectionCacheKey {
    requested_kind: String,
    cwd: String,
}

struct Detected {
    handle: VcsDriverHandle,
    git_entries: Vec<bool>,
}

type Detection = Result<Option<Arc<Detected>>, VcsError>;
type DetectionSlot = Arc<OnceCell<(Detection, Instant)>>;

/// Lookups for one key at the same time share one detection; only a found repository is kept.
struct DetectionCache {
    entries: Mutex<IndexMap<DetectionCacheKey, DetectionSlot>>,
}

impl DetectionCache {
    async fn get(
        &self,
        key: &DetectionCacheKey,
        lookup: impl Future<Output = Detection>,
    ) -> Detection {
        let slot = {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let held = entries.shift_remove(key).filter(|slot| {
                slot.get().is_none_or(|(detection, at)| {
                    matches!(detection, Ok(Some(_))) && at.elapsed() < DETECTION_CACHE_TTL
                })
            });
            let slot = held.unwrap_or_default();
            entries.insert(key.clone(), Arc::clone(&slot));
            while entries.len() > DETECTION_CACHE_CAPACITY {
                entries.shift_remove_index(0);
            }
            slot
        };
        slot.get_or_init(|| async { (lookup.await, Instant::now()) })
            .await
            .0
            .clone()
    }

    fn invalidate(&self, key: &DetectionCacheKey) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shift_remove(key);
    }
}

struct DiskState {
    git_entries: Vec<bool>,
    repository_on_disk: bool,
}

// Symlinks can put cwd outside root; then inspect cwd alone.
fn folders_below_root(cwd: &str, root_path: &str) -> Vec<String> {
    let relative = path_relative(root_path, cwd);
    if relative.starts_with("..") || path_is_absolute(&relative) {
        return vec![cwd.to_owned()];
    }
    let levels = relative.split(std::path::MAIN_SEPARATOR).count();
    (0..levels)
        .map(|levels_up| {
            let mut parts = vec![".."; levels_up + 1];
            parts[0] = cwd;
            path_resolve(&parts)
        })
        .collect()
}

async fn read_disk_state(cwd: &str, repository: &VcsRepositoryIdentity) -> Option<DiskState> {
    let mut git_entries = Vec::new();
    for folder in folders_below_root(cwd, &repository.root_path) {
        git_entries.push(
            tokio::fs::try_exists(Path::new(&folder).join(".git"))
                .await
                .ok()?,
        );
    }
    let mut repository_on_disk = tokio::fs::try_exists(cwd).await.ok()?;
    if let Some(metadata_path) = &repository.metadata_path {
        repository_on_disk &= tokio::fs::try_exists(path_resolve(&[cwd, metadata_path]))
            .await
            .ok()?;
    }
    Some(DiskState {
        git_entries,
        repository_on_disk,
    })
}

pub struct VcsDriverRegistry {
    git: Arc<dyn VcsDriver>,
    resolve_kind: ResolveKind,
    detection_cache: DetectionCache,
}

/// `make`.
pub fn make(run: VcsProcessRun, resolve_kind: ResolveKind) -> VcsDriverRegistry {
    VcsDriverRegistry {
        git: Arc::new(GitVcsDriver::new(run)),
        resolve_kind,
        detection_cache: DetectionCache {
            entries: Mutex::new(IndexMap::new()),
        },
    }
}

/// `layer`: the registry over real processes and each project's own config.
pub fn layer() -> VcsDriverRegistry {
    let project_config = vcs_project_config::layer();
    make(
        vcs_process(),
        Arc::new(move |input| project_config.resolve_kind(input)),
    )
}

impl VcsDriverRegistry {
    pub fn get(&self, kind: &str) -> Result<Arc<dyn VcsDriver>, VcsError> {
        if kind == "git" {
            return Ok(Arc::clone(&self.git));
        }
        Err(unregistered(kind))
    }

    async fn detect_with_driver(
        kind: &str,
        driver: Arc<dyn VcsDriver>,
        cwd: &str,
    ) -> Result<Option<VcsDriverHandle>, VcsError> {
        // Status, review and source control show a repository Git cannot read as none at all.
        // Checkpoints need the failure, so CheckpointStore asks the driver directly.
        let repository = match driver.detect_repository(cwd).await {
            Err(VcsError::ProcessExit { context, .. })
                if context.operation == WORK_TREE_PROBE_OPERATION =>
            {
                None
            }
            detected => detected?,
        };
        Ok(repository.map(|repository| VcsDriverHandle {
            kind: kind.to_owned(),
            repository,
            driver,
        }))
    }

    async fn look_up(&self, key: &DetectionCacheKey) -> Detection {
        let kind = match key.requested_kind.as_str() {
            "auto" | "unknown" => "git",
            kind => kind,
        };
        let Some(handle) = Self::detect_with_driver(kind, self.get(kind)?, &key.cwd).await? else {
            return Ok(None);
        };
        let git_entries = read_disk_state(&key.cwd, &handle.repository)
            .await
            .map(|disk| disk.git_entries)
            .unwrap_or_default();
        Ok(Some(Arc::new(Detected {
            handle,
            git_entries,
        })))
    }

    pub async fn detect(
        &self,
        input: &VcsDriverResolveInput,
    ) -> Result<Option<VcsDriverHandle>, VcsError> {
        let key = DetectionCacheKey {
            requested_kind: (self.resolve_kind)(input),
            cwd: input.cwd.clone(),
        };
        let Some(cached) = self.detection_cache.get(&key, self.look_up(&key)).await? else {
            return Ok(None);
        };
        let disk = read_disk_state(&key.cwd, &cached.handle.repository).await;
        if disk
            .is_some_and(|disk| disk.repository_on_disk && disk.git_entries == cached.git_entries)
        {
            return Ok(Some(cached.handle.clone()));
        }
        self.detection_cache.invalidate(&key);
        let detected = self.detection_cache.get(&key, self.look_up(&key)).await?;
        Ok(detected.map(|detected| detected.handle.clone()))
    }

    pub async fn resolve(
        &self,
        input: &VcsDriverResolveInput,
    ) -> Result<VcsDriverHandle, VcsError> {
        if let Some(detected) = self.detect(input).await? {
            return Ok(detected);
        }
        let requested_kind = input.requested_kind.as_deref().unwrap_or("auto");
        let (kind, detail) = if requested_kind == "auto" {
            (
                "unknown",
                format!("No supported VCS repository was detected at {}.", input.cwd),
            )
        } else {
            (
                requested_kind,
                format!(
                    "No {requested_kind} repository was detected at {}.",
                    input.cwd
                ),
            )
        };
        Err(VcsError::UnsupportedOperation {
            operation: "VcsDriverRegistry.resolve".to_owned(),
            kind: kind.to_owned(),
            detail,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "driver_registry_tests.rs"]
mod tests;
