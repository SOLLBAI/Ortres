//! The database of a home that has none, as `apps/server/src/persistence/Sqlite.ts` makes it.
//! `upgrade.rs` brings one of an older version to this one.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ortres_db::{Database, WritableDatabase};
use ortres_store::migrations::{
    LATEST_MIGRATION_ID, RunMigrationsOptions, assert_v2_migrations_can_run,
    has_pending_migrations, run_migration_module, run_migrations,
};
use rusqlite::Connection;

use super::upgrade::{self, History};

/// The V1 database, which Node copies into a new one.
const V1_DATABASE: &str = "state.sqlite";

/// What SQLite keeps beside a database file.
pub const SIDE_FILES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Makes the database where there is none, upgrades one of an older version, and refuses one this
/// build cannot use. The caller holds the server's ownership lock.
pub fn ensure(path: &Path, log: &mut dyn FnMut(String)) -> anyhow::Result<()> {
    upgrade::clean_up(path)?;
    if exists(path)? {
        return use_existing(path, log)
            .with_context(|| format!("cannot use the database {} without Node", path.display()));
    }
    // SQLite would read an old log into the new file.
    for suffix in SIDE_FILES {
        let left = beside(path, suffix);
        if exists(&left)? {
            bail!(
                "{} is left of a database that is gone. Restore the database, or move this file away",
                left.display()
            );
        }
    }
    let folder = path.parent().context("the database has no folder")?;
    let v1 = folder.join(V1_DATABASE);
    if exists(&v1)? {
        bail!(
            "{} is from an older version. Start the usual server once, which imports it",
            v1.display()
        );
    }
    create(path, folder, log)
        .with_context(|| format!("could not make the database {}", path.display()))
}

pub fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub fn exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn use_existing(path: &Path, log: &mut dyn FnMut(String)) -> anyhow::Result<()> {
    match upgrade::history(path)? {
        History::Current => {
            check(path)?;
            set_file_pragmas(path)
        }
        History::Older => upgrade::upgrade(path, log),
    }
}

fn check(path: &Path) -> anyhow::Result<()> {
    let database = Database::open(path, LATEST_MIGRATION_ID)?;
    assert_v2_migrations_can_run(database.connection(), None)?;
    if has_pending_migrations(database.connection())? {
        bail!("it still holds the history of a preview version");
    }
    Ok(())
}

/// As Sqlite.ts does at each start. A backup has a rollback journal, under which every reader keeps
/// the writer waiting, and statistics of small tables mislead once those grow.
fn set_file_pragmas(path: &Path) -> anyhow::Result<()> {
    let database = WritableDatabase::open(path, LATEST_MIGRATION_ID)?.into_connection();
    let mode: String = database.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        let set: String = database.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !set.eq_ignore_ascii_case("wal") {
            bail!("it cannot keep a write-ahead log: its journal mode stays {set}");
        }
    }
    let exists = "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1')";
    let holds = "SELECT EXISTS (SELECT 1 FROM sqlite_stat1)";
    let is_true = |sql: &str| database.query_row(sql, [], |row| row.get::<_, bool>(0));
    // Not at every start: this waits for whoever writes.
    if is_true(exists)? && is_true(holds)? {
        database.execute_batch("DELETE FROM sqlite_stat1")?;
    }
    Ok(())
}

/// Built aside and published whole, so a start that is cut off leaves no half-made database.
fn create(path: &Path, folder: &Path, log: &mut dyn FnMut(String)) -> anyhow::Result<()> {
    let aside = tempfile::Builder::new()
        .prefix(".new-database-")
        .tempdir_in(folder)?;
    let made = aside.path().join("new.sqlite");
    build(&made, log)?;
    // Windows flushes only what is open for writing.
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&made)?;
    file.sync_all()?;
    drop(file);
    // Fails where a file has appeared meanwhile.
    std::fs::hard_link(&made, path)?;
    #[cfg(unix)]
    std::fs::File::open(folder)?.sync_all()?;
    Ok(())
}

