#![allow(dead_code)]

/// `GitCommandFailureReason` in packages/contracts/src/git.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFailureReason {
    AuthenticationFailed,
    BranchAlreadyExists,
    BranchCheckedOutInWorktree,
    ConfigLocked,
    HostKeyUnverified,
    NotARepository,
    PathAlreadyExists,
    PushRejectedByRemote,
    PushRejectedNonFastForward,
    RefNameConflict,
    RefNotFound,
    RemoteUnreachable,
    TagWouldBeClobbered,
    WorktreeMissingButRegistered,
}

impl GitFailureReason {
    /// The wire literal, e.g. `"authentication_failed"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthenticationFailed => "authentication_failed",
            Self::BranchAlreadyExists => "branch_already_exists",
            Self::BranchCheckedOutInWorktree => "branch_checked_out_in_worktree",
            Self::ConfigLocked => "config_locked",
            Self::HostKeyUnverified => "host_key_unverified",
            Self::NotARepository => "not_a_repository",
            Self::PathAlreadyExists => "path_already_exists",
            Self::PushRejectedByRemote => "push_rejected_by_remote",
            Self::PushRejectedNonFastForward => "push_rejected_non_fast_forward",
            Self::RefNameConflict => "ref_name_conflict",
            Self::RefNotFound => "ref_not_found",
            Self::RemoteUnreachable => "remote_unreachable",
            Self::TagWouldBeClobbered => "tag_would_be_clobbered",
            Self::WorktreeMissingButRegistered => "worktree_missing_but_registered",
        }
    }
}

/// JavaScript's `\s`.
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

/// `isNonRepositoryGitStderr`.
pub fn is_non_repository_stderr(stderr: &str) -> bool {
    let normalized = stderr.to_lowercase();
    normalized.contains("not a git repository")
        || normalized.contains("gitfile does not point to a valid repository")
}

fn is_diagnostic_line(line: &str) -> bool {
    if line.starts_with("fatal:") || line.starts_with("error:") {
        return true;
    }
    if let Some(rest) = line.strip_prefix('!') {
        return rest.chars().next().is_some_and(is_js_space);
    }
    let mut rest = line;
    let mut saw_space = false;
    while let Some(c) = rest.chars().next() {
        if !is_js_space(c) {
            break;
        }
        saw_space = true;
        rest = &rest[c.len_utf8()..];
    }
    if !saw_space {
        return false;
    }
    let Some(after_bang) = rest.strip_prefix('!') else {
        return false;
    };
    after_bang.chars().next().is_some_and(is_js_space)
}

