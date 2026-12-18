#![allow(dead_code)]

//! `apps/server/src/persistence/initializeV2Database.ts`: snapshot the V1 `state.sqlite` into a new
//! V2 database with `VACUUM INTO` and publish it only once complete.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, params};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2DatabaseImportError {
    pub source_path: String,
    pub destination_path: String,
    pub cause: String,
}

impl fmt::Display for V2DatabaseImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Could not copy the V1 database at {} to {}. The V1 database has not been migrated.",
            self.source_path, self.destination_path
        )
    }
}

impl std::error::Error for V2DatabaseImportError {}

/// `Schema.is(V2DatabaseImportError)`: a typed guard in Rust.
pub fn is_v2_database_import_error(_error: &V2DatabaseImportError) -> bool {
    true
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use std::process::Command;
    if pid == std::process::id() {
        return true;
    }
    let filter = format!("PID eq {pid}");
    let Ok(output) = Command::new("tasklist.exe")
        .args(["/FI", filter.as_str(), "/NH", "/FO", "CSV"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.contains(&format!("\"{pid}\""))
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    if Path::new("/proc").exists() {
        return Path::new("/proc").join(pid.to_string()).exists();
    }
    ps_process_alive(pid)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_alive(pid: u32) -> bool {
    ps_process_alive(pid)
}

#[cfg(unix)]
fn ps_process_alive(pid: u32) -> bool {
    use std::process::{Command, Stdio};
    if pid == std::process::id() {
        return true;
    }
    let Ok(status) = Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    else {
        return false;
    };
    status.success()
}

#[cfg(not(any(unix, windows)))]
fn process_alive(_pid: u32) -> bool {
    false
}

/// `Number.isInteger(pid) && pid > 0` then `process.kill(pid, 0)` (EPERM counts as alive).
pub fn is_process_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };
    process_alive(pid)
}

/// The Node worker source kept for reference; the Rust snapshot runs SQLite directly.
const SNAPSHOT_WORKER_SOURCE: &str = r#"
const { workerData } = require("node:worker_threads");
const { DatabaseSync } = require("node:sqlite");
const database = new DatabaseSync(workerData.sourcePath, { readOnly: true });
try {
  database.exec("PRAGMA auto_vacuum = INCREMENTAL");
  database.prepare("VACUUM INTO ?").run(workerData.snapshotPath);
} finally {
  database.close();
}
"#;

/// `null` when the name is not a copy; `Some(None)` for legacy names without a PID;
/// `Some(Some(pid))` when the name carries the owning process.
fn copy_owner(name: &str) -> Option<Option<i64>> {
    let rest = name.strip_prefix(".v2-import-")?;
    let is_six_alnum =
        |text: &str| text.len() == 6 && text.bytes().all(|byte| byte.is_ascii_alphanumeric());
    if is_six_alnum(rest) {
        return Some(None);
    }
    let (digits, suffix) = rest.split_once('-')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if !is_six_alnum(suffix) {
        return None;
    }
    let pid = digits.parse::<i64>().unwrap_or(i64::MAX);
    Some(Some(pid))
}

/// Legacy names have no PID; newer copies stay while their process is alive.
fn remove_abandoned_copies(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(owner) = copy_owner(&name) else {
            continue;
        };
        if let Some(pid) = owner
            && is_process_alive(pid)
        {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

fn base62_six(mut value: u128) -> String {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut chars = [b'A'; 6];
    for index in (0..6).rev() {
        chars[index] = ALPHABET[(value % 62) as usize];
        value /= 62;
    }
    String::from_utf8_lossy(&chars).into_owned()
}

struct TempDirectory(PathBuf);

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_temp_directory(directory: &Path) -> Result<TempDirectory, String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos(),
            Err(_) => 0,
        };
        let seed = nanos
            ^ ((std::process::id() as u128) << 32)
            ^ ((counter as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let path = directory.join(format!(
            ".v2-import-{}-{}",
            std::process::id(),
            base62_six(seed)
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(TempDirectory(path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(String::new())
}

fn snapshot(source_path: &Path, snapshot_path: &Path) -> Result<(), String> {
    let database = Connection::open_with_flags(source_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    database
        .execute_batch("PRAGMA auto_vacuum = INCREMENTAL")
        .map_err(|error| error.to_string())?;
    database
        .execute(
            "VACUUM INTO ?1",
            params![snapshot_path.to_string_lossy().as_ref()],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Its copied legacy tables remain the source for lazy transcript import.
pub fn initialize_v2_database(destination_path: &str) -> Result<(), V2DatabaseImportError> {
    let destination = PathBuf::from(destination_path);
    let directory = match destination.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let source_path = directory.join("state.sqlite");
    remove_abandoned_copies(&directory);

    let fail = |cause: String| V2DatabaseImportError {
        source_path: source_path.to_string_lossy().into_owned(),
        destination_path: destination_path.to_owned(),
        cause,
    };
    if destination.exists() {
        return Ok(());
    }
    if !source_path.exists() {
        return Ok(());
    }
    let temporary_directory = match make_temp_directory(&directory) {
        Ok(directory) => directory,
        Err(cause) => return Err(fail(cause)),
    };
    let snapshot_path = temporary_directory.0.join("snapshot.sqlite");
    if let Err(cause) = snapshot(&source_path, &snapshot_path) {
        return Err(fail(cause));
    }
    // Publish only a complete snapshot, without replacing an existing V2 database.
    match fs::hard_link(&snapshot_path, &destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(fail(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use pretty_assertions::assert_eq;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    fn temp_directory(prefix: &str) -> Result<PathBuf, std::io::Error> {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("{prefix}{}-{unique}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(path)
    }

    fn query_texts(connection: &Connection, sql: &str) -> Result<Vec<String>, rusqlite::Error> {
        let mut statement = connection.prepare(sql)?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    #[test]
    fn snapshots_v1_preserves_both_databases_across_switches() -> TestResult {
        let directory = temp_directory("t3-v1-v2-")?;
        let source_path = directory.join("state.sqlite");
        let destination_path = directory.join("statev2.sqlite");
        {
            let seed = Connection::open(&source_path)?;
            seed.execute_batch(
                "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, title TEXT);
                 CREATE TABLE projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT);
                 CREATE TABLE projection_thread_messages (message_id TEXT PRIMARY KEY, thread_id TEXT, role TEXT, text TEXT);
                 CREATE TABLE effect_sql_migrations (migration_id INTEGER PRIMARY KEY);
                 INSERT INTO effect_sql_migrations (migration_id) VALUES (52);
                 INSERT INTO projection_projects VALUES ('project', 'Project');
                 INSERT INTO projection_threads VALUES ('legacy-thread', 'project', 'V1 thread');
                 INSERT INTO projection_thread_messages VALUES ('message-0', 'legacy-thread', 'user', 'Text 0');
                 INSERT INTO projection_thread_messages VALUES ('message-1', 'legacy-thread', 'assistant', 'Text 1');
                 INSERT INTO projection_thread_messages VALUES ('message-2', 'legacy-thread', 'user', 'Text 2');
                 INSERT INTO projection_thread_messages VALUES ('message-3', 'legacy-thread', 'assistant', 'Text 3');
                 INSERT INTO projection_thread_messages VALUES ('message-4', 'legacy-thread', 'user', 'Text 4');
                 INSERT INTO projection_thread_messages VALUES ('message-5', 'legacy-thread', 'assistant', 'Text 5');",
            )?;
        }
        let original = fs::read(&source_path)?;
        initialize_v2_database(&destination_path.to_string_lossy())?;
        assert_eq!(fs::read(&source_path)?, original);

        {
            let copy =
                Connection::open_with_flags(&destination_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            assert_eq!(
                query_texts(
                    &copy,
                    "SELECT text FROM projection_thread_messages ORDER BY message_id"
                )?,
                vec!["Text 0", "Text 1", "Text 2", "Text 3", "Text 4", "Text 5"]
            );
            assert_eq!(
                query_texts(&copy, "SELECT title FROM projection_threads")?,
                vec!["V1 thread"]
            );
            let migration: i64 = copy.query_row(
                "SELECT MAX(migration_id) FROM effect_sql_migrations",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(migration, 52);
        }

        // Work written to V2 stays, and a later initialize does not replace it.
        {
            let v2 = Connection::open(&destination_path)?;
            v2.execute_batch(
                "CREATE TABLE v2_work (text TEXT);
                 INSERT INTO v2_work VALUES ('Keep V2 work');",
            )?;
        }
        {
            let v1 = Connection::open(&source_path)?;
            v1.execute_batch("UPDATE projection_threads SET title = 'Continued in V1'")?;
        }
        initialize_v2_database(&destination_path.to_string_lossy())?;
        {
            let v2 = Connection::open(&destination_path)?;
            assert_eq!(
                query_texts(&v2, "SELECT text FROM v2_work")?,
                vec!["Keep V2 work"]
            );
            assert_eq!(
                query_texts(&v2, "SELECT title FROM projection_threads")?,
                vec!["V1 thread"]
            );
        }
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    fn includes_committed_wal_data_and_does_not_publish_a_failed_snapshot() -> TestResult {
        let directory = temp_directory("t3-v2-snapshot-")?;
        let source_path = directory.join("state.sqlite");
        let destination_path = directory.join("statev2.sqlite");
        fs::write(&source_path, "invalid SQLite")?;
        let failure = initialize_v2_database(&destination_path.to_string_lossy());
        assert!(failure.is_err());
        assert!(!destination_path.exists());

        fs::remove_file(&source_path)?;
        let source = Connection::open(&source_path)?;
        source.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE messages(text TEXT);
             INSERT INTO messages VALUES ('committed');
             CREATE TABLE dropped(blob BLOB);
             INSERT INTO dropped VALUES (randomblob(65536));
             DROP TABLE dropped;
             BEGIN;
             INSERT INTO messages VALUES ('uncommitted');",
        )?;
        initialize_v2_database(&destination_path.to_string_lossy())?;
        {
            let copy =
                Connection::open_with_flags(&destination_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            assert_eq!(
                query_texts(&copy, "SELECT text FROM messages")?,
                vec!["committed"]
            );
            let auto_vacuum: i64 = copy.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
            assert_eq!(auto_vacuum, 2);
            let freelist: i64 = copy.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
            assert_eq!(freelist, 0);
        }
        source.execute_batch("ROLLBACK")?;
        drop(source);
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    fn starts_fresh_without_v1_and_never_imports_over_existing_v2_state() -> TestResult {
        let directory = temp_directory("t3-v2-fresh-")?;
        let userdata = directory.join("userdata");
        fs::create_dir_all(&userdata)?;
        let destination_path = userdata.join("statev2.sqlite");
        {
            let v2 = Connection::open(&destination_path)?;
            v2.execute_batch(
                "CREATE TABLE v2_work (text TEXT);
                 INSERT INTO v2_work VALUES ('fresh V2 work');",
            )?;
        }
        let source_path = userdata.join("state.sqlite");
        assert!(!source_path.exists());
        fs::write(
            &source_path,
            "This source must never be opened once V2 exists",
        )?;
        initialize_v2_database(&destination_path.to_string_lossy())?;
        {
            let v2 = Connection::open(&destination_path)?;
            assert_eq!(
                query_texts(&v2, "SELECT text FROM v2_work")?,
                vec!["fresh V2 work"]
            );
        }
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }

    #[test]
    fn removes_copies_left_by_a_killed_start_but_not_one_that_is_still_running() -> TestResult {
        let directory = temp_directory("t3-v2-abandoned-")?;
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit 0"])
                .spawn()?
        } else {
            std::process::Command::new("true").spawn()?
        };
        let killed = child.id();
        let _ = child.wait();
        let running = format!(".v2-import-{}-Kq81Zx", std::process::id());
        let unrelated = ".v2-import-not-a-copy".to_owned();
        for name in [
            format!(".v2-import-{killed}-Wm3nPa"),
            ".v2-import-Q3xZ9a".to_owned(),
            running.clone(),
        ] {
            let path = directory.join(&name);
            fs::create_dir_all(&path)?;
            fs::write(path.join("snapshot.sqlite"), "partial copy")?;
        }
        fs::create_dir_all(directory.join(&unrelated))?;
        let destination_path = directory.join("statev2.sqlite");
        fs::write(&destination_path, "existing V2 database")?;
        initialize_v2_database(&destination_path.to_string_lossy())?;
        let mut names: Vec<String> = fs::read_dir(&directory)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let mut expected = vec![running, unrelated, "statev2.sqlite".to_owned()];
        expected.sort();
        assert_eq!(names, expected);
        assert_eq!(
            fs::read_to_string(&destination_path)?,
            "existing V2 database"
        );
        let _ = fs::remove_dir_all(&directory);
        Ok(())
    }
}
