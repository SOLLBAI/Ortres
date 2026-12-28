#![allow(dead_code)]

use serde_json::{Map, Value};

use crate::git_failure_detail::failure_detail;
use crate::git_failure_reason::classify;

/// `string.length` in JavaScript.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn base_map(operation: &str, command: &str, cwd: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "_tag".to_owned(),
        Value::String("GitCommandError".to_owned()),
    );
    map.insert("operation".to_owned(), Value::String(operation.to_owned()));
    map.insert("command".to_owned(), Value::String(command.to_owned()));
    map.insert("cwd".to_owned(), Value::String(cwd.to_owned()));
    map
}

/// An error with only `operation`, `command`, `cwd`, `detail` (`refuse`, the worktree folder errors).
pub fn plain_error(operation: &str, command: &str, cwd: &str, detail: &str) -> Value {
    let mut map = base_map(operation, command, cwd);
    map.insert("detail".to_owned(), Value::String(detail.to_owned()));
    Value::Object(map)
}

/// `refuseOptionLikeRefName`: `plain_error(operation, "git", cwd, "Ref names cannot start with '-'.")`.
pub fn option_like_ref_error(operation: &str, cwd: &str) -> Value {
    plain_error(operation, "git", cwd, "Ref names cannot start with '-'.")
}

/// `gitCommandContext` plus `detail` (no exit fields), e.g. the pull refusals.
pub fn context_error(operation: &str, cwd: &str, args: &[String], detail: &str) -> Value {
    let mut map = base_map(operation, "git", cwd);
    map.insert("argumentCount".to_owned(), Value::from(args.len()));
    map.insert("detail".to_owned(), Value::String(detail.to_owned()));
    Value::Object(map)
}

/// A git run that exited non-zero. `reason` = `classify(stderr)`.
/// `detail` `None` = `failure_detail(reason)`; `Some(text)` = `text` (callers pass
/// `fallbackErrorDetail`, `checkoutFailureDetail(...)` or `fetchFailureDetail(...) ?? "..."`).
/// `exit_code` `None` (killed by a signal) leaves `exitCode` out.
pub fn exit_error(
    operation: &str,
    cwd: &str,
    args: &[String],
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    detail: Option<&str>,
) -> Value {
    let mut map = base_map(operation, "git", cwd);
    map.insert("argumentCount".to_owned(), Value::from(args.len()));
    if let Some(exit_code) = exit_code {
        map.insert("exitCode".to_owned(), Value::from(exit_code));
    }
    map.insert("stdoutLength".to_owned(), Value::from(utf16_len(stdout)));
    map.insert("stderrLength".to_owned(), Value::from(utf16_len(stderr)));
    let reason = classify(stderr);
    let reason_text = reason.map(|reason| reason.as_str());
    if let Some(reason_text) = reason_text {
        map.insert("reason".to_owned(), Value::String(reason_text.to_owned()));
    }
    let detail_text = match detail {
        Some(detail) => detail,
        None => failure_detail(reason_text),
    };
    map.insert("detail".to_owned(), Value::String(detail_text.to_owned()));
    Value::Object(map)
}

/// `executeRaw`'s timeout: `context_error(operation, cwd, args, "Git command timed out.")`.
pub fn timed_out_error(operation: &str, cwd: &str, args: &[String]) -> Value {
    context_error(operation, cwd, args, "Git command timed out.")
}

/// `collectOutput`'s limit error: context, `outputLength`, then the detail.
pub fn output_exceeded_error(
    operation: &str,
    cwd: &str,
    args: &[String],
    max_output_bytes: usize,
    output_length: usize,
) -> Value {
    let mut map = base_map(operation, "git", cwd);
    map.insert("argumentCount".to_owned(), Value::from(args.len()));
    map.insert("outputLength".to_owned(), Value::from(output_length));
    map.insert(
        "detail".to_owned(),
        Value::String(format!(
            "Git output exceeded {max_output_bytes} bytes and was truncated."
        )),
    );
    Value::Object(map)
}

