//! The provider lists of `subscribeServerConfig` and `server.refreshProviders`, as
//! apps/server/src/ws.ts and packages/shared/src/usageLimits.ts compose them from the providers
//! that Node runs (OrtresdProviderList.ts).

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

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
struct UsageLimits {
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
    fn new(providers: &[Value], sources: &[Value]) -> Self {
        let own = providers.iter().filter(|provider| has_limits(provider));
        let drivers = own
            .chain(sources.iter().flat_map(accounts))
            .filter_map(|holder| holder["driver"].as_str().map(str::to_owned));
        Self {
            drivers: drivers.collect(),
            unreadable_source: sources.iter().any(is_unreadable),
        }
    }

    fn covers(&self, provider: &Value) -> bool {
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
fn with_usage_limits_command(mut provider: Value) -> Value {
    add_command(&mut provider);
    if let Some(Value::Array(snapshots)) = provider.get_mut("workspaceSnapshots") {
        snapshots.iter_mut().for_each(add_command);
    }
    provider
}

/// `sameUsageLimitCommandCoverage` compares these.
pub fn command_coverage(sources: &[Value]) -> HashSet<String> {
    sources
        .iter()
        .flat_map(|source| {
            if is_unreadable(source) {
                return vec!["*".to_owned()];
            }
            let drivers = accounts(source).iter();
            drivers
                .filter_map(|account| account["driver"].as_str().map(str::to_owned))
                .collect()
        })
        .collect()
}

/// `machineCatalogNames`.
fn catalog_names(provider: &Value) -> (Value, Value) {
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Composition {
    pub usage_limits_command: bool,
    pub workspace_snapshots_on_demand: bool,
    pub catalog_digests: bool,
}

/// `withUsageLimitsCommands`, then `withoutWorkspaceSnapshots`, each where it is asked for.
pub fn compose(list: &ProviderList, sources: &[Value], wanted: Composition) -> Vec<Value> {
    let limits = wanted
        .usage_limits_command
        .then(|| UsageLimits::new(&list.providers, sources));
    let compose_one = |provider: &Value| {
        let offered = limits
            .as_ref()
            .is_some_and(|limits| limits.covers(provider));
        let mut composed = provider.clone();
        if offered {
            composed = with_usage_limits_command(composed);
        }
        if !wanted.workspace_snapshots_on_demand {
            return composed;
        }
        if let Some(fields) = composed.as_object_mut() {
            fields.shift_remove("workspaceSnapshots");
        }
        let Some(digests) = list.catalog(provider) else {
            return composed;
        };
        if wanted.catalog_digests {
            composed["slashCommands"] = json!([]);
            composed["skills"] = json!([]);
            composed["catalogDigest"] = json!(digests[usize::from(offered)]);
        } else {
            let (commands, skills) = catalog_names(&composed);
            composed["slashCommands"] = commands;
            composed["skills"] = skills;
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

/// `serverProviderDeltas`.
pub fn deltas(previous: &[Value], next: &[Value]) -> Vec<Value> {
    let held: HashMap<_, _> = previous
        .iter()
        .filter_map(|provider| Some((provider["instanceId"].as_str()?, provider)))
        .collect();
    let delta = |provider: &Value| {
        let base = provider["instanceId"].as_str().and_then(|id| held.get(id));
        let (Some(base), Some(fields)) = (base, provider.as_object()) else {
            return provider.clone();
        };
        let changed = |key: &str, value: &Value| {
            !matches!(key, "models" | "slashCommands" | "skills") || base.get(key) != Some(value)
        };
        let kept = fields.iter().filter(|(key, value)| changed(key, value));
        let kept = kept.map(|(key, value)| (key.clone(), value.clone()));
        Value::Object(kept.collect::<Map<_, _>>())
    };
    next.iter().map(delta).collect()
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
        let wanted = Composition {
            usage_limits_command: true,
            ..Composition::default()
        };
        let offered = |list: &ProviderList, sources: &[Value]| -> Vec<bool> {
            let has = |holder: &Value| holder["slashCommands"].to_string().contains(USAGE_LIMITS);
            compose(list, sources, wanted)
                .iter()
                .map(|provider| {
                    let own = has(provider);
                    assert_eq!(has(&provider["workspaceSnapshots"][0]), own);
                    own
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
        assert_eq!(
            command_coverage(&source(&codex)),
            HashSet::from(["codex".to_owned()])
        );
        assert_eq!(
            command_coverage(&source(&unreadable)),
            HashSet::from(["*".to_owned()])
        );
    }

    #[test]
    fn leaves_out_what_a_client_fetches_for_its_cwd() {
        let mut wanted = Composition {
            usage_limits_command: true,
            workspace_snapshots_on_demand: true,
            catalog_digests: false,
        };
        let claude = source(&json!({ "accounts": [{ "driver": "claudeAgent" }] }));
        let named = compose(&list(), &claude, wanted);
        assert_eq!(named[0].get("workspaceSnapshots"), None);
        assert_eq!(named[0]["skills"], list().providers[0]["skills"]);
        assert_eq!(
            named[1]["slashCommands"],
            json!([{ "name": "init" }, { "name": USAGE_LIMITS }])
        );
        assert_eq!(named[1]["skills"], json!([{ "name": "s", "path": "/s" }]));

        wanted.catalog_digests = true;
        let digests = compose(&list(), &claude, wanted);
        assert_eq!(digests[1]["skills"], json!([]));
        assert_eq!(digests[1]["catalogDigest"], json!("limits"));
        assert_eq!(digests[0].get("catalogDigest"), None);
        assert_eq!(
            compose(&list(), &[], wanted)[1]["catalogDigest"],
            json!("plain")
        );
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

    #[test]
    fn leaves_unchanged_lists_out_of_a_delta() {
        let before = list().providers;
        let mut after = before.clone();
        after[0]["enabled"] = json!(false);
        after[0]["skills"] = json!([]);
        after.push(json!({ "instanceId": "new", "models": [] }));
        let changed = deltas(&before, &after);
        assert_eq!(changed[0]["enabled"], json!(false));
        assert_eq!(changed[0]["skills"], json!([]));
        assert_eq!(changed[0].get("models"), None);
        assert_eq!(changed[1].get("slashCommands"), None);
        assert_eq!(changed[2], after[2]);
    }
}
