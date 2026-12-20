#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/OpenCodeServerLedger.ts`.

use std::path::Path;
use std::time::Duration;

use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::claude_process::{ProcessSignal, signal_process_group};

const ENTRY_DIRECTORY: &str = "opencode-servers";
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(50);
const STOP_POLL_ATTEMPTS: u32 = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: i64,
    #[serde(rename = "startTime")]
    pub start_time: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeServerEntry {
    pub version: u8,
    pub pgid: i64,
    pub pid: i64,
    #[serde(rename = "startTime")]
    pub start_time: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    pub port: i64,
    #[serde(rename = "stateDir")]
    pub state_dir: String,
    pub owner: ProcessIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeServerEntryJson {
    #[serde(flatten)]
    pub entry: OpenCodeServerEntry,
}

/// `decodeEntry`: JSON string -> entry only when the protocol version is 1
/// and all required fields have the declared types.
pub fn decode_entry(value: &str) -> Option<OpenCodeServerEntry> {
    let parsed: serde_json::Value = serde_json::from_str(value).ok()?;
    decode_entry_value(&parsed)
}

fn decode_entry_value(value: &serde_json::Value) -> Option<OpenCodeServerEntry> {
    let object = value.as_object()?;
    if object.get("version")?.as_i64()? != 1 {
        return None;
    }
    let entry = serde_json::from_value::<OpenCodeServerEntry>(value.clone()).ok()?;
    if entry.version != 1 {
        return None;
    }
    Some(entry)
}

/// `encodeEntry`: entry -> compact JSON string.
pub fn encode_entry(entry: &OpenCodeServerEntry) -> Result<String, String> {
    serde_json::to_string(entry).map_err(|error| error.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedProcess {
    pub pid: i64,
    pub pgid: i64,
    pub start_time: String,
    pub command: String,
    pub zombie: bool,
}

/// `parseDarwinPs`: parses `ps -ww -o pid=,pgid=,stat=,lstart=,args=`.
pub fn parse_darwin_ps(output: &str) -> Vec<ObservedProcess> {
    let mut observed = Vec::new();
    for line in output.split('\n') {
        let bytes = line.as_bytes();
        let mut positions: Vec<(usize, usize)> = Vec::new();
        let mut cursor = 0usize;
        while cursor < bytes.len() && positions.len() < 8 {
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor >= bytes.len() {
                break;
            }
            let start = cursor;
            while cursor < bytes.len() && !bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            positions.push((start, cursor));
        }
        if positions.len() < 8 {
            continue;
        }
        let token = |index: usize| &line[positions[index].0..positions[index].1];
        let Ok(pid) = token(0).parse::<i64>() else {
            continue;
        };
        let Ok(pgid) = token(1).parse::<i64>() else {
            continue;
        };
        observed.push(ObservedProcess {
            pid,
            pgid,
            zombie: token(2).starts_with('Z'),
            start_time: line[positions[3].0..positions[7].1].to_owned(),
            command: line[positions[7].1..].trim().to_owned(),
        });
    }
    observed
}

/// `runsServe`.
pub fn runs_serve(observed: &ObservedProcess, args: &[String]) -> bool {
    observed.command.ends_with(&format!(" {}", args.join(" ")))
}

async fn signal_group(pgid: i64, signal: ProcessSignal) {
    let _ = signal_process_group(pgid, signal).await;
}

async fn group_exists(pgid: i64) -> bool {
    if pgid <= 0 {
        return false;
    }
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg("kill -s 0 -- \"$1\"")
        .arg("t3-group-exists")
        .arg(format!("-{pgid}"))
        .env("LC_ALL", "C")
        .output()
        .await;
    match output {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
            !(stderr.contains("esrch") || stderr.contains("no such process"))
        }
        Err(_) => false,
    }
}

async fn observe_linux(pid: i64, group: Option<i64>) -> Option<ObservedProcess> {
    let stat = tokio::fs::read_to_string(format!("/proc/{pid}/stat"))
        .await
        .ok()?;
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 2..)?.trim();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let pgid = fields.get(2)?.parse::<i64>().ok()?;
    let start_time = fields.get(19)?.to_string();
    if group.is_some_and(|group| pgid != group) {
        return None;
    }
    let cmdline = tokio::fs::read_to_string(format!("/proc/{pid}/cmdline"))
        .await
        .ok()?;
    let cmdline = cmdline.strip_suffix('\0').unwrap_or(&cmdline);
    Some(ObservedProcess {
        pid,
        pgid,
        start_time,
        command: cmdline.replace('\0', " "),
        zombie: fields.first().copied() == Some("Z"),
    })
}

async fn ps_darwin(selection: &[String]) -> Vec<ObservedProcess> {
    let mut command = Command::new("/bin/ps");
    command
        .arg("-ww")
        .arg("-o")
        .arg("pid=,pgid=,stat=,lstart=,args=")
        .args(selection)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match tokio::time::timeout(Duration::from_secs(5), command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            parse_darwin_ps(&String::from_utf8_lossy(&output.stdout))
        }
        _ => Vec::new(),
    }
}

