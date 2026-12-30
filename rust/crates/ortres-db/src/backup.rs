//! A whole copy of the database, made while other connections may be writing to it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};

use crate::{OpenError, connect};

/// The copy in progress. One name, so that what a crash left is found and replaced.
const UNFINISHED: &str = "unfinished.sqlite";

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error(transparent)]
    Open(#[from] OpenError),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    File(#[from] io::Error),
    #[error("the database was busy")]
    Busy,
    #[error("the copy is damaged: {0}")]
    Damaged(String),
    #[error("a backup already exists at {0}")]
    Exists(PathBuf),
}

/// Copies the database at `source` to `folder/name`, which appears only once the copy is complete
/// and passed SQLite's integrity check. The caller must be the only one that writes to `folder`.
///
/// It uses SQLite's backup API: a copied file would miss what is still in the write-ahead log, and
/// `VACUUM INTO` may renumber the rowids that the message search index refers to.
pub fn back_up(
    source: &Path,
    expected_head: i64,
    folder: &Path,
    name: &str,
) -> Result<PathBuf, BackupError> {
    back_up_checked(source, Some(expected_head), folder, name)
}

/// [`back_up`] of a database of any version, such as one that is upgraded next.
pub fn back_up_any_version(
    source: &Path,
    folder: &Path,
    name: &str,
) -> Result<PathBuf, BackupError> {
    back_up_checked(source, None, folder, name)
}

