#![allow(dead_code)]
//! Fixed git failure messages, ported from `apps/server/src/vcs/GitVcsDriverCore.ts`.
//! Git stderr can carry credentials, so only these sentences ever leave the server.

const GENERIC_FAILURE: &str = "Git command exited with a non-zero status.";

/// `gitFailureDetail`. `reason` is a `GitCommandFailureReason` literal, e.g. "config_locked";
/// `None` = no reason.
pub fn failure_detail(reason: Option<&str>) -> &'static str {
    match reason {
        Some("worktree_missing_but_registered") => {
            "A previous worktree at this folder was deleted without Git's knowledge. Run 'git worktree prune' in the repository, then try again."
        }
        Some("push_rejected_by_remote") => {
            "The remote rejected the push. Push this branch from a terminal to see the server's message."
        }
        Some("push_rejected_non_fast_forward") => {
            "The remote has commits this branch doesn't have. Pull or rebase, then push again."
        }
        Some("config_locked") => {
            "Another Git process kept the repository's config locked. Wait for it to finish, then retry."
        }
        _ => GENERIC_FAILURE,
    }
}

const CHECKOUT_LOCAL_CHANGES_PREFIX: &str =
    "error: Your local changes to the following files would be overwritten by checkout:";

/// `checkoutFailureDetail`.
pub fn checkout_failure_detail(stderr: &str) -> &'static str {
    if stderr
        .split('\n')
        .any(|line| line.starts_with(CHECKOUT_LOCAL_CHANGES_PREFIX))
    {
        "Your local changes would be overwritten by switching branches. Commit, stash, or discard them, then switch again."
    } else {
        "git checkout failed"
    }
}

/// JavaScript whitespace for `trim` and `\\S`.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// JavaScript `\b` after a match at the start of `rest`.
fn boundary_after(rest: &str) -> bool {
    rest.chars().next().is_none_or(|c| !is_word_char(c))
}

fn starts_with_word(segment: &str, prefix: &str) -> bool {
    segment.strip_prefix(prefix).is_some_and(boundary_after)
}

/// `isMissingWorktreeStderr`.
pub fn is_missing_worktree_stderr(stderr: &str) -> bool {
    let normalized = stderr.to_lowercase();
    normalized.contains("is not a working tree")
        || normalized.contains("cannot remove working tree")
}

fn is_ref_lock_line(line: &str) -> bool {
    if starts_with_word(line, "error: cannot lock ref")
        || starts_with_word(line, "fatal: cannot lock ref")
    {
        return true;
    }
    if let Some(rest) = line.strip_prefix("fatal: unable to create ") {
        // `['"].+\.lock['"]:`: a quote, at least one character, then `.lock` in quotes and a colon.
        let quote = rest.chars().next();
        if matches!(quote, Some('\'') | Some('"')) {
            for (position, _) in rest.match_indices(".lock") {
                if position < 2 {
                    continue;
                }
                let between = &rest[1..position];
                if between
                    .chars()
                    .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
                {
                    continue;
                }
                let after = &rest[position + ".lock".len()..];
                let mut chars = after.chars();
                let closing = chars.next();
                if matches!(closing, Some('\'') | Some('"')) && chars.next() == Some(':') {
                    return true;
                }
            }
        }
    }
    if let Some(rest) = line.strip_prefix("error: fetching ref ") {
        let ref_len = rest
            .char_indices()
            .find(|(_, c)| is_js_space(*c))
            .map(|(index, _)| index)
            .unwrap_or(rest.len());
        if ref_len > 0 {
            let after = &rest[ref_len..];
            if after == " failed: incorrect old value provided"
                || after == " failed: reference already exists"
            {
                return true;
            }
        }
    }
    false
}

/// `isRefLockFailure`.
pub fn is_ref_lock_failure(stderr: &str) -> bool {
    stderr
        .split('\n')
        .map(js_trim)
        .any(|line| is_ref_lock_line(&line.to_ascii_lowercase()))
}

fn is_authentication_line(line: &str) -> bool {
    if starts_with_word(line, "fatal: authentication failed")
        || starts_with_word(line, "fatal: could not read username")
        || starts_with_word(line, "fatal: could not read password")
    {
        return true;
    }
    // `\S+: Permission denied \(publickey`: the first space is preceded by a colon, with at
    // least one non-space character before it.
    if let Some(space) = line.find(is_js_space)
        && space >= 2
        && line.as_bytes()[space - 1] == b':'
        && line[space..].starts_with(" permission denied (publickey")
    {
        return true;
    }
    false
}

