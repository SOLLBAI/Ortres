#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/CheckpointRestoreSafety.ts`.
//!
//! The records hold only the contract fields the check reads.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

pub const UNFINISHED_RUN_STATUSES: [&str; 5] =
    ["queued", "preparing", "starting", "running", "waiting"];

pub const SHARED_WORKSPACE_RESTORE_MESSAGE: &str = "File restore requires an isolated worktree. This workspace may contain changes from another thread or a side chat. Rewind the conversation without restoring files instead, or delete side chats you no longer need.";

/// `OrchestrationV2ThreadShell` subset.
#[derive(Debug, Clone, Default)]
pub struct ThreadShell {
    pub id: String,
    pub project_id: String,
    pub deleted_at: Option<String>,
    pub worktree_path: Option<String>,
    pub active_run_id: Option<String>,
    pub activity_run_status: Option<String>,
    pub creation_source: String,
    /// `forkedFrom.nodeId`, when `forkedFrom.type` is `node`.
    pub forked_from_node_id: Option<String>,
    pub status: String,
    pub pending_runtime_request: Option<Value>,
    pub pending_background_tasks: Vec<Value>,
    pub parent_thread_id: Option<String>,
    pub relationship_to_parent: Option<String>,
    pub side_chat: bool,
}

/// `getShellSnapshot` subset.
#[derive(Debug, Clone, Default)]
pub struct ShellSnapshot {
    pub threads: Vec<ThreadShell>,
    pub archived_threads: Vec<ThreadShell>,
}

/// Paths one other thread can write in, gathered by one query so unrelated threads are not read
/// one by one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreIsolationPaths {
    pub thread_id: String,
    pub paths: Vec<String>,
}

/// `getCheckpointContext` subset.
#[derive(Debug, Clone, Default)]
pub struct CheckpointContext {
    pub run_statuses: Vec<String>,
    pub checkpoint_scope_cwds: Vec<String>,
}

/// `OrchestrationV2ProviderSession` subset.
#[derive(Debug, Clone)]
pub struct ProviderSession {
    pub cwd: String,
    pub status: String,
    pub supports_multiple_provider_threads_per_session: bool,
}

/// `OrchestrationV2ProviderThread` subset.
#[derive(Debug, Clone, Default)]
pub struct ProviderThread {
    pub provider_instance_id: String,
    pub status: String,
    pub pending_background_tasks: Vec<Value>,
}

/// `OrchestrationV2Subagent` subset.
#[derive(Debug, Clone)]
pub struct Subagent {
    pub id: String,
    pub provider_instance_id: String,
    pub child_thread_id: Option<String>,
    pub origin: String,
    pub status: String,
}

/// The third argument of `getThreadRecords`; an unset field does not filter.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThreadRecordsFilter<'a> {
    pub subagent_ids: Option<&'a [String]>,
    pub turn_item_types: Option<&'a [&'a str]>,
    pub turn_item_statuses: Option<&'a [&'a str]>,
}

/// `getThreadRecords` subset; a field that was not asked for is empty.
#[derive(Debug, Clone, Default)]
pub struct ThreadRecords {
    pub turn_items: Vec<Value>,
    pub subagents: Vec<Subagent>,
    pub provider_threads: Vec<ProviderThread>,
}

/// The reads of `ProjectionStoreV2` and `ProjectStoreV2` the check needs.
pub trait RestoreSafetyStores: Send + Sync {
    type Error: From<io::Error> + Send;

    fn get_shell_snapshot(&self)
    -> impl Future<Output = Result<ShellSnapshot, Self::Error>> + Send;
    fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[&str],
        filter: ThreadRecordsFilter<'_>,
    ) -> impl Future<Output = Result<ThreadRecords, Self::Error>> + Send;
    fn get_checkpoint_context(
        &self,
        thread_id: &str,
    ) -> impl Future<Output = Result<CheckpointContext, Self::Error>> + Send;
    /// `getThreadProviderContext(threadId).providerSessions`.
    fn get_provider_sessions(
        &self,
        thread_id: &str,
    ) -> impl Future<Output = Result<Vec<ProviderSession>, Self::Error>> + Send;
    /// `workspaceRoot` of `projects.get(projectId, { includeDeleted: true })`.
    fn get_project_workspace_root(
        &self,
        project_id: &str,
    ) -> impl Future<Output = Result<Option<String>, Self::Error>> + Send;
    /// Paths every other thread can write in from one query. `None` when the store cannot narrow
    /// them and every thread must be checked.
    fn get_restore_isolation_paths(
        &self,
    ) -> impl Future<Output = Result<Option<Vec<RestoreIsolationPaths>>, Self::Error>> + Send {
        std::future::ready(Ok(None))
    }
}

