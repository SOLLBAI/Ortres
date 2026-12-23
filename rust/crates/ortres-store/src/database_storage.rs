#![allow(dead_code)]

//! Port of `apps/server/src/persistence/DatabaseStorage.ts`.
//!
//! This crate has no async runtime, so [`DatabaseStorageRuntime`] supplies the clock and the
//! tasks, and [`DatabaseStorageDeps`] the services that live in crates above this one.

use std::future::{Future, poll_fn};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::database_maintenance::{SqlFn, reclaim_files, reclaim_space_shortfall};

/// Bound each reclaim pass to one minute of churn.
pub const RECLAIM_PAGES_PER_PASS: u32 = 1024;
pub const COMPACTION_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

const MINUTE: Duration = Duration::from_secs(60);
const COMPACTION_SLICE_NANOS: u64 = 25_000_000;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// `DatabaseStorageStatus` of `packages/contracts/src/settings.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseStorageStatus {
    pub database_bytes: i64,
    pub reclaimable_bytes: i64,
    pub incremental_vacuum_enabled: bool,
    pub compact_command: String,
    pub can_reclaim: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reclaim_failure: Option<String>,
}

/// `DatabaseReclaimError` of `packages/contracts/src/settings.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseReclaimError {
    pub reason: String,
}

impl DatabaseReclaimError {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    pub fn tag(&self) -> &'static str {
        "DatabaseReclaimError"
    }
}

impl std::fmt::Display for DatabaseReclaimError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for DatabaseReclaimError {}

/// Stops this server so its desktop app or background service starts it again; `None` when run by
/// hand.
pub type ServerRestart = Option<Arc<dyn Fn() -> BoxFuture<()> + Send + Sync>>;

pub trait DatabaseStorageRuntime: Send + Sync {
    fn current_time_millis(&self) -> i64;
    fn monotonic_time_nanos(&self) -> u64;
    fn sleep(&self, duration: Duration) -> BoxFuture<()>;
    /// `forkParked`: returns once the task is parked. It must stop when the server closes the
    /// database.
    fn fork_parked(&self, task: BoxFuture<()>) -> BoxFuture<()>;
    /// `Effect.forkDetach`: the task outlives the request that started it.
    fn fork_detached(&self, task: BoxFuture<()>);
}

/// The counts of `ProjectionMaintenanceV2.pruneEventStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneEventStoreResult {
    pub deleted_event_count: i64,
    pub deleted_receipt_count: i64,
    pub reclaimable_bytes: i64,
}

/// Awaited between pages, so background maintenance leaves the database to everyone else.
pub type BetweenPages = Arc<dyn Fn() -> BoxFuture<()> + Send + Sync>;

pub type PruneEventStoreFn =
    Arc<dyn Fn(BetweenPages) -> BoxFuture<Result<PruneEventStoreResult, String>> + Send + Sync>;

/// What `reclaimSpaceShortfall` reads from the file systems of the database and of SQLite's
/// temporary files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReclaimDiskSpace {
    pub database_free_bytes: i64,
    pub temp_free_bytes: i64,
    pub same_device: bool,
}

/// Reads the disk space for a repair of the database at this path.
pub type ReclaimDiskSpaceFn =
    Arc<dyn Fn(String) -> BoxFuture<Result<ReclaimDiskSpace, String>> + Send + Sync>;

/// What the service reports to the server's log and trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseStorageLog {
    /// The end of one `DatabaseStorage.reclaim` span, with its `db.reclaimed_pages`.
    ReclaimSpan {
        reclaimed_pages: u32,
    },
    InspectionFailed {
        cause: String,
    },
    ReclamationFailed {
        cause: String,
    },
    Compacted(PruneEventStoreResult),
    CompactionFailed {
        cause: String,
    },
    RestartingToReclaim,
}

impl DatabaseStorageLog {
    pub fn message(&self) -> &'static str {
        match self {
            Self::ReclaimSpan { .. } => "DatabaseStorage.reclaim",
            Self::InspectionFailed { .. } => "Database storage inspection failed",
            Self::ReclamationFailed { .. } => "Database space reclamation failed",
            Self::Compacted(_) => "Compacted orchestration history",
            Self::CompactionFailed { .. } => "Orchestration history compaction failed",
            Self::RestartingToReclaim => "Restarting to reclaim database space",
        }
    }
}

