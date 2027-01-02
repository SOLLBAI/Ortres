#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp-registry/src/server/probe.ts` lines 749–1081 (part 3): session,
//! provider and logout requests, each in an agent process of its own.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use super::acp_registry_probe_result::{
    AcpRegistryManagementInput, AcpRegistryOperationError, AcpRegistryProbeServices,
    AcpRegistryRuntimeFailure, AcpRuntimeScope, AcpSessionRuntime, AcpSessionRuntimeOptions,
    SetProviderRequest, acp_registry_probe_failure, auth_method_id, can_load_session,
    client_capabilities, elicitation_handler, has_capability, timeout_or_else,
};
use super::{bounded_opaque_value, bounded_text, non_empty, normalize_acp_registry_web_url, text};

/// `MANAGEMENT_TIMEOUT`.
pub const MANAGEMENT_TIMEOUT: Duration = Duration::from_secs(60);

/// `makeAcpRegistryManagementRuntime`. The runtime lives until `scope` closes.
pub async fn make_acp_registry_management_runtime(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
    scope: &mut AcpRuntimeScope,
) -> Result<Arc<dyn AcpSessionRuntime>, AcpRegistryRuntimeFailure> {
    let resolved = services
        .catalog
        .resolve(&input.settings, &input.cwd, &input.environment)
        .await
        .map_err(AcpRegistryOperationError::from)?;
    let runtime = services
        .runtimes
        .build(AcpSessionRuntimeOptions {
            spawn: resolved.spawn,
            cwd: input.cwd.clone(),
            client_capabilities: client_capabilities(false),
            client_name: "t3-code-session-manager",
            client_version: "0.0.0",
            authenticate_on_auth_required: false,
            auth_method_id: auth_method_id(&input.settings),
            on_initialized: None,
        })
        .await?;
    scope.own_runtime(&runtime);
    runtime.handle_elicitation(elicitation_handler(
        &input.instance_id,
        services.runtime_coordinator.as_ref(),
        |_| {},
    ));
    Ok(runtime)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManagementOperation {
    List,
    Delete,
    ProvidersList,
    ProvidersSet,
    ProvidersDisable,
    Logout,
}

impl ManagementOperation {
    fn unsupported(self) -> (&'static str, &'static str) {
        match self {
            Self::List => (
                "session_list_unsupported",
                "The ACP agent does not advertise session listing.",
            ),
            Self::Delete => (
                "session_delete_unsupported",
                "The ACP agent does not advertise session deletion.",
            ),
            Self::ProvidersList | Self::ProvidersSet | Self::ProvidersDisable => (
                "providers_unsupported",
                "The ACP agent does not advertise provider configuration.",
            ),
            Self::Logout => (
                "logout_unsupported",
                "The ACP agent does not advertise logout.",
            ),
        }
    }

    fn failed(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Delete => Some(("session_delete_failed", "Could not delete the ACP session.")),
            Self::ProvidersList => Some(("providers_list_failed", "Could not list ACP providers.")),
            Self::ProvidersSet | Self::ProvidersDisable => Some((
                "provider_configuration_failed",
                "Could not update the ACP provider configuration.",
            )),
            Self::List | Self::Logout => None,
        }
    }

    fn timed_out(self) -> (&'static str, &'static str) {
        match self {
            Self::List => ("probe_failed", "The ACP session list request timed out."),
            Self::Delete => (
                "session_delete_failed",
                "The ACP session delete request timed out.",
            ),
            Self::ProvidersList => (
                "providers_list_failed",
                "The ACP provider list request timed out.",
            ),
            Self::ProvidersSet => (
                "provider_configuration_failed",
                "The ACP provider configuration request timed out.",
            ),
            Self::ProvidersDisable => (
                "provider_configuration_failed",
                "The ACP provider disable request timed out.",
            ),
            Self::Logout => ("probe_failed", "The ACP logout request timed out."),
        }
    }
}

/// `managementFailure`.
fn management_failure(
    operation: ManagementOperation,
    failure: AcpRegistryRuntimeFailure,
) -> AcpRegistryOperationError {
    let error = match failure {
        AcpRegistryRuntimeFailure::Operation(error) => return error,
        AcpRegistryRuntimeFailure::Acp(error) => error,
    };
    if error.is_request_error(-32601) {
        let (reason, message) = operation.unsupported();
        return AcpRegistryOperationError::new(reason, message, error.cause());
    }
    let classified = acp_registry_probe_failure(&error, Vec::new(), None);
    match operation.failed() {
        Some((reason, message)) if classified.reason != "authentication_failed" => {
            AcpRegistryOperationError::new(reason, message, error.cause())
        }
        _ => classified,
    }
}

