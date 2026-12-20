#![allow(dead_code)]
//! Codex's rollout usage lines (`apps/server/src/provider/Drivers/codexUsage.ts`:
//! `parseCodexLine`, `CodexScanState`, `codexUsageFormat`) and where Codex keeps them
//! (`codexUsageReader.directories`, with `resolveCodexHomeLayout`).
//!
//! Codex `token_count` events carry no model or service tier, so the parser keeps a per-file
//! [`CodexScanState`]: the model from the last `turn_context`, the tier from the last
//! `thread_settings_applied`, the session from the first `session_meta`, and the cumulative
//! counters it reconciles each snapshot against. `token_usage_record` request ledgers bill
//! independently of the snapshots.
//!
//! `None` means Rust cannot tell what Node reads from the line, so the file goes to Node: JSON
//! `serde_json` rejects but `JSON.parse` reads, a timestamp in any form other than
//! `toISOString`'s, and token counts (or sums of them) above `Number.MAX_SAFE_INTEGER`.

use serde_json::{Map, Value};

use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `FORK_COPY_MAX_GAP_MS`: forks copy and restamp parent history in a burst (0-40ms gaps);
/// genuine child usage follows a model turn (5s+ observed).
const FORK_COPY_MAX_GAP_MS: i64 = 1000;

/// `codexUsageFormat.usageMarkers`: metadata lines carry model, tier and session even without
/// usage.
pub const CODEX_USAGE_MARKERS: [&str; 5] = [
    "\"token_count\"",
    "\"token_usage_record\"",
    "\"turn_context\"",
    "\"thread_settings_applied\"",
    "\"session_meta\"",
];

/// `CodexTokenUsage`, in `CODEX_USAGE_FIELDS` order: `input_tokens`, `cached_input_tokens`,
/// `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`, `total_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodexTokenUsage(pub [i64; 6]);

const INPUT: usize = 0;
const CACHED: usize = 1;
const CACHE_WRITE: usize = 2;
const OUTPUT: usize = 3;
const REASONING: usize = 4;
const TOTAL: usize = 5;

pub(crate) const CODEX_USAGE_FIELDS: [&str; 6] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
    "total_tokens",
];

impl CodexTokenUsage {
    /// `isCodexTokenUsage` on values already known to be integers: each `>= 0`, cached plus
    /// cache writes within input, reasoning within output, and total at least input plus output.
    /// `None` when a value or a sum is past `MAX_SAFE_INTEGER` (Rust hands back).
    pub(crate) fn checked(values: [i64; 6]) -> Option<Option<Self>> {
        let limit = MAX_SAFE_INTEGER as i64;
        if values.iter().any(|value| value.abs() > limit)
            || values[INPUT] + values[OUTPUT] > limit
            || values[CACHED] + values[CACHE_WRITE] > limit
        {
            return None;
        }
        let valid = values.iter().all(|value| *value >= 0)
            && values[CACHED] + values[CACHE_WRITE] <= values[INPUT]
            && values[REASONING] <= values[OUTPUT]
            && values[TOTAL] >= values[INPUT] + values[OUTPUT];
        Some(valid.then_some(Self(values)))
    }

    /// `JSON.stringify(usage)`.
    pub(crate) fn signature(&self) -> String {
        let fields: Vec<String> = CODEX_USAGE_FIELDS
            .iter()
            .zip(self.0)
            .map(|(name, value)| format!("\"{name}\":{value}"))
            .collect();
        format!("{{{}}}", fields.join(","))
    }

    fn components(&self) -> i64 {
        self.0[INPUT] + self.0[OUTPUT]
    }

    /// `CODEX_USAGE_FIELDS.map(key => f(key))` checked again.
    fn combine(&self, other: &Self, op: fn(i64, i64) -> i64) -> Option<Option<Self>> {
        let mut values = [0; 6];
        for (index, value) in values.iter_mut().enumerate() {
            *value = op(self.0[index], other.0[index]);
        }
        Self::checked(values)
    }
}

/// A JSON number `Schema.Int` accepts, as an `i64`; `Some(None)` for one it rejects (a fraction,
/// not finite), `None` past `MAX_SAFE_INTEGER`.
fn integer(value: &Value) -> Option<Option<i64>> {
    let Some(number) = value.as_f64() else {
        return Some(None);
    };
    if number.abs() > MAX_SAFE_INTEGER {
        return None;
    }
    Some((number.fract() == 0.0).then_some(number as i64))
}

