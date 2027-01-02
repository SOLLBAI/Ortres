//! One sweep at a time, its report, and what asks for the next one.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::drainable_worker::{DrainableWorker, make_drainable_worker};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::Value;
use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;

use super::checkpoint_scratch::clean_checkpoint_scratch;
use super::files::{ProviderLogFiles, Removed, clean_files};
use super::inputs::StorageCleanupInputs;
use super::leftovers::{leftovers_path, retry_leftovers};
use super::measure::OnReadDirectory;
use super::records::{clean_checkpoint_refs, expire_old_tool_outputs};
use super::{
    CleanupError, Counts, Kind, Outcome, REPORT_ENTRY_LIMIT, Report, ReportEntry, Trigger,
    any_worktree_policy, inside, path_key, same_project_worktree_policies,
};
use crate::project::project_service::blocking;
use crate::provider::event_ndjson_logger::provider_thread_log_path;
use crate::worktrees_directory::{basename, dirname, join};

const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Milliseconds since the epoch.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// What `ServerConfig` and the host give.
#[derive(Debug, Clone, Default)]
pub struct CleanupConfig {
    pub base_dir: String,
    pub state_dir: String,
    pub worktrees_dir: String,
    pub browser_artifacts_dir: String,
    pub logs_dir: String,
    /// `providerEventLogPath`; empty falls back to `logs/provider/events.log`.
    pub provider_event_log_path: String,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
}

impl CleanupConfig {
    pub(super) fn provider_log_path(&self) -> String {
        if !self.provider_event_log_path.is_empty() {
            return self.provider_event_log_path.clone();
        }
        join(&join(&self.logs_dir, "provider"), "events.log")
    }
}

async fn thread_log_rows(sql: &SqlClient) -> Result<Vec<(String, bool)>, CleanupError> {
    sql.read(|connection| -> rusqlite::Result<Vec<(String, bool)>> {
        let mut statement = connection.prepare(
            "SELECT thread_id, deleted_at IS NOT NULL FROM orchestration_v2_projection_threads",
        )?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    })
    .await
    .map_err(|error| CleanupError::Failed(error.to_string()))
}