fn build(path: &Path, log: &mut dyn FnMut(String)) -> anyhow::Result<()> {
    let database = Connection::open(path)?;
    // `auto_vacuum` and the journal mode stay in the file, and the first only before any table.
    database.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;",
    )?;
    run_migrations(
        &database,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |entry| log(entry.message().to_owned()),
    )?;
    let busy: i64 = database.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    if busy != 0 {
        bail!("another process reads the new database");
    }
    database.close().map_err(|(_, error)| error)?;
    if exists(&beside(path, "-wal"))? {
        bail!("the new database was not written whole");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use rusqlite::types::ValueRef;
    use serde_json::{Map, Value, json};

    use super::*;

    const HEAD: &str = include_str!("../../../../fixtures/golden/migrations.schema/head.json");
    const NODE: &str = include_str!("../../../../fixtures/golden/without_node/node.json");

    fn rows(database: &Connection, sql: &str) -> Vec<Vec<Value>> {
        let mut statement = database.prepare(sql).unwrap();
        let columns = statement.column_count();
        let found = statement.query_map([], |row| {
            (0..columns)
                .map(|index| -> rusqlite::Result<Value> {
                    Ok(match row.get_ref(index)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(number) => json!(number),
                        ValueRef::Real(number) => json!(number),
                        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                        ValueRef::Blob(bytes) => json!(bytes),
                    })
                })
                .collect::<rusqlite::Result<Vec<Value>>>()
        });
        found.unwrap().map(Result::unwrap).collect()
    }

    fn ensure(path: &Path) -> anyhow::Result<()> {
        super::ensure(path, &mut |_| {})
    }

    fn names(directory: &Path) -> Vec<String> {
        std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// Reads without the settings of a server, so only what the file holds shows.
    fn read(path: &Path) -> Connection {
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    #[test]
    fn makes_the_database_that_node_makes() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("statev2.sqlite");
        ensure(&path).unwrap();
        let node: Value = serde_json::from_str(NODE).unwrap();
        assert_eq!(json!(names(home.path())), node["database"]["files"]);

        let head: Value = serde_json::from_str(HEAD).unwrap();
        let database = read(&path);
        let mut pragmas = Map::new();
        for name in node["database"]["pragmas"].as_object().unwrap().keys() {
            let value = rows(&database, &format!("PRAGMA {name}"))[0][0].clone();
            pragmas.insert(name.clone(), value);
        }
        assert_eq!(Value::Object(pragmas), node["database"]["pragmas"]);
        let schema: Vec<Value> = rows(
            &database,
            "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name",
        )
        .into_iter()
        .map(|row| json!({ "type": row[0], "name": row[1], "tbl_name": row[2], "sql": row[3] }))
        .collect();
        assert_eq!(json!(schema), head["schema"]);
        let migrations = rows(
            &database,
            "SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id",
        );
        assert_eq!(json!(migrations), head["migrations"]);
        // golden_schema_tests.rs compares the rows themselves.
        for (table, recorded) in head["rows"].as_object().unwrap() {
            let count = rows(&database, &format!("SELECT COUNT(*) FROM \"{table}\""));
            let recorded = recorded["rows"].as_array().unwrap().len();
            assert_eq!(count[0][0], json!(recorded), "{table}");
        }
    }

    #[test]
    fn keeps_a_current_database() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("statev2.sqlite");
        ensure(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        ensure(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn gives_a_restored_backup_its_write_ahead_log_again() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("statev2.sqlite");
        ensure(&path).unwrap();
        let database = Connection::open(&path).unwrap();
        database
            .execute_batch(
                "PRAGMA journal_mode = DELETE; CREATE TABLE kept (value); CREATE INDEX of_kept ON kept (value);
                 INSERT INTO kept VALUES (1), (2); ANALYZE;",
            )
            .unwrap();
        database.close().unwrap();
        assert_eq!(rows(&read(&path), "PRAGMA journal_mode")[0][0], "delete");

        ensure(&path).unwrap();
        let database = read(&path);
        assert_eq!(rows(&database, "PRAGMA journal_mode")[0][0], "wal");
        assert_eq!(rows(&database, "SELECT COUNT(*) FROM kept")[0][0], 2);
        assert_eq!(
            rows(&database, "SELECT COUNT(*) FROM sqlite_stat1")[0][0],
            0
        );
    }

    /// Runs `change` on a database at the head, which `ensure` then has to refuse and leave.
    fn refused(change: &str) -> String {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("statev2.sqlite");
        ensure(&path).unwrap();
        let database = Connection::open(&path).unwrap();
        database.execute_batch(change).unwrap();
        database.close().unwrap();
        let before = std::fs::read(&path).unwrap();
        let error = format!("{:#}", ensure(&path).unwrap_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(
            names(home.path())
                .iter()
                .all(|name| !name.contains("upgrade"))
        );
        error
    }

    #[test]
    fn leaves_every_history_it_does_not_know() {
        let newer = refused(
            "INSERT INTO effect_sql_migrations (migration_id, name) SELECT MAX(migration_id) + 1, 'Next' FROM effect_sql_migrations",
        );
        assert!(newer.contains("from a newer version"), "{newer}");
        let none = refused("DROP TABLE effect_sql_migrations");
        assert!(none.contains("no migration history"), "{none}");
        let gap = refused("DELETE FROM effect_sql_migrations WHERE migration_id = 120");
        assert!(gap.contains("120_ActiveShellIndexIndexes"), "{gap}");
        let preview = refused(
            "UPDATE effect_sql_migrations SET name = 'OrchestrationV2' WHERE migration_id = 53",
        );
        assert!(preview.contains("preview"), "{preview}");
        let older_gap = refused(
            "DELETE FROM effect_sql_migrations WHERE migration_id IN (120, (SELECT MAX(migration_id) FROM effect_sql_migrations))",
        );
        assert!(older_gap.contains("from 121_"), "{older_gap}");
        let older_preview = refused(
            "DELETE FROM effect_sql_migrations WHERE migration_id = (SELECT MAX(migration_id) FROM effect_sql_migrations);
             UPDATE effect_sql_migrations SET name = 'OrchestrationV2' WHERE migration_id = 53",
        );
        assert!(
            older_preview.contains("from 53_OrchestrationV2 on"),
            "{older_preview}"
        );
        let v1 = refused("DELETE FROM effect_sql_migrations WHERE migration_id > 54");
        assert!(v1.contains("V1"), "{v1}");
    }

    #[test]
    fn makes_nothing_beside_the_rest_of_another_database() {
        for name in [
            "state.sqlite",
            "statev2.sqlite-wal",
            "statev2.sqlite-journal",
        ] {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join(name), "kept").unwrap();
            assert!(ensure(&home.path().join("statev2.sqlite")).is_err());
            assert_eq!(names(home.path()), [name]);
        }
    }

    #[test]
    fn leaves_an_empty_or_broken_file() {
        for content in [
            "",
            "no database, but long enough to have the header of one in it",
        ] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("statev2.sqlite");
            std::fs::write(&path, content).unwrap();
            assert!(ensure(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        }
    }
}
