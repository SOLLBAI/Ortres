#![allow(dead_code)]
//! Reading usage transcripts from disk (`apps/server/src/usage/usageTranscriptReader.ts`) for
//! the stateless formats and, from the start of a file, Codex's stateful one, and where Claude
//! Code keeps them (`claudeUsageReader.directories` in `provider/Drivers/claudeUsage.ts`).
//!
//! - `list_transcript_files`: `listTranscriptFiles`, the recursive walk in readdir order, then a
//!   stat per candidate filtered by `mtimeMs >= sinceMs`.
//! - `read_transcript_records`: `readTranscriptRecords` for a format without `state` (Claude's):
//!   the `"usage"` byte gate, one trailing `\r` dropped, the unterminated tail parsed into
//!   `tail_records`, and the FNV-1a guard over the 64 bytes before `resumeOffset` that a later
//!   read must match to resume.
//! - `read_codex_transcript_records`: the same loop with a `CodexScanState`, fresh or decoded from
//!   a saved position (`usage_codex_state`); the tail is parsed against a copy of the state, whose
//!   malformed-record timestamps (tentative tail diagnostics included) come back with the result,
//!   and the state after the last complete line comes back encoded.
//!
//! `None` means "Node must do this": a `.jsonl.zst` file (Rust has no zstd decoder), a line over
//! the 8 MiB streaming threshold (Node switches to its selected-field JSON projector there), a
//! line the format parser hands back, a name that is not valid Unicode, or a saved position whose
//! guard starts before the file does.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use ortres_fs::read_file::{is_plain_root, resolve_absolute};

use crate::list_folders::is_js_space;
use crate::usage_records::UsageRecord;

/// `GUARD_LENGTH`.
pub const GUARD_LENGTH: u64 = 64;
/// `STREAMING_THRESHOLD_BYTES`: a longer line goes through Node's streaming projector.
pub const STREAMING_THRESHOLD_BYTES: usize = 8 * 1024 * 1024;

/// `TranscriptFile`.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptFile {
    pub path: String,
    pub size: u64,
    pub mtime_ms: f64,
}

/// What `listTranscriptFiles` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptListing {
    pub files: Vec<TranscriptFile>,
    /// Every candidate path, in walk order.
    pub walked: Vec<String>,
    pub failed_paths: u64,
}

/// `TranscriptParsePosition` of a stateless format (`state` is always `null`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptParsePosition {
    pub resume_offset: u64,
    pub guard_length: u64,
    pub guard_hash: u32,
}

/// `TranscriptParseResult` of a stateless format (`malformedRecords` is always `[]`).
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptParseResult {
    pub records: Vec<UsageRecord>,
    pub tail_records: Vec<UsageRecord>,
    pub position: TranscriptParsePosition,
    pub resumed: bool,
}

/// A stateless `TranscriptUsageFormat`: its ASCII markers and `parseLine`, where `None` hands
/// the line (and so the file) back to Node.
pub struct StatelessFormat {
    pub usage_markers: &'static [&'static str],
    pub parse_line: fn(&str) -> Option<Vec<UsageRecord>>,
}

/// `claudeUsageFormat`.
pub const CLAUDE_FORMAT: StatelessFormat = StatelessFormat {
    usage_markers: &[crate::usage_claude::USAGE_MARKER],
    parse_line: crate::usage_claude::parse_claude_line,
};

/// `grokUsageFormat`.
pub const GROK_FORMAT: StatelessFormat = StatelessFormat {
    usage_markers: &crate::usage_grok::GROK_USAGE_MARKERS,
    parse_line: crate::usage_grok::parse_grok_line,
};

/// `museUsageFormat`.
pub const MUSE_FORMAT: StatelessFormat = StatelessFormat {
    usage_markers: &crate::usage_muse::MUSE_USAGE_MARKERS,
    parse_line: crate::usage_muse::parse_muse_line,
};

fn separator() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

/// `NodePath.join(dir, name)` for a readdir name.
fn join(dir: &str, name: &str) -> String {
    if dir.ends_with(['/', '\\']) && (cfg!(windows) || dir.ends_with('/')) {
        format!("{dir}{name}")
    } else {
        format!("{dir}{}{name}", separator())
    }
}

