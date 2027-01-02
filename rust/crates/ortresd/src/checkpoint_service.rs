#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/CheckpointService.ts`: here what a rollback calls, in
//! [`capture`] what a run calls. `prepareRootRunScope` is in the orchestrator's `root_scope`.

mod capture;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::{StreamExt, stream};
use ortres_forge::git_checkpoints::CaptureHeadInput;
use ortres_fs::read_file::separator;
use ortres_orchestration::checkpoint_rollback_service::service::RollbackCheckpoints;
use ortres_orchestration::run_execution_service::RunExecutionCause;
use ortres_orchestration::sql_client::Clock;
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_shared::keyed_lock::{self, KeyedLock};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::checkpoint_turn_range::{checkpoint_ref_for_scope_ordinal, scope_ref, turn_start_ref};
use crate::known_workspaces::is_within_root;
use crate::project::project_service::blocking;
use crate::workspace::workspace_folders::{
    FolderFileSystem, HostFolderFileSystem, ThreadFolder, WorkspaceFolders, WorkspaceFoldersError,
    parse_gitmodules_paths,
};
use crate::workspace::workspace_lease::outlive;
use crate::workspace_paths::{path_relative, path_resolve};
use crate::worktrees_directory::join;

/// Git processes are already capped server-wide; this keeps one thread from taking every slot.
const REPOSITORY_SCOPE_CONCURRENCY: usize = 6;
const REF_UNAVAILABLE: &str = "Checkpoint ref is unavailable.";

/// `CaptureCheckpointInput` without `previousCheckpointRef`, and `RestoreCheckpointInput` without
/// `fallbackToHead`, which no rollback sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointFolder {
    pub cwd: String,
    pub checkpoint_ref: String,
    /// Folders below `cwd` (relative, `/`-separated) that are left as they are.
    pub exclude_paths: Vec<String>,
}

/// `fromCheckpointRef` and `toCheckpointRef` of a comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRange {
    pub cwd: String,
    pub from: String,
    pub to: String,
}

/// `apps/server/src/checkpointing/CheckpointStore.ts`. An error is the `CheckpointStoreError` as
/// JSON.
///
/// The app's is [`crate::vcs_checkpoint_store::VcsCheckpointStore`].
///
/// Dropping a future must end the Git it started, before the drop returns: the folder is put back
/// right after. `ortres_forge::git::ended_on_drop` does that. It blocks the thread for as long.
pub trait CheckpointStore: Send + Sync {
    /// Fails on a repository that Git cannot read.
    fn is_git_repository<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<bool, Value>>;

    /// The commit the folder matches exactly.
    fn resolve_clean_head<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>>;

    fn has_checkpoint_ref<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_ref: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>>;

    /// Whether the working tree matches the snapshot, so a turn start needs no snapshot of its own.
    fn working_tree_matches_checkpoint<'a>(
        &'a self,
        _cwd: &'a str,
        _checkpoint_ref: &'a str,
        _exclude_paths: &'a [String],
    ) -> BoxFuture<'a, Result<bool, Value>> {
        Box::pin(async move { Ok(true) })
    }

    fn capture_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
        previous_ref: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Value>>;

    /// Like `capture_checkpoint`, also naming the untracked paths left out for their size.
    fn capture_checkpoint_with_skipped<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
        previous_ref: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<String>, Value>> {
        Box::pin(async move {
            self.capture_checkpoint(folder, previous_ref)
                .await
                .map(|()| Vec::new())
        })
    }

    /// Snapshots a commit the folder matched, without reading the folder.
    fn capture_head_checkpoint<'a>(
        &'a self,
        input: &'a CaptureHeadInput,
    ) -> BoxFuture<'a, Result<(), Value>>;

    /// `diffCheckpoints` with `format: "numstat"`, whitespace changes included.
    fn numstat<'a>(
        &'a self,
        range: &'a CheckpointRange,
        exclude_paths: &'a [String],
    ) -> BoxFuture<'a, Result<String, Value>>;

    /// `None` when nothing tells what the turn wrote from what Git brought in.
    fn list_authored_paths<'a>(
        &'a self,
        range: &'a CheckpointRange,
    ) -> BoxFuture<'a, Result<Option<HashSet<String>>, Value>>;

    /// `false` when the ref is not there.
    fn restore_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
    ) -> BoxFuture<'a, Result<bool, Value>>;

    fn delete_checkpoint_refs<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_refs: &'a [String],
    ) -> BoxFuture<'a, Result<(), Value>>;
}

