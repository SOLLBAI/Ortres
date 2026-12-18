#![allow(dead_code)]

//! Pure git argv builders and output parsers from `listAuthoredPaths`
//! (`apps/server/src/vcs/GitVcsDriver.ts`) and the constants from `VcsDriver.ts`.

use std::collections::{HashMap, HashSet};

/// `CHECKPOINT_DIFF_MAX_OUTPUT_BYTES`: the `maxOutputBytes` of every list below (output over it is an error).
pub const MAX_OUTPUT_BYTES: usize = 10_000_000;
pub const HEAD_MOVES_SCAN_LIMIT: usize = 512;
/// `listRefsContaining` passes at most this many commits to one `for-each-ref`.
pub const CONTAINS_CHUNK: usize = 256;
/// The `timeoutMs` of the HEAD reflog probe.
pub const HEAD_MOVES_TIMEOUT_MS: u64 = 1_000;

/// `["log", "--no-walk=unsorted", "--format=%ct %P", "<turn_start>^{commit}", "<to>^{commit}"]`
pub fn heads_args(turn_start: &str, to_checkpoint_ref: &str) -> Vec<String> {
    vec![
        "log".to_string(),
        "--no-walk=unsorted".to_string(),
        "--format=%ct %P".to_string(),
        format!("{turn_start}^{{commit}}"),
        format!("{to_checkpoint_ref}^{{commit}}"),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heads {
    pub captured_at: String,
    pub start_head: String,
    pub end_head: String,
}

fn js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// The heads parse. `None` is Node's early `return null` (every changed path belongs to the turn).
pub fn parse_heads(stdout: &str) -> Option<Heads> {
    let trimmed = stdout.trim_end_matches(js_space);
    let mut lines = trimmed.split('\n');
    let from_line = lines.next().unwrap_or("");
    let to_line = lines.next().unwrap_or("");
    let mut from_fields = from_line.split(' ');
    let captured_at = from_fields.next().unwrap_or("").to_string();
    let start_head = from_fields.next().unwrap_or("").to_string();
    let mut to_fields = to_line.split(' ');
    let _ = to_fields.next();
    let end_head = to_fields.next().unwrap_or("").to_string();
    if start_head.is_empty() || end_head.is_empty() || start_head == end_head {
        return None;
    }
    Some(Heads {
        captured_at,
        start_head,
        end_head,
    })
}

/// `listLines`'s argv: `["-c", "log.showSignature=false", ...args]`.
pub fn lines_args(args: &[&str]) -> Vec<String> {
    let mut result = vec!["-c".to_string(), "log.showSignature=false".to_string()];
    result.extend(args.iter().map(|arg| (*arg).to_string()));
    result
}

/// `listLines`'s parse: `stdout.split('\n')`, dropping `""` pieces.
pub fn parse_lines(stdout: &str) -> Vec<String> {
    stdout
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// `listPaths`'s argv: `["-c", "diff.relative=false", "-c", "log.showSignature=false", ...args, "--name-only", "-z", "--no-renames", "--no-ext-diff"]`.
pub fn paths_args(args: &[&str]) -> Vec<String> {
    let mut result = vec![
        "-c".to_string(),
        "diff.relative=false".to_string(),
        "-c".to_string(),
        "log.showSignature=false".to_string(),
    ];
    result.extend(args.iter().map(|arg| (*arg).to_string()));
    result.extend(
        ["--name-only", "-z", "--no-renames", "--no-ext-diff"]
            .iter()
            .map(|arg| (*arg).to_string()),
    );
    result
}

/// `listPaths`'s parse: `stdout.split('\0')`, keeping every piece (empty ones too).
pub fn parse_paths(stdout: &str) -> Vec<String> {
    stdout.split('\0').map(str::to_string).collect()
}

/// What Node writes to stdin for a list: the items joined with `'\n'`, then a final `'\n'`.
pub fn stdin_text(items: &[String]) -> String {
    let mut text = items.join("\n");
    text.push('\n');
    text
}

/// `["version"]` (run once; no `-c` prefix).
pub fn version_args() -> Vec<String> {
    vec!["version".to_string()]
}

fn parse_u64_saturating(digits: &str) -> u64 {
    let mut value: u64 = 0;
    for byte in digits.bytes() {
        let digit = u64::from(byte - b'0');
        value = value.saturating_mul(10).saturating_add(digit);
    }
    value
}

/// `gitSupportsRemergeDiff`.
pub fn supports_remerge_diff(version_stdout: &str) -> bool {
    let Some(rest) = version_stdout.strip_prefix("git version ") else {
        return false;
    };
    let bytes = rest.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return false;
    }
    let major = parse_u64_saturating(&rest[..index]);
    if bytes.get(index) != Some(&b'.') {
        return false;
    }
    let minor_start = index + 1;
    let mut minor_end = minor_start;
    while minor_end < bytes.len() && bytes[minor_end].is_ascii_digit() {
        minor_end += 1;
    }
    if minor_end == minor_start {
        return false;
    }
    let minor = parse_u64_saturating(&rest[minor_start..minor_end]);
    major > 2 || (major == 2 && minor >= 36)
}

/// `lines_args(["rev-list", "--max-age=<captured_at>", "<start>..<end>"])`
pub fn recent_commits_args(heads: &Heads) -> Vec<String> {
    let max_age = format!("--max-age={}", heads.captured_at);
    let range = format!("{}..{}", heads.start_head, heads.end_head);
    lines_args(&["rev-list", &max_age, &range])
}

/// `paths_args(["diff", <start_head>, "<turn_start>^{commit}"])`
pub fn start_paths_args(heads: &Heads, turn_start: &str) -> Vec<String> {
    let commit = format!("{turn_start}^{{commit}}");
    paths_args(&["diff", &heads.start_head, &commit])
}

/// `paths_args(["diff", <end_head>, "<to>^{commit}"])`
pub fn end_paths_args(heads: &Heads, to_checkpoint_ref: &str) -> Vec<String> {
    let commit = format!("{to_checkpoint_ref}^{{commit}}");
    paths_args(&["diff", &heads.end_head, &commit])
}

/// `listCommitPaths`' first list. remerge: `paths_args(["log", ...range, "--format=", "--diff-merges=remerge"])`;
/// otherwise `paths_args(["log", ...range, "--format=", "--cc"])`.
pub fn commit_paths_args(remerge: bool, range: &[&str]) -> Vec<String> {
    let mut inner: Vec<&str> = Vec::with_capacity(range.len() + 3);
    inner.push("log");
    inner.extend_from_slice(range);
    inner.push("--format=");
    inner.push(if remerge {
        "--diff-merges=remerge"
    } else {
        "--cc"
    });
    paths_args(&inner)
}

/// The `range` of the scan of commits HEAD lost: `["<end>..<start>"]`.
pub fn lost_range(heads: &Heads) -> Vec<String> {
    vec![format!("{}..{}", heads.end_head, heads.start_head)]
}

/// The `range` of the turn's own commits (fed on stdin): `["--no-walk=unsorted", "--stdin"]`.
pub fn own_range() -> Vec<String> {
    vec!["--no-walk=unsorted".to_string(), "--stdin".to_string()]
}

/// Older git only (`remerge` false). `lines_args(["rev-list", "--merges", "--parents", ...range])`
pub fn merges_args(range: &[&str]) -> Vec<String> {
    let mut inner: Vec<&str> = vec!["rev-list", "--merges", "--parents"];
    inner.extend_from_slice(range);
    lines_args(&inner)
}

/// The parents of one `merges_args` line: its space-separated fields after the first.
pub fn merge_parents(line: &str) -> Vec<String> {
    line.split(' ').skip(1).map(str::to_string).collect()
}

/// `lines_args(["merge-base", "--octopus", ...parents])`; its first line is the base (none: skip that merge).
pub fn merge_base_args(parents: &[String]) -> Vec<String> {
    let mut inner: Vec<&str> = vec!["merge-base", "--octopus"];
    inner.extend(parents.iter().map(String::as_str));
    lines_args(&inner)
}

/// `paths_args(["diff", base, parent])`, one per parent.
pub fn parent_diff_args(base: &str, parent: &str) -> Vec<String> {
    paths_args(&["diff", base, parent])
}

/// The paths more than one parent changed, in first-seen order.
pub fn merge_shared_paths(changed_per_parent: &[Vec<String>]) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for paths in changed_per_parent {
        let mut seen_in_list: HashSet<&str> = HashSet::new();
        for path in paths {
            if path.is_empty() {
                continue;
            }
            if !seen_in_list.insert(path.as_str()) {
                continue;
            }
            if !counts.contains_key(path) {
                order.push(path.clone());
            }
            *counts.entry(path.clone()).or_insert(0) += 1;
        }
    }
    order
        .into_iter()
        .filter(|path| counts.get(path).is_some_and(|count| *count > 1))
        .collect()
}

/// The HEAD reflog probe: `lines_args(["log", "--walk-reflogs", "--max-count=512", "HEAD", "--since=@<captured_at>", "--format=%H %gD %gs"])`.
pub fn head_moves_args(captured_at: &str) -> Vec<String> {
    let max_count = format!("--max-count={HEAD_MOVES_SCAN_LIMIT}");
    let since = format!("--since=@{captured_at}");
    lines_args(&[
        "log",
        "--walk-reflogs",
        &max_count,
        "HEAD",
        &since,
        "--format=%H %gD %gs",
    ])
}

/// `listRefsContaining` step 1: `lines_args(["rev-list", "--no-walk=unsorted", "--parents", "--stdin"])`.
pub fn parents_args() -> Vec<String> {
    lines_args(&["rev-list", "--no-walk=unsorted", "--parents", "--stdin"])
}

/// `listRefsContaining`'s roots: the first field of each line none of whose parents is in `commits`.
pub fn root_commits(lines: &[String], commits: &HashSet<String>) -> Vec<String> {
    let mut roots = Vec::new();
    for line in lines {
        let mut fields = line.split(' ');
        let commit = fields.next().unwrap_or("").to_string();
        if !fields.any(|field| commits.contains(field)) {
            roots.push(commit);
        }
    }
    roots
}

/// `["for-each-ref", "--format=%(refname)", "--contains", c1, "--contains", c2, ..., namespace]` (no `-c` prefix).
pub fn contains_args(chunk: &[String], namespace: &str) -> Vec<String> {
    let mut args = vec![
        "for-each-ref".to_string(),
        "--format=%(refname)".to_string(),
    ];
    for commit in chunk {
        args.push("--contains".to_string());
        args.push(commit.clone());
    }
    args.push(namespace.to_string());
    args
}

/// The revision argument Node uses instead of a ref list when a `for-each-ref` output is not UTF-8:
/// `"--branches"` for `refs/heads`, else `"--remotes"`.
pub fn namespace_revision_arg(namespace: &str) -> &'static str {
    if namespace == "refs/heads" {
        "--branches"
    } else {
        "--remotes"
    }
}

