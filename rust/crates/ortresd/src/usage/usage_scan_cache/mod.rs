//! `apps/server/src/usage/usageScanCache.ts`: the on-disk scan cache (`<stateDir>` +
//! [`SCAN_CACHE_FILE_NAME`]) that lets a warm `UsageService` skip unchanged transcripts.
//!
//! [`make_scan_cache_writer`] encodes a [`ScanCache`] exactly as Node writes it (interned
//! model/session tables, encoded after the files so entries added while writing keep their
//! indexes). [`decode_scan_cache`] reads a document back, rejecting whole corrupt entries
//! and resetting positions or sizes where the cache version predates the records' meaning,
//! as Node does. [`prune_scan_cache`] drops entries past the retention cutoff.
//!
//! Numbers Node holds as doubles but Rust records hold as integers (token totals, timestamps)
//! must be whole and in range here; an entry carrying anything else is rejected whole, which
//! costs the cold re-parse Node documents for corrupt entries.
#![allow(dead_code)]

use crate::usage_claude::CLAUDE_SYNTHETIC_MODEL;
use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::{UsageRecord, merge_usage_copies};
use crate::usage_transcript::GUARD_LENGTH;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};

/// `USAGE_SCAN_CACHE_VERSION`.
pub const USAGE_SCAN_CACHE_VERSION: u64 = 17;
/// `SPEED_COMPATIBLE_SINCE_VERSION`.
const SPEED_COMPATIBLE_SINCE_VERSION: f64 = 4.0;

/// `SCAN_CACHE_FILE_NAME`.
pub const SCAN_CACHE_FILE_NAME: &str = "usage-scan-cache-v17.json";
/// `LEGACY_SCAN_CACHE_FILE_NAMES`.
pub const LEGACY_SCAN_CACHE_FILE_NAMES: [&str; 13] = [
    "usage-scan-cache-v16.json",
    "usage-scan-cache-v15.json",
    "usage-scan-cache-v14.json",
    "usage-scan-cache-v13.json",
    "usage-scan-cache-v12.json",
    "usage-scan-cache-v11.json",
    "usage-scan-cache-v10.json",
    "usage-scan-cache-v9.json",
    "usage-scan-cache-v8.json",
    "usage-scan-cache-v7.json",
    "usage-scan-cache-v6.json",
    "usage-scan-cache-v5.json",
    "usage-scan-cache.json",
];

/// `SPEEDS`: a record's speed as its index here.
const SPEEDS: [UsageSpeed; 3] = [
    UsageSpeed::Standard,
    UsageSpeed::Fast,
    UsageSpeed::Ultrafast,
];

fn speed_index(speed: UsageSpeed) -> u64 {
    SPEEDS
        .iter()
        .position(|candidate| *candidate == speed)
        .map_or(0, |index| index as u64)
}

/// `TranscriptParsePosition`, with `state` (`cs` in the file) as the saved JSON value.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptParsePosition {
    pub resume_offset: u64,
    pub guard_length: u64,
    pub guard_hash: f64,
    pub state: Value,
}

/// `CachedFile`.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedFile {
    pub size: i64,
    pub mtime_ms: f64,
    pub provider: String,
    pub records: Vec<UsageRecord>,
    /// Unterminated tail records stay separate because incremental parsing rereads them.
    pub tail_records: Vec<UsageRecord>,
    /// Whole-file timestamps, including diagnostics from the tentative tail.
    pub malformed_records: Vec<f64>,
    pub position: TranscriptParsePosition,
}

/// `ScanCache`: path to cached file, in the order Node's `Map` yields them.
pub type ScanCache = Vec<(String, CachedFile)>;

/// `InternTables`.
struct InternTables {
    models: Vec<String>,
    sessions: Vec<String>,
    model_index: HashMap<String, u64>,
    session_index: HashMap<String, u64>,
}

fn make_intern_tables() -> InternTables {
    InternTables {
        models: Vec::new(),
        sessions: Vec::new(),
        model_index: HashMap::new(),
        session_index: HashMap::new(),
    }
}

/// `intern`.
fn intern(table: &mut Vec<String>, index: &mut HashMap<String, u64>, value: &str) -> u64 {
    if let Some(existing) = index.get(value) {
        return *existing;
    }
    let next = table.len() as u64;
    table.push(value.to_string());
    index.insert(value.to_string(), next);
    next
}

