//! The launcher of `agent_device_shim::launcher_source` as a helper of this executable, for a server
//! without Node. agent-device itself is a Node program, which this starts with the user's own Node.

use std::io;
use std::net::{TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agent_device_shim::{STALE_RUNTIME, VALUE_FLAGS};

/// The first argument that selects this helper. The file of its [`Bound`] and the arguments of the
/// caller follow.
pub const ARGUMENT: &str = "__agent-device-launcher";

const CONNECT_LIMIT: Duration = Duration::from_secs(3);
const NOT_BOUND: &str = "Call device_open first and run the agent-device command it returns.";
const DEVICE_CLAIMS: &str = "`device status` reads this machine's device claims, not those on the device's host, so it is not available through this command. Quote the DEVICE_IN_USE error instead.";

/// What a launcher was written for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bound {
    pub node: String,
    /// The JavaScript file of agent-device.
    pub entry: String,
    /// Flags and their values, in turn.
    pub args: Vec<String>,
}

/// The flags that a command does not take, for those that take no target.
fn refused_flags(command: &str) -> Option<&'static [&'static str]> {
    match command {
        "cdp" => Some(&["--platform", "--udid", "--config", "--session"]),
        "connection" => Some(&["--platform", "--udid"]),
        _ => None,
    }
}

/// The first argument that is neither a flag nor the value of one.
fn command_name(args: &[String]) -> &str {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            return args.next().map_or("", String::as_str);
        }
        if !arg.starts_with('-') {
            return arg;
        }
        if !arg.contains('=') && VALUE_FLAGS.contains(&arg.as_str()) {
            args.next();
        }
    }
    ""
}

/// The value in `--flag=value`.
fn inline<'a>(arg: &'a str, flag: &str) -> Option<&'a str> {
    arg.strip_prefix(flag)?.strip_prefix('=')
}

fn after<'a>(options: &'a [String], flag: &str) -> Option<&'a str> {
    let index = options.iter().position(|arg| arg == flag)?;
    options.get(index + 1).map(String::as_str)
}

fn has_value(options: &[String], flag: &str) -> bool {
    options
        .iter()
        .any(|arg| inline(arg, flag).is_some_and(|value| !value.is_empty()))
        || after(options, flag).is_some_and(|value| !value.is_empty() && !value.starts_with("--"))
}

fn value_of<'a>(options: &'a [String], flag: &str) -> Option<&'a str> {
    let inline = options.iter().find_map(|arg| inline(arg, flag));
    inline.or_else(|| after(options, flag))
}

/// The daemon's address, when it is on this machine.
fn local_daemon(options: &[String]) -> Option<Url> {
    let url = match value_of(options, "--daemon-base-url") {
        Some(url) => url.to_owned(),
        None => {
            let config = std::fs::read(value_of(options, "--config")?).ok()?;
            let config: Value = serde_json::from_slice(&config).ok()?;
            config.get("daemonBaseUrl")?.as_str()?.to_owned()
        }
    };
    let url = Url::parse(&url).ok()?;
    let is_local = matches!(url.host_str()?, "127.0.0.1" | "localhost" | "[::1]");
    (is_local && url.port().is_some()).then_some(url)
}

struct Plan {
    /// The arguments of agent-device.
    args: Vec<String>,
    /// What must answer first.
    daemon: Option<Url>,
}

