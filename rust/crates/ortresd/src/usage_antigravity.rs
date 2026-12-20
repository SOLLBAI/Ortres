//! The Antigravity usage scan reader: `apps/server/src/provider/Drivers/antigravityUsageReader.ts`
//! (the protobuf metadata decoder, `readDatabase`, `readAntigravityUsage`, `antigravityRateModel`)
//! and `AntigravityUsage.scan` (`apps/server/src/provider/Drivers/AntigravityUsage.ts`).
//!
//! Antigravity keeps one SQLite database per conversation, whose `gen_metadata` and `steps` rows
//! hold protobuf blobs with token usage. Copies of one request across rows, retries and
//! databases are merged by their request ids, as Node's union-find does. This is a cold read:
//! Node's per-database cache only saves work.
//!
//! `None` hands back to Node: model names that are not ASCII (Node lower-cases and splits on
//! Unicode whitespace), numbers past `Number.MAX_SAFE_INTEGER`, a record dated by a fractional
//! file mtime, SQLite text or names that are not UTF-8, and roots Rust cannot resolve without
//! the process cwd.
#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::HashMap;

use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::list_folders::is_js_space;
use crate::usage_opencode::{
    ScanFile, ScanSource, SqlCell, SqlFailure, is_symbolic_link, locale_compare, node_join,
    open_read_only, query_rows, read_directory, table_names,
};
use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A protobuf field value as Node's `fields` keeps it: a varint (a `bigint` past
/// `MAX_SAFE_INTEGER`) or length-delimited bytes.
#[derive(Debug, Clone)]
enum FieldValue {
    Number(f64),
    Big,
    Bytes(Vec<u8>),
}

type Fields = HashMap<u64, Vec<FieldValue>>;

/// Node throws: the decode fails and the database counts as unreadable.
#[derive(Debug)]
struct Invalid;

fn varint(bytes: &[u8], offset: &mut usize) -> Result<FieldValue, Invalid> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    while shift < 70 {
        let byte = *bytes.get(*offset).ok_or(Invalid)?;
        *offset += 1;
        if shift == 63 && byte > 1 {
            return Err(Invalid);
        }
        value |= u64::from(byte & 127) << shift;
        if byte < 128 {
            #[allow(clippy::cast_precision_loss)]
            return Ok(if value > MAX_SAFE_INTEGER as u64 {
                FieldValue::Big
            } else {
                FieldValue::Number(value as f64)
            });
        }
        shift += 7;
    }
    Err(Invalid)
}

