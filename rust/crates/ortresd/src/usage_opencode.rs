//! The OpenCode and Kilo Code usage scan readers:
//! `packages/provider-opencode/src/server/usage.ts` (`parseOpenCodeMessage`, `readOpenCodeUsage`,
//! `openCodeUsageReader.scan`) and `packages/provider-acp-registry/src/server/kiloUsage.ts`
//! (`parseKiloMessage`, `readKiloUsage`, `kiloUsageReader.scan`).
//!
//! Both read assistant messages from their SQLite databases (`opencode*.db` / `kilo*.db`) with
//! Node's queries, run read-only in one transaction. OpenCode also walks its legacy
//! `storage/message/**/*.json` files. These are cold reads: Node's per-row cache only saves
//! work, so a cold read returns what a warm one does.
//!
//! `None` hands back to Node: JSON `serde_json` rejects but `JSON.parse` reads, numbers past
//! `Number.MAX_SAFE_INTEGER` (node:sqlite throws on such integers), fractional timestamps or
//! fork sequence numbers, SQLite text or file names that are not UTF-8, and data directories Rust
//! cannot resolve without the process cwd.
#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};

use crate::list_folders::is_js_space;
use crate::usage_claude::{parse_json_line, token_count};
use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Node's default collator (`en-US`), for `localeCompare`.
static COLLATOR: LazyLock<Option<icu_collator::CollatorBorrowed<'static>>> = LazyLock::new(|| {
    icu_collator::Collator::try_new(
        icu_locale_core::locale!("en-US").into(),
        icu_collator::options::CollatorOptions::default(),
    )
    .ok()
});

/// `left.localeCompare(right)`; `None` when the collator data failed to load.
pub(crate) fn locale_compare(left: &str, right: &str) -> Option<Ordering> {
    COLLATOR
        .as_ref()
        .map(|collator| collator.compare(left, right))
}

/// `path.join(dir, name)` for a directory Rust resolved and a readdir name.
pub(crate) fn node_join(dir: &str, name: &str) -> String {
    let separator = if cfg!(windows) { '\\' } else { '/' };
    if dir.ends_with(['/', '\\']) && (cfg!(windows) || dir.ends_with('/')) {
        format!("{dir}{name}")
    } else {
        format!("{dir}{separator}{name}")
    }
}

/// `Effect.isSuccess(fileSystem.readLink(path))`.
pub(crate) fn is_symbolic_link(path: &str) -> bool {
    std::fs::read_link(path).is_ok()
}

/// A directory's names as Node's `readdir` lists them: `Ok(None)` for a missing directory,
/// `Err(())` for another failure, and `None` (outer) for a name that is not UTF-8.
pub(crate) fn read_directory(dir: &str) -> Option<Result<Option<Vec<String>>, ()>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Ok(None)),
        Err(_) => return Some(Err(())),
    };
    let mut names = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return Some(Err(()));
        };
        names.push(entry.file_name().into_string().ok()?);
    }
    // libuv's scandir sorts by `strcmp` off Windows; Windows lists in the file system's order.
    if !cfg!(windows) {
        names.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
    }
    Some(Ok(Some(names)))
}

