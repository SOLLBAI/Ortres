#![allow(dead_code)]
//! Port of `packages/provider-muse/src/server/usage.ts`.
//!
//! `museUsageReader.directories` takes the `HostProcess` home, environment and platform and the
//! `MuseUsageHome` service as parameters.

use std::collections::{BTreeMap, HashMap};

use ortres_paths::expand_home_path;
use serde_json::{Value, json};

use crate::provider_core::server_instance_environment::{
    ProviderInstanceEnvironmentVariable, merge_provider_instance_environment,
};
use crate::provider_muse::server_adapter::MuseSettings;
use crate::provider_muse::server_muse_usage_home::MuseUsageHome;
use crate::server_sdk::make_muse_environment;
use crate::server_status::provider_probe_environment;
use crate::usage_record::{
    UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals, token_count, total_tokens,
};

/// `Number.MAX_SAFE_INTEGER`
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A decoded `Entry`: the fields `parseRecord` reads.
struct Entry<'a> {
    id: &'a str,
    recorded_at: f64,
    stream_id: &'a str,
    source_run_record_id: Option<&'a str>,
    model: &'a str,
    usage: &'a serde_json::Map<String, Value>,
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// `decodeEntry`
fn decode_entry(parsed: &Value) -> Option<Entry<'_>> {
    let is = |value: Option<&Value>, literal: &str| value.and_then(Value::as_str) == Some(literal);
    let is_number =
        |value: Option<&Value>, literal: f64| value.and_then(Value::as_f64) == Some(literal);
    if !is_number(parsed.get("schema_version"), 1.0)
        || !is(parsed.get("record_type"), "event")
        || !is(parsed.get("payload_type"), "runtime.session")
    {
        return None;
    }
    // Native automated review completions use session payload version 3.
    let version = parsed.get("payload_schema_version");
    if !is_number(version, 1.0) && !is_number(version, 3.0) {
        return None;
    }
    let id = non_empty_string(parsed.get("id"))?;
    let recorded_at = parsed.get("recorded_at")?.as_f64()?;
    let stream = parsed.get("stream")?;
    if !is(stream.get("kind"), "session") {
        return None;
    }
    let stream_id = non_empty_string(stream.get("id"))?;
    let payload = parsed.get("payload")?;
    let source_run_record_id = match payload.get("source_run_record_id") {
        None => None,
        present => Some(non_empty_string(present)?),
    };
    let event = payload.get("event")?;
    let kind = event.get("kind");
    if !is(kind, "model_completed") && !is(kind, "automated_review_completed") {
        return None;
    }
    let model = event.get("model")?;
    let model =
        non_empty_string(Some(model)).or_else(|| non_empty_string(model.get("model_id")))?;
    Some(Entry {
        id,
        recorded_at,
        stream_id,
        source_run_record_id,
        model,
        usage: event.get("usage")?.as_object()?,
    })
}

