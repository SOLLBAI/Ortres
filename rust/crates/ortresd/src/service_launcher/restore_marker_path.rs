#![allow(dead_code)]
//! Restore marker, durable state writes and launcher lock helpers, ported from
//! `apps/server/src/serviceLauncher.ts` lines 621–1073 (X481).

use std::path::Path;

use rusqlite::Connection;
use rusqlite::ErrorCode;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use super::service_log_path::{
    DB_FILE_SUFFIXES, RESTORE_MARKER, copy_database_file, database_backup_dir,
    database_backup_file, dirname, path_exists, sync_directory, sync_file,
};
use super::{join_path, runtime_paths};
use crate::cloud::service_protocol::{
    AUTH_LOCK_FILE, ORCHESTRATION_LOCK_FILE, ORTRESD_LOCK_FILE, PendingServiceUpdate,
    SERVICE_LAUNCHER_LOCK_FILE, SERVICE_LAUNCHER_PROTOCOL, SERVICE_SERVING_LOCK_FILE,
    SERVICE_STATE_FILE, ServiceState, ServiceUpdateRecord, parse_legacy_service_state,
    parse_service_state,
};

/// `restoreMarkerPath`.
pub fn restore_marker_path(base_dir: &str, update_id: &str) -> String {
    join_path(&[&database_backup_dir(base_dir, update_id), RESTORE_MARKER])
}

/// `databaseRestorePending`.
pub async fn database_restore_pending(
    base_dir: &str,
    pending: &PendingServiceUpdate,
) -> Result<bool, std::io::Error> {
    path_exists(&restore_marker_path(base_dir, &pending.id)).await
}

/// `markDatabaseRestorePending`.
pub async fn mark_database_restore_pending(backup_dir: &str) -> Result<(), String> {
    let marker_path = join_path(&[backup_dir, RESTORE_MARKER]);
    if !path_exists(&marker_path)
        .await
        .map_err(|error| error.to_string())?
    {
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let file = options
            .open(&marker_path)
            .await
            .map_err(|error| error.to_string())?;
        file.sync_all().await.map_err(|error| error.to_string())?;
        drop(file);
        sync_directory(backup_dir).await?;
    }
    Ok(())
}

/// `restoreTarget`.
pub async fn restore_target(path: &str) -> Result<String, String> {
    let mut current = path.to_owned();
    for _ in 0..40 {
        match tokio::fs::canonicalize(&current).await {
            Ok(resolved) => return Ok(resolved.to_string_lossy().into_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let link = match tokio::fs::read_link(&current).await {
            Ok(link) => Some(link),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(22) =>
            {
                None
            }
            Err(error) => return Err(error.to_string()),
        };
        let Some(link) = link else {
            return Ok(current);
        };
        if link.is_absolute() {
            current = link.to_string_lossy().into_owned();
        } else {
            let parent = Path::new(&current)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let resolved_parent = tokio::fs::canonicalize(&parent)
                .await
                .map_err(|error| error.to_string())?;
            current =
                super::join_path(&[&resolved_parent.to_string_lossy(), &link.to_string_lossy()]);
        }
    }
    Err(format!("Too many symbolic links resolving {path}."))
}

/// A WAL that stays would be applied to the restored database.
async fn remove_if_present(path: &str) -> Result<(), String> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Could not remove {path}: {error}"))
        }
        _ => Ok(()),
    }
}