/// `serializeFile`, with its inner `serializeRecord`.
fn serialize_file(entry: &CachedFile, tables: &mut InternTables) -> Value {
    fn serialize_record(record: &UsageRecord, tables: &mut InternTables) -> Value {
        let model = intern(&mut tables.models, &mut tables.model_index, &record.model);
        let session = intern(
            &mut tables.sessions,
            &mut tables.session_index,
            &record.session_id,
        );
        let rate_model = record
            .rate_model
            .as_ref()
            .map(|rate_model| intern(&mut tables.models, &mut tables.model_index, rate_model));
        let mut row = vec![
            json!(record.timestamp_ms),
            json!(model),
            json!(session),
            json!(record.totals.uncached_input_tokens),
            json!(record.totals.cached_input_tokens),
            json!(record.totals.cache_creation_tokens),
            json!(record.totals.output_tokens),
            json!(record.totals.reasoning_tokens),
            json!(record.dedupe_key),
            json!(record.reported_cost_usd),
            json!(speed_index(record.speed)),
            json!(rate_model),
        ];
        if let Some(cache_creation_1h_tokens) = record.cache_creation_1h_tokens {
            row.push(json!(record.unresolved_service_tier_turn_id));
            row.push(json!(cache_creation_1h_tokens));
        } else if let Some(turn_id) = &record.unresolved_service_tier_turn_id {
            row.push(json!(turn_id));
        }
        Value::Array(row)
    }
    let records: Vec<Value> = entry
        .records
        .iter()
        .map(|record| serialize_record(record, tables))
        .collect();
    let tail_records: Vec<Value> = entry
        .tail_records
        .iter()
        .map(|record| serialize_record(record, tables))
        .collect();
    let mut file = Map::new();
    file.insert("s".into(), json!(entry.size));
    file.insert("m".into(), json!(entry.mtime_ms));
    file.insert("p".into(), json!(entry.provider));
    file.insert("r".into(), Value::Array(records));
    file.insert("t".into(), Value::Array(tail_records));
    file.insert("mr".into(), json!(entry.malformed_records.len()));
    if !entry.malformed_records.is_empty() {
        file.insert("mt".into(), json!(entry.malformed_records));
    }
    file.insert("o".into(), json!(entry.position.resume_offset));
    file.insert("gl".into(), json!(entry.position.guard_length));
    file.insert("gh".into(), json!(entry.position.guard_hash));
    file.insert("cs".into(), entry.position.state.clone());
    Value::Object(file)
}

/// `makeScanCacheWriter`: Node yields the document in pieces so large caches never become
/// one string; this port joins the same pieces into one string at encode time. Growing
/// intern tables preserve indexes, retaining unused strings until restart.
pub struct ScanCacheWriter {
    tables: InternTables,
}

/// `makeScanCacheWriter`.
pub fn make_scan_cache_writer() -> ScanCacheWriter {
    ScanCacheWriter {
        tables: make_intern_tables(),
    }
}

impl ScanCacheWriter {
    /// The writer's `encode`: files first, then the tail (`extra` under `version`, `models`,
    /// `sessions`), encoded after the files because they may add to the intern tables.
    pub fn encode(&mut self, cache: &ScanCache, extra: &Map<String, Value>) -> String {
        self.encode_entries(
            cache.iter().map(|(path, entry)| (path.as_str(), entry)),
            extra,
        )
    }

    /// [`ScanCacheWriter::encode`] over entries held elsewhere.
    pub fn encode_entries<'a>(
        &mut self,
        cache: impl IntoIterator<Item = (&'a str, &'a CachedFile)>,
        extra: &Map<String, Value>,
    ) -> String {
        let mut out = String::from("{\"files\":{");
        for (index, (path, entry)) in cache.into_iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&serde_json::to_string(path).unwrap_or_else(|_| "null".into()));
            out.push(':');
            let serialized = serialize_file(entry, &mut self.tables);
            out.push_str(&serde_json::to_string(&serialized).unwrap_or_else(|_| "null".into()));
        }
        let mut tail = extra.clone();
        tail.insert("version".into(), json!(USAGE_SCAN_CACHE_VERSION));
        tail.insert("models".into(), json!(self.tables.models));
        tail.insert("sessions".into(), json!(self.tables.sessions));
        let tail = serde_json::to_string(&Value::Object(tail)).unwrap_or_else(|_| "{}".into());
        out.push_str("},");
        out.push_str(&tail[1..]);
        out
    }
}

/// A finite JSON number, as Node's `typeof value === "number"` reads it.
fn finite_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

/// A token total `UsageRecord` holds: a whole, non-negative number.
fn token_total(value: Option<&Value>) -> Option<u64> {
    let number = finite_number(value)?;
    if number.fract() != 0.0 || number < 0.0 || number > u64::MAX as f64 {
        return None;
    }
    #[allow(clippy::cast_sign_loss)]
    let count = number as u64;
    Some(count)
}

/// A `timestampMs` `UsageRecord` holds: a whole number in `i64` range.
fn timestamp(value: Option<&Value>) -> Option<i64> {
    let number = finite_number(value)?;
    if number.fract() != 0.0 || number < i64::MIN as f64 || number > i64::MAX as f64 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let timestamp = number as i64;
    Some(timestamp)
}

/// `models[modelIndex]` / `SPEEDS[speedIndex]`: a whole, in-range index or `None`.
fn table_index(value: Option<&Value>) -> Option<usize> {
    let number = finite_number(value)?;
    if number.fract() != 0.0 || number < 0.0 {
        return None;
    }
    #[allow(clippy::cast_sign_loss)]
    let index = number as u64;
    usize::try_from(index).ok()
}

/// A safe non-negative integer (`Number.isSafeInteger` and `>= 0`).
fn safe_non_negative(value: Option<&Value>) -> Option<u64> {
    let number = finite_number(value)?;
    if number.fract() != 0.0 || number < 0.0 || number > 9_007_199_254_740_991.0 {
        return None;
    }
    #[allow(clippy::cast_sign_loss)]
    let count = number as u64;
    Some(count)
}

