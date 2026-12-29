//! Port of `apps/server/src/cli/install.ts`: makes the version that runs the `t3` command, and
//! offers that to who runs it through npx, pnpm dlx or bunx. It writes one launcher; the PATH stays
//! with the user, who is shown a command for it.

use std::fs::OpenOptions;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ortres_fs::read_file::{node_realpath, resolve_absolute};
use ortres_shared::shell::is_command_available::{PathSetupInput, path_setup_command};
use ortres_shared::shell::resolve_command_path_on;

use super::Failure;
use super::home::Host;
use super::parse::Invocation;
use super::spec::{Command, command};
use crate::cli::invocation::{
    HostProcess, detect_cli_runner, resolve_cli_command, resolve_entry_path,
};
use crate::cloud::published_archive::{
    PINNED_RUNTIME_LAUNCHERS_FILE, generated_windows_shim_target, is_version_executable,
    posix_launcher_script, read_posix_launcher_target, record_pinned_runtime_launcher,
};

pub const COMMAND: Command = command(
    "install",
    "Install this version as the `t3` command.",
    &[],
    &[],
);

/// Agents can run commands in a terminal that nobody answers; no answer counts as no.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// Scripts and machine-readable output; a question would stall them or spoil their output.
const QUIET_FLAGS: [&str; 3] = ["--json", "--yes", "-y"];

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `<home>/runtime/versions/<version>/t3`, where the install scripts and the npm launcher put it.
struct Runtime<'a> {
    executable: &'a str,
    versions_dir: &'a Path,
    runtime_dir: &'a Path,
    home: &'a Path,
}

impl<'a> Runtime<'a> {
    fn of(process: &'a HostProcess) -> Option<Self> {
        let executable = process.executable_path.as_str();
        let versions_dir = Path::new(executable).parent()?.parent()?;
        let runtime_dir = versions_dir.parent()?;
        let is_named = versions_dir.ends_with("runtime/versions");
        // Beside Node this program has another name, and there `t3` has to stay Node's.
        (is_named && is_version_executable(&text(versions_dir), executable)).then_some(Self {
            executable,
            versions_dir,
            runtime_dir,
            home: runtime_dir.parent()?,
        })
    }

    fn declined_file(&self) -> PathBuf {
        self.runtime_dir.join("install-prompt-declined")
    }
}

/// Which `t3` the PATH runs.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    This,
    Other(String),
    Nothing,
}

#[derive(Debug, PartialEq, Eq)]
struct Installed {
    link: String,
    folder: String,
    found: Found,
    /// What adds the folder to the PATH.
    path_command: Option<String>,
}

fn launcher_name(is_windows: bool) -> &'static str {
    if is_windows { "t3.cmd" } else { "t3" }
}

fn variable<'a>(process: &'a HostProcess, name: &str) -> Option<&'a str> {
    process.environment.get(name).map(String::as_str)
}

fn path_entries(process: &HostProcess, is_windows: bool) -> Vec<&str> {
    let path = variable(process, "PATH").or_else(|| variable(process, "Path"));
    let entries = path.unwrap_or_default();
    if entries.is_empty() {
        return Vec::new();
    }
    entries.split(if is_windows { ';' } else { ':' }).collect()
}

/// The package folders of a runner are on the PATH while it runs; they are no installs.
fn is_runner_folder(folder: &str) -> bool {
    detect_cli_runner(&format!("{folder}/")).is_some()
}

fn is_runnable(process: &HostProcess, candidate: &Path) -> bool {
    resolve_command_path_on(&process.platform, &text(candidate), &process.environment).is_some()
}

fn resolve(base: &str, path: &str) -> String {
    resolve_absolute(&text(&Path::new(base).join(path)))
}

