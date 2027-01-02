#![allow(dead_code)]

//! Port of `apps/server/src/cloud/bootService.ts` lines 1067–1527 (part 4): the step runner, the
//! prerequisite checks, `install` and `restart`.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use tokio::io::AsyncWriteExt;

use super::boot_service_unit_path::{
    BootService, BootServiceDowngradeRefusedError, BootServiceError, BootServiceInner,
    BootServiceOtherBaseDirError, BootServicePrerequisiteError, BootServiceProblem,
    BootServiceRestart, BootServiceUnsupportedError, BootServiceUpdatePendingError, SelectionLease,
    cause_error, exit_error, runtime_paths_of, write_durably,
};
use super::default_systemd_unit_dir::{join_path, process_input, read_systemd_unit_directory};
use super::{
    BOOT_SERVICE_LAUNCHD_LABEL, BOOT_SERVICE_UNIT_FILE, BootServiceBaseDirUnsupportedError,
    BootServiceCommandError, BootServiceHandoff, BootServiceManager, BootServiceManagerKind,
    BootServicePlan, BootServiceStep, BootServiceStepAction, LAUNCHD_HANDOFF_SCRIPT,
    LAUNCHD_RELOAD_SCRIPT, boot_service_base_dir_of, render_launchd_handoff_plist,
    systemd_unsafe_value,
};
use crate::cloud::pinned_runtime::{
    PinnedRuntimeError, PinnedRuntimeInstallError, PinnedRuntimeInstallInput, PinnedRuntimePaths,
    pinned_runtime_command,
};
use crate::cloud::published_archive::ensure_pinned_runtime_installed;
use crate::cloud::service_protocol::{
    SERVICE_LAUNCHER_PROTOCOL, SERVICE_UNIT_ENV, ServiceState, compare_exact_service_versions,
    disabled_service_task, encode_service_task, parse_service_state, service_state_active_version,
    service_state_has_pending_update, service_task_is_disabled, service_unit_environment_value_of,
};
use crate::process_runner::ProcessRunOutput;
use crate::service_launcher::restore_marker_path::{
    encode_service_state_pretty, service_launcher_is_running,
};
use crate::service_launcher::service_log_path::dirname;

pub(super) fn succeeded(result: Option<&ProcessRunOutput>) -> bool {
    result.is_some_and(|output| output.code == Some(0))
}

async fn write_private(path: &str, contents: &[u8]) -> io::Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).await?;
    file.write_all(contents).await?;
    file.flush().await
}

/// `fs.remove(path, { force: true })`.
async fn remove_if_present(path: &str) -> io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The marker of a restart in progress. Dropping it removes the file, also when the restart is
/// cancelled.
pub(super) struct RestartMark(Option<String>);

impl Drop for RestartMark {
    fn drop(&mut self) {
        if let Some(marker) = self.0.take() {
            let _ = std::fs::remove_file(marker);
        }
    }
}

