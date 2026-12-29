//! Port of `apps/server/src/cli/service.ts`, and `stop` and `start`, which Node has not. An
//! install takes the place of a service that runs Node, or puts that one back. `protect` is in
//! `service_protection`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::host_process;
use serde_json::json;

use super::Failure;
use super::home::{Home, Host, version};
use super::pair::is_server;
use super::parse::Invocation;
use super::running_server::http_client;
use super::service_protection::{Protection, Protector};
use crate::auth::owner::opens_alone;
use crate::cloud::boot_service::boot_service_unit_path::{
    BootService, BootServiceInput, BootServiceRestart, BootServiceStatus,
    format_boot_service_base_dir_option, format_boot_service_problem,
};
use crate::cloud::boot_service::takeover::{Newcomer, System, context_of, told};
use crate::cloud::boot_service::with_stopped;
use crate::cloud::service_protocol::{SERVICE_ENV_FILE, compare_exact_service_versions};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::{
    self, ProcessRunError, ProcessRunInput, ProcessRunOutput, ProcessRunner, ProcessSpawnError,
};
use crate::service_launcher::service_log_path::read_service_environment;

const NOT_INSTALLED: &str = "Ortres service is not installed.";

/// This machine. In a test of this crate it runs nothing.
struct ThisSystem {
    runner: Arc<ProcessRunner>,
    home: Home,
}

impl System for ThisSystem {
    fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        if cfg!(test) {
            let refused = ProcessSpawnError {
                command: input.command,
                argument_count: input.args.len(),
                cwd: None,
                spawn_cwd: None,
                resolved_command: None,
                resolved_argument_count: None,
                shell: None,
                cause: json!("a test must not ask this machine"),
            };
            let refused = Err(ProcessRunError::ProcessSpawnError(refused));
            return Box::pin(std::future::ready(refused));
        }
        let runner = Arc::clone(&self.runner);
        Box::pin(async move { runner.run(input).await })
    }

    fn sleep(&self, time: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(time))
    }

    fn answers(&self, origin: &str) -> BoxFuture<'static, bool> {
        let client = http_client(&self.home, origin);
        let origin = origin.to_owned();
        Box::pin(async move {
            match client {
                Ok(client) => is_server(&client, &origin).await,
                Err(_) => false,
            }
        })
    }

    /// `spawnWindowsRemoval`: a shell of its own that waits until this program is gone.
    #[cfg(all(windows, not(test)))]
    fn remove_later(&self, folder: &Path) -> Result<(), String> {
        use std::os::windows::process::CommandExt as _;

        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        let system = |name: &str| {
            let variable = |name: &str| host_process::environment_value(name);
            ortres_shared::windows_system::windows_system32_path(&variable, name)
        };
        let ping = PathBuf::from(system("ping.exe"));
        std::process::Command::new(system("cmd.exe"))
            .raw_arg(r#"/d /v:off /s /c ""%T3_UNINSTALL_PING%" -n 3 127.0.0.1 >nul & rmdir /s /q "%T3_UNINSTALL_RUNTIME%"""#)
            .current_dir(ping.parent().unwrap_or(Path::new(".")))
            .env("T3_UNINSTALL_PING", &ping)
            .env("T3_UNINSTALL_RUNTIME", folder)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map(drop)
            .map_err(|error| error.to_string())
    }

    #[cfg(not(all(windows, not(test))))]
    fn remove_later(&self, _: &Path) -> Result<(), String> {
        Err("only Windows needs this".to_owned())
    }
}

/// The service of one home, and what it runs on.
pub struct Machine {
    pub service: BootService,
    pub system: Arc<dyn System>,
    pub program: PathBuf,
    /// Without it a server alone lets nobody in, so it must not take the place of one that does.
    pub signs_in: bool,
}

impl Machine {
    pub async fn of_process(home: &Home) -> Self {
        let environment = host_process::environment().into_iter();
        let variables = environment.filter_map(|(name, value)| Some((name, value?)));
        let runner = process_runner::make(
            Arc::new(NodeChildProcessSpawner::default()),
            host_process::platform(),
            variables.collect(),
            None,
        );
        let system: Arc<dyn System> = Arc::new(ThisSystem {
            runner: Arc::new(runner),
            home: Home::at(&home.base_dir),
        });
        let input = BootServiceInput {
            base_dir: home.base_dir.to_string_lossy().into_owned(),
            logs_dir: home.state_dir.join("logs").to_string_lossy().into_owned(),
            cli_version: version(),
            host: None,
        };
        Self {
            service: with_stopped::layer(input, context_of(&system)).await,
            system,
            program: PathBuf::from(host_process::executable_path()),
            signs_in: opens_alone(),
        }
    }

