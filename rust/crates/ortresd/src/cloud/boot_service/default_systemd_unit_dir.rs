#![allow(dead_code)]

//! Port of `apps/server/src/cloud/bootService.ts` lines 308–611 (part 2): the systemd, launchd
//! and Task Scheduler managers and the choice between them.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use super::{
    BOOT_SERVICE_LAUNCHD_LABEL, BOOT_SERVICE_NAME, BOOT_SERVICE_PLIST_FILE, BOOT_SERVICE_TASK_FILE,
    BOOT_SERVICE_UNIT_FILE, BootServiceHandoff, BootServiceManager, BootServiceManagerKind,
    BootServiceStep, BootServiceStepAction, BootServiceStepRun, STOP_STEP_TIMEOUT,
    render_boot_service_plist, render_boot_service_task, render_boot_service_unit,
};
use crate::cloud::pinned_runtime::PinnedRuntimeRunner;
use crate::cloud::service_protocol::systemd_unit_directory_of;
use crate::cloud::user_manager_oom::RESTORE_OOMD_WATCH_SCRIPT;
use crate::process_runner::ProcessRunInput;

/// Unix managers read these paths, so they never take the separator of the building host.
pub(super) fn join_path(platform: &str, parts: &[&str]) -> String {
    if platform == "win32" {
        return parts
            .iter()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned();
    }
    let mut joined = String::new();
    for part in parts.iter().filter(|part| !part.is_empty()) {
        if !joined.is_empty() && !joined.ends_with('/') {
            joined.push('/');
        }
        joined.push_str(part);
    }
    joined
}