/// `/\bv(\S+)\s*$/` over the runtime's `--version` output.
fn reported_version(stdout: &str) -> Option<String> {
    regex::Regex::new(r"\bv(\S+)\s*$")
        .ok()?
        .captures(stdout)
        .map(|captures| captures[1].to_owned())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BootServiceInstallOptions {
    pub allow_downgrade: Option<bool>,
    pub start: Option<bool>,
}

impl BootServiceInner {
    pub(super) fn plan_for_unit(&self, unit: &str) -> BootServicePlan {
        let configured = self.install_bin_dir.clone().filter(|dir| !dir.is_empty());
        let effective_install_bin_dir = configured.or_else(|| {
            service_unit_environment_value_of(unit, "ORTRES_INSTALL_BIN_DIR")
                .filter(|dir| !dir.is_empty())
        });
        BootServicePlan {
            install_bin_dir: effective_install_bin_dir,
            ..self.target().plan
        }
    }

    pub(super) fn require_manager(&self) -> Result<BootServiceManager, BootServiceError> {
        self.target().manager.ok_or_else(|| {
            BootServiceError::Unsupported(BootServiceUnsupportedError {
                platform: self.platform().to_owned(),
            })
        })
    }

    async fn log_failure(&self, error: &(dyn std::fmt::Display + Sync)) {
        let line = format!("{} {error}\n", crate::owned_tables::now_iso());
        if let Ok(mut log) = tokio::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.log_path)
            .await
        {
            let _ = log.write_all(line.as_bytes()).await;
            let _ = log.flush().await;
        }
    }

    pub(super) async fn run_step(
        &self,
        step: &str,
        command: &str,
        args: &[&str],
        timeout: Option<Duration>,
    ) -> Result<ProcessRunOutput, BootServiceCommandError> {
        let error = match self.runner.run(process_input(command, args, timeout)).await {
            Ok(output) if output.code == Some(0) => return Ok(output),
            Ok(output) => exit_error(step, &output),
            Err(cause) => cause_error(step, cause),
        };
        self.log_failure(&error).await;
        Err(error)
    }

    pub(super) async fn run_steps(
        &self,
        steps: &[BootServiceStep],
    ) -> Result<(), BootServiceCommandError> {
        for entry in steps {
            let result = match &entry.action {
                BootServiceStepAction::Run(run) => {
                    let duration = entry.timeout.unwrap_or(Duration::from_secs(60));
                    let result = tokio::time::timeout(duration, run())
                        .await
                        .unwrap_or_else(|_| {
                            Err(BootServiceCommandError {
                                step: entry.step.clone(),
                                ..BootServiceCommandError::default()
                            })
                        });
                    if let Err(error) = &result {
                        self.log_failure(error).await;
                    }
                    result
                }
                BootServiceStepAction::Command { command, args } => {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    self.run_step(&entry.step, command, &args, entry.timeout)
                        .await
                        .map(|_| ())
                }
            };
            if !entry.optional {
                result?;
            }
        }
        Ok(())
    }

    pub(super) async fn probe(&self, command: &str, args: &[&str]) -> Option<ProcessRunOutput> {
        self.runner
            .run(process_input(command, args, Some(Duration::from_secs(5))))
            .await
            .ok()
    }

    pub(super) async fn read_systemd_problems(
        &self,
        include_service: bool,
    ) -> Vec<BootServiceProblem> {
        let uid = self.context.user_id.map(|uid| uid.to_string());
        let mut linger_args = vec!["show-user"];
        linger_args.extend(uid.as_deref());
        linger_args.extend(["--property=Linger", "--value"]);
        let (manager, linger) = tokio::join!(
            self.probe("systemctl", &["--user", "show-environment"]),
            self.probe("loginctl", &linger_args),
        );
        let mut problems = Vec::new();
        let manager_reachable = succeeded(manager.as_ref());
        if !manager_reachable {
            problems.push(BootServiceProblem::UserManagerUnavailable);
        }
        let lingering = linger
            .as_ref()
            .filter(|linger| linger.code == Some(0))
            .map_or("", |linger| linger.stdout.trim());
        match lingering {
            "yes" => {}
            "no" => problems.push(BootServiceProblem::LingerDisabled),
            _ => problems.push(BootServiceProblem::LingerUnavailable),
        }
        if include_service && manager_reachable {
            let (enabled, active) = tokio::join!(
                self.probe(
                    "systemctl",
                    &["--user", "is-enabled", BOOT_SERVICE_UNIT_FILE]
                ),
                self.probe(
                    "systemctl",
                    &["--user", "is-active", BOOT_SERVICE_UNIT_FILE]
                ),
            );
            if !enabled.is_some_and(|enabled| {
                enabled.code == Some(0) && enabled.stdout.trim() == "enabled"
            }) {
                problems.push(BootServiceProblem::ServiceDisabled);
            }
            if !succeeded(active.as_ref()) {
                problems.push(BootServiceProblem::ServiceStopped);
            }
        }
        problems
    }

    async fn require_systemd_prerequisites(&self) -> Result<(), BootServiceError> {
        let prerequisite = |problem, cause| {
            BootServiceError::Prerequisite(BootServicePrerequisiteError { problem, cause })
        };
        let problems = self.read_systemd_problems(false).await;
        let Some(&first_problem) = problems.first() else {
            return Ok(());
        };
        // Logind reports a user without a session, whose manager is not running yet, as linger-unavailable.
        let without_session = problems.contains(&BootServiceProblem::LingerUnavailable)
            && problems.contains(&BootServiceProblem::UserManagerUnavailable);
        let linger_disabled = problems.contains(&BootServiceProblem::LingerDisabled);
        if self.root_under_sudo || (!linger_disabled && !without_session) {
            return Err(prerequisite(first_problem, None));
        }
        let uid = self.context.user_id.map(|uid| uid.to_string());
        let mut enable_args = vec!["enable-linger", "--no-ask-password"];
        enable_args.extend(uid.as_deref());
        self.run_step(
            "enabling lingering for this user",
            "loginctl",
            &enable_args,
            None,
        )
        .await
        // Without a session this also fails on hosts that do not run systemd at all.
        .map_err(|cause| {
            prerequisite(
                if linger_disabled {
                    BootServiceProblem::LingerDisabled
                } else {
                    first_problem
                },
                Some(cause.to_string()),
            )
        })?;
        // Lingering starts the user manager asynchronously.
        let mut remaining = self.read_systemd_problems(false).await;
        for _ in 0..10 {
            if !remaining.contains(&BootServiceProblem::UserManagerUnavailable) {
                break;
            }
            (self.context.sleep)(Duration::from_millis(500)).await;
            remaining = self.read_systemd_problems(false).await;
        }
        match remaining.first() {
            Some(&problem) => Err(prerequisite(problem, None)),
            None => Ok(()),
        }
    }

    /// Running means the launcher holds its lock: a task can stay running after the launcher
    /// exits, while agents it left behind hold the console host open.
    pub(super) async fn read_schtasks_problems(
        &self,
        unit: Option<&str>,
    ) -> Result<Vec<BootServiceProblem>, BootServiceError> {
        let windows_task = &self.windows_task;
        let task = self
            .probe(
                &windows_task.schtasks,
                &["/Query", "/TN", &windows_task.session.task_name, "/XML"],
            )
            .await;
        let running = service_launcher_is_running(&windows_task.launcher_lock_path(unit))
            .map_err(BootServiceError::install)?;
        let mut problems = Vec::new();
        if !task.is_some_and(|task| task.code == Some(0) && !service_task_is_disabled(&task.stdout))
        {
            problems.push(BootServiceProblem::ServiceDisabled);
        }
        if !running {
            problems.push(BootServiceProblem::ServiceStopped);
        }
        Ok(problems)
    }

    /// Task Scheduler runs its own copy of the task, so an install that starts nothing still
    /// registers the new one. A task that was disabled or absent stays stopped.
    async fn refresh_windows_task(
        &self,
        unit: &str,
        unit_path: &str,
    ) -> Result<(), BootServiceError> {
        let windows_task = &self.windows_task;
        let task_name = windows_task.session.task_name.as_str();
        let registered = self
            .probe(
                &windows_task.schtasks,
                &["/Query", "/TN", task_name, "/XML"],
            )
            .await;
        let enabled = registered
            .is_some_and(|task| task.code == Some(0) && !service_task_is_disabled(&task.stdout));
        let disabled_copy = if enabled {
            None
        } else {
            // Closed before `schtasks` reads it.
            let copy = tempfile::Builder::new()
                .prefix(".service-task-")
                .tempfile_in(dirname(unit_path))?
                .into_temp_path();
            tokio::fs::write(&copy, encode_service_task(&disabled_service_task(unit))).await?;
            Some(copy)
        };
        let xml_path = disabled_copy.as_ref().map_or_else(
            || unit_path.to_owned(),
            |copy| copy.to_string_lossy().into_owned(),
        );
        self.run_step(
            "registering the scheduled task",
            &windows_task.schtasks,
            &["/Create", "/XML", &xml_path, "/TN", task_name, "/F"],
            None,
        )
        .await?;
        Ok(())
    }

    /// Reuses the desktop marker so already released servers recognize the restart.
    pub(super) async fn mark_restart(&self) -> RestartMark {
        match write_private(&self.restart_marker, b"").await {
            Ok(()) => RestartMark(Some(self.restart_marker.clone())),
            Err(error) => {
                tracing::warn!(
                    error_kind = ?error.kind(),
                    "Could not mark the service restart to preserve its relay tunnel"
                );
                RestartMark(None)
            }
        }
    }

    async fn stop_for_restart(
        &self,
        steps: &[BootServiceStep],
        queued: bool,
    ) -> Result<(), BootServiceCommandError> {
        let mut mark = self.mark_restart().await;
        self.run_steps(steps).await?;
        if queued {
            // The outgoing server still needs to read the marker.
            mark.0 = None;
        }
        Ok(())
    }

    async fn launchd_job_state(&self) -> &'static str {
        let target = format!(
            "gui/{}/{}",
            self.context.user_id.unwrap_or_default(),
            BOOT_SERVICE_LAUNCHD_LABEL
        );
        match self.probe("launchctl", &["print", &target]).await {
            Some(output) if output.code == Some(0) => "loaded",
            // launchctl exits 113 when the service is absent from the gui domain.
            Some(output) if output.code == Some(113) => "unloaded",
            _ => "unknown",
        }
    }

    /// `bootout` from inside the launch agent kills this process before `bootstrap` runs, so a
    /// one-shot agent runs the install or reload after it exits.
    async fn hand_off_to_launch_agent(
        &self,
        program: Vec<String>,
        queued: bool,
    ) -> Result<(), BootServiceError> {
        let domain_target = format!("gui/{}", self.context.user_id.unwrap_or_default());
        let runtime_dir = join_path("darwin", &[&self.base_dir, "runtime"]);
        static NEXT_HANDOFF_ID: AtomicU32 = AtomicU32::new(0);
        let id = NEXT_HANDOFF_ID.fetch_add(1, Ordering::Relaxed);
        let id = format!("{:08x}", id.wrapping_mul(2_654_435_761));
        let label = format!("{BOOT_SERVICE_LAUNCHD_LABEL}.handoff.{id}");
        let plist_path = join_path("darwin", &[&runtime_dir, &format!(".handoff-{id}.plist")]);
        let mut arguments = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            LAUNCHD_HANDOFF_SCRIPT.to_owned(),
            "_".to_owned(),
            plist_path.clone(),
            format!("{domain_target}/{label}"),
        ];
        arguments.extend(program);
        let plist = render_launchd_handoff_plist(
            &label,
            &arguments,
            &self.home_dir,
            &self.environment_path,
            self.install_bin_dir.as_deref(),
            &self.log_path,
        );
        let mut restart_mark = if queued {
            Some(self.mark_restart().await)
        } else {
            None
        };
        let result = async {
            tokio::fs::create_dir_all(&runtime_dir).await?;
            write_private(&plist_path, plist.as_bytes()).await?;
            if let Err(error) = self
                .run_step(
                    "handing off to a one-shot launch agent",
                    "launchctl",
                    &["bootstrap", &domain_target, &plist_path],
                    None,
                )
                .await
            {
                let _ = remove_if_present(&plist_path).await;
                return Err(BootServiceError::Command(error));
            }
            Ok(())
        }
        .await;
        if result.is_ok()
            && let Some(mark) = restart_mark.as_mut()
        {
            // The outgoing server still needs to read the marker.
            mark.0 = None;
        }
        result
    }

    async fn hand_off_restart(
        &self,
        handoff: &BootServiceHandoff,
    ) -> Result<(), BootServiceCommandError> {
        self.run_steps(&handoff.prepare).await?;
        self.stop_for_restart(&handoff.restart, true).await
    }

    /// The unit is per user. Rewriting one that serves another home moves the service onto this
    /// home's data, which looks like every thread vanished.
    async fn refuse_other_base_dir(&self) -> Result<(), BootServiceError> {
        let Ok(existing_unit) = self.read_unit().await else {
            return Ok(());
        };
        match self.other_base_dir_of(&existing_unit).await {
            Some(installed_base_dir) => Err(BootServiceError::OtherBaseDir(
                BootServiceOtherBaseDirError {
                    installed_base_dir,
                    base_dir: self.base_dir.clone(),
                },
            )),
            None => Ok(()),
        }
    }

    async fn ensure_runtime_installed(&self) -> Result<(), BootServiceError> {
        let runner = self.runner.clone();
        let cli_version = self.cli_version.clone();
        let validate = move |runtime: PinnedRuntimePaths| {
            let runner = runner.clone();
            let cli_version = cli_version.clone();
            Box::pin(async move {
                let step = "verifying the pinned t3 runtime";
                let (command, mut args) = pinned_runtime_command(&runtime);
                args.push("--version".to_owned());
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let result = runner
                    .run(process_input(
                        &command,
                        &args,
                        Some(Duration::from_secs(30)),
                    ))
                    .await
                    .map_err(|_| PinnedRuntimeInstallError::new(step))?;
                if result.code == Some(0)
                    && reported_version(&result.stdout).as_deref() == Some(cli_version.as_str())
                {
                    return Ok(());
                }
                let error = match result.code {
                    Some(code) => PinnedRuntimeInstallError::with_exit_code(step, code),
                    None => PinnedRuntimeInstallError::new(step),
                };
                Err(PinnedRuntimeError::Install(PinnedRuntimeInstallError {
                    stdout_length: Some(result.stdout.encode_utf16().count()),
                    stderr_length: Some(result.stderr.encode_utf16().count()),
                    ..error
                }))
            }) as futures::future::BoxFuture<'static, Result<(), PinnedRuntimeError>>
        };
        ensure_pinned_runtime_installed(PinnedRuntimeInstallInput {
            base_dir: self.base_dir.clone(),
            version: self.cli_version.clone(),
            platform: self.platform().to_owned(),
            arch: self.context.architecture.clone(),
            release_base_url: self.release_base_url.clone(),
            require_published_release: None,
            http_client: self.context.http_client.clone(),
            runner: self.runner.clone(),
            validate: Arc::new(validate),
            on_progress: None,
            retry_delay_ms: None,
            stall_timeout_ms: None,
        })
        .await
        .map(|_| ())
        .map_err(|error| match error {
            PinnedRuntimeError::Install(error) => {
                BootServiceError::Command(BootServiceCommandError {
                    cause: Some(error.to_string()),
                    step: error.step,
                    exit_code: error.exit_code,
                    stdout_length: error.stdout_length,
                    stderr_length: error.stderr_length,
                })
            }
            error => BootServiceError::install(error),
        })
    }

    fn recovery_command(&self, installed_version: &str) -> String {
        let platform = self.platform();
        let windows = platform == "win32";
        let quote = |word: &str| {
            format!(
                "'{}'",
                word.replace('\'', if windows { "''" } else { "'\\''" })
            )
        };
        let launcher =
            quote(&runtime_paths_of(&self.base_dir, installed_version, platform).entry_path);
        let base_dir = quote(&self.base_dir);
        // PowerShell has no inline variable assignment; the launcher takes a flag.
        if windows {
            format!("& {launcher} __service-launcher --base-dir {base_dir}")
        } else {
            format!("ORTRES_HOME={base_dir} {launcher} __service-launcher")
        }
    }

    /// The part of `install` that runs under both selection locks.
    async fn write_selection(
        &self,
        manager: &BootServiceManager,
        unit_path: &str,
        allow_downgrade: bool,
        start: bool,
        handing_off: bool,
    ) -> Result<BootServicePlan, BootServiceError> {
        let currently_installed = tokio::fs::try_exists(unit_path).await?;
        let previous_state_text = tokio::fs::read_to_string(&self.state_path).await.ok();
        if let Some(previous) = &previous_state_text {
            let installed_version = service_state_active_version(previous);
            if service_state_has_pending_update(previous) {
                return Err(BootServiceError::UpdatePending(
                    BootServiceUpdatePendingError {
                        recovery_command: installed_version
                            .filter(|_| !currently_installed)
                            .map(|version| self.recovery_command(&version)),
                    },
                ));
            }
            // Read the final version after stopping the launcher; a remote update may finish after the status check.
            if let Some(installed_version) = installed_version
                && !allow_downgrade
                && compare_exact_service_versions(&self.cli_version, &installed_version) < 0
            {
                return Err(BootServiceError::DowngradeRefused(
                    BootServiceDowngradeRefusedError {
                        installed_version,
                        target_version: self.cli_version.clone(),
                    },
                ));
            }
        }
        tokio::fs::create_dir_all(dirname(unit_path)).await?;
        // Files can match the new version even when activation fails; keep that install retryable.
        write_private(
            &self.restart_pending_path,
            format!("{}\n", self.cli_version).as_bytes(),
        )
        .await?;
        let plan = self.plan_for_unit(&if currently_installed {
            self.read_unit().await?
        } else {
            String::new()
        });
        let state = ServiceState {
            protocol: SERVICE_LAUNCHER_PROTOCOL,
            active_version: self.cli_version.clone(),
            update: None,
        };
        write_durably(
            &self.state_path,
            encode_service_state_pretty(&state).as_bytes(),
        )
        .await?;
        if (!start || handing_off) && (currently_installed || previous_state_text.is_some()) {
            let written = tokio::fs::read_to_string(&self.state_path).await?;
            if service_state_active_version(&written).as_deref() != Some(self.cli_version.as_str())
            {
                return Err(BootServiceError::UpdatePending(
                    BootServiceUpdatePendingError::default(),
                ));
            }
        }
        let unit = (manager.render)(&plan)?;
        if manager.kind == BootServiceManagerKind::Schtasks {
            write_durably(unit_path, &encode_service_task(&unit)).await?;
            if !start {
                self.refresh_windows_task(&unit, unit_path).await?;
            }
        } else {
            write_durably(unit_path, unit.as_bytes()).await?;
        }
        Ok(plan)
    }

    async fn activate(&self, manager: &BootServiceManager) -> Result<(), BootServiceError> {
        self.run_steps(&manager.activate).await?;
        with_selection_lock(&self.state_path, async {
            // A concurrent deferred install may now be waiting for a newer restart.
            let selected = parse_service_state(&tokio::fs::read_to_string(&self.state_path).await?);
            if selected.is_some_and(|selected| {
                selected.active_version == self.cli_version && selected.update.is_none()
            }) {
                remove_if_present(&self.restart_pending_path).await?;
            }
            Ok(())
        })
        .await
    }

    /// Stopping the unit from inside it kills this process before the start. A transient unit
    /// runs the same install from outside, stop first, so it still serialises with a remote
    /// update the launcher may be starting.
    async fn hand_off_install(
        &self,
        allow_downgrade: bool,
    ) -> Result<BootServicePlan, BootServiceError> {
        // Transient properties reach systemd literally, unlike unit-file specifiers.
        let stdout = format!("--property=StandardOutput=append:{}", self.log_path);
        let stderr = format!("--property=StandardError=append:{}", self.log_path);
        let unit_env = format!("--setenv={SERVICE_UNIT_ENV}=");
        // systemd expands $VAR in arguments (not in the executable path).
        let base_dir = self.base_dir.replace('$', "$$");
        let mut args = vec![
            "--user",
            "--collect",
            "--quiet",
            &stdout,
            &stderr,
            &unit_env,
            &self.runtime_paths.entry_path,
            "service",
            "install",
            "--base-dir",
            &base_dir,
        ];
        if allow_downgrade {
            args.push("--allow-downgrade");
        }
        self.run_step(
            "handing the install to a transient unit",
            "systemd-run",
            &args,
            None,
        )
        .await?;
        let unit = self.read_unit().await?;
        Ok(BootServicePlan {
            handed_off: Some(true),
            ..self.plan_for_unit(&unit)
        })
    }
}