/// `fields`.
fn fields(bytes: &[u8]) -> Result<Fields, Invalid> {
    let mut offset = 0;
    let mut result: Fields = HashMap::new();
    while offset < bytes.len() {
        let FieldValue::Number(tag) = varint(bytes, &mut offset)? else {
            return Err(Invalid);
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let tag = tag as u64;
        let number = tag / 8;
        let wire = tag % 8;
        if number == 0 {
            return Err(Invalid);
        }
        let value = match wire {
            0 => varint(bytes, &mut offset)?,
            1 | 2 | 5 => {
                let length = if wire == 2 {
                    match varint(bytes, &mut offset)? {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        FieldValue::Number(length) => length as usize,
                        _ => return Err(Invalid),
                    }
                } else if wire == 1 {
                    8
                } else {
                    4
                };
                if length > bytes.len() - offset {
                    return Err(Invalid);
                }
                let value = bytes[offset..offset + length].to_vec();
                offset += length;
                if wire != 2 {
                    continue;
                }
                FieldValue::Bytes(value)
            }
            _ => return Err(Invalid),
        };
        result.entry(number).or_default().push(value);
    }
    Ok(result)
}

fn number_at(value: &Fields, key: u64) -> f64 {
    match value.get(&key).and_then(|entries| entries.first()) {
        Some(FieldValue::Number(number)) => *number,
        _ => 0.0,
    }
}

fn bytes_at(value: &Fields, key: u64) -> Option<&[u8]> {
    match value.get(&key).and_then(|entries| entries.first()) {
        Some(FieldValue::Bytes(bytes)) => Some(bytes),
        _ => None,
    }
}

fn nested(value: &Fields, key: u64) -> Result<Fields, Invalid> {
    bytes_at(value, key).map_or_else(|| Ok(HashMap::new()), fields)
}

/// `textAt`: strict UTF-8 (a leading BOM dropped, as `TextDecoder` does), JS-trimmed.
fn text_at(value: &Fields, key: u64) -> Result<String, Invalid> {
    let Some(bytes) = bytes_at(value, key) else {
        return Ok(String::new());
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| Invalid)?;
    Ok(text.trim_matches(is_js_space).to_string())
}

/// `timestamp`.
fn timestamp(value: &Fields) -> Option<f64> {
    let seconds = number_at(value, 1);
    (seconds > 0.0).then(|| seconds * 1000.0 + (number_at(value, 2) / 1_000_000.0).floor())
}

/// `MODEL_IDS`: the offline fallback for records without names.
fn known_model(id: f64) -> Option<&'static str> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let id = if id.fract() == 0.0 && id > 0.0 && id < 1e6 {
        id as u32
    } else {
        return None;
    };
    Some(match id {
        246 => "gemini-2.5-pro",
        312 => "gemini-2.5-flash",
        313 | 329 => "gemini-2.5-flash-thinking",
        330 => "gemini-2.5-flash-lite",
        281 | 282 => "claude-sonnet-4",
        290 | 291 => "claude-opus-4",
        333 | 334 => "claude-sonnet-4-5",
        340 | 341 => "claude-haiku-4-5",
        342 => "gpt-oss-120b-medium",
        1026 => "claude-opus-4-6",
        1035 => "claude-sonnet-4-6",
        1016 | 1036 | 1037 => "gemini-3.1-pro",
        1018 | 1084 | 1047 => "gemini-3-flash-preview",
        1020 => "gemini-3.5-flash-medium",
        1021 => "gemini-3.1-flash-image",
        1050 => "gemini-3.1-flash-lite",
        1071 => "gemini-3.6-flash-high",
        1072 => "gemini-3.6-flash-medium",
        1073 => "gemini-3.6-flash-low",
        1132 | 1133 => "gemini-3.5-flash-high",
        1187 => "gemini-3.5-flash-extra-low",
        1196 | 1266 => "gemini-3.6-flash",
        1298 => "gemini-3.7-flash-high",
        1299 => "gemini-3.7-flash-medium",
        1300 => "gemini-3.7-flash-low",
        1301 => "gemini-3.7-flash-tiered",
        1318 => "gemini-3.8-flash-high",
        1319 => "gemini-3.8-flash-medium",
        1320 => "gemini-3.8-flash-low",
        1322 => "gemini-3.8-flash-tiered",
        1402 => "claude-opus-5-5",
        1417..=1419 => "gemini-4-argon",
        1537 => "gemini-pro-orchestrator-neon",
        _ => return None,
    })
}

/// `/^gemini-3-flash-(?:agent(?:-[ab])?|[ab])$/`.
fn is_flash_routing_alias(model: &str) -> bool {
    matches!(
        model.strip_prefix("gemini-3-flash-"),
        Some("agent" | "agent-a" | "agent-b" | "a" | "b")
    )
}

/// `antigravityRateModel`: effort and routing variants share the base model's price.
pub fn antigravity_rate_model(model: &str) -> String {
    const SUFFIXES: [&str; 9] = [
        "extra-low",
        "low",
        "medium",
        "high",
        "tiered",
        "control",
        "thinking",
        "agent",
        "orchestrator",
    ];
    // `model.replace(/-(?:…)$/, "")`: the leftmost `-` that starts a listed suffix.
    let base = model
        .match_indices('-')
        .find(|(index, _)| SUFFIXES.contains(&&model[index + 1..]))
        .map_or(model, |(index, _)| &model[..index]);
    if is_flash_routing_alias(model) {
        "gemini-3.5-flash".to_string()
    } else if model == "gemini-3.7-flash-safety-le" {
        "gemini-3.7-flash".to_string()
    } else if model == "gemini-pro-orchestrator-neon" {
        "gemini-4-neon".to_string()
    } else if model == "gemini-pro-orchestrator-g1-pro" {
        "gemini-4-argon".to_string()
    } else if base == "gemini-3-flash" {
        "gemini-3-flash-preview".to_string()
    } else {
        base.to_string()
    }
}

/// JS `\s` on ASCII.
fn is_js_ascii_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

