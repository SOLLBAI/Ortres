#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/instanceIdentity.ts` (21 lines).
//!
//! Declaration: `withInstanceIdentity`. The contracts/provider-core snapshot
//! types are not generated into `ortres-types` yet, so the fields this helper
//! stamps are modelled locally on a generic draft.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `ProviderSelection`-shaped identity stamped onto a snapshot draft.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WithInstanceIdentityInput {
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    #[serde(rename = "driverKind")]
    pub driver_kind: String,
    #[serde(
        rename = "displayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
    #[serde(
        rename = "accentColor",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub accent_color: Option<String>,
    #[serde(rename = "continuationGroupKey")]
    pub continuation_group_key: String,
}

/// Stamps instance identity onto a provider snapshot draft, mirroring
/// `withInstanceIdentity`: `instanceId`/`driver`/`continuation.groupKey` are
/// always set; `displayName`/`accentColor` only when non-empty.
pub fn with_instance_identity(
    input: &WithInstanceIdentityInput,
    mut snapshot: BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    snapshot.insert(
        "instanceId".to_string(),
        Value::String(input.instance_id.clone()),
    );
    snapshot.insert(
        "driver".to_string(),
        Value::String(input.driver_kind.clone()),
    );
    if let Some(display_name) = &input.display_name
        && !display_name.is_empty()
    {
        snapshot.insert(
            "displayName".to_string(),
            Value::String(display_name.clone()),
        );
    }
    if let Some(accent_color) = &input.accent_color
        && !accent_color.is_empty()
    {
        snapshot.insert(
            "accentColor".to_string(),
            Value::String(accent_color.clone()),
        );
    }
    snapshot.insert(
        "continuation".to_string(),
        serde_json::json!({ "groupKey": input.continuation_group_key }),
    );
    snapshot
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn input(display_name: Option<&str>, accent_color: Option<&str>) -> WithInstanceIdentityInput {
        WithInstanceIdentityInput {
            instance_id: "inst-1".to_string(),
            driver_kind: "codex".to_string(),
            display_name: display_name.map(str::to_string),
            accent_color: accent_color.map(str::to_string),
            continuation_group_key: "group-1".to_string(),
        }
    }

    #[test]
    fn stamps_identity_and_optional_fields() {
        let snapshot = with_instance_identity(
            &input(Some("Codex"), Some("#2563eb")),
            BTreeMap::from([("id".to_string(), Value::String("draft".to_string()))]),
        );
        assert_eq!(snapshot["id"], Value::String("draft".to_string()));
        assert_eq!(snapshot["instanceId"], Value::String("inst-1".to_string()));
        assert_eq!(snapshot["driver"], Value::String("codex".to_string()));
        assert_eq!(snapshot["displayName"], Value::String("Codex".to_string()));
        assert_eq!(
            snapshot["accentColor"],
            Value::String("#2563eb".to_string())
        );
        assert_eq!(
            snapshot["continuation"],
            serde_json::json!({ "groupKey": "group-1" })
        );
    }

    #[test]
    fn omits_empty_optional_fields() {
        let snapshot = with_instance_identity(&input(None, None), BTreeMap::new());
        assert!(!snapshot.contains_key("displayName"));
        assert!(!snapshot.contains_key("accentColor"));
        let snapshot = with_instance_identity(&input(Some(""), Some("")), BTreeMap::new());
        assert!(!snapshot.contains_key("displayName"));
        assert!(!snapshot.contains_key("accentColor"));
    }
}
