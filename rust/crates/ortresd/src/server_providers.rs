//! The provider lists of `server.refreshProviders`, as
//! apps/server/src/ws.ts and packages/shared/src/usageLimits.ts compose them from the providers
//! that Node runs (OrtresdProviderList.ts).

use std::collections::{HashMap, HashSet};

use ortres_shared::js_json;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const USAGE_LIMITS: &str = "usage-limits";

/// What Node told of its providers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProviderList {
    pub providers: Vec<Value>,
    /// Of each provider that can scan a cwd, the digest of its machine catalog without and with
    /// the usage limits command.
    catalogs: HashMap<String, [String; 2]>,
}

impl ProviderList {
    pub fn read(value: &mut Value) -> Option<Self> {
        let Value::Array(providers) = value.get_mut("providers")?.take() else {
            return None;
        };
        let catalogs = serde_json::from_value(value.get_mut("catalogs")?.take()).ok()?;
        Some(Self {
            providers,
            catalogs,
        })
    }

    fn catalog(&self, provider: &Value) -> Option<&[String; 2]> {
        self.catalogs.get(provider["instanceId"].as_str()?)
    }
}

/// Whether `/usage-limits` is offered for a provider (`withUsageLimitsCommands`).
#[derive(PartialEq)]
pub struct UsageLimits {
    drivers: HashSet<String>,
    unreadable_source: bool,
}

fn accounts(source: &Value) -> &[Value] {
    source["accounts"].as_array().map_or(&[], Vec::as_slice)
}

fn is_unreadable(source: &Value) -> bool {
    source.get("error").is_some() && accounts(source).is_empty()
}

fn has_limits(provider: &Value) -> bool {
    provider["enabled"] == true
        && provider["installed"] == true
        && provider["availability"] != "unavailable"
        && provider.get("usageLimits").is_some()
}

impl UsageLimits {
    pub fn new(providers: &[Value], sources: &[Value]) -> Self {
        let own = providers.iter().filter(|provider| has_limits(provider));
        let drivers = own
            .chain(sources.iter().flat_map(accounts))
            .filter_map(|holder| holder["driver"].as_str().map(str::to_owned));
        Self {
            drivers: drivers.collect(),
            unreadable_source: sources.iter().any(is_unreadable),
        }
    }

    /// What the sources alone cover, which `sameUsageLimitCommandCoverage` compares.
    pub fn of_sources(sources: &[Value]) -> Self {
        Self::new(&[], sources)
    }

    pub fn covers(&self, provider: &Value) -> bool {
        self.unreadable_source
            || provider["driver"]
                .as_str()
                .is_some_and(|driver| self.drivers.contains(driver))
    }
}

fn add_command(holder: &mut Value) {
    if let Some(Value::Array(commands)) = holder.get_mut("slashCommands") {
        commands.retain(|command| command["name"] != USAGE_LIMITS);
        commands.push(json!({
            "name": USAGE_LIMITS,
            "description": "Show this provider's usage limits",
        }));
    }
}

/// `withUsageLimitsCommand`.
pub fn with_usage_limits_command(mut provider: Value) -> Value {
    add_command(&mut provider);
    if let Some(Value::Array(snapshots)) = provider.get_mut("workspaceSnapshots") {
        snapshots.iter_mut().for_each(add_command);
    }
    provider
}

