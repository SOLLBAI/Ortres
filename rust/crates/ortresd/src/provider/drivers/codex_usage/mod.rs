#![allow(dead_code)]

//! Port of `apps/server/src/provider/Drivers/codexUsage.ts` lines 1–429 (part 1): the scan state and
//! the rollout parser, with the part 2 helpers the parser calls (`noteMalformedRecord`,
//! `codexAttribution`, `codexRequestRecord`, `codexSpeed`).

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

/// `Number.MAX_SAFE_INTEGER`, the bound of `Schema.Int`.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `TokenCount`.
fn token_count(value: &Value) -> Option<u64> {
    let count = value.as_u64().or_else(|| {
        let number = value.as_f64()?;
        (number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER as f64).contains(&number))
            .then_some(number as u64)
    })?;
    (count <= MAX_SAFE_INTEGER).then_some(count)
}

/// `CodexTokenUsage`. Deserializing applies the schema's checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CodexTokenUsage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: u64,
    pub total_tokens: u64,
}

impl<'de> Deserialize<'de> for CodexTokenUsage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        CODEX_USAGE_FIELDS
            .iter()
            .all(|field| value.get(field).is_some())
            .then(|| read_codex_token_usage(Some(&value)))
            .flatten()
            .ok_or_else(|| serde::de::Error::custom("Expected CodexTokenUsage"))
    }
}

pub const CODEX_USAGE_FIELDS: [&str; 6] = [
    "input_tokens",
    "cached_input_tokens",
    "cache_write_input_tokens",
    "output_tokens",
    "reasoning_output_tokens",
    "total_tokens",
];

impl CodexTokenUsage {
    /// The counters in `CODEX_USAGE_FIELDS` order.
    fn counters(&self) -> [i128; 6] {
        [
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
        .map(i128::from)
    }

    /// `readCodexTokenUsage` of counters in `CODEX_USAGE_FIELDS` order.
    fn from_counters(counters: [i128; 6]) -> Option<Self> {
        let mut counts = [0; 6];
        for (count, counter) in counts.iter_mut().zip(counters) {
            *count = u64::try_from(counter)
                .ok()
                .filter(|counter| *counter <= MAX_SAFE_INTEGER)?;
        }
        let [
            input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
            total_tokens,
        ] = counts;
        let usage = Self {
            input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
            total_tokens,
        };
        is_codex_token_usage(&usage).then_some(usage)
    }

    fn minus(&self, other: &Self) -> [i128; 6] {
        let mut counters = self.counters();
        for (counter, other) in counters.iter_mut().zip(other.counters()) {
            *counter -= other;
        }
        counters
    }

    fn is_empty(&self) -> bool {
        self.input_tokens + self.output_tokens == 0
    }

    /// `JSON.stringify(usage)`.
    fn signature(&self) -> String {
        json!(self).to_string()
    }
}

/// `isCodexTokenUsage`: the check across fields.
fn is_codex_token_usage(usage: &CodexTokenUsage) -> bool {
    usage.cached_input_tokens + usage.cache_write_input_tokens <= usage.input_tokens
        && usage.reasoning_output_tokens <= usage.output_tokens
        && usage.total_tokens >= usage.input_tokens + usage.output_tokens
}

/// `readCodexTokenUsage`.
fn read_codex_token_usage(value: Option<&Value>) -> Option<CodexTokenUsage> {
    let raw = value?.as_object()?;
    let input = token_count(raw.get("input_tokens")?)?;
    let output = token_count(raw.get("output_tokens")?)?;
    // Only a missing counter has a default; `null` is malformed.
    let or = |field: &str, default: u64| raw.get(field).map_or(Some(default), token_count);
    CodexTokenUsage::from_counters(
        [
            input,
            or("cached_input_tokens", 0)?,
            or("cache_write_input_tokens", 0)?,
            output,
            or("reasoning_output_tokens", 0)?,
            or("total_tokens", input + output)?,
        ]
        .map(i128::from),
    )
}

/// `dateCodexBaseline`. Every move of the baseline dates it, so an older snapshot re-emitted later
/// is never a rewind.
fn date_codex_baseline(state: &mut CodexScanState, timestamp_ms: i64) {
    state.latest_cumulative_at_ms = Some(
        state
            .latest_cumulative_at_ms
            .map_or(timestamp_ms, |latest| latest.max(timestamp_ms)),
    );
}

/// `rebaseCodexUsage`. A zeroed baseline rebases the counters, so the sequence start measured
/// against it is forgotten.
fn rebase_codex_usage(state: &mut CodexScanState, cumulative: CodexTokenUsage, timestamp_ms: i64) {
    state.last_cumulative_usage = Some(cumulative);
    date_codex_baseline(state, timestamp_ms);
    state.unreported_requests = None;
    if cumulative.is_empty() {
        state.sequence_start_signature = None;
    }
}

/// `advanceCodexUsage`.
fn advance_codex_usage(
    previous: Option<&CodexTokenUsage>,
    last: &CodexTokenUsage,
) -> Option<CodexTokenUsage> {
    let mut counters = last.counters();
    if let Some(previous) = previous {
        for (counter, previous) in counters.iter_mut().zip(previous.counters()) {
            *counter += previous;
        }
    }
    CodexTokenUsage::from_counters(counters)
}

/// `CodexSpeed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodexSpeed {
    Standard,
    Fast,
    Ultrafast,
}

impl From<CodexSpeed> for UsageSpeed {
    fn from(speed: CodexSpeed) -> Self {
        match speed {
            CodexSpeed::Standard => Self::Standard,
            CodexSpeed::Fast => Self::Fast,
            CodexSpeed::Ultrafast => Self::Ultrafast,
        }
    }
}

/// `CodexRequestAttribution`. What a request is billed as is fixed when it is read, not when a
/// later snapshot reconciles it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexRequestAttribution {
    pub timestamp_ms: i64,
    pub model: String,
    pub turn_id: String,
    pub speed: CodexSpeed,
    pub saw_thread_settings: bool,
}

/// `CodexUnreportedRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexUnreportedRequest {
    #[serde(flatten)]
    pub attribution: CodexRequestAttribution,
    pub usage: CodexTokenUsage,
}

/// `unreportedRequests`. An interrupted turn can end before a snapshot reports its last request.
/// Bill those requests only when the `token_usage_record`s since the previous snapshot explain the
/// whole gap; `last` is the final one.
fn unreported_requests(
    previous: Option<&CodexTokenUsage>,
    cumulative: &CodexTokenUsage,
    last: &CodexTokenUsage,
    pending: Option<&[CodexUnreportedRequest]>,
) -> Option<Vec<CodexUnreportedRequest>> {
    let (last_request, earlier) = pending?.split_last()?;
    let mut explained = last_request.usage.counters();
    for request in earlier {
        for (sum, counter) in explained.iter_mut().zip(request.usage.counters()) {
            *sum += counter;
        }
    }
    if cumulative.minus(previous?) != explained {
        return None;
    }
    let remainder = CodexTokenUsage::from_counters(last_request.usage.minus(last))?;
    let last_request = CodexUnreportedRequest {
        attribution: last_request.attribution.clone(),
        usage: remainder,
    };
    Some(
        earlier
            .iter()
            .cloned()
            .chain([last_request])
            .filter(|request| !request.usage.is_empty())
            .collect(),
    )
}

/// `discardedRequests`. A rewound snapshot vouches only for the request it reports, so the
/// anonymous requests read before it can be neither billed nor ruled out as that request's prefix.
fn discarded_requests(pending: Option<&[CodexUnreportedRequest]>, last: &CodexTokenUsage) -> usize {
    let pending = pending.unwrap_or_default();
    let reported = pending.last().is_some_and(|request| request.usage == *last);
    pending.len() - usize::from(reported)
}