/// `walkReflogs`: `lines_args(["log", "--walk-reflogs", ...revision_args, "--max-age=<captured_at>", "--format=%H %gD %gs", "--ignore-missing", "--stdin"])`.
pub fn walk_reflogs_args(revision_args: &[String], captured_at: &str) -> Vec<String> {
    let max_age = format!("--max-age={captured_at}");
    let mut inner: Vec<&str> = vec!["log", "--walk-reflogs"];
    inner.extend(revision_args.iter().map(String::as_str));
    inner.push(&max_age);
    inner.push("--format=%H %gD %gs");
    inner.push("--ignore-missing");
    inner.push("--stdin");
    lines_args(&inner)
}

/// The revision args of the local walk: `["--exclude=refs/*", "--all", ...local_revision_args]`.
pub fn local_walk_revision_args(local_revision_args: &[String]) -> Vec<String> {
    let mut args = vec!["--exclude=refs/*".to_string(), "--all".to_string()];
    args.extend(local_revision_args.iter().cloned());
    args
}

/// `lines_args(["rev-list", "--max-age=<captured_at>", "--stdin"])`; stdin is the fetched tips then `"^<start_head>"`.
pub fn fetched_commits_args(captured_at: &str) -> Vec<String> {
    let max_age = format!("--max-age={captured_at}");
    lines_args(&["rev-list", &max_age, "--stdin"])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReflogEntry {
    pub commit: String,
    pub fetched: bool,
    pub subject: String,
}

/// `parseCheckpointReflogEntry`.
pub fn parse_reflog_entry(line: &str) -> ReflogEntry {
    let mut fields = line.split(' ');
    let commit = fields.next().unwrap_or("").to_string();
    let selector = fields.next().unwrap_or("");
    let fetched = selector.starts_with("refs/remotes/");
    let subject = fields.collect::<Vec<_>>().join(" ");
    ReflogEntry {
        commit,
        fetched,
        subject,
    }
}

fn is_word_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn starts_with_ascii_ci(text: &str, literal: &str) -> bool {
    text.get(..literal.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(literal))
}

fn ends_with_ascii_ci(text: &str, literal: &str) -> bool {
    if text.len() < literal.len() {
        return false;
    }
    let start = text.len() - literal.len();
    text.get(start..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(literal))
}

fn has_word_boundary_after(text: &str, word_end: usize) -> bool {
    match text[word_end..].chars().next() {
        None => true,
        Some(character) => !is_word_char(character),
    }
}

fn starts_with_keyword_boundary(text: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|keyword| {
        starts_with_ascii_ci(text, keyword) && has_word_boundary_after(text, keyword.len())
    })
}