/// A column as node:sqlite reads it (without `readBigInts`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SqlCell {
    Null,
    Number(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlCell {
    /// `None` hands back: an integer node:sqlite refuses to read as a number, or text that is
    /// not UTF-8.
    pub(crate) fn read(value: ValueRef<'_>) -> Option<SqlCell> {
        Some(match value {
            ValueRef::Null => SqlCell::Null,
            ValueRef::Integer(integer) => {
                #[allow(clippy::cast_precision_loss)]
                let number = integer as f64;
                if number.abs() > MAX_SAFE_INTEGER {
                    return None;
                }
                SqlCell::Number(number)
            }
            ValueRef::Real(real) => SqlCell::Number(real),
            ValueRef::Text(bytes) => SqlCell::Text(String::from_utf8(bytes.to_vec()).ok()?),
            ValueRef::Blob(bytes) => SqlCell::Blob(bytes.to_vec()),
        })
    }

    /// `text(value)`.
    pub(crate) fn text(&self) -> &str {
        match self {
            SqlCell::Text(text) => text,
            _ => "",
        }
    }

    pub(crate) fn number(&self) -> Option<f64> {
        match self {
            SqlCell::Number(number) => Some(*number),
            _ => None,
        }
    }
}

/// What failed while reading a database: a query (Node's `SqlError`) or something Rust hands
/// back.
pub(crate) enum SqlFailure {
    Query,
    HandBack,
}

impl From<rusqlite::Error> for SqlFailure {
    fn from(_: rusqlite::Error) -> Self {
        SqlFailure::Query
    }
}

/// Runs `sql` with `params` and reads every row's cells.
pub(crate) fn query_rows(
    connection: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<Vec<SqlCell>>, SqlFailure> {
    let mut statement = connection.prepare(sql)?;
    let columns = statement.column_count();
    let mut rows = statement.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(columns);
        for index in 0..columns {
            cells.push(SqlCell::read(row.get_ref(index)?).ok_or(SqlFailure::HandBack)?);
        }
        out.push(cells);
    }
    Ok(out)
}

/// Opens `path` as `NodeSqliteClient.layer({ readonly: true })` does and sets the busy timeout.
pub(crate) fn open_read_only(path: &str) -> Result<Connection, SqlFailure> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // Fail promptly on live-writer locks instead of stalling the server.
    connection.execute_batch("PRAGMA busy_timeout = 100")?;
    Ok(connection)
}

/// `SELECT name FROM sqlite_master WHERE type = 'table'`.
pub(crate) fn table_names(connection: &Connection) -> Result<HashSet<String>, SqlFailure> {
    Ok(query_rows(
        connection,
        "SELECT name FROM sqlite_master WHERE type = 'table'",
        &[],
    )?
    .into_iter()
    .filter_map(|row| match row.into_iter().next() {
        Some(SqlCell::Text(name)) => Some(name),
        _ => None,
    })
    .collect())
}

/// An instance environment lookup (`environment[name]`).
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Which reader: OpenCode or its fork Kilo Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanDriver {
    OpenCode,
    Kilo,
}

impl ScanDriver {
    pub fn provider(self) -> &'static str {
        match self {
            ScanDriver::OpenCode => "opencode",
            ScanDriver::Kilo => "kilo",
        }
    }

    fn database_prefix(self) -> &'static str {
        match self {
            ScanDriver::OpenCode => "opencode",
            ScanDriver::Kilo => "kilo",
        }
    }

    /// The `message` of a partial source.
    pub fn partial_message(self) -> &'static str {
        match self {
            ScanDriver::OpenCode => "Some OpenCode history could not be read.",
            ScanDriver::Kilo => "Some Kilo Code history could not be read.",
        }
    }

    fn data_dir_variable(self) -> &'static str {
        match self {
            ScanDriver::OpenCode => "OPENCODE_DATA_DIR",
            ScanDriver::Kilo => "KILO_DATA_DIR",
        }
    }
}

/// The fallback fields a database row supplies.
#[derive(Debug, Clone, Default)]
pub struct MessageFallback<'a> {
    pub id: &'a str,
    pub session_id: &'a str,
    pub timestamp_ms: Option<f64>,
}

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn text<'a>(fields: Option<&'a Map<String, Value>>, key: &str) -> &'a str {
    fields
        .and_then(|fields| fields.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values
        .iter()
        .copied()
        .find(|value| !value.is_empty())
        .unwrap_or("")
}

/// A JS number that is a whole millisecond count a `UsageRecord` holds; `None` hands back.
fn whole_ms(value: f64) -> Option<i64> {
    #[allow(clippy::cast_possible_truncation)]
    (value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER).then_some(value as i64)
}

/// `/(?:[:/_-]free)$/i`.
fn kilo_free(model: &str) -> bool {
    let bytes = model.as_bytes();
    bytes.len() >= 5
        && matches!(bytes[bytes.len() - 5], b':' | b'/' | b'_' | b'-')
        && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b"free")
}