/// What the launcher there runs, if it is a link or a script like ours.
fn launcher_target(link: &Path, is_windows: bool) -> Option<String> {
    if is_windows {
        return generated_windows_shim_target(&std::fs::read_to_string(link).ok()?);
    }
    let Ok(target) = std::fs::read_link(link) else {
        return read_posix_launcher_target(&text(link));
    };
    // The version that a dangling link names was removed, and it is still ours.
    let folder = text(link.parent()?);
    node_realpath(&text(link))
        .ok()
        .or_else(|| Some(resolve(&folder, &text(&target))))
}

/// Without `is_occupied` it fails on a file that appeared since the check.
pub(super) fn write_launcher(
    link: &Path,
    folder: &Path,
    executable: &str,
    is_windows: bool,
    is_occupied: bool,
) -> io::Result<()> {
    if is_windows {
        let mut options = OpenOptions::new();
        options.write(true);
        if is_occupied {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let shim = format!("@echo off\r\n\"{executable}\" %*");
        return options.open(link)?.write_all(shim.as_bytes());
    }
    let mut staging = tempfile::Builder::new()
        .prefix(".t3-")
        .tempfile_in(folder)?;
    staging.write_all(posix_launcher_script(executable).as_bytes())?;
    #[cfg(unix)]
    staging
        .as_file()
        .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let placed = if is_occupied {
        staging.persist(link)
    } else {
        staging.persist_noclobber(link)
    };
    placed.map(drop).map_err(|error| error.error)
}

/// A `t3` earlier on the PATH runs instead, and a folder that is added goes last.
fn first_on_path(process: &HostProcess, folder: &str, recorded: &Path, is_windows: bool) -> Found {
    let normalize = |path: &str| {
        let path = resolve(&process.working_directory, path);
        if is_windows {
            path.to_lowercase()
        } else {
            path
        }
    };
    let own = normalize(folder);
    let names: &[&str] = if is_windows {
        &["t3.cmd", "t3.exe"]
    } else {
        &["t3"]
    };
    let mut takes_relative = !is_windows && !process.working_directory.is_empty();
    for entry in path_entries(process, is_windows) {
        let is_absolute = Path::new(entry).is_absolute();
        if is_absolute && normalize(entry) == own {
            return Found::This;
        }
        if !is_absolute && !takes_relative {
            continue;
        }
        let directory = if is_absolute {
            entry.to_owned()
        } else {
            resolve(&process.working_directory, entry)
        };
        if is_runner_folder(&directory) {
            continue;
        }
        for name in names {
            let candidate = Path::new(&directory).join(name);
            if !is_runnable(process, &candidate) {
                continue;
            }
            let candidate = text(&candidate);
            let resolved = node_realpath(&candidate).unwrap_or_else(|_| candidate.clone());
            if is_windows || normalize(&resolved) != normalize(&text(recorded)) {
                return Found::Other(candidate);
            }
            if is_absolute {
                return Found::This;
            }
            // Ours already won in this folder, so later relative entries lose.
            takes_relative = false;
        }
    }
    Found::Nothing
}

/// Replaces only a launcher of ours.
fn install(process: &HostProcess) -> Result<Installed, Failure> {
    let is_windows = process.platform == "win32";
    let Some(runtime) = Runtime::of(process) else {
        let script = if is_windows {
            "irm https://raw.githubusercontent.com/SOLLBAI/Ortres/main/scripts/install.ps1 | iex"
        } else {
            "curl -fsSL https://raw.githubusercontent.com/SOLLBAI/Ortres/main/scripts/install.sh | sh"
        };
        return Err(Failure::from(format!(
            "Only the standalone t3 can install itself. Use `{script}`, or Settings in the desktop app."
        )));
    };
    let executable = runtime.executable;
    // cmd.exe expands `%` and reads the shim in the OEM code page, so such a path would not run.
    if is_windows && (executable.contains('%') || !executable.is_ascii()) {
        return Err(Failure::from(format!(
            "A t3.cmd cannot run {executable}, because the path has % or non-ASCII characters. Keep using npx t3."
        )));
    }
    let told = variable(process, "ORTRES_INSTALL_BIN_DIR").map(str::trim);
    // Absolute, so the hint never adds a folder that changes with the working directory.
    let folder = match told.filter(|folder| !folder.is_empty()) {
        Some(folder) => resolve(&process.working_directory, folder),
        None => resolve(&process.home_directory, ".local/bin"),
    };
    let folder_path = Path::new(&folder);
    let name = launcher_name(is_windows);
    let link = folder_path.join(name);

    let versions_dir = text(runtime.versions_dir);
    // A link through a symlinked home still counts as ours.
    let real_versions_dir = node_realpath(&versions_dir).unwrap_or_else(|_| versions_dir.clone());
    let is_ours = |target: &str| {
        is_version_executable(&versions_dir, target)
            || is_version_executable(&real_versions_dir, target)
            // This home's desktop launcher, which install.sh also replaces.
            || Path::new(target) == runtime.home.join("bin").join(name)
    };
    // A dangling symlink takes the place too: writing the shim would follow it.
    let is_occupied = std::fs::symlink_metadata(&link).is_ok();
    if is_occupied && !launcher_target(&link, is_windows).is_some_and(|target| is_ours(&target)) {
        return Err(Failure::from(format!(
            "Another t3 is already at {}. Remove it, then run this again.",
            link.display()
        )));
    }

    std::fs::create_dir_all(folder_path)
        .map_err(|error| format!("Could not create {folder}. {error}"))?;
    write_launcher(&link, folder_path, executable, is_windows, is_occupied)
        .map_err(|error| format!("Could not write {}. {error}", link.display()))?;

    // Pruning keeps what recorded launchers point at.
    let real_folder = node_realpath(&folder).unwrap_or_else(|_| folder.clone());
    let recorded = Path::new(&real_folder).join(name);
    if record_pinned_runtime_launcher(&text(runtime.home), &text(&recorded)).is_err() {
        eprintln!(
            "Warning: could not record {} in {}. Cleanup may remove the version it runs.",
            recorded.display(),
            runtime
                .runtime_dir
                .join(PINNED_RUNTIME_LAUNCHERS_FILE)
                .display()
        );
    }

    let found = first_on_path(process, &folder, &recorded, is_windows);
    let path_command = if found != Found::Nothing {
        None
    } else if is_windows {
        // For this window only: changing the saved PATH would flatten its %VAR% entries. A `;`
        // would split the folder.
        (!folder.contains(';')).then(|| format!("$env:Path += ';{}'", folder.replace('\'', "''")))
    } else {
        let own = |name| variable(process, name).map(str::to_owned);
        path_setup_command(&PathSetupInput {
            directory: folder.clone(),
            home: process.home_directory.clone(),
            shell: own("SHELL"),
            platform: process.platform.clone(),
            config_home: own("XDG_CONFIG_HOME"),
            zdotdir: own("ZDOTDIR"),
        })
    };
    Ok(Installed {
        link: text(&link),
        folder,
        found,
        path_command,
    })
}

fn report(installed: &Installed, process: &HostProcess) -> Vec<String> {
    let Installed { link, folder, .. } = installed;
    let mut lines = vec![format!("Installed t3 {} at {link}.", process.version)];
    match (&installed.found, &installed.path_command) {
        (Found::Other(other), _) => lines.push(format!(
            "Another t3 at {other} runs first, so run {link} to use this one."
        )),
        (Found::This, _) => lines.push("Run `t3` to get started.".to_owned()),
        (Found::Nothing, None) => {
            lines.push(format!("Add {folder} to your PATH, then run `t3`."));
        }
        (Found::Nothing, Some(command)) if process.platform == "win32" => lines.extend([
            format!("{folder} is not on your PATH yet. In this PowerShell window, run:"),
            format!("  {command}"),
            "Then run `t3`. For new windows, add the folder to your PATH.".to_owned(),
        ]),
        (Found::Nothing, Some(command)) => lines.extend([
            format!("{folder} is not on your PATH yet. Add it with:"),
            format!("  {command}"),
            "Then open a new terminal and run `t3`.".to_owned(),
        ]),
    }
    lines
}

fn install_and_report(process: &HostProcess) -> Result<(), Failure> {
    let installed = install(process)?;
    for line in report(&installed, process) {
        println!("{line}");
    }
    Ok(())
}

pub fn run(host: &Host) -> Result<(), Failure> {
    install_and_report(&host.process())
}

/// `/proc/<pid>/stat` after the command name in parentheses: state ppid pgrp session tty_nr tpgid.
#[cfg(any(target_os = "linux", test))]
fn is_foreground_proc_stat(stat: &str) -> bool {
    let after_name = stat.rsplit_once(") ").map_or("", |(_, fields)| fields);
    let fields: Vec<_> = after_name.split(' ').collect();
    matches!((fields.get(2), fields.get(5)), (Some(group), Some(foreground)) if group == foreground)
}

/// Output of `ps -o tpgid=,pgid=`; tpgid is -1 without a controlling terminal.
#[cfg(any(target_os = "macos", test))]
fn is_foreground_ps(output: &str) -> bool {
    let mut fields = output.split_whitespace();
    matches!((fields.next(), fields.next()), (Some(foreground), Some(group)) if foreground == group)
}

/// The shell stops a background job (`npx t3 serve &`) that reads the terminal. Unknown counts as
/// one.
fn is_in_foreground() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/stat").is_ok_and(|stat| is_foreground_proc_stat(&stat))
    }
    #[cfg(target_os = "macos")]
    {
        // Absolute: under npx, the PATH starts with a project's node_modules/.bin.
        std::process::Command::new("/bin/ps")
            .args(["-o", "tpgid=,pgid=", "-p", &std::process::id().to_string()])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .is_ok_and(|output| is_foreground_ps(&String::from_utf8_lossy(&output.stdout)))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        cfg!(windows)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Yes,
    No,
    /// The end of the input. Ctrl+C ends the program itself.
    Quit,
    Missing,
}

