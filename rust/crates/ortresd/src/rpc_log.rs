//! A local log of who answered each client RPC (#3146): one NDJSON line per request,
//! `{"t":<unix ms>,"m":"<method>","o":"answered|failed|handed_back|forwarded","r":<reason>,"ms":<n>}`,
//! in `<stateDir>/logs/ortresd-rpc.ndjson`, rotated to one `.1` file at 5 MB.
//!
//! Only the method tag and fixed codes are written: never a payload, path, id or user
//! text, and nothing leaves the machine. Lines go through a bounded channel to a writer
//! thread, so the socket never waits on the disk; a full channel drops the line and counts
//! it. `ORTRESD_RPC_LOG=0` turns the log off.

use serde_json::json;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

pub const FILE_NAME: &str = "ortresd-rpc.ndjson";
const ROTATE_AT: u64 = 5 * 1024 * 1024;
const CAPACITY: usize = 1024;
/// Longest method tag written as is; anything longer, or not a plain tag, is `"?"`.
const METHOD_MAX_LENGTH: usize = 96;

static LOG: OnceLock<RpcLog> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Answered,
    Failed,
    HandedBack,
    Forwarded,
}

impl Outcome {
    fn code(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Failed => "failed",
            Self::HandedBack => "handed_back",
            Self::Forwarded => "forwarded",
        }
    }
}

struct Entry {
    t: u64,
    method: String,
    outcome: Outcome,
    reason: Option<String>,
    ms: u64,
}

/// Starts the process-wide log under `<state_dir>/logs`, unless `ORTRESD_RPC_LOG=0`.
/// A directory that cannot be made leaves the log off.
pub fn start(state_dir: &Path) {
    if std::env::var("ORTRESD_RPC_LOG").as_deref() == Ok("0") {
        return;
    }
    if let Some(log) = RpcLog::start(&state_dir.join("logs")) {
        let _ = LOG.set(log);
    }
}

/// Records one RPC when the log is on.
pub fn record(method: &str, outcome: Outcome, reason: Option<&str>, ms: u64) {
    if let Some(log) = LOG.get() {
        log.record(method, outcome, reason, ms);
    }
}

pub struct RpcLog {
    lines: mpsc::Sender<Entry>,
    dropped: Arc<AtomicU64>,
}

impl RpcLog {
    fn start(dir: &Path) -> Option<Self> {
        std::fs::create_dir_all(dir).ok()?;
        let (log, mut entries) = Self::channel(CAPACITY);
        let dropped = log.dropped.clone();
        let mut sink = Sink::new(dir.join(FILE_NAME), ROTATE_AT);
        std::thread::Builder::new()
            .name("ortresd-rpc-log".into())
            .spawn(move || {
                let mut reported = 0;
                while let Some(entry) = entries.blocking_recv() {
                    let now_dropped = dropped.load(Ordering::Relaxed);
                    if now_dropped > reported {
                        sink.write(&dropped_line(entry.t, now_dropped - reported));
                        reported = now_dropped;
                    }
                    sink.write(&line(&entry));
                }
            })
            .ok()?;
        Some(log)
    }

    fn channel(capacity: usize) -> (Self, mpsc::Receiver<Entry>) {
        let (lines, entries) = mpsc::channel(capacity);
        let log = Self {
            lines,
            dropped: Arc::new(AtomicU64::new(0)),
        };
        (log, entries)
    }