/// `parseOpenCodeMessage` / `parseKiloMessage`: `Some(None)` for Node's `null`, `None` hands back.
pub fn parse_message(
    driver: ScanDriver,
    source: &str,
    fallback: &MessageFallback<'_>,
) -> Option<Option<UsageRecord>> {
    let Some(parsed) = parse_json_line(source)? else {
        return Some(None);
    };
    let message = parsed.as_object();
    let field = |key: &str| message.and_then(|message| message.get(key));
    if let Some(role) = field("role")
        && role.as_str() != Some("assistant")
    {
        return Some(None);
    }
    let usage = object(field("tokens"));
    let cache = object(usage.and_then(|usage| usage.get("cache")));
    let reference = object(field("model"));
    let model = match driver {
        ScanDriver::OpenCode => first_non_empty(&[
            text(reference, "id"),
            text(reference, "modelID"),
            text(message, "modelID"),
        ]),
        ScanDriver::Kilo => first_non_empty(&[
            text(message, "modelID"),
            text(reference, "id"),
            text(reference, "modelID"),
        ]),
    };
    let provider_id =
        first_non_empty(&[text(reference, "providerID"), text(message, "providerID")]);
    // `object(message.time).created ?? fallback.timestampMs`
    let created = object(field("time"))
        .and_then(|time| time.get("created"))
        .filter(|created| !created.is_null());
    let timestamp = match created {
        Some(created) => created.as_f64(),
        None => fallback.timestamp_ms,
    };
    let Some(timestamp) = timestamp.filter(|timestamp| timestamp.is_finite()) else {
        return Some(None);
    };
    if model.is_empty() {
        return Some(None);
    }
    let tokens = |fields: Option<&Map<String, Value>>, key: &str| {
        token_count(fields.and_then(|fields| fields.get(key)))
    };
    let reasoning_tokens = tokens(usage, "reasoning")?;
    let output = tokens(usage, "output")?;
    let totals = UsageTokenTotals {
        uncached_input_tokens: tokens(usage, "input")?,
        cached_input_tokens: tokens(cache, "read")?,
        cache_creation_tokens: tokens(cache, "write")?,
        output_tokens: output + reasoning_tokens,
        reasoning_tokens,
    };
    let total = totals.uncached_input_tokens
        + totals.cached_input_tokens
        + totals.cache_creation_tokens
        + totals.output_tokens;
    #[allow(clippy::cast_precision_loss)]
    if total as f64 > MAX_SAFE_INTEGER || totals.output_tokens as f64 > MAX_SAFE_INTEGER {
        return None;
    }
    if total == 0 {
        return Some(None);
    }
    let timestamp_ms = whole_ms(timestamp)?;
    let id = first_non_empty(&[fallback.id, text(message, "id")]);
    let free = match driver {
        ScanDriver::OpenCode => {
            matches!(provider_id, "opencode" | "opencode-go") && model.ends_with("-free")
        }
        ScanDriver::Kilo => kilo_free(model),
    };
    let reported_cost_usd = field("cost")
        .and_then(Value::as_f64)
        .filter(|cost| cost.is_finite() && (*cost > 0.0 || (free && *cost == 0.0)));
    let rate_model =
        (driver == ScanDriver::OpenCode && provider_id == "opencode-go" && !model.contains('/'))
            .then(|| format!("opencode_go/{model}"));
    let provider = driver.provider();
    Some(Some(UsageRecord {
        provider: provider.to_string(),
        timestamp_ms,
        model: model.to_string(),
        rate_model,
        session_id: first_non_empty(&[fallback.session_id, text(message, "sessionID")]).to_string(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: (!id.is_empty()).then(|| format!("{provider}:{id}")),
    }))
}

/// One read file (a database or a legacy message file) and its records.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanFile {
    pub path: String,
    pub records: Vec<UsageRecord>,
}

/// `OpenCodeUsageReadResult` / `KiloUsageReadResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanRead {
    pub files: Vec<ScanFile>,
    pub missing: bool,
    pub error: bool,
}

struct Appender {
    since_ms: i64,
    seen: HashSet<String>,
}