fn has_state_marker(text: &str) -> bool {
    const MARKERS: [&str; 4] = ["(start): ", "(finish): ", "(abort): ", "(reset): "];
    let limit = text.find(':').unwrap_or(text.len());
    for (position, _) in text.char_indices() {
        if position > limit {
            break;
        }
        if let Some(rest) = text.get(position..)
            && MARKERS
                .iter()
                .any(|marker| starts_with_ascii_ci(rest, marker))
        {
            return true;
        }
    }
    false
}

fn is_fast_forward_move(text: &str) -> bool {
    const KEYWORDS: [&str; 4] = ["merge", "pull", "rebase", "cherry-pick"];
    const SUFFIX: &str = ": fast-forward";
    if !ends_with_ascii_ci(text, SUFFIX) {
        return false;
    }
    let suffix_start = text.len() - SUFFIX.len();
    for keyword in KEYWORDS {
        if !starts_with_ascii_ci(text, keyword) || !has_word_boundary_after(text, keyword.len()) {
            continue;
        }
        let word_end = keyword.len();
        if suffix_start < word_end {
            continue;
        }
        if let Some(middle) = text.get(word_end..suffix_start)
            && !middle.contains('(')
            && !middle.contains(')')
        {
            return true;
        }
    }
    false
}

/// `REF_MOVE_REFLOG_SUBJECT.test(subject)`.
pub fn is_ref_move_subject(subject: &str) -> bool {
    if subject.is_empty() {
        return true;
    }
    if starts_with_keyword_boundary(subject, &["checkout", "reset", "branch", "clone", "fetch"]) {
        return true;
    }
    if has_state_marker(subject) {
        return true;
    }
    is_fast_forward_move(subject)
}

