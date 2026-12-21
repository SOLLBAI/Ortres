#![allow(dead_code)]

//! Port of `apps/server/src/provider/Drivers/antigravityUsageReader.ts` lines 341–595 (part 2 of 2).
//!
//! Declarations: `usageCandidates`, `CachedDatabase`, `makeAntigravityUsageCache`,
//! `readAntigravityUsage` (with `find`/`merge`/`append` union-find grouping). Part 1
//! (`mod.rs`, #2250) is docs-only upstream, so the part-1 proto/metadata types this
//! slice reads (`Metadata`, `UsageRecord`, `MODEL_IDS`, `isConcreteModel`,
//! `rememberModel`, `withRateModel`, `readDatabase` shape) are modelled locally below.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// `UsageRecord` totals (`@ortres/provider-core/server/usage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(rename = "uncachedInputTokens")]
    pub uncached_input_tokens: i64,
    #[serde(rename = "cachedInputTokens")]
    pub cached_input_tokens: i64,
    #[serde(rename = "cacheCreationTokens")]
    pub cache_creation_tokens: i64,
    #[serde(rename = "outputTokens")]
    pub output_tokens: i64,
    #[serde(rename = "reasoningTokens")]
    pub reasoning_tokens: i64,
}

/// `UsageRecord` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub provider: String,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "timestampMs")]
    pub timestamp_ms: i64,
    pub model: String,
    #[serde(rename = "rateModel", default, skip_serializing_if = "Option::is_none")]
    pub rate_model: Option<String>,
    pub totals: UsageTotals,
    #[serde(rename = "reportedCostUsd")]
    pub reported_cost_usd: Option<serde_json::Value>,
    pub speed: String,
    #[serde(rename = "dedupeKey")]
    pub dedupe_key: String,
}

/// `Fields` (`Map<number, FieldValue[]>`, `FieldValue = number | bigint | Uint8Array`).
pub type ProtoFields = std::collections::BTreeMap<u64, Vec<ProtoValue>>;

#[derive(Debug, Clone, PartialEq)]
pub enum ProtoValue {
    Number(i64),
    BigUintStr(String),
    Bytes(Vec<u8>),
}

/// `Metadata` (part 1, lines 184–189).
#[derive(Debug, Clone, PartialEq)]
pub struct Metadata {
    pub model: String,
    pub model_id: i64,
    pub timestamp_ms: Option<i64>,
    pub usages: Vec<ProtoFields>,
}

/// `UsageCandidate` (part 1, lines 225–231).
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCandidate {
    pub record: UsageRecord,
    pub model_id: i64,
    pub model_quality: i64,
    pub keys: Vec<String>,
    pub timestamp_quality: i64,
}

pub fn number_at(fields: &ProtoFields, key: u64) -> i64 {
    match fields.get(&key).and_then(|values| values.first()) {
        Some(ProtoValue::Number(value)) => *value,
        _ => 0,
    }
}