    fn record(&self, method: &str, outcome: Outcome, reason: Option<&str>, ms: u64) {
        let entry = Entry {
            t: unix_ms(),
            method: method_name(method).to_string(),
            outcome,
            reason: reason.map(|reason| method_name(reason).to_string()),
            ms,
        };
        if self.lines.try_send(entry).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// A method tag as written: only a plain tag (`server.getSettings`), else `"?"`, so a
/// client cannot get its own text into the log through the tag.
fn method_name(tag: &str) -> &str {
    let plain = !tag.is_empty()
        && tag.len() <= METHOD_MAX_LENGTH
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if plain { tag } else { "?" }
}

fn line(entry: &Entry) -> String {
    json!({
        "t": entry.t,
        "m": entry.method,
        "o": entry.outcome.code(),
        "r": entry.reason,
        "ms": entry.ms,
    })
    .to_string()
}

fn dropped_line(t: u64, count: u64) -> String {
    json!({ "t": t, "o": "dropped", "n": count }).to_string()
}

/// The log file, appended to and rotated to one `.1` file when the next line would pass
/// `limit`. A write that fails is lost; the file is reopened for the next one.
struct Sink {
    path: PathBuf,
    limit: u64,
    file: Option<File>,
    size: u64,
}

impl Sink {
    fn new(path: PathBuf, limit: u64) -> Self {
        Self {
            path,
            limit,
            file: None,
            size: 0,
        }
    }

    fn write(&mut self, line: &str) {
        let length = line.len() as u64 + 1;
        if self.file.is_none() {
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
            self.size = self
                .file
                .as_ref()
                .and_then(|file| file.metadata().ok())
                .map_or(0, |metadata| metadata.len());
        }
        if self.size > 0 && self.size + length > self.limit {
            self.file = None;
            let rotated = rotated_path(&self.path);
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(&self.path, &rotated);
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
            self.size = 0;
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if file.write_all(format!("{line}\n").as_bytes()).is_ok() {
            self.size += length;
        } else {
            self.file = None;
        }
    }
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut rotated = path.as_os_str().to_owned();
    rotated.push(".1");
    PathBuf::from(rotated)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    fn entry(method: &str, outcome: Outcome, reason: Option<&str>) -> Entry {
        Entry {
            t: 1_700_000_000_000,
            method: method_name(method).to_string(),
            outcome,
            reason: reason.map(str::to_string),
            ms: 3,
        }
    }

    #[test]
    fn a_line_has_the_fixed_fields_in_order() {
        assert_eq!(
            line(&entry(
                "projects.readFile",
                Outcome::HandedBack,
                Some("locale")
            )),
            r#"{"t":1700000000000,"m":"projects.readFile","o":"handed_back","r":"locale","ms":3}"#
        );
        assert_eq!(
            line(&entry("server.getSettings", Outcome::Answered, None)),
            r#"{"t":1700000000000,"m":"server.getSettings","o":"answered","r":null,"ms":3}"#
        );
    }

    #[test]
    fn a_line_never_contains_the_payload() {
        let secret = r"C:\Users\x\secret";
        let request = json!({
            "_tag": "Request",
            "id": "9",
            "tag": "projects.readFile",
            "payload": { "cwd": secret, "relativePath": "secret.txt" },
        });
        let (log, mut entries) = RpcLog::channel(4);
        let tag = request["tag"].as_str().unwrap_or_default();
        log.record(tag, Outcome::Forwarded, Some("gate"), 0);
        // A client's own text in the tag or a reason is not written either.
        log.record(secret, Outcome::Forwarded, Some("not_ported"), 0);
        log.record("projects.readFile", Outcome::Failed, Some(secret), 0);
        let mut lines = Vec::new();
        while let Ok(entry) = entries.try_recv() {
            lines.push(line(&entry));
        }
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert!(!line.contains("secret"), "{line}");
            assert!(!line.contains("Users"), "{line}");
            let value: Value = serde_json::from_str(line).unwrap_or_default();
            let keys: Vec<&String> = value.as_object().map(|o| o.keys().collect()).unwrap();
            assert_eq!(keys, ["t", "m", "o", "r", "ms"]);
        }
        assert!(lines[1].contains(r#""m":"?""#));
        assert!(lines[2].contains(r#""r":"?""#));
    }

    #[test]
    fn a_full_channel_drops_lines_without_blocking() {
        let (log, mut entries) = RpcLog::channel(CAPACITY);
        for _ in 0..CAPACITY + 5 {
            log.record("server.getSettings", Outcome::Answered, None, 0);
        }
        assert_eq!(log.dropped(), 5);
        let mut kept = 0;
        while entries.try_recv().is_ok() {
            kept += 1;
        }
        assert_eq!(kept, CAPACITY);
    }

    #[test]
    fn the_file_rotates_at_the_size_limit_keeping_one_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let one = line(&entry("server.getSettings", Outcome::Answered, None));
        let per_line = one.len() as u64 + 1;
        let mut sink = Sink::new(path.clone(), per_line * 3);
        for _ in 0..3 {
            sink.write(&one);
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 3);
        assert!(!rotated_path(&path).exists());

        sink.write(&one);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert_eq!(
            std::fs::read_to_string(rotated_path(&path))
                .unwrap()
                .lines()
                .count(),
            3
        );

        for _ in 0..3 {
            sink.write(&one);
        }
        // The older `.1` is replaced; only one old file is kept.
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert_eq!(
            std::fs::read_to_string(rotated_path(&path))
                .unwrap()
                .lines()
                .count(),
            3
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_reopened_sink_counts_the_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let one = line(&entry("server.getSettings", Outcome::Answered, None));
        let per_line = one.len() as u64 + 1;
        Sink::new(path.clone(), per_line * 2).write(&one);
        let mut sink = Sink::new(path.clone(), per_line * 2);
        sink.write(&one);
        sink.write(&one);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert!(rotated_path(&path).exists());
    }

    #[test]
    fn the_log_is_off_when_its_directory_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, "").unwrap();
        assert!(RpcLog::start(&file.join("logs")).is_none());
    }

    #[test]
    fn the_writer_thread_appends_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = RpcLog::start(dir.path()).unwrap();
        log.record("server.getSettings", Outcome::Answered, None, 1);
        log.record("vcs.pull", Outcome::HandedBack, Some("lease"), 2);
        drop(log);
        let path = dir.path().join(FILE_NAME);
        let mut text = String::new();
        for _ in 0..200 {
            text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.lines().count() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let outcomes: Vec<String> = text
            .lines()
            .map(|line| {
                let value: Value = serde_json::from_str(line).unwrap_or_default();
                format!("{} {} {}", value["m"], value["o"], value["r"])
            })
            .collect();
        assert_eq!(
            outcomes,
            [
                r#""server.getSettings" "answered" null"#,
                r#""vcs.pull" "handed_back" "lease""#,
            ]
        );
    }
}
