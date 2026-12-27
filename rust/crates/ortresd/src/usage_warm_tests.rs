//! `rust/fixtures/golden/usage.warmSummary`: Node's `UsageService` answering step by step over
//! one state directory, and the takeover of the cache Node saved.

use crate::usage_codex::CodexDirectoryConfig;
use crate::usage_scan_cache::SCAN_CACHE_FILE_NAME;
use crate::usage_service::{
    DriverInstances, HostReads, SummaryParts, UsageInstance, UsageScan, node_real_path,
    scan_summary, summary_json,
};
use crate::usage_state::{OWN_CACHE_FILE_NAME, UsageState};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

const SCENARIO: &str = include_str!("../../../fixtures/golden/usage.warmSummary/scenario.json");
const GOLDEN: &str = include_str!("../../../fixtures/golden/usage.warmSummary/node.ndjson");

/// Node's numbers are JS doubles; compare every number by value.
fn numbers_as_f64(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64().unwrap_or_default()),
        Value::Array(items) => Value::Array(items.iter().map(numbers_as_f64).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), numbers_as_f64(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn golden_volume(dir: &str) -> Option<String> {
    Some(if Path::new(dir).exists() {
        "<volume>".to_string()
    } else {
        String::new()
    })
}

struct Home {
    _temp: tempfile::TempDir,
    root: String,
    scenario: Value,
}

impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(temp.path()).expect("root");
        let root = root.to_str().expect("utf-8");
        let root = root.strip_prefix(r"\\?\").unwrap_or(root).to_string();
        let scenario: Value = serde_json::from_str(SCENARIO).expect("scenario");
        let home = Home {
            _temp: temp,
            root,
            scenario,
        };
        std::fs::create_dir_all(home.at("home")).expect("home");
        std::fs::create_dir_all(home.at("state")).expect("state");
        std::fs::write(
            home.at("state/usage-model-rates.json"),
            json!({
                "fetchedAtMs": home.scenario["ratesFetchedAtMs"],
                "document": home.scenario["rates"],
            })
            .to_string(),
        )
        .expect("rates");
        home
    }

    fn at(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(PathBuf::from(&self.root), |at, part| at.join(part))
    }

    fn text(&self, path: &str) -> String {
        self.at(path).to_str().expect("utf-8").to_string()
    }

    fn change(&self, step: &Value) {
        let entries = |key: &str| {
            step.get(key)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
        };
        for (path, content) in entries("write") {
            let path = self.at(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, content.as_str().expect("content")).expect("write");
        }
        for (path, content) in entries("append") {
            std::fs::OpenOptions::new()
                .append(true)
                .open(self.at(path))
                .expect("open")
                .write_all(content.as_str().expect("content").as_bytes())
                .expect("append");
        }
        for path in step
            .get("remove")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let path = self.at(path.as_str().expect("path"));
            if path.is_dir() {
                std::fs::remove_dir_all(path).expect("remove");
            } else {
                std::fs::remove_file(path).expect("remove");
            }
        }
    }

    fn scan(
        &self,
        state: &UsageState,
        payload: &Value,
        scope: Option<&str>,
    ) -> Option<SummaryParts> {
        let home = self.text("home");
        let instance = |id: &str| UsageInstance {
            instance_id: id.to_string(),
            environment: HashMap::from([("HOME".to_string(), home.clone())]),
        };
        let codex = |id: &str| (instance(id), Some(CodexDirectoryConfig::default()));
        let instances = DriverInstances {
            claude: vec![
                (instance("golden"), Some(self.text("claude"))),
                (instance("claudeAgent"), Some(String::new())),
            ],
            codex: vec![codex("cx"), codex("codex")],
            muse_installed: Some(false),
            cursor_has_api_key: Some(false),
            ..DriverInstances::default()
        };
        scan_summary(
            &UsageScan {
                payload,
                settings: &self.scenario["settings"],
                instances: &instances,
                desktop_host_scope: scope,
                home_directory: &home,
                host_id: "golden-host",
                local_models: &HashSet::new(),
                state_dir: &self.text("state"),
                codex_history: None,
                state,
                retention_cutoff_ms: 0.0,
            },
            &HostReads {
                real_path: node_real_path,
                volume_id: golden_volume,
                physical_id: |dir, scope| scope.map(|scope| format!("{scope}:{}", dir.len())),
            },
        )
    }

    /// The summary as `record.mts` normalizes Node's.
    fn summary(&self, payload: &Value, parts: SummaryParts) -> Value {
        let relative = |value: &mut Value| {
            if let Some(rest) = value
                .as_str()
                .and_then(|path| path.strip_prefix(&self.root))
            {
                *value = format!("<root>{}", rest.replace('\\', "/")).into();
            }
        };
        let mut summary = summary_json(
            payload,
            parts.buckets,
            parts.sources,
            parts.pricing,
            "<readAt>",
            0,
        )
        .expect("summary");
        summary["scanDurationMs"] = "<scanDurationMs>".into();
        for bucket in summary["buckets"].as_array_mut().into_iter().flatten() {
            relative(&mut bucket["sourcePath"]);
        }
        for source in summary["sources"].as_array_mut().into_iter().flatten() {
            relative(&mut source["fingerprint"]["resolvedHomePath"]);
        }
        numbers_as_f64(&summary)
    }
}