    pub async fn status(&self) -> Result<BootServiceStatus, Failure> {
        let status = self.service.status().await;
        status.map_err(|error| Failure::from(told(error)))
    }
}

/// For a command that leaves the service of another home alone. `what` is what it would have done.
pub fn other_home_text(other: &str, done: &str, to_do: &str) -> String {
    let option = format_boot_service_base_dir_option(other);
    format!(
        "The Ortres service serves {other}, so it was not {done}. Pass `{option}` to {to_do} it."
    )
}

/// A new service listens on this machine only, until somebody opens the local network.
async fn keep_to_this_machine(home: &Home) -> Result<(), Failure> {
    let base_dir = home.base_dir.to_string_lossy();
    let set = read_service_environment(&base_dir, &[]).await?;
    if set
        .iter()
        .any(|(name, _)| name == "ORTRES_LAN" || name == "ORTRES_HOST")
    {
        return Ok(());
    }
    let path = home.base_dir.join(SERVICE_ENV_FILE);
    let mut contents = if path.exists() {
        std::fs::read_to_string(&path).map_err(|error| error.to_string())?
    } else {
        String::new()
    };
    contents.truncate(contents.trim_end_matches('\n').len());
    if !contents.is_empty() {
        contents.push('\n');
    }
    contents.push_str("ORTRES_LAN=false\n");
    std::fs::create_dir_all(&home.base_dir)
        .and_then(|()| std::fs::write(&path, contents))
        .map_err(|error| Failure::from(format!("Could not write {}: {error}", path.display())))
}

async fn install(
    invocation: &Invocation,
    host: &Host,
    home: &Home,
    machine: &Machine,
) -> Result<String, Failure> {
    if !machine.signs_in {
        return Err(Failure::from(
            "This version cannot sign anybody in without Node, so it does not become the service. Nothing was changed.".to_owned(),
        ));
    }
    let status = machine.status().await?;
    let version = version();
    if status.current
        && status.other_base_dir.is_none()
        && machine.service.has_program(&machine.program)
    {
        return Ok(format!(
            "Ortres service is already installed with t3@{version} ({}).",
            machine.program.display()
        ));
    }
    if status.supported && !status.installed {
        keep_to_this_machine(home).await?;
    }
    let newcomer = Newcomer {
        program: &machine.program,
        state_dir: &home.state_dir,
        allow_downgrade: invocation.is_on("allow-downgrade"),
    };
    let taken = machine.service.take_over(&machine.system, newcomer).await?;
    let what = if taken.was_installed {
        "updated"
    } else {
        "installed"
    };
    let mut lines = vec![
        format!("Service {what} · t3@{version}"),
        format!("Log: {}", taken.log_path),
    ];
    if let Some(backup) = taken.backup {
        lines.push(format!("The database as it was before: {backup}"));
    }
    if !taken.was_installed {
        let up = command(invocation, host, "up", &[]);
        lines.push(format!(
            "Run `{up}` to choose how your other devices reach it."
        ));
    }
    Ok(lines.join("\n"))
}

/// Named for the same home.
fn command(invocation: &Invocation, host: &Host, name: &str, more: &[&str]) -> String {
    let mut args = invocation
        .flag("base-dir")
        .map_or_else(Vec::new, |folder| vec!["--base-dir", folder]);
    args.extend(more);
    host.command(name, &args)
}

async fn restart(machine: &Machine) -> Result<String, Failure> {
    let status = machine.status().await?;
    let restarted = machine.service.restart().await.map_err(told)?;
    let version = status.installed_version;
    let on_version = version.map_or_else(String::new, |version| format!(" on t3@{version}"));
    Ok(match (restarted, status.other_base_dir) {
        (BootServiceRestart::Restarted, _) => {
            format!("Restarted the Ortres service{on_version}.")
        }
        (BootServiceRestart::Queued, _) => format!(
            "Queued a restart of the Ortres service{on_version}. This session runs inside the service and disconnects when it goes down.\nLogs: {}",
            status.log_path
        ),
        (BootServiceRestart::Skipped, Some(other)) => {
            other_home_text(&other, "restarted", "restart")
        }
        (BootServiceRestart::Skipped, None) => NOT_INSTALLED.to_owned(),
    })
}

async fn stop(invocation: &Invocation, host: &Host, machine: &Machine) -> Result<String, Failure> {
    if let Some(other) = machine.status().await?.other_base_dir {
        return Ok(other_home_text(&other, "stopped", "stop"));
    }
    if !machine.service.stop().await? {
        return Ok(NOT_INSTALLED.to_owned());
    }
    let start = command(invocation, host, "service start", &[]);
    Ok(format!(
        "Stopped the Ortres service. Run `{start}` to start it again."
    ))
}