pub(super) fn process_input(
    command: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> ProcessRunInput {
    ProcessRunInput {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: None,
        spawn_cwd: None,
        timeout: timeout.map(|timeout| format!("{} ms", timeout.as_millis())),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

pub(super) fn default_systemd_unit_dir(home_dir: &str, xdg_config_home: &str) -> String {
    let config_dir = if xdg_config_home.starts_with('/') {
        xdg_config_home.to_owned()
    } else {
        join_path("linux", &[home_dir, ".config"])
    };
    join_path("linux", &[&config_dir, "systemd", "user"])
}

pub(super) fn scheduled_task_path(local_app_data: &str) -> String {
    join_path(
        "win32",
        &[local_app_data, BOOT_SERVICE_NAME, BOOT_SERVICE_TASK_FILE],
    )
}

pub(super) fn launchd_plist_path(home_dir: &str) -> String {
    join_path(
        "darwin",
        &[home_dir, "Library", "LaunchAgents", BOOT_SERVICE_PLIST_FILE],
    )
}

fn command_step(step: &str, command: &str, args: &[&str]) -> BootServiceStep {
    BootServiceStep {
        step: step.to_owned(),
        optional: false,
        timeout: None,
        action: BootServiceStepAction::Command {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        },
    }
}

fn run_step(step: &str, run: &BootServiceStepRun) -> BootServiceStep {
    BootServiceStep {
        step: step.to_owned(),
        optional: false,
        timeout: None,
        action: BootServiceStepAction::Run(run.clone()),
    }
}

fn optional(step: BootServiceStep) -> BootServiceStep {
    BootServiceStep {
        optional: true,
        ..step
    }
}

fn stopping(step: BootServiceStep) -> BootServiceStep {
    BootServiceStep {
        timeout: Some(STOP_STEP_TIMEOUT),
        ..step
    }
}

fn systemd_manager(unit_dir: &str) -> BootServiceManager {
    let systemctl = |step: &str, args: &[&str]| {
        let mut all = vec!["--user"];
        all.extend(args);
        command_step(step, "systemctl", &all)
    };
    // Once StartLimitBurst trips, systemd refuses every start until the failed state is cleared.
    let reset_failed = optional(systemctl(
        "clearing the service's failed state",
        &["reset-failed", BOOT_SERVICE_UNIT_FILE],
    ));
    let reload = vec![
        systemctl("reloading systemd user units", &["daemon-reload"]),
        optional(command_step(
            "restoring systemd-oomd's watch on the user manager",
            "/bin/sh",
            &["-c", RESTORE_OOMD_WATCH_SCRIPT],
        )),
    ];
    let mut prepare_activation = reload.clone();
    prepare_activation.extend([
        systemctl("enabling the service", &["enable", BOOT_SERVICE_UNIT_FILE]),
        reset_failed.clone(),
    ]);
    let mut activate = prepare_activation.clone();
    activate.push(systemctl(
        "starting the service",
        &["restart", BOOT_SERVICE_UNIT_FILE],
    ));
    BootServiceManager {
        kind: BootServiceManagerKind::Systemd,
        unit_path: join_path("linux", &[unit_dir, BOOT_SERVICE_UNIT_FILE]),
        render: Arc::new(render_boot_service_unit),
        stop: vec![stopping(systemctl(
            "stopping the installed service",
            &["stop", BOOT_SERVICE_UNIT_FILE],
        ))],
        activate,
        restart: vec![
            reset_failed,
            systemctl(
                "restarting the service after a failed update",
                &["restart", BOOT_SERVICE_UNIT_FILE],
            ),
        ],
        handoff: Some(BootServiceHandoff {
            prepare: prepare_activation,
            restart: vec![systemctl(
                "restarting the service",
                &["restart", "--no-block", BOOT_SERVICE_UNIT_FILE],
            )],
        }),
        deactivate: vec![stopping(systemctl(
            "stopping the service",
            &["disable", "--now", BOOT_SERVICE_UNIT_FILE],
        ))],
        finalize: reload,
    }
}

fn launchd_manager(home_dir: &str, uid: u32, environment_path: &str) -> BootServiceManager {
    let unit_path = launchd_plist_path(home_dir);
    let domain_target = format!("gui/{uid}");
    let service_target = format!("{domain_target}/{BOOT_SERVICE_LAUNCHD_LABEL}");
    let home_dir = home_dir.to_owned();
    let environment_path = environment_path.to_owned();
    // bootout --wait is undocumented but waits through ExitTimeOut, preventing bootstrap EIO races.
    let bootout = |step: &str| {
        stopping(optional(command_step(
            step,
            "launchctl",
            &["bootout", "--wait", &service_target],
        )))
    };
    let bootstrap = |step: &str| {
        command_step(
            step,
            "launchctl",
            &["bootstrap", &domain_target, &unit_path],
        )
    };
    // Unloaded jobs may reject bootout/enable. Bootstrap starts RunAtLoad/KeepAlive jobs; kickstart would restart them.
    BootServiceManager {
        kind: BootServiceManagerKind::Launchd,
        render: Arc::new(move |plan| {
            Ok(render_boot_service_plist(
                plan,
                &home_dir,
                &environment_path,
            ))
        }),
        stop: vec![bootout("stopping the installed launch agent")],
        activate: vec![
            // A persisted `launchctl disable` override refuses bootstrap; clear it.
            optional(command_step(
                "enabling the launch agent",
                "launchctl",
                &["enable", &service_target],
            )),
            bootstrap("starting the service"),
        ],
        restart: vec![bootstrap("restarting the service after a failed update")],
        handoff: None,
        // Persisted launchctl disable overrides would block reinstall.
        deactivate: vec![bootout("stopping the service")],
        finalize: Vec::new(),
        unit_path: unit_path.clone(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsSession {
    pub local_app_data: String,
    /// `DOMAIN\user`, the account whose logon starts the task.
    pub user_id: String,
    pub task_name: String,
    pub system_root: String,
}

/// The steps one `schtasks` command cannot do.
#[derive(Clone)]
pub(super) struct WindowsTaskSteps {
    /// Disables the task, or the repeating trigger restarts a service that should stay stopped.
    pub disable: BootServiceStepRun,
    /// Ends the task and waits for its launcher to exit; Task Scheduler does not wait.
    pub stop_launcher: BootServiceStepRun,
    pub remove: BootServiceStepRun,
}

pub(super) fn schtasks_path(system_root: &str) -> String {
    format!("{system_root}\\System32\\schtasks.exe")
}

fn schtasks_manager(
    home_dir: &str,
    session: &WindowsSession,
    steps: &WindowsTaskSteps,
) -> BootServiceManager {
    let unit_path = scheduled_task_path(&session.local_app_data);
    let schtasks = schtasks_path(&session.system_root);
    let task_name = session.task_name.as_str();
    let register = command_step(
        "registering the scheduled task",
        &schtasks,
        &["/Create", "/XML", &unit_path, "/TN", task_name, "/F"],
    );
    let run = |step: &str| command_step(step, &schtasks, &["/Run", "/TN", task_name]);
    let stop = vec![
        run_step("disabling the scheduled task", &steps.disable),
        stopping(run_step(
            "stopping the installed service",
            &steps.stop_launcher,
        )),
    ];
    let mut deactivate = stop.clone();
    deactivate.push(run_step("removing the scheduled task", &steps.remove));
    let user_id = session.user_id.clone();
    let home_dir = home_dir.to_owned();
    let conhost_path = join_path("win32", &[&session.system_root, "System32", "conhost.exe"]);
    BootServiceManager {
        kind: BootServiceManagerKind::Schtasks,
        render: Arc::new(move |plan| {
            Ok(render_boot_service_task(
                plan,
                &user_id,
                &home_dir,
                &conhost_path,
            ))
        }),
        stop,
        // Registration also enables the task.
        activate: vec![register.clone(), run("starting the service")],
        restart: vec![
            command_step(
                "enabling the scheduled task",
                &schtasks,
                &["/Change", "/TN", task_name, "/ENABLE"],
            ),
            run("restarting the service after a failed update"),
        ],
        // Ending the task kills only its console host; the launcher sees the console close and
        // stops gracefully while the replacement waits for its lock.
        handoff: Some(BootServiceHandoff {
            prepare: vec![register],
            restart: vec![
                optional(command_step(
                    "ending the scheduled task",
                    &schtasks,
                    &["/End", "/TN", task_name],
                )),
                run("restarting the service"),
            ],
        }),
        deactivate,
        finalize: Vec::new(),
        unit_path: unit_path.clone(),
    }
}

pub(super) struct SelectBootServiceManagerInput<'a> {
    pub platform: &'a str,
    pub home_dir: &'a str,
    pub xdg_config_home: &'a str,
    pub systemd_unit_dir: Option<&'a str>,
    pub uid: Option<u32>,
    pub environment_path: &'a str,
    pub windows: Option<(&'a WindowsSession, &'a WindowsTaskSteps)>,
}

pub(super) fn select_boot_service_manager(
    input: &SelectBootServiceManagerInput<'_>,
) -> Option<BootServiceManager> {
    if input.home_dir.is_empty() {
        return None;
    }
    match (input.platform, input.windows, input.uid) {
        ("win32", Some((session, steps)), _) => {
            Some(schtasks_manager(input.home_dir, session, steps))
        }
        ("linux", _, _) => Some(match input.systemd_unit_dir {
            Some(unit_dir) => systemd_manager(unit_dir),
            None => systemd_manager(&default_systemd_unit_dir(
                input.home_dir,
                input.xdg_config_home,
            )),
        }),
        ("darwin", _, Some(uid)) => {
            Some(launchd_manager(input.home_dir, uid, input.environment_path))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
struct SystemdUnitPaths {
    data: Vec<String>,
}

fn decode_systemd_unit_paths(stdout: &str) -> Option<Vec<String>> {
    serde_json::from_str::<SystemdUnitPaths>(stdout)
        .ok()
        .map(|paths| paths.data)
}

/// The manager may not share the installer's environment; JSON preserves spaces in its paths.
pub(super) async fn read_systemd_unit_directory(runner: &PinnedRuntimeRunner) -> Option<String> {
    let result = runner
        .run(process_input(
            "busctl",
            &[
                "--user",
                "--json=short",
                "get-property",
                "org.freedesktop.systemd1",
                "/org/freedesktop/systemd1",
                "org.freedesktop.systemd1.Manager",
                "UnitPath",
            ],
            Some(Duration::from_secs(5)),
        ))
        .await
        .ok()?;
    if result.code != Some(0) {
        return None;
    }
    systemd_unit_directory_of(&decode_systemd_unit_paths(&result.stdout)?)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn select(platform: &str, home_dir: &str, uid: Option<u32>) -> Option<BootServiceManager> {
        select_boot_service_manager(&SelectBootServiceManagerInput {
            platform,
            home_dir,
            xdg_config_home: "",
            systemd_unit_dir: None,
            uid,
            environment_path: "/usr/bin",
            windows: None,
        })
    }

    #[test]
    fn selects_a_manager_only_where_one_can_run() {
        let unit_path = |platform, home_dir, uid| {
            select(platform, home_dir, uid).map(|manager| (manager.kind, manager.unit_path))
        };
        assert_eq!(
            unit_path("linux", "/home/theo", None),
            Some((
                BootServiceManagerKind::Systemd,
                "/home/theo/.config/systemd/user/ortres.service".to_owned()
            ))
        );
        assert_eq!(
            unit_path("darwin", "/Users/theo", Some(501)),
            Some((
                BootServiceManagerKind::Launchd,
                "/Users/theo/Library/LaunchAgents/com.ortres.service.plist".to_owned()
            ))
        );
        assert_eq!(unit_path("darwin", "/Users/theo", None), None);
        assert_eq!(unit_path("win32", "C:\\Users\\theo", None), None);
        assert_eq!(unit_path("freebsd", "/home/theo", Some(501)), None);
        assert_eq!(unit_path("linux", "", Some(501)), None);
    }

    #[test]
    fn only_an_absolute_xdg_config_home_moves_the_unit_directory() {
        assert_eq!(
            default_systemd_unit_dir("/home/theo", "/config root"),
            "/config root/systemd/user"
        );
        for ignored in ["", "relative-config"] {
            assert_eq!(
                default_systemd_unit_dir("/home/theo", ignored),
                "/home/theo/.config/systemd/user"
            );
        }
    }

    #[test]
    fn rejects_a_unit_path_reply_of_another_shape() {
        assert_eq!(
            decode_systemd_unit_paths(r#"{"type":"as","data":["/a b"]}"#),
            Some(vec!["/a b".to_owned()])
        );
        for reply in ["", "{}", r#"{"data":[1]}"#] {
            assert_eq!(decode_systemd_unit_paths(reply), None);
        }
    }
}
