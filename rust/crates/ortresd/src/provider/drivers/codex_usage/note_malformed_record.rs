#![allow(dead_code)]
//! Port of `apps/server/src/provider/Drivers/codexUsage.ts` lines 430–571 (part 2): the transcript
//! format and the usage reader. The helpers the parser calls are in part 1.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::super::codex_home_layout::{CodexSettings, resolve_codex_home_layout};
use super::{CodexScanState, initial_codex_scan_state, parse_codex_line, parse_codex_record};
use crate::codex_usage_history::{CodexUsageHistory, CodexUsageHistoryRequest};
use crate::list_folders::is_js_space;
use crate::usage::usage_transcript_reader::SelectedFields;
use crate::usage::usage_transcript_reader::read_chunks::{
    TranscriptUsageFormat, TranscriptUsageState,
};
use crate::usage_pricing::UsageSpeed;
use crate::usage_records::UsageRecord;

/// Metadata lines carry model, tier and session even without usage.
const USAGE_MARKERS: [&str; 5] = [
    "\"token_count\"",
    "\"token_usage_record\"",
    "\"turn_context\"",
    "\"thread_settings_applied\"",
    "\"session_meta\"",
];

/// `codexUsageFormat`. Its `sharedSessionsAcrossFiles` is on [`CodexUsageReader`].
pub fn codex_usage_format() -> TranscriptUsageFormat<CodexScanState> {
    use SelectedFields::All;
    let source = SelectedFields::fields([(
        "subagent",
        SelectedFields::fields([(
            "thread_spawn",
            SelectedFields::fields([("parent_thread_id", All)]),
        )]),
    )]);
    let info = SelectedFields::fields([("last_token_usage", All), ("total_token_usage", All)]);
    let payload = SelectedFields::fields([
        ("type", All),
        ("id", All),
        ("session_id", All),
        ("model_provider", All),
        ("turn_id", All),
        ("response_id", All),
        ("model", All),
        (
            "thread_settings",
            SelectedFields::fields([("service_tier", All)]),
        ),
        ("forked_from_id", All),
        ("source", source),
        ("info", info),
        ("usage", All),
    ]);
    TranscriptUsageFormat {
        select_fields: SelectedFields::fields([
            ("type", All),
            ("timestamp", All),
            ("payload", payload),
        ]),
        usage_markers: &USAGE_MARKERS,
        parse_line: |line, state| Some(parse_codex_line(line, state)),
        parse_projected: |record, state| {
            Some(record.map_or_else(Vec::new, |record| parse_codex_record(record, state)))
        },
        read_malformed_records: Some(|state| {
            state
                .malformed_record_timestamps
                .clone()
                .unwrap_or_default()
        }),
        state: Some(TranscriptUsageState {
            initial: initial_codex_scan_state,
            decode: |value| serde_json::from_value(value.clone()).ok(),
            encode: |state| serde_json::to_value(state).unwrap_or(Value::Null),
        }),
    }
}

/// The `CodexSettings` fields `directories` reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexUsageConfig {
    pub setup_mode: String,
    pub home_path: String,
    pub shadow_home_path: String,
}

/// `ProviderUsageReader<CodexSettings, Path.Path | CodexUsageHistory>`.
pub struct CodexUsageReader {
    pub kind: &'static str,
    pub provider: &'static str,
    pub format: fn() -> TranscriptUsageFormat<CodexScanState>,
    /// A rollout that moved after it was read leaves a copy in both places.
    pub shared_sessions_across_files: bool,
    /// The speed of each record it could settle, by the record's index.
    pub resolve_service_tiers: fn(&CodexUsageHistory, &[UsageRecord]) -> HashMap<usize, UsageSpeed>,
    /// Takes the instance's config and environment, and the home directory.
    #[allow(clippy::type_complexity)]
    pub directories: fn(Option<&CodexUsageConfig>, &HashMap<String, String>, &str) -> Vec<String>,
}

/// `codexUsageReader`.
pub const CODEX_USAGE_READER: CodexUsageReader = CodexUsageReader {
    kind: "transcripts",
    provider: "codex",
    format: codex_usage_format,
    shared_sessions_across_files: true,
    resolve_service_tiers,
    directories,
};

fn resolve_service_tiers(
    history: &CodexUsageHistory,
    records: &[UsageRecord],
) -> HashMap<usize, UsageSpeed> {
    let requests: Vec<(usize, CodexUsageHistoryRequest)> = records
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            let request = CodexUsageHistoryRequest {
                session_id: record.session_id.clone(),
                native_turn_id: record.unresolved_service_tier_turn_id.clone()?,
                model: record.model.clone(),
            };
            Some((index, request))
        })
        .collect();
    let keys: Vec<_> = requests
        .iter()
        .map(|(_, request)| request.clone())
        .collect();
    // An unreadable history leaves every tier unresolved.
    let resolved = history.resolve(&keys).unwrap_or_default();
    requests
        .iter()
        .filter_map(|(index, request)| Some((*index, *resolved.get(request)?)))
        .collect()
}