impl Appender {
    fn append(&mut self, records: &mut Vec<UsageRecord>, record: Option<UsageRecord>) {
        let Some(record) = record else { return };
        if record.timestamp_ms < self.since_ms {
            return;
        }
        if let Some(key) = &record.dedupe_key
            && !self.seen.insert(key.clone())
        {
            return;
        }
        records.push(record);
    }
}

/// `/^<prefix>(?:-[a-zA-Z0-9_-]+)?\.db$/`.
fn is_database_name(prefix: &str, name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".db"))
    else {
        return false;
    };
    rest.is_empty()
        || rest.strip_prefix('-').is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })
}

/// The databases in `root`, as Node lists, filters and sorts them: `Ok(names)`, or `Err(())`
/// when the listing fails (Node then reads no database and marks the read failed).
fn list_databases(driver: ScanDriver, root: &str) -> Option<Result<Vec<String>, ()>> {
    let names = match read_directory(root)? {
        Ok(Some(names)) => names,
        Ok(None) => return Some(Ok(Vec::new())),
        Err(()) => return Some(Err(())),
    };
    let prefix = driver.database_prefix();
    let mut databases = Vec::new();
    for name in names
        .into_iter()
        .filter(|name| is_database_name(prefix, name))
    {
        let path = node_join(root, &name);
        if is_symbolic_link(&path) {
            continue;
        }
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => databases.push(name),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Some(Err(())),
        }
    }
    let default = format!("{prefix}.db");
    let mut failed = false;
    databases.sort_by(|left, right| {
        if *left == default {
            Ordering::Less
        } else if *right == default {
            Ordering::Greater
        } else {
            locale_compare(left, right).unwrap_or_else(|| {
                failed = true;
                Ordering::Equal
            })
        }
    });
    (!failed).then_some(Ok(databases))
}

#[derive(Debug, Clone)]
struct Fork {
    parent: String,
    last_copied_seq: f64,
    created: f64,
}

const FORKS_QUERY: &str =
    "SELECT fork.id, fork.fork_session_id AS parent, fork.time_created AS created,
             (SELECT MAX(copied.seq) FROM session_message AS copied
              WHERE copied.session_id = fork.fork_session_id
                AND CASE json_extract(fork.fork_boundary, '$.type')
                  WHEN 'through' THEN copied.seq <= boundary.seq
                  WHEN 'before' THEN copied.seq < boundary.seq
                END) AS last_copied_seq
           FROM session_v2 AS fork
           JOIN session_message AS boundary
             ON boundary.session_id = fork.fork_session_id
            AND boundary.id = json_extract(fork.fork_boundary, '$.messageID')
           WHERE fork.fork_session_id IS NOT NULL AND json_valid(fork.fork_boundary)";

fn columns_of(connection: &Connection, table: &str) -> Result<HashSet<String>, SqlFailure> {
    Ok(
        query_rows(connection, &format!("PRAGMA table_info({table})"), &[])?
            .into_iter()
            .filter_map(|row| match row.into_iter().nth(1) {
                Some(SqlCell::Text(name)) => Some(name),
                _ => None,
            })
            .collect(),
    )
}

/// `${session}:${seq}` with JS number formatting; `None` hands back a fractional `seq`.
fn seq_key(session: &str, seq: f64) -> Option<String> {
    let seq = whole_ms(seq)?;
    Some(format!("{session}:{seq}"))
}