/// `machineCatalogDigest`.
pub fn catalog_digest(provider: &Value) -> String {
    let catalog = json!([provider["slashCommands"], provider["skills"]]);
    // Only a number that JSON cannot hold does not print, and a catalog has none.
    let text = js_json::stringify(&catalog).unwrap_or_default();
    let digest = Sha256::digest(text.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `machineCatalogNames`.
pub fn catalog_names(provider: &Value) -> (Value, Value) {
    let entries = |key: &str| provider[key].as_array().cloned().unwrap_or_default();
    let commands = entries("slashCommands")
        .iter()
        .map(|command| json!({ "name": command["name"] }))
        .collect();
    let mut skills = entries("skills");
    for skill in skills.iter_mut().filter_map(Value::as_object_mut) {
        skill.shift_remove("description");
        skill.shift_remove("shortDescription");
    }
    (commands, Value::Array(skills))
}

/// `withUsageLimitsCommands` where it is asked for, then `withoutWorkspaceSnapshots`.
pub fn compose(list: &ProviderList, sources: &[Value], usage_limits_command: bool) -> Vec<Value> {
    let limits = usage_limits_command.then(|| UsageLimits::new(&list.providers, sources));
    let compose_one = |provider: &Value| {
        let mut composed = provider.clone();
        if limits
            .as_ref()
            .is_some_and(|limits| limits.covers(provider))
        {
            composed = with_usage_limits_command(composed);
        }
        if let Some(fields) = composed.as_object_mut() {
            fields.shift_remove("workspaceSnapshots");
        }
        composed
    };
    list.providers.iter().map(compose_one).collect()
}

/// The answer for one cwd of `server.refreshProviders`: only the snapshot of that cwd, and with
/// `machine_catalog` the names and the digest of the machine catalog.
pub fn compose_for_cwd(
    list: &ProviderList,
    sources: &[Value],
    (instance_id, cwd): (&str, &str),
    usage_limits_command: bool,
    machine_catalog: bool,
) -> Vec<Value> {
    let limits = usage_limits_command.then(|| UsageLimits::new(&list.providers, sources));
    let compose_one = |provider: &Value| {
        let offered = limits
            .as_ref()
            .is_some_and(|limits| limits.covers(provider));
        let mut composed = provider.clone();
        if offered {
            composed = with_usage_limits_command(composed);
        }
        let digests = list.catalog(provider);
        composed["workspaceSnapshots"] = workspace_snapshots(&composed, cwd, digests.is_some());
        composed["models"] = json!([]);
        let names = digests.filter(|_| machine_catalog).map(|digests| {
            composed["catalogDigest"] = json!(digests[usize::from(offered)]);
            catalog_names(&composed)
        });
        let (commands, skills) = names.unwrap_or_else(|| (json!([]), json!([])));
        composed["slashCommands"] = commands;
        composed["skills"] = skills;
        composed
    };
    let asked = list.providers.iter();
    asked
        .filter(|provider| provider["instanceId"] == instance_id)
        .map(compose_one)
        .collect()
}

/// `workspaceSnapshotOrCatalog`.
fn workspace_snapshots(provider: &Value, cwd: &str, catalog_on_demand: bool) -> Value {
    let snapshots = provider["workspaceSnapshots"].as_array();
    let snapshots: Vec<Value> = snapshots
        .into_iter()
        .flatten()
        .filter(|snapshot| snapshot["cwd"] == cwd)
        .cloned()
        .collect();
    if !snapshots.is_empty() || !catalog_on_demand {
        return Value::Array(snapshots);
    }
    json!([{
        "cwd": cwd,
        "checkedAt": provider["checkedAt"],
        "slashCommands": provider["slashCommands"],
        "slashCommandsPending": true,
        "skills": provider["skills"],
    }])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn list() -> ProviderList {
        let provider = |id: &str, driver: &str| {
            json!({
                "instanceId": id, "driver": driver, "enabled": true, "installed": true,
                "checkedAt": "2026-01-01T00:00:00.000Z",
                "models": [{ "slug": "m" }],
                "slashCommands": [{ "name": "init", "description": "Start" }],
                "skills": [{ "name": "s", "path": "/s", "description": "d", "shortDescription": "e" }],
                "workspaceSnapshots": [{ "cwd": "/w", "slashCommands": [], "skills": [] }],
            })
        };
        ProviderList::read(&mut json!({
            "providers": [provider("codex", "codex"), provider("claude", "claudeAgent")],
            "catalogs": { "claude": ["plain", "limits"] },
        }))
        .unwrap()
    }

    fn source(value: &Value) -> Vec<Value> {
        vec![value.clone()]
    }

    #[test]
    fn offers_the_usage_limits_command_where_limits_are_known() {
        let offered = |list: &ProviderList, sources: &[Value]| -> Vec<bool> {
            let has = |holder: &Value| holder["slashCommands"].to_string().contains(USAGE_LIMITS);
            compose(list, sources, true)
                .iter()
                .map(|provider| {
                    assert_eq!(provider.get("workspaceSnapshots"), None);
                    has(provider)
                })
                .collect()
        };
        assert_eq!(offered(&list(), &[]), [false, false]);
        let codex = json!({ "accounts": [{ "driver": "codex" }] });
        assert_eq!(offered(&list(), &source(&codex)), [true, false]);
        let unreadable = json!({ "accounts": [], "error": "down" });
        assert_eq!(offered(&list(), &source(&unreadable)), [true, true]);
        let mut own = list();
        own.providers[1]["usageLimits"] = json!({});
        assert_eq!(offered(&own, &[]), [false, true]);
        own.providers[1]["availability"] = json!("unavailable");
        assert_eq!(offered(&own, &[]), [false, false]);
    }

    #[test]
    fn answers_for_one_cwd_with_its_snapshot_or_the_pending_catalog() {
        let found = compose_for_cwd(&list(), &[], ("claude", "/w"), false, false);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["models"], json!([]));
        assert_eq!(found[0]["skills"], json!([]));
        assert_eq!(
            found[0]["workspaceSnapshots"],
            list().providers[1]["workspaceSnapshots"]
        );
        let claude = source(&json!({ "accounts": [{ "driver": "claudeAgent" }] }));
        let offered = compose_for_cwd(&list(), &claude, ("claude", "/w"), true, true);
        assert_eq!(offered[0]["catalogDigest"], json!("limits"));
        assert_eq!(
            offered[0]["workspaceSnapshots"][0]["slashCommands"][0]["name"],
            json!(USAGE_LIMITS)
        );
        assert_eq!(offered[0]["skills"], json!([{ "name": "s", "path": "/s" }]));
        let pending = compose_for_cwd(&list(), &[], ("claude", "/other"), false, true);
        assert_eq!(pending[0]["catalogDigest"], json!("plain"));
        assert_eq!(pending[0]["slashCommands"], json!([{ "name": "init" }]));
        let snapshot = &pending[0]["workspaceSnapshots"][0];
        assert_eq!(snapshot["slashCommandsPending"], json!(true));
        assert_eq!(snapshot["skills"], list().providers[1]["skills"]);
        // Codex cannot scan a cwd, so a failed scan leaves nothing to show.
        let none = compose_for_cwd(&list(), &[], ("codex", "/other"), false, true);
        assert_eq!(none[0]["workspaceSnapshots"], json!([]));
        assert_eq!(none[0].get("catalogDigest"), None);
    }
}
