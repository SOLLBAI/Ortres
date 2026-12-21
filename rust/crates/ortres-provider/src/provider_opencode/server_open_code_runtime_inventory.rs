#![allow(dead_code)]

//! Port of the `OpenCodeRuntime.ts` inventory group (lines 170–274:
//! `verifyOpenCodeServerVersion`, `OpenCodeCommandResult`,
//! `OpenCodeInventory`/`OpenCodeSlashCommand`, `loadOpenCodeCommands`,
//! `loadOpenCodeProviders`, `loadOpenCodeAgents`,
//! `loadOpenCodeProviderCatalog`, `ParsedOpenCodeModelSlug`,
//! `OpenCodeCatalogModel`, `OpenCodeVariantCache`,
//! `readOpenCodeCatalogModel`) plus `loadOpenCodeSkills` (lines 873–880).
//! Slice 21 of #1432 (C8). SDK calls run over injected slices; the
//! `@opencode-ai/sdk/v2` client types are carried as JSON shapes.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::provider_opencode::server_open_code_runtime::{
    OpenCodeHealth, OpenCodeRuntimeError, decode_open_code_health, open_code_runtime_error_detail,
};
use crate::provider_opencode::server_open_code_runtime_environment::{
    ProcessEnv, resolve_provider_probe_timeout_ms,
};
/// `parseGenericCliVersion` (`snapshotProbe` lines 191–195), carried locally
/// like slice 5 until the version-probe port merges.
pub fn parse_generic_cli_version(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let at_boundary = index == 0
            || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_');
        if at_boundary {
            let mut start = index;
            if matches!(bytes.get(start), Some(b'v' | b'V')) {
                start += 1;
            }
            if let Some(end) = match_semver_at(bytes, start) {
                return Some(output[start..end].to_string());
            }
        }
        index += 1;
    }
    None
}

fn match_semver_at(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    for segment in 0..3 {
        let digits_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == digits_start {
            return None;
        }
        if segment < 2 {
            if bytes.get(index) != Some(&b'.') {
                return None;
            }
            index += 1;
        }
    }
    let next_is_word =
        index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_');
    if next_is_word {
        return None;
    }
    Some(index)
}

/// `OPENCODE_HEALTH_TIMEOUT_MS` timeout gate for `verifyOpenCodeServerVersion`
/// (lines 174–180): the env override may extend the 5 s default.
pub const OPENCODE_HEALTH_TIMEOUT_MS: u64 = 5_000;
/// `readOpenCodeCatalogModel` catalog read timeout (line 291).
pub const CATALOG_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// `OpenCodeCommandResult` (lines 207–211).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeCommandResult {
    pub stdout: String,
    pub stderr: String,
    pub code: i64,
}

/// `OpenCodeInventory` (lines 213–218): provider list + agents + skills +
/// optional slash commands, all SDK-shaped JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCodeInventory {
    pub provider_list: Value,
    pub agents: Vec<Value>,
    pub skills: Vec<Value>,
    pub commands: Option<Vec<OpenCodeSlashCommand>>,
}

/// `OpenCodeSlashCommand` (line 220): `Pick<Command, "name"|"description"|"source"|"hints">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeSlashCommand {
    pub name: String,
    pub description: Option<String>,
    pub source: Option<String>,
    pub hints: Vec<String>,
    pub hint_count: usize,
}

/// SDK call slice (`runOpenCodeSdk` operation): name → data JSON or error detail.
pub type SdkCallFn = Arc<
    dyn Fn(
            &'static str,
            Option<Value>,
        ) -> Pin<Box<dyn Future<Output = Result<Value, OpenCodeRuntimeError>> + Send>>
        + Send
        + Sync,
>;

fn runtime_error(operation: &str, detail: String) -> OpenCodeRuntimeError {
    OpenCodeRuntimeError::new(operation, detail)
}

/// `verifyOpenCodeServerVersion` (lines 170–205): null (timeout) → timeout
/// detail; decode failure → invalid-health detail; bad semver → invalid-version.
pub fn verify_health_response(
    health_option: Option<&Value>,
    timeout_ms: u64,
) -> Result<String, OpenCodeRuntimeError> {
    let _ = timeout_ms;
    let Some(data) = health_option else {
        return Err(runtime_error(
            "global.health",
            "Timed out while checking the OpenCode server version.".to_string(),
        ));
    };
    let health: OpenCodeHealth = decode_open_code_health(data).map_err(|cause| {
        OpenCodeRuntimeError::with_cause(
            "global.health",
            "OpenCode server returned an invalid health response.".to_string(),
            cause.to_string(),
        )
    })?;
    if parse_generic_cli_version(&health.version).is_none() {
        return Err(runtime_error(
            "global.health",
            "OpenCode server returned an invalid version.".to_string(),
        ));
    }
    Ok(health.version)
}

