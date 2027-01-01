//! `OrtresdStorageCleanup.ts`, without the settings.

use std::sync::Arc;

use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Shape as _;
use ortres_orchestration::worktree_branch_sync::WorktreeBranchSync;
use serde_json::{Value, json};

use super::{Answer, Server};
use crate::orchestrator_host_ports::background::SharedWorktrees;
use crate::orchestrator_runtime::run::running;
use crate::workspace_paths::path_join;

/// An error where the threads do not run here: only a clear `false` lets a sweep remove a folder.
pub fn is_live(provider_session_id: &str) -> Answer {
    let threads = running()?;
    let is_live = (threads.runtime.provider_sessions).is_live(provider_session_id);
    Ok(Value::Bool(is_live))
}

impl Server {
    pub(super) fn cleanup_paths(&self) -> Value {
        let base = self.inputs.base_dir.as_str();
        let state = path_join(base, "userdata");
        json!({
            "baseDir": base,
            "stateDir": state,
            "worktreesDir": path_join(base, "worktrees"),
            "browserArtifactsDir": path_join(&state, "browser-artifacts"),
            "logsDir": path_join(&state, "logs"),
            "providerEventLogPath": path_join(
                &path_join(&path_join(&state, "logs"), "provider"),
                "events.log",
            ),
            "homeDirectory": self.inputs.home,
        })
    }

    pub(super) async fn reconcile_branch(&self, cwd: &str, ref_name: Option<&str>) -> Answer {
        let threads = running()?;
        let sync = WorktreeBranchSync {
            inputs: Arc::new(SharedWorktrees {
                sql: threads.runtime.stores.sql.clone(),
                orchestrator: Arc::clone(&threads.runtime.orchestrator),
                git: self.repositories.git()?,
            }),
            threads: threads.runtime.threads.management(),
        };
        let reconciled = sync.reconcile(cwd, ref_name).await;
        reconciled.map_err(|error| error.to_string())?;
        Ok(Value::Null)
    }
}
