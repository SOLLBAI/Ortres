#![allow(dead_code)]

//! `apps/server/src/policy/ManagedPolicy.ts`: the administrator's machine-wide policy, read once
//! at startup. A policy this build cannot fully enforce stops the server instead of leaving it
//! looking managed.

use std::sync::{Arc, OnceLock};

use ortres_orchestration::dispatch_mode_limit;
use ortres_shared::js_json::stringify;
use ortres_shared::managed_policy_file::run::{
    ManagedPolicyFileError, PlatformPolicyDeps, managed_policy_path, read_managed_policy,
    read_managed_policy_file,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::managed_settings::RuntimeMode;
use crate::managed_settings::make_managed_settings::{
    ManagedSettings, make_managed_settings, unmanaged_settings,
};
use crate::policy::managed_limits::{PolicyDocument, allows_connect};
use crate::policy::managed_providers::make_managed_providers::make_managed_providers;
use crate::policy::managed_providers::{
    ManagedProviders, known_driver_labels, unmanaged_providers,
};

/// `ManagedPolicy`.
#[derive(Debug, Clone)]
pub struct ManagedPolicy {
    /// Where the policy is read from, whether or not a file exists there.
    pub path: String,
    /// The decoded `ManagedPolicyDocument`.
    pub document: Option<Value>,
    pub settings: ManagedSettings,
    pub providers: ManagedProviders,
    /// `ManagedPolicySummary`: what clients are told; absent when no policy applies.
    pub summary: Option<Value>,
}

/// What `loadedPolicy` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedPolicy {
    pub source: String,
    pub organization: String,
    pub fingerprint: String,
}

/// `loadedPolicy`: what `t3 policy show` compares to tell whether a running server loaded the
/// installed policy.
pub fn loaded_policy(policy: &ManagedPolicy) -> serde_json::Result<Option<LoadedPolicy>> {
    let Some(document) = &policy.document else {
        return Ok(None);
    };
    let digest = hex::encode(Sha256::digest(stringify(document)?));
    Ok(Some(LoadedPolicy {
        source: policy.path.clone(),
        organization: organization(document),
        fingerprint: digest[..12].to_owned(),
    }))
}

fn organization(document: &Value) -> String {
    document["organization"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCapability {
    WebhookTasks,
    PreviewTunnel,
    WorktreeLayoutCommands,
}

static IN_FORCE: OnceLock<Arc<ManagedPolicy>> = OnceLock::new();

/// The policy this server started under; `None` without one, and in every other process.
pub fn in_force() -> Option<&'static Arc<ManagedPolicy>> {
    IN_FORCE.get()
}

/// Once, before anything is served.
pub fn put_in_force(policy: ManagedPolicy) {
    if policy.summary.is_some() {
        // A server starts once in its process.
        let _ = IN_FORCE.set(Arc::new(policy));
    }
}

/// `limits.maxRuntimeMode`, as whichever `RuntimeMode` the caller reads.
pub fn max_runtime_mode<T: serde::de::DeserializeOwned>(policy: &ManagedPolicy) -> Option<T> {
    let mode = policy
        .document
        .as_ref()?
        .pointer("/limits/maxRuntimeMode")?;
    T::deserialize(mode).ok()
}

/// [`max_runtime_mode`] of the policy in force.
pub fn ceiling<T: serde::de::DeserializeOwned>() -> Option<T> {
    in_force().and_then(|policy| max_runtime_mode(policy))
}

/// `McpOAuth.runtimeModeCeiling`: what the screen that approves an agent says of the limit.
pub fn approval_ceiling(policy: &ManagedPolicy) -> Option<Value> {
    let summary = policy.summary.as_ref()?;
    let mode = summary.pointer("/limits/maxRuntimeMode")?;
    Some(json!({ "organization": summary.get("organization")?, "maxRuntimeMode": mode }))
}

/// [`ceiling`] as the orchestrator's dispatch limits read it.
pub fn dispatch_ceiling() -> Option<dispatch_mode_limit::RuntimeMode> {
    let mode = in_force()?
        .document
        .as_ref()?
        .pointer("/limits/maxRuntimeMode")?;
    dispatch_mode_limit::RuntimeMode::parse(mode.as_str()?)
}

/// The limits of `policy` this server does not enforce yet, which keep it from starting.
pub fn unenforced_limits(policy: &ManagedPolicy) -> Vec<String> {
    const ENFORCED: [&str; 3] = ["maxRuntimeMode", "providers", "worktreeLayoutCommands"];
    let limits = (policy.document.as_ref())
        .and_then(|document| document.get("limits"))
        .and_then(Value::as_object);
    (limits.into_iter().flatten())
        // `true` restricts nothing.
        .filter(|(name, value)| !ENFORCED.contains(&name.as_str()) && **value != Value::Bool(true))
        .map(|(name, _)| format!("limits.{name}"))
        .collect()
}

/// `deniedBy`: the organization whose policy switches `capability` off, or `None` when it is
/// allowed. Only an explicit `false` restricts.
pub fn denied_by(policy: &ManagedPolicy, capability: PolicyCapability) -> Option<String> {
    let key = match capability {
        PolicyCapability::WebhookTasks => "webhookTasks",
        PolicyCapability::PreviewTunnel => "previewTunnel",
        PolicyCapability::WorktreeLayoutCommands => "worktreeLayoutCommands",
    };
    let document = policy.document.as_ref()?;
    (document["limits"][key] == false).then(|| organization(document))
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

fn runtime_mode(value: &Value) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| value == mode.as_str())
}

