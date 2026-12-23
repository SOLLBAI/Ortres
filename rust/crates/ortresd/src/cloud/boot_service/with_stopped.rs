#![allow(dead_code)]

//! Port of `apps/server/src/cloud/bootService.ts` lines 1528–1665 (part 5): `withStopped`,
//! `uninstall`, `status` and `layer`.

use tokio::task::JoinHandle;

use super::boot_service_unit_path::{
    BootService, BootServiceContext, BootServiceError, BootServiceInput, BootServiceProblem,
    BootServiceStatus, make,
};
use super::plan_for_unit::succeeded;
use super::{
    BOOT_SERVICE_LAUNCHD_LABEL, BOOT_SERVICE_UNIT_FILE, BootServiceCommandError,
    BootServiceManagerKind, BootServiceStep, boot_service_base_dir_of,
};
use crate::cloud::service_protocol::{
    ServiceUpdateRecord, parse_service_state, service_state_active_version,
};

/// Starts the service again after `with_stopped`. The start runs in its own task, so a caller
/// that goes away while the service is stopped, or while it starts, still gets it back.
struct Restore {
    service: BootService,
    steps: Option<Vec<BootServiceStep>>,
}

impl Restore {
    fn start(&mut self) -> Option<JoinHandle<Result<(), BootServiceCommandError>>> {
        let steps = self.steps.take()?;
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let service = self.service.clone();
        Some(runtime.spawn(async move { service.0.run_steps(&steps).await }))
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        drop(self.start());
    }
}

/// Launch agents keep the installer's PATH, which may differ from this process's.
fn without_launch_agent_path(contents: &str) -> String {
    match regex::Regex::new(r"(<key>PATH</key>\n\s*<string>)[^<]*(</string>)") {
        Ok(path) => path.replace(contents, "$1$2").into_owned(),
        Err(_) => contents.to_owned(),
    }
}

impl BootService {
    /// Runs the operation with this home's service stopped; other homes are left alone.
    /// Restores a previously enabled or loaded service even if stopping failed.
    /// The operation's failure takes precedence over a restart failure.
    pub async fn with_stopped<A, E>(
        &self,
        operation: impl Future<Output = Result<A, E>>,
    ) -> Result<A, E>
    where
        E: From<BootServiceError>,
    {
        let service = &self.0;
        let Some(manager) = service.target().manager else {
            return operation.await;
        };
        let Ok(unit) = service.read_unit().await else {
            return operation.await;
        };
        let Some(installed_base_dir) = boot_service_base_dir_of(&unit) else {
            return operation.await;
        };
        if !service.is_this_home(&installed_base_dir).await {
            return operation.await;
        }
        // `is-active` misses crash-looping systemd units; launchd can be loaded without a pid.
        // Always stop; restore only if previously active, enabled, or loaded,
        // so disabled crash loops stay stopped.
        let restore = match manager.kind {
            BootServiceManagerKind::Systemd => {
                let (enabled, active) = tokio::join!(
                    service.probe(
                        "systemctl",
                        &["--user", "is-enabled", BOOT_SERVICE_UNIT_FILE]
                    ),
                    service.probe(
                        "systemctl",
                        &["--user", "is-active", BOOT_SERVICE_UNIT_FILE]
                    ),
                );
                succeeded(active.as_ref()) || succeeded(enabled.as_ref())
            }
            // A task disabled while its launcher runs was left that way by an interrupted stop.
            BootServiceManagerKind::Schtasks => {
                let problems = service.read_schtasks_problems(Some(&unit)).await?;
                !problems.contains(&BootServiceProblem::ServiceDisabled)
                    || !problems.contains(&BootServiceProblem::ServiceStopped)
            }
            BootServiceManagerKind::Launchd => {
                let uid = service.context.user_id.unwrap_or_default();
                let target = format!("gui/{uid}/{BOOT_SERVICE_LAUNCHD_LABEL}");
                succeeded(
                    service
                        .probe("launchctl", &["print", &target])
                        .await
                        .as_ref(),
                )
            }
        };
        // Start only: `activate` would also enable a unit the user disabled.
        let mut restoration = Restore {
            service: self.clone(),
            steps: restore.then_some(manager.restart),
        };
        // Require every stop before repair when restoring, so the server releases the database.
        // Otherwise stops are best-effort; launchd rejects bootout of an unloaded job.
        // A failed stop may still stop the service, so restoration runs either way.
        let stop: Vec<BootServiceStep> = manager
            .stop
            .into_iter()
            .map(|step| BootServiceStep {
                optional: !restore,
                ..step
            })
            .collect();
        let result = match service.run_steps(&stop).await {
            Ok(()) => operation.await,
            Err(error) => Err(BootServiceError::from(error).into()),
        };
        let started = match restoration.start() {
            Some(start) => start
                .await
                .map_err(BootServiceError::install)
                .and_then(|started| started.map_err(BootServiceError::from)),
            None => Ok(()),
        };
        // When the operation itself failed, its error is the one worth reporting.
        let value = result?;
        started?;
        Ok(value)
    }

