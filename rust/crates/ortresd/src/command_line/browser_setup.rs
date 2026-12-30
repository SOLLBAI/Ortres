//! `t3 browser setup`, a port of `apps/server/src/cli/browser.ts`: it lets Chrome's sandbox work on
//! this Linux host, and installs the libraries and fonts that Chrome needs. It changes the system,
//! so all it reads, runs and writes goes through [`Machine`], which the tests make up.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::time::Duration;

use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use regex::Regex;

use super::Failure;
use super::home::Host;
use super::parse::Invocation;
use crate::cli::invocation::{HostProcess, resolve_root_cli_command};
use crate::os_jank::resolve_base_dir;
use crate::preview::preview_browser_host::{
    APPARMOR_PROFILE, APPARMOR_PROFILE_PATH, DEBIAN_PACKAGES, PreviewBrowserRootError,
    SETUP_SUBCOMMAND, USERNS_RESTRICTION, missing_libraries, sandbox_disabled,
};

const APT: &str = "/usr/bin/apt-get";
const FONT_PACKAGES: [&str; 2] = ["fontconfig", "fonts-liberation"];
const READ_LIMIT: Duration = Duration::from_secs(5);
const READY: &str = "This host is ready for T3's browser.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    Output,
    /// Gives up after [`READ_LIMIT`].
    OutputSoon,
    /// With what it writes to stderr, and also with the limit.
    AllSoon,
}

trait Machine {
    /// `None` for one that cannot be read.
    fn text(&self, path: &str) -> Option<String>;
    fn exists(&self, path: &str) -> bool;
    fn names(&self, folder: &str) -> Vec<String>;
    /// Makes a file that is not there yet. Must not follow a link at `path`.
    fn write_new(&self, path: &str, text: &str) -> Result<(), String>;
    /// What a program prints, whatever its exit code. Empty when it does not run.
    fn read(&self, program: &str, args: &[&str], read: Read) -> impl Future<Output = String>;
    /// Runs a program on this terminal, and returns its exit code.
    fn step(&self, program: &str, args: &[&str]) -> impl Future<Output = Result<i32, String>>;
    fn print(&self, text: &str);
}

struct ThisMachine;

impl Machine for ThisMachine {
    fn text(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn names(&self, folder: &str) -> Vec<String> {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        entries
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn write_new(&self, path: &str, text: &str) -> Result<(), String> {
        write_new(Path::new(path), text)
    }

    async fn read(&self, program: &str, args: &[&str], read: Read) -> String {
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = command.output();
        let output = match read {
            Read::Output => output.await.ok(),
            Read::OutputSoon | Read::AllSoon => {
                let answer = tokio::time::timeout(READ_LIMIT, output).await;
                answer.ok().and_then(Result::ok)
            }
        };
        let Some(output) = output else {
            return String::new();
        };
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        if read == Read::AllSoon {
            text.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        text
    }

    async fn step(&self, program: &str, args: &[&str]) -> Result<i32, String> {
        let status = tokio::process::Command::new(program).args(args).status();
        let status = status.await.map_err(|error| error.to_string())?;
        status
            .code()
            .ok_or_else(|| format!("{program} was stopped by a signal"))
    }

    fn print(&self, text: &str) {
        println!("{text}");
    }
}

/// This runs as root, so a link that is already at `path` must not choose what is written.
fn write_new(path: &Path, text: &str) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o644);
    let mut file = options.open(path).map_err(|error| {
        if error.kind() == ErrorKind::AlreadyExists {
            "Something is already there that leads to no file. Remove it, then run this again."
                .to_owned()
        } else {
            error.to_string()
        }
    })?;
    file.write_all(text.as_bytes()).map_err(|error| {
        // The next run would load half a profile as if an administrator had written it.
        let _ = std::fs::remove_file(path);
        error.to_string()
    })
}

struct Request<'a> {
    process: HostProcess,
    user_id: Option<u32>,
    base_dir: Option<&'a str>,
}

impl Request<'_> {
    /// Also one that is empty.
    fn variable(&self, name: &str) -> Option<&str> {
        self.process.environment.get(name).map(String::as_str)
    }
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let request = Request {
        process: host.process(),
        user_id: host_process::user_id(),
        base_dir: invocation.flag("base-dir"),
    };
    set_up(&request, &ThisMachine).await
}