/// `verifyOpenCodeServerVersion` async core (lines 170–205).
pub async fn verify_open_code_server_version(
    health_call: &SdkCallFn,
    environment: Option<&ProcessEnv>,
) -> Result<String, OpenCodeRuntimeError> {
    let timeout_ms =
        resolve_provider_probe_timeout_ms("opencode", OPENCODE_HEALTH_TIMEOUT_MS, environment);
    let future = health_call("global.health", None);
    let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), future).await;
    let data = match outcome {
        Err(_elapsed) => {
            return Err(runtime_error(
                "global.health",
                "Timed out while checking the OpenCode server version.".to_string(),
            ));
        }
        Ok(Err(error)) => return Err(error),
        Ok(Ok(data)) => data,
    };
    verify_health_response(Some(&data), timeout_ms)
}

/// `loadOpenCodeProviders` (lines 234–248): empty data is an error.
pub async fn load_open_code_providers(call: &SdkCallFn) -> Result<Value, OpenCodeRuntimeError> {
    let data = call("provider.list", None).await?;
    if data.get("data").is_none_or(|value| value.is_null()) {
        return Err(runtime_error(
            "provider.list",
            "OpenCode provider list was empty.".to_string(),
        ));
    }
    Ok(data["data"].clone())
}

/// `loadOpenCodeAgents` (lines 250–253): missing data defaults to empty.
pub async fn load_open_code_agents(call: &SdkCallFn) -> Result<Vec<Value>, OpenCodeRuntimeError> {
    let data = call("app.agents", None).await?;
    Ok(match data.get("data") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    })
}

/// `loadOpenCodeCommands` (lines 222–232): maps name/description/source/hints.
pub async fn load_open_code_commands(
    call: &SdkCallFn,
) -> Result<Vec<OpenCodeSlashCommand>, OpenCodeRuntimeError> {
    let data = call("command.list", None).await?;
    let items = match data.get("data") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    Ok(items
        .iter()
        .map(|command| {
            let hints = match command.get("hints") {
                Some(Value::Array(values)) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            };
            OpenCodeSlashCommand {
                name: command
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                description: command
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                source: command
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                hint_count: hints.len(),
                hints,
            }
        })
        .collect())
}

/// `loadOpenCodeProviderCatalog` (lines 256–262): providers + agents concurrently.
pub async fn load_open_code_provider_catalog(
    providers_call: &SdkCallFn,
    agents_call: &SdkCallFn,
) -> Result<(Value, Vec<Value>), OpenCodeRuntimeError> {
    let (providers, agents) = tokio::join!(
        load_open_code_providers(providers_call),
        load_open_code_agents(agents_call)
    );
    Ok((providers?, agents?))
}

/// `loadOpenCodeSkills` (lines 873–880): name/description/location mapping.
pub async fn load_open_code_skills(call: &SdkCallFn) -> Result<Vec<Value>, OpenCodeRuntimeError> {
    let data = call("app.skills", None).await?;
    let items = match data.get("data") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    Ok(items
        .iter()
        .map(|skill| {
            let mut entry = serde_json::json!({
                "name": skill.get("name").and_then(Value::as_str).unwrap_or(""),
            });
            if let Some(description) = skill.get("description").and_then(Value::as_str) {
                entry["description"] = serde_json::json!(description);
            }
            entry["location"] = skill.get("location").cloned().unwrap_or(Value::Null);
            entry
        })
        .collect())
}

/// `OpenCodeCatalogModel` (lines 269–272) with context window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeCatalogModel {
    pub variants: HashSet<String>,
    pub context_window: Option<i64>,
}

/// `OpenCodeVariantCache` (line 274): key `providerID/modelID`.
pub type OpenCodeVariantCache = HashMap<String, Option<OpenCodeCatalogModel>>;

