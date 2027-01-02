//! Port of `apps/server/src/cloud/serviceProtection.ts` and of `t3 service protect`: systemd
//! drop-ins that keep the server when agents fill the memory of a Linux machine.

use std::io::{BufRead, IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ortres_shared::host_process;

use super::Failure;
use super::home::{Home, Host};
use super::parse::Invocation;
use super::service::{Machine, command};
use crate::cloud::boot_service::BOOT_SERVICE_UNIT_FILE;
use crate::cloud::boot_service::takeover::System;
use crate::cloud::user_manager_oom::RESTORE_OOMD_WATCH_SCRIPT;
use crate::process_runner::ProcessRunInput;

const DROP_IN: &str = "90-ortres-protect.conf";
const SYSTEM_UNIT_DIR: &str = "/etc/systemd/system";
const REMOTE_ACCESS_UNITS: [&str; 3] = ["tailscaled.service", "ssh.service", "sshd.service"];

/// Covers `app.slice` (the server's 1536M) and `init.scope` (the user manager's 256M).
const USER_CHAIN_LOW: &str = "MemoryLow=2G";
/// Near the floor, but unlike -1000 the kernel can still kill it as a last resort.
const PROTECTED_OOM_SCORE: &str = "OOMScoreAdjust=-900";

const UNSUPPORTED: &str = "Service protection needs Linux with systemd.";
const NOT_AS_ROOT: &str = "Run `t3 service protect` as the user that runs Ortres, without sudo. It asks for sudo when it needs root.";
const MEMORY_CONTROLLER_DISABLED: &str = "the kernel's memory cgroup controller is disabled. Add `cgroup_enable=memory` to the kernel command line and reboot.";
const INTRODUCTION: &str = "Keeps Ortres running when agents fill this machine's memory:
  - reserves memory for the Ortres server, so the kernel takes memory from agents first
  - makes the out-of-memory killer pick agents before the server
It adds systemd drop-in files and changes nothing else. Undo with `t3 service protect --undo`.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct DropIn {
    unit: String,
    path: String,
    contents: String,
    /// Host-wide, so undo keeps it while another user's protection remains.
    is_shared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    system_unit_dir: String,
    /// Written through sudo.
    system: Vec<DropIn>,
    /// Written before the manager's own score drops. Unset, a user manager hands its services its
    /// own score plus 100: -800 once it runs at -900.
    manager_defaults: DropIn,
    user: Vec<DropIn>,
    /// System units whose running main process takes its configured OOM score at once.
    oom_units: Vec<String>,
}

fn drop_in(directory: &str, unit: &str, section: &str, properties: &[&str]) -> DropIn {
    DropIn {
        unit: unit.to_owned(),
        path: format!("{directory}/{unit}.d/{DROP_IN}"),
        contents: format!("[{section}]\n{}\n", properties.join("\n")),
        is_shared: false,
    }
}

/// Memory protection only reaches the server when every ancestor cgroup grants it, and only root
/// can grant it on `user.slice` and the user manager.
fn plan(uid: u32, user_unit_dir: &str, remote: &[&str], system_unit_dir: &str) -> Plan {
    let manager = format!("user@{uid}.service");
    let system = |unit: &str, section: &str, properties: &[&str]| {
        drop_in(system_unit_dir, unit, section, properties)
    };
    let shared = |unit: &str, section: &str, properties: &[&str]| DropIn {
        is_shared: true,
        ..system(unit, section, properties)
    };
    let mut system_drop_ins = vec![
        shared("user.slice", "Slice", &[USER_CHAIN_LOW]),
        system(&format!("user-{uid}.slice"), "Slice", &[USER_CHAIN_LOW]),
        system(&manager, "Service", &[USER_CHAIN_LOW, PROTECTED_OOM_SCORE]),
    ];
    if !remote.is_empty() {
        system_drop_ins.push(shared("system.slice", "Slice", &["MemoryLow=512M"]));
    }
    let of_remote = ["MemoryLow=256M", PROTECTED_OOM_SCORE];
    system_drop_ins.extend(
        remote
            .iter()
            .map(|unit| shared(unit, "Service", &of_remote)),
    );
    let config_dir = user_unit_dir.strip_suffix("/user").unwrap_or(user_unit_dir);
    let mut oom_units = vec![manager];
    oom_units.extend(remote.iter().map(|unit| (*unit).to_owned()));
    Plan {
        system_unit_dir: system_unit_dir.to_owned(),
        system: system_drop_ins,
        manager_defaults: DropIn {
            unit: "user.conf".to_owned(),
            path: format!("{config_dir}/user.conf.d/{DROP_IN}"),
            contents: "[Manager]\nDefaultOOMScoreAdjust=200\n".to_owned(),
            is_shared: false,
        },
        user: vec![
            drop_in(user_unit_dir, "app.slice", "Slice", &["MemoryLow=1536M"]),
            drop_in(user_unit_dir, "init.scope", "Scope", &["MemoryLow=256M"]),
            drop_in(
                user_unit_dir,
                BOOT_SERVICE_UNIT_FILE,
                "Service",
                &[PROTECTED_OOM_SCORE],
            ),
        ],
        oom_units,
    }
}

fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Apply,
    Undo,
}