async fn observe(platform: &str, pid: i64) -> Option<ObservedProcess> {
    if platform == "linux" {
        observe_linux(pid, None).await
    } else if platform == "darwin" {
        ps_darwin(&["-p".to_owned(), pid.to_string()])
            .await
            .into_iter()
            .find(|candidate| candidate.pid == pid)
    } else {
        None
    }
}

async fn observe_group(platform: &str, pgid: i64) -> Vec<ObservedProcess> {
    if platform == "linux" {
        let Ok(mut entries) = tokio::fs::read_dir("/proc").await else {
            return Vec::new();
        };
        let mut found = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = name.parse::<i64>() else {
                continue;
            };
            if let Some(observed) = observe_linux(pid, Some(pgid)).await {
                found.push(observed);
            }
        }
        found
    } else if platform == "darwin" {
        ps_darwin(&["-A".to_owned()])
            .await
            .into_iter()
            .filter(|candidate| candidate.pgid == pgid)
            .collect()
    } else {
        Vec::new()
    }
}

async fn is_running(platform: &str, identity: &ProcessIdentity) -> bool {
    observe(platform, identity.pid)
        .await
        .is_some_and(|observed| !observed.zombie && observed.start_time == identity.start_time)
}

/// `make` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MakeInput {
    pub state_dir: String,
    pub owner_pid: Option<u32>,
}

/// `track` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedServer {
    pub pid: i64,
    pub port: i64,
    pub args: Vec<String>,
}

/// The cleanup effect returned by `track`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackHandle {
    entry_path: Option<String>,
}

