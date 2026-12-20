//! ortresd-report: reads ortresd's local RPC log (#3146) and prints which methods Rust
//! answers, which go to Node, and why (#3152). It only reads the log files; it never
//! opens a database and sends nothing anywhere. Paste its output into an issue.
//!
//! Usage: ortresd-report [--dir <logs dir>] [--since <hours>] [--json]
//!
//! The logs dir defaults to `$ORTRES_HOME/userdata/logs`, else `~/.ortres/userdata/logs`.
//! Both `ortresd-rpc.ndjson.1` (the older, rotated file) and `ortresd-rpc.ndjson` are read.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

/// The log file `rpc_log` writes, and its one rotation.
const FILE_NAME: &str = "ortresd-rpc.ndjson";
const ROTATED_FILE_NAME: &str = "ortresd-rpc.ndjson.1";
/// The reason `rpc_log` gives a request forwarded because no Rust handler routes it.
const NOT_PORTED: &str = "not_ported";
const TOP_REASONS: usize = 3;
const TOP_NOT_PORTED: usize = 20;

const USAGE: &str = "Usage: ortresd-report [--dir <logs dir>] [--since <hours>] [--json]

Reads ortresd's local RPC log (ortresd-rpc.ndjson and its .1 rotation) and prints, per
method, how often Rust answered it and how often it went to Node, and why.

  --dir <dir>      logs dir (default: $ORTRES_HOME/userdata/logs, else ~/.ortres/userdata/logs)
  --since <hours>  only lines from the last <hours> hours
  --json           print the same data as JSON
";

#[derive(Debug, Default, PartialEq)]
struct Options {
    dir: Option<PathBuf>,
    since_hours: Option<f64>,
    json: bool,
    help: bool,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => {
                let dir = args.next().ok_or("--dir needs a value")?;
                options.dir = Some(PathBuf::from(dir));
            }
            "--since" => {
                let value = args.next().ok_or("--since needs a value")?;
                let hours = value
                    .parse::<f64>()
                    .ok()
                    .filter(|hours| hours.is_finite() && *hours > 0.0)
                    .ok_or_else(|| {
                        format!("--since needs a positive number of hours, not {value}")
                    })?;
                options.since_hours = Some(hours);
            }
            "--json" => options.json = true,
            "-h" | "--help" => options.help = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(options)
}

/// `$ORTRES_HOME/userdata/logs`, else `~/.ortres/userdata/logs`. An empty `ORTRES_HOME`
/// counts as unset, as it does for the server.
fn default_dir(ortres_home: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    let base = match ortres_home.map(str::trim).filter(|value| !value.is_empty()) {
        Some(ortres_home) => PathBuf::from(ortres_home),
        None => home?.join(".ortres"),
    };
    Some(base.join("userdata").join("logs"))
}

fn home_dir() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Answered,
    Failed,
    HandedBack,
    Forwarded,
}

impl Outcome {
    fn parse(code: &str) -> Option<Self> {
        match code {
            "answered" => Some(Self::Answered),
            "failed" => Some(Self::Failed),
            "handed_back" => Some(Self::HandedBack),
            "forwarded" => Some(Self::Forwarded),
            _ => None,
        }
    }
}

/// One line of the log.
#[derive(Debug, PartialEq)]
enum Line {
    Rpc {
        t: u64,
        method: String,
        outcome: Outcome,
        reason: Option<String>,
        ms: u64,
    },
    /// `{"t","o":"dropped","n"}`: lines the writer could not keep up with.
    Dropped { t: u64, count: u64 },
}

fn parse_line(bytes: &[u8]) -> Option<Line> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let t = value.get("t")?.as_u64()?;
    let outcome = value.get("o")?.as_str()?;
    if outcome == "dropped" {
        let count = value.get("n")?.as_u64()?;
        return Some(Line::Dropped { t, count });
    }
    let reason = match value.get("r") {
        None | Some(Value::Null) => None,
        Some(reason) => Some(reason.as_str()?.to_string()),
    };
    Some(Line::Rpc {
        t,
        method: value.get("m")?.as_str()?.to_string(),
        outcome: Outcome::parse(outcome)?,
        reason,
        ms: value.get("ms")?.as_u64()?,
    })
}

