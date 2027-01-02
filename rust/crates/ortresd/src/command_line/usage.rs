//! Read-only usage reports from the local history and cached provider limits.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_fs::metadata::{MetadataHost, ServerDirs};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use serde_json::{Map, Value, json};

use super::Failure;
use super::auth::json_text;
use super::home::{Home, Host};
use super::parse::Invocation;
use super::spec::{BASE_DIR, Command, Flag, JSON, Kind, command, flag, group};
use crate::agent_sessions::SettingsSource;
use crate::db::Store;
use crate::node_calls::NodeCalls;
use crate::usage_state::UsageState;

const SINCE: Flag = flag(
    "since",
    Kind::Text,
    "Inclusive first UTC day (YYYY-MM-DD). Defaults to today.",
);
const UNTIL: Flag = flag(
    "until",
    Kind::Text,
    "Inclusive last UTC day (YYYY-MM-DD). Defaults to today.",
);

const LIMITS: Command = command(
    "limits",
    "Read cached subscription limits, including their checked and reset times. Never consumes resets.",
    &[BASE_DIR, JSON],
    &[],
);
const TOKENS: Command = command(
    "tokens",
    "Read token totals and per-model daily buckets.",
    &[BASE_DIR, JSON, SINCE, UNTIL],
    &[],
);
const COST: Command = command(
    "cost",
    "Read estimated API-equivalent cost, not subscription charges.",
    &[BASE_DIR, JSON, SINCE, UNTIL],
    &[],
);

pub const COMMAND: Command = group(
    "usage",
    "Read usage and subscription limits from local history.",
    &[LIMITS, TOKENS, COST],
);

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    println!("{}", answer(invocation, host).await?);
    Ok(())
}

async fn answer(invocation: &Invocation, host: &Host) -> Result<String, Failure> {
    let home = Home::find(host, invocation.flag("base-dir"))?;
    match invocation.path[..] {
        ["usage", "limits"] => {
            let report = limits_report(&home)?;
            Ok(if invocation.is_on("json") {
                json_text(&report)
            } else {
                limits_table(&report)
            })
        }
        ["usage", name @ ("tokens" | "cost")] => {
            let payload = window_payload(invocation)?;
            let sources = summary_sources(&home, host);
            let environment = host.process().environment.into_iter().collect();
            let summary = crate::usage_instances::local_answer(payload, sources, environment)
                .await
                .ok_or_else(|| Failure::from("Could not read the usage history.".to_owned()))?;
            let report = usage_report(name, &summary, &usage_notices(&summary, &home));
            Ok(if invocation.is_on("json") {
                json_text(&report)
            } else {
                let table = if name == "cost" {
                    cost_table(&report)
                } else {
                    tokens_table(&report)
                };
                with_notices(&report, table)
            })
        }
        _ => Err(Failure::from("Unknown usage command.".to_owned())),
    }
}

fn summary_sources(home: &Home, host: &Host) -> crate::usage_instances::SummarySources {
    crate::usage_instances::SummarySources {
        settings: Arc::new(SettingsSource {
            path: home.state_dir.join("settings.json"),
            managed_policy: false,
        }),
        files: Arc::new(MetadataHost {
            home: host.home_directory.clone(),
            server: ServerDirs {
                state_dir: home.state_dir.clone(),
                secrets_dir: home.secrets_dir(),
                mtls_dir: home.state_dir.join("mtls"),
            },
        }),
        db: Arc::new(Store::new(home.database(), LATEST_MIGRATION_ID)),
        node: Arc::new(NodeCalls::default()),
        state: Arc::new(UsageState::default()),
    }
}

fn today() -> Result<String, Failure> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::from("Could not read the current time.".to_owned()))?
        .as_millis() as f64;
    crate::iso::format(millis)
        .and_then(|iso| iso.get(..10).map(str::to_owned))
        .ok_or_else(|| Failure::from("Could not read the current time.".to_owned()))
}

fn calendar_day(flag: &str, day: &str) -> Result<String, Failure> {
    let day = day.trim();
    let valid = !day.is_empty()
        && crate::iso::parse(&format!("{day}T00:00:00.000Z")).is_some_and(|millis| {
            crate::iso::format(millis as f64).is_some_and(|formatted| formatted.starts_with(day))
        });
    if valid {
        Ok(day.to_owned())
    } else {
        Err(Failure::from(format!(
            "--{flag} must be a valid calendar date (YYYY-MM-DD)."
        )))
    }
}

