//! Reads OpenCode usage from one SQLite database, ported from the per-database part of
//! `readOpenCodeUsage` in `packages/provider-opencode/src/server/usage.ts`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags, params_from_iter};

use crate::opencode_usage::{OpenCodeMessageFallback, parse_opencode_message};
use crate::usage_record::UsageRecord;

pub const MESSAGE_PAGE_SIZE: usize = 64;

const TABLES: [&str; 2] = ["message", "session_message"];

const VALID_ASSISTANT: &str = "CASE WHEN typeof(data) = 'text' AND json_valid(data)
          THEN json_type(data, '$.role') IS NULL OR data ->> '$.role' = 'assistant' END";

/// `rowCache`. The caller owns it (one per server) instead of a global.
#[derive(Debug, Default)]
pub struct OpenCodeRowCache {
    // key: format!("{cache_key}\0{table}")
    tables: HashMap<String, CachedTable>,
}

#[derive(Debug)]
struct CachedTable {
    version: String,
    rows: HashMap<i64, CachedRow>,
}

#[derive(Debug, Clone)]
struct CachedRow {
    updated: SqlMarker,
    size: SqlMarker,
    created: SqlMarker,
    record: Option<UsageRecord>,
}

/// How Node compares the `unknown` columns with `===`.
#[derive(Debug, Clone)]
enum SqlMarker {
    Null,
    Number(f64),
    Text(String),
    Blob,
}

impl PartialEq for SqlMarker {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (SqlMarker::Null, SqlMarker::Null) => true,
            (SqlMarker::Number(left), SqlMarker::Number(right)) => left == right,
            (SqlMarker::Text(left), SqlMarker::Text(right)) => left == right,
            _ => false,
        }
    }
}

/// What the caller knows about the database file before opening it (P76 (#1245) computes these).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeScanInput<'a> {
    /// The database path as a string; part of the cache key.
    pub cache_key: &'a str,
    /// Changes when the main file is replaced or written (`identity` in the source).
    pub identity: &'a str,
    /// Changes when the `-wal` file is written (`stamp(wal)` in the source).
    pub wal_stamp: &'a str,
    pub since_ms: f64,
    pub retention_cutoff_ms: f64,
}

#[derive(Debug, Default, PartialEq)]
pub struct OpenCodeDatabaseScan {
    pub records: Vec<UsageRecord>,
    /// `error = true` in the source: a SQL error, or a database with neither message table.
    pub error: bool,
}

/// Opens `path` read-only (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX | SQLITE_OPEN_URI`)
/// and runs `PRAGMA busy_timeout = 100`.
pub fn open_opencode_database(path: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    let connection = Connection::open_with_flags(path, flags)?;
    connection.execute_batch("PRAGMA busy_timeout = 100")?;
    Ok(connection)
}

fn marker_of(value: &Value) -> SqlMarker {
    match value {
        Value::Null => SqlMarker::Null,
        Value::Integer(number) => SqlMarker::Number(*number as f64),
        Value::Real(number) => SqlMarker::Number(*number),
        Value::Text(text) => SqlMarker::Text(text.clone()),
        Value::Blob(_) => SqlMarker::Blob,
    }
}

fn number_of(value: &Value) -> Option<f64> {
    match value {
        Value::Integer(number) => Some(*number as f64),
        Value::Real(number) => Some(*number),
        _ => None,
    }
}

/// `text(value)`: only strings survive, everything else is empty.
fn text_of(value: &Value) -> String {
    match value {
        Value::Text(text) => text.clone(),
        _ => String::new(),
    }
}

fn read_table_names(connection: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut statement =
        connection.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let mut rows = statement.query([])?;
    let mut tables = HashSet::new();
    while let Some(row) = rows.next()? {
        let value: Value = row.get(0)?;
        if let Value::Text(name) = value {
            tables.insert(name);
        }
    }
    Ok(tables)
}

fn read_columns(connection: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    let mut columns = HashSet::new();
    while let Some(row) = rows.next()? {
        let value: Value = row.get(1)?;
        if let Value::Text(name) = value {
            columns.insert(name);
        }
    }
    Ok(columns)
}

struct Fork {
    parent: String,
    last_copied_seq: f64,
    created: f64,
}