#[derive(Debug, Default)]
struct MethodStats {
    answered: u64,
    failed: u64,
    handed_back: u64,
    forwarded: u64,
    reasons: HashMap<String, u64>,
    not_ported: u64,
    /// Times of requests ortresd handled itself. A forwarded line always has `ms: 0`
    /// (ortresd never sees Node's reply), so it is left out of p50/p95.
    durations: Vec<u64>,
}

impl MethodStats {
    fn total(&self) -> u64 {
        self.answered + self.failed + self.handed_back + self.forwarded
    }

    fn to_node(&self) -> u64 {
        self.handed_back + self.forwarded
    }
}

#[derive(Debug, Default)]
struct Report {
    files: Vec<PathBuf>,
    lines: u64,
    malformed: u64,
    dropped: u64,
    /// Lines older than `--since`, left out.
    skipped_old: u64,
    first_t: Option<u64>,
    last_t: Option<u64>,
    since_hours: Option<f64>,
    methods: HashMap<String, MethodStats>,
}

impl Report {
    fn new(since_hours: Option<f64>) -> Self {
        Self {
            since_hours,
            ..Self::default()
        }
    }

    /// Adds every line of `reader`; lines at or after `cutoff` (unix ms) only, when given.
    fn read(&mut self, reader: impl BufRead, cutoff: Option<u64>) -> std::io::Result<()> {
        for bytes in reader.split(b'\n') {
            let bytes = bytes?;
            let bytes = bytes.strip_suffix(b"\r").unwrap_or(&bytes);
            if bytes.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            self.add(parse_line(bytes), cutoff);
        }
        Ok(())
    }

    fn add(&mut self, line: Option<Line>, cutoff: Option<u64>) {
        let Some(line) = line else {
            self.malformed += 1;
            return;
        };
        let t = match &line {
            Line::Rpc { t, .. } | Line::Dropped { t, .. } => *t,
        };
        if cutoff.is_some_and(|cutoff| t < cutoff) {
            self.skipped_old += 1;
            return;
        }
        self.first_t = Some(self.first_t.map_or(t, |first| first.min(t)));
        self.last_t = Some(self.last_t.map_or(t, |last| last.max(t)));
        match line {
            Line::Dropped { count, .. } => self.dropped += count,
            Line::Rpc {
                method,
                outcome,
                reason,
                ms,
                ..
            } => {
                self.lines += 1;
                let stats = self.methods.entry(method).or_default();
                match outcome {
                    Outcome::Answered => stats.answered += 1,
                    Outcome::Failed => stats.failed += 1,
                    Outcome::HandedBack => stats.handed_back += 1,
                    Outcome::Forwarded => stats.forwarded += 1,
                }
                if outcome != Outcome::Forwarded {
                    stats.durations.push(ms);
                }
                if let Some(reason) = reason {
                    if outcome == Outcome::Forwarded && reason == NOT_PORTED {
                        stats.not_ported += 1;
                    }
                    *stats.reasons.entry(reason).or_default() += 1;
                }
            }
        }
    }

    /// Methods, most often sent to Node first; ties by total, then by name.
    fn rows(&self) -> Vec<Row<'_>> {
        let mut rows: Vec<Row<'_>> = self
            .methods
            .iter()
            .map(|(method, stats)| Row::new(method, stats))
            .collect();
        rows.sort_by(|a, b| {
            b.stats
                .to_node()
                .cmp(&a.stats.to_node())
                .then(b.stats.total().cmp(&a.stats.total()))
                .then(a.method.cmp(b.method))
        });
        rows
    }

    /// The methods most often forwarded with `not_ported`: candidates to port next.
    fn not_ported(&self) -> Vec<(&str, u64)> {
        let mut methods: Vec<(&str, u64)> = self
            .methods
            .iter()
            .filter(|(_, stats)| stats.not_ported > 0)
            .map(|(method, stats)| (method.as_str(), stats.not_ported))
            .collect();
        methods.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        methods.truncate(TOP_NOT_PORTED);
        methods
    }

    fn not_ported_total(&self) -> u64 {
        self.methods.values().map(|stats| stats.not_ported).sum()
    }
}

struct Row<'a> {
    method: &'a str,
    stats: &'a MethodStats,
    reasons: Vec<(&'a str, u64)>,
    p50: Option<u64>,
    p95: Option<u64>,
}