/// `isLocalReflogCreation`.
pub fn is_local_reflog_creation(entry: &ReflogEntry) -> bool {
    !entry.fetched && !is_ref_move_subject(&entry.subject)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn refs(values: &[String]) -> Vec<&str> {
        values.iter().map(String::as_str).collect()
    }

    fn heads() -> Heads {
        Heads {
            captured_at: "1700000000".to_string(),
            start_head: "<H0>".to_string(),
            end_head: "<M>".to_string(),
        }
    }

    #[test]
    fn recognizes_ref_move_reflog_subjects() {
        let moving = [
            "",
            "checkout: moving from main to x",
            "Checkout: x",
            "reset: moving to HEAD~1",
            "branch: Created from HEAD",
            "clone: from https://h/r",
            "fetch: fast-forward",
            "fetch origin: storing head",
            "rebase (start): checkout main",
            "rebase (finish): returning to refs/heads/x",
            "rebase -i (finish): x",
            "pull: Fast-forward",
            "merge feature: Fast-forward",
            "pull --rebase (finish): x",
            "cherry-pick: fast-forward",
            "rebase (ABORT): y",
            "branch",
            "merge: fast-forward",
            "pull origin main: fast-forward",
        ];
        for subject in moving {
            assert!(is_ref_move_subject(subject), "expected move: {subject:?}");
        }
        let local = [
            "checkouts: x",
            "fetching",
            "commit: add file",
            "commit (initial): first",
            "commit (amend): fix",
            "rebase (pick): msg",
            "merge feature: Merge made by the 'ort' strategy.",
            "cherry-picked: fast-forward",
            "merge (x): fast-forward",
            "merge a: fast-forward\n",
            "a:b (start): x",
            "update by push",
            "commit (merge): Merge branch 'x'",
            "commit: (start): x",
        ];
        for subject in local {
            assert!(!is_ref_move_subject(subject), "expected local: {subject:?}");
        }
    }

    #[test]
    fn parses_reflog_entries_and_local_creations() {
        let cases = [
            (
                "abc HEAD@{0} commit: add file",
                ReflogEntry {
                    commit: "abc".to_string(),
                    fetched: false,
                    subject: "commit: add file".to_string(),
                },
                true,
            ),
            (
                "def refs/remotes/origin/main@{1} fetch: fast-forward",
                ReflogEntry {
                    commit: "def".to_string(),
                    fetched: true,
                    subject: "fetch: fast-forward".to_string(),
                },
                false,
            ),
            (
                "ghi HEAD@{2} checkout: moving from a to b",
                ReflogEntry {
                    commit: "ghi".to_string(),
                    fetched: false,
                    subject: "checkout: moving from a to b".to_string(),
                },
                false,
            ),
            (
                "jkl",
                ReflogEntry {
                    commit: "jkl".to_string(),
                    fetched: false,
                    subject: String::new(),
                },
                false,
            ),
            (
                "mno refs/heads/x@{0}  two  spaces",
                ReflogEntry {
                    commit: "mno".to_string(),
                    fetched: false,
                    subject: " two  spaces".to_string(),
                },
                true,
            ),
            (
                "pqr refs/remotes/o/m@{0} update by push",
                ReflogEntry {
                    commit: "pqr".to_string(),
                    fetched: true,
                    subject: "update by push".to_string(),
                },
                false,
            ),
        ];
        for (line, expected, local) in cases {
            let entry = parse_reflog_entry(line);
            assert_eq!(entry, expected);
            assert_eq!(is_local_reflog_creation(&entry), local);
        }
    }

    #[test]
    fn detects_remerge_diff_support() {
        assert!(supports_remerge_diff("git version 2.36.0"));
        assert!(!supports_remerge_diff("git version 2.35.9.windows.1"));
        assert!(supports_remerge_diff("git version 3.0.0"));
        assert!(supports_remerge_diff("git version 2.45.1.windows.1"));
        assert!(!supports_remerge_diff("git  version 2.40"));
        assert!(!supports_remerge_diff("version 2.40"));
        assert!(!supports_remerge_diff("git version 2.x"));
    }

    #[test]
    fn parses_heads() {
        assert_eq!(
            parse_heads("1700000000 aaa\n1700000100 bbb\n"),
            Some(Heads {
                captured_at: "1700000000".to_string(),
                start_head: "aaa".to_string(),
                end_head: "bbb".to_string(),
            })
        );
        assert_eq!(parse_heads("1700000000 aaa\n1700000100 aaa\n"), None);
        assert_eq!(parse_heads("1700000000\n1700000100 bbb\n"), None);
        assert_eq!(parse_heads("1700000000 aaa\n"), None);
        assert_eq!(
            parse_heads("1700000000 aaa p2\n1700000100 bbb p3\n"),
            Some(Heads {
                captured_at: "1700000000".to_string(),
                start_head: "aaa".to_string(),
                end_head: "bbb".to_string(),
            })
        );
        assert_eq!(parse_heads(""), None);
    }

    #[test]
    fn keeps_root_commits_whose_parents_are_not_candidates() {
        let lines = strings(&["c3 c2", "c2 c1", "c1 c0", "m1 c3 x9", "x9"]);
        let commits = HashSet::from([
            "c1".to_string(),
            "c2".to_string(),
            "c3".to_string(),
            "m1".to_string(),
        ]);
        assert_eq!(root_commits(&lines, &commits), strings(&["c1", "x9"]));
    }

    #[test]
    fn finds_paths_changed_by_more_than_one_parent() {
        let changed = vec![
            strings(&["a", "b", "", "a"]),
            strings(&["b", "c"]),
            strings(&["c", "a"]),
        ];
        assert_eq!(merge_shared_paths(&changed), strings(&["a", "b", "c"]));
    }

    #[test]
    fn parses_lines_paths_and_builds_stdin() {
        assert_eq!(parse_lines("a\n\nb\n"), strings(&["a", "b"]));
        assert_eq!(parse_paths("wip.txt\0"), strings(&["wip.txt", ""]));
        assert_eq!(stdin_text(&strings(&["<U1>", "^<H0>"])), "<U1>\n^<H0>\n");
    }

    #[test]
    fn builds_recorded_list_authored_paths_arguments() {
        let heads = heads();
        assert_eq!(
            heads_args("refs/t3/cp/0", "refs/t3/cp/1"),
            strings(&[
                "log",
                "--no-walk=unsorted",
                "--format=%ct %P",
                "refs/t3/cp/0^{commit}",
                "refs/t3/cp/1^{commit}",
            ])
        );
        assert_eq!(version_args(), strings(&["version"]));
        assert_eq!(
            start_paths_args(&heads, "refs/t3/cp/0"),
            strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "log.showSignature=false",
                "diff",
                "<H0>",
                "refs/t3/cp/0^{commit}",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
        );
        assert_eq!(
            recent_commits_args(&heads),
            strings(&[
                "-c",
                "log.showSignature=false",
                "rev-list",
                "--max-age=1700000000",
                "<H0>..<M>",
            ])
        );
        assert_eq!(
            commit_paths_args(true, &refs(&lost_range(&heads))),
            strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "log.showSignature=false",
                "log",
                "<M>..<H0>",
                "--format=",
                "--diff-merges=remerge",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
        );
        assert_eq!(
            end_paths_args(&heads, "refs/t3/cp/1"),
            strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "log.showSignature=false",
                "diff",
                "<M>",
                "refs/t3/cp/1^{commit}",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
        );
        assert_eq!(
            head_moves_args("1700000000"),
            strings(&[
                "-c",
                "log.showSignature=false",
                "log",
                "--walk-reflogs",
                "--max-count=512",
                "HEAD",
                "--since=@1700000000",
                "--format=%H %gD %gs",
            ])
        );
        assert_eq!(
            parents_args(),
            strings(&[
                "-c",
                "log.showSignature=false",
                "rev-list",
                "--no-walk=unsorted",
                "--parents",
                "--stdin",
            ])
        );
        assert_eq!(
            contains_args(&strings(&["<U1>"]), "refs/remotes"),
            strings(&[
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                "<U1>",
                "refs/remotes",
            ])
        );
        assert_eq!(
            walk_reflogs_args(&[], "1700000000"),
            strings(&[
                "-c",
                "log.showSignature=false",
                "log",
                "--walk-reflogs",
                "--max-age=1700000000",
                "--format=%H %gD %gs",
                "--ignore-missing",
                "--stdin",
            ])
        );
        assert_eq!(
            fetched_commits_args("1700000000"),
            strings(&[
                "-c",
                "log.showSignature=false",
                "rev-list",
                "--max-age=1700000000",
                "--stdin",
            ])
        );
        assert_eq!(
            walk_reflogs_args(&local_walk_revision_args(&[]), "1700000000"),
            strings(&[
                "-c",
                "log.showSignature=false",
                "log",
                "--walk-reflogs",
                "--exclude=refs/*",
                "--all",
                "--max-age=1700000000",
                "--format=%H %gD %gs",
                "--ignore-missing",
                "--stdin",
            ])
        );
        assert_eq!(
            commit_paths_args(true, &refs(&own_range())),
            strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "log.showSignature=false",
                "log",
                "--no-walk=unsorted",
                "--stdin",
                "--format=",
                "--diff-merges=remerge",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
        );
    }

    #[test]
    fn builds_older_git_arguments() {
        let range = ["<M>..<H0>"];
        assert_eq!(
            commit_paths_args(false, &range),
            strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "log.showSignature=false",
                "log",
                "<M>..<H0>",
                "--format=",
                "--cc",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
        );
        assert_eq!(
            merges_args(&range),
            strings(&[
                "-c",
                "log.showSignature=false",
                "rev-list",
                "--merges",
                "--parents",
                "<M>..<H0>",
            ])
        );
        assert_eq!(merge_parents("m p1 p2"), strings(&["p1", "p2"]));
        assert_eq!(
            merge_base_args(&strings(&["p1", "p2"])),
            strings(&[
                "-c",
                "log.showSignature=false",
                "merge-base",
                "--octopus",
                "p1",
                "p2",
            ])
        );
        assert_eq!(
            parent_diff_args("b", "p1"),
            strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "log.showSignature=false",
                "diff",
                "b",
                "p1",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
        );
        assert_eq!(
            contains_args(&strings(&["a", "b"]), "refs/heads"),
            strings(&[
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                "a",
                "--contains",
                "b",
                "refs/heads",
            ])
        );
        assert_eq!(namespace_revision_arg("refs/heads"), "--branches");
        assert_eq!(namespace_revision_arg("refs/remotes"), "--remotes");
    }

    #[test]
    fn exposes_the_workflow_constants() {
        assert_eq!(MAX_OUTPUT_BYTES, 10_000_000);
        assert_eq!(HEAD_MOVES_SCAN_LIMIT, 512);
        assert_eq!(CONTAINS_CHUNK, 256);
        assert_eq!(HEAD_MOVES_TIMEOUT_MS, 1_000);
    }
}