/// `waitForOrtresdExit`: the ortresd of a Node server can outlive that server for a moment.
pub async fn wait_for_ortresd_exit(
    db_path: &str,
    limit: std::time::Duration,
) -> Result<(), String> {
    let folder = dirname(db_path);
    let locks = [ORTRESD_LOCK_FILE, ORCHESTRATION_LOCK_FILE, AUTH_LOCK_FILE];
    let locks = locks.map(|file| join_path(&[&folder, file]));
    let deadline = std::time::Instant::now() + limit;
    loop {
        let mut is_held = false;
        for lock in &locks {
            is_held |= service_launcher_is_running(lock)?;
        }
        if !is_held {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(
                "The Rust server of the stopped Ortres server still uses the database.".to_owned(),
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// `restoreDatabaseBackup`.
pub async fn restore_database_backup(
    base_dir: &str,
    pending: &PendingServiceUpdate,
) -> Result<(), String> {
    let backup_dir = database_backup_dir(base_dir, &pending.id);
    if !path_exists(&backup_dir)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(());
    }
    mark_database_restore_pending(&backup_dir).await?;
    let mut directories: Vec<String> = vec![dirname(&pending.db_path)];
    let main_target = restore_target(&pending.db_path).await?;
    for suffix in DB_FILE_SUFFIXES {
        let live_path = if suffix.is_empty() {
            pending.db_path.clone()
        } else {
            format!("{main_target}{suffix}")
        };
        if live_path != format!("{}{suffix}", pending.db_path) {
            remove_if_present(&format!("{}{suffix}", pending.db_path)).await?;
        }
        let source = database_backup_file(&backup_dir, suffix);
        if path_exists(&source)
            .await
            .map_err(|error| error.to_string())?
        {
            let target = restore_target(&live_path).await?;
            copy_database_file(&source, &target, None).await?;
            sync_file(&target).await?;
            let directory = dirname(&target);
            if !directories.contains(&directory) {
                directories.push(directory);
            }
        } else {
            remove_if_present(&live_path).await?;
        }
    }
    for directory in directories {
        sync_directory(&directory).await?;
    }
    Ok(())
}

/// `discardDatabaseBackup`.
pub async fn discard_database_backup(base_dir: &str, update_id: &str) -> Result<(), String> {
    let backup_dir = database_backup_dir(base_dir, update_id);
    if !path_exists(&backup_dir)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(());
    }
    tokio::fs::remove_dir_all(&backup_dir)
        .await
        .map_err(|error| error.to_string())?;
    sync_directory(&dirname(&backup_dir)).await?;
    Ok(())
}

/// `readServiceState`.
pub async fn read_service_state(file_path: &str) -> Result<ServiceState, String> {
    let contents = tokio::fs::read_to_string(file_path)
        .await
        .map_err(|error| error.to_string())?;
    parse_service_state(&contents)
        .or_else(|| adopt_legacy_service_state(&contents))
        .ok_or_else(|| "Service state is invalid or unsupported.".to_owned())
}

/// `adoptLegacyServiceState`.
pub fn adopt_legacy_service_state(contents: &str) -> Option<ServiceState> {
    let legacy = parse_legacy_service_state(contents)?;
    let active_version = legacy.get("activeVersion")?.as_str()?.to_owned();
    Some(ServiceState {
        protocol: SERVICE_LAUNCHER_PROTOCOL,
        active_version,
        update: None,
    })
}

pub(super) fn update_record_value(update: &ServiceUpdateRecord) -> Value {
    match update {
        ServiceUpdateRecord::Pending(pending) => json!({
            "id": pending.id,
            "fromVersion": pending.from_version,
            "targetVersion": pending.target_version,
            "dbPath": pending.db_path,
            "status": pending.status,
        }),
        ServiceUpdateRecord::Committed {
            id,
            from_version,
            target_version,
            status,
            reason,
        }
        | ServiceUpdateRecord::RolledBack {
            id,
            from_version,
            target_version,
            status,
            reason,
        }
        | ServiceUpdateRecord::Failed {
            id,
            from_version,
            target_version,
            status,
            reason,
        } => {
            let mut object = serde_json::Map::new();
            object.insert("id".to_owned(), json!(id));
            object.insert("fromVersion".to_owned(), json!(from_version));
            object.insert("targetVersion".to_owned(), json!(target_version));
            object.insert("status".to_owned(), json!(status));
            if let Some(reason) = reason {
                object.insert("reason".to_owned(), json!(reason));
            }
            Value::Object(object)
        }
    }
}

/// `JSON.stringify(state, null, 2)` used by `writeServiceState`.
pub fn encode_service_state_pretty(state: &ServiceState) -> String {
    let mut object = serde_json::Map::new();
    object.insert("protocol".to_owned(), json!(state.protocol));
    object.insert("activeVersion".to_owned(), json!(state.active_version));
    if let Some(update) = &state.update {
        object.insert("update".to_owned(), update_record_value(update));
    }
    let text = serde_json::to_string_pretty(&Value::Object(object)).unwrap_or_else(|_| "{}".into());
    format!("{text}\n")
}

/// `writeServiceState`.
pub async fn write_service_state(file_path: &str, state: &ServiceState) -> Result<(), String> {
    let directory = dirname(file_path);
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            tokio::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).await;
    }
    replace_file_durably(file_path, encode_service_state_pretty(state).as_bytes()).await
}

