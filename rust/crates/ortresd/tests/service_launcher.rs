//! `ortresd __service-launcher` as a service manager starts it, run with the built binary in a home
//! of its own. No service manager is asked for anything.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{Value, json};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tempfile::TempDir;

const VERSION: &str = "1.2.3";
const SERVING: &str = "Serving the web app at ";
const STARTED: &str = "[service-launcher] Started t3@1.2.3 (pid ";

/// Without the settings of a T3 that this test may run in.
fn ortresd(user: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ortresd"));
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy().to_uppercase();
        let own = ["ORTRES_", "T3_", "T3CODE_"];
        if own.iter().any(|own| text.starts_with(own)) {
            command.env_remove(name);
        }
    }
    command
        .env("HOME", user)
        .env("USERPROFILE", user)
        .env("LOCALAPPDATA", user.join("local"))
        .env("APPDATA", user.join("roaming"))
        .env("XDG_CONFIG_HOME", user.join("config"))
        .stdin(Stdio::null());
    command
}

fn kill(pid: u32) {
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    if let Some(process) = system.process(pid) {
        process.kill();
    }
}

fn home(folder: &TempDir) -> PathBuf {
    folder.path().join("home")
}

/// As an install leaves it, with this build as the version that is selected.
fn installed() -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    let home = home(&folder);
    let version = home.join("runtime").join("versions").join(VERSION);
    std::fs::create_dir_all(version.join("client")).unwrap();
    std::fs::create_dir_all(home.join("userdata")).unwrap();
    let program = version.join(format!("t3{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_ortresd"), program).unwrap();
    std::fs::write(version.join("client").join("index.html"), "the page").unwrap();
    std::fs::write(version.join(".install-complete"), format!("{VERSION}\n")).unwrap();
    let state = json!({ "protocol": 4, "activeVersion": VERSION });
    let state_path = home.join("runtime").join("service-state.json");
    std::fs::write(state_path, state.to_string()).unwrap();
    let port = {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        free.local_addr().unwrap().port()
    };
    let settings = format!("ORTRES_HOST=127.0.0.1\nORTRES_PORT={port}\n");
    std::fs::write(home.join("service.env"), settings).unwrap();
    folder
}

struct Service {
    launcher: Child,
    folder: TempDir,
}

impl Service {
    fn start(folder: TempDir) -> Self {
        let home = home(&folder);
        let launcher = ortresd(folder.path())
            .arg("__service-launcher")
            .arg("--base-dir")
            .arg(&home)
            .arg("--log-file")
            .arg(home.join("service.log"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self { launcher, folder }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(home(&self.folder).join("service.log")).unwrap_or_default()
    }

    /// Until `text` is in the log `times` times.
    fn wait_for(&self, text: &str, times: usize) {
        let end = Instant::now() + Duration::from_secs(90);
        while self.log().matches(text).count() < times {
            let log = self.log();
            assert!(Instant::now() < end, "no {text:?} {times} times in:\n{log}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn servers(&self) -> Vec<u32> {
        let log = self.log();
        let started = log.lines().filter_map(|line| line.strip_prefix(STARTED));
        let pids = started.map(|rest| rest.trim_end_matches(").").parse().unwrap());
        pids.collect()
    }
}

impl Drop for Service {
    /// The launcher first, as it would start the server again.
    fn drop(&mut self) {
        let is_running = matches!(self.launcher.try_wait(), Ok(None));
        let _ = self.launcher.kill();
        let _ = self.launcher.wait();
        if is_running && let Some(server) = self.servers().last() {
            kill(*server);
        }
    }
}

#[test]
fn starts_the_server_again_after_a_crash() {
    let service = Service::start(installed());
    service.wait_for(SERVING, 1);
    let first = service.servers()[0];
    kill(first);
    service.wait_for("The server ended unexpectedly (", 1);
    service.wait_for(SERVING, 2);
    let servers = service.servers();
    assert_eq!(servers.len(), 2);
    assert_ne!(servers[1], first);
}

#[test]
fn waits_while_another_server_owns_the_home() {
    let folder = installed();
    let owner = home(&folder).join("userdata").join("server-owner.sqlite");
    let owner = Connection::open(owner).unwrap();
    owner.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let service = Service::start(folder);
    service.wait_for("Another Ortres server owns this T3 home.", 1);
    // Longer than the pause after a crash.
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(service.servers().len(), 1);
    let log = service.log();
    assert!(!log.contains(SERVING), "{log}");
    assert!(!log.contains("ended unexpectedly"), "{log}");
}

/// Windows has no such request for a process without a console of its own.
#[cfg(unix)]
#[test]
fn stops_the_server_with_itself() {
    use rustix::process::{Signal, kill_process, test_kill_process};

    let pid_of = |pid: u32| rustix::process::Pid::from_raw(pid.cast_signed()).unwrap();
    let mut service = Service::start(installed());
    service.wait_for(SERVING, 1);
    let server = service.servers()[0];
    kill_process(pid_of(service.launcher.id()), Signal::TERM).unwrap();
    let status = service.launcher.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    assert!(test_kill_process(pid_of(server)).is_err());
    assert_eq!(service.servers(), [server]);
    let marker = home(&service.folder).join("runtime/.service-stopping");
    assert!(marker.exists());
}

#[test]
fn answers_the_preflight_of_an_install() {
    let folder = tempfile::tempdir().unwrap();
    let preflight = |args: &[&str]| {
        let mut command = ortresd(folder.path());
        command.arg("__service-preflight").args(args);
        command.output().unwrap()
    };
    let database = folder.path().join("statev2.sqlite");
    let database = database.to_string_lossy();
    let ready = preflight(&["--database-path", &database, "--launcher-protocol", "4"]);
    assert!(ready.status.success());
    let answer: Value = serde_json::from_slice(&ready.stdout).unwrap();
    assert_eq!(answer["status"], "ready");
    assert_eq!(answer["launcherProtocol"], 4);
    assert!(!Path::new(&*database).exists());

    let refused = preflight(&["--database-path", &database]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(refused.stdout.is_empty());
}
