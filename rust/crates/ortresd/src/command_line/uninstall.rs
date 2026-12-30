//! Port of `apps/server/src/cli/uninstall.ts`. It stops the service, and then owns the home before
//! anything is deleted, so a server that runs keeps its programs and its data.

use std::io::{BufRead, ErrorKind, IsTerminal as _, Write};
use std::path::{Path, PathBuf};

use ortres_fs::read_file::node_realpath;
use ortres_shared::host_process;

use super::Failure;
use super::home::{Home, Host};
use super::parse::Invocation;
use super::service::{Machine, other_home_text};
use super::uninstall_places::{desktop_shims, found, is_desktop_shim, refuse_other_folder};
use crate::cloud::boot_service::takeover::told;
use crate::cloud::pinned_runtime::pinned_runtime_versions_dir;
use crate::cloud::published_archive::{
    PINNED_RUNTIME_LAUNCHERS_FILE, find_posix_launcher, generated_windows_shim_target,
    is_version_executable, read_posix_launcher_target, resolve_launcher_path,
};

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    service: bool,
    /// The home that the installed service has, if it is another one.
    other_home: Option<String>,
    launchers: Vec<String>,
    runtime: Option<PathBuf>,
    /// With `--all`.
    complete: Option<Complete>,
}

/// What goes besides.
#[derive(Debug, PartialEq, Eq)]
struct Complete {
    /// The whole home, if it is there.
    base_dir: Option<PathBuf>,
    desktop_shims: Vec<PathBuf>,
    /// The desktop app with its profiles, caches, and settings.
    others: Vec<PathBuf>,
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| found.file_type().is_symlink())
}

fn versions_dir(home: &Home) -> String {
    let versions = pinned_runtime_versions_dir(&home.base_dir.to_string_lossy());
    versions.to_string_lossy().into_owned()
}

/// Whether it is a link or an unedited script into the versions of this home.
fn owns_launcher(launcher: &str, versions_dir: &str) -> bool {
    let targets = if cfg!(windows) {
        let contents = std::fs::read_to_string(launcher).ok();
        vec![contents.and_then(|contents| generated_windows_shim_target(&contents))]
    } else {
        let script = read_posix_launcher_target(launcher);
        let folder = Path::new(launcher).parent().unwrap_or(Path::new("/"));
        let link = std::fs::read_link(launcher).ok();
        vec![
            // Also one to a version that is gone.
            link.map(|link| folder.join(link).to_string_lossy().into_owned()),
            node_realpath(launcher).ok(),
            script.as_deref().and_then(|path| node_realpath(path).ok()),
            script,
        ]
    };
    let real = node_realpath(versions_dir).unwrap_or_else(|_| versions_dir.to_owned());
    targets.iter().flatten().any(|target| {
        is_version_executable(versions_dir, target) || is_version_executable(&real, target)
    })
}

fn launchers(host: &Host, home: &Home) -> Vec<String> {
    let versions = versions_dir(home);
    let process = host.process();
    let mut found = Vec::new();
    if cfg!(windows) {
        // The one it was started from is one of these; no other could run once this is done.
        let folders = process.environment.iter().filter(|(name, _)| {
            let known = ["ORTRES_INSTALL_BIN_DIR", "PATH"];
            known.iter().any(|known| name.eq_ignore_ascii_case(known))
        });
        for folder in folders.flat_map(|(_, folders)| std::env::split_paths(folders)) {
            if folder.is_absolute() {
                found.push(folder.join("t3.cmd").to_string_lossy().into_owned());
            }
        }
    } else {
        let variables = process.environment.iter();
        let environment: Vec<_> = variables
            .map(|(name, value)| (name.clone(), Some(value.clone())))
            .collect();
        let cwd = &process.working_directory;
        let started = resolve_launcher_path(
            &process.invoked_as,
            cwd,
            &environment,
            host_process::platform(),
        );
        found.extend(started.and_then(|started| {
            find_posix_launcher(&started, &versions, cwd, &environment, &host.home_directory)
        }));
    }
    let recorded = home
        .base_dir
        .join("runtime")
        .join(PINNED_RUNTIME_LAUNCHERS_FILE);
    let recorded = std::fs::read_to_string(recorded).unwrap_or_default();
    let recorded = recorded
        .lines()
        .filter(|line| Path::new(line).is_absolute());
    found.extend(recorded.map(str::to_owned));
    let mut owned: Vec<String> = Vec::new();
    for launcher in found {
        if !owned.contains(&launcher) && owns_launcher(&launcher, &versions) {
            owned.push(launcher);
        }
    }
    owned
}