/// `stats.mtimeMs`: seconds and nanoseconds combined as libuv's `timespec` gives them.
fn mtime_ms(metadata: &std::fs::Metadata) -> Option<f64> {
    let modified = metadata.modified().ok()?;
    #[allow(clippy::cast_precision_loss)]
    let ms = match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as f64 * 1e3 + f64::from(after.subsec_nanos()) / 1e6,
        Err(before) => {
            let before = before.duration();
            -(before.as_secs() as f64 * 1e3 + f64::from(before.subsec_nanos()) / 1e6)
        }
    };
    Some(ms)
}

/// How many directories are read at once.
const WALK_CONCURRENCY: usize = 16;
/// How many files are stat'ed at once.
const STAT_CONCURRENCY: usize = 32;

/// `items` mapped by at most `workers` threads, results in the order of `items`.
pub(crate) fn map_concurrently<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    map: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                return done;
            };
            done.push((index, map(item)));
        }
    };
    let mut done = std::thread::scope(|scope| {
        // The caller is one of the workers, so a single item costs no thread.
        let others: Vec<_> = (1..workers.min(items.len()))
            .filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut done = work();
        for other in others {
            match other.join() {
                Ok(part) => done.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        done
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// A directory's entries (name, is a directory) in readdir order, or `Unreadable`.
enum Listing {
    Entries(Vec<(String, bool)>),
    Unreadable,
}

/// `None` hands back.
fn read_listing(dir: &str) -> Option<Listing> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Some(Listing::Unreadable);
    };
    let mut named = Vec::new();
    for entry in entries {
        // Node's readdir fails as a whole; it then counts the directory once.
        let Ok(entry) = entry else {
            return Some(Listing::Unreadable);
        };
        let name = entry.file_name().into_string().ok()?;
        let Ok(kind) = entry.file_type() else {
            return Some(Listing::Unreadable);
        };
        let kind = if kind.is_symlink() {
            match std::fs::metadata(join(dir, &name)) {
                Ok(metadata) => metadata,
                Err(_) => kind,
            }
        } else {
            kind
        };
        named.push((name, kind.is_dir()));
    }
    // libuv's scandir sorts by `strcmp` off Windows; Windows lists in the file system's order,
    // which `read_dir` keeps.
    if !cfg!(windows) {
        named.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    }
    Some(Listing::Entries(named))
}

/// Appends `dir`'s candidates depth first, so reading order never changes the result.
fn collect_candidates(
    dir: &str,
    listings: &HashMap<String, Listing>,
    file_name: Option<&str>,
    failed_paths: &mut u64,
    out: &mut Vec<String>,
) {
    let Some(Listing::Entries(entries)) = listings.get(dir) else {
        *failed_paths += 1;
        return;
    };
    for (name, is_dir) in entries {
        let child = join(dir, name);
        if *is_dir {
            collect_candidates(&child, listings, file_name, failed_paths, out);
        } else if match file_name {
            Some(file_name) => name == file_name,
            None => name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"),
        } {
            out.push(child);
        }
    }
}

/// `listTranscriptFiles(root, sinceMs, { fileName })`; `None` hands back.
pub fn list_transcript_files(
    root: &str,
    since_ms: f64,
    file_name: Option<&str>,
) -> Option<TranscriptListing> {
    // Sibling directories read together, one level of the tree at a time. Real folders already
    // walked are skipped, so two links to one folder count once and a link loop ends.
    let mut listings = HashMap::new();
    let mut visited = HashSet::new();
    let mut level = vec![root.to_string()];
    while !level.is_empty() {
        let read = map_concurrently(&level, WALK_CONCURRENCY, |dir| read_listing(dir));
        let mut below = Vec::new();
        for (dir, listing) in level.into_iter().zip(read) {
            if let Ok(real) = std::fs::canonicalize(&dir)
                && !visited.insert(real)
            {
                listings.insert(dir, Listing::Entries(Vec::new()));
                continue;
            }
            let listing = listing?;
            if let Listing::Entries(entries) = &listing {
                below.extend(
                    entries
                        .iter()
                        .filter(|(_, is_dir)| *is_dir)
                        .map(|(name, _)| join(&dir, name)),
                );
            }
            listings.insert(dir, listing);
        }
        level = below;
    }
    let mut failed_paths = 0;
    let mut walked = Vec::new();
    collect_candidates(root, &listings, file_name, &mut failed_paths, &mut walked);
    let stats = map_concurrently(&walked, STAT_CONCURRENCY, |path| std::fs::metadata(path));
    let mut files = Vec::new();
    for (path, stat) in walked.iter().zip(stats) {
        match stat {
            Ok(metadata) => {
                let mtime_ms = mtime_ms(&metadata)?;
                if mtime_ms >= since_ms {
                    files.push(TranscriptFile {
                        path: path.clone(),
                        size: metadata.len(),
                        mtime_ms,
                    });
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => failed_paths += 1,
        }
    }
    Some(TranscriptListing {
        files,
        walked,
        failed_paths,
    })
}

/// `fnv1a`.
pub fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

/// Reads up to `length` bytes at `offset` into a zeroed buffer, as `handle.read` fills it.
fn read_window(file: &mut File, offset: u64, length: u64) -> std::io::Result<(Vec<u8>, u64)> {
    let mut window = vec![0_u8; usize::try_from(length).unwrap_or(0)];
    file.seek(SeekFrom::Start(offset))?;
    let mut read = 0;
    while read < window.len() {
        let count = file.read(&mut window[read..])?;
        if count == 0 {
            break;
        }
        read += count;
    }
    Ok((window, read as u64))
}

/// `guardMatches`; `None` hands back (a guard that would start before the file).
fn guard_matches(file: &mut File, position: &TranscriptParsePosition) -> Option<bool> {
    if position.guard_length == 0 || position.guard_length > GUARD_LENGTH {
        return Some(false);
    }
    let start = position.resume_offset.checked_sub(position.guard_length)?;
    Some(match read_window(file, start, position.guard_length) {
        Ok((window, read)) => {
            read == position.guard_length && fnv1a(&window) == position.guard_hash
        }
        Err(_) => false,
    })
}

/// How reading a file went.
enum Outcome<S> {
    /// The result, the state the unfinished tail was parsed with, and the state after the last
    /// complete line (what `position.state` saves).
    Done(TranscriptParseResult, S, S),
    /// Node's `null`: the file could not be opened or read.
    Unreadable,
    /// Node must read it.
    HandBack,
}

/// `readTranscriptRecords`' read loop over `markers` and a line parser with `state`, starting
/// from `initial`. `resume_from` is a saved position with the state decoded from it: when its
/// guard matches, reading continues there with that state.
fn read_inner<S: Clone>(
    path: &str,
    markers: &[&str],
    initial: S,
    parse_line: &dyn Fn(&str, &mut S) -> Option<Vec<UsageRecord>>,
    resume_from: Option<(&TranscriptParsePosition, S)>,
) -> Outcome<S> {
    let Ok(mut file) = File::open(path) else {
        return Outcome::Unreadable;
    };
    let mut start = 0;
    let mut resumed = false;
    let mut state = initial;
    if let Some((position, saved)) = resume_from.filter(|(position, _)| position.resume_offset > 0)
    {
        match guard_matches(&mut file, position) {
            None => return Outcome::HandBack,
            Some(true) => {
                start = position.resume_offset;
                resumed = true;
                state = saved;
            }
            Some(false) => {}
        }
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Outcome::Unreadable;
    }

    let gate = |line: &[u8]| {
        markers.iter().any(|marker| {
            line.windows(marker.len())
                .any(|window| window == marker.as_bytes())
        })
    };
    let parse = |line: &[u8], state: &mut S, out: &mut Vec<UsageRecord>| -> Option<()> {
        if !gate(line) {
            return Some(());
        }
        let content = line.strip_suffix(b"\r").unwrap_or(line);
        out.extend(parse_line(&String::from_utf8_lossy(content), state)?);
        Some(())
    };

    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut records = Vec::new();
    let mut tail_records = Vec::new();
    let mut resume_offset = start;
    let mut line = Vec::new();
    let mut tail_state = None;
    loop {
        line.clear();
        let read = match reader.read_until(b'\n', &mut line) {
            Ok(read) => read,
            Err(_) => return Outcome::Unreadable,
        };
        if read == 0 {
            break;
        }
        let terminated = line.last() == Some(&b'\n');
        let content = if terminated {
            &line[..line.len() - 1]
        } else {
            &line[..]
        };
        if content.len() > STREAMING_THRESHOLD_BYTES {
            return Outcome::HandBack;
        }
        if terminated {
            if parse(content, &mut state, &mut records).is_none() {
                return Outcome::HandBack;
            }
            resume_offset += read as u64;
        } else {
            // An unfinished tail stays outside `records` and the position, and is parsed
            // against a copy of the state.
            let mut copy = state.clone();
            if parse(content, &mut copy, &mut tail_records).is_none() {
                return Outcome::HandBack;
            }
            tail_state = Some(copy);
            break;
        }
    }

    let guard_length = GUARD_LENGTH.min(resume_offset);
    let mut guard_hash = 0;
    if guard_length > 0 {
        let mut file = reader.into_inner();
        match read_window(&mut file, resume_offset - guard_length, guard_length) {
            Ok((window, _)) => guard_hash = fnv1a(&window),
            Err(_) => return Outcome::Unreadable,
        }
    }
    Outcome::Done(
        TranscriptParseResult {
            records,
            tail_records,
            position: TranscriptParsePosition {
                resume_offset,
                guard_length,
                guard_hash,
            },
            resumed,
        },
        tail_state.unwrap_or_else(|| state.clone()),
        state,
    )
}

/// `readTranscriptRecords(filePath, format, resumeFrom)` for a stateless format:
/// `Some(Some(result))`, `Some(None)` for Node's `null`, or `None` to hand back.
pub fn read_transcript_records(
    path: &str,
    format: &StatelessFormat,
    resume_from: Option<&TranscriptParsePosition>,
) -> Option<Option<TranscriptParseResult>> {
    if path.ends_with(".jsonl.zst") {
        return None;
    }
    let parse = |line: &str, _: &mut ()| (format.parse_line)(line);
    let resume_from = resume_from.map(|position| (position, ()));
    match read_inner(path, format.usage_markers, (), &parse, resume_from) {
        Outcome::Done(result, (), ()) => Some(Some(result)),
        Outcome::Unreadable => Some(None),
        Outcome::HandBack => None,
    }
}

/// A saved Codex `TranscriptParsePosition`: the offset and guard, and `state` as Node encoded it
/// (`null` when none was saved).
#[derive(Debug, Clone, PartialEq)]
pub struct CodexParsePosition {
    pub position: TranscriptParsePosition,
    pub state: serde_json::Value,
}

/// What `readTranscriptRecords(filePath, codexUsageFormat, resumeFrom)` returns: the result,
/// `malformedRecords` (`readMalformedRecords` of the state the tail was parsed with, so it
/// includes tentative tail diagnostics) and `position.state`, the encoded state after the last
/// complete line.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexTranscriptRead {
    pub result: TranscriptParseResult,
    pub malformed_records: Vec<i64>,
    pub state: serde_json::Value,
}

/// `readTranscriptRecords(filePath, codexUsageFormat, resumeFrom)`: `Some(Some(read))`,
/// `Some(None)` for Node's `null`, or `None` to hand back. A saved state the schema rejects, or a
/// guard that no longer matches, reads the file from its start with a fresh `CodexScanState`.
pub fn read_codex_transcript_records(
    path: &str,
    resume_from: Option<&CodexParsePosition>,
) -> Option<Option<CodexTranscriptRead>> {
    use crate::usage_codex::CodexScanState;
    if path.ends_with(".jsonl.zst") {
        return None;
    }
    let saved = match resume_from {
        Some(saved) if !saved.state.is_null() => {
            CodexScanState::decode(&saved.state)?.map(|state| (&saved.position, state))
        }
        _ => None,
    };
    let parse =
        |line: &str, state: &mut CodexScanState| crate::usage_codex::parse_codex_line(line, state);
    match read_inner(
        path,
        &crate::usage_codex::CODEX_USAGE_MARKERS,
        CodexScanState::default(),
        &parse,
        saved,
    ) {
        Outcome::Done(result, state, committed) => Some(Some(CodexTranscriptRead {
            result,
            malformed_records: state.malformed_timestamps().to_vec(),
            state: committed.encode(),
        })),
        Outcome::Unreadable => Some(None),
        Outcome::HandBack => None,
    }
}

/// What `readTranscriptRecords(filePath, piUsageFormat, resumeFrom)` returns (`omp`'s format is
/// the same with its own provider): the result and `position.state`, the session id after the last
/// complete line.
#[derive(Debug, Clone, PartialEq)]
pub struct PiTranscriptRead {
    pub result: TranscriptParseResult,
    pub state: crate::usage_pi::PiScanState,
}

/// `readTranscriptRecords(filePath, <provider>'s Pi format, resumeFrom)`, with `resume_from` a
/// saved position and its decoded `{ sessionId }`: `Some(Some(read))`, `Some(None)` for Node's
/// `null`, or `None` to hand back.
pub fn read_pi_transcript_records(
    path: &str,
    provider: &str,
    resume_from: Option<(&TranscriptParsePosition, crate::usage_pi::PiScanState)>,
) -> Option<Option<PiTranscriptRead>> {
    if path.ends_with(".jsonl.zst") {
        return None;
    }
    let parse = |line: &str, state: &mut crate::usage_pi::PiScanState| {
        crate::usage_pi::parse_pi_line(provider, line, state)
    };
    match read_inner(
        path,
        &crate::usage_pi::PI_USAGE_MARKERS,
        crate::usage_pi::PiScanState::default(),
        &parse,
        resume_from,
    ) {
        Outcome::Done(result, _, state) => Some(Some(PiTranscriptRead { result, state })),
        Outcome::Unreadable => Some(None),
        Outcome::HandBack => None,
    }
}

/// `path.join(a, b)` / `path.resolve(a, b)` for an absolute `a` this port resolves exactly.
pub(crate) fn resolve_under(base: &str, name: &str) -> Option<String> {
    is_plain_root(base).then(|| resolve_absolute(&format!("{base}{}{name}", separator())))
}

/// `path.resolve(a)` for an absolute `a` this port resolves exactly.
pub(crate) fn resolve_plain(path: &str) -> Option<String> {
    is_plain_root(path).then(|| resolve_absolute(path))
}

/// `claudeUsageReader.directories`: the one `projects` folder, or none without a Claude
/// instance config (`home_path` is its `homePath`). `None` hands back: a home Rust cannot resolve
/// without the process cwd.
pub fn claude_usage_directories(
    home_path: Option<&str>,
    claude_config_dir: Option<&str>,
    home_directory: &str,
) -> Option<Vec<String>> {
    let Some(home_path) = home_path else {
        return Some(Vec::new());
    };
    let configured = home_path.trim_matches(is_js_space);
    let home = if configured.is_empty() {
        match claude_config_dir
            .map(|dir| dir.trim_matches(is_js_space))
            .filter(|dir| !dir.is_empty())
        {
            Some(dir) => dir.to_string(),
            None => resolve_under(home_directory, ".claude")?,
        }
    } else {
        ortres_paths::expand_home_path(configured, home_directory)
    };
    Some(vec![resolve_under(&home, "projects")?])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::usage_claude::tests::{numbers_as_f64, record_json};
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use std::path::Path;

    fn result_json(result: Option<&TranscriptParseResult>) -> Value {
        result.map_or(Value::Null, |result| {
            json!({
                "records": result.records.iter().map(record_json).collect::<Vec<_>>(),
                "tailRecords": result.tail_records.iter().map(record_json).collect::<Vec<_>>(),
                "malformedRecords": [],
                "position": {
                    "resumeOffset": result.position.resume_offset,
                    "guardLength": result.position.guard_length,
                    "guardHash": result.position.guard_hash,
                    "state": null,
                },
                "resumed": result.resumed,
            })
        })
    }

    /// `rust/fixtures/golden/usage.claudeTranscriptFiles/`: Node's real `listTranscriptFiles`
    /// and `readTranscriptRecords(…, claudeUsageFormat)` on `scenario.json`, step by step.
    #[test]
    fn transcript_files_match_node() {
        let scenario: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/usage.claudeTranscriptFiles/scenario.json"
        ))
        .expect("scenario");
        let golden: Vec<Value> =
            include_str!("../../../fixtures/golden/usage.claudeTranscriptFiles/node.ndjson")
                .lines()
                .map(|line| serde_json::from_str(line).expect("golden line"))
                .collect();
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let at = |path: &str| join(&root, &path.replace('/', &separator().to_string()));
        let relative = |path: &str| path[root.len() + 1..].replace(separator(), "/");
        let files = scenario["files"].as_object().expect("files");
        for (path, content) in files {
            let path = at(path);
            std::fs::create_dir_all(Path::new(&path).parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, content.as_str().expect("content")).expect("write");
        }

        let mut actual = Vec::new();
        for since_ms in [0.0, 8.64e15] {
            let listing = list_transcript_files(&root, since_ms, None).expect("listed");
            actual.push(json!({
                "step": "list",
                "sinceMs": since_ms,
                "walked": listing.walked.iter().map(|path| relative(path)).collect::<Vec<_>>(),
                "files": listing.files.iter().map(|file| json!({ "path": relative(&file.path), "size": file.size })).collect::<Vec<_>>(),
                "failedPaths": listing.failed_paths,
            }));
        }
        let missing = list_transcript_files(&at("nope"), 0.0, None).expect("listed");
        actual.push(json!({ "step": "list-missing", "files": [], "walked": missing.walked, "failedPaths": missing.failed_paths }));

        let mut positions = std::collections::HashMap::new();
        for path in files.keys().filter(|path| path.ends_with(".jsonl")) {
            let result = read_transcript_records(&at(path), &CLAUDE_FORMAT, None).expect("read");
            positions.insert(path.clone(), result.as_ref().map(|result| result.position));
            actual.push(
                json!({ "step": "read", "path": path, "result": result_json(result.as_ref()) }),
            );
        }
        let appends = scenario["appends"].as_object().expect("appends");
        let rewrites = scenario["rewrites"].as_object().expect("rewrites");
        for (path, text) in appends {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(at(path))
                .expect("open");
            file.write_all(text.as_str().expect("text").as_bytes())
                .expect("append");
        }
        for (path, text) in rewrites {
            std::fs::write(at(path), text.as_str().expect("text")).expect("rewrite");
        }
        for path in appends.keys().chain(rewrites.keys()) {
            let position = positions[path].expect("position");
            let result =
                read_transcript_records(&at(path), &CLAUDE_FORMAT, Some(&position)).expect("read");
            actual.push(
                json!({ "step": "resume", "path": path, "result": result_json(result.as_ref()) }),
            );
        }
        let missing =
            read_transcript_records(&at("nope.jsonl"), &CLAUDE_FORMAT, None).expect("read");
        actual.push(json!({ "step": "read-missing", "result": result_json(missing.as_ref()) }));

        assert_eq!(
            actual.iter().map(numbers_as_f64).collect::<Vec<_>>(),
            golden.iter().map(numbers_as_f64).collect::<Vec<_>>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn transcript_files_follow_symlinked_folders_once_without_looping() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("projects");
        let moved = dir.path().join("elsewhere").join("-moved");
        std::fs::create_dir_all(root.join("-real")).unwrap();
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(root.join("-real").join("a.jsonl"), "{}\n").unwrap();
        std::fs::write(moved.join("b.jsonl"), "{}\n").unwrap();
        symlink(&moved, root.join("-moved")).unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let listed = list_transcript_files(&root_text, 0.0, None).expect("listed");
        let mut names: Vec<String> = listed
            .files
            .iter()
            .map(|file| {
                Path::new(&file.path)
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                Path::new("-moved")
                    .join("b.jsonl")
                    .to_string_lossy()
                    .into_owned(),
                Path::new("-real")
                    .join("a.jsonl")
                    .to_string_lossy()
                    .into_owned(),
            ]
        );

        let aliases = dir.path().join("aliases");
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(&aliases).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("b.jsonl"), "{}\n").unwrap();
        symlink(&shared, aliases.join("-a")).unwrap();
        symlink(&shared, aliases.join("-b")).unwrap();
        symlink(&aliases, shared.join("loop")).unwrap();
        let aliases_text = aliases.to_string_lossy().into_owned();
        let listed = list_transcript_files(&aliases_text, 0.0, None).expect("listed");
        assert_eq!(listed.files.len(), 1);
        assert_eq!(listed.failed_paths, 0);
    }

    #[test]
    fn hands_back_what_node_reads_differently() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::write(path("a.jsonl.zst"), "x").expect("write");
        assert_eq!(
            read_transcript_records(&path("a.jsonl.zst"), &CLAUDE_FORMAT, None),
            None
        );
        // A line past the streaming threshold goes through Node's JSON projector.
        let long = format!(
            "{{\"usage\":\"{}\"}}\n",
            "x".repeat(STREAMING_THRESHOLD_BYTES)
        );
        std::fs::write(path("long.jsonl"), long).expect("write");
        assert_eq!(
            read_transcript_records(&path("long.jsonl"), &CLAUDE_FORMAT, None),
            None
        );
        // A line the Claude parser cannot be sure of (a local-time timestamp).
        std::fs::write(
            path("local.jsonl"),
            "{\"type\":\"assistant\",\"timestamp\":\"2025-06-01T12:00:00\",\"message\":{\"model\":\"m\",\"usage\":{}}}\n",
        )
        .expect("write");
        assert_eq!(
            read_transcript_records(&path("local.jsonl"), &CLAUDE_FORMAT, None),
            None
        );
        // A saved guard that would start before the file.
        std::fs::write(path("short.jsonl"), "{}\n").expect("write");
        let position = TranscriptParsePosition {
            resume_offset: 3,
            guard_length: 10,
            guard_hash: 0,
        };
        assert_eq!(
            read_transcript_records(&path("short.jsonl"), &CLAUDE_FORMAT, Some(&position)),
            None
        );
        // An out-of-range guard length never resumes, as in Node.
        let position = TranscriptParsePosition {
            resume_offset: 3,
            guard_length: 65,
            guard_hash: 0,
        };
        let result = read_transcript_records(&path("short.jsonl"), &CLAUDE_FORMAT, Some(&position))
            .expect("read")
            .expect("result");
        assert!(!result.resumed);
    }

    #[test]
    fn fnv1a_matches_node() {
        // `fnv1a(Buffer.from(...))` in Node.
        assert_eq!(fnv1a(b""), 0x811c_9dc5);
        assert_eq!(fnv1a(b"a"), 3_826_002_220);
        assert_eq!(fnv1a(b"usage\n"), 1_874_585_862);
    }

    #[test]
    fn claude_directories_follow_settings_env_and_home() {
        let home = if cfg!(windows) {
            "C:\\Users\\u"
        } else {
            "/home/u"
        };
        let sep = separator();
        assert_eq!(claude_usage_directories(None, None, home), Some(vec![]));
        assert_eq!(
            claude_usage_directories(Some("  "), None, home),
            Some(vec![format!("{home}{sep}.claude{sep}projects")])
        );
        let configured = if cfg!(windows) {
            "D:\\claude"
        } else {
            "/opt/claude"
        };
        assert_eq!(
            claude_usage_directories(Some(""), Some(configured), home),
            Some(vec![format!("{configured}{sep}projects")])
        );
        assert_eq!(
            claude_usage_directories(Some("~/alt"), Some(configured), home),
            Some(vec![format!("{home}{sep}alt{sep}projects")])
        );
        // A relative home resolves against the process cwd: Node's.
        assert_eq!(claude_usage_directories(Some(""), Some("rel"), home), None);
    }
}
