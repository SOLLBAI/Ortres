//! Pi's and Omp's session usage lines (`packages/provider-pi/src/server/usage.ts`: the
//! `PiScanState` format of `makePiUsageFormat`) and where they keep sessions
//! (`makePiUsageReader(…).directories`, `piHome`, `resolvePiSessionsDir`).
//!
//! The scan state is the session id of the file's last `session` line. Entries decode as Node's
//! `Entry` union does: excess keys are dropped, so a tool result or summary never carries a model.
//!
//! `None` means Rust cannot tell what Node reads from the line, so the file goes to Node: JSON
//! `serde_json` rejects but `JSON.parse` reads, a timestamp in any form other than
//! `toISOString`'s (`Date.parse` reads many), and token counts past `Number.MAX_SAFE_INTEGER`.
#![allow(dead_code)]

use serde_json::{Map, Value};

use crate::usage_claude::{parse_json_line, timestamp_ms, token_count};
use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

/// The format's `usageMarkers`.
pub const PI_USAGE_MARKERS: [&str; 2] = ["\"usage\"", "\"session\""];

/// `PiScanState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PiScanState {
    pub session_id: String,
}

/// `Schema.NonEmptyString`.
fn non_empty<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// The decoded `Usage` struct, or `None` when Node rejects it: a `cost` that is not an object
/// holding a `total` key (of any value). Its counters stay unknowns that `tokenCount` reads.
fn usage(value: Option<&Value>) -> Option<&Map<String, Value>> {
    let Value::Object(usage) = value? else {
        return None;
    };
    match usage.get("cost") {
        None => Some(usage),
        Some(Value::Object(cost)) if cost.contains_key("total") => Some(usage),
        Some(_) => None,
    }
}

/// What a decoded entry bills: the provider and model it names, if its member carries them.
struct Source<'a> {
    usage: &'a Map<String, Value>,
    provider: Option<&'a str>,
    rate_model: Option<&'a str>,
}

/// The `Entry` union: `Ok(None)` for a `session` line (with its id), `Ok(Some((id, timestamp,
/// source)))` for a usage entry, `Err(())` when Node's decode fails.
#[allow(clippy::type_complexity)]
fn decode(entry: &Map<String, Value>) -> Result<Option<(&str, &str, Source<'_>)>, Option<&str>> {
    let kind = entry.get("type").and_then(Value::as_str);
    if kind == Some("session") {
        return match non_empty(entry, "id") {
            Some(id) => Err(Some(id)),
            None => Err(None),
        };
    }
    let (Some(id), Some(timestamp)) = (
        non_empty(entry, "id"),
        entry.get("timestamp").and_then(Value::as_str),
    ) else {
        return Err(None);
    };
    let source = match kind {
        Some("message") => {
            let Some(Value::Object(message)) = entry.get("message") else {
                return Err(None);
            };
            let usage = usage(message.get("usage")).ok_or(None)?;
            match message.get("role").and_then(Value::as_str) {
                Some("assistant") => {
                    let (Some(provider), Some(model)) =
                        (non_empty(message, "provider"), non_empty(message, "model"))
                    else {
                        return Err(None);
                    };
                    let rate_model = match message.get("responseModel") {
                        None => model,
                        Some(Value::String(response)) if !response.is_empty() => response,
                        Some(_) => return Err(None),
                    };
                    Source {
                        usage,
                        provider: Some(provider),
                        rate_model: Some(rate_model),
                    }
                }
                Some("toolResult") => Source {
                    usage,
                    provider: None,
                    rate_model: None,
                },
                _ => return Err(None),
            }
        }
        Some("usage") => {
            let (Some(provider), Some(model)) =
                (non_empty(entry, "provider"), non_empty(entry, "model"))
            else {
                return Err(None);
            };
            Source {
                usage: usage(entry.get("usage")).ok_or(None)?,
                provider: Some(provider),
                rate_model: Some(model),
            }
        }
        Some("compaction" | "branch_summary") => Source {
            usage: usage(entry.get("usage")).ok_or(None)?,
            provider: None,
            rate_model: None,
        },
        _ => return Err(None),
    };
    Ok(Some((id, timestamp, source)))
}