/// `name.replace(/\s*\(([^)]*)\)\s*$/, "-$1")` on ASCII.
fn replace_parenthesized_suffix(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut end = bytes.len();
    while end > 0 && is_js_ascii_space(bytes[end - 1]) {
        end -= 1;
    }
    if end == 0 || bytes[end - 1] != b')' {
        return name.to_string();
    }
    let close = end - 1;
    let previous_close = bytes[..close].iter().rposition(|byte| *byte == b')');
    let search_from = previous_close.map_or(0, |index| index + 1);
    let Some(open) = bytes[search_from..close]
        .iter()
        .position(|byte| *byte == b'(')
        .map(|index| index + search_from)
    else {
        return name.to_string();
    };
    let mut start = open;
    while start > 0 && is_js_ascii_space(bytes[start - 1]) {
        start -= 1;
    }
    format!("{}-{}", &name[..start], &name[open + 1..close])
}

/// `.replace(/\s+/g, "-")` on ASCII.
fn dash_whitespace(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut in_space = false;
    for character in name.chars() {
        if character.is_ascii() && is_js_ascii_space(character as u8) {
            if !in_space {
                out.push('-');
            }
            in_space = true;
        } else {
            out.push(character);
            in_space = false;
        }
    }
    out
}

/// `/^claude-(\d+(?:\.\d+)?)-(sonnet|opus|haiku)/` → `claude-$2-$1`.
fn reorder_claude(name: &str) -> String {
    let Some(rest) = name.strip_prefix("claude-") else {
        return name.to_string();
    };
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let major = digits(rest);
    if major == 0 {
        return name.to_string();
    }
    let mut version_end = major;
    if rest[major..].starts_with('.') {
        let minor = digits(&rest[major + 1..]);
        if minor > 0 {
            version_end = major + 1 + minor;
        }
    }
    let Some(after) = rest[version_end..].strip_prefix('-') else {
        return name.to_string();
    };
    for family in ["sonnet", "opus", "haiku"] {
        if let Some(tail) = after.strip_prefix(family) {
            return format!("claude-{family}-{}{tail}", &rest[..version_end]);
        }
    }
    name.to_string()
}

/// `modelName`; `None` hands back a name that is not ASCII.
fn model_name(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some(String::new());
    }
    if !name.is_ascii() {
        return None;
    }
    let normalized = dash_whitespace(&replace_parenthesized_suffix(&name.to_ascii_lowercase()));
    if normalized.starts_with("claude-") {
        return Some(reorder_claude(&normalized).replace('.', "-"));
    }
    Some(normalized)
}

/// `isConcreteModel`.
fn is_concrete_model(model: &str) -> bool {
    let starts_digit = |rest: Option<&str>| {
        rest.is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
    };
    let concrete = starts_digit(model.strip_prefix("gemini-"))
        || ["sonnet-", "opus-", "haiku-"].iter().any(|family| {
            starts_digit(
                model
                    .strip_prefix("claude-")
                    .and_then(|rest| rest.strip_prefix(family)),
            )
        })
        || model.starts_with("gpt-");
    concrete && !is_flash_routing_alias(model)
}

