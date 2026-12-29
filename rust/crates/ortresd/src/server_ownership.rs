#![allow(dead_code)]

//! Port of `apps/server/src/serverOwnership.ts`.
//!
//! The lock is the same SQLite transaction the Node server takes, so either one refuses to start
//! beside the other.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _};
use rusqlite::{Connection, OpenFlags};
use tokio::task::JoinSet;

use crate::cloud::boot_service::{
    BOOT_SERVICE_LAUNCHD_LABEL, BOOT_SERVICE_PLIST_FILE, BOOT_SERVICE_UNIT_FILE,
};
use crate::cloud::service_protocol::{
    SERVICE_LAUNCHER_CONTEXT_ENV, SERVICE_RESTART_PENDING_FILE, SERVICE_STATE_FILE,
    compare_exact_service_versions, service_state_active_version, service_unit_base_dir_of,
};
use crate::legacy_server_owner::{
    legacy_owner_start_time_command, legacy_owner_started_before_record,
};
use crate::process_runner::{ProcessRunInput, ProcessRunOutput, ProcessRunner};
use crate::server_runtime_state::{
    PersistedServerRuntimeState, ServerRuntimeStateError, clear_persisted_server_runtime_state,
    is_process_alive, persist_server_runtime_state, read_persisted_server_runtime_state,
};

/// `SERVER_EXIT_CODE_STATE_DIR_OWNED` (packages/contracts).
pub const SERVER_EXIT_CODE_STATE_DIR_OWNED: i32 = 78;

/// `ServerAlreadyRunningError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAlreadyRunningError {
    pub state_dir: String,
}

impl fmt::Display for ServerAlreadyRunningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "An Ortres server already owns {}. Stop that server, or use a separate T3 home and pair with it, then retry. No server was stopped. server-owner.sqlite is the ownership lock; do not delete it while a server is running.",
            self.state_dir
        )
    }
}

impl std::error::Error for ServerAlreadyRunningError {}

/// `OlderBootServiceError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderBootServiceError {
    pub base_dir: String,
}

impl fmt::Display for OlderBootServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base_dir = &self.base_dir;
        write!(
            f,
            "An Ortres background service set up for {base_dir} may still run a release without the ownership lock. On that machine, try `t3 update` and let it restart (or run `t3 service restart` if the update is already installed). If the older launcher cannot update, run `t3 service uninstall`, then reinstall with `t3 service install` from a current CLI. You can also leave the service uninstalled. Pass `--base-dir {base_dir}` to each command, and use `npx t3@latest` if `t3` is not installed or is outdated. Then retry. No server was stopped."
        )
    }
}

impl std::error::Error for OlderBootServiceError {}

/// `ServerOwnershipError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerOwnershipError {
    pub state_dir: String,
    pub cause: String,
}

impl fmt::Display for ServerOwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Could not acquire server ownership of {}.",
            self.state_dir
        )
    }
}

impl std::error::Error for ServerOwnershipError {}

/// Why ownership was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireServerOwnershipError {
    AlreadyRunning(ServerAlreadyRunningError),
    OlderBootService(OlderBootServiceError),
    Ownership(ServerOwnershipError),
}

impl AcquireServerOwnershipError {
    /// Distinct exit codes let supervisors stop restarting an already-owned server.
    pub fn exit_code(&self) -> Option<i32> {
        match self {
            Self::AlreadyRunning(_) | Self::OlderBootService(_) => {
                Some(SERVER_EXIT_CODE_STATE_DIR_OWNED)
            }
            Self::Ownership(_) => None,
        }
    }
}

