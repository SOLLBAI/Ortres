#![allow(dead_code)]

//! Port of `apps/server/src/cloud/bootService.ts` lines 612–1066 (part 3): the errors, the status
//! shape and the construction of [`BootService`]. Its operations are in the later parts.

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::cli_release::CLI_RELEASE_BASE_URL_ENV;
use ortres_shared::host_process::Environment;

use super::default_systemd_unit_dir::{
    SelectBootServiceManagerInput, WindowsSession, WindowsTaskSteps, default_systemd_unit_dir,
    join_path, launchd_plist_path, process_input, read_systemd_unit_directory, scheduled_task_path,
    schtasks_path, select_boot_service_manager,
};
use super::{
    BOOT_SERVICE_LOG_FILE, BOOT_SERVICE_PLIST_FILE, BOOT_SERVICE_TASK_FILE, BOOT_SERVICE_UNIT_FILE,
    BootServiceBaseDirUnsupportedError, BootServiceCommandError, BootServiceManager,
    BootServicePlan, BootServiceStepRun, WINDOWS_TASK_NOT_FOUND, boot_service_base_dir_of,
};
use crate::cloud::pinned_runtime::{
    PinnedRuntimeHttpClient, PinnedRuntimePaths, PinnedRuntimeRunner, pinned_runtime_paths,
    pinned_runtime_versions_dir,
};
use crate::cloud::published_archive::launcher_owns_versions_dir;
use crate::cloud::service_protocol::{
    SERVICE_RESTART_PENDING_FILE, SERVICE_STATE_FILE, SERVICE_UNIT_ENV, decode_service_unit,
};
use crate::cloud::service_selection_lock::acquire_service_selection_lock;
use crate::process_runner::{ProcessRunInput, ProcessRunOutput};
use crate::service_launcher::restore_marker_path::{
    replace_file_durably, service_launcher_lock_path, service_task_name,
    wait_for_service_launcher_exit,
};
use crate::service_launcher::service_log_path::dirname;

/// `DESKTOP_UPDATE_RESTART_MARKER_FILE` of `packages/contracts`.
pub(super) const DESKTOP_UPDATE_RESTART_MARKER_FILE: &str = "desktop-update-restart";

fn environment_value(environment: &Environment, name: &str) -> Option<String> {
    environment
        .iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.clone())
}

/// Where this platform's service manager keeps the unit, whether or not one is installed.
pub async fn boot_service_unit_path(
    platform: &str,
    home_dir: &str,
    environment: &Environment,
    runner: &PinnedRuntimeRunner,
) -> Option<String> {
    if home_dir.is_empty() {
        return None;
    }
    match platform {
        "darwin" => Some(launchd_plist_path(home_dir)),
        "win32" => environment_value(environment, "LOCALAPPDATA")
            .filter(|local_app_data| !local_app_data.is_empty())
            .map(|local_app_data| scheduled_task_path(&local_app_data)),
        "linux" => {
            let unit_dir = match read_systemd_unit_directory(runner).await {
                Some(unit_dir) => unit_dir,
                None => default_systemd_unit_dir(
                    home_dir,
                    &environment_value(environment, "XDG_CONFIG_HOME").unwrap_or_default(),
                ),
            };
            Some(join_path(platform, &[&unit_dir, BOOT_SERVICE_UNIT_FILE]))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceUnsupportedError {
    pub platform: String,
}

impl fmt::Display for BootServiceUnsupportedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Background setup supports Linux with systemd, macOS with launchd, and Windows with Task Scheduler; this machine reports '{}'.",
            self.platform
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceInstallError {
    pub cause: String,
}

impl fmt::Display for BootServiceInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Could not set up the Ortres background service.")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootServiceProblem {
    UserManagerUnavailable,
    LingerUnavailable,
    LingerDisabled,
    ServiceDisabled,
    ServiceStopped,
    RestartPending,
}

impl BootServiceProblem {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserManagerUnavailable => "user-manager-unavailable",
            Self::LingerUnavailable => "linger-unavailable",
            Self::LingerDisabled => "linger-disabled",
            Self::ServiceDisabled => "service-disabled",
            Self::ServiceStopped => "service-stopped",
            Self::RestartPending => "restart-pending",
        }
    }
}

