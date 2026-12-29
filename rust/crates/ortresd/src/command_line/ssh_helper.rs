//! Port of `apps/server/src/cli/sshHelper.ts`: what the desktop app's script on a remote host asks
//! (`packages/ssh/src/tunnel.ts`), so that the host needs no other runtime. The script reads the
//! exit codes and what stands alone on stdout.

use std::error::Error;
use std::io::{ErrorKind, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use reqwest::Url;
use reqwest::redirect::Policy;
use serde_json::Value;
use tokio::time::Instant;

use super::Failure;
use super::home::{Home, version};
use super::parse::Invocation;
use super::spec::{Check, Command, argument, command, group};
use crate::cloud::service_protocol::{compare_exact_service_versions, is_exact_service_version};
use crate::desktop_update::desktop_update_marker::DesktopUpdateMarker;
use crate::service_launcher::restore_marker_path::service_launcher_is_serving;
use crate::without_node;

pub const COMMAND: Command = Command {
    is_listed: false,
    ..group(
        "__ssh-helper",
        "",
        &[
            command(
                "pick-port",
                "",
                &[],
                &[
                    argument("port-file", Check::Any, ""),
                    argument("default-port", Check::Any, ""),
                    argument("scan-window", Check::Any, ""),
                ],
            ),
            command(
                "wait-ready",
                "",
                &[],
                &[
                    argument("port", Check::Any, ""),
                    argument("timeout-ms", Check::Any, ""),
                    argument("probe-timeout-ms", Check::Any, ""),
                ],
            ),
            command(
                "runtime-port",
                "",
                &[],
                &[argument("runtime-file", Check::Any, "")],
            ),
            command(
                "update-remaining",
                "",
                &[],
                &[argument("marker-file", Check::Any, "")],
            ),
            command(
                "home-owned",
                "",
                &[],
                &[argument("base-dir", Check::Any, "")],
            ),
            command(
                "keep-server",
                "",
                &[],
                &[
                    argument("runtime-file", Check::Any, ""),
                    argument("pid", Check::Any, ""),
                ],
            ),
        ],
    )
};

/// Windows tries a refused loopback connection again for about two seconds.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(if cfg!(windows) { 5 } else { 1 });
const PROBE_PAUSE: Duration = Duration::from_millis(100);
/// The script reads this as "nothing listens on this port".
const NOTHING_LISTENS: i32 = 2;

#[derive(Debug, PartialEq, Eq)]
struct Answer {
    code: i32,
    stdout: String,
}

impl Answer {
    fn code(code: i32) -> Self {
        Self {
            code,
            stdout: String::new(),
        }
    }

    fn holds(is_true: bool) -> Self {
        Self::code(i32::from(!is_true))
    }

    /// Nothing is a failure.
    fn found(stdout: Option<String>) -> Self {
        stdout.map_or_else(|| Self::code(1), |stdout| Self { code: 0, stdout })
    }
}

fn integer<T: std::str::FromStr>(invocation: &Invocation, index: usize) -> Result<T, Failure> {
    let text = invocation.argument(index);
    text.parse()
        .map_err(|_| Failure::from(format!("Expected an integer, got {text:?}")))
}

fn loopback(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

/// macOS permits the bind over a wildcard listener, so this also connects.
fn is_free(port: u16) -> bool {
    if TcpListener::bind(loopback(port)).is_err() {
        return false;
    }
    match TcpStream::connect_timeout(&loopback(port), CONNECT_TIMEOUT) {
        Ok(_) => false,
        Err(error) => !matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock),
    }
}

/// `Number.parseInt(text, 10)`, up to what can be a port.
fn leading_integer(text: &str) -> Option<i64> {
    let text = js_trim(text);
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let end = digits
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    let number = digits[..end].parse().unwrap_or(i64::MAX);
    Some(if text.starts_with('-') {
        -number
    } else {
        number
    })
}

fn pick_port(port_file: &Path, default_port: i64, scan_window: i64) -> Option<String> {
    let kept = std::fs::read_to_string(port_file).unwrap_or_default();
    let start = leading_integer(&kept).unwrap_or(default_port);
    for port in start..start.saturating_add(scan_window) {
        // Node ends with an error at the first number that is no port.
        let port = u16::try_from(port).ok()?;
        if is_free(port) {
            return Some(port.to_string());
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
enum Probe {
    Ready,
    Refused,
    NotReady,
}

fn is_refused(error: &reqwest::Error) -> bool {
    let mut cause = error.source();
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<std::io::Error>()
            && error.kind() == ErrorKind::ConnectionRefused
        {
            return true;
        }
        cause = error.source();
    }
    false
}

async fn probe(client: &reqwest::Client, port: u16) -> Probe {
    let asked = async {
        let response = client.get(format!("http://127.0.0.1:{port}/")).send();
        let response = response.await?;
        let status = response.status();
        response.bytes().await?;
        Ok::<_, reqwest::Error>(status)
    };
    match asked.await {
        Ok(status) if status.is_success() => Probe::Ready,
        Err(error) if is_refused(&error) => Probe::Refused,
        _ => Probe::NotReady,
    }
}

async fn wait_ready(port: u16, timeout: Duration, probe_timeout: Duration) -> Result<i32, Failure> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(probe_timeout)
        .build()
        .map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut is_refused_only = true;
    while started.elapsed() < timeout {
        match probe(&client, port).await {
            Probe::Ready => return Ok(0),
            Probe::Refused => {}
            Probe::NotReady => is_refused_only = false,
        }
        tokio::time::sleep(PROBE_PAUSE).await;
    }
    Ok(if is_refused_only { NOTHING_LISTENS } else { 1 })
}

/// `process.kill(pid, 0)` without an error: a process of another user is not this server.
fn can_signal(pid: i64) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        crate::server_runtime_state::is_process_alive(pid)
    }
}