impl<'a> Row<'a> {
    fn new(method: &'a str, stats: &'a MethodStats) -> Self {
        let mut durations = stats.durations.clone();
        durations.sort_unstable();
        Self {
            method,
            stats,
            reasons: top_reasons(&stats.reasons, TOP_REASONS),
            p50: percentile(&durations, 50),
            p95: percentile(&durations, 95),
        }
    }
}

/// The `limit` most frequent reasons; ties by name.
fn top_reasons(reasons: &HashMap<String, u64>, limit: usize) -> Vec<(&str, u64)> {
    let mut ranked: Vec<(&str, u64)> = reasons
        .iter()
        .map(|(reason, count)| (reason.as_str(), *count))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    ranked.truncate(limit);
    ranked
}

/// The nearest-rank percentile of sorted values: the smallest value with at least
/// `percent`% of the values at or below it.
fn percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

/// `part` as a percentage of `total`, with one decimal.
fn percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)]
    let share = part as f64 * 100.0 / total as f64;
    (share * 10.0).round() / 10.0
}

fn format_ms(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_string(), |ms| ms.to_string())
}

fn render_markdown(report: &Report) -> String {
    let mut out = String::new();
    let files: Vec<String> = report
        .files
        .iter()
        .map(|file| file.display().to_string())
        .collect();
    let _ = writeln!(out, "## ortresd hand-back report\n");
    let _ = writeln!(out, "- files: {}", files.join(", "));
    if let Some(hours) = report.since_hours {
        let _ = writeln!(
            out,
            "- since: last {hours} h ({} older lines left out)",
            report.skipped_old
        );
    }
    if let (Some(first), Some(last)) = (report.first_t, report.last_t) {
        let _ = writeln!(out, "- span: {:.1} h", hours_between(first, last));
    }
    let _ = writeln!(
        out,
        "- requests: {} in {} methods; malformed lines skipped: {}; lines dropped by the writer: {}\n",
        report.lines,
        report.methods.len(),
        report.malformed,
        report.dropped
    );

    let _ = writeln!(
        out,
        "| method | total | answered% | failed% | handed_back% | forwarded% | top reasons | p50 ms | p95 ms |"
    );
    let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---|---:|---:|");
    for row in report.rows() {
        let stats = row.stats;
        let total = stats.total();
        let reasons: Vec<String> = row
            .reasons
            .iter()
            .map(|(reason, count)| format!("{reason}:{count}"))
            .collect();
        let _ = writeln!(
            out,
            "| {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} | {} |",
            row.method,
            total,
            percent(stats.answered, total),
            percent(stats.failed, total),
            percent(stats.handed_back, total),
            percent(stats.forwarded, total),
            if reasons.is_empty() {
                "-".to_string()
            } else {
                reasons.join(", ")
            },
            format_ms(row.p50),
            format_ms(row.p95),
        );
    }

    let not_ported = report.not_ported();
    let not_ported_total = report.not_ported_total();
    let _ = writeln!(
        out,
        "\n### Top {TOP_NOT_PORTED} not_ported methods (forwarded to Node, no Rust handler)\n"
    );
    if not_ported.is_empty() {
        let _ = writeln!(out, "None.");
    } else {
        let _ = writeln!(out, "| method | not_ported | share% |");
        let _ = writeln!(out, "|---|---:|---:|");
        for (method, count) in not_ported {
            let _ = writeln!(
                out,
                "| {method} | {count} | {:.1} |",
                percent(count, not_ported_total)
            );
        }
    }
    out
}

fn hours_between(first: u64, last: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let ms = last.saturating_sub(first) as f64;
    ms / 3_600_000.0
}