/// Runs one operation in a runtime of its own and closes it, also when the operation times out.
///
/// `run` gets the runtime owned: with an async closure over a borrowed one, no caller's future is
/// `Send`.
async fn with_management_runtime<A, Run>(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
    operation: ManagementOperation,
    timeout: Duration,
    run: impl FnOnce(Arc<dyn AcpSessionRuntime>) -> Run,
) -> Result<A, AcpRegistryOperationError>
where
    Run: Future<Output = Result<A, AcpRegistryRuntimeFailure>>,
{
    let mut scope = AcpRuntimeScope::default();
    let result = timeout_or_else(
        timeout,
        async {
            let runtime = make_acp_registry_management_runtime(services, input, &mut scope).await?;
            run(runtime).await
        },
        || {
            let (reason, message) = operation.timed_out();
            AcpRegistryOperationError::new(reason, message, None).into()
        },
    )
    .await;
    scope.close().await;
    result.map_err(|failure| management_failure(operation, failure))
}

/// `AcpRegistrySession`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistrySession {
    pub session_id: String,
    pub cwd: String,
    pub additional_directories: Vec<String>,
    pub title: Option<String>,
    pub updated_at: Option<String>,
    pub imported_thread_id: Option<String>,
}

/// ACP cursors are opaque; agents may encode the pages they already returned in them.
pub const ACP_REGISTRY_SESSION_CURSOR_MAX_LENGTH: usize = 65_536;
pub const ACP_REGISTRY_LEGACY_SESSION_CURSOR_MAX_LENGTH: usize = 2_048;

/// `AcpRegistryListSessionsResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryListSessionsResult {
    pub sessions: Vec<AcpRegistrySession>,
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_next_cursor: Option<String>,
    pub can_load: bool,
    pub can_resume: bool,
    pub can_delete: bool,
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn opaque_values(values: &[Value], maximum_length: usize, maximum_count: usize) -> Vec<String> {
    values
        .iter()
        .filter_map(|value| bounded_opaque_value(value.as_str()?, maximum_length))
        .take(maximum_count)
        .map(str::to_owned)
        .collect()
}

fn bounded_non_empty(value: &Value, key: &str, maximum_length: usize) -> Option<String> {
    text(value, key).and_then(|value| non_empty(bounded_text(value, maximum_length)))
}

fn listed_session(session: &Value) -> Option<AcpRegistrySession> {
    Some(AcpRegistrySession {
        session_id: bounded_opaque_value(text(session, "sessionId")?, 1_024)?.to_owned(),
        cwd: bounded_opaque_value(text(session, "cwd")?, 4_096)?.to_owned(),
        additional_directories: opaque_values(array(session, "additionalDirectories"), 4_096, 32),
        title: bounded_non_empty(session, "title", 1_024),
        updated_at: bounded_non_empty(session, "updatedAt", 128),
        imported_thread_id: None,
    })
}

/// `listAcpRegistrySessions`.
pub async fn list_acp_registry_sessions(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
    cursor: Option<&str>,
) -> Result<AcpRegistryListSessionsResult, AcpRegistryOperationError> {
    with_management_runtime(
        services,
        input,
        ManagementOperation::List,
        MANAGEMENT_TIMEOUT,
        |runtime| async move {
            let initialized = runtime.initialize().await?;
            let listed = runtime.list_sessions(cursor).await?;
            // Cursors are opaque, so one that does not fit is rejected rather than altered.
            let next_cursor = text(&listed, "nextCursor")
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned);
            if next_cursor.as_deref().is_some_and(|cursor| {
                cursor.encode_utf16().count() > ACP_REGISTRY_SESSION_CURSOR_MAX_LENGTH
            }) {
                return Err(AcpRegistryOperationError::new(
                    "probe_failed",
                    "The ACP agent returned a session page cursor that is too long.",
                    None,
                )
                .into());
            }
            let is_long = next_cursor.as_deref().is_some_and(|cursor| {
                cursor.encode_utf16().count() > ACP_REGISTRY_LEGACY_SESSION_CURSOR_MAX_LENGTH
            });
            let sessions: Vec<AcpRegistrySession> = array(&listed, "sessions")
                .iter()
                .filter_map(listed_session)
                .collect();
            Ok(AcpRegistryListSessionsResult {
                sessions,
                next_cursor: if is_long { None } else { next_cursor.clone() },
                long_next_cursor: if is_long { next_cursor } else { None },
                can_load: can_load_session(&initialized),
                can_resume: has_capability(
                    &initialized,
                    "/agentCapabilities/sessionCapabilities/resume",
                ),
                can_delete: has_capability(
                    &initialized,
                    "/agentCapabilities/sessionCapabilities/delete",
                ),
            })
        },
    )
    .await
}

