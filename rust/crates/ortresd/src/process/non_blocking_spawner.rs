#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/process/NonBlockingSpawner.ts` (178 lines).
//!
//! Declarations: `DEFAULT_PATH`, `CHECK_LIMIT`, `directoryTails`, `waiting`,
//! `running`, `access`, `check`, `childPath`, `spawnFailure`, `cwdFailure`,
//! `findExecutable`, `make`, `layer`. Depends on the `HostProcess` (#1944)
//! and `envTrampoline` (#2113) ports. The Effect `ChildProcessSpawner` is
//! modelled over injected spawn/access slices; Effects become futures.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use ortres_shared::env_trampoline::env_trampoline;

// libuv's _PATH_DEFPATH, searched when the child environment has no PATH.
pub const DEFAULT_PATH: &str = "/usr/bin:/bin";

// A check on a hung mount holds a libuv threadpool thread until the mount answers, and the
// pool's four threads also compress every WebSocket frame. Checks therefore run one at a time
// per directory and two at a time overall; the rest wait without holding a thread.
pub const CHECK_LIMIT: usize = 2;

/// Errno exception shape (`NodeJS.ErrnoException`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrnoError {
    pub code: String,
    pub errno: i64,
    pub syscall: String,
    pub message: String,
}

pub type AccessFn = Arc<
    dyn Fn(String, u32) -> Pin<Box<dyn Future<Output = Result<(), ErrnoError>> + Send>>
        + Send
        + Sync,
>;

pub const F_OK: u32 = 0;
pub const X_OK: u32 = 1;

/// Global check scheduler (directory tails + global slot waiters).
pub struct CheckScheduler {
    directory_tails: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    waiting: Arc<Mutex<Vec<Arc<tokio::sync::Notify>>>>,
    running: Arc<std::sync::atomic::AtomicI64>,
}

static GLOBAL_SCHEDULER: OnceLock<CheckScheduler> = OnceLock::new();

pub fn global_scheduler() -> &'static CheckScheduler {
    GLOBAL_SCHEDULER.get_or_init(CheckScheduler::new)
}

impl CheckScheduler {
    pub fn new() -> Self {
        Self {
            directory_tails: Arc::new(Mutex::new(HashMap::new())),
            waiting: Arc::new(Mutex::new(Vec::new())),
            running: Arc::new(std::sync::atomic::AtomicI64::new(0)),
        }
    }

