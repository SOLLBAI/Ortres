//! The checkpoint scope that a run starts with.

use super::prelude::*;
use crate::runtime_policy::{RuntimePolicyResolveInput, RuntimePolicyThread};

/// The input of [`Orchestrator::prepare_run_scope`].
pub(crate) struct PrepareRunScope<'a> {
    pub command: &'a Value,
    pub thread: &'a Value,
    pub model_selection: &'a Value,
    pub run_id: &'a str,
    pub root_node_id: &'a str,
    pub provider_thread_id: &'a str,
    /// The folder of the provider session the run continues, where TypeScript falls back to it.
    pub session_cwd: Option<&'a str>,
    pub created_at: &'a str,
}

impl Orchestrator {
    /// `runtimePolicy.resolve` and then `checkpointService.prepareRootRunScope`, in the folder the
    /// policy answers. Every start of a run does both.
    pub(crate) async fn prepare_run_scope(&self, input: PrepareRunScope<'_>) -> Dispatched<Value> {
        let PrepareRunScope {
            command, thread, ..
        } = input;
        let decode = |cause: serde_json::Error| map_dispatch_error(command)(cause);
        let resolved = self
            .services
            .runtime_policy
            .resolve(RuntimePolicyResolveInput {
                thread: RuntimePolicyThread {
                    id: required(thread, "id").to_owned(),
                    project_id: required(thread, "projectId").to_owned(),
                    runtime_mode: serde_json::from_value(thread["runtimeMode"].clone())
                        .map_err(decode)?,
                    interaction_mode: serde_json::from_value(thread["interactionMode"].clone())
                        .map_err(decode)?,
                    worktree_path: text(thread, "worktreePath").map(str::to_owned),
                },
                model_selection: serde_json::from_value(input.model_selection.clone())
                    .map_err(decode)?,
            })
            .await
            .map_err(map_dispatch_error(command))?;
        let cwd = resolved
            .cwd
            .as_deref()
            .or(input.session_cwd)
            .or_else(|| text(thread, "worktreePath"))
            .unwrap_or(&self.services.cwd);
        Ok(make_root_run_scope(RootRunScopeInput {
            thread_id: required(thread, "id"),
            run_id: input.run_id,
            root_node_id: input.root_node_id,
            provider_thread_id: input.provider_thread_id,
            cwd,
            created_at: input.created_at,
        }))
    }
}