/// Yes is the default.
fn answer_of(line: &str) -> Answer {
    match line.trim().to_ascii_lowercase().as_str() {
        _ if line.is_empty() => Answer::Quit,
        "" | "y" | "yes" => Answer::Yes,
        _ => Answer::No,
    }
}

/// A line of the terminal, or nothing in that time.
#[cfg(unix)]
fn read_line_within(timeout: Duration) -> Option<String> {
    use filedescriptor::{AsRawFileDescriptor as _, POLLIN, poll, pollfd};

    let input = io::stdin();
    let mut watched = [pollfd {
        fd: input.as_raw_file_descriptor(),
        events: POLLIN,
        revents: 0,
    }];
    // A terminal is ready once it has a whole line.
    if !poll(&mut watched, Some(timeout)).is_ok_and(|ready| ready > 0) {
        return None;
    }
    let mut line = String::new();
    input.read_line(&mut line).ok()?;
    Some(line)
}

/// The thread cannot be stopped, so after the timeout the next line that is typed goes to it.
#[cfg(not(unix))]
fn read_line_within(timeout: Duration) -> Option<String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        if io::stdin().read_line(&mut line).is_ok() {
            let _ = sender.send(line);
        }
    });
    receiver.recv_timeout(timeout).ok()
}

fn ask() -> Answer {
    let mut output = io::stdout();
    let question = "Install the t3 command? Then you can run `t3` directly. [Y/n] ";
    let asked = output
        .write_all(question.as_bytes())
        .and_then(|()| output.flush());
    if asked.is_err() {
        return Answer::Missing;
    }
    read_line_within(ANSWER_TIMEOUT).map_or(Answer::Missing, |line| answer_of(&line))
}