/// `readCodexTokenUsage`: `Some(None)` for Node's `null`, `None` to hand back.
fn read_codex_token_usage(value: Option<&Value>) -> Option<Option<CodexTokenUsage>> {
    let Some(Value::Object(raw)) = value else {
        return Some(None);
    };
    let (Some(input), Some(output)) = (raw.get("input_tokens"), raw.get("output_tokens")) else {
        return Some(None);
    };
    if !input.is_number() || !output.is_number() {
        return Some(None);
    }
    let (Some(input), Some(output)) = (integer(input)?, integer(output)?) else {
        // A fraction: `input + output` may still be summed, but the usage is rejected anyway.
        return Some(None);
    };
    let mut values = [0; 6];
    values[INPUT] = input;
    values[OUTPUT] = output;
    for (index, name) in CODEX_USAGE_FIELDS.iter().enumerate() {
        if index == INPUT || index == OUTPUT {
            continue;
        }
        values[index] = match raw.get(*name) {
            None if index == TOTAL => input + output,
            None => 0,
            Some(value) if value.is_number() => match integer(value)? {
                Some(value) => value,
                None => return Some(None),
            },
            // `null`, strings, objects: not an Int.
            Some(_) => return Some(None),
        };
    }
    CodexTokenUsage::checked(values)
}

/// `CodexUnreportedRequest`: what a ledger request is billed as is fixed when it is read.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexUnreportedRequest {
    pub timestamp_ms: i64,
    pub model: String,
    pub turn_id: String,
    pub speed: UsageSpeed,
    pub saw_thread_settings: bool,
    pub usage: CodexTokenUsage,
}

/// `CodexScanState`, fresh per file on a cold read (`initialCodexScanState`).
#[derive(Debug, Clone, PartialEq)]
pub struct CodexScanState {
    pub model: String,
    pub speed: UsageSpeed,
    pub session_id: String,
    pub last_usage_signature: Option<String>,
    pub last_cumulative_usage: Option<CodexTokenUsage>,
    pub sequence_start_signature: Option<String>,
    pub latest_cumulative_at_ms: Option<i64>,
    pub unreported_requests: Option<Vec<CodexUnreportedRequest>>,
    pub request_ledger_active: Option<bool>,
    pub malformed_records: u64,
    pub malformed_record_timestamps: Option<Vec<i64>>,
    pub saw_session_meta: bool,
    pub model_provider: String,
    pub turn_id: String,
    pub saw_thread_settings: bool,
    pub suppressing_fork_copies: bool,
    pub fork_copy_anchor_ms: i64,
}

impl Default for CodexScanState {
    fn default() -> Self {
        Self {
            model: String::new(),
            speed: UsageSpeed::Standard,
            session_id: String::new(),
            last_usage_signature: None,
            last_cumulative_usage: None,
            sequence_start_signature: None,
            latest_cumulative_at_ms: None,
            unreported_requests: None,
            request_ledger_active: None,
            malformed_records: 0,
            malformed_record_timestamps: None,
            saw_session_meta: false,
            model_provider: String::new(),
            turn_id: String::new(),
            saw_thread_settings: false,
            suppressing_fork_copies: false,
            fork_copy_anchor_ms: 0,
        }
    }
}

impl CodexScanState {
    /// `readMalformedRecords`.
    pub fn malformed_timestamps(&self) -> &[i64] {
        self.malformed_record_timestamps.as_deref().unwrap_or(&[])
    }

    /// `dateCodexBaseline`: every move of the baseline dates it.
    fn date_baseline(&mut self, timestamp_ms: i64) {
        self.latest_cumulative_at_ms = Some(
            self.latest_cumulative_at_ms
                .unwrap_or(timestamp_ms)
                .max(timestamp_ms),
        );
    }

    /// `rebaseCodexUsage`.
    fn rebase(&mut self, cumulative: CodexTokenUsage, timestamp_ms: i64) {
        self.last_cumulative_usage = Some(cumulative);
        self.date_baseline(timestamp_ms);
        self.unreported_requests = None;
        if cumulative.components() == 0 {
            self.sequence_start_signature = None;
        }
    }

