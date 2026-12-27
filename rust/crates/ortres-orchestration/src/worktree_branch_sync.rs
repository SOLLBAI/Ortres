#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/WorktreeBranchSync.ts`: keeps the branch of every
//! thread that shares a worktree in step with the branch checked out there.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, FuturesUnordered};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde_json::{Value, json};

use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorError;
use crate::thread_management_inputs::ThreadDispatch;

pub trait WorktreeBranchSyncInputs: Send + Sync {
    /// `getThreadWorktreePaths`: (thread id, worktree path).
    fn get_thread_worktree_paths(
        &self,
        include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<(String, String)>, WriteCause>>;

    /// `realPath`, answering as Node's `fs.realPath` (no `\\?\` prefix on Windows). `None` when it
    /// fails.
    fn real_path<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Option<String>>;

    /// `currentBranch`: `None` for a detached HEAD.
    fn current_branch<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, WriteCause>>;

    /// `getShellSnapshot`, encoded.
    fn get_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, OrchestratorError>>;
}

/// An item of `streamBranchChanges`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchChange {
    pub cwd: String,
    pub ref_name: Option<String>,
}

pub struct WorktreeBranchSync {
    pub inputs: Arc<dyn WorktreeBranchSyncInputs>,
    pub threads: Arc<dyn ThreadDispatch>,
}

impl WorktreeBranchSync {
    /// `reconcile`.
    pub async fn reconcile(&self, cwd: &str, ref_name: Option<&str>) -> Result<(), WriteCause> {
        let Some(ref_name) = ref_name else {
            return Ok(());
        };
        let paths = self.inputs.get_thread_worktree_paths(true).await?;
        let mut seen = HashSet::new();
        let mut matching_paths = HashSet::new();
        for (_, worktree_path) in &paths {
            if !seen.insert(worktree_path.as_str()) {
                continue;
            }
            let matches = worktree_path == cwd
                || self.inputs.real_path(worktree_path).await.as_deref() == Some(cwd);
            if matches {
                matching_paths.insert(worktree_path.as_str());
            }
        }
        let mut thread_ids = Vec::new();
        let mut matching_threads = HashMap::new();
        for (thread_id, worktree_path) in &paths {
            if matching_paths.contains(worktree_path.as_str())
                && matching_threads
                    .insert(thread_id.as_str(), worktree_path.as_str())
                    .is_none()
            {
                thread_ids.push(thread_id.clone());
            }
        }
        if thread_ids.is_empty() {
            return Ok(());
        }
        let options = ShellRowOptions {
            thread_ids: Some(thread_ids),
            ..ShellRowOptions::default()
        };
        let snapshot = self.inputs.get_shell_snapshot(&options).await?;
        let sharing: Vec<&Value> = ["threads", "archivedThreads"]
            .into_iter()
            .filter_map(|list| snapshot[list].as_array())
            .flatten()
            .filter(|thread| {
                let path = thread["id"]
                    .as_str()
                    .and_then(|id| matching_threads.get(id).copied());
                path.is_some()
                    && thread["worktreePath"].as_str() == path
                    && thread["branch"].as_str() != Some(ref_name)
            })
            .collect();
        if sharing.is_empty() {
            return Ok(());
        }
        // Status events may queue behind a generated rename or another checkout.
        if self.inputs.current_branch(cwd).await?.as_deref() != Some(ref_name) {
            return Ok(());
        }
        for thread in sharing {
            let command = json!({
                "type": "thread.metadata.update",
                "commandId": random_uuid_v4(),
                "threadId": thread["id"],
                "branch": ref_name,
                "expectedBranch": thread["branch"],
                "expectedWorktreePath": thread["worktreePath"],
            });
            if let Err(cause) = self.threads.dispatch(&command).await {
                if cause.tag() != "OrchestratorDispatchError" {
                    return Err(Box::new(cause));
                }
                let thread_id = thread["id"].as_str().unwrap_or_default();
                tracing::warn!(thread_id, %cause, "Worktree branch update was rejected");
            }
        }
        Ok(())
    }

    /// `layer`. Each update waits on its thread's lock, so a busy thread delays only its own
    /// worktree: changes of one `cwd` run in order of arrival, those of others beside them.
    /// Dropping the future stops the reconciles under way.
    pub async fn run(self: Arc<Self>, mut changes: BoxStream<'static, BranchChange>) {
        // A `cwd` is a key while one of its reconciles is under way.
        let mut waiting: HashMap<String, VecDeque<Option<String>>> = HashMap::new();
        let mut running = FuturesUnordered::new();
        let mut open = true;
        loop {
            tokio::select! {
                change = changes.next(), if open => match change {
                    Some(BranchChange { cwd, ref_name }) => match waiting.entry(cwd) {
                        Entry::Occupied(mut queued) => queued.get_mut().push_back(ref_name),
                        Entry::Vacant(idle) => {
                            running.push(self.reconcile_logged(idle.key().clone(), ref_name));
                            idle.insert(VecDeque::new());
                        }
                    },
                    None => open = false,
                },
                Some(cwd) = running.next() => {
                    match waiting.get_mut(&cwd).and_then(VecDeque::pop_front) {
                        Some(ref_name) => running.push(self.reconcile_logged(cwd, ref_name)),
                        None => {
                            waiting.remove(&cwd);
                        }
                    }
                }
                else => return,
            }
        }
    }

    async fn reconcile_logged(&self, cwd: String, ref_name: Option<String>) -> String {
        if let Err(cause) = self.reconcile(&cwd, ref_name.as_deref()).await {
            tracing::warn!(%cwd, %cause, "Failed to reconcile worktree branch");
        }
        cwd
    }
}

#[cfg(test)]
#[path = "worktree_branch_sync_tests.rs"]
mod tests;