fn is_unfinished(status: &str) -> bool {
    UNFINISHED_RUN_STATUSES.contains(&status)
}

/// `isLiveSubagentShell` in packages/contracts; its live statuses equal `UNFINISHED_RUN_STATUSES`.
fn is_live_subagent_shell(thread: &ThreadShell) -> bool {
    thread.activity_run_status.is_some()
        || is_unfinished(&thread.status)
        || thread.pending_runtime_request.is_some()
        || !thread.pending_background_tasks.is_empty()
}

/// `isProviderNativeSubagentThread` in packages/contracts.
fn is_provider_native_subagent_thread(thread: &ThreadShell) -> bool {
    thread.relationship_to_parent.as_deref() == Some("subagent")
        && thread.creation_source == "provider"
}

/// `path.resolve`.
pub(crate) fn resolve_path(value: &str) -> io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(value)?.components() {
        match component {
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            component => resolved.push(component),
        }
    }
    Ok(resolved)
}

/// `fs.realPath`, or `None` when the path does not exist.
async fn real_path(value: &str) -> io::Result<Option<PathBuf>> {
    let value = value.to_owned();
    let found = tokio::task::spawn_blocking(move || std::fs::canonicalize(value))
        .await
        .map_err(io::Error::other)?;
    match found {
        Ok(path) => Ok(Some(without_verbatim_prefix(path))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

async fn cached_real_path(
    cache: &mut HashMap<String, Option<PathBuf>>,
    target: &str,
) -> io::Result<Option<PathBuf>> {
    if let Some(cached) = cache.get(target) {
        return Ok(cached.clone());
    }
    let resolved = real_path(target).await?;
    cache.insert(target.to_owned(), resolved.clone());
    Ok(resolved)
}

async fn project_workspace_root<S: RestoreSafetyStores>(
    stores: &S,
    roots: &mut HashMap<String, Option<String>>,
    project_id: &str,
) -> Result<Option<String>, S::Error> {
    if let Some(root) = roots.get(project_id) {
        return Ok(root.clone());
    }
    let root = stores.get_project_workspace_root(project_id).await?;
    roots.insert(project_id.to_owned(), root.clone());
    Ok(root)
}

/// Storage cleanup may have removed the worktree; rollback recreates it.
async fn resolve(target: &str) -> io::Result<PathBuf> {
    match real_path(target).await? {
        Some(path) => Ok(path),
        None => resolve_path(target),
    }
}

/// `canonicalize` adds the prefix on Windows only; a resolved missing path never has it.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    if let Some(plain) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(plain);
    }
    path
}

fn contains(parent: &Path, child: &Path) -> bool {
    if cfg!(windows) {
        // Node's `path.relative` ignores case on Windows.
        let fold = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        return fold(child).starts_with(fold(parent));
    }
    child.starts_with(parent)
}

/// The thread's subagent ancestors up to `thread_id`, or `None` when it is not below that thread.
fn subagent_ancestors<'a>(
    thread_id: &str,
    candidate: &'a ThreadShell,
    threads_by_id: &HashMap<&str, &'a ThreadShell>,
) -> Option<Vec<&'a str>> {
    let mut ancestors = Vec::new();
    let mut seen = HashSet::new();
    let mut current = Some(candidate);
    while let Some(thread) = current {
        if !seen.insert(thread.id.as_str())
            || thread.relationship_to_parent.as_deref() != Some("subagent")
        {
            return None;
        }
        let parent_id = thread.parent_thread_id.as_deref()?;
        ancestors.push(parent_id);
        if parent_id == thread_id {
            return Some(ancestors);
        }
        current = threads_by_id.get(parent_id).copied();
    }
    None
}

