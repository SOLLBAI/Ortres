#![allow(dead_code)]

//! Port of `packages/shared/src/nodeSqliteClient.ts` lines 1–314.

pub mod start_failure;
pub mod worker_request;

use std::collections::HashMap;

use serde_json::Value;

pub const ATTR_DB_SYSTEM_NAME: &str = "db.system.name";

#[derive(Debug, Clone, PartialEq)]
pub struct SqliteClientConfig {
    pub filename: String,
    pub readonly: Option<bool>,
    pub span_attributes: Option<HashMap<String, Value>>,
    /// Ignored for in-memory databases, which cannot share a second connection.
    pub reader_worker: Option<bool>,
    /// Runs the writer and WAL checkpoints off the event loop. Ignored for in-memory databases.
    pub writer_worker: Option<bool>,
}

/// `ReadOnly` Context.Reference marker (value is the caller's restore policy in Effect).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOnly;

/// `Acquired`: which connection was acquired and how long the lock wait took.
#[derive(Debug, Clone, PartialEq)]
pub struct Acquired {
    pub connection: String,
    pub lock_wait_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionOwner {
    pub fiber_id: f64,
    pub name: String,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
}

/// `TransactionAcquire` Context.Reference marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionAcquire;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedNodeSqliteVersionError {
    pub node_version: String,
    pub requirement: String,
}

impl UnsupportedNodeSqliteVersionError {
    pub fn message(&self) -> String {
        format!(
            "Node.js {} is missing required node:sqlite APIs. Upgrade to {}.",
            self.node_version, self.requirement
        )
    }
}