fn plan_complete(host: &Host, home: &Home, platform: &str) -> Result<Complete, Failure> {
    let base_dir = &home.base_dir;
    if is_link(base_dir) {
        return Err(Failure::from(format!(
            "{} is a link, so nothing was removed. Pass --base-dir with the folder it leads to.",
            base_dir.display()
        )));
    }
    let is_there = base_dir.exists();
    if is_there {
        refuse_other_folder(home, host)?;
    }
    Ok(Complete {
        base_dir: is_there.then(|| base_dir.clone()),
        desktop_shims: desktop_shims(platform, host),
        others: found(platform, host),
    })
}

/// `complete` is the platform whose places `--all` looks in.
async fn plan(
    host: &Host,
    home: &Home,
    machine: &Machine,
    complete: Option<&str>,
) -> Result<Plan, Failure> {
    let status = machine.status().await?;
    let runtime = home.base_dir.join("runtime");
    if is_link(&runtime) {
        return Err(Failure::from(format!(
            "{} is a link out of this T3 home, so nothing was removed. Remove the link yourself, then retry.",
            runtime.display()
        )));
    }
    let complete = complete
        .map(|platform| plan_complete(host, home, platform))
        .transpose()?;
    Ok(Plan {
        complete,
        service: status.installed && status.other_base_dir.is_none(),
        other_home: status.other_base_dir,
        launchers: launchers(host, home),
        runtime: runtime.exists().then_some(runtime),
    })
}

impl Plan {
    fn is_empty(&self) -> bool {
        let has_more = self.complete.as_ref().is_some_and(|complete| {
            complete.base_dir.is_some()
                || !complete.desktop_shims.is_empty()
                || !complete.others.is_empty()
        });
        !self.service && self.launchers.is_empty() && self.runtime.is_none() && !has_more
    }

    fn text(&self, home: &Home) -> String {
        let mut lines = vec!["This will remove:".to_owned()];
        if self.service {
            lines.push("  the background service (stopping it first)".to_owned());
        }
        let launchers = self.launchers.iter();
        lines.extend(launchers.map(|launcher| format!("  the launcher at {launcher}")));
        if let Some(complete) = &self.complete {
            let shims = complete.desktop_shims.iter().map(|shim| shim.display());
            lines.extend(shims.map(|shim| format!("  the desktop CLI launcher at {shim}")));
            if let Some(base_dir) = &complete.base_dir {
                let base_dir = base_dir.display();
                lines.push(format!(
                    "  all Ortres data, settings, and versions under {base_dir}"
                ));
            }
            let others = complete.others.iter();
            lines.extend(others.map(|other| format!("  {}", other.display())));
            return lines.join("\n");
        }
        if let Some(runtime) = &self.runtime {
            let runtime = runtime.display();
            lines.push(format!("  every downloaded version under {runtime}"));
        }
        lines.push(format!(
            "Your projects, threads, and settings under {} are kept. Pass --all to remove Ortres completely, including user data, caches, preferences, and the desktop app.",
            home.state_dir.display()
        ));
        lines.join("\n")
    }
}