fn is_ssh_transport_refusal(line: &str) -> bool {
    if line.starts_with("remote:") {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    [
        "permission denied (publickey",
        "permission denied (password",
        "permission denied (keyboard-interactive",
        "permission denied, please try again",
        "host key verification failed",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

/// "A then B" within one line: the first `A` followed by at least one character, then the last `B`.
fn has_a_then_b(text: &str, a: &str, b: &str) -> bool {
    let Some(i) = text.find(a) else {
        return false;
    };
    let Some(j) = text.rfind(b) else {
        return false;
    };
    j > i + a.len()
}

fn has_ref_name_conflict(line: &str) -> bool {
    let mut search = 0;
    while let Some(rest) = line.get(search..) {
        let Some(relative) = rest.find("'refs/") else {
            return false;
        };
        let i = search + relative;
        let after = i + 6;
        if let Some(tail) = line.get(after..)
            && let Some(relative_quote) = tail.find('\'')
        {
            let k = after + relative_quote;
            if k > after
                && line
                    .get(k..)
                    .is_some_and(|text| text.starts_with("' exists; cannot create 'refs/"))
            {
                return true;
            }
        }
        search = i + 1;
    }
    false
}

fn has_permission_denied_list(line: &str) -> bool {
    let marker = "permission denied (";
    let bytes = line.as_bytes();
    let mut search = 0;
    while let Some(rest) = line.get(search..) {
        let Some(relative) = rest.find(marker) else {
            return false;
        };
        let i = search + relative;
        let mut j = i + marker.len();
        loop {
            let word_start = j;
            while j < bytes.len() && (bytes[j].is_ascii_lowercase() || bytes[j] == b'-') {
                j += 1;
            }
            if j == word_start {
                break;
            }
            match bytes.get(j) {
                Some(b')') => return true,
                Some(b',') => {
                    j += 1;
                }
                _ => break,
            }
        }
        search = i + 1;
    }
    false
}

fn has_fatal_quoted_already_exists(lower_diagnostics: &str) -> bool {
    let marker = "fatal: '";
    let mut search = 0;
    while let Some(rest) = lower_diagnostics.get(search..) {
        let Some(relative) = rest.find(marker) else {
            return false;
        };
        let i = search + relative;
        let after = i + marker.len();
        if let Some(tail) = lower_diagnostics.get(after..)
            && let Some(relative_quote) = tail.find('\'')
        {
            let k = after + relative_quote;
            if k > after
                && lower_diagnostics
                    .get(k..)
                    .is_some_and(|text| text.starts_with("' already exists"))
            {
                return true;
            }
        }
        search = i + 1;
    }
    false
}

fn is_not_a_commit_line(line: &str) -> bool {
    if !line.starts_with("error: ") {
        return false;
    }
    line.get(8..).is_some_and(|rest| {
        rest.contains(", not a commit") || rest.contains("expected commit type")
    })
}

fn is_ref_not_found_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("fatal: ") else {
        return false;
    };
    if [
        "invalid reference: ",
        "not a valid object name",
        "needed a single revision",
        "bad revision ",
    ]
    .iter()
    .any(|prefix| rest.starts_with(prefix))
    {
        return true;
    }
    if !rest.starts_with('\'') {
        return false;
    }
    let middle = "' is not a commit and a branch '";
    let Some(after_open_quote) = rest.get(2..) else {
        return false;
    };
    let Some(relative_middle) = after_open_quote.find(middle) else {
        return false;
    };
    let middle_start = 2 + relative_middle;
    let middle_end = middle_start + middle.len();
    let Some(end_start) = rest.rfind("' cannot be created from it") else {
        return false;
    };
    end_start > middle_end
}

fn stripped_push_line(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches([' ', '\t']);
    let after_bang = rest.strip_prefix('!')?;
    let after_spaces = after_bang.trim_start_matches([' ', '\t']);
    if after_spaces.len() == after_bang.len() {
        return None;
    }
    Some(after_spaces)
}

fn is_push_rejected_by_remote_line(line: &str) -> bool {
    stripped_push_line(line).is_some_and(|rest| rest.starts_with("[remote rejected]"))
}

fn is_rejected_non_fast_forward_line(line: &str) -> bool {
    let Some(rest) = stripped_push_line(line) else {
        return false;
    };
    let Some(after_rejected) = rest.strip_prefix("[rejected]") else {
        return false;
    };
    after_rejected.contains("(non-fast-forward)") || after_rejected.contains("(fetch first)")
}

/// `classifyGitFailure`.
pub fn classify(stderr: &str) -> Option<GitFailureReason> {
    let mut kept = Vec::new();
    for piece in stderr.split('\n') {
        let line = piece.strip_suffix('\r').unwrap_or(piece);
        if is_diagnostic_line(line) || is_ssh_transport_refusal(line) {
            kept.push(line);
        }
    }
    let diagnostics = kept.join("\n");
    if diagnostics.is_empty() {
        return None;
    }
    if is_non_repository_stderr(&diagnostics) {
        return Some(GitFailureReason::NotARepository);
    }

    let lines: Vec<&str> = diagnostics.split('\n').collect();
    let lowered: Vec<String> = lines.iter().map(|line| line.to_ascii_lowercase()).collect();
    let any_lower = |check: &dyn Fn(&str) -> bool| lowered.iter().any(|line| check(line));

    if any_lower(&|line| line.contains("would clobber existing tag")) {
        return Some(GitFailureReason::TagWouldBeClobbered);
    }
    if any_lower(&|line| line.contains("is a missing but already registered worktree")) {
        return Some(GitFailureReason::WorktreeMissingButRegistered);
    }
    if any_lower(&|line| {
        line.contains("is already used by worktree at")
            || line.contains("is already checked out at")
    }) {
        return Some(GitFailureReason::BranchCheckedOutInWorktree);
    }
    if any_lower(&|line| has_a_then_b(line, "a branch named ", " already exists")) {
        return Some(GitFailureReason::BranchAlreadyExists);
    }
    if any_lower(&has_ref_name_conflict) {
        return Some(GitFailureReason::RefNameConflict);
    }
    if any_lower(&|line| has_a_then_b(line, "could not lock config file ", ": file exists")) {
        return Some(GitFailureReason::ConfigLocked);
    }
    if any_lower(&|line| {
        line.contains("authentication failed")
            || line.contains("could not read username")
            || line.contains("could not read password")
            || line.contains("permission denied, please try again")
            || has_permission_denied_list(line)
    }) {
        return Some(GitFailureReason::AuthenticationFailed);
    }
    if any_lower(&|line| line.contains("host key verification failed")) {
        return Some(GitFailureReason::HostKeyUnverified);
    }
    if any_lower(&|line| {
        line.contains("could not read from remote repository")
            || line.contains("does not appear to be a git repository")
            || has_a_then_b(line, "repository ", " not found")
    }) {
        return Some(GitFailureReason::RemoteUnreachable);
    }
    let lowered_diagnostics = diagnostics.to_ascii_lowercase();
    if has_fatal_quoted_already_exists(&lowered_diagnostics)
        || any_lower(&|line| has_a_then_b(line, "destination path ", " already exists"))
    {
        return Some(GitFailureReason::PathAlreadyExists);
    }
    if any_lower(&is_ref_not_found_line) && !any_lower(&is_not_a_commit_line) {
        return Some(GitFailureReason::RefNotFound);
    }
    if any_lower(&is_push_rejected_by_remote_line) {
        return Some(GitFailureReason::PushRejectedByRemote);
    }
    if lowered.iter().enumerate().any(|(index, line)| {
        is_rejected_non_fast_forward_line(line)
            && lowered
                .iter()
                .skip(index + 1)
                .any(|later| later.starts_with("error: failed to push some refs"))
    }) {
        return Some(GitFailureReason::PushRejectedNonFastForward);
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn classifies_stderr_examples() {
        let cases: &[(&str, Option<&str>)] = &[
            (
                "fatal: would clobber existing tag",
                Some("tag_would_be_clobbered"),
            ),
            (
                "fatal: '/w/feature' is a missing but already registered worktree;\nuse 'add -f' to override, or 'prune' or 'remove' to clear",
                Some("worktree_missing_but_registered"),
            ),
            (
                "fatal: 'main' is already used by worktree at '/repo'",
                Some("branch_checked_out_in_worktree"),
            ),
            (
                "fatal: 'main' is already checked out at '/repo'",
                Some("branch_checked_out_in_worktree"),
            ),
            (
                "fatal: a branch named 'feature' already exists",
                Some("branch_already_exists"),
            ),
            (
                "fatal: a branch named 'x' already exists\r\n",
                Some("branch_already_exists"),
            ),
            (
                "error: 'refs/heads/feature' exists; cannot create 'refs/heads/feature/x'\nfatal: cannot lock ref 'refs/heads/feature/x'",
                Some("ref_name_conflict"),
            ),
            (
                "error: could not lock config file .git/config: File exists",
                Some("config_locked"),
            ),
            (
                "fatal: Authentication failed for 'https://example.com/repo.git/'",
                Some("authentication_failed"),
            ),
            (
                "fatal: could not read Username for 'https://example.com': terminal prompts disabled",
                Some("authentication_failed"),
            ),
            (
                "git@example.invalid: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                Some("authentication_failed"),
            ),
            (
                "git@example.invalid: Permission denied (publickey,password).",
                Some("authentication_failed"),
            ),
            (
                "Permission denied, please try again.",
                Some("authentication_failed"),
            ),
            (
                "authentication failed\nPermission denied (publickey).\nHost key verification failed.",
                Some("authentication_failed"),
            ),
            (
                "Host key verification failed.\nfatal: Could not read from remote repository.",
                Some("host_key_unverified"),
            ),
            (
                "fatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights",
                Some("remote_unreachable"),
            ),
            (
                "fatal: 'origin' does not appear to be a git repository",
                Some("remote_unreachable"),
            ),
            (
                "remote: Repository not found.\nfatal: repository 'https://example.com/x.git/' not found",
                Some("remote_unreachable"),
            ),
            (
                "fatal: '/w/feature' already exists",
                Some("path_already_exists"),
            ),
            (
                "fatal: destination path 'repo' already exists and is not an empty directory.",
                Some("path_already_exists"),
            ),
            ("fatal: invalid reference: nope", Some("ref_not_found")),
            ("fatal: Needed a single revision", Some("ref_not_found")),
            (
                "error: object 1234abcd is a tree, not a commit\nfatal: not a valid object name: 1234abcd",
                None,
            ),
            (
                "fatal: not a git repository (or any of the parent directories): .git",
                Some("not_a_repository"),
            ),
            (
                "fatal: gitfile does not point to a valid repository",
                Some("not_a_repository"),
            ),
            (
                "remote: Unable to determine if workflow can be created; workflow scope may be required.\nTo /tmp/origin.git\n ! [remote rejected] private-branch -> private-branch (workflow scope may be required.)\nerror: failed to push some refs to '/tmp/origin.git'",
                Some("push_rejected_by_remote"),
            ),
            (
                "To /tmp/origin.git\n ! [rejected]        private-branch -> private-branch (non-fast-forward)\nerror: failed to push some refs to '/tmp/origin.git'",
                Some("push_rejected_non_fast_forward"),
            ),
            (" ! [rejected]        main -> main (non-fast-forward)", None),
            (
                "remote: authentication failed\nremote: Permission denied (publickey).",
                None,
            ),
            (
                "fatal: cannot open backup file: Permission denied (os error 13)",
                None,
            ),
            ("fatal: unexpected remote failure", None),
            ("", None),
        ];

        for (input, expected) in cases {
            assert_eq!(
                classify(input).map(GitFailureReason::as_str),
                *expected,
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn non_repository_check_is_case_insensitive() {
        assert!(is_non_repository_stderr("FATAL: Not A Git Repository"));
        assert!(!is_non_repository_stderr("fatal: bad revision"));
    }

    #[test]
    fn wire_literals_match_contract() {
        assert_eq!(
            GitFailureReason::AuthenticationFailed.as_str(),
            "authentication_failed"
        );
        assert_eq!(
            GitFailureReason::BranchAlreadyExists.as_str(),
            "branch_already_exists"
        );
        assert_eq!(
            GitFailureReason::BranchCheckedOutInWorktree.as_str(),
            "branch_checked_out_in_worktree"
        );
        assert_eq!(GitFailureReason::ConfigLocked.as_str(), "config_locked");
        assert_eq!(
            GitFailureReason::HostKeyUnverified.as_str(),
            "host_key_unverified"
        );
        assert_eq!(
            GitFailureReason::NotARepository.as_str(),
            "not_a_repository"
        );
        assert_eq!(
            GitFailureReason::PathAlreadyExists.as_str(),
            "path_already_exists"
        );
        assert_eq!(
            GitFailureReason::PushRejectedByRemote.as_str(),
            "push_rejected_by_remote"
        );
        assert_eq!(
            GitFailureReason::PushRejectedNonFastForward.as_str(),
            "push_rejected_non_fast_forward"
        );
        assert_eq!(
            GitFailureReason::RefNameConflict.as_str(),
            "ref_name_conflict"
        );
        assert_eq!(GitFailureReason::RefNotFound.as_str(), "ref_not_found");
        assert_eq!(
            GitFailureReason::RemoteUnreachable.as_str(),
            "remote_unreachable"
        );
        assert_eq!(
            GitFailureReason::TagWouldBeClobbered.as_str(),
            "tag_would_be_clobbered"
        );
        assert_eq!(
            GitFailureReason::WorktreeMissingButRegistered.as_str(),
            "worktree_missing_but_registered"
        );
    }
}
