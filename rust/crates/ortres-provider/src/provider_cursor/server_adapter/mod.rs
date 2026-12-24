#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 1–311 (part 1): the driver
//! constants and capabilities, the runtime agent policy, the MCP servers, and the provider
//! session and thread records.
//!
//! The `IdAllocator` is passed to `make_provider_thread` as its `providerThread` derivation.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::provider_adapter_input::{ProviderAdapterV2RuntimePolicy, RuntimeMode};
use crate::provider_core::server_library_assets::LibraryMcpServer;
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, OrchestrationV2ProviderSession,
    OrchestrationV2ProviderThread,
};
use crate::provider_cursor::server_cursor_agent_sdk::CURSOR_PROVIDER;
use crate::server_mcp_session::McpProviderSessionConfig;

pub use crate::cursor_models::cursor_sdk_model_selection;

pub const CURSOR_DRIVER_KIND: &str = CURSOR_PROVIDER;
/// `defaultInstanceIdForDriver` is the driver kind itself.
pub const CURSOR_DEFAULT_INSTANCE_ID: &str = CURSOR_DRIVER_KIND;

/// `CursorProviderCapabilitiesV2`.
pub fn cursor_provider_capabilities_v2() -> OrchestrationV2ProviderCapabilities {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": false,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": false,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": false,
            "canForkFromTurn": false,
            "canForkFromSubagentThread": false,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": true,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            // A steer can move a foreground subagent to the background. Mailbox wakes
            // stay queued so a notification does not cut into the live turn.
            "activeSteeringInterruptsTools": true,
            "activeSteeringAcceptsAttachments": false,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": true,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": false,
            "supportsBackgroundWait": true,
        },
        "approvals": {
            "supportsCommandApproval": false,
            "supportsFileReadApproval": false,
            "supportsFileChangeApproval": false,
            "supportsApplyPatchApproval": false,
            "approvalsHaveNativeRequestIds": false,
            "approvalCallbacksAreLiveOnly": false,
            "approvalsCanOriginateFromSubagents": false,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": true,
            "supportsStructuredQuestions": false,
            "planDeltasHaveItemIds": true,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": false,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": true,
            "canCloseSubagents": false,
            "canForkSubagentThread": false,
        },
        "context": {
            "acceptsSystemContext": false,
            "acceptsDeveloperContext": false,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": true,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "weak",
            "nativeRequestIds": "none",
        },
        "runtimePolicy": {
            "enforcement": "native",
        },
    })
}

/// `CursorRuntimeAgentPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorRuntimeAgentPolicy {
    pub auto_review: bool,
    pub sandbox_enabled: bool,
}

/// `cursorRuntimeAgentPolicy`.
pub fn cursor_runtime_agent_policy(
    runtime_policy: &ProviderAdapterV2RuntimePolicy,
    platform: &str,
) -> CursorRuntimeAgentPolicy {
    let sandbox_policy_type = runtime_policy
        .sandbox_policy
        .as_ref()
        .and_then(|policy| policy.get("type"))
        .and_then(Value::as_str);
    let auto_review = match &runtime_policy.approval_policy {
        None => matches!(
            runtime_policy.runtime_mode,
            RuntimeMode::ApprovalRequired | RuntimeMode::Auto
        ),
        Some(approval_policy) => approval_policy.as_str() != Some("never"),
    };
    CursorRuntimeAgentPolicy {
        auto_review,
        // The Windows SDK has no filesystem sandbox; omit the default only when
        // Auto-review still gates execution. Explicit policies remain authoritative.
        sandbox_enabled: if runtime_policy.sandbox_policy.is_none() {
            runtime_policy.runtime_mode != RuntimeMode::FullAccess
                && !(platform == "win32" && auto_review)
        } else {
            sandbox_policy_type != Some("dangerFullAccess")
        },
    }
}

fn string_record(record: &BTreeMap<String, String>) -> Value {
    Value::Object(
        record
            .iter()
            .map(|(key, value)| (key.clone(), Value::from(value.clone())))
            .collect(),
    )
}

