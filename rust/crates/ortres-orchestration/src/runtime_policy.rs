#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/RuntimePolicy.ts`.
//!
//! The project store, the provider instances and the workspace folder resolution are inputs: this
//! crate cannot use `ortresd`.

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2RuntimeWorkspace, ProviderInteractionMode,
    RuntimeMode,
};
use ortres_provider::provider_options::ModelSelection;
use serde_json::Value;

use crate::dispatch_mode_limit;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimePolicyV2Error {
    /// `RuntimePolicyResolveError`.
    Resolve {
        project_id: String,
        provider_instance_id: String,
        cause: Option<String>,
    },
    /// `RuntimePolicyAboveCeilingError`: a turn would start in a mode above the policy's ceiling.
    /// The orchestrator refuses those at dispatch; this catches the ones it never saw.
    AboveCeiling {
        thread_id: String,
        runtime_mode: RuntimeMode,
        max_runtime_mode: RuntimeMode,
        organization: String,
    },
}

impl RuntimePolicyV2Error {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Resolve { .. } => "RuntimePolicyResolveError",
            Self::AboveCeiling { .. } => "RuntimePolicyAboveCeilingError",
        }
    }
}

/// `isRuntimePolicyAboveCeilingError`.
pub fn is_runtime_policy_above_ceiling_error(error: &RuntimePolicyV2Error) -> bool {
    matches!(error, RuntimePolicyV2Error::AboveCeiling { .. })
}

/// `managedRuntimeModeCeilingMessage`.
pub(crate) fn ceiling_message(organization: &str, ceiling: RuntimeMode) -> String {
    let label = match ceiling {
        RuntimeMode::ApprovalRequired => "Supervised",
        RuntimeMode::AutoAcceptEdits => "Auto-accept edits",
        RuntimeMode::Auto => "Auto",
        RuntimeMode::FullAccess => "Full access",
    };
    format!("{organization} limits threads to {label}.")
}

impl std::fmt::Display for RuntimePolicyV2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Resolve {
                project_id,
                provider_instance_id,
                ..
            } => write!(
                f,
                "Failed to resolve runtime policy for provider instance {provider_instance_id} in project {project_id}."
            ),
            Self::AboveCeiling {
                max_runtime_mode,
                organization,
                ..
            } => write!(
                f,
                "{} Switch this thread's mode to continue.",
                ceiling_message(organization, *max_runtime_mode)
            ),
        }
    }
}

impl std::error::Error for RuntimePolicyV2Error {}

/// `RuntimePolicyV2Override`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuntimePolicyV2Override {
    pub cwd: Option<String>,
    pub approval_policy: Option<Value>,
    pub sandbox_policy: Option<Value>,
    /// The policy declares no `reasoningEffort`, so nothing carries this.
    pub reasoning_effort: Option<String>,
}

/// The members of `OrchestrationV2AppThread` the policy reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePolicyThread {
    pub id: String,
    pub project_id: String,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    pub worktree_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RuntimePolicyResolveInput {
    pub thread: RuntimePolicyThread,
    pub model_selection: ModelSelection,
}

pub type ResolvedRuntimePolicy = Result<ProviderAdapterV2RuntimePolicy, RuntimePolicyV2Error>;

/// `RuntimePolicyV2Shape`.
pub trait RuntimePolicyV2: Send + Sync {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, ResolvedRuntimePolicy>;
}

/// The members of the managed policy the ceiling uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRuntimeCeiling {
    pub organization: String,
    pub max_runtime_mode: Option<RuntimeMode>,
}

/// `providerRuntimeMode`.
pub fn provider_runtime_mode(
    runtime_mode: RuntimeMode,
    supported_runtime_modes: Option<&[RuntimeMode]>,
) -> RuntimeMode {
    match supported_runtime_modes {
        Some(modes) if !modes.is_empty() && !modes.contains(&runtime_mode) => [
            RuntimeMode::ApprovalRequired,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::Auto,
            RuntimeMode::FullAccess,
        ]
        .into_iter()
        .find(|mode| modes.contains(mode))
        .unwrap_or(RuntimeMode::ApprovalRequired),
        _ => runtime_mode,
    }
}

fn limit_mode(mode: RuntimeMode) -> dispatch_mode_limit::RuntimeMode {
    match mode {
        RuntimeMode::ApprovalRequired => dispatch_mode_limit::RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits => dispatch_mode_limit::RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto => dispatch_mode_limit::RuntimeMode::Auto,
        RuntimeMode::FullAccess => dispatch_mode_limit::RuntimeMode::FullAccess,
    }
}