    /// `noteMalformedRecord`.
    fn note_malformed(&mut self, timestamp_ms: i64, count: usize) {
        self.malformed_records += count as u64;
        let timestamps = self
            .malformed_record_timestamps
            .get_or_insert_with(Vec::new);
        timestamps.extend(std::iter::repeat_n(timestamp_ms, count));
    }

    /// `isForkCopy`: the first usage line past the copied burst ends suppression.
    fn is_fork_copy(&mut self, timestamp_ms: i64) -> bool {
        if !self.suppressing_fork_copies {
            return false;
        }
        if timestamp_ms - self.fork_copy_anchor_ms < FORK_COPY_MAX_GAP_MS {
            self.fork_copy_anchor_ms = timestamp_ms;
            return true;
        }
        self.suppressing_fork_copies = false;
        self.last_usage_signature = None;
        false
    }

    fn attribution(&self, timestamp_ms: i64) -> CodexUnreportedRequest {
        CodexUnreportedRequest {
            timestamp_ms,
            model: self.model.clone(),
            turn_id: self.turn_id.clone(),
            speed: self.speed,
            saw_thread_settings: self.saw_thread_settings,
            usage: CodexTokenUsage::default(),
        }
    }

    /// `codexRequestRecord`.
    fn request_record(
        &self,
        usage: &CodexTokenUsage,
        attribution: &CodexUnreportedRequest,
    ) -> UsageRecord {
        let unresolved = !attribution.saw_thread_settings
            && self.model_provider == "openai"
            && !self.session_id.is_empty()
            && !attribution.turn_id.is_empty();
        let count = |value: i64| u64::try_from(value).unwrap_or(0);
        UsageRecord {
            provider: "codex".to_owned(),
            timestamp_ms: attribution.timestamp_ms,
            model: attribution.model.clone(),
            rate_model: None,
            session_id: self.session_id.clone(),
            totals: UsageTokenTotals {
                // Codex reports `input_tokens` inclusive of the cached portion.
                uncached_input_tokens: count(
                    usage.0[INPUT] - usage.0[CACHED] - usage.0[CACHE_WRITE],
                ),
                cached_input_tokens: count(usage.0[CACHED]),
                cache_creation_tokens: count(usage.0[CACHE_WRITE]),
                output_tokens: count(usage.0[OUTPUT]),
                reasoning_tokens: count(usage.0[REASONING]),
            },
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: attribution.speed,
            unresolved_service_tier_turn_id: unresolved.then(|| attribution.turn_id.clone()),
            dedupe_key: None,
        }
    }
}

/// `advanceCodexUsage`.
fn advance(
    previous: Option<&CodexTokenUsage>,
    last: &CodexTokenUsage,
) -> Option<Option<CodexTokenUsage>> {
    previous
        .copied()
        .unwrap_or_default()
        .combine(last, |a, b| a + b)
}

/// `unreportedRequests`: the ledger requests since the previous snapshot, billed only when they
/// explain the whole gap (`last` is the final one). `Some(None)` is Node's `null`.
fn unreported_requests(
    previous: Option<&CodexTokenUsage>,
    cumulative: &CodexTokenUsage,
    last: &CodexTokenUsage,
    pending: Option<&Vec<CodexUnreportedRequest>>,
) -> Option<Option<Vec<CodexUnreportedRequest>>> {
    let (Some(previous), Some(pending)) = (previous, pending) else {
        return Some(None);
    };
    for index in 0..6 {
        let sum: i64 = pending.iter().map(|request| request.usage.0[index]).sum();
        // Past `MAX_SAFE_INTEGER` Node's float sum rounds.
        if sum > MAX_SAFE_INTEGER as i64 {
            return None;
        }
        if cumulative.0[index] - previous.0[index] != sum {
            return Some(None);
        }
    }
    // `pending.at(-1)!` on an empty list is `undefined`; its usage read would throw.
    let final_request = pending.last()?;
    let Some(remainder) = final_request.usage.combine(last, |a, b| a - b)? else {
        return Some(None);
    };
    let mut requests = pending[..pending.len() - 1].to_vec();
    requests.push(CodexUnreportedRequest {
        usage: remainder,
        ..final_request.clone()
    });
    requests.retain(|request| request.usage.components() > 0);
    Some(Some(requests))
}

