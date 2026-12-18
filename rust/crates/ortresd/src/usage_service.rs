//! `scanSummary` (apps/server/src/usage/UsageService.ts) on a cold service: no scan cache in
//! memory or on disk, so every transcript is read whole and nothing is answered "from memory".
//!
//! [`scan_summary`] covers every built-in usage driver, in `BUILT_IN_USAGE_DRIVERS` order:
//! - `resolveTranscriptDirs` for the transcript readers (Claude, Codex, Grok, Pi, Omp; Muse lists
//!   nothing without an installed binary), then `scanTranscriptDir` + `readFileRecords` with
//!   `dedupeWithinFile`, each format's malformed records and the `partial` status of unread
//!   paths;
//! - the scan readers (OpenCode, Antigravity, Kilo; Cursor returns nothing without an API key);
//! - `filesByDir`'s window filter, `skippedFiles` / `malformedRecords`, Codex service tiers
//!   resolved within `[windowStartMs, windowEndMs)` from the Ortres database, `sharedSessions`
//!   and its cross-file keys, the [`UsageAggregator`] and one `UsageSource` per directory,
//!   `missing` ones included.
//!
//! [`load_saved_rates`] is `loadSavedRates` and the `pricing()` it feeds (Node no longer fetches
//! rates). [`summary_json`] assembles the `UsageSummary`.
//!
//! `crate::usage_instances::answer` wires it into `server.getUsageSummary`: it builds the
//! instances, proves Muse and Cursor absent, and asks Node whether its service is cold.
//!
//! `None` hands back to Node: a directory whose volume id or real path Rust cannot produce as
//! Node does, a desktop host scope
//! (`physicalSourceId`), a Muse installation or a Cursor API key, Pi/Omp `launchArgs`, anything
//! a reader hands back, a zone [`DayFormatter`] does not cover, and a rates file Rust does not
//! decode exactly.
#![allow(dead_code)]