fn render_json(report: &Report) -> Value {
    let methods: Vec<Value> = report
        .rows()
        .iter()
        .map(|row| {
            let stats = row.stats;
            let total = stats.total();
            json!({
                "method": row.method,
                "total": total,
                "answered": stats.answered,
                "failed": stats.failed,
                "handed_back": stats.handed_back,
                "forwarded": stats.forwarded,
                "answered_pct": percent(stats.answered, total),
                "failed_pct": percent(stats.failed, total),
                "handed_back_pct": percent(stats.handed_back, total),
                "forwarded_pct": percent(stats.forwarded, total),
                "top_reasons": row
                    .reasons
                    .iter()
                    .map(|(reason, count)| json!({ "reason": reason, "count": count }))
                    .collect::<Vec<_>>(),
                "p50_ms": row.p50,
                "p95_ms": row.p95,
            })
        })
        .collect();
    let not_ported_total = report.not_ported_total();
    let not_ported: Vec<Value> = report
        .not_ported()
        .iter()
        .map(|(method, count)| {
            json!({
                "method": method,
                "count": count,
                "share_pct": percent(*count, not_ported_total),
            })
        })
        .collect();
    json!({
        "files": report
            .files
            .iter()
            .map(|file| file.display().to_string())
            .collect::<Vec<_>>(),
        "since_hours": report.since_hours,
        "first_t": report.first_t,
        "last_t": report.last_t,
        "requests": report.lines,
        "malformed": report.malformed,
        "dropped": report.dropped,
        "skipped_old": report.skipped_old,
        "methods": methods,
        "not_ported": not_ported,
    })
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The oldest `t` kept for `--since <hours>`.
fn cutoff(now_ms: u64, since_hours: Option<f64>) -> Option<u64> {
    since_hours.map(|hours| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let window = (hours * 3_600_000.0).min(u64::MAX as f64) as u64;
        now_ms.saturating_sub(window)
    })
}

/// Reads the rotated file, then the current one, from `dir`.
fn build(dir: &Path, since_hours: Option<f64>, now_ms: u64) -> Result<Report, String> {
    let mut report = Report::new(since_hours);
    let cutoff = cutoff(now_ms, since_hours);
    for name in [ROTATED_FILE_NAME, FILE_NAME] {
        let path = dir.join(name);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        report
            .read(BufReader::new(file), cutoff)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        report.files.push(path);
    }
    if report.files.is_empty() {
        return Err(format!(
            "no {FILE_NAME} in {} (is ortresd running with ORTRESD_RPC_LOG on?)",
            dir.display()
        ));
    }
    Ok(report)
}