/// `deleteAcpRegistrySession`.
pub async fn delete_acp_registry_session(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
    session_id: &str,
) -> Result<(), AcpRegistryOperationError> {
    with_management_runtime(
        services,
        input,
        ManagementOperation::Delete,
        MANAGEMENT_TIMEOUT,
        |runtime| async move { Ok(runtime.delete_session(session_id).await?) },
    )
    .await
}

/// `AcpRegistryConfigurableProvider["current"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryProviderRoute {
    pub api_type: String,
    pub base_url: String,
}

/// `AcpRegistryConfigurableProvider`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryConfigurableProvider {
    pub provider_id: String,
    pub supported: Vec<String>,
    pub required: bool,
    pub current: Option<AcpRegistryProviderRoute>,
}

/// `AcpRegistryListProvidersResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpRegistryListProvidersResult {
    pub providers: Vec<AcpRegistryConfigurableProvider>,
}

fn listed_provider(provider: &Value) -> Option<AcpRegistryConfigurableProvider> {
    let current = provider.get("current").and_then(|current| {
        Some(AcpRegistryProviderRoute {
            api_type: bounded_opaque_value(text(current, "apiType")?, 64)?.to_owned(),
            base_url: normalize_acp_registry_web_url(text(current, "baseUrl")?)?,
        })
    });
    Some(AcpRegistryConfigurableProvider {
        provider_id: bounded_opaque_value(text(provider, "providerId")?, 256)?.to_owned(),
        supported: opaque_values(array(provider, "supported"), 64, 16),
        required: provider.get("required").and_then(Value::as_bool)?,
        current,
    })
}

/// `listAcpRegistryProviders`.
pub async fn list_acp_registry_providers(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
) -> Result<AcpRegistryListProvidersResult, AcpRegistryOperationError> {
    with_management_runtime(
        services,
        input,
        ManagementOperation::ProvidersList,
        MANAGEMENT_TIMEOUT,
        |runtime| async move {
            let listed = runtime.list_providers().await?;
            Ok(AcpRegistryListProvidersResult {
                providers: array(&listed, "providers")
                    .iter()
                    .take(64)
                    .filter_map(listed_provider)
                    .collect(),
            })
        },
    )
    .await
}

/// `setAcpRegistryProvider`.
pub async fn set_acp_registry_provider(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
    provider: SetProviderRequest,
) -> Result<(), AcpRegistryOperationError> {
    with_management_runtime(
        services,
        input,
        ManagementOperation::ProvidersSet,
        MANAGEMENT_TIMEOUT,
        |runtime| async move { Ok(runtime.set_provider(provider).await?) },
    )
    .await
}

/// `disableAcpRegistryProvider`.
pub async fn disable_acp_registry_provider(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
    provider_id: &str,
) -> Result<(), AcpRegistryOperationError> {
    with_management_runtime(
        services,
        input,
        ManagementOperation::ProvidersDisable,
        MANAGEMENT_TIMEOUT,
        |runtime| async move { Ok(runtime.disable_provider(provider_id).await?) },
    )
    .await
}