fn back_up_checked(
    source: &Path,
    expected_head: Option<i64>,
    folder: &Path,
    name: &str,
) -> Result<PathBuf, BackupError> {
    let finished = folder.join(name);
    if finished.try_exists()? {
        return Err(BackupError::Exists(finished));
    }
    // Before the folder, which must not appear when there is nothing to copy.
    let database = connect(source, expected_head, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    fs::create_dir_all(folder)?;
    let unfinished = folder.join(UNFINISHED);
    remove_copy(&unfinished)?;
    let copied = copy(&database, source, expected_head, &unfinished)
        .and_then(|()| Ok(fs::rename(&unfinished, &finished)?))
        .and_then(|()| Ok(sync_folder(folder)?));
    if let Err(error) = copied {
        // The first error says more than a failure to clean up, which the next backup repeats.
        let _ = remove_copy(&unfinished);
        return Err(error);
    }
    Ok(finished)
}

/// Copies every page of the database file `source_path`, read through `source`, to the new file `to`.
/// Rowids stay as they are, and the copy is one file with a rollback journal instead of a log.
pub fn copy_pages(source: &Connection, source_path: &Path, to: &Path) -> Result<(), BackupError> {
    fs::File::create_new(to)?;
    fs::set_permissions(to, fs::metadata(source_path)?.permissions())?;
    let mut target = Connection::open_with_flags(
        to,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    {
        let backup = Backup::new(source, &mut target)?;
        // All pages in one step: between steps, a commit elsewhere starts the copy over.
        match backup.step(-1)? {
            StepResult::Done => {}
            _ => return Err(BackupError::Busy),
        }
    }
    // The copy takes over the source's WAL mode, which would spread it over three files.
    let mode: String = target.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
    if mode != "delete" {
        return Err(BackupError::Damaged(format!("journal mode is {mode}")));
    }
    target.close().map_err(|(_, error)| error)?;
    Ok(())
}

fn copy(
    database: &Connection,
    source: &Path,
    expected_head: Option<i64>,
    to: &Path,
) -> Result<(), BackupError> {
    copy_pages(database, source, to)?;
    // Opened again, so that the check reads the file and not the pages just written.
    let copy = connect(to, expected_head, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let verdict: String = copy.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    if verdict != "ok" {
        return Err(BackupError::Damaged(verdict));
    }
    Ok(())
}

/// Removes what a [`back_up`] that was cut off left in `folder`. A backup has another name from the
/// moment it is complete, so this never touches one. The caller must be the only one that writes to
/// `folder`.
pub fn remove_unfinished(folder: &Path) -> io::Result<()> {
    remove_copy(&folder.join(UNFINISHED))
}

fn remove_copy(path: &Path) -> io::Result<()> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match fs::remove_file(PathBuf::from(file)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// Without it a power cut can undo the rename after the database was already written to.
#[cfg(unix)]
fn sync_folder(folder: &Path) -> io::Result<()> {
    fs::File::open(folder)?.sync_all()
}

/// Windows has no such call for a folder; NTFS journals the rename.
#[cfg(not(unix))]
fn sync_folder(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::Database;

    const HEAD: i64 = 7;

    /// A WAL database whose rows are all still in the log.
    fn database(folder: &Path) -> (PathBuf, Connection) {
        let path = folder.join("statev2.sqlite");
        let node = Connection::open(&path).expect("open");
        node.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE effect_sql_migrations (migration_id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO effect_sql_migrations VALUES (7, 'm');
             CREATE TABLE messages (id TEXT PRIMARY KEY);
             INSERT INTO messages VALUES ('a'), ('b'), ('c');
             DELETE FROM messages WHERE id = 'b';",
        )
        .expect("write");
        (path, node)
    }

    fn rows(path: &Path) -> Vec<(i64, String)> {
        let database = Database::open(path, HEAD).expect("open");
        let mut statement = database
            .connection()
            .prepare("SELECT rowid, id FROM messages ORDER BY rowid")
            .expect("prepare");
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query");
        rows.collect::<Result<_, _>>().expect("rows")
    }

    fn files(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .expect("folder")
            .map(|entry| {
                let name = entry.expect("entry").file_name();
                name.to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn copies_what_is_only_in_the_log_into_one_file() {
        let dir = tempfile::tempdir().expect("dir");
        let (path, node) = database(dir.path());
        let folder = dir.path().join("backups");
        let copy = back_up(&path, HEAD, &folder, "one.sqlite").expect("backup");
        assert_eq!(copy, folder.join("one.sqlite"));
        assert_eq!(rows(&copy), [(1, "a".to_owned()), (3, "c".to_owned())]);
        assert_eq!(files(&folder), ["one.sqlite"]);
        node.execute("INSERT INTO messages VALUES ('later')", [])
            .expect("the source stays writable");
        assert_eq!(rows(&copy).len(), 2);
    }

    #[test]
    fn copies_a_database_of_another_version_only_when_asked() {
        let dir = tempfile::tempdir().expect("dir");
        let (path, _node) = database(dir.path());
        let folder = dir.path().join("backups");
        assert!(matches!(
            back_up(&path, HEAD + 1, &folder, "one.sqlite"),
            Err(BackupError::Open(OpenError::MigrationHead { .. }))
        ));
        let copy = back_up_any_version(&path, &folder, "one.sqlite").expect("backup");
        assert_eq!(rows(&copy).len(), 2);
    }

    #[test]
    fn leaves_out_an_open_transaction_and_does_not_wait_for_it() {
        let dir = tempfile::tempdir().expect("dir");
        let (path, node) = database(dir.path());
        node.execute_batch("BEGIN IMMEDIATE; INSERT INTO messages VALUES ('open');")
            .expect("transaction");
        let copy = back_up(&path, HEAD, &dir.path().join("b"), "one.sqlite").expect("backup");
        assert_eq!(rows(&copy).len(), 2);
        node.execute_batch("COMMIT").expect("commit");
    }

    #[test]
    fn replaces_what_a_crash_left_unfinished() {
        let dir = tempfile::tempdir().expect("dir");
        let (path, _node) = database(dir.path());
        let folder = dir.path().join("backups");
        fs::create_dir(&folder).expect("folder");
        fs::write(folder.join(UNFINISHED), "half a copy").expect("file");
        fs::write(folder.join(format!("{UNFINISHED}-journal")), "log").expect("file");
        back_up(&path, HEAD, &folder, "one.sqlite").expect("backup");
        assert_eq!(files(&folder), ["one.sqlite"]);
    }

    #[test]
    fn removes_only_the_unfinished_copy() {
        let dir = tempfile::tempdir().expect("dir");
        let folder = dir.path().join("backups");
        remove_unfinished(&folder).expect("no folder");
        assert!(!folder.exists());
        fs::create_dir(&folder).expect("folder");
        let left = ["", "-journal", "-wal", "-shm"].map(|suffix| format!("{UNFINISHED}{suffix}"));
        let others = ["current.json", "my-unfinished.sqlite", "statev2-1.sqlite"];
        for name in left.iter().map(String::as_str).chain(others) {
            fs::write(folder.join(name), name).expect("file");
        }
        remove_unfinished(&folder).expect("remove");
        assert_eq!(files(&folder), others);
    }

    #[test]
    fn a_failed_backup_leaves_no_file_and_never_replaces_one() {
        let dir = tempfile::tempdir().expect("dir");
        let (path, _node) = database(dir.path());
        let folder = dir.path().join("backups");
        assert!(matches!(
            back_up(&path, HEAD + 1, &folder, "one.sqlite"),
            Err(BackupError::Open(OpenError::MigrationHead { .. }))
        ));
        assert!(!folder.exists());
        fs::create_dir(&folder).expect("folder");
        fs::write(folder.join("one.sqlite"), "older").expect("file");
        assert!(matches!(
            back_up(&path, HEAD, &folder, "one.sqlite"),
            Err(BackupError::Exists(_))
        ));
        assert_eq!(fs::read(folder.join("one.sqlite")).expect("file"), b"older");
    }

    #[test]
    fn refuses_a_copy_of_a_damaged_database() {
        let dir = tempfile::tempdir().expect("dir");
        let (path, node) = database(dir.path());
        // An index that disagrees with its table: every page is readable, the content is wrong.
        node.execute_batch(
            "CREATE TABLE numbers (n INTEGER); INSERT INTO numbers VALUES (1), (2);
             CREATE INDEX numbers_n ON numbers (n);
             PRAGMA writable_schema = ON;
             UPDATE sqlite_schema SET sql = 'CREATE INDEX numbers_n ON numbers (n DESC)'
               WHERE name = 'numbers_n';
             PRAGMA writable_schema = OFF;",
        )
        .expect("damage");
        let folder = dir.path().join("backups");
        let failed = back_up(&path, HEAD, &folder, "one.sqlite");
        assert!(matches!(failed, Err(BackupError::Damaged(_))), "{failed:?}");
        assert!(files(&folder).is_empty());
    }
}
