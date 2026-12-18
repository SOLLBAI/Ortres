#![allow(dead_code)]

//! Port of `packages/shared/src/nodeSqliteClient.ts` lines 641–1195.

use serde_json::Value;

use super::NOT_WAL;

/// `startFailure`: extracts the displayed reason and whether the failure is the permanent NOT WAL code.
pub fn start_failure(cause: Option<&Value>, error_message: &str) -> (String, bool) {
    let reason = cause
        .and_then(|cause| cause.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| error_message.to_string());
    let permanent = cause
        .and_then(|cause| cause.get("code"))
        .and_then(Value::as_str)
        == Some(NOT_WAL);
    (reason, permanent)
}

pub const CHECKPOINT_FRAMES: i64 = 1000;
pub const CHECKPOINT_IDLE_MS: i64 = 100;
// If checkpoints fall behind constant writes, the writer checkpoints itself, delaying writes only.
pub const WRITER_BACKSTOP_FRAMES: i64 = 10_000;

// Mirrored by CheckpointWorker in native/sqlite-worker, like workerSource.
pub const CHECKPOINT_WORKER_SOURCE: &str = r##"
const { parentPort, workerData } = require("node:worker_threads");
const { DatabaseSync } = require("node:sqlite");
let db;
let frames;
let passive;
let idle;
const check = (force) => {
  if (db === undefined) {
    db = new DatabaseSync(workerData.filename);
    db.exec("PRAGMA busy_timeout = 5000;");
    // macOS requires F_FULLFSYNC to flush the drive cache.
    db.exec("PRAGMA checkpoint_fullfsync = ON;");
    frames = db.prepare("PRAGMA wal_checkpoint(NOOP)");
    passive = db.prepare("PRAGMA wal_checkpoint(PASSIVE)");
  }
  const before = frames.get();
  let state = before;
  if (state.log - state.checkpointed >= workerData.frames || (force && state.log > state.checkpointed)) {
    passive.get();
    state = frames.get();
  }
  // The WAL restarts only once every frame is checkpointed, so catch up when writes pause.
  // A reader pinning the WAL stops progress; the next write retries instead of a timer loop.
  const progressed = !force || state.checkpointed > before.checkpointed;
  if (state.log > state.checkpointed && progressed) {
    idle = setTimeout(() => run(true), workerData.idleMs);
  }
  parentPort.postMessage({ type: "checked", log: state.log, checkpointed: state.checkpointed });
};
const run = (force) => {
  clearTimeout(idle);
  try {
    check(force);
  } catch (error) {
    parentPort.postMessage({ type: "failed", message: String(error && error.message ? error.message : error) });
  }
};
parentPort.on("message", () => run(false));
"##;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checkpoint_constants_match_the_ts() {
        assert_eq!(CHECKPOINT_FRAMES, 1000);
        assert_eq!(CHECKPOINT_IDLE_MS, 100);
        assert_eq!(WRITER_BACKSTOP_FRAMES, 10_000);
    }

    #[test]
    fn start_failure_uses_the_cause_message_and_detects_permanent_not_wal() {
        assert_eq!(
            start_failure(
                Some(
                    &json!({"message": "database uses journal_mode delete, not wal", "code": "ERR_SQLITE_NOT_WAL"})
                ),
                "Failed to open database"
            ),
            (
                "database uses journal_mode delete, not wal".to_string(),
                true
            )
        );
        assert_eq!(
            start_failure(
                Some(&json!({"message": "some error", "code": "OTHER"})),
                "Failed to open database"
            ),
            ("some error".to_string(), false)
        );
        assert_eq!(
            start_failure(
                Some(&json!({"code": "ERR_SQLITE_NOT_WAL"})),
                "Failed to open database"
            ),
            ("Failed to open database".to_string(), true)
        );
        assert_eq!(
            start_failure(
                Some(&json!("not an error object")),
                "Failed to open database"
            ),
            ("Failed to open database".to_string(), false)
        );
        assert_eq!(
            start_failure(None, "Failed to open database"),
            ("Failed to open database".to_string(), false)
        );
    }

    #[test]
    fn checkpoint_worker_source_embeds_the_inlined_script() {
        assert_eq!(CHECKPOINT_WORKER_SOURCE.len(), 1476);
        assert!(CHECKPOINT_WORKER_SOURCE.starts_with(
            "\nconst { parentPort, workerData } = require(\"node:worker_threads\");\n"
        ));
        assert!(CHECKPOINT_WORKER_SOURCE.ends_with("\"message\", () => run(false));\n"));
        assert!(CHECKPOINT_WORKER_SOURCE.contains("PRAGMA checkpoint_fullfsync = ON;"));
        assert!(CHECKPOINT_WORKER_SOURCE.contains("parentPort.postMessage({ type: \"checked\""));
    }
}