/// `commands` is the install and the restart command; `None` names the `t3 service` ones.
pub fn format_boot_service_problem(
    problem: BootServiceProblem,
    commands: Option<(&str, &str)>,
) -> String {
    let (install, restart) = commands.unwrap_or(("t3 service install", "t3 service restart"));
    match problem {
        BootServiceProblem::UserManagerUnavailable => "Cannot reach the systemd user manager. Run `systemctl --user status` in a login session for the service user. Install your distribution's systemd user-session support if it is missing; do not run T3 with sudo.".to_owned(),
        BootServiceProblem::LingerUnavailable => "Cannot check whether this user can run services after logout. Run `loginctl show-user \"$(id -un)\" --property=Linger` and check that systemd-logind is available.".to_owned(),
        BootServiceProblem::LingerDisabled => "Lingering is disabled. Ortres will stop when your last login session ends and will not start at boot. Run `sudo loginctl enable-linger \"$(id -un)\"` on this machine, then retry the service command as your normal user.".to_owned(),
        BootServiceProblem::ServiceDisabled => format!(
            "The service is not enabled to start automatically. Run `{install}` to repair it."
        ),
        BootServiceProblem::ServiceStopped => format!(
            "The service is not running. Check the service log (on Linux, also `systemctl --user status ortres.service`), then run `{install}`."
        ),
        BootServiceProblem::RestartPending => format!(
            "A newer version is installed but the service is still running the previous one. Run `{restart}` to switch."
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServicePrerequisiteError {
    pub problem: BootServiceProblem,
    pub cause: Option<String>,
}

impl fmt::Display for BootServicePrerequisiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}",
            self.problem.as_str(),
            format_boot_service_problem(self.problem, None)
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootServiceUpdatePendingError {
    pub recovery_command: Option<String>,
}

impl fmt::Display for BootServiceUpdatePendingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.recovery_command {
            Some(recovery_command) => write!(
                f,
                "A remote server update is still pending, but its service definition is missing. With the service stopped, run this on the server machine: {recovery_command}\nWait for the update to finish or roll back, stop the foreground launcher with Ctrl-C, then retry the install."
            ),
            None => f.write_str(
                "A remote server update is still pending. Wait for it to finish, then retry.",
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceDowngradeRefusedError {
    pub installed_version: String,
    pub target_version: String,
}

impl fmt::Display for BootServiceDowngradeRefusedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Refusing to replace t3@{} with older t3@{}. Run the command again with --allow-downgrade to continue.",
            self.installed_version, self.target_version
        )
    }
}

pub fn format_boot_service_base_dir_option(base_dir: &str) -> String {
    format!("--base-dir '{}'", base_dir.replace('\'', r#"'"'"'"#))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceOtherBaseDirError {
    pub installed_base_dir: String,
    pub base_dir: String,
}

impl fmt::Display for BootServiceOtherBaseDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let option = format_boot_service_base_dir_option(&self.installed_base_dir);
        write!(
            f,
            "The Ortres service on this machine serves {}, not {}. Pass {option} to manage it, or run `t3 service uninstall {option}` first to move it; both data directories are kept.",
            self.installed_base_dir, self.base_dir
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootServiceError {
    Unsupported(BootServiceUnsupportedError),
    BaseDirUnsupported(BootServiceBaseDirUnsupportedError),
    OtherBaseDir(BootServiceOtherBaseDirError),
    Command(BootServiceCommandError),
    Install(BootServiceInstallError),
    Prerequisite(BootServicePrerequisiteError),
    UpdatePending(BootServiceUpdatePendingError),
    DowngradeRefused(BootServiceDowngradeRefusedError),
}

impl BootServiceError {
    /// `_tag` of the TS error.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Unsupported(_) => "BootServiceUnsupportedError",
            Self::BaseDirUnsupported(_) => "BootServiceBaseDirUnsupportedError",
            Self::OtherBaseDir(_) => "BootServiceOtherBaseDirError",
            Self::Command(_) => "BootServiceCommandError",
            Self::Install(_) => "BootServiceInstallError",
            Self::Prerequisite(_) => "BootServicePrerequisiteError",
            Self::UpdatePending(_) => "BootServiceUpdatePendingError",
            Self::DowngradeRefused(_) => "BootServiceDowngradeRefusedError",
        }
    }

    /// `CliError.userMessage`: a refusal the user fixes by rerunning, so the CLI prints the
    /// message, not a stack trace.
    pub fn user_message(&self) -> Option<String> {
        matches!(self, Self::OtherBaseDir(_) | Self::BaseDirUnsupported(_))
            .then(|| self.to_string())
    }

    pub(super) fn install(cause: impl fmt::Display) -> Self {
        Self::Install(BootServiceInstallError {
            cause: cause.to_string(),
        })
    }
}

impl fmt::Display for BootServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(error) => error.fmt(f),
            Self::BaseDirUnsupported(error) => error.fmt(f),
            Self::OtherBaseDir(error) => error.fmt(f),
            Self::Command(error) => error.fmt(f),
            Self::Install(error) => error.fmt(f),
            Self::Prerequisite(error) => error.fmt(f),
            Self::UpdatePending(error) => error.fmt(f),
            Self::DowngradeRefused(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for BootServiceError {}

impl From<BootServiceCommandError> for BootServiceError {
    fn from(error: BootServiceCommandError) -> Self {
        Self::Command(error)
    }
}

impl From<BootServiceBaseDirUnsupportedError> for BootServiceError {
    fn from(error: BootServiceBaseDirUnsupportedError) -> Self {
        Self::BaseDirUnsupported(error)
    }
}

/// Every operation reports a `PlatformError` as `BootServiceInstallError`.
impl From<io::Error> for BootServiceError {
    fn from(error: io::Error) -> Self {
        Self::install(error)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootServiceStatus {
    pub supported: bool,
    pub installed: bool,
    pub current: bool,
    pub installed_version: Option<String>,
    pub installed_base_dir: Option<String>,
    /// Set when the installed unit serves a different T3 home than this CLI.
    pub other_base_dir: Option<String>,
    pub problems: Option<Vec<BootServiceProblem>>,
    pub unit_path: String,
    pub log_path: String,
}

/// What `restart` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootServiceRestart {
    Restarted,
    Queued,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceHost {
    pub exec_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootServiceInput {
    pub base_dir: String,
    pub logs_dir: String,
    pub cli_version: String,
    pub host: Option<BootServiceHost>,
}

/// The services `make` takes from its Effect context.
#[derive(Clone)]
pub struct BootServiceContext {
    pub executable_path: String,
    pub platform: String,
    pub architecture: String,
    pub user_id: Option<u32>,
    pub environment: Environment,
    pub http_client: PinnedRuntimeHttpClient,
    pub runner: PinnedRuntimeRunner,
    /// `Clock.sleep`; `tokio::time::sleep` outside tests.
    pub sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

/// What depends on the user manager's unit directory, which `install` may have to read again.
#[derive(Clone)]
pub(super) struct BootServiceTarget {
    pub systemd_unit_dir: Option<String>,
    pub manager: Option<BootServiceManager>,
    pub unit_path: String,
    pub plan: BootServicePlan,
}

pub(super) struct BootServiceInner {
    pub base_dir: String,
    pub logs_dir: String,
    pub cli_version: String,
    pub context: BootServiceContext,
    pub runner: PinnedRuntimeRunner,
    pub release_base_url: Option<String>,
    pub home_dir: String,
    pub xdg_config_home: String,
    pub install_bin_dir: Option<String>,
    pub root_under_sudo: bool,
    pub running_inside_service: bool,
    pub environment_path: String,
    pub runtime_paths: PinnedRuntimePaths,
    pub windows_task: WindowsTask,
    pub log_path: String,
    pub state_path: String,
    pub restart_pending_path: String,
    pub restart_marker: String,
    pub target: Mutex<BootServiceTarget>,
}

#[derive(Clone)]
pub struct BootService(pub(super) Arc<BootServiceInner>);

/// Releases the selection lock when dropped, so a cancelled operation never keeps it.
pub(super) struct SelectionLease(Option<Box<dyn FnOnce() -> io::Result<()> + Send>>);

impl SelectionLease {
    pub(super) async fn acquire(selection_path: &str) -> io::Result<Self> {
        acquire_service_selection_lock(Path::new(selection_path), None)
            .await
            .map(|release| Self(Some(release)))
    }

    pub(super) fn release(mut self) -> io::Result<()> {
        self.0.take().map_or(Ok(()), |release| release())
    }
}

impl Drop for SelectionLease {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            let _ = release();
        }
    }
}

pub(super) fn exit_error(step: &str, output: &ProcessRunOutput) -> BootServiceCommandError {
    BootServiceCommandError {
        step: step.to_owned(),
        exit_code: output.code,
        stdout_length: Some(output.stdout.encode_utf16().count()),
        stderr_length: Some(output.stderr.encode_utf16().count()),
        cause: None,
    }
}

pub(super) fn cause_error(step: &str, cause: impl fmt::Display) -> BootServiceCommandError {
    BootServiceCommandError {
        step: step.to_owned(),
        cause: Some(cause.to_string()),
        ..BootServiceCommandError::default()
    }
}

pub(super) async fn read_unit_file(unit_path: &str) -> io::Result<String> {
    tokio::fs::read(unit_path)
        .await
        .map(|bytes| decode_service_unit(&bytes))
}

/// The scheduled task and the commands that change it.
#[derive(Clone)]
pub(super) struct WindowsTask {
    pub runner: PinnedRuntimeRunner,
    pub session: WindowsSession,
    pub schtasks: String,
    pub unit_path: String,
    pub base_dir: String,
}

impl WindowsTask {
    /// Runs a command that changes the task; a task that is not registered has nothing to change.
    async fn change(
        &self,
        step: &str,
        verb: &str,
        flag: &str,
    ) -> Result<(), BootServiceCommandError> {
        let task_name = self.session.task_name.as_str();
        let changed = self
            .runner
            .run(process_input(
                &self.schtasks,
                &[verb, "/TN", task_name, flag],
                None,
            ))
            .await
            .map_err(|cause| cause_error(step, cause))?;
        if changed.code == Some(0) {
            return Ok(());
        }
        let queried = self
            .runner
            .run(process_input(
                &self.schtasks,
                &["/Query", "/TN", task_name, "/HRESULT"],
                Some(Duration::from_secs(5)),
            ))
            .await
            .map_err(|cause| cause_error(step, cause))?;
        if queried.code.map(i32::cast_unsigned) == Some(WINDOWS_TASK_NOT_FOUND) {
            return Ok(());
        }
        Err(exit_error(step, &changed))
    }

    /// Under the unit lease: a launcher registering its task again reads whether it is disabled
    /// first, and must not do that around this.
    async fn disable(&self) -> Result<(), BootServiceCommandError> {
        let step = "disabling the scheduled task";
        let lease = SelectionLease::acquire(&self.unit_path)
            .await
            .map_err(|cause| cause_error(step, cause))?;
        self.change(step, "/Change", "/DISABLE").await?;
        lease.release().map_err(|cause| cause_error(step, cause))
    }

    /// The unit is per user, so the launcher to stop is the one serving the installed unit's home.
    pub(super) fn launcher_lock_path(&self, unit: Option<&str>) -> String {
        let installed_base_dir = unit.and_then(boot_service_base_dir_of);
        service_launcher_lock_path(installed_base_dir.as_deref().unwrap_or(&self.base_dir))
    }

    /// Ending the task closes the launcher's console, which the launcher takes as its SIGTERM.
    /// Task Scheduler then reports the task stopped at once, so the lock says when it really is.
    async fn stop_launcher(&self) -> Result<(), BootServiceCommandError> {
        let unit = read_unit_file(&self.unit_path).await.ok();
        let _ = self
            .runner
            .run(process_input(
                &self.schtasks,
                &["/End", "/TN", &self.session.task_name],
                None,
            ))
            .await;
        wait_for_service_launcher_exit(&self.launcher_lock_path(unit.as_deref()), || false)
            .await
            .map_err(|cause| cause_error("stopping the installed service", cause))
    }

    fn step<F, Fut>(&self, run: F) -> BootServiceStepRun
    where
        F: Fn(Self) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), BootServiceCommandError>> + Send + 'static,
    {
        let task = self.clone();
        Arc::new(move || {
            Box::pin(run(task.clone()))
                as Pin<Box<dyn Future<Output = Result<(), BootServiceCommandError>> + Send>>
        })
    }

    fn steps(&self) -> WindowsTaskSteps {
        WindowsTaskSteps {
            disable: self.step(|task| async move { task.disable().await }),
            stop_launcher: self.step(|task| async move { task.stop_launcher().await }),
            remove: self.step(|task| async move {
                task.change("removing the scheduled task", "/Delete", "/F")
                    .await
            }),
        }
    }
}

/// Tests run the Linux and macOS flows on a Windows host too, whose native separator systemd
/// refuses in a program.
fn platform_spelling(path: String, platform: &str) -> String {
    if cfg!(all(test, windows)) && platform != "win32" {
        path.replace('\\', "/")
    } else {
        path
    }
}

pub(super) fn runtime_paths_of(
    base_dir: &str,
    version: &str,
    platform: &str,
) -> PinnedRuntimePaths {
    let paths = pinned_runtime_paths(base_dir, version, platform);
    PinnedRuntimePaths {
        version_dir: platform_spelling(paths.version_dir, platform),
        entry_path: platform_spelling(paths.entry_path, platform),
        sentinel_path: platform_spelling(paths.sentinel_path, platform),
    }
}

fn environment_path_of(
    installer_path: &str,
    exec_path: &str,
    versions_dir: &str,
    version_dir: &str,
) -> String {
    let exec_dir = dirname(exec_path);
    let xml_safe_installer_directories = installer_path.split(':').filter(|directory| {
        !directory.is_empty()
            && directory
                .chars()
                .all(|char| char >= ' ' || matches!(char, '\t' | '\n' | '\r'))
    });
    // During an update, the running CLI and a PATH inherited from the service name the runtime
    // being replaced. The service and its agent shells should find the runtime it starts.
    let mut directories: Vec<&str> = Vec::new();
    for directory in xml_safe_installer_directories.chain([
        exec_dir.as_str(),
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ]) {
        let directory = if launcher_owns_versions_dir(versions_dir, directory) {
            version_dir
        } else {
            directory
        };
        if !directories.contains(&directory) {
            directories.push(directory);
        }
    }
    directories.join(":")
}

pub async fn make(input: BootServiceInput, context: BootServiceContext) -> BootService {
    let platform = context.platform.clone();
    let platform = platform.as_str();
    let uid = context.user_id;
    let config = |name: &str| environment_value(&context.environment, name);
    let config_or_empty = |name: &str| config(name).unwrap_or_default();
    let home_dir = config_or_empty(if platform == "win32" {
        "USERPROFILE"
    } else {
        "HOME"
    });
    // Root under sudo must not reach or start a separate root service.
    let root_under_sudo = uid == Some(0) && !config_or_empty("SUDO_USER").is_empty();
    let running_inside_service = [
        BOOT_SERVICE_UNIT_FILE,
        BOOT_SERVICE_PLIST_FILE,
        BOOT_SERVICE_TASK_FILE,
    ]
    .contains(&config_or_empty(SERVICE_UNIT_ENV).as_str());
    // Without a login session nothing sets this, so `--user` commands cannot find the user bus.
    // The directory only appears once lingering starts the manager, so it need not exist yet.
    let runner = match uid {
        Some(uid)
            if platform == "linux"
                && config_or_empty("XDG_RUNTIME_DIR").is_empty()
                && !root_under_sudo =>
        {
            let process_runner = context.runner.clone();
            PinnedRuntimeRunner::new(move |mut request: ProcessRunInput| {
                request
                    .env
                    .get_or_insert_default()
                    .entry("XDG_RUNTIME_DIR".to_owned())
                    .or_insert_with(|| format!("/run/user/{uid}"));
                process_runner.run(request)
            })
        }
        _ => context.runner.clone(),
    };
    let exec_path = input
        .host
        .map_or_else(|| context.executable_path.clone(), |host| host.exec_path);
    let runtime_paths = runtime_paths_of(&input.base_dir, &input.cli_version, platform);
    let versions_dir = platform_spelling(
        pinned_runtime_versions_dir(&input.base_dir)
            .to_string_lossy()
            .into_owned(),
        platform,
    );
    let environment_path = environment_path_of(
        &config_or_empty("PATH"),
        &exec_path,
        &versions_dir,
        &runtime_paths.version_dir,
    );

    let windows_variable = |name: &str| {
        if platform == "win32" {
            config_or_empty(name)
        } else {
            String::new()
        }
    };
    let (user_domain, user_name) = (windows_variable("USERDOMAIN"), windows_variable("USERNAME"));
    let system_root = ["SystemRoot", "windir"]
        .into_iter()
        .map(windows_variable)
        .find(|root| !root.is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    let session = WindowsSession {
        local_app_data: windows_variable("LOCALAPPDATA"),
        user_id: format!("{user_domain}\\{user_name}"),
        task_name: service_task_name(&user_domain, &user_name),
        system_root,
    };
    let windows_task = WindowsTask {
        runner: runner.clone(),
        schtasks: schtasks_path(&session.system_root),
        unit_path: scheduled_task_path(&session.local_app_data),
        base_dir: input.base_dir.clone(),
        session,
    };

    let runtime_file =
        |name: &str| join_path(platform, &[input.base_dir.as_str(), "runtime", name]);
    let systemd_unit_dir = if platform == "linux" {
        read_systemd_unit_directory(&runner).await
    } else {
        None
    };
    let service = BootServiceInner {
        release_base_url: config(CLI_RELEASE_BASE_URL_ENV),
        xdg_config_home: config_or_empty("XDG_CONFIG_HOME"),
        install_bin_dir: config("ORTRES_INSTALL_BIN_DIR"),
        log_path: join_path(platform, &[&input.logs_dir, BOOT_SERVICE_LOG_FILE]),
        state_path: runtime_file(SERVICE_STATE_FILE),
        restart_pending_path: runtime_file(SERVICE_RESTART_PENDING_FILE),
        restart_marker: runtime_file(DESKTOP_UPDATE_RESTART_MARKER_FILE),
        base_dir: input.base_dir.clone(),
        logs_dir: input.logs_dir.clone(),
        cli_version: input.cli_version.clone(),
        runner,
        home_dir,
        root_under_sudo,
        running_inside_service,
        environment_path,
        runtime_paths,
        windows_task,
        target: Mutex::new(BootServiceTarget {
            systemd_unit_dir: None,
            manager: None,
            unit_path: String::new(),
            plan: BootServicePlan::default(),
        }),
        context: context.clone(),
    };
    service.set_target(systemd_unit_dir);
    BootService(Arc::new(service))
}

fn resolve_path(path: &str) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    resolved
}

async fn canonical_path(dir: &str) -> PathBuf {
    match tokio::fs::canonicalize(dir).await {
        Ok(path) => path,
        Err(_) => resolve_path(dir),
    }
}

impl BootServiceInner {
    pub(super) fn platform(&self) -> &str {
        &self.context.platform
    }

    fn resolve_target(&self, systemd_unit_dir: Option<String>) -> BootServiceTarget {
        let session = &self.windows_task.session;
        let steps = self.windows_task.steps();
        let manager = select_boot_service_manager(&SelectBootServiceManagerInput {
            platform: self.platform(),
            home_dir: &self.home_dir,
            xdg_config_home: &self.xdg_config_home,
            systemd_unit_dir: systemd_unit_dir.as_deref(),
            uid: self.context.user_id,
            environment_path: &self.environment_path,
            windows: (!session.local_app_data.is_empty() && session.user_id != "\\")
                .then_some((session, &steps)),
        });
        let unit_path = manager
            .as_ref()
            .map(|manager| manager.unit_path.clone())
            .unwrap_or_default();
        BootServiceTarget {
            systemd_unit_dir,
            manager,
            plan: BootServicePlan {
                program: vec![
                    self.runtime_paths.entry_path.clone(),
                    "__service-launcher".to_owned(),
                ],
                base_dir: self.base_dir.clone(),
                log_path: self.log_path.clone(),
                unit_path: unit_path.clone(),
                ..BootServicePlan::default()
            },
            unit_path,
        }
    }

    pub(super) fn set_target(&self, systemd_unit_dir: Option<String>) {
        let target = self.resolve_target(systemd_unit_dir);
        *self.target.lock().unwrap_or_else(PoisonError::into_inner) = target;
    }

    pub(super) fn target(&self) -> BootServiceTarget {
        self.target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) async fn read_unit(&self) -> io::Result<String> {
        read_unit_file(&self.target().unit_path).await
    }

    pub(super) async fn is_this_home(&self, dir: &str) -> bool {
        canonical_path(dir).await == canonical_path(&self.base_dir).await
    }

    pub(super) async fn other_base_dir_of(&self, unit: &str) -> Option<String> {
        let installed_base_dir = boot_service_base_dir_of(unit)?;
        (!self.is_this_home(&installed_base_dir).await).then_some(installed_base_dir)
    }
}

pub(super) async fn write_durably(
    file_path: &str,
    contents: &[u8],
) -> Result<(), BootServiceError> {
    tokio::fs::create_dir_all(dirname(file_path)).await?;
    replace_file_durably(file_path, contents)
        .await
        .map_err(BootServiceError::install)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::process_runner::ProcessRunError;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn runner(reply: &'static str, code: i32) -> PinnedRuntimeRunner {
        PinnedRuntimeRunner::new(move |_| {
            Box::pin(async move {
                Ok::<_, ProcessRunError>(ProcessRunOutput {
                    stdout: reply.to_owned(),
                    stderr: String::new(),
                    code: Some(code),
                    timed_out: false,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: false,
                    stderr_invalid_utf8: false,
                })
            })
        })
    }

    #[tokio::test]
    async fn unit_path_follows_the_platform_and_the_user_manager() {
        let environment: Environment = vec![
            ("XDG_CONFIG_HOME".to_owned(), Some("/shell".to_owned())),
            ("LOCALAPPDATA".to_owned(), Some("L".to_owned())),
        ];
        let manager = runner(
            r#"{"data":["/m/systemd/user.control","/m/systemd/user"]}"#,
            0,
        );
        let unreachable = runner("", 1);
        for (platform, home, runner, expected) in [
            (
                "linux",
                "/home/theo",
                &manager,
                Some("/m/systemd/user/ortres.service".to_owned()),
            ),
            (
                "linux",
                "/home/theo",
                &unreachable,
                Some("/shell/systemd/user/ortres.service".to_owned()),
            ),
            (
                "darwin",
                "/Users/theo",
                &unreachable,
                Some("/Users/theo/Library/LaunchAgents/com.ortres.service.plist".to_owned()),
            ),
            (
                "win32",
                "C:\\Users\\theo",
                &unreachable,
                Some(join_path("win32", &["L", "ortres", "ortres-task.xml"])),
            ),
            ("freebsd", "/home/theo", &unreachable, None),
            ("linux", "", &manager, None),
        ] {
            assert_eq!(
                boot_service_unit_path(platform, home, &environment, runner).await,
                expected
            );
        }
        assert_eq!(
            boot_service_unit_path("win32", "C:\\", &Vec::new(), &unreachable).await,
            None
        );
    }

    #[test]
    fn errors_name_the_way_out() {
        let other = BootServiceError::OtherBaseDir(BootServiceOtherBaseDirError {
            installed_base_dir: "/a's".to_owned(),
            base_dir: "/b".to_owned(),
        });
        assert_eq!(
            other.to_string(),
            r#"The Ortres service on this machine serves /a's, not /b. Pass --base-dir '/a'"'"'s' to manage it, or run `t3 service uninstall --base-dir '/a'"'"'s'` first to move it; both data directories are kept."#
        );
        assert_eq!(other.user_message(), Some(other.to_string()));
        assert_eq!(BootServiceError::install("x").user_message(), None);
        assert_eq!(
            format_boot_service_problem(
                BootServiceProblem::RestartPending,
                Some(("install", "again"))
            ),
            "A newer version is installed but the service is still running the previous one. Run `again` to switch."
        );
    }

    #[tokio::test]
    async fn a_dropped_selection_lease_is_released() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("unit").to_string_lossy().into_owned();
        drop(SelectionLease::acquire(&path).await.unwrap());
        assert!(!Path::new(&format!("{path}.selection-lock")).exists());
        let released = Arc::new(AtomicBool::new(false));
        let seen = released.clone();
        SelectionLease(Some(Box::new(move || {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        })))
        .release()
        .unwrap();
        assert!(released.load(Ordering::SeqCst));
    }
}
