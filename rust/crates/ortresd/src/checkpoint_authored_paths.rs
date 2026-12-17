#![allow(dead_code)]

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
        "log".to_owned(),
        "--no-walk=unsorted".to_owned(),
        "--format=%ct %P".to_owned(),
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

fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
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
    let trimmed = stdout.trim_end_matches(js_is_space);
    let mut lines = trimmed.split('\n');
    let from_line = lines.next().unwrap_or("");
    let to_line = lines.next().unwrap_or("");
    let mut from_fields = from_line.split(' ');
    let captured_at = from_fields.next().unwrap_or("");
    let start_head = from_fields.next().unwrap_or("");
    let mut to_fields = to_line.split(' ');
    let _ = to_fields.next();
    let end_head = to_fields.next().unwrap_or("");
    if start_head.is_empty() || end_head.is_empty() || start_head == end_head {
        return None;
    }
    Some(Heads {
        captured_at: captured_at.to_owned(),
        start_head: start_head.to_owned(),
        end_head: end_head.to_owned(),
    })
}

/// `listLines`'s argv: `["-c", "log.showSignature=false", ...args]`.
pub fn lines_args(args: &[&str]) -> Vec<String> {
    let mut result = vec!["-c".to_owned(), "log.showSignature=false".to_owned()];
    result.extend(args.iter().map(|value| (*value).to_owned()));
    result
}

/// `listLines`'s parse: `stdout.split('\n')`, dropping `""` pieces.
pub fn parse_lines(stdout: &str) -> Vec<String> {
    stdout
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `listPaths`'s argv: `["-c", "diff.relative=false", "-c", "log.showSignature=false", ...args, "--name-only", "-z", "--no-renames", "--no-ext-diff"]`.
pub fn paths_args(args: &[&str]) -> Vec<String> {
    let mut result = vec![
        "-c".to_owned(),
        "diff.relative=false".to_owned(),
        "-c".to_owned(),
        "log.showSignature=false".to_owned(),
    ];
    result.extend(args.iter().map(|value| (*value).to_owned()));
    result.extend(
        ["--name-only", "-z", "--no-renames", "--no-ext-diff"]
            .iter()
            .map(|value| (*value).to_owned()),
    );
    result
}

/// `listPaths`'s parse: `stdout.split('\0')`, keeping every piece (empty ones too).
pub fn parse_paths(stdout: &str) -> Vec<String> {
    stdout.split('\0').map(str::to_owned).collect()
}

/// What Node writes to stdin for a list: the items joined with `'\n'`, then a final `'\n'`.
pub fn stdin_text(items: &[String]) -> String {
    let mut text = items.join("\n");
    text.push('\n');
    text
}

/// `["version"]` (run once; no `-c` prefix).
pub fn version_args() -> Vec<String> {
    vec!["version".to_owned()]
}

fn parse_saturating_u64(digits: &str) -> u64 {
    digits.parse::<u64>().unwrap_or(u64::MAX)
}

/// `gitSupportsRemergeDiff`.
pub fn supports_remerge_diff(version_stdout: &str) -> bool {
    let Some(rest) = version_stdout.strip_prefix("git version ") else {
        return false;
    };
    let bytes = rest.as_bytes();
    let major_len = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if major_len == 0 || bytes.get(major_len) != Some(&b'.') {
        return false;
    }
    let after_dot = rest.get(major_len + 1..).unwrap_or("");
    let minor_len = after_dot
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if minor_len == 0 {
        return false;
    }
    let major = parse_saturating_u64(rest.get(..major_len).unwrap_or(""));
    let minor = parse_saturating_u64(after_dot.get(..minor_len).unwrap_or(""));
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
    let target = format!("{turn_start}^{{commit}}");
    paths_args(&["diff", &heads.start_head, &target])
}

/// `paths_args(["diff", <end_head>, "<to>^{commit}"])`
pub fn end_paths_args(heads: &Heads, to_checkpoint_ref: &str) -> Vec<String> {
    let target = format!("{to_checkpoint_ref}^{{commit}}");
    paths_args(&["diff", &heads.end_head, &target])
}

/// `listCommitPaths`' first list. remerge: `paths_args(["log", ...range, "--format=", "--diff-merges=remerge"])`;
/// otherwise `paths_args(["log", ...range, "--format=", "--cc"])`.
pub fn commit_paths_args(remerge: bool, range: &[&str]) -> Vec<String> {
    let mut args = vec!["log"];
    args.extend_from_slice(range);
    args.push("--format=");
    args.push(if remerge {
        "--diff-merges=remerge"
    } else {
        "--cc"
    });
    paths_args(&args)
}

/// The `range` of the scan of commits HEAD lost: `["<end>..<start>"]`.
pub fn lost_range(heads: &Heads) -> Vec<String> {
    vec![format!("{}..{}", heads.end_head, heads.start_head)]
}

/// The `range` of the turn's own commits (fed on stdin): `["--no-walk=unsorted", "--stdin"]`.
pub fn own_range() -> Vec<String> {
    vec!["--no-walk=unsorted".to_owned(), "--stdin".to_owned()]
}

/// Older git only (`remerge` false). `lines_args(["rev-list", "--merges", "--parents", ...range])`
pub fn merges_args(range: &[&str]) -> Vec<String> {
    let mut args = vec!["rev-list", "--merges", "--parents"];
    args.extend_from_slice(range);
    lines_args(&args)
}

/// The parents of one `merges_args` line: its space-separated fields after the first.
pub fn merge_parents(line: &str) -> Vec<String> {
    line.split(' ').skip(1).map(str::to_owned).collect()
}

/// `lines_args(["merge-base", "--octopus", ...parents])`; its first line is the base (none: skip that merge).
pub fn merge_base_args(parents: &[String]) -> Vec<String> {
    let mut args = vec!["merge-base", "--octopus"];
    args.extend(parents.iter().map(String::as_str));
    lines_args(&args)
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
        let mut seen: HashSet<&str> = HashSet::new();
        for path in paths {
            if path.is_empty() || !seen.insert(path.as_str()) {
                continue;
            }
            if let Some(count) = counts.get_mut(path.as_str()) {
                *count += 1;
            } else {
                counts.insert(path.clone(), 1);
                order.push(path.clone());
            }
        }
    }
    order
        .into_iter()
        .filter(|path| counts.get(path.as_str()).copied().unwrap_or(0) > 1)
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
        let commit = fields.next().unwrap_or("");
        if fields.any(|parent| commits.contains(parent)) {
            continue;
        }
        roots.push(commit.to_owned());
    }
    roots
}