pub struct DatabaseStorageDeps {
    pub sql: SqlFn,
    pub db_path: String,
    pub base_dir: String,
    pub restart: ServerRestart,
    pub runtime: Arc<dyn DatabaseStorageRuntime>,
    pub prune_event_store: PruneEventStoreFn,
    pub reclaim_disk_space: ReclaimDiskSpaceFn,
    pub log: Arc<dyn Fn(DatabaseStorageLog) + Send + Sync>,
}

/// One decimal, a tie rounding up as `toFixed(1)` does.
fn format_gib(bytes: i64) -> String {
    let tenths = (i128::from(bytes) * 10 + (1 << 29)) >> 30;
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

/// `path.resolve`: absolute, with `.` and `..` removed without reading the file system.
fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            component => resolved.push(component),
        }
    }
    resolved
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn yield_now() {
    let mut yielded = false;
    poll_fn(|context| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        context.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

#[derive(Default)]
struct StatusRef {
    version: u64,
    status: Option<DatabaseStorageStatus>,
    waiting: Vec<Waker>,
}

/// The current status, then each later one. A reader that falls behind skips to the latest.
pub struct DatabaseStorageStatusChanges {
    status: Arc<Mutex<StatusRef>>,
    seen: Option<u64>,
}

impl DatabaseStorageStatusChanges {
    /// Ready with a status not returned yet; `None` until the first one was read.
    pub fn poll_next(&mut self, context: &mut Context<'_>) -> Poll<Option<DatabaseStorageStatus>> {
        let mut current = lock(&self.status);
        if self.seen != Some(current.version) {
            self.seen = Some(current.version);
            return Poll::Ready(current.status.clone());
        }
        if !current
            .waiting
            .iter()
            .any(|waker| waker.will_wake(context.waker()))
        {
            current.waiting.push(context.waker().clone());
        }
        Poll::Pending
    }

    pub async fn next(&mut self) -> Option<DatabaseStorageStatus> {
        poll_fn(|context| self.poll_next(context)).await
    }
}

/// Only VACUUM changes these, and doctor refuses to VACUUM while a server has the database open.
#[derive(Debug, Clone, Copy)]
struct Layout {
    page_size: i64,
    auto_vacuum: i64,
}

impl Layout {
    fn incremental_vacuum(self) -> bool {
        self.auto_vacuum == 2
    }
}

struct Pages {
    database_bytes: i64,
    reclaimable_bytes: i64,
    incremental_vacuum: bool,
}

struct Inner {
    deps: DatabaseStorageDeps,
    /// The notice shows host-shell quoting verbatim; desktop needs its launcher because t3 is
    /// absent from PATH.
    compact_command: String,
    doctor_targets_this_database: bool,
    layout: Mutex<Option<Layout>>,
    reclaim_failure: Mutex<Option<String>>,
    status: Arc<Mutex<StatusRef>>,
}

impl Inner {
    async fn pragma(&self, name: &str) -> Result<i64, String> {
        let rows = (self.deps.sql)(format!("PRAGMA {name}")).await?;
        Ok(rows
            .first()
            .and_then(|row| row.get(name))
            .and_then(Value::as_i64)
            .unwrap_or(0))
    }

    async fn read_layout(&self) -> Result<Layout, String> {
        let known = *lock(&self.layout);
        if let Some(layout) = known {
            return Ok(layout);
        }
        let layout = Layout {
            page_size: self.pragma("page_size").await?,
            auto_vacuum: self.pragma("auto_vacuum").await?,
        };
        *lock(&self.layout) = Some(layout);
        Ok(layout)
    }

    async fn read_pages(&self) -> Result<Pages, String> {
        let layout = self.read_layout().await?;
        Ok(Pages {
            database_bytes: self.pragma("page_count").await? * layout.page_size,
            reclaimable_bytes: self.pragma("freelist_count").await? * layout.page_size,
            incremental_vacuum: layout.incremental_vacuum(),
        })
    }

    async fn publish_status(&self) {
        if !self.doctor_targets_this_database {
            return;
        }
        let pages = match self.read_pages().await {
            Ok(pages) => pages,
            Err(cause) => {
                (self.deps.log)(DatabaseStorageLog::InspectionFailed { cause });
                return;
            }
        };
        let next = Some(DatabaseStorageStatus {
            database_bytes: pages.database_bytes,
            reclaimable_bytes: pages.reclaimable_bytes,
            incremental_vacuum_enabled: pages.incremental_vacuum,
            compact_command: self.compact_command.clone(),
            can_reclaim: self.deps.restart.is_some(),
            reclaim_failure: lock(&self.reclaim_failure).clone(),
        });
        let waiting = {
            let mut current = lock(&self.status);
            // Every set reaches each open Storage page; most passes change nothing.
            if current.status == next {
                return;
            }
            current.status = next;
            current.version += 1;
            std::mem::take(&mut current.waiting)
        };
        waiting.into_iter().for_each(Waker::wake);
    }

    async fn reclaim(&self) {
        let mut reclaimed_pages = 0;
        let result = self.reclaim_pages(&mut reclaimed_pages).await;
        // The pass reports once; each page's two PRAGMAs would flood the server trace.
        (self.deps.log)(DatabaseStorageLog::ReclaimSpan { reclaimed_pages });
        if let Err(cause) = result {
            (self.deps.log)(DatabaseStorageLog::ReclamationFailed { cause });
        }
    }

    async fn reclaim_pages(&self, page: &mut u32) -> Result<(), String> {
        if !self.read_layout().await?.incremental_vacuum() {
            return Ok(());
        }
        // incremental_vacuum(1) frees one page. Yield between pages.
        while *page < RECLAIM_PAGES_PER_PASS {
            if self.pragma("freelist_count").await? == 0 {
                break;
            }
            (self.deps.sql)("PRAGMA incremental_vacuum(1)".to_owned()).await?;
            yield_now().await;
            *page += 1;
        }
        Ok(())
    }

    /// Even a pass that deletes nothing scans the event store. Persist completion
    /// so restarting does not trigger another scan before the six-hour interval.
    async fn compact(&self) {
        let runtime = Arc::clone(&self.deps.runtime);
        let slice_started = Arc::new(Mutex::new(runtime.monotonic_time_nanos()));
        let between_pages: BetweenPages = Arc::new(move || {
            let runtime = Arc::clone(&runtime);
            let slice_started = Arc::clone(&slice_started);
            Box::pin(async move {
                let elapsed = runtime
                    .monotonic_time_nanos()
                    .saturating_sub(*lock(&slice_started));
                if elapsed < COMPACTION_SLICE_NANOS {
                    return;
                }
                // Keep background maintenance at 10% duty, including pages that exceed the budget.
                runtime
                    .sleep(Duration::from_nanos(elapsed.saturating_mul(9)))
                    .await;
                *lock(&slice_started) = runtime.monotonic_time_nanos();
            })
        });
        match (self.deps.prune_event_store)(between_pages).await {
            Ok(result) => {
                let completed_at = self.deps.runtime.current_time_millis();
                let _ = std::fs::write(
                    compacted_at_path(&self.deps.db_path),
                    completed_at.to_string(),
                );
                if result.deleted_event_count > 0 || result.deleted_receipt_count > 0 {
                    (self.deps.log)(DatabaseStorageLog::Compacted(result));
                }
            }
            Err(cause) => (self.deps.log)(DatabaseStorageLog::CompactionFailed { cause }),
        }
    }

    async fn request_reclaim(&self) -> Result<(), DatabaseReclaimError> {
        let unprepared = |_| DatabaseReclaimError::new("Could not prepare the repair. Try again.");
        let Some(restart) = self
            .deps
            .restart
            .as_ref()
            .filter(|_| self.doctor_targets_this_database)
        else {
            return Err(DatabaseReclaimError::new(format!(
                "Stop Ortres on this machine, then run: {}",
                self.compact_command
            )));
        };
        // Only databases without automatic shrinking need it; a stale dialog can ask after another
        // client's repair.
        if self.read_layout().await.map_err(unprepared)?.auto_vacuum != 0 {
            return Err(DatabaseReclaimError::new(
                "This database already shrinks on its own. Nothing to reclaim.",
            ));
        }
        let pages = self.read_pages().await.map_err(unprepared)?;
        let space = (self.deps.reclaim_disk_space)(self.deps.db_path.clone())
            .await
            .map_err(unprepared)?;
        if let Some(shortfall) = reclaim_space_shortfall(
            space.database_free_bytes,
            space.temp_free_bytes,
            space.same_device,
            pages.database_bytes - pages.reclaimable_bytes,
        ) {
            return Err(DatabaseReclaimError::new(format!(
                "Reclaiming needs {} of free disk space on this machine. {} is free.",
                format_gib(shortfall.needed_bytes),
                format_gib(shortfall.free_bytes)
            )));
        }
        let (request, failure) = reclaim_files(&self.deps.db_path);
        match std::fs::remove_file(failure) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(unprepared(error.to_string()));
            }
            _ => {}
        }
        *lock(&self.reclaim_failure) = None;
        self.publish_status().await;
        let requested_at = self.deps.runtime.current_time_millis();
        // No await until the restart is on its way: a request dropped between the two would repair
        // on some unrelated later exit.
        std::fs::write(request, requested_at.to_string())
            .map_err(|error| unprepared(error.to_string()))?;
        // Reply before stopping: the restart closes this connection.
        let delay = self.deps.runtime.sleep(Duration::from_millis(500));
        let restart = Arc::clone(restart);
        self.deps.runtime.fork_detached(Box::pin(async move {
            delay.await;
            restart().await;
        }));
        (self.deps.log)(DatabaseStorageLog::RestartingToReclaim);
        Ok(())
    }
}

