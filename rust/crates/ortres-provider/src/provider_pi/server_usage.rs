#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/usage.ts` (218 lines).
//! Slice 14 of #1432 (C8). Transcript usage format + reader: JSONL session
//! decoding (`Usage`/`Identity`/`Model`/`Entry` unions), `parseRecord`
//! totals/model attribution/cost/dedupe, `makePiUsageFormat`, launch
//! `--session-dir` resolution, `piHome`, and `resolvePiSessionsDir`.
//! `parseTimestampMs` reads the ISO-8601 texts Pi writes, not every `Date.parse` form.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use ortres_paths::expand_home_path;
use serde_json::{Value, json};

use crate::provider_pi::settings::PiSettings;
use crate::server_mcp_injection::{
    PI_ARGUMENTS_WITH_VALUES, PiLaunchArgsResolution, resolve_pi_launch_args,
};
use crate::usage_record::{
    UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals, token_count, total_tokens,
};

/// `parseTimestampMs` (`usage.ts` lines 51–55).
pub fn parse_timestamp_ms(value: Option<&str>) -> Option<i64> {
    let text = value?;
    parse_iso_epoch_ms(text)
}

fn parse_iso_epoch_ms(text: &str) -> Option<i64> {
    // Date.parse accepts ISO-8601 (and more); the port accepts ISO forms.
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let mut secs: i64 = days * 86_400;
    let mut millis: i64 = 0;
    let mut index = 10usize;
    if matches!(bytes.get(index), Some(b'T') | Some(b' ')) {
        index += 1;
        let hour: i64 = text.get(index..index + 2)?.parse().ok()?;
        if bytes.get(index + 2) != Some(&b':') {
            return None;
        }
        let minute: i64 = text.get(index + 3..index + 5)?.parse().ok()?;
        if bytes.get(index + 5) != Some(&b':') {
            return None;
        }
        let second: i64 = text.get(index + 6..index + 8)?.parse().ok()?;
        if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
            return None;
        }
        secs += hour * 3600 + minute * 60 + second;
        index += 8;
        if bytes.get(index) == Some(&b'.') {
            let fract_start = index + 1;
            let mut end = fract_start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end == fract_start {
                return None;
            }
            let mut digits = text.get(fract_start..end)?.to_string();
            while digits.len() < 3 {
                digits.push('0');
            }
            millis = digits[..3].parse().ok()?;
            index = end;
        }
        match bytes.get(index) {
            None | Some(b'Z') => {}
            Some(b'+') | Some(b'-') => {
                let sign = if bytes[index] == b'-' { -1 } else { 1 };
                let offset_hour: i64 = text.get(index + 1..index + 3)?.parse().ok()?;
                if bytes.get(index + 3) != Some(&b':') {
                    return None;
                }
                let offset_minute: i64 = text.get(index + 4..index + 6)?.parse().ok()?;
                secs -= sign * (offset_hour * 3600 + offset_minute * 60);
            }
            _ => return None,
        }
    }
    Some(secs * 1000 + millis)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 {
        month as i64 - 3
    } else {
        month as i64 + 9
    };
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `PiScanState` (line 20).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiScanState {
    pub session_id: String,
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn field<'a>(input: &'a Value, key: &str) -> Option<&'a Value> {
    input.as_object().and_then(|object| object.get(key))
}

/// `Usage` struct decode (lines 21–28): optional unknown fields; cost.total optional.
fn usage_field<'a>(usage: &'a Value, key: &str) -> Option<&'a Value> {
    field(usage, key)
}

/// The `Usage` struct: `cost` may be absent, but a present one needs its `total`.
fn is_usage(usage: &Value) -> bool {
    usage.is_object() && field(usage, "cost").is_none_or(|cost| field(cost, "total").is_some())
}

