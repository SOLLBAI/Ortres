//! The running `DatabaseStorage` of `ortresd`: compaction, returning free pages, and the
//! accounting behind `server.getDatabaseStorage` and `server.reclaimDatabaseSpace`, once Node
//! handed them over (apps/server/src/ortresd/OrtresdDatabaseStorage.ts).
//!
//! The repair itself needs the file for itself, so no server runs it: Node does when it starts
//! again (apps/server/src/cli/server.ts), before either process opens the database, and
//! `without_node/database_repair.rs` where there is no Node.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_orchestration::projection_maintenance::ProjectionMaintenanceV2;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_store::database_maintenance::{SqlFn, sqlite_temp_directory};
use ortres_store::database_storage::{
    self, BetweenPages, BoxFuture, DatabaseStorage, DatabaseStorageDeps, DatabaseStorageLog,
    DatabaseStorageRuntime, DatabaseStorageStatus, PruneEventStoreFn, PruneEventStoreResult,
    ReclaimDiskSpace, ReclaimDiskSpaceFn, ServerRestart,
};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::owned_tables::OwnedTables;
use crate::provider::provider_maintenance_command_coordinator::node_tmpdir;

const ACTIVATE: &str = "internal.databaseStorage.activate";
const STATUS: &str = "internal.databaseStorage.status";
const REQUEST_RECLAIM: &str = "internal.databaseStorage.requestReclaim";
const RESTART: &str = "databaseStorageRestart";
const RESTART_TIMEOUT: Duration = Duration::from_secs(10);

pub static DATABASE_STORAGE: Host = Host {
    storage: OnceCell::const_new(),
};

pub struct Host {
    storage: OnceCell<DatabaseStorage>,
}

/// What Node's `DatabaseStorage` would read of its own configuration.
pub struct Activation {
    pub base_dir: String,
    pub db_path: String,
    pub compact_command: String,
    pub restart: ServerRestart,
}

/// Stops Node, which whatever started it then starts again.
fn restart_of(node: &Arc<NodeCalls>) -> Arc<dyn Fn() -> BoxFuture<()> + Send + Sync> {
    let node = Arc::clone(node);
    Arc::new(move || {
        let node = Arc::clone(&node);
        async move {
            // Node may stop before it answered.
            if let Err(error) = node.call(RESTART, json!({}), RESTART_TIMEOUT).await {
                tracing::warn!(?error, "The server did not confirm its restart");
            }
        }
        .boxed()
    })
}

impl Activation {
    fn read(payload: &Value, node: &Arc<NodeCalls>) -> Option<Self> {
        let text = |key: &str| payload[key].as_str().map(str::to_owned);
        Some(Self {
            base_dir: text("baseDir")?,
            db_path: text("dbPath")?,
            compact_command: text("compactCommand")?,
            restart: payload["canRestart"].as_bool()?.then(|| restart_of(node)),
        })
    }
}

impl Host {
    /// Fails with `OrtresdDefer` until Node handed the maintenance over: Node answers then, and
    /// for good when the database is newer than this build.
    pub fn get(&self) -> Result<DatabaseStorage, Failure> {
        let storage = self.storage.get().cloned();
        storage.ok_or_else(|| hand_back_because(HandBack::Db))
    }

    async fn activate(
        &self,
        tables: &OwnedTables,
        node: &Arc<NodeCalls>,
        payload: &Value,
    ) -> Result<(), Failure> {
        let activation = Activation::read(payload, node)
            .ok_or_else(|| Failure::Die(json!(format!("Invalid payload for {ACTIVATE}"))))?;
        self.own(tables, activation).await
    }

    /// Maintains the database from now on. Only for the process that runs its threads: compaction
    /// deletes their old events.
    pub async fn own(&self, tables: &OwnedTables, activation: Activation) -> Result<(), Failure> {
        let hand_over = || async move {
            let statements = tables.connect().await?.connection();
            // Compaction holds its connection for minutes.
            let compaction = tables.connect().await?.connection();
            Ok(start(activation, statements, compaction).await)
        };
        self.storage.get_or_try_init(hand_over).await.map(|_| ())
    }
}

pub type Shared = Arc<Mutex<Connection>>;

async fn start(activation: Activation, statements: Shared, compaction: Shared) -> DatabaseStorage {
    let deps = DatabaseStorageDeps {
        sql: sql_over(statements),
        db_path: activation.db_path,
        base_dir: activation.base_dir,
        restart: activation.restart,
        runtime: Arc::new(TokioRuntime {
            started: Instant::now(),
        }),
        prune_event_store: prune_over(compaction),
        reclaim_disk_space: disk_space_reader(),
        log: Arc::new(log),
    };
    database_storage::make(deps, |_, _| activation.compact_command).await
}

