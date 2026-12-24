#![allow(dead_code)]

//! Port of `packages/provider-kiro/src/server/acpSupport.ts`.

use std::collections::HashMap;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::settings::KiroSettings;
pub use crate::kiro_cli::KIRO_AGENT_CONFIG_ID;
use crate::kiro_cli::kiro_acp_command;
use crate::provider_acp::server_adapter::acp_runtime::AcpRuntimeRef;
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::AcpError;
use crate::server_client_policy::{
    AcpPermissionDisposition, AcpRuntimePolicy, acp_permission_disposition,
};

/// Kiro's `autopilot` session option. Off (Supervised), Kiro also asks the user to review a turn's
/// file changes before it ends. Sessions start "on", so T3 sets it from the thread's runtime mode.
pub const KIRO_AUTOPILOT_CONFIG_ID: &str = "autopilot";

/// Kiro's model session option (`configId: "model"` in the V3 migration guide).
pub const KIRO_MODEL_CONFIG_ID: &str = "model";

/// Kiro's reasoning effort session option (`configId: "effortLevel"` in the V3 migration guide).
/// Kiro advertises it only while a model with effort runs.
pub const KIRO_EFFORT_CONFIG_ID: &str = "effortLevel";

/// Kiro offers two permission postures, Supervised and Autopilot, which T3's Supervised and Full
/// access select. Any other mode runs Supervised.
pub const KIRO_SUPPORTED_RUNTIME_MODES: [&str; 2] = ["approval-required", "full-access"];

/// Autopilot is on only for an unrestricted Full access thread. An explicit approval or sandbox
/// override keeps Kiro Supervised, so its end-of-turn review still reaches the user and every tool
/// prompt reaches T3's policy check (the same rule as Grok's `grokLaunchRuntimeMode`).
pub fn kiro_autopilot_value(policy: &AcpRuntimePolicy) -> &'static str {
    let unrestricted = policy.runtime_mode == "full-access"
        && policy.approval_policy.is_none()
        && policy.sandbox_policy.is_none();
    if unrestricted { "on" } else { "off" }
}

pub fn build_kiro_acp_spawn_input(
    settings: &KiroSettings,
    cwd: &str,
    environment: HashMap<String, String>,
) -> AcpSpawnInput {
    let (command, args) = kiro_acp_command(Some(&settings.binary_path));
    AcpSpawnInput {
        command,
        args,
        cwd: cwd.to_owned(),
        env: Some(environment),
        extend_env: None,
        shell: None,
    }
}

fn offers(request: &Value, kind: &str) -> bool {
    request["options"].as_array().is_some_and(|options| {
        options.iter().any(|option| {
            option["kind"] == kind
                && option["optionId"]
                    .as_str()
                    .is_some_and(|id| !js_trim(id).is_empty())
        })
    })
}

/// Approval choices a Kiro permission request can honor; V3's options are authoritative. Its
/// `allow_always` saves a consent rule for the workspace or wider, so it is offered, as "Always
/// allow", only without a one-time choice.
pub fn kiro_approval_options(request: &Value) -> Vec<Value> {
    let mut options = Vec::new();
    if offers(request, "allow_once") {
        options.push(json!({ "decision": "accept", "label": "Allow once" }));
    } else if offers(request, "allow_always") {
        options.push(json!({ "decision": "acceptForSession", "label": "Always allow" }));
    }
    if offers(request, "reject_once") {
        options.push(json!({ "decision": "decline", "label": "Deny" }));
    }
    options.push(json!({ "decision": "cancel", "label": "Cancel" }));
    options
}

/// T3's answer to a Kiro permission request. A policy approval may only use Kiro's `allow_once`:
/// its `allow_always` saves a consent rule for the whole workspace or wider, which would outlive
/// the thread. When Kiro offers no one-time choice, the request goes to the user instead of
/// persisting a grant.
pub fn kiro_permission_disposition(
    policy: &AcpRuntimePolicy,
    request: &Value,
) -> AcpPermissionDisposition {
    match acp_permission_disposition(policy, request) {
        AcpPermissionDisposition::Allow if !offers(request, "allow_once") => {
            AcpPermissionDisposition::Ask
        }
        disposition => disposition,
    }
}

