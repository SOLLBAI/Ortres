#![allow(dead_code)]
//! Database backup and service log helpers, ported from
//! `apps/server/src/serviceLauncher.ts` lines 304–620 (X480).

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, OpenFlags};

use super::ServiceUnit;
use super::owned::LauncherOptions;
use crate::cloud::service_protocol::{
    PendingServiceUpdate, SERVICE_ENV_FILE, SERVICE_LAUNCHER_CONTEXT_ENV, decode_service_unit,
    service_unit_log_path_of,
};
use crate::no_copy_on_write::{is_no_copy_on_write, mark_no_copy_on_write};
use crate::provider::antigravity_installation::free_space::read_disk;

pub type ProbeFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// `BackupSpaceProbe`. The default reads nothing; [`BackupSpaceProbe::of_host`] does.
#[derive(Clone, Default)]
pub struct BackupSpaceProbe {
    pub read_free_bytes:
        Option<Arc<dyn Fn(String) -> ProbeFuture<Result<u64, std::io::Error>> + Send + Sync>>,
    pub can_clone:
        Option<Arc<dyn Fn(String, String) -> ProbeFuture<Result<bool, String>> + Send + Sync>>,
}

impl BackupSpaceProbe {
    pub fn of_host() -> Self {
        Self {
            read_free_bytes: Some(Arc::new(|folder| {
                let free = read_disk(Path::new(&folder)).map(|(_, free)| free);
                let free = free.ok_or_else(|| std::io::Error::other("the free space is not known"));
                Box::pin(std::future::ready(free))
            })),
            can_clone: None,
        }
    }
}

pub const DB_FILE_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];
pub const RESTORE_MARKER: &str = ".restore-pending";
pub const GIB: u64 = 1024 * 1024 * 1024;
pub const CLONED_BACKUP_MIN_HEADROOM_BYTES: u64 = GIB;
pub const CLONED_BACKUP_HEADROOM_FRACTION: f64 = 0.1;
pub const ONLINE_BACKUP_WAL_HEADROOM_BYTES: u64 = 2 * 128 * 1024 * 1024;

/// `MANAGED_SERVICE_ENV_NAMES`.
pub const MANAGED_SERVICE_ENV_NAMES: [&str; 4] = [
    "PATH",
    "ORTRES_HOME",
    "T3_BOOT_SERVICE_UNIT",
    SERVICE_LAUNCHER_CONTEXT_ENV,
];

fn platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    }
}

/// `path.dirname` for the paths the launcher passes around.
pub(crate) fn dirname(path: &str) -> String {
    match Path::new(path).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        Some(_) => ".".to_owned(),
        None => path.to_owned(),
    }
}

/// `serviceLogPath`.
pub async fn service_log_path(
    options: &LauncherOptions,
    service_unit: Option<&ServiceUnit>,
) -> Option<String> {
    if let Some(log_file) = &options.log_file {
        return Some(log_file.clone());
    }
    let unit = service_unit?;
    let bytes = tokio::fs::read(&unit.path).await.ok()?;
    let contents = decode_service_unit(&bytes);
    service_unit_log_path_of(&contents)
}

/// `databaseBackupDir`.
pub fn database_backup_dir(base_dir: &str, update_id: &str) -> String {
    super::join_path(&[base_dir, "runtime", "db-backup", update_id])
}

/// `databaseBackupFile`.
pub fn database_backup_file(backup_dir: &str, suffix: &str) -> String {
    let name = if suffix.is_empty() {
        "database".to_owned()
    } else {
        format!("database{suffix}")
    };
    super::join_path(&[backup_dir, &name])
}