fn window_payload(invocation: &Invocation) -> Result<Value, Failure> {
    let today = today()?;
    let since = match invocation.flag("since") {
        Some(day) => calendar_day("since", day)?,
        None => today.clone(),
    };
    let until = match invocation.flag("until") {
        Some(day) => calendar_day("until", day)?,
        None => today,
    };
    if since > until {
        return Err(Failure::from(
            "--since must not be after --until.".to_owned(),
        ));
    }
    Ok(json!({ "sinceDay": since, "untilDay": until, "timeZone": "UTC" }))
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn float(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn bucket_token_total(bucket: &Value) -> u64 {
    let totals = &bucket["totals"];
    [
        "uncachedInputTokens",
        "cachedInputTokens",
        "cacheCreationTokens",
        "outputTokens",
    ]
    .map(|key| number(totals, key))
    .into_iter()
    .sum()
}

fn usage_notices(summary: &Value, home: &Home) -> Vec<String> {
    let mut notices: Vec<String> = Vec::new();
    for source in summary["sources"].as_array().into_iter().flatten() {
        let provider = text(&source["fingerprint"], "provider");
        let provider = if provider.is_empty() {
            text(source, "provider")
        } else {
            provider
        };
        let status = text(source, "status");
        let message = text(source, "message");
        let message = message.trim();
        if message.is_empty() || !(status == "failed" || provider == "muse" || provider == "cursor")
        {
            continue;
        }
        let notice = format!("{provider}: {message}");
        if !notices.contains(&notice) {
            notices.push(notice);
        }
    }
    let settings = fs::read_to_string(home.state_dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    let has_inference_servers = match settings.get("inferenceServers") {
        Some(Value::Object(servers)) => servers.values().any(|server| server["enabled"] == true),
        Some(Value::Array(servers)) => servers.iter().any(|server| server["enabled"] == true),
        _ => false,
    };
    if has_inference_servers {
        notices.push(
            "Local models on enabled inference servers are not loaded without the running server; their usage may be priced differently from the Usage page."
                .to_owned(),
        );
    }
    notices
}

fn with_notices(report: &Value, mut table: String) -> String {
    for notice in report["notices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        table.push_str("\n\nNote: ");
        table.push_str(notice);
    }
    table
}

fn usage_report(name: &str, summary: &Value, notices: &[String]) -> Value {
    let buckets = summary["buckets"].as_array().cloned().unwrap_or_default();
    let mut report: Map<String, Value> = summary.as_object().cloned().unwrap_or_default();
    report.insert("notices".into(), json!(notices));
    if name == "cost" {
        report.insert("costKind".into(), json!("api-equivalent"));
        report.insert(
            "costUsd".into(),
            json!(
                buckets
                    .iter()
                    .map(|bucket| float(bucket, "costUsd"))
                    .sum::<f64>()
            ),
        );
        report.insert(
            "cacheSavingsUsd".into(),
            json!(
                buckets
                    .iter()
                    .map(|bucket| float(bucket, "cacheSavingsUsd"))
                    .sum::<f64>()
            ),
        );
        report.insert(
            "unpricedRecords".into(),
            json!(
                buckets
                    .iter()
                    .map(|bucket| number(bucket, "unpricedRecords"))
                    .sum::<u64>()
            ),
        );
    } else {
        let sum = |key: &str| -> u64 {
            buckets
                .iter()
                .map(|bucket| number(&bucket["totals"], key))
                .sum()
        };
        let totals = json!({
            "uncachedInputTokens": sum("uncachedInputTokens"),
            "cachedInputTokens": sum("cachedInputTokens"),
            "cacheCreationTokens": sum("cacheCreationTokens"),
            "outputTokens": sum("outputTokens"),
            "reasoningTokens": sum("reasoningTokens"),
        });
        let total_tokens = buckets.iter().map(bucket_token_total).sum::<u64>();
        report.insert("totals".into(), totals);
        report.insert("totalTokens".into(), json!(total_tokens));
    }
    Value::Object(report)
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|header| header.len()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.len());
        }
    }
    let line = |cells: &[String]| {
        cells
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                if index == 0 {
                    format!("{cell:<width$}", width = widths[index])
                } else {
                    format!("{cell:>width$}", width = widths[index])
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let headers: Vec<String> = headers.iter().map(|header| (*header).to_owned()).collect();
    let mut lines = vec![line(&headers)];
    for row in rows {
        lines.push(line(row));
    }
    lines.join("\n")
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn tokens_table(report: &Value) -> String {
    let buckets = report["buckets"].as_array().cloned().unwrap_or_default();
    let mut rows: Vec<Vec<String>> = buckets
        .iter()
        .map(|bucket| {
            let totals = &bucket["totals"];
            vec![
                text(bucket, "day"),
                text(bucket, "provider"),
                text(bucket, "model"),
                number(totals, "uncachedInputTokens").to_string(),
                number(totals, "cachedInputTokens").to_string(),
                number(totals, "cacheCreationTokens").to_string(),
                number(totals, "outputTokens").to_string(),
                number(totals, "reasoningTokens").to_string(),
                bucket_token_total(bucket).to_string(),
            ]
        })
        .collect();
    let totals = &report["totals"];
    rows.push(vec![
        "Total".into(),
        String::new(),
        String::new(),
        number(totals, "uncachedInputTokens").to_string(),
        number(totals, "cachedInputTokens").to_string(),
        number(totals, "cacheCreationTokens").to_string(),
        number(totals, "outputTokens").to_string(),
        number(totals, "reasoningTokens").to_string(),
        number(report, "totalTokens").to_string(),
    ]);
    table(
        &[
            "Day",
            "Provider",
            "Model",
            "Uncached",
            "Cached",
            "Cache write",
            "Output",
            "Reasoning",
            "Total",
        ],
        &rows,
    )
}

fn cost_table(report: &Value) -> String {
    let buckets = report["buckets"].as_array().cloned().unwrap_or_default();
    let mut rows: Vec<Vec<String>> = buckets
        .iter()
        .map(|bucket| {
            vec![
                text(bucket, "day"),
                text(bucket, "provider"),
                text(bucket, "model"),
                format!("{:.6}", float(bucket, "costUsd")),
                format!("{:.6}", float(bucket, "cacheSavingsUsd")),
                number(bucket, "unpricedRecords").to_string(),
            ]
        })
        .collect();
    rows.push(vec![
        "Total".into(),
        String::new(),
        String::new(),
        format!("{:.6}", float(report, "costUsd")),
        format!("{:.6}", float(report, "cacheSavingsUsd")),
        number(report, "unpricedRecords").to_string(),
    ]);
    table(
        &[
            "Day",
            "Provider",
            "Model",
            "Cost (USD)",
            "Cache savings",
            "Unpriced",
        ],
        &rows,
    )
}

fn remaining_percent(window: &Value) -> i64 {
    let used = window
        .get("usedPercent")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 100.0);
    (100.0 - used + 0.5).floor() as i64
}

fn limits_notice(limits: &Value) -> Option<String> {
    let unavailable = &limits["unavailable"];
    match unavailable.get("reason").and_then(Value::as_str) {
        Some("unsupported") => Some(
            unavailable
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("This account has no subscription limits.")
                .to_owned(),
        ),
        Some("probeFailed") => Some(
            unavailable
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Could not read limits.")
                .to_owned(),
        ),
        Some(_) => Some("Could not read limits.".to_owned()),
        None if limits
            .get("windows")
            .and_then(Value::as_array)
            .is_none_or(|windows| windows.is_empty()) =>
        {
            Some("No limits reported.".to_owned())
        }
        None => None,
    }
}

fn cache_account(provider: &Value) -> Option<(String, Value, Option<String>)> {
    let instance = provider.get("instanceId")?.as_str()?;
    let driver = provider.get("driver")?.as_str()?;
    let limits = provider.get("usageLimits")?;
    if !limits.is_object() {
        return None;
    }
    let name = provider
        .get("displayName")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(instance)
        .to_owned();
    let notice = limits_notice(limits).map(|notice| format!("{name}: {notice}"));
    Some((format!("{instance}:{driver}"), provider.clone(), notice))
}

fn limits_report(home: &Home) -> Result<Value, Failure> {
    let mut accounts: BTreeMap<String, Value> = BTreeMap::new();
    let mut notices: Vec<String> = Vec::new();
    let cache_dir = home.base_dir.join("caches");
    let mut files: Vec<_> = fs::read_dir(&cache_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    for path in files {
        let Some(provider) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            continue;
        };
        let Some((id, provider, notice)) = cache_account(&provider) else {
            continue;
        };
        if let Some(notice) = notice {
            notices.push(notice);
            continue;
        }
        let limits = &provider["usageLimits"];
        let windows = limits["windows"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(Value::is_object)
            .map(|mut window| {
                let remaining = remaining_percent(&window);
                if let Some(object) = window.as_object_mut() {
                    object.insert("remainingPercent".into(), json!(remaining));
                }
                window
            })
            .collect::<Vec<_>>();
        let mut reported = Map::new();
        reported.insert("checkedAt".into(), limits["checkedAt"].clone());
        reported.insert("windows".into(), Value::Array(windows));
        if let Some(credits) = limits
            .get("resetCredits")
            .filter(|credits| credits.is_object())
        {
            let mut kept = Map::new();
            for key in ["availableCount", "nextExpiresAt"] {
                if let Some(value) = credits.get(key) {
                    kept.insert(key.into(), value.clone());
                }
            }
            reported.insert("resetCredits".into(), Value::Object(kept));
        }
        let auth = &provider["auth"];
        let account = json!({
            "id": id.clone(),
            "driver": provider["driver"],
            "displayName": provider["displayName"].as_str().map(str::trim).filter(|name| !name.is_empty()),
            "email": auth.get("email").cloned().unwrap_or(Value::Null),
            "plan": auth.get("label").cloned().unwrap_or(Value::Null),
            "sourceLabel": Value::Null,
            "limits": Value::Object(reported),
        });
        accounts.insert(id, account);
    }
    let read_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| crate::iso::format(elapsed.as_millis() as f64))
        .ok_or_else(|| Failure::from("Could not read the current time.".to_owned()))?;
    Ok(json!({
        "readAt": read_at,
        "cached": true,
        "accounts": accounts.into_values().collect::<Vec<_>>(),
        "quotaSources": [],
        "notices": notices,
    }))
}

fn limits_table(report: &Value) -> String {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for account in report["accounts"].as_array().into_iter().flatten() {
        let name = account["displayName"]
            .as_str()
            .or_else(|| account["email"].as_str())
            .unwrap_or_else(|| account["id"].as_str().unwrap_or(""));
        let driver = text(account, "driver");
        let windows = account["limits"]["windows"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if windows.is_empty() {
            rows.push(vec![
                format!("{driver} {name}"),
                "No limits reported.".into(),
                String::new(),
                String::new(),
                String::new(),
            ]);
        }
        for window in windows {
            let id = text(&window, "id");
            let label = window
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or(id.as_str());
            let remaining = window["remainingPercent"]
                .as_i64()
                .map(|value| format!("{value}%"))
                .unwrap_or_default();
            let resets = text(&window, "resetsAt");
            let checked = text(&account["limits"], "checkedAt");
            rows.push(vec![
                format!("{driver} {name}"),
                label.to_owned(),
                remaining,
                resets,
                checked,
            ]);
        }
    }
    let mut output = table(
        &["Account", "Window", "Remaining", "Resets at", "Checked at"],
        &rows,
    );
    let notices = report["notices"].as_array().cloned().unwrap_or_default();
    for notice in notices.iter().filter_map(Value::as_str) {
        output.push('\n');
        output.push_str("Note: ");
        output.push_str(notice);
    }
    if rows.is_empty() && notices.is_empty() {
        output.push_str("\nNo cached subscription limits.");
    }
    output
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::command_line::parse::Parsed;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn invocation(args: &[&str]) -> Invocation {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        match crate::command_line::parse::parse(&args) {
            Parsed::Run(invocation) => invocation,
            other => panic!("{args:?} gave {other:?}"),
        }
    }

    /// Node's numbers are JS doubles; compare every number by value.
    fn numbers_as_f64(value: &Value) -> Value {
        match value {
            Value::Number(number) => json!(number.as_f64().unwrap()),
            Value::Array(items) => Value::Array(items.iter().map(numbers_as_f64).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), numbers_as_f64(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[tokio::test]
    async fn reads_fixture_history_like_the_usage_page() {
        let scenario: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/usage.claudeSummary/scenario.json"
        ))
        .unwrap();
        let golden: Vec<Value> =
            include_str!("../../../fixtures/golden/usage.claudeSummary/node.ndjson")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        let expected = &golden[0]["summary"];
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let root_text = root.to_str().unwrap();
        let root_text = root_text
            .strip_prefix(r"\\?\")
            .unwrap_or(root_text)
            .to_owned();
        let at = |path: &str| Path::new(&root_text).join(path);
        for (path, content) in scenario["files"].as_object().unwrap() {
            std::fs::create_dir_all(at(path).parent().unwrap()).unwrap();
            std::fs::write(at(path), content.as_str().unwrap()).unwrap();
        }
        let home = at("home");
        std::fs::create_dir_all(&home).unwrap();
        let base = at("base");
        let state_dir = base.join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut settings = scenario["settings"].clone();
        settings["projectSettingsFolded"] = json!(true);
        let mut claude = settings["providerInstances"]["claudeAgent"].clone();
        claude["config"]["homePath"] = json!(at("claude").to_str().unwrap());
        settings["providerInstances"] = json!({
            "claudeAgent": claude,
            "cursor": {"driver": "cursor", "enabled": true, "config": {}},
        });
        std::fs::write(state_dir.join("settings.json"), settings.to_string()).unwrap();
        std::fs::write(
            state_dir.join("usage-model-rates.json"),
            json!({
                "fetchedAtMs": scenario["ratesFetchedAtMs"],
                "document": scenario["rates"],
            })
            .to_string(),
        )
        .unwrap();
        let home_text = home.to_str().unwrap().to_owned();
        let environment = [
            ("HOME", Some(home_text.clone())),
            ("USERPROFILE", Some(home_text.clone())),
            ("ORTRES_HOME", Some(base.to_str().unwrap().to_owned())),
            ("ORTRES_HOST_ID", Some("cli-test-host".to_owned())),
            ("CURSOR_API_KEY", Some("test-key".to_owned())),
            (
                "GROK_HOME",
                Some(home.join("grok").to_str().unwrap().to_owned()),
            ),
            (
                "PI_CODING_AGENT_DIR",
                Some(home.join("pi").to_str().unwrap().to_owned()),
            ),
            (
                "OPENCODE_DATA_DIR",
                Some(home.join("opencode").to_str().unwrap().to_owned()),
            ),
            (
                "ANTIGRAVITY_DATA_DIR",
                Some(home.join("antigravity").to_str().unwrap().to_owned()),
            ),
            (
                "XDG_CONFIG_HOME",
                Some(home.join("config").to_str().unwrap().to_owned()),
            ),
            (
                "XDG_DATA_HOME",
                Some(home.join("data").to_str().unwrap().to_owned()),
            ),
            (
                "APPDATA",
                Some(home.join("config").to_str().unwrap().to_owned()),
            ),
            (
                "LOCALAPPDATA",
                Some(home.join("local").to_str().unwrap().to_owned()),
            ),
            ("PATH", Some(String::new())),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
        let host = Host::new(environment, home_text, PathBuf::from(&root_text));

        let tokens = answer(
            &invocation(&[
                "usage",
                "tokens",
                "--since",
                "2026-07-31",
                "--until",
                "2026-08-02",
                "--json",
            ]),
            &host,
        )
        .await
        .unwrap();
        let tokens: Value = serde_json::from_str(&tokens).unwrap();
        let expected_buckets = expected["buckets"].as_array().unwrap();
        let expected_tokens: u64 = expected_buckets.iter().map(bucket_token_total).sum();
        assert_eq!(tokens["totalTokens"], json!(expected_tokens));
        assert_eq!(
            tokens["buckets"].as_array().unwrap().len(),
            expected_buckets.len()
        );
        let notices = tokens["notices"].as_array().unwrap();
        assert!(
            notices.iter().any(|notice| {
                notice
                    .as_str()
                    .is_some_and(|notice| notice.starts_with("cursor: "))
            }),
            "cursor's unread cached source is not surfaced: {notices:?}"
        );
        assert!(
            !state_dir
                .join("usage-cursor-account-cache-v2.json")
                .exists()
        );
        for (actual, expected) in tokens["buckets"]
            .as_array()
            .unwrap()
            .iter()
            .zip(expected_buckets)
        {
            assert_eq!(
                numbers_as_f64(&actual["totals"]),
                numbers_as_f64(&expected["totals"])
            );
            assert_eq!(actual["model"], expected["model"]);
        }

        let cost = answer(
            &invocation(&[
                "usage",
                "cost",
                "--since",
                "2026-07-31",
                "--until",
                "2026-08-02",
                "--json",
            ]),
            &host,
        )
        .await
        .unwrap();
        let cost: Value = serde_json::from_str(&cost).unwrap();
        assert_eq!(cost["costKind"], json!("api-equivalent"));
        let expected_cost: f64 = expected_buckets
            .iter()
            .map(|bucket| bucket["costUsd"].as_f64().unwrap())
            .sum();
        assert!(
            (cost["costUsd"].as_f64().unwrap() - expected_cost).abs() < 1e-9,
            "cost {} != {expected_cost}",
            cost["costUsd"]
        );
        assert_eq!(
            cost["unpricedRecords"],
            json!(
                expected_buckets
                    .iter()
                    .map(|bucket| bucket["unpricedRecords"].as_u64().unwrap())
                    .sum::<u64>()
            )
        );

        let table = answer(
            &invocation(&[
                "usage",
                "tokens",
                "--since",
                "2026-07-31",
                "--until",
                "2026-08-02",
            ]),
            &host,
        )
        .await
        .unwrap();
        assert!(table.contains("Total"));
        assert!(table.contains(&expected_tokens.to_string()));
        for model in expected_buckets
            .iter()
            .filter_map(|bucket| bucket["model"].as_str())
        {
            assert!(table.contains(model), "table misses {model}");
        }
    }

    #[test]
    fn notices_surface_unread_sources_and_inference_servers() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let state_dir = base.join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(
            state_dir.join("settings.json"),
            json!({
                "projectSettingsFolded": true,
                "inferenceServers": {"gpu": {"enabled": true}},
            })
            .to_string(),
        )
        .unwrap();
        let home = Home::at(base);
        let summary = json!({
            "sources": [{
                "fingerprint": {"provider": "muse"},
                "status": "failed",
                "message": "This server cannot read the usage of this provider yet."
            }]
        });
        let notices = usage_notices(&summary, &home);
        assert!(notices.iter().any(|notice| notice.starts_with("muse: ")));
        assert!(
            notices
                .iter()
                .any(|notice| notice.contains("inference servers"))
        );
    }

    #[test]
    fn local_models_follow_cached_local_provider_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let caches = temp.path().join("caches");
        std::fs::create_dir_all(&caches).unwrap();
        std::fs::write(
            caches.join("local-pi.json"),
            json!({
                "instanceId": "local-pi",
                "driver": "pi",
                "enabled": true,
                "inference": "local",
                "models": [{"slug": "qwen3-8b"}, {"slug": "org/llama-3"}]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            caches.join("remote-pi.json"),
            json!({
                "instanceId": "remote-pi",
                "driver": "pi",
                "enabled": true,
                "inference": "cloud",
                "models": [{"slug": "remote-model"}]
            })
            .to_string(),
        )
        .unwrap();
        let models =
            crate::usage_instances::cached_local_models(&json!({"inferenceServers": {}}), &caches);
        assert!(models.contains("qwen3-8b"));
        assert!(models.contains("llama-3"));
        assert!(models.contains("org/llama-3"));
        assert!(!models.contains("remote-model"));
    }

    #[tokio::test]
    async fn limits_reads_cached_provider_snapshots() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let state_dir = base.join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(base.join("caches")).unwrap();
        std::fs::write(
            base.join("caches").join("claudeAgent.json"),
            json!({
                "instanceId": "claudeAgent",
                "driver": "claudeAgent",
                "displayName": "Claude",
                "auth": {"email": "user@example.com", "label": "Max"},
                "usageLimits": {
                    "checkedAt": "2026-08-01T10:00:00.000Z",
                    "windows": [
                        {"id": "five_hour", "label": "5 hour", "usedPercent": 25, "resetsAt": "2026-08-01T15:00:00.000Z"}
                    ]
                }
            })
            .to_string(),
        )
        .unwrap();
        let host = Host::new(
            vec![(
                "ORTRES_HOME".to_owned(),
                Some(base.to_str().unwrap().to_owned()),
            )],
            base.to_str().unwrap().to_owned(),
            base.to_path_buf(),
        );
        let report = answer(&invocation(&["usage", "limits", "--json"]), &host)
            .await
            .unwrap();
        let report: Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["cached"], json!(true));
        assert_eq!(
            report["accounts"][0]["id"],
            json!("claudeAgent:claudeAgent")
        );
        assert_eq!(
            report["accounts"][0]["limits"]["windows"][0]["remainingPercent"],
            json!(75)
        );
        let table = answer(&invocation(&["usage", "limits"]), &host)
            .await
            .unwrap();
        assert!(table.contains("75%"));
    }

    #[test]
    fn validates_dates_and_window_order() {
        assert_eq!(calendar_day("since", "2026-08-01").unwrap(), "2026-08-01");
        assert!(calendar_day("since", "2026-02-30").is_err());
        assert!(calendar_day("since", "2026-8-1").is_err());
        let window = window_payload(&invocation(&[
            "usage",
            "tokens",
            "--since",
            "2026-08-02",
            "--until",
            "2026-08-01",
        ]));
        assert!(window.is_err());
    }
}
