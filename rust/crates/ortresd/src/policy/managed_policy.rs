#![allow(dead_code)]

//! `fromDocument` and `summarizeLimits` from `apps/server/src/policy/ManagedPolicy.ts`, for the
//! summary clients are told. `makeManagedSettings` and `makeManagedProviders` are not in Rust, so
//! what they lock is passed in; Node still loads and enforces the policy file.

use serde_json::{Map, Value, json};

use crate::policy::managed_limits::{PolicyDocument, allows_connect};

/// What the two unported builders say a policy locks.
#[derive(Debug, Clone, Default)]
pub struct LockedByPolicy {
    /// `settings.lockedPaths`.
    pub settings: Vec<String>,
    /// `providers.lockedInstanceFields`, by driver.
    pub instance_fields: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManagedPolicy {
    /// Where the policy is read from, whether or not a file exists there.
    pub path: String,
    /// The decoded `ManagedPolicyDocument`.
    pub document: Option<Value>,
    /// `ManagedPolicySummary`: what clients are told; absent when no policy applies.
    pub summary: Option<Value>,
}

// Copies only what clients may see; other limits can carry values that stay on the server.
fn summarize_limits(
    limits: &Map<String, Value>,
    connect: bool,
    locked_instance_fields: &Map<String, Value>,
) -> Value {
    let mut summary = Map::new();
    let mut copy = |key: &str, value: Option<&Value>| {
        if let Some(value) = value {
            summary.insert(key.to_owned(), value.clone());
        }
    };
    copy("maxRuntimeMode", limits.get("maxRuntimeMode"));
    copy("clients", limits.get("clients"));
    let off = Value::Bool(false);
    copy("connect", (!connect).then_some(&off));
    for key in [
        "webhookTasks",
        "browserCookieImport",
        "previewTunnel",
        "worktreeLayoutCommands",
    ] {
        copy(key, limits.get(key));
    }
    let mut providers = Map::new();
    if let Some(allowed) = limits
        .get("providers")
        .and_then(|providers| providers.get("allowedDrivers"))
    {
        providers.insert("allowedDrivers".to_owned(), allowed.clone());
    }
    if !locked_instance_fields.is_empty() {
        providers.insert(
            "lockedInstanceFields".to_owned(),
            Value::Object(locked_instance_fields.clone()),
        );
    }
    if !providers.is_empty() {
        summary.insert("providers".to_owned(), Value::Object(providers));
    }
    if let Some(updates) = limits.get("updates") {
        let mut visible = Map::new();
        for key in ["mode", "allowNightly"] {
            if let Some(value) = updates.get(key) {
                visible.insert(key.to_owned(), value.clone());
            }
        }
        summary.insert("updates".to_owned(), Value::Object(visible));
    }
    Value::Object(summary)
}

/// `fromDocument`. Fails when the document's limits do not decode.
pub fn from_document(
    path: &str,
    document: Option<Value>,
    locked: LockedByPolicy,
) -> Result<ManagedPolicy, serde_json::Error> {
    let Some(document) = document else {
        return Ok(ManagedPolicy {
            path: path.to_owned(),
            document: None,
            summary: None,
        });
    };
    let read = PolicyDocument {
        document: Some(serde_json::from_value(document.clone())?),
    };
    let mut summary = Map::new();
    summary.insert(
        "organization".to_owned(),
        json!(document.get("organization")),
    );
    if let Some(support_url) = document.get("supportUrl") {
        summary.insert("supportUrl".to_owned(), support_url.clone());
    }
    summary.insert("lockedSettings".to_owned(), json!(locked.settings));
    if let Some(limits) = document.get("limits").and_then(Value::as_object) {
        summary.insert(
            "limits".to_owned(),
            summarize_limits(limits, allows_connect(&read), &locked.instance_fields),
        );
    }
    Ok(ManagedPolicy {
        path: path.to_owned(),
        document: Some(document),
        summary: Some(Value::Object(summary)),
    })
}
