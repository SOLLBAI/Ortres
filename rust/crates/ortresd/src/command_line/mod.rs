//! The commands of `t3`: `ortresd <command>`, with or without `--without-node` before it, or
//! `t3 <command>` where this program is installed under that name.
//!
//! A failure prints Effect's `ERROR` frame; Node logs most of them with a stack instead.

use std::fmt::Write as _;
use std::path::Path;

use ortres_shared::js_text::js_trim;

use self::home::Host;
use self::parse::{Invocation, Parsed};
use crate::server_ownership::{AcquireServerOwnershipError, is_server_ownership_held};
use crate::server_runtime_state::read_live_server_runtime_state;
use crate::without_node;

mod auth;
mod browser_setup;
mod connect;
mod connect_sign_in;
mod doctor;
mod environment;
mod home;
mod install;
mod mtls;
mod pair;
mod parse;
mod policy;
mod policy_templates;
mod project;
mod running_server;
mod served_home;
mod service;
mod service_launcher;
mod service_protection;
mod sign_in;
mod spec;
mod ssh_helper;
mod status;
mod terminal;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
mod theme;
mod thread;
mod triage;
mod uninstall;
mod uninstall_places;
mod up;
mod update;
mod usage;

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
    let is_command = |word: &String| {
        spec::ROOT.subcommand(word).is_some()
            || ["--help", "-h", "--version", "-v"].contains(&word.as_str())
    };
    match argv {
        [first, args @ ..]
            if first == without_node::ARGUMENT && args.first().is_some_and(is_command) =>
        {
            Some(args)
        }
        // This is for the server itself.
        [first, ..] if first == without_node::ARGUMENT => None,
        [first, ..] if is_command(first) => Some(argv),
        _ => {
            let name = Path::new(program).file_stem()?;
            name.eq_ignore_ascii_case("t3").then_some(argv)
        }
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

/// As a shell reports a program that Ctrl+C ended.
const QUIT: i32 = 130;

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
    if !install::offer(args, &invocation, &host) {
        return QUIT;
    }
    match run(&invocation, &host) {
        Ok(code) => code,
        Err(Failure(message)) => {
            eprintln!("{}", error_frame(&[message]));
            1
        }
    }
}

fn run(invocation: &Invocation, host: &Host) -> Result<i32, Failure> {
    if let [] | ["serve" | "start"] = invocation.path[..] {
        if invocation.path.is_empty() {
            refuse_unknown_command(invocation, host)?;
        }
        let home = {
            let runtime = crate::runtime().map_err(|error| error.to_string())?;
            runtime.block_on(served_home::choose(invocation, host))?
        };
        if invocation.path != ["serve"] {
            refuse_second_server(invocation, host)?;
        }
        let args = server_arguments(invocation, host);
        return Ok(without_node::main(served_home::tell(args, home.as_ref())));
    }
    let runtime = crate::runtime().map_err(|error| error.to_string())?;
    runtime.block_on(async {
        match invocation.path[..] {
            ["auth", ..] => auth::run(invocation, host).await.map(|()| 0),
            ["connect", _] => connect::run(invocation, host).await.map(|()| 0),
            ["up"] | ["connect"] => up::run(invocation, host).await,
            ["browser", "setup"] => browser_setup::run(invocation, host).await.map(|()| 0),
            ["install"] => install::run(host).map(|()| 0),
            ["doctor"] => doctor::run(invocation, host).await,
            ["environment", _] => environment::run(invocation, host).await.map(|()| 0),
            ["policy", _] => policy::run(invocation, host).await.map(|()| 0),
            ["project", _] => project::run(invocation, host).await.map(|()| 0),
            ["pair"] => pair::run(invocation, host).await.map(|()| 0),
            ["service", "protect"] => service_protection::run(invocation, host).await.map(|()| 0),
            ["service", _] => service::run(invocation, host).await.map(|()| 0),
            ["__ssh-helper", _] => ssh_helper::run(invocation).await,
            ["status"] => status::run(invocation, host).await.map(|()| 0),
            ["theme", _] => theme::run(invocation, host).map(|()| 0),
            ["thread", _] => thread::run(invocation, host).await,
            ["triage"] => triage::run(invocation, host),
            ["uninstall"] => uninstall::run(invocation, host).await.map(|()| 0),
            ["update"] => update::run(invocation, host).await.map(|()| 0),
            ["usage", _] => usage::run(invocation, host).await.map(|()| 0),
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
    if is_serve {
        args.push(format!("--{}=true", without_node::options::HEADLESS));
    }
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

/// `runDefaultServerCommand`: a word after `t3` is a folder only if there is one, or if it is
/// written as a path.
fn refuse_unknown_command(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let Some(word) = invocation.arguments.first() else {
        return Ok(());
    };
    let word = js_trim(word);
    let drive = word.as_bytes();
    let has_drive = cfg!(windows) && drive.get(1) == Some(&b':') && drive[0].is_ascii_alphabetic();
    let is_path = matches!(word, "." | ".." | "~") || word.contains(['/', '\\']) || has_drive;
    if is_path || (!word.is_empty() && host.working_directory.join(word).is_dir()) {
        return Ok(());
    }
    Err(Failure(format!(
        "Unknown command {}. Use \"t3 --help\" for commands or an explicit path such as \"t3 ./my-project\" for a new directory.",
        serde_json::Value::from(word)
    )))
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
