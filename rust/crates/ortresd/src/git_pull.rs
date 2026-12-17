#![allow(dead_code)]

use serde_json::Value;

use crate::list_refs::{branch_name_from_head_ref, trim_ascii};

pub const DETACHED_HEAD_DETAIL: &str = "Cannot pull from detached HEAD.";
pub const NO_UPSTREAM_DETAIL: &str =
    "Current branch has no upstream configured. Push with upstream first.";

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// `["symbolic-ref", "--quiet", "HEAD"]`
pub fn current_branch_args() -> Vec<String> {
    args(&["symbolic-ref", "--quiet", "HEAD"])
}

/// `branch_name_from_head_ref(stdout)` when `exit_code == 0`, else `None`.
pub fn parse_current_branch(exit_code: i32, stdout: &str) -> Option<String> {
    if exit_code == 0 {
        branch_name_from_head_ref(stdout)
    } else {
        None
    }
}

/// `["rev-parse", "--symbolic-full-name", "@{upstream}"]`
pub fn upstream_args() -> Vec<String> {
    args(&["rev-parse", "--symbolic-full-name", "@{upstream}"])
}

/// `readCurrentUpstreamRef`'s parse (stdout is used whatever the exit code).
pub fn parse_upstream_ref(stdout: &str) -> Option<String> {
    let trimmed = trim_ascii(stdout);
    let upstream = trimmed
        .strip_prefix("refs/remotes/")
        .or_else(|| trimmed.strip_prefix("refs/heads/"))
        .unwrap_or(trimmed);
    if upstream.is_empty() || upstream == "@{upstream}" {
        None
    } else {
        Some(upstream.to_owned())
    }
}

/// `["rev-parse", "--verify", "--quiet", "HEAD"]`
pub fn head_verify_args() -> Vec<String> {
    args(&["rev-parse", "--verify", "--quiet", "HEAD"])
}

/// `["config", "--get", <key>]`
pub fn config_get_args(key: &str) -> Vec<String> {
    vec!["config".to_owned(), "--get".to_owned(), key.to_owned()]
}

/// `readConfigValue`: `trim_ascii(stdout)`, `None` when empty.
pub fn parse_config_value(stdout: &str) -> Option<String> {
    let trimmed = trim_ascii(stdout);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// `"branch.<ref>.remote"` and `"branch.<ref>.merge"`.
pub fn branch_remote_key(ref_name: &str) -> String {
    format!("branch.{ref_name}.remote")
}

pub fn branch_merge_key(ref_name: &str) -> String {
    format!("branch.{ref_name}.merge")
}

/// The upstream of an unborn branch, from its config. Used only when the upstream read gave `None`,
/// the branch is known, and `head_verify_args` exited non-zero.
pub fn unborn_upstream(configured_remote: Option<&str>, merge_ref: Option<&str>) -> Option<String> {
    let merge_branch = merge_ref.map(|value| value.strip_prefix("refs/heads/").unwrap_or(value));
    let configured_remote = configured_remote.filter(|remote| !remote.is_empty())?;
    let merge_branch = merge_branch.filter(|branch| !branch.is_empty())?;
    if configured_remote == "." {
        Some(merge_branch.to_owned())
    } else {
        Some(format!("{configured_remote}/{merge_branch}"))
    }
}

/// The two refusals, checked in this order. `Err` holds the detail.
pub fn precheck(ref_name: Option<&str>, upstream_ref: Option<&str>) -> Result<(), &'static str> {
    if ref_name.is_none_or(str::is_empty) {
        return Err(DETACHED_HEAD_DETAIL);
    }
    if upstream_ref.is_none() {
        return Err(NO_UPSTREAM_DETAIL);
    }
    Ok(())
}

/// `["pull", "--ff-only"]`
pub fn pull_args() -> Vec<String> {
    args(&["pull", "--ff-only"])
}

/// `["rev-parse", "HEAD"]` (before and after the pull, and the retry's current sha).
pub fn head_sha_args() -> Vec<String> {
    args(&["rev-parse", "HEAD"])
}