/// A no lasts until the next minor release: `0.2` covers `0.2.5` and `0.2.6-nightly.…`.
fn minor_release(version: &str) -> String {
    version.split('.').take(2).collect::<Vec<_>>().join(".")
}

struct Terminal<'a> {
    is_interactive: bool,
    is_in_foreground: &'a dyn Fn() -> bool,
    ask: &'a dyn Fn() -> Answer,
}

/// Any `t3` that is there already, ours even when off the PATH.
fn has_launcher(process: &HostProcess, runtime: &Runtime<'_>) -> bool {
    let is_windows = process.platform == "win32";
    let names: &[&str] = if is_windows {
        &["t3.cmd", "t3.exe"]
    } else {
        &["t3"]
    };
    let launchers = runtime.runtime_dir.join(PINNED_RUNTIME_LAUNCHERS_FILE);
    let launchers = std::fs::read_to_string(launchers).unwrap_or_default();
    let recorded = launchers.lines().map(PathBuf::from);
    let mut candidates: Vec<PathBuf> = recorded.filter(|path| path.is_absolute()).collect();
    candidates.push(runtime.home.join("bin").join(launcher_name(is_windows)));
    let folders = path_entries(process, is_windows)
        .into_iter()
        .filter(|folder| Path::new(folder).is_absolute() && !is_runner_folder(folder));
    candidates.extend(
        folders.flat_map(|folder| names.iter().map(move |name| Path::new(folder).join(name))),
    );
    candidates
        .iter()
        .any(|candidate| is_runnable(process, candidate))
}