fn output_tokens(summary: &Value) -> f64 {
    summary["buckets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|bucket| bucket["totals"]["outputTokens"].as_f64())
        .sum()
}

#[test]
fn warm_grown_deleted_provisional_and_restarted_summaries_match_node() {
    let home = Home::new();
    let golden: Vec<Value> = GOLDEN
        .lines()
        .map(|line| serde_json::from_str(line).expect("golden line"))
        .collect();
    let steps = home.scenario["steps"].as_array().expect("steps").clone();
    assert_eq!(golden.len(), steps.len());
    let mut state = UsageState::default();
    for (step, node) in steps.iter().zip(&golden) {
        let name = step["name"].as_str().expect("name");
        if step.get("restart").is_some() {
            state = UsageState::default();
        }
        home.change(step);
        let parts = home.scan(&state, &step["input"], None);
        state.persist(&home.at("state"));
        match node.get("summary") {
            Some(expected) => {
                let parts = parts.unwrap_or_else(|| panic!("{name} handed back"));
                assert_eq!(
                    home.summary(&step["input"], parts),
                    numbers_as_f64(expected),
                    "{name}"
                );
            }
            None => assert!(parts.is_none(), "{name}"),
        }
    }
    assert!(!home.at("state").join(SCAN_CACHE_FILE_NAME).exists());
}

#[test]
fn takes_over_the_history_node_saved_and_leaves_its_file_alone() {
    let home = Home::new();
    let input = home.scenario["steps"][0]["input"].clone();
    home.change(&home.scenario["steps"][0]);
    let first = UsageState::default();
    home.scan(&first, &input, None).expect("scan");
    first.persist(&home.at("state"));
    // The same document under Node's name is what a Node server leaves behind.
    let own = home.at("state").join(OWN_CACHE_FILE_NAME);
    let node = home.at("state").join(SCAN_CACHE_FILE_NAME);
    std::fs::rename(&own, &node).expect("rename");
    let saved = std::fs::read(&node).expect("saved");
    std::fs::remove_file(home.at("claude/projects/proj/b.jsonl")).expect("remove");

    let state = UsageState::default();
    let parts = home.scan(&state, &input, None).expect("scan");
    state.persist(&home.at("state"));
    assert_eq!(output_tokens(&home.summary(&input, parts)), 27.0);
    assert_eq!(std::fs::read(&node).expect("node"), saved);
    assert!(own.exists());
}

#[test]
fn of_two_saved_reads_of_a_deleted_transcript_the_later_wins() {
    let home = Home::new();
    let steps = &home.scenario["steps"];
    let input = steps[0]["input"].clone();
    home.change(&steps[0]);
    let own = home.at("state").join(OWN_CACHE_FILE_NAME);
    let node = home.at("state").join(SCAN_CACHE_FILE_NAME);
    let first = UsageState::default();
    home.scan(&first, &input, None).expect("scan");
    first.persist(&home.at("state"));
    std::fs::rename(&own, &node).expect("rename");
    // `a.jsonl` grows after Node saved it, so only ortresd's file has the last request.
    home.change(&json!({ "append": steps[2]["append"] }));
    let second = UsageState::default();
    home.scan(&second, &input, None).expect("scan");
    second.persist(&home.at("state"));
    std::fs::remove_file(home.at("claude/projects/proj/a.jsonl")).expect("remove");

    let parts = home
        .scan(&UsageState::default(), &input, None)
        .expect("scan");
    // 27 from the first step, 13 and 23 appended.
    assert_eq!(output_tokens(&home.summary(&input, parts)), 63.0);
}

#[test]
fn a_desktop_host_scope_names_each_source() {
    let home = Home::new();
    let input = home.scenario["steps"][0]["input"].clone();
    home.change(&home.scenario["steps"][0]);
    let parts = home
        .scan(&UsageState::default(), &input, Some("desktop-host"))
        .expect("scan");
    assert!(parts.sources.iter().all(|source| {
        source["fingerprint"]["physicalSourceId"]
            .as_str()
            .is_some_and(|id| id.starts_with("desktop-host:"))
    }));
}

#[test]
fn retention_drops_old_files_and_their_coverage() {
    let home = Home::new();
    let input = home.scenario["steps"][0]["input"].clone();
    home.change(&home.scenario["steps"][0]);
    let state = UsageState::default();
    home.scan(&state, &input, None).expect("scan");
    let state_dir = home.at("state");
    let cutoff = 9.0e15;
    let mut saved = state.saved(&state_dir);
    assert!(saved.entries().next().is_some());
    saved.prune(cutoff);
    assert!(saved.entries().next().is_none());
    assert!(saved.covered.values().all(|since| *since == cutoff));
}