/// What the service takes from its context.
pub struct CheckpointServiceDeps {
    pub store: Arc<dyn CheckpointStore>,
    pub workspace_folders: WorkspaceFolders,
    pub now: Clock,
}

struct Service {
    deps: CheckpointServiceDeps,
    workspace_locks: KeyedLock<String>,
    known: Mutex<capture::Known>,
}

/// `CheckpointServiceV2`.
#[derive(Clone)]
pub struct CheckpointService(Arc<Service>);

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// `CheckpointRestoreError`.
fn restore_error((scope, checkpoint): &(Value, Value), cause: Value) -> Value {
    let scope_id = text(&scope["id"]);
    let ordinal = checkpoint["ordinalWithinScope"].to_string();
    json!({
        "_tag": "CheckpointRestoreError",
        "scopeId": scope_id,
        "checkpointId": allocate::checkpoint(scope_id, &ordinal),
        "cause": cause,
    })
}

/// `nestedScopePaths`: per scope, the other scopes' folders inside its own.
///
/// A scope leaves a folder that has its own scope to that scope, so a clone inside another checkout
/// is not also recorded as that checkout's gitlink. A submodule stays: its gitlink is the commit
/// its repository pins, which belongs to that repository's changes. Real paths, since a folder can
/// be reached through a symlink.
fn nested_scope_paths(
    file_system: &dyn FolderFileSystem,
    scopes: &[(String, String)],
) -> HashMap<String, Vec<String>> {
    let resolved: Vec<_> = (scopes.iter())
        .map(|(id, cwd)| {
            let real = file_system.real_path(cwd);
            (id, real.unwrap_or_else(|_| path_resolve(&[cwd])))
        })
        .collect();
    let mut nested = HashMap::new();
    for (id, outer) in &resolved {
        let mut inside: Vec<String> = Vec::new();
        for (_, inner) in &resolved {
            let relative = path_relative(outer, inner).replace(separator(), "/");
            if !relative.is_empty() && is_within_root(inner, outer) && !inside.contains(&relative) {
                inside.push(relative);
            }
        }
        if inside.is_empty() {
            continue;
        }
        let declared = file_system.read_file_string(&join(outer, ".gitmodules"));
        let submodules = parse_gitmodules_paths(&declared.unwrap_or_default());
        inside.retain(|relative| !submodules.contains(relative));
        if !inside.is_empty() {
            nested.insert((*id).clone(), inside);
        }
    }
    nested
}

async fn resolve_nested_scope_paths(scopes: &[Value]) -> HashMap<String, Vec<String>> {
    let folders: Vec<_> = (scopes.iter())
        .map(|scope| {
            (
                text(&scope["id"]).to_owned(),
                text(&scope["cwd"]).to_owned(),
            )
        })
        .collect();
    blocking(move || nested_scope_paths(&HostFolderFileSystem, &folders)).await
}

/// What a restore did so far, for putting it back.
#[derive(Default)]
struct Rewound {
    snapshots: Vec<CheckpointFolder>,
}

impl Service {
    /// What `restore` refuses before any folder changes.
    async fn check(&self, targets: &[(Value, Value)]) -> Result<(), Value> {
        for target in targets {
            let (scope, checkpoint) = target;
            let status = text(&checkpoint["status"]);
            if status != "ready" {
                let cause = format!("Checkpoint status is {status}.");
                return Err(restore_error(target, cause.into()));
            }
            let (cwd, checkpoint_ref) = (text(&scope["cwd"]), text(&checkpoint["ref"]));
            let exists = self.deps.store.has_checkpoint_ref(cwd, checkpoint_ref);
            if !(exists.await).map_err(|cause| restore_error(target, cause))? {
                return Err(restore_error(target, REF_UNAVAILABLE.into()));
            }
        }
        Ok(())
    }