pub(super) async fn with_selection_lock<T>(
    selection_path: &str,
    operation: impl Future<Output = Result<T, BootServiceError>>,
) -> Result<T, BootServiceError> {
    let lease = SelectionLease::acquire(selection_path).await?;
    let value = operation.await?;
    lease.release()?;
    Ok(value)
}

impl BootService {
    pub async fn install(
        &self,
        options: BootServiceInstallOptions,
    ) -> Result<BootServicePlan, BootServiceError> {
        let service = &self.0;
        let allow_downgrade = options.allow_downgrade == Some(true);
        let start = options.start != Some(false);
        let mut manager = service.require_manager()?;
        if manager.kind == BootServiceManagerKind::Systemd
            && systemd_unsafe_value(&service.target().plan)
        {
            return Err(BootServiceBaseDirUnsupportedError {
                base_dir: service.base_dir.clone(),
            }
            .into());
        }
        service.refuse_other_base_dir().await?;
        tokio::fs::create_dir_all(&service.logs_dir).await?;

        if manager.kind == BootServiceManagerKind::Systemd {
            if let Err(error) = service.require_systemd_prerequisites().await {
                service.log_failure(&error).await;
                return Err(error);
            }
            // Without a session the manager was unreachable at construction, and the one lingering
            // started may use another config root than this shell's XDG_CONFIG_HOME.
            if service.target().systemd_unit_dir.is_none() {
                service.set_target(read_systemd_unit_directory(&service.runner).await);
                manager = service.require_manager()?;
                service.refuse_other_base_dir().await?;
            }
        }
        let unit_path = manager.unit_path.clone();

        service.ensure_runtime_installed().await?;
        let installed = tokio::fs::try_exists(&unit_path).await?;
        let replaces_running = installed && start;
        if replaces_running
            && service.running_inside_service
            && manager.kind == BootServiceManagerKind::Systemd
        {
            return service.hand_off_install(allow_downgrade).await;
        }
        if replaces_running
            && start
            && service.running_inside_service
            && manager.kind == BootServiceManagerKind::Launchd
            && service.launchd_job_state().await != "unloaded"
        {
            let mut program = vec![
                service.runtime_paths.entry_path.clone(),
                "service".to_owned(),
                "install".to_owned(),
                "--base-dir".to_owned(),
                service.base_dir.clone(),
            ];
            if allow_downgrade {
                program.push("--allow-downgrade".to_owned());
            }
            service.hand_off_to_launch_agent(program, false).await?;
            let unit = service.read_unit().await?;
            return Ok(BootServicePlan {
                handed_off: Some(true),
                ..service.plan_for_unit(&unit)
            });
        }
        // Task Scheduler restarts the task itself, so the files are written as for a deferred
        // restart while this launcher keeps running, then the restart is handed to the manager.
        let handoff = manager.handoff.as_ref().filter(|_| {
            replaces_running
                && service.running_inside_service
                && manager.kind == BootServiceManagerKind::Schtasks
        });
        let stopped = replaces_running && handoff.is_none();
        // Stop outside the selection lock: the launcher may be waiting to acquire it.
        if stopped {
            service.stop_for_restart(&manager.stop, false).await?;
        }

        // State first, then unit. The launcher acquires only one at a time, and a
        // failure to lock the unit must never prevent its durable update commit.
        let result = async {
            let plan = with_selection_lock(
                &service.state_path,
                with_selection_lock(
                    &unit_path,
                    service.write_selection(
                        &manager,
                        &unit_path,
                        allow_downgrade,
                        start,
                        handoff.is_some(),
                    ),
                ),
            )
            .await?;
            if let Some(handoff) = handoff {
                service.hand_off_restart(handoff).await?;
            } else if start {
                service.activate(&manager).await?;
            }
            Ok(plan)
        }
        .await;
        if result.is_err() && stopped {
            let _ = service.run_steps(&manager.restart).await;
        }
        result.map(|plan| BootServicePlan {
            handed_off: handoff.map(|_| true),
            ..plan
        })
    }

    /// Only when the unit serves this base dir: the unit name is per user, so another home's
    /// service is left alone, which resolves `Skipped`. From inside the service the restart can
    /// only be `Queued` with the service manager, since the stop ends this process.
    pub async fn restart(&self) -> Result<BootServiceRestart, BootServiceError> {
        let service = &self.0;
        let manager = service.require_manager()?;
        let installed_base_dir = service
            .read_unit()
            .await
            .ok()
            .and_then(|unit| boot_service_base_dir_of(&unit));
        let Some(installed_base_dir) = installed_base_dir else {
            return Ok(BootServiceRestart::Skipped);
        };
        if !service.is_this_home(&installed_base_dir).await {
            return Ok(BootServiceRestart::Skipped);
        }
        if service.running_inside_service
            && manager.kind == BootServiceManagerKind::Launchd
            && service.launchd_job_state().await != "unloaded"
        {
            let domain = format!("gui/{}", service.context.user_id.unwrap_or_default());
            let target = format!("{domain}/{BOOT_SERVICE_LAUNCHD_LABEL}");
            let program = vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                LAUNCHD_RELOAD_SCRIPT.to_owned(),
                "_".to_owned(),
                target,
                domain,
                manager.unit_path.clone(),
            ];
            service.hand_off_to_launch_agent(program, true).await?;
            return Ok(BootServiceRestart::Queued);
        }
        // Writes no state, and the launcher lets an update transition in flight
        // finish before the queued stop tears it down.
        if let Some(handoff) = manager
            .handoff
            .as_ref()
            .filter(|_| service.running_inside_service)
        {
            service.hand_off_restart(handoff).await?;
            return Ok(BootServiceRestart::Queued);
        }
        service.stop_for_restart(&manager.stop, false).await?;
        if let Err(error) = service.run_steps(&manager.activate).await {
            let _ = service.run_steps(&manager.restart).await;
            return Err(error.into());
        }
        remove_if_present(&service.restart_pending_path).await?;
        Ok(BootServiceRestart::Restarted)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
pub(crate) mod harness {
    use std::path::Path;
    use std::sync::Mutex;

    use tokio::sync::Notify;

    use super::super::boot_service_unit_path::{
        BootServiceContext, BootServiceHost, BootServiceInput, DESKTOP_UPDATE_RESTART_MARKER_FILE,
        make,
    };
    use super::super::default_systemd_unit_dir::join_path;
    use super::*;
    use crate::cloud::pinned_runtime::{PinnedRuntimeHttpClient, PinnedRuntimeRunner};
    use crate::cloud::service_protocol::{SERVICE_RESTART_PENDING_FILE, decode_service_unit};
    use crate::process_runner::ProcessRunInput;
    use crate::service_launcher::restore_marker_path::SqliteLock;

    pub const SCHTASKS: &str = "D:\\WinNT\\System32\\schtasks.exe";
    pub const MAC_INSTALLER_PATH: &str = "/opt/homebrew/bin:/Users/theo/.npm-global/bin:/Users/theo/.nvm/versions/node/v22.16.0/bin:/usr/bin:/bin";

    /// Task Scheduler's own copy of the task.
    pub struct FakeTask {
        pub xml: String,
        pub enabled: bool,
    }

    /// The machine the service manager commands act on. Nothing here starts a process.
    pub struct Machine {
        pub commands: Vec<String>,
        pub invocations: Vec<ProcessRunInput>,
        pub markers_at_stop: Vec<bool>,
        pub markers_at_preparation: Vec<bool>,
        pub fail_command: Option<String>,
        /// Never finishes, so the test can drop the operation while it runs.
        pub interrupt_command: Option<String>,
        pub state_after_stop: Option<String>,
        /// `None` makes `loginctl show-user` fail, as when logind does not know the user.
        pub linger: Option<String>,
        pub manager_reachable: bool,
        /// The user bus is found only through `XDG_RUNTIME_DIR`, as without a login session.
        pub bus_needs_runtime_dir: bool,
        pub linger_starts_manager: bool,
        pub enabled: bool,
        pub active: bool,
        /// systemd refuses starts until `reset-failed`, as after `StartLimitBurst` trips.
        pub start_limit_hit: bool,
        /// A Windows launcher: it holds its lock until its task ends.
        pub launcher: Option<SqliteLock>,
        pub task: Option<FakeTask>,
        /// Every `Clock.sleep`, in milliseconds; none of them waits.
        pub waited: Vec<u128>,
        pub manager_up_after_waits: Option<usize>,
        marker: String,
        state_path: String,
        manager_unit_dir: String,
    }

