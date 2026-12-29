//! Port of `apps/server/src/cli/service.ts`, and `stop` and `start`, which Node has not. An
//! install takes the place of a service that runs Node, or puts that one back. `protect` is in
//! `service_protection`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::host_process;
use regex::Regex;
use serde_json::json;

use super::Failure;
use super::home::{Home, Host, version};
use super::pair::is_server;
use super::parse::Invocation;
use super::running_server::http_client;
use super::served_home;
use super::service_protection::{Protection, Protector};
use crate::auth::owner::opens_alone;
use crate::cloud::boot_service::boot_service_unit_path::{
    BootService, BootServiceInput, BootServiceRestart, BootServiceStatus,
    format_boot_service_base_dir_option, format_boot_service_problem,
};
use crate::cloud::boot_service::takeover::{
    Newcomer, NotTaken, System, TakenOver, context_of, told,
};
use crate::cloud::boot_service::with_stopped;
use crate::cloud::service_protocol::{SERVICE_ENV_FILE, compare_exact_service_versions};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::{
    self, ProcessRunError, ProcessRunInput, ProcessRunOutput, ProcessRunner, ProcessSpawnError,
};
use crate::service_launcher::service_log_path::read_service_environment;

const SERVICE_ENV_KEY: &str = r"^\s*(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=";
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
            let variable = |name: &str| std::env::var(name).ok();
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

/// `upsertServiceEnv`: sets entries of `service.env`, or removes those without a value, and keeps
/// every other line as it was written.
fn upsert_service_env(contents: &str, entries: &[(&str, Option<&str>)]) -> String {
    static KEY: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(SERVICE_ENV_KEY).ok());
    let source: Vec<&str> = contents.split('\n').collect();
    let mut written = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let (mut index, mut offset) = (0, 0);
    while let Some(line) = source.get(index) {
        let found = KEY.as_ref().and_then(|pattern| pattern.captures(line));
        let mut end = index + 1;
        if let Some(found) = &found {
            // A quoted value runs to its closing quote, also over lines.
            let value = line[found[0].len()..].trim_start_matches([' ', '\t', '\r']);
            let quote = value.chars().next();
            let after = &contents[offset + line.len()..];
            if let Some(quote) = quote.filter(|quote| "\"'`".contains(*quote))
                && !value[1..].contains(quote)
                && let Some(closing) = after.find(quote)
            {
                end += after[..closing].matches('\n').count();
            }
        }
        let span = source[index..end].join("\n");
        offset += span.len() + 1;
        index = end;
        let key = found.as_ref().map(|found| &found[1]);
        let entry = entries.iter().find(|(name, _)| Some(*name) == key);
        match entry {
            None => lines.push(span),
            Some((key, Some(value))) if !written.contains(key) => {
                written.push(*key);
                lines.push(format!("{key}={value}"));
            }
            Some(_) => {}
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    for (key, value) in entries {
        if let Some(value) = value.filter(|_| !written.contains(key)) {
            lines.push(format!("{key}={value}"));
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    lines.join("\n") + "\n"
}

/// `writeServiceEnv`.
pub fn write_service_env(home: &Home, entries: &[(&str, Option<&str>)]) -> Result<(), Failure> {
    let path = home.base_dir.join(SERVICE_ENV_FILE);
    let current = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => {
            let error = format!("Could not read {}: {error}", path.display());
            return Err(Failure::from(error));
        }
    };
    let next = upsert_service_env(&current, entries);
    if next == current {
        return Ok(());
    }
    std::fs::create_dir_all(&home.base_dir)
        .and_then(|()| std::fs::write(&path, next))
        .map_err(|error| Failure::from(format!("Could not write {}: {error}", path.display())))
}

/// A new service listens on this machine only, until somebody opens the local network.
async fn keep_to_this_machine(home: &Home) -> Result<(), Failure> {
    let base_dir = home.base_dir.to_string_lossy();
    let set = read_service_environment(&base_dir, &[]).await?;
    let mut names = set.iter().map(|(name, _)| name.as_str());
    if names.any(|name| matches!(name, "ORTRES_LAN" | "ORTRES_HOST")) {
        return Ok(());
    }
    write_service_env(home, &[("ORTRES_LAN", Some("false"))])
}

pub const SIGNS_NOBODY_IN: &str = "This version cannot sign anybody in without Node, so it does not become the service. Nothing was changed.";

impl Machine {
    /// Whether the service is this program, as it should be.
    pub fn is_current(&self, status: &BootServiceStatus) -> bool {
        status.current && status.other_base_dir.is_none() && self.service.has_program(&self.program)
    }

    /// `reconcileService`: what it did, or `None` when the service is this program already.
    pub async fn reconcile(
        &self,
        home: &Home,
        allow_downgrade: bool,
    ) -> Result<Option<TakenOver>, NotTaken> {
        if !self.signs_in {
            return Err(SIGNS_NOBODY_IN.to_owned().into());
        }
        let status = self.status().await.map_err(|Failure(error)| error)?;
        if self.is_current(&status) {
            return Ok(None);
        }
        if status.supported && !status.installed {
            let kept = keep_to_this_machine(home).await;
            kept.map_err(|Failure(error)| error)?;
        }
        let newcomer = Newcomer {
            program: &self.program,
            state_dir: &home.state_dir,
            allow_downgrade,
        };
        self.service
            .take_over(&self.system, newcomer)
            .await
            .map(Some)
    }
}

/// `formatServiceChange`.
pub fn change_text(taken: &TakenOver) -> String {
    let what = if taken.was_installed {
        "updated"
    } else {
        "installed"
    };
    let mut lines = vec![
        format!("Service {what} · t3@{}", version()),
        format!("Log: {}", taken.log_path),
    ];
    if let Some(backup) = &taken.backup {
        lines.push(format!("The database as it was before: {backup}"));
    }
    lines.join("\n")
}

/// Also `service update`, which Node keeps for those who knew it.
async fn install(
    invocation: &Invocation,
    host: &Host,
    home: &Home,
    machine: &Machine,
) -> Result<String, Failure> {
    let is_update = invocation.path[1..] == ["update"];
    let deprecated = if is_update {
        "`t3 service update` is deprecated: run `t3 update` to move to a newer release, or `t3 service install` to repair the service. Repairing now.\n"
    } else {
        ""
    };
    let taken = machine
        .reconcile(home, invocation.is_on("allow-downgrade"))
        .await
        .map_err(|error| Failure(format!("{deprecated}{}", error.reason)))?;
    let text = match taken {
        None => format!(
            "Ortres service is already {} t3@{} ({}).",
            if is_update { "using" } else { "installed with" },
            version(),
            machine.program.display()
        ),
        Some(taken) if taken.was_installed || is_update => change_text(&taken),
        Some(taken) => {
            let up = command(invocation, host, "up", &[]);
            format!(
                "{}\nRun `{up}` to choose how your other devices reach it.",
                change_text(&taken)
            )
        }
    };
    Ok(format!("{deprecated}{text}"))
}

/// Named for the same home.
pub fn command(invocation: &Invocation, host: &Host, name: &str, more: &[&str]) -> String {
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
        [_, "install" | "update"] => install(invocation, host, home, machine).await,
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
    let home = if invocation.path == ["service", "install"] {
        served_home::find(invocation, host).await?
    } else {
        Home::find(host, invocation.flag("base-dir"))?
    };
    let machine = Machine::of_process(&home).await;
    println!("{}", answer(invocation, host, &home, &machine).await?);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "service_tests.rs"]
mod tests;