/// `cursorMcpServers`: `McpServerConfig`s by name, `None` when there are none.
pub fn cursor_mcp_servers(
    session: Option<&McpProviderSessionConfig>,
    library_servers: &[LibraryMcpServer],
) -> Option<Value> {
    let mut servers = Map::new();
    if let Some(session) = session {
        servers.insert(
            "t3-code".to_owned(),
            json!({
                "type": "http",
                "url": session.endpoint,
                "headers": { "Authorization": session.authorization_header },
            }),
        );
    }
    for server in library_servers {
        if server.name == "t3-code" {
            continue;
        }
        let mut config = Map::new();
        if server.transport == "stdio" {
            let command = server.command.clone().unwrap_or_default();
            config.insert("command".to_owned(), command.into());
            config.insert("args".to_owned(), json!(server.args));
            if let Some(env) = &server.env {
                config.insert("env".to_owned(), string_record(env));
            }
        } else {
            config.insert("type".to_owned(), server.transport.clone().into());
            let url = server.url.clone().unwrap_or_default();
            config.insert("url".to_owned(), url.into());
            if let Some(headers) = &server.headers {
                config.insert("headers".to_owned(), string_record(headers));
            }
        }
        servers.insert(server.name.clone(), Value::Object(config));
    }
    (!servers.is_empty()).then(|| Value::Object(servers))
}

/// The input of `providerSession`; `now` is the ISO text of the `DateTime`.
pub struct ProviderSessionInput<'a> {
    pub provider_session_id: &'a str,
    pub provider_instance_id: &'a str,
    pub cwd: Option<&'a str>,
    pub model: &'a str,
    pub now: &'a str,
}

/// `providerSession`.
pub fn provider_session(input: &ProviderSessionInput<'_>) -> OrchestrationV2ProviderSession {
    let cwd = input.cwd.map_or_else(
        ortres_shared::host_process::working_directory,
        str::to_owned,
    );
    json!({
        "id": input.provider_session_id,
        "driver": CURSOR_PROVIDER,
        "providerInstanceId": input.provider_instance_id,
        "status": "ready",
        "cwd": cwd,
        "model": input.model,
        "capabilities": cursor_provider_capabilities_v2(),
        "createdAt": input.now,
        "updatedAt": input.now,
        "lastError": null,
    })
}

/// The input of `makeProviderThread`.
pub struct MakeProviderThreadInput<'a> {
    pub provider_instance_id: &'a str,
    pub app_thread_id: Option<&'a str>,
    pub provider_session_id: Option<&'a str>,
    pub native_thread_id: &'a str,
    pub store_cwd: &'a str,
    pub owner_node_id: Option<&'a str>,
    pub forked_from: Option<Value>,
    pub now: &'a str,
}

/// `makeProviderThread`. `provider_thread` is `idAllocator.derive.providerThread`, given the
/// driver and the native thread id.
pub fn make_provider_thread(
    provider_thread: impl FnOnce(&str, &str) -> String,
    input: MakeProviderThreadInput<'_>,
) -> OrchestrationV2ProviderThread {
    json!({
        "id": provider_thread(CURSOR_PROVIDER, input.native_thread_id),
        "driver": CURSOR_PROVIDER,
        "providerInstanceId": input.provider_instance_id,
        "providerSessionId": input.provider_session_id,
        "appThreadId": input.app_thread_id,
        "ownerNodeId": input.owner_node_id,
        "nativeThreadRef": {
            "driver": CURSOR_PROVIDER,
            "nativeId": input.native_thread_id,
            "strength": "strong",
        },
        "nativeConversationHeadRef": null,
        "nativeMetadata": { "cursorStoreCwd": input.store_cwd },
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": input.forked_from,
        "createdAt": input.now,
        "updatedAt": input.now,
    })
}