/// `discardedRequests`.
fn discarded_requests(
    pending: Option<&Vec<CodexUnreportedRequest>>,
    last: &CodexTokenUsage,
) -> usize {
    let Some(pending) = pending else {
        return 0;
    };
    let Some(final_request) = pending.last() else {
        return 0;
    };
    pending.len() - usize::from(final_request.usage == *last)
}

/// `codexSpeed`: missing, default and standard tiers bill as standard; fast aliases priority.
fn codex_speed(service_tier: Option<&Value>) -> UsageSpeed {
    match service_tier.and_then(Value::as_str) {
        Some("priority" | "fast") => UsageSpeed::Fast,
        Some("ultrafast") => UsageSpeed::Ultrafast,
        _ => UsageSpeed::Standard,
    }
}

/// `typeof value === "object" && value !== null`: an array reads as an object with no keys.
fn object_fields(value: Option<&Value>) -> Option<&Map<String, Value>> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    match value {
        Some(Value::Object(fields)) => Some(fields),
        Some(Value::Array(_)) => Some(EMPTY.get_or_init(Map::new)),
        _ => None,
    }
}

fn string<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    fields.get(key).and_then(Value::as_str)
}

/// `isForkedSessionMeta`.
fn is_forked_session_meta(payload: &Map<String, Value>) -> bool {
    if payload.get("forked_from_id").is_some_and(Value::is_string) {
        return true;
    }
    object_fields(payload.get("source"))
        .and_then(|source| object_fields(source.get("subagent")))
        .and_then(|subagent| object_fields(subagent.get("thread_spawn")))
        .is_some_and(|spawn| spawn.get("parent_thread_id").is_some_and(Value::is_string))
}

/// `parseCodexLine`.
pub fn parse_codex_line(line: &str, state: &mut CodexScanState) -> Option<Vec<UsageRecord>> {
    match crate::usage_claude::parse_json_line(line)? {
        Some(parsed) => parse_codex_record(&parsed, state),
        None => Some(Vec::new()),
    }
}

