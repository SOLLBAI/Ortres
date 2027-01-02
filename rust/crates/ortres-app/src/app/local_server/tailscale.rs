//! The name Tailscale gives this machine, for its HTTPS address. Serve itself is set up and
//! removed by the server.

use std::io::Read as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::app::quiet;

const DEADLINE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(20);

/// `None` when Tailscale is not installed, not signed in or does not answer in time. Blocks, so
/// it does not belong on the UI thread.
pub fn magic_dns_name() -> Option<String> {
    let program = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    // An app started from the Finder has a short `PATH`.
    let mut programs = vec![Path::new(program)];
    if cfg!(target_os = "macos") {
        programs.push(Path::new("/usr/local/bin/tailscale"));
        programs.push(Path::new("/opt/homebrew/bin/tailscale"));
    }
    programs
        .into_iter()
        .find_map(|program| ask(program, DEADLINE))
}

fn ask(program: &Path, time: Duration) -> Option<String> {
    let mut child = quiet(program)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + time;
    let mut stdout = child.stdout.take()?;
    let (sender, output) = channel();
    // Beside the wait: a large tailnet fills the pipe before the command can end.
    std::thread::spawn(move || {
        let mut text = String::new();
        let read = stdout.read_to_string(&mut text);
        let _ = sender.send(read.is_ok().then_some(text));
    });
    let text = output.recv_timeout(time).ok().flatten();
    let ended = loop {
        match child.try_wait() {
            Ok(None) if text.is_some() && Instant::now() < deadline => std::thread::sleep(POLL),
            ended => break ended.ok().flatten(),
        }
    };
    if ended.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if !ended?.success() {
        return None;
    }
    let status: Value = serde_json::from_str(&text?).ok()?;
    let name = status["Self"]["DNSName"].as_str()?.trim();
    let name = name.strip_suffix('.').unwrap_or(name);
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use ortres_client::thread_commands::uuid_v4;

    use super::*;

    fn fake(script: &str, time: Duration) -> Option<String> {
        let path = std::env::temp_dir().join(format!("tailscale-{}", uuid_v4().unwrap()));
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let name = ask(&path, time);
        std::fs::remove_file(path).unwrap();
        name
    }

    #[test]
    fn reads_the_name_of_a_signed_in_machine() {
        let time = Duration::from_secs(20);
        let status = r#"echo '{"Self":{"DNSName":"desk.tail.ts.net."}}'"#;
        assert_eq!(fake(status, time).as_deref(), Some("desk.tail.ts.net"));
        assert_eq!(fake(r#"echo '{"Self":{"DNSName":""}}'"#, time), None);
        assert_eq!(fake("echo 'not signed in' >&2; exit 1", time), None);
        assert_eq!(ask(Path::new("/nowhere/tailscale"), time), None);
    }

    #[test]
    fn gives_up_on_a_command_that_does_not_end() {
        assert_eq!(fake("exec sleep 30", Duration::from_millis(200)), None);
    }
}