/// `Err` is why agent-device is not started.
fn plan(bound: &Bound, args: &[String]) -> Result<Plan, String> {
    let end = args.iter().position(|arg| arg == "--");
    let (options, rest) = args.split_at(end.unwrap_or(args.len()));
    let mut options = options.to_vec();
    let name = command_name(args);
    let is_informational = args.first().is_none_or(|first| {
        ["help", "--help", "-h", "--version", "version"].contains(&first.as_str())
    }) || options.iter().any(|arg| arg == "--help" || arg == "-h");
    let refused = refused_flags(name);
    if !is_informational {
        if ["connect", "disconnect", "auth", "daemon"].contains(&name) {
            return Err(format!(
                "Ortres manages this command's connection to the device, so `{name}` is not available through it."
            ));
        }
        if name == "device" {
            return Err(DEVICE_CLAIMS.to_owned());
        }
        let skip = refused.unwrap_or_default();
        for pair in bound.args.as_chunks::<2>().0 {
            let is_given = options
                .iter()
                .any(|arg| *arg == pair[0] || inline(arg, &pair[0]).is_some());
            if !skip.contains(&pair[0].as_str()) && !is_given {
                options.extend_from_slice(pair);
            }
        }
        let has_target = has_value(&options, "--config") && has_value(&options, "--session");
        if !skip.contains(&"--session") && !has_target {
            return Err(NOT_BOUND.to_owned());
        }
    }
    if !Path::new(&bound.entry).exists() {
        return Err(STALE_RUNTIME.to_owned());
    }
    let needs_daemon = !is_informational && refused.is_none();
    let daemon = needs_daemon.then(|| local_daemon(&options)).flatten();
    options.extend_from_slice(rest);
    Ok(Plan {
        args: options,
        daemon,
    })
}

/// Node's name for why a connection failed.
fn error_code(error: &io::Error) -> &'static str {
    match error.kind() {
        // Both are this kind; only macOS and Linux have the first.
        io::ErrorKind::PermissionDenied if error.raw_os_error() == Some(1) => "EPERM",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "ETIMEDOUT",
        io::ErrorKind::HostUnreachable => "EHOSTUNREACH",
        io::ErrorKind::NetworkUnreachable => "ENETUNREACH",
        _ => "ERROR",
    }
}

fn connect(url: &Url) -> io::Result<()> {
    let mut failed = io::Error::from(io::ErrorKind::NotFound);
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    for address in (host, url.port().unwrap_or_default()).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_LIMIT) {
            Ok(_) => return Ok(()),
            Err(error) => failed = error,
        }
    }
    Err(failed)
}

fn check_daemon(url: &Url) -> Result<(), String> {
    let Err(error) = connect(url) else {
        return Ok(());
    };
    let host = format!(
        "{}:{}",
        url.host_str().unwrap_or_default(),
        url.port().unwrap_or_default()
    );
    let code = error_code(&error);
    Err(if matches!(code, "EPERM" | "EACCES") {
        format!(
            "This shell cannot reach Ortres's device connection at {host} (connect {code}): a network sandbox is blocking localhost. Run this command again with network access, outside the sandbox."
        )
    } else {
        format!(
            "Ortres's device connection at {host} is not reachable from this shell (connect {code}). Call device_open again to reconnect; if that succeeds and this repeats, this shell runs in a network sandbox, so run the command with network access, outside the sandbox."
        )
    })
}

fn read_bound(file: &str) -> Option<Bound> {
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

fn start(argv: &[String]) -> Result<Command, String> {
    let bound = argv.split_first().and_then(|(file, args)| {
        let bound = read_bound(file)?;
        Path::new(&bound.node).exists().then_some((bound, args))
    });
    let (bound, args) = bound.ok_or_else(|| STALE_RUNTIME.to_owned())?;
    let plan = plan(&bound, args)?;
    if let Some(daemon) = &plan.daemon {
        check_daemon(daemon)?;
    }
    let mut command = Command::new(&bound.node);
    command
        .arg(&bound.entry)
        .args(&plan.args)
        .env("ELECTRON_RUN_AS_NODE", "1")
        .env_remove("AGENT_DEVICE_DAEMON_BASE_URL")
        .env_remove("AGENT_DEVICE_DAEMON_AUTH_TOKEN")
        .env_remove("AGENT_DEVICE_CONFIG");
    Ok(command)
}

/// `argv` follows [`ARGUMENT`]. Returns the exit code.
pub fn run(argv: &[String]) -> i32 {
    let ended = start(argv).and_then(|mut command| {
        let status = command.status();
        status.map_err(|error| error.to_string())
    });
    match ended {
        Ok(status) => status.code().unwrap_or(1),
        Err(reason) => {
            eprintln!("{reason}");
            1
        }
    }
}

#[cfg(test)]
#[path = "agent_device_launcher_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