/// Returns false when the user quits the question, so that the command does not run.
fn offer_with(
    args: &[String],
    command: Option<&str>,
    process: &HostProcess,
    terminal: &Terminal<'_>,
) -> bool {
    let is_set = |name| variable(process, name).is_some_and(|value| !value.is_empty());
    if !terminal.is_interactive || is_set("CI") || is_set("SUDO_USER") {
        return true;
    }
    // `npx --yes` asks for no questions; npm passes it on as npm_config_yes.
    if variable(process, "TERM") == Some("dumb")
        || variable(process, "npm_config_yes") == Some("true")
    {
        return true;
    }
    let is_quiet = |arg: &String| QUIET_FLAGS.contains(&arg.split('=').next().unwrap_or_default());
    if args.iter().any(is_quiet)
        || matches!(command, Some("install" | "uninstall" | "__ssh-helper"))
        || detect_cli_runner(&resolve_entry_path(process)).is_none()
    {
        return true;
    }
    let Some(runtime) = Runtime::of(process) else {
        return true;
    };
    if has_launcher(process, &runtime) {
        return true;
    }
    let declined_file = runtime.declined_file();
    let minor = minor_release(&process.version);
    let declined = std::fs::read_to_string(&declined_file).unwrap_or_default();
    if declined.trim() == minor || !(terminal.is_in_foreground)() {
        return true;
    }

    let hint = format!(
        "Run `{}` any time.",
        resolve_cli_command(process, "install")
    );
    // The question comes again when this cannot be kept.
    let keep_decline = || drop(std::fs::write(&declined_file, format!("{minor}\n")));
    match (terminal.ask)() {
        Answer::Quit => return false,
        Answer::Missing => {
            keep_decline();
            println!("\nNo answer, so t3 was not installed. {hint}\n");
        }
        Answer::No => {
            keep_decline();
            println!("Skipped. {hint}\n");
        }
        Answer::Yes => {
            if let Err(Failure(message)) = install_and_report(process) {
                keep_decline();
                eprintln!("Could not install t3: {message}");
            }
            println!();
        }
    }
    true
}

/// Before a command that a runner started at a terminal. Returns false when the user quits, so that
/// the command does not run.
pub fn offer(args: &[String], invocation: &Invocation, host: &Host) -> bool {
    let is_interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    if !is_interactive {
        return true;
    }
    let terminal = Terminal {
        is_interactive,
        is_in_foreground: &is_in_foreground,
        ask: &ask,
    };
    let command = invocation.path.first().copied();
    offer_with(args, command, &host.process(), &terminal)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "install_tests.rs"]
mod tests;