/// `fromDocument`: build the service from a decoded document; fails when the document cannot be
/// enforced.
pub fn from_document(
    path: &str,
    document: Option<Value>,
    platform: &str,
) -> Result<ManagedPolicy, ManagedPolicyFileError> {
    let Some(document) = document else {
        return Ok(ManagedPolicy {
            path: path.to_owned(),
            document: None,
            settings: unmanaged_settings(),
            providers: unmanaged_providers(),
            summary: None,
        });
    };
    let refuse = |reason: String| ManagedPolicyFileError::new(path, reason);
    let read = PolicyDocument {
        document: Some(
            serde_json::from_value(document.clone()).map_err(|error| refuse(error.to_string()))?,
        ),
    };
    let limits = document.get("limits").and_then(Value::as_object);
    let max_runtime_mode =
        match limits.and_then(|limits| limits.get("maxRuntimeMode")) {
            // Read as no ceiling, an unknown mode would lift the restriction it stands for.
            Some(mode) => Some(runtime_mode(mode).ok_or_else(|| {
                refuse(format!("{mode} is not a runtime mode this version knows"))
            })?),
            None => None,
        };
    let no_settings = Map::new();
    let settings = document
        .get("settings")
        .and_then(Value::as_object)
        .unwrap_or(&no_settings);
    let settings = make_managed_settings(settings, max_runtime_mode).map_err(refuse)?;
    // A ceiling alone also shapes providers: their launch configuration becomes the
    // administrator's.
    let providers = match limits.and_then(|limits| limits.get("providers")) {
        None if max_runtime_mode.is_none() => unmanaged_providers(),
        provider_limits => make_managed_providers(
            provider_limits.unwrap_or(&json!({})),
            max_runtime_mode,
            platform,
        )
        .map_err(refuse)?,
    };

    let mut summary = Map::new();
    summary.insert("organization".to_owned(), organization(&document).into());
    if let Some(support_url) = document.get("supportUrl") {
        summary.insert("supportUrl".to_owned(), support_url.clone());
    }
    summary.insert("lockedSettings".to_owned(), json!(settings.locked_paths));
    if let Some(limits) = limits {
        summary.insert(
            "limits".to_owned(),
            summarize_limits(
                limits,
                allows_connect(&read),
                &providers.locked_instance_fields,
            ),
        );
    }
    Ok(ManagedPolicy {
        path: path.to_owned(),
        document: Some(document),
        settings,
        providers,
        summary: Some(Value::Object(summary)),
    })
}

/// `load`: read and validate the policy at `path`; a missing file means no policy.
pub fn load(
    deps: &PlatformPolicyDeps,
    path: &str,
    platform: &str,
) -> Result<ManagedPolicy, ManagedPolicyFileError> {
    from_document(path, read_managed_policy_file(deps, path)?, platform)
}

/// `make`, which `layer` runs at startup. Nothing in ortresd calls it yet: Node enforces the
/// policy. On Windows `deps.read_machine_key` is to be [`windows_registry::read_machine_key`].
pub async fn make(
    deps: &PlatformPolicyDeps,
    platform: &str,
    release_channel: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<ManagedPolicy, ManagedPolicyFileError> {
    // Source builds may read a policy from elsewhere so it can be tried without root. Release
    // builds never do: any override a user can set is a way around the policy.
    let dev_path = if release_channel == "dev" {
        env("ORTRES_DEV_MANAGED_POLICY_PATH")
    } else {
        None
    };
    let policy = if let Some(path) = dev_path {
        load(deps, &path, platform)?
    } else {
        let labels = known_driver_labels();
        let drivers: Vec<&str> = labels.iter().map(|known| known.driver.as_str()).collect();
        match read_managed_policy(deps, platform, &drivers).await? {
            Some(found) => from_document(&found.source, Some(found.document), platform)?,
            None => from_document(&managed_policy_path(platform), None, platform)?,
        }
    };
    if let Some(summary) = &policy.summary {
        tracing::info!(
            path = %policy.path,
            organization = %summary["organization"],
            locked_settings = %summary["lockedSettings"],
            "Managed policy applies."
        );
    }
    Ok(policy)
}

#[cfg(windows)]
#[path = "windows_registry.rs"]
pub mod windows_registry;

#[cfg(test)]
#[path = "managed_policy_tests.rs"]
mod managed_policy_tests;

#[cfg(test)]
#[allow(clippy::expect_used)]
mod approval_tests {
    use super::*;

    #[test]
    fn tells_the_approval_screen_the_ceiling() {
        let document = json!({
            "schemaVersion": 1,
            "organization": "Example Corp",
            "limits": { "maxRuntimeMode": "auto" },
        });
        let policy = from_document("policy.json", Some(document), "linux").expect("a policy");
        assert_eq!(
            approval_ceiling(&policy),
            Some(json!({ "organization": "Example Corp", "maxRuntimeMode": "auto" }))
        );
    }
}
