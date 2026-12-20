#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/kiloUsage.ts`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ortres_paths::expand_home_path;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value};

use crate::usage_record::{
    UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals, total_tokens,
};

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn tokens(value: Option<&Value>) -> u64 {
    match value.and_then(Value::as_f64) {
        Some(value) if value.is_finite() && value > 0.0 => value.trunc() as u64,
        _ => 0,
    }
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

const FREE_MODEL_PATTERN: &str = r"(?:[:/_-]free)$";

fn is_free_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    bytes.len() >= 5
        && lower.ends_with("free")
        && matches!(bytes[bytes.len() - 5], b':' | b'/' | b'_' | b'-')
}

/// Fallback for `parseKiloMessage(source, fallback)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KiloMessageFallback {
    pub id: Option<String>,
    pub session_id: Option<String>,
    pub timestamp_ms: Option<f64>,
}

/// `parseKiloMessage`.
pub fn parse_kilo_message(source: &str, fallback: &KiloMessageFallback) -> Option<UsageRecord> {
    let parsed: Value = serde_json::from_str(source).ok()?;
    let empty = Map::new();
    let message = object(Some(&parsed)).unwrap_or(&empty);
    if let Some(role) = message.get("role")
        && role.as_str() != Some("assistant")
    {
        return None;
    }
    let usage = object(message.get("tokens"));
    let cache = object(usage.and_then(|usage| usage.get("cache")));
    let model_reference = object(message.get("model"));
    let model = [
        text(message.get("modelID")),
        text(model_reference.and_then(|model| model.get("id"))),
        text(model_reference.and_then(|model| model.get("modelID"))),
    ]
    .into_iter()
    .find(|value| !value.is_empty())?;
    let time = object(message.get("time"));
    let timestamp_ms = match time.and_then(|time| time.get("created")) {
        Some(created) if !created.is_null() => created.as_f64().filter(|value| value.is_finite()),
        _ => fallback.timestamp_ms.filter(|value| value.is_finite()),
    }?;
    let reasoning_tokens = tokens(usage.and_then(|usage| usage.get("reasoning")));
    let totals = UsageTokenTotals {
        uncached_input_tokens: tokens(usage.and_then(|usage| usage.get("input"))),
        cached_input_tokens: tokens(cache.and_then(|cache| cache.get("read"))),
        cache_creation_tokens: tokens(cache.and_then(|cache| cache.get("write"))),
        output_tokens: tokens(usage.and_then(|usage| usage.get("output")))
            .saturating_add(reasoning_tokens),
        reasoning_tokens,
    };
    if total_tokens(&totals) == 0 {
        return None;
    }
    let cost = message.get("cost").and_then(Value::as_f64);
    let free = is_free_model(model);
    let id = fallback
        .id
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| text(message.get("id")));
    let session_id = fallback
        .session_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| text(message.get("sessionID")));
    let reported_cost_usd = match cost {
        Some(cost) if cost.is_finite() && (cost > 0.0 || (free && cost == 0.0)) => Some(cost),
        _ => None,
    };
    Some(UsageRecord {
        provider: UsageProviderKind::Kilo,
        timestamp_ms,
        model: model.to_string(),
        rate_model: None,
        session_id: session_id.to_string(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: (!id.is_empty()).then(|| format!("kilo:{id}")),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct KiloUsageFile {
    pub path: String,
    pub records: Vec<UsageRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KiloUsageReadResult {
    pub files: Vec<KiloUsageFile>,
    pub missing: bool,
    pub error: bool,
}

fn is_not_found(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::NotFound
}

const MESSAGE_BATCH_SIZE: usize = 512;

fn is_symbolic_link(path: &Path) -> bool {
    fs::read_link(path).is_ok()
}

struct EntryInfo {
    kind: &'static str,
    mtime: Option<std::time::SystemTime>,
}

fn entry_info(path: &Path) -> Result<EntryInfo, std::io::Error> {
    if is_symbolic_link(path) {
        return Ok(EntryInfo {
            kind: "SymbolicLink",
            mtime: None,
        });
    }
    let metadata = fs::metadata(path)?;
    Ok(EntryInfo {
        kind: if metadata.is_file() {
            "File"
        } else {
            "Directory"
        },
        mtime: metadata.modified().ok(),
    })
}

fn scan_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn is_kilo_database_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("kilo") else {
        return false;
    };
    let Some(middle) = rest.strip_suffix(".db") else {
        return false;
    };
    if middle.is_empty() {
        return true;
    }
    let Some(suffix) = middle.strip_prefix('-') else {
        return false;
    };
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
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

fn compare_kilo_database_names(left: &str, right: &str) -> Ordering {
    if left == "kilo.db" {
        return if right == "kilo.db" {
            Ordering::Equal
        } else {
            Ordering::Less
        };
    }
    if right == "kilo.db" {
        return Ordering::Greater;
    }
    let mut left_chars = left.chars();
    let mut right_chars = right.chars();
    loop {
        match (left_chars.next(), right_chars.next()) {
            (None, None) => break,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(left_char), Some(right_char)) => {
                let left_weight = primary_weight(left_char);
                let right_weight = primary_weight(right_char);
                if left_weight != right_weight {
                    return left_weight.cmp(&right_weight);
                }
            }
        }
    }
    for (left_char, right_char) in left.chars().zip(right.chars()) {
        if left_char != right_char {
            let left_lower = left_char.is_ascii_lowercase();
            let right_lower = right_char.is_ascii_lowercase();
            if left_lower && !right_lower {
                return Ordering::Less;
            }
            if !left_lower && right_lower {
                return Ordering::Greater;
            }
            return left_char.cmp(&right_char);
        }
    }
    Ordering::Equal
}

fn value_text(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        _ => String::new(),
    }
}

fn value_number(value: ValueRef<'_>) -> Option<f64> {
    match value {
        ValueRef::Integer(number) => Some(number as f64),
        ValueRef::Real(number) => Some(number),
        _ => None,
    }
}

fn read_kilo_database(
    connection: &Connection,
    since_ms: f64,
    records: &mut Vec<UsageRecord>,
    seen: &mut HashSet<String>,
) -> bool {
    if connection
        .execute_batch("PRAGMA busy_timeout = 100")
        .is_err()
    {
        return true;
    }
    let tables = match connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut statement| {
            let mut rows = statement.query([])?;
            let mut names = HashSet::new();
            while let Some(row) = rows.next()? {
                if let ValueRef::Text(bytes) = row.get_ref(0)? {
                    names.insert(String::from_utf8_lossy(bytes).into_owned());
                }
            }
            Ok(names)
        }) {
        Ok(names) => names,
        Err(_) => return true,
    };
    if !tables.contains("message") {
        return true;
    }
    let sql = "SELECT id, session_id, time_created AS created, json_object(
           'tokens', data -> '$.tokens', 'cost', data -> '$.cost',
           'modelID', data -> '$.modelID', 'providerID', data -> '$.providerID',
           'time', data -> '$.time'
         ) AS data
         FROM message
         WHERE time_created >= ? AND json_valid(data)
           AND json_extract(data, '$.role') = 'assistant'
         ORDER BY time_created";
    let mut statement = match connection.prepare(sql) {
        Ok(statement) => statement,
        Err(_) => return true,
    };
    let rows = match statement.query_map(params![since_ms], |row| {
        Ok((
            value_text(row.get_ref(0)?),
            value_text(row.get_ref(1)?),
            value_number(row.get_ref(2)?),
            value_text(row.get_ref(3)?),
        ))
    }) {
        Ok(rows) => rows,
        Err(_) => return true,
    };
    let mut collected = Vec::new();
    for row in rows {
        match row {
            Ok(row) => collected.push(row),
            Err(_) => return true,
        }
    }
    for batch in collected.chunks(MESSAGE_BATCH_SIZE) {
        for (id, session_id, created, data) in batch {
            let fallback = KiloMessageFallback {
                id: Some(id.clone()),
                session_id: Some(session_id.clone()),
                timestamp_ms: *created,
            };
            if let Some(record) = parse_kilo_message(data, &fallback) {
                if record.timestamp_ms < since_ms {
                    continue;
                }
                if let Some(key) = &record.dedupe_key {
                    if seen.contains(key) {
                        continue;
                    }
                    seen.insert(key.clone());
                }
                records.push(record);
            }
        }
    }
    false
}

