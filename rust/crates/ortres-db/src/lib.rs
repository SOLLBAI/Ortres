//! Access to Ortres's SQLite database while the Node server runs beside ortresd.
//! The rules are in SOLLBAI/Ortres#1021: Node migrates and sets every file pragma (without a Node,
//! `without_node/new_database.rs` of ortresd does), so [`Database`] only reads and [`WritableDatabase`] writes only the tables ortresd
//! owns, and both open only once the schema is the one this build knows.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};

pub mod backup;

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("database not found: {0}")]
    Missing(PathBuf),
    #[error("database records migration {found:?}, this build expects {expected}")]
    MigrationHead { expected: i64, found: Option<i64> },
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

pub struct Database {
    connection: Connection,
}

impl Database {
    /// Opens `path` read-only. `expected_head` is Node's `BUILD_MIGRATION_HEAD`.
    pub fn open(path: &Path, expected_head: i64) -> Result<Database, OpenError> {
        let connection = connect(path, Some(expected_head), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Database { connection })
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn into_connection(self) -> Connection {
        self.connection
    }
}

/// The connection that writes the tables ortresd owns.
pub struct WritableDatabase {
    connection: Connection,
}

impl WritableDatabase {
    /// Opens `path` read-write, never creating it. `expected_head` as in [`Database::open`].
    pub fn open(path: &Path, expected_head: i64) -> Result<WritableDatabase, OpenError> {
        let connection = connect(path, Some(expected_head), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        prepare_writer(&connection)?;
        Ok(WritableDatabase { connection })
    }

    /// For a service of the writer's own process that runs its transactions itself.
    pub fn into_connection(self) -> Connection {
        self.connection
    }

    /// A transaction that takes the write lock at once, waiting out Node's, so nothing read
    /// in it can be overtaken before it commits. Dropped without `commit`, it rolls back.
    pub fn begin_immediate(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }
}

/// What a connection that writes, and so checkpoints, takes from `persistence/Sqlite.ts`: a
/// checkpoint gets past the drive cache of a Mac, and a log that grew once does not stay that big.
/// `synchronous` stays at SQLite's FULL, where Node has NORMAL: a commit survives a power cut.
pub fn prepare_writer(connection: &Connection) -> rusqlite::Result<()> {
    connection
        .execute_batch("PRAGMA checkpoint_fullfsync = ON; PRAGMA journal_size_limit = 134217728;")
}

/// Without an `expected_head` the database may be of any version.
fn connect(
    path: &Path,
    expected_head: Option<i64>,
    access: OpenFlags,
) -> Result<Connection, OpenError> {
    // Checked first: SQLite must never create the file Node would then find empty.
    if !path.is_file() {
        return Err(OpenError::Missing(path.to_path_buf()));
    }
    let connection = Connection::open_with_flags(
        path,
        access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    // The same as Node's connections (persistence/Sqlite.ts); file pragmas are Node's.
    connection.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
    if let Some(expected) = expected_head {
        let found = recorded_head(&connection)?;
        if found != Some(expected) {
            return Err(OpenError::MigrationHead { expected, found });
        }
    }
    Ok(connection)
}

fn recorded_head(connection: &Connection) -> rusqlite::Result<Option<i64>> {
    let has_table = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'effect_sql_migrations'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_table {
        return Ok(None);
    }
    connection.query_row(
        "SELECT MAX(migration_id) FROM effect_sql_migrations",
        [],
        |row| row.get(0),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const MIGRATIONS: &str = "CREATE TABLE effect_sql_migrations (migration_id INTEGER PRIMARY KEY NOT NULL, created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP, name VARCHAR(255) NOT NULL)";

    fn writer(path: &Path) -> Connection {
        let connection = Connection::open(path).expect("open writer");
        connection
            .execute_batch("PRAGMA journal_mode = WAL;")
            .expect("wal");
        connection
    }

    fn database_with_head(dir: &Path, rows: &[i64]) -> PathBuf {
        let path = dir.join("statev2.sqlite");
        let connection = writer(&path);
        connection.execute(MIGRATIONS, []).expect("table");
        for id in rows {
            connection
                .execute(
                    "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (?1, 'm')",
                    [id],
                )
                .expect("row");
        }
        path
    }

    fn head_error(result: Result<Database, OpenError>) -> (i64, Option<i64>) {
        match result {
            Err(OpenError::MigrationHead { expected, found }) => (expected, found),
            Err(other) => panic!("expected MigrationHead, got {other}"),
            Ok(_) => panic!("expected MigrationHead, got Ok"),
        }
    }

    #[test]
    fn refuses_a_missing_file_without_creating_it() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("statev2.sqlite");
        assert!(
            matches!(Database::open(&path, 1), Err(OpenError::Missing(missing)) if missing == path)
        );
        assert!(!path.exists());
    }

    #[test]
    fn refuses_a_database_without_migrations() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("statev2.sqlite");
        writer(&path)
            .execute("CREATE TABLE other (x)", [])
            .expect("table");
        assert_eq!(head_error(Database::open(&path, 3)), (3, None));
    }

    #[test]
    fn refuses_an_empty_migrations_table() {
        let dir = tempfile::tempdir().expect("dir");
        let path = database_with_head(dir.path(), &[]);
        assert_eq!(head_error(Database::open(&path, 3)), (3, None));
    }

    #[test]
    fn opens_at_the_expected_head() {
        let dir = tempfile::tempdir().expect("dir");
        let path = database_with_head(dir.path(), &[1, 2, 3]);
        let database = Database::open(&path, 3).expect("open");
        let count: i64 = database
            .connection()
            .query_row("SELECT COUNT(*) FROM effect_sql_migrations", [], |row| {
                row.get(0)
            })
            .expect("count");
        assert_eq!(count, 3);
    }

    #[test]
    fn refuses_an_older_or_newer_schema() {
        let dir = tempfile::tempdir().expect("dir");
        let path = database_with_head(dir.path(), &[1, 2, 3]);
        assert_eq!(head_error(Database::open(&path, 4)), (4, Some(3)));
        assert_eq!(head_error(Database::open(&path, 2)), (2, Some(3)));
    }

    #[test]
    fn cannot_write() {
        let dir = tempfile::tempdir().expect("dir");
        let path = database_with_head(dir.path(), &[1]);
        let database = Database::open(&path, 1).expect("open");
        assert!(
            database
                .connection()
                .execute("CREATE TABLE x (y)", [])
                .is_err()
        );
    }

    #[test]
    fn reads_committed_rows_during_a_write() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("statev2.sqlite");
        let node = writer(&path);
        node.execute(MIGRATIONS, []).expect("table");
        node.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (1, 'm')",
            [],
        )
        .expect("row");
        node.execute_batch(
            "BEGIN IMMEDIATE; INSERT INTO effect_sql_migrations (migration_id, name) VALUES (2, 'm');",
        )
        .expect("write transaction");
        let database = Database::open(&path, 1).expect("open beside a writer");
        let ids: i64 = database
            .connection()
            .query_row("SELECT COUNT(*) FROM effect_sql_migrations", [], |row| {
                row.get(0)
            })
            .expect("count");
        assert_eq!(ids, 1);
        node.execute_batch("COMMIT;").expect("commit");
    }