/// `decodeScanCache`'s `formats`: per provider, `Some(validate)` when its format carries
/// scan state (`format.state.schema`), `None` for a stateless format.
pub type ScanCacheFormats = BTreeMap<String, Option<fn(&Value) -> bool>>;

/// `decodeScanCache`.
pub fn decode_scan_cache(document: &Value, formats: &ScanCacheFormats) -> ScanCache {
    let mut cache: ScanCache = Vec::new();
    let Some(root) = document.as_object() else {
        return cache;
    };
    let Some(version) = finite_number(root.get("version")) else {
        return cache;
    };
    if version < SPEED_COMPATIBLE_SINCE_VERSION || version > USAGE_SCAN_CACHE_VERSION as f64 {
        return cache;
    }
    let (Some(models_raw), Some(sessions_raw)) = (root.get("models"), root.get("sessions")) else {
        return cache;
    };
    let (Some(models_arr), Some(sessions_arr)) = (models_raw.as_array(), sessions_raw.as_array())
    else {
        return cache;
    };
    let Some(files) = root.get("files").and_then(Value::as_object) else {
        return cache;
    };
    if !models_arr.iter().all(Value::is_string) || !sessions_arr.iter().all(Value::is_string) {
        return cache;
    }
    let models: Vec<&str> = models_arr.iter().filter_map(Value::as_str).collect();
    let sessions: Vec<&str> = sessions_arr.iter().filter_map(Value::as_str).collect();

    // Reject entire corrupt entries; partial survivors would appear warm and hide usage
    // until the file changes.
    let decode_records = |rows: &[Value], provider: &str| -> Option<Vec<UsageRecord>> {
        let mut records = Vec::new();
        for row in rows {
            let row_arr = row.as_array()?;
            if row_arr.len() < 11 {
                return None;
            }
            let at = |index: usize| row_arr.get(index);
            let speed = table_index(at(10)).and_then(|index| SPEEDS.get(index).copied());
            let model = table_index(at(1)).and_then(|index| models.get(index).copied());
            // `rateModelIndex`: absent or null carries no rate model; anything else must name one.
            let rate_model = match at(11) {
                None | Some(Value::Null) => None,
                Some(index) => Some(table_index(Some(index)).and_then(|i| models.get(i).copied())?),
            };
            let unresolved = match at(12) {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.clone()),
                Some(_) => return None,
            };
            let cache_creation_1h = match at(13) {
                None => 0.0,
                Some(value) => finite_number(Some(value))?,
            };
            let (
                Some(timestamp_ms),
                Some(uncached),
                Some(cached),
                Some(cache_creation),
                Some(output),
                Some(reasoning),
                Some(speed),
                Some(model),
            ) = (
                timestamp(at(0)),
                token_total(at(3)),
                token_total(at(4)),
                token_total(at(5)),
                token_total(at(6)),
                token_total(at(7)),
                speed,
                model,
            )
            else {
                return None;
            };

            // Unchanged and deleted transcripts may only exist in the cache, so the
            // parser cannot remove their previously saved local placeholders.
            if provider == "claude" && model == CLAUDE_SYNTHETIC_MODEL {
                continue;
            }

            let session_id = table_index(at(2))
                .and_then(|index| sessions.get(index).copied())
                .unwrap_or("")
                .to_string();
            let dedupe_key = match at(8) {
                Some(Value::String(key)) => {
                    // Saved copies of moved transcripts must still match the re-parsed v17 key.
                    if provider == "grok"
                        && version < 17.0
                        && key.ends_with(model)
                        && !key.ends_with(&format!(":{timestamp_ms}:{model}"))
                    {
                        let head = &key[..key.len() - model.len()];
                        Some(format!("{head}{timestamp_ms}:{model}"))
                    } else {
                        Some(key.clone())
                    }
                }
                _ => None,
            };
            if cache_creation_1h > 0.0 && token_total(at(13)).is_none() {
                return None;
            }
            records.push(UsageRecord {
                provider: provider.to_string(),
                timestamp_ms,
                model: model.to_string(),
                rate_model: rate_model.map(str::to_string),
                session_id,
                totals: UsageTokenTotals {
                    uncached_input_tokens: uncached,
                    cached_input_tokens: cached,
                    cache_creation_tokens: cache_creation,
                    output_tokens: output,
                    reasoning_tokens: reasoning,
                },
                cache_creation_1h_tokens: (cache_creation_1h > 0.0)
                    .then(|| token_total(at(13)))
                    .flatten(),
                reported_cost_usd: at(9)
                    .and_then(Value::as_f64)
                    .filter(|cost| cost.is_finite()),
                speed,
                unresolved_service_tier_turn_id: (version >= 7.0).then_some(unresolved).flatten(),
                dedupe_key,
            });
        }
        Some(records)
    };

    for (path, raw) in files {
        let Some(entry) = raw.as_object() else {
            continue;
        };
        let (Some(size), Some(mtime_ms)) =
            (finite_number(entry.get("s")), finite_number(entry.get("m")))
        else {
            continue;
        };
        let Some(provider) = entry.get("p").and_then(Value::as_str) else {
            continue;
        };
        let Some(has_state) = formats.get(provider) else {
            continue;
        };
        let (Some(records_raw), Some(tail_raw)) = (
            entry.get("r").and_then(Value::as_array),
            entry.get("t").and_then(Value::as_array),
        ) else {
            continue;
        };
        let malformed_count = match entry.get("mr") {
            None => 0,
            Some(_) => {
                let Some(count) = safe_non_negative(entry.get("mr")) else {
                    continue;
                };
                count
            }
        };
        let malformed_records: Option<Vec<f64>> = match entry.get("mt") {
            Some(Value::Array(items)) if items.len() as u64 == malformed_count => {
                let mut dates = Vec::with_capacity(items.len());
                let mut valid = true;
                for item in items {
                    match finite_number(Some(item)) {
                        Some(date) => dates.push(date),
                        None => {
                            valid = false;
                            break;
                        }
                    }
                }
                if valid {
                    Some(dates)
                } else {
                    continue;
                }
            }
            Some(_) => continue,
            None if malformed_count == 0 => Some(Vec::new()),
            None => None,
        };
        // A count saved without dates cannot be limited to a window, so the file re-parses whole.
        let undated = malformed_records.is_none();
        // Position fields feed byte offsets and a Buffer allocation in the reader, so anything
        // outside their real ranges must reject the entry.
        let (Some(resume_offset), Some(guard_length), Some(guard_hash)) = (
            safe_non_negative(entry.get("o")),
            safe_non_negative(entry.get("gl")),
            finite_number(entry.get("gh")),
        ) else {
            continue;
        };
        if resume_offset == 0 && entry.get("o").is_none() {
            continue;
        }
        if guard_length > GUARD_LENGTH || guard_length > resume_offset {
            continue;
        }
        // Keep history for deleted rollouts, but re-parse incompatible reducer state.
        let legacy = (provider == "claude" && version < 13.0)
            || (provider == "grok" && version < 17.0)
            || (has_state.is_some()
                && (version < 6.0
                    || (provider == "codex"
                        && (version < 14.0 || (version < 15.0 && malformed_count > 0)))));
        // A corrupt state disqualifies the entry (`makeStateValidators`): `null`, or a state
        // the format's schema accepts. A missing `cs` is neither.
        let state = entry.get("cs").cloned().unwrap_or(Value::Null);
        let state_valid = entry.get("cs").is_some_and(|saved| {
            saved.is_null() || has_state.is_some_and(|validate| validate(saved))
        });
        if !legacy && !state_valid {
            continue;
        }
        // Before v16 a Codex baseline can lack the time of its latest move; a grown file
        // re-parses whole instead of resuming.
        let resumable = !legacy && !undated && !(provider == "codex" && version < 16.0);

        let (Some(records), Some(tail_records)) = (
            decode_records(records_raw, provider),
            decode_records(tail_raw, provider),
        ) else {
            continue;
        };

        cache.push((
            path.clone(),
            CachedFile {
                size: if legacy || undated { -1 } else { size as i64 },
                mtime_ms,
                provider: provider.to_string(),
                records,
                tail_records,
                malformed_records: malformed_records.unwrap_or_default(),
                position: if resumable {
                    TranscriptParsePosition {
                        resume_offset,
                        guard_length,
                        guard_hash,
                        state,
                    }
                } else {
                    TranscriptParsePosition {
                        resume_offset: 0,
                        guard_length: 0,
                        guard_hash: 0.0,
                        state: Value::Null,
                    }
                },
            },
        ));
    }

    cache
}