async fn run_step(
    machine: &impl Machine,
    step: &str,
    program: &str,
    args: &[&str],
) -> Result<(), Failure> {
    let detail = match machine.step(program, args).await {
        Ok(0) => return Ok(()),
        Ok(code) => format!("{program} exited with {code}"),
        Err(detail) => detail,
    };
    Err(Failure::from(format!("Could not {step}: {detail}")))
}

/// Under sudo, an unspecified home uses the invoking user's ~/.ortres.
async fn find_base_dir(request: &Request<'_>, machine: &impl Machine) -> String {
    let given = request.base_dir.or_else(|| request.variable("ORTRES_HOME"));
    if let (None, Some(user)) = (given, request.variable("SUDO_USER")) {
        let entry = machine
            .read("getent", &["passwd", user], Read::Output)
            .await;
        let home = js_trim(&entry).split(':').nth(5).unwrap_or_default();
        if !home.is_empty() {
            return format!("{}/.ortres", home.trim_end_matches('/'));
        }
    }
    let kept = request.variable("ORTRES_LEGACY_HOME");
    resolve_base_dir(given, kept, &request.process.home_directory)
}

fn installed_browser(machine: &impl Machine, base_dir: &str) -> Option<String> {
    let root = format!(
        "{}/tools/chrome-headless-shell",
        base_dir.trim_end_matches('/')
    );
    for platform in machine.names(&root) {
        for version in machine.names(&format!("{root}/{platform}")) {
            let executable = format!("{root}/{platform}/{version}/chrome-headless-shell");
            if machine.exists(&executable) {
                return Some(executable);
            }
        }
    }
    None
}

/// Chrome starts without fonts, but pages then render no text.
async fn has_font(machine: &impl Machine) -> bool {
    let args = ["--format=%{file}", "sans-serif"];
    let font = machine.read("fc-match", &args, Read::OutputSoon).await;
    !js_trim(&font).is_empty()
}

async fn apt_offers(machine: &impl Machine, name: &str) -> bool {
    let policy = machine
        .read("apt-cache", &["policy", name], Read::Output)
        .await;
    let candidate = Regex::new(r"Candidate:\s*(\S+)").ok().and_then(|pattern| {
        let found = pattern.captures(&policy)?.get(1)?;
        Some(found.as_str() != "(none)")
    });
    candidate.unwrap_or(false)
}

/// Newer releases name some of them otherwise. The first name stands when apt knows none.
async fn library_packages(machine: &impl Machine) -> Vec<&'static str> {
    let mut packages = Vec::new();
    for names in DEBIAN_PACKAGES {
        let mut offered = None;
        for name in names {
            if apt_offers(machine, name).await {
                offered = Some(*name);
                break;
            }
        }
        packages.extend(offered.or_else(|| names.first().copied()));
    }
    packages
}

async fn install(machine: &impl Machine, step: &str, packages: &[&str]) -> Result<(), Failure> {
    let mut args = vec!["install", "-y", "--no-install-recommends"];
    args.extend(packages);
    run_step(machine, step, "apt-get", &args).await
}

/// The kernel can lack a profile that is on disk, and an administrator may have edited that one, so
/// it is loaded again as it is.
async fn load_profile(machine: &impl Machine) -> Result<(), Failure> {
    let is_on_disk = machine.exists(APPARMOR_PROFILE_PATH);
    if !is_on_disk {
        machine
            .write_new(APPARMOR_PROFILE_PATH, APPARMOR_PROFILE)
            .map_err(|detail| format!("Could not write {APPARMOR_PROFILE_PATH}: {detail}"))?;
    }
    let args = ["-r", APPARMOR_PROFILE_PATH];
    run_step(
        machine,
        "load the AppArmor profile",
        "apparmor_parser",
        &args,
    )
    .await?;
    let done = if is_on_disk {
        "Reloaded"
    } else {
        "Wrote and loaded"
    };
    machine.print(&format!(
        "{done} the AppArmor profile at {APPARMOR_PROFILE_PATH} that allows Chrome's sandbox for T3's browser."
    ));
    Ok(())
}

