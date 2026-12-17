//! OpenCode usage outer walk, ported from `readOpenCodeUsage` in
//! `packages/provider-opencode/src/server/usage.ts` outside the per-database scan (P75).

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::opencode_usage::{
    OpenCodeMessageFallback, is_opencode_database_name, parse_opencode_message,
};
use crate::opencode_usage_db::{
    OpenCodeRowCache, OpenCodeScanInput, open_opencode_database, scan_opencode_database,
};
use crate::usage_record::UsageRecord;

pub const LEGACY_STAT_BATCH: usize = 256;

#[derive(Debug, PartialEq)]
pub struct OpenCodeUsageFile {
    pub path: PathBuf,
    pub records: Vec<UsageRecord>,
}

/// `OpenCodeUsageReadResult`.
#[derive(Debug, PartialEq)]
pub struct OpenCodeUsageReadResult {
    pub files: Vec<OpenCodeUsageFile>,
    pub missing: bool,
    pub error: bool,
}

fn primary_weight(character: char) -> u32 {
    match character {
        '_' => 0,
        '-' => 1,
        '.' => 2,
        '0'..='9' => 3 + u32::from(character as u8 - b'0'),
        'a'..='z' => 13 + u32::from(character as u8 - b'a'),
        'A'..='Z' => 13 + u32::from(character as u8 - b'A'),
        _ => 100 + character as u32,
    }
}

/// The sort comparator: `opencode.db` first, then `String.prototype.localeCompare` on this
/// alphabet (primary weights ignore case; ties break lowercase before uppercase).
pub fn compare_opencode_database_names(a: &str, b: &str) -> Ordering {
    if a == "opencode.db" {
        return if b == "opencode.db" {
            Ordering::Equal
        } else {
            Ordering::Less
        };
    }
    if b == "opencode.db" {
        return Ordering::Greater;
    }
    let mut a_chars = a.chars();
    let mut b_chars = b.chars();
    loop {
        match (a_chars.next(), b_chars.next()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a_char), Some(b_char)) => {
                let a_weight = primary_weight(a_char);
                let b_weight = primary_weight(b_char);
                if a_weight != b_weight {
                    return a_weight.cmp(&b_weight);
                }
            }
        }
    }
    for (a_char, b_char) in a.chars().zip(b.chars()) {
        if a_char != b_char {
            let a_lower = a_char.is_ascii_lowercase();
            let b_lower = b_char.is_ascii_lowercase();
            if a_lower && !b_lower {
                return Ordering::Less;
            }
            if !a_lower && b_lower {
                return Ordering::Greater;
            }
            return a_char.cmp(&b_char);
        }
    }
    Ordering::Equal
}

fn is_symbolic_link(path: &Path) -> bool {
    std::fs::read_link(path).is_ok()
}

fn time_ms(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i64,
        Err(error) => -(error.duration().as_millis() as i64),
    }
}

fn modified_ms(metadata: &Metadata) -> Option<i64> {
    metadata.modified().ok().map(time_ms)
}

fn created_ms(metadata: &Metadata) -> Option<i64> {
    metadata.created().ok().map(time_ms)
}

fn stamp(metadata: Option<&Metadata>) -> String {
    let Some(metadata) = metadata else {
        return "none".to_string();
    };
    let Some(modified) = modified_ms(metadata) else {
        return "none".to_string();
    };
    format!("{}:{modified}", metadata.len())
}

fn file_identity(path: &Path, main: Option<&Metadata>, main_stamp: &str) -> String {
    let _ = path;
    let Some(metadata) = main else {
        return "none".to_string();
    };
    let created = created_ms(metadata)
        .map(|value| value.to_string())
        .unwrap_or_else(|| "none".to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}:{created}/{main_stamp}",
            metadata.dev(),
            metadata.ino()
        )
    }
    #[cfg(not(unix))]
    {
        format!("{created}/{main_stamp}")
    }
}

fn append_record(
    records: &mut Vec<UsageRecord>,
    record: Option<UsageRecord>,
    since_ms: f64,
    seen: &mut HashSet<String>,
) {
    let Some(record) = record else {
        return;
    };
    if record.timestamp_ms < since_ms {
        return;
    }
    if let Some(key) = &record.dedupe_key {
        if seen.contains(key) {
            return;
        }
        seen.insert(key.clone());
    }
    records.push(record);
}