pub fn text_at(fields: &ProtoFields, key: u64) -> String {
    match fields.get(&key).and_then(|values| values.first()) {
        Some(ProtoValue::Bytes(bytes)) => String::from_utf8(bytes.clone())
            .map(|text| js_trim(&text).to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

/// `isConcreteModel` (part 1, lines 172–177).
pub fn is_concrete_model(model: &str) -> bool {
    // /^(?:gemini-\d|claude-(?:sonnet|opus|haiku)-\d|gpt-)/ and not the gemini-3-flash agent shapes.
    let concrete_prefix = if let Some(rest) = model.strip_prefix("gemini-") {
        rest.chars().next().is_some_and(|c| c.is_ascii_digit())
    } else if let Some(rest) = model.strip_prefix("claude-") {
        ["sonnet-", "opus-", "haiku-"].iter().any(|prefix| {
            rest.strip_prefix(prefix)
                .is_some_and(|tail| tail.chars().next().is_some_and(|c| c.is_ascii_digit()))
        })
    } else {
        model.starts_with("gpt-")
    };
    if !concrete_prefix {
        return false;
    }
    // /^gemini-3-flash-(?:agent(?:-[ab])?|[ab])$/
    if let Some(rest) = model.strip_prefix("gemini-3-flash-")
        && (rest == "a" || rest == "b" || rest == "agent" || rest == "agent-a" || rest == "agent-b")
    {
        return false;
    }
    true
}

/// `MODEL_IDS` offline fallback (part 1, lines 83–130).
pub fn model_id_name(model_id: i64) -> Option<&'static str> {
    Some(match model_id {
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

/// `antigravityRateModel` (part 1, lines 133–149).
pub fn antigravity_rate_model(model: &str) -> String {
    // /^gemini-3-flash-(?:agent(?:-[ab])?|[ab])$/ -> "gemini-3.5-flash"
    if let Some(rest) = model.strip_prefix("gemini-3-flash-")
        && (rest == "a" || rest == "b" || rest == "agent" || rest == "agent-a" || rest == "agent-b")
    {
        return "gemini-3.5-flash".to_string();
    }
    match model {
        "gemini-3.7-flash-safety-le" => return "gemini-3.7-flash".to_string(),
        "gemini-pro-orchestrator-neon" => return "gemini-4-neon".to_string(),
        "gemini-pro-orchestrator-g1-pro" => return "gemini-4-argon".to_string(),
        _ => {}
    }
    // /-(?:extra-low|low|medium|high|tiered|control|thinking|agent|orchestrator)$/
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
    let base = SUFFIXES
        .iter()
        .find_map(|suffix| {
            model
                .strip_suffix(&format!("-{suffix}"))
                .map(str::to_string)
        })
        .unwrap_or_else(|| model.to_string());
    if base == "gemini-3-flash" {
        "gemini-3-flash-preview".to_string()
    } else {
        base
    }
}

pub fn with_rate_model(mut record: UsageRecord) -> UsageRecord {
    let rate_model = antigravity_rate_model(&record.model);
    if rate_model != record.model {
        record.rate_model = Some(rate_model);
    }
    record
}

/// `rememberModel` (part 1, lines 179–182).
pub fn remember_model(models: &mut HashMap<i64, Option<String>>, id: i64, model: Option<String>) {
    let next = match models.get(&id) {
        None => model,
        Some(previous) if previous == &model => model,
        Some(_) => None,
    };
    models.insert(id, next);
}

/// `usageCandidates` (lines 341–407 of the TS file).
pub fn usage_candidates(
    session_id: &str,
    generations: &[(i64, Metadata)],
    steps: &[(i64, Metadata)],
    trajectory_timestamp: Option<i64>,
    fallback_timestamp: i64,
) -> Vec<UsageCandidate> {
    let mut records: Vec<UsageCandidate> = Vec::new();
    let generation_models: HashMap<i64, Metadata> = generations
        .iter()
        .map(|(idx, entry)| (*idx, entry.clone()))
        .collect();
    for (source, entries) in [("step", steps), ("generation", generations)] {
        for (index, (idx, entry)) in entries.iter().enumerate() {
            for (usage_index, usage) in entry.usages.iter().enumerate() {
                let model_id = {
                    let from_usage = number_at(usage, 1);
                    if from_usage != 0 {
                        from_usage
                    } else {
                        entry.model_id
                    }
                };
                let generation = if source == "step" {
                    generation_models.get(idx)
                } else {
                    None
                };
                // A retry can use a different model than its enclosing generation or step.
                let matches = |metadata: &Metadata| model_id == 0 || metadata.model_id == model_id;
                let model = if matches(entry) && !entry.model.is_empty() {
                    entry.model.clone()
                } else if generation.is_some_and(matches) {
                    generation
                        .map(|generation| generation.model.clone())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let output_tokens = i64::max(
                    number_at(usage, 3),
                    number_at(usage, 9) + number_at(usage, 10),
                );
                let totals = UsageTotals {
                    uncached_input_tokens: number_at(usage, 2),
                    cached_input_tokens: number_at(usage, 5),
                    cache_creation_tokens: number_at(usage, 4),
                    output_tokens,
                    reasoning_tokens: i64::min(output_tokens, number_at(usage, 9)),
                };
                if totals.uncached_input_tokens
                    + totals.cached_input_tokens
                    + totals.cache_creation_tokens
                    + output_tokens
                    == 0
                {
                    continue;
                }
                let mut keys: Vec<String> = Vec::new();
                for key in [11u64, 12, 7] {
                    let id = text_at(usage, key);
                    if !id.is_empty() {
                        keys.push(format!("antigravity:{key}:{id}"));
                    }
                }
                let record = UsageRecord {
                    provider: "antigravity".to_string(),
                    session_id: session_id.to_string(),
                    timestamp_ms: entry
                        .timestamp_ms
                        .or(trajectory_timestamp)
                        .unwrap_or(fallback_timestamp),
                    model: model.clone(),
                    rate_model: None,
                    totals,
                    reported_cost_usd: None,
                    speed: "standard".to_string(),
                    dedupe_key: keys.first().cloned().unwrap_or_else(|| {
                        format!("antigravity:{session_id}:{source}:{index}:{usage_index}")
                    }),
                };
                records.push(UsageCandidate {
                    record,
                    model_id,
                    model_quality: if is_concrete_model(&model) {
                        4
                    } else if !model.is_empty() {
                        1
                    } else {
                        0
                    },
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
    records
}

/// `CachedDatabase` (lines 409–412).
#[derive(Debug, Clone, PartialEq)]
pub struct CachedDatabase {
    pub fingerprint: String,
    pub data: ReadDatabaseResult,
}

/// `readDatabase` result (part 1, lines 321–337).
#[derive(Debug, Clone, PartialEq)]
pub struct ReadDatabaseResult {
    pub candidates: Vec<UsageCandidate>,
    pub models: HashMap<i64, Option<String>>,
}

/// `makeAntigravityUsageCache` (lines 414–415).
pub fn make_antigravity_usage_cache() -> HashMap<String, CachedDatabase> {
    HashMap::new()
}

/// Per-file read result for the walk.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageFileGroup {
    pub root: String,
    pub path: String,
    pub records: Vec<UsageRecord>,
}

/// `readAntigravityUsage` result.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadAntigravityUsageResult {
    pub files: Vec<UsageFileGroup>,
    pub errors: Vec<String>,
}

/// Filesystem slice for the walk (`FileSystem` + `stat` fingerprint pieces).
#[allow(clippy::type_complexity)]
pub struct UsageWalkDeps {
    pub read_database: Arc<
        dyn Fn(
                String,
                String,
                i64,
            )
                -> Pin<Box<dyn Future<Output = Result<Option<ReadDatabaseResult>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub stat_fingerprint: Arc<dyn Fn(&str) -> Option<(i64, String)> + Send + Sync>,
    pub read_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub entry_type: Arc<dyn Fn(&str) -> Option<&'static str> + Send + Sync>,
    pub real_path: Arc<dyn Fn(&str) -> String + Send + Sync>,
}

struct Group {
    candidate: UsageCandidate,
    parent: usize,
    size: usize,
    owner: usize,
    file_index: usize,
}

fn find(groups: &mut [Group], mut index: usize) -> usize {
    let mut root = index;
    while groups[root].parent != root {
        root = groups[root].parent;
    }
    while index != root {
        let parent = groups[index].parent;
        groups[index].parent = root;
        index = parent;
    }
    root
}

fn merge(groups: &mut [Group], left: usize, right: usize) -> usize {
    let mut a = find(groups, left);
    let mut b = find(groups, right);
    if a == b {
        return a;
    }
    if groups[a].size < groups[b].size {
        std::mem::swap(&mut a, &mut b);
    }
    let (target, source) = if a < b {
        let (left, right) = groups.split_at_mut(b);
        (&mut left[a], &mut right[0])
    } else {
        let (left, right) = groups.split_at_mut(a);
        (&mut right[0], &mut left[b])
    };
    let first_is_target = target.owner < source.owner;
    let (best_model_is_source, best_time_is_source) = {
        let best_model_is_source =
            if source.candidate.model_quality == target.candidate.model_quality {
                !first_is_target
            } else {
                source.candidate.model_quality > target.candidate.model_quality
            };
        let best_time_is_source = source.candidate.timestamp_quality
            > target.candidate.timestamp_quality
            || (source.candidate.timestamp_quality == target.candidate.timestamp_quality
                && source.candidate.record.timestamp_ms < target.candidate.record.timestamp_ms);
        (best_model_is_source, best_time_is_source)
    };
    let first_record = if first_is_target {
        target.candidate.record.clone()
    } else {
        source.candidate.record.clone()
    };
    let best_model = if best_model_is_source {
        source.candidate.record.model.clone()
    } else {
        target.candidate.record.model.clone()
    };
    let best_timestamp = if best_time_is_source {
        source.candidate.record.timestamp_ms
    } else {
        target.candidate.record.timestamp_ms
    };
    let best_timestamp_quality = if best_time_is_source {
        source.candidate.timestamp_quality
    } else {
        target.candidate.timestamp_quality
    };
    let best_model_quality = if best_model_is_source {
        source.candidate.model_quality
    } else {
        target.candidate.model_quality
    };
    let first_owner = if first_is_target {
        target.owner
    } else {
        source.owner
    };
    let first_file_index = if first_is_target {
        target.file_index
    } else {
        source.file_index
    };
    let x = target.candidate.record.totals;
    let y = source.candidate.record.totals;
    let mut record = first_record;
    record.model = best_model;
    record.timestamp_ms = best_timestamp;
    record.totals = UsageTotals {
        uncached_input_tokens: i64::max(x.uncached_input_tokens, y.uncached_input_tokens),
        cached_input_tokens: i64::max(x.cached_input_tokens, y.cached_input_tokens),
        cache_creation_tokens: i64::max(x.cache_creation_tokens, y.cache_creation_tokens),
        output_tokens: i64::max(x.output_tokens, y.output_tokens),
        reasoning_tokens: i64::max(x.reasoning_tokens, y.reasoning_tokens),
    };
    target.candidate.record = record;
    target.candidate.timestamp_quality = best_timestamp_quality;
    target.candidate.model_quality = best_model_quality;
    target.owner = first_owner;
    target.file_index = first_file_index;
    target.size += source.size;
    let root_index = a;
    source.parent = root_index;
    root_index
}

fn append_candidate(
    groups: &mut Vec<Group>,
    identities: &mut HashMap<String, usize>,
    candidate: UsageCandidate,
    file_index: usize,
) {
    let index = groups.len();
    let keys = candidate.keys.clone();
    groups.push(Group {
        candidate,
        parent: index,
        size: 1,
        owner: index,
        file_index,
    });
    for key in keys {
        if let Some(&existing) = identities.get(&key) {
            merge(groups, index, existing);
        }
        identities.insert(key, index);
    }
}

/// `readAntigravityUsage` (lines 417–595).
pub async fn read_antigravity_usage(
    deps: &UsageWalkDeps,
    conversations_directories: &str_or_vec::StrOrVec<'_>,
    since_ms: i64,
    mut cache: Option<&mut HashMap<String, CachedDatabase>>,
) -> ReadAntigravityUsageResult {
    let roots: Vec<String> = match conversations_directories {
        str_or_vec::StrOrVec::One(dir) => vec![(*dir).to_string()],
        str_or_vec::StrOrVec::Many(dirs) => dirs.iter().map(|dir| (*dir).to_string()).collect(),
    };
    let mut files: Vec<UsageFileGroup> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut models: HashMap<i64, Option<String>> = HashMap::new();
    let mut pending: Vec<(ReadDatabaseResult, usize)> = Vec::new();
    let mut identities: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Group> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();

    for root in &roots {
        walk_dir(
            deps,
            root,
            root,
            &mut files,
            &mut errors,
            &mut models,
            &mut pending,
            &mut visited,
            cache.as_deref_mut(),
        )
        .await;
    }
    if let Some(cache_map) = cache {
        cache_map.retain(|key, _| visited.contains(key));
    }

    for (data, file_index) in &pending {
        for candidate in &data.candidates {
            let learned = models.get(&candidate.model_id).cloned().flatten();
            let conflicted = models
                .get(&candidate.model_id)
                .is_some_and(|value| value.is_none());
            let fallback = if conflicted {
                None
            } else {
                model_id_name(candidate.model_id).map(str::to_string)
            };
            let model = if candidate.model_quality == 4 && !candidate.record.model.is_empty() {
                candidate.record.model.clone()
            } else if let Some(learned) = &learned {
                learned.clone()
            } else if let Some(fallback) = &fallback {
                fallback.clone()
            } else if !candidate.record.model.is_empty() {
                candidate.record.model.clone()
            } else if candidate.model_id > 0 {
                format!("antigravity-model-{}", candidate.model_id)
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
            let mut merged = candidate.clone();
            merged.record.model = model;
            merged.model_quality = model_quality;
            append_candidate(&mut groups, &mut identities, merged, *file_index);
        }
    }
    for (index, group) in groups.iter().enumerate() {
        if group.parent == index && group.candidate.record.timestamp_ms >= since_ms {
            let record = with_rate_model(group.candidate.record.clone());
            files[group.file_index].records.push(record);
        }
    }
    ReadAntigravityUsageResult { files, errors }
}

mod str_or_vec {
    pub enum StrOrVec<'a> {
        One(&'a str),
        Many(&'a [&'a str]),
    }
}

#[allow(clippy::too_many_arguments)]
async fn walk_dir(
    deps: &UsageWalkDeps,
    directory: &str,
    root: &str,
    files: &mut Vec<UsageFileGroup>,
    errors: &mut Vec<String>,
    models: &mut HashMap<i64, Option<String>>,
    pending: &mut Vec<(ReadDatabaseResult, usize)>,
    visited: &mut HashSet<String>,
    mut cache: Option<&mut HashMap<String, CachedDatabase>>,
) {
    let names = match (deps.read_directory)(directory.to_string()).await {
        Ok(names) => names,
        Err(_) => {
            errors.push(directory.to_string());
            return;
        }
    };
    let mut names = names;
    names.sort();
    for name in names {
        let path = PathBuf::from(directory)
            .join(&name)
            .to_string_lossy()
            .into_owned();
        let entry_type = (deps.entry_type)(&path);
        if entry_type == Some("Directory") {
            Box::pin(walk_dir(
                deps,
                &path,
                root,
                files,
                errors,
                models,
                pending,
                visited,
                cache.as_deref_mut(),
            ))
            .await;
        } else if (entry_type == Some("File") || entry_type.is_none()) && name.ends_with(".db") {
            match read_file_with_cache(deps, &path, visited, cache.as_deref_mut()).await {
                Ok(Some(data)) => {
                    for (id, model) in &data.models {
                        remember_model(models, *id, model.clone());
                    }
                    let file_index = files.len();
                    files.push(UsageFileGroup {
                        root: root.to_string(),
                        path: path.clone(),
                        records: Vec::new(),
                    });
                    pending.push((data, file_index));
                }
                Ok(None) => {}
                Err(()) => errors.push(path.clone()),
            }
        }
    }
}

async fn read_file_with_cache(
    deps: &UsageWalkDeps,
    path: &str,
    visited: &mut HashSet<String>,
    cache: Option<&mut HashMap<String, CachedDatabase>>,
) -> Result<Option<ReadDatabaseResult>, ()> {
    let canonical = (deps.real_path)(path);
    if visited.contains(&canonical) {
        return Ok(None);
    }
    visited.insert(canonical.clone());
    let (mtime_ms, part) = (deps.stat_fingerprint)(path).ok_or(())?;
    let wal_part = (deps.stat_fingerprint)(&format!("{path}-wal"))
        .map(|(_, wal)| wal)
        .unwrap_or_else(|| "-".to_string());
    let fingerprint = format!("{part}/{wal_part}");
    if let Some(cache_map) = &cache
        && let Some(cached) = cache_map.get(&canonical)
        && cached.fingerprint == fingerprint
    {
        return Ok(Some(cached.data.clone()));
    }
    let basename = PathBuf::from(path)
        .file_name()
        .map(|name| name.to_string_lossy().trim_end_matches(".db").to_string())
        .unwrap_or_default();
    let data = (deps.read_database)(path.to_string(), basename, mtime_ms)
        .await
        .map_err(|_| ())?;
    let Some(data) = data else {
        return Ok(None);
    };
    if let Some(cache_map) = cache {
        cache_map.insert(
            canonical.clone(),
            CachedDatabase {
                fingerprint,
                data: data.clone(),
            },
        );
    }
    Ok(Some(data))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn usage_record(model: &str, timestamp_ms: i64, totals: UsageTotals) -> UsageRecord {
        UsageRecord {
            provider: "antigravity".to_string(),
            session_id: "s1".to_string(),
            timestamp_ms,
            model: model.to_string(),
            rate_model: None,
            totals,
            reported_cost_usd: None,
            speed: "standard".to_string(),
            dedupe_key: "antigravity:s1:step:0:0".to_string(),
        }
    }

    fn usage_fields(entries: &[(u64, i64)]) -> ProtoFields {
        entries
            .iter()
            .map(|(key, value)| (*key, vec![ProtoValue::Number(*value)]))
            .collect()
    }

    fn usage_text_fields(texts: &[(u64, &str)]) -> ProtoFields {
        texts
            .iter()
            .map(|(key, value)| (*key, vec![ProtoValue::Bytes(value.as_bytes().to_vec())]))
            .collect()
    }

    // TS: usageCandidates branches (zero-skip, totals, retry model match, dedupe keys, qualities)
    #[test]
    fn usage_candidates_builds_totals_and_skips_zero_usage() {
        let step = Metadata {
            model: "gemini-3-flash-preview".to_string(),
            model_id: 1018,
            timestamp_ms: Some(1_700_000_000_000),
            usages: vec![
                usage_fields(&[(2, 100), (3, 40), (4, 5), (5, 20), (9, 10), (10, 5)]),
                usage_fields(&[]),
            ],
        };
        let generation = Metadata {
            model: "claude-opus-4-6".to_string(),
            model_id: 1026,
            timestamp_ms: None,
            usages: vec![{
                let mut usage = usage_text_fields(&[(11, "req-1")]);
                usage.extend(usage_fields(&[(2, 7)]));
                usage
            }],
        };
        let candidates = usage_candidates("s1", &[(1, generation.clone())], &[(1, step)], None, 0);
        // Zero-usage step entry skipped; step + generation candidates remain.
        assert_eq!(candidates.len(), 2);
        let step_candidate = &candidates[0];
        assert_eq!(step_candidate.record.totals.uncached_input_tokens, 100);
        assert_eq!(step_candidate.record.totals.cached_input_tokens, 20);
        assert_eq!(step_candidate.record.totals.cache_creation_tokens, 5);
        assert_eq!(step_candidate.record.totals.output_tokens, 40);
        assert_eq!(step_candidate.record.totals.reasoning_tokens, 10);
        assert_eq!(step_candidate.record.model, "gemini-3-flash-preview");
        assert_eq!(step_candidate.model_quality, 4);
        assert_eq!(step_candidate.timestamp_quality, 2);
        assert_eq!(step_candidate.record.dedupe_key, "antigravity:s1:step:0:0");
        let generation_candidate = &candidates[1];
        assert_eq!(generation_candidate.keys, ["antigravity:11:req-1"]);
        assert_eq!(
            generation_candidate.record.dedupe_key,
            "antigravity:11:req-1"
        );
        assert_eq!(generation_candidate.timestamp_quality, 0);
    }

    #[test]
    fn merge_prefers_first_owner_and_best_model_time() {
        let mut groups: Vec<Group> = vec![
            Group {
                candidate: UsageCandidate {
                    record: usage_record(
                        "a-model",
                        100,
                        UsageTotals {
                            uncached_input_tokens: 10,
                            ..Default::default()
                        },
                    ),
                    model_id: 1,
                    model_quality: 1,
                    keys: vec!["k".to_string()],
                    timestamp_quality: 1,
                },
                parent: 0,
                size: 1,
                owner: 0,
                file_index: 0,
            },
            Group {
                candidate: UsageCandidate {
                    record: usage_record(
                        "gemini-3-flash-preview",
                        200,
                        UsageTotals {
                            uncached_input_tokens: 30,
                            output_tokens: 5,
                            ..Default::default()
                        },
                    ),
                    model_id: 1,
                    model_quality: 4,
                    keys: vec!["k".to_string()],
                    timestamp_quality: 2,
                },
                parent: 1,
                size: 1,
                owner: 1,
                file_index: 1,
            },
        ];
        let root = merge(&mut groups, 0, 1);
        let merged = &groups[root];
        assert_eq!(merged.candidate.record.model, "gemini-3-flash-preview");
        assert_eq!(merged.candidate.record.timestamp_ms, 200);
        assert_eq!(merged.candidate.record.totals.uncached_input_tokens, 30);
        assert_eq!(merged.candidate.record.totals.output_tokens, 5);
        assert_eq!(merged.owner, 0);
        assert_eq!(merged.file_index, 0);
        assert_eq!(merged.candidate.model_quality, 4);
        assert_eq!(merged.candidate.timestamp_quality, 2);
    }

    #[tokio::test]
    async fn read_usage_groups_by_key_and_applies_learned_models() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("conversations");
        std::fs::create_dir_all(&root).expect("mkdir");
        let db_path = root.join("s1.db");
        std::fs::write(&db_path, "db").expect("db");
        let candidate = UsageCandidate {
            record: usage_record(
                "",
                1_700_000_000_000,
                UsageTotals {
                    uncached_input_tokens: 10,
                    ..Default::default()
                },
            ),
            model_id: 1018,
            model_quality: 0,
            keys: Vec::new(),
            timestamp_quality: 2,
        };
        let deps = UsageWalkDeps {
            read_database: Arc::new(|path, _session, _fallback| {
                Box::pin(async move {
                    assert!(path.ends_with("s1.db"), "{path}");
                    Ok(Some(ReadDatabaseResult {
                        candidates: vec![UsageCandidate {
                            record: UsageRecord {
                                session_id: "s1".to_string(),
                                ..usage_record(
                                    "",
                                    1_700_000_000_000,
                                    UsageTotals {
                                        uncached_input_tokens: 10,
                                        ..Default::default()
                                    },
                                )
                            },
                            model_id: 1018,
                            model_quality: 0,
                            keys: Vec::new(),
                            timestamp_quality: 2,
                        }],
                        models: HashMap::from([(1018, Some("gemini-3-flash-preview".to_string()))]),
                    }))
                })
            }),
            stat_fingerprint: Arc::new(|path| {
                let metadata = std::fs::metadata(path).ok()?;
                Some((1_700_000_000_000, format!("{}:1:1", metadata.len())))
            }),
            read_directory: Arc::new(|dir| {
                Box::pin(async move {
                    std::fs::read_dir(&dir)
                        .map(|entries| {
                            entries
                                .flatten()
                                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .map_err(|error| error.to_string())
                })
            }),
            entry_type: Arc::new(|path| {
                let metadata = std::fs::symlink_metadata(path).ok()?;
                if metadata.file_type().is_symlink() {
                    Some("SymbolicLink")
                } else if metadata.is_dir() {
                    Some("Directory")
                } else if metadata.is_file() {
                    Some("File")
                } else {
                    None
                }
            }),
            real_path: Arc::new(|path| {
                std::fs::canonicalize(path)
                    .map(|resolved| resolved.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| path.to_string())
            }),
        };
        let root_str = root.to_string_lossy().into_owned();
        let mut cache = make_antigravity_usage_cache();
        let result = read_antigravity_usage(
            &deps,
            &str_or_vec::StrOrVec::One(&root_str),
            0,
            Some(&mut cache),
        )
        .await;
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].records.len(), 1);
        assert_eq!(result.files[0].records[0].model, "gemini-3-flash-preview");
        assert!(result.errors.is_empty());
        assert_eq!(cache.len(), 1);
        let _ = candidate;
    }

    #[test]
    fn rate_model_and_concrete_model_rules() {
        assert_eq!(
            antigravity_rate_model("gemini-3.5-flash-medium"),
            "gemini-3.5-flash"
        );
        assert_eq!(
            antigravity_rate_model("gemini-3-flash"),
            "gemini-3-flash-preview"
        );
        assert_eq!(
            antigravity_rate_model("gemini-3-flash-a"),
            "gemini-3.5-flash"
        );
        assert_eq!(
            antigravity_rate_model("gemini-3.7-flash-safety-le"),
            "gemini-3.7-flash"
        );
        assert_eq!(
            antigravity_rate_model("gemini-pro-orchestrator-neon"),
            "gemini-4-neon"
        );
        assert_eq!(
            antigravity_rate_model("claude-sonnet-4-5"),
            "claude-sonnet-4-5"
        );
        assert!(is_concrete_model("gemini-3.1-pro"));
        assert!(is_concrete_model("claude-opus-4-6"));
        assert!(!is_concrete_model("gemini-3-flash-a"));
        assert!(!is_concrete_model("unknown-model"));
        assert_eq!(model_id_name(1018), Some("gemini-3-flash-preview"));
        assert_eq!(model_id_name(9999), None);
        let mut models: HashMap<i64, Option<String>> = HashMap::new();
        remember_model(&mut models, 1, Some("a".to_string()));
        remember_model(&mut models, 1, Some("a".to_string()));
        assert_eq!(models.get(&1), Some(&Some("a".to_string())));
        remember_model(&mut models, 1, Some("b".to_string()));
        assert_eq!(models.get(&1), Some(&None));
    }
}