impl fmt::Display for AcquireServerOwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning(error) => error.fmt(f),
            Self::OlderBootService(error) => error.fmt(f),
            Self::Ownership(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AcquireServerOwnershipError {}

/// The host facts ownership reads.
#[derive(Debug, Clone, Default)]
pub struct OwnershipHostProcess {
    pub platform: String,
    pub environment: HashMap<String, String>,
    pub user_id: Option<u32>,
    pub home_directory: String,
    /// `ServiceLauncherHostProcess.connected`.
    pub launcher_connected: bool,
}

/// `isSqliteBusy`: the primary `SQLITE_BUSY`, not one of its extended codes.
fn is_sqlite_busy(cause: &rusqlite::Error) -> bool {
    matches!(cause, rusqlite::Error::SqliteFailure(error, _) if error.extended_code.get() == 5)
}

fn command_input(
    command: String,
    args: Vec<String>,
    env: Option<HashMap<String, String>>,
    timeout: &str,
    max_output_bytes: usize,
) -> ProcessRunInput {
    ProcessRunInput {
        command,
        args,
        cwd: None,
        spawn_cwd: None,
        timeout: Some(timeout.to_owned()),
        env,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: Some(max_output_bytes),
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

/// `legacyOwnerIsLive`. Pre-lock servers publish only runtime state; require start-time proof of
/// PID reuse before treating it as stale.
async fn legacy_owner_is_live(
    state: &PersistedServerRuntimeState,
    host: &OwnershipHostProcess,
    runner: &ProcessRunner,
) -> bool {
    if !is_process_alive(state.pid) {
        return false;
    }
    let Ok(pid) = u32::try_from(state.pid) else {
        return false;
    };
    let Ok(recorded_at) = state.started_at.parse::<jiff::Timestamp>() else {
        return true;
    };
    let (command, args, env) = legacy_owner_start_time_command(pid, &host.platform, &|key| {
        host.environment.get(key).cloned()
    });
    let env = env
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    let result = runner
        .run(command_input(command, args, Some(env), "2 seconds", 16_384))
        .await
        .ok();
    let output = result
        .as_ref()
        .filter(|result| result.code == Some(0))
        .map(|result| result.stdout.as_str());
    legacy_owner_started_before_record(output, recorded_at.as_millisecond(), &host.platform)
}

fn read_file_string(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// `olderBootServiceHome`. Pre-lock services become invisible when another server replaces their
/// runtime record. Unreadable configuration or an unavailable manager allows startup.
async fn older_boot_service_home(
    state_dir: &Path,
    host: &OwnershipHostProcess,
    runner: &ProcessRunner,
) -> Option<String> {
    if host.launcher_connected && host.environment.contains_key(SERVICE_LAUNCHER_CONTEXT_ENV) {
        return None;
    }
    let darwin = host.platform == "darwin";
    if host.platform != "linux" && (!darwin || host.user_id.is_none()) {
        return None;
    }
    let home_dir = Path::new(&host.home_directory);
    let unit_path = if darwin {
        home_dir
            .join("Library")
            .join("LaunchAgents")
            .join(BOOT_SERVICE_PLIST_FILE)
    } else {
        home_dir
            .join(".config")
            .join("systemd")
            .join("user")
            .join(BOOT_SERVICE_UNIT_FILE)
    };
    let base_dir = service_unit_base_dir_of(&read_file_string(&unit_path)?)?;
    let served = std::fs::canonicalize(Path::new(&base_dir).join("userdata")).ok()?;
    if served != std::fs::canonicalize(state_dir).ok()? {
        return None;
    }
    let runtime_dir = Path::new(&base_dir).join("runtime");
    let version =
        service_state_active_version(&read_file_string(&runtime_dir.join(SERVICE_STATE_FILE))?)?;
    let run = async |command: &str, args: &[&str]| -> Option<ProcessRunOutput> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        runner
            .run(command_input(
                command.to_owned(),
                args,
                None,
                "5 seconds",
                65_536,
            ))
            .await
            .ok()
    };
    let loaded;
    if darwin {
        let uid = host.user_id?;
        let target = format!("gui/{uid}/{BOOT_SERVICE_LAUNCHD_LABEL}");
        loaded = run("launchctl", &["print", &target]).await?.code == Some(0);
        if !loaded {
            let domain = format!("gui/{uid}");
            let disabled = run("launchctl", &["print-disabled", &domain]).await?;
            // Older macOS versions print `true` instead of `disabled`.
            if disabled.code != Some(0)
                || disabled
                    .stdout
                    .contains(&format!("\"{BOOT_SERVICE_LAUNCHD_LABEL}\" => disabled"))
                || disabled
                    .stdout
                    .contains(&format!("\"{BOOT_SERVICE_LAUNCHD_LABEL}\" => true"))
            {
                return None;
            }
        }
    } else {
        let active = run(
            "systemctl",
            &["--user", "is-active", BOOT_SERVICE_UNIT_FILE],
        )
        .await?;
        // A unit waiting out its Restart= delay is activating, with exit code 3.
        loaded = active.code == Some(0)
            || (active.code == Some(3)
                && ortres_shared::js_text::js_trim(&active.stdout) == "activating");
        if !loaded {
            let enabled = run(
                "systemctl",
                &["--user", "is-enabled", BOOT_SERVICE_UNIT_FILE],
            )
            .await?;
            if enabled.code != Some(0)
                || ortres_shared::js_text::js_trim(&enabled.stdout) != "enabled"
            {
                return None;
            }
        }
    }
    // A deferred update names the staged runtime, not the loaded service's runtime.
    if loaded
        && runtime_dir
            .join(SERVICE_RESTART_PENDING_FILE)
            .try_exists()
            .ok()?
    {
        return Some(base_dir);
    }
    // Stable 0.1.0 shipped the ownership lock. Earlier lock-aware prereleases are conservatively
    // refused because older runtimes expose no capability marker.
    (compare_exact_service_versions(&version, "0.1.0") < 0).then_some(base_dir)
}

/// `path.dirname`.
fn state_dir_of(state_path: &Path) -> PathBuf {
    match state_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// `ownershipLockPath`.
fn ownership_lock_path(state_dir: &Path) -> PathBuf {
    state_dir.join("server-owner.sqlite")
}

/// Which file a path names (`dev` and `ino`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
}

/// By path only: closing another descriptor for this inode releases SQLite's POSIX locks.
#[cfg(unix)]
fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(path)?;
    Ok(FileIdentity {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

/// Windows locks belong to their handle, so opening a second one releases nothing.
#[cfg(windows)]
fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    let file = std::fs::File::open(path)?;
    let information = winapi_util::file::information(&file)?;
    Ok(FileIdentity {
        dev: information.volume_serial_number(),
        ino: information.file_index(),
    })
}

struct OwnershipLock {
    db: Connection,
    identity: FileIdentity,
    replaced_during_acquire: bool,
}

/// `openOwnershipLock`. The lock is an exclusive transaction on `server-owner.sqlite`, which
/// never holds data and must never be unlinked: the OS releases it when the process exits, even
/// on SIGKILL, so a crashed owner never blocks the next start.
fn open_ownership_lock(
    state_dir: &Path,
    after_begin: &dyn Fn(),
) -> Result<OwnershipLock, AcquireServerOwnershipError> {
    let state_dir_text = state_dir.to_string_lossy().into_owned();
    let failed = |cause: &dyn fmt::Display| {
        AcquireServerOwnershipError::Ownership(ServerOwnershipError {
            state_dir: state_dir_text.clone(),
            cause: cause.to_string(),
        })
    };
    let sqlite_failed = |cause: rusqlite::Error| {
        if is_sqlite_busy(&cause) {
            AcquireServerOwnershipError::AlreadyRunning(ServerAlreadyRunningError {
                state_dir: state_dir_text.clone(),
            })
        } else {
            failed(&cause)
        }
    };
    let lock_path = ownership_lock_path(state_dir);
    std::fs::create_dir_all(state_dir).map_err(|cause| failed(&cause))?;
    let before = match file_identity(&lock_path) {
        Ok(identity) => identity,
        Err(cause) if cause.kind() == ErrorKind::NotFound => {
            let mut options = std::fs::OpenOptions::new();
            options.append(true).create(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o644);
            drop(options.open(&lock_path).map_err(|cause| failed(&cause))?);
            file_identity(&lock_path).map_err(|cause| failed(&cause))?
        }
        Err(cause) => return Err(failed(&cause)),
    };
    let db = Connection::open(&lock_path).map_err(sqlite_failed)?;
    // An idle service launcher probes this lock for a moment; wait out that probe.
    db.execute_batch("PRAGMA busy_timeout = 250; BEGIN EXCLUSIVE;")
        .map_err(sqlite_failed)?;
    after_begin();
    let identity = file_identity(&lock_path).map_err(|cause| failed(&cause))?;
    Ok(OwnershipLock {
        db,
        identity,
        replaced_during_acquire: before != identity,
    })
}

/// `isServerOwnershipHeld`: whether a running server holds the ownership lock. Read-only, so it
/// never creates the lock file.
pub fn is_server_ownership_held(state_path: &Path) -> bool {
    let probe = || -> rusqlite::Result<()> {
        let db = Connection::open_with_flags(
            ownership_lock_path(&state_dir_of(state_path)),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        let mut statement = db.prepare("SELECT 1 FROM sqlite_schema")?;
        statement.query([])?.next()?;
        Ok(())
    };
    probe().is_err_and(|cause| is_sqlite_busy(&cause))
}

/// `stateDirOwned`: also for a server from before the lock, which publishes only its record.
pub async fn is_state_dir_owned(
    state_path: &Path,
    host: &OwnershipHostProcess,
    runner: &ProcessRunner,
) -> bool {
    if is_server_ownership_held(state_path) {
        return true;
    }
    match read_persisted_server_runtime_state(state_path) {
        Some(state) if state.owner_id.is_none() => legacy_owner_is_live(&state, host, runner).await,
        _ => false,
    }
}

/// The ownership lock alone, released on drop.
pub struct HeldOwnershipLock {
    _db: Mutex<Connection>,
}

/// `holdServerOwnershipLock`: hold only the ownership lock, without claiming the runtime state.
pub fn hold_server_ownership_lock(
    state_path: &Path,
) -> Result<HeldOwnershipLock, AcquireServerOwnershipError> {
    let lock = open_ownership_lock(&state_dir_of(state_path), &|| {})?;
    Ok(HeldOwnershipLock {
        _db: Mutex::new(lock.db),
    })
}

/// What the lock monitor logs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnershipLockLog {
    Warning(String),
    Error(String),
}

/// The monitor's clock and log.
struct OwnershipMonitor {
    tick: Box<dyn FnMut() -> BoxFuture<'static, ()> + Send>,
    log: Box<dyn FnMut(OwnershipLockLog) + Send>,
}

impl Default for OwnershipMonitor {
    fn default() -> Self {
        Self {
            tick: Box::new(|| tokio::time::sleep(Duration::from_secs(5)).boxed()),
            log: Box::new(|entry| match entry {
                OwnershipLockLog::Warning(message) => tracing::warn!("{message}"),
                OwnershipLockLog::Error(message) => tracing::error!("{message}"),
            }),
        }
    }
}

/// The `error.code` Node's `stat` would report.
fn stat_error_code(cause: &io::Error) -> &'static str {
    match cause.kind() {
        ErrorKind::PermissionDenied if cfg!(unix) && cause.raw_os_error() == Some(13) => "EACCES",
        ErrorKind::PermissionDenied => "EPERM",
        ErrorKind::NotADirectory => "ENOTDIR",
        _ => "unknown",
    }
}

async fn watch_ownership_lock(
    lock_path: PathBuf,
    identity: FileIdentity,
    replaced_during_acquire: bool,
    mut monitor: OwnershipMonitor,
) {
    let mut lost = replaced_during_acquire;
    let mut stat_warning_logged = false;
    while !lost {
        (monitor.tick)().await;
        lost = match file_identity(&lock_path) {
            Ok(current) => current != identity,
            Err(cause) if cause.kind() == ErrorKind::NotFound => true,
            Err(cause) => {
                if !stat_warning_logged {
                    (monitor.log)(OwnershipLockLog::Warning(format!(
                        "Cannot check server ownership lock at {} ({}).",
                        lock_path.display(),
                        stat_error_code(&cause)
                    )));
                    stat_warning_logged = true;
                }
                continue;
            }
        };
        stat_warning_logged = false;
    }
    (monitor.log)(OwnershipLockLog::Error(format!(
        "Server ownership lock at {} was deleted or replaced. Another server may now share this T3 home. Stop any other server using this home, then restart this server. Do not delete server-owner.sqlite while a server is running.",
        lock_path.display()
    )));
}

/// The held state directory. Dropping it removes this owner's runtime record and releases the
/// lock.
pub struct ServerOwnership {
    state_path: PathBuf,
    owner_id: String,
    monitor: JoinSet<()>,
    _db: Mutex<Connection>,
}

impl fmt::Debug for ServerOwnership {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerOwnership")
            .field("state_path", &self.state_path)
            .finish_non_exhaustive()
    }
}

impl ServerOwnership {
    pub fn publish(
        &self,
        state: &PersistedServerRuntimeState,
    ) -> Result<(), ServerRuntimeStateError> {
        persist_server_runtime_state(
            &self.state_path,
            &PersistedServerRuntimeState {
                owner_id: Some(self.owner_id.clone()),
                ..state.clone()
            },
        )
    }
}

impl Drop for ServerOwnership {
    fn drop(&mut self) {
        self.monitor.abort_all();
        // The lock is still held here: `_db` closes after this.
        let published = read_persisted_server_runtime_state(&self.state_path);
        if published.is_some_and(|state| state.owner_id.as_deref() == Some(&self.owner_id)) {
            clear_persisted_server_runtime_state(&self.state_path);
        }
    }
}

/// `acquireServerOwnership`: hold an exclusive lock on the state directory until dropped.
pub async fn acquire_server_ownership(
    state_path: &Path,
    host: &OwnershipHostProcess,
    runner: &ProcessRunner,
) -> Result<ServerOwnership, AcquireServerOwnershipError> {
    acquire_with(
        state_path,
        host,
        runner,
        OwnershipMonitor::default(),
        &|| {},
    )
    .await
}

async fn acquire_with(
    state_path: &Path,
    host: &OwnershipHostProcess,
    runner: &ProcessRunner,
    monitor: OwnershipMonitor,
    after_begin: &(dyn Fn() + Sync),
) -> Result<ServerOwnership, AcquireServerOwnershipError> {
    let state_dir = state_dir_of(state_path);
    let state_dir_text = state_dir.to_string_lossy().into_owned();
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).map_err(|cause| {
        AcquireServerOwnershipError::Ownership(ServerOwnershipError {
            state_dir: state_dir_text.clone(),
            cause: cause.to_string(),
        })
    })?;
    let owner_id = uuid::Builder::from_random_bytes(random)
        .into_uuid()
        .to_string();
    let lock = open_ownership_lock(&state_dir, after_begin)?;
    let mut ownership = ServerOwnership {
        state_path: state_path.to_path_buf(),
        owner_id,
        monitor: JoinSet::new(),
        _db: Mutex::new(lock.db),
    };

    if let Some(previous) = read_persisted_server_runtime_state(state_path)
        && previous.owner_id.is_none()
        && legacy_owner_is_live(&previous, host, runner).await
    {
        return Err(AcquireServerOwnershipError::AlreadyRunning(
            ServerAlreadyRunningError {
                state_dir: state_dir_text,
            },
        ));
    }
    if let Some(base_dir) = older_boot_service_home(&state_dir, host, runner).await {
        return Err(AcquireServerOwnershipError::OlderBootService(
            OlderBootServiceError { base_dir },
        ));
    }

    ownership.monitor.spawn(watch_ownership_lock(
        ownership_lock_path(&state_dir),
        lock.identity,
        lock.replaced_during_acquire,
        monitor,
    ));
    Ok(ownership)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use std::sync::PoisonError;

    use futures::stream::{self, BoxStream, StreamExt as _};
    use pretty_assertions::assert_eq;
    use serde_json::Value;
    use tokio::sync::mpsc;

    use super::*;
    use crate::cloud::boot_service::{
        BootServicePlan, render_boot_service_plist, render_boot_service_unit,
    };
    use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner, make};
    use crate::server_runtime_state::{
        MakePersistedServerRuntimeStateInput, RuntimeStateConfig,
        make_persisted_server_runtime_state,
    };

    /// Exit code and stdout by `"<command> <first argument not starting with -->"`.
    type Outputs = Vec<(&'static str, i32, &'static str)>;

    struct FakeHandle {
        code: i32,
        stdout: &'static str,
    }

    impl ChildProcessHandle for FakeHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter([Ok(self.stdout.as_bytes().to_vec())]).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty().boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            async { Ok(()) }.boxed()
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let code = self.code;
            async move { Ok(code) }.boxed()
        }
    }

    struct FakeSpawner {
        outputs: Outputs,
        probes: Arc<Mutex<Vec<String>>>,
    }

    impl ChildProcessSpawner for FakeSpawner {
        fn spawn(
            &self,
            command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let probe = format!(
                "{command} {}",
                args.iter()
                    .find(|arg| !arg.starts_with("--"))
                    .map_or("", String::as_str)
            );
            let output = self
                .outputs
                .iter()
                .find(|(key, _, _)| *key == probe)
                .map(|&(_, code, stdout)| FakeHandle { code, stdout });
            self.probes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(probe);
            async move {
                match output {
                    Some(handle) => Ok(Arc::new(handle) as Arc<dyn ChildProcessHandle>),
                    None => Err(Value::from("not found")),
                }
            }
            .boxed()
        }
    }

    fn runner(outputs: Outputs) -> (ProcessRunner, Arc<Mutex<Vec<String>>>) {
        let probes = Arc::new(Mutex::new(Vec::new()));
        let spawner = FakeSpawner {
            outputs,
            probes: Arc::clone(&probes),
        };
        (
            make(Arc::new(spawner), "linux", HashMap::new(), None),
            probes,
        )
    }

    /// A host whose home has no boot service unit.
    fn host(home: &Path) -> OwnershipHostProcess {
        OwnershipHostProcess {
            platform: "linux".to_owned(),
            environment: HashMap::new(),
            user_id: Some(501),
            home_directory: home.to_string_lossy().into_owned(),
            launcher_connected: false,
        }
    }

    async fn acquire(state_path: &Path) -> Result<ServerOwnership, AcquireServerOwnershipError> {
        let home = tempfile::tempdir().unwrap();
        acquire_server_ownership(state_path, &host(home.path()), &runner(Vec::new()).0).await
    }

    fn make_state() -> PersistedServerRuntimeState {
        make_persisted_server_runtime_state(MakePersistedServerRuntimeStateInput {
            config: &RuntimeStateConfig::default(),
            port: 3773,
            server_version: "1.1.0".to_owned(),
            service_managed: false,
            managed_policy: None,
        })
    }

    fn assert_already_running(error: &AcquireServerOwnershipError) {
        assert!(
            matches!(error, AcquireServerOwnershipError::AlreadyRunning(_)),
            "{error:?}"
        );
    }

    // serverRuntimeState.test.ts:143 "lets only one of two racing starts own a state directory"
    #[tokio::test]
    async fn lets_only_one_of_two_racing_starts_own_a_state_directory() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        let (first, second) = tokio::join!(acquire(&path), acquire(&path));
        assert_eq!(
            [&first, &second]
                .iter()
                .filter(|result| result.is_ok())
                .count(),
            1
        );
        let refused = first.err().or(second.err()).unwrap();
        assert_already_running(&refused);
        assert_eq!(refused.exit_code(), Some(78));
    }

    // serverRuntimeState.test.ts:161 "refuses a second owner without touching its record, then
    // allows a restart"
    #[tokio::test]
    async fn refuses_a_second_owner_without_touching_its_record_then_allows_a_restart() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        let owner = acquire(&path).await.unwrap();
        owner.publish(&make_state()).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let refused = acquire(&path).await.unwrap_err();
        assert_already_running(&refused);
        assert!(
            refused
                .to_string()
                .contains("do not delete it while a server is running")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        drop(owner);
        assert!(!path.exists());
        acquire(&path).await.unwrap();
    }

    /// A monitor that waits for the test between checks and records what it logs.
    struct Monitor {
        idle: mpsc::UnboundedReceiver<()>,
        go: mpsc::UnboundedSender<()>,
        logs: Arc<Mutex<Vec<OwnershipLockLog>>>,
        done: mpsc::UnboundedReceiver<()>,
    }

    struct Done(mpsc::UnboundedSender<()>);

    impl Drop for Done {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    impl Monitor {
        fn new() -> (OwnershipMonitor, Self) {
            let (idle_tx, idle) = mpsc::unbounded_channel();
            let (go, go_rx) = mpsc::unbounded_channel();
            let (done_tx, done) = mpsc::unbounded_channel();
            let go_rx = Arc::new(tokio::sync::Mutex::new(go_rx));
            let logs = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&logs);
            let finished = Done(done_tx);
            let monitor = OwnershipMonitor {
                tick: Box::new(move || {
                    let _ = idle_tx.send(());
                    let go_rx = Arc::clone(&go_rx);
                    async move {
                        go_rx.lock().await.recv().await;
                    }
                    .boxed()
                }),
                log: Box::new(move |entry| {
                    let _keep = &finished;
                    sink.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(entry);
                }),
            };
            (
                monitor,
                Self {
                    idle,
                    go,
                    logs,
                    done,
                },
            )
        }

        fn logs(&self) -> Vec<OwnershipLockLog> {
            self.logs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }

        /// Lets one check run and waits for the monitor to wait again, or to end.
        async fn check(&mut self) {
            self.go.send(()).unwrap();
            tokio::select! {
                Some(()) = self.idle.recv() => {}
                _ = self.done.recv() => {}
            }
        }
    }

    // serverRuntimeState.test.ts:199 "monitors ownership after %s"
    #[tokio::test]
    async fn monitors_ownership_after_each_operation() {
        // The TS suite skips these on Windows, where an open lock file cannot be replaced.
        if cfg!(windows) {
            return;
        }
        for operation in [
            "unchanged",
            "unlink",
            "replace",
            "during acquisition",
            "first acquisition",
            "stat error",
        ] {
            let root = tempfile::tempdir().unwrap();
            let home = tempfile::tempdir().unwrap();
            let path = root.path().join("server-runtime.json");
            let lock_path = root.path().join("server-owner.sqlite");
            let replacement = root.path().join("replacement.sqlite");
            let during = operation == "during acquisition" || operation == "first acquisition";
            if during {
                if operation == "during acquisition" {
                    std::fs::write(&lock_path, "").unwrap();
                }
                std::fs::write(&replacement, "").unwrap();
            }
            let (monitor, mut control) = Monitor::new();
            let after_begin = || {
                if during {
                    std::fs::rename(&replacement, &lock_path).unwrap();
                }
            };
            let owner = acquire_with(
                &path,
                &host(home.path()),
                &runner(Vec::new()).0,
                monitor,
                &after_begin,
            )
            .await
            .unwrap();
            if !during {
                control.idle.recv().await.unwrap();
            }
            if operation == "unlink" {
                std::fs::remove_file(&lock_path).unwrap();
            } else if operation == "replace" {
                std::fs::write(&replacement, "").unwrap();
                std::fs::rename(&replacement, &lock_path).unwrap();
            }
            let mut warnings = 0;
            if operation == "stat error" {
                set_mode(root.path(), 0);
                // Root bypasses directory permissions, so chmod cannot force EACCES.
                if std::fs::metadata(&lock_path).is_ok() {
                    set_mode(root.path(), 0o700);
                    continue;
                }
                control.check().await;
                control.check().await;
                control.check().await;
                set_mode(root.path(), 0o700);
                assert_eq!(
                    control.logs(),
                    [OwnershipLockLog::Warning(format!(
                        "Cannot check server ownership lock at {} (EACCES).",
                        lock_path.display()
                    ))]
                );
                control.check().await;
                std::fs::remove_file(&lock_path).unwrap();
                warnings = 1;
            }
            if during {
                control.done.recv().await;
            } else {
                control.check().await;
            }
            let expected = OwnershipLockLog::Error(format!(
                "Server ownership lock at {} was deleted or replaced. Another server may now share this T3 home. Stop any other server using this home, then restart this server. Do not delete server-owner.sqlite while a server is running.",
                lock_path.display()
            ));
            let logs = control.logs();
            assert_eq!(logs.len(), warnings + usize::from(operation != "unchanged"));
            if operation != "unchanged" {
                assert_eq!(logs.last(), Some(&expected), "{operation}");
                let _ = std::fs::remove_file(root.path().join("server-owner.sqlite-journal"));
                acquire(&path).await.unwrap();
            }
            drop(owner);
        }
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(not(unix))]
    fn set_mode(_path: &Path, _mode: u32) {}

    // serverRuntimeState.test.ts:283 "refuses beside a live pre-lock server and ignores a stale
    // record"
    #[tokio::test]
    async fn refuses_beside_a_live_pre_lock_server_and_ignores_a_stale_record() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        let state = make_state();
        persist_server_runtime_state(
            &path,
            &PersistedServerRuntimeState {
                // Any record time after this process started proves the PID was not reused.
                started_at: "2100-01-01T00:00:00.000Z".to_owned(),
                ..state.clone()
            },
        )
        .unwrap();
        assert_already_running(&acquire(&path).await.unwrap_err());
        persist_server_runtime_state(&path, &PersistedServerRuntimeState { pid: 0, ..state })
            .unwrap();
        acquire(&path).await.unwrap();
    }

    // serverRuntimeState.test.ts:307 "never removes a runtime record another server published"
    #[tokio::test]
    async fn never_removes_a_runtime_record_another_server_published() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        let owner = acquire(&path).await.unwrap();
        owner.publish(&make_state()).unwrap();
        persist_server_runtime_state(
            &path,
            &PersistedServerRuntimeState {
                owner_id: Some("other-owner".to_owned()),
                ..make_state()
            },
        )
        .unwrap();
        drop(owner);
        let remaining = read_persisted_server_runtime_state(&path).unwrap();
        assert_eq!(remaining.owner_id.as_deref(), Some("other-owner"));
    }

    #[tokio::test]
    async fn a_reused_process_id_does_not_block_the_start() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        persist_server_runtime_state(
            &path,
            &PersistedServerRuntimeState {
                started_at: "2020-01-01T00:00:00.000Z".to_owned(),
                ..make_state()
            },
        )
        .unwrap();
        // The process now holding the id started after the record was written.
        let (runner_after, probes) = runner(vec![("ps -p", 0, "Fri Jan  1 00:00:00 2021\n")]);
        acquire_server_ownership(&path, &host(home.path()), &runner_after)
            .await
            .unwrap();
        assert_eq!(
            probes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_slice(),
            ["ps -p"]
        );
        // A probe that fails proves nothing.
        let (failed, _) = runner(vec![("ps -p", 1, "Fri Jan  1 00:00:00 2021\n")]);
        assert_already_running(
            &acquire_server_ownership(&path, &host(home.path()), &failed)
                .await
                .unwrap_err(),
        );
    }

    #[tokio::test]
    async fn an_unreadable_record_time_stays_live_and_a_half_written_record_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        persist_server_runtime_state(
            &path,
            &PersistedServerRuntimeState {
                started_at: "yesterday".to_owned(),
                ..make_state()
            },
        )
        .unwrap();
        assert_already_running(&acquire(&path).await.unwrap_err());
        std::fs::write(&path, r#"{"version":1,"pid":"#).unwrap();
        acquire(&path).await.unwrap();
        assert!(path.exists(), "a record this owner did not publish stays");
    }

    #[tokio::test]
    async fn reports_a_held_lock_without_creating_it() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        assert!(!is_server_ownership_held(&path));
        assert!(!root.path().join("server-owner.sqlite").exists());
        let held = hold_server_ownership_lock(&path).unwrap();
        assert!(is_server_ownership_held(&path));
        assert_already_running(&acquire(&path).await.unwrap_err());
        assert!(!path.exists());
        drop(held);
        assert!(!is_server_ownership_held(&path));
        assert!(root.path().join("server-owner.sqlite").exists());
    }

    #[tokio::test]
    async fn a_lock_file_that_is_not_a_database_is_an_ownership_error() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        std::fs::write(root.path().join("server-owner.sqlite"), [b'x'; 4096]).unwrap();
        let error = acquire(&path).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "Could not acquire server ownership of {}.",
                root.path().display()
            )
        );
        assert_eq!(error.exit_code(), None);
    }

    struct BootFixture {
        platform: &'static str,
        outputs: Outputs,
        unit_serves_other_home: bool,
        restart_pending: bool,
        active_version: &'static str,
        npm_runtime: bool,
        missing_service_state: bool,
        launcher_context: bool,
        connected: bool,
    }

    fn fixture(platform: &'static str, outputs: Outputs) -> BootFixture {
        BootFixture {
            platform,
            outputs,
            unit_serves_other_home: false,
            restart_pending: false,
            active_version: "0.0.42",
            npm_runtime: false,
            missing_service_state: false,
            launcher_context: false,
            connected: false,
        }
    }

    async fn start_beside_boot_service(
        input: BootFixture,
    ) -> (Option<AcquireServerOwnershipError>, String) {
        let root = tempfile::tempdir().unwrap();
        let t3_home = root.path().join(".t3");
        let service_home = if input.unit_serves_other_home {
            root.path().join("other")
        } else {
            t3_home.clone()
        };
        for home in [&t3_home, &service_home] {
            std::fs::create_dir_all(home.join("userdata")).unwrap();
        }
        let runtime = service_home.join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        if !input.missing_service_state {
            std::fs::write(
                runtime.join("service-state.json"),
                serde_json::json!({
                    "protocol": if input.npm_runtime { 2 } else { 3 },
                    "activeVersion": input.active_version,
                })
                .to_string(),
            )
            .unwrap();
        }
        let mut program = Vec::new();
        if input.npm_runtime {
            let entry = runtime
                .join("versions")
                .join(input.active_version)
                .join("node_modules/t3/dist/bin.mjs");
            std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
            std::fs::write(&entry, "").unwrap();
            program = vec![
                "/usr/bin/node".to_owned(),
                runtime
                    .join("service-launcher.mjs")
                    .to_string_lossy()
                    .into_owned(),
            ];
        }
        if input.restart_pending {
            std::fs::write(
                runtime.join(".restart-pending"),
                format!("{}\n", input.active_version),
            )
            .unwrap();
        }
        let plan = BootServicePlan {
            program,
            base_dir: service_home.to_string_lossy().into_owned(),
            ..BootServicePlan::default()
        };
        let home_dir = root.path().to_string_lossy().into_owned();
        let (unit_path, unit) = if input.platform == "darwin" {
            (
                root.path()
                    .join("Library/LaunchAgents/com.ortres.service.plist"),
                render_boot_service_plist(&plan, &home_dir, ""),
            )
        } else {
            (
                root.path().join(".config/systemd/user/ortres.service"),
                render_boot_service_unit(&plan).unwrap(),
            )
        };
        std::fs::create_dir_all(unit_path.parent().unwrap()).unwrap();
        std::fs::write(&unit_path, unit).unwrap();

        let mut host = OwnershipHostProcess {
            platform: input.platform.to_owned(),
            launcher_connected: input.connected,
            ..host(root.path())
        };
        if input.launcher_context {
            host.environment
                .insert(SERVICE_LAUNCHER_CONTEXT_ENV.to_owned(), "{}".to_owned());
        }
        let (runner, probes) = runner(input.outputs);
        let result = acquire_server_ownership(
            &t3_home.join("userdata").join("server-runtime.json"),
            &host,
            &runner,
        )
        .await
        .err();
        for probe in probes.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            assert!(
                [
                    "launchctl print",
                    "launchctl print-disabled",
                    "systemctl is-active",
                    "systemctl is-enabled",
                ]
                .contains(&probe.as_str()),
                "{probe}"
            );
        }
        (result, t3_home.to_string_lossy().into_owned())
    }

    fn assert_older_service(error: Option<&AcquireServerOwnershipError>) {
        assert!(
            matches!(
                error,
                Some(AcquireServerOwnershipError::OlderBootService(_))
            ),
            "{error:?}"
        );
    }

    // serverRuntimeState.test.ts:329 "refuses an old active or scheduled service even without its
    // runtime record"
    #[tokio::test]
    async fn refuses_an_old_active_or_scheduled_service_without_its_runtime_record() {
        let launcher = BootFixture {
            launcher_context: true,
            ..fixture("darwin", vec![("launchctl print", 0, "")])
        };
        for input in [
            fixture("darwin", vec![("launchctl print", 0, "")]),
            fixture(
                "darwin",
                vec![
                    ("launchctl print", 113, ""),
                    (
                        "launchctl print-disabled",
                        0,
                        "\"com.ortres.service\" => false",
                    ),
                ],
            ),
            // Restart= keeps an otherwise disabled service alive during its restart delay.
            fixture(
                "linux",
                vec![
                    ("systemctl is-active", 3, "activating\n"),
                    ("systemctl is-enabled", 1, "disabled\n"),
                ],
            ),
            fixture(
                "linux",
                vec![
                    ("systemctl is-active", 3, "inactive\n"),
                    ("systemctl is-enabled", 0, "enabled\n"),
                ],
            ),
            launcher,
        ] {
            let (result, t3_home) = start_beside_boot_service(input).await;
            assert_older_service(result.as_ref());
            let error = result.unwrap();
            assert_eq!(error.exit_code(), Some(78));
            let message = error.to_string();
            for part in [
                t3_home.as_str(),
                "t3 update",
                "t3 service restart",
                "No server was stopped",
            ] {
                assert!(message.contains(part), "{message}");
            }
        }
    }

    // serverRuntimeState.test.ts:383 "refuses an active npm-installed service with no standalone
    // executable or runtime record"
    #[tokio::test]
    async fn refuses_an_active_npm_installed_service() {
        let (result, _) = start_beside_boot_service(BootFixture {
            active_version: "0.0.40",
            npm_runtime: true,
            ..fixture("linux", vec![("systemctl is-active", 0, "active\n")])
        })
        .await;
        assert_older_service(result.as_ref());
        assert_eq!(result.unwrap().exit_code(), Some(78));
    }

    // serverRuntimeState.test.ts:401 "refuses while the loaded service has not restarted into its
    // lock-aware update"
    #[tokio::test]
    async fn refuses_while_the_loaded_service_has_not_restarted_into_its_update() {
        let (result, _) = start_beside_boot_service(BootFixture {
            restart_pending: true,
            active_version: "0.1.0",
            ..fixture("darwin", vec![("launchctl print", 0, "")])
        })
        .await;
        assert_older_service(result.as_ref());
    }

    // serverRuntimeState.test.ts:415 "allows lock-aware stable services that are loaded or stopped
    // and enabled"
    #[tokio::test]
    async fn allows_lock_aware_stable_services() {
        for input in [
            fixture("darwin", vec![("launchctl print", 0, "")]),
            fixture(
                "linux",
                vec![
                    ("systemctl is-active", 3, "inactive\n"),
                    ("systemctl is-enabled", 0, "enabled\n"),
                ],
            ),
        ] {
            let (result, _) = start_beside_boot_service(BootFixture {
                active_version: "0.1.0",
                ..input
            })
            .await;
            assert_eq!(result, None);
        }
    }

    // serverRuntimeState.test.ts:436 "allows services that cannot compete for this home"
    #[tokio::test]
    async fn allows_services_that_cannot_compete_for_this_home() {
        let loaded = || vec![("launchctl print", 0, "")];
        for input in [
            BootFixture {
                unit_serves_other_home: true,
                ..fixture("darwin", loaded())
            },
            BootFixture {
                launcher_context: true,
                connected: true,
                ..fixture("darwin", loaded())
            },
            fixture(
                "darwin",
                vec![
                    ("launchctl print", 113, ""),
                    (
                        "launchctl print-disabled",
                        0,
                        "\"com.ortres.service\" => disabled",
                    ),
                ],
            ),
            fixture(
                "linux",
                vec![
                    ("systemctl is-active", 3, "inactive\n"),
                    ("systemctl is-enabled", 1, "disabled\n"),
                ],
            ),
        ] {
            let (result, _) = start_beside_boot_service(input).await;
            assert_eq!(result, None);
        }
    }

    // serverRuntimeState.test.ts:468 "allows startup when the service configuration or manager is
    // unavailable"
    #[tokio::test]
    async fn allows_startup_when_the_service_configuration_or_manager_is_unavailable() {
        for input in [
            fixture("darwin", Vec::new()),
            fixture(
                "darwin",
                vec![
                    ("launchctl print", 113, ""),
                    ("launchctl print-disabled", 1, ""),
                ],
            ),
            BootFixture {
                missing_service_state: true,
                ..fixture("darwin", vec![("launchctl print", 0, "")])
            },
        ] {
            let (result, _) = start_beside_boot_service(input).await;
            assert_eq!(result, None);
        }
    }
}
