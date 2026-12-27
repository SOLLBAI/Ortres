#![allow(clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

#[test]
fn a_statement_that_fails_is_told_as_nodes_client_tells_it() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch("CREATE TABLE a (x TEXT UNIQUE NOT NULL); INSERT INTO a VALUES ('1')")
        .unwrap();
    let failed = |sql: &str| sql_defect(&connection.execute(sql, []).unwrap_err());
    let told = |reason: &str, message: &str, native: &str| {
        json!({
            "name": "effect/sql/SqlError",
            "message": message,
            "cause": {
                "name": format!("effect/sql/SqlError/{reason}"),
                "message": message,
                "cause": { "name": "Error", "message": native },
            },
        })
    };
    let execute = "Failed to execute statement";
    assert_eq!(
        failed("INSERT INTO a VALUES ('1')"),
        told("UniqueViolation", execute, "UNIQUE constraint failed: a.x")
    );
    assert_eq!(
        failed("INSERT INTO a VALUES (NULL)"),
        told(
            "ConstraintError",
            execute,
            "NOT NULL constraint failed: a.x"
        )
    );
    // The same failure as the orchestration crates keep it.
    let native = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
        None,
    );
    let kept = json!({ "_tag": "SqlError", "cause": sqlite_error_cause(&native) });
    assert_eq!(defect(&kept), sql_defect(&native));
    assert_eq!(
        defect(&kept)["cause"]["name"],
        "effect/sql/SqlError/ConnectionError"
    );
    let missing = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(1),
        Some("no such table: b".to_owned()),
    );
    assert_eq!(
        sql_defect(&missing),
        told(
            "UnknownError",
            "Failed to prepare statement",
            "no such table: b"
        )
    );
}

#[test]
fn a_process_error_has_the_message_of_its_class_and_none_of_its_other_fields() {
    let error = |tag: &str, more: Value| {
        let mut error = json!({
            "_tag": tag, "operation": "Op.run", "command": "az", "cwd": "/repo",
            "argumentCount": 3, "stderrLength": 9,
        });
        for (key, value) in more.as_object().unwrap() {
            error[key] = value.clone();
        }
        error
    };
    for (tag, more, message) in [
        (
            "VcsProcessMissingExitCodeError",
            json!({}),
            "VCS process completed without an exit code in Op.run: az (/repo)",
        ),
        (
            "VcsProcessTimeoutError",
            json!({ "timeoutMs": 30_000 }),
            "VCS process timed out in Op.run: az (/repo) after 30000ms",
        ),
        (
            "VcsProcessStdinWriteError",
            json!({ "stdinBytes": 7 }),
            "VCS process failed to write 7 bytes to stdin in Op.run: az (/repo)",
        ),
        (
            "VcsProcessOutputReadError",
            json!({ "stream": "stderr" }),
            "VCS process failed to read stderr in Op.run: az (/repo)",
        ),
        (
            "VcsProcessOutputLimitError",
            json!({ "stream": "stdout", "maxBytes": 5, "observedBytes": 6 }),
            "VCS process stdout produced 6 bytes in Op.run: az (/repo), exceeding the 5 byte limit",
        ),
        (
            "GitCommandError",
            json!({ "detail": "Rejected.", "reason": "authentication_failed", "cause": null }),
            "Git command failed in Op.run (/repo): Rejected. (authentication_failed)",
        ),
    ] {
        assert_eq!(
            defect(&error(tag, more)),
            json!({ "name": tag, "message": message })
        );
    }
}

#[test]
fn an_error_that_is_encoded_already_stays_as_it_is() {
    let error = Error::from(ErrorKind::PermissionDenied);
    let encoded = file_system_defect("makeDirectory", "/data", &error);
    assert_eq!(
        encoded,
        json!({
            "name": "PlatformError",
            "message": "PermissionDenied: FileSystem.makeDirectory (/data)",
            "cause": { "name": "Error", "message": error.to_string() },
        })
    );
    assert_eq!(defect(&encoded), encoded);
}