/// `parseRecord`
fn parse_record(parsed: &Value) -> Vec<UsageRecord> {
    let Some(entry) = decode_entry(parsed) else {
        return Vec::new();
    };
    // `Number.isSafeInteger(recorded_at) && recorded_at >= 0`
    if entry.recorded_at.fract() != 0.0 || !(0.0..=MAX_SAFE_INTEGER).contains(&entry.recorded_at) {
        return Vec::new();
    }
    let usage = entry.usage;
    let input = token_count(usage.get("input_tokens"));
    // `??` also passes over `null`.
    let cache_read = ["cache_read_tokens", "cached_input_tokens", "cached_tokens"]
        .iter()
        .find_map(|key| usage.get(*key).filter(|value| !value.is_null()));
    let cached_input_tokens = input.min(token_count(cache_read));
    let cache_creation_tokens =
        (input - cached_input_tokens).min(token_count(usage.get("cache_write_tokens")));
    let output_tokens = token_count(usage.get("output_tokens"));
    // Muse's cache counters are subsets of input; reasoning is a subset of output.
    let totals = UsageTokenTotals {
        uncached_input_tokens: input - cached_input_tokens - cache_creation_tokens,
        cached_input_tokens,
        cache_creation_tokens,
        output_tokens,
        reasoning_tokens: output_tokens.min(token_count(usage.get("reasoning_tokens"))),
    };
    if total_tokens(&totals) == 0 {
        return Vec::new();
    }
    vec![UsageRecord {
        provider: UsageProviderKind::Muse,
        timestamp_ms: (entry.recorded_at / 1_000.0).trunc(),
        model: entry.model.to_string(),
        rate_model: None,
        session_id: entry.stream_id.to_string(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd: None,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        // Runtime envelopes can be copied into another session. The source record
        // identifies the inference even when the enclosing envelope has a new ID.
        dedupe_key: Some(
            json!(["muse", entry.source_run_record_id.unwrap_or(entry.id)]).to_string(),
        ),
    }]
}

/// `museUsageFormat`: a stateless `TranscriptUsageFormat`.
#[derive(Debug, Clone)]
pub struct MuseUsageFormat {
    pub select_fields: Value,
    pub usage_markers: [&'static str; 2],
}

impl MuseUsageFormat {
    pub fn parse_line(&self, line: &str) -> Vec<UsageRecord> {
        serde_json::from_str::<Value>(line)
            .map(|parsed| parse_record(&parsed))
            .unwrap_or_default()
    }

    pub fn parse_projected(&self, projected: &Value) -> Vec<UsageRecord> {
        parse_record(projected)
    }
}

/// `museUsageFormat`
pub fn muse_usage_format() -> MuseUsageFormat {
    MuseUsageFormat {
        select_fields: json!({
            "schema_version": true,
            "record_type": true,
            "payload_type": true,
            "payload_schema_version": true,
            "id": true,
            "recorded_at": true,
            "stream": { "kind": true, "id": true },
            "payload": { "source_run_record_id": true, "event": { "kind": true, "model": true, "usage": true } },
        }),
        usage_markers: ["\"model_completed\"", "\"automated_review_completed\""],
    }
}

/// The `ProviderUsageInstance` fields `directories` reads.
#[derive(Debug, Clone, Default)]
pub struct MuseUsageInstance {
    pub config: Option<MuseSettings>,
    /// `None` mirrors an `undefined` variable.
    pub environment: BTreeMap<String, Option<String>>,
}

/// One entry of `directories`. A `refreshing` entry is not scanned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuseUsageDirectory {
    pub dir: String,
    pub file_name: Option<String>,
    pub refreshing: Option<bool>,
}

/// `museUsageReader`
#[derive(Debug, Clone)]
pub struct MuseUsageReader {
    pub provider: UsageProviderKind,
    pub format: MuseUsageFormat,
}

/// `museUsageReader`
pub fn muse_usage_reader() -> MuseUsageReader {
    MuseUsageReader {
        provider: UsageProviderKind::Muse,
        format: muse_usage_format(),
    }
}

impl MuseUsageReader {
    /// `museUsageReader.directories`
    #[allow(clippy::too_many_arguments)]
    pub async fn directories(
        &self,
        instance: &MuseUsageInstance,
        await_refresh: bool,
        usage_home: &MuseUsageHome,
        home: &str,
        host_environment: &HashMap<String, String>,
        platform: &str,
    ) -> Vec<MuseUsageDirectory> {
        let variables: Vec<ProviderInstanceEnvironmentVariable> = instance
            .environment
            .iter()
            .filter_map(|(name, value)| {
                Some(ProviderInstanceEnvironmentVariable {
                    name: name.clone(),
                    value: Some(value.clone()?),
                    sensitive: false,
                })
            })
            .collect();
        let process_environment =
            merge_provider_instance_environment(Some(&variables), host_environment, home, platform);
        let binary_path = expand_home_path(
            instance
                .config
                .as_ref()
                .map_or("muse", |config| config.binary_path.as_str()),
            home,
        );
        let environment = provider_probe_environment(&make_muse_environment(&process_environment))
            .into_iter()
            .collect();
        let Some(muse_home) = usage_home
            .resolve(&binary_path, &environment, await_refresh)
            .await
        else {
            return vec![MuseUsageDirectory {
                dir: binary_path,
                file_name: None,
                refreshing: Some(true),
            }];
        };
        muse_home
            .filter(|muse_home| !muse_home.is_empty())
            .map(|muse_home| MuseUsageDirectory {
                // Node's `path.join(museHome, "sessions")`.
                dir: expand_home_path("~/sessions", &muse_home),
                file_name: Some("session.jsonl".to_string()),
                refreshing: None,
            })
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::path::MAIN_SEPARATOR;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_muse::server_muse_usage_home::{
        InitializeMuseHome, MuseEnvironment, ResolveExecutable,
    };

    const RECORDED_AT: u64 = 1_785_578_400_123_456;

    fn entry() -> Value {
        json!({
            "schema_version": 1,
            "record_type": "event",
            "payload_type": "runtime.session",
            "payload_schema_version": 1,
            "id": "envelope-1",
            "recorded_at": RECORDED_AT,
            "stream": { "kind": "session", "id": "session-1" },
            "payload": {
                "source_run_record_id": "inference-1",
                "event": {
                    "kind": "model_completed",
                    "model": "muse-wonder-full-1.0",
                    "usage": {
                        "input_tokens": 100,
                        "cached_tokens": 60,
                        "cache_read_tokens": 60,
                        "cache_write_tokens": 10,
                        "output_tokens": 20,
                        "reasoning_tokens": 8,
                    },
                },
            },
        })
    }

    fn parse(value: &Value) -> Vec<UsageRecord> {
        muse_usage_format().parse_line(&value.to_string())
    }

    fn with(mut value: Value, pointer: &str, replacement: Value) -> Value {
        *value.pointer_mut(pointer).expect("field") = replacement;
        value
    }

    fn without(mut value: Value, parent: &str, key: &str) -> Value {
        value
            .pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .expect("object")
            .remove(key);
        value
    }

    fn totals(values: [u64; 5]) -> UsageTokenTotals {
        UsageTokenTotals {
            uncached_input_tokens: values[0],
            cached_input_tokens: values[1],
            cache_creation_tokens: values[2],
            output_tokens: values[3],
            reasoning_tokens: values[4],
        }
    }

    #[test]
    fn normalizes_inclusive_cache_and_reasoning_counters_without_doubling_the_subsets() {
        let records = parse(&entry());
        let record = &records[0];
        assert_eq!(record.provider, UsageProviderKind::Muse);
        // Date.parse("2026-08-01T10:00:00.123Z")
        assert_eq!(record.timestamp_ms, 1_785_578_400_123.0);
        assert_eq!(record.session_id, "session-1");
        assert_eq!(record.model, "muse-wonder-full-1.0");
        assert_eq!(record.reported_cost_usd, None);
        assert_eq!(record.totals, totals([30, 60, 10, 20, 8]));
        assert_eq!(total_tokens(&record.totals), 120);
        let value = without(entry(), "/payload/event/usage", "cache_read_tokens");
        assert_eq!(parse(&value), records);
    }

    #[test]
    fn keeps_individual_inference_identity_across_copied_parent_child_envelopes() {
        let first = parse(&entry());
        let copy = with(entry(), "/id", json!("copy"));
        let copy = parse(&with(copy, "/stream/id", json!("child")));
        assert_eq!(copy[0].dedupe_key, first[0].dedupe_key);
        let next = with(
            entry(),
            "/payload/source_run_record_id",
            json!("inference-2"),
        );
        assert_ne!(parse(&next)[0].dedupe_key, first[0].dedupe_key);
        let fallback = parse(&without(entry(), "/payload", "source_run_record_id"));
        assert_eq!(
            fallback[0].dedupe_key.as_deref(),
            Some(r#"["muse","envelope-1"]"#)
        );
    }

    #[test]
    fn includes_automated_review_inference_models_and_ignores_workflow_rollups() {
        let value = with(
            entry(),
            "/payload/event/kind",
            json!("automated_review_completed"),
        );
        let value = with(
            value,
            "/payload/event/model",
            json!({ "model_id": "review-model", "provider_id": "meta" }),
        );
        assert_eq!(parse(&value)[0].model, "review-model");
        for kind in [
            "workflow_completed",
            "goal_usage_attribution",
            "turn_completed",
            "usage_summary",
        ] {
            assert_eq!(
                parse(&with(entry(), "/payload/event/kind", json!(kind))),
                []
            );
        }
        assert_eq!(
            parse(&with(entry(), "/payload_type", json!("run.workflow"))),
            []
        );
        assert_eq!(parse(&with(entry(), "/record_type", json!("snapshot"))), []);
        assert_eq!(
            parse(&with(
                entry(),
                "/stream",
                json!({ "kind": "run", "id": "run-1" })
            )),
            []
        );
    }

    #[test]
    fn includes_native_version_3_automated_review_inferences() {
        let review = with(entry(), "/payload_schema_version", json!(3));
        let review = with(
            review,
            "/payload/event",
            json!({
                "kind": "automated_review_completed",
                "model": { "provider_id": "meta", "model_id": "review-model", "reasoning_effort": "high" },
                "usage": {
                    "input_tokens": 100,
                    "cached_input_tokens": 60,
                    "output_tokens": 20,
                    "reasoning_tokens": 8,
                },
            }),
        );
        let expected = UsageRecord {
            model: "review-model".to_string(),
            totals: totals([40, 60, 0, 20, 8]),
            ..parse(&entry()).remove(0)
        };
        assert_eq!(parse(&review), [expected]);
        assert_eq!(muse_usage_format().parse_projected(&review), parse(&review));
    }

    #[test]
    fn handles_malformed_and_partial_data_and_rejects_unsupported_timestamps_or_schemas() {
        let format = muse_usage_format();
        assert_eq!(format.parse_line("not json"), []);
        let text = entry().to_string();
        assert_eq!(format.parse_line(&text[..text.len() - 1]), []);
        // `json!` turns NaN and Infinity into null, which is rejected too.
        for recorded_at in [
            json!(f64::NAN),
            json!(f64::INFINITY),
            json!(-1),
            json!("1785578400123456"),
            json!(9_007_199_254_740_992_u64),
        ] {
            let value = with(entry(), "/recorded_at", recorded_at);
            assert_eq!(format.parse_projected(&value), []);
        }
        assert_eq!(parse(&with(entry(), "/schema_version", json!(2))), []);
        assert_eq!(
            parse(&with(entry(), "/payload_schema_version", json!(2))),
            []
        );
        assert_eq!(parse(&with(entry(), "/id", json!(""))), []);
        assert_eq!(
            parse(&with(
                entry(),
                "/payload",
                json!({ "event": { "kind": "model_completed" } })
            )),
            []
        );
        let value = without(entry(), "/payload", "source_run_record_id");
        let result = parse(&with(
            value.clone(),
            "/payload/event/usage",
            json!({
                "input_tokens": 10,
                "cache_read_tokens": 20,
                "cache_write_tokens": 8,
                "output_tokens": 3,
                "reasoning_tokens": 9,
            }),
        ));
        assert_eq!(result[0].totals, totals([0, 10, 0, 3, 3]));
        assert_eq!(
            parse(&with(
                value,
                "/payload/event/usage",
                json!({ "input_tokens": -5, "output_tokens": "20" })
            )),
            []
        );
    }

    type Calls = Arc<Mutex<Vec<(String, MuseEnvironment)>>>;

    /// A `MuseUsageHome` whose lookups answer `home` and record their arguments.
    fn usage_home(
        home: impl Fn(&MuseEnvironment, usize) -> Option<String> + Send + Sync + 'static,
        installed: bool,
    ) -> (MuseUsageHome, Calls) {
        let calls = Calls::default();
        let recorded = calls.clone();
        let initialize: InitializeMuseHome = Arc::new(move |binary, environment| {
            let mut recorded = recorded.lock().expect("calls");
            recorded.push((binary.to_string(), environment.clone()));
            let home = home(environment, recorded.len());
            Box::pin(async move { home })
        });
        let resolve: ResolveExecutable =
            Arc::new(move |binary, _environment| installed.then(|| binary.to_string()));
        (MuseUsageHome::new(initialize, resolve), calls)
    }

    async fn read(
        usage_home: &MuseUsageHome,
        instance: &MuseUsageInstance,
        await_refresh: bool,
        host: &[(&str, &str)],
    ) -> Vec<MuseUsageDirectory> {
        let host = host
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        muse_usage_reader()
            .directories(
                instance,
                await_refresh,
                usage_home,
                "/test-home",
                &host,
                "linux",
            )
            .await
    }

    fn settings(binary_path: &str, enabled: bool) -> Option<MuseSettings> {
        Some(MuseSettings {
            enabled,
            binary_path: binary_path.to_string(),
            custom_models: Vec::new(),
        })
    }

    fn variables(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.map(str::to_string)))
            .collect()
    }

    /// `path.join(...parts)` of a rooted path.
    fn joined(parts: &[&str]) -> String {
        parts
            .iter()
            .map(|part| format!("{MAIN_SEPARATOR}{part}"))
            .collect()
    }

    fn sessions(dir: String) -> Vec<MuseUsageDirectory> {
        vec![MuseUsageDirectory {
            dir,
            file_name: Some("session.jsonl".to_string()),
            refreshing: None,
        }]
    }

    #[tokio::test]
    async fn uses_the_initialized_home_with_and_without_an_instance_xdg_data_home() {
        for xdg in [None, Some("/custom/xdg-data")] {
            let (home, calls) =
                usage_home(|_, _| Some("/native/configured-home".to_string()), true);
            let instance = MuseUsageInstance {
                config: settings("~/bin/custom-muse", true),
                environment: variables(&[
                    ("XDG_DATA_HOME", xdg),
                    ("MUSE_NO_AUTO_UPDATE", Some("0")),
                ]),
            };
            let host = [("PATH", "/host/bin"), ("XDG_DATA_HOME", "/host/data")];
            assert_eq!(
                read(&home, &instance, true, &host).await,
                sessions(joined(&["native", "configured-home", "sessions"]))
            );
            let environment: MuseEnvironment = [
                ("PATH", "/host/bin"),
                ("XDG_DATA_HOME", xdg.unwrap_or("/host/data")),
                ("MUSE_NO_AUTO_UPDATE", "1"),
                ("MISE_OFFLINE", "1"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
            assert_eq!(
                *calls.lock().expect("calls"),
                [(joined(&["test-home", "bin", "custom-muse"]), environment)]
            );
        }
    }

    #[tokio::test]
    async fn reports_no_history_without_starting_muse_when_its_cli_is_not_installed() {
        let (home, calls) = usage_home(|_, _| None, false);
        assert_eq!(
            read(&home, &MuseUsageInstance::default(), false, &[]).await,
            []
        );
        assert!(calls.lock().expect("calls").is_empty());
    }

    #[tokio::test]
    async fn does_not_guess_a_directory_when_initialization_fails() {
        let (home, _) = usage_home(|_, _| None, true);
        assert_eq!(
            read(&home, &MuseUsageInstance::default(), true, &[]).await,
            []
        );
    }

    #[tokio::test]
    async fn reuses_discovery_across_accounts_date_scans_and_equivalent_environments() {
        let (home, calls) = usage_home(|_, _| Some("/native/home".to_string()), true);
        let first = read(
            &home,
            &MuseUsageInstance {
                config: settings("~/bin/muse", false),
                environment: variables(&[("PATH", Some("/bin")), ("XDG_DATA_HOME", Some("/data"))]),
            },
            true,
            &[],
        )
        .await;
        let second = read(
            &home,
            &MuseUsageInstance {
                config: settings(&joined(&["test-home", "bin", "muse"]), true),
                environment: variables(&[
                    ("XDG_DATA_HOME", Some("/data")),
                    ("PATH", Some("/bin")),
                    ("UNUSED", None),
                    ("META_API_KEY", Some("ignored")),
                ]),
            },
            true,
            &[],
        )
        .await;
        assert_eq!(second, first);
        assert_eq!(first, sessions(joined(&["native", "home", "sessions"])));
        assert_eq!(calls.lock().expect("calls").len(), 1);
    }

    #[tokio::test]
    async fn rediscovers_when_the_binary_instance_or_inherited_environment_changes() {
        let (home, calls) = usage_home(
            |environment, _| environment.get("XDG_DATA_HOME").cloned(),
            true,
        );
        let host = [("XDG_DATA_HOME", "/host-data")];
        let instance = MuseUsageInstance::default();
        let first = read(&home, &instance, true, &host).await;
        let custom = MuseUsageInstance {
            config: settings("custom-muse", true),
            ..Default::default()
        };
        assert_eq!(read(&home, &custom, true, &host).await, first);
        let other = MuseUsageInstance {
            environment: variables(&[("XDG_DATA_HOME", Some("/other-data"))]),
            ..Default::default()
        };
        let changed = read(&home, &other, true, &host).await;
        assert_ne!(changed, first);
        let inherited = read(
            &home,
            &instance,
            true,
            &[("XDG_DATA_HOME", "/new-host-data")],
        )
        .await;
        assert_ne!(inherited, first);
        assert_ne!(inherited, changed);
        assert_eq!(calls.lock().expect("calls").len(), 4);
    }

    #[tokio::test]
    async fn reports_pending_discovery_without_waiting_and_shares_it_with_awaiting_reads() {
        let calls = Arc::new(Mutex::new(0));
        let (ready, gate) = tokio::sync::watch::channel(false);
        let initialize: InitializeMuseHome = {
            let calls = calls.clone();
            Arc::new(move |_binary, _environment| {
                *calls.lock().expect("calls") += 1;
                let mut gate = gate.clone();
                Box::pin(async move {
                    gate.wait_for(|ready| *ready).await.ok()?;
                    Some("/native/home".to_string())
                })
            })
        };
        let installed = Arc::new(Mutex::new(true));
        let resolve: ResolveExecutable = {
            let installed = installed.clone();
            Arc::new(move |binary, _environment| {
                installed
                    .lock()
                    .expect("installed")
                    .then(|| binary.to_string())
            })
        };
        let home = MuseUsageHome::new(initialize, resolve);
        let instance = MuseUsageInstance::default();
        let pending = vec![MuseUsageDirectory {
            dir: "muse".to_string(),
            file_name: None,
            refreshing: Some(true),
        }];
        assert_eq!(read(&home, &instance, false, &[]).await, pending);
        let (first, second, still_pending) = tokio::join!(
            read(&home, &instance, true, &[]),
            read(&home, &instance, true, &[]),
            async {
                let still_pending = read(&home, &instance, false, &[]).await;
                ready.send_replace(true);
                still_pending
            }
        );
        assert_eq!(still_pending, pending);
        assert_eq!(first, second);
        assert_eq!(first.len(), 1);
        assert_eq!(read(&home, &instance, false, &[]).await, first);
        *installed.lock().expect("installed") = false;
        assert_eq!(read(&home, &instance, false, &[]).await, first);
        assert_eq!(read(&home, &instance, true, &[]).await, first);
        assert_eq!(*calls.lock().expect("calls"), 1);
    }

    #[tokio::test]
    async fn briefly_caches_failed_discovery_and_retries_after_installation_recovers() {
        let (home, calls) = usage_home(
            |_, call| (call > 1).then(|| "/installed/home".to_string()),
            true,
        );
        let instance = MuseUsageInstance::default();
        assert_eq!(read(&home, &instance, true, &[]).await, []);
        assert_eq!(read(&home, &instance, false, &[]).await, []);
        assert_eq!(calls.lock().expect("calls").len(), 1);
        home.advance(Duration::from_secs(30));
        assert_eq!(read(&home, &instance, true, &[]).await.len(), 1);
        assert_eq!(calls.lock().expect("calls").len(), 2);
    }
}
