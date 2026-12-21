#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` model-discovery
//! and fork group (`rememberModelContextWindow` line 975, `discoverModels`
//! line 2975, `forkSessionIntoCwd` line 2988, `findHistoricalForkSession`
//! line 3044, and the session-tree helpers at lines 4213–4402:
//! `PiSessionEntry`, `PiSessionListing`, `piSessionListing`,
//! `piSessionEntries`, `readPiSessionEntry`, `piUserEntryInWindow`,
//! `piTurnEntryId`, `walkPiBranch`, `PiForkBoundary`, `piForkBoundary`,
//! `piForkEntry`, `piUncapturedForkEntry`). Slice 10 of #1432 (C8).
//! Connection/filesystem work runs over injected slices; model-slug
//! resolution reuses the merged `pi_rpc` helpers. The rest of `adapter.ts`
//! (4666 lines) is left for following sub-slices.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

pub use crate::pi_rpc::{find_reported_pi_model, resolve_pi_model_slug};
use crate::server_mcp_injection::PiRpcLaunch;
use crate::server_rpc::{pi_record_field, pi_record_string};

/// `nonNegativeInteger` (adapter.ts lines 951–954).
pub fn non_negative_integer(input: &Value, key: &str) -> Option<i64> {
    crate::server_rpc::pi_record_number(input, key).map(|value| value.max(0.0) as i64)
}

/// `rememberModelContextWindow` (lines 975–984).
pub fn remember_model_context_window(
    windows: &mut HashMap<String, i64>,
    model: &Value,
) -> Option<i64> {
    let provider = pi_record_string(model, "provider")?;
    let id = pi_record_string(model, "id")?;
    let capacity = non_negative_integer(model, "contextWindow")?;
    if capacity > 0 {
        windows.insert(format!("{provider}/{id}"), capacity);
        Some(capacity)
    } else {
        None
    }
}

/// `discoverModels` core (lines 2975–2984): records context windows and the
/// discovered list on array-shaped responses, swallows failures upstream.
pub fn record_discovered_models(
    windows: &mut HashMap<String, i64>,
    discovered: &mut Option<Vec<Value>>,
    models_data: Option<&Value>,
) {
    let Some(Value::Array(models)) = models_data.and_then(|data| pi_record_field(data, "models"))
    else {
        return;
    };
    for model in models {
        remember_model_context_window(windows, model);
    }
    *discovered = Some(models.clone());
}

/// `PiSessionEntry` (lines 4215–4220).
#[derive(Debug, Clone, PartialEq)]
pub struct PiSessionEntry {
    pub parent_id: Option<String>,
    pub is_user_message: bool,
    /// Pi's `timestamp` as epoch milliseconds; null when missing/unparsable.
    pub timestamp: Option<i64>,
}

/// `PiSessionListing` (lines 4222–4225).
#[derive(Debug, Clone, PartialEq)]
pub struct PiSessionListing {
    pub entries: HashMap<String, PiSessionEntry>,
    pub leaf_id: Option<String>,
}

/// `readPiSessionEntry` (lines 4246–4264).
pub fn read_pi_session_entry(entry: &Value) -> Option<(String, PiSessionEntry)> {
    let id = pi_record_string(entry, "id")?;
    let parent_field = pi_record_field(entry, "parentId");
    let parent_id = match parent_field {
        None | Some(Value::Null) => None,
        Some(Value::String(parent)) => Some(parent.clone()),
        Some(_) => return None,
    };
    let timestamp_text = pi_record_string(entry, "timestamp");
    let timestamp = timestamp_text.and_then(parse_iso_epoch_ms);
    let is_user_message = pi_record_field(entry, "type")
        == Some(&Value::String("message".to_string()))
        && pi_record_field(entry, "message").and_then(|message| pi_record_string(message, "role"))
            == Some("user");
    Some((
        id.to_string(),
        PiSessionEntry {
            parent_id,
            is_user_message,
            timestamp,
        },
    ))
}

