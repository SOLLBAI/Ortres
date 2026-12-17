#![allow(dead_code)]

use sha2::{Digest, Sha256};

use crate::list_refs::trim_ascii;

pub const OPTION_LIKE_REF_DETAIL: &str = "Ref names cannot start with '-'.";
pub const ADD_FAILED_DETAIL: &str = "git worktree add failed";
pub const CHECKOUT_FAILED_DETAIL: &str = "git checkout failed";
pub const BRANCH_FAILED_DETAIL: &str = "git branch failed";
/// Env for runs whose stderr progress is read: `GIT_PROGRESS_DELAY=0`.
pub const PROGRESS_ENV: (&str, &str) = ("GIT_PROGRESS_DELAY", "0");

fn refuses_option_like(name: &str) -> bool {
    name != "-" && name.starts_with('-')
}

/// Both `refuseOptionLikeRefName` checks: `ref_name`, then `new_ref_name`.
pub fn check_ref_names(ref_name: &str, new_ref_name: Option<&str>) -> Result<(), &'static str> {
    if refuses_option_like(ref_name) {
        return Err(OPTION_LIKE_REF_DETAIL);
    }
    if let Some(new_ref_name) = new_ref_name
        && refuses_option_like(new_ref_name)
    {
        return Err(OPTION_LIKE_REF_DETAIL);
    }
    Ok(())
}

/// `targetBranch`: `new_ref_name` if given, else `ref_name`. It is also the ref the checkout uses.
pub fn target_branch<'a>(ref_name: &'a str, new_ref_name: Option<&'a str>) -> &'a str {
    new_ref_name.unwrap_or(ref_name)
}

/// The last path segment of the default folder: `<prefix>-<16 hex>`.
/// `git_common_dir` is what `readGitCommonDir` returned for the repository.
pub fn folder_name(git_common_dir: &str, target_branch: &str) -> String {
    let identity = format!("{git_common_dir}\0{target_branch}");
    let digest = Sha256::digest(identity.as_bytes());
    let mut hash = String::with_capacity(64);
    for byte in digest {
        hash.push_str(&format!("{byte:02x}"));
    }
    let hash16: String = hash.chars().take(16).collect();

    // UTF-8 bytes bound UTF-16 length too, leaving room for files on Windows.
    let mut prefix = String::new();
    for c in target_branch.replace('/', "-").chars() {
        if prefix.len() + c.len_utf8() > 23 {
            break;
        }
        prefix.push(c);
    }
    format!("{prefix}-{hash16}")
}

/// The `attempt`-th folder to try: 0 → `base`, 1 → `<base>-2`, 2 → `<base>-3`, …
pub fn numbered_folder(base: &str, attempt: u32) -> String {
    if attempt == 0 {
        base.to_owned()
    } else {
        format!("{base}-{}", u64::from(attempt) + 1)
    }
}

/// Node's error detail when the worktrees directory is unusable.
pub fn location_detail(worktrees_directory: &str) -> String {
    format!(
        "The worktree location \"{worktrees_directory}\" must be an absolute folder on this machine, not a drive root. Change it in Settings → Worktrees."
    )
}

