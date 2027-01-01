//! `marketplace.list`, ported from `list` in apps/server/src/marketplace/MarketplaceManager.ts.
//! The catalog is code, so Node hands it over already encoded on its listen line; this reads
//! the state file and builds each installation. Anything Node would fail on, or might encode
//! differently, is `None`: the request goes to Node.
pub mod catalog;
pub mod manager;
pub mod stats;

use crate::methods::is_untrimmed;
use ortres_fs::metadata::namespaced_path;
use ortres_fs::read_file::separator;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::io;

const STATE_FILE_NAME: &str = "marketplace-state.json";
/// `MarketplaceCategory` in packages/contracts/src/marketplace.ts.
const CATEGORIES: [&str; 4] = ["integration", "mcp", "skill", "agent-template"];
const SCOPES: [&str; 3] = ["global", "project", "agent"];
const HEALTH: [&str; 6] = [
    "ready",
    "needs-setup",
    "connected",
    "error",
    "disabled",
    "unknown",
];
/// Names a plain object inherits, which `installations[id]` would read through.
const INHERITED: [&str; 12] = [
    "constructor",
    "__proto__",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];

/// What Node's listen line says about the marketplace.
#[derive(Debug, Clone, PartialEq)]
pub struct Marketplace {
    pub library_dir: String,
    /// `MARKETPLACE_CATALOG` as the RPC encodes it, each `installation` null; `None` defers.
    pub catalog: Option<Cow<'static, [Value]>>,
}

/// `MarketplaceListInput`; its `category` is decoded but not used.
pub fn is_valid_input(payload: &Value) -> bool {
    payload.as_object().is_some_and(|payload| {
        payload.get("category").is_none_or(|category| {
            category
                .as_str()
                .is_some_and(|category| CATEGORIES.contains(&category))
        })
    })
}

/// The `MarketplaceSnapshot` Node would send, stamped with `now` (Unix milliseconds).
pub fn answer(marketplace: &Marketplace, now: f64) -> Option<Value> {
    let catalog = marketplace.catalog.as_ref()?;
    let library = &marketplace.library_dir;
    if library.is_empty() || !is_untrimmed(library) || !std::path::Path::new(library).is_absolute()
    {
        return None;
    }
    let state_path = if library.ends_with(['/', '\\']) {
        format!("{library}{STATE_FILE_NAME}")
    } else {
        format!("{library}{}{STATE_FILE_NAME}", separator())
    };
    let installations = read_installations(&state_path)?;
    let items = catalog
        .iter()
        .map(|item| with_installation(item, &installations))
        .collect::<Option<Vec<_>>>()?;
    Some(json!({
        "items": items,
        "libraryPath": library,
        "checkedAt": crate::iso::format(now)?,
    }))
}

/// `readState`: the installations map, empty when the file is missing.
fn read_installations(path: &str) -> Option<Map<String, Value>> {
    let bytes = match std::fs::read(namespaced_path(path)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Map::new()),
        Err(_) => return None,
    };
    let text = String::from_utf8(bytes).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    match parsed.as_object()?.get("installations")? {
        Value::Object(installations) => Some(installations.clone()),
        _ => None,
    }
}

fn with_installation(item: &Value, installations: &Map<String, Value>) -> Option<Value> {
    let mut item = item.as_object()?.clone();
    let id = item.get("id")?.as_str()?;
    if INHERITED.contains(&id) || item.get("installation") != Some(&Value::Null) {
        return None;
    }
    let installation = match installations.get(id) {
        None => Value::Null,
        Some(stored) => to_installation(id, item.get("version")?, stored)?,
    };
    item.insert("installation".into(), installation);
    Some(Value::Object(item))
}

