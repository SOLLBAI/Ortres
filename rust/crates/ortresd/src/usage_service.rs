//! `scanSummary` (apps/server/src/usage/UsageService.ts), over the scan cache in
//! `crate::usage_state`.
//!
//! [`scan_summary`] covers every built-in usage driver, in `BUILT_IN_USAGE_DRIVERS` order: the
//! transcript directories with their resumed reads, the scan readers, the window filter over live
//! and saved files, Codex service tiers from the Ortres database and one `UsageSource` per
//! directory. [`load_saved_rates`] is `loadSavedRates` (Node no longer fetches rates) and
//! [`summary_json`] assembles the `UsageSummary`.
//!
//! `None` hands back to Node: a directory whose volume id or real path Rust cannot produce as
//! Node does, a Muse installation or (beside Node) a Cursor API key, Pi/Omp `launchArgs`, anything a reader
//! hands back, a zone [`DayFormatter`] does not cover, and a rates file Rust does not decode
//! exactly.
#![allow(dead_code)]

use crate::usage_aggregator::{AggregateOptions, UsageAggregator};
use crate::usage_antigravity::{AntigravityInstance, antigravity_rate_model, antigravity_sources};
use crate::usage_codex::{CodexDirectoryConfig, codex_usage_directories};
use crate::usage_codex_history::{CodexUsageHistoryRequest, resolve_codex_service_tiers};
use crate::usage_opencode::{ScanDriver, ScanSource, scan_reader_sources};
use crate::usage_pi::{PiEnvironment, pi_usage_directories};
use crate::usage_pricing::{
    PriceOverride, RateTable, UsageSpeed, UsageTokenTotals, override_rate_table, parse_rate_table,
};
use crate::usage_records::{
    UsageModelFilter, UsageModelSelector, UsageRecord, canonical_model_filter, merge_usage_copies,
    resolve_model_aliases,
};
use crate::usage_scan_cache::CachedFile;
use crate::usage_state::{Saved, UsageState};
use crate::usage_summary::DayFormatter;
use crate::usage_transcript::{
    CLAUDE_FORMAT, CodexParsePosition, GROK_FORMAT, MUSE_FORMAT, TranscriptFile,
    TranscriptParsePosition, list_transcript_files, map_concurrently,
    read_codex_transcript_records, read_pi_transcript_records, read_transcript_records,
};
use ortres_provider::provider_cursor::server_cursor_usage_accounts::ProviderUsageScan;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

/// `USAGE_CONTRACT_VERSION` in packages/contracts/src/usage.ts.
pub const USAGE_CONTRACT_VERSION: u64 = 6;
const LOCAL_RATES_SOURCE: &str = "local-cache";
/// mtime slack includes writes just before local midnight on the window's first day.
const MTIME_SLACK_MS: i64 = 36 * 60 * 60 * 1000;
const DAY_MS: i64 = 86_400_000;
const UNREAD_MESSAGE: &str = "This server cannot read the usage of this provider yet.";
const MISSING_MESSAGE: &str = "No transcript directory on this environment.";
/// `Number.MAX_SAFE_INTEGER`: above it `${dev}:${ino}` prints a rounded double in Node.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// What Node reads off the host for a directory. Tests replace these; the defaults are
/// [`node_real_path`] and [`node_volume_id`].
pub struct HostReads {
    pub real_path: fn(&str) -> Option<String>,
    pub volume_id: fn(&str) -> Option<String>,
    /// `physicalSourceId`, from a directory and `ORTRES_DESKTOP_HOST_SCOPE`.
    pub physical_id: fn(&str, Option<&str>) -> Option<String>,
}

impl Default for HostReads {
    fn default() -> Self {
        HostReads {
            real_path: node_real_path,
            volume_id: node_volume_id,
            physical_id: node_physical_id,
        }
    }
}

/// `readPhysicalSourceId`. Call it from a blocking thread of the runtime.
fn node_physical_id(dir: &str, scope: Option<&str>) -> Option<String> {
    let scope = scope.map(str::trim).filter(|scope| !scope.is_empty())?;
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        return None;
    };
    tokio::runtime::Handle::try_current().ok()?.block_on(
        crate::usage::usage_transcript_reader::read_physical_source_id(
            dir,
            Some(scope),
            platform,
            Path::new("/proc/self/mountinfo"),
        ),
    )
}