/// `readKiloUsage`.
pub fn read_kilo_usage(root: &str, since_ms: f64) -> KiloUsageReadResult {
    let _guard = scan_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root_path = Path::new(root);
    let mut files: Vec<KiloUsageFile> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut found = false;
    let mut error = false;

    let mut names: Vec<String> = Vec::new();
    match fs::read_dir(root_path) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(read_error) => {
                        if !is_not_found(&read_error) {
                            error = true;
                        }
                        break;
                    }
                };
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !is_kilo_database_name(&name) {
                    continue;
                }
                let path = root_path.join(&name);
                match entry_info(&path) {
                    Ok(info) => {
                        if info.kind == "File" {
                            names.push(name);
                        }
                    }
                    Err(stat_error) => {
                        if is_not_found(&stat_error) {
                            continue;
                        }
                        error = true;
                        names.clear();
                        break;
                    }
                }
            }
        }
        Err(read_error) => {
            if !is_not_found(&read_error) {
                error = true;
            }
        }
    }
    names.sort_by(|left, right| compare_kilo_database_names(left, right));

    for name in names {
        found = true;
        let path = root_path.join(&name);
        let mut records = Vec::new();
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI;
        let failed = match Connection::open_with_flags(&path, flags) {
            Ok(connection) => read_kilo_database(&connection, since_ms, &mut records, &mut seen),
            Err(_) => true,
        };
        error |= failed;
        files.push(KiloUsageFile {
            path: path.to_string_lossy().into_owned(),
            records,
        });
    }

    KiloUsageReadResult {
        files,
        missing: !found && !error,
        error,
    }
}