/// `renderPrivilegedScript`.
fn script_for_root(plan: &Plan, mode: Mode) -> String {
    let mut lines = vec!["set -e".to_owned()];
    let removal = |drop_in: &DropIn, indent: &str| {
        let folder = quoted(folder_of(&drop_in.path));
        [
            format!("{indent}rm -f {}", quoted(&drop_in.path)),
            format!("{indent}rmdir {folder} 2>/dev/null || true"),
        ]
    };
    match mode {
        Mode::Apply => {
            for DropIn { path, contents, .. } in &plan.system {
                lines.extend([
                    format!("mkdir -p {}", quoted(folder_of(path))),
                    format!("cat >{} <<'ORTRES_PROTECT'", quoted(path)),
                    contents.trim_end().to_owned(),
                    "ORTRES_PROTECT".to_owned(),
                ]);
            }
        }
        Mode::Undo => {
            let own = plan.system.iter().filter(|drop_in| !drop_in.is_shared);
            lines.extend(own.flat_map(|drop_in| removal(drop_in, "")));
            let system_unit_dir = quoted(&plan.system_unit_dir);
            lines.push(format!(
                "set -- {system_unit_dir}/user@*.service.d/{DROP_IN}"
            ));
            lines.push(r#"if [ ! -e "$1" ]; then"#.to_owned());
            // `then` needs a command, also when nothing shared is left.
            lines.push("  :".to_owned());
            let shared = plan.system.iter().filter(|drop_in| drop_in.is_shared);
            lines.extend(shared.flat_map(|drop_in| removal(drop_in, "  ")));
            lines.push("fi".to_owned());
        }
    }
    let units: Vec<_> = plan.oom_units.iter().map(|unit| quoted(unit)).collect();
    lines.push("systemctl daemon-reload".to_owned());
    // OOMScoreAdjust applies at exec; this gives running main processes the configured score.
    lines.push(format!("for unit in {}; do", units.join(" ")));
    lines.push(
        r#"  pid=$(systemctl show --property=MainPID --value "$unit")
  if [ "${pid:-0}" -gt 0 ]; then
    systemctl show --property=OOMScoreAdjust --value "$unit" >"/proc/$pid/oom_score_adj" || true
  fi
done
"#
        .to_owned(),
    );
    lines.join("\n")
}

/// What `systemctl show` says of one unit.
fn shown<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    let mut properties = block.lines().filter_map(|line| line.split_once('='));
    properties
        .find(|(property, _)| *property == name)
        .map(|(_, value)| value)
}