/// `replaceFileDurably`.
pub async fn replace_file_durably(file_path: &str, contents: &[u8]) -> Result<(), String> {
    let directory = dirname(file_path);
    let basename = Path::new(file_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_path.to_owned());
    let temp_path = join_path(&[
        &directory,
        &format!(
            ".{basename}.{}.{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ),
    ]);
    let result: Result<(), String> = async {
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut handle = options
            .open(&temp_path)
            .await
            .map_err(|error| error.to_string())?;
        handle
            .write_all(contents)
            .await
            .map_err(|error| error.to_string())?;
        handle.sync_all().await.map_err(|error| error.to_string())?;
        drop(handle);
        tokio::fs::rename(&temp_path, file_path)
            .await
            .map_err(|error| error.to_string())?;
        sync_directory(&directory).await?;
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp_path).await;
    }
    result
}

/// `runtimeExists`.
pub async fn runtime_exists(base_dir: &str, version: &str) -> bool {
    let paths = runtime_paths(base_dir, version);
    let Ok(entry) = tokio::fs::metadata(&paths.entry_path).await else {
        return false;
    };
    if !entry.is_file() {
        return false;
    }
    match tokio::fs::read_to_string(&paths.sentinel_path).await {
        Ok(sentinel) => sentinel.trim() == version,
        Err(_) => false,
    }
}

/// `terminalUpdate`.
pub fn terminal_update(
    pending: &PendingServiceUpdate,
    status: &str,
    reason: Option<&str>,
) -> ServiceUpdateRecord {
    let reason = reason.map(str::to_owned);
    match status {
        "committed" => ServiceUpdateRecord::Committed {
            id: pending.id.clone(),
            from_version: pending.from_version.clone(),
            target_version: pending.target_version.clone(),
            status: status.to_owned(),
            reason,
        },
        "rolled-back" => ServiceUpdateRecord::RolledBack {
            id: pending.id.clone(),
            from_version: pending.from_version.clone(),
            target_version: pending.target_version.clone(),
            status: status.to_owned(),
            reason,
        },
        _ => ServiceUpdateRecord::Failed {
            id: pending.id.clone(),
            from_version: pending.from_version.clone(),
            target_version: pending.target_version.clone(),
            status: status.to_owned(),
            reason,
        },
    }
}

/// `serviceTaskName`.
pub fn service_task_name(domain: &str, user_name: &str) -> String {
    format!("ortres-{domain}-{user_name}")
}

/// `serviceLauncherLockPath`.
pub fn service_launcher_lock_path(base_dir: &str) -> String {
    join_path(&[base_dir, "runtime", SERVICE_LAUNCHER_LOCK_FILE])
}

/// `servingLockPath`.
pub fn serving_lock_path(base_dir: &str) -> String {
    join_path(&[base_dir, "runtime", SERVICE_SERVING_LOCK_FILE])
}

/// The held connection from `tryAcquireSqliteLock`; dropping it releases the
/// exclusive transaction.
pub struct SqliteLock {
    connection: Connection,
}

impl SqliteLock {
    pub fn close(self) {}
}