fn compacted_at_path(db_path: &str) -> PathBuf {
    Path::new(db_path)
        .parent()
        .unwrap_or(Path::new(""))
        .join("compacted-at")
}

/// How long after the start the first compaction runs, from the time the last one finished.
fn first_compaction_delay(last_compacted_at: Option<f64>, now_millis: i64) -> Duration {
    let interval = COMPACTION_INTERVAL.as_millis() as f64;
    let until_due = last_compacted_at
        .filter(|at| at.is_finite())
        .map_or(0.0, |at| at + interval - now_millis as f64);
    Duration::from_millis(until_due.clamp(MINUTE.as_millis() as f64, interval) as u64)
}

/// `DatabaseStorage`.
#[derive(Clone)]
pub struct DatabaseStorage {
    inner: Arc<Inner>,
}

impl DatabaseStorage {
    /// Return free pages to the filesystem on databases with incremental auto_vacuum.
    pub async fn reclaim(&self) {
        self.inner.reclaim().await;
    }

    /// Current file accounting, re-published after each maintenance pass. Null until first read.
    pub fn status(&self) -> DatabaseStorageStatusChanges {
        DatabaseStorageStatusChanges {
            status: Arc::clone(&self.inner.status),
            seen: None,
        }
    }

    /// Checks free space, then stops the server; its shutdown runs the offline repair.
    pub async fn request_reclaim(&self) -> Result<(), DatabaseReclaimError> {
        self.inner.request_reclaim().await
    }
}