/// Loaded remote-access units by canonical name, so an alias such as `sshd.service` counts once.
fn loaded_remote_access_units(text: &str) -> Vec<&'static str> {
    let mut units = Vec::new();
    for block in text.split("\n\n") {
        if shown(block, "LoadState") != Some("loaded") {
            continue;
        }
        let id = shown(block, "Id");
        let known = REMOTE_ACCESS_UNITS
            .into_iter()
            .find(|unit| id == Some(*unit));
        if let Some(unit) = known.filter(|unit| !units.contains(unit)) {
            units.push(unit);
        }
    }
    units
}

/// Whether `path` is there, as far as this user can tell.
fn exists(drop_in: &DropIn) -> bool {
    Path::new(&drop_in.path).exists()
}

fn is_changed(changed: std::io::Result<()>) -> Result<(), Failure> {
    changed.map_err(|error| Failure(format!("Could not change systemd user settings: {error}")))
}

fn write_drop_ins(drop_ins: &[&DropIn]) -> Result<(), Failure> {
    for DropIn { path, contents, .. } in drop_ins {
        is_changed(std::fs::create_dir_all(folder_of(path)))?;
        is_changed(std::fs::write(path, contents))?;
    }
    Ok(())
}

fn remove_drop_ins(drop_ins: &[&DropIn]) -> Result<(), Failure> {
    for DropIn { path, .. } in drop_ins {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                is_changed(Err(error))?;
            }
            _ => {}
        }
        // It stays while it holds the settings of somebody else.
        let _ = std::fs::remove_dir(folder_of(path));
    }
    Ok(())
}

/// The plan narrowed to drop-ins that exist, for undo.
fn installed(plan: Plan) -> Option<Plan> {
    let has_defaults = exists(&plan.manager_defaults);
    let system: Vec<_> = plan.system.into_iter().filter(exists).collect();
    let user: Vec<_> = plan.user.into_iter().filter(exists).collect();
    (has_defaults || !system.is_empty() || !user.is_empty()).then_some(Plan {
        system,
        user,
        ..plan
    })
}

