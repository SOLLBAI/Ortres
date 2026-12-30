//! Errors as `Schema.Defect` sends them: the name, the message and the causes behind it, and none
//! of an error's other fields.

use std::io::{Error, ErrorKind};

use ortres_forge::vcs_process;
use ortres_protocol::message::error_defect;
use ortres_store::errors::sqlite_error_cause;
use serde_json::{Value, json};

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
    if let Some(answered) = agent_answer(error) {
        return caused_by(name, &message, answered);
    }
    match cause {
        Some(cause) => caused_by(name, &message, defect(cause)),
        None => error_defect(name, &message),
    }
}

/// The JSON-RPC error behind an `AcpRequestError`, which keeps its text as the cause. It is no
/// `Error`, so Node sends it as it came.
fn agent_answer(error: &Value) -> Option<Value> {
    let answered = error["_tag"] == "AcpRequestError"
        && error["operation"] == "receive-response"
        && error["message"].is_string()
        && error["cause"] == error["message"];
    answered.then(|| {
        let mut answer = json!({ "code": error["code"], "message": error["message"] });
        if let Some(data) = error.get("data") {
            answer["data"] = data.clone();
        }
        answer
    })
}

fn message(name: &str, error: &Value) -> String {
    if let Some(message) = error["message"].as_str() {
        return message.to_owned();
    }
    let field = |name: &str| error[name].as_str().unwrap_or_default();
    match name {
        "GitCommandError" => return git_command_error_message(error),
        "EventStoreAppendEventsError" => {
            return format!(
                "Failed to append {} agent orchestration event(s).",
                error["eventCount"]
            );
        }
        "PersistenceDecodeError" => {
            return format!("Decode error in {}: {}", field("operation"), field("issue"));
        }
        _ => {}
    }
    // An error class without a message of its own, like `ForgejoCliError`, has an empty one.
    vcs_process::error_message(name, error).unwrap_or_default()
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

fn kind(error: &Error) -> ErrorKind {
    /// Windows makes no link for a user without the right to; Rust has no kind for it.
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    if cfg!(windows) && error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) {
        ErrorKind::PermissionDenied
    } else {
        error.kind()
    }
}

/// A failure as libuv words it, or in the system's own words.
pub(crate) fn node_errno_text(error: &Error) -> String {
    const EPERM: i32 = 1;
    let text = match kind(error) {
        ErrorKind::PermissionDenied if cfg!(windows) || error.raw_os_error() == Some(EPERM) => {
            "EPERM: operation not permitted"
        }
        ErrorKind::PermissionDenied => "EACCES: permission denied",
        ErrorKind::NotFound => "ENOENT: no such file or directory",
        ErrorKind::AlreadyExists => "EEXIST: file already exists",
        ErrorKind::NotADirectory => "ENOTDIR: not a directory",
        ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory",
        ErrorKind::DirectoryNotEmpty => "ENOTEMPTY: directory not empty",
        ErrorKind::ResourceBusy => "EBUSY: resource busy or locked",
        ErrorKind::StorageFull => "ENOSPC: no space left on device",
        ErrorKind::ReadOnlyFilesystem => "EROFS: read-only file system",
        _ => return error.to_string(),
    };
    text.to_owned()
}

/// The `PlatformError` of a failed `FileSystem` call on one path.
pub fn file_system_defect(method: &str, path: &str, error: &Error) -> Value {
    let syscall = match method {
        "makeDirectory" => "mkdir",
        "readDirectory" => "scandir",
        "remove" => "unlink",
        method => method,
    };
    platform_defect(method, path, &format!("{syscall} '{path}'"), error)
}

/// `text(cause)` of the same error: its message and then that of its cause.
pub fn file_system_text(method: &str, syscall: &str, path: &str, error: &Error) -> String {
    let defect = platform_defect(method, path, &format!("{syscall} '{path}'"), error);
    let message = |value: &Value| value["message"].as_str().unwrap_or_default().to_owned();
    format!("{}: {}", message(&defect), message(&defect["cause"]))
}

/// The `PlatformError` of a failed `FileSystem.symlink`, which names what the link points at.
pub fn symlink_defect(target: &str, link: &str, error: &Error) -> Value {
    platform_defect(
        "symlink",
        target,
        &format!("symlink '{target}' -> '{link}'"),
        error,
    )
}

fn platform_defect(method: &str, path: &str, call: &str, error: &Error) -> Value {
    let tag = match kind(error) {
        ErrorKind::NotFound => "NotFound",
        ErrorKind::PermissionDenied => "PermissionDenied",
        ErrorKind::AlreadyExists => "AlreadyExists",
        ErrorKind::IsADirectory | ErrorKind::NotADirectory => "BadResource",
        ErrorKind::ResourceBusy => "Busy",
        _ => "Unknown",
    };
    let message = format!("{tag}: FileSystem.{method} ({path})");
    let cause = error_defect("Error", &format!("{}, {call}", node_errno_text(error)));
    caused_by("PlatformError", &message, cause)
}

#[cfg(test)]
#[path = "nested_defect_tests.rs"]
mod tests;
