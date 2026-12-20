//! `rust/fixtures/golden/usage.scanDrivers`: Node's real OpenCode and Kilo Code scan readers and
//! `readAntigravityUsage` on synthetic databases and files.
use super::*;
use crate::usage_antigravity::read_antigravity_usage;
use crate::usage_claude::tests::numbers_as_f64;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use std::path::Path;

type BoxedLookup = Box<dyn Fn(&str) -> Option<String>>;

const SCENARIO: &str = include_str!("../../../fixtures/golden/usage.scanDrivers/scenario.json");
const GOLDEN: &str = include_str!("../../../fixtures/golden/usage.scanDrivers/node.ndjson");

pub(crate) fn record_json(record: &UsageRecord) -> Value {
    let mut map = Map::new();
    map.insert("provider".into(), json!(record.provider));
    map.insert("timestampMs".into(), json!(record.timestamp_ms));
    map.insert("model".into(), json!(record.model));
    if let Some(rate_model) = &record.rate_model {
        map.insert("rateModel".into(), json!(rate_model));
    }
    map.insert("sessionId".into(), json!(record.session_id));
    map.insert(
        "totals".into(),
        json!({
            "uncachedInputTokens": record.totals.uncached_input_tokens,
            "cachedInputTokens": record.totals.cached_input_tokens,
            "cacheCreationTokens": record.totals.cache_creation_tokens,
            "outputTokens": record.totals.output_tokens,
            "reasoningTokens": record.totals.reasoning_tokens,
        }),
    );
    map.insert("reportedCostUsd".into(), json!(record.reported_cost_usd));
    map.insert("speed".into(), json!("standard"));
    map.insert("dedupeKey".into(), json!(record.dedupe_key));
    Value::Object(map)
}

/// Writes the scenario's databases and files under `root`, as record.mts does.
pub(crate) fn write_scenario(scenario: &Value, root: &Path) {
    let at = |path: &str| root.join(path);
    for (path, statements) in scenario["databases"].as_object().unwrap() {
        std::fs::create_dir_all(at(path).parent().unwrap()).unwrap();
        let connection = Connection::open(at(path)).unwrap();
        for statement in statements.as_array().unwrap() {
            connection
                .execute_batch(statement.as_str().unwrap())
                .unwrap();
        }
    }
    for (path, file) in scenario["files"].as_object().unwrap() {
        std::fs::create_dir_all(at(path).parent().unwrap()).unwrap();
        if let Some(content) = file["content"].as_str() {
            std::fs::write(at(path), content).unwrap();
        }
        let mtime = std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(file["mtime"].as_u64().unwrap());
        std::fs::File::options()
            .write(true)
            .open(at(path))
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }
}

fn relative(root: &str, path: &str) -> String {
    match path.strip_prefix(root) {
        Some(rest) => format!("<root>{}", rest.replace('\\', "/")),
        None => path.to_string(),
    }
}

fn fill(root: &str, value: &str) -> String {
    let filled = value.replace("<root>", root);
    if cfg!(windows) {
        filled.replace('/', "\\")
    } else {
        filled
    }
}