struct TokioRuntime {
    started: Instant,
}

impl DatabaseStorageRuntime for TokioRuntime {
    fn current_time_millis(&self) -> i64 {
        crate::owned_tables::now_millis()
    }

    fn monotonic_time_nanos(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        // Made inside the future: compaction asks from a thread beside the runtime.
        async move { tokio::time::sleep(duration).await }.boxed()
    }

    /// Node only asks once it is active, so nothing is left to wait for.
    fn fork_parked(&self, task: BoxFuture<()>) -> BoxFuture<()> {
        tokio::spawn(task);
        std::future::ready(()).boxed()
    }

    fn fork_detached(&self, task: BoxFuture<()>) {
        tokio::spawn(task);
    }
}

/// Runs on a blocking thread: a statement may wait for Node's write lock.
pub async fn with_connection<T: Send + 'static>(
    connection: &Shared,
    run: impl FnOnce(&Connection) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let connection = Arc::clone(connection);
    let ran = tokio::task::spawn_blocking(move || {
        run(&connection.lock().unwrap_or_else(PoisonError::into_inner))
    });
    ran.await.map_err(|error| error.to_string())?
}

/// The columns that hold integers; `null` for others.
pub fn rows_of(connection: &Connection, sql: &str) -> rusqlite::Result<Vec<Value>> {
    let mut statement = connection.prepare(sql)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let rows = statement.query_map([], |row| {
        let mut object = Map::new();
        for (index, name) in names.iter().enumerate() {
            let value = match row.get_ref(index)? {
                ValueRef::Integer(value) => json!(value),
                _ => Value::Null,
            };
            object.insert(name.clone(), value);
        }
        Ok(Value::Object(object))
    })?;
    rows.collect()
}

/// The PRAGMAs of `DatabaseStorage`, which answer integers.
fn sql_over(connection: Shared) -> SqlFn {
    Arc::new(move |sql| {
        let connection = Arc::clone(&connection);
        async move {
            with_connection(&connection, move |connection| {
                rows_of(connection, &sql).map_err(|error| error.to_string())
            })
            .await
        }
        .boxed()
    })
}

fn prune_over(connection: Shared) -> PruneEventStoreFn {
    Arc::new(move |between_pages: BetweenPages| {
        let connection = Arc::clone(&connection);
        async move {
            let runtime = tokio::runtime::Handle::current();
            let (done, pruned) = tokio::sync::oneshot::channel();
            // Its own thread: a pass takes minutes, and a blocking task would hold up shutdown.
            std::thread::Builder::new()
                .name("database-compaction".to_owned())
                .spawn(move || {
                    let _ = done.send(prune_beside(&connection, &runtime, &between_pages));
                })
                .map_err(|error| error.to_string())?;
            pruned.await.map_err(|error| error.to_string())?
        }
        .boxed()
    })
}

fn prune_beside(
    connection: &Shared,
    runtime: &tokio::runtime::Handle,
    between_pages: &BetweenPages,
) -> Result<PruneEventStoreResult, String> {
    let connection = connection.lock().unwrap_or_else(PoisonError::into_inner);
    // The pause's timer belongs to the runtime, which this thread is not part of.
    let _entered = runtime.enter();
    prune(&connection, &mut || runtime.block_on(between_pages()))
}

/// Each page is a transaction of its own, so a pass that is cut off leaves whole pages, and the next
/// one goes on.
pub fn prune(
    connection: &Connection,
    between_pages: &mut dyn FnMut(),
) -> Result<PruneEventStoreResult, String> {
    let pruned = ProjectionMaintenanceV2::new(connection)
        .prune_event_store(between_pages)
        .map_err(|error| error.to_string())?;
    Ok(PruneEventStoreResult {
        deleted_event_count: pruned.deleted_event_count,
        deleted_receipt_count: pruned.deleted_receipt_count,
        reclaimable_bytes: pruned.reclaimable_bytes,
    })
}

/// `freeBytes` and `stat.dev` of `DatabaseMaintenance.ts`.
fn disk_space_reader() -> ReclaimDiskSpaceFn {
    Arc::new(|db_path| {
        async move {
            tokio::task::spawn_blocking(move || {
                let database = Path::new(&db_path).parent().unwrap_or(Path::new(""));
                read_disk_space(database, Path::new(&temp_directory()))
            })
            .await
            .map_err(|error| error.to_string())?
        }
        .boxed()
    })
}