/// The OpenCode database part of `readOpenCodeUsage` for one database.
fn read_opencode_database(
    connection: &Connection,
    since_ms: i64,
    appender: &mut Appender,
    records: &mut Vec<UsageRecord>,
    error: &mut bool,
) -> Result<(), SqlFailure> {
    let tables = table_names(connection)?;
    if !tables.contains("message") && !tables.contains("session_message") {
        *error = true;
    }
    let mut forks: HashMap<String, Fork> = HashMap::new();
    if tables.contains("session_v2")
        && tables.contains("session_message")
        && columns_of(connection, "session_message")?.contains("seq")
        && columns_of(connection, "session_v2")?.contains("fork_boundary")
    {
        for row in query_rows(connection, FORKS_QUERY, &[])? {
            let (Some(last_copied_seq), Some(created)) = (row[3].number(), row[2].number()) else {
                continue;
            };
            forks.insert(
                row[0].text().to_string(),
                Fork {
                    parent: row[1].text().to_string(),
                    last_copied_seq,
                    created,
                },
            );
        }
    }
    let original = |session_id: &str, seq: f64, created: f64| -> Option<String> {
        let mut visited: HashSet<String> = HashSet::new();
        let mut session = session_id.to_string();
        while let Some(fork) = forks.get(&session) {
            if !(seq <= fork.last_copied_seq && created < fork.created)
                || visited.contains(&session)
            {
                break;
            }
            visited.insert(session.clone());
            session = fork.parent.clone();
        }
        seq_key(&session, seq)
    };
    let mut originals: HashSet<String> = HashSet::new();
    for table in ["message", "session_message"] {
        if !tables.contains(table) {
            continue;
        }
        let columns = columns_of(connection, table)?;
        let timestamp = if columns.contains("time_created") {
            "time_created"
        } else {
            "NULL"
        };
        let lineage = if table == "session_message" && !forks.is_empty() && columns.contains("seq")
        {
            "seq"
        } else {
            "NULL"
        };
        let mut predicates: Vec<&str> = Vec::new();
        if table == "session_message" {
            predicates.push("type IN ('assistant', 'compaction')");
        }
        if timestamp != "NULL" {
            predicates.push("time_created >= ?");
        }
        // Node lists the matching rowids first and then reads them in pages filtered by
        // `validAssistant`; one snapshot gives the same rows in the same (rowid) order.
        let mut filters = predicates.clone();
        filters.push(
            "CASE WHEN typeof(data) = 'text' AND json_valid(data)
          THEN json_type(data, '$.role') IS NULL OR data ->> '$.role' = 'assistant' END",
        );
        let sql = format!(
            "SELECT rowid AS row_id, id, session_id, {timestamp} AS created, json_object(
                 'tokens', data -> '$.tokens', 'cost', data -> '$.cost',
                 'model', data -> '$.model', 'modelID', data -> '$.modelID',
                 'providerID', data -> '$.providerID',
                 'time', data -> '$.time', 'id', data -> '$.id', 'sessionID', data -> '$.sessionID'
               ) AS data, {lineage} AS seq
               FROM {table}
               WHERE {}
               ORDER BY rowid",
            filters.join(" AND ")
        );
        let rows = if timestamp == "NULL" {
            query_rows(connection, &sql, &[])?
        } else {
            query_rows(connection, &sql, &[&since_ms])?
        };
        for row in rows {
            let fallback = MessageFallback {
                id: row[1].text(),
                session_id: row[2].text(),
                timestamp_ms: row[3].number(),
            };
            let record = parse_message(ScanDriver::OpenCode, row[4].text(), &fallback)
                .ok_or(SqlFailure::HandBack)?;
            if let (Some(record), Some(seq)) = (&record, row[5].number()) {
                #[allow(clippy::cast_precision_loss)]
                let copy_of = original(&record.session_id, seq, record.timestamp_ms as f64)
                    .ok_or(SqlFailure::HandBack)?;
                if !originals.insert(copy_of) {
                    continue;
                }
            }
            appender.append(records, record);
        }
    }
    Ok(())
}

const KILO_QUERY: &str = "SELECT id, session_id, time_created AS created, json_object(
           'tokens', data -> '$.tokens', 'cost', data -> '$.cost',
           'modelID', data -> '$.modelID', 'providerID', data -> '$.providerID',
           'time', data -> '$.time'
         ) AS data
         FROM message
         WHERE time_created >= ? AND json_valid(data)
           AND json_extract(data, '$.role') = 'assistant'
         ORDER BY time_created";