fn is_confirmed(
    question: &str,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> std::io::Result<bool> {
    write!(output, "{question} [y/N] ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Removes a link, and one inside a folder, not what it leads to.
fn delete(path: &Path) -> Result<(), Failure> {
    let deleted = std::fs::symlink_metadata(path).and_then(|found| {
        if found.is_dir() {
            return std::fs::remove_dir_all(path);
        }
        // On Windows a link to a folder goes as a folder.
        std::fs::remove_file(path).or_else(|error| std::fs::remove_dir(path).map_err(|_| error))
    });
    match deleted {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(Failure::from(format!(
            "Could not remove {}: {error}",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// Windows refuses to delete a program that runs, so its folder goes once this one has ended.
fn delete_or_schedule(
    folder: &Path,
    machine: &Machine,
    say: &mut impl FnMut(String),
) -> Result<(), Failure> {
    let shown = folder.display();
    let runs_from_it = || {
        let program = std::fs::canonicalize(&machine.program).ok()?;
        Some(program.starts_with(std::fs::canonicalize(folder).ok()?))
    };
    if cfg!(windows) && runs_from_it() == Some(true) {
        machine.system.remove_later(folder).map_err(|error| {
            format!("Could not schedule removal of {shown}: {error}. Delete it yourself once this window is closed.")
        })?;
        say(format!("{shown} will be removed once the CLI exits."));
        return Ok(());
    }
    delete(folder)?;
    say(format!("Removed {shown}."));
    Ok(())
}

/// `say` gets each line once what it tells is done.
async fn remove(
    plan: &Plan,
    home: &Home,
    machine: &Machine,
    say: &mut impl FnMut(String),
) -> Result<(), Failure> {
    if machine.service.runs_this() {
        return Err(Failure::from(
            "This session runs inside the service that would be removed. Run this in a terminal outside Ortres.".to_owned(),
        ));
    }
    let owning = machine
        .service
        .stop_and_own(&machine.system, &home.state_dir);
    let is_there = plan.service || home.base_dir.exists();
    // Owning a home makes its folder.
    let held = if is_there {
        let owned = owning.await;
        Some(owned.map_err(|error| format!("{error} Nothing was removed."))?)
    } else {
        None
    };
    if plan.service {
        // The question can wait a long time.
        if machine.status().await?.other_base_dir.is_some() {
            say("Left the background service: it now serves another T3 home.".to_owned());
        } else {
            machine.service.uninstall().await.map_err(told)?;
            say("Removed the background service.".to_owned());
        }
    }
    let versions = versions_dir(home);
    for launcher in &plan.launchers {
        if !owns_launcher(launcher, &versions) {
            say(format!(
                "Left {launcher}: it no longer runs this installation."
            ));
            continue;
        }
        std::fs::remove_file(launcher)
            .map_err(|error| format!("Could not remove the launcher at {launcher}: {error}"))?;
        say(format!("Removed {launcher}."));
    }
    let mut folder = plan.runtime.clone();
    if let Some(complete) = &plan.complete {
        for shim in &complete.desktop_shims {
            let shown = shim.display();
            if is_desktop_shim(shim) {
                delete(shim)?;
                say(format!("Removed {shown}."));
            } else {
                say(format!("Left {shown}: it no longer runs the desktop app."));
            }
        }
        for other in &complete.others {
            delete_or_schedule(other, machine, say)?;
        }
        folder = home.base_dir.exists().then(|| home.base_dir.clone());
        // Windows deletes no file that is open.
        if cfg!(windows) {
            drop(held);
        }
    }
    let Some(folder) = &folder else {
        return Ok(());
    };
    if is_link(folder) {
        return Err(Failure::from(format!(
            "{} became a link out of this T3 home, so it was left.",
            folder.display()
        )));
    }
    delete_or_schedule(folder, machine, say)
}

fn tell_other_home(plan: &Plan) {
    if let Some(other) = &plan.other_home {
        println!("{}", other_home_text(other, "removed", "remove"));
    }
}

/// Off until the maintainers have decided what `--all` may delete; worktrees can hold unsaved work.
const REMOVES_DATA: bool = false;

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    if invocation.is_on("all") && !REMOVES_DATA {
        return Err(Failure::from(
            "--all is not available in this version, so nothing was removed. Without it, uninstall keeps your projects, threads, and settings."
                .to_owned(),
        ));
    }
    let complete = invocation.is_on("all").then(host_process::platform);
    let home = Home::find(host, invocation.flag("base-dir"))?;
    let machine = Machine::of_process(&home).await;
    let plan = plan(host, &home, &machine, complete).await?;
    if plan.is_empty() {
        println!(
            "Nothing to remove: Ortres is not installed for {}.",
            home.base_dir.display()
        );
        tell_other_home(&plan);
        return Ok(());
    }
    println!("{}", plan.text(&home));
    if !invocation.is_on("yes") {
        let (input, output) = (std::io::stdin(), std::io::stdout());
        if !input.is_terminal() || !output.is_terminal() {
            return Err(Failure::from(
                "Not a terminal, so nothing was removed. Rerun with --yes to confirm from a script."
                    .to_owned(),
            ));
        }
        let question = if complete.is_some() {
            "Permanently remove Ortres and ALL its data from this machine?"
        } else {
            "Remove Ortres from this machine?"
        };
        let answer = is_confirmed(question, &mut input.lock(), &mut output.lock());
        if !answer.map_err(|error| error.to_string())? {
            println!("Left as is.");
            return Ok(());
        }
    }
    remove(&plan, &home, &machine, &mut |line| println!("{line}")).await?;
    let done = if complete.is_some() {
        "Ortres has been completely uninstalled."
    } else {
        "Ortres is uninstalled. Thanks for trying Ortres."
    };
    println!("\n{done}");
    tell_other_home(&plan);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "uninstall_tests.rs"]
mod tests;
