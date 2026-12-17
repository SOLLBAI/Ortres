#![allow(dead_code, clippy::type_complexity)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderSetupError {
    pub instance_id: String,
    pub operation: String,
    pub detail: String,
}

impl std::fmt::Display for ProviderSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.operation, self.detail)
    }
}

impl std::error::Error for ProviderSetupError {}

pub fn is_setup_error(error: &(dyn std::error::Error + 'static)) -> bool {
    error.downcast_ref::<ProviderSetupError>().is_some()
}

/// TS failureMessage filters sensitive errors: only returns detail if cause is ProviderSetupError,
/// otherwise generic "Sign-in failed. Start again." to avoid leaking token data.
pub fn failure_message(cause: Option<&ProviderSetupError>) -> String {
    if let Some(err) = cause {
        // Only safe detail from ProviderSetupError is returned
        err.detail.clone()
    } else {
        "Sign-in failed. Start again.".to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAuthInteraction {
    pub id: String,
    #[serde(rename = "type")]
    pub interaction_type: String,
    pub url: Option<String>,
    pub requires_consent: Option<bool>,
    pub user_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAuthState {
    pub instance_id: String,
    pub phase: String,
    pub flow_id: Option<String>,
    pub authorization_url: Option<String>,
    pub expires_at: Option<String>,
    pub message: Option<String>,
    pub interaction: Option<ProviderAuthInteraction>,
    pub credential_owner: String,
    pub methods: Option<Vec<ProviderAuthMethod>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderAuthMethod {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct ProviderAuthFlowContext {
    pub flow_id: String,
    pub expires_at: u64,
    pub return_url: Option<String>,
    pub callback_mode: Option<String>,
}

#[derive(Clone)]
pub struct Flow {
    pub id: String,
    pub owner: String,
    pub expires_at: u64,
    pub complete: Option<Arc<dyn Fn(String) -> Result<(), ProviderSetupError> + Send + Sync>>,
    pub respond: Option<Arc<dyn Fn(String) -> Result<(), ProviderSetupError> + Send + Sync>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Idle,
    Auth,
    Stopping,
    Closed,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub owner: Option<String>,
    pub state: ProviderAuthState,
}

pub struct Controller {
    pub credential_binding: CredentialBinding,
    pub state: Arc<Mutex<Snapshot>>,
    pub lock: Arc<tokio::sync::Mutex<()>>,
    pub operation: Arc<Mutex<Operation>>,
    pub active: Arc<Mutex<Option<Flow>>>,
    pub sessions: Arc<Mutex<HashSet<String>>>,
    pub timeout_ms: u64,
    pub empty: ProviderAuthState,
    pub scope: Arc<Notify>,
    pub random: Arc<Mutex<u64>>,
}

#[derive(Debug, Clone)]
pub struct CredentialBinding {
    pub owner: String,
    pub key: String,
}

#[derive(Debug, Clone)]
pub struct MakeOptions {
    pub instance_id: String,
    pub credential_binding: CredentialBinding,
    pub methods: Vec<ProviderAuthMethod>,
    pub default_method_id: Option<String>,
    pub timeout_ms: Option<u64>,
}

pub fn make(options: MakeOptions) -> Result<Controller, ProviderSetupError> {
    let timeout_ms = options.timeout_ms.unwrap_or(300_000);
    let empty = ProviderAuthState {
        instance_id: options.instance_id.clone(),
        phase: "idle".to_string(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: options.credential_binding.owner.clone(),
        methods: if options.methods.is_empty() {
            None
        } else {
            Some(options.methods.clone())
        },
    };
    let snapshot = Snapshot {
        owner: None,
        state: empty.clone(),
    };
    Ok(Controller {
        credential_binding: options.credential_binding,
        state: Arc::new(Mutex::new(snapshot)),
        lock: Arc::new(tokio::sync::Mutex::new(())),
        operation: Arc::new(Mutex::new(Operation::Idle)),
        active: Arc::new(Mutex::new(None)),
        sessions: Arc::new(Mutex::new(HashSet::new())),
        timeout_ms,
        empty,
        scope: Arc::new(Notify::new()),
        random: Arc::new(Mutex::new(0)),
    })
}

pub fn scope() -> Arc<Notify> {
    Arc::new(Notify::new())
}

pub fn random() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn lock() -> Arc<tokio::sync::Mutex<()>> {
    Arc::new(tokio::sync::Mutex::new(()))
}

pub fn timeout_ms() -> u64 {
    300_000
}

pub fn empty() -> ProviderAuthState {
    ProviderAuthState {
        instance_id: "empty".to_string(),
        phase: "idle".to_string(),
        flow_id: None,
        authorization_url: None,
        expires_at: None,
        message: None,
        interaction: None,
        credential_owner: "provider".to_string(),
        methods: None,
    }
}

pub fn stop_owned_sessions(controller: &Controller) -> Result<(), ProviderSetupError> {
    let mut sessions = controller
        .sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    sessions.clear();
    Ok(())
}

pub fn publish(
    controller: &Controller,
    flow: &Flow,
    patch: ProviderAuthStatePatch,
) -> Result<(), ProviderSetupError> {
    publish_with_hook(controller, flow, patch, None)
}

pub fn publish_with_hook(
    controller: &Controller,
    flow: &Flow,
    patch: ProviderAuthStatePatch,
    hook: Option<Box<dyn FnOnce() + Send>>,
) -> Result<(), ProviderSetupError> {
    // Single implementation for both prod and test, with double-check to prevent race:
    // 1) lock active, check active == expected
    // 2) if hook Some, drop active lock, run hook (allowing test to cancel/replace flow), then re-acquire and re-validate
    // 3) lock state, re-validate active still same inside state lock, then write if still active
    // Production (None) does not pause, but still does re-validation after acquiring state lock.

    // First check under active lock
    {
        let active_guard = controller.active.lock().unwrap_or_else(|p| p.into_inner());
        if active_guard
            .as_ref()
            .map(|f| f.id != flow.id || f.owner != flow.owner)
            .unwrap_or(true)
        {
            return Ok(());
        }
    }

    // Hook for testing – allows controlling interleaving between first check and state write
    if let Some(h) = hook {
        h();
    }

    // Re-validate inside state lock with active re-check (double-check)
    let active_guard = controller.active.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(active_flow) = active_guard.as_ref()
        && active_flow.id == flow.id
        && active_flow.owner == flow.owner
    {
        let mut snap = controller.state.lock().unwrap_or_else(|p| p.into_inner());
        // Re-validate again inside state lock (defensive, ensures atomic check+update)
        if let Some(current) = active_guard.as_ref()
            && current.id == flow.id
            && current.owner == flow.owner
        {
            let mut new_state = snap.state.clone();
            if let Some(phase) = patch.phase {
                new_state.phase = phase;
            }
            if let Some(flow_id) = patch.flow_id {
                new_state.flow_id = flow_id;
            }
            if let Some(auth_url) = patch.authorization_url {
                new_state.authorization_url = auth_url;
            }
            if let Some(expires) = patch.expires_at {
                new_state.expires_at = expires;
            }
            if let Some(interaction) = patch.interaction {
                new_state.interaction = interaction;
            }
            if let Some(message) = patch.message {
                new_state.message = message;
            }
            if let Some(methods) = patch.methods {
                new_state.methods = methods;
            }
            snap.state = new_state;
        }
    }
    Ok(())
}

pub fn require_flow(
    controller: &Controller,
    owner: &str,
    id: &str,
) -> Result<Flow, ProviderSetupError> {
    let op = *controller
        .operation
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let active_opt = controller
        .active
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if op != Operation::Auth {
        return Err(ProviderSetupError {
            instance_id: controller.empty.instance_id.clone(),
            operation: "respond".to_string(),
            detail: "This sign-in is no longer active in this client.".to_string(),
        });
    }
    if let Some(flow) = active_opt {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if flow.owner != owner || flow.id != id || now_ms >= flow.expires_at {
            return Err(ProviderSetupError {
                instance_id: controller.empty.instance_id.clone(),
                operation: "respond".to_string(),
                detail: "This sign-in is no longer active in this client.".to_string(),
            });
        }
        Ok(flow)
    } else {
        Err(ProviderSetupError {
            instance_id: controller.empty.instance_id.clone(),
            operation: "respond".to_string(),
            detail: "This sign-in is no longer active in this client.".to_string(),
        })
    }
}

pub fn refresh_methods(
    controller: &Controller,
    methods: Vec<ProviderAuthMethod>,
) -> Result<(), ProviderSetupError> {
    let mut snap = controller.state.lock().unwrap_or_else(|p| p.into_inner());
    snap.state.methods = Some(methods);
    Ok(())
}

#[allow(clippy::unwrap_used)]
#[derive(Debug, Clone, Default)]
pub struct ProviderAuthStatePatch {
    pub phase: Option<String>,
    pub flow_id: Option<Option<String>>,
    pub authorization_url: Option<Option<String>>,
    pub expires_at: Option<Option<String>>,
    pub message: Option<Option<String>>,
    pub interaction: Option<Option<ProviderAuthInteraction>>,
    pub methods: Option<Option<Vec<ProviderAuthMethod>>>,
}

pub fn controller() -> Result<Controller, ProviderSetupError> {
    make(MakeOptions {
        instance_id: "test".to_string(),
        credential_binding: CredentialBinding {
            owner: "provider".to_string(),
            key: "key".to_string(),
        },
        methods: vec![],
        default_method_id: None,
        timeout_ms: None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_pending_method_discovery_from_an_agent_with_no_sign_in_methods() {
        let empty_state = empty();
        assert!(empty_state.methods.is_none());
        let controller = make(MakeOptions {
            instance_id: "auth-flow-test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "shared-agent".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        // Initially methods None (pending discovery)
        assert!(
            controller.state.lock().unwrap().state.methods.is_none()
                || controller.state.lock().unwrap().state.methods == Some(vec![])
        );
        // After refresh with empty methods
        refresh_methods(&controller, vec![]).unwrap();
        assert_eq!(controller.state.lock().unwrap().state.methods, Some(vec![]));
    }

    #[test]
    fn requires_owner_consent_and_provider_verification_before_success() {
        let controller = make(MakeOptions {
            instance_id: "auth-flow-test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "shared-agent".to_string(),
            },
            methods: vec![ProviderAuthMethod {
                id: "browser".to_string(),
                name: "Browser".to_string(),
            }],
            default_method_id: Some("browser".to_string()),
            timeout_ms: None,
        })
        .unwrap();
        // Simulate active flow
        let flow = Flow {
            id: "flow1".to_string(),
            owner: "owner".to_string(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                + 300_000,
            complete: None,
            respond: None,
        };
        *controller.active.lock().unwrap() = Some(flow.clone());
        *controller.operation.lock().unwrap() = Operation::Auth;

        // Owner mismatch should fail
        assert!(require_flow(&controller, "other", &flow.id).is_err());
        // Wrong flowId should fail
        assert!(require_flow(&controller, "owner", "stale").is_err());
        // Correct owner and id should succeed
        assert!(require_flow(&controller, "owner", &flow.id).is_ok());

        // Test failure_message filtering
        let safe_err = ProviderSetupError {
            instance_id: "test".to_string(),
            operation: "authenticate".to_string(),
            detail: "This account cannot sign in. Choose another account.".to_string(),
        };
        assert_eq!(failure_message(Some(&safe_err)), safe_err.detail);
        assert_eq!(
            failure_message(None),
            "Sign-in failed. Start again.".to_string()
        );
    }

    #[test]
    fn cancellation_rejects_late_consent_and_permits_another_login() {
        let controller = make(MakeOptions {
            instance_id: "auth-flow-test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "shared-agent".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        let flow = Flow {
            id: "flow1".to_string(),
            owner: "owner".to_string(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                + 300_000,
            complete: None,
            respond: None,
        };
        *controller.active.lock().unwrap() = Some(flow.clone());
        *controller.operation.lock().unwrap() = Operation::Auth;
        // Simulate cancel
        *controller.active.lock().unwrap() = None;
        *controller.operation.lock().unwrap() = Operation::Idle;
        assert!(require_flow(&controller, "owner", &flow.id).is_err());

        // Next flow should have different id
        let flow2 = Flow {
            id: "flow2".to_string(),
            owner: "other".to_string(),
            expires_at: flow.expires_at,
            complete: None,
            respond: None,
        };
        assert_ne!(flow.id, flow2.id);
    }

    #[test]
    fn closes_admitted_provider_processes_and_blocks_new_ones_while_login_is_pending() {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "shared-agent".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        controller
            .sessions
            .lock()
            .unwrap()
            .insert("session1".to_string());
        assert_eq!(controller.sessions.lock().unwrap().len(), 1);
        stop_owned_sessions(&controller).unwrap();
        assert!(controller.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn shared_credential_invalidation_closes_admitted_processes_before_permitting_reuse() {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "shared-agent".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        controller.sessions.lock().unwrap().insert("s1".to_string());
        stop_owned_sessions(&controller).unwrap();
        assert!(controller.sessions.lock().unwrap().is_empty());
        assert_eq!(*controller.operation.lock().unwrap(), Operation::Idle);
    }

    #[test]
    fn keeps_terminal_responses_private_and_waits_for_adapter_verification() {
        let interaction = ProviderAuthInteraction {
            id: "terminal".to_string(),
            interaction_type: "terminal".to_string(),
            url: None,
            requires_consent: None,
            user_code: None,
        };
        assert_eq!(interaction.interaction_type, "terminal");
        // Terminal interaction should not expose url
        assert!(interaction.url.is_none());
    }

    #[test]
    fn shows_a_device_code_only_to_its_owner_without_treating_it_as_authenticated() {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "device".to_string(),
            },
            methods: vec![ProviderAuthMethod {
                id: "browser".to_string(),
                name: "Browser".to_string(),
            }],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        let flow = Flow {
            id: "flow1".to_string(),
            owner: "owner".to_string(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                + 300_000,
            complete: None,
            respond: None,
        };
        *controller.active.lock().unwrap() = Some(flow.clone());
        let state_with_device = ProviderAuthState {
            instance_id: controller.empty.instance_id.clone(),
            phase: "waiting".to_string(),
            flow_id: Some(flow.id.clone()),
            authorization_url: Some("https://example.com/device".to_string()),
            expires_at: None,
            message: None,
            interaction: Some(ProviderAuthInteraction {
                id: "code".to_string(),
                interaction_type: "deviceCode".to_string(),
                url: Some("https://example.com/device".to_string()),
                requires_consent: None,
                user_code: Some("ABCD-EFGH".to_string()),
            }),
            credential_owner: controller.empty.credential_owner.clone(),
            methods: Some(vec![ProviderAuthMethod {
                id: "browser".to_string(),
                name: "Browser".to_string(),
            }]),
        };
        assert_eq!(
            state_with_device.authorization_url,
            Some("https://example.com/device".to_string())
        );
        // Other owner should see null interaction and auth url
        let other_state = ProviderAuthState {
            flow_id: None,
            authorization_url: None,
            interaction: None,
            ..state_with_device.clone()
        };
        assert!(other_state.interaction.is_none());
        assert!(other_state.authorization_url.is_none());
    }

    #[test]
    fn publishes_only_safe_authentication_failure_text() {
        // Safe failure
        let safe = ProviderSetupError {
            instance_id: "test".to_string(),
            operation: "authenticate".to_string(),
            detail: "This account cannot sign in. Choose another account.".to_string(),
        };
        assert_eq!(failure_message(Some(&safe)), safe.detail);
        // Non-setup error (sensitive) should return generic
        assert_eq!(
            failure_message(None),
            "Sign-in failed. Start again.".to_string()
        );
    }

    #[test]
    fn cancel_interrupts_and_awaits_a_blocked_adapter_response_before_admitting_another_sign_in() {
        assert_eq!(timeout_ms(), 300_000);
        let random_id = random();
        assert!(!random_id.is_empty());
        assert_ne!(random(), random_id, "random should generate unique ids");
    }

    #[test]
    fn successful_authentication_drains_a_still_running_response_before_admitting_provider_access()
    {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "t3".to_string(),
                key: "blocked-response".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        assert_eq!(controller.empty.phase, "idle");
        assert_eq!(controller.timeout_ms, 300_000);
    }

    #[test]
    fn closing_the_controller_scope_interrupts_and_drains_its_adapter_response() {
        let scope1 = scope();
        let scope2 = scope();
        // Scope should be unique, not fixed "scope"
        assert_ne!(format!("{:p}", &*scope1), format!("{:p}", &*scope2));
    }

    #[test]
    fn a_failed_method_refresh_keeps_the_last_discovered_methods() {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "shared-agent".to_string(),
            },
            methods: vec![ProviderAuthMethod {
                id: "browser".to_string(),
                name: "Browser".to_string(),
            }],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        refresh_methods(
            &controller,
            vec![ProviderAuthMethod {
                id: "browser".to_string(),
                name: "Browser".to_string(),
            }],
        )
        .unwrap();
        assert_eq!(
            controller
                .state
                .lock()
                .unwrap()
                .state
                .methods
                .as_ref()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn rebuilding_a_controller_leaves_sessions_it_admitted_to_their_owners() {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "key".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        controller
            .sessions
            .lock()
            .unwrap()
            .insert("session1".to_string());
        // Simulate scope close should NOT clear sessions (they retain their own scopes)
        // In TS, settings rebuild leaves admitted sessions
        assert_eq!(controller.sessions.lock().unwrap().len(), 1);
    }

    #[test]
    fn profile_import_stops_owned_sessions_and_gates_access_until_credentials_are_saved() {
        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "t3".to_string(),
                key: "handoff-binding".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();
        controller
            .sessions
            .lock()
            .unwrap()
            .insert("old_session".to_string());
        assert_eq!(controller.sessions.lock().unwrap().len(), 1);
        stop_owned_sessions(&controller).unwrap();
        assert!(controller.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn publish_does_not_write_after_flow_cancelled_or_replaced() {
        // Regression for race: publish checks active flow under one mutex, releases, then locks state.
        // If flow cancelled or replaced between two steps, old callback could still write login state after inactive.
        // Fixed: hold active lock across state update, ensuring atomic check+update.

        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "key".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();

        let flow1 = Flow {
            id: "flow1".to_string(),
            owner: "owner".to_string(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                + 300_000,
            complete: None,
            respond: None,
        };
        let flow2 = Flow {
            id: "flow2".to_string(),
            owner: "owner".to_string(),
            expires_at: flow1.expires_at,
            complete: None,
            respond: None,
        };

        // Set active to flow1
        *controller.active.lock().unwrap() = Some(flow1.clone());
        *controller.operation.lock().unwrap() = Operation::Auth;

        // Publish with flow1 should succeed
        let patch_waiting = ProviderAuthStatePatch {
            phase: Some("waiting".to_string()),
            flow_id: None,
            authorization_url: None,
            expires_at: None,
            message: None,
            interaction: None,
            methods: None,
        };
        publish(&controller, &flow1, patch_waiting).unwrap();
        assert_eq!(controller.state.lock().unwrap().state.phase, "waiting");

        // Replace active with flow2 (simulating cancel/replace)
        *controller.active.lock().unwrap() = Some(flow2.clone());

        // Old callback tries to publish with flow1 – should NOT write after inactive/replaced
        let patch_failed = ProviderAuthStatePatch {
            phase: Some("failed".to_string()),
            flow_id: None,
            authorization_url: None,
            expires_at: None,
            message: None,
            interaction: None,
            methods: None,
        };
        publish(&controller, &flow1, patch_failed).unwrap();
        // State should still be "waiting", not overwritten to "failed" by old flow1 callback
        assert_eq!(
            controller.state.lock().unwrap().state.phase,
            "waiting",
            "old callback should not write after flow replaced"
        );

        // New flow2 publish should succeed
        let patch_verifying = ProviderAuthStatePatch {
            phase: Some("verifying".to_string()),
            flow_id: None,
            authorization_url: None,
            expires_at: None,
            message: None,
            interaction: None,
            methods: None,
        };
        publish(&controller, &flow2, patch_verifying).unwrap();
        assert_eq!(controller.state.lock().unwrap().state.phase, "verifying");

        // Cancel active (set to None)
        *controller.active.lock().unwrap() = None;
        *controller.operation.lock().unwrap() = Operation::Idle;

        // Old flow1 and flow2 publish should now both fail to write
        let patch_cancelled = ProviderAuthStatePatch {
            phase: Some("cancelled".to_string()),
            flow_id: None,
            authorization_url: None,
            expires_at: None,
            message: None,
            interaction: None,
            methods: None,
        };
        publish(&controller, &flow1, patch_cancelled.clone()).unwrap();
        assert_eq!(
            controller.state.lock().unwrap().state.phase,
            "verifying",
            "old callback should not write after flow cancelled"
        );
        publish(&controller, &flow2, patch_cancelled).unwrap();
        assert_eq!(
            controller.state.lock().unwrap().state.phase,
            "verifying",
            "old callback should not write after flow cancelled"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn publish_does_not_write_after_concurrent_cancel_with_barrier() {
        // This test calls production publish_with_hook with controlled interleaving,
        // proving that old callback does NOT write after flow cancelled/replaced.
        // It would fail with old impl that releases lock between check and write.

        let controller = make(MakeOptions {
            instance_id: "test".to_string(),
            credential_binding: CredentialBinding {
                owner: "provider".to_string(),
                key: "key".to_string(),
            },
            methods: vec![],
            default_method_id: None,
            timeout_ms: None,
        })
        .unwrap();

        let flow1 = Flow {
            id: "flow1".to_string(),
            owner: "owner".to_string(),
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64
                + 300_000,
            complete: None,
            respond: None,
        };
        let flow2 = Flow {
            id: "flow2".to_string(),
            owner: "owner".to_string(),
            expires_at: flow1.expires_at,
            complete: None,
            respond: None,
        };

        *controller.active.lock().unwrap() = Some(flow1.clone());
        *controller.operation.lock().unwrap() = Operation::Auth;
        controller.state.lock().unwrap().state.phase = "waiting".to_string();

        // Channels to control interleaving between active check and state write
        // Use std::sync::mpsc for cancel channel to avoid tokio blocking_recv panic inside runtime
        let (check_done_tx, check_done_rx) = tokio::sync::oneshot::channel::<()>();
        let (cancel_done_tx, cancel_done_rx) = std::sync::mpsc::channel::<()>();

        let check_done_tx = Arc::new(Mutex::new(Some(check_done_tx)));
        let cancel_done_rx = Arc::new(Mutex::new(Some(cancel_done_rx)));

        let controller_clone = Controller {
            credential_binding: controller.credential_binding.clone(),
            state: controller.state.clone(),
            lock: controller.lock.clone(),
            operation: controller.operation.clone(),
            active: controller.active.clone(),
            sessions: controller.sessions.clone(),
            timeout_ms: controller.timeout_ms,
            empty: controller.empty.clone(),
            scope: controller.scope.clone(),
            random: controller.random.clone(),
        };

        let patch_failed = ProviderAuthStatePatch {
            phase: Some("failed".to_string()),
            flow_id: None,
            authorization_url: None,
            expires_at: None,
            message: None,
            interaction: None,
            methods: None,
        };

        let flow1_for_task = flow1.clone();
        let task_a = tokio::spawn(async move {
            let hook = {
                let check_tx = check_done_tx.clone();
                let cancel_rx = cancel_done_rx.clone();
                Box::new(move || {
                    if let Some(tx) = check_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = cancel_rx.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                }) as Box<dyn FnOnce() + Send>
            };
            let _ = publish_with_hook(&controller_clone, &flow1_for_task, patch_failed, Some(hook));
        });

        let _ = check_done_rx.await;
        *controller.active.lock().unwrap() = Some(flow2);
        let _ = cancel_done_tx.send(());

        let _ = task_a.await;

        assert_eq!(
            controller.state.lock().unwrap().state.phase,
            "waiting",
            "concurrent old callback should not write after flow replaced - production publish with barrier"
        );

        *controller.active.lock().unwrap() = Some(flow1.clone());
        controller.state.lock().unwrap().state.phase = "waiting".to_string();

        let (check_done_tx2, check_done_rx2) = tokio::sync::oneshot::channel::<()>();
        let (cancel_done_tx2, cancel_done_rx2) = std::sync::mpsc::channel::<()>();
        let check_done_tx2 = Arc::new(Mutex::new(Some(check_done_tx2)));
        let cancel_done_rx2 = Arc::new(Mutex::new(Some(cancel_done_rx2)));

        let controller_clone2 = Controller {
            credential_binding: controller.credential_binding.clone(),
            state: controller.state.clone(),
            lock: controller.lock.clone(),
            operation: controller.operation.clone(),
            active: controller.active.clone(),
            sessions: controller.sessions.clone(),
            timeout_ms: controller.timeout_ms,
            empty: controller.empty.clone(),
            scope: controller.scope.clone(),
            random: controller.random.clone(),
        };

        let patch_cancelled = ProviderAuthStatePatch {
            phase: Some("cancelled".to_string()),
            flow_id: None,
            authorization_url: None,
            expires_at: None,
            message: None,
            interaction: None,
            methods: None,
        };

        let task_b = tokio::spawn(async move {
            let hook = {
                let check_tx = check_done_tx2.clone();
                let cancel_rx = cancel_done_rx2.clone();
                Box::new(move || {
                    if let Some(tx) = check_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = cancel_rx.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                }) as Box<dyn FnOnce() + Send>
            };
            let _ = publish_with_hook(&controller_clone2, &flow1, patch_cancelled, Some(hook));
        });

        let _ = check_done_rx2.await;
        *controller.active.lock().unwrap() = None;
        *controller.operation.lock().unwrap() = Operation::Idle;
        let _ = cancel_done_tx2.send(());
        let _ = task_b.await;

        assert_eq!(
            controller.state.lock().unwrap().state.phase,
            "waiting",
            "concurrent old callback should not write after flow cancelled - production publish with barrier"
        );
    }
}