/// `tryAcquireSqliteLock`: an exclusive SQLite transaction the OS drops when
/// the holder dies.
pub fn try_acquire_sqlite_lock(
    lock_path: &str,
    busy_timeout_ms: u64,
) -> Result<Option<SqliteLock>, String> {
    let connection = Connection::open(lock_path).map_err(|error| error.to_string())?;
    let statement = format!("PRAGMA busy_timeout = {busy_timeout_ms}; BEGIN EXCLUSIVE;");
    match connection.execute_batch(&statement) {
        Ok(()) => Ok(Some(SqliteLock { connection })),
        Err(error) => {
            let busy = error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy);
            drop(connection);
            if busy {
                Ok(None)
            } else {
                Err(error.to_string())
            }
        }
    }
}

/// `serviceLauncherIsRunning`.
pub fn service_launcher_is_running(lock_path: &str) -> Result<bool, String> {
    if !Path::new(lock_path).exists() {
        return Ok(false);
    }
    let lock = try_acquire_sqlite_lock(lock_path, 0)?;
    if let Some(lock) = lock {
        lock.close();
        return Ok(false);
    }
    Ok(true)
}

/// `serviceLauncherIsServing`.
pub fn service_launcher_is_serving(base_dir: &str) -> bool {
    service_launcher_is_running(&serving_lock_path(base_dir)).unwrap_or(false)
}