    impl Machine {
        fn run(&mut self, input: &ProcessRunInput) -> ProcessRunOutput {
            let args: Vec<&str> = input.args.iter().map(String::as_str).collect();
            let first = args.first().copied().unwrap_or("");
            let second = args.get(1).copied().unwrap_or("");
            let command = format!("{} {}", input.command, args.join(" "));
            let schtasks = input.command == SCHTASKS;
            let marker = Path::new(&self.marker).exists();
            let bootout = command.starts_with("launchctl bootout --wait ");
            let stop = command == "systemctl --user stop ortres.service";
            if stop
                || bootout
                || command == "systemctl --user disable --now ortres.service"
                || command == "systemctl --user restart --no-block ortres.service"
                || (schtasks && first == "/End")
            {
                self.markers_at_stop.push(marker);
            }
            if command == "systemctl --user daemon-reload" || (schtasks && first == "/Create") {
                self.markers_at_preparation.push(marker);
            }
            self.invocations.push(input.clone());
            if command == "systemctl --user reset-failed ortres.service" {
                self.start_limit_hit = false;
            }
            let restart = command.starts_with("systemctl --user restart ");
            let refused_start = self.start_limit_hit && restart;
            // `--no-block` only queues the job, so systemd reports success even when it refuses it.
            let failed = self.fail_command.as_deref() == Some(command.as_str())
                || (refused_start && command == "systemctl --user restart ortres.service");
            if !failed && command.starts_with("loginctl enable-linger --no-ask-password ") {
                self.linger = Some("yes".to_owned());
                self.manager_reachable |= self.linger_starts_manager;
            }
            let enable = command == "systemctl --user enable ortres.service";
            if !failed && enable {
                self.enabled = true;
            }
            let task_missing = schtasks && first != "/Create" && self.task.is_none();
            if schtasks && !failed {
                match first {
                    "/Create" => {
                        let xml = decode_service_unit(&std::fs::read(args[2]).unwrap());
                        self.task = Some(FakeTask {
                            enabled: !service_task_is_disabled(&xml),
                            xml,
                        });
                    }
                    "/Change" => {
                        if let Some(task) = &mut self.task {
                            task.enabled = args.contains(&"/ENABLE");
                        }
                    }
                    "/Delete" => self.task = None,
                    "/End" => self.launcher = None,
                    _ => {}
                }
            }
            if !refused_start && !failed && restart {
                self.active = true;
            }
            // The manager loads units only from its own unit directory.
            let unit_outside_manager = enable
                && !Path::new(&self.manager_unit_dir)
                    .join("ortres.service")
                    .exists();
            // A timed-out stop may still stop the service.
            if stop {
                self.active = false;
            }
            if let Some(state) = self.state_after_stop.as_ref().filter(|_| stop || bootout) {
                std::fs::write(&self.state_path, state).unwrap();
            }
            let show_user = input.command == "loginctl" && first == "show-user";
            let stdout = if input.command == "busctl" {
                serde_json::json!({
                    "type": "as",
                    "data": [
                        "/usr/lib/systemd/user",
                        format!("{}.control", self.manager_unit_dir),
                        "/run/user/501/systemd/transient",
                        self.manager_unit_dir,
                        "/etc/systemd/user",
                    ],
                })
                .to_string()
            } else if first == "--version" {
                let version = Path::new(&input.command)
                    .parent()
                    .and_then(Path::file_name)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                format!("t3 v{version}\n")
            } else if schtasks && args.contains(&"/XML") {
                match &self.task {
                    Some(task) if !task.enabled => disabled_service_task(&task.xml),
                    Some(task) => task.xml.clone(),
                    None => String::new(),
                }
            } else if show_user {
                format!("{}\n", self.linger.as_deref().unwrap_or(""))
            } else if second == "is-enabled" {
                if self.enabled {
                    "enabled\n"
                } else {
                    "disabled\n"
                }
                .to_owned()
            } else {
                String::new()
            };
            let user_bus =
                command == "systemctl --user show-environment" || input.command == "busctl";
            let has_runtime_dir = input
                .env
                .as_ref()
                .is_some_and(|env| env.contains_key("XDG_RUNTIME_DIR"));
            let code = if task_missing && args.contains(&"/HRESULT") {
                0x8007_0002_u32.cast_signed()
            } else if failed {
                1
            } else if input.command == "launchctl" && first == "print" && !self.active {
                // launchctl exits 113 when the service is absent from the gui domain.
                113
            } else {
                i32::from(
                    task_missing
                        || unit_outside_manager
                        || (user_bus
                            && (!self.manager_reachable
                                || (self.bus_needs_runtime_dir && !has_runtime_dir)))
                        || (show_user && self.linger.is_none())
                        || (second == "is-active" && !self.active)
                        || (second == "is-enabled" && !self.enabled),
                )
            };
            ProcessRunOutput {
                stdout,
                stderr: String::new(),
                code: Some(code),
                timed_out: false,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: false,
                stderr_invalid_utf8: false,
            }
        }
    }

    /// A temporary folder as the platform under test spells it. On a Windows host the Unix
    /// flows use the path without its drive, which Windows resolves on the current drive.
    pub fn temp_home(platform: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::Builder::new()
            .prefix("t3-boot-service-test-")
            .tempdir()
            .unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        let path = if cfg!(windows) && platform != "win32" {
            path[2..].replace('\\', "/")
        } else {
            path
        };
        (dir, path)
    }

    pub struct HarnessOptions<'a> {
        pub platform: &'a str,
        pub installer_path: &'a str,
        pub xdg_config_home: Option<&'a str>,
        pub manager_xdg_config_home: Option<&'a str>,
        pub install_bin_dir: Option<&'a str>,
    }