    pub async fn uninstall(&self) -> Result<bool, BootServiceError> {
        let service = &self.0;
        let manager = service.require_manager()?;
        if !tokio::fs::try_exists(&manager.unit_path).await? {
            return Ok(false);
        }
        service.run_steps(&manager.deactivate).await?;
        tokio::fs::remove_file(&manager.unit_path).await?;
        service.run_steps(&manager.finalize).await?;
        Ok(true)
    }

    pub async fn status(&self) -> Result<BootServiceStatus, BootServiceError> {
        let service = &self.0;
        let target = service.target();
        let absent = BootServiceStatus {
            unit_path: target.unit_path,
            log_path: service.log_path.clone(),
            ..BootServiceStatus::default()
        };
        let Some(manager) = target.manager else {
            return Ok(absent);
        };
        let absent = BootServiceStatus {
            supported: true,
            ..absent
        };
        if !tokio::fs::try_exists(&absent.unit_path).await? {
            return Ok(absent);
        }
        let unit = service.read_unit().await?;
        let runtime_entry_exists = tokio::fs::try_exists(&service.runtime_paths.entry_path).await?;
        let runtime_sentinel = tokio::fs::read_to_string(&service.runtime_paths.sentinel_path)
            .await
            .ok();
        let state_text = tokio::fs::read_to_string(&service.state_path).await.ok();
        let state = state_text.as_deref().and_then(parse_service_state);
        let installed_version = state_text.as_deref().and_then(service_state_active_version);
        let installed_base_dir = boot_service_base_dir_of(&unit);
        let other_base_dir = service.other_base_dir_of(&unit).await;
        // Another spelling of this home is current; repairing it would flip the unit between spellings.
        let this_home_unit = match &installed_base_dir {
            Some(installed) if other_base_dir.is_none() => {
                unit.replace(installed.as_str(), &service.base_dir)
            }
            _ => unit.clone(),
        };
        let normalize_unit = |contents: &str| {
            if manager.kind == BootServiceManagerKind::Launchd {
                without_launch_agent_path(contents)
            } else {
                contents.to_owned()
            }
        };
        let mut problems = match manager.kind {
            BootServiceManagerKind::Systemd => service.read_systemd_problems(true).await,
            BootServiceManagerKind::Schtasks => service.read_schtasks_problems(Some(&unit)).await?,
            BootServiceManagerKind::Launchd => Vec::new(),
        };
        if tokio::fs::try_exists(&service.restart_pending_path).await? {
            problems.push(BootServiceProblem::RestartPending);
        }
        // Rendering fails for a home systemd cannot run from, which is never current.
        let unit_is_current = (manager.render)(&service.plan_for_unit(&unit))
            .is_ok_and(|rendered| normalize_unit(&this_home_unit) == normalize_unit(&rendered));
        let state_is_current = state.is_some_and(|state| {
            state.active_version == service.cli_version
                && !matches!(state.update, Some(ServiceUpdateRecord::Pending(_)))
        });
        Ok(BootServiceStatus {
            installed: true,
            current: problems.is_empty()
                && unit_is_current
                && runtime_entry_exists
                && runtime_sentinel.is_some_and(|sentinel| sentinel.trim() == service.cli_version)
                && state_is_current,
            installed_version,
            installed_base_dir,
            other_base_dir,
            problems: Some(problems),
            ..absent
        })
    }
}