/// Decoded entry variants (lines 31–52).
#[derive(Debug, Clone, PartialEq)]
enum PiEntry {
    Session {
        id: String,
    },
    Message {
        id: String,
        timestamp: String,
        message: Box<PiMessage>,
    },
    UsageEntry {
        id: String,
        timestamp: String,
        provider: String,
        model: String,
        usage: Value,
    },
    AuxEntry {
        id: String,
        timestamp: String,
        usage: Value,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum PiMessage {
    Assistant {
        provider: String,
        model: String,
        response_model: Option<String>,
        usage: Value,
    },
    ToolResult {
        usage: Value,
    },
}

fn decode_entry(parsed: &Value) -> Option<PiEntry> {
    let object = parsed.as_object()?;
    let entry_type = object.get("type")?.as_str()?;
    match entry_type {
        "session" => {
            let id = non_empty_string(object.get("id"))?;
            Some(PiEntry::Session { id: id.to_string() })
        }
        "message" => {
            let id = non_empty_string(object.get("id"))?;
            let timestamp = object.get("timestamp")?.as_str()?;
            let message = object.get("message")?.as_object()?;
            let role = message.get("role")?.as_str()?;
            let usage = message.get("usage")?.clone();
            if !is_usage(&usage) {
                return None;
            }
            let decoded = match role {
                "assistant" => PiMessage::Assistant {
                    provider: non_empty_string(message.get("provider"))?.to_string(),
                    model: non_empty_string(message.get("model"))?.to_string(),
                    response_model: match message.get("responseModel") {
                        None => None,
                        present => Some(non_empty_string(present)?.to_string()),
                    },
                    usage,
                },
                "toolResult" => PiMessage::ToolResult { usage },
                _ => return None,
            };
            Some(PiEntry::Message {
                id: id.to_string(),
                timestamp: timestamp.to_string(),
                message: Box::new(decoded),
            })
        }
        "usage" => {
            let id = non_empty_string(object.get("id"))?;
            let timestamp = object.get("timestamp")?.as_str()?;
            let usage = object.get("usage")?.clone();
            if !is_usage(&usage) {
                return None;
            }
            Some(PiEntry::UsageEntry {
                id: id.to_string(),
                timestamp: timestamp.to_string(),
                provider: non_empty_string(object.get("provider"))?.to_string(),
                model: non_empty_string(object.get("model"))?.to_string(),
                usage,
            })
        }
        "compaction" | "branch_summary" => {
            let id = non_empty_string(object.get("id"))?;
            let timestamp = object.get("timestamp")?.as_str()?;
            let usage = object.get("usage")?.clone();
            if !is_usage(&usage) {
                return None;
            }
            Some(PiEntry::AuxEntry {
                id: id.to_string(),
                timestamp: timestamp.to_string(),
                usage,
            })
        }
        _ => None,
    }
}

/// `makeParseRecord` (lines 55–108).
pub fn parse_pi_record(
    usage_provider: UsageProviderKind,
    parsed: &Value,
    state: &mut PiScanState,
) -> Vec<UsageRecord> {
    let Some(entry) = decode_entry(parsed) else {
        return Vec::new();
    };
    let (id, timestamp, usage, provider_model) = match &entry {
        PiEntry::Message {
            id,
            timestamp,
            message,
        } => {
            let (provider, rate_model, usage) = match &**message {
                PiMessage::Assistant {
                    provider,
                    model,
                    response_model,
                    usage,
                } => (
                    Some(provider.clone()),
                    Some(response_model.clone().unwrap_or_else(|| model.clone())),
                    usage.clone(),
                ),
                PiMessage::ToolResult { usage } => (None, None, usage.clone()),
            };
            (
                id.clone(),
                timestamp.clone(),
                usage,
                provider.map(|p| (p, rate_model)),
            )
        }
        PiEntry::UsageEntry {
            id,
            timestamp,
            provider,
            model,
            usage,
        } => (
            id.clone(),
            timestamp.clone(),
            usage.clone(),
            Some((provider.clone(), Some(model.clone()))),
        ),
        PiEntry::AuxEntry {
            id,
            timestamp,
            usage,
        } => (id.clone(), timestamp.clone(), usage.clone(), None),
        PiEntry::Session { id } => {
            state.session_id = id.clone();
            return Vec::new();
        }
    };
    let Some(timestamp_ms) = parse_timestamp_ms(Some(&timestamp)) else {
        return Vec::new();
    };
    // Auxiliary tool/summary records lack model attribution; match Pi's breakdown.
    let (model, rate_model) = match &provider_model {
        Some((provider, rate)) => {
            let rate = rate.clone().unwrap_or_default();
            (format!("{provider}/{rate}"), Some(rate))
        }
        None => ("Tools/summaries".to_string(), None),
    };
    let output_tokens = token_count(usage_field(&usage, "output"));
    let totals = UsageTokenTotals {
        // Pi's input/cache counters are already disjoint.
        uncached_input_tokens: token_count(usage_field(&usage, "input")),
        cached_input_tokens: token_count(usage_field(&usage, "cacheRead")),
        cache_creation_tokens: token_count(usage_field(&usage, "cacheWrite")),
        output_tokens,
        reasoning_tokens: output_tokens.min(token_count(usage_field(&usage, "reasoning"))),
    };
    let cost = usage_field(&usage, "cost").and_then(|value| field(value, "total"));
    // Omitted Pi rates default to zero; use shared estimates without positive transcript cost.
    let reported_cost_usd = cost
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0);
    if total_tokens(&totals) == 0 && reported_cost_usd.is_none() {
        return Vec::new();
    }
    vec![UsageRecord {
        provider: usage_provider,
        timestamp_ms: timestamp_ms as f64,
        model: model.clone(),
        rate_model,
        session_id: state.session_id.clone(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        // Forks preserve IDs/timestamps; short random IDs need timestamp/model to avoid cross-session collisions.
        dedupe_key: Some(
            serde_json::to_string(&json!([usage_provider.as_str(), id, timestamp, model]))
                .unwrap_or_default(),
        ),
    }]
}

/// `makePiUsageFormat` (lines 110–137): selectFields/usageMarkers are carried
/// as data; parsing runs over decoded JSON values or raw JSONL lines.
#[derive(Debug, Clone)]
pub struct PiUsageFormat {
    pub usage_provider: UsageProviderKind,
    pub select_fields: Value,
    pub usage_markers: Vec<String>,
}

impl PiUsageFormat {
    pub fn new(usage_provider: UsageProviderKind) -> Self {
        Self {
            usage_provider,
            select_fields: json!({
                "type": true,
                "id": true,
                "timestamp": true,
                "provider": true,
                "model": true,
                "usage": true,
                "message": {"role": true, "provider": true, "model": true, "responseModel": true, "usage": true},
            }),
            usage_markers: vec!["\"usage\"".to_string(), "\"session\"".to_string()],
        }
    }

    /// `parseLine` (lines 125–133): malformed JSON yields no records.
    pub fn parse_line(&self, line: &str, state: &mut PiScanState) -> Vec<UsageRecord> {
        let Ok(parsed) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        parse_pi_record(self.usage_provider, &parsed, state)
    }

    /// `parseProjected` (line 134).
    pub fn parse_projected(&self, projected: &Value, state: &mut PiScanState) -> Vec<UsageRecord> {
        parse_pi_record(self.usage_provider, projected, state)
    }
}

/// `piUsageFormat` (lines 139–140): the stock Pi format.
pub fn pi_usage_format() -> PiUsageFormat {
    PiUsageFormat::new(UsageProviderKind::Pi)
}

/// `piHome` (lines 196–202): the instance's HOME (USERPROFILE on Windows), else the host's.
pub fn pi_home(environment: &HashMap<String, String>, host_home: &str, platform: &str) -> String {
    let instance_home = if platform == "win32" {
        environment.get("USERPROFILE")
    } else {
        environment.get("HOME")
    };
    instance_home
        .filter(|value| !value.is_empty())
        .cloned()
        .unwrap_or_else(|| host_home.to_string())
}

/// `path.resolve`: absolute, with `.` and `..` removed without reading links.
fn resolve_path(path: &Path, cwd: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in cwd.join(path).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// `resolvePiSessionsDir` (lines 205–218).
pub fn resolve_pi_sessions_dir(
    environment: &HashMap<String, String>,
    home: &str,
    cwd: &Path,
    default_agent_dir_segments: &[&str],
) -> PathBuf {
    let trimmed = |name: &str| {
        environment
            .get(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(session_dir) = trimmed("PI_CODING_AGENT_SESSION_DIR") {
        return resolve_path(Path::new(&expand_home_path(&session_dir, home)), cwd);
    }
    let agent_dir = trimmed("PI_CODING_AGENT_DIR");
    let base = match agent_dir {
        Some(dir) => PathBuf::from(expand_home_path(&dir, home)),
        None => {
            let mut joined = PathBuf::from(home);
            for segment in default_agent_dir_segments {
                joined.push(segment);
            }
            joined
        }
    };
    resolve_path(&base.join("sessions"), cwd)
}

/// `piLaunchSessionDir` (lines 182–193).
pub fn pi_launch_session_dir(launch_args: &str) -> Option<String> {
    let resolved = match resolve_pi_launch_args(launch_args) {
        PiLaunchArgsResolution::Ok { args } => args,
        PiLaunchArgsResolution::Err { .. } => return None,
    };
    let mut session_dir: Option<String> = None;
    let mut index = 0usize;
    while index < resolved.len() {
        let arg = &resolved[index];
        if !PI_ARGUMENTS_WITH_VALUES.contains(&arg.as_str()) {
            index += 1;
            continue;
        }
        let value = resolved.get(index + 1);
        if arg == "--session-dir" {
            session_dir = value.cloned().filter(|text| !text.is_empty());
        }
        index += 2;
    }
    session_dir
}

/// `ProviderUsageReader` directories computation (lines 152–173): launch dir
/// (absolute only) first, then the agent sessions dir.
pub fn pi_usage_directories(
    config: Option<&PiSettings>,
    environment: &HashMap<String, String>,
    host_home: &str,
    platform: &str,
    cwd: &Path,
    default_agent_dir_segments: &[&str],
) -> Vec<PathBuf> {
    let launch_home = pi_home(environment, host_home, platform);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(settings) = config
        && let Some(session_dir_arg) = pi_launch_session_dir(&settings.launch_args)
    {
        let launch_dir = expand_home_path(&session_dir_arg, &launch_home);
        let launch_path = Path::new(&launch_dir);
        // --session-dir moves only T3-launched sessions; terminal sessions stay in the agent's own directory.
        // `path.isAbsolute` also accepts a rooted path without a drive on Windows.
        if launch_path.has_root() {
            dirs.push(resolve_path(launch_path, cwd));
        }
    }
    dirs.push(resolve_pi_sessions_dir(
        environment,
        &launch_home,
        cwd,
        default_agent_dir_segments,
    ));
    dirs
}

/// `piUsageReader` (lines 177–180): the stock Pi reader descriptor.
#[derive(Debug, Clone)]
pub struct PiUsageReader {
    pub provider: UsageProviderKind,
    pub format: PiUsageFormat,
    pub default_agent_dir_segments: Vec<String>,
}

impl PiUsageReader {
    /// `rateModel` (line 151): everything after the first slash.
    pub fn rate_model(&self, model: &str) -> String {
        match model.find('/') {
            Some(index) => model[index + 1..].to_string(),
            None => model.to_string(),
        }
    }
}

/// `makePiUsageReader` (lines 142–175).
pub fn make_pi_usage_reader(
    provider: UsageProviderKind,
    default_agent_dir_segments: &[&str],
) -> PiUsageReader {
    PiUsageReader {
        provider,
        format: PiUsageFormat::new(provider),
        default_agent_dir_segments: default_agent_dir_segments
            .iter()
            .map(|segment| segment.to_string())
            .collect(),
    }
}

/// `piUsageReader` (lines 177–180).
pub fn pi_usage_reader() -> PiUsageReader {
    make_pi_usage_reader(UsageProviderKind::Pi, &[".pi", "agent"])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: tokenCount/totalTokens/parseTimestampMs (usage.ts lines 37-55).
    #[test]
    fn token_helpers() {
        assert_eq!(token_count(Some(&json!(42.9))), 42);
        assert_eq!(token_count(Some(&json!(-5))), 0);
        assert_eq!(token_count(Some(&json!("12"))), 0);
        assert_eq!(token_count(None), 0);
        let totals = UsageTokenTotals {
            uncached_input_tokens: 10,
            cached_input_tokens: 5,
            cache_creation_tokens: 2,
            output_tokens: 7,
            reasoning_tokens: 3,
        };
        assert_eq!(total_tokens(&totals), 24, "reasoning not double-counted");
        assert_eq!(
            parse_timestamp_ms(Some("2026-01-01T00:00:00Z")),
            Some(1_767_225_600_000)
        );
        assert_eq!(parse_timestamp_ms(Some("nope")), None);
        assert_eq!(parse_timestamp_ms(None), None);
    }

    // TS: parseRecord session state + assistant totals (lines 55-108).
    #[test]
    fn session_and_assistant_records() {
        let mut state = PiScanState::default();
        let session = json!({"type": "session", "id": "sess-1"});
        assert!(parse_pi_record(UsageProviderKind::Pi, &session, &mut state).is_empty());
        assert_eq!(state.session_id, "sess-1");

        let assistant = json!({
            "id": "m1",
            "timestamp": "2026-01-01T00:00:30Z",
            "type": "message",
            "message": {
                "role": "assistant",
                "provider": "anthropic",
                "model": "claude",
                "responseModel": "claude-resp",
                "usage": {"input": 100, "output": 50, "cacheRead": 20, "cacheWrite": 5, "reasoning": 10, "cost": {"total": 0.001}},
            },
        });
        let records = parse_pi_record(UsageProviderKind::Pi, &assistant, &mut state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.provider, UsageProviderKind::Pi);
        assert_eq!(record.timestamp_ms, 1_767_225_630_000.0);
        assert_eq!(record.model, "anthropic/claude-resp");
        assert_eq!(record.rate_model.as_deref(), Some("claude-resp"));
        assert_eq!(record.session_id, "sess-1");
        assert_eq!(record.totals.output_tokens, 50);
        assert_eq!(record.totals.reasoning_tokens, 10);
        assert_eq!(record.reported_cost_usd, Some(0.001));
        assert_eq!(record.speed, UsageSpeed::Standard);
        assert_eq!(
            record.dedupe_key.as_deref(),
            Some(r#"["pi","m1","2026-01-01T00:00:30Z","anthropic/claude-resp"]"#)
        );
    }

    // TS: the Entry schema rejects the whole record, so nothing falls back.
    #[test]
    fn records_with_invalid_optional_fields_are_dropped() {
        let entry = |response_model: Value, cost: Value| {
            json!({
                "id": "m1",
                "timestamp": "2026-01-01T00:00:30Z",
                "type": "message",
                "message": {
                    "role": "assistant",
                    "provider": "p",
                    "model": "m",
                    "responseModel": response_model,
                    "usage": {"input": 1, "cost": cost},
                },
            })
        };
        let count = |entry: Value| {
            parse_pi_record(UsageProviderKind::Pi, &entry, &mut PiScanState::default()).len()
        };
        assert_eq!(count(entry(json!("r"), json!({"total": "free"}))), 1);
        assert_eq!(count(entry(json!(""), json!({"total": 1}))), 0);
        assert_eq!(count(entry(json!(null), json!({"total": 1}))), 0);
        assert_eq!(count(entry(json!("r"), json!({}))), 0);
        assert_eq!(count(entry(json!("r"), json!(null))), 0);
    }

    // TS: toolResult/usage/compaction attribution + zero filtering.
    #[test]
    fn aux_and_usage_entries() {
        let mut state = PiScanState {
            session_id: "sess-1".to_string(),
        };
        let tool_result = json!({
            "id": "t1",
            "timestamp": "2026-01-01T00:01:00Z",
            "type": "message",
            "message": {"role": "toolResult", "usage": {"output": 12}},
        });
        let records = parse_pi_record(UsageProviderKind::Pi, &tool_result, &mut state);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model, "Tools/summaries");
        assert_eq!(records[0].rate_model, None);
        assert_eq!(records[0].totals.output_tokens, 12);

        let usage_entry = json!({
            "id": "u1",
            "timestamp": "2026-01-01T00:02:00Z",
            "type": "usage",
            "provider": "openai",
            "model": "gpt-x",
            "usage": {"input": 3, "output": 4},
        });
        let records = parse_pi_record(UsageProviderKind::Omp, &usage_entry, &mut state);
        assert_eq!(records[0].model, "openai/gpt-x");
        assert_eq!(records[0].rate_model.as_deref(), Some("gpt-x"));

        let compaction = json!({
            "id": "c1",
            "timestamp": "2026-01-01T00:03:00Z",
            "type": "compaction",
            "usage": {"input": 9},
        });
        let records = parse_pi_record(UsageProviderKind::Pi, &compaction, &mut state);
        assert_eq!(records[0].model, "Tools/summaries");

        // Zero tokens + no positive cost are dropped.
        let zero = json!({
            "id": "z1",
            "timestamp": "2026-01-01T00:04:00Z",
            "type": "usage",
            "provider": "p",
            "model": "m",
            "usage": {"input": 0, "output": 0},
        });
        assert!(parse_pi_record(UsageProviderKind::Pi, &zero, &mut state).is_empty());
        // Positive cost alone keeps the record.
        let cost_only = json!({
            "id": "z2",
            "timestamp": "2026-01-01T00:04:00Z",
            "type": "usage",
            "provider": "p",
            "model": "m",
            "usage": {"cost": {"total": 0.5}},
        });
        assert_eq!(
            parse_pi_record(UsageProviderKind::Pi, &cost_only, &mut state).len(),
            1
        );
        // Bad timestamp drops.
        let bad_ts = json!({
            "id": "z3",
            "timestamp": "soon",
            "type": "usage",
            "provider": "p",
            "model": "m",
            "usage": {"input": 1},
        });
        assert!(parse_pi_record(UsageProviderKind::Pi, &bad_ts, &mut state).is_empty());
        // Reasoning clamps to output.
        let reasoning = json!({
            "id": "r1",
            "timestamp": "2026-01-01T00:05:00Z",
            "type": "usage",
            "provider": "p",
            "model": "m",
            "usage": {"output": 5, "reasoning": 99},
        });
        let records = parse_pi_record(UsageProviderKind::Pi, &reasoning, &mut state);
        assert_eq!(records[0].totals.reasoning_tokens, 5);
    }

    // TS: parseLine malformed JSON + format markers (lines 110-137).
    #[test]
    fn format_line_parsing() {
        let format = pi_usage_format();
        assert_eq!(format.usage_markers, ["\"usage\"", "\"session\""]);
        let mut state = PiScanState::default();
        assert!(format.parse_line("not json", &mut state).is_empty());
        let line = "{\"type\":\"session\",\"id\":\"s1\"}";
        assert!(format.parse_line(line, &mut state).is_empty());
        assert_eq!(state.session_id, "s1");
        let projected = json!({
            "id": "u9",
            "timestamp": "2026-01-01T00:06:00Z",
            "type": "usage",
            "provider": "p",
            "model": "m",
            "usage": {"input": 2},
        });
        assert_eq!(format.parse_projected(&projected, &mut state).len(), 1);
    }

    // TS: piHome + resolvePiSessionsDir (lines 196-218).
    #[test]
    fn home_and_sessions_dir_resolution() {
        let env: HashMap<String, String> = HashMap::from([
            ("HOME".to_string(), "/home/instance".to_string()),
            ("USERPROFILE".to_string(), "C:\\Users\\instance".to_string()),
        ]);
        assert_eq!(pi_home(&env, "/home/host", "linux"), "/home/instance");
        assert_eq!(pi_home(&env, "/home/host", "win32"), "C:\\Users\\instance");
        assert_eq!(
            pi_home(&HashMap::new(), "/home/host", "linux"),
            "/home/host"
        );

        let cwd = Path::new("/work");
        let with_session: HashMap<String, String> = HashMap::from([(
            "PI_CODING_AGENT_SESSION_DIR".to_string(),
            "~/my-sessions".to_string(),
        )]);
        assert_eq!(
            resolve_pi_sessions_dir(&with_session, "/home/u", cwd, &[".pi", "agent"]),
            PathBuf::from("/home/u/my-sessions")
        );
        let dotted: HashMap<String, String> = HashMap::from([(
            "PI_CODING_AGENT_SESSION_DIR".to_string(),
            " ./a/../sessions/ ".to_string(),
        )]);
        assert_eq!(
            resolve_pi_sessions_dir(&dotted, "/home/u", cwd, &[".pi", "agent"]),
            PathBuf::from("/work/sessions")
        );
        let with_agent: HashMap<String, String> =
            HashMap::from([("PI_CODING_AGENT_DIR".to_string(), "/data/pi".to_string())]);
        assert_eq!(
            resolve_pi_sessions_dir(&with_agent, "/home/u", cwd, &[".pi", "agent"]),
            PathBuf::from("/data/pi/sessions")
        );
        assert_eq!(
            resolve_pi_sessions_dir(&HashMap::new(), "/home/u", cwd, &[".pi", "agent"]),
            PathBuf::from("/home/u/.pi/agent/sessions")
        );
    }

    // TS: piLaunchSessionDir + directories (lines 152-193).
    #[test]
    fn launch_session_dir_and_directories() {
        assert_eq!(
            pi_launch_session_dir("--session-dir=/tmp/s --approve").as_deref(),
            Some("/tmp/s")
        );
        assert_eq!(
            pi_launch_session_dir("--session-dir /tmp/s2").as_deref(),
            Some("/tmp/s2")
        );
        assert_eq!(
            pi_launch_session_dir("--mode text"),
            None,
            "invalid launch args"
        );
        assert_eq!(pi_launch_session_dir("--approve"), None);

        let cwd = Path::new("/work");
        let env: HashMap<String, String> =
            HashMap::from([("HOME".to_string(), "/home/u".to_string())]);
        let settings = PiSettings {
            launch_args: "--session-dir=/launched".to_string(),
            ..PiSettings::default()
        };
        let dirs = pi_usage_directories(
            Some(&settings),
            &env,
            "/home/host",
            "linux",
            cwd,
            &[".pi", "agent"],
        );
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0], PathBuf::from("/launched"));
        assert_eq!(dirs[1], PathBuf::from("/home/u/.pi/agent/sessions"));
        // Relative launch dirs are ignored (terminal sessions stay put).
        let relative = PiSettings {
            launch_args: "--session-dir=relative".to_string(),
            ..PiSettings::default()
        };
        let dirs = pi_usage_directories(
            Some(&relative),
            &env,
            "/home/host",
            "linux",
            cwd,
            &[".pi", "agent"],
        );
        assert_eq!(dirs.len(), 1);
    }

    // TS: rateModel slicing (line 151).
    #[test]
    fn rate_model_slicing() {
        let reader = pi_usage_reader();
        assert_eq!(reader.rate_model("anthropic/claude"), "claude");
        assert_eq!(reader.rate_model("a/b/c"), "b/c");
        assert_eq!(reader.rate_model("noslash"), "noslash");
        assert_eq!(reader.provider, UsageProviderKind::Pi);
    }
}
