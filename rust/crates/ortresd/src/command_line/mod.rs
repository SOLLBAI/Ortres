//! The commands of `t3` that ortresd runs itself, for the time without Node:
//! `ortresd --without-node <command>`. A command word in the first place still goes to Node.
//!
//! A failure prints Effect's `ERROR` frame; Node logs most of them with a stack instead.

use std::fmt::Write as _;
use std::path::Path;

use self::home::Host;
use self::parse::{Invocation, Parsed};
use crate::server_ownership::{AcquireServerOwnershipError, is_server_ownership_held};
use crate::server_runtime_state::read_live_server_runtime_state;
use crate::without_node;

mod auth;
mod browser_setup;
mod home;
mod mtls;
mod pair;
mod parse;
mod project;
mod running_server;
mod service;
mod service_launcher;
mod service_protection;
mod sign_in;
mod spec;
mod status;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
mod triage;
mod uninstall;

pub use service_launcher::run_internal;

/// Why a command stopped, for the person who ran it.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure(String);

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<AcquireServerOwnershipError> for Failure {
    fn from(error: AcquireServerOwnershipError) -> Self {
        Self(error.to_string())
    }
}

/// The part of `argv` that [`main`] runs, if any. `program` is the path of this executable.
pub fn taken<'a>(argv: &'a [String], program: &str) -> Option<&'a [String]> {
    let is_command = |word: &String| spec::ROOT.subcommand(word).is_some();
    match argv {
        [first, args @ ..]
            if first == without_node::ARGUMENT && args.first().is_some_and(is_command) =>
        {
            Some(args)
        }
        // How the service asks the program it is about to run (`cloud/pinned_runtime`).
        [only] if only == "--version" => {
            let name = Path::new(program).file_stem()?;
            name.eq_ignore_ascii_case("t3").then_some(argv)
        }
        _ => None,
    }
}

/// Keeps a control character of an argument out of the terminal.
fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_ascii_control() && !matches!(character, '\t' | '\n' | '\r') {
            let _ = write!(shown, "\\x{:02x}", u32::from(character));
        } else {
            shown.push(character);
        }
    }
    shown
}

/// What stderr shows for these.
fn error_frame(errors: &[String]) -> String {
    let title = if errors.len() == 1 { "ERROR" } else { "ERRORS" };
    format!("\n{title}\n  {}", printable(&errors.join("\n  ")))
}

/// The exit code and what stdout and stderr show, for a line that runs no command.
fn unrun(parsed: Parsed) -> Result<Invocation, (i32, String, Option<String>)> {
    match parsed {
        Parsed::Run(invocation) => Ok(invocation),
        Parsed::Help(help) => Err((0, help, None)),
        Parsed::Version => Err((0, format!("t3 v{}", home::version()), None)),
        Parsed::Refused { help, errors } => Err((1, help, Some(error_frame(&errors)))),
    }
}

/// Returns the exit code. `args` is what [`taken`] gave.
pub fn main(args: &[String]) -> i32 {
    let invocation = match unrun(parse::parse(args)) {
        Ok(invocation) => invocation,
        Err((code, stdout, stderr)) => {
            println!("{stdout}");
            if let Some(stderr) = stderr {
                eprintln!("{stderr}");
            }
            return code;
        }
    };
    let host = Host::of_process();
    match run(&invocation, &host) {
        Ok(code) => code,
        Err(Failure(message)) => {
            eprintln!("{}", error_frame(&[message]));
            1
        }
    }
}

fn run(invocation: &Invocation, host: &Host) -> Result<i32, Failure> {
    if let ["serve" | "start"] = invocation.path[..] {
        if invocation.path == ["start"] {
            refuse_second_server(invocation, host)?;
        }
        return Ok(without_node::main(server_arguments(invocation, host)));
    }
    let runtime = crate::runtime().map_err(|error| error.to_string())?;
    runtime.block_on(async {
        match invocation.path[..] {
            ["auth", ..] => auth::run(invocation, host).await.map(|()| 0),
            ["browser", "setup"] => browser_setup::run(invocation, host).await.map(|()| 0),
            ["project", _] => project::run(invocation, host).await.map(|()| 0),
            ["pair"] => pair::run(invocation, host).await.map(|()| 0),
            ["service", "protect"] => service_protection::run(invocation, host).await.map(|()| 0),
            ["service", _] => service::run(invocation, host).await.map(|()| 0),
            ["status"] => status::run(invocation, host).await.map(|()| 0),
            ["triage"] => triage::run(invocation, host),
            ["uninstall"] => uninstall::run(invocation, host).await.map(|()| 0),
            _ => Err(Failure::from("This command is not here.".to_owned())),
        }
    })
}

/// The same as options of `ortresd --without-node`, each in the form that takes no second word.
fn server_arguments(invocation: &Invocation, host: &Host) -> Vec<String> {
    let mut args = vec![without_node::ARGUMENT.to_owned()];
    for (name, values) in &invocation.flags {
        args.extend(values.iter().map(|value| format!("--{name}={value}")));
    }
    let is_serve = invocation.path == ["serve"];
    let mode = invocation.flag("mode").or(host.variable("ORTRES_MODE"));
    for (name, variable, for_start) in [
        (
            spec::AUTO_BOOTSTRAP,
            "ORTRES_AUTO_BOOTSTRAP_PROJECT_FROM_CWD",
            true,
        ),
        (spec::NO_BROWSER_NAME, "ORTRES_NO_BROWSER", false),
    ] {
        let is_told = invocation.flag(name).is_some() || host.variable(variable).is_some();
        if is_serve {
            args.retain(|arg| !arg.starts_with(&format!("--{name}=")));
            args.push(format!("--{name}={}", !for_start));
        } else if !is_told && mode != Some("desktop") {
            args.push(format!("--{name}={for_start}"));
        }
    }
    if let Some(cwd) = invocation.arguments.first() {
        args.extend(["--".to_owned(), cwd.clone()]);
    }
    args
}

/// `t3` opens the server that runs. This only names it.
fn refuse_second_server(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let mode = invocation
        .flag("mode")
        .or_else(|| host.variable("ORTRES_MODE"));
    if mode == Some("desktop") {
        return Ok(());
    }
    // Without a folder the server itself says what is missing.
    let Ok(home) = home::Home::find(host, invocation.flag("base-dir")) else {
        return Ok(());
    };
    let Some(state) = read_live_server_runtime_state(&home.runtime_state()) else {
        return Ok(());
    };
    let is_other = state.pid > 0 && state.pid != i64::from(std::process::id());
    let is_running = state.owner_id.is_none() || is_server_ownership_held(&home.runtime_state());
    if !is_other || !is_running {
        return Ok(());
    }
    let base_dir = home.base_dir.to_string_lossy();
    let pair = host.command("pair", &["--base-dir", &base_dir]);
    Err(Failure(format!(
        "An Ortres server is already running for {base_dir} (pid {}, {}). To open it, run `{pair}` and open the pairing URL it prints. To start another server, stop this one first or use a different --base-dir.",
        state.pid, state.origin
    )))
}