    async fn rewind_folder(
        &self,
        (scope, checkpoint): &(Value, Value),
        nested: &HashMap<String, Vec<String>>,
        rewound: &mut Rewound,
    ) -> Result<(), Value> {
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let store = &self.deps.store;
        let pre_rewind = CheckpointFolder {
            cwd: cwd.to_owned(),
            checkpoint_ref: scope_ref(id, "pre-rewind"),
            exclude_paths: nested.get(id).cloned().unwrap_or_default(),
        };
        // One an earlier failed rewind left is still the only copy of how the folder was.
        let kept = store.has_checkpoint_ref(cwd, &pre_rewind.checkpoint_ref);
        if !kept.await? {
            store.capture_checkpoint(&pre_rewind, None).await?;
        }
        let target = CheckpointFolder {
            checkpoint_ref: text(&checkpoint["ref"]).to_owned(),
            ..pre_rewind.clone()
        };
        rewound.snapshots.push(pre_rewind);
        self.known().forget_repository(id);
        match store.restore_checkpoint(&target).await? {
            true => Ok(()),
            false => Err(REF_UNAVAILABLE.into()),
        }
    }

    async fn rewind(
        &self,
        targets: &[(Value, Value)],
        scopes: Vec<Value>,
        rewound: &mut Rewound,
    ) -> Result<(), Value> {
        self.check(targets).await?;
        let nested = resolve_nested_scope_paths(&scopes).await;
        for target in targets {
            let cwd = text(&target.0["cwd"]).to_owned();
            let rewind = self.rewind_folder(target, &nested, rewound);
            let done = self.workspace_locks.with_lock(cwd, rewind).await;
            done.map_err(|cause| restore_error(target, cause))?;
        }
        Ok(())
    }

    /// `restore`. It must reach its end, so it runs apart from its caller; `interrupted` resolves
    /// when the caller is gone.
    async fn restore(
        &self,
        targets: Vec<(Value, Value)>,
        scopes: Vec<Value>,
        interrupted: oneshot::Receiver<()>,
    ) -> Result<(), Value> {
        let mut rewound = Rewound::default();
        let restored = tokio::select! {
            biased;
            _ = interrupted => Err(Value::Null),
            restored = self.rewind(&targets, scopes, &mut rewound) => restored,
        };
        let store = &self.deps.store;
        // A snapshot that could not be put back is the only copy of the folder's pre-rewind state.
        let mut unrecovered = HashSet::new();
        if restored.is_err() {
            for snapshot in rewound.snapshots.iter().rev() {
                let put_back = store.restore_checkpoint(snapshot);
                let put_back = self
                    .workspace_locks
                    .with_lock(snapshot.cwd.clone(), put_back);
                if let Err(cause) = put_back.await {
                    tracing::warn!(
                        cwd = snapshot.cwd,
                        pre_rewind_ref = snapshot.checkpoint_ref,
                        %cause,
                        "A failed rewind left a folder partly restored"
                    );
                    unrecovered.insert(&snapshot.checkpoint_ref);
                }
            }
        }
        for snapshot in &rewound.snapshots {
            if !unrecovered.contains(&snapshot.checkpoint_ref) {
                let refs = std::slice::from_ref(&snapshot.checkpoint_ref);
                let _ = store.delete_checkpoint_refs(&snapshot.cwd, refs).await;
            }
        }
        restored
    }

    async fn repository_folders(
        &self,
        project_id: &str,
        worktree_path: Option<&str>,
    ) -> Result<Vec<ThreadFolder>, WorkspaceFoldersError> {
        let folders = &self.deps.workspace_folders;
        let workspace = folders.for_thread(project_id, worktree_path).await?;
        let submodules = folders.submodules(project_id, worktree_path, &workspace.folders);
        let submodules = submodules.await?;
        let repositories =
            (workspace.folders.into_iter()).filter(|folder| folder.is_git_repository);
        Ok(repositories.chain(submodules).collect())
    }

    async fn repository_scopes_if_readable(
        &self,
        root_scope: &Value,
        project_id: &str,
        worktree_path: Option<&str>,
    ) -> Option<Vec<Value>> {
        let thread_id = text(&root_scope["threadId"]);
        let folders = match self.repository_folders(project_id, worktree_path).await {
            Ok(folders) => folders,
            Err(cause) => {
                tracing::warn!(
                    thread_id,
                    %cause,
                    "orchestration V2 repository checkpoint scopes unavailable"
                );
                return None;
            }
        };
        let scopes = folders.into_iter().map(|folder| {
            let repository_path = folder.repository_path.as_ref().unwrap_or(&folder.path);
            let name = format!("repository:{repository_path}");
            json!({
                "id": allocate::checkpoint_scope(thread_id, &name),
                "threadId": thread_id,
                "runId": root_scope["runId"],
                "nodeId": root_scope["nodeId"],
                "parentScopeId": root_scope["id"],
                "providerThreadId": root_scope["providerThreadId"],
                "kind": "manual",
                "ordinalWithinParent": 1,
                "advancesAppRunCount": false,
                "cwd": folder.path,
                "label": folder.name,
                "repositoryPath": repository_path,
                "createdAt": root_scope["createdAt"],
            })
        });
        Some(scopes.collect())
    }

