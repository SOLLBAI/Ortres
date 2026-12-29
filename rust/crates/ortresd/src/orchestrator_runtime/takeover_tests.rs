#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use pretty_assertions::assert_eq;

const HEAD: i64 = 3;

fn node_database(state_dir: &Path) -> (PathBuf, Connection) {
    let path = state_dir.join("statev2.sqlite");
    let node = Connection::open(&path).unwrap();
    node.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE effect_sql_migrations (migration_id INTEGER PRIMARY KEY, name TEXT);
         INSERT INTO effect_sql_migrations VALUES (3, 'm');
         CREATE TABLE threads (id TEXT); INSERT INTO threads VALUES ('from node');",
    )
    .unwrap();
    (path, node)
}

fn threads(path: &Path) -> i64 {
    let database = ortres_db::Database::open(path, HEAD).unwrap();
    database
        .connection()
        .query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))
        .unwrap()
}

fn backups(state_dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(state_dir.join(BACKUP_FOLDER)) else {
        return 0;
    };
    entries
        .filter(|entry| {
            let path = entry.as_ref().unwrap().path();
            path.extension()
                .is_some_and(|extension| extension == "sqlite")
        })
        .count()
}

#[test]
fn backs_up_before_the_first_write_and_once_while_ortresd_stays_the_owner() {
    let home = tempfile::tempdir().unwrap();
    let (path, _node) = node_database(home.path());
    let prepared = prepare(&path, HEAD, 1).unwrap();
    let backup = prepared.backup().to_owned();
    let (ownership, mut database) = prepared.begin();
    let transaction = database.begin_immediate().unwrap();
    transaction
        .execute("INSERT INTO threads VALUES ('from ortresd')", [])
        .unwrap();
    transaction.commit().unwrap();
    assert_eq!((threads(&path), threads(&backup)), (2, 1));
    drop((ownership, database));

    let again = prepare(&path, HEAD, 2).unwrap();
    assert_eq!(again.backup(), backup);
    assert_eq!(backups(home.path()), 1);
}

#[test]
fn an_unfinished_copy_goes_even_while_the_backup_stays() {
    let home = tempfile::tempdir().unwrap();
    let (path, _node) = node_database(home.path());
    let backup = prepare(&path, HEAD, 1).unwrap().backup().to_owned();
    let folder = home.path().join(BACKUP_FOLDER);
    fs::write(folder.join("unfinished.sqlite"), "half a copy").unwrap();
    // Complete, but the record of it was never written.
    fs::write(folder.join("statev2-0.sqlite"), "whole").unwrap();
    assert_eq!(prepare(&path, HEAD, 2).unwrap().backup(), backup);
    assert_eq!(backups(home.path()), 2);
    assert!(!folder.join("unfinished.sqlite").exists());
    assert_eq!(threads(&backup), 1);
}

#[test]
fn backs_up_again_after_node_owned_the_tables_or_migrated_them() {
    let home = tempfile::tempdir().unwrap();
    let (path, node) = node_database(home.path());
    drop(prepare(&path, HEAD, 1).unwrap());
    fs::remove_file(home.path().join(BACKUP_FOLDER).join(CURRENT_FILE)).unwrap();
    drop(prepare(&path, HEAD, 2).unwrap());
    assert_eq!(backups(home.path()), 2);
    node.execute("INSERT INTO effect_sql_migrations VALUES (4, 'm')", [])
        .unwrap();
    drop(prepare(&path, HEAD + 1, 3).unwrap());
    assert_eq!(backups(home.path()), 3);
}

#[test]
fn a_record_that_points_elsewhere_or_at_nothing_does_not_count() {
    let home = tempfile::tempdir().unwrap();
    let (path, _node) = node_database(home.path());
    let folder = home.path().join(BACKUP_FOLDER);
    fs::create_dir(&folder).unwrap();
    for (taken_at, backup) in ["../statev2.sqlite", "gone.sqlite", "", ".."]
        .into_iter()
        .enumerate()
    {
        let current = Current {
            backup: backup.to_owned(),
            migration_head: HEAD,
        };
        record(&folder, &current).unwrap();
        assert_eq!(current_backup(&folder, HEAD), None, "{backup}");
        drop(prepare(&path, HEAD, i64::try_from(taken_at).unwrap()).unwrap());
        assert_eq!(backups(home.path()), taken_at + 1);
    }
}

#[test]
fn only_one_ortresd_can_prepare_and_the_lock_ends_with_it() {
    let home = tempfile::tempdir().unwrap();
    let (path, _node) = node_database(home.path());
    let (ownership, database) = prepare(&path, HEAD, 1).unwrap().begin();
    assert!(matches!(prepare(&path, HEAD, 2), Err(Refusal::Owned)));
    drop(database);
    assert!(matches!(prepare(&path, HEAD, 2), Err(Refusal::Owned)));
    drop(ownership);
    assert!(prepare(&path, HEAD, 2).is_ok());
}

#[test]
fn a_failed_backup_leaves_the_tables_and_the_lock_to_node() {
    let home = tempfile::tempdir().unwrap();
    let (path, node) = node_database(home.path());
    // The folder cannot be made where a file has its name.
    let blocked = home.path().join(BACKUP_FOLDER);
    fs::write(&blocked, "").unwrap();
    assert!(matches!(prepare(&path, HEAD, 1), Err(Refusal::Backup(_))));
    assert!(OrchestrationLock::take(home.path()).is_ok());
    node.execute("INSERT INTO threads VALUES ('still node')", [])
        .unwrap();
    assert_eq!(threads(&path), 2);
    fs::remove_file(blocked).unwrap();
    assert!(matches!(
        prepare(&path, HEAD + 1, 1),
        Err(Refusal::Backup(BackupError::Open(
            OpenError::MigrationHead { .. }
        )))
    ));
}