fn read_forks(connection: &Connection) -> rusqlite::Result<HashMap<String, Fork>> {
    // A fork copies its parent's messages through the boundary under new ids, keeping
    // seq, creation time and data. Resolve each fork to its last copied seq so a copy
    // names its original as (session, seq). A fork whose boundary is gone keeps its usage.
    const SQL: &str =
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
    let mut statement = connection.prepare(SQL)?;
    let mut rows = statement.query([])?;
    let mut forks = HashMap::new();
    while let Some(row) = rows.next()? {
        let id: Value = row.get(0)?;
        let parent: Value = row.get(1)?;
        let created: Value = row.get(2)?;
        let last_copied_seq: Value = row.get(3)?;
        let (Some(created), Some(last_copied_seq)) =
            (number_of(&created), number_of(&last_copied_seq))
        else {
            continue;
        };
        forks.insert(
            text_of(&id),
            Fork {
                parent: text_of(&parent),
                last_copied_seq,
                created,
            },
        );
    }
    Ok(forks)
}

/// JS `String(number)`: whole numbers have no `.0`.
fn js_number_string(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn original(forks: &HashMap<String, Fork>, session_id: &str, seq: f64, created: f64) -> String {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut session: &str = session_id;
    while let Some(fork) = forks.get(session) {
        if !(seq <= fork.last_copied_seq && created < fork.created) || visited.contains(session) {
            break;
        }
        visited.insert(session);
        session = fork.parent.as_str();
    }
    format!("{session}:{}", js_number_string(seq))
}

#[derive(Debug, Clone)]
struct ListedRow {
    row_id: i64,
    updated: SqlMarker,
    size: SqlMarker,
    created: SqlMarker,
    seq: Option<f64>,
}

fn read_listed_rows(
    connection: &Connection,
    table: &str,
    timestamp: &str,
    updated: &str,
    lineage: &str,
    predicates: &[&str],
    since_ms: f64,
) -> rusqlite::Result<Vec<ListedRow>> {
    // List rowids and change markers so SQLite can use time indexes without reading message
    // bodies; octet_length comes from the record header.
    let where_clause = if predicates.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", predicates.join(" AND "))
    };
    let sql = format!(
        "SELECT rowid AS row_id, {updated} AS updated, octet_length(data) AS size,
             {timestamp} AS created, {lineage} AS seq
           FROM {table}
           {where_clause}"
    );
    let mut statement = connection.prepare(&sql)?;
    let values: Vec<f64> = if timestamp == "NULL" {
        Vec::new()
    } else {
        vec![since_ms]
    };
    let mut rows = statement.query(params_from_iter(values))?;
    let mut listed = Vec::new();
    while let Some(row) = rows.next()? {
        let row_id: i64 = row.get(0)?;
        let updated_value: Value = row.get(1)?;
        let size_value: Value = row.get(2)?;
        let created_value: Value = row.get(3)?;
        let seq_value: Value = row.get(4)?;
        listed.push(ListedRow {
            row_id,
            updated: marker_of(&updated_value),
            size: marker_of(&size_value),
            created: marker_of(&created_value),
            seq: number_of(&seq_value),
        });
    }
    listed.sort_by_key(|row| row.row_id);
    Ok(listed)
}

fn read_projection_page(
    connection: &Connection,
    table: &str,
    timestamp: &str,
    page: &[ListedRow],
) -> rusqlite::Result<HashMap<i64, Option<UsageRecord>>> {
    // Filter and project in SQLite: user diffs and assistant bodies can be hundreds of MB.
    let placeholders = page.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let sql = format!(
        "SELECT rowid AS row_id, id, session_id, {timestamp} AS created, json_object(
                 'tokens', data -> '$.tokens', 'cost', data -> '$.cost',
                 'model', data -> '$.model', 'modelID', data -> '$.modelID',
                 'providerID', data -> '$.providerID',
                 'time', data -> '$.time', 'id', data -> '$.id', 'sessionID', data -> '$.sessionID'
               ) AS data
               FROM {table}
               WHERE rowid IN ({placeholders}) AND {VALID_ASSISTANT}
               ORDER BY rowid"
    );
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(page.iter().map(|row| row.row_id)))?;
    let mut parsed = HashMap::new();
    while let Some(row) = rows.next()? {
        let row_id: i64 = row.get(0)?;
        let id: Value = row.get(1)?;
        let session_id: Value = row.get(2)?;
        let created: Value = row.get(3)?;
        let data: Value = row.get(4)?;
        let fallback = OpenCodeMessageFallback {
            id: Some(text_of(&id)),
            session_id: Some(text_of(&session_id)),
            timestamp_ms: number_of(&created),
        };
        parsed.insert(row_id, parse_opencode_message(&text_of(&data), &fallback));
    }
    Ok(parsed)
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
    if let Some(dedupe_key) = &record.dedupe_key {
        if seen.contains(dedupe_key) {
            return;
        }
        seen.insert(dedupe_key.clone());
    }
    records.push(record);
}