use crate::usage_aggregator::{AggregateOptions, UsageAggregator};
use crate::usage_antigravity::{AntigravityInstance, antigravity_rate_model, antigravity_sources};
use crate::usage_codex::{CodexDirectoryConfig, codex_usage_directories};
use crate::usage_codex_history::{CodexUsageHistoryRequest, resolve_codex_service_tiers};
use crate::usage_opencode::{ScanDriver, ScanSource, scan_reader_sources};
use crate::usage_pi::{PiEnvironment, pi_usage_directories};
use crate::usage_pricing::{PriceOverride, RateTable, override_rate_table, parse_rate_table};
use crate::usage_records::{
    UsageModelFilter, UsageModelSelector, UsageRecord, canonical_model_filter, merge_usage_copies,
    resolve_model_aliases,
};
use crate::usage_summary::DayFormatter;
use crate::usage_transcript::{
    CLAUDE_FORMAT, GROK_FORMAT, list_transcript_files, read_codex_transcript_records,
    read_pi_transcript_records, read_transcript_records,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// `USAGE_CONTRACT_VERSION` in packages/contracts/src/usage.ts.
pub const USAGE_CONTRACT_VERSION: u64 = 6;
const LOCAL_RATES_SOURCE: &str = "local-cache";
/// mtime slack includes writes just before local midnight on the window's first day.
const MTIME_SLACK_MS: i64 = 36 * 60 * 60 * 1000;
const DAY_MS: i64 = 86_400_000;
const MISSING_MESSAGE: &str = "No transcript directory on this environment.";
/// `Number.MAX_SAFE_INTEGER`: above it `${dev}:${ino}` prints a rounded double in Node.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// What Node reads off the host for a directory. Tests replace these; the defaults are
/// [`node_real_path`] and [`node_volume_id`].
pub struct HostReads {
    pub real_path: fn(&str) -> Option<String>,
    pub volume_id: fn(&str) -> Option<String>,
}

impl Default for HostReads {
    fn default() -> Self {
        HostReads {
            real_path: node_real_path,
            volume_id: node_volume_id,
        }
    }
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
    pub antigravity: Vec<UsageInstance>,
    /// `Some(false)` when no Cursor instance has an API key (`CURSOR_API_KEY` or a stored
    /// sign-in), so the reader returns no source. Anything else hands back: account usage is
    /// fetched from cursor.com.
    pub cursor_has_api_key: Option<bool>,
    pub kilo: Vec<UsageInstance>,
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
}

/// One kept file: its records and malformed-record timestamps within the window.
struct KeptFile {
    records: Vec<UsageRecord>,
    malformed: Vec<i64>,
}

/// `ScannedDir`, with the files `filesByDir` keeps.
struct ScannedDir {
    provider: &'static str,
    dir: String,
    volume_id: String,
    /// `None` is `files: null`.
    files: Option<Vec<KeptFile>>,
    status: Option<&'static str>,
    message: Option<String>,
}

/// The transcript readers' formats.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Claude,
    Codex,
    Grok,
    Pi(&'static str),
}

/// `readFileRecords` on a cold cache: the records with the tail after them, and the malformed
/// timestamps. `Some(None)` is a failed read, `None` hands back.
fn read_file(path: &str, format: Format) -> Option<Option<(Vec<UsageRecord>, Vec<i64>)>> {
    let (result, malformed) = match format {
        Format::Claude | Format::Grok => {
            let format = if format == Format::Claude {
                &CLAUDE_FORMAT
            } else {
                &GROK_FORMAT
            };
            let Some(result) = read_transcript_records(path, format, None)? else {
                return Some(None);
            };
            (result, Vec::new())
        }
        Format::Codex => {
            let Some(read) = read_codex_transcript_records(path, None)? else {
                return Some(None);
            };
            (read.result, read.malformed_records)
        }
        Format::Pi(provider) => {
            let Some(read) = read_pi_transcript_records(path, provider, None)? else {
                return Some(None);
            };
            (read.result, Vec::new())
        }
    };
    let mut records = dedupe_within_file(result.records);
    records.extend(result.tail_records);
    Some(Some((records, malformed)))
}

/// `filesByDir`'s window filter: a keyed copy outside the window still claims its key, so a
/// later copy is not counted. `None` hands back a day Rust cannot place.
fn keep_file(
    mut records: Vec<UsageRecord>,
    malformed: Vec<i64>,
    keep: &dyn Fn(i64) -> Option<bool>,
) -> Option<Option<KeptFile>> {
    let mut kept = Vec::with_capacity(records.len());
    for record in records.drain(..) {
        if record.dedupe_key.is_some() || keep(record.timestamp_ms)? {
            kept.push(record);
        }
    }
    let mut kept_malformed = Vec::new();
    for timestamp in malformed {
        if keep(timestamp)? {
            kept_malformed.push(timestamp);
        }
    }
    Some(
        (!kept.is_empty() || !kept_malformed.is_empty()).then_some(KeptFile {
            records: kept,
            malformed: kept_malformed,
        }),
    )
}

/// `scanTranscriptDir` on a cold cache, then `filesByDir`.
fn scan_transcript_dir(
    provider: &'static str,
    format: Format,
    dir: String,
    volume_id: String,
    file_name: Option<&str>,
    window_start_ms: i64,
    keep: &dyn Fn(i64) -> Option<bool>,
) -> Option<ScannedDir> {
    let mut scanned = ScannedDir {
        provider,
        dir,
        volume_id,
        files: None,
        status: None,
        message: None,
    };
    if std::fs::metadata(&scanned.dir).is_err() {
        return Some(scanned);
    }
    #[allow(clippy::cast_precision_loss)]
    let listing = list_transcript_files(&scanned.dir, window_start_ms as f64, file_name)?;
    let mut unread = listing.failed_paths;
    let mut files = Vec::new();
    for file in &listing.files {
        let Some((records, malformed)) = read_file(&file.path, format)? else {
            unread += 1;
            continue;
        };
        if let Some(kept) = keep_file(records, malformed, keep)? {
            files.push(kept);
        }
    }
    scanned.files = Some(files);
    if unread > 0 {
        scanned.status = Some("partial");
        scanned.message = Some(format!(
            "{unread} transcript path(s) could not be read; usage may be incomplete."
        ));
    }
    Some(scanned)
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

/// `scanSummary` on a cold service (no scan cache in memory or on disk, so every transcript is
/// read whole and nothing is answered "from memory"), over every built-in usage driver. `None`
/// hands back to Node.
pub fn scan_summary(scan: &UsageScan<'_>, host: &HostReads) -> Option<SummaryParts> {
    if !crate::usage_summary::is_valid_input(scan.payload)
        || crate::usage_summary::window_error(scan.payload).is_some()
    {
        return None;
    }
    if scan
        .desktop_host_scope
        .is_some_and(|scope| !scope.trim().is_empty())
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
    let mut seen: Vec<(&str, String)> = Vec::new();
    let mut scanned: Vec<ScannedDir> = Vec::new();
    for (provider, format, directory, file_name) in transcript_dirs {
        let dir = (host.real_path)(&directory)?;
        let volume_id = (host.volume_id)(&dir)?;
        if seen
            .iter()
            .any(|(known, path)| *known == provider && *path == dir)
        {
            continue;
        }
        seen.push((provider, dir.clone()));
        scanned.push(scan_transcript_dir(
            provider,
            format,
            dir,
            volume_id,
            file_name,
            window.window_start_ms,
            &keep,
        )?);
    }
    // A cold scan keeps no file outside the directory it read it from, unless one directory of
    // a provider lies within another; then Node's saved files cross over.
    for (index, (provider, dir)) in seen.iter().enumerate() {
        if seen.iter().enumerate().any(|(other, (known, path))| {
            other != index && known == provider && is_within(path, dir)
        }) {
            return None;
        }
    }

    // The scan readers, in BUILT_IN_USAGE_DRIVERS order (Cursor returns no source here).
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
        let files = match source.files {
            None => None,
            Some(files) => {
                let mut kept = Vec::new();
                for file in files {
                    if let Some(file) = keep_file(file.records, Vec::new(), &keep)? {
                        kept.push(file);
                    }
                }
                Some(kept)
            }
        };
        scanned.push(ScannedDir {
            provider,
            dir: source.dir,
            volume_id,
            files,
            status: Some(source.status),
            message: source.message,
        });
    }

    // Codex service tiers of in-window records whose rollout never said them.
    let mut pending: Vec<&mut UsageRecord> = scanned
        .iter_mut()
        .filter(|dir| dir.provider == "codex")
        .flat_map(|dir| dir.files.iter_mut().flatten())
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
        for (record, speed) in pending.iter_mut().zip(speeds) {
            if let Some(speed) = speed {
                record.unresolved_service_tier_turn_id = None;
                record.speed = speed;
            }
        }
    }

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
            _ => None,
        })),
        model_filter,
        hourly_window: window.hourly,
    });

    let shared = shared_sessions(
        scanned
            .iter()
            .flat_map(|dir| dir.files.iter().flatten())
            .map(|file| file.records.as_slice()),
    );
    let mut sources = Vec::new();
    for dir in &scanned {
        let mut scanned_files = 0u64;
        let mut skipped_files = 0u64;
        let mut malformed_records = 0usize;
        let mut session_ids: HashSet<String> = HashSet::new();
        for file in dir.files.iter().flatten() {
            malformed_records += file.malformed.len();
            if file.records.is_empty() {
                skipped_files += 1;
                continue;
            }
            scanned_files += 1;
            for record in with_cross_file_keys(&file.records, &shared) {
                if aggregator.add(&record, Some(&dir.dir)) && !record.session_id.is_empty() {
                    session_ids.insert(record.session_id);
                }
            }
        }
        let source_message = dir
            .message
            .clone()
            .or_else(|| dir.files.is_none().then(|| MISSING_MESSAGE.to_string()));
        let status = if dir.files.is_none() && scanned_files == 0 {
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
        sources.push(json!({
            "fingerprint": {
                "hostId": scan.host_id,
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
        }));
    }
    let aggregated = aggregator.finish()?;
    Some(SummaryParts {
        buckets: aggregated.buckets,
        sources,
        pricing: rates.pricing,
    })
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
        };
        let host = HostReads {
            real_path: node_real_path,
            volume_id: golden_volume,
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
        let home = dir.to_str().unwrap();
        let instances = DriverInstances {
            claude: vec![(UsageInstance::default(), Some(String::new()))],
            muse_installed: Some(false),
            cursor_has_api_key: Some(false),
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
            },
            &HostReads::default(),
        )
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
        // physicalSourceId needs the desktop host scope.
        assert!(scan_with(&utc, Some("scope"), dir).is_none());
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