fn collect_database_names(root: &Path) -> (Vec<String>, bool) {
    let read = match std::fs::read_dir(root) {
        Ok(read) => read,
        Err(error) => return (Vec::new(), error.kind() != ErrorKind::NotFound),
    };
    let mut candidates = Vec::new();
    for entry in read {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return (Vec::new(), error.kind() != ErrorKind::NotFound),
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if is_opencode_database_name(&name) {
            candidates.push(name);
        }
    }
    let mut databases = Vec::new();
    for name in candidates {
        let path = root.join(&name);
        if is_symbolic_link(&path) {
            continue;
        }
        match std::fs::metadata(&path) {
            Ok(metadata) => {
                if metadata.is_file() {
                    databases.push(name);
                }
            }
            Err(error) => {
                if error.kind() == ErrorKind::NotFound {
                    continue;
                }
                return (Vec::new(), true);
            }
        }
    }
    databases.sort_by(|a, b| compare_opencode_database_names(a, b));
    (databases, false)
}

fn wal_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push("-wal");
    PathBuf::from(name)
}

fn read_directory_names(directory: &Path) -> Result<Vec<OsString>, std::io::Error> {
    let read = std::fs::read_dir(directory)?;
    let mut names = Vec::new();
    for entry in read {
        names.push(entry?.file_name());
    }
    names.sort_by(|a, b| a.as_encoded_bytes().cmp(b.as_encoded_bytes()));
    Ok(names)
}

type EntryStat = Result<Option<Metadata>, ()>;

fn stat_legacy_entry(entry: &Path) -> EntryStat {
    match std::fs::metadata(entry) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) => {
            if error.kind() == ErrorKind::NotFound || is_symbolic_link(entry) {
                Ok(None)
            } else {
                Err(())
            }
        }
    }
}

