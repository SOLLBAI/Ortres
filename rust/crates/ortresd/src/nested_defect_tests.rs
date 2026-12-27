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
    let error = Error::from(ErrorKind::NotFound);
    let encoded = file_system_defect("makeDirectory", "/data", &error);
    assert_eq!(
        encoded,
        json!({
            "name": "PlatformError",
            "message": "NotFound: FileSystem.makeDirectory (/data)",
            "cause": {
                "name": "Error",
                "message": "ENOENT: no such file or directory, mkdir '/data'",
            },
        })
    );
    assert_eq!(defect(&encoded), encoded);
}

// Recorded from Node 26 on macOS.
#[test]
fn a_file_system_error_is_worded_as_node_words_it() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().to_str().unwrap();
    let (file, gone) = (format!("{root}/file"), format!("{root}/gone"));
    std::fs::write(&file, "").unwrap();
    let told = |defect: Value| {
        let text = |value: &Value| value["message"].as_str().unwrap().replace(root, "<root>");
        [text(&defect), text(&defect["cause"])]
    };
    let error = std::fs::read_dir(&gone).unwrap_err();
    assert_eq!(
        told(file_system_defect("readDirectory", &gone, &error)),
        [
            "NotFound: FileSystem.readDirectory (<root>/gone)",
            "ENOENT: no such file or directory, scandir '<root>/gone'",
        ]
    );
    let error = std::fs::read_dir(&file).unwrap_err();
    assert_eq!(
        told(file_system_defect("readDirectory", &file, &error)),
        [
            "BadResource: FileSystem.readDirectory (<root>/file)",
            "ENOTDIR: not a directory, scandir '<root>/file'",
        ]
    );
    let error = std::fs::create_dir_all(&file).unwrap_err();
    assert_eq!(
        told(file_system_defect("makeDirectory", &file, &error)),
        [
            "AlreadyExists: FileSystem.makeDirectory (<root>/file)",
            "EEXIST: file already exists, mkdir '<root>/file'",
        ]
    );
    let refused = Error::from_raw_os_error(if cfg!(windows) { 1314 } else { 1 });
    assert_eq!(
        told(symlink_defect(&file, &gone, &refused)),
        [
            "PermissionDenied: FileSystem.symlink (<root>/file)",
            "EPERM: operation not permitted, symlink '<root>/file' -> '<root>/gone'",
        ]
    );
    // The system's own words where libuv's are not known here.
    let other = Error::other("odd");
    assert_eq!(
        told(file_system_defect("stat", &file, &other)),
        [
            "Unknown: FileSystem.stat (<root>/file)",
            "odd, stat '<root>/file'"
        ]
    );
}

#[cfg(unix)]
#[test]
fn a_folder_nobody_may_read_is_denied_access() {
    use std::os::unix::fs::PermissionsExt;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_str().unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o000)).unwrap();
    let error = std::fs::read_dir(path).unwrap_err();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o700)).unwrap();
    assert_eq!(
        file_system_defect("readDirectory", path, &error)["cause"]["message"],
        format!("EACCES: permission denied, scandir '{path}'")
    );
}
