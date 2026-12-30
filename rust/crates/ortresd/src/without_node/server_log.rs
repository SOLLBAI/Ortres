//! The log of a server without Node: what `tracing` is told in Ortres's own crates, one JSON object
//! per line in `<stateDir>/logs/server.ndjson`, with one older file beside it. It never leaves this
//! machine. [`redaction`] takes out what must not be in it.
//!
//! A thread of its own redacts and writes, so the server never waits for the disk: lines that do
//! not fit in the queue are dropped and counted.

pub(crate) mod redaction;

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

pub const FILE_NAME: &str = "server.ndjson";
/// As `ortresd-rpc.ndjson`. Node's server leaves its lines to whoever started it, without a limit.
const ROTATE_AT: u64 = 5 * 1024 * 1024;
const QUEUE: usize = 1024;
/// A longer value is not looked at, only counted.
const MAX_CAPTURED: usize = 16 * 1024;

static LOG: OnceLock<Lines> = OnceLock::new();

/// Call it once this process owns the home. Without a file the server goes on without this log.
pub fn start(state_dir: &Path, level: LevelFilter) {
    if level == LevelFilter::OFF {
        return;
    }
    let path = state_dir.join("logs").join(FILE_NAME);
    let lines = match Lines::start(path.clone(), ROTATE_AT) {
        Ok(lines) => lines,
        Err(error) => {
            eprintln!(
                "No server log: {} cannot be written: {error}",
                path.display()
            );
            return;
        }
    };
    let log = Log {
        level,
        lines: lines.clone(),
    };
    if tracing::subscriber::set_global_default(log).is_err() || LOG.set(lines.clone()).is_err() {
        return;
    }
    // At every level, so that the log shows each start.
    lines.send(Line {
        level: "INFO",
        target: "ortresd",
        fields: vec![
            ("message", Captured::Plain(json!("The server started"))),
            ("pid", Captured::Plain(json!(std::process::id()))),
            ("logLevel", Captured::Plain(json!(level.to_string()))),
        ],
        ..Line::now()
    });
    log_panics();
    println!("Server log: {}", path.display());
}

/// Where a panic was and not its message, which can quote the text that the code was working on.
fn log_panics() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let place = panic.location().map(ToString::to_string);
        tracing::error!(place, "A part of the server panicked");
        print(panic);
    }));
}