fn main() -> ExitCode {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("ortresd-report: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if options.help {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let ortres_home = std::env::var("ORTRES_HOME").ok();
    let Some(dir) = options
        .dir
        .clone()
        .or_else(|| default_dir(ortres_home.as_deref(), home_dir().as_deref()))
    else {
        eprintln!("ortresd-report: no home directory; pass --dir");
        return ExitCode::from(2);
    };
    match build(&dir, options.since_hours, unix_ms()) {
        Ok(report) => {
            if options.json {
                println!("{:#}", render_json(&report));
            } else {
                print!("{}", render_markdown(&report));
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("ortresd-report: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const HOUR: u64 = 3_600_000;
    const NOW: u64 = 1_800_000_000_000;

    /// Lines as `rpc_log` writes them, plus one broken line and one dropped count.
    fn sample() -> String {
        let old = NOW - 5 * HOUR;
        let new = NOW - HOUR;
        let mut lines = Vec::new();
        // server.getSettings: 4 answered, durations 1..4.
        for ms in 1..=4 {
            lines.push(format!(
                r#"{{"t":{new},"m":"server.getSettings","o":"answered","r":null,"ms":{ms}}}"#
            ));
        }
        // projects.readFile: 2 answered, 3 handed back (locale x2, io), 1 failed.
        lines.push(format!(
            r#"{{"t":{new},"m":"projects.readFile","o":"answered","r":null,"ms":10}}"#
        ));
        lines.push(format!(
            r#"{{"t":{new},"m":"projects.readFile","o":"answered","r":null,"ms":20}}"#
        ));
        lines.push(format!(
            r#"{{"t":{new},"m":"projects.readFile","o":"handed_back","r":"locale","ms":30}}"#
        ));
        lines.push(format!(
            r#"{{"t":{new},"m":"projects.readFile","o":"handed_back","r":"locale","ms":40}}"#
        ));
        lines.push(format!(
            r#"{{"t":{old},"m":"projects.readFile","o":"handed_back","r":"io","ms":50}}"#
        ));
        lines.push(format!(
            r#"{{"t":{new},"m":"projects.readFile","o":"failed","r":null,"ms":60}}"#
        ));
        // orchestration.dispatchCommand: forwarded, not ported (5x, 1 of them old).
        for t in [old, new, new, new, new] {
            lines.push(format!(
                r#"{{"t":{t},"m":"orchestration.dispatchCommand","o":"forwarded","r":"not_ported","ms":0}}"#
            ));
        }
        // vcs.pull: forwarded by the gate once, handed back on a lease once.
        lines.push(format!(
            r#"{{"t":{new},"m":"vcs.pull","o":"forwarded","r":"gate","ms":0}}"#
        ));
        lines.push(format!(
            r#"{{"t":{new},"m":"vcs.pull","o":"handed_back","r":"lease","ms":7}}"#
        ));
        lines.push("{\"t\":1,\"m\":\"broken\"".to_string());
        lines.push(r#"{"t":1,"m":"x","o":"exploded","r":null,"ms":1}"#.to_string());
        lines.push(format!(r#"{{"t":{new},"o":"dropped","n":3}}"#));
        lines.join("\n") + "\n"
    }

    fn report(since_hours: Option<f64>) -> Report {
        let mut report = Report::new(since_hours);
        report
            .read(sample().as_bytes(), cutoff(NOW, since_hours))
            .unwrap();
        report
    }

    #[test]
    fn parses_the_lines_rpc_log_writes() {
        assert_eq!(
            parse_line(
                br#"{"t":1700000000000,"m":"projects.readFile","o":"handed_back","r":"locale","ms":3}"#
            ),
            Some(Line::Rpc {
                t: 1_700_000_000_000,
                method: "projects.readFile".into(),
                outcome: Outcome::HandedBack,
                reason: Some("locale".into()),
                ms: 3,
            })
        );
        assert_eq!(
            parse_line(br#"{"t":5,"o":"dropped","n":2}"#),
            Some(Line::Dropped { t: 5, count: 2 })
        );
        assert_eq!(
            parse_line(br#"{"t":5,"m":"a","o":"answered","r":7,"ms":1}"#),
            None
        );
        assert_eq!(parse_line(b"not json"), None);
    }

    #[test]
    fn a_malformed_line_is_skipped_and_counted() {
        let report = report(None);
        assert_eq!(report.malformed, 2);
        assert_eq!(report.lines, 17);
        assert_eq!(report.dropped, 3);
        assert!(!report.methods.contains_key("broken"));
        assert!(!report.methods.contains_key("x"));
        let mut report = Report::new(None);
        report.read(&b"\xff\xfe\n\r\n\n"[..], None).unwrap();
        assert_eq!((report.malformed, report.lines), (1, 0));
    }

    #[test]
    fn percentages_per_outcome() {
        let report = report(None);
        let read = &report.methods["projects.readFile"];
        assert_eq!(read.total(), 6);
        assert_eq!(percent(read.answered, read.total()), 33.3);
        assert_eq!(percent(read.failed, read.total()), 16.7);
        assert_eq!(percent(read.handed_back, read.total()), 50.0);
        assert_eq!(percent(read.forwarded, read.total()), 0.0);
        assert_eq!(percent(0, 0), 0.0);
        let markdown = render_markdown(&report);
        assert!(
            markdown.contains(
                "| projects.readFile | 6 | 33.3 | 16.7 | 50.0 | 0.0 | locale:2, io:1 | 30 | 60 |"
            ),
            "{markdown}"
        );
    }

    #[test]
    fn p50_and_p95_use_nearest_rank_and_skip_forwarded() {
        assert_eq!(percentile(&[], 50), None);
        assert_eq!(percentile(&[7], 95), Some(7));
        assert_eq!(percentile(&[1, 2, 3, 4], 50), Some(2));
        assert_eq!(percentile(&[1, 2, 3, 4], 95), Some(4));
        let hundred: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile(&hundred, 50), Some(50));
        assert_eq!(percentile(&hundred, 95), Some(95));

        let report = report(None);
        let rows = report.rows();
        let pull = rows.iter().find(|row| row.method == "vcs.pull").unwrap();
        // The forwarded line's `ms: 0` is not a measured time.
        assert_eq!((pull.p50, pull.p95), (Some(7), Some(7)));
        let dispatch = rows
            .iter()
            .find(|row| row.method == "orchestration.dispatchCommand")
            .unwrap();
        assert_eq!((dispatch.p50, dispatch.p95), (None, None));
    }

    #[test]
    fn reasons_rank_by_count_then_name_and_keep_three() {
        let reasons: HashMap<String, u64> = [("io", 2), ("locale", 5), ("db", 2), ("lease", 1)]
            .into_iter()
            .map(|(reason, count)| (reason.to_string(), count))
            .collect();
        assert_eq!(
            top_reasons(&reasons, 3),
            [("locale", 5), ("db", 2), ("io", 2)]
        );
    }

    #[test]
    fn rows_sort_by_handed_back_plus_forwarded() {
        let report = report(None);
        let order: Vec<&str> = report.rows().iter().map(|row| row.method).collect();
        assert_eq!(
            order,
            [
                "orchestration.dispatchCommand",
                "projects.readFile",
                "vcs.pull",
                "server.getSettings",
            ]
        );
        assert_eq!(report.not_ported(), [("orchestration.dispatchCommand", 5)]);
    }

    #[test]
    fn since_leaves_out_older_lines() {
        let report = report(Some(2.0));
        assert_eq!(report.skipped_old, 2);
        assert_eq!(report.lines, 15);
        let read = &report.methods["projects.readFile"];
        assert_eq!(read.handed_back, 2);
        assert!(!read.reasons.contains_key("io"));
        assert_eq!(
            report.methods["orchestration.dispatchCommand"].not_ported,
            4
        );
        assert_eq!(cutoff(NOW, Some(2.0)), Some(NOW - 2 * HOUR));
        assert_eq!(cutoff(NOW, None), None);
        assert_eq!(cutoff(5, Some(1.0)), Some(0));
    }

    #[test]
    fn json_carries_the_same_data() {
        let value = render_json(&report(None));
        assert_eq!(value["requests"], 17);
        assert_eq!(value["malformed"], 2);
        assert_eq!(
            value["methods"][0]["method"],
            "orchestration.dispatchCommand"
        );
        assert_eq!(value["methods"][0]["forwarded_pct"], 100.0);
        assert_eq!(value["methods"][0]["p50_ms"], Value::Null);
        assert_eq!(
            value["methods"][1]["top_reasons"],
            json!([{ "reason": "locale", "count": 2 }, { "reason": "io", "count": 1 }])
        );
        assert_eq!(value["not_ported"][0]["count"], 5);
        assert_eq!(value["not_ported"][0]["share_pct"], 100.0);
    }

    #[test]
    fn reads_the_rotated_file_then_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let line = |ms: u64| {
            format!(r#"{{"t":{NOW},"m":"server.getSettings","o":"answered","r":null,"ms":{ms}}}"#)
        };
        std::fs::write(dir.path().join(ROTATED_FILE_NAME), line(1) + "\n").unwrap();
        std::fs::write(dir.path().join(FILE_NAME), line(9) + "\n").unwrap();
        let report = build(dir.path(), None, NOW).unwrap();
        assert_eq!(report.files.len(), 2);
        assert!(report.files[0].ends_with(ROTATED_FILE_NAME));
        assert_eq!(report.methods["server.getSettings"].durations, [1, 9]);

        let empty = tempfile::tempdir().unwrap();
        assert!(build(empty.path(), None, NOW).is_err());
    }

    #[test]
    fn the_default_dir_follows_ortres_home() {
        let home = Path::new("/home/u");
        assert_eq!(
            default_dir(Some("/data/ortres"), Some(home)),
            Some(PathBuf::from("/data/ortres").join("userdata").join("logs"))
        );
        assert_eq!(
            default_dir(Some("  "), Some(home)),
            Some(home.join(".ortres").join("userdata").join("logs"))
        );
        assert_eq!(
            default_dir(None, Some(home)),
            Some(home.join(".ortres").join("userdata").join("logs"))
        );
        assert_eq!(default_dir(None, None), None);
    }

    #[test]
    fn parses_the_arguments() {
        let args = |list: &[&str]| parse_args(list.iter().map(|arg| (*arg).to_string()));
        assert_eq!(
            args(&["--dir", "logs", "--since", "24", "--json"]),
            Ok(Options {
                dir: Some(PathBuf::from("logs")),
                since_hours: Some(24.0),
                json: true,
                help: false,
            })
        );
        assert!(args(&["--since", "-1"]).is_err());
        assert!(args(&["--since"]).is_err());
        assert!(args(&["--bogus"]).is_err());
    }
}