/// `pruneScanCache`.
pub fn prune_scan_cache(cache: &mut ScanCache, retention_cutoff_ms: f64) -> usize {
    let before = cache.len();
    cache.retain(|(_, entry)| entry.mtime_ms >= retention_cutoff_ms);
    before - cache.len()
}

/// `dedupeWithinFile`: copies sharing a dedupe key merge into the first; records without a
/// key always pass (an unterminated tail can still change, so the aggregator merges it per scan).
pub fn dedupe_within_file(records: &[UsageRecord]) -> Vec<UsageRecord> {
    let mut kept: Vec<UsageRecord> = Vec::with_capacity(records.len());
    let mut first_index: HashMap<String, usize> = HashMap::new();
    for record in records {
        if let Some(key) = &record.dedupe_key {
            if let Some(&index) = first_index.get(key) {
                if let Some(held) = kept.get_mut(index) {
                    *held = merge_usage_copies(held, record);
                }
                continue;
            }
            first_index.insert(key.clone(), kept.len());
        }
        kept.push(record.clone());
    }
    kept
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::cast_sign_loss
)]
mod tests {
    use super::*;
    use crate::usage_codex::{CodexScanState, CodexTokenUsage};
    use pretty_assertions::assert_eq;

    fn codex_state_valid(value: &Value) -> bool {
        matches!(CodexScanState::decode(value), Some(Some(_)))
    }

    fn pi_state_valid(value: &Value) -> bool {
        value.get("sessionId").is_some_and(Value::is_string)
    }

    /// `TEST_FORMAT_MAP`: Claude, Grok and Muse are stateless; Codex and Pi carry state.
    fn test_formats() -> ScanCacheFormats {
        BTreeMap::from([
            ("claude".to_string(), None),
            (
                "codex".to_string(),
                Some(codex_state_valid as fn(&Value) -> bool),
            ),
            ("grok".to_string(), None),
            ("muse".to_string(), None),
            ("pi".to_string(), Some(pi_state_valid as fn(&Value) -> bool)),
        ])
    }