/// `CodexScanState`. Codex `token_count` events carry no model or service tier, so both are carried
/// forward: the model from the most recent `turn_context`, the tier from the most recent
/// `thread_settings_applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexScanState {
    pub model: String,
    pub speed: CodexSpeed,
    pub session_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub last_usage_signature: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub last_cumulative_usage: Option<CodexTokenUsage>,
    // Optional so scan states cached before these fields existed stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_start_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cumulative_at_ms: Option<i64>,
    /// `token_usage_record` usage since the last cumulative snapshot, one entry per record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreported_requests: Option<Vec<CodexUnreportedRequest>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_ledger_active: Option<bool>,
    pub malformed_records: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub malformed_record_timestamps: Option<Vec<i64>>,
    pub saw_session_meta: bool,
    pub model_provider: String,
    pub turn_id: String,
    pub saw_thread_settings: bool,
    pub suppressing_fork_copies: bool,
    pub fork_copy_anchor_ms: i64,
}

/// `initialCodexScanState`.
pub fn initial_codex_scan_state() -> CodexScanState {
    CodexScanState {
        model: String::new(),
        speed: CodexSpeed::Standard,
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

/// Forks copy and restamp parent history in a burst (0-40ms gaps); genuine child usage follows a
/// model turn (5s+ observed).
const FORK_COPY_MAX_GAP_MS: i64 = 1000;

/// `isForkedSessionMeta`.
fn is_forked_session_meta(payload: &Value) -> bool {
    payload.get("forked_from_id").is_some_and(Value::is_string)
        || payload
            .get("source")
            .and_then(|source| source.get("subagent"))
            .and_then(|subagent| subagent.get("thread_spawn"))
            .and_then(|spawn| spawn.get("parent_thread_id"))
            .is_some_and(Value::is_string)
}

/// `isForkCopy`. The first usage line past the copied burst ends suppression for the rest of the
/// rollout.
fn is_fork_copy(state: &mut CodexScanState, timestamp_ms: i64) -> bool {
    if !state.suppressing_fork_copies {
        return false;
    }
    if timestamp_ms - state.fork_copy_anchor_ms < FORK_COPY_MAX_GAP_MS {
        state.fork_copy_anchor_ms = timestamp_ms;
        return true;
    }
    state.suppressing_fork_copies = false;
    state.last_usage_signature = None;
    false
}

/// `parseTimestampMs` for the ISO forms `Date.parse` specifies, from the date on. The other forms
/// V8 also reads count as invalid.
fn parse_timestamp_ms(value: Option<&Value>) -> Option<i64> {
    static ISO_DATE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"^[0-9]{4}-[0-9]{2}-[0-9]{2}(T[0-9]{2}:[0-9]{2}(:[0-5][0-9](\.[0-9]{1,9})?)?(Z|[+-][0-9]{2}:[0-9]{2})?)?$",
        )
        .ok()
    });
    let text = value?.as_str()?;
    let parts = ISO_DATE.as_ref()?.captures(text)?;
    let timestamp = if parts.get(4).is_some() {
        text.parse::<jiff::Timestamp>().ok()?
    } else {
        // A date alone is UTC, and a time without an offset is local.
        let zone = if parts.get(1).is_some() {
            jiff::tz::TimeZone::system()
        } else {
            jiff::tz::TimeZone::UTC
        };
        let date = text.parse::<jiff::civil::DateTime>().ok()?;
        zone.to_timestamp(date).ok()?
    };
    Some(timestamp.as_millisecond())
}

/// `parseCodexLine`. Identified request-ledger entries report spending independently of context
/// snapshots. Legacy snapshots validate request deltas against cumulative counters.
pub fn parse_codex_line(line: &str, state: &mut CodexScanState) -> Vec<UsageRecord> {
    serde_json::from_str(line)
        .map(|parsed| parse_codex_record(&parsed, state))
        .unwrap_or_default()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `typeof value === "object" && value !== null`.
fn js_object<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(key)
        .filter(|value| value.is_object() || value.is_array())
}