/// `make`. `resolve_host_cli_command` returns the command line for a `t3` subcommand and its
/// arguments, quoted for the host's shell.
pub async fn make(
    deps: DatabaseStorageDeps,
    resolve_host_cli_command: impl FnOnce(&str, &[&str]) -> String,
) -> DatabaseStorage {
    let (_, failure) = reclaim_files(&deps.db_path);
    let db_path = Path::new(&deps.db_path);
    // doctor --base-dir targets userdata, not implicit dev homes; suppress status to avoid touching
    // the live install.
    let doctor_path = Path::new(&deps.base_dir)
        .join("userdata")
        .join(db_path.file_name().unwrap_or_default());
    let inner = Arc::new(Inner {
        compact_command: resolve_host_cli_command("doctor", &["--base-dir", &deps.base_dir]),
        doctor_targets_this_database: resolve(db_path) == resolve(&doctor_path),
        layout: Mutex::new(None),
        reclaim_failure: Mutex::new(std::fs::read_to_string(failure).ok()),
        status: Arc::default(),
        deps,
    });
    let runtime = Arc::clone(&inner.deps.runtime);
    let last_compacted_at = std::fs::read_to_string(compacted_at_path(&inner.deps.db_path))
        .ok()
        .and_then(|text| text.trim().parse::<f64>().ok());
    let first_delay = first_compaction_delay(last_compacted_at, runtime.current_time_millis());

    let storage = Arc::clone(&inner);
    let compaction = async move {
        let runtime = &storage.deps.runtime;
        runtime.sleep(first_delay).await;
        loop {
            storage.compact().await;
            storage.publish_status().await;
            runtime.sleep(COMPACTION_INTERVAL).await;
        }
    };
    runtime.fork_parked(Box::pin(compaction)).await;
    let storage = Arc::clone(&inner);
    let reclamation = async move {
        let runtime = &storage.deps.runtime;
        storage.publish_status().await;
        loop {
            runtime.sleep(MINUTE).await;
            storage.reclaim().await;
            storage.publish_status().await;
        }
    };
    runtime.fork_parked(Box::pin(reclamation)).await;
    DatabaseStorage { inner }
}