/// `pathExists`: only ENOENT is false; other errors propagate.
pub async fn path_exists(target: &str) -> Result<bool, std::io::Error> {
    match tokio::fs::metadata(target).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// A port of the `node:util` `parseEnv` cases `readServiceEnvironment` relies on:
/// comments, `export`, single/double quoted values, escapes in double quotes and
/// multiline double-quoted values, and trailing comments on unquoted values.
fn parse_env(contents: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = contents.chars().collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut index = 0usize;
    let set = |entries: &mut Vec<(String, String)>, name: String, value: String| {
        if let Some(existing) = entries.iter_mut().find(|(key, _)| *key == name) {
            existing.1 = value;
        } else {
            entries.push((name, value));
        }
    };
    while index < chars.len() {
        while index < chars.len() && matches!(chars[index], ' ' | '\t' | '\r' | '\n') {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        if chars[index] == '#' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        if chars[index..].starts_with(&['e', 'x', 'p', 'o', 'r', 't'])
            && chars
                .get(index + 6)
                .is_some_and(|character| matches!(character, ' ' | '\t'))
        {
            index += 6;
            while index < chars.len() && matches!(chars[index], ' ' | '\t') {
                index += 1;
            }
        }
        let key_start = index;
        while index < chars.len() && !matches!(chars[index], '=' | '\n' | '\r') {
            index += 1;
        }
        if index >= chars.len() || chars[index] != '=' {
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            continue;
        }
        let key: String = chars[key_start..index].iter().collect();
        let key = key.trim().to_owned();
        index += 1;
        while index < chars.len() && matches!(chars[index], ' ' | '\t') {
            index += 1;
        }
        let quote = chars
            .get(index)
            .copied()
            .filter(|c| *c == '"' || *c == '\'');
        let value = if let Some(quote) = quote {
            index += 1;
            let mut value = String::new();
            while index < chars.len() && chars[index] != quote {
                if quote == '"'
                    && chars[index] == '\\'
                    && let Some(next) = chars.get(index + 1).copied()
                {
                    let escaped = match next {
                        'n' => Some('\n'),
                        'r' => Some('\r'),
                        't' => Some('\t'),
                        '\\' => Some('\\'),
                        '"' => Some('"'),
                        '\'' => Some('\''),
                        _ => None,
                    };
                    if let Some(escaped) = escaped {
                        value.push(escaped);
                        index += 2;
                        continue;
                    }
                }
                value.push(chars[index]);
                index += 1;
            }
            if index < chars.len() {
                index += 1;
            }
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            value
        } else {
            let value_start = index;
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            let raw: String = chars[value_start..index].iter().collect();
            let raw = raw.trim_end_matches('\r');
            let mut cut = raw.len();
            let mut previous_whitespace = false;
            for (offset, character) in raw.char_indices() {
                if character == '#' && (offset == 0 || previous_whitespace) {
                    cut = offset;
                    break;
                }
                previous_whitespace = matches!(character, ' ' | '\t');
            }
            raw[..cut].trim().to_owned()
        };
        if !key.is_empty() {
            set(&mut entries, key, value);
        }
    }
    entries
}

/// `readServiceEnvironment`.
pub async fn read_service_environment(
    base_dir: &str,
    inherited: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    let mut environment: Vec<(String, String)> = inherited.to_vec();
    let contents =
        match tokio::fs::read_to_string(super::join_path(&[base_dir, SERVICE_ENV_FILE])).await {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(environment),
            Err(error) => return Err(error.to_string()),
        };
    for (name, value) in parse_env(&contents) {
        if is_valid_env_name(&name)
            && !MANAGED_SERVICE_ENV_NAMES.contains(&name.to_uppercase().as_str())
        {
            if let Some(existing) = environment.iter_mut().find(|(key, _)| *key == name) {
                existing.1 = value;
            } else {
                environment.push((name, value));
            }
        }
    }
    Ok(environment)
}

/// `syncFile`; opened read-write because Windows refuses to flush a handle
/// without write access.
pub async fn sync_file(file_path: &str) -> Result<(), String> {
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(file_path)
        .await
        .map_err(|error| error.to_string())?;
    file.sync_all().await.map_err(|error| error.to_string())?;
    Ok(())
}

/// `syncDirectory`; Windows returns EPERM and NTFS journals renames itself.
pub async fn sync_directory(directory: &str) -> Result<(), String> {
    let file = match tokio::fs::File::open(directory).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    match file.sync_all().await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

async fn run_cp(args: &[String]) -> bool {
    tokio::process::Command::new("cp")
        .args(args)
        .status()
        .await
        .is_ok_and(|status| status.success())
}

fn nlink_of(metadata: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        1
    }
}

fn dev_of(metadata: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

/// `copyDatabaseFile`.
pub async fn copy_database_file(
    source: &str,
    destination: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let platform = platform();
    let hard_linked = platform == "darwin"
        && tokio::fs::metadata(destination)
            .await
            .map(|metadata| nlink_of(&metadata) > 1)
            .unwrap_or(false);
    let args = if platform == "darwin" && !hard_linked {
        Some(vec![
            "-c".to_owned(),
            source.to_owned(),
            destination.to_owned(),
        ])
    } else if platform == "linux" {
        Some(vec![
            "--reflink=auto".to_owned(),
            source.to_owned(),
            destination.to_owned(),
        ])
    } else {
        None
    };
    if let Some(args) = args
        && run_cp(&args).await
    {
        return Ok(());
    }
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err("aborted".to_owned());
    }
    tokio::fs::copy(source, destination)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// The fields of `node:fs.Stats` the launcher reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbFileStat {
    pub size: u64,
    pub dev: u64,
    pub nlink: u64,
}

/// `statDatabaseFiles`.
pub async fn stat_database_files(db_path: &str) -> Result<Vec<DbFileStat>, String> {
    let mut stats = Vec::new();
    for suffix in DB_FILE_SUFFIXES {
        let target = format!("{db_path}{suffix}");
        match tokio::fs::metadata(&target).await {
            Ok(metadata) => stats.push(DbFileStat {
                size: metadata.len(),
                dev: dev_of(&metadata),
                nlink: nlink_of(&metadata),
            }),
            Err(error) if !suffix.is_empty() && error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(stats)
}

/// `backupCanClone`. The macOS `statfs` device/type check is not ported (it
/// needs a platform helper); macOS conservatively reports false and copies.
pub async fn backup_can_clone(db_path: &str, backup_root: &str) -> bool {
    if platform() != "linux" {
        return false;
    }
    let probe = super::join_path(&[
        backup_root,
        &format!(".clone-probe-{}", uuid::Uuid::new_v4()),
    ]);
    let mut can_clone = true;
    for suffix in DB_FILE_SUFFIXES {
        let source = format!("{db_path}{suffix}");
        if !suffix.is_empty() && !path_exists(&source).await.unwrap_or(false) {
            continue;
        }
        let target = format!("{probe}{suffix}");
        if !run_cp(&["--reflink=always".to_owned(), source, target.clone()]).await {
            can_clone = false;
            break;
        }
    }
    for suffix in DB_FILE_SUFFIXES {
        let _ = tokio::fs::remove_file(format!("{probe}{suffix}")).await;
    }
    can_clone
}

async fn remove_abandoned_backup_copies(backup_root: &str) {
    let Ok(mut entries) = tokio::fs::read_dir(backup_root).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".staging") {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

fn format_gb(bytes: f64) -> String {
    format!("{:.1}", bytes / GIB as f64)
}

/// `databaseBackupBlocker`.
pub async fn database_backup_blocker(
    base_dir: &str,
    db_path: &str,
    probe: &BackupSpaceProbe,
) -> Result<Option<String>, String> {
    let read_free_bytes = probe
        .read_free_bytes
        .clone()
        .ok_or_else(|| "reading free disk space is not ported yet".to_owned())?;
    let backup_root = super::join_path(&[base_dir, "runtime", "db-backup"]);
    tokio::fs::create_dir_all(&backup_root)
        .await
        .map_err(|error| error.to_string())?;
    if is_no_copy_on_write(db_path).await {
        mark_no_copy_on_write(&backup_root).await;
    }
    remove_abandoned_backup_copies(&backup_root).await;
    let files = stat_database_files(db_path).await?;
    let free = read_free_bytes(backup_root.clone())
        .await
        .map_err(|error| error.to_string())?;
    let size: u64 = files.iter().map(|file| file.size).sum();
    let full_copy_bytes = size as f64 * 1.05 + ONLINE_BACKUP_WAL_HEADROOM_BYTES as f64;
    if free as f64 >= full_copy_bytes {
        return Ok(None);
    }
    let cloned_bytes = (CLONED_BACKUP_MIN_HEADROOM_BYTES as f64)
        .max(size as f64 * CLONED_BACKUP_HEADROOM_FRACTION);
    let can_clone = match &probe.can_clone {
        Some(can_clone) => can_clone(db_path.to_owned(), backup_root.clone()).await?,
        None => backup_can_clone(db_path, &backup_root).await,
    };
    let needed = if can_clone {
        cloned_bytes
    } else {
        full_copy_bytes
    };
    if free as f64 >= needed {
        return Ok(None);
    }
    let needed_gb = format_gb(needed);
    let free_gb = format_gb(free as f64);
    Ok(Some(format!(
        "Not enough free disk space to back up the database before updating: {needed_gb} GB needed, {free_gb} GB free. Free up disk space and try again. The server was not stopped."
    )))
}

/// `copyWithoutOpening`.
async fn copy_without_opening(source: &str, destination: &str) -> Result<(), String> {
    if platform() == "win32" {
        return tokio::fs::copy(source, destination)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string());
    }
    if !run_cp(&[source.to_owned(), destination.to_owned()]).await {
        return Err(format!("cp {source} failed."));
    }
    Ok(())
}

async fn discard_staging(staging_dir: &str) {
    let _ = tokio::fs::remove_dir_all(staging_dir).await;
}

fn log_copy_failure(cause: &str) {
    eprintln!(
        "[service-launcher] Copying the database while the server runs failed; backing it up offline: {cause}"
    );
}

/// `startOnlineDatabaseBackup`. Returns the finish step when the online copy
/// started; `None` falls back to the offline backup.
pub async fn start_online_database_backup(
    base_dir: &str,
    pending: &PendingServiceUpdate,
    probe: &BackupSpaceProbe,
) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
    let backup_dir = database_backup_dir(base_dir, &pending.id);
    if path_exists(&backup_dir).await.unwrap_or(false) {
        return None;
    }
    let can_clone = match &probe.can_clone {
        Some(can_clone) => can_clone(pending.db_path.clone(), dirname(&backup_dir))
            .await
            .unwrap_or(true),
        None => backup_can_clone(&pending.db_path, &dirname(&backup_dir)).await,
    };
    if can_clone {
        return None;
    }
    let staging_dir = format!("{backup_dir}.staging");
    let discard_and_log = |cause: String| {
        log_copy_failure(&cause);
    };

    discard_staging(&staging_dir).await;
    if let Err(error) = tokio::fs::create_dir_all(&staging_dir).await {
        discard_staging(&staging_dir).await;
        discard_and_log(error.to_string());
        return None;
    }
    let db_path = match tokio::fs::canonicalize(&pending.db_path).await {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(error) => {
            discard_staging(&staging_dir).await;
            discard_and_log(error.to_string());
            return None;
        }
    };
    let connection = match Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(connection) => connection,
        Err(error) => {
            discard_staging(&staging_dir).await;
            discard_and_log(error.to_string());
            return None;
        }
    };
    let setup: Result<Connection, String> = async {
        let mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        if mode.to_lowercase() != "wal" {
            return Err(format!("journal_mode is {mode}, not wal."));
        }
        connection
            .execute_batch("BEGIN")
            .map_err(|error| error.to_string())?;
        let _: i64 = connection
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        let main_copy = database_backup_file(&staging_dir, "");
        copy_without_opening(&db_path, &main_copy).await?;
        sync_file(&main_copy).await?;
        Ok(connection)
    }
    .await;
    let connection = match setup {
        Ok(connection) => connection,
        Err(error) => {
            let _ = connection;
            discard_staging(&staging_dir).await;
            discard_and_log(error);
            return None;
        }
    };
    let backup_dir_for_finish = backup_dir.clone();
    let staging_for_finish = staging_dir.clone();
    Some(Box::pin(async move {
        let result: Result<(), String> = async {
            let wal = format!("{db_path}-wal");
            if !path_exists(&wal).await.map_err(|error| error.to_string())? {
                return Err("the WAL disappeared while the snapshot was open.".to_owned());
            }
            let wal_copy = database_backup_file(&staging_for_finish, "-wal");
            copy_without_opening(&wal, &wal_copy).await?;
            sync_file(&wal_copy).await?;
            drop(connection);
            tokio::fs::rename(&staging_for_finish, &backup_dir_for_finish)
                .await
                .map_err(|error| error.to_string())?;
            sync_directory(&dirname(&backup_dir_for_finish)).await?;
            Ok(())
        }
        .await;
        if let Err(cause) = result {
            discard_staging(&staging_for_finish).await;
            discard_and_log(cause);
        }
    }))
}

/// `backupDatabaseOnce`.
pub async fn backup_database_once(
    base_dir: &str,
    pending: &PendingServiceUpdate,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let backup_dir = database_backup_dir(base_dir, &pending.id);
    if path_exists(&backup_dir).await.unwrap_or(false) {
        return Ok(());
    }
    let staging_dir = format!("{backup_dir}.staging");
    let _ = tokio::fs::remove_dir_all(&staging_dir).await;
    tokio::fs::create_dir_all(&staging_dir)
        .await
        .map_err(|error| error.to_string())?;
    let result: Result<(), String> = async {
        for suffix in DB_FILE_SUFFIXES {
            if cancel.load(Ordering::SeqCst) {
                return Err("aborted".to_owned());
            }
            let source = format!("{}{suffix}", pending.db_path);
            if !suffix.is_empty() && !path_exists(&source).await.map_err(|e| e.to_string())? {
                continue;
            }
            let destination = database_backup_file(&staging_dir, suffix);
            copy_database_file(&source, &destination, Some(cancel)).await?;
            sync_file(&destination).await?;
        }
        tokio::fs::rename(&staging_dir, &backup_dir)
            .await
            .map_err(|error| error.to_string())?;
        sync_directory(&dirname(&backup_dir)).await?;
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_dir_all(&staging_dir).await;
    }
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn pending(id: &str, db_path: &str) -> PendingServiceUpdate {
        PendingServiceUpdate {
            id: id.to_owned(),
            from_version: "1.0.0".to_owned(),
            target_version: "1.1.0".to_owned(),
            db_path: db_path.to_owned(),
            status: "pending".to_owned(),
        }
    }

    fn probe(free: u64, can_clone: bool) -> BackupSpaceProbe {
        BackupSpaceProbe {
            read_free_bytes: Some(Arc::new(move |_| Box::pin(async move { Ok(free) }))),
            can_clone: Some(Arc::new(move |_, _| Box::pin(async move { Ok(can_clone) }))),
        }
    }

    #[test]
    fn parse_env_matches_service_env_cases() {
        let contents = [
            "# service configuration",
            "export ORTRES_PORT=1234 # inline comment",
            "ORTRES_TOKEN=\"literal $HOME ${USER} $(whoami) # token\"",
            "MULTILINE=\"first\nsecond\"",
            "EMPTY=",
            "QUOTED='single # value'",
        ]
        .join("\n");
        let parsed = parse_env(&contents);
        let get = |name: &str| {
            parsed
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(get("ORTRES_PORT"), Some("1234"));
        assert_eq!(
            get("ORTRES_TOKEN"),
            Some("literal $HOME ${USER} $(whoami) # token")
        );
        assert_eq!(get("MULTILINE"), Some("first\nsecond"));
        assert_eq!(get("EMPTY"), Some(""));
        assert_eq!(get("QUOTED"), Some("single # value"));
        assert_eq!(get("# service configuration"), None);
    }

    #[tokio::test]
    async fn read_service_environment_keeps_inherited_and_drops_managed_names() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let inherited = vec![
            ("PATH".to_owned(), "inherited-path".to_owned()),
            ("ORTRES_HOME".to_owned(), base.clone()),
            ("T3_BOOT_SERVICE_UNIT".to_owned(), "managed-unit".to_owned()),
            (
                "T3_SERVICE_LAUNCHER_CONTEXT".to_owned(),
                "managed-context".to_owned(),
            ),
            ("ORTRES_PORT".to_owned(), "ambient".to_owned()),
        ];
        let untouched = read_service_environment(&base, &inherited).await.unwrap();
        assert_eq!(untouched, inherited);

        std::fs::write(
            super::super::join_path(&[&base, SERVICE_ENV_FILE]),
            [
                "# service configuration",
                "export ORTRES_PORT=1234 # inline comment",
                "ORTRES_TOKEN=\"literal $HOME ${USER} $(whoami) # token\"",
                "MULTILINE=\"first\nsecond\"",
                "EMPTY=",
                "PATH=/bad",
                "Path=/bad",
                "ORTRES_HOME=/bad",
                "T3_BOOT_SERVICE_UNIT=bad",
                "t3_boot_service_unit=bad",
                "T3_SERVICE_LAUNCHER_CONTEXT=bad",
                "t3_service_launcher_context=bad",
            ]
            .join("\n"),
        )
        .unwrap();
        let loaded = read_service_environment(&base, &inherited).await.unwrap();
        let get = |name: &str| {
            loaded
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(get("ORTRES_PORT"), Some("1234"));
        assert_eq!(
            get("ORTRES_TOKEN"),
            Some("literal $HOME ${USER} $(whoami) # token")
        );
        assert_eq!(get("MULTILINE"), Some("first\nsecond"));
        assert_eq!(get("EMPTY"), Some(""));
        assert_eq!(get("PATH"), Some("inherited-path"));
        assert_eq!(get("ORTRES_HOME"), Some(base.as_str()));
        assert_eq!(get("T3_BOOT_SERVICE_UNIT"), Some("managed-unit"));
        assert_eq!(get("Path"), None);
        assert_eq!(get("t3_boot_service_unit"), None);
        assert_eq!(get("t3_service_launcher_context"), None);
    }

    #[tokio::test]
    async fn database_backup_once_copies_database_files_and_skips_existing() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let userdata = super::super::join_path(&[&base, "userdata"]);
        std::fs::create_dir_all(&userdata).unwrap();
        let db_path = super::super::join_path(&[&userdata, "statev2.sqlite"]);
        std::fs::write(&db_path, "main").unwrap();
        std::fs::write(format!("{db_path}-wal"), "wal").unwrap();
        let pending = pending("u1", &db_path);
        let cancel = AtomicBool::new(false);
        backup_database_once(&base, &pending, &cancel)
            .await
            .unwrap();
        let backup_dir = database_backup_dir(&base, "u1");
        assert_eq!(
            std::fs::read_to_string(database_backup_file(&backup_dir, ""))
                .unwrap()
                .as_str(),
            "main"
        );
        assert_eq!(
            std::fs::read_to_string(database_backup_file(&backup_dir, "-wal"))
                .unwrap()
                .as_str(),
            "wal"
        );
        assert!(!std::path::Path::new(&database_backup_file(&backup_dir, "-shm")).exists());
        assert!(!std::path::Path::new(&format!("{backup_dir}.staging")).exists());

        std::fs::write(&db_path, "changed").unwrap();
        backup_database_once(&base, &pending, &cancel)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(database_backup_file(&backup_dir, ""))
                .unwrap()
                .as_str(),
            "main"
        );
    }

    #[tokio::test]
    async fn database_backup_blocker_uses_clone_or_full_copy_thresholds() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let userdata = super::super::join_path(&[&base, "userdata"]);
        std::fs::create_dir_all(&userdata).unwrap();
        let db_path = super::super::join_path(&[&userdata, "statev2.sqlite"]);
        let size: u64 = 1024 * 1024;
        std::fs::write(&db_path, vec![0u8; size as usize]).unwrap();

        let full_needed = (size as f64 * 1.05).ceil() as u64 + ONLINE_BACKUP_WAL_HEADROOM_BYTES;
        assert!(
            database_backup_blocker(&base, &db_path, &probe(full_needed + 1024, false))
                .await
                .unwrap()
                .is_none()
        );
        let message = database_backup_blocker(&base, &db_path, &probe(1024 * 1024, false))
            .await
            .unwrap()
            .unwrap();
        assert!(message.contains("GB needed"));
        assert!(message.contains("The server was not stopped."));
        assert!(
            database_backup_blocker(&base, &db_path, &probe(GIB, true))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            database_backup_blocker(&base, &db_path, &BackupSpaceProbe::default())
                .await
                .unwrap_err(),
            "reading free disk space is not ported yet"
        );
    }

    #[tokio::test]
    async fn start_online_database_backup_returns_none_when_clone_is_available() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let userdata = super::super::join_path(&[&base, "userdata"]);
        std::fs::create_dir_all(&userdata).unwrap();
        let db_path = super::super::join_path(&[&userdata, "statev2.sqlite"]);
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL; CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1);",
            )
            .unwrap();
        drop(connection);
        let pending = pending("u2", &db_path);
        assert!(
            start_online_database_backup(&base, &pending, &probe(0, true))
                .await
                .is_none()
        );
        let finish = start_online_database_backup(&base, &pending, &probe(0, false))
            .await
            .expect("online backup starts for a WAL database");
        finish.await;
        let backup_dir = database_backup_dir(&base, "u2");
        assert!(std::path::Path::new(&database_backup_file(&backup_dir, "")).exists());
        assert!(std::path::Path::new(&database_backup_file(&backup_dir, "-wal")).exists());
    }

    #[tokio::test]
    async fn backup_database_once_stops_when_aborted() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let userdata = super::super::join_path(&[&base, "userdata"]);
        std::fs::create_dir_all(&userdata).unwrap();
        let db_path = super::super::join_path(&[&userdata, "statev2.sqlite"]);
        std::fs::write(&db_path, "main").unwrap();
        let pending = pending("u3", &db_path);
        let cancel = AtomicBool::new(true);
        assert_eq!(
            backup_database_once(&base, &pending, &cancel)
                .await
                .unwrap_err(),
            "aborted"
        );
        assert!(!std::path::Path::new(&database_backup_dir(&base, "u3")).exists());
        assert!(
            !std::path::Path::new(&format!("{}.staging", database_backup_dir(&base, "u3")))
                .exists()
        );
    }
}