async fn set_up(request: &Request<'_>, machine: &impl Machine) -> Result<(), Failure> {
    if request.process.platform != "linux" {
        machine.print("Nothing to set up: T3's browser runs as is on this system.");
        return Ok(());
    }
    let is_root = request.user_id == Some(0);
    let base_dir = find_base_dir(request, machine).await;
    // sudo resets the environment, so a chosen home has to be on the command line.
    let is_chosen = request.base_dir.is_some() || request.variable("ORTRES_HOME").is_some();
    let named = ["--base-dir", base_dir.as_str()];
    let args: &[&str] = if is_chosen { &named } else { &[] };
    let setup_command = resolve_root_cli_command(&request.process, SETUP_SUBCOMMAND, args);
    // Root, unless sudo came from another user, is likely the server's own account.
    let is_servers_root = is_root && request.variable("SUDO_USER").unwrap_or("root") == "root";
    let ready = if is_servers_root && !sandbox_disabled(&request.process.environment) {
        Err(PreviewBrowserRootError.message())
    } else {
        Ok(())
    };

    let restriction = machine.text(USERNS_RESTRICTION);
    let is_restricted = restriction.is_some_and(|value| js_trim(&value) == "1");
    // Only root can read which profiles are loaded, so root loads it on every run.
    let needs_profile = is_restricted && (is_root || !machine.exists(APPARMOR_PROFILE_PATH));
    let browser = installed_browser(machine, &base_dir);
    let missing = match &browser {
        Some(browser) => {
            let read = |program: &str, args: Vec<String>| {
                let program = program.to_owned();
                async move {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    machine.read(&program, &args, Read::AllSoon).await
                }
            };
            missing_libraries(browser, read).await
        }
        None => Vec::new(),
    };
    let missing = missing.join(", ");
    let needs_libraries = !missing.is_empty();
    let needs_fonts = !has_font(machine).await;
    let has_apt = machine.exists(APT);

    if !needs_profile && !needs_libraries && !needs_fonts {
        let said = ready.map(|()| {
            let mut said = if browser.is_some() {
                READY.to_owned()
            } else {
                "Chrome's sandbox is allowed here. T3's browser installs on first use; if it then reports missing libraries, run this again.".to_owned()
            };
            if is_restricted && !is_root {
                said.push_str(&format!("\nIf the browser still reports a blocked sandbox, the AppArmor profile at {APPARMOR_PROFILE_PATH} is not loaded. To load it, run:\n\n  {setup_command}\n"));
            }
            said
        });
        machine.print(&said.unwrap_or_else(|warning| warning));
        return Ok(());
    }

    if !is_root {
        if needs_profile {
            machine.print(&format!("This host blocks the sandbox T3's browser runs in. Setup installs an AppArmor profile at {APPARMOR_PROFILE_PATH} that allows it."));
        }
        if needs_libraries {
            machine.print(&format!(
                "T3's browser is missing {missing}; setup installs them."
            ));
        }
        if needs_fonts {
            machine.print("T3's browser needs fontconfig and system fonts; setup installs them.");
        }
        machine.print(&format!("\nThis needs root. Run:\n\n  {setup_command}\n"));
        return Ok(());
    }

    if needs_profile {
        load_profile(machine).await?;
    }
    if (needs_libraries || needs_fonts) && !has_apt {
        if needs_libraries {
            machine.print(&format!("T3's browser is missing {missing}. Install them with your package manager, then run this again."));
        }
        if needs_fonts {
            machine.print("T3's browser needs fontconfig and system fonts. Install them with your package manager, then run this again.");
        }
        return Ok(());
    }
    if needs_libraries || needs_fonts {
        run_step(machine, "refresh the package lists", "apt-get", &["update"]).await?;
    }
    if needs_libraries {
        let packages = library_packages(machine).await;
        install(machine, "install the browser's libraries", &packages).await?;
        machine.print("Installed the browser's libraries.");
    }
    if needs_fonts {
        install(machine, "install the browser's fonts", &FONT_PACKAGES).await?;
        if !has_font(machine).await {
            machine.print("Font packages are installed, but Fontconfig still finds no system font. Check its configuration and run setup again.");
            return Ok(());
        }
        machine.print("Installed the browser's fonts. Restart the Ortres server if browser tabs were already open.");
    }
    let said = ready.map(|()| READY.to_owned());
    machine.print(&said.unwrap_or_else(|warning| warning));
    Ok(())
}

#[cfg(test)]
#[path = "browser_setup_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