pub async fn layer(input: BootServiceInput, context: BootServiceContext) -> BootService {
    make(input, context).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::boot_service_program_of;
    use super::super::boot_service_unit_path::{BootServiceRestart, runtime_paths_of};
    use super::super::default_systemd_unit_dir::join_path;
    use super::super::plan_for_unit::harness::*;
    use super::*;
    use crate::cloud::service_protocol::{SERVICE_LAUNCHER_PROTOCOL, decode_service_unit};
    use crate::service_launcher::restore_marker_path::{
        service_launcher_lock_path, try_acquire_sqlite_lock,
    };

    #[derive(Debug, PartialEq)]
    enum Failure {
        Operation(&'static str),
        Service(BootServiceError),
    }

    impl From<BootServiceError> for Failure {
        fn from(error: BootServiceError) -> Self {
            Self::Service(error)
        }
    }

    impl Harness {
        async fn repair(&self) -> Result<(), Failure> {
            self.control(|machine| machine.commands.push("repair".to_owned()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn installs_discovers_restarts_and_uninstalls_with_each_xdg_config_home() {
        for setting in [
            "unset",
            "empty",
            "relative",
            "relocated",
            "shell-only",
            "manager-only",
            "manager-unavailable",
        ] {
            let (_config, config_root) = temp_home("linux");
            let config_root = format!("{config_root}/config root");
            let xdg_config_home = match setting {
                "empty" => Some(""),
                "relative" => Some("relative-config"),
                "relocated" | "shell-only" | "manager-unavailable" => Some(config_root.as_str()),
                _ => None,
            };
            let manager_xdg_config_home = match setting {
                "shell-only" => Some(""),
                "manager-only" => Some(config_root.as_str()),
                _ => None,
            };
            let h = Harness::new(HarnessOptions {
                xdg_config_home,
                manager_xdg_config_home,
                ..HarnessOptions::default()
            });
            let service = h.service().await;
            let config_home = match setting {
                "relocated" | "manager-only" | "manager-unavailable" => config_root.clone(),
                _ => format!("{}/.config", h.home),
            };
            let unit_path = format!("{config_home}/systemd/user/ortres.service");
            let status = service.status().await.unwrap();
            assert!(!status.installed);
            assert_eq!(status.unit_path, unit_path, "{setting}");
            let plan = service.installed().await;
            assert_eq!(plan.unit_path, unit_path);
            if setting == "manager-unavailable" {
                h.fail("busctl --user --json=short get-property org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager UnitPath");
            }
            let discovered = h.service().await;

            assert_eq!(h.state(), state_of("1.2.3"));
            let entry_path = &h.runtime.entry_path;
            assert_eq!(plan.program, [entry_path.as_str(), "__service-launcher"]);
            let unit = read(&plan.unit_path);
            assert!(!unit.contains("ORTRES_INSTALL_BIN_DIR"));
            assert!(unit.contains(&format!("ExecStart={entry_path} __service-launcher")));
            let status = service.status().await.unwrap();
            assert!(status.current);
            assert_eq!(status.installed_version.as_deref(), Some("1.2.3"));
            let status = discovered.status().await.unwrap();
            assert!(status.installed && status.current);
            assert_eq!(status.unit_path, unit_path);
            assert_eq!(
                discovered.restart().await,
                Ok(BootServiceRestart::Restarted)
            );
            let pending = serde_json::json!({
                "protocol": SERVICE_LAUNCHER_PROTOCOL,
                "activeVersion": "1.2.3",
                "update": {
                    "id": "u",
                    "fromVersion": "1.2.3",
                    "targetVersion": "1.2.4",
                    "dbPath": "/tmp/state.sqlite",
                    "status": "pending",
                },
            });
            std::fs::write(&h.state_path, pending.to_string()).unwrap();
            assert!(!service.is_current().await);
            assert_eq!(discovered.uninstall().await, Ok(true));
            assert!(!exists(&unit_path));
            assert!(!discovered.status().await.unwrap().installed);
            // systemd can take 90s to stop, exceeding the runner's 60s default.
            assert_eq!(
                h.timeout_of("systemctl --user disable --now ortres.service")
                    .as_deref(),
                Some("120000 ms")
            );
        }
    }

    #[tokio::test]
    async fn reports_the_installed_version_across_launcher_protocols() {
        for platform in ["linux", "darwin"] {
            let h = Harness::on(platform);
            let service = h.service().await;
            service.installed().await;
            for protocol in [SERVICE_LAUNCHER_PROTOCOL - 1, SERVICE_LAUNCHER_PROTOCOL + 1] {
                std::fs::write(
                    &h.state_path,
                    format!(
                        r#"{{"protocol":{protocol},"activeVersion":"1.2.4-nightly.1","update":{{"status":"unknown"}}}}"#
                    ),
                )
                .unwrap();
                let status = service.status().await.unwrap();
                assert!(!status.current);
                assert_eq!(status.installed_version.as_deref(), Some("1.2.4-nightly.1"));
                service.install(install_options(true, true)).await.unwrap();
                assert_eq!(h.state(), state_of("1.2.3"));
            }
        }
    }

    // regression: #5302 prevent accidental service downgrades
    #[tokio::test]
    async fn reports_an_unknown_version_for_invalid_service_state() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        for state in [
            "{",
            r#"{"activeVersion":"latest"}"#,
            r#"{"activeVersion":"1.2"}"#,
            r#"{"activeVersion":123}"#,
        ] {
            std::fs::write(&h.state_path, state).unwrap();
            let status = service.status().await.unwrap();
            assert!(!status.current);
            assert_eq!(status.installed_version, None);
        }
    }

    #[tokio::test]
    async fn pauses_only_this_homes_running_service_for_maintenance_even_when_it_fails() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        let failure = service
            .with_stopped(async {
                Err::<(), _>(Failure::Operation(if h.control(|machine| machine.active) {
                    "running"
                } else {
                    "repair failed"
                }))
            })
            .await;
        assert_eq!(failure, Err(Failure::Operation("repair failed")));
        assert_eq!(h.markers_at_stop(), [false]);
        assert!(h.control(|machine| machine.active));

        h.fail("systemctl --user stop ortres.service");
        h.clear_commands();
        match service.with_stopped(h.repair()).await {
            Err(Failure::Service(BootServiceError::Command(error))) => {
                assert_eq!(error.step, "stopping the installed service");
            }
            other => panic!("expected a command error, got {other:?}"),
        }
        assert!(!h.commands().contains(&"repair".to_owned()));
        assert!(h.control(|machine| machine.active));
        h.succeed();

        h.control(|machine| machine.active = false);
        h.clear_commands();
        service.with_stopped(h.repair()).await.unwrap();
        assert_eq!(
            h.commands(),
            [
                "systemctl --user is-enabled ortres.service",
                "systemctl --user is-active ortres.service",
                "systemctl --user stop ortres.service",
                "repair",
                "systemctl --user reset-failed ortres.service",
                "systemctl --user restart ortres.service",
            ]
        );
        assert!(h.control(|machine| machine.active));
        h.control(|machine| machine.enabled = false);
        service.with_stopped(h.repair()).await.unwrap();
        assert_eq!(
            h.control(|machine| (machine.active, machine.enabled)),
            (true, false)
        );
        h.control(|machine| machine.active = false);
        h.clear_commands();
        service.with_stopped(h.repair()).await.unwrap();
        let commands = h.commands();
        assert!(commands.contains(&"systemctl --user stop ortres.service".to_owned()));
        assert!(!commands.contains(&"systemctl --user restart ortres.service".to_owned()));
        assert!(!h.control(|machine| machine.active));
        h.control(|machine| {
            machine.enabled = true;
            machine.active = true;
        });

        let (_other, other_home) = temp_home("linux");
        let other = h
            .service_with(ServiceOptions {
                base_dir: other_home,
                ..h.options()
            })
            .await;
        h.clear_commands();
        let active = other
            .with_stopped(async { Ok::<_, Failure>(h.control(|machine| machine.active)) })
            .await;
        assert_eq!(active, Ok(true));
        assert_eq!(h.commands(), Vec::<String>::new());
    }

    // An Effect release step also runs on interruption; a dropped future must not leave it stopped.
    #[tokio::test]
    async fn restores_the_service_when_the_maintenance_is_cancelled() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        let stopped = tokio::sync::Notify::new();
        tokio::select! {
            _ = service.with_stopped(async {
                stopped.notify_one();
                std::future::pending::<Result<(), Failure>>().await
            }) => panic!("expected cancelled maintenance"),
            () = stopped.notified() => {}
        }
        assert!(!h.control(|machine| machine.active));
        h.control(|machine| {
            machine.interrupt_command = Some("systemctl --user restart ortres.service".to_owned());
        });
        h.interrupted.notified().await;
        assert!(h.control(|machine| machine.active));
    }

    #[cfg(unix)]
    fn link_directory(target: &str, link: &str) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction, since Windows lets only privileged users create symlinks.
    #[cfg(windows)]
    fn link_directory(target: &str, link: &str) {
        let native = |path: &str| path.replace('/', "\\");
        let created = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &native(link), &native(target)])
            .output()
            .unwrap();
        assert!(created.status.success(), "{created:?}");
    }

    #[tokio::test]
    async fn treats_a_symlinked_home_path_as_the_same_home() {
        let h = Harness::linux();
        let service = h.service().await;
        service.installed().await;
        let (_link, link_dir) = temp_home("linux");
        let alias_dir = format!("{link_dir}/a$$b");
        link_directory(&h.base_dir, &alias_dir);

        let alias = h
            .service_with(ServiceOptions {
                base_dir: alias_dir.clone(),
                ..h.options()
            })
            .await;
        let status = alias.status().await.unwrap();
        assert!(status.current);
        assert_eq!(status.other_base_dir, None);
        assert_eq!(alias.restart().await, Ok(BootServiceRestart::Restarted));
        h.clear_commands();
        alias.with_stopped(h.repair()).await.unwrap();
        assert!(
            h.commands()
                .contains(&"systemctl --user stop ortres.service".to_owned())
        );
        assert_eq!(alias.installed().await.base_dir, alias_dir);
        let status = service.status().await.unwrap();
        assert!(status.current);
        assert_eq!(status.other_base_dir, None);
    }

    #[tokio::test]
    async fn installs_reports_current_state_and_uninstalls_on_macos() {
        let h = Harness::on("darwin");
        let service = h.service().await;
        let plan = service.installed().await;

        assert!(
            plan.unit_path
                .ends_with("/Library/LaunchAgents/com.ortres.service.plist")
        );
        let plist = read(&plan.unit_path);
        assert!(plist.contains(&format!(
            "    <key>PATH</key>\n    <string>{MAC_INSTALLER_PATH}:/usr/local/bin:/usr/sbin:/sbin</string>"
        )));
        assert_eq!(h.state(), state_of("1.2.3"));
        assert!(plist.contains(&format!(
            "    <string>{}</string>\n    <string>__service-launcher</string>",
            h.runtime.entry_path
        )));
        let status = service.status().await.unwrap();
        assert!(status.current);
        assert_eq!(status.installed_version.as_deref(), Some("1.2.3"));
        assert_eq!(service.restart().await, Ok(BootServiceRestart::Restarted));
        assert_eq!(h.markers_at_stop(), [true]);
        assert!(!exists(&h.marker));
        assert_eq!(service.uninstall().await, Ok(true));
        assert_eq!(h.markers_at_stop(), [true, false]);
        assert!(!exists(&h.marker));
        assert!(!service.status().await.unwrap().installed);
        assert!(
            !h.commands()
                .iter()
                .any(|command| command.starts_with("systemctl "))
        );
        // launchd can take 90s to bootout; the runner's 60s default could let bootstrap race it.
        assert_eq!(
            h.timeout_of("launchctl bootout --wait gui/501/com.ortres.service")
                .as_deref(),
            Some("120000 ms")
        );
    }

    #[tokio::test]
    async fn keeps_an_installed_launch_agent_current_when_the_process_path_changes() {
        let h = Harness::on("darwin");
        h.service().await.installed().await;
        let restarted = h
            .service_with(ServiceOptions {
                path: "/usr/local/bin:/usr/bin:/bin".to_owned(),
                ..h.options()
            })
            .await;
        assert!(restarted.is_current().await);
    }

    #[tokio::test]
    async fn installs_reports_a_stopped_launcher_and_uninstalls_on_windows() {
        let h = Harness::on("win32");
        let service = h.service().await;
        let plan = service.installed().await;
        let bytes = std::fs::read(&plan.unit_path).unwrap();
        let task = decode_service_unit(&bytes);

        assert_eq!(
            plan.unit_path,
            join_path(
                "win32",
                &[&h.home, "AppData", "Local", "ortres", "ortres-task.xml"]
            )
        );
        assert_eq!(
            boot_service_program_of(&task).as_ref(),
            Some(&h.runtime.entry_path)
        );
        assert_eq!(boot_service_base_dir_of(&task).as_ref(), Some(&h.base_dir));
        assert!(task.contains("<UserId>PC\\theo</UserId>"));
        assert!(task.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        // schtasks decodes undeclared UTF-8 with the ANSI code page; UTF-16LE with a BOM is read as is.
        assert_eq!(bytes[..2], [0xff, 0xfe]);
        assert_eq!(h.state(), state_of("1.2.3"));
        let task_commands: Vec<String> = h
            .commands()
            .into_iter()
            .filter(|command| command.starts_with(&format!("{SCHTASKS} ")))
            .collect();
        assert_eq!(
            task_commands,
            [
                format!(
                    "{SCHTASKS} /Create /XML {} /TN ortres-PC-theo /F",
                    plan.unit_path
                ),
                format!("{SCHTASKS} /Run /TN ortres-PC-theo"),
            ]
        );
        // No launcher holds the lock here.
        let status = service.status().await.unwrap();
        assert!(status.installed && !status.current);
        assert_eq!(
            status.problems,
            Some(vec![BootServiceProblem::ServiceStopped])
        );

        // A task that Task Scheduler refuses to delete stays installed, so a retry finds it.
        h.fail(&format!("{SCHTASKS} /Delete /TN ortres-PC-theo /F"));
        assert_eq!(
            service.uninstall().await.unwrap_err().tag(),
            "BootServiceCommandError"
        );
        assert!(service.status().await.unwrap().installed);
        h.succeed();

        h.clear_commands();
        assert_eq!(service.uninstall().await, Ok(true));
        assert_eq!(
            h.commands(),
            [
                format!("{SCHTASKS} /Change /TN ortres-PC-theo /DISABLE"),
                format!("{SCHTASKS} /End /TN ortres-PC-theo"),
                format!("{SCHTASKS} /Delete /TN ortres-PC-theo /F"),
            ]
        );
        assert!(h.control(|machine| machine.task.is_none()));
        assert!(!service.status().await.unwrap().installed);

        // One removed by hand leaves nothing to disable or delete.
        service.installed().await;
        h.control(|machine| machine.task = None);
        assert_eq!(service.uninstall().await, Ok(true));
    }

    #[tokio::test]
    async fn stops_a_windows_launcher_by_ending_its_task_and_restarts_one_left_disabled() {
        let h = Harness::on("win32");
        let service = h.service().await;
        service.installed().await;
        let launcher = try_acquire_sqlite_lock(&service_launcher_lock_path(&h.base_dir), 0)
            .unwrap()
            .unwrap();
        h.control(|machine| machine.launcher = Some(launcher));
        let registered = || {
            h.control(|machine| {
                let task = machine.task.as_ref().unwrap();
                (boot_service_program_of(&task.xml), task.enabled)
            })
        };

        // Task Scheduler runs its own copy of the task, so a deferred restart registers the new one.
        let newer = h.version("1.2.4").await;
        newer.install(DEFERRED).await.unwrap();
        let newer_program = runtime_paths_of(&h.base_dir, "1.2.4", "win32").entry_path;
        assert_eq!(registered(), (Some(newer_program.clone()), true));

        // An interrupted stop disables the task and leaves its launcher running.
        service.install(install_options(true, false)).await.unwrap();
        h.control(|machine| machine.task.as_mut().unwrap().enabled = false);
        newer.install(DEFERRED).await.unwrap();
        assert_eq!(registered(), (Some(newer_program), false));
        assert_eq!(
            service.problems().await,
            [
                BootServiceProblem::ServiceDisabled,
                BootServiceProblem::RestartPending
            ]
        );

        h.clear_commands();
        service.with_stopped(h.repair()).await.unwrap();
        let commands: Vec<String> = h
            .commands()
            .into_iter()
            .filter(|command| !command.contains("/Query"))
            .collect();
        assert_eq!(
            commands,
            [
                format!("{SCHTASKS} /Change /TN ortres-PC-theo /DISABLE"),
                format!("{SCHTASKS} /End /TN ortres-PC-theo"),
                "repair".to_owned(),
                format!("{SCHTASKS} /Change /TN ortres-PC-theo /ENABLE"),
                format!("{SCHTASKS} /Run /TN ortres-PC-theo"),
            ]
        );
    }
}