fn is_unreachable_line(line: &str) -> bool {
    let candidates = [
        Some(line),
        line.strip_prefix("fatal: "),
        line.strip_prefix("ssh: "),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.starts_with("could not resolve hostname")
            && boundary_after(&candidate["could not resolve hostname".len()..])
        {
            return true;
        }
        if candidate.starts_with("could not resolve host")
            && boundary_after(&candidate["could not resolve host".len()..])
        {
            return true;
        }
    }
    if line.starts_with("fatal: unable to access ") {
        for needle in [": could not resolve host", ": failed to connect"] {
            for (position, _) in line.match_indices(needle) {
                if position >= 25 && boundary_after(&line[position + needle.len()..]) {
                    return true;
                }
            }
        }
    }
    if let Some(rest) = line.strip_prefix("ssh: connect to host ") {
        let host_len = rest
            .char_indices()
            .find(|(_, c)| is_js_space(*c))
            .map(|(index, _)| index)
            .unwrap_or(rest.len());
        if host_len > 0
            && let Some(after_port) = rest[host_len..].strip_prefix(" port ")
        {
            let digits = after_port
                .bytes()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits > 0
                && let Some(after_colon) = after_port[digits..].strip_prefix(": ")
            {
                for phrase in [
                    "connection timed out",
                    "connection refused",
                    "network is unreachable",
                ] {
                    if let Some(after_phrase) = after_colon.strip_prefix(phrase)
                        && boundary_after(after_phrase)
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn is_repository_access_line(line: &str) -> bool {
    if line == "remote: repository not found" || line == "remote: repository not found." {
        return true;
    }
    let not_found_prefix = "fatal: repository ";
    let not_found_suffix = " not found";
    if line.starts_with(not_found_prefix)
        && line.ends_with(not_found_suffix)
        && line.len() >= not_found_prefix.len() + 1 + not_found_suffix.len()
    {
        return true;
    }
    let not_repo_suffix = " does not appear to be a git repository";
    line.starts_with("fatal: ")
        && line.ends_with(not_repo_suffix)
        && line.len() >= "fatal: ".len() + 1 + not_repo_suffix.len()
}

/// `fetchFailureDetail`. `None` where Node returns `undefined`.
pub fn fetch_failure_detail(stderr: &str) -> Option<&'static str> {
    let lower: Vec<String> = stderr
        .split('\n')
        .map(|line| js_trim(line).to_ascii_lowercase())
        .collect();
    if lower.iter().any(|line| is_authentication_line(line)) {
        return Some(
            "Git could not authenticate with the remote. Check Git credentials or SSH access on the server, then retry.",
        );
    }
    if lower.iter().any(|line| is_unreachable_line(line)) {
        return Some(
            "Git could not reach the remote. Check the server's network connection and remote host, then retry.",
        );
    }
    if lower.iter().any(|line| is_repository_access_line(line)) {
        return Some(
            "Git could not access the remote repository. Check the remote URL and repository permissions on the server.",
        );
    }
    if is_ref_lock_failure(stderr) {
        return Some(
            "Git could not update a local reference. Another Git operation or a stale lock may be blocking the fetch; check the repository on the server, then retry.",
        );
    }
    if lower
        .iter()
        .any(|line| line.starts_with("fatal: bad object refs/"))
    {
        return Some(
            "Git found a broken local ref. Check the local repository on the server for a damaged or stray ref, then retry.",
        );
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::{
        checkout_failure_detail, failure_detail, fetch_failure_detail, is_missing_worktree_stderr,
        is_ref_lock_failure,
    };

    const AUTH: &str = "Git could not authenticate with the remote. Check Git credentials or SSH access on the server, then retry.";
    const REACH: &str = "Git could not reach the remote. Check the server's network connection and remote host, then retry.";
    const ACCESS: &str = "Git could not access the remote repository. Check the remote URL and repository permissions on the server.";
    const LOCK: &str = "Git could not update a local reference. Another Git operation or a stale lock may be blocking the fetch; check the repository on the server, then retry.";
    const BROKEN: &str = "Git found a broken local ref. Check the local repository on the server for a damaged or stray ref, then retry.";
    const GENERIC: &str = "Git command exited with a non-zero status.";
    const CHECKOUT_LOCAL: &str = "Your local changes would be overwritten by switching branches. Commit, stash, or discard them, then switch again.";

    #[test]
    fn fetch_failure_detail_table() {
        let cases: &[(&str, Option<&str>, bool)] = &[
            ("fatal: Authentication failed for", Some(AUTH), false),
            (
                "git@example.com: Permission denied (publickey).",
                Some(AUTH),
                false,
            ),
            (
                "fatal: could not read Username: terminal prompts disabled",
                Some(AUTH),
                false,
            ),
            (
                "fatal: Could not resolve host: example.com",
                Some(REACH),
                false,
            ),
            (
                "ssh: connect to host example.com port 22: Connection refused",
                Some(REACH),
                false,
            ),
            ("  fatal: Could not resolve hostname x", Some(REACH), false),
            (
                "ssh: Could not resolve hostname github.com: Name or service not known",
                Some(REACH),
                false,
            ),
            (
                "fatal: unable to access 'https://example.com/repo.git/': Could not resolve host: example.com",
                Some(REACH),
                false,
            ),
            ("remote: Repository not found.", Some(ACCESS), false),
            (
                "fatal: remote does not appear to be a git repository",
                Some(ACCESS),
                false,
            ),
            (
                "error: cannot lock ref 'refs/remotes/origin/main': is at abc but expected def",
                Some(LOCK),
                true,
            ),
            (
                "fatal: Unable to create '/repo/.git/FETCH_HEAD.lock': File exists.",
                Some(LOCK),
                true,
            ),
            (
                "error: fetching ref refs/remotes/origin/main failed: incorrect old value provided",
                Some(LOCK),
                true,
            ),
            (
                "error: fetching ref refs/remotes/origin/main failed: reference already exists",
                Some(LOCK),
                true,
            ),
            (
                "fatal: bad object refs/remotes/origin/dev 2",
                Some(BROKEN),
                false,
            ),
            (
                "remote: Help: authentication failed, connection refused, cannot lock ref\nremote: unrelated service error",
                None,
                false,
            ),
            ("fatal: unexpected remote failure", None, false),
        ];
        for (stderr, expected, ref_lock) in cases {
            assert_eq!(
                fetch_failure_detail(stderr),
                *expected,
                "fetch detail of {stderr:?}"
            );
            assert_eq!(
                is_ref_lock_failure(stderr),
                *ref_lock,
                "ref lock of {stderr:?}"
            );
        }
    }

    #[test]
    fn checkout_failure_detail_cases() {
        assert_eq!(
            checkout_failure_detail(
                "error: Your local changes to the following files would be overwritten by checkout:\n\ta.txt\nPlease commit your changes or stash them before you switch branches.\nAborting"
            ),
            CHECKOUT_LOCAL
        );
        assert_eq!(
            checkout_failure_detail("error: pathspec 'x' did not match any file(s) known to git"),
            "git checkout failed"
        );
    }

    #[test]
    fn missing_worktree_stderr_cases() {
        assert!(is_missing_worktree_stderr(
            "fatal: '/w/x' is not a working tree"
        ));
        assert!(is_missing_worktree_stderr(
            "fatal: cannot remove working tree"
        ));
        assert!(is_missing_worktree_stderr(
            "FATAL: '/W' IS NOT A WORKING TREE"
        ));
        assert!(!is_missing_worktree_stderr(
            "fatal: '/w/x' contains modified or untracked files"
        ));
    }

    #[test]
    fn failure_detail_cases() {
        assert_eq!(failure_detail(None), GENERIC);
        assert_eq!(failure_detail(Some("ref_not_found")), GENERIC);
        assert_eq!(
            failure_detail(Some("worktree_missing_but_registered")),
            "A previous worktree at this folder was deleted without Git's knowledge. Run 'git worktree prune' in the repository, then try again."
        );
        assert_eq!(
            failure_detail(Some("push_rejected_by_remote")),
            "The remote rejected the push. Push this branch from a terminal to see the server's message."
        );
        assert_eq!(
            failure_detail(Some("push_rejected_non_fast_forward")),
            "The remote has commits this branch doesn't have. Pull or rebase, then push again."
        );
        assert_eq!(
            failure_detail(Some("config_locked")),
            "Another Git process kept the repository's config locked. Wait for it to finish, then retry."
        );
    }
}