/// `toInstallation`, for a stored record every field of which encodes unchanged.
fn to_installation(id: &str, item_version: &Value, stored: &Value) -> Option<Value> {
    let stored = stored.as_object()?;
    let field = |key: &str| stored.get(key);
    let trimmed = |value: &Value| {
        value
            .as_str()
            .is_some_and(|t| !t.is_empty() && is_untrimmed(t))
    };
    let nullable_trimmed = |key: &str| {
        let value = field(key)?;
        (value.is_null() || trimmed(value)).then(|| value.clone())
    };
    let string = |key: &str| field(key).filter(|value| value.is_string()).cloned();
    let one_of = |key: &str, allowed: &[&str]| {
        field(key)
            .filter(|value| value.as_str().is_some_and(|v| allowed.contains(&v)))
            .cloned()
    };
    let boolean = |value: Option<&Value>| value.filter(|value| value.is_boolean()).cloned();
    let ids = |key: &str| {
        let values = field(key)?.as_array()?;
        values
            .iter()
            .all(trimmed)
            .then(|| Value::Array(values.clone()))
    };
    let tools = field("tools")?
        .as_array()?
        .iter()
        .map(|tool| {
            let tool = tool.as_object()?;
            let name = tool.get("name").filter(|name| trimmed(name))?;
            let description = tool
                .get("description")
                .filter(|description| description.is_null() || trimmed(description))?;
            Some(json!({
                "name": name,
                "description": description,
                "enabled": boolean(tool.get("enabled"))?,
            }))
        })
        .collect::<Option<Vec<_>>>()?;
    let version = nullable_trimmed("version")?;
    let last_checked_at = field("lastCheckedAt").filter(|v| v.is_null() || v.is_string())?;
    Some(json!({
        "itemId": id,
        "version": version,
        "installedAt": string("installedAt")?,
        "updatedAt": string("updatedAt")?,
        "enabled": boolean(field("enabled"))?,
        "scope": one_of("scope", &SCOPES)?,
        "projectIds": ids("projectIds")?,
        "agentIds": ids("agentIds")?,
        "health": one_of("health", &HEALTH)?,
        "healthMessage": nullable_trimmed("healthMessage")?,
        "accountLabel": nullable_trimmed("accountLabel")?,
        "configuredCredentialKeys": ids("configuredCredentialKeys")?,
        "tools": tools,
        "updateAvailable": !item_version.is_null() && &version != item_version,
        "lastCheckedAt": last_checked_at,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const NOW: f64 = 1_765_800_123_456.0;

    fn item(id: &str, version: Value) -> Value {
        json!({ "id": id, "name": "N", "version": version, "tags": [], "installation": null })
    }

    fn stored() -> Value {
        json!({
            "itemId": "mcp:github",
            "version": "1.0.0",
            "installedAt": "2025-01-01T00:00:00.000Z",
            "updatedAt": "2025-01-02T00:00:00.000Z",
            "enabled": true,
            "scope": "project",
            "projectIds": ["p1"],
            "agentIds": [],
            "health": "ready",
            "healthMessage": null,
            "accountLabel": "me",
            "configuredCredentialKeys": ["TOKEN"],
            "tools": [{ "name": "search", "description": null, "enabled": false, "extra": 1 }],
            "lastCheckedAt": null,
            "unknown": 5
        })
    }

    fn setup(state: Option<&str>) -> (tempfile::TempDir, Marketplace) {
        let dir = tempfile::tempdir().expect("tempdir");
        if let Some(state) = state {
            std::fs::write(dir.path().join(STATE_FILE_NAME), state).expect("write");
        }
        let marketplace = Marketplace {
            library_dir: dir.path().to_string_lossy().into_owned(),
            catalog: Some(Cow::Owned(vec![
                item("mcp:github", json!("1.1.0")),
                item("skill:x", Value::Null),
            ])),
        };
        (dir, marketplace)
    }

    fn state_with(installation: Value) -> String {
        json!({ "version": 1, "installations": { "mcp:github": installation } }).to_string()
    }

    #[test]
    fn answers_a_missing_state_file_with_no_installations() {
        let (dir, marketplace) = setup(None);
        let answer = answer(&marketplace, NOW).expect("answer");
        assert_eq!(
            answer,
            json!({
                "items": [item("mcp:github", json!("1.1.0")), item("skill:x", Value::Null)],
                "libraryPath": dir.path().to_string_lossy(),
                "checkedAt": "2025-12-15T12:02:03.456Z",
            })
        );
        let keys: Vec<_> = answer
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["items", "libraryPath", "checkedAt"]);
    }

    #[test]
    fn builds_installations_in_schema_order() {
        let (_dir, marketplace) = setup(Some(&state_with(stored())));
        let answer = answer(&marketplace, NOW).expect("answer");
        let installation = &answer["items"][0]["installation"];
        assert_eq!(
            serde_json::to_string(installation).expect("json"),
            r#"{"itemId":"mcp:github","version":"1.0.0","installedAt":"2025-01-01T00:00:00.000Z","updatedAt":"2025-01-02T00:00:00.000Z","enabled":true,"scope":"project","projectIds":["p1"],"agentIds":[],"health":"ready","healthMessage":null,"accountLabel":"me","configuredCredentialKeys":["TOKEN"],"tools":[{"name":"search","description":null,"enabled":false}],"updateAvailable":true,"lastCheckedAt":null}"#
        );
        let keys: Vec<_> = answer["items"][0]
            .as_object()
            .expect("object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["id", "name", "version", "tags", "installation"]);
        assert_eq!(answer["items"][1]["installation"], Value::Null);
    }

    #[test]
    fn an_update_is_available_only_when_versions_differ() {
        let mut same = stored();
        same["version"] = json!("1.1.0");
        let (_dir, marketplace) = setup(Some(&state_with(same)));
        let answer = answer(&marketplace, NOW).expect("answer");
        assert_eq!(answer["items"][0]["installation"]["updateAvailable"], false);
    }

    #[test]
    fn defers_records_node_would_reject_or_rewrite() {
        let changes: [(&str, Value); 14] = [
            ("version", json!(" 1.0.0")),
            ("version", json!("")),
            ("installedAt", json!(1)),
            ("enabled", json!("true")),
            ("scope", json!("team")),
            ("projectIds", json!("p1")),
            ("projectIds", json!(["p1 "])),
            ("agentIds", json!(null)),
            ("health", json!("ok")),
            ("healthMessage", json!(" ")),
            ("accountLabel", json!(1)),
            ("tools", json!([null])),
            ("tools", json!([{ "name": "a", "enabled": true }])),
            ("lastCheckedAt", json!(false)),
        ];
        for (key, value) in changes {
            let mut record = stored();
            record[key] = value.clone();
            let (_dir, marketplace) = setup(Some(&state_with(record)));
            assert_eq!(answer(&marketplace, NOW), None, "{key}: {value}");
        }
        let mut missing = stored();
        missing.as_object_mut().expect("object").remove("updatedAt");
        let (_dir, marketplace) = setup(Some(&state_with(missing)));
        assert_eq!(answer(&marketplace, NOW), None);
        let (_dir, marketplace) = setup(Some(&state_with(Value::Null)));
        assert_eq!(answer(&marketplace, NOW), None);
    }

    #[test]
    fn defers_state_files_node_would_fail_on() {
        for state in [
            "",
            "{",
            "[]",
            "null",
            r#"{"version":1}"#,
            r#"{"installations":[]}"#,
            "\u{feff}{\"installations\":{}}",
            r#"{"installations":{},"x":"\ud800"}"#,
            r#"{"installations":{},"x":1e400}"#,
        ] {
            let (_dir, marketplace) = setup(Some(state));
            assert_eq!(answer(&marketplace, NOW), None, "{state}");
        }
        let (dir, marketplace) = setup(None);
        std::fs::write(dir.path().join(STATE_FILE_NAME), [0xff, b'{', b'}']).expect("write");
        assert_eq!(answer(&marketplace, NOW), None);
    }

    #[test]
    fn ignores_installations_outside_the_catalog() {
        let state = r#"{"installations":{"mcp:other":null,"__proto__":{}}}"#;
        let (_dir, marketplace) = setup(Some(state));
        let answer = answer(&marketplace, NOW).expect("answer");
        assert_eq!(answer["items"][0]["installation"], Value::Null);
    }

    #[test]
    fn defers_without_a_catalog_or_a_usable_library() {
        let (_dir, mut marketplace) = setup(None);
        marketplace.catalog = None;
        assert_eq!(answer(&marketplace, NOW), None);
        for library in ["", "relative/library", " /library"] {
            let marketplace = Marketplace {
                library_dir: library.into(),
                catalog: Some(Cow::default()),
            };
            assert_eq!(answer(&marketplace, NOW), None, "{library}");
        }
    }

    #[test]
    fn validates_the_input() {
        assert!(is_valid_input(&json!({})));
        assert!(is_valid_input(&json!({ "category": "mcp" })));
        assert!(is_valid_input(&json!({ "other": 1 })));
        assert!(!is_valid_input(&json!({ "category": null })));
        assert!(!is_valid_input(&json!({ "category": "plugin" })));
        assert!(!is_valid_input(&json!([])));
    }
}