pub mod cursor_projection_target;
pub mod emit_reasoning;
pub mod emit_subagent;
pub mod native_thread_id;
pub mod nested_tool_result;
pub mod resolve_user_message;
pub mod shell_output_text;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_adapter_input::ProviderInteractionMode;

    fn policy(
        runtime_mode: RuntimeMode,
        approval_policy: Option<&str>,
        sandbox: Option<&str>,
    ) -> ProviderAdapterV2RuntimePolicy {
        ProviderAdapterV2RuntimePolicy {
            runtime_mode,
            interaction_mode: ProviderInteractionMode::Default,
            cwd: Some("/tmp/cursor-adapter".to_owned()),
            approval_policy: approval_policy.map(|value| json!(value)),
            sandbox_policy: sandbox.map(|kind| json!({ "type": kind })),
            max_runtime_mode: None,
            workspace: None,
        }
    }

    #[test]
    fn maps_runtime_modes_to_the_sdk_sandbox_and_auto_review_controls() {
        use RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};
        let never = Some("never");
        for (mode, approval, sandbox, platform, auto_review, sandbox_enabled) in [
            (FullAccess, None, None, "linux", false, false),
            (AutoAcceptEdits, None, None, "linux", false, true),
            (Auto, None, None, "linux", true, true),
            (ApprovalRequired, None, None, "linux", true, true),
            (FullAccess, never, Some("readOnly"), "linux", false, true),
            (
                ApprovalRequired,
                never,
                Some("dangerFullAccess"),
                "linux",
                false,
                false,
            ),
            (AutoAcceptEdits, None, None, "win32", false, true),
            (Auto, never, None, "win32", false, true),
            // Auto-review can gate Windows execution without the unsupported SDK sandbox.
            (Auto, None, None, "win32", true, false),
            (Auto, None, Some("workspaceWrite"), "win32", true, true),
        ] {
            assert_eq!(
                cursor_runtime_agent_policy(&policy(mode, approval, sandbox), platform),
                CursorRuntimeAgentPolicy {
                    auto_review,
                    sandbox_enabled
                },
                "{mode:?} {approval:?} {sandbox:?} {platform}"
            );
        }
    }

    fn mcp_session() -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "environment-cursor-mcp".to_owned(),
            thread_id: "thread-cursor-mcp".to_owned(),
            provider_session_id: "mcp-session-cursor".to_owned(),
            provider_instance_id: "cursor".to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
            authorization_header: "Bearer secret-cursor-mcp-token".to_owned(),
            browser_tools_available: true,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    // The options and logging halves of this TS case need `makeCursorAgentOptions`.
    #[test]
    fn injects_thread_scoped_mcp_credentials() {
        assert_eq!(
            cursor_mcp_servers(Some(&mcp_session()), &[]),
            Some(json!({
                "t3-code": {
                    "type": "http",
                    "url": "http://127.0.0.1:43123/mcp",
                    "headers": { "Authorization": "Bearer secret-cursor-mcp-token" },
                },
            }))
        );
        assert_eq!(cursor_mcp_servers(None, &[]), None);
    }

    fn library_server(name: &str, transport: &str) -> LibraryMcpServer {
        LibraryMcpServer {
            name: name.to_owned(),
            transport: transport.to_owned(),
            command: None,
            args: Vec::new(),
            env: None,
            url: None,
            headers: None,
        }
    }

    #[test]
    fn library_servers_never_replace_the_t3_server() {
        let stdio = LibraryMcpServer {
            command: Some("run".to_owned()),
            args: vec!["--fast".to_owned()],
            env: Some(BTreeMap::from([("A".to_owned(), "1".to_owned())])),
            ..library_server("local", "stdio")
        };
        let remote = library_server("remote", "sse");
        let shadow = library_server("t3-code", "http");
        assert_eq!(
            cursor_mcp_servers(None, &[stdio, remote, shadow]),
            Some(json!({
                "local": { "command": "run", "args": ["--fast"], "env": { "A": "1" } },
                "remote": { "type": "sse", "url": "" },
            }))
        );
    }

    #[test]
    fn a_provider_thread_is_idle_and_points_at_its_cursor_agent() {
        let thread = make_provider_thread(
            |driver, native| format!("{driver}/{native}"),
            MakeProviderThreadInput {
                provider_instance_id: "cursor",
                app_thread_id: Some("thread"),
                provider_session_id: Some("session"),
                native_thread_id: "agent-1",
                store_cwd: "/repo",
                owner_node_id: None,
                forked_from: None,
                now: "2026-01-01T00:00:00.000Z",
            },
        );
        assert_eq!(thread["id"], "cursor/agent-1");
        assert_eq!(thread["ownerNodeId"], Value::Null);
        assert_eq!(thread["nativeThreadRef"]["nativeId"], "agent-1");
        assert_eq!(thread["nativeMetadata"]["cursorStoreCwd"], "/repo");
        let session = provider_session(&ProviderSessionInput {
            provider_session_id: "session",
            provider_instance_id: CURSOR_DEFAULT_INSTANCE_ID,
            cwd: None,
            model: "composer-2.5",
            now: "2026-01-01T00:00:00.000Z",
        });
        assert_eq!(
            session["cwd"],
            ortres_shared::host_process::working_directory()
        );
        assert_eq!(
            session["capabilities"]["runtimePolicy"]["enforcement"],
            "native"
        );
    }
}