/// `rememberModel`: a model id two names claim stays ambiguous (`null`).
fn remember_model(models: &mut Vec<(f64, Option<String>)>, id: f64, model: Option<String>) {
    match models.iter_mut().find(|(known, _)| *known == id) {
        None => models.push((id, model)),
        Some((_, previous)) => {
            if *previous != model {
                *previous = None;
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Metadata {
    model: String,
    model_id: f64,
    timestamp_ms: Option<f64>,
    usages: Vec<Fields>,
}

/// `metadata`. `Ok(None)` hands back.
fn metadata(bytes: &[u8], step: bool) -> Result<Option<Metadata>, Invalid> {
    let root = fields(bytes)?;
    if !step && bytes_at(&root, 1).is_none() {
        return Err(Invalid);
    }
    let data = if step { root } else { nested(&root, 1)? };
    let model = if step {
        nested(&data, 24)?
    } else {
        data.clone()
    };
    let primary_usage = bytes_at(&data, if step { 9 } else { 4 })
        .map(fields)
        .transpose()?;
    let mut usages: Vec<Fields> = primary_usage.iter().cloned().collect();
    for retry in data
        .get(&if step { 28 } else { 17 })
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let FieldValue::Bytes(retry) = retry else {
            return Err(Invalid);
        };
        if let Some(retry_usage) = bytes_at(&fields(retry)?, 2) {
            usages.push(fields(retry_usage)?);
        }
    }
    let mut names = Vec::new();
    for key in if step { [12, 8] } else { [19, 21] } {
        let Some(name) = model_name(&text_at(&model, key)?) else {
            return Ok(None);
        };
        names.push(name);
    }
    let chosen = names
        .iter()
        .find(|name| is_concrete_model(name))
        .or_else(|| {
            names.iter().find(|name| {
                !name.is_empty() && !(name.starts_with("model_") || name.starts_with("model-"))
            })
        })
        .cloned()
        .unwrap_or_default();
    let own_id = number_at(&model, if step { 1 } else { 3 });
    let model_id = if own_id != 0.0 {
        own_id
    } else {
        primary_usage
            .as_ref()
            .map_or(0.0, |usage| number_at(usage, 1))
    };
    let timestamp_ms = if step {
        timestamp(&nested(&data, 8)?).or(timestamp(&nested(&data, 1)?))
    } else {
        timestamp(&nested(&nested(&data, 9)?, 4)?)
    };
    Ok(Some(Metadata {
        model: chosen,
        model_id,
        timestamp_ms,
        usages,
    }))
}

#[derive(Debug, Clone)]
struct Candidate {
    session_id: String,
    timestamp_ms: f64,
    model: String,
    totals: [f64; 5],
    dedupe_key: String,
    model_id: f64,
    model_quality: u8,
    keys: Vec<String>,
    timestamp_quality: u8,
}

struct DatabaseData {
    candidates: Vec<Candidate>,
    models: Vec<(f64, Option<String>)>,
}

/// Why a database read stopped.
enum ReadFailure {
    /// Node's `SqlError` or `AntigravityDatabaseDecodeError`: the path counts as an error.
    Failed,
    HandBack,
}

impl From<SqlFailure> for ReadFailure {
    fn from(failure: SqlFailure) -> Self {
        match failure {
            SqlFailure::Query => ReadFailure::Failed,
            SqlFailure::HandBack => ReadFailure::HandBack,
        }
    }
}

impl From<Invalid> for ReadFailure {
    fn from(_: Invalid) -> Self {
        ReadFailure::Failed
    }
}

fn read_metadata(
    connection: &Connection,
    query: &str,
    step: bool,
) -> Result<Vec<(f64, Metadata)>, ReadFailure> {
    let mut entries = Vec::new();
    for row in query_rows(connection, query, &[])? {
        if step && row[2] == SqlCell::Null {
            continue;
        }
        let Some(idx) = row[1].number() else {
            return Err(ReadFailure::Failed);
        };
        let SqlCell::Blob(blob) = &row[2] else {
            return Err(ReadFailure::Failed);
        };
        let Some(entry) = metadata(blob, step)? else {
            return Err(ReadFailure::HandBack);
        };
        entries.push((idx, entry));
    }
    entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
    Ok(entries)
}

/// `readDatabase`; `Ok(None)` is Node's `null` (not a conversation store).
fn read_database(
    path: &str,
    session_id: &str,
    fallback_timestamp: f64,
) -> Result<Option<DatabaseData>, ReadFailure> {
    let connection = open_read_only(path)?;
    connection
        .execute_batch("BEGIN")
        .map_err(|_| ReadFailure::Failed)?;
    let read = read_database_in(&connection, session_id, fallback_timestamp);
    let _ = connection.execute_batch("ROLLBACK");
    read
}

fn read_database_in(
    connection: &Connection,
    session_id: &str,
    fallback_timestamp: f64,
) -> Result<Option<DatabaseData>, ReadFailure> {
    let tables = table_names(connection)?;
    // Not a conversation store, e.g. agy's conversation_summaries.db index.
    if !tables.contains("gen_metadata") && !tables.contains("steps") {
        return Ok(None);
    }
    let generations = if tables.contains("gen_metadata") {
        read_metadata(
            connection,
            "SELECT rowid AS row_id, idx, data FROM gen_metadata ORDER BY rowid",
            false,
        )?
    } else {
        Vec::new()
    };
    let mut trajectory_timestamp: Option<f64> = None;
    if tables.contains("trajectory_metadata_blob") {
        for row in query_rows(connection, "SELECT data FROM trajectory_metadata_blob", &[])? {
            if trajectory_timestamp.is_some() {
                continue;
            }
            let SqlCell::Blob(blob) = &row[0] else {
                return Err(ReadFailure::Failed);
            };
            trajectory_timestamp = timestamp(&nested(&fields(blob)?, 2)?);
        }
    }
    let steps = if tables.contains("steps") {
        read_metadata(
            connection,
            "SELECT rowid AS row_id, idx, metadata AS data FROM steps ORDER BY rowid",
            true,
        )?
    } else {
        Vec::new()
    };
    let mut models = Vec::new();
    for (_, entry) in generations.iter().chain(&steps) {
        if entry.model_id > 0.0 && is_concrete_model(&entry.model) {
            remember_model(&mut models, entry.model_id, Some(entry.model.clone()));
        }
    }
    let candidates = usage_candidates(
        session_id,
        &generations,
        &steps,
        trajectory_timestamp,
        fallback_timestamp,
    )?;
    Ok(Some(DatabaseData { candidates, models }))
}

/// `usageCandidates`.
fn usage_candidates(
    session_id: &str,
    generations: &[(f64, Metadata)],
    steps: &[(f64, Metadata)],
    trajectory_timestamp: Option<f64>,
    fallback_timestamp: f64,
) -> Result<Vec<Candidate>, Invalid> {
    let mut records = Vec::new();
    let mut generation_models: Vec<(f64, &Metadata)> = Vec::new();
    for (idx, entry) in generations {
        match generation_models.iter_mut().find(|(known, _)| known == idx) {
            Some(slot) => slot.1 = entry,
            None => generation_models.push((*idx, entry)),
        }
    }
    for (source, entries) in [("step", steps), ("generation", generations)] {
        for (index, (idx, entry)) in entries.iter().enumerate() {
            for (usage_index, usage) in entry.usages.iter().enumerate() {
                let own = number_at(usage, 1);
                let model_id = if own != 0.0 { own } else { entry.model_id };
                let generation = if source == "step" {
                    generation_models
                        .iter()
                        .find(|(known, _)| known == idx)
                        .map(|(_, generation)| *generation)
                } else {
                    None
                };
                // A retry can use a different model than its enclosing generation or step.
                let matches =
                    |metadata: &Metadata| model_id == 0.0 || metadata.model_id == model_id;
                let model = if matches(entry) && !entry.model.is_empty() {
                    entry.model.clone()
                } else if let Some(generation) = generation.filter(|generation| matches(generation))
                {
                    generation.model.clone()
                } else {
                    String::new()
                };
                let output = number_at(usage, 3).max(number_at(usage, 9) + number_at(usage, 10));
                let totals = [
                    number_at(usage, 2),
                    number_at(usage, 5),
                    number_at(usage, 4),
                    output,
                    output.min(number_at(usage, 9)),
                ];
                if totals[0] + totals[1] + totals[2] + output == 0.0 {
                    continue;
                }
                let mut keys = Vec::new();
                for key in [11, 12, 7] {
                    let id = text_at(usage, key)?;
                    if !id.is_empty() {
                        keys.push(format!("antigravity:{key}:{id}"));
                    }
                }
                let dedupe_key = keys.first().cloned().unwrap_or_else(|| {
                    format!("antigravity:{session_id}:{source}:{index}:{usage_index}")
                });
                let model_quality = if is_concrete_model(&model) {
                    4
                } else if model.is_empty() {
                    0
                } else {
                    1
                };
                records.push(Candidate {
                    session_id: session_id.to_string(),
                    timestamp_ms: entry
                        .timestamp_ms
                        .or(trajectory_timestamp)
                        .unwrap_or(fallback_timestamp),
                    model,
                    totals,
                    dedupe_key,
                    model_id,
                    model_quality,
                    keys,
                    timestamp_quality: if entry.timestamp_ms.is_some() {
                        2
                    } else if trajectory_timestamp.is_some() {
                        1
                    } else {
                        0
                    },
                });
            }
        }
    }
    Ok(records)
}

struct Group {
    candidate: Candidate,
    parent: usize,
    size: usize,
    owner: usize,
    file_index: usize,
}

struct Groups {
    groups: Vec<Group>,
    identities: HashMap<String, usize>,
}

impl Groups {
    fn find(&mut self, mut index: usize) -> usize {
        let mut root = index;
        while self.groups[root].parent != root {
            root = self.groups[root].parent;
        }
        while index != root {
            let parent = self.groups[index].parent;
            self.groups[index].parent = root;
            index = parent;
        }
        root
    }

    fn merge(&mut self, left: usize, right: usize) -> usize {
        let mut a = self.find(left);
        let mut b = self.find(right);
        if a == b {
            return a;
        }
        if self.groups[a].size < self.groups[b].size {
            std::mem::swap(&mut a, &mut b);
        }
        let (target, source) = (&self.groups[a], &self.groups[b]);
        let first = if target.owner < source.owner {
            target
        } else {
            source
        };
        let best_model = if source.candidate.model_quality == target.candidate.model_quality {
            first
        } else if source.candidate.model_quality > target.candidate.model_quality {
            source
        } else {
            target
        };
        let best_time = if source.candidate.timestamp_quality > target.candidate.timestamp_quality
            || (source.candidate.timestamp_quality == target.candidate.timestamp_quality
                && source.candidate.timestamp_ms < target.candidate.timestamp_ms)
        {
            source
        } else {
            target
        };
        let mut totals = [0.0; 5];
        for (slot, (x, y)) in totals
            .iter_mut()
            .zip(target.candidate.totals.iter().zip(&source.candidate.totals))
        {
            *slot = x.max(*y);
        }
        let merged = Candidate {
            model: best_model.candidate.model.clone(),
            timestamp_ms: best_time.candidate.timestamp_ms,
            totals,
            model_quality: best_model.candidate.model_quality,
            timestamp_quality: best_time.candidate.timestamp_quality,
            ..first.candidate.clone()
        };
        let (owner, file_index) = (first.owner, first.file_index);
        let source_size = source.size;
        let target = &mut self.groups[a];
        // `model_id` and `keys` stay the target's, as Node keeps them.
        target.candidate = Candidate {
            model_id: target.candidate.model_id,
            keys: std::mem::take(&mut target.candidate.keys),
            ..merged
        };
        target.owner = owner;
        target.file_index = file_index;
        target.size += source_size;
        self.groups[b].parent = a;
        a
    }

    fn append(&mut self, candidate: Candidate, file_index: usize) {
        let index = self.groups.len();
        let keys = candidate.keys.clone();
        self.groups.push(Group {
            candidate,
            parent: index,
            size: 1,
            owner: index,
            file_index,
        });
        for key in keys {
            if let Some(&existing) = self.identities.get(&key) {
                self.merge(index, existing);
            }
            self.identities.insert(key, index);
        }
    }
}

/// `readAntigravityUsage` on a cold cache: per database its `root` and records, and the paths
/// that failed. `None` hands back.
pub struct AntigravityRead {
    pub files: Vec<(String, ScanFile)>,
    pub errors: Vec<String>,
}

fn mtime_ms(metadata: &std::fs::Metadata) -> Option<f64> {
    let modified = metadata.modified().ok()?;
    #[allow(clippy::cast_precision_loss)]
    Some(match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_secs() as f64 * 1e3 + f64::from(after.subsec_nanos()) / 1e6,
        Err(before) => {
            let before = before.duration();
            -(before.as_secs() as f64 * 1e3 + f64::from(before.subsec_nanos()) / 1e6)
        }
    })
}

enum EntryKind {
    Link,
    Directory,
    File,
    Other,
    /// The stat failed (Node's `null`).
    Unknown,
}

struct Walk<'a> {
    real_path: &'a dyn Fn(&str) -> Option<String>,
    visited: Vec<String>,
    errors: Vec<String>,
    files: Vec<(String, ScanFile)>,
    pending: Vec<(DatabaseData, usize)>,
    models: Vec<(f64, Option<String>)>,
}

impl Walk<'_> {
    /// `readFile`: `Ok(None)` for an already visited database or Node's `null`.
    fn read_file(&mut self, path: &str) -> Option<Result<Option<DatabaseData>, ()>> {
        if std::fs::canonicalize(path).is_err() {
            return Some(Err(()));
        }
        let canonical = (self.real_path)(path)?;
        if self.visited.contains(&canonical) {
            return Some(Ok(None));
        }
        self.visited.push(canonical);
        let Ok(stat) = std::fs::metadata(path) else {
            return Some(Err(()));
        };
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let session_id = name.strip_suffix(".db").unwrap_or(name);
        match read_database(path, session_id, mtime_ms(&stat)?) {
            Ok(data) => Some(Ok(data)),
            Err(ReadFailure::Failed) => Some(Err(())),
            Err(ReadFailure::HandBack) => None,
        }
    }

    fn walk(&mut self, directory: &str, root: &str) -> Option<()> {
        let mut names = match read_directory(directory)? {
            Ok(Some(names)) => names,
            Ok(None) => return Some(()),
            Err(()) => {
                self.errors.push(directory.to_string());
                return Some(());
            }
        };
        let mut failed = false;
        names.sort_by(|a, b| {
            locale_compare(a, b).unwrap_or_else(|| {
                failed = true;
                Ordering::Equal
            })
        });
        if failed {
            return None;
        }
        for name in names {
            let path = node_join(directory, &name);
            // Like a directory listing's entry types: symlinks are neither files nor directories.
            let kind = if is_symbolic_link(&path) {
                EntryKind::Link
            } else {
                match std::fs::metadata(&path) {
                    Ok(metadata) if metadata.is_dir() => EntryKind::Directory,
                    Ok(metadata) if metadata.is_file() => EntryKind::File,
                    Ok(_) => EntryKind::Other,
                    Err(_) => EntryKind::Unknown,
                }
            };
            match kind {
                EntryKind::Directory => self.walk(&path, root)?,
                EntryKind::File | EntryKind::Unknown if name.ends_with(".db") => {
                    let data = match self.read_file(&path)? {
                        Ok(Some(data)) => data,
                        Ok(None) => continue,
                        Err(()) => {
                            self.errors.push(path);
                            continue;
                        }
                    };
                    for (id, model) in &data.models {
                        remember_model(&mut self.models, *id, model.clone());
                    }
                    let file_index = self.files.len();
                    self.files.push((
                        root.to_string(),
                        ScanFile {
                            path,
                            records: Vec::new(),
                        },
                    ));
                    self.pending.push((data, file_index));
                }
                _ => {}
            }
        }
        Some(())
    }
}