    #[test]
    fn a_writable_database_needs_the_file_and_the_head() {
        let dir = tempfile::tempdir().expect("dir");
        let missing = dir.path().join("missing.sqlite");
        assert!(matches!(
            WritableDatabase::open(&missing, 1),
            Err(OpenError::Missing(_))
        ));
        assert!(!missing.exists());
        let path = database_with_head(dir.path(), &[1, 2]);
        assert!(matches!(
            WritableDatabase::open(&path, 1),
            Err(OpenError::MigrationHead {
                expected: 1,
                found: Some(2)
            })
        ));
        assert!(WritableDatabase::open(&path, 2).is_ok());
    }

    #[test]
    fn a_write_waits_for_another_writer_and_reads_what_it_committed() {
        let dir = tempfile::tempdir().expect("dir");
        let path = database_with_head(dir.path(), &[1]);
        let node = writer(&path);
        node.execute_batch(
            "CREATE TABLE t (x); INSERT INTO t VALUES (1); BEGIN IMMEDIATE; UPDATE t SET x = 2;",
        )
        .expect("write transaction");
        let mut database = WritableDatabase::open(&path, 1).expect("open beside a writer");
        let (started, waiting) = std::sync::mpsc::channel();
        let write = std::thread::spawn(move || {
            started.send(()).expect("signal");
            let transaction = database.begin_immediate().expect("begin");
            let seen: i64 = transaction
                .query_row("SELECT x FROM t", [], |row| row.get(0))
                .expect("read");
            transaction
                .execute("UPDATE t SET x = x + 10", [])
                .expect("update");
            transaction.commit().expect("commit");
            seen
        });
        waiting.recv().expect("started");
        node.execute_batch("COMMIT;").expect("commit");
        assert_eq!(write.join().expect("writer"), 2);
        let stored: i64 = node
            .query_row("SELECT x FROM t", [], |row| row.get(0))
            .expect("read");
        assert_eq!(stored, 12);
    }

    #[test]
    fn a_dropped_transaction_writes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let path = database_with_head(dir.path(), &[1]);
        let node = writer(&path);
        node.execute_batch("CREATE TABLE t (x);").expect("table");
        let mut database = WritableDatabase::open(&path, 1).expect("open");
        let transaction = database.begin_immediate().expect("begin");
        transaction
            .execute("INSERT INTO t VALUES (1)", [])
            .expect("insert");
        drop(transaction);
        let count: i64 = node
            .query_row("SELECT COUNT(*) FROM t", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 0);
    }

    #[test]
    fn a_writer_commits_and_checkpoints_to_the_disk() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = database_with_head(dir.path(), &[1]);
        let database = WritableDatabase::open(&path, 1).expect("open");
        let pragma = |name: &str| -> i64 {
            let sql = format!("PRAGMA {name}");
            let read = database.connection.query_row(&sql, [], |row| row.get(0));
            read.expect("pragma")
        };
        assert_eq!(pragma("synchronous"), 2);
        assert_eq!(pragma("checkpoint_fullfsync"), 1);
        assert_eq!(pragma("journal_size_limit"), 128 * 1024 * 1024);
        assert_eq!(pragma("busy_timeout"), 5000);
        assert_eq!(pragma("foreign_keys"), 1);
    }
}
