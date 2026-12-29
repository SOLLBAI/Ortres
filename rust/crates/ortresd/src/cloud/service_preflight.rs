#![allow(dead_code)]

//! Port of `apps/server/src/cloud/servicePreflight.ts`, with the two helpers it reads from
//! `apps/server/src/persistence/databaseMigrationHead.ts`.
//!
//! `version` is always passed in: TS falls back to `apps/server/package.json`'s version, which
//! this crate does not carry.

use std::path::Path;

use ortres_shared::js_text::js_trim;
use ortres_store::migrations::{LATEST_MIGRATION_ID, skipped_v2_migrations};
use ortres_store::reconcile_v2_preview_migration::{MigrationRow, reconciled_v2_preview_history};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

use super::pinned_runtime::{
    PinnedRuntimeError, PinnedRuntimeInstallError, PinnedRuntimePaths,
    PinnedRuntimePreflightBlockedError, PinnedRuntimeRunner, pinned_runtime_command,
};
use super::service_protocol::{SERVICE_LAUNCHER_PROTOCOL, is_supported_launcher_protocol};
use crate::process_runner::ProcessRunInput;
use crate::without_node;

// A staged runtime's cold start can take over a minute on a loaded, swapping host.
const PREFLIGHT_TIMEOUT: &str = "3 minutes";
const ALONE_TIMEOUT: &str = "30 seconds";

pub const BUILD_MIGRATION_HEAD: i64 = LATEST_MIGRATION_ID;

fn read_recorded_migrations(db: &Connection) -> rusqlite::Result<Vec<MigrationRow>> {
    let has_table = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'effect_sql_migrations'",
            [],
            |_| Ok(()),
        )
        .optional()?;
    if has_table.is_none() {
        return Ok(Vec::new());
    }
    db.prepare("SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id")?
        .query_map([], |row| {
            Ok(MigrationRow {
                id: row.get(0)?,
                name: match row.get_ref(1)? {
                    ValueRef::Null => "null".to_string(),
                    ValueRef::Integer(value) => value.to_string(),
                    _ => row.get(1)?,
                },
            })
        })?
        .collect()
}

/// Migrations the database records, read-only. A missing or new database records none; one that
/// exists but cannot be read is `None`, since its history is unknown.
pub fn recorded_migrations(database_path: &str) -> Option<Vec<MigrationRow>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match Connection::open_with_flags(database_path, flags) {
        Ok(db) => read_recorded_migrations(&db).ok(),
        Err(_) => (!Path::new(database_path).exists()).then(Vec::new),
    }
}