/// `parseRecord` of `makeParseRecord(provider)`.
pub fn parse_pi_record(
    provider: &str,
    parsed: &Value,
    state: &mut PiScanState,
) -> Option<Vec<UsageRecord>> {
    let none = Some(Vec::new());
    let Value::Object(entry) = parsed else {
        return none;
    };
    let (id, timestamp, source) = match decode(entry) {
        Err(Some(session)) => {
            state.session_id = session.to_owned();
            return none;
        }
        Err(None) | Ok(None) => return none,
        Ok(Some(decoded)) => decoded,
    };
    let Some(timestamp_ms) = timestamp_ms(Some(&Value::from(timestamp)))? else {
        return none;
    };
    let usage = source.usage;
    // Auxiliary tool/summary records lack model attribution; match Pi's breakdown.
    let model = match (source.provider, source.rate_model) {
        (Some(provider), Some(rate_model)) => format!("{provider}/{rate_model}"),
        _ => "Tools/summaries".to_owned(),
    };
    let output = token_count(usage.get("output"))?;
    let totals = UsageTokenTotals {
        // Pi's input and cache counters are already disjoint.
        uncached_input_tokens: token_count(usage.get("input"))?,
        cached_input_tokens: token_count(usage.get("cacheRead"))?,
        cache_creation_tokens: token_count(usage.get("cacheWrite"))?,
        output_tokens: output,
        reasoning_tokens: output.min(token_count(usage.get("reasoning"))?),
    };
    let cost = usage
        .get("cost")
        .and_then(|cost| cost.get("total"))
        .and_then(Value::as_f64);
    // Omitted Pi rates default to zero; use shared estimates without a positive transcript cost.
    let reported_cost_usd = cost.filter(|cost| *cost > 0.0);
    let total = u128::from(totals.uncached_input_tokens)
        + u128::from(totals.cached_input_tokens)
        + u128::from(totals.cache_creation_tokens)
        + u128::from(totals.output_tokens);
    if total > 9_007_199_254_740_991 {
        return None;
    }
    if total == 0 && reported_cost_usd.is_none() {
        return none;
    }
    // Forks preserve ids and timestamps; short random ids need timestamp and model as well.
    let dedupe_key = serde_json::to_string(&[provider, id, timestamp, &model]).ok()?;
    Some(vec![UsageRecord {
        provider: provider.to_owned(),
        timestamp_ms,
        model,
        rate_model: source.rate_model.map(str::to_owned),
        session_id: state.session_id.clone(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: Some(dedupe_key),
    }])
}

/// The format's `parseLine`.
pub fn parse_pi_line(
    provider: &str,
    line: &str,
    state: &mut PiScanState,
) -> Option<Vec<UsageRecord>> {
    match parse_json_line(line)? {
        Some(parsed) => parse_pi_record(provider, &parsed, state),
        None => Some(Vec::new()),
    }
}

/// The reader's `rateModel`: Pi and Omp model ids are `<provider>/<rate model>`.
pub fn pi_rate_model(model: &str) -> &str {
    model.find('/').map_or(model, |slash| &model[slash + 1..])
}

/// The environment a Pi or Omp instance's usage directories depend on.
#[derive(Debug, Clone, Default)]
pub struct PiEnvironment<'a> {
    pub home: Option<&'a str>,
    pub user_profile: Option<&'a str>,
    pub session_dir: Option<&'a str>,
    pub agent_dir: Option<&'a str>,
}

/// `makePiUsageReader(…).directories` for an instance whose `launchArgs` are `launch_args`
/// (`None` without a decoded config): the agent's own sessions folder, after a `--session-dir`
/// the launch arguments give. `default_agent_dir` is `[".pi", "agent"]` for Pi and
/// `[".omp", "agent"]` for Omp. `None` hands back: launch arguments (Rust does not parse Pi's
/// yet) and homes Rust cannot resolve without the process cwd.
pub fn pi_usage_directories(
    launch_args: Option<&str>,
    environment: &PiEnvironment<'_>,
    host_home: &str,
    default_agent_dir: [&str; 2],
) -> Option<Vec<String>> {
    if launch_args.is_some_and(|args| !args.is_empty()) {
        return None;
    }
    // `piHome`: the instance's HOME (USERPROFILE on Windows), else the host's.
    let instance_home = if cfg!(windows) {
        environment.user_profile
    } else {
        environment.home
    };
    let home = instance_home
        .filter(|home| !home.is_empty())
        .unwrap_or(host_home);
    Some(vec![resolve_pi_sessions_dir(
        environment,
        home,
        default_agent_dir,
    )?])
}

/// `resolvePiSessionsDir`.
fn resolve_pi_sessions_dir(
    environment: &PiEnvironment<'_>,
    home: &str,
    default_agent_dir: [&str; 2],
) -> Option<String> {
    let trimmed = |value: Option<&str>| {
        value
            .map(|value| {
                value
                    .trim_matches(crate::list_folders::is_js_space)
                    .to_owned()
            })
            .filter(|value| !value.is_empty())
    };
    if let Some(session_dir) = trimmed(environment.session_dir) {
        return crate::usage_transcript::resolve_plain(&ortres_paths::expand_home_path(
            &session_dir,
            home,
        ));
    }
    let agent_dir = match trimmed(environment.agent_dir) {
        Some(agent_dir) => ortres_paths::expand_home_path(&agent_dir, home),
        None => {
            let base = crate::usage_transcript::resolve_under(home, default_agent_dir[0])?;
            crate::usage_transcript::resolve_under(&base, default_agent_dir[1])?
        }
    };
    crate::usage_transcript::resolve_under(&agent_dir, "sessions")
}