/// `parseCodexRecord`.
pub fn parse_codex_record(record: &Value, state: &mut CodexScanState) -> Vec<UsageRecord> {
    let Some(payload) = js_object(record, "payload") else {
        return Vec::new();
    };
    match text(record, "type") {
        Some("session_meta") => {
            read_session_meta(record, payload, state);
            return Vec::new();
        }
        Some("turn_context") => {
            state.request_ledger_active = Some(false);
            let model = text(payload, "model");
            if let Some(model) = model {
                state.model = model.to_owned();
            }
            // Model carry is useful for usage, but history recovery needs this context's own
            // identity.
            state.turn_id = text(payload, "turn_id")
                .filter(|_| model.is_some_and(|model| !model.is_empty()))
                .unwrap_or_default()
                .to_owned();
            return Vec::new();
        }
        // Request ledgers include spending that context snapshots can omit.
        Some("token_usage_record") => return read_token_usage_record(record, payload, state),
        _ => {}
    }
    match text(payload, "type") {
        Some("thread_settings_applied") => {
            state.saw_thread_settings = true;
            if let Some(settings) = js_object(payload, "thread_settings") {
                state.speed = codex_speed(settings.get("service_tier"));
            }
            Vec::new()
        }
        Some("token_count") => read_token_count(record, payload, state).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn read_session_meta(record: &Value, payload: &Value, state: &mut CodexScanState) {
    // Only the first meta identifies this session; copied ancestor metas would misattribute later
    // records.
    if state.saw_session_meta {
        return;
    }
    state.saw_session_meta = true;
    let id = payload
        .get("id")
        .filter(|id| !id.is_null())
        .or_else(|| payload.get("session_id"));
    if let Some(id) = id.and_then(Value::as_str) {
        state.session_id = id.to_owned();
    }
    if let Some(model_provider) = text(payload, "model_provider") {
        state.model_provider = model_provider.to_owned();
    }
    if let Some(timestamp_ms) = parse_timestamp_ms(record.get("timestamp"))
        && is_forked_session_meta(payload)
    {
        state.suppressing_fork_copies = true;
        state.fork_copy_anchor_ms = timestamp_ms;
    }
}

fn read_token_usage_record(
    record: &Value,
    payload: &Value,
    state: &mut CodexScanState,
) -> Vec<UsageRecord> {
    let (Some(timestamp_ms), Some(usage)) = (
        parse_timestamp_ms(record.get("timestamp")),
        read_codex_token_usage(payload.get("usage")),
    ) else {
        return Vec::new();
    };
    // Copied history is already billed in the parent.
    if state.model.is_empty() || is_fork_copy(state, timestamp_ms) {
        return Vec::new();
    }
    let attribution = codex_attribution(state, timestamp_ms);
    let Some(response_id) = text(payload, "response_id").filter(|id| !id.is_empty()) else {
        state.request_ledger_active = Some(false);
        state
            .unreported_requests
            .get_or_insert_default()
            .push(CodexUnreportedRequest { attribution, usage });
        return Vec::new();
    };
    let pending = state.unreported_requests.take().unwrap_or_default();
    state.request_ledger_active = Some(true);
    for usage in pending.iter().map(|request| &request.usage).chain([&usage]) {
        state.last_cumulative_usage =
            advance_codex_usage(state.last_cumulative_usage.as_ref(), usage);
    }
    date_codex_baseline(state, timestamp_ms);
    let identified = UsageRecord {
        dedupe_key: Some(json!(["codex", state.session_id, response_id]).to_string()),
        ..codex_request_record(state, &usage, &attribution)
    };
    pending
        .iter()
        .map(|request| codex_request_record(state, &request.usage, &request.attribution))
        .chain([identified])
        .collect()
}

/// The `token_count` branch of `parseCodexRecord`; `None` is an empty result.
fn read_token_count(
    record: &Value,
    payload: &Value,
    state: &mut CodexScanState,
) -> Option<Vec<UsageRecord>> {
    let info = js_object(payload, "info")?;
    // Codex may re-emit these counters after the model or timestamp becomes available.
    let timestamp_ms = parse_timestamp_ms(record.get("timestamp"))?;
    if state.model.is_empty() {
        return None;
    }

    let last = read_codex_token_usage(info.get("last_token_usage"));
    let raw_cumulative = info
        .get("total_token_usage")
        .filter(|cumulative| !cumulative.is_null());
    let has_cumulative = raw_cumulative.is_some();
    let cumulative = read_codex_token_usage(raw_cumulative);

    if is_fork_copy(state, timestamp_ms) {
        // Copied history is already billed in the parent, but establishes the child's baseline.
        let signature = last.as_ref().map(CodexTokenUsage::signature);
        if let Some(cumulative) = cumulative {
            rebase_codex_usage(state, cumulative, timestamp_ms);
        } else if let Some(last) = &last
            && !has_cumulative
            && signature != state.last_usage_signature
        {
            state.last_cumulative_usage =
                advance_codex_usage(state.last_cumulative_usage.as_ref(), last);
            date_codex_baseline(state, timestamp_ms);
        }
        state.last_usage_signature = signature;
        return None;
    }

    // Context snapshots can rewind on resume and omit compaction spending; identified requests are
    // authoritative.
    if state.request_ledger_active == Some(true) {
        if let Some(cumulative) = cumulative {
            rebase_codex_usage(state, cumulative, timestamp_ms);
        }
        return None;
    }

    let previous = state.last_cumulative_usage;
    let latest_cumulative_at_ms = state.latest_cumulative_at_ms;
    let pending = state.unreported_requests.clone();
    // A valid snapshot remains the next baseline even when its paired request is malformed.
    if let Some(cumulative) = cumulative {
        rebase_codex_usage(state, cumulative, timestamp_ms);
    }
    let Some(last) = last.filter(|_| !has_cumulative || cumulative.is_some()) else {
        note_malformed_record(state, timestamp_ms, 1);
        return None;
    };

    // Zero-component counters report context size, not a request: fill_to_context_window, or the
    // post-compaction marker whose total is the new context size (its cumulative may reset to
    // zero).
    if last.is_empty() {
        state.last_usage_signature = None;
        return None;
    }
    if cumulative.is_some() && cumulative == previous {
        return None;
    }
    if last.total_tokens != last.input_tokens + last.output_tokens {
        note_malformed_record(state, timestamp_ms, 1);
        return None;
    }

    let signature = last.signature();
    let mut unreported = Vec::new();
    if let Some(cumulative) = cumulative {
        // A session resumed in a new Codex process restarts its cumulative counters at this
        // request.
        let restarted = cumulative == last;
        let sequence_start = json!([timestamp_ms, last]).to_string();
        // Only the same event is a replay; a later request can restart with identical counters.
        if restarted && state.sequence_start_signature.as_ref() == Some(&sequence_start) {
            state.last_cumulative_usage = previous;
            // The retained baseline keeps its own age; one of unknown age must not take the
            // replay's.
            if latest_cumulative_at_ms.is_none() {
                state.latest_cumulative_at_ms = None;
            }
            return None;
        }
        // Forks and paginated continuations can inherit totals without copying a counter snapshot,
        // and a later request can continue from an earlier snapshot; a re-emitted old snapshot is
        // not later. Only bill the latest request, and require the unseen prefix to be valid usage
        // too. A baseline of unknown age (a scan state cached before every move dated it) cannot
        // order the snapshot.
        let lowered = previous.is_some_and(|previous| {
            cumulative
                .minus(&previous)
                .iter()
                .any(|difference| *difference < 0)
        });
        let rewound =
            lowered && latest_cumulative_at_ms.is_some_and(|latest| timestamp_ms > latest);
        let reconciled = match previous {
            Some(previous) if !rewound => cumulative.minus(&previous) == last.counters(),
            _ => CodexTokenUsage::from_counters(cumulative.minus(&last)).is_some(),
        };
        if !restarted && !reconciled {
            let bridged =
                unreported_requests(previous.as_ref(), &cumulative, &last, pending.as_deref());
            let Some(bridged) = bridged else {
                // A rejected snapshot from before the baseline's time is a replay, not the next
                // baseline. At the baseline's own time only lower counters are one; zeroed counters
                // still rebase.
                let replayed = latest_cumulative_at_ms.is_some_and(|latest| {
                    timestamp_ms < latest
                        || (timestamp_ms == latest && lowered && !cumulative.is_empty())
                });
                if replayed {
                    state.last_cumulative_usage = previous;
                    if pending.is_some() {
                        state.unreported_requests = pending;
                    }
                }
                note_malformed_record(state, timestamp_ms, 1);
                return None;
            };
            unreported = bridged;
        } else if !restarted && rewound {
            note_malformed_record(
                state,
                timestamp_ms,
                discarded_requests(pending.as_deref(), &last),
            );
        }
        if restarted {
            state.sequence_start_signature = Some(sequence_start);
        }
    } else {
        if state.last_usage_signature.as_ref() == Some(&signature) {
            return None;
        }
        // Advance expected totals for billed legacy requests so a cumulative re-emission is stale.
        let Some(advanced) = advance_codex_usage(previous.as_ref(), &last) else {
            note_malformed_record(state, timestamp_ms, 1);
            return None;
        };
        state.last_cumulative_usage = Some(advanced);
        date_codex_baseline(state, timestamp_ms);
    }
    state.last_usage_signature = Some(signature);

    let latest = codex_request_record(state, &last, &codex_attribution(state, timestamp_ms));
    Some(
        unreported
            .iter()
            .map(|request| codex_request_record(state, &request.usage, &request.attribution))
            .chain([latest])
            .collect(),
    )
}

/// `noteMalformedRecord`.
fn note_malformed_record(state: &mut CodexScanState, timestamp_ms: i64, count: usize) {
    state.malformed_records += count as u64;
    state
        .malformed_record_timestamps
        .get_or_insert_default()
        .extend(std::iter::repeat_n(timestamp_ms, count));
}

/// `codexAttribution`.
fn codex_attribution(state: &CodexScanState, timestamp_ms: i64) -> CodexRequestAttribution {
    CodexRequestAttribution {
        timestamp_ms,
        model: state.model.clone(),
        turn_id: state.turn_id.clone(),
        speed: state.speed,
        saw_thread_settings: state.saw_thread_settings,
    }
}

/// `codexRequestRecord`.
fn codex_request_record(
    state: &CodexScanState,
    usage: &CodexTokenUsage,
    attribution: &CodexRequestAttribution,
) -> UsageRecord {
    let unresolved = !attribution.saw_thread_settings
        && state.model_provider == "openai"
        && !state.session_id.is_empty()
        && !attribution.turn_id.is_empty();
    UsageRecord {
        provider: "codex".to_owned(),
        timestamp_ms: attribution.timestamp_ms,
        model: attribution.model.clone(),
        rate_model: None,
        session_id: state.session_id.clone(),
        totals: UsageTokenTotals {
            // Codex reports `input_tokens` inclusive of the cached portion.
            uncached_input_tokens: usage.input_tokens
                - usage.cached_input_tokens
                - usage.cache_write_input_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            cache_creation_tokens: usage.cache_write_input_tokens,
            output_tokens: usage.output_tokens,
            // Reported inside output_tokens, surfaced separately for the token mix.
            reasoning_tokens: usage.reasoning_output_tokens,
        },
        cache_creation_1h_tokens: None,
        reported_cost_usd: None,
        speed: attribution.speed.into(),
        unresolved_service_tier_turn_id: unresolved.then(|| attribution.turn_id.clone()),
        dedupe_key: None,
    }
}

/// `codexSpeed`. Missing, default and standard tiers bill as standard; fast aliases priority.
fn codex_speed(service_tier: Option<&Value>) -> CodexSpeed {
    match service_tier.and_then(Value::as_str) {
        Some("priority" | "fast") => CodexSpeed::Fast,
        Some("ultrafast") => CodexSpeed::Ultrafast,
        _ => CodexSpeed::Standard,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const EVENT_TIME: &str = "2026-08-01T05:17:49.919Z";
    const FORK_INSTANT: &str = "2026-08-01T05:00:00.000Z";

    fn parse(line: &Value, state: &mut CodexScanState) -> Option<UsageRecord> {
        let mut records = parse_codex_line(&line.to_string(), state);
        assert!(records.len() <= 1);
        records.pop()
    }

    fn output(line: &Value, state: &mut CodexScanState) -> Option<u64> {
        parse(line, state).map(|record| record.totals.output_tokens)
    }

    fn total_tokens(record: &UsageRecord) -> u64 {
        let totals = &record.totals;
        totals.uncached_input_tokens
            + totals.cached_input_tokens
            + totals.cache_creation_tokens
            + totals.output_tokens
    }

    /// The tokens each line bills, 0 for none.
    fn billed(lines: &[Value], state: &mut CodexScanState) -> Vec<u64> {
        lines
            .iter()
            .map(|line| parse(line, state).as_ref().map_or(0, total_tokens))
            .collect()
    }

    fn malformed(state: &CodexScanState) -> usize {
        state
            .malformed_record_timestamps
            .as_ref()
            .map_or(0, Vec::len)
    }

    fn session_meta() -> Value {
        json!({
            "type": "session_meta",
            "timestamp": "2026-08-01T05:17:41.289Z",
            "payload": { "type": "session_meta", "id": "019fbbc1-b12c-7360-a685-28c181f0025f" },
        })
    }

    fn turn_context() -> Value {
        json!({
            "type": "turn_context",
            "timestamp": "2026-08-01T05:17:42.694Z",
            "payload": { "type": "turn_context", "model": "gpt-5.6-sol" },
        })
    }

    fn state_in_turn() -> CodexScanState {
        let mut state = initial_codex_scan_state();
        assert_eq!(parse(&turn_context(), &mut state), None);
        state
    }

    fn token_count_line(input: u64, cached: u64, output: u64, reasoning: u64) -> Value {
        json!({
            "type": "event_msg",
            "timestamp": EVENT_TIME,
            "payload": {
                "type": "token_count",
                "info": {
                    "last_token_usage": {
                        "input_tokens": input,
                        "cached_input_tokens": cached,
                        "cache_write_input_tokens": 0,
                        "output_tokens": output,
                        "reasoning_output_tokens": reasoning,
                    },
                },
            },
        })
    }

    fn counters(input: u64, output: u64) -> Value {
        usage(input, 0, 0, output, 0)
    }

    fn usage(input: u64, cached: u64, written: u64, output: u64, reasoning: u64) -> Value {
        json!({
            "input_tokens": input,
            "cached_input_tokens": cached,
            "cache_write_input_tokens": written,
            "output_tokens": output,
            "reasoning_output_tokens": reasoning,
            "total_tokens": input + output,
        })
    }

    fn with(mut value: Value, key: &str, replacement: impl Into<Value>) -> Value {
        value[key] = replacement.into();
        value
    }

    /// A snapshot whose cumulative counters are absent.
    fn counted_last(last: Value) -> Value {
        json!({
            "type": "event_msg",
            "timestamp": EVENT_TIME,
            "payload": { "type": "token_count", "info": { "last_token_usage": last } },
        })
    }

    fn counted(last: Value, total: Value) -> Value {
        let mut line = counted_last(last);
        line["payload"]["info"]["total_token_usage"] = total;
        line
    }

    fn stamped(timestamp: &str, line: Value) -> Value {
        with(line, "timestamp", timestamp)
    }

    fn at(time: &str, line: Value) -> Value {
        stamped(&format!("2026-08-01T{time}.000Z"), line)
    }

    fn marker(total: Value) -> Value {
        let mut line = counted(with(counters(0, 0), "total_tokens", 26387), total);
        line["payload"]["info"]["model_context_window"] = json!(475_000);
        line
    }

    fn usage_record(timestamp: &str, usage: Value) -> Value {
        json!({ "type": "token_usage_record", "timestamp": timestamp, "payload": { "usage": usage } })
    }

    fn detailed_request() -> Value {
        usage(100, 30, 10, 20, 5)
    }

    fn detailed_totals() -> UsageTokenTotals {
        UsageTokenTotals {
            uncached_input_tokens: 60,
            cached_input_tokens: 30,
            cache_creation_tokens: 10,
            output_tokens: 20,
            reasoning_tokens: 5,
        }
    }

    #[test]
    fn attributes_usage_to_the_model_from_the_preceding_turn_context() {
        let mut state = initial_codex_scan_state();
        parse(&session_meta(), &mut state);
        parse(&turn_context(), &mut state);
        let record = parse(&token_count_line(19239, 11008, 299, 116), &mut state).unwrap();
        assert_eq!(record.provider, "codex");
        assert_eq!(record.model, "gpt-5.6-sol");
        assert_eq!(record.session_id, "019fbbc1-b12c-7360-a685-28c181f0025f");
        assert_eq!(record.totals.uncached_input_tokens, 19239 - 11008);
        assert_eq!(record.totals.cached_input_tokens, 11008);
        assert_eq!(record.totals.reasoning_tokens, 116);
    }

    #[test]
    fn skips_a_repeated_token_count_so_deltas_are_not_double_counted() {
        let mut state = state_in_turn();
        assert!(parse(&token_count_line(100, 0, 10, 0), &mut state).is_some());
        assert_eq!(parse(&token_count_line(100, 0, 10, 0), &mut state), None);
    }

    #[test]
    fn does_not_consume_counters_before_the_model_and_timestamp_are_valid() {
        let mut state = initial_codex_scan_state();
        assert_eq!(parse(&token_count_line(100, 0, 10, 0), &mut state), None);
        parse(&turn_context(), &mut state);
        assert!(parse(&token_count_line(100, 0, 10, 0), &mut state).is_some());

        let mut state = initial_codex_scan_state();
        let line = counted(counters(100, 20), counters(100, 20));
        assert_eq!(parse(&line, &mut state), None);
        parse(&turn_context(), &mut state);
        assert_eq!(parse(&stamped("invalid", line.clone()), &mut state), None);
        assert_eq!(output(&line, &mut state), Some(20));
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn ignores_stale_changed_requests_but_counts_equal_requests_when_totals_advance() {
        let mut state = state_in_turn();
        let request = || counters(100, 20);
        assert_eq!(output(&counted(request(), request()), &mut state), Some(20));
        assert_eq!(
            parse(&counted(counters(20, 5), request()), &mut state),
            None
        );
        let mut estimate = counted(with(counters(0, 0), "total_tokens", 20330), request());
        estimate["payload"]["info"]["model_context_window"] = json!(258_400);
        assert_eq!(parse(&estimate, &mut state), None);
        assert_eq!(
            output(&counted(request(), counters(200, 40)), &mut state),
            Some(20)
        );

        for (scale, tier, speed) in [
            (3, "priority", UsageSpeed::Fast),
            (4, "ultrafast", UsageSpeed::Ultrafast),
        ] {
            parse(
                &json!({ "type": "turn_context", "payload": { "model": "gpt-6-astra" } }),
                &mut state,
            );
            parse(&tier_line(EVENT_TIME, json!(tier)), &mut state);
            let line = counted(request(), counters(100 * scale, 20 * scale));
            let record = parse(&line, &mut state).unwrap();
            assert_eq!(record.model, "gpt-6-astra");
            assert_eq!(record.speed, speed);
            assert_eq!(record.totals.uncached_input_tokens, 100);
            assert_eq!(record.totals.output_tokens, 20);
        }
        assert_eq!(malformed(&state), 0);
    }

    fn tier_line(timestamp: &str, tier: Value) -> Value {
        json!({
            "type": "event_msg",
            "timestamp": timestamp,
            "payload": {
                "type": "thread_settings_applied",
                "thread_settings": { "service_tier": tier },
            },
        })
    }

    #[test]
    fn does_not_rebill_legacy_requests_or_drop_the_next_cumulative_delta() {
        for initial_cumulative in [false, true] {
            let mut state = state_in_turn();
            let first = || counters(100, 20);
            let line = if initial_cumulative {
                counted(first(), first())
            } else {
                counted_last(first())
            };
            assert_eq!(output(&line, &mut state), Some(20));
            assert_eq!(parse(&counted_last(first()), &mut state), None);
            assert_eq!(output(&counted_last(counters(20, 5)), &mut state), Some(5));
            assert_eq!(
                parse(&counted(counters(20, 5), counters(120, 25)), &mut state),
                None
            );
            assert_eq!(
                output(&counted(counters(10, 2), counters(130, 27)), &mut state),
                Some(2)
            );
            assert_eq!(malformed(&state), 0);
        }
    }

    #[test]
    fn checks_every_cumulative_component_and_recovers_using_a_valid_baseline() {
        for field in CODEX_USAGE_FIELDS {
            let mut state = state_in_turn();
            let request = detailed_request;
            assert_eq!(
                parse(&counted(request(), request()), &mut state)
                    .unwrap()
                    .totals,
                detailed_totals()
            );
            let mut total = request();
            let add = |total: &mut Value, key: &str, amount: u64| {
                total[key] = json!(total[key].as_u64().unwrap() + amount);
            };
            for key in CODEX_USAGE_FIELDS {
                add(&mut total, key, request()[key].as_u64().unwrap());
            }
            add(&mut total, field, 1);
            if field == "input_tokens" || field == "output_tokens" {
                add(&mut total, "total_tokens", 1);
            }
            assert_eq!(
                parse(&counted(request(), total.clone()), &mut state),
                None,
                "{field}"
            );
            assert_eq!(malformed(&state), 1, "{field}");
            for key in CODEX_USAGE_FIELDS {
                add(&mut total, key, request()[key].as_u64().unwrap());
            }
            assert_eq!(
                output(&counted(request(), total), &mut state),
                Some(20),
                "{field}"
            );
            assert_eq!(malformed(&state), 1, "{field}");
        }
    }

    #[test]
    fn bills_only_the_latest_request_without_an_initial_counter_baseline() {
        for source in ["continuation", "fork", "subagent"] {
            let mut meta = json!({
                "type": "session_meta",
                "timestamp": "2026-08-01T05:17:41.000Z",
                "payload": { "id": "child", "model_provider": "openai", "source": "vscode" },
            });
            if source == "fork" {
                meta["payload"]["forked_from_id"] = json!("parent");
            }
            if source == "subagent" {
                meta["payload"]["source"] =
                    json!({ "subagent": { "thread_spawn": { "parent_thread_id": "parent" } } });
            }
            let mut state = initial_codex_scan_state();
            parse(&meta, &mut state);
            parse(&turn_context(), &mut state);
            let cumulative = || usage(500, 200, 20, 60, 15);
            let first = counted(detailed_request(), cumulative());
            let record = parse(&first, &mut state).unwrap();
            assert_eq!(record.session_id, "child", "{source}");
            assert_eq!(record.totals, detailed_totals(), "{source}");
            assert_eq!(parse(&first, &mut state), None, "{source}");
            assert_eq!(
                parse(&counted(counters(10, 2), cumulative()), &mut state),
                None
            );
            assert_eq!(
                output(
                    &counted(counters(10, 2), usage(510, 200, 20, 62, 15)),
                    &mut state
                ),
                Some(2)
            );
            assert_eq!(malformed(&state), 0, "{source}");
        }
    }

    #[test]
    fn rejects_an_initial_snapshot_with_an_impossible_inherited_baseline() {
        for cumulative in [
            usage(90, 60, 20, 40, 10),
            usage(200, 60, 20, 10, 5),
            usage(200, 20, 20, 40, 10),
            usage(200, 60, 5, 40, 10),
            usage(200, 60, 20, 40, 3),
            usage(110, 60, 20, 40, 10),
            usage(200, 60, 20, 30, 20),
        ] {
            let mut state = state_in_turn();
            let line = counted(detailed_request(), cumulative.clone());
            assert_eq!(parse(&line, &mut state), None, "{cumulative}");
            assert_eq!(malformed(&state), 1, "{cumulative}");
            assert_eq!(json!(state.last_cumulative_usage), cumulative);
        }
    }

    #[test]
    fn skips_malformed_counters_and_recovers() {
        let request = || counters(100, 20);
        for (last, total, next) in [
            (
                with(request(), "cached_input_tokens", -1),
                counters(200, 40),
                counters(300, 60),
            ),
            (
                request(),
                with(counters(200, 40), "output_tokens", "40"),
                counters(200, 40),
            ),
        ] {
            let mut state = state_in_turn();
            parse(&counted(request(), request()), &mut state);
            assert_eq!(parse(&counted(last, total), &mut state), None);
            assert_eq!(malformed(&state), 1);
            assert_eq!(output(&counted(request(), next), &mut state), Some(20));
            assert_eq!(malformed(&state), 1);
        }
    }

    #[test]
    fn bills_only_the_reported_request_when_usage_records_sit_between_snapshots() {
        let mut state = state_in_turn();
        let record = |usage| usage_record("2026-08-01T05:17:45.000Z", usage);
        parse(&counted(counters(100, 20), counters(100, 20)), &mut state);
        for usage in [counters(40, 5), counters(60, 15), counters(30, 3)] {
            assert_eq!(parse(&record(usage), &mut state), None);
        }
        assert_eq!(
            output(&counted(counters(100, 20), counters(200, 40)), &mut state),
            Some(20)
        );
        // Records explained by an earlier snapshot cannot bridge a later gap.
        parse(&record(counters(10, 2)), &mut state);
        assert_eq!(
            parse(&counted(counters(10, 2), counters(340, 65)), &mut state),
            None
        );
        assert_eq!(state.malformed_records, 1);
    }

    #[test]
    fn bills_each_interrupted_request_with_the_model_tier_and_time_it_was_read_under() {
        let time = |time: &str| format!("2026-11-0{time}Z");
        let context = |at: &str, turn_id: &str, model: &str| {
            json!({
                "type": "turn_context",
                "timestamp": time(at),
                "payload": { "turn_id": turn_id, "model": model },
            })
        };
        let tier = |at: &str, tier: &str| tier_line(&time(at), json!(tier));
        let request = |at: &str, usage| usage_record(&time(at), usage);
        let snapshot = |at: &str, last, total| stamped(&time(at), counted(last, total));
        let lines = [
            json!({
                "type": "session_meta",
                "timestamp": time("1T23:59:50"),
                "payload": { "id": "session-a", "model_provider": "openai" },
            }),
            context("1T23:59:50", "turn-1", "gpt-6-sol"),
            request("1T23:59:51", counters(100, 20)),
            snapshot("1T23:59:52", counters(100, 20), counters(100, 20)),
            // One interrupted turn whose requests straddle midnight.
            request("1T23:59:59", counters(150, 10)),
            request("2T00:00:01", counters(50, 5)),
            tier("2T00:00:02", "priority"),
            context("2T00:00:02", "turn-2", "gpt-6-astra"),
            request("2T00:00:03", counters(50, 5)),
            request("2T00:00:04", counters(30, 5)),
            tier("2T00:00:05", "default"),
            context("2T00:00:05", "turn-3", "gpt-6-sol"),
            request("2T00:00:06", counters(200, 30)),
            snapshot("2T00:00:07", counters(200, 30), counters(580, 75)),
        ];
        let mut state = initial_codex_scan_state();
        let parsed: Vec<_> = lines
            .iter()
            .flat_map(|line| parse_codex_line(&line.to_string(), &mut state))
            .map(|record| {
                (
                    total_tokens(&record),
                    record.model,
                    record.speed,
                    record.timestamp_ms,
                    record.unresolved_service_tier_turn_id,
                )
            })
            .collect();
        // Date.parse("2026-11-02T00:00:00Z")
        let midnight = 1_793_577_600_000;
        let row = |tokens, model: &str, speed, seconds: i64, turn: Option<&str>| {
            (
                tokens,
                model.to_owned(),
                speed,
                midnight + seconds * 1000,
                turn.map(str::to_owned),
            )
        };
        assert_eq!(
            parsed,
            vec![
                row(120, "gpt-6-sol", UsageSpeed::Standard, -8, Some("turn-1")),
                row(160, "gpt-6-sol", UsageSpeed::Standard, -1, Some("turn-1")),
                row(55, "gpt-6-sol", UsageSpeed::Standard, 1, Some("turn-1")),
                row(55, "gpt-6-astra", UsageSpeed::Fast, 3, None),
                row(35, "gpt-6-astra", UsageSpeed::Fast, 4, None),
                row(230, "gpt-6-sol", UsageSpeed::Standard, 7, None),
            ]
        );
        assert_eq!(state.malformed_records, 0);
    }

    #[test]
    fn bills_request_ledger_usage_through_resumed_context_counters_and_compaction() {
        let request = |response_id: &str, usage| {
            let mut line = usage_record("2026-08-01T05:17:45.000Z", usage);
            line["payload"]["response_id"] = json!(response_id);
            line
        };
        let snapshot = |last: (u64, u64), total: (u64, u64)| {
            counted(counters(last.0, last.1), counters(total.0, total.1))
        };
        let mut state = initial_codex_scan_state();
        parse(&session_meta(), &mut state);
        parse(&turn_context(), &mut state);
        parse(&snapshot((100, 20), (1000, 200)), &mut state);
        // Resume restores older context counters, while the request ledger continues.
        assert_eq!(
            output(&request("response-1", counters(80, 10)), &mut state),
            Some(10)
        );
        assert_eq!(parse(&snapshot((80, 10), (580, 110)), &mut state), None);
        // Rate-limit refreshes repeat the snapshot without another request.
        assert_eq!(parse(&snapshot((80, 10), (580, 110)), &mut state), None);
        assert_eq!(
            output(&request("compaction", counters(90, 15)), &mut state),
            Some(15)
        );
        parse(&turn_context(), &mut state);
        let compacted = counted(with(counters(0, 0), "total_tokens", 40), counters(580, 110));
        assert_eq!(parse(&compacted, &mut state), None);
        assert_eq!(
            output(&request("response-2", counters(30, 5)), &mut state),
            Some(5)
        );
        assert_eq!(parse(&snapshot((30, 5), (610, 115)), &mut state), None);
        assert_eq!(state.malformed_records, 0);
        // A later turn from an older CLI can still report usage through snapshots alone.
        parse(&turn_context(), &mut state);
        assert_eq!(output(&snapshot((20, 2), (630, 117)), &mut state), Some(2));
        assert_eq!(
            output(&request("interrupted", counters(40, 4)), &mut state),
            Some(4)
        );
        parse(&turn_context(), &mut state);
        assert_eq!(output(&snapshot((10, 1), (680, 122)), &mut state), Some(1));
        assert_eq!(parse(&request("", counters(15, 3)), &mut state), None);
        parse(&turn_context(), &mut state);
        let upgraded = request("upgraded", counters(25, 5)).to_string();
        let transition = parse_codex_line(&upgraded, &mut state);
        let outputs: Vec<u64> = transition
            .iter()
            .map(|record| record.totals.output_tokens)
            .collect();
        assert_eq!(outputs, [3, 5]);
        assert_eq!(
            transition[1].dedupe_key.as_deref(),
            Some(r#"["codex","019fbbc1-b12c-7360-a685-28c181f0025f","upgraded"]"#)
        );
        assert_eq!(parse(&snapshot((25, 5), (720, 130)), &mut state), None);
        assert_eq!(parse(&request("", counters(10, 1)), &mut state), None);
        assert_eq!(output(&snapshot((10, 1), (730, 131)), &mut state), Some(1));
        assert_eq!(parse(&snapshot((10, 1), (730, 131)), &mut state), None);
        assert_eq!(state.malformed_records, 0);
    }

    #[test]
    fn does_not_bill_a_context_window_estimate_or_lose_the_following_real_request() {
        let mut state = state_in_turn();
        parse(&counted(counters(100, 20), counters(100, 20)), &mut state);
        let estimate = |total: u64| with(counters(0, 0), "total_tokens", total);
        let mut line = counted(estimate(880), estimate(1000));
        line["payload"]["info"]["model_context_window"] = json!(1000);
        assert_eq!(parse(&line, &mut state), None);
        let next = counted(counters(10, 2), with(counters(10, 2), "total_tokens", 1012));
        assert_eq!(output(&next, &mut state), Some(2));
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn accepts_the_post_compaction_context_marker_without_a_malformed_record() {
        for prior_request in [false, true] {
            let mut state = state_in_turn();
            if prior_request {
                parse(&counted(counters(100, 20), counters(100, 20)), &mut state);
            }
            assert_eq!(parse(&marker(counters(0, 0)), &mut state), None);
            assert_eq!(
                output(&counted(counters(30, 5), counters(30, 5)), &mut state),
                Some(5)
            );
            assert_eq!(malformed(&state), 0);
        }
    }

    #[test]
    fn bills_the_first_request_after_a_resume_restarts_the_cumulative_counters() {
        let mut state = state_in_turn();
        let lines = [
            counted(counters(100, 20), counters(100, 20)),
            counted(counters(30, 5), counters(30, 5)),
            counted(counters(10, 2), counters(40, 7)),
        ];
        assert_eq!(billed(&lines, &mut state), [120, 35, 12]);
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn handles_cumulative_counters_that_rewind() {
        let later = |line| stamped("2026-08-01T07:17:49.919Z", line);
        for (name, tail, processed, skipped) in [
            (
                "bills a later request that continues from an earlier snapshot",
                vec![
                    later(counted(counters(20, 4), counters(130, 26))),
                    later(counted(counters(5, 1), counters(135, 27))),
                ],
                vec![120, 12, 35, 24, 6],
                0,
            ),
            (
                "does not bill a re-emitted earlier snapshot again",
                vec![counted(counters(10, 2), counters(110, 22))],
                vec![120, 12, 35, 0],
                1,
            ),
        ] {
            let mut state = state_in_turn();
            let mut lines = vec![
                counted(counters(100, 20), counters(100, 20)),
                counted(counters(10, 2), counters(110, 22)),
                counted(counters(30, 5), counters(140, 27)),
            ];
            lines.extend(tail);
            assert_eq!(billed(&lines, &mut state), processed, "{name}");
            assert_eq!(malformed(&state), skipped, "{name}");
        }
    }

    #[test]
    fn orders_snapshots_against_the_dated_baseline() {
        let first = || counted(counters(100, 20), counters(100, 20));
        let second = || counted(counters(20, 4), counters(120, 24));
        let third = || counted(counters(30, 6), counters(150, 30));
        for (name, lines, undated_after, processed, skipped) in [
            (
                "does not bill an older snapshot re-emitted after requests without cumulative counters",
                vec![
                    at("10:00:00", first()),
                    at("10:00:05", counted_last(counters(20, 4))),
                    at("10:00:10", counted_last(counters(30, 6))),
                    at("10:00:05", second()),
                ],
                None,
                vec![120, 24, 36, 0],
                1,
            ),
            (
                "bills a rewind that follows a request without cumulative counters",
                vec![
                    at("10:00:00", counted_last(counters(100, 20))),
                    at("10:00:10", counted(counters(20, 4), counters(60, 12))),
                ],
                None,
                vec![120, 24],
                0,
            ),
            (
                "keeps the baseline when it rejects an older snapshot, so the replay that follows is not billed",
                vec![
                    at("10:00:00", first()),
                    at("10:00:05", second()),
                    at("10:00:10", third()),
                    at("10:00:05", second()),
                    at("10:00:10", third()),
                ],
                None,
                vec![120, 24, 36, 0, 0],
                1,
            ),
            (
                "keeps the baseline when it rejects a lower snapshot from the baseline's own time",
                vec![
                    at("10:00:00", first()),
                    at("10:00:00", second()),
                    at("10:00:00", third()),
                    at("10:00:00", second()),
                    at("10:00:00", third()),
                ],
                None,
                vec![120, 24, 36, 0, 0],
                1,
            ),
            (
                "does not bill replayed snapshots against a cached baseline of unknown age",
                vec![
                    at("10:00:00", first()),
                    at("10:00:05", second()),
                    at("10:00:10", third()),
                    at("10:00:00", first()),
                    at("10:00:05", second()),
                ],
                Some(3),
                vec![120, 24, 36, 0, 0],
                1,
            ),
            (
                "warns about the anonymous request a rewound snapshot does not report",
                vec![
                    at("10:00:00", first()),
                    at("10:00:05", usage_record("", counters(40, 8))),
                    at("10:00:06", usage_record("", counters(20, 4))),
                    at("10:00:07", counted(counters(20, 4), counters(60, 12))),
                    at("10:00:08", counted(counters(10, 2), counters(70, 14))),
                ],
                None,
                vec![120, 0, 0, 24, 12],
                1,
            ),
        ] {
            let mut state = state_in_turn();
            let split = undated_after.unwrap_or(lines.len());
            let mut result = billed(&lines[..split], &mut state);
            if undated_after.is_some() {
                state.latest_cumulative_at_ms = None;
            }
            result.extend(billed(&lines[split..], &mut state));
            assert_eq!(result, processed, "{name}");
            assert_eq!(malformed(&state), skipped, "{name}");
        }
    }

    #[test]
    fn ignores_a_replay_of_the_current_sequences_first_request() {
        let mut state = state_in_turn();
        let request = || counters(100, 20);
        let lines = [
            counted(request(), request()),
            counted(request(), counters(200, 40)),
            counted(request(), request()),
            counted(request(), counters(300, 60)),
        ];
        assert_eq!(billed(&lines, &mut state), [120, 120, 0, 120]);
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn bills_a_genuine_restart_with_the_same_counters_at_a_new_timestamp() {
        let mut state = state_in_turn();
        let request = || counters(100, 20);
        let lines = [
            counted(request(), request()),
            counted(request(), counters(200, 40)),
            stamped("2026-08-01T05:18:49.919Z", counted(request(), request())),
            counted(counters(30, 5), counters(130, 25)),
        ];
        assert_eq!(billed(&lines, &mut state), [120, 120, 120, 35]);
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn bills_a_request_equal_to_the_old_sequence_start_only_after_a_marker_reset() {
        for (marker_total, next_total, processed) in [
            (counters(0, 0), counters(130, 25), [120, 120, 0, 120, 35]),
            (counters(200, 40), counters(230, 45), [120, 120, 0, 0, 35]),
        ] {
            let mut state = state_in_turn();
            let request = || counters(100, 20);
            let lines = [
                counted(request(), request()),
                counted(request(), counters(200, 40)),
                marker(marker_total),
                counted(request(), request()),
                counted(counters(30, 5), next_total),
            ];
            assert_eq!(billed(&lines, &mut state), processed);
            assert_eq!(malformed(&state), 0);
        }
    }

    #[test]
    fn forgets_the_old_sequence_start_when_a_malformed_pair_zeroes_the_baseline() {
        let mut state = state_in_turn();
        let request = || counters(100, 20);
        let lines = [
            counted(request(), request()),
            counted(counters(30, 5), counters(0, 0)),
            counted(request(), request()),
            counted(counters(30, 5), counters(130, 25)),
        ];
        assert_eq!(billed(&lines, &mut state), [120, 0, 120, 35]);
        assert_eq!(malformed(&state), 1);
    }

    #[test]
    fn retains_tier_evidence_only_for_the_own_openai_session_until_native_settings_arrive() {
        let meta = |id: &str, provider: Option<&str>| {
            let mut line = json!({ "type": "session_meta", "payload": { "id": id } });
            if let Some(provider) = provider {
                line["payload"]["model_provider"] = json!(provider);
            }
            line
        };
        let context = |turn_id: Option<&str>, model: Option<&str>| {
            let mut line = json!({ "type": "turn_context", "payload": {} });
            if let Some(turn_id) = turn_id {
                line["payload"]["turn_id"] = json!(turn_id);
            }
            if let Some(model) = model {
                line["payload"]["model"] = json!(model);
            }
            line
        };
        let astra = Some("gpt-6-astra");
        for provider in [Some("openai"), Some("t3"), Some("custom"), None] {
            let openai = provider == Some("openai");
            let evidence = |turn: &str| openai.then(|| turn.to_owned());
            let mut state = initial_codex_scan_state();
            parse(&meta("own-session", provider), &mut state);
            let ancestor = if openai { "custom" } else { "openai" };
            parse(&meta("ancestor", Some(ancestor)), &mut state);
            parse(&context(Some("first-turn"), astra), &mut state);
            let first = parse(&token_count_line(100, 0, 1, 0), &mut state).unwrap();
            assert_eq!(first.session_id, "own-session");
            assert_eq!(first.model, "gpt-6-astra");
            assert_eq!(first.speed, UsageSpeed::Standard);
            assert_eq!(
                first.unresolved_service_tier_turn_id,
                evidence("first-turn")
            );
            for (context, output, expected) in [
                (context(None, astra), 2, None),
                (context(Some("missing-model"), None), 3, None),
                (context(Some("next-turn"), astra), 4, evidence("next-turn")),
            ] {
                parse(&context, &mut state);
                let record = parse(&token_count_line(100, 0, output, 0), &mut state).unwrap();
                assert_eq!(record.unresolved_service_tier_turn_id, expected);
            }
        }

        for (tier, speed) in [
            (Some("standard"), UsageSpeed::Standard),
            (Some(""), UsageSpeed::Standard),
            (None, UsageSpeed::Standard),
            (Some("priority"), UsageSpeed::Fast),
            (Some("ultrafast"), UsageSpeed::Ultrafast),
        ] {
            let mut state = initial_codex_scan_state();
            parse(&meta("own-session", Some("openai")), &mut state);
            parse(&context(Some("first-turn"), astra), &mut state);
            let first = parse(&token_count_line(100, 0, 1, 0), &mut state).unwrap();
            assert_eq!(
                first.unresolved_service_tier_turn_id.as_deref(),
                Some("first-turn")
            );
            let mut settings = tier_line(EVENT_TIME, json!(tier));
            if tier.is_none() {
                settings["payload"]["thread_settings"] = json!({});
            }
            parse(&settings, &mut state);
            for output in [2, 3] {
                let turn = format!("native-turn-{output}");
                parse(&context(Some(&turn), astra), &mut state);
                let record = parse(&token_count_line(100, 0, output, 0), &mut state).unwrap();
                assert_eq!(record.speed, speed);
                assert_eq!(record.unresolved_service_tier_turn_id, None);
            }
        }
    }

    // A forked/subagent rollout opens with the parent's history copied in and every line
    // re-stamped to the fork instant, then the ancestors' session metas. Counting those again
    // multiplied usage ~1.85x on real data.
    fn fork_meta(id: &str, extra: Value) -> Value {
        let mut line = json!({
            "type": "session_meta",
            "timestamp": FORK_INSTANT,
            "payload": { "type": "session_meta", "id": id },
        });
        for (key, value) in extra.as_object().unwrap() {
            line["payload"][key] = value.clone();
        }
        line
    }

    fn child_meta() -> Value {
        fork_meta("child", json!({ "forked_from_id": "parent" }))
    }

    fn august(time: &str, line: Value) -> Value {
        stamped(&format!("2026-08-01T{time}Z"), line)
    }

    #[test]
    fn drops_the_re_stamped_copied_burst_and_keeps_the_first_real_event() {
        let mut state = initial_codex_scan_state();
        parse(&child_meta(), &mut state);
        parse(&fork_meta("parent", json!({})), &mut state);
        parse(&stamped(FORK_INSTANT, turn_context()), &mut state);
        let copied = [
            august(
                "05:00:00.001",
                counted(counters(100, 10), counters(100, 10)),
            ),
            august(
                "05:00:00.002",
                counted(counters(200, 20), counters(300, 30)),
            ),
        ];
        assert_eq!(billed(&copied, &mut state), [0, 0]);
        let real = august(
            "05:00:06.000",
            counted(counters(200, 20), counters(500, 50)),
        );
        let real = parse(&real, &mut state).unwrap();
        assert_eq!(real.session_id, "child");
        assert_eq!(real.totals.output_tokens, 20);
        let next = august(
            "05:00:06.100",
            counted(counters(400, 40), counters(900, 90)),
        );
        assert!(parse(&next, &mut state).is_some());
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn recognizes_subagent_spawns_without_forked_from_id() {
        let mut state = initial_codex_scan_state();
        let source = json!({
            "source": { "subagent": { "thread_spawn": { "parent_thread_id": "parent" } } },
        });
        parse(&fork_meta("child", source), &mut state);
        parse(&stamped(FORK_INSTANT, turn_context()), &mut state);
        let copied = august("05:00:00.001", token_count_line(100, 0, 10, 0));
        assert_eq!(parse(&copied, &mut state), None);
    }

    #[test]
    fn does_not_suppress_anything_in_a_rollout_that_is_not_a_fork() {
        let mut state = initial_codex_scan_state();
        parse(&fork_meta("root", json!({})), &mut state);
        parse(&august("05:00:00.100", turn_context()), &mut state);
        let line = august("05:00:00.200", token_count_line(100, 0, 10, 0));
        assert!(parse(&line, &mut state).is_some());
    }

    #[test]
    fn forgets_the_old_sequence_start_when_a_copied_zero_baseline_rebases_the_counters() {
        let mut state = initial_codex_scan_state();
        let request = || counters(100, 20);
        let lines = [
            august("04:59:00.000", turn_context()),
            august("04:59:01.000", counted(request(), request())),
            child_meta(),
            august(
                "05:00:00.001",
                counted(with(counters(0, 0), "total_tokens", 26387), counters(0, 0)),
            ),
            august("05:00:06.000", counted(request(), request())),
            august("05:00:06.100", counted(counters(30, 5), counters(130, 25))),
        ];
        assert_eq!(billed(&lines, &mut state), [0, 120, 0, 0, 120, 35]);
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn bills_the_childs_first_request_when_its_turn_is_interrupted_before_any_snapshot() {
        let mut state = initial_codex_scan_state();
        let request = |time: &str, usage| august(time, usage_record("", usage));
        let lines = [
            child_meta(),
            stamped(FORK_INSTANT, turn_context()),
            request("05:00:00.001", counters(100, 20)),
            august(
                "05:00:00.001",
                counted(counters(100, 20), counters(100, 20)),
            ),
            request("05:00:06.000", counters(150, 10)),
            request("05:00:10.000", counters(200, 30)),
            august(
                "05:00:10.000",
                counted(counters(200, 30), counters(450, 60)),
            ),
        ];
        let processed: Vec<u64> = lines
            .iter()
            .flat_map(|line| parse_codex_line(&line.to_string(), &mut state))
            .map(|record| total_tokens(&record))
            .collect();
        assert_eq!(processed, [160, 230]);
        assert_eq!(malformed(&state), 0);
    }

    #[test]
    fn a_scan_state_round_trips_and_rejects_impossible_usage() {
        let initial = json!(initial_codex_scan_state());
        assert_eq!(
            initial,
            json!({
                "model": "",
                "speed": "standard",
                "sessionId": "",
                "lastUsageSignature": null,
                "lastCumulativeUsage": null,
                "malformedRecords": 0,
                "sawSessionMeta": false,
                "modelProvider": "",
                "turnId": "",
                "sawThreadSettings": false,
                "suppressingForkCopies": false,
                "forkCopyAnchorMs": 0,
            })
        );
        let mut state = state_in_turn();
        parse(&usage_record(EVENT_TIME, detailed_request()), &mut state);
        parse(&counted_last(detailed_request()), &mut state);
        let decoded: CodexScanState = serde_json::from_value(json!(state)).unwrap();
        assert_eq!(decoded, state);
        let broken = with(initial, "lastCumulativeUsage", usage(1, 2, 0, 0, 0));
        assert!(serde_json::from_value::<CodexScanState>(broken).is_err());
    }

    #[test]
    fn reads_the_iso_timestamps_date_parse_specifies() {
        let read = |text: &str| parse_timestamp_ms(Some(&json!(text)));
        assert_eq!(read("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(read("1970-01-01T01:00+01:00"), Some(0));
        assert_eq!(read("1970-01-02"), Some(86_400_000));
        assert_eq!(read("1970-02-30T00:00:00Z"), None);
        assert_eq!(read("invalid"), None);
        assert_eq!(parse_timestamp_ms(Some(&json!(5))), None);
    }
}