/// `logoutAcpRegistry`.
pub async fn logout_acp_registry(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryManagementInput,
) -> Result<(), AcpRegistryOperationError> {
    with_management_runtime(
        services,
        input,
        ManagementOperation::Logout,
        MANAGEMENT_TIMEOUT,
        |runtime| async move { Ok(runtime.logout().await?) },
    )
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::acp_registry_probe_result::lock;
    use super::super::acp_registry_probe_result::test_support::{
        FakeRuntime, acp_error, probe_input, services, spawn_input,
    };
    use super::*;

    fn management(runtime: FakeRuntime) -> (Arc<FakeRuntime>, AcpRegistryProbeServices) {
        let runtime = Arc::new(runtime);
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        (runtime, services)
    }

    #[tokio::test]
    async fn lists_sessions_the_client_can_show() {
        let (runtime, services) = management(FakeRuntime {
            initialize_result: json!({
                "agentCapabilities": { "sessionCapabilities": { "resume": {} } },
            }),
            listed: json!({
                "sessions": [
                    {
                        "sessionId": "s1",
                        "cwd": "/work",
                        "additionalDirectories": ["/a", " /b"],
                        "title": " Title ",
                        "updatedAt": " ",
                    },
                    { "sessionId": " s2", "cwd": "/work" },
                    { "sessionId": "s3", "cwd": "" },
                ],
                "nextCursor": "next",
            }),
            ..FakeRuntime::default()
        });
        let result = list_acp_registry_sessions(&services, &probe_input(), Some("page"))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({
                "sessions": [{
                    "sessionId": "s1",
                    "cwd": "/work",
                    "additionalDirectories": ["/a"],
                    "title": "Title",
                    "updatedAt": null,
                    "importedThreadId": null,
                }],
                "nextCursor": "next",
                "canLoad": false,
                "canResume": true,
                "canDelete": false,
            })
        );
        assert_eq!(
            runtime.calls(),
            ["initialize", r#"list Some("page")"#, "close"]
        );
        let options = lock(&runtime.options).clone().unwrap();
        assert_eq!(options.client_name, "t3-code-session-manager");
        assert_eq!(options.cwd, "/project");
        assert_eq!(options.client_capabilities, client_capabilities(false));
        assert_eq!(options.auth_method_id, None);
    }

    #[tokio::test]
    async fn caps_listed_sessions() {
        let sessions: Vec<_> = (0..300)
            .map(|index| json!({ "sessionId": format!("s{index}"), "cwd": "/work" }))
            .collect();
        let (_, services) = management(FakeRuntime {
            listed: json!({ "sessions": sessions }),
            ..FakeRuntime::default()
        });
        let result = list_acp_registry_sessions(&services, &probe_input(), None)
            .await
            .unwrap();
        // Uncapped: the driver's session pages split a large agent page into list results.
        assert_eq!(result.sessions.len(), 300);
        assert_eq!(result.next_cursor, None);
        assert_eq!(result.long_next_cursor, None);
    }

    #[tokio::test]
    async fn passes_long_session_cursors_through_unchanged() {
        let cursor = format!(
            " {} ",
            "c".repeat(ACP_REGISTRY_LEGACY_SESSION_CURSOR_MAX_LENGTH - 2)
        );
        let (_, services) = management(FakeRuntime {
            listed: json!({ "sessions": [], "nextCursor": cursor }),
            ..FakeRuntime::default()
        });
        let result = list_acp_registry_sessions(&services, &probe_input(), None)
            .await
            .unwrap();
        assert_eq!(result.next_cursor.as_deref(), Some(cursor.as_str()));
        assert_eq!(result.long_next_cursor, None);

        let long = "o".repeat(4_000);
        let (_, services) = management(FakeRuntime {
            listed: json!({ "sessions": [], "nextCursor": long }),
            ..FakeRuntime::default()
        });
        let result = list_acp_registry_sessions(&services, &probe_input(), None)
            .await
            .unwrap();
        assert_eq!(result.next_cursor, None);
        assert_eq!(result.long_next_cursor.as_deref(), Some(long.as_str()));

        let too_long = "c".repeat(ACP_REGISTRY_SESSION_CURSOR_MAX_LENGTH + 1);
        let (_, services) = management(FakeRuntime {
            listed: json!({ "sessions": [], "nextCursor": too_long }),
            ..FakeRuntime::default()
        });
        let error = list_acp_registry_sessions(&services, &probe_input(), None)
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "The ACP agent returned a session page cursor that is too long."
        );
    }

    #[tokio::test]
    async fn lists_providers_with_their_route() {
        let (_, services) = management(FakeRuntime {
            listed: json!({
                "providers": [
                    {
                        "providerId": "main",
                        "supported": ["openai", " bad"],
                        "required": true,
                        "current": { "apiType": "openai", "baseUrl": "https://example.com" },
                    },
                    {
                        "providerId": "local",
                        "supported": [],
                        "required": false,
                        "current": { "apiType": "openai", "baseUrl": "file:///x" },
                    },
                    { "providerId": "", "supported": [], "required": false },
                ],
            }),
            ..FakeRuntime::default()
        });
        let result = list_acp_registry_providers(&services, &probe_input())
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({
                "providers": [
                    {
                        "providerId": "main",
                        "supported": ["openai"],
                        "required": true,
                        "current": { "apiType": "openai", "baseUrl": "https://example.com/" },
                    },
                    {
                        "providerId": "local",
                        "supported": [],
                        "required": false,
                        "current": null,
                    },
                ],
            })
        );
    }

    #[tokio::test]
    async fn sends_changes_and_closes_the_runtime() {
        let (runtime, services) = management(FakeRuntime::default());
        let input = probe_input();
        delete_acp_registry_session(&services, &input, "s1")
            .await
            .unwrap();
        let provider = SetProviderRequest {
            provider_id: "main".to_owned(),
            api_type: "openai".to_owned(),
            base_url: "https://example.com".to_owned(),
            headers: None,
        };
        set_acp_registry_provider(&services, &input, provider)
            .await
            .unwrap();
        disable_acp_registry_provider(&services, &input, "main")
            .await
            .unwrap();
        logout_acp_registry(&services, &input).await.unwrap();
        assert_eq!(
            runtime.calls(),
            [
                "delete s1",
                "close",
                r#"set provider {"providerId":"main","apiType":"openai","baseUrl":"https://example.com"}"#,
                "close",
                "disable main",
                "close",
                "logout",
                "close",
            ]
        );
    }

    const OPERATIONS: [ManagementOperation; 6] = [
        ManagementOperation::List,
        ManagementOperation::Delete,
        ManagementOperation::ProvidersList,
        ManagementOperation::ProvidersSet,
        ManagementOperation::ProvidersDisable,
        ManagementOperation::Logout,
    ];

    #[test]
    fn names_what_the_agent_does_not_support_or_failed_to_do() {
        let reasons = |code: i64, message: &str| {
            OPERATIONS.map(|operation| {
                let error = acp_error("AcpRequestError", message, Some(code));
                management_failure(operation, error.into()).reason
            })
        };
        assert_eq!(
            reasons(-32601, "Method not found"),
            [
                "session_list_unsupported",
                "session_delete_unsupported",
                "providers_unsupported",
                "providers_unsupported",
                "providers_unsupported",
                "logout_unsupported",
            ]
        );
        assert_eq!(
            reasons(-32603, "broken"),
            [
                "probe_failed",
                "session_delete_failed",
                "providers_list_failed",
                "provider_configuration_failed",
                "provider_configuration_failed",
                "probe_failed",
            ]
        );
        assert_eq!(
            reasons(-32603, "login required"),
            ["authentication_failed"; 6]
        );
    }

    #[tokio::test]
    async fn times_out_and_still_closes_the_runtime() {
        for operation in OPERATIONS {
            let (runtime, services) = management(FakeRuntime {
                hang: true,
                ..FakeRuntime::default()
            });
            let error = with_management_runtime(
                &services,
                &probe_input(),
                operation,
                Duration::from_millis(20),
                |runtime| async move { Ok(runtime.logout().await?) },
            )
            .await
            .unwrap_err();
            let (reason, message) = operation.timed_out();
            assert_eq!(
                (error.reason.as_str(), error.message.as_str()),
                (reason, message)
            );
            assert_eq!(runtime.calls(), ["logout", "close"]);
        }
    }

    #[tokio::test]
    async fn reports_an_operation_error_as_it_is() {
        let runtime = Arc::new(FakeRuntime::default());
        let unresolved =
            crate::provider_acp_registry::server_acp_registry_support::AcpRegistryError {
                reason: "runner_unavailable".to_owned(),
                detail: "No runner".to_owned(),
            };
        let error = logout_acp_registry(&services(&runtime, Err(unresolved)), &probe_input())
            .await
            .unwrap_err();
        assert_eq!(error.reason, "runner_unavailable");
        assert!(runtime.calls().is_empty());
    }
}