/// Whether the thread is a finished child of `thread_id` in the same worktree, whose changes a
/// restore of the parent may undo.
async fn is_finished_child<S: RestoreSafetyStores>(
    thread_id: &str,
    worktree_path: &str,
    other_thread: &ThreadShell,
    run_statuses: &[String],
    threads_by_id: &HashMap<&str, &ThreadShell>,
    ancestor_providers: &mut HashMap<String, Arc<Vec<ProviderThread>>>,
    stores: &S,
) -> Result<bool, S::Error> {
    let native_subagent = is_provider_native_subagent_thread(other_thread);
    // Native children can be runless; their completion lives on the parent's task record.
    let finished = other_thread.worktree_path.as_deref() == Some(worktree_path)
        && (other_thread.status == "completed"
            || (native_subagent && other_thread.status == "idle" && run_statuses.is_empty()))
        && other_thread.active_run_id.is_none()
        && !is_live_subagent_shell(other_thread)
        && !run_statuses.iter().any(|status| is_unfinished(status));
    if !finished {
        return Ok(false);
    }
    let (Some(ancestors), Some(parent_thread_id), Some(task_node_id)) = (
        subagent_ancestors(thread_id, other_thread, threads_by_id),
        other_thread.parent_thread_id.as_deref(),
        other_thread.forked_from_node_id.as_ref(),
    ) else {
        return Ok(false);
    };
    let records = stores
        .get_thread_records(
            parent_thread_id,
            &["subagents"],
            ThreadRecordsFilter {
                subagent_ids: Some(std::slice::from_ref(task_node_id)),
                ..ThreadRecordsFilter::default()
            },
        )
        .await?;
    let origin = if native_subagent {
        "provider_native"
    } else {
        "app_owned"
    };
    let Some(task) = records
        .subagents
        .iter()
        .find(|candidate| {
            candidate.id == *task_node_id
                && candidate.child_thread_id.as_deref() == Some(other_thread.id.as_str())
        })
        .filter(|task| task.status == "completed" && task.origin == origin)
    else {
        return Ok(false);
    };
    if !native_subagent {
        return Ok(true);
    }
    // Runless shells omit background work; inspect the raw records before restoring files.
    let records = stores
        .get_thread_records(
            &other_thread.id,
            &["providerThreads", "turnItems"],
            ThreadRecordsFilter {
                turn_item_types: Some(&[
                    "command_execution",
                    "file_change",
                    "dynamic_tool",
                    "subagent",
                ]),
                turn_item_statuses: Some(&["pending", "running", "waiting"]),
                ..ThreadRecordsFilter::default()
            },
        )
        .await?;
    if !records.turn_items.is_empty()
        || records
            .provider_threads
            .iter()
            .any(|thread| thread.status == "active" || !thread.pending_background_tasks.is_empty())
    {
        return Ok(false);
    }
    // Claude can keep a child's unattributed background commands on an ancestor session.
    for ancestor_id in ancestors {
        let providers = match ancestor_providers.get(ancestor_id) {
            Some(providers) => providers.clone(),
            None => {
                let records = stores
                    .get_thread_records(
                        ancestor_id,
                        &["providerThreads"],
                        ThreadRecordsFilter::default(),
                    )
                    .await?;
                let providers = Arc::new(records.provider_threads);
                ancestor_providers.insert(ancestor_id.to_owned(), providers.clone());
                providers
            }
        };
        if providers.iter().any(|provider| {
            provider.provider_instance_id == task.provider_instance_id
                && !provider.pending_background_tasks.is_empty()
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Check isolation at admission and rollback; checkpoints restore whole checkouts, which may
/// become shared. `repository_worktree_paths` are those of the task folder the thread works in: a
/// file restore reaches its repository worktrees too.
pub async fn is_checkpoint_restore_isolated<S: RestoreSafetyStores>(
    thread_id: &str,
    worktree_path: Option<&str>,
    scope_cwd: &str,
    repository_worktree_paths: &[String],
    managed_worktree: bool,
    stores: &S,
) -> Result<bool, S::Error> {
    let Some(worktree_path) = worktree_path else {
        return Ok(false);
    };
    let cwd = resolve(scope_cwd).await?;
    if cwd != resolve(worktree_path).await? {
        return Ok(false);
    }
    let mut restored = vec![cwd];
    for repository in repository_worktree_paths {
        restored.push(resolve(repository).await?);
    }
    let shell = stores.get_shell_snapshot().await?;
    let threads: Vec<&ThreadShell> = shell
        .threads
        .iter()
        .chain(&shell.archived_threads)
        .collect();
    let threads_by_id: HashMap<&str, &ThreadShell> = threads
        .iter()
        .map(|candidate| (candidate.id.as_str(), *candidate))
        .collect();
    let isolation_paths = stores.get_restore_isolation_paths().await?;
    let narrowing = isolation_paths.is_some();
    let mut paths_by_thread: HashMap<&str, &[String]> = HashMap::new();
    if let Some(rows) = &isolation_paths {
        for row in rows {
            paths_by_thread.insert(row.thread_id.as_str(), row.paths.as_slice());
        }
    }
    let mut ancestor_providers = HashMap::new();
    let mut project_roots: HashMap<String, Option<String>> = HashMap::new();
    let mut checked_paths: HashMap<String, Option<PathBuf>> = HashMap::new();
    for other_thread in threads {
        if other_thread.id == thread_id || other_thread.deleted_at.is_some() {
            continue;
        }
        if narrowing {
            let mut candidate_paths: Vec<String> = Vec::new();
            if let Some(path) = &other_thread.worktree_path {
                candidate_paths.push(path.clone());
            }
            if let Some(paths) = paths_by_thread.get(other_thread.id.as_str()) {
                candidate_paths.extend(paths.iter().cloned());
            }
            if other_thread.worktree_path.is_none() {
                let Some(workspace_root) = project_workspace_root(
                    stores,
                    &mut project_roots,
                    other_thread.project_id.as_str(),
                )
                .await?
                else {
                    return Ok(false);
                };
                candidate_paths.push(workspace_root);
            }
            let mut touches = false;
            for candidate in &candidate_paths {
                let Some(other_cwd) = cached_real_path(&mut checked_paths, candidate).await? else {
                    continue;
                };
                if restored
                    .iter()
                    .any(|folder| contains(folder, &other_cwd) || contains(&other_cwd, folder))
                {
                    touches = true;
                    break;
                }
            }
            if !touches {
                continue;
            }
        }
        // An idle side chat that only answered questions never touched the shared worktree.
        if other_thread.side_chat
            && other_thread.active_run_id.is_none()
            && other_thread.worktree_path.as_deref() == Some(worktree_path)
        {
            let records = stores
                .get_thread_records(
                    &other_thread.id,
                    &["turnItems"],
                    ThreadRecordsFilter {
                        turn_item_types: Some(&[
                            "command_execution",
                            "file_change",
                            "dynamic_tool",
                        ]),
                        ..ThreadRecordsFilter::default()
                    },
                )
                .await?;
            if records.turn_items.is_empty() {
                continue;
            }
        }
        let other = stores.get_checkpoint_context(&other_thread.id).await?;
        if is_finished_child(
            thread_id,
            worktree_path,
            other_thread,
            &other.run_statuses,
            &threads_by_id,
            &mut ancestor_providers,
            stores,
        )
        .await?
        {
            continue;
        }
        let sessions = stores.get_provider_sessions(&other_thread.id).await?;
        let mut paths: Vec<String> = other_thread.worktree_path.iter().cloned().collect();
        paths.extend(other.checkpoint_scope_cwds);
        // Errored sessions can still stream. Shared sessions retain another thread's opening cwd;
        // turn worktrees and project roots are already covered here.
        paths.extend(
            sessions
                .into_iter()
                .filter(|session| {
                    session.status != "stopped"
                        && !session.supports_multiple_provider_threads_per_session
                })
                .map(|session| session.cwd),
        );
        if other_thread.worktree_path.is_none() {
            let Some(workspace_root) = project_workspace_root(
                stores,
                &mut project_roots,
                other_thread.project_id.as_str(),
            )
            .await?
            else {
                return Ok(false);
            };
            paths.push(workspace_root);
        }
        for candidate in paths {
            let Some(other_cwd) = cached_real_path(&mut checked_paths, &candidate).await? else {
                continue;
            };
            // A cwd that only encloses a managed worktree does not own that separate checkout;
            // another thread's own worktree still does.
            let owns_enclosed = !managed_worktree
                || other_thread.worktree_path.as_deref() == Some(candidate.as_str());
            if restored.iter().any(|folder| {
                contains(folder, &other_cwd) || (owns_enclosed && contains(&other_cwd, folder))
            }) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new(prefix: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("{prefix}{}-{stamp}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    type Records = Box<dyn Fn(&str, ThreadRecordsFilter<'_>) -> ThreadRecords + Send + Sync>;

    struct Stores {
        threads: Vec<ThreadShell>,
        archived: Vec<ThreadShell>,
        context: CheckpointContext,
        sessions: Vec<ProviderSession>,
        workspace_root: Option<String>,
        records: Records,
        isolation_paths: Option<Vec<RestoreIsolationPaths>>,
        loaded_context: Mutex<Vec<String>>,
        loaded_sessions: Mutex<Vec<String>>,
        project_reads: Mutex<Vec<String>>,
    }

    impl Stores {
        fn with(threads: Vec<ThreadShell>) -> Self {
            Self {
                threads,
                archived: Vec::new(),
                context: CheckpointContext::default(),
                sessions: Vec::new(),
                workspace_root: None,
                records: Box::new(|_, _| panic!("unexpected getThreadRecords")),
                isolation_paths: None,
                loaded_context: Mutex::default(),
                loaded_sessions: Mutex::default(),
                project_reads: Mutex::default(),
            }
        }
    }

    impl RestoreSafetyStores for Stores {
        type Error = io::Error;

        async fn get_shell_snapshot(&self) -> Result<ShellSnapshot, io::Error> {
            Ok(ShellSnapshot {
                threads: self.threads.clone(),
                archived_threads: self.archived.clone(),
            })
        }

        async fn get_thread_records(
            &self,
            thread_id: &str,
            _fields: &[&str],
            filter: ThreadRecordsFilter<'_>,
        ) -> Result<ThreadRecords, io::Error> {
            Ok((self.records)(thread_id, filter))
        }

        async fn get_checkpoint_context(
            &self,
            thread_id: &str,
        ) -> Result<CheckpointContext, io::Error> {
            self.loaded_context
                .lock()
                .unwrap()
                .push(thread_id.to_owned());
            Ok(self.context.clone())
        }

        async fn get_provider_sessions(
            &self,
            thread_id: &str,
        ) -> Result<Vec<ProviderSession>, io::Error> {
            self.loaded_sessions
                .lock()
                .unwrap()
                .push(thread_id.to_owned());
            Ok(self.sessions.clone())
        }

        async fn get_project_workspace_root(
            &self,
            project_id: &str,
        ) -> Result<Option<String>, io::Error> {
            self.project_reads
                .lock()
                .unwrap()
                .push(project_id.to_owned());
            Ok(self.workspace_root.clone())
        }

        async fn get_restore_isolation_paths(
            &self,
        ) -> Result<Option<Vec<RestoreIsolationPaths>>, io::Error> {
            Ok(self.isolation_paths.clone())
        }
    }

    #[test]
    fn message_and_statuses_match_the_ts() {
        assert_eq!(
            UNFINISHED_RUN_STATUSES,
            ["queued", "preparing", "starting", "running", "waiting"]
        );
        assert_eq!(
            SHARED_WORKSPACE_RESTORE_MESSAGE,
            "File restore requires an isolated worktree. This workspace may contain changes from another thread or a side chat. Rewind the conversation without restoring files instead, or delete side chats you no longer need."
        );
    }

    /// The TS cases run the rollback service, which rejects exactly when this check says no. Its
    /// `conversation` case restores no files, so it only shows here that the check would say no.
    #[tokio::test]
    async fn preserves_overlapping_workspace_files() {
        for (owner, isolated) in [
            ("nested", false),
            ("ancestor", false),
            ("provider", false),
            ("sibling", true),
            ("shared-provider", true),
            ("conversation", false),
        ] {
            let parent = TempFolder::new("t3-v2-restore-");
            let cwd = parent.0.join("worktree");
            let nested = cwd.join("nested");
            let sibling = parent.0.join("worktree2");
            std::fs::create_dir_all(&nested).unwrap();
            std::fs::create_dir(&sibling).unwrap();
            let other_worktree = match owner {
                "ancestor" | "conversation" => &parent.0,
                "nested" => &nested,
                _ => &sibling,
            };
            let mut stores = Stores::with(vec![ThreadShell {
                id: "restore-other".to_owned(),
                project_id: "restore-project".to_owned(),
                worktree_path: Some(text(other_worktree)),
                ..ThreadShell::default()
            }]);
            stores.workspace_root = Some(text(&parent.0));
            if owner == "provider" || owner == "shared-provider" {
                let shared = owner == "shared-provider";
                stores.sessions = vec![ProviderSession {
                    cwd: text(if shared { &cwd } else { &nested }),
                    status: "running".to_owned(),
                    supports_multiple_provider_threads_per_session: shared,
                }];
            }
            let result = is_checkpoint_restore_isolated(
                "restore-current",
                Some(&text(&cwd)),
                &text(&cwd),
                &[],
                false,
                &stores,
            )
            .await
            .unwrap();
            assert_eq!(result, isolated, "owner={owner}");
        }
    }

    #[tokio::test]
    async fn lets_rollback_recreate_a_worktree_storage_cleanup_removed() {
        let parent = TempFolder::new("t3-v2-restore-removed-");
        let worktree_path = text(&parent.0.join("worktree"));
        assert!(
            is_checkpoint_restore_isolated(
                "restore-removed",
                Some(&worktree_path),
                &worktree_path,
                &[],
                false,
                &Stores::with(Vec::new()),
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn a_thread_without_its_own_worktree_or_with_another_scope_is_shared() {
        let parent = TempFolder::new("t3-v2-restore-own-");
        let stores = Stores::with(Vec::new());
        let root = text(&parent.0);
        assert!(
            !is_checkpoint_restore_isolated("current", None, &root, &[], false, &stores)
                .await
                .unwrap()
        );
        let worktree = text(&parent.0.join("worktree"));
        assert!(
            !is_checkpoint_restore_isolated("current", Some(&worktree), &root, &[], false, &stores)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_thread_without_a_worktree_holds_its_project_root() {
        let parent = TempFolder::new("t3-v2-restore-project-");
        let worktree = parent.0.join("worktree");
        let elsewhere = parent.0.join("elsewhere");
        std::fs::create_dir(&worktree).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        for (root, isolated) in [
            (Some(text(&worktree)), false),
            (Some(text(&elsewhere)), true),
            (None, false),
        ] {
            let mut stores = Stores::with(vec![ThreadShell {
                id: "other".to_owned(),
                ..ThreadShell::default()
            }]);
            stores.workspace_root = root;
            let result = is_checkpoint_restore_isolated(
                "current",
                Some(&text(&worktree)),
                &text(&worktree),
                &[],
                false,
                &stores,
            )
            .await
            .unwrap();
            assert_eq!(result, isolated);
        }
    }

    #[tokio::test]
    async fn a_managed_worktree_ignores_a_folder_above_it() {
        let parent = TempFolder::new("t3-v2-restore-managed-");
        let worktree = parent.0.join("worktrees").join("repo").join("feature");
        let nested = worktree.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let worktree_path = text(&worktree);
        let mut stores = Stores::with(Vec::new());
        stores.workspace_root = Some(text(&parent.0));
        stores.archived = vec![ThreadShell {
            id: "archived-home".to_owned(),
            project_id: "home".to_owned(),
            ..ThreadShell::default()
        }];
        assert!(
            is_checkpoint_restore_isolated(
                "current",
                Some(&worktree_path),
                &worktree_path,
                &[],
                true,
                &stores,
            )
            .await
            .unwrap()
        );
        assert!(
            !is_checkpoint_restore_isolated(
                "current",
                Some(&worktree_path),
                &worktree_path,
                &[],
                false,
                &stores,
            )
            .await
            .unwrap()
        );
        // A thread working inside the worktree still blocks it.
        stores.archived.clear();
        stores.threads = vec![ThreadShell {
            id: "inside".to_owned(),
            project_id: "home".to_owned(),
            worktree_path: Some(text(&nested)),
            ..ThreadShell::default()
        }];
        assert!(
            !is_checkpoint_restore_isolated(
                "current",
                Some(&worktree_path),
                &worktree_path,
                &[],
                true,
                &stores,
            )
            .await
            .unwrap()
        );
        // Another thread's own worktree at the enclosing folder still owns what it encloses.
        stores.threads = vec![ThreadShell {
            id: "enclosing".to_owned(),
            project_id: "home".to_owned(),
            worktree_path: Some(text(&parent.0)),
            ..ThreadShell::default()
        }];
        assert!(
            !is_checkpoint_restore_isolated(
                "current",
                Some(&worktree_path),
                &worktree_path,
                &[],
                true,
                &stores,
            )
            .await
            .unwrap()
        );
    }

    #[cfg(unix)]
    fn link_directory(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction, since a symlink needs a privilege on Windows.
    #[cfg(windows)]
    fn link_directory(target: &Path, link: &Path) {
        let done = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(done.status.success());
    }

    #[tokio::test]
    async fn counts_a_task_folders_repository_worktrees_as_part_of_what_a_restore_changes() {
        let folder = TempFolder::new("t3-v2-restore-task-folder-");
        let parent = without_verbatim_prefix(std::fs::canonicalize(&folder.0).unwrap());
        // The worktrees directory is reached through a symlink; the other thread holds the real path.
        let real = parent.join("real").join("task");
        let named = parent.join("linked").join("task");
        std::fs::create_dir_all(real.join("shop")).unwrap();
        std::fs::create_dir(real.join("web")).unwrap();
        link_directory(&parent.join("real"), &parent.join("linked"));
        let stores = Stores::with(vec![ThreadShell {
            id: "restore-task-folder-other".to_owned(),
            project_id: "restore-project".to_owned(),
            worktree_path: Some(text(&real.join("web"))),
            ..ThreadShell::default()
        }]);
        for (repositories, isolated) in
            [(Vec::new(), true), (vec![text(&named.join("web"))], false)]
        {
            let result = is_checkpoint_restore_isolated(
                "restore-task-folder",
                Some(&text(&named.join("shop"))),
                &text(&real.join("shop")),
                &repositories,
                false,
                &stores,
            )
            .await
            .unwrap();
            assert_eq!(result, isolated);
        }
    }

    #[tokio::test]
    async fn a_side_chat_shares_the_parents_worktree() {
        for (name, running, tool_items, isolated) in [
            ("answering questions", false, 0, true),
            ("running", true, 0, false),
            ("after running tools", false, 1, false),
        ] {
            let folder = TempFolder::new("t3-v2-restore-side-chat-");
            let worktree_path = text(&folder.0);
            let mut stores = Stores::with(vec![ThreadShell {
                id: "restore-side-chat".to_owned(),
                project_id: "restore-project".to_owned(),
                worktree_path: Some(worktree_path.clone()),
                active_run_id: running.then(|| "side-chat-run".to_owned()),
                parent_thread_id: Some("restore-side-chat-parent".to_owned()),
                relationship_to_parent: Some("fork".to_owned()),
                side_chat: true,
                ..ThreadShell::default()
            }]);
            stores.records = Box::new(move |_, _| ThreadRecords {
                turn_items: vec![json!({ "type": "command_execution" }); tool_items],
                ..ThreadRecords::default()
            });
            let result = is_checkpoint_restore_isolated(
                "restore-side-chat-parent",
                Some(&worktree_path),
                &worktree_path,
                &[],
                false,
                &stores,
            )
            .await
            .unwrap();
            assert_eq!(result, isolated, "{name}");
        }
    }

    fn child_records(
        name: &str,
        thread_id: &str,
        filter: ThreadRecordsFilter<'_>,
    ) -> ThreadRecords {
        let native = name.contains("native child");
        let background = vec![json!({ "taskId": "background", "kind": "command" })];
        let provider_threads = if thread_id == "restore-parent"
            && (name.contains("parent")
                || name == "native child grandchild with root background task")
            && native
        {
            vec![ProviderThread {
                provider_instance_id: if name == "native child with another provider parent task" {
                    "other-provider"
                } else {
                    "claude"
                }
                .to_owned(),
                status: "idle".to_owned(),
                pending_background_tasks: background,
            }]
        } else if name == "native child with provider background task" {
            vec![ProviderThread {
                status: "idle".to_owned(),
                pending_background_tasks: background,
                ..ProviderThread::default()
            }]
        } else {
            Vec::new()
        };
        let turn_items =
            if filter.turn_item_statuses.is_some() && name == "native child with running tool" {
                vec![json!({ "type": "command_execution", "status": "running" })]
            } else {
                Vec::new()
            };
        let asked = filter.subagent_ids.and_then(|ids| ids.first());
        let subagents = match asked {
            Some(id) if name != "missing task record" => vec![Subagent {
                id: id.clone(),
                provider_instance_id: "claude".to_owned(),
                child_thread_id: Some(
                    if name == "task belongs to another child" {
                        "another-child"
                    } else if id == "ancestor-task" {
                        "restore-ancestor"
                    } else {
                        "restore-child"
                    }
                    .to_owned(),
                ),
                origin: if native {
                    "provider_native"
                } else {
                    "app_owned"
                }
                .to_owned(),
                status: if name == "completed child with pending task" {
                    "running"
                } else {
                    "completed"
                }
                .to_owned(),
            }],
            _ => Vec::new(),
        };
        ThreadRecords {
            turn_items,
            subagents,
            provider_threads,
        }
    }

    #[tokio::test]
    async fn parent_file_restore_with_children() {
        for (name, isolated) in [
            ("completed child", true),
            ("completed native child", true),
            ("native child with running tool", false),
            ("native child with provider background task", false),
            ("native child with parent background task", false),
            ("native child with another provider parent task", true),
            ("native child grandchild with root background task", false),
            ("missing task record", false),
            ("task belongs to another child", false),
            ("completed child with pending task", false),
            ("grandchild through fork", false),
            ("completed grandchild", true),
            ("unrelated child", false),
            ("running child", false),
            ("held queue", false),
            ("failed child", false),
            ("cyclic ancestry", false),
        ] {
            let folder = TempFolder::new("t3-restore-child-");
            let worktree_path = text(&folder.0);
            let native = name.contains("native child");
            let below_ancestor = [
                "completed grandchild",
                "native child grandchild with root background task",
                "grandchild through fork",
                "cyclic ancestry",
            ]
            .contains(&name);
            let child = ThreadShell {
                id: "restore-child".to_owned(),
                project_id: "restore-project".to_owned(),
                worktree_path: Some(worktree_path.clone()),
                active_run_id: (name == "running child").then(|| "child-run".to_owned()),
                creation_source: if native { "provider" } else { "user" }.to_owned(),
                forked_from_node_id: Some("child-task".to_owned()),
                status: match name {
                    _ if native => "idle",
                    "running child" => "running",
                    "failed child" => "failed",
                    _ => "completed",
                }
                .to_owned(),
                parent_thread_id: Some(
                    if below_ancestor {
                        "restore-ancestor"
                    } else if name == "unrelated child" {
                        "another-parent"
                    } else {
                        "restore-parent"
                    }
                    .to_owned(),
                ),
                relationship_to_parent: Some("subagent".to_owned()),
                ..ThreadShell::default()
            };
            let mut threads = vec![child.clone()];
            if below_ancestor {
                let relationship = if name == "grandchild through fork" {
                    "fork"
                } else {
                    "subagent"
                };
                let parent = if name == "cyclic ancestry" {
                    "restore-child"
                } else {
                    "restore-parent"
                };
                threads.push(ThreadShell {
                    id: "restore-ancestor".to_owned(),
                    forked_from_node_id: Some("ancestor-task".to_owned()),
                    relationship_to_parent: Some(relationship.to_owned()),
                    parent_thread_id: Some(parent.to_owned()),
                    ..child
                });
            }
            let mut stores = Stores::with(threads);
            if name == "held queue" {
                stores.context.run_statuses = vec!["queued".to_owned()];
            }
            stores.records =
                Box::new(move |thread_id, filter| child_records(name, thread_id, filter));
            let result = is_checkpoint_restore_isolated(
                "restore-parent",
                Some(&worktree_path),
                &worktree_path,
                &[],
                false,
                &stores,
            )
            .await
            .unwrap();
            assert_eq!(result, isolated, "{name}");
        }
    }

    #[tokio::test]
    async fn does_not_load_other_threads_that_cannot_touch_the_restored_paths() {
        let folder = TempFolder::new("t3-v2-restore-narrow-");
        let worktree = folder.0.join("worktree");
        let elsewhere = folder.0.join("elsewhere");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let worktree_path = text(&worktree);
        let elsewhere_path = text(&elsewhere);
        let mut stores = Stores::with(vec![
            ThreadShell {
                id: "unrelated".to_owned(),
                project_id: "project-a".to_owned(),
                worktree_path: Some(elsewhere_path.clone()),
                ..ThreadShell::default()
            },
            ThreadShell {
                id: "sharing-scope".to_owned(),
                project_id: "project-a".to_owned(),
                worktree_path: Some(elsewhere_path.clone()),
                ..ThreadShell::default()
            },
        ]);
        stores.isolation_paths = Some(vec![
            RestoreIsolationPaths {
                thread_id: "unrelated".to_owned(),
                paths: vec![elsewhere_path],
            },
            RestoreIsolationPaths {
                thread_id: "sharing-scope".to_owned(),
                paths: vec![worktree_path.clone()],
            },
        ]);
        stores.context.checkpoint_scope_cwds = vec![worktree_path.clone()];
        let result = is_checkpoint_restore_isolated(
            "current",
            Some(&worktree_path),
            &worktree_path,
            &[],
            false,
            &stores,
        )
        .await
        .unwrap();
        assert!(!result);
        assert_eq!(
            *stores.loaded_context.lock().unwrap(),
            vec!["sharing-scope".to_owned()]
        );
        assert_eq!(
            *stores.loaded_sessions.lock().unwrap(),
            vec!["sharing-scope".to_owned()]
        );
    }

    #[tokio::test]
    async fn reads_each_project_root_once() {
        let folder = TempFolder::new("t3-v2-restore-roots-");
        let worktree = folder.0.join("worktree");
        let elsewhere = folder.0.join("elsewhere");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let worktree_path = text(&worktree);
        let mut stores = Stores::with(vec![
            ThreadShell {
                id: "first".to_owned(),
                project_id: "project-a".to_owned(),
                ..ThreadShell::default()
            },
            ThreadShell {
                id: "second".to_owned(),
                project_id: "project-a".to_owned(),
                ..ThreadShell::default()
            },
            ThreadShell {
                id: "third".to_owned(),
                project_id: "project-b".to_owned(),
                ..ThreadShell::default()
            },
        ]);
        stores.workspace_root = Some(text(&elsewhere));
        stores.isolation_paths = Some(Vec::new());
        let result = is_checkpoint_restore_isolated(
            "current",
            Some(&worktree_path),
            &worktree_path,
            &[],
            false,
            &stores,
        )
        .await
        .unwrap();
        assert!(result);
        assert_eq!(
            *stores.project_reads.lock().unwrap(),
            vec!["project-a".to_owned(), "project-b".to_owned()]
        );
        assert!(stores.loaded_context.lock().unwrap().is_empty());
    }
}
