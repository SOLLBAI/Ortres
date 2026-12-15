//! Read-only access to Ortres's SQLite database while the Node server owns it.
//! The rules are in SOLLBAI/Ortres#1021: Node migrates and sets every file pragma,
//! so this connection only reads, and only once the schema is the one this build knows.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension};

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
        // Checked first: SQLite must never create the file Node would then find empty.
        if !path.is_file() {
            return Err(OpenError::Missing(path.to_path_buf()));
        }
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )?;
        // The same as Node's connections (persistence/Sqlite.ts); file pragmas are Node's.
        connection.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
        let found = recorded_head(&connection)?;
        if found != Some(expected_head) {
            return Err(OpenError::MigrationHead {
                expected: expected_head,
                found,
            });
        }
        Ok(Database { connection })
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }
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
}