async fn remove_log_files(path: &str) -> io::Result<()> {
    let target = path.to_owned();
    blocking(move || -> io::Result<()> {
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let directory = dirname(&target);
        let prefix = format!("{}.", basename(&target));
        if let Ok(entries) = fs::read_dir(&directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(rest) = name.strip_prefix(&prefix)
                    && !rest.is_empty()
                    && rest.chars().all(|character| character.is_ascii_digit())
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    })
    .await
}

/// Deleting a thread removes its provider event logs once the deleted-thread sweep runs.
async fn remove_deleted_thread_logs(
    sql: &SqlClient,
    provider_event_log_path: &str,
) -> Result<(), CleanupError> {
    let rows = thread_log_rows(sql).await?;
    let live: HashSet<String> = rows
        .iter()
        .filter(|(_, deleted)| !deleted)
        .map(|(thread_id, _)| {
            path_key(&provider_thread_log_path(
                provider_event_log_path,
                thread_id,
            ))
        })
        .collect();
    for (thread_id, deleted) in rows {
        if !deleted {
            continue;
        }
        let log = provider_thread_log_path(provider_event_log_path, &thread_id);
        if live.contains(&path_key(&log)) {
            continue;
        }
        if let Err(error) = remove_log_files(&log).await {
            tracing::warn!(%error, thread_id, "could not remove deleted thread provider log");
        }
    }
    Ok(())
}

/// A terminal as far as it protects a folder.
#[derive(Debug, Clone)]
pub struct LiveTerminal {
    pub status: String,
    pub worktree_path: Option<String>,
    pub cwd: String,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which session stops can free a deleted thread's worktree.
struct Waiting {
    deleted_worktree_waits: bool,
    kept_deleted_worktrees: Vec<String>,
    deletions: u64,
    swept_deletions: u64,
}

/// What a sweep works with.
pub struct Cleanup {
    pub(super) inputs: Arc<dyn StorageCleanupInputs>,
    pub(super) sql: SqlClient,
    pub(super) config: CleanupConfig,
    clock: Clock,
    terminals: Mutex<HashMap<(String, String), LiveTerminal>>,
    /// Oldest measurement first.
    orphan_sizes: Mutex<Vec<(String, Option<u64>)>>,
    /// Folders that had to stay, so the hourly sweep does not walk them again until the thread is
    /// used. A manual run always looks.
    kept_rebuildable: Mutex<HashMap<String, String>>,
    waiting: Mutex<Waiting>,
    on_read_directory: Mutex<Option<OnReadDirectory>>,
}

impl Cleanup {
    pub(super) fn now(&self) -> i64 {
        (self.clock)()
    }

    pub(super) fn kept_rebuildable(&self, folder: &str) -> Option<String> {
        locked(&self.kept_rebuildable).get(folder).cloned()
    }

    pub(super) fn remember_rebuildable(&self, folder: &str, fingerprint: String) {
        locked(&self.kept_rebuildable).insert(folder.to_owned(), fingerprint);
    }

    pub(super) fn orphan_sizes(&self) -> MutexGuard<'_, Vec<(String, Option<u64>)>> {
        locked(&self.orphan_sizes)
    }

    pub(super) fn live_terminals(&self) -> Vec<LiveTerminal> {
        locked(&self.terminals).values().cloned().collect()
    }

    pub(super) fn on_read_directory(&self) -> Option<OnReadDirectory> {
        locked(&self.on_read_directory).clone()
    }

    pub(super) fn leftovers_path(&self) -> String {
        leftovers_path(&self.config.state_dir)
    }

    fn note_terminal(&self, terminal: &Value) {
        let text = |key: &str| terminal[key].as_str().map(str::to_owned);
        let (Some(thread_id), Some(terminal_id)) = (text("threadId"), text("terminalId")) else {
            return;
        };
        locked(&self.terminals).insert(
            (thread_id, terminal_id),
            LiveTerminal {
                status: text("status").unwrap_or_default(),
                worktree_path: text("worktreePath"),
                cwd: text("cwd").unwrap_or_default(),
            },
        );
    }

    /// A `TerminalMetadataStreamEvent`.
    fn note_terminal_event(&self, event: &Value) {
        match event["type"].as_str() {
            Some("snapshot") => {
                locked(&self.terminals).clear();
                for terminal in event["terminals"].as_array().into_iter().flatten() {
                    self.note_terminal(terminal);
                }
            }
            Some("upsert") => self.note_terminal(&event["terminal"]),
            _ => {
                let text = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
                locked(&self.terminals).remove(&(text("threadId"), text("terminalId")));
            }
        }
    }

    async fn clean_file_category(
        &self,
        settings: &ServerSettings,
        kind: Kind,
        now: i64,
        entries: &mut Vec<ReportEntry>,
    ) {
        let (root, days_key, label) = match kind {
            Kind::Logs => (&self.config.logs_dir, "logsAfterDays", "rotated logs"),
            _ => (
                &self.config.browser_artifacts_dir,
                "browserArtifactsAfterDays",
                "browser artifacts",
            ),
        };
        let days = (settings.get("storageCleanup"))
            .and_then(|cleanup| cleanup.get(days_key))
            .and_then(Value::as_i64);
        if days.is_none() {
            return;
        }
        let provider_logs = if kind == Kind::Logs {
            match thread_log_rows(&self.sql).await {
                Ok(threads) => Some(ProviderLogFiles::new(
                    &self.config.provider_log_path(),
                    &threads,
                )),
                Err(error) => {
                    entries.push(ReportEntry {
                        kind,
                        outcome: Outcome::Failed,
                        reason: error.reason(),
                        ..ReportEntry::worktree(None)
                    });
                    return;
                }
            }
        } else {
            None
        };
        let mut removed = Removed::default();
        let cleaned = clean_files(
            self.inputs.as_ref(),
            root,
            days,
            now,
            kind == Kind::Logs,
            provider_logs.as_ref(),
            &mut removed,
            self.on_read_directory(),
        )
        .await;
        let mut entry = ReportEntry {
            kind,
            bytes: (removed.files > 0).then_some(removed.bytes),
            files: (removed.files > 0).then_some(removed.files),
            ..ReportEntry::worktree(None)
        };
        match cleaned {
            Ok(()) if removed.files == 0 => "No expired files".clone_into(&mut entry.reason),
            Ok(()) => {
                entry.outcome = Outcome::Removed;
                entry.reason = format!("Removed {} {label}", removed.files);
            }
            Err(error) => {
                entry.outcome = Outcome::Failed;
                entry.reason = error.reason();
                tracing::warn!(?kind, %error, "storage file cleanup failed");
            }
        }
        entries.push(entry);
    }

    /// `sweep`.
    async fn sweep(&self, trigger: Trigger) -> Result<Report, CleanupError> {
        let deletions_at_start = locked(&self.waiting).deletions;
        let now = self.now();
        let settings = self.inputs.get_settings().await?;
        let mut entries = Vec::new();
        let inputs = self.inputs.as_ref();
        if let Err(error) = Box::pin(clean_checkpoint_refs(&self.sql, inputs, now)).await {
            tracing::warn!(%error, "checkpoint ref cleanup failed");
        }
        if let Err(error) = Box::pin(clean_checkpoint_scratch(inputs, now)).await {
            tracing::warn!(%error, "checkpoint scratch cleanup failed");
        }
        self.clean_worktree_trash(&settings).await;
        let leftovers = self.leftovers_path();
        if let Err(error) = Box::pin(retry_leftovers(inputs, &leftovers, &mut entries)).await {
            let reason = format!(
                "Could not read the record of leftover git metadata: {}",
                error.reason()
            );
            entries.push(ReportEntry::worktree(Some(leftovers)).with(Outcome::Failed, reason));
            tracing::warn!(%error, "storage cleanup could not read leftover git metadata");
        }
        let worktrees = Box::pin(self.clean_worktrees(&settings, now, &mut entries, trigger));
        let (waits, kept) = match worktrees.await {
            Ok(worktrees) => (worktrees.waiting, worktrees.kept),
            Err(error) => {
                entries.push(ReportEntry::worktree(None).with(Outcome::Failed, error.reason()));
                tracing::warn!(%error, "worktree cleanup failed");
                (true, Vec::new())
            }
        };
        {
            let mut waiting = locked(&self.waiting);
            waiting.deleted_worktree_waits = waits;
            waiting.kept_deleted_worktrees = kept;
            waiting.swept_deletions = deletions_at_start;
        }
        // The sweep retries this after a failed effect or a delete before a restart.
        if let Err(error) = inputs.clean_thread_records().await {
            tracing::warn!(%error, "deleted thread content purge failed");
        }
        if let Err(error) = Box::pin(expire_old_tool_outputs(&self.sql, inputs, now)).await {
            tracing::warn!(%error, "old tool output cleanup failed");
        }
        for kind in [Kind::BrowserArtifacts, Kind::Logs] {
            Box::pin(self.clean_file_category(&settings, kind, now, &mut entries)).await;
        }
        if let Err(error) =
            remove_deleted_thread_logs(&self.sql, &self.config.provider_log_path()).await
        {
            tracing::warn!(%error, "deleted thread provider log cleanup failed");
        }
        let mut counts = Counts::default();
        let mut bytes_freed = 0;
        for entry in &entries {
            match entry.outcome {
                Outcome::Removed => counts.removed += 1,
                Outcome::Kept => counts.kept += 1,
                Outcome::Failed => counts.failed += 1,
            }
            bytes_freed += entry
                .bytes_freed
                .unwrap_or(if entry.outcome == Outcome::Kept {
                    0
                } else {
                    entry.bytes.unwrap_or(0)
                });
        }
        entries.sort_by_key(|entry| match entry.outcome {
            Outcome::Failed => 0,
            Outcome::Removed => 1,
            Outcome::Kept if entry.bytes_freed.is_some() => 1,
            Outcome::Kept if entry.kind == Kind::Worktree && entry.thread_id.is_none() => 2,
            Outcome::Kept => 3,
        });
        let omitted_count = entries.len().saturating_sub(REPORT_ENTRY_LIMIT);
        entries.truncate(REPORT_ENTRY_LIMIT);
        Ok(Report {
            trigger,
            started_at: format_iso_millis(now),
            finished_at: format_iso_millis(self.now()),
            entries,
            omitted_count,
            counts,
            bytes_freed,
        })
    }
}

type Completion = Option<(Trigger, oneshot::Sender<Result<Report, CleanupError>>)>;

/// What [`StorageCleanup::start`] listens to.
pub struct StartSources {
    /// `ServerActivation`: nothing is swept before it.
    pub activated: BoxFuture<'static, ()>,
    /// `subscribeChanges`.
    pub settings_changes: BoxStream<'static, ServerSettings>,
    /// `streamDomainEvents`, encoded.
    pub domain_events: BoxStream<'static, Value>,
}

/// `StorageCleanup`.
pub struct StorageCleanup {
    cleanup: Arc<Cleanup>,
    worker: Arc<DrainableWorker<Completion>>,
    reports: watch::Sender<Option<Report>>,
    automatic_sweep_queued: Arc<AtomicBool>,
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Drop for StorageCleanup {
    fn drop(&mut self) {
        self.stop();
    }
}

fn request_sweep(queued: &AtomicBool, worker: &DrainableWorker<Completion>) {
    if !queued.swap(true, Ordering::SeqCst) {
        worker.enqueue(None);
    }
}

impl StorageCleanup {
    pub fn new(
        inputs: Arc<dyn StorageCleanupInputs>,
        sql: SqlClient,
        config: CleanupConfig,
        clock: Clock,
    ) -> Arc<Self> {
        Self::with_reports(inputs, sql, config, clock, watch::Sender::new(None))
    }

    /// [`Self::new`], with reports that can be followed before there is an instance.
    pub fn with_reports(
        inputs: Arc<dyn StorageCleanupInputs>,
        sql: SqlClient,
        config: CleanupConfig,
        clock: Clock,
        reports: watch::Sender<Option<Report>>,
    ) -> Arc<Self> {
        let cleanup = Arc::new(Cleanup {
            inputs,
            sql,
            config,
            clock,
            terminals: Mutex::default(),
            orphan_sizes: Mutex::default(),
            kept_rebuildable: Mutex::default(),
            waiting: Mutex::new(Waiting {
                deleted_worktree_waits: true,
                kept_deleted_worktrees: Vec::new(),
                deletions: 0,
                swept_deletions: 0,
            }),
            on_read_directory: Mutex::default(),
        });
        let automatic_sweep_queued = Arc::new(AtomicBool::new(false));
        let worker = {
            let cleanup = Arc::clone(&cleanup);
            let reports = reports.clone();
            let queued = Arc::clone(&automatic_sweep_queued);
            make_drainable_worker(move |completion: Completion| {
                let cleanup = Arc::clone(&cleanup);
                let reports = reports.clone();
                let queued = Arc::clone(&queued);
                async move {
                    let trigger = match &completion {
                        None => {
                            queued.store(false, Ordering::SeqCst);
                            Trigger::Automatic
                        }
                        Some((trigger, _)) => *trigger,
                    };
                    let swept = Box::pin(cleanup.sweep(trigger)).await;
                    if let Ok(report) = &swept {
                        reports.send_replace(Some(report.clone()));
                    }
                    match completion {
                        // The caller may have gone; the sweep ran all the same.
                        Some((_, completion)) => drop(completion.send(swept)),
                        None => {
                            if let Err(error) = swept {
                                tracing::warn!(%error, "storage cleanup failed");
                            }
                        }
                    }
                    Ok(())
                }
            })
        };
        Arc::new(Self {
            cleanup,
            worker: Arc::new(worker),
            reports,
            automatic_sweep_queued,
            tasks: Mutex::default(),
        })
    }

    /// `runNow`. Dropping it leaves the sweep running.
    pub async fn run_now(&self) -> Result<Report, CleanupError> {
        self.run(Trigger::Manual).await
    }

    /// One sweep after those already queued. Dropping it leaves the sweep running.
    pub async fn run(&self, trigger: Trigger) -> Result<Report, CleanupError> {
        let (completion, done) = oneshot::channel();
        self.worker.enqueue(Some((trigger, completion)));
        done.await
            .unwrap_or_else(|_| Err(CleanupError::Failed("storage cleanup stopped".to_owned())))
    }

    /// `latestReport`.
    pub fn latest_report(&self) -> Option<Report> {
        self.reports.borrow().clone()
    }

    /// `reports`.
    pub fn reports(&self) -> watch::Receiver<Option<Report>> {
        self.reports.subscribe()
    }

    /// `drain`.
    pub async fn drain(&self) {
        self.worker.drain().await;
    }

    /// The listener of `subscribeMetadata`.
    pub fn note_terminal_event(&self, event: &Value) {
        self.cleanup.note_terminal_event(event);
    }

    /// Ends what [`Self::start`] started. A sweep already asked for still runs.
    pub fn stop(&self) {
        for task in locked(&self.tasks).drain(..) {
            task.abort();
        }
    }

    #[cfg(test)]
    pub fn set_on_read_directory(&self, hook: OnReadDirectory) {
        *locked(&self.cleanup.on_read_directory) = Some(hook);
    }

    /// `start`: a sweep now and every hour, on a changed policy, and when a deletion may have
    /// freed a worktree.
    pub async fn start(&self, sources: StartSources) -> Result<(), CleanupError> {
        let StartSources {
            activated,
            mut settings_changes,
            mut domain_events,
        } = sources;
        let last_settings = Arc::new(Mutex::new(self.cleanup.inputs.get_settings().await?));
        let activated = futures::FutureExt::shared(activated);
        let (queued, worker) = (
            Arc::clone(&self.automatic_sweep_queued),
            Arc::clone(&self.worker),
        );
        let parked = activated.clone();
        let hourly = tokio::spawn(async move {
            parked.await;
            loop {
                request_sweep(&queued, &worker);
                worker.drain().await;
                tokio::time::sleep(SWEEP_INTERVAL).await;
            }
        });
        let (queued, worker) = (
            Arc::clone(&self.automatic_sweep_queued),
            Arc::clone(&self.worker),
        );
        let (parked, last) = (activated.clone(), Arc::clone(&last_settings));
        let changed = tokio::spawn(async move {
            parked.await;
            while let Some(settings) = settings_changes.next().await {
                {
                    let mut last = locked(&last);
                    if settings.get("storageCleanup") == last.get("storageCleanup")
                        && settings.get("worktreeCleanup") == last.get("worktreeCleanup")
                        && same_project_worktree_policies(&settings, &last)
                    {
                        continue;
                    }
                    *last = settings;
                }
                request_sweep(&queued, &worker);
            }
        });
        let (queued, worker) = (
            Arc::clone(&self.automatic_sweep_queued),
            Arc::clone(&self.worker),
        );
        let cleanup = Arc::clone(&self.cleanup);
        let events = tokio::spawn(async move {
            activated.await;
            while let Some(event) = domain_events.next().await {
                if wants_sweep(&cleanup, &last_settings, &event).await {
                    request_sweep(&queued, &worker);
                }
            }
            tracing::warn!("Storage cleanup event stream ended");
        });
        locked(&self.tasks).extend(
            [hourly, changed, events]
                .iter()
                .map(tokio::task::JoinHandle::abort_handle),
        );
        Ok(())
    }
}

/// Whether a domain event may have freed something.
async fn wants_sweep(
    cleanup: &Cleanup,
    last_settings: &Mutex<ServerSettings>,
    event: &Value,
) -> bool {
    let payload = &event["payload"];
    let status = payload["status"].as_str();
    {
        let mut waiting = locked(&cleanup.waiting);
        if event["type"] == "thread.deleted" {
            waiting.deletions += 1;
            return true;
        }
        if event["type"] != "provider-session.updated"
            || !matches!(status, Some("stopped" | "error"))
        {
            return false;
        }
        if !waiting.deleted_worktree_waits && waiting.deletions == waiting.swept_deletions {
            let cwd = path_key(payload["cwd"].as_str().unwrap_or_default());
            let held = waiting
                .kept_deleted_worktrees
                .iter()
                .any(|worktree| path_key(worktree) == cwd || inside(worktree, &cwd));
            if !held {
                return false;
            }
        }
    }
    if !any_worktree_policy(&locked(last_settings), |rules| rules.worktree_on_delete) {
        return false;
    }
    if status == Some("error") {
        let id = payload["id"].as_str().unwrap_or_default();
        return !cleanup.inputs.is_live(id).await;
    }
    true
}