/// See [`AntigravityRead`].
pub fn read_antigravity_usage(
    roots: &[String],
    since_ms: f64,
    real_path: &dyn Fn(&str) -> Option<String>,
) -> Option<AntigravityRead> {
    let mut walk = Walk {
        real_path,
        visited: Vec::new(),
        errors: Vec::new(),
        files: Vec::new(),
        pending: Vec::new(),
        models: Vec::new(),
    };
    for root in roots {
        walk.walk(root, root)?;
    }
    let mut groups = Groups {
        groups: Vec::new(),
        identities: HashMap::new(),
    };
    for (data, file_index) in std::mem::take(&mut walk.pending) {
        for candidate in data.candidates {
            let learned = walk
                .models
                .iter()
                .find(|(id, _)| *id == candidate.model_id)
                .map(|(_, model)| model.clone());
            // A model id two names claim (`null`) has no fallback either.
            let fallback = match &learned {
                Some(None) => None,
                _ => known_model(candidate.model_id),
            };
            let learned = learned.flatten().filter(|model| !model.is_empty());
            let model = if candidate.model_quality == 4 {
                candidate.model.clone()
            } else if let Some(learned) = &learned {
                learned.clone()
            } else if let Some(fallback) = fallback {
                fallback.to_string()
            } else if !candidate.model.is_empty() {
                candidate.model.clone()
            } else if candidate.model_id > 0.0 {
                let id = whole(candidate.model_id)?;
                format!("antigravity-model-{id}")
            } else {
                "antigravity-unknown".to_string()
            };
            let model_quality = if candidate.model_quality == 4 {
                4
            } else if learned.is_some() {
                3
            } else if fallback.is_some() {
                2
            } else {
                candidate.model_quality
            };
            groups.append(
                Candidate {
                    model,
                    model_quality,
                    ..candidate
                },
                file_index,
            );
        }
    }
    for (index, group) in groups.groups.iter().enumerate() {
        if group.parent != index || group.candidate.timestamp_ms < since_ms {
            continue;
        }
        let record = to_record(&group.candidate)?;
        walk.files[group.file_index].1.records.push(record);
    }
    Some(AntigravityRead {
        files: walk.files,
        errors: walk.errors,
    })
}