fn read_kilo_database(
    connection: &Connection,
    since_ms: i64,
    appender: &mut Appender,
    records: &mut Vec<UsageRecord>,
    error: &mut bool,
) -> Result<(), SqlFailure> {
    if !table_names(connection)?.contains("message") {
        *error = true;
        return Ok(());
    }
    for row in query_rows(connection, KILO_QUERY, &[&since_ms])? {
        let fallback = MessageFallback {
            id: row[0].text(),
            session_id: row[1].text(),
            timestamp_ms: row[2].number(),
        };
        let record = parse_message(ScanDriver::Kilo, row[3].text(), &fallback)
            .ok_or(SqlFailure::HandBack)?;
        appender.append(records, record);
    }
    Ok(())
}

/// `stats.mtime.getTime()`: whole milliseconds.
fn mtime_whole_ms(metadata: &std::fs::Metadata) -> Option<f64> {
    let modified = metadata.modified().ok()?;
    #[allow(clippy::cast_precision_loss)]
    Some(match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_millis() as f64,
        Err(before) => -(before.duration().as_millis() as f64),
    })
}

/// `fileSystem.readFileString`: UTF-8 with replacement, a leading BOM dropped.
fn read_file_string(path: &str) -> Result<String, std::io::Error> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// The legacy `storage/message` walk of `readOpenCodeUsage`. `None` hands back.
fn read_legacy_messages(
    root: &str,
    since_ms: i64,
    appender: &mut Appender,
    files: &mut Vec<ScanFile>,
    found: &mut bool,
    error: &mut bool,
) -> Option<()> {
    let mut directories = vec![crate::usage_transcript::resolve_under(
        &crate::usage_transcript::resolve_under(root, "storage")?,
        "message",
    )?];
    while let Some(directory) = directories.pop() {
        let names = match read_directory(&directory)? {
            Ok(Some(names)) => names,
            Ok(None) => continue,
            Err(()) => {
                *error = true;
                continue;
            }
        };
        for name in names {
            let entry = node_join(&directory, &name);
            let metadata = match std::fs::metadata(&entry) {
                Ok(metadata) => metadata,
                Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) if is_symbolic_link(&entry) => continue,
                // The failed stat ends this directory's walk.
                Err(_) => {
                    *error = true;
                    break;
                }
            };
            if metadata.is_dir() {
                if !is_symbolic_link(&entry) {
                    directories.push(entry);
                }
            } else if metadata.is_file()
                && let Some(id) = name.strip_suffix(".json")
            {
                // Messages cannot postdate file mtime; older files hold no in-window usage.
                #[allow(clippy::cast_precision_loss)]
                let skip = appender.seen.contains(&format!("opencode:{id}"))
                    || mtime_whole_ms(&metadata).is_some_and(|mtime| mtime < since_ms as f64);
                if *found && skip {
                    continue;
                }
                if is_symbolic_link(&entry) {
                    continue;
                }
                *found = true;
                if skip {
                    continue;
                }
                let mut file = ScanFile {
                    path: entry.clone(),
                    records: Vec::new(),
                };
                match read_file_string(&entry) {
                    Ok(source) => {
                        let fallback = MessageFallback {
                            id,
                            ..MessageFallback::default()
                        };
                        let record = parse_message(ScanDriver::OpenCode, &source, &fallback)?;
                        appender.append(&mut file.records, record);
                    }
                    Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => *error = true,
                }
                files.push(file);
            }
        }
    }
    Some(())
}