    async fn access(&self, access_fn: &AccessFn, path: &str, mode: u32) -> Option<ErrnoError> {
        // Slot handoff: a waiter takes over the slot, so the count only drops when nobody waits.
        let running = self.running.load(std::sync::atomic::Ordering::SeqCst);
        let waiter = if running < CHECK_LIMIT as i64
            && self
                .running
                .compare_exchange(
                    running,
                    running + 1,
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                )
                .is_ok()
        {
            None
        } else {
            let notify = Arc::new(tokio::sync::Notify::new());
            self.waiting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(Arc::clone(&notify));
            Some(notify)
        };
        if let Some(waiter) = &waiter {
            waiter.notified().await;
        }
        let release = |scheduler: &CheckScheduler| {
            // A waiter takes over the slot.
            let mut waiting = scheduler
                .waiting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next = waiting.first().cloned();
            match next {
                Some(next) => {
                    waiting.retain(|entry| !Arc::ptr_eq(entry, &next));
                    next.notify_one();
                }
                None => {
                    scheduler
                        .running
                        .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        };
        let result = access_fn(path.to_string(), mode).await;
        release(self);
        result.err()
    }

    /// `check(directory, path, mode)`: queued per directory, two at a time overall.
    pub async fn check(
        &self,
        access_fn: &AccessFn,
        directory: &str,
        path: &str,
        mode: u32,
    ) -> Option<ErrnoError> {
        let tail = {
            let mut tails = self
                .directory_tails
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tails
                .entry(directory.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let outcome = {
            let _guard = tail.lock().await;
            self.access(access_fn, path, mode).await
        };
        let mut tails = self
            .directory_tails
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if Arc::strong_count(&tail) == 2
            && tails
                .get(directory)
                .is_some_and(|current| Arc::ptr_eq(current, &tail))
        {
            tails.remove(directory);
        }
        outcome
    }
}

impl Default for CheckScheduler {
    fn default() -> Self {
        Self::new()
    }
}

/// `childPath` (lines 56–61): the PATH the child searches.
pub fn child_path(
    env: Option<&HashMap<String, Option<String>>>,
    extend_env: Option<bool>,
    process_path: Option<&str>,
) -> Option<String> {
    match env {
        None => process_path.map(str::to_string),
        Some(env) => {
            if !env.contains_key("PATH") {
                return if extend_env == Some(true) {
                    process_path.map(str::to_string)
                } else {
                    None
                };
            }
            match env.get("PATH") {
                Some(Some(value)) => Some(value.clone()),
                _ => None,
            }
        }
    }
}

/// `spawnFailure` (lines 64–80): the PlatformError Effect's Node spawner reports.
pub fn spawn_failure(command: &StandardCommand, code: &str) -> PlatformError {
    let display = command_line_display(
        std::iter::once(command.command.as_str()).chain(
            command
                .args
                .iter()
                .map(|arg| arg.strip_prefix('\u{1}').unwrap_or(arg.as_str())),
        ),
    );
    let syscall = format!("spawn {}", command.command);
    let (tag, errno) = if code == "ENOENT" {
        ("NotFound", -2)
    } else {
        ("PermissionDenied", -13)
    };
    let mut cause = serde_json::Map::new();
    cause.insert("errno".to_string(), serde_json::json!(errno));
    cause.insert("code".to_string(), serde_json::json!(code));
    cause.insert("syscall".to_string(), serde_json::json!(syscall));
    cause.insert("path".to_string(), serde_json::json!(command.command));
    let spawnargs: Vec<Value> = command
        .args
        .iter()
        .map(|arg| {
            if is_redacted(arg) {
                Value::String("<redacted>".to_string())
            } else {
                Value::String(arg.clone())
            }
        })
        .collect();
    cause.insert("spawnargs".to_string(), Value::Array(spawnargs));
    PlatformError {
        tag: tag.to_string(),
        module: "ChildProcess".to_string(),
        method: "spawn".to_string(),
        path_or_descriptor: display,
        syscall: Some(syscall.clone()),
        cause: Some(Value::Object(cause)),
    }
}

fn is_redacted(value: &str) -> bool {
    // Redacted values are wrapped by Effect's Redacted; in this port an arg is
    // redacted when the caller marked it via the `\u{1}` sentinel prefix.
    value.starts_with('\u{1}')
}

pub fn to_redacted(value: &str) -> String {
    format!("\u{1}{value}")
}

/// `cwdFailure` (lines 83–98).
pub fn cwd_failure(cwd: &str, cause: &ErrnoError) -> PlatformError {
    let tag = match cause.code.as_str() {
        "ENOENT" => "NotFound",
        "EACCES" | "EPERM" => "PermissionDenied",
        "ENOTDIR" | "ELOOP" => "BadResource",
        _ => "Unknown",
    };
    PlatformError {
        tag: tag.to_string(),
        module: "FileSystem".to_string(),
        method: "access".to_string(),
        path_or_descriptor: cwd.to_string(),
        syscall: if cause.syscall.is_empty() {
            None
        } else {
            Some(cause.syscall.clone())
        },
        cause: Some(serde_json::json!({
            "message": cause.message,
            "errno": cause.errno,
            "code": cause.code,
            "syscall": cause.syscall,
        })),
    }
}

/// `PlatformError` (`systemError` shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformError {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub module: String,
    pub method: String,
    #[serde(rename = "pathOrDescriptor")]
    pub path_or_descriptor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syscall: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl PlatformError {
    pub fn reason_tag(&self) -> &str {
        &self.tag
    }
}

/// `ChildProcess.CommandOptions` subset.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CommandOptions {
    pub cwd: Option<String>,
    pub shell: Option<CommandShell>,
    pub env: Option<HashMap<String, Option<String>>>,
    pub extend_env: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CommandShell {
    Bool(bool),
    String(String),
}

impl CommandShell {
    pub fn as_bool(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::String(_) => true,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Self::String(path) => Some(path),
            Self::Bool(_) => None,
        }
    }
}

/// `ChildProcess.StandardCommand` subset.
#[derive(Debug, Clone, PartialEq)]
pub struct StandardCommand {
    pub command: String,
    pub args: Vec<String>,
    pub options: CommandOptions,
}

impl StandardCommand {
    pub fn new(command: impl Into<String>, args: Vec<String>, options: CommandOptions) -> Self {
        Self {
            command: command.into(),
            args,
            options,
        }
    }
}

/// `ChildProcess.Command` (standard or piped).
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Standard(StandardCommand),
    PipeTo {
        left: Box<Command>,
        right: Box<Command>,
        options: CommandOptions,
    },
}

pub fn command_line_display<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    // CommandLine.display([...], { format: "posix" }): space-join with quoting for unsafe words.
    parts
        .map(|part| {
            if part.is_empty()
                || part.chars().any(|c| {
                    !(c.is_ascii_alphanumeric()
                        || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | '@' | '+' | ','))
                })
            {
                format!("'{}'", part.replace('\'', "'\\''"))
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `findExecutable` (lines 105–129): fails as a native spawn does.
pub async fn find_executable(
    scheduler: &CheckScheduler,
    access_fn: &AccessFn,
    command: &StandardCommand,
    cwd: Option<&str>,
    process_path: Option<&str>,
) -> Result<(), PlatformError> {
    let from_cwd = |path: &str| -> String {
        match cwd {
            None => path.to_string(),
            Some(cwd) => {
                if path.starts_with('/') {
                    path.to_string()
                } else {
                    format!("{cwd}/{path}")
                }
            }
        }
    };
    let candidates: Vec<String> = if command.command.contains('/') {
        vec![from_cwd(&command.command)]
    } else {
        let path_value = child_path(
            command.options.env.as_ref(),
            command.options.extend_env,
            process_path,
        )
        .unwrap_or_else(|| DEFAULT_PATH.to_string());
        path_value
            .split(':')
            .map(|entry| {
                let directory = if entry.is_empty() { "." } else { entry };
                format!("{}/{}", from_cwd(directory), command.command)
            })
            .collect()
    };
    let mut denied = false;
    for candidate in &candidates {
        let directory = dirname_or_root(candidate);
        let error = scheduler
            .check(access_fn, &directory, candidate, X_OK)
            .await;
        match error {
            None => return Ok(()),
            Some(error) if error.code == "ENOENT" || error.code == "EACCES" => {
                denied = denied || error.code == "EACCES";
            }
            Some(_) => return Ok(()),
        }
    }
    Err(spawn_failure(
        command,
        if denied { "EACCES" } else { "ENOENT" },
    ))
}

fn dirname_or_root(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(at) => path[..at].to_string(),
        None => "/".to_string(),
    }
}

/// Injected native spawner.
pub type NativeSpawnFn = Arc<
    dyn Fn(Command) -> Pin<Box<dyn Future<Output = Result<String, PlatformError>> + Send>>
        + Send
        + Sync,
>;

/// `NonBlockingSpawner` (`Layer.effect(ChildProcessSpawner, make)` equivalent).
pub struct NonBlockingSpawner {
    native: NativeSpawnFn,
    active: bool,
    scheduler: Arc<CheckScheduler>,
    access: AccessFn,
}

impl NonBlockingSpawner {
    /// `make` (lines 131–172).
    pub fn make(
        native: NativeSpawnFn,
        platform: &str,
        supports_env_chdir_flag: bool,
        access: AccessFn,
    ) -> Self {
        let active = platform == "linux" && supports_env_chdir_flag;
        Self {
            native,
            active,
            scheduler: Arc::new(CheckScheduler::new()),
            access,
        }
    }

    /// `layer` equivalent.
    pub fn layer(
        native: NativeSpawnFn,
        platform: &str,
        supports_env_chdir_flag: bool,
        access: AccessFn,
    ) -> Self {
        Self::make(native, platform, supports_env_chdir_flag, access)
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// `prepareStandard` (lines 138–156).
    pub async fn prepare_standard(
        &self,
        command: &StandardCommand,
    ) -> Result<StandardCommand, PlatformError> {
        let shell = command.options.shell.as_ref();
        let shell_requested = shell.is_some_and(|shell| shell.as_bool());
        if (shell_requested && !command.args.is_empty()) || command.command.contains('\0') {
            return Ok(command.clone());
        }
        let effective = if shell_requested {
            StandardCommand::new(
                shell
                    .and_then(|shell| shell.path())
                    .unwrap_or("/bin/sh")
                    .to_string(),
                vec!["-c".to_string(), command.command.clone()],
                command.options.clone(),
            )
        } else {
            command.clone()
        };
        let cwd = command
            .options
            .cwd
            .clone()
            .map(|given| resolve_lexical(&given));
        let trampoline = env_trampoline(&effective.command, &effective.args, cwd.as_deref());
        let Some((trampoline_command, trampoline_args)) = trampoline else {
            return Ok(command.clone());
        };
        if let (Some(given_cwd), Some(resolved_cwd)) =
            (command.options.cwd.as_deref(), cwd.as_deref())
        {
            let error = self
                .scheduler
                .check(&self.access, resolved_cwd, given_cwd, F_OK)
                .await;
            if let Some(error) = error {
                return Err(cwd_failure(given_cwd, &error));
            }
        }
        let mut options = effective.options.clone();
        options.cwd = None;
        options.shell = None;
        let checked = StandardCommand::new(
            effective.command.clone(),
            effective.args.clone(),
            options.clone(),
        );
        find_executable(
            &self.scheduler,
            &self.access,
            &checked,
            cwd.as_deref(),
            std::env::var("PATH").ok().as_deref(),
        )
        .await?;
        Ok(StandardCommand::new(
            trampoline_command,
            trampoline_args,
            options,
        ))
    }

    async fn prepare(&self, command: &Command) -> Result<Command, PlatformError> {
        match command {
            Command::Standard(standard) => {
                Ok(Command::Standard(self.prepare_standard(standard).await?))
            }
            Command::PipeTo {
                left,
                right,
                options,
            } => {
                let left = Box::pin(self.prepare(left)).await?;
                let right = Box::pin(self.prepare(right)).await?;
                Ok(Command::PipeTo {
                    left: Box::new(left),
                    right: Box::new(right),
                    options: options.clone(),
                })
            }
        }
    }

    /// `spawn` (lines 167–171).
    pub async fn spawn(&self, command: Command) -> Result<String, PlatformError> {
        if !self.active {
            return (self.native)(command).await;
        }
        let prepared = self.prepare(&command).await?;
        (self.native)(prepared).await
    }
}

fn resolve_lexical(value: &str) -> String {
    if value.starts_with('/') {
        let mut parts = Vec::new();
        for part in value.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        return format!("/{}", parts.join("/"));
    }
    use std::path::{Path, PathBuf};
    let path = Path::new(value);
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    normalize_components(&base.join(path))
        .to_string_lossy()
        .into_owned()
}

fn normalize_components(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut normalized = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn errno(code: &str, errno_value: i64) -> ErrnoError {
        ErrnoError {
            code: code.to_string(),
            errno: errno_value,
            syscall: "access".to_string(),
            message: format!("{code} error"),
        }
    }

    fn access_ok() -> AccessFn {
        Arc::new(|_path, _mode| Box::pin(async { Ok(()) }))
    }

    // TS: NonBlockingSpawner.test.ts branches (part-1 slice): findExecutable / childPath / spawner gate
    #[tokio::test]
    async fn find_executable_reports_enoent_and_eacces() {
        let scheduler = CheckScheduler::new();
        let command = StandardCommand::new(
            "missing-tool",
            vec!["--version".to_string()],
            CommandOptions {
                env: Some(HashMap::from([(
                    "PATH".to_string(),
                    Some("/stale:/fresh".to_string()),
                )])),
                ..Default::default()
            },
        );
        let all_missing: AccessFn =
            Arc::new(|_path, _mode| Box::pin(async { Err(errno("ENOENT", -2)) }));
        let error = find_executable(&scheduler, &all_missing, &command, None, Some("/usr/bin"))
            .await
            .expect_err("missing everywhere");
        assert_eq!(error.tag, "NotFound");
        assert_eq!(error.module, "ChildProcess");
        assert_eq!(error.method, "spawn");
        assert_eq!(error.path_or_descriptor, "missing-tool --version");
        assert_eq!(
            error
                .cause
                .as_ref()
                .and_then(|cause| cause.get("code"))
                .and_then(Value::as_str),
            Some("ENOENT")
        );

        // Any EACCES candidate makes the final failure EACCES.
        let denied_first: AccessFn = Arc::new(|path, _mode| {
            Box::pin(async move {
                if path.starts_with("/stale") {
                    Err(errno("EACCES", -13))
                } else {
                    Err(errno("ENOENT", -2))
                }
            })
        });
        let error = find_executable(&scheduler, &denied_first, &command, None, Some("/usr/bin"))
            .await
            .expect_err("denied first");
        assert_eq!(error.tag, "PermissionDenied");

        // Success on any candidate passes; other errnos pass through to the spawner.
        let found_second: AccessFn = Arc::new(|path, _mode| {
            Box::pin(async move {
                if path.starts_with("/fresh") {
                    Ok(())
                } else {
                    Err(errno("ENOENT", -2))
                }
            })
        });
        find_executable(&scheduler, &found_second, &command, None, Some("/usr/bin"))
            .await
            .expect("found on second PATH entry");
        let weird: AccessFn = Arc::new(|_path, _mode| Box::pin(async { Err(errno("ELOOP", -40)) }));
        find_executable(&scheduler, &weird, &command, None, Some("/usr/bin"))
            .await
            .expect("other errnos pass through");

        // Explicit paths check only that candidate, joined to cwd as text.
        let explicit = StandardCommand::new("./missing", Vec::new(), CommandOptions::default());
        let probed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let probed_clone = Arc::clone(&probed);
        let recording: AccessFn = Arc::new(move |path, _mode| {
            let probed = Arc::clone(&probed_clone);
            Box::pin(async move {
                probed.lock().expect("lock").push(path);
                Err(errno("ENOENT", -2))
            })
        });
        let error = find_executable(
            &scheduler,
            &recording,
            &explicit,
            Some("/ws"),
            Some("/usr/bin"),
        )
        .await
        .expect_err("explicit missing");
        assert_eq!(error.tag, "NotFound");
        assert_eq!(probed.lock().expect("lock").as_slice(), ["/ws/./missing"]);
    }

    #[test]
    fn child_path_rules_match_the_ts_source() {
        let env_with_path: HashMap<String, Option<String>> =
            HashMap::from([("PATH".to_string(), Some("/custom".to_string()))]);
        assert_eq!(
            child_path(Some(&env_with_path), None, Some("/process")),
            Some("/custom".to_string())
        );
        let env_without_path: HashMap<String, Option<String>> = HashMap::new();
        assert_eq!(
            child_path(Some(&env_without_path), None, Some("/process")),
            None
        );
        assert_eq!(
            child_path(Some(&env_without_path), Some(true), Some("/process")),
            Some("/process".to_string())
        );
        assert_eq!(
            child_path(None, None, Some("/process")),
            Some("/process".to_string())
        );
        assert_eq!(child_path(None, None, None), None);
        let env_undefined: HashMap<String, Option<String>> =
            HashMap::from([("PATH".to_string(), None)]);
        assert_eq!(
            child_path(Some(&env_undefined), None, Some("/process")),
            None
        );
        assert_eq!(DEFAULT_PATH, "/usr/bin:/bin");
        assert_eq!(CHECK_LIMIT, 2);
    }

    #[test]
    fn cwd_and_spawn_failure_shapes() {
        let cwd = cwd_failure(
            "/missing",
            &ErrnoError {
                code: "ENOENT".to_string(),
                errno: -2,
                syscall: "access".to_string(),
                message: "no such file".to_string(),
            },
        );
        assert_eq!(cwd.tag, "NotFound");
        assert_eq!(cwd.module, "FileSystem");
        assert_eq!(cwd.method, "access");
        assert_eq!(cwd.path_or_descriptor, "/missing");
        for (code, expected) in [
            ("EACCES", "PermissionDenied"),
            ("EPERM", "PermissionDenied"),
            ("ENOTDIR", "BadResource"),
            ("ELOOP", "BadResource"),
            ("EIO", "Unknown"),
        ] {
            let failure = cwd_failure(
                "/x",
                &ErrnoError {
                    code: code.to_string(),
                    errno: -1,
                    syscall: "access".to_string(),
                    message: "x".to_string(),
                },
            );
            assert_eq!(failure.tag, expected, "{code}");
        }
        let command = StandardCommand::new(
            "tool",
            vec!["--flag".to_string(), to_redacted("secret")],
            CommandOptions::default(),
        );
        let failure = spawn_failure(&command, "EACCES");
        assert_eq!(failure.tag, "PermissionDenied");
        assert_eq!(
            failure
                .cause
                .as_ref()
                .and_then(|cause| cause.get("errno"))
                .and_then(Value::as_i64),
            Some(-13)
        );
        assert_eq!(failure.path_or_descriptor, "tool --flag secret");
    }

    #[tokio::test]
    async fn non_linux_passes_through_to_native() {
        let received: Arc<Mutex<Vec<Command>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let native: NativeSpawnFn = Arc::new(move |command| {
            let received = Arc::clone(&received_clone);
            Box::pin(async move {
                received.lock().expect("lock").push(command);
                Ok("ran".to_string())
            })
        });
        let spawner = NonBlockingSpawner::make(native, "darwin", true, access_ok());
        assert!(!spawner.is_active());
        let output = spawner
            .spawn(Command::Standard(StandardCommand::new(
                "true",
                Vec::new(),
                CommandOptions {
                    cwd: Some("/ws".to_string()),
                    ..Default::default()
                },
            )))
            .await
            .expect("spawn");
        assert_eq!(output, "ran");
        let received = received.lock().expect("lock");
        let Command::Standard(standard) = &received[0] else {
            panic!("expected standard command");
        };
        assert_eq!(standard.command, "true");
        assert_eq!(
            standard.options.cwd.as_deref(),
            Some("/ws"),
            "unchanged on darwin"
        );
    }

    #[tokio::test]
    async fn linux_prepare_finds_executable_and_trampolines() {
        let received: Arc<Mutex<Vec<Command>>> = Arc::new(Mutex::new(Vec::new()));
        let received_clone = Arc::clone(&received);
        let native: NativeSpawnFn = Arc::new(move |command| {
            let received = Arc::clone(&received_clone);
            Box::pin(async move {
                received.lock().expect("lock").push(command);
                Ok("ran".to_string())
            })
        });
        let spawner = NonBlockingSpawner::make(native, "linux", true, access_ok());
        assert!(spawner.is_active());
        let command = Command::Standard(StandardCommand::new(
            "true",
            Vec::new(),
            CommandOptions {
                cwd: Some("/ws".to_string()),
                env: Some(HashMap::from([(
                    "PATH".to_string(),
                    Some("/usr/bin".to_string()),
                )])),
                ..Default::default()
            },
        ));
        let output = spawner.spawn(command).await.expect("spawn");
        assert_eq!(output, "ran");
        {
            let received = received.lock().expect("lock");
            let Command::Standard(standard) = &received[0] else {
                panic!("expected standard command");
            };
            assert_eq!(standard.command, "/usr/bin/env", "trampolined through env");
            assert_eq!(standard.options.cwd, None, "cwd removed by the trampoline");
        }

        // Missing cwd fails before spawning with the FileSystem access error.
        let access_missing: AccessFn = Arc::new(|path, mode| {
            Box::pin(async move {
                if mode == F_OK && path == "/missing" {
                    Err(errno("ENOENT", -2))
                } else {
                    Ok(())
                }
            })
        });
        let failing = NonBlockingSpawner::make(
            Arc::new(|_| Box::pin(async { Ok("no".to_string()) })),
            "linux",
            true,
            access_missing,
        );
        let error = failing
            .spawn(Command::Standard(StandardCommand::new(
                "true",
                Vec::new(),
                CommandOptions {
                    cwd: Some("/missing".to_string()),
                    env: Some(HashMap::from([(
                        "PATH".to_string(),
                        Some("/usr/bin".to_string()),
                    )])),
                    ..Default::default()
                },
            )))
            .await
            .expect_err("missing cwd");
        assert_eq!(error.tag, "NotFound");
        assert_eq!(error.module, "FileSystem");
        let _ = layer(native_for_layer(), "linux", true, access_ok());
    }

    fn native_for_layer() -> NativeSpawnFn {
        Arc::new(|_| Box::pin(async { Ok("ran".to_string()) }))
    }

    fn layer(
        native: NativeSpawnFn,
        platform: &str,
        supports_env_chdir_flag: bool,
        access: AccessFn,
    ) -> NonBlockingSpawner {
        NonBlockingSpawner::layer(native, platform, supports_env_chdir_flag, access)
    }
}