fn whole(value: f64) -> Option<u64> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (value.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&value)).then_some(value as u64)
}

/// The `UsageRecord` of a group, with `withRateModel`.
fn to_record(candidate: &Candidate) -> Option<UsageRecord> {
    let [uncached, cached, creation, output, reasoning] = candidate.totals;
    let rate_model = antigravity_rate_model(&candidate.model);
    let timestamp = candidate.timestamp_ms;
    #[allow(clippy::cast_possible_truncation)]
    let timestamp_ms = (timestamp.fract() == 0.0 && timestamp.abs() <= MAX_SAFE_INTEGER)
        .then_some(timestamp as i64)?;
    Some(UsageRecord {
        provider: "antigravity".to_string(),
        timestamp_ms,
        model: candidate.model.clone(),
        rate_model: (rate_model != candidate.model).then_some(rate_model),
        session_id: candidate.session_id.clone(),
        totals: UsageTokenTotals {
            uncached_input_tokens: whole(uncached)?,
            cached_input_tokens: whole(cached)?,
            cache_creation_tokens: whole(creation)?,
            output_tokens: whole(output)?,
            reasoning_tokens: whole(reasoning)?,
        },
        cache_creation_1h_tokens: None,
        reported_cost_usd: None,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: Some(candidate.dedupe_key.clone()),
    })
}

