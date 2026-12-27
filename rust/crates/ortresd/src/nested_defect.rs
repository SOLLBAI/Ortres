//! Errors as `Schema.Defect` sends them: the name, the message and the causes behind it, and none
//! of an error's other fields.

use std::io::{Error, ErrorKind};

use ortres_protocol::message::error_defect;
use ortres_store::errors::sqlite_error_cause;
use serde_json::Value;

pub fn caused_by(name: &str, message: &str, cause: Value) -> Value {
    let mut encoded = error_defect(name, message);
    encoded["cause"] = cause;
    encoded
}

/// An error kept as JSON, with its `_tag`, or as that JSON's text. One that is encoded already
/// stays as it is, and any other text is the message of an error whose name is lost.
pub fn defect(error: &Value) -> Value {
    if let Some(text) = error.as_str() {
        let parsed = serde_json::from_str::<Value>(text).ok();
        return match parsed.filter(Value::is_object) {
            Some(error) => defect(&error),
            None => error_defect("Error", text),
        };
    }
    let name = error["_tag"].as_str().or(error["name"].as_str());
    let name = name.unwrap_or("Error");
    let cause = error.get("cause").filter(|cause| !cause.is_null());
    if name == "SqlError"
        && let Some(cause) = cause
    {
        return sql_failure(cause);
    }
    let message = message(name, error);
    match cause {
        Some(cause) => caused_by(name, &message, defect(cause)),
        None => error_defect(name, &message),
    }
}

fn message(name: &str, error: &Value) -> String {
    if let Some(message) = error["message"].as_str() {
        return message.to_owned();
    }
    let field = |name: &str| error[name].as_str().unwrap_or_default();
    let place = format!(
        "{}: {} ({})",
        field("operation"),
        field("command"),
        field("cwd")
    );
    match name {
        "GitCommandError" => git_command_error_message(error),
        "VcsProcessSpawnError" => format!("VCS process failed to spawn in {place}"),
        "VcsProcessExitError" => format!(
            "VCS process failed in {place} exited with {} - {}",
            error["exitCode"],
            field("detail")
        ),
        "VcsProcessTimeoutError" => format!(
            "VCS process timed out in {place} after {}ms",
            error["timeoutMs"]
        ),
        "VcsProcessStdinWriteError" => format!(
            "VCS process failed to write {} bytes to stdin in {place}",
            error["stdinBytes"]
        ),
        "VcsProcessOutputReadError" => {
            format!("VCS process failed to read {} in {place}", field("stream"))
        }
        "VcsProcessOutputLimitError" => format!(
            "VCS process {} produced {} bytes in {place}, exceeding the {} byte limit",
            field("stream"),
            error["observedBytes"],
            error["maxBytes"]
        ),
        "VcsProcessMissingExitCodeError" => {
            format!("VCS process completed without an exit code in {place}")
        }
        // An error class without a message of its own, like `ForgejoCliError`, has an empty one.
        _ => String::new(),
    }
}

/// `error.message` of a `GitCommandError`.
pub fn git_command_error_message(error: &Value) -> String {
    let field = |name: &str| error[name].as_str().unwrap_or_default();
    let reason = (error["reason"].as_str()).map_or_else(String::new, |it| format!(" ({it})"));
    format!(
        "Git command failed in {} ({}): {}{reason}",
        field("operation"),
        field("cwd"),
        field("detail")
    )
}

/// The `SqlError` that `packages/shared/src/nodeSqliteClient.ts` makes of a failed statement.
pub fn sql_defect(error: &rusqlite::Error) -> Value {
    sql_failure(&sqlite_error_cause(error))
}

/// [`sql_defect`], of the native error as `sqlite_error_cause` writes it.
pub fn sql_failure(native: &Value) -> Value {
    const UNIQUE_CONSTRAINT: i64 = 2067;
    let code = native["errcode"].as_i64().unwrap_or_default();
    let reason = match code & 0xff {
        _ if code == UNIQUE_CONSTRAINT => "UniqueViolation",
        3 => "AuthorizationError",
        5 | 6 => "LockTimeoutError",
        14 => "ConnectionError",
        19 => "ConstraintError",
        23 => "AuthenticationError",
        _ => "UnknownError",
    };
    // SQLite's general error is a statement it cannot compile.
    let message = match code {
        1 => "Failed to prepare statement",
        _ => "Failed to execute statement",
    };
    let reason = format!("effect/sql/SqlError/{reason}");
    let reason = caused_by(&reason, message, defect(native));
    caused_by("effect/sql/SqlError", message, reason)
}

/// The `PlatformError` of a failed `FileSystem` call. Its innermost message is the system's, which
/// Node words differently.
pub fn file_system_defect(method: &str, path: &str, error: &Error) -> Value {
    let tag = match error.kind() {
        ErrorKind::NotFound => "NotFound",
        ErrorKind::PermissionDenied => "PermissionDenied",
        ErrorKind::AlreadyExists => "AlreadyExists",
        ErrorKind::IsADirectory | ErrorKind::NotADirectory => "BadResource",
        ErrorKind::ResourceBusy => "Busy",
        _ => "Unknown",
    };
    let message = format!("{tag}: FileSystem.{method} ({path})");
    let cause = error_defect("Error", &error.to_string());
    caused_by("PlatformError", &message, cause)
}

#[cfg(test)]
#[path = "nested_defect_tests.rs"]
mod tests;