impl TrackHandle {
    /// Removes the ledger entry; failures are intentionally ignored (`forget`).
    pub async fn forget(self) {
        if let Some(entry_path) = self.entry_path {
            let _ = tokio::fs::remove_file(entry_path).await;
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenCodeServerLedger {
    state_dir: String,
    owner: Option<ProcessIdentity>,
    platform: &'static str,
    disabled: bool,
}

fn host_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn ledger_directory(state_dir: &str) -> String {
    Path::new(state_dir)
        .join(ENTRY_DIRECTORY)
        .to_string_lossy()
        .into_owned()
}

fn is_entry_file(name: &str) -> bool {
    match name.strip_suffix(".json") {
        Some(stem) => !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()),
        None => false,
    }
}

/// `make`.
pub async fn make(input: &MakeInput) -> OpenCodeServerLedger {
    let platform = host_platform();
    let owner_pid = input.owner_pid.unwrap_or_else(std::process::id) as i64;
    let owner = observe(platform, owner_pid)
        .await
        .map(|observed| ProcessIdentity {
            pid: owner_pid,
            start_time: observed.start_time,
        });
    OpenCodeServerLedger {
        state_dir: input.state_dir.clone(),
        owner,
        platform,
        disabled: false,
    }
}

/// `layer`: make the ledger and reap orphans in the background.
pub async fn layer(input: &MakeInput) -> OpenCodeServerLedger {
    let ledger = make(input).await;
    let reaper = ledger.clone();
    tokio::spawn(async move {
        reaper.reap_orphans().await;
    });
    ledger
}

/// `layerTest`: a ledger whose `track` records nothing.
pub fn layer_test() -> OpenCodeServerLedger {
    OpenCodeServerLedger {
        state_dir: String::new(),
        owner: None,
        platform: "test",
        disabled: true,
    }
}

impl OpenCodeServerLedger {
    /// `track`.
    pub async fn track(&self, server: &TrackedServer) -> TrackHandle {
        if self.disabled || (self.platform != "linux" && self.platform != "darwin") {
            return TrackHandle { entry_path: None };
        }
        let pgid = server.pid;
        let leader = observe(self.platform, pgid).await;
        let members: Vec<ObservedProcess> = match leader {
            Some(leader) if !leader.zombie && leader.pgid == pgid => vec![leader],
            _ => observe_group(self.platform, pgid)
                .await
                .into_iter()
                .filter(|candidate| !candidate.zombie)
                .collect(),
        };
        let member = members
            .iter()
            .find(|candidate| runs_serve(candidate, &server.args))
            .or_else(|| members.first());
        let (Some(owner), Some(member)) = (&self.owner, member) else {
            return TrackHandle { entry_path: None };
        };
        let entry_path = Path::new(&ledger_directory(&self.state_dir))
            .join(format!("{pgid}.json"))
            .to_string_lossy()
            .into_owned();
        let entry = OpenCodeServerEntry {
            version: 1,
            pgid,
            pid: member.pid,
            start_time: member.start_time.clone(),
            command: member.command.clone(),
            args: Some(server.args.clone()),
            port: server.port,
            state_dir: self.state_dir.clone(),
            owner: owner.clone(),
        };
        let Ok(contents) = encode_entry(&entry) else {
            return TrackHandle { entry_path: None };
        };
        if write_file_string_atomically(&entry_path, &contents).is_err() {
            return TrackHandle { entry_path: None };
        }
        TrackHandle {
            entry_path: Some(entry_path),
        }
    }

    async fn stop_orphan(&self, entry: &OpenCodeServerEntry) {
        let Some(observed) = observe(self.platform, entry.pid).await else {
            return;
        };
        if observed.zombie
            || observed.start_time != entry.start_time
            || observed.pgid != entry.pgid
            || (observed.command != entry.command
                && !entry
                    .args
                    .as_ref()
                    .is_some_and(|args| runs_serve(&observed, args)))
        {
            return;
        }
        signal_group(entry.pgid, ProcessSignal::Term).await;
        let mut attempts = 0;
        while attempts < STOP_POLL_ATTEMPTS && group_exists(entry.pgid).await {
            tokio::time::sleep(STOP_POLL_INTERVAL).await;
            attempts += 1;
        }
        if group_exists(entry.pgid).await {
            signal_group(entry.pgid, ProcessSignal::Kill).await;
        }
    }

    async fn reap_entry(&self, entry_path: &str) {
        if let Ok(contents) = tokio::fs::read_to_string(entry_path).await
            && let Some(entry) = decode_entry(&contents)
            && entry.state_dir == self.state_dir
        {
            if is_running(self.platform, &entry.owner).await {
                return;
            }
            self.stop_orphan(&entry).await;
        }
        let _ = tokio::fs::remove_file(entry_path).await;
    }

    /// `reapOrphans`.
    pub async fn reap_orphans(&self) {
        if self.disabled {
            return;
        }
        let directory = ledger_directory(&self.state_dir);
        let Ok(mut entries) = tokio::fs::read_dir(&directory).await else {
            return;
        };
        let mut paths = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_entry_file(&name) {
                paths.push(entry.path().to_string_lossy().into_owned());
            }
        }
        for path in paths {
            self.reap_entry(&path).await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn entry(args: Option<Vec<String>>) -> OpenCodeServerEntry {
        OpenCodeServerEntry {
            version: 1,
            pgid: 100,
            pid: 101,
            start_time: "Mon Jan  5 10:00:00 2026".into(),
            command: "/usr/bin/opencode serve --port=4096".into(),
            args,
            port: 4096,
            state_dir: "/tmp/ortres".into(),
            owner: ProcessIdentity {
                pid: 7,
                start_time: "Mon Jan  5 09:00:00 2026".into(),
            },
        }
    }

    #[test]
    fn decodes_and_encodes_entries_including_legacy_without_args() {
        let modern = entry(Some(vec!["serve".into(), "--port=4096".into()]));
        let encoded = encode_entry(&modern).unwrap();
        assert_eq!(decode_entry(&encoded), Some(modern));
        let legacy = r#"{"version":1,"pgid":1,"pid":2,"startTime":"t","command":"c","port":3,"stateDir":"/s","owner":{"pid":4,"startTime":"u"}}"#;
        let decoded = decode_entry(legacy).unwrap();
        assert!(decoded.args.is_none());
        assert_eq!(decoded.pgid, 1);
        assert_eq!(
            decode_entry(
                r#"{"version":2,"pgid":1,"pid":2,"startTime":"t","command":"c","port":3,"stateDir":"/s","owner":{"pid":4,"startTime":"u"}}"#
            ),
            None
        );
        assert_eq!(decode_entry("not json"), None);
    }

    #[test]
    fn parses_darwin_ps_lines_and_ignores_malformed_ones() {
        let output = "  100   100 Ss   Mon Jan  5 10:00:00 2026 /usr/bin/opencode serve --port=4096  \nnot a ps line\n  200   200 Z+   Tue Jan  6 11:00:00 2026 zombie serve\n";
        let parsed = parse_darwin_ps(output);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 100);
        assert_eq!(parsed[0].pgid, 100);
        assert_eq!(parsed[0].start_time, "Mon Jan  5 10:00:00 2026");
        assert_eq!(parsed[0].command, "/usr/bin/opencode serve --port=4096");
        assert!(!parsed[0].zombie);
        assert!(parsed[1].zombie);
    }

    #[test]
    fn runs_serve_matches_trailing_arguments() {
        let observed = ObservedProcess {
            pid: 1,
            pgid: 1,
            start_time: "t".into(),
            command: "opencode serve --hostname=127.0.0.1 --port=4096".into(),
            zombie: false,
        };
        let args = vec![
            "serve".to_owned(),
            "--hostname=127.0.0.1".to_owned(),
            "--port=4096".to_owned(),
        ];
        assert!(runs_serve(&observed, &args));
        let other = vec!["serve".to_owned(), "--port=4097".to_owned()];
        assert!(!runs_serve(&observed, &other));
    }

    #[test]
    fn entry_file_matching_requires_numeric_json_name() {
        assert!(is_entry_file("123.json"));
        assert!(!is_entry_file("123.txt"));
        assert!(!is_entry_file("abc.json"));
        assert!(!is_entry_file(".json"));
    }
}