/// `parseCodexRecord`.
pub fn parse_codex_record(parsed: &Value, state: &mut CodexScanState) -> Option<Vec<UsageRecord>> {
    let none = Some(Vec::new());
    let Some(record) = object_fields(Some(parsed)) else {
        return none;
    };
    let Some(payload) = object_fields(record.get("payload")) else {
        return none;
    };
    let payload_type = payload.get("type").and_then(Value::as_str);
    let record_type = record.get("type").and_then(Value::as_str);
    let timestamp = || crate::usage_claude::timestamp_ms(record.get("timestamp"));

    if record_type == Some("session_meta") {
        // Only the first meta identifies this session; copied ancestor metas would
        // misattribute later records.
        if state.saw_session_meta {
            return none;
        }
        state.saw_session_meta = true;
        let id = match payload.get("id") {
            None | Some(Value::Null) => payload.get("session_id"),
            id => id,
        };
        if let Some(Value::String(id)) = id {
            state.session_id = id.clone();
        }
        if let Some(provider) = string(payload, "model_provider") {
            state.model_provider = provider.to_owned();
        }
        if let Some(meta_ms) = timestamp()?
            && is_forked_session_meta(payload)
        {
            state.suppressing_fork_copies = true;
            state.fork_copy_anchor_ms = meta_ms;
        }
        return none;
    }

    if record_type == Some("turn_context") {
        state.request_ledger_active = Some(false);
        let model = string(payload, "model");
        if let Some(model) = model {
            state.model = model.to_owned();
        }
        // Model carry is useful for usage, but history recovery needs this context's own
        // identity.
        state.turn_id = match (string(payload, "turn_id"), model) {
            (Some(turn_id), Some(model)) if !model.is_empty() => turn_id.to_owned(),
            _ => String::new(),
        };
        return none;
    }

    // Request ledgers include spending that context snapshots can omit.
    if record_type == Some("token_usage_record") {
        let timestamp_ms = timestamp()?;
        let usage = read_codex_token_usage(payload.get("usage"))?;
        let (Some(timestamp_ms), Some(usage)) = (timestamp_ms, usage) else {
            return none;
        };
        if state.model.is_empty() {
            return none;
        }
        // Copied history is already billed in the parent.
        if state.is_fork_copy(timestamp_ms) {
            return none;
        }
        let response_id = string(payload, "response_id").filter(|id| !id.is_empty());
        if let Some(response_id) = response_id {
            let pending = state.unreported_requests.clone().unwrap_or_default();
            state.request_ledger_active = Some(true);
            for request in &pending {
                state.last_cumulative_usage =
                    advance(state.last_cumulative_usage.as_ref(), &request.usage)?;
            }
            state.last_cumulative_usage = advance(state.last_cumulative_usage.as_ref(), &usage)?;
            state.date_baseline(timestamp_ms);
            state.unreported_requests = None;
            let mut records: Vec<UsageRecord> = pending
                .iter()
                .map(|request| state.request_record(&request.usage, request))
                .collect();
            let mut record = state.request_record(&usage, &state.attribution(timestamp_ms));
            record.dedupe_key = Some(
                serde_json::to_string(&["codex", state.session_id.as_str(), response_id]).ok()?,
            );
            records.push(record);
            return Some(records);
        }
        state.request_ledger_active = Some(false);
        let request = CodexUnreportedRequest {
            usage,
            ..state.attribution(timestamp_ms)
        };
        state
            .unreported_requests
            .get_or_insert_with(Vec::new)
            .push(request);
        return none;
    }

    if payload_type == Some("thread_settings_applied") {
        state.saw_thread_settings = true;
        if let Some(settings) = object_fields(payload.get("thread_settings")) {
            state.speed = codex_speed(settings.get("service_tier"));
        }
        return none;
    }

    if payload_type != Some("token_count") {
        return none;
    }
    let Some(info) = object_fields(payload.get("info")) else {
        return none;
    };

    // Codex may re-emit these counters after the model or timestamp becomes available.
    let Some(timestamp_ms) = timestamp()? else {
        return none;
    };
    if state.model.is_empty() {
        return none;
    }

    let last = read_codex_token_usage(info.get("last_token_usage"))?;
    let raw_cumulative = info.get("total_token_usage");
    let has_cumulative = !matches!(raw_cumulative, None | Some(Value::Null));
    let cumulative = if has_cumulative {
        read_codex_token_usage(raw_cumulative)?
    } else {
        None
    };

    if state.is_fork_copy(timestamp_ms) {
        // Copied history is already billed in the parent, but establishes the child's baseline.
        let signature = last.as_ref().map(CodexTokenUsage::signature);
        if let Some(cumulative) = cumulative {
            state.rebase(cumulative, timestamp_ms);
        } else if !has_cumulative
            && let Some(last) = &last
            && signature != state.last_usage_signature
        {
            state.last_cumulative_usage = advance(state.last_cumulative_usage.as_ref(), last)?;
            state.date_baseline(timestamp_ms);
        }
        state.last_usage_signature = signature;
        return none;
    }

    // Context snapshots can rewind on resume and omit compaction spending; identified requests
    // are authoritative.
    if state.request_ledger_active == Some(true) {
        if let Some(cumulative) = cumulative {
            state.rebase(cumulative, timestamp_ms);
        }
        return none;
    }

    let previous = state.last_cumulative_usage;
    let latest_cumulative_at_ms = state.latest_cumulative_at_ms;
    let pending = state.unreported_requests.clone();
    // A valid snapshot remains the next baseline even when its paired request is malformed.
    if let Some(cumulative) = cumulative {
        state.rebase(cumulative, timestamp_ms);
    }
    let Some(last) = last.filter(|_| !(has_cumulative && cumulative.is_none())) else {
        state.note_malformed(timestamp_ms, 1);
        return none;
    };

    // Zero-component counters report context size, not a request.
    if last.components() == 0 {
        state.last_usage_signature = None;
        return none;
    }

    if let (Some(cumulative), Some(previous)) = (&cumulative, &previous)
        && cumulative == previous
    {
        return none;
    }

    if last.0[TOTAL] != last.components() {
        state.note_malformed(timestamp_ms, 1);
        return none;
    }

    let signature = last.signature();
    let mut unreported: Vec<CodexUnreportedRequest> = Vec::new();
    if let Some(cumulative) = cumulative {
        // A session resumed in a new Codex process restarts its cumulative counters at this
        // request.
        let restarted = cumulative == last;
        let sequence_start = format!("[{timestamp_ms},{signature}]");
        // Only the same event is a replay; a later request can restart with identical counters.
        if restarted && state.sequence_start_signature.as_deref() == Some(sequence_start.as_str()) {
            state.last_cumulative_usage = previous;
            // The retained baseline keeps its own age; one of unknown age must not take the
            // replay's.
            if latest_cumulative_at_ms.is_none() {
                state.latest_cumulative_at_ms = None;
            }
            return none;
        }
        let lowered = previous
            .as_ref()
            .is_some_and(|previous| (0..6).any(|index| cumulative.0[index] < previous.0[index]));
        let rewound = lowered && latest_cumulative_at_ms.is_some_and(|at| timestamp_ms > at);
        let reconciled = match &previous {
            Some(previous) if !rewound => {
                (0..6).all(|index| cumulative.0[index] - previous.0[index] == last.0[index])
            }
            _ => cumulative.combine(&last, |a, b| a - b)?.is_some(),
        };
        if !restarted && !reconciled {
            match unreported_requests(previous.as_ref(), &cumulative, &last, pending.as_ref())? {
                None => {
                    // A rejected snapshot from before the baseline's time is a replay, not the
                    // next baseline. At the baseline's own time only lower counters are one;
                    // zeroed counters still rebase.
                    let replayed = latest_cumulative_at_ms.is_some_and(|at| {
                        timestamp_ms < at
                            || (timestamp_ms == at && lowered && cumulative.components() > 0)
                    });
                    if replayed {
                        state.last_cumulative_usage = previous;
                        if pending.is_some() {
                            state.unreported_requests = pending;
                        }
                    }
                    state.note_malformed(timestamp_ms, 1);
                    return none;
                }
                Some(bridged) => unreported = bridged,
            }
        } else if !restarted && rewound {
            let count = discarded_requests(pending.as_ref(), &last);
            state.note_malformed(timestamp_ms, count);
        }
        if restarted {
            state.sequence_start_signature = Some(sequence_start);
        }
    } else {
        if state.last_usage_signature.as_deref() == Some(signature.as_str()) {
            return none;
        }
        // Advance expected totals for billed legacy requests so a cumulative re-emission is
        // stale.
        let Some(advanced) = advance(previous.as_ref(), &last)? else {
            state.note_malformed(timestamp_ms, 1);
            return none;
        };
        state.last_cumulative_usage = Some(advanced);
        state.date_baseline(timestamp_ms);
    }
    state.last_usage_signature = Some(signature);

    let mut records: Vec<UsageRecord> = unreported
        .iter()
        .map(|request| state.request_record(&request.usage, request))
        .collect();
    records.push(state.request_record(&last, &state.attribution(timestamp_ms)));
    Some(records)
}