fn refuse_above_ceiling(
    managed_policy: Option<&ManagedRuntimeCeiling>,
    thread: &RuntimePolicyThread,
) -> Result<(), RuntimePolicyV2Error> {
    let Some(policy) = managed_policy else {
        return Ok(());
    };
    match policy.max_runtime_mode {
        Some(max_runtime_mode)
            if dispatch_mode_limit::is_runtime_mode_above(
                limit_mode(thread.runtime_mode),
                Some(limit_mode(max_runtime_mode)),
            ) =>
        {
            Err(RuntimePolicyV2Error::AboveCeiling {
                thread_id: thread.id.clone(),
                runtime_mode: thread.runtime_mode,
                max_runtime_mode,
                organization: policy.organization.clone(),
            })
        }
        _ => Ok(()),
    }
}

struct EnforcingCeiling {
    base: Arc<dyn RuntimePolicyV2>,
    managed_policy: Option<ManagedRuntimeCeiling>,
}

impl RuntimePolicyV2 for EnforcingCeiling {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, ResolvedRuntimePolicy> {
        match refuse_above_ceiling(self.managed_policy.as_ref(), &input.thread) {
            Ok(()) => self.base.resolve(input),
            Err(error) => std::future::ready(Err(error)).boxed(),
        }
    }
}

/// `layerEnforcingCeiling`: lays the policy's ceiling over another runtime policy.
pub fn enforcing_ceiling(
    base: Arc<dyn RuntimePolicyV2>,
    managed_policy: Option<ManagedRuntimeCeiling>,
) -> Arc<dyn RuntimePolicyV2> {
    Arc::new(EnforcingCeiling {
        base,
        managed_policy,
    })
}

/// What `layerFromProjectStore` takes from other services.
pub trait RuntimePolicySources: Send + Sync {
    /// `ProjectStoreV2.get`: the project's `workspaceRoot`, or `None` if there is no project.
    fn workspace_root(
        &self,
        project_id: &str,
    ) -> BoxFuture<'static, Result<Option<String>, String>>;