/// `readOpenCodeCatalogModel` catalog-find core (lines 296–301): variants from
/// the model map keys; context window prefers `limit.input` over `limit.context`.
pub fn catalog_model_from_provider_list(
    data: &Value,
    provider_id: &str,
    model_id: &str,
) -> Option<OpenCodeCatalogModel> {
    let providers = data.get("data")?.get("all")?.as_array()?;
    let provider = providers
        .iter()
        .find(|provider| provider.get("id").and_then(Value::as_str) == Some(provider_id))?;
    let catalog_model = provider.get("models")?.get(model_id)?;
    let variants: HashSet<String> = catalog_model
        .get("variants")
        .and_then(Value::as_object)
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    let limit = catalog_model.get("limit");
    let context_window = limit
        .and_then(|limit| limit.get("input"))
        .and_then(Value::as_i64)
        .or_else(|| {
            limit
                .and_then(|limit| limit.get("context"))
                .and_then(Value::as_i64)
        });
    Some(OpenCodeCatalogModel {
        variants,
        context_window,
    })
}

/// `readOpenCodeCatalogModel` async core (lines 277–305): cache hits return
/// immediately; failed reads return `None` and are not cached; successful
/// reads keep only the requested model's entry.
pub async fn read_open_code_catalog_model(
    call: &SdkCallFn,
    cache: Option<&mut OpenCodeVariantCache>,
    provider_id: &str,
    model_id: &str,
) -> Option<OpenCodeCatalogModel> {
    let key = format!("{provider_id}/{model_id}");
    if let Some(cache) = cache.as_ref()
        && let Some(cached) = cache.get(&key)
    {
        return cached.clone();
    }
    let future = call("provider.list", None);
    let response = match tokio::time::timeout(CATALOG_READ_TIMEOUT, future).await {
        Ok(Ok(data)) => Some(data),
        _ => None,
    };
    // `if (response?.data === undefined) return undefined` before the cache set:
    // failed/timed-out reads are never cached.
    let Some(data) = &response else {
        return None;
    };
    let entry = catalog_model_from_provider_list(data, provider_id, model_id);
    if let Some(cache) = cache {
        cache.insert(key, entry.clone());
    }
    entry
}

/// `OpenCodeInventory` assembly (lines 213–218, 882–895): catalog + inventory
/// reads combined; commands load optionally (errors degrade to `None`).
pub async fn load_open_code_inventory(
    providers_call: &SdkCallFn,
    agents_call: &SdkCallFn,
    skills_call: &SdkCallFn,
    commands_call: Option<&SdkCallFn>,
) -> Result<OpenCodeInventory, OpenCodeRuntimeError> {
    let (provider_list, agents, skills) = tokio::join!(
        load_open_code_providers(providers_call),
        load_open_code_agents(agents_call),
        load_open_code_skills(skills_call),
    );
    let commands = match commands_call {
        Some(call) => load_open_code_commands(call).await.ok(),
        None => None,
    };
    Ok(OpenCodeInventory {
        provider_list: provider_list?,
        agents: agents?,
        skills: skills?,
        commands,
    })
}