/// Codex's `setupMode` and `homePath` (`CodexSettings`), as far as its usage directory depends
/// on them.
#[derive(Debug, Clone, Default)]
pub struct CodexDirectoryConfig {
    pub setup_mode: String,
    pub home_path: String,
}

/// `codexUsageReader.directories`: `<sharedHomePath>/sessions`, or none without a Codex instance
/// config. An unmanaged instance with no `homePath` takes the environment's trimmed
/// `CODEX_HOME`; then `resolveHomePath` expands `~` or falls back to `<home>/.codex`. `None`
/// hands back: a home Rust cannot resolve without the process cwd.
pub fn codex_usage_directories(
    config: Option<&CodexDirectoryConfig>,
    codex_home: Option<&str>,
    home_directory: &str,
) -> Option<Vec<String>> {
    let Some(config) = config else {
        return Some(Vec::new());
    };
    let trim = |text: &str| {
        text.trim_matches(crate::list_folders::is_js_space)
            .to_owned()
    };
    let environment_home = codex_home.map(trim).filter(|home| !home.is_empty());
    let home_path = match environment_home {
        Some(home) if config.setup_mode != "managed" && trim(&config.home_path).is_empty() => home,
        _ => config.home_path.clone(),
    };
    let shared_home = if trim(&home_path).is_empty() {
        crate::usage_transcript::resolve_under(home_directory, ".codex")?
    } else {
        crate::usage_transcript::resolve_plain(&ortres_paths::expand_home_path(
            &home_path,
            home_directory,
        ))?
    };
    Some(vec![crate::usage_transcript::resolve_under(
        &shared_home,
        "sessions",
    )?])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "usage_codex_tests.rs"]
mod tests;