/// `makeKiroAcpRuntime`; `make_options` gets the launch.
pub fn make_kiro_acp_runtime(
    layer: &AcpSessionRuntimeLayer,
    settings: &KiroSettings,
    environment: HashMap<String, String>,
    cwd: &str,
    make_options: impl FnOnce(AcpSpawnInput) -> AcpSessionRuntimeOptions,
) -> BoxFuture<'static, Result<AcpRuntimeRef, AcpError>> {
    layer(make_options(build_kiro_acp_spawn_input(
        settings,
        cwd,
        environment,
    )))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn policy(runtime_mode: &str, extra: Value) -> AcpRuntimePolicy {
        let mut policy = extra;
        policy["runtimeMode"] = json!(runtime_mode);
        policy["cwd"] = json!("/workspace");
        serde_json::from_value(policy).unwrap()
    }

    // driver.test.ts "launches V3 …"
    #[test]
    fn launches_the_v3_engine_with_cli_sign_in() {
        let environment = HashMap::from([("A".to_owned(), "b".to_owned())]);
        for (binary_path, command) in [("", "kiro-cli"), ("/opt/kiro", "/opt/kiro")] {
            let settings = KiroSettings {
                binary_path: binary_path.to_owned(),
                ..KiroSettings::default()
            };
            assert_eq!(
                build_kiro_acp_spawn_input(&settings, "/work", environment.clone()),
                AcpSpawnInput {
                    command: command.to_owned(),
                    args: ["acp", "--agent-engine=v3", "--auth-method=cli"]
                        .map(str::to_owned)
                        .to_vec(),
                    cwd: "/work".to_owned(),
                    env: Some(environment.clone()),
                    extend_env: None,
                    shell: None,
                }
            );
        }
    }

    // KiroAdapterV2.test.ts:1422 "keeps Autopilot on only for an unrestricted Full access thread"
    #[test]
    fn keeps_autopilot_on_only_for_an_unrestricted_full_access_thread() {
        for (runtime_mode, extra, value) in [
            ("full-access", json!({}), "on"),
            ("approval-required", json!({}), "off"),
            // An explicit override restricts Full access, so Kiro's review stays on.
            (
                "full-access",
                json!({ "approvalPolicy": "on-request" }),
                "off",
            ),
            (
                "full-access",
                json!({ "sandboxPolicy": { "type": "readOnly" } }),
                "off",
            ),
        ] {
            assert_eq!(kiro_autopilot_value(&policy(runtime_mode, extra)), value);
        }
    }

    // KiroAdapterV2.test.ts:1446 "never lets a policy approval persist Kiro's workspace-wide
    // allow_always"
    #[test]
    fn never_lets_a_policy_approval_persist_kiros_workspace_wide_allow_always() {
        let write_request = |options: Value| {
            json!({
                "sessionId": "session-1",
                "toolCall": { "toolCallId": "call-1", "title": "Write File", "kind": "edit" },
                "options": options,
            })
        };
        let full_access = policy("full-access", json!({}));
        let once = write_request(json!([
            { "optionId": "accept", "name": "Allow", "kind": "allow_once" },
            { "optionId": "always-accept", "name": "Always allow", "kind": "allow_always" },
        ]));
        assert_eq!(
            kiro_permission_disposition(&full_access, &once),
            AcpPermissionDisposition::Allow
        );
        // With no one-time choice, approving would save a rule beyond the thread, so the request
        // goes to the user, whose card can still allow it.
        let always_only = write_request(json!([
            { "optionId": "always-accept", "name": "Always allow", "kind": "allow_always" },
            { "optionId": "reject", "name": "Deny", "kind": "reject_once" },
        ]));
        assert_eq!(
            kiro_permission_disposition(&full_access, &always_only),
            AcpPermissionDisposition::Ask
        );
        let decisions: Vec<Value> = kiro_approval_options(&always_only)
            .iter()
            .map(|option| option["decision"].clone())
            .collect();
        assert_eq!(decisions, ["acceptForSession", "decline", "cancel"]);
    }
}