/// `resolveKiloDataDirs`.
pub fn resolve_kilo_data_dirs(environment: &HashMap<String, String>) -> Vec<String> {
    let home_directory = ortres_shared::host_process::home_directory();
    let roots: Vec<String> = environment
        .get("KILO_DATA_DIR")
        .map(|value| {
            value
                .split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let data_home = environment
        .get("XDG_DATA_HOME")
        .map(|value| value.trim().to_owned())
        .unwrap_or_default();
    let base = if !data_home.is_empty() && Path::new(&data_home).is_absolute() {
        PathBuf::from(&data_home)
    } else {
        Path::new(&home_directory).join(".local").join("share")
    };
    let defaults = vec![base.join("kilo").to_string_lossy().into_owned()];
    let selected = if roots.is_empty() { defaults } else { roots };
    let mut canonical = HashSet::new();
    let mut result = Vec::new();
    for root in selected {
        let expanded = expand_home_path(&root, &home_directory);
        let resolved = std::path::absolute(Path::new(&expanded))
            .unwrap_or_else(|_| PathBuf::from(&expanded))
            .to_string_lossy()
            .into_owned();
        let value = fs::canonicalize(&resolved)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or(resolved);
        if canonical.insert(value.clone()) {
            result.push(value);
        }
    }
    result
}

/// `KiloUsageReaderEnv` (services are passed in via explicit arguments in Rust).
pub type KiloUsageReaderEnv = ();

/// Inline instance shape accepted by `kiloUsageReader.scan`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KiloUsageInstance {
    pub environment: HashMap<String, String>,
}

/// Inline `kiloUsageReader.scan` input shape.
#[derive(Debug, Clone, PartialEq)]
pub struct KiloUsageScanInput {
    pub instances: Vec<KiloUsageInstance>,
    pub window_start_ms: f64,
}

/// Inline `kiloUsageReader.scan` source result shape.
#[derive(Debug, Clone, PartialEq)]
pub struct KiloUsageSource {
    pub dir: String,
    pub files: Option<Vec<KiloUsageFile>>,
    pub status: &'static str,
    pub message: Option<&'static str>,
}

/// `kiloUsageReader`.
pub struct KiloUsageReader;

impl KiloUsageReader {
    pub fn kind(&self) -> &'static str {
        "scan"
    }

    pub fn provider(&self) -> &'static str {
        "kilo"
    }

    pub fn scan(&self, input: &KiloUsageScanInput) -> Vec<KiloUsageSource> {
        let mut roots = HashSet::new();
        let mut ordered_roots = Vec::new();
        for instance in &input.instances {
            for root in resolve_kilo_data_dirs(&instance.environment) {
                if roots.insert(root.clone()) {
                    ordered_roots.push(root);
                }
            }
        }
        ordered_roots
            .into_iter()
            .map(|dir| {
                let result = read_kilo_usage(&dir, input.window_start_ms);
                let error = result.error;
                KiloUsageSource {
                    dir,
                    files: if result.missing && !result.error {
                        None
                    } else {
                        Some(result.files)
                    },
                    status: if error { "partial" } else { "ok" },
                    message: error.then_some("Some Kilo Code history could not be read."),
                }
            })
            .collect()
    }
}