/// `readOpenCodeUsage(root, sinceMs)` / `readKiloUsage(root, sinceMs)` on a cold cache. `None`
/// hands back.
pub fn read_scan_usage(driver: ScanDriver, root: &str, since_ms: i64) -> Option<ScanRead> {
    let mut files: Vec<ScanFile> = Vec::new();
    let mut appender = Appender {
        since_ms,
        seen: HashSet::new(),
    };
    let mut found = false;
    let mut error = false;
    let databases = match list_databases(driver, root)? {
        Ok(databases) => databases,
        Err(()) => {
            error = true;
            Vec::new()
        }
    };
    for name in databases {
        found = true;
        let path = node_join(root, &name);
        let mut records = Vec::new();
        let read = open_read_only(&path).and_then(|connection| {
            connection.execute_batch("BEGIN")?;
            let read = match driver {
                ScanDriver::OpenCode => read_opencode_database(
                    &connection,
                    since_ms,
                    &mut appender,
                    &mut records,
                    &mut error,
                ),
                ScanDriver::Kilo => read_kilo_database(
                    &connection,
                    since_ms,
                    &mut appender,
                    &mut records,
                    &mut error,
                ),
            };
            let _ = connection.execute_batch("ROLLBACK");
            read
        });
        match read {
            Ok(()) => {}
            Err(SqlFailure::Query) => error = true,
            Err(SqlFailure::HandBack) => return None,
        }
        files.push(ScanFile { path, records });
    }
    if driver == ScanDriver::OpenCode {
        read_legacy_messages(
            root,
            since_ms,
            &mut appender,
            &mut files,
            &mut found,
            &mut error,
        )?;
    }
    Some(ScanRead {
        files,
        missing: !found && !error,
        error,
    })
}

/// `path.isAbsolute`.
fn is_absolute(path: &str) -> bool {
    if cfg!(windows) {
        let bytes = path.as_bytes();
        path.starts_with(['/', '\\'])
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\'))
    } else {
        path.starts_with('/')
    }
}

/// `resolveOpenCodeDataDirs` / `resolveKiloDataDirs` for one instance environment: the data
/// roots, each through `real_path`. `None` hands back.
pub fn scan_data_dirs(
    driver: ScanDriver,
    environment: &dyn Fn(&str) -> Option<String>,
    home_directory: &str,
    real_path: &dyn Fn(&str) -> Option<String>,
) -> Option<Vec<String>> {
    let roots: Vec<String> = environment(driver.data_dir_variable())
        .map(|value| {
            value
                .split(',')
                .map(|root| root.trim_matches(is_js_space).to_string())
                .filter(|root| !root.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let roots = if roots.is_empty() {
        let data_home = environment("XDG_DATA_HOME")
            .map(|value| value.trim_matches(is_js_space).to_string())
            .filter(|value| !value.is_empty() && is_absolute(value));
        let base = match data_home {
            Some(data_home) => data_home,
            None => crate::usage_transcript::resolve_under(
                &crate::usage_transcript::resolve_under(home_directory, ".local")?,
                "share",
            )?,
        };
        vec![crate::usage_transcript::resolve_under(
            &crate::usage_transcript::resolve_plain(&base)?,
            driver.provider(),
        )?]
    } else {
        roots
    };
    let mut canonical: Vec<String> = Vec::new();
    for root in roots {
        let resolved = crate::usage_transcript::resolve_plain(&ortres_paths::expand_home_path(
            &root,
            home_directory,
        ))?;
        let real = real_path(&resolved)?;
        if !canonical.contains(&real) {
            canonical.push(real);
        }
    }
    Some(canonical)
}

/// One `ProviderUsageScan` a scan reader returns, before `collectDirs` adds its volume id.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanSource {
    pub dir: String,
    /// `None` is `files: null` (nothing there).
    pub files: Option<Vec<ScanFile>>,
    pub status: &'static str,
    pub message: Option<String>,
}

/// `openCodeUsageReader.scan` / `kiloUsageReader.scan` (cold) over every instance environment.
/// `None` hands back.
pub fn scan_reader_sources(
    driver: ScanDriver,
    environments: &[EnvLookup<'_>],
    home_directory: &str,
    window_start_ms: i64,
    real_path: &dyn Fn(&str) -> Option<String>,
) -> Option<Vec<ScanSource>> {
    let mut roots: Vec<String> = Vec::new();
    for environment in environments {
        for root in scan_data_dirs(driver, *environment, home_directory, real_path)? {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
        .into_iter()
        .map(|dir| {
            let read = read_scan_usage(driver, &dir, window_start_ms)?;
            Some(ScanSource {
                files: (!(read.missing && !read.error)).then_some(read.files),
                status: if read.error { "partial" } else { "ok" },
                message: read.error.then(|| driver.partial_message().to_string()),
                dir,
            })
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "usage_scan_drivers_tests.rs"]
pub(crate) mod tests;