fn listed(drop_ins: &[&DropIn]) -> String {
    let lines = drop_ins.iter().map(|DropIn { path, contents, .. }| {
        let properties: Vec<_> = contents.lines().skip(1).collect();
        format!("  {path}: {}", properties.join(" "))
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// What the kernel applies to the running service, whoever configured it.
#[derive(Debug, PartialEq, Eq)]
pub struct Protection {
    memory_controller_available: bool,
    /// The first cgroup from the top that grants the server no memory protection.
    unprotected: Option<String>,
    oom_score: Option<String>,
    set_by_protect: bool,
}

impl Protection {
    /// `formatProtection`.
    pub fn lines(&self) -> Vec<String> {
        let memory = if !self.memory_controller_available {
            format!("unavailable, {MEMORY_CONTROLLER_DISABLED}")
        } else if let Some(cgroup) = &self.unprotected {
            format!("off, {cgroup} grants none. Run `t3 service protect`.")
        } else if self.set_by_protect {
            "on (t3 service protect)".to_owned()
        } else {
            "on".to_owned()
        };
        let mut lines = vec![format!("  Memory protection: {memory}")];
        lines.extend((self.oom_score.iter()).map(|score| format!("  OOM score: {score}")));
        lines
    }
}

/// Runs a script as root and gives its exit code.
type AsRoot = Box<dyn Fn(&str) -> Result<Option<i32>, String>>;

/// `sudo` in this terminal, where it asks for a password.
fn with_sudo(script: &str) -> Result<Option<i32>, String> {
    if cfg!(test) {
        return Err("a test must not ask this machine".to_owned());
    }
    let status = std::process::Command::new("sudo")
        .args(["/bin/sh", "-c", script])
        .status();
    status
        .map(|status| status.code())
        .map_err(|error| error.to_string())
}

/// This machine as far as the protection touches it.
pub struct Protector {
    system: Arc<dyn System>,
    as_root: AsRoot,
    cgroups: PathBuf,
    processes: PathBuf,
    system_unit_dir: String,
    restart_command: String,
}

impl Protector {
    pub fn new(system: Arc<dyn System>) -> Self {
        Self {
            system,
            as_root: Box::new(with_sudo),
            cgroups: PathBuf::from("/sys/fs/cgroup"),
            processes: PathBuf::from("/proc"),
            system_unit_dir: SYSTEM_UNIT_DIR.to_owned(),
            restart_command: "t3 service restart".to_owned(),
        }
    }

    /// The command the protect and undo messages name, for the home this run manages.
    pub fn with_restart(mut self, restart: String) -> Self {
        self.restart_command = restart;
        self
    }

    async fn run(&self, step: &str, command: &str, args: &[&str]) -> Result<String, Failure> {
        let input = ProcessRunInput {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            cwd: None,
            spawn_cwd: None,
            timeout: Some("30 seconds".to_owned()),
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        };
        match self.system.run(input).await {
            Ok(output) if output.code == Some(0) => Ok(output.stdout),
            Ok(output) => Err(ended(step, output.code)),
            Err(_) => Err(ended(step, None)),
        }
    }

    /// `None` when there is no systemd system manager to ask.
    async fn remote_access_units(&self) -> Option<Vec<&'static str>> {
        let mut args = vec!["show", "--property=Id,LoadState"];
        args.extend(REMOTE_ACCESS_UNITS);
        let shown = self.run("list remote-access services", "systemctl", &args);
        Some(loaded_remote_access_units(&shown.await.ok()?))
    }

    async fn reload_user_manager(&self) -> Result<(), Failure> {
        let args = ["--user", "daemon-reload"];
        let reloaded = self.run("reload systemd user units", "systemctl", &args);
        reloaded.await?;
        let args = ["-c", RESTORE_OOMD_WATCH_SCRIPT];
        let _ = self
            .run("restore systemd-oomd's watch", "/bin/sh", &args)
            .await;
        Ok(())
    }

    fn run_as_root(&self, plan: &Plan, mode: Mode) -> Result<(), Failure> {
        const STEP: &str = "change the system's service settings";
        match (self.as_root)(&script_for_root(plan, mode)) {
            Ok(Some(0)) => Ok(()),
            Ok(code) => Err(ended(STEP, code)),
            Err(error) => Err(Failure(format!("Could not {STEP}: {error}"))),
        }
    }

    async fn apply(&self, plan: &Plan) -> Result<(), Failure> {
        let had_defaults = exists(&plan.manager_defaults);
        write_drop_ins(&[&plan.manager_defaults])?;
        if let Err(error) = self.run_as_root(plan, Mode::Apply) {
            // A partial run may already have lowered the manager; its default must then stay.
            let mut managers = (plan.system.iter()).filter(|it| it.unit.starts_with("user@"));
            if !had_defaults && !managers.any(exists) {
                let _ = remove_drop_ins(&[&plan.manager_defaults]);
            }
            return Err(error);
        }
        write_drop_ins(&plan.user.iter().collect::<Vec<_>>())?;
        self.reload_user_manager().await
    }

    async fn remove(&self, plan: &Plan) -> Result<(), Failure> {
        remove_drop_ins(&plan.user.iter().collect::<Vec<_>>())?;
        self.reload_user_manager().await?;
        if !plan.system.is_empty() {
            self.run_as_root(plan, Mode::Undo)?;
        }
        remove_drop_ins(&[&plan.manager_defaults])?;
        self.reload_user_manager().await
    }

    /// False when the kernel lacks the memory cgroup controller (Raspberry Pi OS disables it by
    /// default), so only OOM scores can apply. True when unknown.
    fn has_memory_controller(&self) -> bool {
        let controllers = std::fs::read_to_string(self.cgroups.join("cgroup.controllers"));
        controllers.map_or(true, |controllers| {
            controllers.split_whitespace().any(|name| name == "memory")
        })
    }

    /// `readProtection`. `None` when the service does not run.
    pub async fn read(&self, unit_path: &str) -> Option<Protection> {
        let property = "--property=ControlGroup,MainPID";
        let args = ["--user", "show", BOOT_SERVICE_UNIT_FILE, property];
        let shown_unit = self.run("read the service's cgroup", "systemctl", &args);
        let shown_unit = shown_unit.await.ok()?;
        let control_group = shown(&shown_unit, "ControlGroup").unwrap_or_default();
        let cgroups: Vec<_> = control_group
            .split('/')
            .filter(|name| !name.is_empty())
            .collect();
        if cgroups.is_empty() {
            return None;
        }
        let read = |path: PathBuf| {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            text.trim().to_owned()
        };
        let grants = |path: PathBuf| !matches!(read(path).as_str(), "" | "0");
        let memory_controller_available = self.has_memory_controller();
        let mut folder = self.cgroups.clone();
        let unprotected = cgroups.into_iter().find(|name| {
            folder.push(name);
            !grants(folder.join("memory.low")) && !grants(folder.join("memory.min"))
        });
        let pid = shown(&shown_unit, "MainPID").and_then(|pid| pid.trim().parse::<u32>().ok());
        let score = pid.filter(|pid| *pid > 0).map(|pid| {
            let process = self.processes.join(pid.to_string());
            read(process.join("oom_score_adj"))
        });
        let own = format!("{unit_path}.d/{DROP_IN}");
        Some(Protection {
            memory_controller_available,
            unprotected: unprotected
                .filter(|_| memory_controller_available)
                .map(str::to_owned),
            oom_score: score.filter(|score| !score.is_empty()),
            set_by_protect: Path::new(&own).exists(),
        })
    }

    async fn undo(
        &self,
        plan: Plan,
        say: &mut dyn FnMut(&str),
        confirm: &mut dyn FnMut(&str) -> Result<bool, Failure>,
    ) -> Result<(), Failure> {
        let Some(installed) = installed(plan) else {
            say("Ortres service protection is not set up.");
            return Ok(());
        };
        let mut lines = vec!["Removes:".to_owned()];
        let drop_ins = installed.system.iter().chain(&installed.user);
        for drop_in in drop_ins.chain([&installed.manager_defaults]) {
            let kept = if drop_in.is_shared {
                " (kept while another user is protected)"
            } else {
                ""
            };
            lines.push(format!("  {}{kept}", drop_in.path));
        }
        say(&lines.join("\n"));
        if !confirm("Remove Ortres service protection?")? {
            return Ok(());
        }
        self.remove(&installed).await?;
        say(&format!(
            "Removed Ortres service protection. The server's OOM score returns to normal after `{}`.",
            self.restart_command
        ));
        Ok(())
    }

    /// `serviceProtectCommand`, for a user who is not root. `confirm` asks, unless `--yes`.
    async fn protect(
        &self,
        uid: u32,
        unit_path: &str,
        undoes: bool,
        say: &mut dyn FnMut(&str),
        confirm: &mut dyn FnMut(&str) -> Result<bool, Failure>,
    ) -> Result<(), Failure> {
        let remote = self.remote_access_units().await;
        let (Some(remote), false) = (remote, unit_path.is_empty()) else {
            say(UNSUPPORTED);
            return Ok(());
        };
        let user_unit_dir = folder_of(unit_path);
        let plan_with = |remote: &[&str]| plan(uid, user_unit_dir, remote, &self.system_unit_dir);
        if undoes {
            let all = plan_with(&REMOTE_ACCESS_UNITS);
            return self.undo(all, say, confirm).await;
        }
        say(INTRODUCTION);
        let names: Vec<_> = remote
            .iter()
            .map(|unit| unit.trim_end_matches(".service"))
            .collect();
        let question = format!(
            "Also protect {} so you can still reach this machine under memory pressure?",
            names.join(" and ")
        );
        let protects_remote = !remote.is_empty() && confirm(&question)?;
        let protected: &[&str] = if protects_remote { &remote } else { &[] };
        let plan = plan_with(protected);
        let system: Vec<_> = plan.system.iter().collect();
        let mut own = vec![&plan.manager_defaults];
        own.extend(&plan.user);
        say(&format!(
            "Drop-ins it writes, as root through sudo:\n{}\nAs you:\n{}",
            listed(&system),
            listed(&own)
        ));
        let has_memory_controller = self.has_memory_controller();
        if !has_memory_controller {
            say(&format!(
                "Only the OOM scores can apply: {MEMORY_CONTROLLER_DISABLED}"
            ));
        }
        if !confirm("Apply these settings?")? {
            return Ok(());
        }
        self.apply(&plan).await?;
        say(&if has_memory_controller {
            format!(
                "Protected Ortres. Memory protection applies now; the server takes its OOM score after `{}`. Undo with `t3 service protect --undo`.",
                self.restart_command
            )
        } else {
            format!(
                "Protected Ortres's OOM score; the server takes it after `{}`. Memory protection applies once the kernel's memory controller is enabled. Undo with `t3 service protect --undo`.",
                self.restart_command
            )
        });
        Ok(())
    }
}

fn ended(step: &str, code: Option<i32>) -> Failure {
    Failure(match code {
        Some(code) => format!("Could not {step} (exit code {code})."),
        None => format!("Could not {step}."),
    })
}

fn ask(question: &str, input: &mut impl BufRead, output: &mut impl Write) -> std::io::Result<bool> {
    write!(output, "{question} [y/N] ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    let answer = answer.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

fn ask_here(question: &str) -> Result<bool, Failure> {
    let (input, output) = (std::io::stdin(), std::io::stdout());
    if !input.is_terminal() || !output.is_terminal() {
        return Err(Failure::from(
            "Not a terminal, so nothing was changed. Rerun with --yes to confirm from a script."
                .to_owned(),
        ));
    }
    let answer = ask(question, &mut input.lock(), &mut output.lock());
    answer.map_err(|error| Failure(error.to_string()))
}

/// What there is to say before the home is looked for, which could make folders that root owns.
fn refusal(platform: &str, uid: Option<u32>) -> Option<&'static str> {
    if platform != "linux" || uid.is_none() {
        return Some(UNSUPPORTED);
    }
    (uid == Some(0)).then_some(NOT_AS_ROOT)
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let uid = host_process::user_id();
    let refusal = refusal(host_process::platform(), uid);
    let (None, Some(uid)) = (refusal, uid) else {
        let text = if refusal == Some(NOT_AS_ROOT) {
            format!(
                "Run `{}` as the user that runs Ortres, without sudo. It asks for sudo when it needs root.",
                command(invocation, host, "service protect", &[])
            )
        } else {
            refusal.unwrap_or(UNSUPPORTED).to_owned()
        };
        println!("{text}");
        return Ok(());
    };
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let machine = Machine::of_process(&home).await;
    let unit_path = machine.status().await?.unit_path;
    let says_yes = invocation.is_on("yes");
    let restart = command(invocation, host, "service restart", &[]);
    let protector = Protector::new(Arc::clone(&machine.system)).with_restart(restart);
    let mut say = |line: &str| println!("{line}");
    let mut confirm = |question: &str| {
        if says_yes {
            return Ok(true);
        }
        ask_here(question)
    };
    let undoes = invocation.is_on("undo");
    let done = protector.protect(uid, &unit_path, undoes, &mut say, &mut confirm);
    done.await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "service_protection_tests.rs"]
mod tests;
