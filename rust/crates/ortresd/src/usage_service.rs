//! The Claude Code part of `scanSummary` (apps/server/src/usage/UsageService.ts) on a cold
//! service: no scan cache in memory or on disk, so every transcript is read whole and nothing
//! is answered "from memory".
//!
//! [`claude_summary_part`] resolves the Claude transcript directories (`resolveTranscriptDirs`
//! for the `claude` reader), scans each one (`scanTranscriptDir` + `readFileRecords`, with
//! `dedupeWithinFile`), keeps the records `scanSummary` keeps for the window, adds them to the
//! [`UsageAggregator`] and writes each directory's `UsageSource`. [`load_saved_rates`] is
//! `loadSavedRates` and the `pricing()` it feeds. [`summary_json`] assembles the `UsageSummary`.
//!
//! This is not wired into `server.getUsageSummary` yet. Node's answer also holds a source for
//! every other built-in usage driver (Codex, Grok, Pi, Omp, OpenCode, Muse, Antigravity, Cursor,
//! Kilo), each with a default instance that is always present, and `localModels` comes from
//! Node's live provider registry. Until those are ported every summary stays with Node.
//!
//! `None` hands back to Node: a directory whose volume id or real path Rust cannot produce as
//! Node does, a desktop host scope (`physicalSourceId`), anything the transcript reader hands
//! back, a zone [`DayFormatter`] does not cover, and a rates file Rust does not decode exactly.
#![allow(dead_code)]

use crate::usage_aggregator::{AggregateOptions, UsageAggregator, in_window};
use crate::usage_pricing::{PriceOverride, RateTable, override_rate_table, parse_rate_table};
use crate::usage_records::{
    UsageModelFilter, UsageModelSelector, UsageRecord, canonical_model_filter, merge_usage_copies,
    resolve_model_aliases,
};
use crate::usage_summary::DayFormatter;
use crate::usage_transcript::{CLAUDE_FORMAT, list_transcript_files, read_transcript_records};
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
/// `Number.MAX_SAFE_INTEGER`: above it `${dev}:${ino}` loses digits in Node.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// One Claude provider instance, as `usageInstances` builds it: its decoded `homePath`
/// (`None` when the config did not decode) and the merged `CLAUDE_CONFIG_DIR`.
#[derive(Debug, Clone)]
pub struct ClaudeInstance {
    pub home_path: Option<String>,
    pub claude_config_dir: Option<String>,
}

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
    volume_id_of(&metadata)
}

#[cfg(unix)]
fn volume_id_of(metadata: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let (dev, ino) = (metadata.dev(), metadata.ino());
    (dev <= MAX_SAFE_INTEGER && ino <= MAX_SAFE_INTEGER).then(|| format!("{dev}:{ino}"))
}

/// libuv's Windows `st_dev`/`st_ino` need the volume serial and file index, which std does not
/// expose on stable.
#[cfg(not(unix))]
fn volume_id_of(_metadata: &std::fs::Metadata) -> Option<String> {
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

/// One scanned Claude directory: `ScannedDir` with the files `filesByDir` keeps.
struct ScannedDir {
    dir: String,
    volume_id: String,
    /// `None` when the directory does not exist (`files: null`).
    files: Option<Vec<Vec<UsageRecord>>>,
    unread: u64,
}

/// `scanTranscriptDir` on a cold cache, then `filesByDir`'s window filter.
fn scan_dir(
    dir: String,
    volume_id: String,
    window: &Window,
    keep: &dyn Fn(i64) -> bool,
) -> Option<ScannedDir> {
    if std::fs::metadata(&dir).is_err() {
        return Some(ScannedDir {
            dir,
            volume_id,
            files: None,
            unread: 0,
        });
    }
    let listing = list_transcript_files(&dir, window.window_start_ms as f64, None)?;
    let mut unread = listing.failed_paths;
    let mut files = Vec::new();
    for file in &listing.files {
        let Some(parsed) = read_transcript_records(&file.path, &CLAUDE_FORMAT, None)? else {
            unread += 1;
            continue;
        };
        let mut records = dedupe_within_file(parsed.records);
        records.extend(parsed.tail_records);
        // A keyed copy outside the window still claims its key, so a later copy is not counted.
        records.retain(|record| record.dedupe_key.is_some() || keep(record.timestamp_ms));
        if !records.is_empty() {
            files.push(records);
        }
    }
    Some(ScannedDir {
        dir,
        volume_id,
        files: Some(files),
        unread,
    })
}

/// The Claude part of a cold `scanSummary`.
pub struct ClaudeSummaryPart {
    /// `UsageBucket`s of every Claude record; Claude is the first usage driver, so these are
    /// the buckets of a summary no other driver adds to.
    pub buckets: Vec<Value>,
    /// The `UsageSource` of each Claude directory, in Node's order.
    pub sources: Vec<Value>,
    /// `UsagePricing`.
    pub pricing: Value,
}

pub struct ClaudeScan<'a> {
    /// A `server.getUsageSummary` payload.
    pub payload: &'a Value,
    /// The server settings (`usagePriceOverrides`, `usageModelAliases`).
    pub settings: &'a Value,
    /// Configured Claude instances in `providerInstances` order; the driver's default
    /// instance is added after them.
    pub instances: &'a [ClaudeInstance],
    /// The host's `CLAUDE_CONFIG_DIR`, for the default instance.
    pub host_claude_config_dir: Option<&'a str>,
    /// `ORTRES_DESKTOP_HOST_SCOPE`.
    pub desktop_host_scope: Option<&'a str>,
    pub home_directory: &'a str,
    pub host_id: &'a str,
    pub local_models: &'a HashSet<String>,
    pub state_dir: &'a Path,
}