    async fn discard_repository_snapshot(&self, scope: Value, ordinals: &[i64]) {
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let refs: Vec<_> = (ordinals.iter())
            .map(|ordinal| checkpoint_ref_for_scope_ordinal(id, *ordinal))
            .collect();
        let discarded = self.workspace_locks.with_lock(cwd.to_owned(), async {
            self.known().forget_repository(id);
            self.deps.store.delete_checkpoint_refs(cwd, &refs).await
        });
        if let Err(cause) = discarded.await {
            tracing::warn!(
                scope_id = id,
                %cause,
                "orchestration V2 stale repository snapshots kept"
            );
        }
    }
}

impl CheckpointService {
    pub fn new(deps: CheckpointServiceDeps) -> Self {
        Self(Arc::new(Service {
            deps,
            workspace_locks: keyed_lock::make(),
            known: Mutex::default(),
        }))
    }
}

impl RollbackCheckpoints for CheckpointService {
    fn repository_scopes_if_readable(
        &self,
        root_scope: Value,
        project_id: String,
        worktree_path: Option<String>,
    ) -> BoxFuture<'_, Option<Vec<Value>>> {
        Box::pin(async move {
            let worktree_path = worktree_path.as_deref();
            (self.0)
                .repository_scopes_if_readable(&root_scope, &project_id, worktree_path)
                .await
        })
    }

    /// Dropping this puts the folders back as they were, in a task that the workspace lease waits
    /// for.
    fn restore(
        &self,
        targets: Vec<(Value, Value)>,
        scopes: Vec<Value>,
    ) -> BoxFuture<'_, Result<(), RunExecutionCause>> {
        let service = Arc::clone(&self.0);
        Box::pin(async move {
            let (_interrupt, interrupted) = oneshot::channel();
            let restored =
                outlive(async move { service.restore(targets, scopes, interrupted).await });
            match restored.await {
                Ok(restored) => restored.map_err(RunExecutionCause),
                Err(error) => match error.try_into_panic() {
                    Ok(panic) => std::panic::resume_unwind(panic),
                    // The runtime is shutting down, so nothing polls this again.
                    Err(_) => std::future::pending().await,
                },
            }
        })
    }

    fn delete_stale_refs(
        &self,
        scope: Value,
        checkpoints: Vec<Value>,
    ) -> BoxFuture<'_, Result<(), RunExecutionCause>> {
        Box::pin(async move {
            let cwd = text(&scope["cwd"]);
            let refs: Vec<_> = (checkpoints.iter())
                .map(|checkpoint| text(&checkpoint["ref"]).to_owned())
                .collect();
            let deleted = self.0.deps.store.delete_checkpoint_refs(cwd, &refs);
            let deleted = self.0.workspace_locks.with_lock(cwd.to_owned(), deleted);
            deleted.await.map_err(|cause| {
                let ids: Vec<_> = (checkpoints.iter())
                    .map(|checkpoint| &checkpoint["id"])
                    .collect();
                RunExecutionCause(json!({
                    "_tag": "CheckpointDeleteStaleRefsError",
                    "scopeId": scope["id"],
                    "checkpointIds": ids,
                    "cause": cause,
                }))
            })
        })
    }

    /// `thread` holds `projectId` and `worktreePath`.
    fn discard_repository_snapshots(
        &self,
        root_scope: Value,
        thread: Value,
        ordinals: Vec<i64>,
    ) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if ordinals.is_empty() {
                return;
            }
            let project_id = text(&thread["projectId"]);
            let worktree_path = thread["worktreePath"].as_str();
            let repositories = (self.0)
                .repository_scopes_if_readable(&root_scope, project_id, worktree_path)
                .await;
            stream::iter(repositories.unwrap_or_default())
                .for_each_concurrent(REPOSITORY_SCOPE_CONCURRENCY, |scope| {
                    self.0.discard_repository_snapshot(scope, &ordinals)
                })
                .await;
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