#[allow(non_upper_case_globals)]
pub static kilo_usage_reader: KiloUsageReader = KiloUsageReader;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn assistant_message(overrides: Value) -> String {
        let mut base = serde_json::json!({
            "id": "message-1",
            "role": "assistant",
            "modelID": "deepseek/deepseek-v4.1-flash-1017-free",
            "providerID": "9",
            "tokens": {
                "input": 100,
                "output": 20,
                "reasoning": 5,
                "cache": { "read": 30, "write": 10 },
                "total": 165
            },
            "time": { "created": 1_700_000_000_000_i64, "completed": 1_700_000_001_000_i64 },
            "cost": 0
        });
        if let (Some(base), Some(overrides)) = (base.as_object_mut(), overrides.as_object()) {
            for (key, value) in overrides {
                base.insert(key.clone(), value.clone());
            }
        }
        base.to_string()
    }

    #[test]
    fn counts_reasoning_inside_output_and_reports_zero_only_for_free_models() {
        let record = parse_kilo_message(
            &assistant_message(serde_json::json!({})),
            &KiloMessageFallback {
                id: Some("message-1".to_owned()),
                session_id: Some("session-1".to_owned()),
                timestamp_ms: None,
            },
        )
        .expect("record");
        assert_eq!(record.provider, UsageProviderKind::Kilo);
        assert_eq!(record.timestamp_ms, 1_700_000_000_000.0);
        assert_eq!(record.session_id, "session-1");
        assert_eq!(record.model, "deepseek/deepseek-v4.1-flash-1017-free");
        assert_eq!(record.reported_cost_usd, Some(0.0));
        assert_eq!(
            record.totals,
            UsageTokenTotals {
                uncached_input_tokens: 100,
                cached_input_tokens: 30,
                cache_creation_tokens: 10,
                output_tokens: 25,
                reasoning_tokens: 5,
            }
        );
        assert_eq!(record.dedupe_key.as_deref(), Some("kilo:message-1"));

        let paid = parse_kilo_message(
            &assistant_message(serde_json::json!({"modelID": "deepseek/deepseek-v4.1-flash"})),
            &KiloMessageFallback::default(),
        )
        .expect("paid");
        assert_eq!(paid.reported_cost_usd, None);

        assert!(
            parse_kilo_message(
                &assistant_message(serde_json::json!({"role": "user"})),
                &KiloMessageFallback::default(),
            )
            .is_none()
        );
    }

    #[test]
    fn reads_assistant_messages_from_kilo_db() {
        let temp = tempfile::tempdir().expect("tempdir");
        let canonical_temp = fs::canonicalize(temp.path()).expect("canonical temp");
        let root = canonical_temp.join("kilo");
        fs::create_dir_all(&root).expect("mkdir");
        let database_path = root.join("kilo.db");
        let connection = Connection::open(&database_path).expect("open");
        connection
            .execute_batch(
                "CREATE TABLE message (id text primary key, session_id text, time_created integer, time_updated integer, data text)",
            )
            .expect("schema");
        let insert = "INSERT INTO message VALUES (?1, ?2, ?3, ?4, ?5)";
        connection
            .execute(
                insert,
                params![
                    "message-1",
                    "session-1",
                    1_700_000_000_000_i64,
                    1_700_000_000_000_i64,
                    assistant_message(serde_json::json!({}))
                ],
            )
            .expect("insert 1");
        connection
            .execute(
                insert,
                params![
                    "message-2",
                    "session-1",
                    1_700_000_100_000_i64,
                    1_700_000_100_000_i64,
                    assistant_message(serde_json::json!({
                        "id": "message-2",
                        "modelID": "claude-opus-5.5",
                        "time": { "created": 1_700_000_100_000_i64 }
                    }))
                ],
            )
            .expect("insert 2");
        connection
            .execute(
                insert,
                params![
                    "message-3",
                    "session-1",
                    1_700_000_200_000_i64,
                    1_700_000_200_000_i64,
                    serde_json::json!({"role": "user", "text": "hello"}).to_string()
                ],
            )
            .expect("insert 3");
        drop(connection);

        let sources = kilo_usage_reader.scan(&KiloUsageScanInput {
            instances: vec![KiloUsageInstance {
                environment: HashMap::from([(
                    "KILO_DATA_DIR".to_owned(),
                    root.to_string_lossy().into_owned(),
                )]),
            }],
            window_start_ms: 0.0,
        });
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].dir, root.to_string_lossy());
        assert_eq!(sources[0].status, "ok");
        let files = sources[0].files.as_ref().expect("files");
        assert_eq!(files.len(), 1);
        let records = &files[0].records;
        assert_eq!(
            records
                .iter()
                .map(|record| record.dedupe_key.clone().unwrap_or_default())
                .collect::<Vec<_>>(),
            vec!["kilo:message-1", "kilo:message-2"]
        );
        assert_eq!(records[1].model, "claude-opus-5.5");
        assert_eq!(records[1].reported_cost_usd, None);
    }
}