impl std::fmt::Display for UnsupportedNodeSqliteVersionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for UnsupportedNodeSqliteVersionError {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnsupportedNodeSqliteOperationError;

impl UnsupportedNodeSqliteOperationError {
    pub fn message(&self) -> String {
        "Node SQLite does not support executeStream.".to_string()
    }
}

impl std::fmt::Display for UnsupportedNodeSqliteOperationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for UnsupportedNodeSqliteOperationError {}

/// `checkNodeSqliteCompat`. `node_version` is `process.versions.node`.
pub fn check_node_sqlite_compat(
    node_version: &str,
) -> Result<(), UnsupportedNodeSqliteVersionError> {
    let mut parts = node_version.split('.');
    let numeric = |part: Option<&str>| -> Option<f64> {
        let part = part?;
        match part.parse::<f64>() {
            Ok(value) => Some(value),
            Err(_) => Some(f64::NAN),
        }
    };
    let major = numeric(parts.next()).unwrap_or(0.0);
    let minor = numeric(parts.next()).unwrap_or(0.0);
    let supported =
        (major == 22.0 && minor >= 16.0) || (major == 23.0 && minor >= 11.0) || major >= 24.0;
    if !supported {
        return Err(UnsupportedNodeSqliteVersionError {
            node_version: node_version.to_string(),
            requirement: "Node.js >=22.16, >=23.11, or >=24".to_string(),
        });
    }
    Ok(())
}

// SQLite retains text/blob bindings until rebind or finalization; node:sqlite cannot clear them.
pub const LARGE_BINDING_SIZE: usize = 64 * 1024;

/// `isBlob`. JSON values cannot carry ArrayBuffer views/buffers, so they are never blobs here.
pub fn is_blob(_value: &Value) -> bool {
    false
}

/// `bindingSize`: JS string length in UTF-16 code units; blobs are absent from JSON values.
pub fn binding_size(value: &Value) -> usize {
    match value {
        Value::String(text) => text.encode_utf16().count(),
        _ => 0,
    }
}

/// `hasLargeBinding`.
pub fn has_large_binding(params: &[Value]) -> bool {
    let mut size = 0usize;
    for param in params {
        match param {
            Value::Object(map) => {
                for property in map.values() {
                    size = size.saturating_add(binding_size(property));
                }
            }
            Value::Array(values) => {
                for property in values {
                    size = size.saturating_add(binding_size(property));
                }
            }
            other => {
                size = size.saturating_add(binding_size(other));
            }
        }
    }
    size > LARGE_BINDING_SIZE
}

// A reader refuses a database outside WAL mode with this code; retrying cannot change that.
pub const NOT_WAL: &str = "ERR_SQLITE_NOT_WAL";

// Inline worker source also runs in bundles and single-executable builds without module files.
// native/sqlite-worker answers the same messages on a native thread: change both together;
// nativeSqliteWorker.test.ts replays the same requests through each and compares the replies.
pub const WORKER_SOURCE: &str = r##"
const { parentPort, workerData } = require("node:worker_threads");
const { DatabaseSync } = require("node:sqlite");
const describe = (error) => ({
  message: String(error && error.message ? error.message : error),
  code: error && error.code,
  errcode: error && error.errcode,
  errstr: error && error.errstr,
});
let db;
try {
  // A read-only open cannot be undone by SQL, unlike PRAGMA query_only.
  const next = new DatabaseSync(workerData.filename, {
    readOnly: workerData.readOnly,
    allowExtension: workerData.allowExtension,
  });
  next.exec("PRAGMA busy_timeout = 5000; PRAGMA temp_store = MEMORY; PRAGMA cache_size = -32000; PRAGMA mmap_size = 268435456;");
  // Reads the header, so a file that is not a database fails here rather than on first use.
  const mode = String(next.prepare("PRAGMA journal_mode").get().journal_mode).toLowerCase();
  // Without WAL a reader's shared lock blocks the writer's commits, so refuse.
  if (workerData.requireWal && mode !== "wal") {
    throw Object.assign(new Error("database uses journal_mode " + mode + ", not wal"), { code: "ERR_SQLITE_NOT_WAL" });
  }
  db = next;
  parentPort.postMessage({ type: "ready" });
} catch (error) {
  parentPort.postMessage({ type: "unavailable", ...describe(error) });
}
const statements = new Map();
const prepare = (sql, cached) => {
  if (!cached) return db.prepare(sql);
  let statement = statements.get(sql);
  if (statement === undefined) {
    statement = db.prepare(sql);
    if (statements.size >= workerData.prepareCacheSize) statements.delete(statements.keys().next().value);
  } else {
    statements.delete(sql);
  }
  statements.set(sql, statement);
  return statement;
};
parentPort.on("message", (request) => {
  if (request.type === "close") {
    // Closing lets SQLite checkpoint and remove the WAL, which terminating would skip.
    try {
      if (db !== undefined) db.close();
    } catch {}
    parentPort.close();
    return;
  }
  const { id, sql, params, cached, values, raw, safeIntegers, received, savepoints } = request;
  let operation = "open";
  let iterator;
  try {
    if (db === undefined) throw new Error("database connection is unavailable");
    operation = "execute";
    for (const savepoint of savepoints) db.exec(savepoint);
    operation = "prepare";
    const statement = prepare(sql, cached);
    operation = "execute";
    statement.setReadBigInts(safeIntegers);
    if (statement.columns().length > 0) {
      statement.setReturnArrays(values);
      let rows = [];
      let bytes = 0;
      let pendingBatch = false;
      iterator = statement.iterate(...params);
      for (const row of iterator) {
        let rowBytes = 0;
        for (const key in row) {
          const value = row[key];
          rowBytes += typeof value === "string" ? value.length * 2
            : ArrayBuffer.isView(value) ? value.byteLength : 8;
        }
        if (rows.length > 0 && (rows.length >= 16384 || bytes + rowBytes > 8 * 1024 * 1024)) {
          // Build the next batch during receipt, but allow only one unacknowledged message.
          if (pendingBatch) Atomics.wait(received, 0, 0);
          Atomics.store(received, 0, 0);
          parentPort.postMessage({ id, rows, more: true });
          rows = [];
          bytes = 0;
          pendingBatch = true;
        }
        rows.push(row);
        bytes += rowBytes;
      }
      if (pendingBatch) Atomics.wait(received, 0, 0);
      parentPort.postMessage({ id, rows });
    } else {
      // A discarded result is read as BigInt: see the same line in the in-process client.
      if (!raw) statement.setReadBigInts(true);
      const result = statement.run(...params);
      parentPort.postMessage({ id, rows: raw ? result : [] });
    }
  } catch (error) {
    // A step that throws leaves its statement active; an active write blocks every later COMMIT.
    try {
      iterator?.return();
    } catch {}
    // A failed iterator can report its previous SQLite error when the statement is reused.
    statements.delete(sql);
    parentPort.postMessage({ id, error: { operation, ...describe(error) } });
  }
});
"##;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn constants_match_the_ts() {
        assert_eq!(ATTR_DB_SYSTEM_NAME, "db.system.name");
        assert_eq!(LARGE_BINDING_SIZE, 64 * 1024);
        assert_eq!(NOT_WAL, "ERR_SQLITE_NOT_WAL");
    }

    #[test]
    fn error_messages_match_the_ts() {
        let error = UnsupportedNodeSqliteVersionError {
            node_version: "20.11.0".to_string(),
            requirement: "Node.js >=22.16, >=23.11, or >=24".to_string(),
        };
        assert_eq!(
            error.message(),
            "Node.js 20.11.0 is missing required node:sqlite APIs. Upgrade to Node.js >=22.16, >=23.11, or >=24."
        );
        assert_eq!(error.to_string(), error.message());
        assert_eq!(
            UnsupportedNodeSqliteOperationError.message(),
            "Node SQLite does not support executeStream."
        );
    }

    #[test]
    fn node_sqlite_version_compatibility_boundaries() {
        for version in [
            "22.16.0", "22.17.1", "23.11.0", "23.12.0", "24.0.0", "25.1.0",
        ] {
            assert!(check_node_sqlite_compat(version).is_ok(), "{version}");
        }
        for version in [
            "22.15.9", "23.10.9", "21.99.0", "20.11.0", "22", "23.0", "24x.0.0", "abc",
        ] {
            let error = check_node_sqlite_compat(version).expect_err(version);
            assert_eq!(error.node_version, version);
            assert_eq!(error.requirement, "Node.js >=22.16, >=23.11, or >=24");
        }
    }

    #[test]
    fn binding_sizes_and_large_binding_detection() {
        assert_eq!(binding_size(&json!("abc")), 3);
        assert_eq!(binding_size(&json!("😀")), 2);
        assert_eq!(binding_size(&json!(42)), 0);
        assert!(!is_blob(&json!("abc")));

        assert!(!has_large_binding(&[json!("x".repeat(LARGE_BINDING_SIZE))]));
        assert!(has_large_binding(&[json!(
            "x".repeat(LARGE_BINDING_SIZE + 1)
        )]));
        assert!(has_large_binding(&[
            json!({ "text": "x".repeat(LARGE_BINDING_SIZE + 1) })
        ]));
        assert!(has_large_binding(&[json!([
            "x".repeat(LARGE_BINDING_SIZE + 1)
        ])]));
        assert!(!has_large_binding(&[json!(null), json!({"n": 1})]));
    }

    #[test]
    fn worker_source_embeds_the_inlined_script() {
        assert_eq!(WORKER_SOURCE.len(), 4107);
        assert!(WORKER_SOURCE.starts_with(
            "\nconst { parentPort, workerData } = require(\"node:worker_threads\");\n"
        ));
        assert!(WORKER_SOURCE.ends_with("});\n"));
        assert!(WORKER_SOURCE.contains("code: \"ERR_SQLITE_NOT_WAL\""));
        assert!(!WORKER_SOURCE.contains("${JSON.stringify"));
    }
}