/// See the module docs. `None` hands back to Node.
pub fn claude_summary_part(scan: &ClaudeScan<'_>, host: &HostReads) -> Option<ClaudeSummaryPart> {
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
    let window = window(scan.payload)?;
    let time_zone = scan.payload.get("timeZone")?.as_str()?;
    let formatter = DayFormatter::new(time_zone)?;
    let model_filter = match scan.payload.get("modelFilter") {
        None => None,
        Some(filter) => canonical_model_filter(Some(&model_filter_from_json(filter)?)),
    };
    let overrides = override_rate_table(&price_overrides(scan.settings)?);
    let aliases = resolve_model_aliases(&model_aliases(scan.settings)?);
    let rates = load_saved_rates(scan.state_dir)?;

    // resolveTranscriptDirs for the claude reader.
    let default_instance = ClaudeInstance {
        home_path: Some(String::new()),
        claude_config_dir: scan.host_claude_config_dir.map(str::to_string),
    };
    let mut dirs: Vec<(String, String)> = Vec::new();
    for instance in scan.instances.iter().chain([&default_instance]) {
        for directory in crate::usage_transcript::claude_usage_directories(
            instance.home_path.as_deref(),
            instance.claude_config_dir.as_deref(),
            scan.home_directory,
        )? {
            let dir = (host.real_path)(&directory)?;
            let volume_id = (host.volume_id)(&dir)?;
            if dirs.iter().all(|(seen, _)| *seen != dir) {
                dirs.push((dir, volume_id));
            }
        }
    }

    // Every day a record lands on must be one DayFormatter writes as Node does.
    let day = |timestamp_ms: i64| formatter.day(timestamp_ms);
    let keep = |timestamp_ms: i64| match window.hourly {
        Some(exact) => in_window(&|_| String::new(), "", "", Some(exact), timestamp_ms),
        None => day(timestamp_ms).is_some_and(|day| {
            day.as_str() >= window.since_day.as_str() && day.as_str() <= window.until_day.as_str()
        }),
    };
    let mut scanned = Vec::new();
    for (dir, volume_id) in dirs {
        scanned.push(scan_dir(dir, volume_id, &window, &keep)?);
    }
    let all_days_known = scanned
        .iter()
        .flat_map(|dir| dir.files.iter().flatten().flatten())
        .all(|record| day(record.timestamp_ms).is_some());
    if !all_days_known {
        return None;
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
        // The claude reader has no `rateModel`.
        rate_model: None,
        model_filter,
        hourly_window: window.hourly,
    });

    let mut sources = Vec::new();
    for dir in &scanned {
        let mut scanned_files = 0u64;
        let mut session_ids: HashSet<&str> = HashSet::new();
        for file in dir.files.iter().flatten() {
            scanned_files += 1;
            for record in file {
                if aggregator.add(record, Some(&dir.dir)) && !record.session_id.is_empty() {
                    session_ids.insert(&record.session_id);
                }
            }
        }
        let (status, message) = match (&dir.files, dir.unread) {
            (None, _) => ("missing", Value::from(MISSING_MESSAGE)),
            (Some(_), 0) => ("ok", Value::Null),
            (Some(_), unread) => (
                "partial",
                Value::from(format!(
                    "{unread} transcript path(s) could not be read; usage may be incomplete."
                )),
            ),
        };
        sources.push(json!({
            "fingerprint": {
                "hostId": scan.host_id,
                "provider": "claude",
                "resolvedHomePath": dir.dir,
                "volumeId": dir.volume_id,
            },
            "status": status,
            "scannedFiles": scanned_files,
            "skippedFiles": 0,
            "malformedRecords": 0,
            "distinctSessions": session_ids.len(),
            "message": message,
        }));
    }
    let aggregated = aggregator.finish()?;
    Some(ClaudeSummaryPart {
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
#[allow(clippy::expect_used, clippy::unwrap_used)]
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

    #[test]
    fn claude_summary_matches_node() {
        let scenario: Value = serde_json::from_str(
            &std::fs::read_to_string(golden_dir().join("scenario.json")).unwrap(),
        )
        .unwrap();
        let golden = std::fs::read_to_string(golden_dir().join("node.ndjson")).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_str().unwrap().to_string();
        for (path, content) in scenario["files"].as_object().unwrap() {
            let at = temp.path().join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, content.as_str().unwrap()).unwrap();
        }
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let instances: Vec<ClaudeInstance> = scenario["settings"]["providerInstances"]
            .as_object()
            .unwrap()
            .values()
            .filter(|instance| instance["driver"] == "claudeAgent")
            .map(|instance| ClaudeInstance {
                home_path: Some(
                    temp.path()
                        .join(instance["config"]["homePath"].as_str().unwrap())
                        .to_str()
                        .unwrap()
                        .to_string(),
                ),
                claude_config_dir: None,
            })
            .collect();
        let host = HostReads {
            real_path: node_real_path,
            volume_id: golden_volume,
        };
        let steps = scenario["steps"].as_array().unwrap();
        let lines: Vec<Value> = golden
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), steps.len());
        for (index, (step, expected)) in steps.iter().zip(&lines).enumerate() {
            let state_dir = temp.path().join(format!("state-{index}"));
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
            let part = claude_summary_part(
                &ClaudeScan {
                    payload: &step["input"],
                    settings: &scenario["settings"],
                    instances: &instances,
                    host_claude_config_dir: None,
                    desktop_host_scope: None,
                    home_directory: home.to_str().unwrap(),
                    host_id: "golden-host",
                    local_models: &local_models,
                    state_dir: &state_dir,
                },
                &host,
            )
            .expect("handed back");
            let expected = &expected["summary"];
            let mut sources: Vec<Value> = part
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
            // The other drivers' sources are Node's; Rust writes the Claude ones.
            let claude_count = sources.len();
            let expected_sources = expected["sources"].as_array().unwrap();
            assert!(
                expected_sources
                    .iter()
                    .skip(claude_count)
                    .all(|source| source["fingerprint"]["provider"] != "claude"),
                "{}",
                step["name"]
            );
            sources.extend(expected_sources.iter().skip(claude_count).cloned());
            let buckets = part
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
                part.pricing,
                "<readAt>",
                0,
            )
            .unwrap();
            actual["scanDurationMs"] = "<scanDurationMs>".into();
            assert_eq!(
                numbers_as_f64(&actual),
                numbers_as_f64(expected),
                "{}",
                step["name"]
            );
        }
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

    fn scan_with(payload: &Value, scope: Option<&str>, dir: &Path) -> Option<ClaudeSummaryPart> {
        let home = dir.to_str().unwrap();
        claude_summary_part(
            &ClaudeScan {
                payload,
                settings: &json!({}),
                instances: &[],
                host_claude_config_dir: None,
                desktop_host_scope: scope,
                home_directory: home,
                host_id: "h",
                local_models: &HashSet::new(),
                state_dir: dir,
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
        if cfg!(unix) {
            assert!(existing.is_some_and(|id| id.contains(':')));
        } else {
            assert_eq!(existing, None);
        }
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