fn directories(
    config: Option<&CodexUsageConfig>,
    environment: &HashMap<String, String>,
    home_directory: &str,
) -> Vec<String> {
    let Some(config) = config else {
        return Vec::new();
    };
    let environment_home = environment
        .get("CODEX_HOME")
        .map(|home| home.trim_matches(is_js_space))
        .filter(|home| !home.is_empty());
    let has_home_path = !config.home_path.trim_matches(is_js_space).is_empty();
    let home_path = match environment_home {
        Some(home) if config.setup_mode != "managed" && !has_home_path => home,
        _ => &config.home_path,
    };
    let settings = CodexSettings {
        home_path: home_path.to_owned(),
        shadow_home_path: config.shadow_home_path.clone(),
    };
    let layout = resolve_codex_home_layout(&settings, home_directory);
    let sessions = Path::new(&layout.shared_home_path).join("sessions");
    vec![sessions.to_string_lossy().into_owned()]
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    //! The cases of `codexUsage.test.ts` all test the parser and are in part 1.

    use pretty_assertions::assert_eq;
    use rusqlite::Connection;
    use serde_json::json;

    use super::*;
    use crate::usage_pricing::UsageTokenTotals;

    fn record(turn_id: Option<&str>) -> UsageRecord {
        UsageRecord {
            provider: "codex".to_owned(),
            timestamp_ms: 0,
            model: "gpt-5.5".to_owned(),
            rate_model: None,
            session_id: "native-thread".to_owned(),
            totals: UsageTokenTotals::default(),
            cache_creation_1h_tokens: None,
            reported_cost_usd: None,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: turn_id.map(str::to_owned),
            dedupe_key: None,
        }
    }

    fn history(service_tier: &str) -> CodexUsageHistory {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_events (
                   sequence INTEGER PRIMARY KEY, aggregate_kind TEXT, stream_id TEXT,
                   event_type TEXT, payload_json TEXT, application_event_version INTEGER);
                 CREATE TABLE orchestration_v2_projection_run_attempts (
                   attempt_id TEXT, thread_id TEXT, provider_thread_id TEXT, run_id TEXT,
                   payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_provider_turns (
                   thread_id TEXT, provider_thread_id TEXT, run_attempt_id TEXT,
                   payload_json TEXT);
                 INSERT INTO orchestration_v2_projection_run_attempts VALUES (
                   'attempt', 'thread', 'provider-thread', 'run',
                   '{\"nativeThreadId\":\"native-thread\"}');
                 INSERT INTO orchestration_v2_projection_provider_turns VALUES (
                   'thread', 'provider-thread', 'attempt',
                   '{\"nativeTurnRef\":{\"driver\":\"codex\",\"nativeId\":\"turn-1\"}}');",
            )
            .unwrap();
        let running = json!({
            "id": "run",
            "activeAttemptId": "attempt",
            "status": "running",
            "modelSelection": {
                "instanceId": "codex",
                "model": "gpt-5.5",
                "options": [{ "id": "serviceTier", "value": service_tier }],
            },
        });
        connection
            .execute(
                "INSERT INTO orchestration_events VALUES (1, 'thread', 'thread', 'run.updated', ?1, 2)",
                [running.to_string()],
            )
            .unwrap();
        crate::codex_usage_history::make(connection)
    }

    #[test]
    fn resolves_the_tier_of_each_record_that_lacks_one() {
        let records = [
            record(None),
            record(Some("turn-1")),
            record(Some("unknown")),
            record(Some("turn-1")),
        ];
        let resolve = CODEX_USAGE_READER.resolve_service_tiers;
        assert_eq!(
            resolve(&history("priority"), &records),
            HashMap::from([(1, UsageSpeed::Fast), (3, UsageSpeed::Fast)])
        );
        // A database without the tables cannot be read.
        let unreadable = crate::codex_usage_history::make(Connection::open_in_memory().unwrap());
        assert_eq!(resolve(&unreadable, &records), HashMap::new());
    }

    #[test]
    fn reads_the_sessions_of_the_instances_shared_home() {
        let root = tempfile::tempdir().unwrap();
        let path = |name: &str| root.path().join(name).to_string_lossy().into_owned();
        let sessions = |home: &str| {
            let sessions = root.path().join(home).join("sessions");
            vec![sessions.to_string_lossy().into_owned()]
        };
        let environment = HashMap::from([(
            "CODEX_HOME".to_owned(),
            format!(" {} ", path("environment")),
        )]);
        let read = |setup_mode: &str, home_path: &str, environment: &HashMap<_, _>| {
            let config = CodexUsageConfig {
                setup_mode: setup_mode.to_owned(),
                home_path: home_path.to_owned(),
                shadow_home_path: path("shadow"),
            };
            (CODEX_USAGE_READER.directories)(Some(&config), environment, &path("home"))
        };
        let configured = path("configured");
        assert_eq!(read("existing", " ", &environment), sessions("environment"));
        assert_eq!(
            read("existing", &configured, &environment),
            sessions("configured")
        );
        let default_home = Path::new("home").join(".codex");
        let default_home = default_home.to_str().unwrap();
        assert_eq!(read("managed", "", &environment), sessions(default_home));
        assert_eq!(
            read("existing", "", &HashMap::new()),
            sessions(default_home)
        );
        let none = (CODEX_USAGE_READER.directories)(None, &environment, &path("home"));
        assert_eq!(none, Vec::<String>::new());
    }

    #[test]
    fn keeps_its_scan_state_and_malformed_records_through_the_format() {
        let format = codex_usage_format();
        let codec = format.state.unwrap();
        let mut state = (codec.initial)();
        let meta = json!({
            "type": "session_meta",
            "timestamp": "2026-08-01T05:00:00.000Z",
            "payload": { "id": "session", "model_provider": "openai" },
        });
        assert_eq!(
            (format.parse_line)(&meta.to_string(), &mut state),
            Some(Vec::new())
        );
        assert_eq!(state.session_id, "session");
        assert_eq!((format.parse_projected)(None, &mut state), Some(Vec::new()));
        state.malformed_record_timestamps = Some(vec![7]);
        assert_eq!((format.read_malformed_records.unwrap())(&state), [7]);
        let decoded = (codec.decode)(&(codec.encode)(&state));
        assert_eq!(decoded, Some(state));
        assert_eq!((codec.decode)(&json!({ "model": 1 })), None);
    }
}