fn temp_directory() -> String {
    let variable = |name: &str| Some(std::env::var_os(name)?.to_string_lossy().into_owned());
    let os_tmpdir = node_tmpdir(cfg!(windows), variable);
    let environment = ["SQLITE_TMPDIR", "TMPDIR"]
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), variable(name)?)))
        .collect();
    let platform = ortres_shared::host_process::platform();
    sqlite_temp_directory(platform, &environment, &is_usable_directory, &os_tmpdir)
}

/// SQLite skips directories it cannot write to and search.
#[cfg(unix)]
fn is_usable_directory(directory: &str) -> bool {
    use rustix::fs::{Access, access};
    Path::new(directory).is_dir() && access(directory, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn is_usable_directory(directory: &str) -> bool {
    Path::new(directory).is_dir()
}

#[cfg(unix)]
fn read_disk_space(database: &Path, temp: &Path) -> Result<ReclaimDiskSpace, String> {
    use std::os::unix::fs::MetadataExt as _;
    let free_bytes = |directory: &Path| {
        let stats = rustix::fs::statfs(directory).map_err(|error| error.to_string())?;
        // The fields have another type on each platform.
        let free = stats.f_bavail as i128 * stats.f_bsize as i128;
        Ok::<_, String>(i64::try_from(free).unwrap_or(i64::MAX))
    };
    let device = |directory: &Path| {
        let metadata = std::fs::metadata(directory).map_err(|error| error.to_string())?;
        Ok::<_, String>(metadata.dev())
    };
    Ok(ReclaimDiskSpace {
        database_free_bytes: free_bytes(database)?,
        temp_free_bytes: free_bytes(temp)?,
        same_device: device(database)? == device(temp)?,
    })
}

#[cfg(not(unix))]
fn read_disk_space(database: &Path, temp: &Path) -> Result<ReclaimDiskSpace, String> {
    use crate::provider::antigravity_installation::free_space::read_disk;
    let disk = |directory: &Path| {
        read_disk(directory).ok_or_else(|| "The free disk space is unknown".to_owned())
    };
    let ((database_disk, database_free), (temp_disk, temp_free)) = (disk(database)?, disk(temp)?);
    Ok(ReclaimDiskSpace {
        database_free_bytes: i64::try_from(database_free).unwrap_or(i64::MAX),
        temp_free_bytes: i64::try_from(temp_free).unwrap_or(i64::MAX),
        same_device: database_disk == temp_disk,
    })
}

fn log(entry: DatabaseStorageLog) {
    let message = entry.message();
    match entry {
        DatabaseStorageLog::ReclaimSpan { reclaimed_pages } => {
            tracing::debug!(reclaimed_pages, "{message}");
        }
        DatabaseStorageLog::InspectionFailed { cause }
        | DatabaseStorageLog::ReclamationFailed { cause }
        | DatabaseStorageLog::CompactionFailed { cause } => tracing::warn!(cause, "{message}"),
        DatabaseStorageLog::Compacted(result) => tracing::info!(?result, "{message}"),
        DatabaseStorageLog::RestartingToReclaim => tracing::info!("{message}"),
    }
}

fn encode(status: Option<DatabaseStorageStatus>) -> Result<Vec<Value>, Failure> {
    serde_json::to_value(status)
        .map(|status| vec![status])
        .map_err(|error| Failure::Die(json!(error.to_string())))
}

/// `status`: the current accounting, then every change.
pub fn status(storage: &DatabaseStorage) -> ChunkStream {
    stream::unfold(storage.status(), |mut changes| async move {
        let status = changes.next().await;
        Some((encode(status), changes))
    })
    .boxed()
}

/// `requestReclaim`.
pub async fn request_reclaim(storage: &DatabaseStorage) -> Result<Value, Failure> {
    match storage.request_reclaim().await {
        Ok(()) => Ok(Value::Null),
        Err(error) => Err(Failure::Fail(
            json!({ "_tag": error.tag(), "reason": error.reason }),
        )),
    }
}

/// What Node asks of this process.
pub fn routes(router: Router, tables: &Arc<OwnedTables>, node: &Arc<NodeCalls>) -> Router {
    let (tables, node) = (Arc::clone(tables), Arc::clone(node));
    router
        .unary(ACTIVATE, move |payload, _| {
            let (tables, node) = (Arc::clone(&tables), Arc::clone(&node));
            async move {
                let activated = DATABASE_STORAGE.activate(&tables, &node, &payload).await;
                activated.map(|()| Value::Null)
            }
            .boxed()
        })
        .stream(STATUS, |_, _| match DATABASE_STORAGE.get() {
            Ok(storage) => status(&storage),
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        })
        .unary(REQUEST_RECLAIM, |_, _| {
            async { request_reclaim(&DATABASE_STORAGE.get()?).await }.boxed()
        })
}

#[cfg(test)]
#[path = "database_storage_host_tests.rs"]
mod tests;