/// Re-export for callers building error details from SDK failures.
pub fn sdk_error_detail(cause: &Value) -> String {
    open_code_runtime_error_detail(cause)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn call_ok(data: Value) -> SdkCallFn {
        Arc::new(move |_op, _arg| {
            let data = data.clone();
            Box::pin(async move { Ok(data) })
        })
    }

    fn call_err(detail: &str) -> SdkCallFn {
        let detail = detail.to_string();
        Arc::new(move |op, _arg| {
            let detail = detail.clone();
            Box::pin(async move { Err(OpenCodeRuntimeError::new(op, detail)) })
        })
    }

    // TS: verifyOpenCodeServerVersion branches (lines 170-205).
    #[test]
    fn verify_health_branches() {
        let healthy = json!({"healthy": true, "version": "1.2.3"});
        assert_eq!(
            verify_health_response(Some(&healthy), 5_000).expect("ok"),
            "1.2.3"
        );
        let timed_out = verify_health_response(None, 5_000).expect_err("timeout");
        assert_eq!(timed_out.operation, "global.health");
        assert_eq!(
            timed_out.detail,
            "Timed out while checking the OpenCode server version."
        );
        let invalid_shape = verify_health_response(Some(&json!({"healthy": false})), 5_000)
            .expect_err("invalid health");
        assert_eq!(
            invalid_shape.detail,
            "OpenCode server returned an invalid health response."
        );
        let bad_version = json!({"healthy": true, "version": "dev"});
        let invalid_version =
            verify_health_response(Some(&bad_version), 5_000).expect_err("bad version");
        assert_eq!(
            invalid_version.detail,
            "OpenCode server returned an invalid version."
        );
    }

    // TS: loadOpenCodeProviders empty-data error (lines 234-248).
    #[tokio::test]
    async fn providers_empty_data_errors() {
        let empty = load_open_code_providers(&call_ok(json!({})))
            .await
            .expect_err("empty");
        assert_eq!(empty.detail, "OpenCode provider list was empty.");
        let ok = load_open_code_providers(&call_ok(json!({"data": {"all": []}})))
            .await
            .expect("ok");
        assert_eq!(ok["all"], json!([]));
    }

    // TS: loadOpenCodeCommands mapping (lines 222-232).
    #[tokio::test]
    async fn commands_mapping() {
        let data = json!({"data": [
            {"name": "init", "description": "d", "source": "builtin", "hints": ["a", 1, "b"]},
            {"name": "bare"},
        ]});
        let commands = load_open_code_commands(&call_ok(data))
            .await
            .expect("commands");
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].description.as_deref(), Some("d"));
        assert_eq!(commands[0].source.as_deref(), Some("builtin"));
        assert_eq!(commands[0].hints, ["a", "b"]);
        assert_eq!(commands[1].description, None);
        assert!(commands[1].hints.is_empty());
    }

    // TS: catalog model find + context window preference (lines 296-301).
    #[test]
    fn catalog_model_lookup() {
        let data = json!({"data": {"all": [
            {"id": "openai", "models": {
                "gpt-5": {"variants": {"low": {}, "high": {}}, "limit": {"input": 200_000, "context": 400_000}},
                "gpt-4": {"variants": {}, "limit": {"context": 128_000}},
            }},
            {"id": "anthropic", "models": {}},
        ]}});
        let entry = catalog_model_from_provider_list(&data, "openai", "gpt-5").expect("entry");
        assert_eq!(entry.variants.len(), 2);
        assert!(entry.variants.contains("low"));
        assert_eq!(
            entry.context_window,
            Some(200_000),
            "input preferred over context"
        );
        let fallback = catalog_model_from_provider_list(&data, "openai", "gpt-4").expect("entry");
        assert_eq!(fallback.context_window, Some(128_000));
        assert!(catalog_model_from_provider_list(&data, "openai", "missing").is_none());
        assert!(catalog_model_from_provider_list(&data, "missing", "gpt-5").is_none());
    }

    // TS: readOpenCodeCatalogModel caching (lines 277-305).
    #[tokio::test]
    async fn catalog_model_cached_and_failures_not_cached() {
        let calls = Arc::new(AtomicUsize::new(0));
        let captured = Arc::clone(&calls);
        let call: SdkCallFn = Arc::new(move |_op, _arg| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"data": {"all": [
                    {"id": "openai", "models": {"gpt-5": {"variants": {"low": {}}, "limit": {"input": 10}}}}
                ]}}))
            })
        });
        let mut cache: OpenCodeVariantCache = HashMap::new();
        let first = read_open_code_catalog_model(&call, Some(&mut cache), "openai", "gpt-5").await;
        assert!(first.is_some());
        let second = read_open_code_catalog_model(&call, Some(&mut cache), "openai", "gpt-5").await;
        assert_eq!(second, first);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "second read served from cache"
        );

        // Failed reads are not cached (retry hits the SDK again).
        let failing = call_err("down");
        let mut cache: OpenCodeVariantCache = HashMap::new();
        assert!(
            read_open_code_catalog_model(&failing, Some(&mut cache), "openai", "gpt-5")
                .await
                .is_none()
        );
        assert!(!cache.contains_key("openai/gpt-5"));
    }

    // TS: loadOpenCodeInventory assembly (lines 882-895).
    #[tokio::test]
    async fn inventory_assembly_degrades_commands() {
        let providers = call_ok(json!({"data": {"all": []}}));
        let agents = call_ok(json!({"data": [{"name": "build"}]}));
        let skills = call_ok(json!({"data": [{"name": "s1", "location": "/s1"}]}));
        let commands = call_err("nope");
        let inventory = load_open_code_inventory(&providers, &agents, &skills, Some(&commands))
            .await
            .expect("inventory");
        assert_eq!(inventory.agents.len(), 1);
        assert_eq!(inventory.skills.len(), 1);
        assert_eq!(inventory.commands, None, "failed command load degrades");
        let with_commands = load_open_code_inventory(
            &providers,
            &agents,
            &skills,
            Some(&call_ok(json!({"data": [{"name": "init"}]}))),
        )
        .await
        .expect("inventory");
        assert_eq!(with_commands.commands.expect("commands").len(), 1);
    }
}
