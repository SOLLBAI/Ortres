//! Port of `apps/server/src/project/AgentSessionScanner.ts`.

mod discover;
pub mod files;
mod parse;
mod recent;
mod records;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_fs::collation::check_sortable;
use ortres_orchestration::sql_client::SqlClient;
use ortres_paths::{expand_home_path, normalize_project_path_for_comparison};
use ortres_shared::js_text::locale_compare;
use ortres_store::project_store::list_project_shells;
use ortres_store::provider_session_runtime::{
    self, AgentSessionImportSource, ProviderSessionRuntime,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use self::discover::{Collected, Home, collect, instance_homes};
use self::files::{Folders, ProjectGit, directory_identity, resolve_absolute};
use self::recent::Import;
use self::records::Source;
use super::agent_session_importer::BoxError;
use super::agent_session_importer::inputs::{
    AgentSessionRecentThread, AgentSessionScanError, AgentSessionScanner, ScanOperation,
};
use super::project_service::ServerSettingsService;
use crate::workspace_paths::{path_basename, path_resolve};

const MAX_IMPORTED_MESSAGES: usize = 200;
/// Screenshot-heavy transcripts can reach GiB; fields are selected while they stream.
const MAX_IMPORTED_TRANSCRIPT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_IMPORT_HISTORY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMPORT_RECORDS: usize = 100_000;

type RecentThread = Result<AgentSessionRecentThread, AgentSessionScanError>;

/// `DateTime.formatIso`.
#[allow(clippy::cast_precision_loss)]
fn format_iso(millis: i64) -> Option<String> {
    crate::iso::format(millis as f64)
}

fn failed<E: Into<BoxError>>(operation: ScanOperation) -> impl Fn(E) -> AgentSessionScanError {
    move |cause| AgentSessionScanError {
        operation,
        cause: cause.into(),
    }
}

fn is_import_on(settings: &Value) -> bool {
    settings["enableAgentHistoryImport"] == true
}

struct Services {
    settings: Arc<dyn ServerSettingsService>,
    sql: SqlClient,
    folders: Folders,
    /// What the last scan found, which an import reads its transcripts from.
    cached: Mutex<Option<Arc<Collected>>>,
    /// Concurrent client imports must not hold multiple selected-history budgets.
    import_read_lock: Mutex<()>,
}

/// `AgentSessionScanner`. A scan and an import share what was found, so both have one owner.
#[derive(Clone)]
pub struct SessionScanner(Arc<Services>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Merged {
    key: String,
    path: String,
    sources: Vec<Source>,
    thread_count: usize,
    last_active_at_ms: i64,
    git: Option<ProjectGit>,
}

/// Adds up the sessions of each project.
fn merge(collected: &Collected, folders: &Folders) -> Vec<Merged> {
    let resolve = |cwd: &str| resolve_absolute(cwd, &folders.home);
    let candidates = &collected.candidates;
    let directories = candidates
        .iter()
        .filter_map(|candidate| resolve(&candidate.cwd));
    let projects = folders.resolve_directory_projects(directories);
    let mut merged: Vec<Merged> = Vec::new();
    let mut known = HashMap::new();
    for candidate in candidates {
        let project = resolve(&candidate.cwd).and_then(|resolved| projects.get(&resolved)?.clone());
        let Some(project) = project else {
            continue;
        };
        let next = merged.len();
        let at = *known.entry(project.key.clone()).or_insert(next);
        if at == next {
            merged.push(Merged {
                key: project.key,
                path: project.path,
                sources: Vec::new(),
                thread_count: 0,
                last_active_at_ms: candidate.last_active_at_ms,
                git: project.git,
            });
        }
        let Some(entry) = merged.get_mut(at) else {
            continue;
        };
        if !entry.sources.contains(&candidate.source) {
            entry.sources.push(candidate.source);
        }
        entry.thread_count += candidate.transcripts.len();
        entry.last_active_at_ms = entry.last_active_at_ms.max(candidate.last_active_at_ms);
    }
    merged
}

/// The candidates as a client gets them. `None` when their order is one only Node knows.
fn candidates(merged: Vec<Merged>, shells: &[Value], home: &str) -> Option<Vec<Value>> {
    // Persisted roots are resolved too; transcripts may use different symlinks to one directory.
    let mut imported = HashMap::new();
    for shell in shells {
        let root = expand_home_path(shell["workspaceRoot"].as_str()?, home);
        let root = path_resolve(&[&root]);
        imported.insert(normalize_project_path_for_comparison(&root), shell);
        imported.insert(directory_identity(&root, None), shell);
    }
    let mut listed = Vec::new();
    for entry in merged {
        let known = imported.get(&normalize_project_path_for_comparison(&entry.path));
        let known = known.or_else(|| imported.get(&entry.key));
        let root = known.and_then(|shell| shell["workspaceRoot"].as_str());
        let path = root.unwrap_or(&entry.path).to_owned();
        let name = path_basename(&path);
        let mut candidate = json!({
            "path": path,
            "title": if name.is_empty() { path.as_str() } else { name },
        });
        if let Some(shell) = known {
            candidate["projectId"] = shell["id"].clone();
        }
        let sources = entry.sources.iter().map(|source| source.as_str());
        candidate["sources"] = sources.collect();
        candidate["threadCount"] = json!(entry.thread_count);
        candidate["lastActiveAt"] = json!(format_iso(entry.last_active_at_ms)?);
        candidate["alreadyImported"] = json!(known.is_some());
        candidate["git"] = match entry.git {
            None => Value::Null,
            Some(git) => json!({ "remoteKey": git.remote_key, "repository": git.repository }),
        };
        listed.push((entry.last_active_at_ms, path, candidate));
    }
    listed.sort_by(|(left_ms, left, _), (right_ms, right, _)| {
        right_ms
            .cmp(left_ms)
            .then_with(|| locale_compare(left, right))
    });
    let tied = listed.windows(2).filter(|pair| pair[0].0 == pair[1].0);
    let tied = tied.flatten().map(|(_, path, _)| path.as_str());
    check_sortable(tied).ok()?;
    Some(
        listed
            .into_iter()
            .map(|(_, _, candidate)| candidate)
            .collect(),
    )
}

impl SessionScanner {
    pub fn new(settings: Arc<dyn ServerSettingsService>, sql: SqlClient, folders: Folders) -> Self {
        Self(Arc::new(Services {
            settings,
            sql,
            folders,
            cached: Mutex::default(),
            import_read_lock: Mutex::default(),
        }))
    }

    async fn settings(&self) -> Result<Value, AgentSessionScanError> {
        let settings = self.0.settings.get_settings().await;
        settings.map_err(|cause| failed(ScanOperation::ReadSettings)(cause.to_string()))
    }

    /// Whether every home can be found without a value that only Node knows. When one can not,
    /// what an earlier scan found here is forgotten.
    pub async fn finds_every_home(&self) -> Result<bool, AgentSessionScanError> {
        let settings = self.settings().await?;
        let finds =
            !is_import_on(&settings) || instance_homes(&settings, &self.0.folders.home).is_some();
        if !finds {
            *lock(&self.0.cached) = None;
        }
        Ok(finds)
    }

    async fn runtimes(&self) -> Result<Vec<ProviderSessionRuntime>, AgentSessionScanError> {
        let runtimes = self.0.sql.read(|connection| {
            provider_session_runtime::make(connection).list(false, |skipped| {
                tracing::warn!(
                    thread_id = skipped.thread_id,
                    error = skipped.error,
                    "provider.session.runtime.row-skipped"
                );
            })
        });
        runtimes.await.map_err(failed(ScanOperation::ReadProjects))
    }

    /// `scan`. `None` for Node to answer.
    pub async fn scan(&self) -> Result<Option<Value>, AgentSessionScanError> {
        let settings = self.settings().await?;
        if !is_import_on(&settings) {
            let scanned_at = format_iso(self.0.folders.now());
            return Ok(scanned_at.map(|at| json!({ "candidates": [], "scannedAt": at })));
        }
        let Some(homes) = instance_homes(&settings, &self.0.folders.home) else {
            return Ok(None);
        };
        let runtimes = self.runtimes().await?;
        let services = Arc::clone(&self.0);
        let found = tokio::task::spawn_blocking(move || {
            let collected = Arc::new(collect(homes, &runtimes, &services.folders));
            *lock(&services.cached) = Some(Arc::clone(&collected));
            (merge(&collected, &services.folders), collected.truncated)
        });
        let (merged, truncated) = found.await.map_err(failed(ScanOperation::ReadProjects))?;

        let shells = self
            .0
            .sql
            .read(|connection| list_project_shells(connection, None));
        let shells = shells.await.map_err(failed(ScanOperation::ReadProjects))?;
        let services = Arc::clone(&self.0);
        let listed = tokio::task::spawn_blocking(move || {
            candidates(merged, &shells, &services.folders.home)
        });
        let listed = listed.await.map_err(failed(ScanOperation::ReadProjects))?;
        let (Some(listed), Some(at)) = (listed, format_iso(self.0.folders.now())) else {
            // Node's import then reads what Node finds, and so does the next one here.
            *lock(&self.0.cached) = None;
            return Ok(None);
        };
        let mut answer = json!({ "candidates": listed, "scannedAt": at });
        if truncated {
            answer["truncated"] = json!(true);
        }
        Ok(Some(answer))
    }

    /// What an import reads its transcripts from. Imports recorded since a scan that a budget cut
    /// short can free budget for the transcripts it left out.
    async fn found(
        &self,
        homes: Vec<(Source, Home)>,
    ) -> Result<Arc<Collected>, AgentSessionScanError> {
        let cached = lock(&self.0.cached).clone();
        if let Some(cached) = cached.filter(|cached| !cached.metadata_truncated) {
            return Ok(cached);
        }
        let runtimes = self.runtimes().await?;
        let services = Arc::clone(&self.0);
        let collected = tokio::task::spawn_blocking(move || {
            let collected = Arc::new(collect(homes, &runtimes, &services.folders));
            *lock(&services.cached) = Some(Arc::clone(&collected));
            collected
        });
        collected.await.map_err(failed(ScanOperation::ReadProjects))
    }

    /// `prepareRecentThreads`.
    async fn start_import(
        &self,
        workspace_root: String,
        completed_sources: Vec<AgentSessionImportSource>,
    ) -> Result<mpsc::Receiver<RecentThread>, AgentSessionScanError> {
        let (outcomes, received) = mpsc::channel(1);
        let settings = self.settings().await.ok();
        let Some(settings) = settings.filter(is_import_on) else {
            return Ok(received);
        };
        let services = Arc::clone(&self.0);
        let root = path_resolve(&[&expand_home_path(&workspace_root, &services.folders.home)]);
        let checked = root.clone();
        let excluded =
            tokio::task::spawn_blocking(move || services.folders.is_excluded_root(&checked));
        if excluded
            .await
            .map_err(failed(ScanOperation::ReadProjects))?
        {
            return Ok(received);
        }
        let homes = instance_homes(&settings, &self.0.folders.home)
            .ok_or("The folder of an instance's sessions is saved as a secret.")
            .map_err(failed(ScanOperation::ReadSettings))?;
        let collected = self.found(homes).await?;
        let services = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let mut import = Import::new(&services, &collected.candidates, &root);
            import.run(&completed_sources, |outcome| {
                outcomes.blocking_send(Ok(outcome)).is_ok()
            });
        });
        Ok(received)
    }
}

impl AgentSessionScanner for SessionScanner {
    fn recent_threads(
        &self,
        workspace_root: String,
        completed_sources: Vec<AgentSessionImportSource>,
    ) -> BoxStream<'static, RecentThread> {
        let scanner = self.clone();
        let started: BoxFuture<'static, _> = async move {
            let started = scanner.start_import(workspace_root, completed_sources);
            match started.await {
                Ok(received) => stream::unfold(received, |mut received| async move {
                    received.recv().await.map(|outcome| (outcome, received))
                })
                .boxed(),
                Err(error) => stream::once(async { Err(error) }).boxed(),
            }
        }
        .boxed();
        started.flatten_stream().boxed()
    }
}