/// Highest migration the database holds once this build's startup migrations have run. A newer
/// build may have recorded more than this build knows. `None` when the database is unreadable.
pub fn database_migration_head(database_path: &str) -> Option<i64> {
    let recorded = recorded_migrations(database_path)?;
    Some(
        recorded
            .iter()
            .map(|row| row.id)
            .fold(BUILD_MIGRATION_HEAD, i64::max),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ServicePreflightResult {
    Ready {
        version: String,
        /// The launcher protocol the server named; it accepts no other in reply.
        #[serde(rename = "launcherProtocol")]
        launcher_protocol: u32,
    },
    Blocked {
        version: String,
        reason: String,
    },
}

pub fn run_service_preflight(
    database_path: &str,
    launcher_protocol: u32,
    version: &str,
) -> ServicePreflightResult {
    let blocked = |reason: String| ServicePreflightResult::Blocked {
        version: version.to_string(),
        reason,
    };
    if !is_supported_launcher_protocol(launcher_protocol) {
        // A stale `t3` earlier on PATH (an old npm/nvm global) makes `t3 service install`
        // reinstall itself and report success, so name the exact install and the path check.
        return blocked([
            format!("The installed service launcher speaks protocol {launcher_protocol}, but t3@{version} requires protocol {SERVICE_LAUNCHER_PROTOCOL}."),
            format!("On the server machine, install this exact CLI: `curl -fsSL https://raw.githubusercontent.com/SOLLBAI/Ortres/main/scripts/install.sh | ORTRES_VERSION={version} sh`."),
            format!("Check that `t3 --version` prints {version} and that `which -a t3` lists no older t3 (such as an npm or nvm install) first, then run `~/.local/bin/t3 service install` (the installer's default path)."),
            "Updating the desktop app does not update this CLI, and `t3 service update` only repairs the service with whichever CLI runs it.".to_string(),
        ].join(" "));
    }

    let Some(recorded) = recorded_migrations(database_path) else {
        return blocked(format!(
            "Could not read this database to confirm t3@{version} supports it."
        ));
    };
    let newer: Vec<String> = recorded
        .iter()
        .filter(|row| row.id > BUILD_MIGRATION_HEAD)
        .map(|row| format!("{}_{}", row.id, row.name))
        .collect();
    if !newer.is_empty() {
        return blocked(format!(
            "This database has migrations that t3@{version} does not know: {}. A newer build wrote them, and running t3@{version} on this database is not safe. Stay on the newer release, or wait for a release that includes these migrations.",
            newer.join(", ")
        ));
    }

    // Startup reconciles V2 preview ids before it checks the history, so check what it will see.
    let incompatible = match reconciled_v2_preview_history(&recorded) {
        None => vec!["an unexpected V2 preview history".to_string()],
        Some(reconciled) => skipped_v2_migrations(&reconciled, None),
    };
    if !incompatible.is_empty() {
        return blocked(format!(
            "This database has incompatible migration history: {}. Start the build that wrote it, or report this migration history so an upgrade path can be added.",
            incompatible.join(", ")
        ));
    }

    ServicePreflightResult::Ready {
        version: version.to_string(),
        launcher_protocol,
    }
}

fn decode_service_preflight_result(
    value: &Value,
    launcher_protocol: u32,
) -> Option<ServicePreflightResult> {
    let record = value.as_object()?;
    let status = record.get("status")?.as_str()?;
    let version = record.get("version")?.as_str()?.to_string();
    match status {
        "ready"
            if record.get("launcherProtocol").and_then(Value::as_f64)
                == Some(f64::from(launcher_protocol)) =>
        {
            Some(ServicePreflightResult::Ready {
                version,
                launcher_protocol,
            })
        }
        "blocked" => Some(ServicePreflightResult::Blocked {
            version,
            reason: record.get("reason")?.as_str()?.to_string(),
        }),
        _ => None,
    }
}

/// Asks a staged runtime whether it can run on this database under this launcher protocol.
pub async fn run_staged_service_preflight(
    runner: &PinnedRuntimeRunner,
    runtime: &PinnedRuntimePaths,
    target_version: &str,
    database_path: &str,
    launcher_protocol: u32,
) -> Result<(), PinnedRuntimeError> {
    let step = "running the staged service preflight";
    let (command, mut args) = pinned_runtime_command(runtime);
    args.extend([
        "__service-preflight".to_string(),
        "--database-path".to_string(),
        database_path.to_string(),
        "--launcher-protocol".to_string(),
        launcher_protocol.to_string(),
    ]);
    let result = runner
        .run(ProcessRunInput {
            command,
            args,
            cwd: None,
            spawn_cwd: None,
            timeout: Some(PREFLIGHT_TIMEOUT.to_string()),
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        })
        .await
        .map_err(|_| PinnedRuntimeInstallError::new(step))?;
    if result.code != Some(0) {
        // `Number(null)` is 0.
        let mut error = PinnedRuntimeInstallError::with_exit_code(step, result.code.unwrap_or(0));
        error.stdout_length = Some(result.stdout.encode_utf16().count());
        error.stderr_length = Some(result.stderr.encode_utf16().count());
        return Err(error.into());
    }
    let parsed: Value = serde_json::from_str(js_trim(&result.stdout))
        .map_err(|_| PinnedRuntimeInstallError::new("decoding the staged service preflight"))?;
    match decode_service_preflight_result(&parsed, launcher_protocol) {
        Some(ServicePreflightResult::Ready { version, .. }) if version == target_version => Ok(()),
        Some(ServicePreflightResult::Blocked { version, reason }) if version == target_version => {
            Err(PinnedRuntimePreflightBlockedError { version, reason }.into())
        }
        _ => Err(PinnedRuntimeInstallError::new("verifying the staged service preflight").into()),
    }
}

/// Whether the runtime does what only a program without Node does. Node refuses the first word.
pub async fn check_runs_alone(
    runner: &PinnedRuntimeRunner,
    runtime: &PinnedRuntimePaths,
    version: &str,
) -> Result<(), PinnedRuntimeError> {
    let args = [
        without_node::ARGUMENT,
        "__ssh-helper",
        "update-remaining",
        &runtime.sentinel_path,
    ];
    let ran = runner
        .run(ProcessRunInput {
            command: runtime.entry_path.clone(),
            args: args.map(str::to_owned).to_vec(),
            cwd: None,
            spawn_cwd: None,
            timeout: Some(ALONE_TIMEOUT.to_owned()),
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        })
        .await;
    if ran.is_ok_and(|output| output.code == Some(0)) {
        return Ok(());
    }
    Err(PinnedRuntimePreflightBlockedError {
        version: version.to_owned(),
        reason: format!(
            "t3@{version} still needs Node, so this t3 did not switch to it. Nothing was changed."
        ),
    }
    .into())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ortres_store::migrations::MIGRATION_MANIFEST;
    use serde_json::json;

    use super::*;
    use crate::process_runner::ProcessRunOutput;

    fn missing() -> String {
        std::env::temp_dir()
            .join("ortres-preflight-missing/state.sqlite")
            .to_string_lossy()
            .into_owned()
    }

    fn reason(result: ServicePreflightResult) -> String {
        match result {
            ServicePreflightResult::Blocked { reason, .. } => reason,
            ServicePreflightResult::Ready { .. } => panic!("expected a blocked preflight"),
        }
    }

    // regression: #13239 a stale CLI shadowing the updated one kept "updating" to itself
    #[test]
    fn blocks_legacy_launcher_protocol_1_with_exact_recovery_steps() {
        let reason = reason(run_service_preflight(&missing(), 1, "9.8.7"));
        for part in [
            "speaks protocol 1,",
            "requires protocol 4.",
            "curl -fsSL https://raw.githubusercontent.com/SOLLBAI/Ortres/main/scripts/install.sh | ORTRES_VERSION=9.8.7 sh",
            "~/.local/bin/t3 service install",
            "t3 --version",
            "which -a t3",
        ] {
            assert!(reason.contains(part), "{reason}");
        }
    }

    // regression: #34502 every installed launcher was protocol 3, so protocol 4 blocked every remote update
    #[test]
    fn is_ready_under_each_supported_launcher_protocol_and_reports_it_back() {
        for launcher_protocol in [3, SERVICE_LAUNCHER_PROTOCOL] {
            let result = run_service_preflight(&missing(), launcher_protocol, "9.8.7");
            assert_eq!(
                serde_json::to_value(result).unwrap(),
                json!({ "status": "ready", "version": "9.8.7", "launcherProtocol": launcher_protocol })
            );
        }
    }

    fn create(path: &str) -> Connection {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "CREATE TABLE effect_sql_migrations (migration_id INTEGER PRIMARY KEY, name TEXT)",
        )
        .unwrap();
        db
    }

    fn insert(db: &Connection, id: i64, name: &str) {
        db.execute(
            "INSERT INTO effect_sql_migrations VALUES (?, ?)",
            (id, name),
        )
        .unwrap();
    }

    #[test]
    fn blocks_a_database_that_a_newer_build_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        let database_path = path("state.sqlite");
        let db = create(&database_path);
        for (id, name) in MIGRATION_MANIFEST {
            insert(&db, *id, name);
        }
        let preflight =
            |path: &str| run_service_preflight(path, SERVICE_LAUNCHER_PROTOCOL, "9.8.7");
        let is_ready = |path: &str| matches!(preflight(path), ServicePreflightResult::Ready { .. });

        assert!(is_ready(&database_path));
        assert_eq!(
            database_migration_head(&database_path),
            Some(BUILD_MIGRATION_HEAD)
        );

        let rename = |name: &str| {
            db.execute(
                "UPDATE effect_sql_migrations SET name = ? WHERE migration_id = ?",
                (name, BUILD_MIGRATION_HEAD),
            )
            .unwrap();
        };
        rename("ForkMigration");
        assert!(reason(preflight(&database_path)).contains("ForkMigration"));
        rename(MIGRATION_MANIFEST.last().unwrap().1);

        // Startup reconciles this V2 preview history, so it must not block an update.
        let preview = path("preview.sqlite");
        let preview_db = create(&preview);
        for (id, name) in MIGRATION_MANIFEST.iter().filter(|(id, _)| *id < 53) {
            insert(&preview_db, *id, name);
        }
        insert(&preview_db, 53, "PullRequestFilesViewed");
        insert(&preview_db, 54, "OrchestrationV2");
        insert(&preview_db, 55, "RemoveRedundantProjectionIndexes");
        drop(preview_db);
        assert!(is_ready(&preview));

        let newer_id = BUILD_MIGRATION_HEAD + 1;
        insert(&db, newer_id, "FromNightly");
        drop(db);
        assert!(reason(preflight(&database_path)).contains(&format!("{newer_id}_FromNightly")));
        // Servers report this head, so clients see a database a newer build migrated.
        assert_eq!(database_migration_head(&database_path), Some(newer_id));

        // A database that exists but cannot be read has an unknown history, so it blocks.
        let unreadable = path("unreadable.sqlite");
        std::fs::write(&unreadable, "not a database").unwrap();
        assert_eq!(database_migration_head(&unreadable), None);
        assert!(!is_ready(&unreadable));
        // A missing database is a fresh install.
        assert_eq!(
            database_migration_head(&path("missing.sqlite")),
            Some(BUILD_MIGRATION_HEAD)
        );
    }

    type Calls = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    async fn staged(code: Option<i32>, stdout: &str) -> Result<(), PinnedRuntimeError> {
        let calls: Calls = Arc::default();
        let sink = Arc::clone(&calls);
        let stdout = stdout.to_string();
        let runner = PinnedRuntimeRunner::new(move |input: ProcessRunInput| {
            assert_eq!(input.timeout.as_deref(), Some("3 minutes"));
            sink.lock().unwrap().push((input.command, input.args));
            let stdout = stdout.clone();
            Box::pin(async move {
                Ok(ProcessRunOutput {
                    stdout,
                    stderr: "é".to_string(),
                    code,
                    timed_out: false,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: false,
                    stderr_invalid_utf8: false,
                })
            })
        });
        let runtime = PinnedRuntimePaths {
            version_dir: "/v".into(),
            entry_path: "/v/t3".into(),
            sentinel_path: "/v/.install-complete".into(),
        };
        let result = run_staged_service_preflight(&runner, &runtime, "2.0.0", "/db", 3).await;
        assert_eq!(
            *calls.lock().unwrap(),
            [(
                "/v/t3".to_string(),
                [
                    "__service-preflight",
                    "--database-path",
                    "/db",
                    "--launcher-protocol",
                    "3"
                ]
                .map(str::to_string)
                .to_vec()
            )]
        );
        result
    }

    #[tokio::test]
    async fn a_staged_runtime_must_answer_for_its_own_version_and_protocol() {
        let ready = r#"{"status":"ready","version":"2.0.0","launcherProtocol":3}"#;
        assert!(staged(Some(0), &format!("{ready}\n")).await.is_ok());

        for (code, stdout, message) in [
            (
                Some(7),
                "",
                "Pinned runtime install failed while running the staged service preflight (exit code 7).",
            ),
            (
                Some(0),
                "warning",
                "Pinned runtime install failed while decoding the staged service preflight.",
            ),
            (
                Some(0),
                r#"{"status":"ready","version":"2.0.0","launcherProtocol":4}"#,
                "Pinned runtime install failed while verifying the staged service preflight.",
            ),
            (
                Some(0),
                r#"{"status":"blocked","version":"1.0.0","reason":"no"}"#,
                "Pinned runtime install failed while verifying the staged service preflight.",
            ),
            (
                Some(0),
                r#"{"status":"blocked","version":"2.0.0","reason":"no"}"#,
                "no",
            ),
        ] {
            let error = staged(code, stdout).await.unwrap_err();
            assert_eq!(error.to_string(), message);
        }
    }
}