/// `stdout.trim()`.
pub fn parse_sha(stdout: &str) -> String {
    stdout.trim().to_owned()
}

/// `["config", "--get-all", "branch.<ref>.merge"]`
pub fn merge_refs_args(ref_name: &str) -> Vec<String> {
    vec![
        "config".to_owned(),
        "--get-all".to_owned(),
        format!("branch.{ref_name}.merge"),
    ]
}

/// `trim_ascii(stdout).split('\n')`, dropping empty pieces.
pub fn parse_merge_refs(stdout: &str) -> Vec<String> {
    trim_ascii(stdout)
        .split('\n')
        .filter(|piece| !piece.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The upstream-only retry argv, or `None` when Node does not retry.
///
/// The caller's `current_branch` is `branch_name_from_head_ref` of the
/// `["symbolic-ref", "--quiet", "HEAD"]` stdout regardless of its exit code.
pub fn retry_args(
    ref_lock_failure: bool,
    ref_name: &str,
    remote: Option<&str>,
    merge_refs: &[String],
    current_branch: Option<&str>,
    current_sha: &str,
    before_sha: &str,
) -> Option<Vec<String>> {
    if !ref_lock_failure {
        return None;
    }
    let remote = remote.filter(|remote| !remote.is_empty())?;
    if merge_refs.len() != 1 || merge_refs.first().is_none_or(String::is_empty) {
        return None;
    }
    if current_branch != Some(ref_name) || current_sha != before_sha {
        return None;
    }
    let merge_ref = merge_refs.first()?.as_str();
    Some(vec![
        "pull".to_owned(),
        "--ff-only".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
        merge_ref.to_owned(),
    ])
}

/// `"skipped_up_to_date"` when `before_sha` is non-empty and equals `after_sha`, else `"pulled"`.
pub fn pull_status(before_sha: &str, after_sha: &str) -> &'static str {
    if !before_sha.is_empty() && before_sha == after_sha {
        "skipped_up_to_date"
    } else {
        "pulled"
    }
}

/// `VcsPullResult` JSON: `{"status", "refName", "upstreamRef"}` in that key order; `upstreamRef` may be null.
pub fn pull_result(status: &str, ref_name: &str, upstream_ref: Option<&str>) -> Value {
    serde_json::json!({
        "status": status,
        "refName": ref_name,
        "upstreamRef": upstream_ref,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_the_current_branch_only_on_success() {
        assert_eq!(
            parse_current_branch(0, "refs/heads/feature/x\n"),
            Some("feature/x".to_owned())
        );
        assert_eq!(parse_current_branch(1, "refs/heads/main\n"), None);
        assert_eq!(parse_current_branch(0, "HEAD\n"), None);
    }

    #[test]
    fn parses_the_upstream_ref() {
        assert_eq!(
            parse_upstream_ref("refs/remotes/origin/main\n"),
            Some("origin/main".to_owned())
        );
        assert_eq!(
            parse_upstream_ref("refs/heads/main\n"),
            Some("main".to_owned())
        );
        assert_eq!(parse_upstream_ref("@{upstream}\n"), None);
        assert_eq!(parse_upstream_ref(""), None);
        assert_eq!(
            parse_upstream_ref("refs/remotes/refs/heads/x"),
            Some("refs/heads/x".to_owned())
        );
    }

    #[test]
    fn parses_config_values() {
        assert_eq!(parse_config_value("  origin \n"), Some("origin".to_owned()));
        assert_eq!(parse_config_value("\n"), None);
    }

    #[test]
    fn derives_the_unborn_upstream() {
        assert_eq!(
            unborn_upstream(Some("origin"), Some("refs/heads/main")),
            Some("origin/main".to_owned())
        );
        assert_eq!(
            unborn_upstream(Some("."), Some("refs/heads/dev")),
            Some("dev".to_owned())
        );
        assert_eq!(unborn_upstream(None, Some("refs/heads/main")), None);
        assert_eq!(unborn_upstream(Some("origin"), Some("refs/heads/")), None);
        assert_eq!(
            unborn_upstream(Some("origin"), Some("main")),
            Some("origin/main".to_owned())
        );
    }

    #[test]
    fn refuses_detached_head_and_missing_upstream() {
        assert_eq!(
            precheck(None, Some("origin/main")),
            Err("Cannot pull from detached HEAD.")
        );
        assert_eq!(precheck(None, None), Err("Cannot pull from detached HEAD."));
        assert_eq!(
            precheck(Some("main"), None),
            Err("Current branch has no upstream configured. Push with upstream first.")
        );
        assert_eq!(precheck(Some("main"), Some("origin/main")), Ok(()));
    }

    #[test]
    fn parses_merge_refs() {
        assert_eq!(
            parse_merge_refs("refs/heads/main\n"),
            strs(&["refs/heads/main"])
        );
        assert_eq!(
            parse_merge_refs("refs/heads/a\nrefs/heads/b\n"),
            strs(&["refs/heads/a", "refs/heads/b"])
        );
        assert_eq!(parse_merge_refs(""), Vec::<String>::new());
    }

    #[test]
    fn builds_the_upstream_only_retry_when_all_conditions_hold() {
        let merge_refs = strs(&["refs/heads/main"]);
        assert_eq!(
            retry_args(
                true,
                "main",
                Some("origin"),
                &merge_refs,
                Some("main"),
                "abc",
                "abc"
            ),
            Some(strs(&[
                "pull",
                "--ff-only",
                "--",
                "origin",
                "refs/heads/main"
            ]))
        );
        assert_eq!(
            retry_args(
                false,
                "main",
                Some("origin"),
                &merge_refs,
                Some("main"),
                "abc",
                "abc"
            ),
            None
        );
        assert_eq!(
            retry_args(true, "main", None, &merge_refs, Some("main"), "abc", "abc"),
            None
        );
        let two_refs = strs(&["refs/heads/a", "refs/heads/b"]);
        assert_eq!(
            retry_args(
                true,
                "main",
                Some("origin"),
                &two_refs,
                Some("main"),
                "abc",
                "abc"
            ),
            None
        );
        assert_eq!(
            retry_args(
                true,
                "main",
                Some("origin"),
                &merge_refs,
                Some("other"),
                "abc",
                "abc"
            ),
            None
        );
        assert_eq!(
            retry_args(
                true,
                "main",
                Some("origin"),
                &merge_refs,
                Some("main"),
                "def",
                "abc"
            ),
            None
        );
    }

    #[test]
    fn classifies_the_pull_status() {
        assert_eq!(pull_status("abc", "abc"), "skipped_up_to_date");
        assert_eq!(pull_status("abc", "def"), "pulled");
        assert_eq!(pull_status("", ""), "pulled");
    }

    #[test]
    fn serializes_the_pull_result_in_protocol_key_order() {
        assert_eq!(
            serde_json::to_string(&pull_result("pulled", "main", Some("origin/main"))).unwrap(),
            "{\"status\":\"pulled\",\"refName\":\"main\",\"upstreamRef\":\"origin/main\"}"
        );
        assert_eq!(
            serde_json::to_string(&pull_result("pulled", "main", None)).unwrap(),
            "{\"status\":\"pulled\",\"refName\":\"main\",\"upstreamRef\":null}"
        );
    }

    #[test]
    fn builds_the_git_argv() {
        assert_eq!(pull_args(), strs(&["pull", "--ff-only"]));
        assert_eq!(
            head_verify_args(),
            strs(&["rev-parse", "--verify", "--quiet", "HEAD"])
        );
        assert_eq!(
            merge_refs_args("main"),
            strs(&["config", "--get-all", "branch.main.merge"])
        );
        assert_eq!(
            config_get_args(&branch_remote_key("main")),
            strs(&["config", "--get", "branch.main.remote"])
        );
        assert_eq!(
            current_branch_args(),
            strs(&["symbolic-ref", "--quiet", "HEAD"])
        );
        assert_eq!(
            upstream_args(),
            strs(&["rev-parse", "--symbolic-full-name", "@{upstream}"])
        );
        assert_eq!(head_sha_args(), strs(&["rev-parse", "HEAD"]));
    }
}