/// `["worktree", "add", "-h"]`, run only when a new branch is created.
pub fn add_help_args() -> Vec<String> {
    ["worktree", "add", "-h"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// True when `"<stdout>\n<stderr>"` of `add_help_args` contains `"--reason"`.
pub fn supports_lock_reason(stdout: &str, stderr: &str) -> bool {
    format!("{stdout}\n{stderr}").contains("--reason")
}

/// `"t3-create-<uuid>"`.
pub fn lock_reason(uuid_v4: &str) -> String {
    format!("t3-create-{uuid_v4}")
}

/// `createBranchAt` step 1: `["branch", "--no-track", "--", branch, start]`, a start point of `"-"` becoming `"@{-1}"`.
pub fn create_branch_args(branch: &str, start_point: &str) -> Vec<String> {
    let start_point = if start_point == "-" {
        "@{-1}"
    } else {
        start_point
    };
    vec![
        "branch".to_owned(),
        "--no-track".to_owned(),
        "--".to_owned(),
        branch.to_owned(),
        start_point.to_owned(),
    ]
}

/// `createBranchAt` step 2: `["rev-parse", "--symbolic-full-name", start]`, same `"-"` rule.
pub fn resolve_start_args(start_point: &str) -> Vec<String> {
    let start_point = if start_point == "-" {
        "@{-1}"
    } else {
        start_point
    };
    vec![
        "rev-parse".to_owned(),
        "--symbolic-full-name".to_owned(),
        start_point.to_owned(),
    ]
}

/// `createBranchAt` step 3, or `None` when Node stops: `["branch", "--set-upstream-to=<ref>", "--", branch]`.
pub fn track_args(
    branch: &str,
    resolve_exit_code: i32,
    resolve_stdout: &str,
) -> Option<Vec<String>> {
    let start_ref = if resolve_exit_code == 0 {
        trim_ascii(resolve_stdout)
    } else {
        ""
    };
    if !start_ref.starts_with("refs/remotes/") {
        return None;
    }
    Some(vec![
        "branch".to_owned(),
        format!("--set-upstream-to={start_ref}"),
        "--".to_owned(),
        branch.to_owned(),
    ])
}

/// `configuredCheckoutWorkers ?? "0"`. `configured` is `readConfigValue(cwd, "checkout.workers")`.
pub fn checkout_workers(configured: Option<&str>) -> String {
    configured.unwrap_or("0").to_owned()
}

/// `stockCheckoutOnce`'s argv.
pub fn add_args(
    checkout_workers: &str,
    sparse: bool,
    lock_reason: Option<&str>,
    worktree_path: &str,
    checkout_ref: &str,
) -> Vec<String> {
    let mut args = vec![
        "-c".to_owned(),
        format!("checkout.workers={checkout_workers}"),
        "worktree".to_owned(),
        "add".to_owned(),
    ];
    if sparse {
        args.push("--no-checkout".to_owned());
    }
    if let Some(reason) = lock_reason {
        args.push("--lock".to_owned());
        args.push("--reason".to_owned());
        args.push(reason.to_owned());
    }
    args.push("--".to_owned());
    args.push(worktree_path.to_owned());
    args.push(checkout_ref.to_owned());
    args
}

/// Sparse step 1, run in the worktree with the patterns on stdin: `["sparse-checkout", "set", "--no-cone", "--stdin"]`.
pub fn sparse_set_args() -> Vec<String> {
    ["sparse-checkout", "set", "--no-cone", "--stdin"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Sparse step 2, run in the worktree: `["-c", "checkout.workers=<n>", "checkout"]`.
pub fn sparse_checkout_args(checkout_workers: &str) -> Vec<String> {
    vec![
        "-c".to_owned(),
        format!("checkout.workers={checkout_workers}"),
        "checkout".to_owned(),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckoutProgress {
    pub percent: u64,
    pub completed: u64,
    pub total: u64,
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn take_spaces(text: &str, index: &mut usize) -> bool {
    let start = *index;
    while let Some(c) = text[*index..].chars().next() {
        if is_js_space(c) {
            *index += c.len_utf8();
        } else {
            break;
        }
    }
    *index > start
}

fn take_char(text: &str, index: &mut usize, expected: char) -> bool {
    if text[*index..].starts_with(expected) {
        *index += expected.len_utf8();
        true
    } else {
        false
    }
}

fn take_digits(text: &str, index: &mut usize) -> Option<u64> {
    let bytes = text.as_bytes();
    let start = *index;
    let mut value: u64 = 0;
    while let Some(&byte) = bytes.get(*index) {
        if !byte.is_ascii_digit() {
            break;
        }
        value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
        *index += 1;
    }
    (*index > start).then_some(value)
}

fn parse_progress_after_marker(rest: &str) -> Option<CheckoutProgress> {
    let mut index = 0usize;
    if !take_spaces(rest, &mut index) {
        return None;
    }
    let percent = take_digits(rest, &mut index)?;
    if !take_char(rest, &mut index, '%') {
        return None;
    }
    if !take_spaces(rest, &mut index) {
        return None;
    }
    if !take_char(rest, &mut index, '(') {
        return None;
    }
    let completed = take_digits(rest, &mut index)?;
    if !take_char(rest, &mut index, '/') {
        return None;
    }
    let total = take_digits(rest, &mut index)?;
    if !take_char(rest, &mut index, ')') {
        return None;
    }
    Some(CheckoutProgress {
        percent: percent.min(100),
        completed,
        total,
    })
}

/// `parseGitCheckoutProgressLine`.
pub fn parse_checkout_progress(line: &str) -> Option<CheckoutProgress> {
    const MARKER: &str = "Updating files:";
    let mut search_from = 0usize;
    while let Some(relative) = line[search_from..].find(MARKER) {
        let marker_end = search_from + relative + MARKER.len();
        if let Some(progress) = parse_progress_after_marker(&line[marker_end..]) {
            return Some(progress);
        }
        search_from += relative + 1;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddRetry {
    No,
    Retry,
    PruneThenRetry,
}

/// `stockCheckout`'s retry after `git worktree add` failed. `reason` is the error's
/// `GitCommandFailureReason` literal, if any; `path_still_missing` is whether the folder does not exist.
pub fn add_retry(reason: Option<&str>, path_still_missing: bool) -> AddRetry {
    match reason {
        None => {
            if path_still_missing {
                AddRetry::Retry
            } else {
                AddRetry::No
            }
        }
        Some("worktree_missing_but_registered") => {
            if path_still_missing {
                AddRetry::PruneThenRetry
            } else {
                AddRetry::No
            }
        }
        Some(_) => AddRetry::No,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn builds_stable_folder_names() {
        assert_eq!(
            folder_name("C:/repo/.git", "feature/login-page"),
            "feature-login-page-06a3dd921ec78c18"
        );
        assert_eq!(
            folder_name(
                "/home/u/repo/.git",
                "ortres/a-very-long-branch-name-that-goes-on"
            ),
            "ortres-a-very-long-bran-24f3de0e9e79b600"
        );
        assert_eq!(
            folder_name("/r/.git", "tính-năng/đăng-nhập-mới"),
            "tính-năng-đăng-nh-a02fde1b597521c8"
        );
    }

    #[test]
    fn numbers_attempted_folders() {
        assert_eq!(numbered_folder("/w/repo/x-1", 0), "/w/repo/x-1");
        assert_eq!(numbered_folder("/w/repo/x-1", 1), "/w/repo/x-1-2");
        assert_eq!(numbered_folder("/w/repo/x-1", 2), "/w/repo/x-1-3");
    }

    #[test]
    fn refuses_option_like_ref_names() {
        assert_eq!(check_ref_names("main", Some("feature")), Ok(()));
        assert_eq!(
            check_ref_names("-main", None),
            Err("Ref names cannot start with '-'.")
        );
        assert_eq!(
            check_ref_names("main", Some("--force")),
            Err("Ref names cannot start with '-'.")
        );
        assert_eq!(check_ref_names("-", Some("-")), Ok(()));
    }

    #[test]
    fn picks_the_target_branch() {
        assert_eq!(target_branch("main", Some("feature")), "feature");
        assert_eq!(target_branch("main", None), "main");
    }

    #[test]
    fn checks_lock_reason_support_and_builds_the_reason() {
        assert!(supports_lock_reason(
            "usage: git worktree add [-f] [--detach] [--lock [--reason <string>]]",
            ""
        ));
        assert!(!supports_lock_reason(
            "",
            "usage: git worktree add [--lock]"
        ));
        assert_eq!(
            lock_reason("0b6a8c2e-4f1d-4e7a-9c3b-2d5e6f7a8b9c"),
            "t3-create-0b6a8c2e-4f1d-4e7a-9c3b-2d5e6f7a8b9c"
        );
    }

    #[test]
    fn builds_branch_creation_and_tracking_args() {
        assert_eq!(
            create_branch_args("feature", "origin/main"),
            ["branch", "--no-track", "--", "feature", "origin/main"]
        );
        assert_eq!(
            create_branch_args("feature", "-"),
            ["branch", "--no-track", "--", "feature", "@{-1}"]
        );
        assert_eq!(
            resolve_start_args("-"),
            ["rev-parse", "--symbolic-full-name", "@{-1}"]
        );
        assert_eq!(
            track_args("feature", 0, "refs/remotes/origin/main\n"),
            Some(vec![
                "branch".to_owned(),
                "--set-upstream-to=refs/remotes/origin/main".to_owned(),
                "--".to_owned(),
                "feature".to_owned(),
            ])
        );
        assert_eq!(track_args("feature", 0, "refs/heads/main\n"), None);
        assert_eq!(
            track_args("feature", 128, "refs/remotes/origin/main\n"),
            None
        );
    }

    #[test]
    fn builds_checkout_workers_and_worktree_add_args() {
        assert_eq!(checkout_workers(None), "0");
        assert_eq!(checkout_workers(Some("8")), "8");
        assert_eq!(
            add_args("0", false, None, "/w/repo/feature-1", "feature"),
            [
                "-c",
                "checkout.workers=0",
                "worktree",
                "add",
                "--",
                "/w/repo/feature-1",
                "feature"
            ]
        );
        assert_eq!(
            add_args("4", true, Some("t3-create-x"), "/w/p", "feature"),
            [
                "-c",
                "checkout.workers=4",
                "worktree",
                "add",
                "--no-checkout",
                "--lock",
                "--reason",
                "t3-create-x",
                "--",
                "/w/p",
                "feature"
            ]
        );
        assert_eq!(
            sparse_set_args(),
            ["sparse-checkout", "set", "--no-cone", "--stdin"]
        );
        assert_eq!(
            sparse_checkout_args("0"),
            ["-c", "checkout.workers=0", "checkout"]
        );
    }

    #[test]
    fn parses_checkout_progress_lines() {
        let progress = |percent, completed, total| {
            Some(CheckoutProgress {
                percent,
                completed,
                total,
            })
        };
        assert_eq!(
            parse_checkout_progress("Updating files:  45% (450/1000)"),
            progress(45, 450, 1000)
        );
        assert_eq!(
            parse_checkout_progress("Updating files: 100% (1000/1000), done."),
            progress(100, 1000, 1000)
        );
        assert_eq!(
            parse_checkout_progress("Updating files: 999% (5/5)"),
            progress(100, 5, 5)
        );
        assert_eq!(parse_checkout_progress("remote: Counting objects"), None);
        assert_eq!(parse_checkout_progress("Updating files:45% (1/2)"), None);
    }

    #[test]
    fn decides_when_to_retry_worktree_add() {
        assert_eq!(add_retry(None, true), AddRetry::Retry);
        assert_eq!(
            add_retry(Some("worktree_missing_but_registered"), true),
            AddRetry::PruneThenRetry
        );
        assert_eq!(add_retry(None, false), AddRetry::No);
        assert_eq!(add_retry(Some("path_already_exists"), true), AddRetry::No);
    }

    #[test]
    fn explains_an_unusable_worktree_location() {
        assert_eq!(
            location_detail("C:\\"),
            "The worktree location \"C:\\\" must be an absolute folder on this machine, not a drive root. Change it in Settings → Worktrees."
        );
    }
}