fn files_json(root: &str, files: &[ScanFile]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|file| {
                json!({
                    "path": relative(root, &file.path),
                    "records": file.records.iter().map(record_json).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

#[test]
fn scan_readers_match_node() {
    let scenario: Value = serde_json::from_str(SCENARIO).unwrap();
    let temp = tempfile::tempdir().unwrap();
    // Node's temp root has no symlinks in it, as `realPath` then keeps it.
    let root_path = std::fs::canonicalize(temp.path()).unwrap();
    let root_path = Path::new(
        root_path
            .to_str()
            .unwrap()
            .strip_prefix(r"\\?\")
            .unwrap_or(root_path.to_str().unwrap()),
    )
    .to_path_buf();
    let root = root_path.to_str().unwrap().to_string();
    write_scenario(&scenario, &root_path);
    let home = root_path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let home = home.to_str().unwrap();
    let since = scenario["sinceMs"].as_i64().unwrap();
    let real_path = |dir: &str| crate::usage_service::node_real_path(dir);

    let mut checked = 0;
    for entry in GOLDEN
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
    {
        match entry["step"].as_str().unwrap() {
            "scan" => {
                let driver = match entry["provider"].as_str().unwrap() {
                    "opencode" => ScanDriver::OpenCode,
                    _ => ScanDriver::Kilo,
                };
                let environments: Vec<Vec<(String, String)>> = entry["envs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|env| {
                        env.as_object()
                            .unwrap()
                            .iter()
                            .map(|(name, value)| {
                                (name.clone(), fill(&root, value.as_str().unwrap()))
                            })
                            .collect()
                    })
                    .collect();
                let lookups: Vec<BoxedLookup> = environments
                    .iter()
                    .map(|env| {
                        let env = env.clone();
                        Box::new(move |name: &str| {
                            env.iter()
                                .find(|(key, _)| key == name)
                                .map(|(_, value)| value.clone())
                        }) as BoxedLookup
                    })
                    .collect();
                let refs: Vec<EnvLookup<'_>> =
                    lookups.iter().map(|lookup| lookup.as_ref()).collect();
                let sources = scan_reader_sources(driver, &refs, home, since, &real_path)
                    .expect("handed back");
                let actual: Vec<Value> = sources
                    .iter()
                    .map(|source| {
                        let mut value = json!({
                            "dir": relative(&root, &source.dir),
                            "files": source.files.as_ref().map(|files| files_json(&root, files)),
                            "status": source.status,
                        });
                        if let Some(message) = &source.message {
                            value["message"] = json!(message);
                        }
                        value
                    })
                    .collect();
                assert_eq!(
                    numbers_as_f64(&Value::Array(actual)),
                    numbers_as_f64(&entry["sources"]),
                    "{}",
                    entry["envs"]
                );
                checked += 1;
            }
            "antigravity" => {
                let dirs: Vec<String> = entry["dirs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|dir| fill(&root, dir.as_str().unwrap()))
                    .collect();
                #[allow(clippy::cast_precision_loss)]
                let read =
                    read_antigravity_usage(&dirs, since as f64, &real_path).expect("handed back");
                let files: Vec<Value> = read
                    .files
                    .iter()
                    .map(|(dir, file)| {
                        json!({
                            "root": relative(&root, dir),
                            "path": relative(&root, &file.path),
                            "records": file.records.iter().map(record_json).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                assert_eq!(
                    numbers_as_f64(&Value::Array(files)),
                    numbers_as_f64(&entry["files"])
                );
                let errors: Vec<String> = read
                    .errors
                    .iter()
                    .map(|error| relative(&root, error))
                    .collect();
                assert_eq!(json!(errors), entry["errors"]);
                checked += 1;
            }
            _ => {}
        }
    }
    assert_eq!(checked, 8);
}

#[test]
fn hands_back_what_rust_cannot_read_as_node_does() {
    let fallback = MessageFallback::default();
    let parse = |source: &str| parse_message(ScanDriver::OpenCode, source, &fallback);
    // A lone surrogate JSON.parse keeps.
    assert_eq!(parse(r#"{"modelID":"\ud800","time":{"created":1}}"#), None);
    // A fractional timestamp.
    assert_eq!(
        parse(r#"{"modelID":"m","tokens":{"input":1},"time":{"created":1.5}}"#),
        None
    );
    // Token counts past MAX_SAFE_INTEGER.
    assert_eq!(
        parse(r#"{"modelID":"m","tokens":{"input":1e300},"time":{"created":1}}"#),
        None
    );
    // What Node reads as null.
    assert_eq!(parse("{"), Some(None));
    assert_eq!(parse(r#"{"role":null,"modelID":"m"}"#), Some(None));
    assert!(
        kilo_free("x:FREE") && kilo_free("a/free") && !kilo_free("free") && !kilo_free("xfree")
    );
    assert!(is_database_name("opencode", "opencode-a_b-1.db"));
    assert!(!is_database_name("opencode", "opencode-.db"));
    assert!(!is_database_name("opencode", "opencode_x.db"));
}

#[test]
fn locale_compare_hands_back_names_the_collator_may_misorder() {
    use std::cmp::Ordering;
    // Node's order for ASCII and Latin database and directory names is answered.
    assert_eq!(
        locale_compare("opencode-a.db", "opencode-B.db"),
        Some(Ordering::Less)
    );
    assert_eq!(locale_compare("café", "cafe"), Some(Ordering::Greater));
    // Han, or a code point assigned in only one Unicode version, goes to Node.
    assert_eq!(locale_compare("opencode-中.db", "opencode-a.db"), None);
    assert_eq!(locale_compare("a", "\u{1fae9}"), None);
}