/// ISO-8601 → epoch milliseconds (`DateTime.make` + `toEpochMillis`).
fn parse_iso_epoch_ms(text: &str) -> Option<i64> {
    // Accept `YYYY-MM-DDTHH:MM:SS(.fff)?(Z|±HH:MM)?` / date-only forms.
    let bytes = text.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    if bytes.get(4) != Some(&b'-') {
        return None;
    }
    let month: u32 = text.get(5..7)?.parse().ok()?;
    if bytes.get(7) != Some(&b'-') {
        return None;
    }
    let day: u32 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let mut secs: i64 = days * 86_400;
    let mut millis: i64 = 0;
    let mut index = 10usize;
    if bytes.get(index) == Some(&b'T') || bytes.get(index) == Some(&b' ') {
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
        if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..61).contains(&second) {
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
    // Howard Hinnant's days-from-civil algorithm.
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

/// `piSessionEntries` (lines 4235–4244): any duplicate/malformed entry rejects all.
pub fn pi_session_entries(entries: &Value) -> Option<HashMap<String, PiSessionEntry>> {
    let Value::Array(raw_entries) = entries else {
        return None;
    };
    let mut by_id: HashMap<String, PiSessionEntry> = HashMap::new();
    for raw in raw_entries {
        let (id, entry) = read_pi_session_entry(raw)?;
        if by_id.contains_key(&id) {
            return None;
        }
        by_id.insert(id, entry);
    }
    Some(by_id)
}

/// `piSessionListing` (lines 4227–4233).
pub fn pi_session_listing(data: &Value) -> Option<PiSessionListing> {
    let leaf_field = pi_record_field(data, "leafId");
    let leaf_id = match leaf_field {
        Some(Value::String(leaf)) => Some(leaf.clone()),
        Some(Value::Null) | None => None,
        Some(_) => return None,
    };
    let entries = pi_session_entries(pi_record_field(data, "entries")?)?;
    Some(PiSessionListing { entries, leaf_id })
}

/// `piUserEntryInWindow` (lines 4266–4273).
pub fn pi_user_entry_in_window(entry: Option<&PiSessionEntry>, from: i64, to: i64) -> bool {
    match entry {
        Some(entry) => {
            entry.is_user_message && entry.timestamp.is_some_and(|ts| ts >= from && ts <= to)
        }
        None => false,
    }
}

/// Provider-turn shape the fork helpers read (subset of
/// `OrchestrationV2ProviderTurn`): ordinal + native refs + timestamps (ISO).
#[derive(Debug, Clone, PartialEq)]
pub struct PiForkTurn {
    pub ordinal: i64,
    pub native_turn_ref: Option<Value>,
    pub native_thread_ref: Option<Value>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

fn ref_strength_native_id(reference: Option<&Value>) -> Option<(&str, Option<&str>)> {
    let reference = reference?;
    let strength = pi_record_string(reference, "strength")?;
    let native = reference
        .get("nativeId")
        .and_then(Value::as_str)
        .or_else(|| reference.get("native_id").and_then(Value::as_str));
    Some((strength, native))
}

/// `piTurnEntryId` (lines 4275–4278).
pub fn pi_turn_entry_id(turn: Option<&PiForkTurn>) -> Option<String> {
    let (strength, native) =
        ref_strength_native_id(turn.and_then(|turn| turn.native_turn_ref.as_ref()))?;
    if strength == "strong" {
        native.map(str::to_string)
    } else {
        None
    }
}

/// `walkPiBranch` result (lines 4280–4301).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiBranchWalk {
    pub entry_count: usize,
    pub user_entry_ids: Vec<String>,
    pub reached_stop: bool,
}

/// `walkPiBranch` (lines 4280–4301): cycle → None.
pub fn walk_pi_branch(
    entries: &HashMap<String, PiSessionEntry>,
    leaf_id: Option<&str>,
    stop_at: Option<&str>,
) -> Option<PiBranchWalk> {
    let mut visited: HashSet<String> = HashSet::new();
    let mut user_entry_ids: Vec<String> = Vec::new();
    let mut current: Option<String> = leaf_id.map(str::to_string);
    // `while (current !== null && current !== stopAt)`; reachedStop is
    // `current === stopAt` after the loop (null stop + walk-off-root counts).
    let mut reached_stop = current.as_deref() == stop_at;
    while let Some(id) = current.clone() {
        if Some(id.as_str()) == stop_at {
            reached_stop = true;
            break;
        }
        let Some(entry) = entries.get(&id) else {
            break;
        };
        if visited.contains(&id) {
            return None;
        }
        visited.insert(id.clone());
        if entry.is_user_message {
            user_entry_ids.push(id.clone());
        }
        current = entry.parent_id.clone();
    }
    if current.is_none() && stop_at.is_none() {
        reached_stop = true;
    }
    Some(PiBranchWalk {
        entry_count: visited.len(),
        user_entry_ids,
        reached_stop,
    })
}

/// `PiForkBoundary` (lines 4303–4315).
#[derive(Debug, Clone, PartialEq)]
pub enum PiForkBoundary {
    Entry {
        entry_id: String,
        turn: PiForkTurn,
        target: Option<Box<PiForkTurn>>,
    },
    Nothing,
    Uncaptured {
        turn: PiForkTurn,
        target: Option<Box<PiForkTurn>>,
    },
}

/// `piForkBoundary` (lines 4322–4344). Turns without a ref left nothing on the
/// active branch, so the boundary is the first discarded turn that has one.
pub fn pi_fork_boundary(
    target: Option<&PiForkTurn>,
    provider_thread_turns: &[PiForkTurn],
    session_file: Option<&str>,
) -> PiForkBoundary {
    let target_ordinal = target.map(|turn| turn.ordinal).unwrap_or(0);
    let mut candidates: Vec<&PiForkTurn> = provider_thread_turns
        .iter()
        .filter(|turn| {
            turn.ordinal > target_ordinal
                && turn.native_turn_ref.is_some()
                && match session_file {
                    None => true,
                    Some(file) => {
                        ref_strength_native_id(turn.native_thread_ref.as_ref())
                            .and_then(|(_strength, native)| native)
                            == Some(file)
                    }
                }
        })
        .collect();
    candidates.sort_by_key(|turn| turn.ordinal);
    let Some(boundary) = candidates.first() else {
        return PiForkBoundary::Nothing;
    };
    let (strength, native) = match ref_strength_native_id(boundary.native_turn_ref.as_ref()) {
        Some(found) => found,
        None => return PiForkBoundary::Nothing,
    };
    if strength == "strong"
        && let Some(native_id) = native
    {
        PiForkBoundary::Entry {
            entry_id: native_id.to_string(),
            turn: (*boundary).clone(),
            target: target.map(|turn| Box::new(turn.clone())),
        }
    } else {
        PiForkBoundary::Uncaptured {
            turn: (*boundary).clone(),
            target: target.map(|turn| Box::new(turn.clone())),
        }
    }
}

/// `piUncapturedForkEntry` (lines 4378–4402). Pi shares the server clock; an
/// adopted wake can precede its T3 turn, so search from the target turn's end
/// through the boundary turn's end.
pub fn pi_uncaptured_fork_entry(
    listing: &PiSessionListing,
    boundary_turn: &PiForkTurn,
    boundary_target: Option<&PiForkTurn>,
    provider_thread_created_epoch_ms: i64,
) -> Option<String> {
    let started_at = boundary_turn.started_at.as_ref()?;
    let started_ms = parse_iso_epoch_ms(started_at)?;
    let from = match boundary_target {
        None => provider_thread_created_epoch_ms.min(started_ms),
        Some(target) => target
            .completed_at
            .as_ref()
            .and_then(|value| parse_iso_epoch_ms(value))
            .unwrap_or(started_ms),
    };
    let to = match boundary_turn.completed_at.as_ref() {
        None => i64::MAX,
        Some(completed) => parse_iso_epoch_ms(completed)?,
    };
    let (target_strength, target_native) = match boundary_target {
        Some(target) => match ref_strength_native_id(target.native_turn_ref.as_ref()) {
            Some(found) => (Some(found.0), found.1),
            None => (None, None),
        },
        None => (None, None),
    };
    let stop_at: Option<String> = if target_strength == Some("strong") {
        target_native.map(str::to_string)
    } else {
        None
    };
    if let Some(stop) = &stop_at
        && !listing.entries.contains_key(stop)
    {
        return None;
    }
    let walk = walk_pi_branch(
        &listing.entries,
        listing.leaf_id.as_deref(),
        stop_at.as_deref(),
    )?;
    if !walk.reached_stop {
        return None;
    }
    // TS keeps overwriting `earliest` in leaf-first walk order, so the last
    // in-window assignment (earliest chronologically) wins.
    let mut earliest: Option<String> = None;
    for id in &walk.user_entry_ids {
        let timestamp = listing.entries.get(id)?.timestamp?;
        if timestamp >= from && timestamp <= to {
            earliest = Some(id.clone());
        }
    }
    earliest
}

/// `piForkEntry` (lines 4347–4370): entry boundaries resolve directly;
/// uncaptured boundaries read the session tree.
pub fn pi_fork_entry(
    boundary: &PiForkBoundary,
    listing: Option<&PiSessionListing>,
    provider_thread_created_epoch_ms: i64,
) -> Result<String, String> {
    match boundary {
        PiForkBoundary::Entry { entry_id, .. } => Ok(entry_id.clone()),
        PiForkBoundary::Nothing => Err("Pi fork boundary is empty".to_string()),
        PiForkBoundary::Uncaptured { turn, target } => {
            let found = listing.and_then(|listing| {
                pi_uncaptured_fork_entry(
                    listing,
                    turn,
                    target.as_deref(),
                    provider_thread_created_epoch_ms,
                )
            });
            match found {
                Some(id) => Ok(id),
                None => Err(format!(
                    "Pi turn {} has no captured session-tree entry and none was found in the session tree",
                    turn.ordinal
                )),
            }
        }
    }
}

/// Fork RPC request slice (`forkConnection.request`): record → data or error.
pub type ForkRequestFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

/// `forkSessionIntoCwd` launch computation (lines 2993–3009): CLI `--fork`
/// uses Pi's own session format and sets the destination cwd.
pub fn fork_launch_args(base: &PiRpcLaunch, source_file: &str) -> Vec<String> {
    let mut args = base.args.clone();
    args.push("--fork".to_string());
    args.push(source_file.to_string());
    args
}

/// Protocol-error detail for a cancelled fork (line 3029).
pub const FORK_CANCELLED_DETAIL: &str = "A Pi extension cancelled the session fork";
/// Protocol-error detail when fork returns no distinct file (line 3035).
pub const FORK_NO_DISTINCT_FILE_DETAIL: &str = "Pi fork did not create a distinct session file";

/// `findHistoricalForkSession` candidate check (lines 3048–3101): both
/// timestamped user entries on the same branch in a sibling session.
pub fn historical_fork_candidate(
    entries: &HashMap<String, PiSessionEntry>,
    leaf_id: Option<&str>,
    boundary: &PiForkBoundary,
) -> bool {
    let PiForkBoundary::Entry {
        entry_id,
        turn: _boundary_turn,
        target: Some(target),
    } = boundary
    else {
        return false;
    };
    let (Some(target_id), Some(started), Some(completed), Some(boundary_end)) = (
        pi_turn_entry_id(Some(target)),
        target
            .started_at
            .as_ref()
            .and_then(|value| parse_iso_epoch_ms(value)),
        target
            .completed_at
            .as_ref()
            .and_then(|value| parse_iso_epoch_ms(value)),
        _boundary_turn
            .completed_at
            .as_ref()
            .and_then(|value| parse_iso_epoch_ms(value)),
    ) else {
        return false;
    };
    let from = started;
    let between = completed;
    let to = boundary_end;
    pi_user_entry_in_window(entries.get(&target_id), from, between)
        && pi_user_entry_in_window(entries.get(entry_id), between, to)
        && walk_pi_branch(entries, leaf_id, Some(entry_id)).is_some_and(|walk| walk.reached_stop)
        && walk_pi_branch(entries, Some(entry_id), Some(&target_id))
            .is_some_and(|walk| walk.reached_stop)
}

/// Decode a JSONL session line (`decodeSessionLine`, line 4213).
pub fn decode_session_line(line: &str) -> Option<Value> {
    serde_json::from_str(line).ok()
}

/// Read a sibling session file into entries + leaf (lines 3074–3090);
/// returns `None` when the file is unreadable.
pub fn read_session_file_entries(
    text: &str,
) -> Option<(HashMap<String, PiSessionEntry>, Option<String>)> {
    let mut entries: HashMap<String, PiSessionEntry> = HashMap::new();
    let mut leaf_id: Option<String> = None;
    for line in text.lines() {
        let Some(value) = decode_session_line(line) else {
            continue;
        };
        let Some((id, entry)) = read_pi_session_entry(&value) else {
            continue;
        };
        leaf_id = Some(id.clone());
        entries.insert(id, entry);
    }
    Some((entries, leaf_id))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn turn(ordinal: i64, native: Option<&str>, strength: &str) -> PiForkTurn {
        PiForkTurn {
            ordinal,
            native_turn_ref: native.map(|id| json!({"strength": strength, "nativeId": id})),
            native_thread_ref: Some(json!({"strength": "strong", "nativeId": "session.jsonl"})),
            started_at: Some("2026-01-01T00:00:00Z".to_string()),
            completed_at: Some("2026-01-01T00:01:00Z".to_string()),
        }
    }

    // TS: rememberModelContextWindow (lines 975-984).
    #[test]
    fn remembers_context_windows() {
        let mut windows: HashMap<String, i64> = HashMap::new();
        let model = json!({"provider": "anthropic", "id": "claude", "contextWindow": 200_000});
        assert_eq!(
            remember_model_context_window(&mut windows, &model),
            Some(200_000)
        );
        assert_eq!(windows.get("anthropic/claude"), Some(&200_000));
        let zero = json!({"provider": "p", "id": "m", "contextWindow": 0});
        assert_eq!(remember_model_context_window(&mut windows, &zero), None);
        let missing = json!({"provider": "p"});
        assert_eq!(remember_model_context_window(&mut windows, &missing), None);
    }

    // TS: discoverModels records windows + list (lines 2975-2984).
    #[test]
    fn record_discovered_models_applies_array_responses() {
        let mut windows: HashMap<String, i64> = HashMap::new();
        let mut discovered: Option<Vec<Value>> = None;
        let data = json!({"models": [
            {"provider": "p", "id": "m1", "contextWindow": 100},
            {"provider": "p", "id": "m2"},
        ]});
        record_discovered_models(&mut windows, &mut discovered, Some(&data));
        assert_eq!(windows.get("p/m1"), Some(&100));
        assert_eq!(discovered.as_ref().expect("list").len(), 2);
        // Non-array responses leave state untouched.
        record_discovered_models(
            &mut windows,
            &mut discovered,
            Some(&json!({"models": "nope"})),
        );
        assert_eq!(discovered.as_ref().expect("list").len(), 2);
        record_discovered_models(&mut windows, &mut discovered, None);
    }

    // TS: readPiSessionEntry shape rules (lines 4246-4264).
    #[test]
    fn session_entry_parsing() {
        let user = json!({
            "id": "e1",
            "parentId": null,
            "type": "message",
            "message": {"role": "user"},
            "timestamp": "2026-01-01T00:00:30Z",
        });
        let (id, entry) = read_pi_session_entry(&user).expect("entry");
        assert_eq!(id, "e1");
        assert_eq!(entry.parent_id, None);
        assert!(entry.is_user_message);
        assert_eq!(entry.timestamp, Some(1_767_225_630_000));

        let assistant = json!({"id": "e2", "parentId": "e1", "type": "message", "message": {"role": "assistant"}});
        let (_id, entry) = read_pi_session_entry(&assistant).expect("entry");
        assert_eq!(entry.parent_id.as_deref(), Some("e1"));
        assert!(!entry.is_user_message);
        assert_eq!(entry.timestamp, None);

        // Bad parent type / missing id reject the entry.
        assert!(read_pi_session_entry(&json!({"id": "e3", "parentId": 4})).is_none());
        assert!(read_pi_session_entry(&json!({"parentId": null})).is_none());
        // Unparsable timestamps become null, not rejection.
        let bad_ts = json!({"id": "e4", "parentId": null, "timestamp": "soon"});
        assert_eq!(
            read_pi_session_entry(&bad_ts).expect("entry").1.timestamp,
            None
        );
    }

    // TS: piSessionListing/piSessionEntries (lines 4227-4244).
    #[test]
    fn session_listing_validation() {
        let data = json!({
            "leafId": "e2",
            "entries": [
                {"id": "e1", "parentId": null, "type": "message", "message": {"role": "user"}},
                {"id": "e2", "parentId": "e1", "type": "message", "message": {"role": "assistant"}},
            ],
        });
        let listing = pi_session_listing(&data).expect("listing");
        assert_eq!(listing.leaf_id.as_deref(), Some("e2"));
        assert_eq!(listing.entries.len(), 2);
        // Duplicate ids reject the whole listing.
        let dup = json!({"leafId": "e1", "entries": [
            {"id": "e1", "parentId": null},
            {"id": "e1", "parentId": null},
        ]});
        assert!(pi_session_listing(&dup).is_none());
        // Non-string/non-null leaf rejects.
        assert!(pi_session_listing(&json!({"leafId": 3, "entries": []})).is_none());
        // Missing entries rejects.
        assert!(pi_session_listing(&json!({"leafId": null})).is_none());
    }

    // TS: walkPiBranch cycle/stop handling (lines 4280-4301).
    #[test]
    fn branch_walk_cycle_and_stop() {
        let entries: HashMap<String, PiSessionEntry> = [
            (
                "e1".to_string(),
                PiSessionEntry {
                    parent_id: None,
                    is_user_message: true,
                    timestamp: Some(1),
                },
            ),
            (
                "e2".to_string(),
                PiSessionEntry {
                    parent_id: Some("e1".to_string()),
                    is_user_message: false,
                    timestamp: None,
                },
            ),
            (
                "e3".to_string(),
                PiSessionEntry {
                    parent_id: Some("e2".to_string()),
                    is_user_message: true,
                    timestamp: Some(3),
                },
            ),
        ]
        .into_iter()
        .collect();
        let walk = walk_pi_branch(&entries, Some("e3"), None).expect("walk");
        assert_eq!(walk.entry_count, 3);
        assert_eq!(walk.user_entry_ids, ["e3", "e1"]);
        // TS: reachedStop is `current === stopAt`; null stop + walk-off-root counts.
        assert!(walk.reached_stop);
        let stopped = walk_pi_branch(&entries, Some("e3"), Some("e1")).expect("walk");
        assert_eq!(stopped.entry_count, 2);
        assert!(stopped.reached_stop);
        // Cycles return null.
        let cyclic: HashMap<String, PiSessionEntry> = [
            (
                "a".to_string(),
                PiSessionEntry {
                    parent_id: Some("b".to_string()),
                    is_user_message: false,
                    timestamp: None,
                },
            ),
            (
                "b".to_string(),
                PiSessionEntry {
                    parent_id: Some("a".to_string()),
                    is_user_message: false,
                    timestamp: None,
                },
            ),
        ]
        .into_iter()
        .collect();
        assert!(walk_pi_branch(&cyclic, Some("a"), None).is_none());
        // Missing leaf stops immediately without reaching stop.
        let missing = walk_pi_branch(&entries, Some("nope"), Some("e1")).expect("walk");
        assert_eq!(missing.entry_count, 0);
        assert!(!missing.reached_stop);
    }

    // TS: piForkBoundary selection (lines 4322-4344).
    #[test]
    fn fork_boundary_selection() {
        let target = turn(1, Some("t1"), "strong");
        let turns = vec![
            turn(0, Some("t0"), "strong"),
            turn(2, Some("t2"), "strong"),
            turn(3, Some("t3"), "weak"),
            turn(4, None, "strong"),
        ];
        match pi_fork_boundary(Some(&target), &turns, None) {
            PiForkBoundary::Entry { entry_id, turn, .. } => {
                assert_eq!(entry_id, "t2");
                assert_eq!(turn.ordinal, 2);
            }
            other => panic!("expected entry, got {other:?}"),
        }
        // Weak boundary turn → uncaptured.
        let weak_turns = vec![turn(2, Some("t2"), "weak")];
        assert!(matches!(
            pi_fork_boundary(Some(&target), &weak_turns, None),
            PiForkBoundary::Uncaptured { .. }
        ));
        // No later ref'd turn → nothing.
        assert_eq!(
            pi_fork_boundary(Some(&target), &[turn(0, Some("t0"), "strong")], None),
            PiForkBoundary::Nothing
        );
        // Thread-start target (ordinal 0 baseline, strict >) picks the first ref'd turn after 0.
        match pi_fork_boundary(None, &turns, None) {
            PiForkBoundary::Entry { entry_id, .. } => assert_eq!(entry_id, "t2"),
            other => panic!("expected entry, got {other:?}"),
        }
        // Wrong session file filters everything out.
        let mut foreign = turn(2, Some("t2"), "strong");
        foreign.native_thread_ref = Some(json!({"strength": "strong", "nativeId": "other.jsonl"}));
        assert_eq!(
            pi_fork_boundary(Some(&target), &[foreign], Some("session.jsonl")),
            PiForkBoundary::Nothing
        );
    }

    // TS: piUncapturedForkEntry window search (lines 4378-4402).
    #[test]
    fn uncaptured_fork_entry_search() {
        // Chain: target entry t0 (at 00:00:10) <- user u1 (00:00:20) <- boundary entry b1 (00:00:40).
        // Boundary turn window: target end 00:01:00 .. boundary end 00:02:00 contains u2.
        let entries: HashMap<String, PiSessionEntry> = [
            (
                "t0",
                PiSessionEntry {
                    parent_id: None,
                    is_user_message: true,
                    timestamp: Some(1_767_225_610_000),
                },
            ),
            (
                "u1",
                PiSessionEntry {
                    parent_id: Some("t0".to_string()),
                    is_user_message: true,
                    timestamp: Some(1_767_225_620_000),
                },
            ),
            (
                "b1",
                PiSessionEntry {
                    parent_id: Some("u1".to_string()),
                    is_user_message: false,
                    timestamp: Some(1_767_225_640_000),
                },
            ),
        ]
        .into_iter()
        .map(|(id, entry)| (id.to_string(), entry))
        .collect();
        let listing = PiSessionListing {
            entries,
            leaf_id: Some("b1".to_string()),
        };
        let mut target = turn(1, Some("t0"), "strong");
        target.completed_at = Some("2026-01-01T00:00:15Z".to_string());
        let mut boundary = turn(2, Some("b1"), "weak");
        boundary.started_at = Some("2026-01-01T00:00:18Z".to_string());
        boundary.completed_at = Some("2026-01-01T00:00:50Z".to_string());
        // Window [00:00:15, 00:00:50] contains u1 (00:00:20) but not t0 (00:00:10).
        assert_eq!(
            pi_uncaptured_fork_entry(&listing, &boundary, Some(&target), 0).as_deref(),
            Some("u1")
        );
        // Without a target, window starts at min(thread, boundary start), so t0 is in-window
        // and wins as the last in-window user entry on the leaf-first walk.
        assert_eq!(
            pi_uncaptured_fork_entry(&listing, &boundary, None, 1_767_225_600_000).as_deref(),
            Some("t0")
        );
        // Stop entry missing from the tree → undefined.
        let mut missing_target = turn(1, Some("gone"), "strong");
        missing_target.completed_at = Some("2026-01-01T00:00:15Z".to_string());
        assert_eq!(
            pi_uncaptured_fork_entry(&listing, &boundary, Some(&missing_target), 0),
            None
        );
    }

    // TS: piForkEntry error shape (lines 4347-4370).
    #[test]
    fn fork_entry_resolution_and_error() {
        let entry_boundary = PiForkBoundary::Entry {
            entry_id: "e9".to_string(),
            turn: turn(2, Some("e9"), "strong"),
            target: None,
        };
        assert_eq!(
            pi_fork_entry(&entry_boundary, None, 0).expect("entry"),
            "e9"
        );
        let uncaptured = PiForkBoundary::Uncaptured {
            turn: turn(5, Some("x"), "weak"),
            target: None,
        };
        let error = pi_fork_entry(&uncaptured, None, 0).expect_err("missing tree");
        assert_eq!(
            error,
            "Pi turn 5 has no captured session-tree entry and none was found in the session tree"
        );
    }

    // TS: ISO timestamp parsing (DateTime.make).
    #[test]
    fn iso_timestamp_parsing() {
        assert_eq!(
            parse_iso_epoch_ms("2026-01-01T00:00:00Z"),
            Some(1_767_225_600_000)
        );
        assert_eq!(
            parse_iso_epoch_ms("2026-01-01T00:00:00.250Z"),
            Some(1_767_225_600_250)
        );
        assert_eq!(parse_iso_epoch_ms("2026-01-01"), Some(1_767_225_600_000));
        assert_eq!(
            parse_iso_epoch_ms("2026-01-01T01:00:00+01:00"),
            Some(1_767_225_600_000)
        );
        assert_eq!(parse_iso_epoch_ms("not-a-date"), None);
        assert_eq!(parse_iso_epoch_ms("2026-13-01T00:00:00Z"), None);
    }

    // TS: forkSessionIntoCwd launch args (lines 3004-3009).
    #[test]
    fn fork_launch_appends_fork_source() {
        let base = PiRpcLaunch {
            args: vec![
                "--mode".to_string(),
                "rpc".to_string(),
                "--no-session".to_string(),
            ],
            env: HashMap::new(),
            t3_extension: false,
        };
        assert_eq!(
            fork_launch_args(&base, "/sessions/a.jsonl"),
            [
                "--mode",
                "rpc",
                "--no-session",
                "--fork",
                "/sessions/a.jsonl"
            ]
        );
        assert_eq!(
            FORK_CANCELLED_DETAIL,
            "A Pi extension cancelled the session fork"
        );
        assert_eq!(
            FORK_NO_DISTINCT_FILE_DETAIL,
            "Pi fork did not create a distinct session file"
        );
    }

    // TS: historical candidate branch checks (lines 3091-3099).
    #[test]
    fn historical_fork_candidate_checks() {
        let entries: HashMap<String, PiSessionEntry> = [
            (
                "t0",
                PiSessionEntry {
                    parent_id: None,
                    is_user_message: true,
                    timestamp: Some(1_767_225_610_000),
                },
            ),
            (
                "b1",
                PiSessionEntry {
                    parent_id: Some("t0".to_string()),
                    is_user_message: true,
                    timestamp: Some(1_767_225_650_000),
                },
            ),
        ]
        .into_iter()
        .map(|(id, entry)| (id.to_string(), entry))
        .collect();
        let mut target = turn(1, Some("t0"), "strong");
        target.started_at = Some("2026-01-01T00:00:05Z".to_string());
        target.completed_at = Some("2026-01-01T00:00:30Z".to_string());
        let mut boundary_turn = turn(2, Some("b1"), "strong");
        boundary_turn.completed_at = Some("2026-01-01T00:01:00Z".to_string());
        let boundary = PiForkBoundary::Entry {
            entry_id: "b1".to_string(),
            turn: boundary_turn,
            target: Some(Box::new(target)),
        };
        assert!(historical_fork_candidate(&entries, Some("b1"), &boundary));
        // Wrong leaf breaks the branch walk.
        assert!(!historical_fork_candidate(&entries, Some("t0"), &boundary));
    }

    // TS: read_session_file_entries leaf tracking (lines 3074-3090).
    #[test]
    fn read_session_file_entries_tracks_leaf() {
        let text = concat!(
            "{\"id\":\"e1\",\"parentId\":null,\"type\":\"message\",\"message\":{\"role\":\"user\"}}\n",
            "not json\n",
            "{\"id\":\"e2\",\"parentId\":\"e1\",\"type\":\"message\",\"message\":{\"role\":\"assistant\"}}\n",
        );
        let (entries, leaf) = read_session_file_entries(text).expect("readable");
        assert_eq!(entries.len(), 2);
        assert_eq!(leaf.as_deref(), Some("e2"));
    }
}