/// `fileSystem.realPath(directory)`, falling back to `directory` when it fails (a cold service
/// has no previous source). `None` when Rust cannot tell what Node's JS `realpath` returns.
pub fn node_real_path(directory: &str) -> Option<String> {
    let Ok(resolved) = std::fs::canonicalize(directory) else {
        return Some(directory.to_string());
    };
    let resolved = resolved.to_str()?;
    if cfg!(windows) {
        // Node's JS realpath keeps the input's casing; std returns a verbatim, on-disk path.
        let plain = resolved.strip_prefix(r"\\?\").unwrap_or(resolved);
        return plain
            .eq_ignore_ascii_case(directory)
            .then(|| directory.to_string());
    }
    Some(resolved.to_string())
}

/// `readDirectoryVolumeId`: `${dev}:${ino}` of a stat, or `""` when the stat fails.
pub fn node_volume_id(dir: &str) -> Option<String> {
    let Ok(metadata) = std::fs::metadata(dir) else {
        return Some(String::new());
    };
    let (dev, ino) = dev_ino(dir, &metadata)?;
    Some(format!("{}:{}", js_number(dev), js_number(ino)))
}

/// A `uint64` stat field as Node prints it: stored as a JS number (the nearest double), then
/// written with the shortest digits that read back as that double, without an exponent below
/// `1e21`. Rust's `f64` `Display` picks the same digits.
fn js_number(value: u64) -> String {
    if value <= MAX_SAFE_INTEGER {
        value.to_string()
    } else {
        #[allow(clippy::cast_precision_loss)]
        let rounded = value as f64;
        format!("{rounded}")
    }
}

#[cfg(unix)]
fn dev_ino(_dir: &str, metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

/// libuv's Windows stat (`fs__stat_handle`): `st_dev` is the volume serial number and `st_ino`
/// the file index, read from a handle opened for attributes with backup semantics, as libuv opens
/// it. `GetFileInformationByHandle` reports both from the same file system queries.
#[cfg(windows)]
fn dev_ino(dir: &str, _metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_SHARE_ALL: u32 = 0x7;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .ok()?;
    let information = winapi_util::file::information(&file).ok()?;
    Some((information.volume_serial_number(), information.file_index()))
}

#[cfg(not(any(unix, windows)))]
fn dev_ino(_dir: &str, _metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// The request fields `scanSummary` reads, from a payload `usage_summary::is_valid_input` accepts
/// and `usage_summary::window_error` does not reject.
struct Window {
    since_day: String,
    until_day: String,
    /// `(sinceTimeMs, untilTimeMs)` for `resolution: "hour"`.
    hourly: Option<(i64, i64)>,
    window_start_ms: i64,
}

fn window(payload: &Value) -> Option<Window> {
    let since_day = payload.get("sinceDay")?.as_str()?.to_string();
    let until_day = payload.get("untilDay")?.as_str()?.to_string();
    let hourly = if payload.get("resolution").and_then(Value::as_str) == Some("hour") {
        let since = crate::iso::parse(payload.get("sinceTime")?.as_str()?)?;
        let until = crate::iso::parse(payload.get("untilTime")?.as_str()?)?;
        Some((since, until))
    } else {
        None
    };
    // `DateTime.make` reads more than this one form (and rolls some days over); those go to Node.
    let day_start = crate::iso::parse(&format!("{since_day}T00:00:00.000Z"))?;
    let window_start_ms = hourly.map_or(day_start, |(since, _)| since) - MTIME_SLACK_MS;
    Some(Window {
        since_day,
        until_day,
        hourly,
        window_start_ms,
    })
}

/// From when on a payload's transcripts are read, in epoch milliseconds.
pub fn window_start_ms(payload: &Value) -> Option<i64> {
    Some(window(payload)?.window_start_ms)
}

/// The JSON `UsageModelFilter` of a payload or setting.
pub fn model_filter_from_json(value: &Value) -> Option<UsageModelFilter> {
    let selectors = |key: &str| -> Option<Option<Vec<UsageModelSelector>>> {
        let Some(list) = value.get(key) else {
            return Some(None);
        };
        list.as_array()?
            .iter()
            .map(|selector| {
                Some(UsageModelSelector {
                    provider: match selector.get("provider") {
                        None => None,
                        Some(provider) => Some(provider.as_str()?.to_string()),
                    },
                    model: selector.get("model")?.as_str()?.to_string(),
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(Some)
    };
    Some(UsageModelFilter {
        include: selectors("include")?,
        exclude: selectors("exclude")?,
    })
}

/// `settings.usagePriceOverrides`, in object order.
fn price_overrides(settings: &Value) -> Option<Vec<(String, PriceOverride)>> {
    let Some(overrides) = settings.get("usagePriceOverrides") else {
        return Some(Vec::new());
    };
    let optional = |prices: &Value, key: &str| match prices.get(key) {
        None => Some(None),
        Some(value) => value.as_f64().map(Some),
    };
    overrides
        .as_object()?
        .iter()
        .map(|(model, prices)| {
            Some((
                model.clone(),
                PriceOverride {
                    input_cost_per_million_tokens: prices
                        .get("inputCostPerMillionTokens")?
                        .as_f64()?,
                    output_cost_per_million_tokens: prices
                        .get("outputCostPerMillionTokens")?
                        .as_f64()?,
                    cache_read_cost_per_million_tokens: optional(
                        prices,
                        "cacheReadCostPerMillionTokens",
                    )?,
                    cache_write_cost_per_million_tokens: optional(
                        prices,
                        "cacheWriteCostPerMillionTokens",
                    )?,
                },
            ))
        })
        .collect()
}

/// `settings.usageModelAliases`, in object order.
fn model_aliases(settings: &Value) -> Option<Vec<(String, String)>> {
    let Some(aliases) = settings.get("usageModelAliases") else {
        return Some(Vec::new());
    };
    aliases
        .as_object()?
        .iter()
        .map(|(model, alias)| Some((model.clone(), alias.as_str()?.to_string())))
        .collect()
}

/// The service's rates after `loadSavedRates`: the table and the `UsagePricing` it reports.
pub struct SavedRates {
    pub table: RateTable,
    pub pricing: Value,
}

fn unavailable_rates() -> SavedRates {
    SavedRates {
        table: RateTable::default(),
        pricing: json!({
            "status": "unavailable",
            "source": LOCAL_RATES_SOURCE,
            "fetchedAt": null,
            "knownModels": 0,
        }),
    }
}

/// `loadSavedRates` on `<stateDir>/usage-model-rates.json`. A missing, unreadable or undecodable
/// file leaves the rates unavailable, as Node's `Effect.ignoreCause` does. `None` hands back for
/// a `fetchedAtMs` Rust does not format as `DateTime.formatIso` does (a fraction, or out of
/// range).
pub fn load_saved_rates(state_dir: &Path) -> Option<SavedRates> {
    let Ok(raw) = std::fs::read_to_string(state_dir.join("usage-model-rates.json")) else {
        return Some(unavailable_rates());
    };
    let Ok(saved) = serde_json::from_str::<Value>(&raw) else {
        // `serde_json` rejects some JSON that `JSON.parse` reads (deep nesting, huge numbers).
        return None;
    };
    let Some(fetched_at_ms) = saved.get("fetchedAtMs").and_then(Value::as_f64) else {
        // Not the cache file's shape: the decode fails and the rates stay unavailable.
        return Some(unavailable_rates());
    };
    // Whether Node's schema accepts a missing `document` is not pinned down here.
    let document = saved.get("document")?;
    let table = parse_rate_table(document);
    let known = table.keys().len();
    if known == 0 {
        return Some(unavailable_rates());
    }
    if fetched_at_ms.fract() != 0.0 {
        return None;
    }
    let fetched_at = crate::iso::format(fetched_at_ms)?;
    Some(SavedRates {
        table,
        pricing: json!({
            "status": "cached",
            "source": LOCAL_RATES_SOURCE,
            "fetchedAt": fetched_at,
            "knownModels": known,
        }),
    })
}

/// `dedupeWithinFile` (usageScanCache.ts).
pub fn dedupe_within_file(records: Vec<UsageRecord>) -> Vec<UsageRecord> {
    let mut kept: Vec<UsageRecord> = Vec::with_capacity(records.len());
    let mut first_index: HashMap<String, usize> = HashMap::new();
    for record in records {
        if let Some(key) = record.dedupe_key.clone() {
            if let Some(&index) = first_index.get(&key) {
                if let Some(held) = kept.get_mut(index) {
                    *held = merge_usage_copies(held, &record);
                }
                continue;
            }
            first_index.insert(key, kept.len());
        }
        kept.push(record);
    }
    kept
}

/// Providers whose format sets `sharedSessionsAcrossFiles` (`sharedSessionProviders`): Codex,
/// whose rollout that moved after it was read leaves a copy in both places.
pub fn shares_sessions_across_files(provider: &str) -> bool {
    provider == "codex"
}

/// `sharedSessions`: the sessions of a sharing provider that appear in more than one of `files`
/// (every directory's kept files, in scan order). Only these need cross-file dedupe; per-file
/// occurrence counts make other keys unique.
pub fn shared_sessions<'a>(files: impl IntoIterator<Item = &'a [UsageRecord]>) -> HashSet<String> {
    let mut first_file: HashMap<&'a str, usize> = HashMap::new();
    let mut shared = HashSet::new();
    for (index, file) in files.into_iter().enumerate() {
        let mut previous = "";
        for record in file {
            let session = record.session_id.as_str();
            if !shares_sessions_across_files(&record.provider)
                || session == previous
                || session.is_empty()
            {
                continue;
            }
            previous = session;
            match first_file.get(session) {
                None => {
                    first_file.insert(session, index);
                }
                Some(first) if *first != index => {
                    shared.insert(session.to_owned());
                }
                Some(_) => {}
            }
        }
    }
    shared
}

/// The records of one file as `scanSummary` adds them: a record of a shared session gets the
/// dedupe key `encodeUsageRecordKey([provider, sessionId, timestampMs, model, totals])` plus
/// `:<occurrence>` within the file, so moved copies dedupe while repeated equal events within a
/// file (second-precision timestamps included) stay.
pub fn with_cross_file_keys(file: &[UsageRecord], shared: &HashSet<String>) -> Vec<UsageRecord> {
    let mut occurrences: HashMap<String, u64> = HashMap::new();
    file.iter()
        .map(|record| {
            if !shares_sessions_across_files(&record.provider)
                || !shared.contains(&record.session_id)
            {
                return record.clone();
            }
            let totals = &record.totals;
            let key = format!(
                "[{},{},{},{},{{\"uncachedInputTokens\":{},\"cachedInputTokens\":{},\"cacheCreationTokens\":{},\"outputTokens\":{},\"reasoningTokens\":{}}}]",
                Value::from(record.provider.as_str()),
                Value::from(record.session_id.as_str()),
                record.timestamp_ms,
                Value::from(record.model.as_str()),
                totals.uncached_input_tokens,
                totals.cached_input_tokens,
                totals.cache_creation_tokens,
                totals.output_tokens,
                totals.reasoning_tokens,
            );
            let occurrence = occurrences.entry(key.clone()).or_insert(0);
            *occurrence += 1;
            UsageRecord {
                dedupe_key: Some(format!("{key}:{occurrence}")),
                ..record.clone()
            }
        })
        .collect()
}

/// One provider instance as `usageInstances` builds it: its id and merged environment
/// (`mergeProviderInstanceEnvironment(instance.environment, hostEnvironment)`).
#[derive(Debug, Clone, Default)]
pub struct UsageInstance {
    pub instance_id: String,
    pub environment: HashMap<String, String>,
}

impl UsageInstance {
    pub fn env(&self, name: &str) -> Option<&str> {
        self.environment.get(name).map(String::as_str)
    }
}

/// Every built-in usage driver's instances, each list with the driver's default instance last,
/// as `usageInstances` builds them, with the config fields the readers use (`None` where the
/// stored config does not decode).
#[derive(Default)]
pub struct DriverInstances {
    /// With `homePath`.
    pub claude: Vec<(UsageInstance, Option<String>)>,
    pub codex: Vec<(UsageInstance, Option<CodexDirectoryConfig>)>,
    pub grok: Vec<UsageInstance>,
    /// With `launchArgs`.
    pub pi: Vec<(UsageInstance, Option<String>)>,
    pub omp: Vec<(UsageInstance, Option<String>)>,
    pub opencode: Vec<UsageInstance>,
    /// `Some(false)` when no Muse instance's binary resolves to an executable, so
    /// `museUsageReader.directories` lists nothing. Anything else hands back: Muse's home comes
    /// from probing its binary.
    pub muse_installed: Option<bool>,
    /// Muse instances with the binary path to probe for `museHome`.
    pub muse: Vec<(UsageInstance, String)>,
    /// Session roots resolved for local CLI scans without a running server.
    pub muse_directories: Vec<String>,
    pub antigravity: Vec<UsageInstance>,
    pub cursor: Vec<UsageInstance>,
    /// `Some(false)` when no Cursor instance has an API key (`CURSOR_API_KEY` or a stored
    /// sign-in), so the reader returns no source. Anything else hands back: account usage is
    /// fetched from cursor.com.
    pub cursor_has_api_key: Option<bool>,
    /// What a server without Node read of the Cursor accounts itself.
    pub cursor_scans: Vec<ProviderUsageScan>,
    pub kilo: Vec<UsageInstance>,
    /// The providers whose usage is missing from the answer of a server without Node, which says so.
    pub unread: Vec<&'static str>,
}

pub struct UsageScan<'a> {
    /// A `server.getUsageSummary` payload.
    pub payload: &'a Value,
    /// The server settings (`usagePriceOverrides`, `usageModelAliases`).
    pub settings: &'a Value,
    pub instances: &'a DriverInstances,
    /// `ORTRES_DESKTOP_HOST_SCOPE`.
    pub desktop_host_scope: Option<&'a str>,
    pub home_directory: &'a str,
    pub host_id: &'a str,
    pub local_models: &'a HashSet<String>,
    /// `config.stateDir`: the rates file and Antigravity's instance profiles.
    pub state_dir: &'a str,
    /// The Ortres database `CodexUsageHistory` reads; `None` hands back a scan with records whose
    /// service tier it must resolve.
    pub codex_history: Option<&'a rusqlite::Connection>,
    /// The scan cache, which lives as long as the server.
    pub state: &'a UsageState,
    /// Where the retention setting cuts off, in epoch milliseconds (0 keeps everything).
    pub retention_cutoff_ms: f64,
}

/// One file's records and malformed-record timestamps.
struct KeptFile {
    path: String,
    records: Vec<UsageRecord>,
    malformed: Vec<f64>,
}

/// `ScannedDir`.
#[derive(Default)]
struct ScannedDir {
    provider: &'static str,
    dir: String,
    volume_id: String,
    files: Vec<KeptFile>,
    /// `files: null`.
    absent: bool,
    /// Every transcript path the walk listed, in walk order.
    walked: Option<Vec<String>>,
    status: Option<&'static str>,
    message: Option<String>,
    /// Whose usage it is when not this computer's.
    host_id: Option<String>,
    refreshing: bool,
}

/// The transcript readers' formats.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Claude,
    Codex,
    Grok,
    Muse,
    Pi(&'static str),
}

/// `TRANSCRIPT_READ_CONCURRENCY`.
const TRANSCRIPT_READ_CONCURRENCY: usize = 4;

/// What `readFileRecords` gives for one file.
struct FileRead {
    path: String,
    /// With the tail after them.
    records: Vec<UsageRecord>,
    malformed: Vec<f64>,
    failed: bool,
    update: Option<CachedFile>,
}

fn with_tail(entry: &CachedFile) -> Vec<UsageRecord> {
    let mut records = entry.records.clone();
    records.extend(entry.tail_records.iter().cloned());
    records
}

/// What two reads of one request share, whatever its service tier.
fn identity(record: &UsageRecord) -> String {
    let totals = &record.totals;
    format!(
        "{:?}",
        (
            &record.provider,
            &record.session_id,
            record.timestamp_ms,
            &record.model,
            &record.rate_model,
            (
                totals.uncached_input_tokens,
                totals.cached_input_tokens,
                totals.cache_creation_tokens,
                totals.output_tokens,
                totals.reasoning_tokens,
            ),
            record.reported_cost_usd,
            &record.dedupe_key,
        )
    )
}

/// Gives a record read again the service tier already resolved for it.
fn keep_tier(record: &mut UsageRecord, saved: &UsageRecord) {
    if record.unresolved_service_tier_turn_id.is_some()
        && saved.unresolved_service_tier_turn_id.is_none()
    {
        record.unresolved_service_tier_turn_id = None;
        record.speed = saved.speed;
    }
}

/// `readFileRecords`. `None` hands back.
fn read_file(
    file: &TranscriptFile,
    provider: &str,
    format: Format,
    cached: Option<&CachedFile>,
) -> Option<FileRead> {
    let size = i64::try_from(file.size).ok()?;
    let cached = cached.filter(|entry| entry.provider == provider);
    if let Some(entry) =
        cached.filter(|entry| entry.size == size && entry.mtime_ms == file.mtime_ms)
    {
        return Some(FileRead {
            path: file.path.clone(),
            records: with_tail(entry),
            malformed: entry.malformed_records.clone(),
            failed: false,
            update: None,
        });
    }
    // Only a strictly grown file resumes.
    let resume = cached
        .filter(|entry| size > entry.size)
        .map(|entry| &entry.position);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let position = resume.map(|saved| TranscriptParsePosition {
        resume_offset: saved.resume_offset,
        guard_length: saved.guard_length,
        guard_hash: saved.guard_hash as u32,
    });
    let path = file.path.as_str();
    let read = match format {
        Format::Claude | Format::Grok | Format::Muse => {
            let format = match format {
                Format::Claude => &CLAUDE_FORMAT,
                Format::Grok => &GROK_FORMAT,
                _ => &MUSE_FORMAT,
            };
            read_transcript_records(path, format, position.as_ref())?
                .map(|result| (result, Vec::new(), Value::Null))
        }
        Format::Codex => {
            let saved = position
                .zip(resume)
                .map(|(position, saved)| CodexParsePosition {
                    position,
                    state: saved.state.clone(),
                });
            read_codex_transcript_records(path, saved.as_ref())?
                .map(|read| (read.result, read.malformed_records, read.state))
        }
        Format::Pi(format) => {
            let saved = position.zip(resume).and_then(|(position, saved)| {
                let session_id = saved.state.get("sessionId")?.as_str()?.to_string();
                Some((position, crate::usage_pi::PiScanState { session_id }))
            });
            let resume_from = saved
                .as_ref()
                .map(|(position, state)| (position, state.clone()));
            read_pi_transcript_records(path, format, resume_from)?.map(|read| {
                let state = json!({ "sessionId": read.state.session_id });
                (read.result, Vec::new(), state)
            })
        }
    };
    let Some((mut parsed, malformed, state)) = read else {
        return Some(FileRead {
            path: file.path.clone(),
            records: cached.map(with_tail).unwrap_or_default(),
            malformed: cached
                .map(|entry| entry.malformed_records.clone())
                .unwrap_or_default(),
            failed: true,
            update: None,
        });
    };
    if let Some(entry) = cached {
        if parsed.resumed {
            for (record, previous) in parsed
                .records
                .iter_mut()
                .chain(parsed.tail_records.iter_mut())
                .zip(&entry.tail_records)
            {
                if identity(record) == identity(previous) {
                    keep_tier(record, previous);
                }
            }
        } else if provider == "codex" {
            let mut saved: HashMap<String, VecDeque<&UsageRecord>> = HashMap::new();
            for previous in entry.records.iter().chain(&entry.tail_records) {
                saved
                    .entry(identity(previous))
                    .or_default()
                    .push_back(previous);
            }
            for record in parsed
                .records
                .iter_mut()
                .chain(parsed.tail_records.iter_mut())
            {
                if let Some(previous) = saved
                    .get_mut(&identity(record))
                    .and_then(VecDeque::pop_front)
                {
                    keep_tier(record, previous);
                }
            }
        }
    }
    let mut base = match cached.filter(|_| parsed.resumed) {
        Some(entry) => entry.records.clone(),
        None => Vec::new(),
    };
    base.append(&mut parsed.records);
    #[allow(clippy::cast_precision_loss)]
    let malformed: Vec<f64> = malformed.into_iter().map(|at| at as f64).collect();
    let entry = CachedFile {
        size,
        mtime_ms: file.mtime_ms,
        provider: provider.to_string(),
        records: dedupe_within_file(base),
        tail_records: parsed.tail_records,
        malformed_records: malformed.clone(),
        position: crate::usage_scan_cache::TranscriptParsePosition {
            resume_offset: parsed.position.resume_offset,
            guard_length: parsed.position.guard_length,
            guard_hash: f64::from(parsed.position.guard_hash),
            state,
        },
    };
    Some(FileRead {
        path: file.path.clone(),
        records: with_tail(&entry),
        malformed,
        failed: false,
        update: Some(entry),
    })
}

/// `filesByDir`'s window filter: a keyed copy outside the window still claims its key, so a
/// later copy is not counted. `None` hands back a day Rust cannot place.
fn keep_file(mut file: KeptFile, keep: &dyn Fn(i64) -> Option<bool>) -> Option<Option<KeptFile>> {
    let mut records = Vec::with_capacity(file.records.len());
    for record in file.records.drain(..) {
        if record.dedupe_key.is_some() || keep(record.timestamp_ms)? {
            records.push(record);
        }
    }
    let mut malformed = Vec::new();
    for timestamp in file.malformed.drain(..) {
        #[allow(clippy::cast_possible_truncation)]
        if keep(timestamp as i64)? {
            malformed.push(timestamp);
        }
    }
    file.records = records;
    file.malformed = malformed;
    Some((!file.records.is_empty() || !file.malformed.is_empty()).then_some(file))
}

/// A transcript directory `resolveTranscriptDirs` found.
struct TranscriptDir {
    provider: &'static str,
    format: Format,
    dir: String,
    volume_id: String,
    file_name: Option<&'static str>,
}

fn coverage_key(provider: &str, dir: &str) -> String {
    format!("{provider}\0{dir}")
}

/// `scanTranscriptDir`: the files with their records, unfiltered. `None` hands back.
fn scan_transcript_dir(
    source: &TranscriptDir,
    window_start_ms: i64,
    from_memory: bool,
    state: &UsageState,
    state_dir: &Path,
) -> Option<ScannedDir> {
    let mut scanned = ScannedDir {
        provider: source.provider,
        dir: source.dir.clone(),
        volume_id: source.volume_id.clone(),
        files: Vec::new(),
        absent: false,
        walked: None,
        status: None,
        message: None,
        ..ScannedDir::default()
    };
    #[allow(clippy::cast_precision_loss)]
    let window_start = window_start_ms as f64;
    let key = coverage_key(source.provider, &source.dir);
    if std::fs::metadata(&source.dir).is_err() {
        state.saved(state_dir).cover(&key, window_start);
        scanned.absent = true;
        return Some(scanned);
    }
    // The saved files are added afterwards, as for a deleted directory.
    if from_memory {
        return Some(scanned);
    }
    let listing = list_transcript_files(&source.dir, window_start, source.file_name)?;
    let cached: Vec<Option<Arc<CachedFile>>> = {
        let saved = state.saved(state_dir);
        listing
            .files
            .iter()
            .map(|file| saved.get(&file.path).cloned())
            .collect()
    };
    let work: Vec<(&TranscriptFile, Option<Arc<CachedFile>>)> =
        listing.files.iter().zip(cached).collect();
    let reads = map_concurrently(&work, TRANSCRIPT_READ_CONCURRENCY, |(file, cached)| {
        read_file(file, source.provider, source.format, cached.as_deref())
    });
    let mut unread = listing.failed_paths;
    let mut saved = state.saved(state_dir);
    for read in reads {
        let read = read?;
        if let Some(entry) = read.update {
            saved.set(&read.path, Arc::new(entry));
        }
        unread += u64::from(read.failed);
        scanned.files.push(KeptFile {
            path: read.path,
            records: read.records,
            malformed: read.malformed,
        });
    }
    if unread == 0 {
        saved.cover(&key, window_start);
    } else {
        scanned.status = Some("partial");
        scanned.message = Some(format!(
            "{unread} transcript path(s) could not be read; usage may be incomplete."
        ));
    }
    scanned.walked = Some(listing.walked);
    Some(scanned)
}

/// `path.dirname`.
fn folder_of(path: &str) -> &str {
    path.rfind(['/', '\\']).map_or(path, |at| &path[..at])
}

/// Whether `inner` is `outer` or below it.
fn is_within(inner: &str, outer: &str) -> bool {
    inner == outer
        || inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with(['/', '\\']) || outer.ends_with(['/', '\\']))
}

/// The `UsageSummary` parts a cold `scanSummary` builds.
pub struct SummaryParts {
    /// `UsageBucket`s.
    pub buckets: Vec<Value>,
    /// One `UsageSource` per scanned directory, in Node's order.
    pub sources: Vec<Value>,
    /// `UsagePricing`.
    pub pricing: Value,
}

/// `readWindow`: `scanSummary` over every built-in usage driver, from the saved files for a
/// provisional request they cover. `None` hands back to Node.
pub fn scan_summary(scan: &UsageScan<'_>, host: &HostReads) -> Option<SummaryParts> {
    let flag = |name: &str| scan.payload.get(name).and_then(Value::as_bool) == Some(true);
    let provisional = flag("provisional") && !flag("awaitRefresh");
    let (parts, from_memory) = scan_window(scan, host, provisional)?;
    // With nothing marked refreshing the client would keep a saved answer as final.
    let marked = parts
        .sources
        .iter()
        .any(|source| source.get("refreshing").is_some());
    if from_memory && !marked {
        return Some(scan_window(scan, host, false)?.0);
    }
    Some(parts)
}

/// `scanSummary`, and whether it answered from the saved files.
fn scan_window(
    scan: &UsageScan<'_>,
    host: &HostReads,
    provisional: bool,
) -> Option<(SummaryParts, bool)> {
    if !crate::usage_summary::is_valid_input(scan.payload)
        || crate::usage_summary::window_error(scan.payload).is_some()
    {
        return None;
    }
    let instances = scan.instances;
    if instances.muse_installed != Some(false) || instances.cursor_has_api_key != Some(false) {
        return None;
    }
    let window = window(scan.payload)?;
    let time_zone = scan.payload.get("timeZone")?.as_str()?;
    let formatter = DayFormatter::new(time_zone)?;
    let model_filter = match scan.payload.get("modelFilter") {
        None => None,
        Some(filter) => canonical_model_filter(Some(&model_filter_from_json(filter)?)),
    };
    let overrides = override_rate_table(&price_overrides(scan.settings)?);
    let aliases = resolve_model_aliases(&model_aliases(scan.settings)?);
    let rates = load_saved_rates(Path::new(scan.state_dir))?;
    let window_end_ms = match window.hourly {
        Some((_, until)) => until,
        None => {
            crate::iso::parse(&format!("{}T00:00:00.000Z", window.until_day))?
                + DAY_MS
                + MTIME_SLACK_MS
        }
    };
    let keep = |timestamp_ms: i64| -> Option<bool> {
        match window.hourly {
            Some((since, until)) => Some(timestamp_ms >= since && timestamp_ms < until),
            None => {
                let day = formatter.day(timestamp_ms)?;
                Some(
                    day.as_str() >= window.since_day.as_str()
                        && day.as_str() <= window.until_day.as_str(),
                )
            }
        }
    };
    let home = scan.home_directory;

    // resolveTranscriptDirs, in BUILT_IN_USAGE_DRIVERS order (Muse lists nothing here).
    let mut transcript_dirs: Vec<(&'static str, Format, String, Option<&'static str>)> = Vec::new();
    for (instance, home_path) in &instances.claude {
        for directory in crate::usage_transcript::claude_usage_directories(
            home_path.as_deref(),
            instance.env("CLAUDE_CONFIG_DIR"),
            home,
        )? {
            transcript_dirs.push(("claude", Format::Claude, directory, None));
        }
    }
    for (instance, config) in &instances.codex {
        for directory in codex_usage_directories(config.as_ref(), instance.env("CODEX_HOME"), home)?
        {
            transcript_dirs.push(("codex", Format::Codex, directory, None));
        }
    }
    for instance in &instances.grok {
        let directory = crate::usage_grok::grok_usage_directories(instance.env("GROK_HOME"), home)?;
        transcript_dirs.push((
            "grok",
            Format::Grok,
            directory,
            Some(crate::usage_grok::GROK_USAGE_FILE_NAME),
        ));
    }
    for (provider, list, agent_dir) in [
        ("pi", &instances.pi, [".pi", "agent"]),
        ("omp", &instances.omp, [".omp", "agent"]),
    ] {
        for (instance, launch_args) in list {
            let environment = PiEnvironment {
                home: instance.env("HOME"),
                user_profile: instance.env("USERPROFILE"),
                session_dir: instance.env("PI_CODING_AGENT_SESSION_DIR"),
                agent_dir: instance.env("PI_CODING_AGENT_DIR"),
            };
            for directory in
                pi_usage_directories(launch_args.as_deref(), &environment, home, agent_dir)?
            {
                transcript_dirs.push((provider, Format::Pi(provider), directory, None));
            }
        }
    }
    for directory in &instances.muse_directories {
        transcript_dirs.push((
            "muse",
            Format::Muse,
            directory.clone(),
            Some("session.jsonl"),
        ));
    }
    let state = scan.state;
    let state_dir = Path::new(scan.state_dir);
    let cutoff = scan.retention_cutoff_ms;
    let mut seen: Vec<(&str, String)> = Vec::new();
    let mut dirs: Vec<TranscriptDir> = Vec::new();
    for (provider, format, directory, file_name) in transcript_dirs {
        let source_key = coverage_key(provider, &directory);
        let previous = state.saved(state_dir).sources.get(&source_key).cloned();
        let previous_text = |key: &str| previous.as_ref()?.get(key)?.as_str();
        let dir = match previous_text("dir") {
            Some(dir) if std::fs::canonicalize(&directory).is_err() => dir.to_string(),
            _ => (host.real_path)(&directory)?,
        };
        let current_volume = (host.volume_id)(&dir)?;
        let same_dir = previous_text("dir") == Some(dir.as_str());
        let mut saved = state.saved(state_dir);
        let retained = same_dir
            && saved.entries().any(|(path, entry)| {
                entry.provider == provider
                    && entry.mtime_ms >= cutoff
                    && (!entry.records.is_empty()
                        || !entry.tail_records.is_empty()
                        || !entry.malformed_records.is_empty())
                    && is_within(path, &dir)
            });
        let volume_id = match previous_text("volumeId") {
            Some(volume) if same_dir && (retained || current_volume.is_empty()) => {
                if volume.is_empty() {
                    current_volume
                } else {
                    volume.to_string()
                }
            }
            _ => current_volume,
        };
        if !same_dir || previous_text("volumeId") != Some(volume_id.as_str()) {
            saved
                .sources
                .insert(source_key, json!({ "dir": dir, "volumeId": volume_id }));
            saved.dirty = true;
        }
        drop(saved);
        if seen
            .iter()
            .any(|(known, path)| *known == provider && *path == dir)
        {
            continue;
        }
        seen.push((provider, dir.clone()));
        dirs.push(TranscriptDir {
            provider,
            format,
            dir,
            volume_id,
            file_name,
        });
    }
    #[allow(clippy::cast_precision_loss)]
    let window_start = window.window_start_ms as f64;
    // Two providers reading one directory keep only one parse per file.
    let from_memory = provisional
        && !dirs.is_empty()
        && dirs
            .iter()
            .map(|dir| &dir.dir)
            .collect::<HashSet<_>>()
            .len()
            == dirs.len()
        && {
            let saved = state.saved(state_dir);
            dirs.iter().all(|dir| {
                saved
                    .covered
                    .get(&coverage_key(dir.provider, &dir.dir))
                    .is_some_and(|since| *since <= window_start)
            })
        };
    let _scanning = (!from_memory).then(|| state.scanning());
    let mut scanned: Vec<ScannedDir> = Vec::new();
    for dir in &dirs {
        scanned.push(scan_transcript_dir(
            dir,
            window.window_start_ms,
            from_memory,
            state,
            state_dir,
        )?);
    }

    // The scan readers, in BUILT_IN_USAGE_DRIVERS order (Cursor's were read before).
    let environments = |list: &'_ [UsageInstance]| -> Vec<HashMap<String, String>> {
        list.iter()
            .map(|instance| instance.environment.clone())
            .collect()
    };
    let lookup = |environment: &HashMap<String, String>| {
        let environment = environment.clone();
        move |name: &str| environment.get(name).cloned()
    };
    let real_path = |dir: &str| (host.real_path)(dir);
    let mut scan_sources: Vec<(&'static str, ScanSource)> = Vec::new();
    for (driver, list) in [
        (ScanDriver::OpenCode, &instances.opencode),
        (ScanDriver::Kilo, &instances.kilo),
    ] {
        let lookups: Vec<_> = environments(list).iter().map(lookup).collect();
        let refs: Vec<crate::usage_opencode::EnvLookup<'_>> = lookups
            .iter()
            .map(|lookup| lookup as &dyn Fn(&str) -> Option<String>)
            .collect();
        let sources = scan_reader_sources(driver, &refs, home, window.window_start_ms, &real_path)?;
        if driver == ScanDriver::OpenCode {
            scan_sources.extend(sources.into_iter().map(|source| ("opencode", source)));
            let lookups: Vec<_> = environments(&instances.antigravity)
                .iter()
                .map(lookup)
                .collect();
            let antigravity: Vec<AntigravityInstance<'_>> = instances
                .antigravity
                .iter()
                .zip(&lookups)
                .map(|(instance, lookup)| AntigravityInstance {
                    instance_id: &instance.instance_id,
                    environment: lookup,
                })
                .collect();
            let sources = antigravity_sources(
                &antigravity,
                home,
                scan.state_dir,
                window.window_start_ms,
                &real_path,
            )?;
            scan_sources.extend(sources.into_iter().map(|source| ("antigravity", source)));
        } else {
            scan_sources.extend(sources.into_iter().map(|source| ("kilo", source)));
        }
    }
    for (provider, source) in scan_sources {
        let volume_id = (host.volume_id)(&source.dir)?;
        let absent = source.files.is_none();
        let files = source
            .files
            .into_iter()
            .flatten()
            .map(|file| KeptFile {
                path: String::new(),
                records: file.records,
                malformed: Vec::new(),
            })
            .collect();
        scanned.push(ScannedDir {
            provider,
            dir: source.dir,
            volume_id,
            files,
            absent,
            walked: None,
            status: Some(source.status),
            message: source.message,
            ..ScannedDir::default()
        });
    }
    let before_kilo = scanned
        .iter()
        .position(|dir| dir.provider == "kilo")
        .unwrap_or(scanned.len());
    for (index, account) in instances.cursor_scans.iter().enumerate() {
        scanned.insert(before_kilo + index, cursor_dir(account, host)?);
    }

    // Saved usage of deleted transcripts still aggregates and deduplicates.
    #[allow(clippy::cast_precision_loss)]
    let retained_since = window_start.max(cutoff);
    {
        let saved = state.saved(state_dir);
        for dir in &mut scanned {
            let live: HashSet<String> = dir.files.iter().map(|file| file.path.clone()).collect();
            let mut folders: HashMap<&str, bool> = HashMap::new();
            for (path, entry) in saved.entries() {
                if entry.provider != dir.provider
                    || entry.mtime_ms < retained_since
                    || live.contains(path)
                {
                    continue;
                }
                let folder = folder_of(path);
                if !*folders
                    .entry(folder)
                    .or_insert_with(|| is_within(folder, &dir.dir))
                {
                    continue;
                }
                dir.files.push(KeptFile {
                    path: path.to_string(),
                    records: with_tail(entry),
                    malformed: entry.malformed_records.clone(),
                });
            }
        }
    }
    for dir in &mut scanned {
        let mut kept = Vec::with_capacity(dir.files.len());
        for file in std::mem::take(&mut dir.files) {
            kept.extend(keep_file(file, &keep)?);
        }
        dir.files = kept;
    }

    // Usage two transcripts share counts in the first one, so saved files take the order an
    // exact scan reads them in: walked files in walk order, then the directory's deleted files.
    for dir in &scanned {
        let Some(walked) = &dir.walked else {
            continue;
        };
        let mut saved = state.saved(state_dir);
        let members: Vec<&str> = saved
            .entries()
            .filter(|(path, entry)| {
                entry.provider == dir.provider && is_within(folder_of(path), &dir.dir)
            })
            .map(|(path, _)| path)
            .collect();
        if members.len() < 2 {
            continue;
        }
        let held: HashSet<&str> = members.iter().copied().collect();
        let listed: HashSet<&str> = walked.iter().map(String::as_str).collect();
        let target: Vec<String> = walked
            .iter()
            .map(String::as_str)
            .filter(|path| held.contains(path))
            .chain(
                members
                    .iter()
                    .copied()
                    .filter(|path| !listed.contains(path)),
            )
            .map(str::to_string)
            .collect();
        saved.reorder(&target);
    }

    // Codex service tiers of in-window records whose rollout never said them.
    let mut pending: Vec<&mut UsageRecord> = scanned
        .iter_mut()
        .filter(|dir| !from_memory && dir.provider == "codex")
        .flat_map(|dir| dir.files.iter_mut())
        .flat_map(|file| file.records.iter_mut())
        .filter(|record| {
            record.provider == "codex"
                && record.unresolved_service_tier_turn_id.is_some()
                && record.timestamp_ms >= window.window_start_ms
                && record.timestamp_ms < window_end_ms
        })
        .collect();
    if !pending.is_empty() {
        let requests: Vec<CodexUsageHistoryRequest> = pending
            .iter()
            .map(|record| CodexUsageHistoryRequest {
                session_id: record.session_id.clone(),
                native_turn_id: record
                    .unresolved_service_tier_turn_id
                    .clone()
                    .unwrap_or_default(),
                model: record.model.clone(),
            })
            .collect();
        let speeds = resolve_codex_service_tiers(scan.codex_history?, &requests)?;
        let mut resolved: HashMap<String, VecDeque<UsageRecord>> = HashMap::new();
        for (record, speed) in pending.iter_mut().zip(speeds) {
            if let Some(speed) = speed {
                record.unresolved_service_tier_turn_id = None;
                record.speed = speed;
                resolved
                    .entry(identity(record))
                    .or_default()
                    .push_back(record.clone());
            }
        }
        save_tiers(&mut state.saved(state_dir), &resolved);
    }

    scanned.extend(instances.unread.iter().map(|&provider| ScannedDir {
        provider,
        dir: provider.to_owned(),
        volume_id: String::new(),
        files: Vec::new(),
        absent: false,
        walked: None,
        status: Some("failed"),
        message: Some(UNREAD_MESSAGE.to_owned()),
        ..ScannedDir::default()
    }));

    let zone = time_zone.to_string();
    let mut aggregator = UsageAggregator::new(AggregateOptions {
        to_day: Box::new(move |timestamp_ms| {
            DayFormatter::new(&zone)
                .and_then(|formatter| formatter.day(timestamp_ms))
                .unwrap_or_default()
        }),
        since_day: window.since_day.clone(),
        until_day: window.until_day.clone(),
        rates: rates.table,
        price_overrides: Some(overrides),
        model_aliases: aliases,
        local_models: Some(scan.local_models.clone()),
        rate_model: Some(Box::new(|provider, model| match provider {
            "antigravity" => Some(antigravity_rate_model(model)),
            "pi" | "omp" => Some(crate::usage_pi::pi_rate_model(model).to_string()),
            "cursor" => Some(ortres_provider::cursor_models::cursor_rate_model(model)),
            _ => None,
        })),
        model_filter,
        hourly_window: window.hourly,
    });

    let shared = shared_sessions(
        scanned
            .iter()
            .flat_map(|dir| &dir.files)
            .map(|file| file.records.as_slice()),
    );
    let mut sources = Vec::new();
    for dir in &scanned {
        let mut scanned_files = 0u64;
        let mut skipped_files = 0u64;
        let mut malformed_records = 0usize;
        let mut session_ids: HashSet<String> = HashSet::new();
        let mut counted = false;
        for file in &dir.files {
            malformed_records += file.malformed.len();
            if file.records.is_empty() {
                skipped_files += 1;
                continue;
            }
            scanned_files += 1;
            for record in with_cross_file_keys(&file.records, &shared) {
                if aggregator.add(&record, Some(&dir.dir)) {
                    counted = true;
                    if !record.session_id.is_empty() {
                        session_ids.insert(record.session_id);
                    }
                }
            }
        }
        let source_message = dir
            .message
            .clone()
            .or_else(|| dir.absent.then(|| MISSING_MESSAGE.to_string()));
        let status = if dir.absent && scanned_files == 0 {
            "missing"
        } else if malformed_records > 0 {
            match dir.status {
                None | Some("ok") => "partial",
                Some(status) => status,
            }
        } else {
            dir.status.unwrap_or("ok")
        };
        let message = if malformed_records > 0 {
            let warning = format!(
                "{malformed_records} malformed or inconsistent usage record(s) were skipped; usage may be incomplete."
            );
            Some(match source_message.filter(|message| !message.is_empty()) {
                Some(message) => format!("{message} {warning}"),
                None => warning,
            })
        } else {
            source_message
        };
        let mut source = json!({
            "fingerprint": {
                "hostId": dir.host_id.as_deref().unwrap_or(scan.host_id),
                "provider": dir.provider,
                "resolvedHomePath": dir.dir,
                "volumeId": dir.volume_id,
            },
            "status": status,
            "scannedFiles": scanned_files,
            "skippedFiles": skipped_files,
            "malformedRecords": malformed_records,
            "distinctSessions": session_ids.len(),
            "message": message,
        });
        if dir.host_id.is_none()
            && let Some(id) = (host.physical_id)(&dir.dir, scan.desktop_host_scope)
        {
            source["fingerprint"]["physicalSourceId"] = id.into();
        }
        // A saved answer misses what changed since its scan, so the client must ask again.
        let is_saved = from_memory
            && counted
            && matches!(dir.provider, "claude" | "codex" | "grok" | "pi" | "omp");
        if dir.refreshing || is_saved {
            source["refreshing"] = true.into();
        }
        sources.push(source);
    }
    let aggregated = aggregator.finish()?;
    let parts = SummaryParts {
        buckets: aggregated.buckets,
        sources,
        pricing: rates.pricing,
    };
    Some((parts, from_memory))
}

/// One source of `CursorUsageAccounts.scan`. Its own volume names an account, not a directory.
fn cursor_dir(account: &ProviderUsageScan, host: &HostReads) -> Option<ScannedDir> {
    let files = account.files.iter().flatten().map(|file| KeptFile {
        path: file.path.clone(),
        records: file.records.iter().map(cursor_record).collect(),
        malformed: Vec::new(),
    });
    Some(ScannedDir {
        provider: "cursor",
        dir: account.dir.clone(),
        volume_id: match &account.volume_id {
            Some(volume) => volume.clone(),
            None => (host.volume_id)(&account.dir)?,
        },
        files: files.collect(),
        absent: account.files.is_none(),
        status: (account.status.as_deref() == Some("partial")).then_some("partial"),
        message: account.message.clone(),
        host_id: account.host_id.clone(),
        refreshing: account.refreshing == Some(true),
        ..ScannedDir::default()
    })
}

fn cursor_record(record: &ortres_provider::usage_record::UsageRecord) -> UsageRecord {
    UsageRecord {
        provider: record.provider.as_str().to_owned(),
        #[allow(clippy::cast_possible_truncation)]
        timestamp_ms: record.timestamp_ms as i64,
        model: record.model.clone(),
        rate_model: record.rate_model.clone(),
        session_id: record.session_id.clone(),
        totals: UsageTokenTotals {
            uncached_input_tokens: record.totals.uncached_input_tokens,
            cached_input_tokens: record.totals.cached_input_tokens,
            cache_creation_tokens: record.totals.cache_creation_tokens,
            output_tokens: record.totals.output_tokens,
            reasoning_tokens: record.totals.reasoning_tokens,
        },
        cache_creation_1h_tokens: record.cache_creation_1h_tokens,
        reported_cost_usd: record.reported_cost_usd,
        // Cursor names no speed.
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: record.dedupe_key.clone(),
    }
}

/// Writes resolved service tiers back to the cache entries holding those requests.
fn save_tiers(saved: &mut Saved, resolved: &HashMap<String, VecDeque<UsageRecord>>) {
    let matches = |record: &UsageRecord| {
        record.unresolved_service_tier_turn_id.is_some() && resolved.contains_key(&identity(record))
    };
    let changed: Vec<(String, Arc<CachedFile>)> = saved
        .entries()
        .filter(|(_, entry)| {
            entry.provider == "codex"
                && entry.records.iter().chain(&entry.tail_records).any(matches)
        })
        .map(|(path, entry)| (path.to_string(), entry.clone()))
        .collect();
    for (path, entry) in changed {
        let mut entry = CachedFile::clone(&entry);
        for record in entry
            .records
            .iter_mut()
            .chain(entry.tail_records.iter_mut())
        {
            if let Some(tier) = resolved.get(&identity(record)).and_then(VecDeque::front) {
                keep_tier(record, tier);
            }
        }
        saved.set(&path, Arc::new(entry));
    }
}

/// `UsageSummary` in Node's key order. `read_at` is `DateTime.formatIso(now)`.
pub fn summary_json(
    payload: &Value,
    buckets: Vec<Value>,
    sources: Vec<Value>,
    pricing: Value,
    read_at: &str,
    scan_duration_ms: u64,
) -> Option<Value> {
    let mut summary = Map::new();
    summary.insert("contractVersion".into(), USAGE_CONTRACT_VERSION.into());
    summary.insert("readAt".into(), read_at.into());
    for key in ["timeZone", "sinceDay", "untilDay"] {
        summary.insert(key.into(), payload.get(key)?.clone());
    }
    summary.insert("buckets".into(), Value::Array(buckets));
    summary.insert("sources".into(), Value::Array(sources));
    summary.insert("pricing".into(), pricing);
    summary.insert("scanDurationMs".into(), scan_duration_ms.into());
    if let Some(filter) = payload.get("modelFilter")
        && let Some(filter) = canonical_model_filter(Some(&model_filter_from_json(filter)?))
    {
        summary.insert("modelFilter".into(), filter.to_json());
    }
    Some(Value::Object(summary))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::path::PathBuf;

    fn golden_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/usage.claudeSummary")
    }

    /// Node's numbers are JS doubles; compare every number by value.
    fn numbers_as_f64(value: &Value) -> Value {
        match value {
            Value::Number(number) => json!(number.as_f64().unwrap()),
            Value::Array(items) => Value::Array(items.iter().map(numbers_as_f64).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), numbers_as_f64(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn relative(root: &str, path: &str) -> String {
        match path.strip_prefix(root) {
            Some(rest) => format!("<root>{}", rest.replace('\\', "/")),
            None => path.to_string(),
        }
    }

    fn golden_volume(dir: &str) -> Option<String> {
        Some(if Path::new(dir).exists() {
            "<volume>".to_string()
        } else {
            String::new()
        })
    }

    /// Runs [`scan_summary`] on a recorded `UsageService.readSummary` golden: the scenario's
    /// files and databases under a temp root, the recorder's host environment, every driver's
    /// default instance and the configured Claude instances, and compares whole summaries.
    fn summary_matches_node(name: &str) {
        let dir = golden_dir().join("..").join(name);
        let scenario: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("scenario.json")).unwrap())
                .unwrap();
        let golden = std::fs::read_to_string(dir.join("node.ndjson")).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root_path = std::fs::canonicalize(temp.path()).unwrap();
        let root = root_path.to_str().unwrap();
        let root = root.strip_prefix(r"\\?\").unwrap_or(root).to_string();
        let at = |path: &str| PathBuf::from(&root).join(path);
        for (path, content) in scenario["files"].as_object().unwrap() {
            std::fs::create_dir_all(at(path).parent().unwrap()).unwrap();
            std::fs::write(at(path), content.as_str().unwrap()).unwrap();
        }
        for (path, statements) in scenario
            .get("databases")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            std::fs::create_dir_all(at(path).parent().unwrap()).unwrap();
            let connection = rusqlite::Connection::open(at(path)).unwrap();
            for statement in statements.as_array().unwrap() {
                connection
                    .execute_batch(statement.as_str().unwrap())
                    .unwrap();
            }
        }
        let home = at("home");
        std::fs::create_dir_all(&home).unwrap();
        let home = home.to_str().unwrap().to_string();
        let under = |name: &str| {
            PathBuf::from(&home)
                .join(name)
                .to_str()
                .unwrap()
                .to_string()
        };
        let environment: HashMap<String, String> = [
            ("HOME", home.clone()),
            ("USERPROFILE", home.clone()),
            ("ORTRES_HOST_ID", "golden-host".to_string()),
            ("GROK_HOME", under("grok")),
            ("PI_CODING_AGENT_DIR", under("pi")),
            ("OPENCODE_DATA_DIR", under("opencode")),
            ("ANTIGRAVITY_DATA_DIR", under("antigravity")),
            ("XDG_CONFIG_HOME", under("config")),
            ("XDG_DATA_HOME", under("data")),
            ("APPDATA", under("config")),
            ("LOCALAPPDATA", under("local")),
            ("PATH", String::new()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
        let instance = |id: &str| UsageInstance {
            instance_id: id.to_string(),
            environment: environment.clone(),
        };
        let mut claude: Vec<(UsageInstance, Option<String>)> =
            scenario["settings"]["providerInstances"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, configured)| configured["driver"] == "claudeAgent")
                .map(|(id, configured)| {
                    let home_path = at(configured["config"]["homePath"].as_str().unwrap());
                    (instance(id), Some(home_path.to_str().unwrap().to_string()))
                })
                .collect();
        claude.push((instance("claudeAgent"), Some(String::new())));
        let instances = DriverInstances {
            claude,
            codex: vec![(instance("codex"), Some(CodexDirectoryConfig::default()))],
            grok: vec![instance("grok")],
            pi: vec![(instance("pi"), None)],
            omp: vec![(instance("omp"), None)],
            opencode: vec![instance("opencode")],
            muse_installed: Some(false),
            antigravity: vec![instance("antigravity")],
            cursor_has_api_key: Some(false),
            kilo: vec![instance("acpRegistry")],
            ..DriverInstances::default()
        };
        let host = HostReads {
            real_path: node_real_path,
            volume_id: golden_volume,
            physical_id: |_, _| None,
        };
        let history = rusqlite::Connection::open_in_memory().unwrap();
        let steps = scenario["steps"].as_array().unwrap();
        let lines: Vec<Value> = golden
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), steps.len());
        for (index, (step, expected)) in steps.iter().zip(&lines).enumerate() {
            let state_dir = at(&format!("state-{index}")).join("userdata");
            std::fs::create_dir_all(&state_dir).unwrap();
            if step.get("rates") != Some(&Value::Bool(false)) {
                std::fs::write(
                    state_dir.join("usage-model-rates.json"),
                    json!({
                        "fetchedAtMs": scenario["ratesFetchedAtMs"],
                        "document": scenario["rates"],
                    })
                    .to_string(),
                )
                .unwrap();
            }
            let local_models: HashSet<String> = step
                .get("localModels")
                .and_then(Value::as_array)
                .map(|models| {
                    models
                        .iter()
                        .map(|model| model.as_str().unwrap().to_string())
                        .collect()
                })
                .unwrap_or_default();
            let parts = scan_summary(
                &UsageScan {
                    payload: &step["input"],
                    settings: &scenario["settings"],
                    instances: &instances,
                    desktop_host_scope: None,
                    home_directory: &home,
                    host_id: "golden-host",
                    local_models: &local_models,
                    state_dir: state_dir.to_str().unwrap(),
                    codex_history: Some(&history),
                    state: &UsageState::default(),
                    retention_cutoff_ms: 0.0,
                },
                &host,
            )
            .unwrap_or_else(|| panic!("{}: handed back", step["name"]));
            let sources: Vec<Value> = parts
                .sources
                .into_iter()
                .map(|mut source| {
                    let path = source["fingerprint"]["resolvedHomePath"]
                        .as_str()
                        .unwrap()
                        .to_string();
                    source["fingerprint"]["resolvedHomePath"] = relative(&root, &path).into();
                    source
                })
                .collect();
            let buckets = parts
                .buckets
                .into_iter()
                .map(|mut bucket| {
                    let path = bucket["sourcePath"].as_str().unwrap().to_string();
                    bucket["sourcePath"] = relative(&root, &path).into();
                    bucket
                })
                .collect();
            let mut actual = summary_json(
                &step["input"],
                buckets,
                sources,
                parts.pricing,
                "<readAt>",
                0,
            )
            .unwrap();
            actual["scanDurationMs"] = "<scanDurationMs>".into();
            assert_eq!(
                numbers_as_f64(&actual),
                numbers_as_f64(&expected["summary"]),
                "{}",
                step["name"]
            );
        }
    }

    #[test]
    fn claude_summary_matches_node() {
        summary_matches_node("usage.claudeSummary");
    }

    /// Every driver with data, Codex's `sharedSessions` and malformed-only files included.
    #[test]
    fn full_summary_matches_node() {
        summary_matches_node("usage.fullSummary");
    }

    fn record(key: Option<&str>, output: u64) -> UsageRecord {
        UsageRecord {
            provider: "claude".into(),
            timestamp_ms: 0,
            model: "m".into(),
            rate_model: None,
            session_id: "s".into(),
            totals: crate::usage_pricing::UsageTokenTotals {
                output_tokens: output,
                ..Default::default()
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: crate::usage_pricing::UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: key.map(str::to_string),
        }
    }

    #[test]
    fn dedupe_within_file_merges_keyed_copies_in_place() {
        let kept = dedupe_within_file(vec![
            record(Some("a"), 3),
            record(None, 1),
            record(Some("a"), 264),
            record(None, 1),
        ]);
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0].totals.output_tokens, 264);
        assert_eq!(kept[1].dedupe_key, None);
    }

    fn scan_with(payload: &Value, scope: Option<&str>, dir: &Path) -> Option<SummaryParts> {
        scan_without(&[], payload, scope, dir)
    }

    fn scan_without(
        unread: &[&'static str],
        payload: &Value,
        scope: Option<&str>,
        dir: &Path,
    ) -> Option<SummaryParts> {
        let home = dir.to_str().unwrap();
        let instances = DriverInstances {
            claude: vec![(UsageInstance::default(), Some(String::new()))],
            muse_installed: Some(false),
            cursor_has_api_key: Some(false),
            unread: unread.to_vec(),
            ..DriverInstances::default()
        };
        scan_summary(
            &UsageScan {
                payload,
                settings: &json!({}),
                instances: &instances,
                desktop_host_scope: scope,
                home_directory: home,
                host_id: "h",
                local_models: &HashSet::new(),
                state_dir: home,
                codex_history: None,
                state: &UsageState::default(),
                retention_cutoff_ms: 0.0,
            },
            &HostReads::default(),
        )
    }

    #[test]
    fn says_whose_usage_it_did_not_read() {
        let home = tempfile::tempdir().unwrap();
        let day = json!({ "timeZone": "UTC", "sinceDay": "2026-08-01", "untilDay": "2026-08-01" });
        let part = scan_without(&["muse"], &day, None, home.path()).unwrap();
        let sources = part.sources.iter();
        let told: Vec<_> = sources
            .map(|source| {
                let provider = source["fingerprint"]["provider"].as_str().unwrap();
                (provider, source["status"].as_str().unwrap())
            })
            .collect();
        let expected = [("claude", "missing"), ("muse", "failed")];
        assert_eq!(told, expected);
        assert_eq!(part.sources[1]["message"], UNREAD_MESSAGE);
    }

    #[test]
    fn counts_cursor_accounts_read_without_node() {
        use ortres_provider::provider_cursor::server_cursor_usage_accounts::UsageScanFile;
        use ortres_provider::usage_record;
        let home = tempfile::tempdir().unwrap();
        let home = home.path().to_str().unwrap();
        let record = usage_record::UsageRecord {
            provider: usage_record::UsageProviderKind::Cursor,
            timestamp_ms: crate::iso::parse("2026-08-01T12:00:00.000Z").unwrap() as f64,
            model: "gpt-5".into(),
            rate_model: Some("gpt-5".into()),
            session_id: "chat".into(),
            totals: usage_record::UsageTokenTotals {
                output_tokens: 7,
                ..Default::default()
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: Some(0.25),
            speed: usage_record::UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: Some("cursor-account:a:k:0".into()),
        };
        let account = ProviderUsageScan {
            dir: "cursor-account:a".into(),
            host_id: Some("cursor.com".into()),
            volume_id: Some("a".into()),
            files: Some(vec![UsageScanFile {
                path: "cursor-account:a".into(),
                records: vec![record],
            }]),
            message: None,
            status: Some("ok".into()),
            refreshing: Some(true),
        };
        let unread = ProviderUsageScan {
            dir: "cursor-account".into(),
            host_id: None,
            volume_id: None,
            files: None,
            message: Some("Cursor account usage could not be read.".into()),
            status: None,
            refreshing: None,
        };
        let instances = DriverInstances {
            muse_installed: Some(false),
            cursor_has_api_key: Some(false),
            cursor_scans: vec![account, unread],
            ..DriverInstances::default()
        };
        let summary = scan_summary(
            &UsageScan {
                payload: &json!({ "timeZone": "UTC", "sinceDay": "2026-08-01", "untilDay": "2026-08-01" }),
                settings: &json!({}),
                instances: &instances,
                desktop_host_scope: None,
                home_directory: home,
                host_id: "h",
                local_models: &HashSet::new(),
                state_dir: home,
                codex_history: None,
                state: &UsageState::default(),
                retention_cutoff_ms: 0.0,
            },
            &HostReads::default(),
        )
        .unwrap();
        assert_eq!(
            summary.sources,
            [
                json!({
                    "fingerprint": {
                        "hostId": "cursor.com",
                        "provider": "cursor",
                        "resolvedHomePath": "cursor-account:a",
                        "volumeId": "a",
                    },
                    "status": "ok",
                    "scannedFiles": 1,
                    "skippedFiles": 0,
                    "malformedRecords": 0,
                    "distinctSessions": 1,
                    "message": null,
                    "refreshing": true,
                }),
                json!({
                    "fingerprint": {
                        "hostId": "h",
                        "provider": "cursor",
                        "resolvedHomePath": "cursor-account",
                        "volumeId": "",
                    },
                    "status": "missing",
                    "scannedFiles": 0,
                    "skippedFiles": 0,
                    "malformedRecords": 0,
                    "distinctSessions": 0,
                    "message": "Cursor account usage could not be read.",
                }),
            ]
        );
        assert_eq!(summary.buckets.len(), 1);
        assert_eq!(summary.buckets[0]["provider"], "cursor");
        assert_eq!(summary.buckets[0]["model"], "gpt-5");
    }

    #[test]
    fn hands_back_what_rust_cannot_read_as_node_does() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let days = |zone: &str, since: &str, until: &str| json!({ "timeZone": zone, "sinceDay": since, "untilDay": until });
        let utc = days("UTC", "2026-08-01", "2026-08-01");
        // A missing default Claude home is answered: one `missing` source.
        let part = scan_with(&utc, None, dir).unwrap();
        assert_eq!(part.sources.len(), 1);
        assert_eq!(part.sources[0]["status"], "missing");
        assert_eq!(part.pricing["status"], "unavailable");
        // A desktop host scope is answered too.
        let scoped = scan_with(&utc, Some("scope"), dir).unwrap();
        assert_eq!(scoped.sources.len(), 1);
        // A zone whose rules differ between jiff and Node's ICU.
        assert!(scan_with(&days("Asia/Tehran", "2026-08-01", "2026-08-01"), None, dir).is_none());
        // Window errors stay with usage_summary::window_error.
        assert!(scan_with(&days("UTC", "2026-08-02", "2026-08-01"), None, dir).is_none());
        // A rates file serde_json cannot read.
        let rates = dir.join("usage-model-rates.json");
        std::fs::write(&rates, "[".repeat(200)).unwrap();
        assert!(scan_with(&utc, None, dir).is_none());
        // A fractional fetchedAtMs.
        std::fs::write(
            &rates,
            r#"{"fetchedAtMs":1.5,"document":{"m":{"input_cost_per_token":1,"output_cost_per_token":1}}}"#,
        )
        .unwrap();
        assert!(scan_with(&utc, None, dir).is_none());
        // A document without rates leaves pricing unavailable, as in Node.
        std::fs::write(&rates, r#"{"fetchedAtMs":1,"document":{}}"#).unwrap();
        assert_eq!(
            scan_with(&utc, None, dir).unwrap().pricing["status"],
            "unavailable"
        );
    }

    #[test]
    fn missing_volume_is_empty_and_windows_volume_hands_back() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("nope");
        assert_eq!(
            node_volume_id(missing.to_str().unwrap()),
            Some(String::new())
        );
        let existing = node_volume_id(temp.path().to_str().unwrap());
        assert!(existing.is_some_and(|id| id.contains(':')));
    }

    #[test]
    fn stat_numbers_print_as_node_prints_them() {
        assert_eq!(js_number(MAX_SAFE_INTEGER), "9007199254740991");
        assert_eq!(js_number(9_007_199_254_740_993), "9007199254740992");
        assert_eq!(js_number(12_947_848_930_105_524), "12947848930105524");
        assert_eq!(js_number(u64::MAX), "18446744073709552000");
    }

    fn codex(session: &str, timestamp_ms: i64, output: u64) -> UsageRecord {
        UsageRecord {
            provider: "codex".into(),
            timestamp_ms,
            model: "gpt-\"fake\"".into(),
            rate_model: None,
            session_id: session.into(),
            totals: crate::usage_pricing::UsageTokenTotals {
                uncached_input_tokens: 10,
                cached_input_tokens: 2,
                cache_creation_tokens: 0,
                output_tokens: output,
                reasoning_tokens: 1,
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: crate::usage_pricing::UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: None,
        }
    }

    /// `sharedSessions` and the per-file keys `scanSummary` gives a shared session's records.
    #[test]
    fn cross_file_sessions_dedupe_moved_copies() {
        let claude = UsageRecord {
            provider: "claude".into(),
            ..codex("both", 1, 1)
        };
        let first = vec![
            codex("moved", 1000, 5),
            codex("moved", 1000, 5),
            codex("", 1, 1),
            claude.clone(),
        ];
        let second = vec![
            codex("solo", 1, 1),
            codex("moved", 1000, 5),
            codex("", 1, 1),
            claude,
        ];
        let third = vec![codex("solo", 2, 1)];
        let shared = shared_sessions([first.as_slice(), second.as_slice(), third.as_slice()]);
        assert_eq!(
            shared,
            HashSet::from(["moved".to_string(), "solo".to_string()])
        );

        let key = r#"["codex","moved",1000,"gpt-\"fake\"",{"uncachedInputTokens":10,"cachedInputTokens":2,"cacheCreationTokens":0,"outputTokens":5,"reasoningTokens":1}]"#;
        let keyed = with_cross_file_keys(&first, &shared);
        assert_eq!(
            keyed[0].dedupe_key.as_deref(),
            Some(format!("{key}:1").as_str())
        );
        assert_eq!(
            keyed[1].dedupe_key.as_deref(),
            Some(format!("{key}:2").as_str())
        );
        assert_eq!(keyed[2].dedupe_key, None);
        assert_eq!(keyed[3].dedupe_key, None);
        let keyed = with_cross_file_keys(&second, &shared);
        assert_eq!(
            keyed[1].dedupe_key.as_deref(),
            Some(format!("{key}:1").as_str())
        );
        assert!(
            keyed[0]
                .dedupe_key
                .as_deref()
                .is_some_and(|key| key.ends_with(":1"))
        );

        // A session seen in one file only, even split by other sessions, is not shared.
        let interleaved = vec![codex("a", 1, 1), codex("b", 1, 1), codex("a", 2, 1)];
        assert!(shared_sessions([interleaved.as_slice()]).is_empty());
    }
}