    impl Default for HarnessOptions<'_> {
        fn default() -> Self {
            Self {
                platform: "linux",
                installer_path: MAC_INSTALLER_PATH,
                xdg_config_home: None,
                manager_xdg_config_home: None,
                install_bin_dir: None,
            }
        }
    }

    #[derive(Clone)]
    pub struct ServiceOptions {
        pub path: String,
        pub version: String,
        pub base_dir: String,
        pub inside_service: bool,
        pub exec_path: String,
        pub under_sudo: bool,
        pub install_bin_dir: Option<String>,
    }

    pub struct Harness {
        _dir: tempfile::TempDir,
        pub platform: String,
        pub home: String,
        pub base_dir: String,
        pub state_path: String,
        pub marker: String,
        pub restart_pending: String,
        pub runtime: PinnedRuntimePaths,
        pub machine: Arc<Mutex<Machine>>,
        pub interrupted: Arc<Notify>,
        xdg_config_home: Option<String>,
        defaults: ServiceOptions,
    }

    impl Harness {
        pub fn new(options: HarnessOptions<'_>) -> Self {
            let platform = options.platform;
            let (dir, home) = temp_home(platform);
            let manager_config = options
                .manager_xdg_config_home
                .or(options.xdg_config_home)
                .filter(|dir| dir.starts_with('/'))
                .map_or_else(|| join_path(platform, &[&home, ".config"]), str::to_owned);
            let base_dir = join_path(platform, &[&home, ".t3"]);
            let runtime_file = |name: &str| join_path(platform, &[&base_dir, "runtime", name]);
            let state_path = runtime_file("service-state.json");
            let marker = runtime_file(DESKTOP_UPDATE_RESTART_MARKER_FILE);
            Self {
                machine: Arc::new(Mutex::new(Machine {
                    commands: Vec::new(),
                    invocations: Vec::new(),
                    markers_at_stop: Vec::new(),
                    markers_at_preparation: Vec::new(),
                    fail_command: None,
                    interrupt_command: None,
                    state_after_stop: None,
                    linger: Some("yes".to_owned()),
                    manager_reachable: true,
                    bus_needs_runtime_dir: false,
                    linger_starts_manager: true,
                    enabled: true,
                    active: true,
                    start_limit_hit: false,
                    launcher: None,
                    task: None,
                    waited: Vec::new(),
                    manager_up_after_waits: None,
                    marker: marker.clone(),
                    state_path: state_path.clone(),
                    manager_unit_dir: join_path(platform, &[&manager_config, "systemd", "user"]),
                })),
                interrupted: Arc::new(Notify::new()),
                platform: platform.to_owned(),
                restart_pending: runtime_file(SERVICE_RESTART_PENDING_FILE),
                runtime: runtime_paths_of(&base_dir, "1.2.3", platform),
                xdg_config_home: options.xdg_config_home.map(str::to_owned),
                defaults: ServiceOptions {
                    path: options.installer_path.to_owned(),
                    version: "1.2.3".to_owned(),
                    base_dir: base_dir.clone(),
                    inside_service: false,
                    exec_path: "/usr/bin/t3".to_owned(),
                    under_sudo: false,
                    install_bin_dir: options.install_bin_dir.map(str::to_owned),
                },
                _dir: dir,
                home,
                base_dir,
                state_path,
                marker,
            }
        }

        pub fn linux() -> Self {
            Self::new(HarnessOptions::default())
        }

        pub fn on(platform: &str) -> Self {
            Self::new(HarnessOptions {
                platform,
                ..HarnessOptions::default()
            })
        }

        pub fn options(&self) -> ServiceOptions {
            self.defaults.clone()
        }

        fn context(&self, options: &ServiceOptions) -> BootServiceContext {
            let mut environment = vec![
                ("HOME", self.home.clone()),
                ("USERPROFILE", self.home.clone()),
                (
                    "LOCALAPPDATA",
                    join_path(&self.platform, &[&self.home, "AppData", "Local"]),
                ),
                ("USERDOMAIN", "PC".to_owned()),
                ("windir", "D:\\WinNT".to_owned()),
                ("USERNAME", "theo".to_owned()),
            ];
            if let Some(dir) = &options.install_bin_dir {
                environment.push(("ORTRES_INSTALL_BIN_DIR", dir.clone()));
            }
            if let Some(dir) = &self.xdg_config_home {
                environment.push(("XDG_CONFIG_HOME", dir.clone()));
            }
            if !options.path.is_empty() {
                environment.push(("PATH", options.path.clone()));
            }
            if options.inside_service {
                let unit = if self.platform == "win32" {
                    "ortres-task.xml"
                } else if self.platform == "darwin" {
                    "com.ortres.service.plist"
                } else {
                    "ortres.service"
                };
                environment.push(("T3_BOOT_SERVICE_UNIT", unit.to_owned()));
            }
            if options.under_sudo {
                environment.push(("SUDO_USER", "julius".to_owned()));
            }
            let machine = self.machine.clone();
            let interrupted = self.interrupted.clone();
            let clock = self.machine.clone();
            BootServiceContext {
                executable_path: options.exec_path.clone(),
                platform: self.platform.clone(),
                architecture: "x64".to_owned(),
                user_id: Some(if options.under_sudo { 0 } else { 501 }),
                environment: environment
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), Some(value)))
                    .collect(),
                http_client: PinnedRuntimeHttpClient::new(|_, _| {
                    panic!("no release download expected")
                }),
                runner: PinnedRuntimeRunner::new(move |input| {
                    let machine = machine.clone();
                    let interrupted = interrupted.clone();
                    Box::pin(async move {
                        let output = {
                            let mut machine = machine.lock().unwrap();
                            let command = format!("{} {}", input.command, input.args.join(" "));
                            let interrupt =
                                machine.interrupt_command.as_deref() == Some(command.as_str());
                            machine.commands.push(command);
                            let output = machine.run(&input);
                            (!interrupt).then_some(output)
                        };
                        match output {
                            Some(output) => Ok(output),
                            None => {
                                interrupted.notify_one();
                                std::future::pending().await
                            }
                        }
                    })
                }),
                sleep: Arc::new(move |duration| {
                    let mut machine = clock.lock().unwrap();
                    machine.waited.push(duration.as_millis());
                    if Some(machine.waited.len()) == machine.manager_up_after_waits {
                        machine.manager_reachable = true;
                    }
                    Box::pin(std::future::ready(()))
                }),
            }
        }

        pub async fn service_with(&self, options: ServiceOptions) -> BootService {
            let paths = runtime_paths_of(&options.base_dir, &options.version, &self.platform);
            std::fs::create_dir_all(&paths.version_dir).unwrap();
            std::fs::write(&paths.entry_path, "#!/bin/sh\n").unwrap();
            std::fs::write(&paths.sentinel_path, format!("{}\n", options.version)).unwrap();
            self.service_without_runtime(options).await
        }

        pub async fn service_without_runtime(&self, options: ServiceOptions) -> BootService {
            let context = self.context(&options);
            make(
                BootServiceInput {
                    logs_dir: join_path(&self.platform, &[&options.base_dir, "userdata", "logs"]),
                    base_dir: options.base_dir,
                    cli_version: options.version,
                    host: Some(BootServiceHost {
                        exec_path: options.exec_path,
                    }),
                },
                context,
            )
            .await
        }

        pub async fn service(&self) -> BootService {
            self.service_with(self.options()).await
        }

        pub async fn version(&self, version: &str) -> BootService {
            self.service_with(ServiceOptions {
                version: version.to_owned(),
                ..self.options()
            })
            .await
        }

        pub async fn inside(&self, version: &str) -> BootService {
            self.service_with(ServiceOptions {
                version: version.to_owned(),
                inside_service: true,
                ..self.options()
            })
            .await
        }

        pub fn control<T>(&self, change: impl FnOnce(&mut Machine) -> T) -> T {
            change(&mut self.machine.lock().unwrap())
        }

        pub fn fail(&self, command: &str) {
            self.control(|machine| machine.fail_command = Some(command.to_owned()));
        }

        pub fn succeed(&self) {
            self.control(|machine| machine.fail_command = None);
        }

        pub fn commands(&self) -> Vec<String> {
            self.control(|machine| machine.commands.clone())
        }

        pub fn clear_commands(&self) {
            self.control(|machine| {
                machine.commands.clear();
                machine.invocations.clear();
            });
        }

        /// The service manager's commands, without the prerequisite probe.
        pub fn manager_commands(&self) -> Vec<String> {
            self.commands()
                .into_iter()
                .filter(|command| {
                    (command.starts_with("systemctl ") || command.starts_with("launchctl "))
                        && !command.contains("show-environment")
                })
                .collect()
        }

        pub fn timeout_of(&self, command: &str) -> Option<String> {
            self.control(|machine| {
                machine
                    .invocations
                    .iter()
                    .rfind(|input| format!("{} {}", input.command, input.args.join(" ")) == command)
                    .and_then(|input| input.timeout.clone())
            })
        }

        pub fn state(&self) -> ServiceState {
            parse_service_state(&read(&self.state_path)).unwrap()
        }

        pub fn markers_at_stop(&self) -> Vec<bool> {
            self.control(|machine| machine.markers_at_stop.clone())
        }

        pub fn markers_at_preparation(&self) -> Vec<bool> {
            self.control(|machine| machine.markers_at_preparation.clone())
        }
    }

    pub fn state_of(version: &str) -> ServiceState {
        ServiceState {
            protocol: SERVICE_LAUNCHER_PROTOCOL,
            active_version: version.to_owned(),
            update: None,
        }
    }

    pub fn read(path: &str) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    pub fn exists(path: &str) -> bool {
        Path::new(path).exists()
    }

    pub fn install_options(allow_downgrade: bool, start: bool) -> BootServiceInstallOptions {
        BootServiceInstallOptions {
            allow_downgrade: Some(allow_downgrade),
            start: Some(start),
        }
    }

    pub const DEFERRED: BootServiceInstallOptions = BootServiceInstallOptions {
        allow_downgrade: None,
        start: Some(false),
    };

    impl BootService {
        pub async fn installed(&self) -> BootServicePlan {
            self.install(BootServiceInstallOptions::default())
                .await
                .unwrap()
        }

        pub async fn refused(&self) -> BootServiceError {
            self.install(BootServiceInstallOptions::default())
                .await
                .unwrap_err()
        }

        pub async fn is_current(&self) -> bool {
            self.status().await.unwrap().current
        }

        pub async fn problems(&self) -> Vec<BootServiceProblem> {
            self.status().await.unwrap().problems.unwrap()
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;

    use super::super::default_systemd_unit_dir::join_path;
    use super::harness::*;
    use super::*;
    use crate::cloud::service_protocol::ServiceLauncherParentMessage;
    use crate::cloud::service_selection_lock::boot_epoch_seconds;
    use crate::service_launcher::launcher::{
        Launcher, LauncherSelectionOptions, ServiceChild, UpdateRequest,
    };
    use crate::service_launcher::service_log_path::{BackupSpaceProbe, ProbeFuture};
    use crate::service_launcher::{ChildRole, ServiceUnit};

    /// The launcher's server child, which stays connected and keeps what it is told.
    #[derive(Default)]
    struct RecordingChild(Mutex<Vec<ServiceLauncherParentMessage>>);

    impl ServiceChild for RecordingChild {
        fn connected(&self) -> bool {
            true
        }

        fn send(&self, message: ServiceLauncherParentMessage) -> ProbeFuture<Result<(), String>> {
            self.0.lock().unwrap().push(message);
            Box::pin(std::future::ready(Ok(())))
        }
    }

    fn problem_of(error: &BootServiceError) -> BootServiceProblem {
        match error {
            BootServiceError::Prerequisite(error) => error.problem,
            other => panic!("expected a prerequisite error, got {other:?}"),
        }
    }

    fn pending_state(protocol: u32) -> String {
        serde_json::json!({
            "protocol": protocol,
            "activeVersion": "1.2.3",
            "update": {
                "id": "u",
                "fromVersion": "1.2.3",
                "targetVersion": "1.2.4",
                "dbPath": "/tmp/state.sqlite",
                "status": "pending",
            },
        })
        .to_string()
    }

    #[tokio::test]
    async fn marks_immediate_and_deferred_restarts_without_blocking_on_a_marker_error() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        assert_eq!(h.markers_at_stop(), Vec::<bool>::new());
        assert!(!exists(&h.marker));

        h.version("1.2.4").await.installed().await;
        assert_eq!(h.markers_at_stop(), [true]);
        assert!(!exists(&h.marker));

        let next = h.version("1.2.5").await;
        next.install(DEFERRED).await.unwrap();
        assert_eq!(h.markers_at_stop(), [true]);
        assert!(!exists(&h.marker));
        next.restart().await.unwrap();
        assert_eq!(h.markers_at_stop(), [true, true]);
        assert!(!exists(&h.marker));

        h.fail("systemctl --user stop ortres.service");
        let error = next.restart().await.unwrap_err();
        assert_eq!(error.tag(), "BootServiceCommandError");
        assert_eq!(h.markers_at_stop(), [true, true, true]);
        assert!(!exists(&h.marker));

        h.succeed();
        std::fs::create_dir(&h.marker).unwrap();
        assert_eq!(next.restart().await, Ok(BootServiceRestart::Restarted));
        assert!(Path::new(&h.marker).is_dir());
    }

    #[tokio::test]
    async fn fails_before_installing_files_when_lingering_needs_an_administrator() {
        let h = Harness::linux();
        let service = h.service().await;
        let before = service.status().await.unwrap();
        h.control(|machine| machine.linger = Some("no".to_owned()));
        h.fail("loginctl enable-linger --no-ask-password 501");
        std::fs::remove_file(&h.runtime.sentinel_path).unwrap();

        let error = service.refused().await;

        assert_eq!(problem_of(&error), BootServiceProblem::LingerDisabled);
        assert!(
            error
                .to_string()
                .contains("sudo loginctl enable-linger \"$(id -un)\"")
        );
        assert!(error.to_string().contains("last login session ends"));
        assert!(!exists(&before.unit_path));
        assert!(!exists(&h.state_path));
        assert!(!h.commands().iter().any(|command| {
            command.contains("--version")
                || command.contains("daemon-reload")
                || command.contains("restart")
        }));
        assert!(read(&before.log_path).contains("[linger-disabled]"));
    }

    #[tokio::test]
    async fn detects_a_partial_install_and_preserves_the_running_service_without_permission() {
        let h = Harness::linux();
        let service = h.service().await;
        let plan = service.installed().await;
        let before = read(&h.state_path);
        let unit = read(&plan.unit_path);
        h.control(|machine| machine.linger = Some("no".to_owned()));
        h.fail("loginctl enable-linger --no-ask-password 501");

        let status = service.status().await.unwrap();
        assert!(!status.current);
        assert_eq!(
            status.problems,
            Some(vec![BootServiceProblem::LingerDisabled])
        );
        h.clear_commands();
        assert_eq!(
            service.refused().await.tag(),
            "BootServicePrerequisiteError"
        );
        assert_eq!(read(&h.state_path), before);
        assert_eq!(read(&plan.unit_path), unit);
        assert!(
            !h.commands()
                .contains(&"systemctl --user stop ortres.service".to_owned())
        );
    }

    #[tokio::test]
    async fn enables_lingering_before_installing_and_repairs_stopped_or_disabled_services() {
        let h = Harness::linux();
        let service = h.service().await;
        h.control(|machine| machine.linger = Some("no".to_owned()));
        service.installed().await;
        assert_eq!(
            h.control(|machine| machine.linger.clone()).as_deref(),
            Some("yes")
        );
        let commands = h.commands();
        let index = |command: &str| commands.iter().position(|entry| entry == command).unwrap();
        assert!(
            index("loginctl enable-linger --no-ask-password 501")
                < index("systemctl --user daemon-reload")
        );

        h.control(|machine| {
            machine.enabled = false;
            machine.active = false;
        });
        let status = service.status().await.unwrap();
        assert!(!status.current);
        assert_eq!(
            status.problems,
            Some(vec![
                BootServiceProblem::ServiceDisabled,
                BootServiceProblem::ServiceStopped
            ])
        );
        service.installed().await;
        assert!(service.is_current().await);
    }

    // regression: #29881
    #[tokio::test]
    async fn enables_lingering_to_bring_up_an_unreachable_user_manager() {
        for linger in [Some("no"), None] {
            let h = Harness::linux();
            let service = h.service().await;
            h.control(|machine| {
                machine.linger = linger.map(str::to_owned);
                machine.manager_reachable = false;
            });
            service.installed().await;
            assert!(
                h.commands()
                    .contains(&"loginctl enable-linger --no-ask-password 501".to_owned())
            );
            assert!(service.is_current().await);
        }
    }

    #[tokio::test]
    async fn does_not_reach_a_running_root_user_manager_under_sudo() {
        let h = Harness::linux();
        h.control(|machine| machine.bus_needs_runtime_dir = true);
        let service = h
            .service_with(ServiceOptions {
                under_sudo: true,
                ..h.options()
            })
            .await;
        assert_eq!(
            problem_of(&service.refused().await),
            BootServiceProblem::UserManagerUnavailable
        );
        assert!(
            !h.commands()
                .contains(&"systemctl --user enable ortres.service".to_owned())
        );
    }

    #[tokio::test]
    async fn does_not_enable_lingering_for_root_under_sudo() {
        let h = Harness::linux();
        h.control(|machine| {
            machine.linger = None;
            machine.manager_reachable = false;
        });
        let service = h
            .service_with(ServiceOptions {
                under_sudo: true,
                ..h.options()
            })
            .await;
        assert_eq!(
            problem_of(&service.refused().await),
            BootServiceProblem::UserManagerUnavailable
        );
        assert!(
            !h.commands()
                .iter()
                .any(|command| command.contains("enable-linger"))
        );
    }

    // regression: #29881
    #[tokio::test]
    async fn installs_into_the_unit_directory_of_the_user_manager_that_lingering_starts() {
        let (_shell, shell_config_home) = temp_home("linux");
        let h = Harness::new(HarnessOptions {
            xdg_config_home: Some(&shell_config_home),
            manager_xdg_config_home: Some(""),
            ..HarnessOptions::default()
        });
        h.control(|machine| {
            machine.linger = Some("no".to_owned());
            machine.manager_reachable = false;
        });
        let service = h.service().await;

        let plan = service.installed().await;

        let unit_path = format!("{}/.config/systemd/user/ortres.service", h.home);
        assert_eq!(plan.unit_path, unit_path);
        let status = service.status().await.unwrap();
        assert!(status.current);
        assert_eq!(status.unit_path, unit_path);
    }

    // regression: #29881
    #[tokio::test]
    async fn waits_a_bounded_time_for_the_user_manager_lingering_starts() {
        for (up_after_pauses, pauses) in [(Some(3), 3), (None, 10)] {
            let h = Harness::linux();
            let service = h.service().await;
            let unit_path = service.status().await.unwrap().unit_path;
            h.control(|machine| {
                machine.linger = Some("no".to_owned());
                machine.manager_reachable = false;
                machine.linger_starts_manager = false;
                machine.manager_up_after_waits = up_after_pauses;
            });

            let result = service.install(BootServiceInstallOptions::default()).await;

            assert_eq!(
                h.control(|machine| machine.waited.clone()),
                vec![500; pauses]
            );
            if up_after_pauses.is_none() {
                assert_eq!(
                    problem_of(&result.unwrap_err()),
                    BootServiceProblem::UserManagerUnavailable
                );
                assert!(!exists(&unit_path));
            } else {
                result.unwrap();
                assert!(service.is_current().await);
            }
        }
    }

    // regression: #29881
    #[tokio::test]
    async fn points_systemd_user_commands_at_the_users_runtime_directory_when_none_is_set() {
        let h = Harness::linux();
        h.service().await.installed().await;
        h.inside("1.2.4")
            .await
            .install(install_options(true, true))
            .await
            .unwrap();
        h.control(|machine| {
            for command in ["systemctl", "busctl", "systemd-run", "loginctl"] {
                let calls: Vec<_> = machine
                    .invocations
                    .iter()
                    .filter(|input| input.command == command)
                    .collect();
                assert!(!calls.is_empty(), "{command}");
                for call in calls {
                    assert_eq!(
                        call.env
                            .as_ref()
                            .and_then(|env| env.get("XDG_RUNTIME_DIR"))
                            .map(String::as_str),
                        Some("/run/user/501"),
                        "{command} {:?}",
                        call.args
                    );
                }
            }
        });
    }

    #[tokio::test]
    async fn reports_failed_prerequisite_probes_without_installing() {
        for (command, problem) in [
            (
                "systemctl --user show-environment",
                BootServiceProblem::UserManagerUnavailable,
            ),
            (
                "loginctl show-user 501 --property=Linger --value",
                BootServiceProblem::LingerUnavailable,
            ),
        ] {
            let h = Harness::linux();
            let service = h.service().await;
            h.fail(command);
            assert_eq!(problem_of(&service.refused().await), problem);
            assert!(!exists(&h.state_path));
        }
    }

    #[tokio::test]
    async fn preserves_the_custom_install_bin_directory_in_the_installed_service() {
        for platform in ["linux", "darwin"] {
            let install_bin_dir = "/custom/T3\t& <100%>/\"quoted\"\\bin";
            let h = Harness::new(HarnessOptions {
                platform,
                installer_path: "",
                install_bin_dir: Some(install_bin_dir),
                ..HarnessOptions::default()
            });
            let service = h.service().await;
            let with_dir = |version: &str, dir: Option<&str>| {
                h.service_with(ServiceOptions {
                    version: version.to_owned(),
                    install_bin_dir: dir.map(str::to_owned),
                    ..h.options()
                })
            };
            let plan = service.installed().await;
            let unit = read(&plan.unit_path);
            assert!(unit.contains(if platform == "linux" {
                "Environment=ORTRES_INSTALL_BIN_DIR=\"/custom/T3\t& <100%%>/\\\"quoted\\\"\\\\bin\""
            } else {
                "<key>ORTRES_INSTALL_BIN_DIR</key>\n    <string>/custom/T3\t&amp; &lt;100%&gt;/\"quoted\"\\bin</string>"
            }));
            assert!(service.is_current().await);

            let ordinary_cli = with_dir("1.2.3", None).await;
            assert!(ordinary_cli.is_current().await);
            assert_eq!(
                ordinary_cli.installed().await.install_bin_dir.as_deref(),
                Some(install_bin_dir)
            );
            assert_eq!(read(&plan.unit_path), unit);

            let updated_cli = with_dir("1.2.4", None).await;
            let updated = updated_cli.install(DEFERRED).await.unwrap();
            assert_eq!(updated.install_bin_dir.as_deref(), Some(install_bin_dir));
            assert_eq!(read(&plan.unit_path), unit.replace("1.2.3", "1.2.4"));

            let replacement_cli = with_dir("1.2.4", Some("/replacement/bin")).await;
            assert!(!replacement_cli.is_current().await);
            assert_eq!(
                replacement_cli.installed().await.install_bin_dir.as_deref(),
                Some("/replacement/bin")
            );
            let later_cli = with_dir("1.2.4", Some("")).await;
            assert!(later_cli.is_current().await);
            assert_eq!(
                later_cli.installed().await.install_bin_dir.as_deref(),
                Some("/replacement/bin")
            );
        }
    }

    #[tokio::test]
    async fn preserves_a_newer_version_that_finishes_updating_during_stop() {
        for platform in ["linux", "darwin"] {
            let h = Harness::on(platform);
            let service = h.service().await;
            let plan = service.installed().await;
            let unit = read(&plan.unit_path);
            let state = format!(
                r#"{{"protocol":{},"activeVersion":"1.2.4"}}"#,
                SERVICE_LAUNCHER_PROTOCOL + 1
            );
            h.control(|machine| machine.state_after_stop = Some(state.clone()));
            h.clear_commands();

            assert_eq!(
                service.refused().await,
                BootServiceError::DowngradeRefused(BootServiceDowngradeRefusedError {
                    installed_version: "1.2.4".to_owned(),
                    target_version: "1.2.3".to_owned(),
                })
            );
            assert_eq!(read(&h.state_path), state);
            assert_eq!(read(&plan.unit_path), unit);
            let expected = if platform == "linux" {
                vec![
                    "systemctl --user stop ortres.service".to_owned(),
                    "systemctl --user reset-failed ortres.service".to_owned(),
                    "systemctl --user restart ortres.service".to_owned(),
                ]
            } else {
                vec![
                    "launchctl bootout --wait gui/501/com.ortres.service".to_owned(),
                    format!("launchctl bootstrap gui/501 {}", plan.unit_path),
                ]
            };
            assert_eq!(h.manager_commands(), expected);
        }
    }

    // regression: #5302 prevent accidental service downgrades
    #[tokio::test]
    async fn allows_an_explicit_downgrade() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        std::fs::write(
            &h.state_path,
            format!(r#"{{"protocol":{SERVICE_LAUNCHER_PROTOCOL},"activeVersion":"1.2.4"}}"#),
        )
        .unwrap();
        service.install(install_options(true, true)).await.unwrap();
        assert_eq!(h.state().active_version, "1.2.3");
        assert!(service.is_current().await);
    }

    #[tokio::test]
    async fn repairs_versions_with_equal_semver_precedence_without_an_override() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        std::fs::write(
            &h.state_path,
            format!(
                r#"{{"protocol":{SERVICE_LAUNCHER_PROTOCOL},"activeVersion":"1.2.3+previous-build"}}"#
            ),
        )
        .unwrap();
        service.installed().await;
        assert!(service.is_current().await);
    }

    #[tokio::test]
    async fn a_deferred_install_rewrites_files_preserves_service_env_and_marks_a_restart_pending() {
        for platform in ["linux", "darwin"] {
            let h = Harness::on(platform);
            let service = h.service().await;
            let env_path = join_path(platform, &[&h.base_dir, "service.env"]);
            let env = "# user configuration\r\nORTRES_TOKEN=\"literal $HOME # token\"";
            std::fs::write(&env_path, env).unwrap();
            service.installed().await;
            assert_eq!(read(&env_path), env);
            service.installed().await;
            assert_eq!(read(&env_path), env);
            h.clear_commands();

            let newer = h.version("1.2.4").await;
            let plan = newer.install(DEFERRED).await.unwrap();
            assert_eq!(read(&env_path), env);
            assert_eq!(h.state(), state_of("1.2.4"));
            assert!(read(&plan.unit_path).contains("versions/1.2.4/t3"));
            assert_eq!(h.manager_commands(), Vec::<String>::new());
            let status = newer.status().await.unwrap();
            assert!(!status.current);
            assert!(
                status
                    .problems
                    .unwrap()
                    .contains(&BootServiceProblem::RestartPending)
            );

            assert_eq!(newer.restart().await, Ok(BootServiceRestart::Restarted));
            assert!(
                !newer
                    .problems()
                    .await
                    .contains(&BootServiceProblem::RestartPending)
            );
            assert!(newer.is_current().await);

            let latest = h.version("1.2.5").await;
            latest.install(install_options(false, true)).await.unwrap();
            assert_eq!(h.state(), state_of("1.2.5"));
            assert!(read(&plan.unit_path).contains("versions/1.2.5/t3"));
            assert!(latest.is_current().await);
            assert!(!exists(&h.restart_pending));
        }
    }

    fn exited_process_id() -> u32 {
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "exit"]);
            command
        } else {
            std::process::Command::new("true")
        };
        let mut child = command.spawn().unwrap();
        child.wait().unwrap();
        child.id()
    }

    /// The TS case drives the real launcher from another process; here its unit write is made
    /// by hand under the same lease.
    #[tokio::test]
    async fn serializes_a_local_install_with_a_launcher_reconciling_an_older_unit_snapshot() {
        let h = Harness::linux();
        let plan = h.service().await.installed().await;
        let current = read(&plan.unit_path);
        let older = current.replace("versions/1.2.3/t3", "versions/1.2.2/t3");
        assert_ne!(older, current);
        std::fs::write(&plan.unit_path, older).unwrap();
        std::fs::write(
            &h.state_path,
            serde_json::json!({
                "protocol": SERVICE_LAUNCHER_PROTOCOL,
                "activeVersion": "1.2.3",
                "update": {
                    "id": "committed",
                    "fromVersion": "1.2.2",
                    "targetVersion": "1.2.3",
                    "status": "committed",
                },
            })
            .to_string(),
        )
        .unwrap();
        let database_path = Path::new(&h.base_dir).join("state.sqlite");
        std::fs::write(&database_path, "database").unwrap();
        let newer = h.version("1.2.4").await;
        h.version("1.2.5").await;
        // The harness names the program for Linux; the launcher looks for this host's name.
        let target = Path::new(&h.base_dir).join("runtime/versions/1.2.5");
        std::fs::write(
            target.join(format!("t3{}", std::env::consts::EXE_SUFFIX)),
            "#!/bin/sh\n",
        )
        .unwrap();

        let reloads = Arc::new(AtomicUsize::new(0));
        let reloaded = reloads.clone();
        let launcher = Launcher::new(
            &h.base_dir,
            h.state(),
            LauncherSelectionOptions {
                backup_space_probe: BackupSpaceProbe {
                    read_free_bytes: Some(Arc::new(|_| Box::pin(std::future::ready(Ok(u64::MAX))))),
                    can_clone: None,
                },
                service_unit: Some(ServiceUnit {
                    path: plan.unit_path.clone(),
                    reload: Arc::new(move || {
                        reloaded.fetch_add(1, Ordering::SeqCst);
                        Box::pin(std::future::ready(()))
                    }),
                }),
            },
        );
        let (snapshot, snapshotted) = tokio::sync::oneshot::channel();
        let (resume, resumed) = tokio::sync::oneshot::channel::<()>();
        let reconciling = tokio::spawn(async move {
            launcher
                .repoint_service_unit_read_by("1.2.3", |path| async move {
                    let contents = tokio::fs::read(path).await;
                    snapshot.send(()).unwrap();
                    resumed.await.unwrap();
                    contents
                })
                .await;
            launcher
        });
        snapshotted.await.unwrap();
        let installing = tokio::spawn({
            let newer = newer.clone();
            async move { newer.install(DEFERRED).await }
        });
        // The contending installer leaves its candidate lease next to the held one.
        let contended = || {
            let prefix = "ortres.service.selection-lock.";
            std::fs::read_dir(dirname(&plan.unit_path))
                .unwrap()
                .any(|entry| {
                    let name = entry.unwrap().file_name();
                    name.to_string_lossy().starts_with(prefix)
                })
        };
        // An installer that ignored the lease would finish here, and the stale snapshot would win.
        while !contended() && !installing.is_finished() {
            tokio::task::yield_now().await;
        }
        resume.send(()).unwrap();
        let mut launcher = reconciling.await.unwrap();
        assert_eq!(reloads.load(Ordering::SeqCst), 1);
        installing.await.unwrap().unwrap();

        let server = RecordingChild::default();
        let accepted = launcher
            .handle_update_request(
                ChildRole::Active,
                "1.2.3",
                &server,
                UpdateRequest {
                    target_version: "1.2.5",
                    db_path: database_path.to_str().unwrap(),
                },
            )
            .await
            .unwrap();
        assert_eq!(accepted, None);
        let answers = server.0.lock().unwrap().clone();
        let [ServiceLauncherParentMessage::UpdateRejected { reason }] = answers.as_slice() else {
            panic!("expected one rejection, got {answers:?}");
        };
        assert!(reason.contains("Service selection changed"), "{reason}");
        assert_eq!(h.state(), state_of("1.2.4"));
        assert!(read(&plan.unit_path).contains("versions/1.2.4/t3"));
        assert_eq!(read(&h.restart_pending), "1.2.4\n");

        // The next installer reclaims a dead owner and releases its own lease.
        let lock = format!("{}.selection-lock", plan.unit_path);
        let boot =
            boot_epoch_seconds().map_or_else(|| "unknown".to_owned(), |boot| boot.to_string());
        std::fs::create_dir(&lock).unwrap();
        std::fs::write(
            format!(
                "{lock}/{}.{boot}.00000000-0000-4000-8000-000000000000",
                exited_process_id()
            ),
            "",
        )
        .unwrap();
        newer.install(DEFERRED).await.unwrap();
        assert!(!exists(&lock));
    }

    #[tokio::test]
    async fn a_deferred_install_keeps_the_marker_when_a_later_write_fails() {
        let h = Harness::linux();
        let service = h.service().await;
        let unit_path = service.installed().await.unit_path;
        let newer = h.version("1.2.4").await;
        std::fs::remove_file(&unit_path).unwrap();
        std::fs::create_dir(&unit_path).unwrap();
        std::fs::write(format!("{unit_path}/occupied"), "").unwrap();

        let error = newer.install(DEFERRED).await.unwrap_err();
        assert_eq!(error.tag(), "BootServiceInstallError");
        assert!(exists(&h.restart_pending));
    }

    #[tokio::test]
    async fn a_deferred_install_refuses_while_a_remote_update_is_pending() {
        let h = Harness::linux();
        let service = h.service().await;
        let unit_path = service.installed().await.unit_path;
        let pending = pending_state(SERVICE_LAUNCHER_PROTOCOL);
        std::fs::write(&h.state_path, &pending).unwrap();

        assert_eq!(
            service.install(DEFERRED).await,
            Err(BootServiceError::UpdatePending(
                BootServiceUpdatePendingError::default()
            ))
        );
        assert_eq!(read(&h.state_path), pending);
        std::fs::remove_file(unit_path).unwrap();
        assert_eq!(
            service.install(DEFERRED).await,
            Err(BootServiceError::UpdatePending(
                BootServiceUpdatePendingError {
                    recovery_command: Some(format!(
                        "ORTRES_HOME='{}' '{}' __service-launcher",
                        h.base_dir, h.runtime.entry_path
                    )),
                }
            ))
        );
        assert_eq!(read(&h.state_path), pending);
    }

    #[tokio::test]
    async fn restart_and_install_leave_a_service_that_serves_another_home_alone() {
        let h = Harness::linux();
        let plan = h.service().await.installed().await;
        let unit = read(&plan.unit_path);
        let (_other, other_home) = temp_home("linux");

        let other = h
            .service_with(ServiceOptions {
                base_dir: format!("{other_home}/.t3"),
                ..h.options()
            })
            .await;
        h.clear_commands();
        assert_eq!(other.restart().await, Ok(BootServiceRestart::Skipped));
        let refused = other.refused().await;
        assert_eq!(refused.tag(), "BootServiceOtherBaseDirError");
        // The CLI prints a user message without a stack trace.
        assert_eq!(refused.user_message(), Some(refused.to_string()));
        assert_eq!(read(&plan.unit_path), unit);
        assert_eq!(h.commands(), Vec::<String>::new());
        assert_eq!(
            other.status().await.unwrap().other_base_dir,
            Some(h.base_dir.clone())
        );

        // The refusal needs no runtime, and Windows hosts cannot create this folder.
        let quoted = h
            .service_without_runtime(ServiceOptions {
                base_dir: format!("{other_home}/T3 \"Data\""),
                ..h.options()
            })
            .await;
        h.clear_commands();
        let unloadable = quoted.refused().await;
        assert_eq!(unloadable.tag(), "BootServiceBaseDirUnsupportedError");
        assert_eq!(unloadable.user_message(), Some(unloadable.to_string()));
        assert_eq!(read(&plan.unit_path), unit);
        assert_eq!(h.commands(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn hands_the_whole_install_to_systemd_without_changing_the_running_service() {
        let h = Harness::linux();
        let (_dir, home) = temp_home("linux");
        let base_dir = format!("{home}/T3 Data 100%/${{UNSET}}/$literal");
        let options = ServiceOptions {
            base_dir: base_dir.clone(),
            ..h.options()
        };
        let plan = h.service_with(options.clone()).await.installed().await;
        let state_path = format!("{base_dir}/runtime/service-state.json");
        let state = read(&state_path);
        let unit = read(&plan.unit_path);
        let inside = h
            .service_with(ServiceOptions {
                version: "1.2.4".to_owned(),
                inside_service: true,
                ..options
            })
            .await;
        h.clear_commands();

        let result = inside.install(install_options(true, true)).await.unwrap();

        let stop = "systemctl --user stop ortres.service".to_owned();
        assert_eq!(read(&state_path), state);
        assert_eq!(read(&plan.unit_path), unit);
        assert!(!h.commands().contains(&stop));
        assert_eq!(result.handed_off, Some(true));
        assert_eq!(result.log_path, plan.log_path);
        let handoffs: Vec<Vec<String>> = h.control(|machine| {
            machine
                .invocations
                .iter()
                .filter(|input| input.command == "systemd-run")
                .map(|input| input.args.clone())
                .collect()
        });
        let expected = vec![
            "--user".to_owned(),
            "--collect".to_owned(),
            "--quiet".to_owned(),
            format!("--property=StandardOutput=append:{}", plan.log_path),
            format!("--property=StandardError=append:{}", plan.log_path),
            "--setenv=T3_BOOT_SERVICE_UNIT=".to_owned(),
            runtime_paths_of(&base_dir, "1.2.4", "linux").entry_path,
            "service".to_owned(),
            "install".to_owned(),
            "--base-dir".to_owned(),
            format!("{home}/T3 Data 100%/$${{UNSET}}/$$literal"),
            "--allow-downgrade".to_owned(),
        ];
        assert_eq!(handoffs, vec![expected.clone()]);

        h.fail(&format!("systemd-run {}", expected.join(" ")));
        match inside.install(install_options(true, true)).await {
            Err(BootServiceError::Command(error)) => assert_eq!(error.exit_code, Some(1)),
            other => panic!("expected a command error, got {other:?}"),
        }
        assert_eq!(read(&state_path), state);
        assert_eq!(read(&plan.unit_path), unit);
        assert!(h.control(|machine| machine.active));
        assert!(!h.commands().contains(&stop));
    }

    #[tokio::test]
    async fn queues_an_in_service_restart_without_stopping_the_caller_even_on_handoff_failure() {
        let h = Harness::linux();
        h.service().await.installed().await;
        let state = read(&h.state_path);
        std::fs::write(&h.restart_pending, "1.2.3\n").unwrap();
        let inside = h.inside("1.2.3").await;
        h.clear_commands();
        h.fail("systemctl --user daemon-reload");

        match inside.restart().await {
            Err(BootServiceError::Command(error)) => assert_eq!(error.exit_code, Some(1)),
            other => panic!("expected a command error, got {other:?}"),
        }
        assert_eq!(h.commands(), ["systemctl --user daemon-reload"]);
        assert!(h.control(|machine| machine.active));
        assert!(!exists(&h.marker));
        assert_eq!(h.markers_at_preparation().last(), Some(&false));
        assert_eq!(h.markers_at_stop(), Vec::<bool>::new());

        let queue_command = "systemctl --user restart --no-block ortres.service";
        h.fail(queue_command);
        assert_eq!(
            inside.restart().await.unwrap_err().tag(),
            "BootServiceCommandError"
        );
        assert_eq!(h.markers_at_stop(), [true]);
        assert!(!exists(&h.marker));

        h.succeed();
        h.control(|machine| machine.interrupt_command = Some(queue_command.to_owned()));
        tokio::select! {
            result = inside.restart() => panic!("expected an interrupted restart, got {result:?}"),
            () = h.interrupted.notified() => {}
        }
        assert_eq!(h.markers_at_stop(), [true, true]);
        assert!(!exists(&h.marker));
        h.control(|machine| machine.interrupt_command = None);

        h.clear_commands();
        assert_eq!(inside.restart().await, Ok(BootServiceRestart::Queued));
        let restore_oomd = format!(
            "/bin/sh -c {}",
            crate::cloud::user_manager_oom::RESTORE_OOMD_WATCH_SCRIPT
        );
        assert_eq!(
            h.commands(),
            [
                "systemctl --user daemon-reload",
                restore_oomd.as_str(),
                "systemctl --user enable ortres.service",
                "systemctl --user reset-failed ortres.service",
                queue_command,
            ]
        );
        assert_eq!(h.markers_at_stop(), [true, true, true]);
        assert!(!h.markers_at_preparation().contains(&true));
        assert!(exists(&h.marker));
        assert_eq!(read(&h.state_path), state);
        assert_eq!(read(&h.restart_pending), "1.2.3\n");
    }

    // regression: #36319
    #[tokio::test]
    async fn starts_a_service_whose_systemd_start_limit_tripped_after_repairing_it() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        let trip = || {
            h.control(|machine| {
                machine.active = false;
                machine.start_limit_hit = true;
            });
        };
        trip();
        service.installed().await;
        assert!(h.control(|machine| machine.active));

        trip();
        let inside = h.inside("1.2.3").await;
        assert_eq!(inside.restart().await, Ok(BootServiceRestart::Queued));
        assert!(h.control(|machine| machine.active));
    }

    #[tokio::test]
    async fn restarts_an_installed_service_when_repair_fails() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        h.clear_commands();
        h.fail("systemctl --user daemon-reload");

        assert_eq!(service.refused().await.tag(), "BootServiceCommandError");
        assert_eq!(
            h.manager_commands(),
            [
                "systemctl --user stop ortres.service",
                "systemctl --user daemon-reload",
                "systemctl --user reset-failed ortres.service",
                "systemctl --user restart ortres.service",
            ]
        );
    }

    #[tokio::test]
    async fn restarts_without_overwriting_a_pending_remote_update() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        let pending = serde_json::json!({
            "protocol": SERVICE_LAUNCHER_PROTOCOL - 1,
            "activeVersion": "1.2.3",
            "update": {
                "id": "remote-update",
                "fromVersion": "1.2.3",
                "targetVersion": "1.2.4",
                "status": "pending",
            },
        })
        .to_string();
        std::fs::write(&h.state_path, pending).unwrap();
        for allow_downgrade in [false, true] {
            h.clear_commands();
            let error = service
                .install(install_options(allow_downgrade, true))
                .await
                .unwrap_err();
            assert_eq!(error.tag(), "BootServiceUpdatePendingError");
            assert!(service_state_has_pending_update(&read(&h.state_path)));
            assert_eq!(
                h.manager_commands(),
                [
                    "systemctl --user stop ortres.service",
                    "systemctl --user reset-failed ortres.service",
                    "systemctl --user restart ortres.service",
                ]
            );
        }
    }

    #[tokio::test]
    async fn hands_an_in_service_install_and_restart_to_a_one_shot_launch_agent_on_macos() {
        let h = Harness::on("darwin");
        let plan = h.service().await.installed().await;
        let state = read(&h.state_path);
        let unit = read(&plan.unit_path);
        let inside = h.inside("1.2.4").await;
        let bootstraps = |h: &Harness| -> Vec<String> {
            h.commands()
                .into_iter()
                .filter(|command| command.starts_with("launchctl bootstrap "))
                .collect()
        };
        h.clear_commands();

        let result = inside.install(install_options(true, true)).await.unwrap();

        assert_eq!(result.handed_off, Some(true));
        assert_eq!(result.log_path, plan.log_path);
        assert_eq!(read(&h.state_path), state);
        assert_eq!(read(&plan.unit_path), unit);
        assert!(h.control(|machine| machine.active));
        assert!(
            !h.commands()
                .iter()
                .any(|command| command.starts_with("launchctl bootout"))
        );
        let commands = bootstraps(&h);
        assert_eq!(commands.len(), 1);
        let prefix = "launchctl bootstrap gui/501 ";
        let plist_path = commands[0].strip_prefix(prefix).unwrap().to_owned();
        assert!(plist_path.contains("/runtime/.handoff-"), "{plist_path}");
        let plist = read(&plist_path);
        assert!(plist.contains("com.ortres.service.handoff."));
        assert!(plist.contains("<key>KeepAlive</key>\n  <false/>"));
        assert!(plist.contains("<string>service</string>"));
        assert!(plist.contains("<string>install</string>"));
        assert!(plist.contains("<string>--base-dir</string>"));
        assert!(plist.contains("<string>--allow-downgrade</string>"));
        assert!(std::fs::read_to_string(&plist_path).is_ok());

        h.clear_commands();
        assert_eq!(inside.restart().await, Ok(BootServiceRestart::Queued));
        assert!(exists(&h.marker));
        let commands = bootstraps(&h);
        assert_eq!(commands.len(), 1);
        let plist_path = commands[0].strip_prefix(prefix).unwrap();
        let plist = read(plist_path);
        assert!(plist.contains("<string>gui/501/com.ortres.service</string>"));
        assert!(plist.contains(&format!("<string>{}</string>", plan.unit_path)));
        assert!(plist.contains("launchctl bootout --wait"));

        h.clear_commands();
        h.fail(&commands[0]);
        assert_eq!(
            inside.restart().await.unwrap_err().tag(),
            "BootServiceCommandError"
        );
        assert!(!exists(&h.marker));
        assert!(
            !h.commands()
                .iter()
                .any(|command| command.starts_with("launchctl bootout"))
        );
    }

    #[tokio::test]
    async fn hands_an_in_service_install_and_restart_to_task_scheduler_on_windows() {
        let h = Harness::on("win32");
        let plan = h.service().await.installed().await;
        let inside = h.inside("1.2.4").await;
        let handoff = [
            format!(
                "{SCHTASKS} /Create /XML {} /TN ortres-PC-theo /F",
                plan.unit_path
            ),
            format!("{SCHTASKS} /End /TN ortres-PC-theo"),
            format!("{SCHTASKS} /Run /TN ortres-PC-theo"),
        ];
        h.clear_commands();

        let result = inside.installed().await;
        assert_eq!(result.handed_off, Some(true));
        assert_eq!(result.log_path, plan.log_path);
        let task_commands: Vec<String> = h
            .commands()
            .into_iter()
            .filter(|command| command.starts_with(&format!("{SCHTASKS} ")))
            .collect();
        assert_eq!(task_commands, handoff);
        assert_eq!(h.state().active_version, "1.2.4");
        assert_eq!(read(&h.restart_pending), "1.2.4\n");
        assert_eq!(h.markers_at_stop(), [true]);
        assert!(exists(&h.marker));
        std::fs::remove_file(&h.marker).unwrap();

        h.clear_commands();
        assert_eq!(inside.restart().await, Ok(BootServiceRestart::Queued));
        assert_eq!(h.commands(), handoff);
        assert_eq!(h.markers_at_stop(), [true, true]);
        assert!(exists(&h.marker));
        std::fs::remove_file(&h.marker).unwrap();

        assert!(!h.markers_at_preparation().contains(&true));
        h.fail(&handoff[0]);
        assert_eq!(
            inside.restart().await.unwrap_err().tag(),
            "BootServiceCommandError"
        );
        assert!(!exists(&h.marker));
        assert_eq!(h.markers_at_preparation().last(), Some(&false));
        assert_eq!(h.markers_at_stop(), [true, true]);
    }

    // regression: #8173 keep provider CLIs available in the macOS service
    #[tokio::test]
    async fn builds_a_launch_agent_search_path_from_the_installers() {
        for (installer_path, expected) in [
            // Reconstructed when the installer has no PATH.
            (
                "",
                "/usr/bin:/opt/homebrew/bin:/usr/local/bin:/bin:/usr/sbin:/sbin",
            ),
            // Missing provider directories are added to a minimal one.
            (
                "/usr/bin:/bin",
                "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin:/usr/sbin:/sbin",
            ),
            // A directory that a plist cannot represent is dropped.
            (
                "/opt/homebrew/bin:/Users/theo/\u{1}invalid:/usr/bin",
                "/opt/homebrew/bin:/usr/bin:/usr/local/bin:/bin:/usr/sbin:/sbin",
            ),
        ] {
            let h = Harness::new(HarnessOptions {
                platform: "darwin",
                installer_path,
                ..HarnessOptions::default()
            });
            let service = h.service().await;
            let plist = read(&service.installed().await.unit_path);
            assert!(plist.contains(&format!(
                "    <key>PATH</key>\n    <string>{expected}</string>"
            )));
            assert!(!plist.contains('\u{1}'));
            assert!(service.is_current().await);
        }
    }

    // regression: #17532
    #[tokio::test]
    async fn puts_the_runtime_an_update_installs_on_the_launch_agent_path() {
        let h = Harness::on("darwin");
        let previous = &h.runtime.version_dir;
        let installed = runtime_paths_of(&h.base_dir, "1.2.4", "darwin").version_dir;
        // The 1.2.3 CLI, or the 1.2.3 service's own PATH, installs 1.2.4.
        let updated = h
            .service_with(ServiceOptions {
                path: format!("/usr/bin:{previous}:/bin"),
                version: "1.2.4".to_owned(),
                exec_path: h.runtime.entry_path.clone(),
                ..h.options()
            })
            .await;
        let plan = updated.installed().await;
        assert!(read(&plan.unit_path).contains(&format!(
            "    <key>PATH</key>\n    <string>/usr/bin:{installed}:/bin:/opt/homebrew/bin:/usr/local/bin:/usr/sbin:/sbin</string>"
        )));
    }

    #[tokio::test]
    async fn ignores_a_bootout_for_an_agent_that_is_not_loaded() {
        let h = Harness::on("darwin");
        let service = h.service().await;
        service.installed().await;
        h.fail("launchctl bootout --wait gui/501/com.ortres.service");
        service.installed().await;
        assert!(service.is_current().await);
    }

    #[tokio::test]
    async fn keeps_failed_launch_agent_installs_pending_until_activation_succeeds() {
        let h = Harness::on("darwin");
        let service = h.service().await;
        let plan = service.installed().await;
        let bootstrap = format!("launchctl bootstrap gui/501 {}", plan.unit_path);
        h.fail(&bootstrap);

        assert_eq!(service.refused().await.tag(), "BootServiceCommandError");
        let status = service.status().await.unwrap();
        assert!(!status.current);
        assert_eq!(
            status.problems,
            Some(vec![BootServiceProblem::RestartPending])
        );
        assert_eq!(read(&h.restart_pending), "1.2.3\n");

        h.succeed();
        h.clear_commands();
        service.installed().await;
        assert!(h.commands().contains(&bootstrap));
        assert!(!exists(&h.restart_pending));
        assert!(service.is_current().await);
    }

    #[test]
    fn reads_the_version_at_the_end_of_the_output() {
        assert_eq!(reported_version("t3 v1.2.3\n").as_deref(), Some("1.2.3"));
        assert_eq!(reported_version("t3 v1.2.3 (dev)\n"), None);
    }
}