/// `GitCommandError.message`.
pub fn message_of(error: &Value) -> String {
    let text = |key: &str| error[key].as_str().unwrap_or_default();
    let reason = (error["reason"].as_str())
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default();
    format!(
        "Git command failed in {} ({}): {}{reason}",
        text("operation"),
        text("cwd"),
        text("detail"),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn stringify(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    #[test]
    fn builds_exit_errors_in_schema_order() {
        assert_eq!(
            stringify(&exit_error(
                "GitVcsDriver.createRef",
                "/r",
                &args(&["branch", "--", "café"]),
                Some(128),
                "",
                "fatal: a branch named 'café' already exists\n",
                Some("git branch create failed"),
            )),
            stringify(&serde_json::json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createRef",
                "command": "git",
                "cwd": "/r",
                "argumentCount": 3,
                "exitCode": 128,
                "stdoutLength": 0,
                "stderrLength": 44,
                "reason": "branch_already_exists",
                "detail": "git branch create failed"
            }))
        );
        assert_eq!(
            stringify(&exit_error(
                "Op.cfg",
                "/r",
                &args(&["config", "x.y", "z"]),
                Some(255),
                "",
                "error: could not lock config file .git/config: File exists\n",
                None,
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"Op.cfg\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":3,\"exitCode\":255,\"stdoutLength\":0,\"stderrLength\":59,\"reason\":\"config_locked\",\"detail\":\"Another Git process kept the repository's config locked. Wait for it to finish, then retry.\"}"
        );
        assert_eq!(
            stringify(&exit_error(
                "Op.x",
                "/r",
                &args(&["show-ref", "--verify", "--quiet", "refs/heads/nope"]),
                Some(1),
                "",
                "",
                None,
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"Op.x\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":4,\"exitCode\":1,\"stdoutLength\":0,\"stderrLength\":0,\"detail\":\"Git command exited with a non-zero status.\"}"
        );
        assert_eq!(
            stringify(&exit_error(
                "GitVcsDriver.switchRef.checkout",
                "/r",
                &args(&["checkout", "nope", "--"]),
                Some(128),
                "",
                "fatal: invalid reference: nope\n",
                Some("git checkout failed"),
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"GitVcsDriver.switchRef.checkout\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":3,\"exitCode\":128,\"stdoutLength\":0,\"stderrLength\":31,\"reason\":\"ref_not_found\",\"detail\":\"git checkout failed\"}"
        );
        assert_eq!(
            stringify(&exit_error(
                "Op.x",
                "/r",
                &args(&["status"]),
                None,
                "ab",
                "",
                None,
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"Op.x\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":1,\"stdoutLength\":2,\"stderrLength\":0,\"detail\":\"Git command exited with a non-zero status.\"}"
        );
    }

    #[test]
    fn builds_plain_context_timeout_and_output_errors() {
        assert_eq!(
            stringify(&option_like_ref_error("GitVcsDriver.switchRef", "/r")),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"GitVcsDriver.switchRef\",\"command\":\"git\",\"cwd\":\"/r\",\"detail\":\"Ref names cannot start with '-'.\"}"
        );
        assert_eq!(
            stringify(&context_error(
                "GitVcsDriver.pullCurrentBranch",
                "/r",
                &args(&["pull", "--ff-only"]),
                "Cannot pull from detached HEAD.",
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"GitVcsDriver.pullCurrentBranch\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":2,\"detail\":\"Cannot pull from detached HEAD.\"}"
        );
        assert_eq!(
            stringify(&timed_out_error("Op.x", "/r", &args(&["status"]))),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"Op.x\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":1,\"detail\":\"Git command timed out.\"}"
        );
        assert_eq!(
            stringify(&output_exceeded_error(
                "Op.x",
                "/r",
                &args(&["log", "-1", "--format=%H"]),
                5,
                41,
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"Op.x\",\"command\":\"git\",\"cwd\":\"/r\",\"argumentCount\":3,\"outputLength\":41,\"detail\":\"Git output exceeded 5 bytes and was truncated.\"}"
        );
        assert_eq!(
            stringify(&plain_error(
                "GitVcsDriver.removeWorktree",
                "git worktree remove",
                "/r",
                "fatal: 'x' is not a working tree",
            )),
            "{\"_tag\":\"GitCommandError\",\"operation\":\"GitVcsDriver.removeWorktree\",\"command\":\"git worktree remove\",\"cwd\":\"/r\",\"detail\":\"fatal: 'x' is not a working tree\"}"
        );
        assert_eq!(utf16_len("a😀é"), 4);
    }
}