fn whole(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0).then_some(number as i64)
}

/// `<pid> <port>` of a live server that the script can reach.
fn runtime_port(runtime: &str) -> Option<String> {
    let runtime: Value = serde_json::from_str(runtime).ok()?;
    let pid = whole(&runtime["pid"]).filter(|pid| *pid > 0)?;
    let port = whole(&runtime["port"])?;
    let origin = Url::parse(runtime["origin"].as_str()?).ok()?;
    let is_local = matches!(origin.host_str(), Some("127.0.0.1" | "localhost"));
    (origin.scheme() == "http" && is_local && can_signal(pid)).then(|| format!("{pid} {port}"))
}

/// `keepsRunningServer`: whether the file names `pid` and a version at or above `own_version`.
fn keeps_running_server(runtime: &str, pid: i64, own_version: &str) -> bool {
    let Ok(runtime) = serde_json::from_str::<Value>(runtime) else {
        return false;
    };
    let Some(running) = runtime["serverVersion"].as_str() else {
        return false;
    };
    whole(&runtime["pid"]) == Some(pid)
        && is_exact_service_version(running)
        && compare_exact_service_versions(running, own_version) >= 0
}

/// Whether a server has this home, or the background service is about to start one.
async fn is_home_owned(base_dir: &str) -> bool {
    service_launcher_is_serving(base_dir)
        || without_node::is_home_owned(&Home::at(Path::new(base_dir)).state_dir).await
}

async fn answer(invocation: &Invocation) -> Result<Answer, Failure> {
    let file = invocation.argument(0);
    let read = || std::fs::read_to_string(file).unwrap_or_default();
    Ok(match invocation.path[..] {
        [_, "pick-port"] => {
            let (default_port, window) = (integer(invocation, 1)?, integer(invocation, 2)?);
            Answer::found(pick_port(Path::new(file), default_port, window))
        }
        [_, "wait-ready"] => {
            let timeout = Duration::from_millis(integer(invocation, 1)?);
            let probe_timeout = Duration::from_millis(integer(invocation, 2)?);
            Answer::code(wait_ready(integer(invocation, 0)?, timeout, probe_timeout).await?)
        }
        [_, "runtime-port"] => Answer::found(runtime_port(&read())),
        [_, "keep-server"] => {
            let pid = integer(invocation, 1)?;
            Answer::holds(keeps_running_server(&read(), pid, &version()))
        }
        [_, "update-remaining"] => {
            let remaining = DesktopUpdateMarker.remaining_wait(file);
            Answer::found(Some(
                remaining.map_or_else(String::new, |wait| wait.to_string()),
            ))
        }
        [_, "home-owned"] => Answer::holds(is_home_owned(file).await),
        _ => return Err(Failure::from("This command is not here.".to_owned())),
    })
}

/// Returns the exit code.
pub async fn run(invocation: &Invocation) -> Result<i32, Failure> {
    let Answer { code, stdout } = answer(invocation).await?;
    let mut output = std::io::stdout().lock();
    output
        .write_all(stdout.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|error| error.to_string())?;
    Ok(code)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "ssh_helper_tests.rs"]
mod tests;