/// `["for-each-ref", "--format=%(refname)", "--contains", c1, "--contains", c2, ..., namespace]` (no `-c` prefix).
pub fn contains_args(chunk: &[String], namespace: &str) -> Vec<String> {
    let mut args = vec!["for-each-ref".to_owned(), "--format=%(refname)".to_owned()];
    for commit in chunk {
        args.push("--contains".to_owned());
        args.push(commit.clone());
    }
    args.push(namespace.to_owned());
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
    let mut args = vec!["log", "--walk-reflogs"];
    args.extend(revision_args.iter().map(String::as_str));
    args.push(&max_age);
    args.push("--format=%H %gD %gs");
    args.push("--ignore-missing");
    args.push("--stdin");
    lines_args(&args)
}

/// The revision args of the local walk: `["--exclude=refs/*", "--all", ...local_revision_args]`.
pub fn local_walk_revision_args(local_revision_args: &[String]) -> Vec<String> {
    let mut args = vec!["--exclude=refs/*".to_owned(), "--all".to_owned()];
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
    let fields: Vec<&str> = line.split(' ').collect();
    let commit = fields.first().copied().unwrap_or("");
    let selector = fields.get(1).copied().unwrap_or("");
    let subject = fields.iter().skip(2).copied().collect::<Vec<_>>().join(" ");
    ReflogEntry {
        commit: commit.to_owned(),
        fetched: selector.starts_with("refs/remotes/"),
        subject,
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn matched_leading_word(subject: &str, words: &[&str]) -> Option<usize> {
    for word in words {
        let Some(prefix) = subject.get(..word.len()) else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case(word) {
            continue;
        }
        let boundary = match subject.as_bytes().get(word.len()) {
            None => true,
            Some(byte) => !is_word_byte(*byte),
        };
        if boundary {
            return Some(word.len());
        }
    }
    None
}

fn starts_with_pattern_at(subject: &str, at: usize, pattern: &str) -> bool {
    let Some(bytes) = subject.as_bytes().get(at..at.saturating_add(pattern.len())) else {
        return false;
    };
    bytes.eq_ignore_ascii_case(pattern.as_bytes())
}

fn has_fast_forward_suffix(subject: &str, word_len: usize) -> bool {
    let suffix = ": fast-forward";
    if subject.len() < word_len + suffix.len() {
        return false;
    }
    let suffix_start = subject.len() - suffix.len();
    if !starts_with_pattern_at(subject, suffix_start, suffix) {
        return false;
    }
    subject
        .get(word_len..suffix_start)
        .is_some_and(|between| !between.contains('(') && !between.contains(')'))
}

/// `REF_MOVE_REFLOG_SUBJECT.test(subject)`.
pub fn is_ref_move_subject(subject: &str) -> bool {
    if subject.is_empty() {
        return true;
    }
    if matched_leading_word(subject, &["checkout", "reset", "branch", "clone", "fetch"]).is_some() {
        return true;
    }
    for (at, _) in subject.match_indices('(') {
        if subject.get(..at).is_some_and(|before| before.contains(':')) {
            break;
        }
        if ["(start): ", "(finish): ", "(abort): ", "(reset): "]
            .iter()
            .any(|pattern| starts_with_pattern_at(subject, at, pattern))
        {
            return true;
        }
    }
    if let Some(word_len) =
        matched_leading_word(subject, &["merge", "pull", "rebase", "cherry-pick"])
    {
        return has_fast_forward_suffix(subject, word_len);
    }
    false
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
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn recognizes_ref_move_reflog_subjects() {
        let matching = [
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
        for subject in matching {
            assert!(
                is_ref_move_subject(subject),
                "expected true for {subject:?}"
            );
        }
        let not_matching = [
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
        for subject in not_matching {
            assert!(
                !is_ref_move_subject(subject),
                "expected false for {subject:?}"
            );
        }
    }

    #[test]
    fn parses_reflog_entries_and_local_creations() {
        let cases: &[(&str, (&str, bool, &str), bool)] = &[
            (
                "abc HEAD@{0} commit: add file",
                ("abc", false, "commit: add file"),
                true,
            ),
            (
                "def refs/remotes/origin/main@{1} fetch: fast-forward",
                ("def", true, "fetch: fast-forward"),
                false,
            ),
            (
                "ghi HEAD@{2} checkout: moving from a to b",
                ("ghi", false, "checkout: moving from a to b"),
                false,
            ),
            ("jkl", ("jkl", false, ""), false),
            (
                "mno refs/heads/x@{0}  two  spaces",
                ("mno", false, " two  spaces"),
                true,
            ),
            (
                "pqr refs/remotes/o/m@{0} update by push",
                ("pqr", true, "update by push"),
                false,
            ),
        ];
        for (line, expected, local) in cases {
            let entry = parse_reflog_entry(line);
            assert_eq!(
                entry,
                ReflogEntry {
                    commit: expected.0.to_owned(),
                    fetched: expected.1,
                    subject: expected.2.to_owned(),
                },
                "line={line:?}"
            );
            assert_eq!(is_local_reflog_creation(&entry), *local, "line={line:?}");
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
                captured_at: "1700000000".to_owned(),
                start_head: "aaa".to_owned(),
                end_head: "bbb".to_owned(),
            })
        );
        assert_eq!(parse_heads("1700000000 aaa\n1700000100 aaa\n"), None);
        assert_eq!(parse_heads("1700000000\n1700000100 bbb\n"), None);
        assert_eq!(parse_heads("1700000000 aaa\n"), None);
        assert_eq!(
            parse_heads("1700000000 aaa p2\n1700000100 bbb p3\n"),
            Some(Heads {
                captured_at: "1700000000".to_owned(),
                start_head: "aaa".to_owned(),
                end_head: "bbb".to_owned(),
            })
        );
        assert_eq!(parse_heads(""), None);
    }

    #[test]
    fn finds_root_commits_and_merge_shared_paths() {
        let commits: HashSet<String> = ["c1", "c2", "c3", "m1"]
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        let lines = strings(&["c3 c2", "c2 c1", "c1 c0", "m1 c3 x9", "x9"]);
        assert_eq!(root_commits(&lines, &commits), strings(&["c1", "x9"]));

        let changed = vec![
            strings(&["a", "b", "", "a"]),
            strings(&["b", "c"]),
            strings(&["c", "a"]),
        ];
        assert_eq!(merge_shared_paths(&changed), strings(&["a", "b", "c"]));
    }

    #[test]
    fn parses_lines_paths_and_stdin_text() {
        assert_eq!(parse_lines("a\n\nb\n"), strings(&["a", "b"]));
        assert_eq!(parse_paths("wip.txt\0"), strings(&["wip.txt", ""]));
        assert_eq!(stdin_text(&strings(&["<U1>", "^<H0>"])), "<U1>\n^<H0>\n");
    }

    #[test]
    fn builds_the_recorded_argv() {
        let heads = Heads {
            captured_at: "1700000000".to_owned(),
            start_head: "<H0>".to_owned(),
            end_head: "<M>".to_owned(),
        };
        let turn_start = "refs/t3/cp/0";
        let to = "refs/t3/cp/1";
        assert_eq!(
            heads_args(turn_start, to),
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
            start_paths_args(&heads, turn_start),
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
        let lost = lost_range(&heads);
        let lost_refs: Vec<&str> = lost.iter().map(String::as_str).collect();
        assert_eq!(
            commit_paths_args(true, &lost_refs),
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
            end_paths_args(&heads, to),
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
        let local_args = local_walk_revision_args(&[]);
        assert_eq!(
            walk_reflogs_args(&local_args, "1700000000"),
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
        let own = own_range();
        let own_refs: Vec<&str> = own.iter().map(String::as_str).collect();
        assert_eq!(
            commit_paths_args(true, &own_refs),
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
    fn builds_the_older_git_argv() {
        assert_eq!(
            commit_paths_args(false, &["<M>..<H0>"]),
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
            merges_args(&["<M>..<H0>"]),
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
}