/// Waits until what was logged so far is in the file, for `patience` at most. It blocks, so it is
/// for the end of the process.
pub fn flush(patience: Duration) {
    if let Some(lines) = LOG.get() {
        lines.flush(patience);
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Captured {
    /// A number, a boolean or a text of this program.
    Plain(Value),
    Text(String),
    /// How many bytes it had.
    TooLong(usize),
}

struct Line {
    unix_ms: u64,
    level: &'static str,
    target: &'static str,
    fields: Vec<(&'static str, Captured)>,
}

impl Line {
    fn now() -> Self {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        Self {
            unix_ms: since.map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            }),
            level: "INFO",
            target: "ortresd",
            fields: Vec::new(),
        }
    }

    /// `serde_json` escapes line breaks, so a value cannot begin another line.
    fn written(self) -> String {
        let mut line = Map::new();
        line.insert(
            "time".into(),
            json!(crate::iso::format(self.unix_ms as f64)),
        );
        line.insert("level".into(), json!(self.level));
        line.insert("target".into(), json!(self.target));
        for (name, value) in self.fields {
            let value = match value {
                Captured::Plain(value) => value,
                Captured::Text(text) => redaction::field(name, &text),
                Captured::TooLong(bytes) => json!(format!("[{bytes} bytes left out]")),
            };
            // A field of an event cannot stand in for one of the line.
            let name = match name {
                "time" | "level" | "target" => format!("field.{name}"),
                name => name.to_owned(),
            };
            line.insert(name, value);
        }
        Value::Object(line).to_string()
    }
}

enum Job {
    Line(Line),
    Flush(SyncSender<()>),
}

#[derive(Clone)]
struct Lines {
    queue: SyncSender<Job>,
    dropped: Arc<AtomicU64>,
}

impl Lines {
    fn start(path: PathBuf, limit: u64) -> std::io::Result<Self> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut file = LogFile::open(path, limit)?;
        let (lines, jobs) = Self::queue(QUEUE);
        let dropped = Arc::clone(&lines.dropped);
        std::thread::Builder::new()
            .name("ortresd-server-log".into())
            .spawn(move || {
                for job in jobs {
                    let lost = dropped.swap(0, Ordering::Relaxed);
                    if lost > 0 {
                        file.write(&lost_line(lost));
                    }
                    match job {
                        Job::Line(line) => file.write(&line.written()),
                        Job::Flush(done) => {
                            let _ = done.try_send(());
                        }
                    }
                }
            })?;
        Ok(lines)
    }

    fn queue(capacity: usize) -> (Self, Receiver<Job>) {
        let (queue, jobs) = sync_channel(capacity);
        let lines = Self {
            queue,
            dropped: Arc::default(),
        };
        (lines, jobs)
    }

    fn send(&self, line: Line) {
        if self.queue.try_send(Job::Line(line)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self, patience: Duration) {
        let end = Instant::now() + patience;
        let (done, written) = sync_channel(1);
        let mut job = Job::Flush(done);
        while let Err(TrySendError::Full(back)) = self.queue.try_send(job) {
            if Instant::now() >= end {
                return;
            }
            job = back;
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = written.recv_timeout(end.saturating_duration_since(Instant::now()));
    }
}

fn lost_line(count: u64) -> String {
    let line = Line {
        level: "WARN",
        fields: vec![
            ("message", Captured::Plain(json!("Log lines were dropped"))),
            ("count", Captured::Plain(json!(count))),
        ],
        ..Line::now()
    };
    line.written()
}

/// Never longer than `limit`, and one older file no longer than that. A line that cannot be written
/// is lost.
struct LogFile {
    path: PathBuf,
    limit: u64,
    file: Option<File>,
    size: u64,
}

impl LogFile {
    fn open(path: PathBuf, limit: u64) -> std::io::Result<Self> {
        let file = open_for_appending(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            limit,
            file: Some(file),
            size,
        })
    }

    fn write(&mut self, line: &str) {
        let length = line.len() as u64 + 1;
        if self.size > 0 && self.size + length > self.limit && !self.rotate() {
            return;
        }
        if self.file.is_none() {
            self.file = open_for_appending(&self.path).ok();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        // Counted even when it failed: a part of it may be there.
        self.size += length;
        if file.write_all(format!("{line}\n").as_bytes()).is_err() {
            self.file = None;
        }
    }

    /// `false` when there is no room.
    fn rotate(&mut self) -> bool {
        self.file = None;
        let mut older = self.path.clone().into_os_string();
        older.push(".1");
        let _ = std::fs::remove_file(&older);
        // Windows moves no file that another program holds. It is emptied then, or it would grow
        // for as long as that lasts.
        let mut emptying = OpenOptions::new();
        emptying.write(true).truncate(true);
        if std::fs::rename(&self.path, &older).is_err() && emptying.open(&self.path).is_err() {
            return false;
        }
        self.size = 0;
        true
    }
}

fn open_for_appending(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Takes events and no spans.
struct Log {
    level: LevelFilter,
    lines: Lines,
}

impl Subscriber for Log {
    /// The libraries are left out: at their finer levels they tell of headers and bodies.
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event()
            && *metadata.level() <= self.level
            && metadata.target().starts_with("ortres")
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.level)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        self.lines.send(Line {
            level: event.metadata().level().as_str(),
            target: event.metadata().target(),
            fields: fields.0,
            ..Line::now()
        });
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

struct Fields(Vec<(&'static str, Captured)>);

impl Fields {
    fn plain(&mut self, field: &Field, value: Value) {
        self.0.push((field.name(), Captured::Plain(value)));
    }
}

impl Visit for Fields {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.plain(field, json!(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.plain(field, json!(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.plain(field, json!(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.plain(field, json!(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let mut text = Bounded::default();
        let _ = fmt::write(&mut text, format_args!("{value:?}"));
        self.0.push((field.name(), text.captured()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let mut text = Bounded::default();
        let _ = fmt::Write::write_str(&mut text, value);
        self.0.push((field.name(), text.captured()));
    }
}

/// Keeps nothing of a text over [`MAX_CAPTURED`]: a secret that the end cuts through would no
/// longer be known as one.
#[derive(Default)]
struct Bounded {
    text: String,
    bytes: usize,
}

impl Bounded {
    fn captured(self) -> Captured {
        if self.bytes > MAX_CAPTURED {
            Captured::TooLong(self.bytes)
        } else {
            Captured::Text(self.text)
        }
    }
}

impl fmt::Write for Bounded {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        self.bytes += part.len();
        if self.bytes <= MAX_CAPTURED {
            self.text.push_str(part);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "server_log_tests.rs"]
mod tests;
