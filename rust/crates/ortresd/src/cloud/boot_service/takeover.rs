//! What `t3 service` of Node has no words for: starting and stopping the service of this home, and
//! putting this program in the place of the one that the service runs, with the way back.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::host_process;
use ortres_shared::startup_progress::STARTUP_PROGRESS_FILE;

use super::boot_service_unit_path::{
    BootService, BootServiceContext, BootServiceDowngradeRefusedError, BootServiceError,
    BootServiceOtherBaseDirError, BootServiceProblem, BootServiceUpdatePendingError, write_durably,
};
use super::plan_for_unit::{BootServiceInstallOptions, succeeded};
use super::{
    BOOT_SERVICE_LAUNCHD_LABEL, BOOT_SERVICE_UNIT_FILE, BootServiceManager, BootServiceManagerKind,
    BootServiceStep, boot_service_base_dir_of,
};
use crate::cloud::pinned_runtime::{
    PinnedRuntimeHttpClient, PinnedRuntimeHttpError, PinnedRuntimePaths, PinnedRuntimeRunner,
};
use crate::cloud::published_archive::PINNED_RUNTIME_STAGING_PREFIX;
use crate::cloud::service_preflight::run_staged_service_preflight;
use crate::cloud::service_protocol::{
    PendingServiceUpdate, SERVICE_LAUNCHER_PROTOCOL, compare_exact_service_versions,
    decode_service_unit, service_state_active_version, service_state_has_pending_update,
};
use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};
use crate::provider::antigravity_installation::free_space::read_disk;
use crate::resource_monitor::resource_monitor_binary::{
    binary_name, resource_monitor_platform_key,
};
use crate::server_ownership::{
    AcquireServerOwnershipError, HeldOwnershipLock, hold_server_ownership_lock,
    is_server_ownership_held,
};
use crate::server_runtime_state::read_live_server_runtime_state;
use crate::service_launcher::restore_marker_path::{
    discard_database_backup, restore_database_backup, service_launcher_is_running,
};
use crate::service_launcher::service_log_path::{
    BackupSpaceProbe, backup_database_once, database_backup_blocker, database_backup_dir,
};

const RETRY: Duration = Duration::from_millis(500);
/// For the lock of a server that was stopped.
const FREE_ATTEMPTS: usize = 60;
/// For a server that may have to upgrade its database first.
const ANSWER_ATTEMPTS: usize = 240;
const BACKUP_PREFIX: &str = "takeover-";

/// Everything here that touches the system. The tests make it up.
pub trait System: Send + Sync {
    fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>>;
    fn sleep(&self, time: Duration) -> BoxFuture<'static, ()>;
    /// Whether an Ortres server answers there.
    fn answers(&self, origin: &str) -> BoxFuture<'static, bool>;
    /// Removes a folder that this program runs from, once it has ended. Only Windows needs it.
    fn remove_later(&self, folder: &Path) -> Result<(), String>;
}

fn runner_of(system: &Arc<dyn System>) -> PinnedRuntimeRunner {
    let system = Arc::clone(system);
    PinnedRuntimeRunner::new(move |input| system.run(input))
}

pub fn context_of(system: &Arc<dyn System>) -> BootServiceContext {
    let clock = Arc::clone(system);
    BootServiceContext {
        executable_path: host_process::executable_path(),
        platform: host_process::platform().to_owned(),
        architecture: host_process::architecture().to_owned(),
        user_id: host_process::user_id(),
        environment: host_process::environment(),
        http_client: PinnedRuntimeHttpClient::new(|_, _| {
            let message = "This program installs itself and downloads nothing.".to_owned();
            Box::pin(std::future::ready(Err(PinnedRuntimeHttpError::Transport {
                message,
            })))
        }),
        runner: runner_of(system),
        sleep: Arc::new(move |time| clock.sleep(time)),
    }
}

/// With the cause, which the error itself leaves out.
pub fn told(error: BootServiceError) -> String {
    let cause = match &error {
        BootServiceError::Install(error) => Some(&error.cause),
        BootServiceError::Command(error) => error.cause.as_ref(),
        _ => None,
    };
    match cause {
        Some(cause) => format!("{error} {cause}"),
        None => error.to_string(),
    }
}

