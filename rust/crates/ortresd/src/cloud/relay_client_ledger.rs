#![allow(dead_code)]

//! Port of `apps/server/src/cloud/RelayClientLedger.ts`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::host_process;
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessIdentity {
    pub pid: i32,
    pub start_time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayClientEntry {
    pub version: u8,
    pub client: ProcessIdentity,
    // A process may rewrite its own argv, so the owner is identified by pid and start time.
    pub owner: ProcessIdentity,
}

pub type RelayClientEntryJson = String;

pub fn decode_entry(json: &str) -> Option<RelayClientEntry> {
    let entry: RelayClientEntry = serde_json::from_str(json).ok()?;
    if entry.version != 1 {
        return None;
    }
    Some(entry)
}

pub fn encode_entry(entry: &RelayClientEntry) -> Result<RelayClientEntryJson, serde_json::Error> {
    serde_json::to_string(entry)
}

pub const ENTRY_DIRECTORY: &str = "relay-clients";
pub static ENTRY_FILE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\d+\.json$").ok());
pub const STOP_POLL_INTERVAL: &str = "50 millis";
pub const STOP_POLL_ATTEMPTS: u32 = 40;

fn stop_poll_interval() -> Duration {
    Duration::from_millis(50)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedProcess {
    pub start_time: String,
    pub command: String,
    pub zombie: bool,
}

// ps lstart needs C locale and UTC for stable parsing.
// Compiled where it is used: kept, it and its caches take most of a megabyte.
pub const DARWIN_PS_LINE: &str =
    r"^\s*(\d+)\s+(\S+)\s+(\w{3} \w{3} +\d{1,2} \d{2}:\d{2}:\d{2} \d{4})\s+(.*)$";

#[cfg(unix)]
mod sys {
    use std::process::{Command, Stdio};

    pub fn process_exists(pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        let Ok(output) = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
        else {
            return false;
        };
        if output.status.success() {
            return true;
        }
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        stderr.contains("operation not permitted") || stderr.contains("not permitted")
    }

    pub fn signal(pid: i32, name: &str) {
        if pid <= 0 {
            return;
        }
        let short = match name {
            "SIGTERM" => "TERM",
            "SIGKILL" => "KILL",
            _ => return,
        };
        let _ = Command::new("kill")
            .arg(format!("-{short}"))
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(windows)]
mod sys {
    use std::process::{Command, Stdio};

    pub fn process_exists(pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        let Ok(output) = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let quoted = format!("\"{pid}\"");
        stdout.lines().any(|line| line.contains(&quoted))
    }

    pub fn signal(pid: i32, _name: &str) {
        if pid <= 0 {
            return;
        }
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(any(unix, windows)))]
mod sys {
    pub fn process_exists(_pid: i32) -> bool {
        false
    }

    pub fn signal(_pid: i32, _name: &str) {}
}

pub fn process_exists(pid: i32) -> bool {
    sys::process_exists(pid)
}

pub fn signal(pid: i32, name: &str) {
    sys::signal(pid, name);
}

fn parse_linux_stat(stat: &str) -> Option<(String, bool)> {
    let close_paren = stat.rfind(')')?;
    let after = stat.get(close_paren + 2..)?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    if fields.is_empty() {
        return None;
    }
    let start_time = fields.get(19)?;
    Some(((*start_time).to_owned(), fields[0] == "Z"))
}

fn observe_linux(pid: i32) -> Option<ObservedProcess> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (start_time, zombie) = parse_linux_stat(&stat)?;
    let cmdline = fs::read_to_string(format!("/proc/{pid}/cmdline")).ok()?;
    let trimmed = cmdline.strip_suffix('\0').unwrap_or(&cmdline);
    Some(ObservedProcess {
        start_time,
        command: trimmed.replace('\0', " "),
        zombie,
    })
}

fn parse_darwin_ps_output(output: &str, pid: i32) -> Option<ObservedProcess> {
    let pattern = Regex::new(DARWIN_PS_LINE).ok()?;
    for line in output.split('\n') {
        let Some(captures) = pattern.captures(line) else {
            continue;
        };
        let matched_pid = captures
            .get(1)
            .and_then(|value| value.as_str().parse::<i32>().ok());
        if matched_pid != Some(pid) {
            continue;
        }
        let status = captures.get(2).map(|value| value.as_str()).unwrap_or("");
        let start_time = captures.get(3).map(|value| value.as_str()).unwrap_or("");
        let command = captures.get(4).map(|value| value.as_str()).unwrap_or("");
        return Some(ObservedProcess {
            zombie: status.starts_with('Z'),
            start_time: start_time.to_owned(),
            command: command.trim_end().to_owned(),
        });
    }
    None
}

fn observe_darwin(pid: i32) -> Option<ObservedProcess> {
    let mut child = Command::new("/bin/ps")
        .args([
            "-ww",
            "-o",
            "pid=,stat=,lstart=,args=",
            "-p",
            &pid.to_string(),
        ])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= Duration::from_secs(5) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let _ = status;
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    parse_darwin_ps_output(&text, pid)
}

fn observe_default(platform: &str, pid: i32) -> Option<ObservedProcess> {
    if platform == "linux" {
        observe_linux(pid)
    } else if platform == "darwin" {
        observe_darwin(pid)
    } else {
        None
    }
}

type ObserveFn = Box<dyn Fn(i32) -> Option<ObservedProcess> + Send + Sync>;
type ExistsFn = Box<dyn Fn(i32) -> bool + Send + Sync>;
type SignalFn = Box<dyn Fn(i32, &str) + Send + Sync>;
type SleepFn = Box<dyn Fn(Duration) + Send + Sync>;

struct ProcessOps {
    platform: String,
    observe: ObserveFn,
    process_exists: ExistsFn,
    signal: SignalFn,
    sleep: SleepFn,
}

fn default_ops(platform: &str) -> ProcessOps {
    let observe_platform = platform.to_owned();
    ProcessOps {
        platform: platform.to_owned(),
        observe: Box::new(move |pid| observe_default(&observe_platform, pid)),
        process_exists: Box::new(process_exists),
        signal: Box::new(signal),
        sleep: Box::new(std::thread::sleep),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompareState {
    Same,
    Gone,
    Unknown,
}

pub struct RelayClientLedger {
    directory: PathBuf,
    owner: Option<ProcessIdentity>,
    recordable: bool,
    enabled: bool,
    ops: Arc<ProcessOps>,
}

impl RelayClientLedger {
    fn observe(&self, pid: i32) -> Option<ObservedProcess> {
        (self.ops.observe)(pid)
    }

    fn identify(&self, pid: i32) -> Option<ProcessIdentity> {
        let observed = self.observe(pid)?;
        if observed.zombie {
            return None;
        }
        Some(ProcessIdentity {
            pid,
            start_time: observed.start_time,
            command: Some(observed.command),
        })
    }

    fn compare(&self, identity: &ProcessIdentity) -> CompareState {
        let Some(observed) = self.observe(identity.pid) else {
            return if (self.ops.process_exists)(identity.pid) {
                CompareState::Unknown
            } else {
                CompareState::Gone
            };
        };
        if !observed.zombie
            && observed.start_time == identity.start_time
            && (identity.command.is_none()
                || identity.command.as_deref() == Some(observed.command.as_str()))
        {
            CompareState::Same
        } else {
            CompareState::Gone
        }
    }

    /// Records a started relay client; the returned closure forgets it once it has stopped.
    pub fn track(&self, pid: i32) -> Box<dyn FnOnce() + Send> {
        if !self.enabled || !self.recordable {
            return Box::new(|| {});
        }
        let Some(client) = self.identify(pid) else {
            eprintln!(
                "Could not record the relay client; it will keep running if this server crashes (pid {pid})"
            );
            return Box::new(|| {});
        };
        let Some(owner) = self.owner.clone() else {
            eprintln!(
                "Could not record the relay client; it will keep running if this server crashes (pid {pid})"
            );
            return Box::new(|| {});
        };
        let Some(command) = client.command.as_deref() else {
            eprintln!(
                "Could not record the relay client; it will keep running if this server crashes (pid {pid})"
            );
            return Box::new(|| {});
        };
        let _ = command;
        let entry_path = self.directory.join(format!("{pid}.json"));
        let entry = RelayClientEntry {
            version: 1,
            client,
            owner,
        };
        let encoded = match encode_entry(&entry) {
            Ok(encoded) => encoded,
            Err(error) => {
                eprintln!("Could not record the relay client: {error}");
                return Box::new(|| {});
            }
        };
        if let Err(error) = write_file_string_atomically(&entry_path, &encoded) {
            eprintln!("Could not record the relay client: {error}");
            return Box::new(|| {});
        }
        let entry_path_for_cleanup = entry_path.clone();
        Box::new(move || {
            if let Err(error) = fs::remove_file(&entry_path_for_cleanup)
                && error.kind() != io::ErrorKind::NotFound
            {
                eprintln!("Could not forget a stopped relay client: {error}");
            }
        })
    }

    // Signals only a process that still has the recorded pid, start time and command line,
    // so a recycled pid is never touched. Returns whether the client is gone.
    fn stop_orphan(&self, client: &ProcessIdentity) -> bool {
        let mut state = self.compare(client);
        if state != CompareState::Same {
            return state == CompareState::Gone;
        }
        eprintln!(
            "Stopping a relay client left by a previous Ortres server (pid {})",
            client.pid
        );
        for name in ["SIGTERM", "SIGKILL"] {
            (self.ops.signal)(client.pid, name);
            let mut attempt = 0u32;
            while attempt < STOP_POLL_ATTEMPTS && state == CompareState::Same {
                (self.ops.sleep)(stop_poll_interval());
                state = self.compare(client);
                attempt += 1;
            }
            if state != CompareState::Same {
                break;
            }
        }
        state == CompareState::Gone
    }

    fn reap_entry(&self, entry_path: &Path) {
        let contents = match fs::read_to_string(entry_path) {
            Ok(contents) => contents,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!("Could not clean up a recorded relay client: {error}");
                }
                return;
            }
        };
        let entry = decode_entry(&contents);
        if let Some(entry) = entry {
            if self.compare(&entry.owner) != CompareState::Gone {
                return;
            }
            if !self.stop_orphan(&entry.client) {
                return;
            }
        }
        if let Err(error) = fs::remove_file(entry_path)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("Could not clean up a recorded relay client: {error}");
        }
    }

    pub fn reap_orphans(&self) {
        if !self.enabled || !self.recordable {
            return;
        }
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return;
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let Some(pattern) = ENTRY_FILE.as_ref() else {
            return;
        };
        for name in names {
            if !pattern.is_match(&name) {
                continue;
            }
            self.reap_entry(&self.directory.join(&name));
        }
    }
}

fn make_with_ops(state_dir: &str, owner_pid: Option<i32>, ops: ProcessOps) -> RelayClientLedger {
    let directory = Path::new(state_dir).join(ENTRY_DIRECTORY);
    let recordable = ops.platform == "linux" || ops.platform == "darwin";
    let ops = Arc::new(ops);
    let mut ledger = RelayClientLedger {
        directory,
        owner: None,
        recordable,
        enabled: true,
        ops,
    };
    let observed_owner = ledger.identify(owner_pid.unwrap_or(std::process::id() as i32));
    ledger.owner = observed_owner.map(|identity| ProcessIdentity {
        pid: identity.pid,
        start_time: identity.start_time,
        command: None,
    });
    ledger
}

pub fn make(state_dir: &str, owner_pid: Option<i32>) -> RelayClientLedger {
    let platform = host_process::platform().to_owned();
    make_with_ops(state_dir, owner_pid, default_ops(&platform))
}

// Reaping finishes before any connector starts, so exactly one serves the tunnel.
pub fn layer(state_dir: &str) -> RelayClientLedger {
    let ledger = make(state_dir, None);
    ledger.reap_orphans();
    ledger
}

pub fn layer_test() -> RelayClientLedger {
    RelayClientLedger {
        directory: PathBuf::new(),
        owner: None,
        recordable: false,
        enabled: false,
        ops: Arc::new(default_ops("win32")),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeProcesses {
        processes: Mutex<HashMap<i32, ObservedProcess>>,
        signals: Mutex<Vec<(i32, String)>>,
    }

    impl FakeProcesses {
        fn new(initial: &[(i32, &str, &str, bool)]) -> Arc<Self> {
            let mut processes = HashMap::new();
            for (pid, start_time, command, zombie) in initial {
                processes.insert(
                    *pid,
                    ObservedProcess {
                        start_time: (*start_time).to_owned(),
                        command: (*command).to_owned(),
                        zombie: *zombie,
                    },
                );
            }
            Arc::new(Self {
                processes: Mutex::new(processes),
                signals: Mutex::new(Vec::new()),
            })
        }

        fn kill(&self, pid: i32) {
            self.processes.lock().unwrap().remove(&pid);
        }

        fn is_alive(&self, pid: i32) -> bool {
            self.processes.lock().unwrap().contains_key(&pid)
        }
    }

    fn ops_for(fake: &Arc<FakeProcesses>, platform: &str) -> ProcessOps {
        let observe_fake = Arc::clone(fake);
        let exists_fake = Arc::clone(fake);
        let signal_fake = Arc::clone(fake);
        ProcessOps {
            platform: platform.to_owned(),
            observe: Box::new(move |pid| observe_fake.processes.lock().unwrap().get(&pid).cloned()),
            process_exists: Box::new(move |pid| exists_fake.is_alive(pid)),
            signal: Box::new(move |pid, name| {
                signal_fake
                    .signals
                    .lock()
                    .unwrap()
                    .push((pid, name.to_owned()));
                signal_fake.kill(pid);
            }),
            sleep: Box::new(|_| {}),
        }
    }

    fn entry_names(state_dir: &Path) -> Vec<String> {
        let directory = state_dir.join(ENTRY_DIRECTORY);
        let Ok(entries) = fs::read_dir(directory) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn decodes_and_encodes_relay_client_entries() {
        let json = r#"{"version":1,"client":{"pid":42,"startTime":"100","command":"relay"},"owner":{"pid":7,"startTime":"50"}}"#;
        let entry = decode_entry(json).expect("entry");
        assert_eq!(entry.client.pid, 42);
        assert_eq!(entry.client.command.as_deref(), Some("relay"));
        assert_eq!(entry.owner.command, None);
        let encoded = encode_entry(&entry).expect("encode");
        assert_eq!(encoded, json);
        assert!(decode_entry("{\"version\":2,\"client\":{\"pid\":1,\"startTime\":\"1\"},\"owner\":{\"pid\":1,\"startTime\":\"1\"}}").is_none());
        assert!(decode_entry("not json").is_none());
    }

    #[test]
    fn parses_linux_stat_and_darwin_ps_lines() {
        let stat = "1234 (relay client) S 1 1234 1234 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 987654 100 200";
        let (start_time, zombie) = parse_linux_stat(stat).expect("stat");
        assert_eq!(start_time, "987654");
        assert!(!zombie);
        let zombie_stat = "1234 (relay) Z 1 1234 1234 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 42 0";
        assert_eq!(parse_linux_stat(zombie_stat), Some(("42".to_owned(), true)));

        let output = "  4321 S+   Sun Dec 20 01:02:03 2026 /usr/bin/relay client  \n";
        let observed = parse_darwin_ps_output(output, 4321).expect("ps line");
        assert_eq!(observed.start_time, "Sun Dec 20 01:02:03 2026");
        assert_eq!(observed.command, "/usr/bin/relay client");
        assert!(!observed.zombie);
        assert!(parse_darwin_ps_output(output, 9999).is_none());
        let zombie = parse_darwin_ps_output("  4321 Z   Sun Dec 20 01:02:03 2026 relay", 4321)
            .expect("zombie line");
        assert!(zombie.zombie);
    }

    fn run_stops_client_left_by_dead_server_and_keeps_live_one(platform: &str) {
        let state = tempfile::tempdir().expect("tempdir");
        let state_dir = state.path().to_string_lossy().into_owned();
        let fake = FakeProcesses::new(&[
            (101, "dead-owner-start", "sleep 600", false),
            (102, "live-owner-start", "sleep 600", false),
            (103, "orphan-start", "sleep 600", false),
            (104, "adopted-start", "sleep 600", false),
        ]);
        let dead = make_with_ops(&state_dir, Some(101), ops_for(&fake, platform));
        let _orphan_cleanup = dead.track(103);
        let live = make_with_ops(&state_dir, Some(102), ops_for(&fake, platform));
        let _adopted_cleanup = live.track(104);
        fake.kill(101);

        let restarted = make_with_ops(&state_dir, None, ops_for(&fake, platform));
        restarted.reap_orphans();

        assert!(!fake.is_alive(103));
        assert!(fake.is_alive(104));
        assert_eq!(entry_names(state.path()), vec!["104.json".to_owned()]);
    }

    #[test]
    fn stops_a_client_left_by_a_dead_server_and_keeps_one_whose_server_still_runs() {
        run_stops_client_left_by_dead_server_and_keeps_live_one("linux");
        run_stops_client_left_by_dead_server_and_keeps_live_one("darwin");
    }

    fn run_never_signals_recycled_pid(platform: &str) {
        let state = tempfile::tempdir().expect("tempdir");
        let state_dir = state.path().to_string_lossy().into_owned();
        let fake = FakeProcesses::new(&[
            (201, "dead-owner-start", "sleep 600", false),
            (202, "unrelated-start", "sleep 600", false),
        ]);
        let dead = make_with_ops(&state_dir, Some(201), ops_for(&fake, platform));
        let _cleanup = dead.track(202);
        fake.kill(201);
        let entry_path = state.path().join(ENTRY_DIRECTORY).join("202.json");
        let mut value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&entry_path).expect("entry file"))
                .expect("json");
        value["client"]["startTime"] = serde_json::Value::String("0".to_owned());
        fs::write(&entry_path, serde_json::to_string(&value).expect("encode")).expect("write");

        let restarted = make_with_ops(&state_dir, None, ops_for(&fake, platform));
        restarted.reap_orphans();

        assert!(fake.is_alive(202));
        assert!(fake.signals.lock().unwrap().is_empty());
        assert_eq!(entry_names(state.path()), Vec::<String>::new());
    }

    #[test]
    fn never_signals_a_recycled_pid_and_forgets_the_stale_record() {
        run_never_signals_recycled_pid("linux");
        run_never_signals_recycled_pid("darwin");
    }

    #[test]
    fn track_and_reap_are_no_ops_on_unrecorded_platforms_and_test_layer() {
        let state = tempfile::tempdir().expect("tempdir");
        let state_dir = state.path().to_string_lossy().into_owned();
        let fake = FakeProcesses::new(&[(301, "owner-start", "owner", false)]);
        let ledger = make_with_ops(&state_dir, Some(301), ops_for(&fake, "win32"));
        ledger.track(301)();
        ledger.reap_orphans();
        assert_eq!(entry_names(state.path()), Vec::<String>::new());

        let test_ledger = layer_test();
        let cleanup = test_ledger.track(301);
        cleanup();
        assert_eq!(entry_names(state.path()), Vec::<String>::new());
    }

    #[test]
    fn track_cleanup_forgets_the_recorded_client() {
        let state = tempfile::tempdir().expect("tempdir");
        let state_dir = state.path().to_string_lossy().into_owned();
        let fake = FakeProcesses::new(&[
            (401, "owner-start", "owner", false),
            (402, "client-start", "relay", false),
        ]);
        let ledger = make_with_ops(&state_dir, Some(401), ops_for(&fake, "linux"));
        let cleanup = ledger.track(402);
        assert!(state.path().join(ENTRY_DIRECTORY).join("402.json").exists());
        cleanup();
        assert!(!state.path().join(ENTRY_DIRECTORY).join("402.json").exists());
    }
}