    fn record() -> UsageRecord {
        UsageRecord {
            provider: "claude".into(),
            timestamp_ms: 1_786_000_000_000,
            model: "claude-fable-5".into(),
            rate_model: None,
            session_id: "session-a".into(),
            totals: UsageTokenTotals {
                uncached_input_tokens: 2,
                cached_input_tokens: 1000,
                cache_creation_tokens: 10,
                output_tokens: 50,
                reasoning_tokens: 0,
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: Some("msg_1:".into()),
        }
    }

    fn record_with(mut record: UsageRecord, provider: &str, model: &str) -> UsageRecord {
        record.provider = provider.into();
        record.model = model.into();
        record
    }

    fn position() -> TranscriptParsePosition {
        TranscriptParsePosition {
            resume_offset: 120,
            guard_length: 64,
            guard_hash: f64::from(0xdead_beef_u32),
            state: Value::Null,
        }
    }

    fn zeroed_position() -> TranscriptParsePosition {
        TranscriptParsePosition {
            resume_offset: 0,
            guard_length: 0,
            guard_hash: 0.0,
            state: Value::Null,
        }
    }

    fn reset(mut entry: CachedFile) -> CachedFile {
        entry.size = -1;
        entry.position = zeroed_position();
        entry
    }

    fn cache_with(entries: Vec<(&str, f64, Vec<UsageRecord>)>) -> ScanCache {
        entries
            .into_iter()
            .map(|(path, mtime_ms, records)| {
                let size = (records.len() * 10) as i64;
                (
                    path.to_string(),
                    CachedFile {
                        size,
                        mtime_ms,
                        provider: "claude".into(),
                        records,
                        tail_records: Vec::new(),
                        malformed_records: Vec::new(),
                        position: position(),
                    },
                )
            })
            .collect()
    }

    fn get<'a>(cache: &'a ScanCache, path: &str) -> Option<&'a CachedFile> {
        cache
            .iter()
            .find(|(found, _)| found == path)
            .map(|(_, entry)| entry)
    }

    fn set(cache: &mut ScanCache, path: &str, entry: CachedFile) {
        if let Some(slot) = cache.iter_mut().find(|(found, _)| found == path) {
            slot.1 = entry;
        } else {
            cache.push((path.to_string(), entry));
        }
    }

    fn encode(cache: &ScanCache, extra: &Map<String, Value>) -> Value {
        let text = make_scan_cache_writer().encode(cache, extra);
        serde_json::from_str(&text).unwrap()
    }

    fn round_trip(cache: &ScanCache) -> ScanCache {
        decode_scan_cache(&encode(cache, &Map::new()), &test_formats())
    }

    fn codex_state() -> CodexScanState {
        CodexScanState {
            model: "gpt-6-astra".into(),
            session_id: "session-c".into(),
            model_provider: "openai".into(),
            turn_id: "native-turn".into(),
            saw_session_meta: true,
            ..CodexScanState::default()
        }
    }

    #[test]
    fn restores_cached_history_unchanged_except_claude_placeholders() {
        let mut second = record();
        second.dedupe_key = Some("msg_2:".into());
        second.model = "claude-opus-5-5".into();
        second.speed = UsageSpeed::Fast;
        second.cache_creation_1h_tokens = Some(8);
        let mut claude_b = record_with(record(), "claude", "claude-fable-5");
        claude_b.session_id = "session-b".into();
        claude_b.reported_cost_usd = Some(1.5);
        claude_b.totals = UsageTokenTotals::default();
        let mut grok_record = record_with(record(), "grok", "grok-4.5-build");
        grok_record.dedupe_key = Some("s:p:grok-4.5-build".into());
        let mut grok_synthetic = record_with(record(), "grok", "<synthetic>");
        grok_synthetic.dedupe_key = Some("s:p:<synthetic>".into());
        let mut grok_tail = record_with(record(), "grok", "<synthetic>");
        grok_tail.dedupe_key = None;
        let grok = CachedFile {
            size: 40,
            mtime_ms: 300.0,
            provider: "grok".into(),
            records: vec![grok_record, grok_synthetic],
            tail_records: vec![grok_tail],
            malformed_records: vec![1.0, 2.0],
            position: TranscriptParsePosition {
                resume_offset: 30,
                guard_length: 30,
                guard_hash: 123.0,
                state: Value::Null,
            },
        };
        let mut codex_fast = record_with(record(), "codex", "gpt-6-astra");
        codex_fast.rate_model = Some("gpt-6".into());
        codex_fast.dedupe_key = None;
        codex_fast.speed = UsageSpeed::Ultrafast;
        let mut pending = record_with(record(), "codex", "gpt-6-astra");
        pending.session_id = "session-c".into();
        pending.dedupe_key = None;
        pending.unresolved_service_tier_turn_id = Some("native-turn".into());
        let mut pending_tail = pending.clone();
        pending_tail.unresolved_service_tier_turn_id = Some("native-tail".into());
        let codex = CachedFile {
            size: 80,
            mtime_ms: 400.0,
            provider: "codex".into(),
            records: vec![codex_fast, pending],
            tail_records: vec![pending_tail],
            malformed_records: vec![1.0, 2.0, 3.0],
            position: TranscriptParsePosition {
                state: codex_state().encode(),
                ..position()
            },
        };
        let mut tail_record = record();
        tail_record.dedupe_key = Some("msg_tail:".into());
        let mut original = cache_with(vec![
            ("/a.jsonl", 100.0, vec![record(), second]),
            ("/b.jsonl", 200.0, vec![claude_b]),
        ]);
        set(&mut original, "/grok.jsonl", grok);
        set(&mut original, "/codex.jsonl", codex);
        let claude_a = get(&original, "/a.jsonl").unwrap().clone();
        set(
            &mut original,
            "/a.jsonl",
            CachedFile {
                tail_records: vec![tail_record],
                ..claude_a.clone()
            },
        );
        // The cache as Node saved it also holds Claude's local placeholders.
        let mut synthetic = record();
        synthetic.model = "<synthetic>".into();
        let mut synthetic_tail = record();
        synthetic_tail.model = "<synthetic>".into();
        synthetic_tail.dedupe_key = Some("msg_tail:".into());
        let mut cached = original.clone();
        let claude_cached = get(&cached, "/a.jsonl").unwrap().clone();
        let mut cached_records = claude_cached.records.clone();
        cached_records.push(synthetic);
        let mut cached_tail = claude_cached.tail_records.clone();
        cached_tail.push(synthetic_tail);
        set(
            &mut cached,
            "/a.jsonl",
            CachedFile {
                records: cached_records,
                tail_records: cached_tail,
                ..claude_cached
            },
        );

        let restored = decode_scan_cache(&encode(&cached, &Map::new()), &test_formats());
        assert_eq!(restored.len(), 4);
        assert_eq!(restored, original);

        // A count saved without dates re-parses whole.
        let mut encoded = encode(&original, &Map::new());
        encoded["files"]["/codex.jsonl"]
            .as_object_mut()
            .unwrap()
            .remove("mt");
        let reparsed = decode_scan_cache(&encoded, &test_formats());
        let reparsed_codex = get(&reparsed, "/codex.jsonl").unwrap().clone();
        let original_codex = get(&original, "/codex.jsonl").unwrap();
        assert_eq!(reparsed_codex.size, -1);
        assert_eq!(reparsed_codex.position.resume_offset, 0);
        assert_eq!(reparsed_codex.records, original_codex.records);
        assert_eq!(reparsed_codex.malformed_records, Vec::<f64>::new());
    }

    #[test]
    fn retains_history_per_version_but_invalidates_obsolete_state() {
        for version in [5_u64, 6, 7, 8, 10, 11, 12, 13] {
            let mut gone_record = record();
            gone_record.speed = UsageSpeed::Fast;
            let mut original = cache_with(vec![("/gone.jsonl", 100.0, vec![gone_record])]);
            let gone = get(&original, "/gone.jsonl").unwrap().clone();
            let codex_state_json = if version >= 6 {
                let mut state = codex_state();
                state.speed = UsageSpeed::Fast;
                state.session_id = "session-a".into();
                state.encode()
            } else {
                json!({
                    "model": "gpt-6-astra",
                    "speed": "fast",
                    "sessionId": "session-a",
                    "lastUsageSignature": null,
                    "sawSessionMeta": true,
                    "suppressingForkCopies": false,
                    "forkCopyAnchorMs": 0,
                })
            };
            let mut codex_record = record_with(record(), "codex", "claude-fable-5");
            codex_record.speed = UsageSpeed::Fast;
            codex_record.dedupe_key = None;
            let gone_codex = CachedFile {
                provider: "codex".into(),
                malformed_records: vec![1.0],
                records: vec![codex_record],
                position: TranscriptParsePosition {
                    state: codex_state_json,
                    ..position()
                },
                ..gone.clone()
            };
            set(&mut original, "/gone-codex.jsonl", gone_codex);
            let pi_record = record_with(record(), "pi", "anthropic/claude-fable-5");
            let gone_pi = CachedFile {
                size: 256,
                provider: "pi".into(),
                records: vec![pi_record],
                malformed_records: vec![1.0, 2.0, 3.0],
                position: TranscriptParsePosition {
                    state: json!({ "sessionId": "session-a" }),
                    ..position()
                },
                ..gone.clone()
            };
            set(&mut original, "/gone-pi.jsonl", gone_pi);
            let clean_codex = CachedFile {
                malformed_records: Vec::new(),
                ..get(&original, "/gone-codex.jsonl").unwrap().clone()
            };
            set(&mut original, "/clean-codex.jsonl", clean_codex.clone());

            let mut encoded = encode(&original, &Map::new());
            let entry = encoded["files"]["/gone.jsonl"].clone();
            let stripped = json!({
                "s": entry["s"],
                "m": entry["m"],
                "p": entry["p"],
                "r": entry["r"],
                "t": entry["t"],
                "o": entry["o"],
                "gl": entry["gl"],
                "gh": entry["gh"],
                "cs": entry["cs"],
            });
            encoded["version"] = json!(version);
            encoded["files"]["/gone.jsonl"] = stripped;
            let legacy = serde_json::from_str::<Value>(&encoded.to_string()).unwrap();
            let restored = decode_scan_cache(&legacy, &test_formats());

            let expected_gone = if version >= 13 {
                get(&original, "/gone.jsonl").unwrap().clone()
            } else {
                reset(get(&original, "/gone.jsonl").unwrap().clone())
            };
            assert_eq!(
                get(&restored, "/gone.jsonl"),
                Some(&expected_gone),
                "v{version}"
            );
            assert_eq!(
                get(&restored, "/gone-codex.jsonl"),
                Some(&reset(get(&original, "/gone-codex.jsonl").unwrap().clone())),
                "v{version} codex"
            );
            assert_eq!(
                get(&restored, "/clean-codex.jsonl"),
                Some(&reset(clean_codex.clone())),
                "v{version} clean codex"
            );
            let expected_pi = if version >= 6 {
                get(&original, "/gone-pi.jsonl").unwrap().clone()
            } else {
                reset(get(&original, "/gone-pi.jsonl").unwrap().clone())
            };
            assert_eq!(
                get(&restored, "/gone-pi.jsonl"),
                Some(&expected_pi),
                "v{version} pi"
            );
        }
    }

    #[test]
    fn reparses_v14_codex_that_skipped_and_restarts_clean_when_grown() {
        let codex = |malformed_records: Vec<f64>| CachedFile {
            size: 10,
            mtime_ms: 100.0,
            provider: "codex".into(),
            records: {
                let mut entry = record_with(record(), "codex", "gpt-6-astra");
                entry.dedupe_key = None;
                vec![entry]
            },
            tail_records: Vec::new(),
            malformed_records,
            position: TranscriptParsePosition {
                state: CodexScanState {
                    model: "gpt-6-astra".into(),
                    session_id: "session-a".into(),
                    ..CodexScanState::default()
                }
                .encode(),
                ..position()
            },
        };
        let original: ScanCache = vec![
            ("/skipped-codex.jsonl".into(), codex(vec![1.0])),
            ("/clean-codex.jsonl".into(), codex(Vec::new())),
        ];
        let mut v14 = encode(&original, &Map::new());
        v14["version"] = json!(14);
        let v14 = serde_json::from_str::<Value>(&v14.to_string()).unwrap();
        let restored = decode_scan_cache(&v14, &test_formats());
        assert_eq!(
            get(&restored, "/skipped-codex.jsonl"),
            Some(&reset(codex(vec![1.0]))),
        );
        // Served while unchanged, but its state predates the latest snapshot time, so it cannot resume.
        let mut clean = codex(Vec::new());
        clean.position = zeroed_position();
        assert_eq!(get(&restored, "/clean-codex.jsonl"), Some(&clean));
        // The migrated entries persist without a state and load again under the current version.
        assert_eq!(round_trip(&restored), restored);
    }

    #[test]
    fn restarts_grown_v15_codex() {
        let entry = CachedFile {
            size: 10,
            mtime_ms: 100.0,
            provider: "codex".into(),
            records: {
                let mut entry = record_with(record(), "codex", "gpt-6-astra");
                entry.dedupe_key = None;
                vec![entry]
            },
            tail_records: Vec::new(),
            malformed_records: Vec::new(),
            position: TranscriptParsePosition {
                state: CodexScanState {
                    model: "gpt-6-astra".into(),
                    session_id: "session-a".into(),
                    last_cumulative_usage: Some(CodexTokenUsage([100, 0, 0, 20, 0, 120])),
                    latest_cumulative_at_ms: Some(1_786_000_000_000),
                    ..CodexScanState::default()
                }
                .encode(),
                ..position()
            },
        };
        let cache: ScanCache = vec![("/codex.jsonl".into(), entry.clone())];
        let mut current = encode(&cache, &Map::new());
        let mut restarted = entry.clone();
        restarted.position = zeroed_position();
        let mut v15 = current.clone();
        v15["version"] = json!(15);
        assert_eq!(
            get(&decode_scan_cache(&v15, &test_formats()), "/codex.jsonl"),
            Some(&restarted),
        );
        current["version"] = json!(USAGE_SCAN_CACHE_VERSION);
        assert_eq!(
            get(
                &decode_scan_cache(&current, &test_formats()),
                "/codex.jsonl"
            ),
            Some(&entry),
        );
    }

    #[test]
    fn reparses_claude_cached_before_1h_cache_writes() {
        let original = cache_with(vec![("/claude.jsonl", 100.0, vec![record()])]);
        let mut v12 = encode(&original, &Map::new());
        v12["version"] = json!(12);
        let v12 = serde_json::from_str::<Value>(&v12.to_string()).unwrap();
        let restored = decode_scan_cache(&v12, &test_formats());
        assert_eq!(
            get(&restored, "/claude.jsonl"),
            Some(&reset(get(&original, "/claude.jsonl").unwrap().clone())),
        );
    }

    #[test]
    fn reparses_v16_grok_transcripts_with_both_key_shapes() {
        for dedupe_key in ["s:p:grok-4.5", "s:p:1786000000000:grok-4.5"] {
            let mut grok_record = record_with(record(), "grok", "grok-4.5");
            grok_record.dedupe_key = Some(dedupe_key.into());
            let mut original = cache_with(vec![("/grok/updates.jsonl", 100.0, vec![grok_record])]);
            let entry = get(&original, "/grok/updates.jsonl").unwrap().clone();
            set(
                &mut original,
                "/grok/updates.jsonl",
                CachedFile {
                    provider: "grok".into(),
                    ..entry
                },
            );
            let mut encoded = encode(&original, &Map::new());
            encoded["version"] = json!(16);
            let restored = decode_scan_cache(&encoded, &test_formats());
            let mut expected_record = record_with(record(), "grok", "grok-4.5");
            expected_record.dedupe_key = Some("s:p:1786000000000:grok-4.5".into());
            let mut expected = reset(get(&original, "/grok/updates.jsonl").unwrap().clone());
            expected.records = vec![expected_record];
            assert_eq!(
                get(&restored, "/grok/updates.jsonl"),
                Some(&expected),
                "{dedupe_key}"
            );
        }
    }

    #[test]
    fn rewrites_only_changed_entries_and_restores_whole_cache() {
        let mut writer = make_scan_cache_writer();
        let mut b_record = record();
        b_record.session_id = "session-b".into();
        let mut cache = cache_with(vec![
            ("/a.jsonl", 100.0, vec![record()]),
            ("/b.jsonl", 200.0, vec![b_record]),
        ]);
        let b = get(&cache, "/b.jsonl").unwrap().clone();
        set(
            &mut cache,
            "/b.jsonl",
            CachedFile {
                malformed_records: vec![1.0, 2.0],
                ..b
            },
        );
        let mut sources_value = Map::new();
        sources_value.insert(
            "claude\u{0}/projects".into(),
            json!({ "dir": "/projects", "volumeId": "1:2" }),
        );
        let mut sources = Map::new();
        sources.insert("sources".into(), Value::Object(sources_value.clone()));
        let first: Value = serde_json::from_str(&writer.encode(&cache, &sources)).unwrap();
        assert_eq!(decode_scan_cache(&first, &test_formats()), cache);

        let mut changed = record();
        changed.session_id = "session-c".into();
        changed.model = "claude-opus-5-5".into();
        changed.dedupe_key = Some("msg_3:".into());
        let current_b = get(&cache, "/b.jsonl").unwrap().clone();
        set(
            &mut cache,
            "/b.jsonl",
            CachedFile {
                size: 30,
                malformed_records: vec![1.0, 2.0, 3.0, 4.0],
                records: vec![changed],
                ..current_b
            },
        );
        let document: Value = serde_json::from_str(&writer.encode(&cache, &sources)).unwrap();
        assert_eq!(decode_scan_cache(&document, &test_formats()), cache);
        assert_eq!(document["sources"], Value::Object(sources_value));
    }

    #[test]
    fn treats_corrupt_or_foreign_document_as_empty() {
        let formats = test_formats();
        assert_eq!(decode_scan_cache(&Value::Null, &formats).len(), 0);
        assert_eq!(decode_scan_cache(&json!("nonsense"), &formats).len(), 0);
        assert_eq!(
            decode_scan_cache(
                &json!({ "version": 999, "models": [], "sessions": [], "files": {} }),
                &formats,
            )
            .len(),
            0,
        );
    }

    #[test]
    fn skips_malformed_entries_but_keeps_good_ones() {
        let good = cache_with(vec![("/good.jsonl", 100.0, vec![record()])]);
        let mut encoded = encode(&good, &Map::new());
        encoded["files"]["/bad.jsonl"] = json!({ "s": "nope", "m": 1, "p": "claude", "r": [] });
        let with_junk = serde_json::from_str::<Value>(&encoded.to_string()).unwrap();
        let restored = decode_scan_cache(&with_junk, &test_formats());
        let keys: Vec<&str> = restored.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(keys, ["/good.jsonl"]);
    }

    #[test]
    fn drops_whole_entry_when_any_row_is_corrupt() {
        let mut second = record();
        second.dedupe_key = Some("msg_2:".into());
        let cache = cache_with(vec![("/a.jsonl", 100.0, vec![record(), second])]);
        let mut encoded = encode(&cache, &Map::new());
        encoded["files"]["/a.jsonl"]["r"][1][3] = json!("not-a-number");
        let poisoned = serde_json::from_str::<Value>(&encoded.to_string()).unwrap();
        let restored = decode_scan_cache(&poisoned, &test_formats());
        assert_eq!(get(&restored, "/a.jsonl"), None);
    }

    #[test]
    fn prunes_past_retention_and_dedupes_within_file() {
        let mut cache = cache_with(vec![
            ("/old.jsonl", 100.0, vec![record()]),
            ("/new.jsonl", 200.0, vec![record()]),
        ]);
        assert_eq!(prune_scan_cache(&mut cache, 150.0), 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].0, "/new.jsonl");

        let mut copy = record();
        copy.totals.output_tokens = 264;
        let mut unkeyed = record();
        unkeyed.dedupe_key = None;
        let deduped = dedupe_within_file(&[record(), copy, unkeyed.clone(), unkeyed]);
        assert_eq!(deduped.len(), 3);
        assert_eq!(deduped[0].totals.output_tokens, 264);
    }
}