/// Names the server that has this home.
pub fn owner_text(state_dir: &Path) -> String {
    let home = state_dir.parent().unwrap_or(state_dir).display();
    match read_live_server_runtime_state(&runtime_state(state_dir)) {
        Some(state) => format!(
            "The Ortres server at {} (pid {}) uses {home}.",
            state.origin, state.pid
        ),
        None => format!("An Ortres server uses {home}."),
    }
}

fn runtime_state(state_dir: &Path) -> PathBuf {
    state_dir.join("server-runtime.json")
}

fn progress_stamp(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

async fn read_if_present(path: &str) -> Result<Option<Vec<u8>>, String> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Could not read {path}: {error}")),
    }
}

async fn put_file(path: &str, contents: Option<&[u8]>) -> Result<(), String> {
    if let Some(contents) = contents {
        return write_durably(path, contents).await.map_err(told);
    }
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(format!("Could not remove {path}: {error}"))
        }
        _ => Ok(()),
    }
}

/// The service as it was.
struct Old {
    unit: Option<Vec<u8>>,
    state: Option<Vec<u8>>,
    restart_pending: Option<Vec<u8>>,
    /// Running or enabled, so it has to run again.
    runs: bool,
}

/// What takes the place of the service that is there.
#[derive(Clone, Copy)]
pub struct Newcomer<'a> {
    pub program: &'a Path,
    pub state_dir: &'a Path,
    pub allow_downgrade: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TakenOver {
    pub was_installed: bool,
    /// Where the database is as it was before.
    pub backup: Option<String>,
    pub log_path: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NotTaken {
    pub reason: String,
    /// Whether the old service was stopped, and so started again, before this was known.
    pub was_stopped: bool,
}

impl From<String> for NotTaken {
    fn from(reason: String) -> Self {
        Self {
            reason,
            was_stopped: false,
        }
    }
}

fn after_the_stop(reason: String) -> NotTaken {
    NotTaken {
        reason,
        was_stopped: true,
    }
}

/// An install from inside the service would end itself.
pub const RUNS_INSIDE: &str = "This session runs inside the service that would be replaced. Run this in a terminal outside Ortres.";

impl BootService {
    pub fn runs_this(&self) -> bool {
        self.0.running_inside_service
    }

    async fn manager_of_this_home(&self) -> Result<Option<BootServiceManager>, String> {
        let manager = self.0.require_manager().map_err(told)?;
        let Some(unit) = read_if_present(&manager.unit_path).await? else {
            return Ok(None);
        };
        let unit = decode_service_unit(&unit);
        let is_own = match boot_service_base_dir_of(&unit) {
            Some(base_dir) => self.0.is_this_home(&base_dir).await,
            None => false,
        };
        Ok(is_own.then_some(manager))
    }

    /// Whether the service manager runs it, and whether it would start it again by itself.
    async fn runs(&self, manager: &BootServiceManager) -> Result<(bool, bool), String> {
        let service = &self.0;
        Ok(match manager.kind {
            BootServiceManagerKind::Systemd => {
                let ask = async |what: &str| {
                    let args = ["--user", what, BOOT_SERVICE_UNIT_FILE];
                    succeeded(service.probe("systemctl", &args).await.as_ref())
                };
                (ask("is-active").await, ask("is-enabled").await)
            }
            BootServiceManagerKind::Launchd => {
                let user = service.context.user_id.unwrap_or_default();
                let target = format!("gui/{user}/{BOOT_SERVICE_LAUNCHD_LABEL}");
                let found = service.probe("launchctl", &["print", &target]).await;
                let is_loaded = succeeded(found.as_ref());
                (is_loaded, is_loaded)
            }
            BootServiceManagerKind::Schtasks => {
                let unit = service.read_unit().await.ok();
                let problems = service.read_schtasks_problems(unit.as_deref()).await;
                let problems = problems.map_err(told)?;
                (
                    !problems.contains(&BootServiceProblem::ServiceStopped),
                    !problems.contains(&BootServiceProblem::ServiceDisabled),
                )
            }
        })
    }

    /// `false` when this home has no service.
    pub async fn stop(&self) -> Result<bool, String> {
        let Some(manager) = self.manager_of_this_home().await? else {
            return Ok(false);
        };
        let stopped = self.0.run_steps(&manager.stop).await;
        stopped.map_err(|error| told(error.into()))?;
        Ok(true)
    }

    /// `None` when this home has no service, `false` when it runs already.
    pub async fn start(&self) -> Result<Option<bool>, String> {
        let Some(manager) = self.manager_of_this_home().await? else {
            return Ok(None);
        };
        if self.runs(&manager).await?.0 {
            return Ok(Some(false));
        }
        let mut steps = match manager.kind {
            // A `launchctl disable` would refuse the start alone.
            BootServiceManagerKind::Launchd => manager.activate,
            _ => manager.restart,
        };
        if let Some(last) = steps.last_mut() {
            "starting the service".clone_into(&mut last.step);
        }
        let started = self.0.run_steps(&steps).await;
        started.map_err(|error| told(error.into()))?;
        Ok(Some(true))
    }

    async fn old(&self, manager: &BootServiceManager) -> Result<Old, String> {
        let unit = read_if_present(&manager.unit_path).await?;
        let runs = if unit.is_some() {
            let (is_running, is_enabled) = self.runs(manager).await?;
            is_running || is_enabled
        } else {
            false
        };
        Ok(Old {
            unit,
            state: read_if_present(&self.0.state_path).await?,
            restart_pending: read_if_present(&self.0.restart_pending_path).await?,
            runs,
        })
    }

    /// Waits until no server has this home, and keeps every server out while the lock lives.
    async fn own_home(
        &self,
        system: &Arc<dyn System>,
        unit: Option<&[u8]>,
        state_dir: &Path,
        attempts: usize,
    ) -> Result<HeldOwnershipLock, String> {
        let unit = unit.map(decode_service_unit);
        let launcher_lock = self.0.windows_task.launcher_lock_path(unit.as_deref());
        for attempt in 0..attempts {
            if attempt > 0 {
                system.sleep(RETRY).await;
            }
            if service_launcher_is_running(&launcher_lock)? {
                continue;
            }
            match hold_server_ownership_lock(&runtime_state(state_dir)) {
                Ok(lock) => return Ok(lock),
                Err(AcquireServerOwnershipError::AlreadyRunning(_)) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Err(format!("{} Stop it, then retry.", owner_text(state_dir)))
    }

    /// Stops the service of this home if it has one, and keeps every server out while the lock
    /// lives. When that fails, the service runs again as before.
    pub async fn stop_and_own(
        &self,
        system: &Arc<dyn System>,
        state_dir: &Path,
    ) -> Result<HeldOwnershipLock, String> {
        let manager = match self.0.target().manager {
            Some(_) => self.manager_of_this_home().await?,
            None => None,
        };
        let Some(manager) = manager else {
            return self.own_home(system, None, state_dir, 1).await;
        };
        let old = self.old(&manager).await?;
        self.stop_old(&manager, &old, system, state_dir).await
    }

    async fn stop_old(
        &self,
        manager: &BootServiceManager,
        old: &Old,
        system: &Arc<dyn System>,
        state_dir: &Path,
    ) -> Result<HeldOwnershipLock, String> {
        let mut steps = manager.stop.clone();
        if !old.runs {
            // What does not run can refuse to stop. The lock says whether it is gone.
            steps.iter_mut().for_each(|step| step.optional = true);
        }
        let owned = match self.0.run_steps(&steps).await {
            Ok(()) => {
                let unit = old.unit.as_deref();
                self.own_home(system, unit, state_dir, FREE_ATTEMPTS).await
            }
            Err(error) => Err(told(error.into())),
        };
        match owned {
            Ok(lock) => Ok(lock),
            Err(error) => Err(self.start_old(manager, old, error).await),
        }
    }

    /// Says how it went after `error`. Nothing but the stop was done until then.
    async fn start_old(&self, manager: &BootServiceManager, old: &Old, error: String) -> String {
        if !old.runs {
            return error;
        }
        match self.0.run_steps(&manager.restart).await {
            Ok(()) => format!("{error} The service runs again as before."),
            Err(failed) => format!(
                "{error} The service was stopped and did not start again: {}",
                told(failed.into())
            ),
        }
    }

    /// What `install` refuses too, but only once the service is stopped.
    async fn refuse(&self, newcomer: Newcomer<'_>) -> Result<(), String> {
        let service = &self.0;
        if self.runs_this() {
            return Err(RUNS_INSIDE.to_owned());
        }
        let status = self.status().await.map_err(told)?;
        if let Some(installed_base_dir) = status.other_base_dir {
            let base_dir = service.base_dir.clone();
            return Err(told(BootServiceError::OtherBaseDir(
                BootServiceOtherBaseDirError {
                    installed_base_dir,
                    base_dir,
                },
            )));
        }
        let state = read_if_present(&service.state_path).await?;
        let state = state.map(|state| String::from_utf8_lossy(&state).into_owned());
        let Some(state) = state else {
            return Ok(());
        };
        if service_state_has_pending_update(&state) {
            let error = BootServiceUpdatePendingError::default();
            return Err(told(BootServiceError::UpdatePending(error)));
        }
        let target_version = service.cli_version.clone();
        match service_state_active_version(&state) {
            Some(installed_version)
                if !newcomer.allow_downgrade
                    && compare_exact_service_versions(&target_version, &installed_version) < 0 =>
            {
                Err(told(BootServiceError::DowngradeRefused(
                    BootServiceDowngradeRefusedError {
                        installed_version,
                        target_version,
                    },
                )))
            }
            _ => Ok(()),
        }
    }

    /// Whether the service runs exactly `program`.
    pub fn has_program(&self, program: &Path) -> bool {
        is_same_file(program, Path::new(&self.0.runtime_paths.entry_path)).unwrap_or(false)
    }

    /// Everything that can be refused is refused while the old service still runs. Without a copy
    /// of the database nothing is taken over, as the new server upgrades it.
    pub async fn take_over(
        &self,
        system: &Arc<dyn System>,
        newcomer: Newcomer<'_>,
    ) -> Result<TakenOver, NotTaken> {
        let service = &self.0;
        let manager = service.require_manager().map_err(told)?;
        self.refuse(newcomer).await?;
        let old = self.old(&manager).await?;
        let runtime_state = runtime_state(newcomer.state_dir);
        if old.unit.is_none() && is_server_ownership_held(&runtime_state) {
            let owner = owner_text(newcomer.state_dir);
            return Err(format!("{owner} Stop it, then retry.").into());
        }
        let version = service.cli_version.clone();
        let (program, paths) = (newcomer.program.to_owned(), service.runtime_paths.clone());
        tokio::task::spawn_blocking(move || place(&program, &paths, &version))
            .await
            .map_err(|error| error.to_string())??;
        let database = newcomer.state_dir.join("statev2.sqlite");
        let database = database.to_string_lossy().into_owned();
        run_staged_service_preflight(
            &runner_of(system),
            &service.runtime_paths,
            &service.cli_version,
            &database,
            SERVICE_LAUNCHER_PROTOCOL,
        )
        .await
        .map_err(|error| error.to_string())?;
        let backup = Path::new(&database).exists().then(|| PendingServiceUpdate {
            id: format!("{BACKUP_PREFIX}{}", uuid::Uuid::new_v4()),
            from_version: service.cli_version.clone(),
            target_version: service.cli_version.clone(),
            db_path: database.clone(),
            status: "pending".to_owned(),
        });
        if backup.is_some() {
            let space = space_probe();
            let blocker = database_backup_blocker(&service.base_dir, &database, &space);
            if let Some(blocker) = blocker.await? {
                return Err(blocker.into());
            }
        }

        let before = server_at(&runtime_state);
        let lock = if old.unit.is_some() {
            // As in an install, so the tunnel outlives the pause.
            let _mark = service.mark_restart().await;
            let stopped = self.stop_old(&manager, &old, system, newcomer.state_dir);
            stopped.await.map_err(after_the_stop)?
        } else {
            self.own_home(system, None, newcomer.state_dir, 1).await?
        };
        if let Some(backup) = &backup {
            let stopped = AtomicBool::new(false);
            let copied = backup_database_once(&service.base_dir, backup, &stopped);
            if let Err(error) = copied.await {
                drop(lock);
                let error = format!("Could not back up the database: {error}.");
                return Err(NotTaken {
                    reason: self.start_old(&manager, &old, error).await,
                    was_stopped: old.unit.is_some(),
                });
            }
        }
        drop(lock);

        let options = BootServiceInstallOptions {
            allow_downgrade: Some(newcomer.allow_downgrade),
            start: Some(true),
        };
        let installed = async {
            let plan = self.install(options).await.map_err(told)?;
            self.wait_for_server(system, before, &runtime_state).await?;
            Ok::<_, String>(plan.log_path)
        };
        match installed.await {
            Ok(log_path) => {
                let backup = backup.map(|backup| {
                    forget_other_backups(&service.base_dir, &backup.id);
                    database_backup_dir(&service.base_dir, &backup.id)
                });
                Ok(TakenOver {
                    was_installed: old.unit.is_some(),
                    backup,
                    log_path,
                })
            }
            Err(error) => {
                let kept = backup.as_ref().map(|backup| {
                    let folder = database_backup_dir(&service.base_dir, &backup.id);
                    format!(" The database as it was is in {folder}.")
                });
                let back = self.put_back(&manager, &old, backup.as_ref(), system, newcomer);
                let back = back.await;
                if let (Ok(()), Some(backup)) = (&back, &backup) {
                    let _ = discard_database_backup(&service.base_dir, &backup.id).await;
                }
                let reason = match back {
                    Ok(()) if old.runs => format!("{error} The service runs again as before."),
                    Ok(()) => format!("{error} Everything is as it was before."),
                    Err(failed) => format!(
                        "{error} The way back failed too: {failed}{}",
                        kept.unwrap_or_default()
                    ),
                };
                Err(NotTaken {
                    reason,
                    was_stopped: old.unit.is_some(),
                })
            }
        }
    }

    async fn wait_for_server(
        &self,
        system: &Arc<dyn System>,
        before: Option<(i64, String)>,
        runtime_state: &Path,
    ) -> Result<(), String> {
        let progress_path = runtime_state.with_file_name(STARTUP_PROGRESS_FILE);
        let mut silent = 0_usize;
        let mut last_progress = progress_stamp(&progress_path);
        loop {
            system.sleep(RETRY).await;
            let now = server_at(runtime_state);
            if now.is_some()
                && now != before
                && let Some(state) = read_live_server_runtime_state(runtime_state)
                && system.answers(&state.origin).await
            {
                return Ok(());
            }
            let progress = progress_stamp(&progress_path);
            if progress.is_some() && progress != last_progress {
                last_progress = progress;
                silent = 0;
            } else {
                silent += 1;
                if silent >= ANSWER_ATTEMPTS {
                    return Err(format!(
                        "The new server did not answer within two minutes. See {}.",
                        self.0.log_path
                    ));
                }
            }
        }
    }

    async fn put_back(
        &self,
        manager: &BootServiceManager,
        old: &Old,
        backup: Option<&PendingServiceUpdate>,
        system: &Arc<dyn System>,
        newcomer: Newcomer<'_>,
    ) -> Result<(), String> {
        let service = &self.0;
        let run = async |steps: &[BootServiceStep]| {
            let ran = service.run_steps(steps).await;
            ran.map_err(|error| told(error.into()))
        };
        // The lock says whether it stopped.
        let _ = run(&manager.stop).await;
        let state_dir = newcomer.state_dir;
        let lock = self
            .own_home(system, None, state_dir, FREE_ATTEMPTS)
            .await?;
        if let Some(backup) = backup {
            restore_database_backup(&service.base_dir, backup).await?;
        }
        if old.unit.is_none() {
            // Fails where the install did not get as far as the service manager.
            let _ = run(&manager.deactivate).await;
        }
        put_file(&manager.unit_path, old.unit.as_deref()).await?;
        put_file(&service.state_path, old.state.as_deref()).await?;
        let restart_pending = old.restart_pending.as_deref();
        put_file(&service.restart_pending_path, restart_pending).await?;
        drop(lock);
        if old.unit.is_none() {
            return run(&manager.finalize).await;
        }
        if old.runs {
            return run(&manager.activate).await;
        }
        match manager.kind {
            BootServiceManagerKind::Systemd => {
                run(&manager.finalize).await?;
                run(&manager.deactivate).await
            }
            BootServiceManagerKind::Launchd => Ok(()),
            // Task Scheduler has a copy of its own, and registering enables the task.
            BootServiceManagerKind::Schtasks => {
                run(&manager.activate[..1]).await?;
                run(&manager.stop).await
            }
        }
    }
}

fn server_at(runtime_state: &Path) -> Option<(i64, String)> {
    let state = read_live_server_runtime_state(runtime_state)?;
    Some((state.pid, state.started_at))
}

fn space_probe() -> BackupSpaceProbe {
    BackupSpaceProbe {
        read_free_bytes: Some(Arc::new(|folder: String| {
            let free = read_disk(Path::new(&folder)).map(|(_, free)| free);
            let free = free.ok_or_else(|| std::io::Error::other("the free space is not known"));
            Box::pin(std::future::ready(free))
        })),
        can_clone: None,
    }
}

/// One is enough to go back to what was there before the last takeover.
fn forget_other_backups(base_dir: &str, kept: &str) {
    let folder = PathBuf::from(database_backup_dir(base_dir, kept));
    let Some(Ok(entries)) = folder.parent().map(std::fs::read_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(BACKUP_PREFIX) && name != kept {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn is_same_file(one: &Path, other: &Path) -> std::io::Result<bool> {
    if one == other {
        return Ok(true);
    }
    if std::fs::metadata(one)?.len() != std::fs::metadata(other)?.len() {
        return Ok(false);
    }
    Ok(std::fs::read(one)? == std::fs::read(other)?)
}

fn first_with(folder: &Path, places: &[&str], file: &str) -> Option<PathBuf> {
    let mut places = places.iter().map(|place| folder.join(place));
    places.find(|place| place.join(file).is_file())
}

/// Leaves links out.
fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (kind, target) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Makes `program` the runtime of `version`, with what it looks for beside itself.
fn place(program: &Path, paths: &PinnedRuntimePaths, version: &str) -> Result<(), String> {
    let (entry, target) = (Path::new(&paths.entry_path), Path::new(&paths.version_dir));
    let is_complete = std::fs::read_to_string(&paths.sentinel_path)
        .is_ok_and(|sentinel| sentinel.trim() == version);
    if is_complete {
        return match is_same_file(program, entry) {
            Ok(true) => Ok(()),
            _ => Err(format!(
                "t3@{version} is already in {} as another build, and the service may run it. Use a build with another version.",
                target.display()
            )),
        };
    }
    let folder = program.parent().unwrap_or(Path::new("."));
    // The second place is that of the installed desktop app.
    let web_app = first_with(folder, &["client", "../server/client"], "index.html")
        .ok_or_else(|| format!("There is no web app beside {}.", program.display()))?;
    let suffix = std::env::consts::EXE_SUFFIX;
    let agent_host = format!("m3-agent-host{suffix}");
    let bridge = format!("t3-acp-mcp-bridge{suffix}");
    let monitor = binary_name(host_process::platform());
    let monitor_key =
        resource_monitor_platform_key(host_process::platform(), host_process::architecture());
    let own_monitor = format!("resource-monitor/{}", monitor_key.unwrap_or_default());
    let helpers = [
        (
            first_with(folder, &["agent-host", "../agent-host"], &agent_host),
            "agent-host",
        ),
        (
            first_with(
                folder,
                &["resources/acp-mcp-bridge", "../acp-mcp-bridge"],
                &bridge,
            ),
            "resources/acp-mcp-bridge",
        ),
        (
            first_with(
                folder,
                &[&own_monitor, "resource-monitor", "../resource-monitor"],
                &monitor,
            ),
            "resource-monitor",
        ),
    ];
    let copy = || -> std::io::Result<()> {
        let versions = target.parent().unwrap_or(target);
        std::fs::create_dir_all(versions)?;
        let staging = tempfile::Builder::new()
            .prefix(PINNED_RUNTIME_STAGING_PREFIX)
            .tempdir_in(versions)?;
        let name = entry.file_name().unwrap_or_default();
        std::fs::copy(program, staging.path().join(name))?;
        copy_folder(&web_app, &staging.path().join("client"))?;
        for (from, to) in helpers {
            if let Some(from) = from {
                copy_folder(&from, &staging.path().join(to))?;
            }
        }
        let sentinel = Path::new(&paths.sentinel_path);
        let sentinel = sentinel.file_name().unwrap_or_default();
        let mut sentinel = std::fs::File::create(staging.path().join(sentinel))?;
        writeln!(sentinel, "{version}")?;
        sentinel.sync_all()?;
        drop(sentinel);
        // Without its sentinel this is what an install left half done.
        match std::fs::remove_dir_all(target) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        std::fs::rename(staging.path(), target)?;
        // The folder has moved, so there is nothing left to clean up.
        let _ = staging.keep();
        Ok(())
    };
    copy().map_err(|error| {
        format!(
            "Could not put t3@{version} in {}: {error}",
            target.display()
        )
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "takeover_tests.rs"]
mod tests;