/// `resolveAntigravityInstanceDirectories(stateDir, instanceId).profile`.
pub fn antigravity_profile_dir(state_dir: &str, instance_id: &str) -> Option<String> {
    let key = hex::encode(Sha256::digest(instance_id.as_bytes()));
    let providers = crate::usage_transcript::resolve_under(state_dir, "providers")?;
    let antigravity = crate::usage_transcript::resolve_under(&providers, "antigravity")?;
    crate::usage_transcript::resolve_under(&antigravity, &key)
}

/// One Antigravity instance: its id and merged environment.
pub struct AntigravityInstance<'a> {
    pub instance_id: &'a str,
    pub environment: &'a dyn Fn(&str) -> Option<String>,
}

/// `AntigravityUsage.scan` (cold). `None` hands back.
pub fn antigravity_sources(
    instances: &[AntigravityInstance<'_>],
    home_directory: &str,
    state_dir: &str,
    window_start_ms: i64,
    real_path: &dyn Fn(&str) -> Option<String>,
) -> Option<Vec<ScanSource>> {
    let mut roots: Vec<String> = Vec::new();
    for instance in instances {
        let configured: Vec<String> = (instance.environment)("ANTIGRAVITY_DATA_DIR")
            .map(|value| {
                value
                    .split(',')
                    .map(|root| root.trim_matches(is_js_space).to_string())
                    .filter(|root| !root.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let candidates = if configured.is_empty() {
            let gemini = crate::usage_transcript::resolve_under(home_directory, ".gemini")?;
            let mut defaults = Vec::new();
            for name in [
                "antigravity",
                "antigravity-cli",
                "antigravity-ide",
                "antigravity-backup",
            ] {
                defaults.push(crate::usage_transcript::resolve_under(&gemini, name)?);
            }
            defaults.push(crate::usage_transcript::resolve_under(
                &crate::usage_transcript::resolve_under(home_directory, ".config")?,
                "antigravity",
            )?);
            defaults
        } else {
            configured
        };
        let mut canonical: Vec<String> = Vec::new();
        for root in candidates {
            let resolved = crate::usage_transcript::resolve_plain(
                &ortres_paths::expand_home_path(&root, home_directory),
            )?;
            let real = real_path(&resolved)?;
            if !canonical.contains(&real) {
                canonical.push(real);
            }
        }
        roots.extend(canonical);
    }
    for instance in instances {
        let profile = antigravity_profile_dir(state_dir, instance.instance_id)?;
        roots.push(crate::usage_transcript::resolve_under(
            &profile,
            "antigravity-acp",
        )?);
    }
    let mut conversation_dirs: Vec<String> = Vec::new();
    for root in roots {
        let resolved_root = real_path(&root)?;
        let nested = crate::usage_transcript::resolve_under(&resolved_root, "conversations")?;
        let dir = if std::fs::metadata(&nested).is_ok() {
            nested
        } else {
            resolved_root
        };
        let dir = real_path(&dir)?;
        if !conversation_dirs.contains(&dir) {
            conversation_dirs.push(dir);
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let read = read_antigravity_usage(&conversation_dirs, window_start_ms as f64, real_path)?;
    let separator = if cfg!(windows) { '\\' } else { '/' };
    Some(
        conversation_dirs
            .into_iter()
            .map(|dir| {
                let exists = std::fs::metadata(&dir).is_ok();
                let prefix = format!("{dir}{separator}");
                let failed = read
                    .errors
                    .iter()
                    .any(|error| *error == dir || error.starts_with(&prefix));
                ScanSource {
                    files: (exists || failed).then(|| {
                        read.files
                            .iter()
                            .filter(|(root, _)| *root == dir)
                            .map(|(_, file)| file.clone())
                            .collect()
                    }),
                    status: if failed { "partial" } else { "ok" },
                    message: failed
                        .then(|| "Some Antigravity history could not be read.".to_string()),
                    dir,
                }
            })
            .collect(),
    )
}