async fn start(machine: &Machine) -> Result<String, Failure> {
    if let Some(other) = machine.status().await?.other_base_dir {
        return Ok(other_home_text(&other, "started", "start"));
    }
    let text = match machine.service.start().await? {
        Some(true) => "Started the Ortres service.",
        Some(false) => "The Ortres service is already running.",
        None => NOT_INSTALLED,
    };
    Ok(text.to_owned())
}

async fn uninstall(machine: &Machine) -> Result<String, Failure> {
    // A unit that cannot be read can still be removed; only one known to serve another home stays.
    let status = machine.service.status().await.unwrap_or_default();
    if let Some(other) = status.other_base_dir {
        return Ok(other_home_text(&other, "removed", "remove"));
    }
    let is_removed = machine.service.uninstall().await.map_err(told)?;
    let text = if is_removed {
        "Removed the Ortres service."
    } else {
        NOT_INSTALLED
    };
    Ok(text.to_owned())
}

/// The commands that the hints name.
struct Hints {
    install: String,
    restart: String,
    update: String,
}

/// `formatServiceStatus`.
fn status_text(
    status: &BootServiceStatus,
    own_version: &str,
    hints: &Hints,
    protection: Option<&Protection>,
) -> String {
    let mut lines = vec!["Ortres service".to_owned()];
    if !status.supported {
        lines.push("  Status: unavailable on this machine".to_owned());
        lines.push(
            "  Supported on: Linux with systemd, macOS with launchd, Windows with Task Scheduler"
                .to_owned(),
        );
        return lines.join("\n");
    }
    if !status.installed {
        lines.push("  Status: not installed".to_owned());
        lines.push(format!("  Next: Run `{}`.", hints.install));
        return lines.join("\n");
    }
    if let Some(other) = &status.other_base_dir {
        let option = format_boot_service_base_dir_option(other);
        lines.push("  Status: installed for another T3 home".to_owned());
        lines.push(format!("  Base dir: {other}"));
        lines.push(format!("  Next: Pass `{option}` to manage it."));
        return lines.join("\n");
    }
    let installed = status.installed_version.as_deref().unwrap_or(own_version);
    let is_newer = !status.current && compare_exact_service_versions(installed, own_version) > 0;
    let state = if is_newer {
        format!("installed · t3@{installed} (newer than this t3@{own_version} CLI)")
    } else if status.current {
        format!("installed · t3@{installed}")
    } else {
        "needs an update or repair".to_owned()
    };
    lines.push(format!("  Status: {state}"));
    lines.push(format!("  Unit: {}", status.unit_path));
    lines.push(format!("  Logs: {}", status.log_path));
    lines.extend(protection.into_iter().flat_map(Protection::lines));
    let commands = Some((hints.install.as_str(), hints.restart.as_str()));
    for problem in status.problems.iter().flatten() {
        let text = format_boot_service_problem(*problem, commands);
        lines.push(format!("  [{}] {text}", problem.as_str()));
    }
    if is_newer {
        lines.push(format!(
            "  Next: Run `{}` to match it, or pass `--allow-downgrade` to `{}` explicitly.",
            hints.update, hints.install
        ));
    } else if !status.current {
        lines.push(format!("  Next: Run `{}` to repair it.", hints.install));
    }
    lines.join("\n")
}

pub async fn answer(
    invocation: &Invocation,
    host: &Host,
    home: &Home,
    machine: &Machine,
) -> Result<String, Failure> {
    match invocation.path[..] {
        [_, "install"] => install(invocation, host, home, machine).await,
        [_, "restart"] => restart(machine).await,
        [_, "stop"] => stop(invocation, host, machine).await,
        [_, "start"] => start(machine).await,
        [_, "uninstall"] => uninstall(machine).await,
        _ => {
            let status = machine.status().await?;
            let version = version();
            let installed = status.installed_version.as_deref().unwrap_or(&version);
            let hints = Hints {
                install: command(invocation, host, "service install", &[]),
                restart: command(invocation, host, "service restart", &[]),
                update: command(invocation, host, "update", &[installed]),
            };
            let protection = if status.installed && host_process::platform() == "linux" {
                let protector = Protector::new(Arc::clone(&machine.system));
                protector.read(&status.unit_path).await
            } else {
                None
            };
            Ok(status_text(&status, &version, &hints, protection.as_ref()))
        }
    }
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let machine = Machine::of_process(&home).await;
    println!("{}", answer(invocation, host, &home, &machine).await?);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "service_tests.rs"]
mod tests;