/// `layer` builds the same service as [`make`].
pub async fn layer(
    deps: DatabaseStorageDeps,
    resolve_host_cli_command: impl FnOnce(&str, &[&str]) -> String,
) -> DatabaseStorage {
    make(deps, resolve_host_cli_command).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::Wake;

    use pretty_assertions::assert_eq;
    use rusqlite::Connection;
    use rusqlite::types::ValueRef;
    use serde_json::{Map, json};

    use super::*;

    /// 2026-10-19T00:00:00Z.
    const STARTUP_TIME: i64 = 1_792_368_000_000;

    #[derive(Default)]
    struct Woken(AtomicBool);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct Clock {
        elapsed: Duration,
        sleepers: Vec<Duration>,
    }

    /// Runs tasks on a clock that only `adjust` moves.
    #[derive(Default)]
    struct TestRuntime {
        clock: Arc<Mutex<Clock>>,
        tasks: Mutex<Vec<BoxFuture<()>>>,
        started: Mutex<Vec<BoxFuture<()>>>,
    }

    impl DatabaseStorageRuntime for TestRuntime {
        fn current_time_millis(&self) -> i64 {
            STARTUP_TIME + lock(&self.clock).elapsed.as_millis() as i64
        }

        fn monotonic_time_nanos(&self) -> u64 {
            lock(&self.clock).elapsed.as_nanos() as u64
        }

        fn sleep(&self, duration: Duration) -> BoxFuture<()> {
            let clock = Arc::clone(&self.clock);
            let until = {
                let mut clock = lock(&clock);
                let until = clock.elapsed + duration;
                clock.sleepers.push(until);
                until
            };
            Box::pin(poll_fn(move |_| {
                if lock(&clock).elapsed >= until {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }))
        }

        fn fork_parked(&self, task: BoxFuture<()>) -> BoxFuture<()> {
            lock(&self.started).push(task);
            Box::pin(std::future::ready(()))
        }

        fn fork_detached(&self, task: BoxFuture<()>) {
            lock(&self.started).push(task);
        }
    }

    impl TestRuntime {
        /// Polls every task until none can go on without the clock.
        fn settle(&self) {
            let woken = Arc::new(Woken::default());
            let waker = Waker::from(Arc::clone(&woken));
            let mut context = Context::from_waker(&waker);
            loop {
                woken.0.store(false, Ordering::SeqCst);
                let mut tasks = lock(&self.tasks);
                tasks.append(&mut lock(&self.started));
                tasks.retain_mut(|task| task.as_mut().poll(&mut context).is_pending());
                if !woken.0.load(Ordering::SeqCst) && lock(&self.started).is_empty() {
                    return;
                }
            }
        }

        fn run<T>(&self, future: impl Future<Output = T>) -> T {
            let waker = Waker::from(Arc::new(Woken::default()));
            let mut future = std::pin::pin!(future);
            for _ in 0..100_000 {
                let polled = future.as_mut().poll(&mut Context::from_waker(&waker));
                self.settle();
                if let Poll::Ready(value) = polled {
                    return value;
                }
            }
            panic!("the future waits for something no task will do");
        }

        fn adjust(&self, duration: Duration) {
            let target = lock(&self.clock).elapsed + duration;
            loop {
                self.settle();
                let mut clock = lock(&self.clock);
                let now = clock.elapsed;
                clock.sleepers.retain(|until| *until > now);
                let next = clock.sleepers.iter().min().copied();
                match next.filter(|next| *next <= target) {
                    Some(next) => clock.elapsed = next,
                    None => {
                        clock.elapsed = target;
                        break;
                    }
                }
            }
            self.settle();
        }
    }

    type Shared = Arc<Mutex<Connection>>;

    fn query(connection: &Shared, sql: &str) -> Result<Vec<Value>, String> {
        let connection = lock(connection);
        let mut statement = connection.prepare(sql).map_err(|error| error.to_string())?;
        let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let rows = statement
            .query_map([], |row| {
                let mut object = Map::new();
                for (index, name) in names.iter().enumerate() {
                    let value = match row.get_ref(index)? {
                        ValueRef::Integer(value) => json!(value),
                        ValueRef::Text(value) => json!(String::from_utf8_lossy(value)),
                        _ => Value::Null,
                    };
                    object.insert(name.clone(), value);
                }
                Ok(Value::Object(object))
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<_, _>>()
            .map_err(|error| error.to_string())
    }

    fn database(auto_vacuum: &str) -> Shared {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(&format!(
                "PRAGMA auto_vacuum = {auto_vacuum}; CREATE TABLE first (value TEXT);"
            ))
            .unwrap();
        Arc::new(Mutex::new(connection))
    }

    fn free_pages(connection: &Shared) -> i64 {
        query(connection, "PRAGMA freelist_count").unwrap()[0]["freelist_count"]
            .as_i64()
            .unwrap()
    }

    struct Fixture {
        home: tempfile::TempDir,
        runtime: Arc<TestRuntime>,
        connection: Shared,
        logs: Arc<Mutex<Vec<DatabaseStorageLog>>>,
    }

    impl Fixture {
        fn new(auto_vacuum: &str) -> Self {
            let home = tempfile::tempdir().unwrap();
            std::fs::create_dir(home.path().join("userdata")).unwrap();
            Self {
                home,
                runtime: Arc::default(),
                connection: database(auto_vacuum),
                logs: Arc::default(),
            }
        }

        fn state_file(&self, name: &str) -> PathBuf {
            self.home.path().join("userdata").join(name)
        }

        fn deps(&self) -> DatabaseStorageDeps {
            let connection = Arc::clone(&self.connection);
            let logs = Arc::clone(&self.logs);
            DatabaseStorageDeps {
                sql: Arc::new(move |sql| Box::pin(std::future::ready(query(&connection, &sql)))),
                db_path: self.state_file("statev2.sqlite").to_str().unwrap().into(),
                base_dir: self.home.path().to_str().unwrap().into(),
                restart: None,
                runtime: Arc::clone(&self.runtime) as Arc<dyn DatabaseStorageRuntime>,
                prune_event_store: Arc::new(|_| Box::pin(std::future::ready(Ok(NOTHING_PRUNED)))),
                reclaim_disk_space: Arc::new(|_| {
                    Box::pin(std::future::ready(Ok(ReclaimDiskSpace {
                        database_free_bytes: i64::MAX,
                        temp_free_bytes: i64::MAX,
                        same_device: true,
                    })))
                }),
                log: Arc::new(move |log| lock(&logs).push(log)),
            }
        }

        fn start(&self, deps: DatabaseStorageDeps) -> DatabaseStorage {
            self.runtime.run(layer(deps, |subcommand, args| {
                format!("t3 {subcommand} {}", args.join(" "))
            }))
        }

        fn shown(&self, storage: &DatabaseStorage) -> DatabaseStorageStatus {
            self.runtime.run(async {
                let mut changes = storage.status();
                loop {
                    if let Some(status) = changes.next().await {
                        return status;
                    }
                }
            })
        }

        fn logged(&self) -> Vec<DatabaseStorageLog> {
            std::mem::take(&mut lock(&self.logs))
        }
    }

    const NOTHING_PRUNED: PruneEventStoreResult = PruneEventStoreResult {
        deleted_event_count: 0,
        deleted_receipt_count: 0,
        reclaimable_bytes: 0,
    };

    fn restart(restarted: &Arc<AtomicBool>) -> ServerRestart {
        let restarted = Arc::clone(restarted);
        Some(Arc::new(move || {
            restarted.store(true, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }))
    }

    #[test]
    fn a_new_database_returns_freed_pages_online_without_losing_data() {
        let fixture = Fixture::new("INCREMENTAL");
        let storage = fixture.start(fixture.deps());
        let sql = |sql: &str| query(&fixture.connection, sql).unwrap();
        assert_eq!(sql("PRAGMA auto_vacuum"), [json!({ "auto_vacuum": 2 })]);
        lock(&fixture.connection)
            .execute_batch(
                "CREATE TABLE retained (value TEXT);
                 INSERT INTO retained VALUES ('keep');
                 CREATE TABLE discarded (value BLOB);
                 INSERT INTO discarded VALUES (zeroblob(6291456));
                 DROP TABLE discarded;",
            )
            .unwrap();
        let before = free_pages(&fixture.connection);
        assert!(before > 1024);
        fixture.runtime.run(storage.reclaim());
        assert_eq!(before - free_pages(&fixture.connection), 1024);
        assert_eq!(
            fixture.logged(),
            [DatabaseStorageLog::ReclaimSpan {
                reclaimed_pages: 1024
            }]
        );
        fixture.runtime.run(storage.reclaim());
        assert_eq!(free_pages(&fixture.connection), 0);
        assert_eq!(
            sql("SELECT value FROM retained"),
            [json!({ "value": "keep" })]
        );
    }

    #[test]
    fn remembers_completion_only_after_the_paced_pass_finishes() {
        let fixture = Fixture::new("INCREMENTAL");
        let runtime = &fixture.runtime;
        let timestamp = fixture.state_file("compacted-at");
        let reached = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicBool::new(false));
        let mut deps = fixture.deps();
        deps.prune_event_store = {
            let (runtime, reached, completed) = (
                Arc::clone(runtime),
                Arc::clone(&reached),
                Arc::clone(&completed),
            );
            Arc::new(move |between_pages| {
                let (runtime, reached, completed) = (
                    Arc::clone(&runtime),
                    Arc::clone(&reached),
                    Arc::clone(&completed),
                );
                Box::pin(async move {
                    runtime.sleep(Duration::from_millis(30)).await;
                    reached.store(true, Ordering::SeqCst);
                    between_pages().await;
                    completed.store(true, Ordering::SeqCst);
                    Ok(NOTHING_PRUNED)
                })
            })
        };
        let _storage = fixture.start(deps);
        runtime.adjust(MINUTE);
        runtime.adjust(Duration::from_millis(30));
        assert!(reached.load(Ordering::SeqCst));
        assert!(!completed.load(Ordering::SeqCst));
        assert!(!timestamp.exists());
        runtime.adjust(Duration::from_millis(269));
        assert!(!completed.load(Ordering::SeqCst));
        assert!(!timestamp.exists());
        runtime.adjust(Duration::from_millis(1));
        assert!(completed.load(Ordering::SeqCst));
        assert_eq!(
            std::fs::read_to_string(&timestamp).unwrap(),
            (STARTUP_TIME + 60_000 + 300).to_string()
        );
    }

    #[test]
    fn a_reclaim_from_settings_saves_its_request_then_restarts_the_server_after_replying() {
        let restarted = Arc::new(AtomicBool::new(false));

        // Nothing starts a server run by hand again, so it keeps pointing at the command.
        let by_hand = Fixture::new("NONE");
        let storage = by_hand.start(by_hand.deps());
        let refused = by_hand.runtime.run(storage.request_reclaim()).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!(
                "Stop Ortres on this machine, then run: t3 doctor --base-dir {}",
                by_hand.home.path().display()
            )
        );
        assert!(!by_hand.state_file("reclaim-requested").exists());
        // A database that already shrinks on its own (or a stale dialog after another client's
        // repair) has nothing to reclaim, so it must not restart.
        for auto_vacuum in ["FULL", "INCREMENTAL"] {
            let fixture = Fixture::new(auto_vacuum);
            let storage = fixture.start(DatabaseStorageDeps {
                restart: restart(&restarted),
                ..fixture.deps()
            });
            let refused = fixture.runtime.run(storage.request_reclaim()).unwrap_err();
            assert_eq!(
                refused.reason, "This database already shrinks on its own. Nothing to reclaim.",
                "{auto_vacuum}"
            );
            assert!(!fixture.state_file("reclaim-requested").exists());
        }

        let fixture = Fixture::new("NONE");
        let failure = fixture.state_file("reclaim-failed");
        std::fs::write(&failure, "an earlier failure").unwrap();
        let storage = fixture.start(DatabaseStorageDeps {
            restart: restart(&restarted),
            ..fixture.deps()
        });
        assert_eq!(
            fixture.shown(&storage).reclaim_failure.as_deref(),
            Some("an earlier failure")
        );
        fixture.runtime.run(storage.request_reclaim()).unwrap();
        // The retry clears it at once, so Settings shows the restart, not the old failure.
        assert_eq!(fixture.shown(&storage).reclaim_failure, None);
        assert!(fixture.state_file("reclaim-requested").exists());
        assert!(!failure.exists());
        fixture.runtime.adjust(Duration::from_millis(499));
        assert!(
            !restarted.load(Ordering::SeqCst),
            "the reply must go out before the restart"
        );
        fixture.runtime.adjust(Duration::from_millis(1));
        assert!(restarted.load(Ordering::SeqCst));
    }

    #[test]
    fn a_reclaim_without_the_disk_space_changes_nothing() {
        let fixture = Fixture::new("NONE");
        let restarted = Arc::new(AtomicBool::new(false));
        let space = |result: Result<ReclaimDiskSpace, String>| -> ReclaimDiskSpaceFn {
            Arc::new(move |_| Box::pin(std::future::ready(result.clone())))
        };
        std::fs::write(fixture.state_file("reclaim-failed"), "kept").unwrap();
        for (disk, reason) in [
            (
                Ok(ReclaimDiskSpace {
                    database_free_bytes: 0,
                    temp_free_bytes: 0,
                    same_device: true,
                }),
                "Reclaiming needs 0.0 GiB of free disk space on this machine. 0.0 GiB is free.",
            ),
            (
                Err("statfs".to_owned()),
                "Could not prepare the repair. Try again.",
            ),
        ] {
            let storage = fixture.start(DatabaseStorageDeps {
                restart: restart(&restarted),
                reclaim_disk_space: space(disk),
                ..fixture.deps()
            });
            let refused = fixture.runtime.run(storage.request_reclaim()).unwrap_err();
            assert_eq!(refused.reason, reason);
        }
        fixture.runtime.adjust(MINUTE);
        assert!(!restarted.load(Ordering::SeqCst));
        assert!(!fixture.state_file("reclaim-requested").exists());
        assert!(fixture.state_file("reclaim-failed").exists());
    }

    #[test]
    fn shows_no_status_for_a_database_doctor_would_not_open() {
        let fixture = Fixture::new("NONE");
        let restarted = Arc::new(AtomicBool::new(false));
        let storage = fixture.start(DatabaseStorageDeps {
            db_path: fixture
                .home
                .path()
                .join("dev/statev2.sqlite")
                .to_str()
                .unwrap()
                .into(),
            restart: restart(&restarted),
            ..fixture.deps()
        });
        fixture.runtime.adjust(MINUTE);
        assert_eq!(fixture.runtime.run(storage.status().next()), None);
        let refused = fixture.runtime.run(storage.request_reclaim()).unwrap_err();
        assert!(refused.reason.starts_with("Stop Ortres on this machine"));
    }

    #[test]
    fn a_failed_pass_is_logged_and_the_next_one_still_runs() {
        let fixture = Fixture::new("INCREMENTAL");
        let _storage = fixture.start(DatabaseStorageDeps {
            sql: Arc::new(|_| Box::pin(std::future::ready(Err("locked".to_owned())))),
            prune_event_store: Arc::new(|_| {
                Box::pin(std::future::ready(Err("corrupt".to_owned())))
            }),
            ..fixture.deps()
        });
        let count = |logs: &[DatabaseStorageLog], message: &str| {
            logs.iter().filter(|log| log.message() == message).count()
        };
        fixture.runtime.adjust(COMPACTION_INTERVAL + MINUTE);
        let logs = fixture.logged();
        assert_eq!(count(&logs, "Orchestration history compaction failed"), 2);
        assert_eq!(count(&logs, "Database space reclamation failed"), 361);
        assert_eq!(count(&logs, "DatabaseStorage.reclaim"), 361);
        assert!(count(&logs, "Database storage inspection failed") > 361);
        assert!(!fixture.state_file("compacted-at").exists());
    }

    #[test]
    fn a_restart_waits_out_the_rest_of_the_compaction_interval() {
        let hours = |hours: i64| hours * 60 * 60 * 1000;
        for (last, expected) in [
            (None, MINUTE),
            (Some(f64::NAN), MINUTE),
            (Some(f64::INFINITY), MINUTE),
            (Some((STARTUP_TIME - hours(7)) as f64), MINUTE),
            (
                Some((STARTUP_TIME - hours(2)) as f64),
                Duration::from_secs(4 * 60 * 60),
            ),
            (Some((STARTUP_TIME + hours(2)) as f64), COMPACTION_INTERVAL),
        ] {
            assert_eq!(first_compaction_delay(last, STARTUP_TIME), expected);
        }
    }

    #[test]
    fn formats_gib_as_to_fixed_does() {
        let gib = 1_i64 << 30;
        assert_eq!(format_gib(0), "0.0 GiB");
        assert_eq!(format_gib(gib + gib / 4), "1.3 GiB");
        assert_eq!(format_gib(12 * gib - 1), "12.0 GiB");
    }

    #[test]
    fn the_status_serializes_as_the_client_reads_it() {
        let status = DatabaseStorageStatus {
            database_bytes: 2,
            reclaimable_bytes: 1,
            incremental_vacuum_enabled: true,
            compact_command: "t3 doctor".into(),
            can_reclaim: false,
            reclaim_failure: None,
        };
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!({
                "databaseBytes": 2,
                "reclaimableBytes": 1,
                "incrementalVacuumEnabled": true,
                "compactCommand": "t3 doctor",
                "canReclaim": false,
            })
        );
    }
}