/// `readOpenCodeUsage`.
pub fn read_opencode_usage(
    root: &Path,
    since_ms: f64,
    retention_cutoff_ms: f64,
    cache: &mut OpenCodeRowCache,
) -> OpenCodeUsageReadResult {
    let mut files: Vec<OpenCodeUsageFile> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut found = false;
    let mut error = false;

    let (databases, database_error) = collect_database_names(root);
    error |= database_error;
    for name in databases {
        found = true;
        let path = root.join(&name);
        files.push(OpenCodeUsageFile {
            path: path.clone(),
            records: Vec::new(),
        });
        let main = std::fs::metadata(&path).ok();
        let wal = std::fs::metadata(wal_path(&path)).ok();
        let main_stamp = stamp(main.as_ref());
        let wal_stamp = stamp(wal.as_ref());
        let identity = file_identity(&path, main.as_ref(), &main_stamp);
        let cache_key = path.to_string_lossy().into_owned();
        match open_opencode_database(&path) {
            Ok(connection) => {
                let input = OpenCodeScanInput {
                    cache_key: &cache_key,
                    identity: &identity,
                    wal_stamp: &wal_stamp,
                    since_ms,
                    retention_cutoff_ms,
                };
                let scan = scan_opencode_database(&connection, &input, &mut seen, cache);
                if let Some(file) = files.last_mut() {
                    file.records = scan.records;
                }
                error |= scan.error;
            }
            Err(_) => {
                error = true;
            }
        }
    }

    let mut directories = vec![root.join("storage").join("message")];
    while let Some(directory) = directories.pop() {
        let names = match read_directory_names(&directory) {
            Ok(names) => names,
            Err(read_error) => {
                if read_error.kind() != ErrorKind::NotFound {
                    error = true;
                }
                continue;
            }
        };
        // Collect subdirectories in the same pass order the batch loop uses, but only
        // after each batch's entries have been handled; the stack pops the last one first.
        let mut subdirectories: Vec<PathBuf> = Vec::new();
        'batches: for batch in names.chunks(LEGACY_STAT_BATCH) {
            let entries: Vec<PathBuf> = batch.iter().map(|name| directory.join(name)).collect();
            let stats: Vec<EntryStat> = entries
                .iter()
                .map(|entry| stat_legacy_entry(entry))
                .collect();
            for (index, name) in batch.iter().enumerate() {
                let Some(entry) = entries.get(index) else {
                    continue;
                };
                let Some(info) = stats.get(index) else {
                    continue;
                };
                let info = match info {
                    Err(()) => {
                        error = true;
                        break 'batches;
                    }
                    Ok(info) => info,
                };
                let Some(info) = info else {
                    continue;
                };
                if info.is_dir() {
                    if !is_symbolic_link(entry) {
                        subdirectories.push(entry.clone());
                    }
                    continue;
                }
                if !info.is_file() {
                    continue;
                }
                let name_text = name.to_string_lossy();
                let Some(id) = name_text.strip_suffix(".json") else {
                    continue;
                };
                let skip = seen.contains(&format!("opencode:{id}"))
                    || modified_ms(info).is_some_and(|mtime| (mtime as f64) < since_ms);
                if found && skip {
                    continue;
                }
                if is_symbolic_link(entry) {
                    continue;
                }
                found = true;
                if skip {
                    continue;
                }
                files.push(OpenCodeUsageFile {
                    path: entry.clone(),
                    records: Vec::new(),
                });
                match std::fs::read(entry) {
                    Ok(bytes) => {
                        let source = String::from_utf8_lossy(&bytes);
                        let fallback = OpenCodeMessageFallback {
                            id: Some(id.to_string()),
                            ..OpenCodeMessageFallback::default()
                        };
                        let record = parse_opencode_message(&source, &fallback);
                        if let Some(file) = files.last_mut() {
                            append_record(&mut file.records, record, since_ms, &mut seen);
                        }
                    }
                    Err(read_error) => {
                        if read_error.kind() != ErrorKind::NotFound {
                            error = true;
                        }
                    }
                }
            }
        }
        directories.extend(subdirectories);
    }

    OpenCodeUsageReadResult {
        files,
        missing: !found && !error,
        error,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use tempfile::tempdir;

    const S: f64 = 1_780_000_000_000.0;

    fn sort_names(names: &[&str]) -> Vec<String> {
        let mut values: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        values.sort_by(|a, b| compare_opencode_database_names(a, b));
        values
    }

    fn relative(root: &Path, path: &Path) -> String {
        let rel = path.strip_prefix(root).unwrap();
        rel.components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }

    #[allow(clippy::type_complexity)]
    fn summary(
        records: &[UsageRecord],
    ) -> Vec<(Option<String>, String, f64, String, u64, u64, Option<f64>)> {
        records
            .iter()
            .map(|record| {
                (
                    record.dedupe_key.clone(),
                    record.session_id.clone(),
                    record.timestamp_ms,
                    record.model.clone(),
                    record.totals.uncached_input_tokens,
                    record.totals.output_tokens,
                    record.reported_cost_usd,
                )
            })
            .collect()
    }

    fn record(
        dedupe: &str,
        session: &str,
        timestamp: f64,
        model: &str,
        input: u64,
        output: u64,
        cost: Option<f64>,
    ) -> (Option<String>, String, f64, String, u64, u64, Option<f64>) {
        (
            Some(dedupe.to_string()),
            session.to_string(),
            timestamp,
            model.to_string(),
            input,
            output,
            cost,
        )
    }

    fn set_mtime(path: &Path, ms: f64) {
        let time = UNIX_EPOCH + std::time::Duration::from_millis(ms as u64);
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    fn legacy_file(
        root: &Path,
        session: &str,
        id: &str,
        mtime_ms: f64,
        extra: Option<Value>,
    ) -> PathBuf {
        let directory = root.join("storage").join("message").join(session);
        std::fs::create_dir_all(&directory).unwrap();
        let mut value = json!({
            "id": id,
            "sessionID": "session-1",
            "role": "assistant",
            "modelID": "claude-sonnet-4-5",
            "providerID": "opencode-go",
            "time": {"created": 1_780_000_001_000_i64},
            "tokens": {"input": 100, "output": 20}
        });
        if let Some(Value::Object(extras)) = extra
            && let Some(map) = value.as_object_mut()
        {
            for (key, extra_value) in extras {
                map.insert(key, extra_value);
            }
        }
        let path = directory.join(format!("{id}.json"));
        std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();
        set_mtime(&path, mtime_ms);
        path
    }

    #[test]
    fn orders_database_names() {
        assert_eq!(
            sort_names(&[
                "opencode-aB.db",
                "opencode-Ab.db",
                "opencode-ab.db",
                "opencode-AB.db",
                "opencode-a.db",
                "opencode-a0.db",
                "opencode-_.db",
                "opencode--.db",
                "opencode-0.db",
                "opencode.db",
                "opencode-x_1.db",
                "opencode-x-1.db",
                "opencode-x1.db",
                "opencode-X1.db",
                "opencode-a_.db",
                "opencode-A_.db",
            ]),
            vec![
                "opencode.db",
                "opencode-_.db",
                "opencode--.db",
                "opencode-0.db",
                "opencode-a_.db",
                "opencode-A_.db",
                "opencode-a.db",
                "opencode-a0.db",
                "opencode-ab.db",
                "opencode-aB.db",
                "opencode-Ab.db",
                "opencode-AB.db",
                "opencode-x_1.db",
                "opencode-x-1.db",
                "opencode-x1.db",
                "opencode-X1.db",
            ]
        );
        assert_eq!(
            sort_names(&[
                "opencode-a.db",
                "opencode-B.db",
                "opencode-_x.db",
                "opencode--y.db",
                "opencode-1.db",
                "opencode-a_b.db",
                "opencode-ab.db",
                "opencode-A.db",
                "opencode-a-b.db",
                "opencode-Z9.db",
                "opencode-z.db",
                "opencode-10.db",
                "opencode-9.db",
                "opencode.db",
            ]),
            vec![
                "opencode.db",
                "opencode-_x.db",
                "opencode--y.db",
                "opencode-1.db",
                "opencode-10.db",
                "opencode-9.db",
                "opencode-a_b.db",
                "opencode-a-b.db",
                "opencode-a.db",
                "opencode-A.db",
                "opencode-ab.db",
                "opencode-B.db",
                "opencode-z.db",
                "opencode-Z9.db",
            ]
        );
    }

    #[test]
    fn reads_several_databases_in_order() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        {
            let connection = Connection::open(root.join("opencode.db")).unwrap();
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
                    params![
                        "dup",
                        "s1",
                        r#"{"modelID":"m1","providerID":"opencode-go","tokens":{"input":5,"output":1,"reasoning":2,"cache":{"read":3,"write":4}},"time":{"created":1780000000005},"cost":0}"#
                    ],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
                    params![
                        "old",
                        "s1",
                        r#"{"modelID":"m1","tokens":{"input":5},"time":{"created":1779999999995}}"#
                    ],
                )
                .unwrap();
        }
        {
            let connection = Connection::open(root.join("opencode-beta.db")).unwrap();
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params!["dup", "s2", S + 9.0, 1, r#"{"modelID":"m2","tokens":{"input":7}}"#],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        "b1",
                        "s2",
                        S + 10.0,
                        1,
                        r#"{"model":{"id":"free-free","providerID":"opencode"},"tokens":{"input":7},"cost":0}"#
                    ],
                )
                .unwrap();
        }
        {
            let connection = Connection::open(root.join("opencode-Alpha.db")).unwrap();
            connection.execute_batch("CREATE TABLE other (x)").unwrap();
        }
        std::fs::create_dir(root.join("opencode-dir.db")).unwrap();
        let result = read_opencode_usage(root, S, S, &mut OpenCodeRowCache::default());
        assert!(!result.missing);
        assert!(result.error);
        let files: Vec<(String, Vec<_>)> = result
            .files
            .iter()
            .map(|file| (relative(root, &file.path), summary(&file.records)))
            .collect();
        assert_eq!(files.len(), 3);
        assert_eq!(
            files[0],
            (
                "opencode.db".to_string(),
                vec![record(
                    "opencode:dup",
                    "s1",
                    1_780_000_000_005.0,
                    "m1",
                    5,
                    3,
                    None
                )]
            )
        );
        assert_eq!(files[1], ("opencode-Alpha.db".to_string(), Vec::new()));
        assert_eq!(
            files[2],
            (
                "opencode-beta.db".to_string(),
                vec![record(
                    "opencode:b1",
                    "s2",
                    1_780_000_000_010.0,
                    "free-free",
                    7,
                    0,
                    Some(0.0)
                )]
            )
        );
    }

    #[test]
    fn missing_root_and_empty_directory_are_missing() {
        let dir = tempdir().unwrap();
        let missing = read_opencode_usage(
            &dir.path().join("missing"),
            S,
            S,
            &mut OpenCodeRowCache::default(),
        );
        assert_eq!(
            (missing.files.len(), missing.missing, missing.error),
            (0, true, false)
        );
        let empty = read_opencode_usage(dir.path(), S, S, &mut OpenCodeRowCache::default());
        assert_eq!(
            (empty.files.len(), empty.missing, empty.error),
            (0, true, false)
        );
    }

    #[test]
    fn walks_legacy_message_files() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        legacy_file(root, "session-1", "msg-old", S - 60_000.0, None);
        legacy_file(root, "session-1", "msg-new", S + 60_000.0, None);
        legacy_file(
            root,
            "session-1",
            "msg-early",
            S + 60_000.0,
            Some(json!({"time": {"created": 1_779_999_999_999_i64}})),
        );
        std::fs::write(
            root.join("storage")
                .join("message")
                .join("session-1")
                .join("notes.txt"),
            "note",
        )
        .unwrap();
        let result = read_opencode_usage(root, S, S, &mut OpenCodeRowCache::default());
        assert!(!result.missing);
        assert!(!result.error);
        let files: Vec<(String, Vec<_>)> = result
            .files
            .iter()
            .map(|file| (relative(root, &file.path), summary(&file.records)))
            .collect();
        assert_eq!(files.len(), 2);
        assert_eq!(
            files[0],
            (
                "storage/message/session-1/msg-early.json".to_string(),
                Vec::new()
            )
        );
        assert_eq!(
            files[1],
            (
                "storage/message/session-1/msg-new.json".to_string(),
                vec![record(
                    "opencode:msg-new",
                    "session-1",
                    1_780_000_001_000.0,
                    "claude-sonnet-4-5",
                    100,
                    20,
                    None
                )]
            )
        );
        let new_record = result.files[1].records.first().unwrap();
        assert_eq!(
            new_record.rate_model.as_deref(),
            Some("opencode_go/claude-sonnet-4-5")
        );
    }

    #[test]
    fn only_old_legacy_files_still_exist_but_found() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        legacy_file(root, "s", "msg-old", S - 60_000.0, None);
        let result = read_opencode_usage(root, S, S, &mut OpenCodeRowCache::default());
        assert!(!result.missing);
        assert!(!result.error);
        assert!(result.files.is_empty());
    }

    #[test]
    fn database_and_legacy_files_share_seen() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        {
            let connection = Connection::open(root.join("opencode.db")).unwrap();
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        "msg-new",
                        "s",
                        S + 1000.0,
                        r#"{"modelID":"m","providerID":"opencode-go","tokens":{"input":1}}"#
                    ],
                )
                .unwrap();
        }
        legacy_file(root, "session-1", "msg-new", S + 60_000.0, None);
        legacy_file(
            root,
            "session-1",
            "msg-x",
            S + 60_000.0,
            Some(json!({"modelID": "openai/gpt", "tokens": {"input": 3}, "cost": 0.5})),
        );
        let result = read_opencode_usage(root, S, S, &mut OpenCodeRowCache::default());
        assert!(!result.missing);
        assert!(!result.error);
        let files: Vec<(String, Vec<_>)> = result
            .files
            .iter()
            .map(|file| (relative(root, &file.path), summary(&file.records)))
            .collect();
        assert_eq!(files.len(), 2);
        assert_eq!(
            files[0],
            (
                "opencode.db".to_string(),
                vec![record(
                    "opencode:msg-new",
                    "s",
                    1_780_000_001_000.0,
                    "m",
                    1,
                    0,
                    None
                )]
            )
        );
        assert_eq!(
            result.files[0]
                .records
                .first()
                .unwrap()
                .rate_model
                .as_deref(),
            Some("opencode_go/m")
        );
        assert_eq!(
            files[1],
            (
                "storage/message/session-1/msg-x.json".to_string(),
                vec![record(
                    "opencode:msg-x",
                    "session-1",
                    1_780_000_001_000.0,
                    "openai/gpt",
                    3,
                    0,
                    Some(0.5)
                )]
            )
        );
        assert_eq!(result.files[1].records.first().unwrap().rate_model, None);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinked_databases_and_legacy_directories() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let real = dir.path().join("target.db");
        {
            let connection = Connection::open(&real).unwrap();
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        "linked",
                        "s",
                        S + 5.0,
                        r#"{"modelID":"m","tokens":{"input":9}}"#
                    ],
                )
                .unwrap();
        }
        symlink(&real, root.join("opencode-link.db")).unwrap();
        let result = read_opencode_usage(&root, S, S, &mut OpenCodeRowCache::default());
        assert!(result.files.is_empty());
        assert!(result.missing);
        assert!(!result.error);

        let root2 = dir.path().join("root2");
        let message_dir = root2.join("storage").join("message");
        std::fs::create_dir_all(&message_dir).unwrap();
        let target = dir.path().join("legacy-target");
        std::fs::create_dir_all(&target).unwrap();
        let target_file = target.join("msg.json");
        std::fs::write(
            &target_file,
            r#"{"id":"msg","sessionID":"session-1","role":"assistant","modelID":"m","time":{"created":1780000001000},"tokens":{"input":3}}"#,
        )
        .unwrap();
        set_mtime(&target_file, S + 60_000.0);
        symlink(&target, message_dir.join("linked")).unwrap();
        let result = read_opencode_usage(&root2, S, S, &mut OpenCodeRowCache::default());
        assert!(result.files.is_empty());
        assert!(result.missing);
        assert!(!result.error);
    }
}