/// `waitForServiceLauncherExit`.
pub async fn wait_for_service_launcher_exit(
    lock_path: &str,
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    while service_launcher_is_running(lock_path)? {
        if cancelled() {
            return Err("aborted".to_owned());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(())
}

/// `statePath` used by the launcher state file.
pub fn service_state_path(base_dir: &str) -> String {
    join_path(&[base_dir, "runtime", SERVICE_STATE_FILE])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::cloud::service_protocol::{
        SERVICE_LAUNCHER_PROTOCOL, ServiceState, ServiceUpdateRecord,
    };

    fn pending(id: &str, db_path: &str) -> PendingServiceUpdate {
        PendingServiceUpdate {
            id: id.to_owned(),
            from_version: "1.0.0".to_owned(),
            target_version: "1.1.0".to_owned(),
            db_path: db_path.to_owned(),
            status: "pending".to_owned(),
        }
    }

    fn state() -> ServiceState {
        ServiceState {
            protocol: SERVICE_LAUNCHER_PROTOCOL,
            active_version: "1.0.0".to_owned(),
            update: Some(ServiceUpdateRecord::Pending(PendingServiceUpdate {
                id: "u1".to_owned(),
                from_version: "1.0.0".to_owned(),
                target_version: "1.1.0".to_owned(),
                db_path: "/tmp/state.sqlite".to_owned(),
                status: "pending".to_owned(),
            })),
        }
    }

    #[tokio::test]
    async fn write_and_read_service_state_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let state_path = service_state_path(&base);
        write_service_state(&state_path, &state()).await.unwrap();
        let loaded = read_service_state(&state_path).await.unwrap();
        assert_eq!(loaded, state());
        let text = std::fs::read_to_string(&state_path).unwrap();
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn adopts_legacy_state_without_rewriting() {
        let legacy = r#"{"protocol":2,"activeVersion":"1.2.3"}"#;
        let adopted = adopt_legacy_service_state(legacy).unwrap();
        assert_eq!(adopted.protocol, SERVICE_LAUNCHER_PROTOCOL);
        assert_eq!(adopted.active_version, "1.2.3");
        assert!(adopted.update.is_none());
        assert!(adopt_legacy_service_state(r#"{"protocol":3,"activeVersion":"1.2.3"}"#).is_none());
    }

    #[tokio::test]
    async fn read_service_state_rejects_invalid_document() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("service-state.json");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(
            read_service_state(&path.to_string_lossy())
                .await
                .unwrap_err(),
            "Service state is invalid or unsupported."
        );
    }

    #[tokio::test]
    async fn sqlite_lock_reports_running_while_held_and_run_again_after_release() {
        let root = tempfile::tempdir().unwrap();
        let lock_path = root.path().join("service-launcher.lock");
        let lock_path = lock_path.to_string_lossy().into_owned();
        assert!(!service_launcher_is_running(&lock_path).unwrap());
        let held = try_acquire_sqlite_lock(&lock_path, 0).unwrap().unwrap();
        assert!(service_launcher_is_running(&lock_path).unwrap());
        held.close();
        assert!(!service_launcher_is_running(&lock_path).unwrap());
    }

    #[tokio::test]
    async fn wait_for_exit_stops_on_cancel() {
        let root = tempfile::tempdir().unwrap();
        let lock_path = root.path().join("service-launcher.lock");
        let lock_path = lock_path.to_string_lossy().into_owned();
        let held = try_acquire_sqlite_lock(&lock_path, 0).unwrap().unwrap();
        let result = wait_for_service_launcher_exit(&lock_path, || true).await;
        assert_eq!(result.unwrap_err(), "aborted");
        held.close();
        wait_for_service_launcher_exit(&lock_path, || false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn restore_marker_is_created_once_and_detected() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let pending = pending("u4", "/tmp/state.sqlite");
        assert!(!database_restore_pending(&base, &pending).await.unwrap());
        let backup_dir = database_backup_dir(&base, "u4");
        tokio::fs::create_dir_all(&backup_dir).await.unwrap();
        mark_database_restore_pending(&backup_dir).await.unwrap();
        assert!(database_restore_pending(&base, &pending).await.unwrap());
    }

    #[tokio::test]
    async fn restore_database_backup_restores_files_and_removes_missing_ones() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        let userdata = super::super::join_path(&[&base, "userdata"]);
        std::fs::create_dir_all(&userdata).unwrap();
        let db_path = super::super::join_path(&[&userdata, "statev2.sqlite"]);
        std::fs::write(&db_path, "migrated").unwrap();
        std::fs::write(format!("{db_path}-wal"), "new-wal").unwrap();
        let backup_dir = database_backup_dir(&base, "u5");
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::write(database_backup_file(&backup_dir, ""), "original").unwrap();
        let pending = pending("u5", &db_path);
        restore_database_backup(&base, &pending).await.unwrap();
        assert_eq!(std::fs::read_to_string(&db_path).unwrap(), "original");
        assert!(!std::path::Path::new(&format!("{db_path}-wal")).exists());
        assert!(database_restore_pending(&base, &pending).await.unwrap());
        discard_database_backup(&base, "u5").await.unwrap();
        assert!(!std::path::Path::new(&backup_dir).exists());
    }

    #[tokio::test]
    async fn runtime_exists_requires_file_and_matching_sentinel() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_string_lossy().into_owned();
        assert!(!runtime_exists(&base, "1.0.0").await);
        let paths = super::super::runtime_paths(&base, "1.0.0");
        tokio::fs::create_dir_all(&paths.version_dir).await.unwrap();
        std::fs::write(&paths.entry_path, "").unwrap();
        std::fs::write(&paths.sentinel_path, "1.0.0\n").unwrap();
        assert!(runtime_exists(&base, "1.0.0").await);
        std::fs::write(&paths.sentinel_path, "9.9.9").unwrap();
        assert!(!runtime_exists(&base, "1.0.0").await);
    }

    #[test]
    fn terminal_update_maps_status_and_reason() {
        let pending = pending("u1", "/tmp/db");
        assert_eq!(
            terminal_update(&pending, "committed", None),
            ServiceUpdateRecord::Committed {
                id: "u1".to_owned(),
                from_version: "1.0.0".to_owned(),
                target_version: "1.1.0".to_owned(),
                status: "committed".to_owned(),
                reason: None,
            }
        );
        assert_eq!(
            terminal_update(&pending, "failed", Some("db-backup-failed")),
            ServiceUpdateRecord::Failed {
                id: "u1".to_owned(),
                from_version: "1.0.0".to_owned(),
                target_version: "1.1.0".to_owned(),
                status: "failed".to_owned(),
                reason: Some("db-backup-failed".to_owned()),
            }
        );
        assert_eq!(service_task_name("PC", "theo"), "ortres-PC-theo");
    }
}