/// One database's part of `readOpenCodeUsage`. `seen` is the dedupe-key set shared by every
/// database and legacy file of one scan.
pub fn scan_opencode_database(
    conn: &Connection,
    input: &OpenCodeScanInput<'_>,
    seen: &mut HashSet<String>,
    cache: &mut OpenCodeRowCache,
) -> OpenCodeDatabaseScan {
    let mut records: Vec<UsageRecord> = Vec::new();
    let mut error = false;
    let result = (|| -> rusqlite::Result<()> {
        // One read transaction so every query sees the same snapshot.
        let transaction = conn.unchecked_transaction()?;
        let connection: &Connection = &transaction;
        let tables = read_table_names(connection)?;
        if !tables.contains("message") && !tables.contains("session_message") {
            error = true;
        }
        // A fork copies its parent's messages through the boundary under new ids, keeping
        // seq, creation time and data.
        let forks: HashMap<String, Fork> = if tables.contains("session_v2")
            && tables.contains("session_message")
            && read_columns(connection, "session_message")?.contains("seq")
            && read_columns(connection, "session_v2")?.contains("fork_boundary")
        {
            read_forks(connection)?
        } else {
            HashMap::new()
        };
        let mut originals: HashSet<String> = HashSet::new();
        for table in TABLES {
            if !tables.contains(table) {
                continue;
            }
            let columns = read_columns(connection, table)?;
            let timestamp = if columns.contains("time_created") {
                "time_created"
            } else {
                "NULL"
            };
            let updated = if columns.contains("time_updated") {
                "time_updated"
            } else {
                "NULL"
            };
            let lineage =
                if table == "session_message" && !forks.is_empty() && columns.contains("seq") {
                    "seq"
                } else {
                    "NULL"
                };
            // Without time_updated an in-place edit can keep the length, so any database write counts.
            let version = if updated == "NULL" {
                format!("{}/{}", input.identity, input.wal_stamp)
            } else {
                input.identity.to_string()
            };
            // OpenCode 2 records a compaction request's spend on its compaction message.
            let mut predicates: Vec<&str> = Vec::new();
            if table == "session_message" {
                predicates.push("type IN ('assistant', 'compaction')");
            }
            if timestamp != "NULL" {
                predicates.push("time_created >= ?");
            }
            let listed = read_listed_rows(
                connection,
                table,
                timestamp,
                updated,
                lineage,
                &predicates,
                input.since_ms,
            )?;
            let key = format!("{}\0{table}", input.cache_key);
            let reusable = cache
                .tables
                .get(&key)
                .filter(|previous| previous.version == version);
            let mut cached: HashMap<i64, CachedRow> = HashMap::new();
            let mut misses: Vec<ListedRow> = Vec::new();
            for row in &listed {
                match reusable.and_then(|previous| previous.rows.get(&row.row_id)) {
                    Some(hit) if hit.updated == row.updated && hit.size == row.size => {
                        cached.insert(row.row_id, hit.clone());
                    }
                    _ => misses.push(row.clone()),
                }
            }
            let mut start = 0;
            while start < misses.len() {
                let end = (start + MESSAGE_PAGE_SIZE).min(misses.len());
                let page = &misses[start..end];
                let parsed = read_projection_page(connection, table, timestamp, page)?;
                // Rows the SQL filter dropped are cached as empty so they are not read again either.
                for row in page {
                    cached.insert(
                        row.row_id,
                        CachedRow {
                            updated: row.updated.clone(),
                            size: row.size.clone(),
                            created: row.created.clone(),
                            record: parsed.get(&row.row_id).cloned().flatten(),
                        },
                    );
                }
                start = end;
            }
            for row in &listed {
                let record = cached
                    .get(&row.row_id)
                    .and_then(|entry| entry.record.as_ref());
                if let (Some(record), Some(seq)) = (record, row.seq) {
                    let copy_of = original(&forks, &record.session_id, seq, record.timestamp_ms);
                    if originals.contains(&copy_of) {
                        continue;
                    }
                    originals.insert(copy_of);
                }
                append_record(&mut records, record.cloned(), input.since_ms, seen);
            }
            // Rows before this window were not listed; keep them for a wider window until retention.
            if let Some(reusable) = reusable {
                for (row_id, entry) in &reusable.rows {
                    if let SqlMarker::Number(created) = entry.created
                        && created < input.since_ms
                        && created >= input.retention_cutoff_ms
                    {
                        cached.insert(*row_id, entry.clone());
                    }
                }
            }
            cache.tables.insert(
                key,
                CachedTable {
                    version,
                    rows: cached,
                },
            );
        }
        Ok(())
    })();
    if result.is_err() {
        error = true;
    }
    OpenCodeDatabaseScan { records, error }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use pretty_assertions::assert_eq;
    use rusqlite::types::Value;
    use rusqlite::{Connection, params};
    use tempfile::{TempDir, tempdir};

    use super::{
        OpenCodeDatabaseScan, OpenCodeRowCache, OpenCodeScanInput, open_opencode_database,
        scan_opencode_database,
    };
    use crate::usage_record::UsageRecord;

    fn scan_with(
        path: &Path,
        identity: &str,
        wal_stamp: &str,
        since_ms: f64,
        retention_cutoff_ms: f64,
        seen: &mut HashSet<String>,
        cache: &mut OpenCodeRowCache,
    ) -> OpenCodeDatabaseScan {
        let cache_key = path.to_str().unwrap();
        let connection = open_opencode_database(path).unwrap();
        scan_opencode_database(
            &connection,
            &OpenCodeScanInput {
                cache_key,
                identity,
                wal_stamp,
                since_ms,
                retention_cutoff_ms,
            },
            seen,
            cache,
        )
    }

    fn scan_default(
        path: &Path,
        since_ms: f64,
        seen: &mut HashSet<String>,
        cache: &mut OpenCodeRowCache,
    ) -> OpenCodeDatabaseScan {
        scan_with(path, "id-1", "wal-1", since_ms, since_ms, seen, cache)
    }

    fn scan_fresh(
        path: &Path,
        identity: &str,
        wal_stamp: &str,
        since_ms: f64,
        retention_cutoff_ms: f64,
        cache: &mut OpenCodeRowCache,
    ) -> OpenCodeDatabaseScan {
        let mut seen = HashSet::new();
        scan_with(
            path,
            identity,
            wal_stamp,
            since_ms,
            retention_cutoff_ms,
            &mut seen,
            cache,
        )
    }

    type Summary<'a> = (
        Option<&'a str>,
        &'a str,
        f64,
        &'a str,
        u64,
        u64,
        Option<f64>,
    );

    fn summarize(records: &[UsageRecord]) -> Vec<Summary<'_>> {
        records
            .iter()
            .map(|record| {
                (
                    record.dedupe_key.as_deref(),
                    record.session_id.as_str(),
                    record.timestamp_ms,
                    record.model.as_str(),
                    record.totals.uncached_input_tokens,
                    record.totals.output_tokens,
                    record.reported_cost_usd,
                )
            })
            .collect()
    }

    fn tokens(scan: &OpenCodeDatabaseScan) -> Vec<u64> {
        assert!(!scan.error);
        scan.records
            .iter()
            .map(|record| record.totals.uncached_input_tokens)
            .collect()
    }

    const SOURCE_SESSION: &str = "ses_e9f85baeeffec3vOG8D972DJeK";
    const FORK_SESSION: &str = "ses_e9f854c73ffezSCt9xY4yA99bP";
    const CONTINUATION_SESSION: &str = "ses_e9f847594ffetYJnuLwILjFktF";

    const USER_DATA: &str = r#"{"time":{"created":1792619988283},"text":"Say usage proof"}"#;
    const ASSISTANT_DATA: &str = r#"{"time":{"created":1792619988284,"completed":1792619988285},"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic"},"content":[{"type":"text","text":"usage proof"}],"finish":"stop","cost":0.01,"tokens":{"input":1000,"output":200,"reasoning":0,"cache":{"read":300,"write":0}}}"#;
    const LOCATION_DATA: &str = r#"{"time":{"created":1792620071833},"location":{"directory":"/tmp/triage-23104"},"projectID":"98021609e205cae99a3b3545f6e3643a33b807b5","subpath":"","previous":{"location":{"directory":"/home/ubuntu/wt/issue-23104"},"projectID":"66c815350f7a94ca31c5664e5e983b8692210bdc","subpath":""}}"#;
    const IDLE_DATA: &str = r#"{"time":{"created":1792620071845},"outcome":"succeeded"}"#;

    const SESSION_V2_SCHEMA: &str = r#"CREATE TABLE `session_v2` (
    `id` text PRIMARY KEY,
    `project_id` text NOT NULL,
    `workspace_id` text,
    `parent_id` text,
    `fork_session_id` text,
    `fork_boundary` text,
    `slug` text NOT NULL,
    `directory` text NOT NULL,
    `path` text,
    `title` text,
    `version` text NOT NULL,
    `share_url` text,
    `summary_additions` integer,
    `summary_deletions` integer,
    `summary_files` integer,
    `summary_diffs` text,
    `metadata` text,
    `cost` real DEFAULT 0 NOT NULL,
    `tokens_input` integer DEFAULT 0 NOT NULL,
    `tokens_output` integer DEFAULT 0 NOT NULL,
    `tokens_reasoning` integer DEFAULT 0 NOT NULL,
    `tokens_cache_read` integer DEFAULT 0 NOT NULL,
    `tokens_cache_write` integer DEFAULT 0 NOT NULL,
    `revert` text,
    `permission` text,
    `agent` text,
    `model` text,
    `time_created` integer NOT NULL,
    `time_updated` integer NOT NULL,
    `time_idle` integer,
    `time_viewed` integer,
    `idle_outcome` text,
    `time_compacting` integer,
    `time_archived` integer,
    `time_suspended` integer,
    `resume_attempts` integer DEFAULT 0 NOT NULL
  )"#;

    const SESSION_MESSAGE_SCHEMA: &str = r#"CREATE TABLE `session_message` (
    `id` text PRIMARY KEY,
    `session_id` text NOT NULL,
    `type` text NOT NULL,
    `seq` integer NOT NULL,
    `time_created` integer NOT NULL,
    `time_updated` integer NOT NULL,
    `data` text NOT NULL,
    CONSTRAINT `fk_session_message_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
  )"#;

    type SessionRow<'a> = (
        &'a str,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        &'a str,
        &'a str,
        i64,
        i64,
    );
    type MessageRow<'a> = (&'a str, &'a str, &'a str, i64, i64, i64, &'a str);

    fn create_fork_db(dir: &TempDir) -> PathBuf {
        let path = dir.path().join("opencode.db");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(SESSION_V2_SCHEMA).unwrap();
        connection.execute_batch(SESSION_MESSAGE_SCHEMA).unwrap();
        let insert_session = "INSERT INTO session_v2 (id, project_id, fork_session_id, fork_boundary, slug, directory, version, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
        let sessions: [SessionRow<'_>; 3] = [
            (
                SOURCE_SESSION,
                "66c815350f7a94ca31c5664e5e983b8692210bdc",
                None,
                None,
                "mighty-engine",
                "/home/ubuntu/wt/issue-23104",
                "2.1.2",
                1792619988283,
                1792620016405,
            ),
            (
                FORK_SESSION,
                "66c815350f7a94ca31c5664e5e983b8692210bdc",
                Some(SOURCE_SESSION),
                Some(r#"{"type":"through","messageID":"msg_usageproofassistant0000001"}"#),
                "silent-meadow",
                "/home/ubuntu/wt/issue-23104",
                "2.1.2",
                1792620016526,
                1792620016526,
            ),
            (
                CONTINUATION_SESSION,
                "98021609e205cae99a3b3545f6e3643a33b807b5",
                Some(FORK_SESSION),
                Some(r#"{"type":"through","messageID":"msg_1607ab38e001GxURO0NU4GY4Az_2"}"#),
                "playful-star",
                "/tmp/triage-23104",
                "2.1.2",
                1792620071533,
                1792620071833,
            ),
        ];
        for session in sessions {
            connection
                .execute(
                    insert_session,
                    params![
                        session.0, session.1, session.2, session.3, session.4, session.5,
                        session.6, session.7, session.8
                    ],
                )
                .unwrap();
        }
        let insert_message = "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
        let messages: [MessageRow<'_>; 8] = [
            (
                "msg_usageproofuser0000000000001",
                SOURCE_SESSION,
                "user",
                1,
                1792619988283,
                1792620016408,
                USER_DATA,
            ),
            (
                "msg_usageproofassistant0000001",
                SOURCE_SESSION,
                "assistant",
                2,
                1792619988284,
                1792620016408,
                ASSISTANT_DATA,
            ),
            (
                "msg_1607ab38e001GxURO0NU4GY4Az_1",
                FORK_SESSION,
                "user",
                1,
                1792619988283,
                1792620016408,
                USER_DATA,
            ),
            (
                "msg_1607ab38e001GxURO0NU4GY4Az_2",
                FORK_SESSION,
                "assistant",
                2,
                1792619988284,
                1792620016408,
                ASSISTANT_DATA,
            ),
            (
                "msg_1607b8a6d001MA7a5GgmyUywMf_1",
                CONTINUATION_SESSION,
                "user",
                1,
                1792619988283,
                1792620016408,
                USER_DATA,
            ),
            (
                "msg_1607b8a6d001MA7a5GgmyUywMf_2",
                CONTINUATION_SESSION,
                "assistant",
                2,
                1792619988284,
                1792620016408,
                ASSISTANT_DATA,
            ),
            (
                "msg_1607b8b990025w0634bKiaIXmD",
                CONTINUATION_SESSION,
                "location-switched",
                6,
                1792620071833,
                1792620071838,
                LOCATION_DATA,
            ),
            (
                "msg_1607b8ba5001oCiDSgDjIcR3Nc",
                CONTINUATION_SESSION,
                "idle",
                7,
                1792620071845,
                1792620071846,
                IDLE_DATA,
            ),
        ];
        for message in messages {
            connection
                .execute(
                    insert_message,
                    params![
                        message.0, message.1, message.2, message.3, message.4, message.5, message.6
                    ],
                )
                .unwrap();
        }
        drop(connection);
        path
    }

    #[test]
    fn reads_recorded_forks_once() {
        let dir = tempdir().unwrap();
        let path = create_fork_db(&dir);
        let mut seen = HashSet::new();
        let mut cache = OpenCodeRowCache::default();
        let scan = scan_default(&path, 0.0, &mut seen, &mut cache);
        assert!(!scan.error);
        assert_eq!(
            summarize(&scan.records),
            vec![(
                Some("opencode:msg_usageproofassistant0000001"),
                SOURCE_SESSION,
                1792619988284.0,
                "claude-sonnet-4-5",
                1000,
                200,
                Some(0.01),
            )]
        );
    }

    #[test]
    fn dedupes_the_next_fork_when_the_source_was_deleted() {
        let dir = tempdir().unwrap();
        let path = create_fork_db(&dir);
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute(
                    "DELETE FROM session_message WHERE session_id = 'ses_e9f85baeeffec3vOG8D972DJeK'",
                    [],
                )
                .unwrap();
            connection
                .execute(
                    "DELETE FROM session_v2 WHERE id = 'ses_e9f85baeeffec3vOG8D972DJeK'",
                    [],
                )
                .unwrap();
        }
        let mut seen = HashSet::new();
        let mut cache = OpenCodeRowCache::default();
        let scan = scan_default(&path, 0.0, &mut seen, &mut cache);
        assert!(!scan.error);
        assert_eq!(
            summarize(&scan.records),
            vec![(
                Some("opencode:msg_1607ab38e001GxURO0NU4GY4Az_2"),
                FORK_SESSION,
                1792619988284.0,
                "claude-sonnet-4-5",
                1000,
                200,
                Some(0.01),
            )]
        );
    }

    const S: i64 = 1_780_000_000_000;
    const S_MS: f64 = 1_780_000_000_000.0;
    const BASE_MESSAGE: &str =
        r#"{"model":{"id":"m"},"tokens":{"input":10},"time":{"created":1780000000000}}"#;

    fn create_format_db(dir: &TempDir, tables: &[&str]) -> PathBuf {
        let path = dir.path().join("opencode.db");
        let connection = Connection::open(&path).unwrap();
        let assistant = r#"{"model":{"id":"m"},"tokens":{"input":10},"time":{"created":1780000000000},"role":"assistant","cost":0.25}"#;
        let null_role = r#"{"model":{"id":"m"},"tokens":{"input":10},"time":{"created":1780000000000},"role":null}"#;
        let user_role = r#"{"model":{"id":"m"},"tokens":{"input":10},"time":{"created":1780000000000},"role":"user"}"#;
        let fallback = r#"{"modelID":"fallback-model","tokens":{"output":5}}"#;
        let cases: [(&str, Value); 9] = [
            ("assistant", Value::Text(assistant.to_string())),
            ("absent-role", Value::Text(BASE_MESSAGE.to_string())),
            ("null-role", Value::Text(null_role.to_string())),
            ("user", Value::Text(user_role.to_string())),
            ("malformed", Value::Text("{broken".to_string())),
            ("json5", Value::Text("{role:'assistant'}".to_string())),
            ("null", Value::Null),
            ("blob", Value::Blob(BASE_MESSAGE.as_bytes().to_vec())),
            ("fallback", Value::Text(fallback.to_string())),
        ];
        for table in tables {
            connection
                .execute_batch(&format!(
                    "CREATE TABLE {table} (id TEXT, session_id TEXT, data, type TEXT, time_created INTEGER)"
                ))
                .unwrap();
            let insert = format!(
                "INSERT INTO {table} (id, session_id, data, type, time_created) VALUES (?1, ?2, ?3, ?4, ?5)"
            );
            for (name, data) in &cases {
                connection
                    .execute(
                        &insert,
                        params![format!("{table}-{name}"), "s", data, "assistant", S],
                    )
                    .unwrap();
            }
            connection
                .execute(
                    &insert,
                    params![
                        format!("{table}-type-user"),
                        "s",
                        Value::Text(BASE_MESSAGE.to_string()),
                        "user",
                        S
                    ],
                )
                .unwrap();
            connection
                .execute(
                    &insert,
                    params![
                        format!("{table}-old"),
                        "s",
                        Value::Text(BASE_MESSAGE.to_string()),
                        "assistant",
                        S - 1
                    ],
                )
                .unwrap();
        }
        drop(connection);
        path
    }

    #[test]
    fn reads_both_message_tables_and_skips_filtered_rows() {
        let dir = tempdir().unwrap();
        let path = create_format_db(&dir, &["message", "session_message"]);
        let mut seen = HashSet::new();
        let mut cache = OpenCodeRowCache::default();
        let scan = scan_default(&path, S_MS, &mut seen, &mut cache);
        assert!(!scan.error);
        assert_eq!(
            summarize(&scan.records),
            vec![
                (
                    Some("opencode:message-assistant"),
                    "s",
                    S_MS,
                    "m",
                    10,
                    0,
                    Some(0.25),
                ),
                (
                    Some("opencode:message-absent-role"),
                    "s",
                    S_MS,
                    "m",
                    10,
                    0,
                    None,
                ),
                (
                    Some("opencode:message-fallback"),
                    "s",
                    S_MS,
                    "fallback-model",
                    0,
                    5,
                    None,
                ),
                (
                    Some("opencode:message-type-user"),
                    "s",
                    S_MS,
                    "m",
                    10,
                    0,
                    None,
                ),
                (
                    Some("opencode:session_message-assistant"),
                    "s",
                    S_MS,
                    "m",
                    10,
                    0,
                    Some(0.25),
                ),
                (
                    Some("opencode:session_message-absent-role"),
                    "s",
                    S_MS,
                    "m",
                    10,
                    0,
                    None,
                ),
                (
                    Some("opencode:session_message-fallback"),
                    "s",
                    S_MS,
                    "fallback-model",
                    0,
                    5,
                    None,
                ),
            ]
        );
    }

    #[test]
    fn shared_seen_dedupes_across_databases_and_missing_tables_error() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("a.db");
        let b = dir.path().join("b.db");
        let c = dir.path().join("c.db");
        {
            let connection = Connection::open(&a).unwrap();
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
            let connection = Connection::open(&b).unwrap();
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params!["dup", "s2", S + 9, 1, r#"{"modelID":"m2","tokens":{"input":7}}"#],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        "b1",
                        "s2",
                        S + 10,
                        1,
                        r#"{"model":{"id":"free-free","providerID":"opencode"},"tokens":{"input":7},"cost":0}"#
                    ],
                )
                .unwrap();
        }
        {
            let connection = Connection::open(&c).unwrap();
            connection.execute_batch("CREATE TABLE other (x)").unwrap();
        }
        let mut seen = HashSet::new();
        let mut cache = OpenCodeRowCache::default();
        let scan_a = scan_with(&a, "id-1", "wal-1", S_MS, S_MS, &mut seen, &mut cache);
        assert!(!scan_a.error);
        assert_eq!(
            summarize(&scan_a.records),
            vec![(
                Some("opencode:dup"),
                "s1",
                1780000000005.0,
                "m1",
                5,
                3,
                None
            )]
        );
        let scan_b = scan_with(&b, "id-1", "wal-1", S_MS, S_MS, &mut seen, &mut cache);
        assert!(!scan_b.error);
        assert_eq!(
            summarize(&scan_b.records),
            vec![(
                Some("opencode:b1"),
                "s2",
                1780000000010.0,
                "free-free",
                7,
                0,
                Some(0.0)
            )]
        );
        let scan_c = scan_with(&c, "id-1", "wal-1", S_MS, S_MS, &mut seen, &mut cache);
        assert_eq!(scan_c.records, Vec::new());
        assert!(scan_c.error);
    }

    fn create_cache_db(path: &Path, with_time_updated: bool) {
        let connection = Connection::open(path).unwrap();
        if with_time_updated {
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES ('a', 's', 100, 1, ?1)",
                    params![r#"{"modelID":"m","tokens":{"input":10}}"#],
                )
                .unwrap();
        } else {
            connection
                .execute_batch("CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT)")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO message (id, session_id, time_created, data) VALUES ('a', 's', 100, ?1)",
                    params![r#"{"modelID":"m","tokens":{"input":10}}"#],
                )
                .unwrap();
        }
    }

    fn update_data(path: &Path, data: &str) {
        let connection = Connection::open(path).unwrap();
        connection
            .execute("UPDATE message SET data = ?1", params![data])
            .unwrap();
    }

    #[test]
    fn row_cache_skips_unchanged_rows_and_rereads_edited_ones() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        create_cache_db(&path, true);
        let mut cache = OpenCodeRowCache::default();
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 0.0, &mut cache)),
            vec![10]
        );
        // Same length and same time_updated: cached.
        update_data(&path, r#"{"modelID":"m","tokens":{"input":20}}"#);
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 0.0, &mut cache)),
            vec![10]
        );
        // A changed time_updated marker re-reads the row.
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute("UPDATE message SET time_updated = 2", [])
                .unwrap();
        }
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 0.0, &mut cache)),
            vec![20]
        );
        // A changed size marker re-reads the row too.
        update_data(&path, r#"{"modelID":"m","tokens":{"input":300}}"#);
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 0.0, &mut cache)),
            vec![300]
        );
    }

    #[test]
    fn row_cache_without_time_updated_versions_by_wal_stamp() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        create_cache_db(&path, false);
        let mut cache = OpenCodeRowCache::default();
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 10.0, &mut cache)),
            vec![10]
        );
        // A new WAL stamp invalidates the version even for a same-length edit.
        update_data(&path, r#"{"modelID":"m","tokens":{"input":20}}"#);
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-2", 0.0, 10.0, &mut cache)),
            vec![20]
        );
        update_data(&path, r#"{"modelID":"m","tokens":{"input":300}}"#);
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-3", 0.0, 10.0, &mut cache)),
            vec![300]
        );

        // Unchanged WAL stamp keeps a same-length edit cached.
        let second_dir = tempdir().unwrap();
        let second_path = second_dir.path().join("opencode.db");
        create_cache_db(&second_path, false);
        let mut second_cache = OpenCodeRowCache::default();
        assert_eq!(
            tokens(&scan_fresh(
                &second_path,
                "id-1",
                "wal-1",
                0.0,
                0.0,
                &mut second_cache
            )),
            vec![10]
        );
        update_data(&second_path, r#"{"modelID":"m","tokens":{"input":20}}"#);
        assert_eq!(
            tokens(&scan_fresh(
                &second_path,
                "id-1",
                "wal-1",
                0.0,
                0.0,
                &mut second_cache
            )),
            vec![10]
        );
    }

    fn run_retention(second_cutoff_ms: f64) -> Vec<u64> {
        let dir = tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        create_cache_db(&path, true);
        let mut cache = OpenCodeRowCache::default();
        assert_eq!(
            tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 0.0, &mut cache)),
            vec![10]
        );
        let second = scan_fresh(&path, "id-1", "wal-1", 200.0, second_cutoff_ms, &mut cache);
        assert!(second.records.is_empty());
        update_data(&path, r#"{"modelID":"m","tokens":{"input":20}}"#);
        tokens(&scan_fresh(&path, "id-1", "wal-1", 0.0, 0.0, &mut cache))
    }

    #[test]
    fn retention_keeps_unlisted_rows_until_the_cutoff() {
        assert_eq!(run_retention(50.0), vec![10]);
        assert_eq!(run_retention(150.0), vec![20]);
    }

    #[test]
    fn opens_read_only_without_touching_the_database() {
        let dir = tempdir().unwrap();
        let path = create_fork_db(&dir);
        let before = std::fs::metadata(&path).unwrap();
        let before_len = before.len();
        let before_modified = before.modified().unwrap();
        let mut seen = HashSet::new();
        let mut cache = OpenCodeRowCache::default();
        let scan = scan_default(&path, 0.0, &mut seen, &mut cache);
        assert!(!scan.error);
        assert_eq!(scan.records.len(), 1);
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(after.len(), before_len);
        assert_eq!(after.modified().unwrap(), before_modified);
        assert!(!dir.path().join("opencode.db-journal").exists());
        assert!(!dir.path().join("opencode.db-wal").exists());
    }
}