    /// The instance snapshot's `supportedRuntimeModes`; `None` without an instance or the field.
    fn supported_runtime_modes(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Option<Vec<RuntimeMode>>>;

    /// `WorkspaceFolders.forThread`.
    fn workspace_for_thread(
        &self,
        project_id: &str,
        worktree_path: Option<&str>,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimeWorkspace, String>>;
}

struct FromProjectStore {
    sources: Arc<dyn RuntimePolicySources>,
    managed_policy: Option<ManagedRuntimeCeiling>,
}

impl RuntimePolicyV2 for FromProjectStore {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, ResolvedRuntimePolicy> {
        let sources = Arc::clone(&self.sources);
        let managed_policy = self.managed_policy.clone();
        async move {
            let RuntimePolicyResolveInput {
                thread,
                model_selection,
            } = input;
            refuse_above_ceiling(managed_policy.as_ref(), &thread)?;
            let supported = sources
                .supported_runtime_modes(&model_selection.instance_id)
                .await;
            let resolve_error = |cause: String| RuntimePolicyV2Error::Resolve {
                project_id: thread.project_id.clone(),
                provider_instance_id: model_selection.instance_id.clone(),
                cause: Some(cause),
            };
            let cwd = match &thread.worktree_path {
                Some(path) => path.clone(),
                None => sources
                    .workspace_root(&thread.project_id)
                    .await
                    .map_err(resolve_error)?
                    .ok_or_else(|| resolve_error("Project not found.".to_owned()))?,
            };
            // The turn can still run in its own cwd, as a single-folder thread does.
            let workspace = sources
                .workspace_for_thread(&thread.project_id, thread.worktree_path.as_deref())
                .await
                .inspect_err(|cause| {
                    tracing::warn!(%cause, "Could not resolve the thread's tracked folders.");
                })
                .ok()
                .filter(|workspace| !workspace.folders.is_empty());
            Ok(ProviderAdapterV2RuntimePolicy {
                runtime_mode: provider_runtime_mode(thread.runtime_mode, supported.as_deref()),
                interaction_mode: thread.interaction_mode,
                cwd: Some(cwd),
                approval_policy: None,
                sandbox_policy: None,
                max_runtime_mode: managed_policy.and_then(|policy| policy.max_runtime_mode),
                workspace,
            })
        }
        .boxed()
    }
}

/// `layerFromProjectStore`. The ceiling is the orchestrator's, fixed for the server's life.
pub fn from_project_store(
    sources: Arc<dyn RuntimePolicySources>,
    managed_policy: Option<ManagedRuntimeCeiling>,
) -> Arc<dyn RuntimePolicyV2> {
    Arc::new(FromProjectStore {
        sources,
        managed_policy,
    })
}

struct WithOverride {
    base: Arc<dyn RuntimePolicyV2>,
    overrides: RuntimePolicyV2Override,
}

impl RuntimePolicyV2 for WithOverride {
    fn resolve(
        &self,
        input: RuntimePolicyResolveInput,
    ) -> BoxFuture<'static, ResolvedRuntimePolicy> {
        let resolved = self.base.resolve(input);
        let overrides = self.overrides.clone();
        async move {
            let mut policy = resolved.await?;
            if let Some(cwd) = overrides.cwd {
                policy.cwd = Some(cwd);
            }
            if let Some(approval_policy) = overrides.approval_policy {
                policy.approval_policy = Some(approval_policy);
            }
            if let Some(sandbox_policy) = overrides.sandbox_policy {
                policy.sandbox_policy = Some(sandbox_policy);
            }
            Ok(policy)
        }
        .boxed()
    }
}

/// `layerWithOverride`.
pub fn with_override(
    base: Arc<dyn RuntimePolicyV2>,
    overrides: RuntimePolicyV2Override,
) -> Arc<dyn RuntimePolicyV2> {
    Arc::new(WithOverride { base, overrides })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_provider::provider_adapter_input::ProviderAdapterV2RuntimeWorkspaceFolder;
    use ortres_provider::server_client_policy::{
        AcpPermissionDisposition, AcpRuntimePolicy, acp_permission_disposition,
    };
    use serde_json::json;

    use super::*;

    fn tracked_workspace() -> ProviderAdapterV2RuntimeWorkspace {
        let folder =
            |name: &str, path: &str, is_git_repository| ProviderAdapterV2RuntimeWorkspaceFolder {
                name: name.to_owned(),
                path: path.to_owned(),
                is_git_repository,
            };
        ProviderAdapterV2RuntimeWorkspace {
            folders: vec![
                folder("api", "/project-root/api", true),
                folder("docs", "/elsewhere/docs", false),
            ],
            extra_roots: vec!["/elsewhere/docs".to_owned()],
        }
    }

    struct Sources;

    impl RuntimePolicySources for Sources {
        fn workspace_root(
            &self,
            project_id: &str,
        ) -> BoxFuture<'static, Result<Option<String>, String>> {
            let root = (project_id != "project:missing").then(|| "/project-root".to_owned());
            std::future::ready(Ok(root)).boxed()
        }

        fn supported_runtime_modes(
            &self,
            instance_id: &str,
        ) -> BoxFuture<'static, Option<Vec<RuntimeMode>>> {
            use RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};
            let modes = match instance_id {
                "grok" => Some(vec![ApprovalRequired, Auto, FullAccess]),
                "antigravity" => Some(vec![ApprovalRequired, AutoAcceptEdits, FullAccess]),
                _ => None,
            };
            std::future::ready(modes).boxed()
        }

        fn workspace_for_thread(
            &self,
            _project_id: &str,
            worktree_path: Option<&str>,
        ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimeWorkspace, String>> {
            let workspace = match worktree_path {
                None => tracked_workspace(),
                Some(_) => ProviderAdapterV2RuntimeWorkspace::default(),
            };
            std::future::ready(Ok(workspace)).boxed()
        }
    }

    fn input(
        instance_id: &str,
        runtime_mode: RuntimeMode,
        worktree_path: Option<&str>,
    ) -> RuntimePolicyResolveInput {
        RuntimePolicyResolveInput {
            thread: RuntimePolicyThread {
                id: "thread:runtime-policy".to_owned(),
                project_id: "project:runtime-policy".to_owned(),
                runtime_mode,
                interaction_mode: ProviderInteractionMode::Default,
                worktree_path: worktree_path.map(str::to_owned),
            },
            model_selection: ModelSelection {
                instance_id: instance_id.to_owned(),
                model: "test-model".to_owned(),
                options: None,
            },
        }
    }

    fn policy() -> Arc<dyn RuntimePolicyV2> {
        from_project_store(Arc::new(Sources), None)
    }

    fn disposition(policy: &ProviderAdapterV2RuntimePolicy) -> AcpPermissionDisposition {
        let acp: AcpRuntimePolicy =
            serde_json::from_value(serde_json::to_value(policy).expect("policy"))
                .expect("ACP policy");
        acp_permission_disposition(
            &acp,
            &json!({
                "sessionId": "session-1",
                "toolCall": { "toolCallId": "command-1", "title": "Run command", "kind": "execute" },
                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
            }),
        )
    }

    // RuntimePolicy.test.ts:168
    #[tokio::test]
    async fn asks_for_antigravity_command_approval_when_a_stored_auto_thread_falls_back() {
        let policy = policy();
        let resolve = |mode| policy.resolve(input("antigravity", mode, None));
        let auto = resolve(RuntimeMode::Auto).await.expect("auto");
        assert_eq!(auto.runtime_mode, RuntimeMode::ApprovalRequired);
        assert_eq!(disposition(&auto), AcpPermissionDisposition::Ask);
        let edits = resolve(RuntimeMode::AutoAcceptEdits).await.expect("edits");
        assert_eq!(disposition(&edits), AcpPermissionDisposition::Ask);
        let full = resolve(RuntimeMode::FullAccess).await.expect("full");
        assert_eq!(disposition(&full), AcpPermissionDisposition::Allow);
    }

    // RuntimePolicy.test.ts:190
    #[tokio::test]
    async fn runs_a_mode_the_provider_does_not_offer_in_supervised() {
        let policy = policy();
        for (instance, asked, resolved) in [
            (
                "grok",
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::ApprovalRequired,
            ),
            ("grok", RuntimeMode::Auto, RuntimeMode::Auto),
            ("grok", RuntimeMode::FullAccess, RuntimeMode::FullAccess),
            (
                "codex",
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::AutoAcceptEdits,
            ),
        ] {
            let found = policy.resolve(input(instance, asked, None)).await;
            assert_eq!(found.expect("policy").runtime_mode, resolved);
        }
    }

    // RuntimePolicy.test.ts:209
    #[tokio::test]
    async fn carries_tracked_folders_only_for_a_thread_in_the_projects_own_checkout() {
        let policy = policy();
        let resolve = |worktree| policy.resolve(input("codex", RuntimeMode::FullAccess, worktree));
        let own = resolve(None).await.expect("own checkout");
        assert_eq!(own.workspace, Some(tracked_workspace()));
        assert_eq!(own.cwd.as_deref(), Some("/project-root"));
        let worktree = resolve(Some("/work")).await.expect("worktree");
        assert_eq!(worktree.workspace, None);
        assert_eq!(worktree.cwd.as_deref(), Some("/work"));
    }

    // RuntimePolicy.test.ts:261
    #[tokio::test]
    async fn refuses_to_start_a_turn_above_the_ceiling() {
        let policy = from_project_store(
            Arc::new(Sources),
            Some(ManagedRuntimeCeiling {
                organization: "Example Corp".to_owned(),
                max_runtime_mode: Some(RuntimeMode::AutoAcceptEdits),
            }),
        );
        let resolve = |mode| policy.resolve(input("codex", mode, Some("/work")));
        let refused = resolve(RuntimeMode::FullAccess).await.expect_err("refused");
        assert!(is_runtime_policy_above_ceiling_error(&refused));
        assert_eq!(refused.tag(), "RuntimePolicyAboveCeilingError");
        assert_eq!(
            refused.to_string(),
            "Example Corp limits threads to Auto-accept edits. Switch this thread's mode to continue."
        );
        let allowed = resolve(RuntimeMode::AutoAcceptEdits)
            .await
            .expect("allowed");
        assert_eq!(allowed.runtime_mode, RuntimeMode::AutoAcceptEdits);
        assert_eq!(allowed.max_runtime_mode, Some(RuntimeMode::AutoAcceptEdits));
    }

    #[tokio::test]
    async fn reports_a_missing_project_and_applies_the_ceiling_and_override_over_a_base() {
        let mut missing = input("codex", RuntimeMode::FullAccess, None);
        missing.thread.project_id = "project:missing".to_owned();
        let error = policy().resolve(missing).await.expect_err("no project");
        assert_eq!(
            error.to_string(),
            "Failed to resolve runtime policy for provider instance codex in project project:missing."
        );

        let overridden = with_override(
            policy(),
            RuntimePolicyV2Override {
                cwd: Some("/override".to_owned()),
                approval_policy: Some(json!("never")),
                ..RuntimePolicyV2Override::default()
            },
        );
        let limited = enforcing_ceiling(
            overridden,
            Some(ManagedRuntimeCeiling {
                organization: "Example Corp".to_owned(),
                max_runtime_mode: Some(RuntimeMode::Auto),
            }),
        );
        let resolved = limited
            .resolve(input("codex", RuntimeMode::Auto, None))
            .await
            .expect("policy");
        assert_eq!(resolved.cwd.as_deref(), Some("/override"));
        assert_eq!(resolved.approval_policy, Some(json!("never")));
        assert_eq!(resolved.sandbox_policy, None);
        let refused = limited
            .resolve(input("codex", RuntimeMode::FullAccess, None))
            .await;
        assert!(is_runtime_policy_above_ceiling_error(
            &refused.expect_err("above")
        ));
    }
}
