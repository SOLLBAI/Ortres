#![allow(dead_code)]
//! Pure parts of `orchestration.getTurnDiff` and `orchestration.getFullThreadDiff`:
//! the helpers around git in `Diffs.ts`, `CheckpointDiffQuery.ts`,
//! `GitVcsDriver.ts` and `packages/contracts/src/checkpointDiff.ts`.

use serde_json::{Map, Value};
use std::collections::HashSet;

pub const TRUNCATED_MARKER: &str = "\n\n[truncated]";
pub const MAX_PATHSPEC_CHARS: usize = 24_000;

/// `TurnDiffFileSummary`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnDiffFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub additions: u64,
    pub deletions: u64,
}

/// `parseTurnDiffFilesFromNumstat`, sorted by path with Node's `localeCompare`.
/// `None` when `ortres_fs::browse::COLLATOR` is unavailable or cannot order a path like Node.
pub fn parse_numstat(numstat: &str) -> Option<Vec<TurnDiffFile>> {
    let sortable = |file: &TurnDiffFile| ortres_fs::collation::sortable(&file.path);
    let files = parse_numstat_in_any_case(numstat);
    (ortres_fs::browse::COLLATOR.is_some() && files.iter().all(sortable)).then_some(files)
}

/// [`parse_numstat`] for a caller with nobody to hand back to: files whose order could differ from
/// Node's are listed all the same.
pub fn parse_numstat_in_any_case(numstat: &str) -> Vec<TurnDiffFile> {
    let records: Vec<&str> = numstat.split('\0').collect();
    let mut files: Vec<TurnDiffFile> = Vec::new();
    let mut index = 0;
    while index < records.len() {
        let record = records[index];
        let Some((additions_text, deletions_text, path_start)) = parse_numstat_record(record)
        else {
            index += 1;
            continue;
        };
        let mut path = &record[path_start..];
        let mut previous_path: Option<&str> = None;
        if path.is_empty() {
            previous_path = records.get(index + 1).copied();
            path = records.get(index + 2).copied().unwrap_or("");
            index += 2;
        }
        if path.is_empty() {
            index += 1;
            continue;
        }
        let count = |text: &str| {
            if text == "-" {
                0
            } else {
                text.parse::<u64>().unwrap_or(u64::MAX)
            }
        };
        files.push(TurnDiffFile {
            path: path.to_string(),
            previous_path: previous_path.map(str::to_string),
            additions: count(additions_text),
            deletions: count(deletions_text),
        });
        index += 1;
    }
    match ortres_fs::browse::COLLATOR.as_ref() {
        Some(collator) => {
            files.sort_by(|left, right| collator.compare(&left.path, &right.path));
        }
        None => files.sort_by(|left, right| left.path.cmp(&right.path)),
    }
    files
}

fn parse_numstat_record(record: &str) -> Option<(&str, &str, usize)> {
    let (additions, rest) = record.split_once('\t')?;
    if !is_numstat_count(additions) {
        return None;
    }
    let (deletions, path) = rest.split_once('\t')?;
    if !is_numstat_count(deletions) {
        return None;
    }
    let path_start = record.len() - path.len();
    Some((additions, deletions, path_start))
}

fn is_numstat_count(value: &str) -> bool {
    value == "-" || (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `isGitImport`. `authored_paths` `None` = Node's `null` (keep every file).
pub fn is_git_import(file: &TurnDiffFile, authored_paths: Option<&HashSet<String>>) -> bool {
    let Some(authored_paths) = authored_paths else {
        return false;
    };
    !authored_paths.contains(&file.path)
        && file
            .previous_path
            .as_ref()
            .is_none_or(|previous| !authored_paths.contains(previous))
}

/// `batchFilePaths`.
pub fn batch_file_paths(files: &[TurnDiffFile]) -> Vec<Vec<String>> {
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut batch: Vec<String> = Vec::new();
    let mut length: usize = 0;
    for file in files {
        let paths: Vec<&str> = match file.previous_path.as_deref() {
            Some(previous) => vec![previous, file.path.as_str()],
            None => vec![file.path.as_str()],
        };
        let size: usize = paths
            .iter()
            .map(|path| path.encode_utf16().count() + 16)
            .sum();
        if !batch.is_empty() && length + size > MAX_PATHSPEC_CHARS {
            batches.push(std::mem::take(&mut batch));
            length = 0;
        }
        batch.extend(paths.into_iter().map(str::to_string));
        length += size;
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

/// `patchBetween`'s byte budget, one patch per batch.
pub struct PatchBudget {
    max_bytes: usize,
    remaining: usize,
    diff: String,
    done: bool,
}

impl PatchBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            remaining: max_bytes,
            diff: String::new(),
            done: false,
        }
    }

    /// The `maxOutputBytes` for the next `git diff`: remaining + 1.
    pub fn next_max_output_bytes(&self) -> usize {
        self.remaining + 1
    }

    /// Adds one batch's patch. Returns false when the budget overflowed: the diff is then cut and
    /// ends with the marker, and Claude must stop fetching batches.
    pub fn push(&mut self, patch: &str) -> bool {
        if self.done {
            return false;
        }
        let patch_bytes = patch.len();
        self.diff.push_str(patch);
        if patch_bytes > self.remaining {
            let keep = self.max_bytes.saturating_sub(TRUNCATED_MARKER.len());
            let mut end = keep.min(self.diff.len());
            while !self.diff.is_char_boundary(end) {
                end -= 1;
            }
            self.diff.truncate(end);
            self.diff.push_str(TRUNCATED_MARKER);
            self.done = true;
            return false;
        }
        self.remaining -= patch_bytes;
        true
    }

    pub fn into_diff(self) -> String {
        self.diff
    }
}

/// A checkpoint as `repositoryDiffRange` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeCheckpoint {
    pub status: String,
    pub ordinal_within_scope: i64,
    pub checkpoint_ref: String,
}

/// `repositoryDiffRange`: `(from, to)` or `None`.
pub fn repository_diff_range(
    checkpoints: &[ScopeCheckpoint],
    from_turn_count: i64,
    to_turn_count: i64,
) -> Option<(ScopeCheckpoint, ScopeCheckpoint)> {
    let mut ready: Vec<ScopeCheckpoint> = checkpoints
        .iter()
        .filter(|checkpoint| {
            checkpoint.status == "ready"
                && from_turn_count <= checkpoint.ordinal_within_scope
                && checkpoint.ordinal_within_scope <= to_turn_count
        })
        .cloned()
        .collect();
    ready.sort_by_key(|checkpoint| checkpoint.ordinal_within_scope);
    if ready.len() < 2 {
        return None;
    }
    let from = ready[0].clone();
    let to = ready[ready.len() - 1].clone();
    Some((from, to))
}

/// `diffCheckpoints`'s argv. `None` when `file_paths` is `Some(&[])` (Node returns "" without running git).
pub fn diff_args(
    from_revision: &str,
    to_checkpoint_ref: &str,
    numstat: bool,
    ignore_whitespace: bool,
    file_paths: Option<&[String]>,
    exclude_paths: &[String],
) -> Option<Vec<String>> {
    if matches!(file_paths, Some(paths) if paths.is_empty()) {
        return None;
    }
    let mut args: Vec<String> = vec![
        "-c".to_string(),
        "diff.relative=false".to_string(),
        "-c".to_string(),
        "diff.suppressBlankEmpty=false".to_string(),
        "diff".to_string(),
    ];
    if numstat {
        args.push("--numstat".to_string());
        args.push("-z".to_string());
    } else {
        args.push("--patch".to_string());
    }
    for argument in [
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ] {
        args.push(argument.to_string());
    }
    if ignore_whitespace {
        args.push("--ignore-all-space".to_string());
    }
    args.push(format!("{from_revision}^{{commit}}"));
    args.push(format!("{to_checkpoint_ref}^{{commit}}"));

    let exclusions = exclude_paths
        .iter()
        .map(|path| format!(":(exclude,literal){path}"));
    match file_paths {
        Some(paths) => {
            args.push("--".to_string());
            for file in paths {
                args.push(format!(":(top,literal){file}"));
            }
            args.extend(exclusions);
        }
        None if !exclude_paths.is_empty() => {
            args.push("--".to_string());
            args.push(":(top)".to_string());
            args.extend(exclusions);
        }
        None => {}
    }
    Some(args)
}

/// `resolveTurnStart`'s argv.
pub fn turn_start_args(from_checkpoint_ref: &str, to_checkpoint_ref: &str) -> Vec<String> {
    vec![
        "-c".to_string(),
        "log.showSignature=false".to_string(),
        "log".to_string(),
        "--no-walk=unsorted".to_string(),
        "--format=%H %P".to_string(),
        format!("{from_checkpoint_ref}^{{commit}}"),
        format!("{to_checkpoint_ref}^2"),
    ]
}

/// `resolveTurnStart`'s parse: the revision the diff starts from.
pub fn parse_turn_start(exit_code: i32, stdout: &str, from_checkpoint_ref: &str) -> String {
    let trimmed = stdout.trim_end();
    let mut lines = trimmed.split('\n');
    let from_line = lines.next().unwrap_or("");
    let start_line = lines.next().unwrap_or("");
    let mut parts = start_line.split(' ');
    let start = parts.next().unwrap_or("");
    let _ = parts.next();
    let started_from = parts.next();
    let from_started_from = from_line.split(' ').next().unwrap_or("");
    if exit_code == 0 && started_from == Some(from_started_from) {
        start.to_string()
    } else {
        from_checkpoint_ref.to_string()
    }
}

/// One `ThreadTurnRepositoryDiff`: keys `name`, `repositoryPath`, `relativePath`, `diff`, in that order.
pub fn repository_diff_json(
    name: &str,
    repository_path: &str,
    relative_path: &str,
    diff: &str,
) -> Value {
    let mut map = Map::new();
    map.insert("name".to_string(), Value::String(name.to_string()));
    map.insert(
        "repositoryPath".to_string(),
        Value::String(repository_path.to_string()),
    );
    map.insert(
        "relativePath".to_string(),
        Value::String(relative_path.to_string()),
    );
    map.insert("diff".to_string(), Value::String(diff.to_string()));
    Value::Object(map)
}

/// `buildTurnDiffResult` as it goes on the wire: the RPC encodes it with the `ThreadTurnDiff` schema, whose
/// field order is `fromTurnCount`, `toTurnCount` (from `TurnCountRange`), then `threadId`, `diff`, then
/// `repositories` only when `Some`. Use that order, not the order of the TS object literal.
pub fn turn_diff_result(
    thread_id: &str,
    from_turn_count: i64,
    to_turn_count: i64,
    diff: &str,
    repositories: Option<Vec<Value>>,
) -> Value {
    let mut map = Map::new();
    map.insert("fromTurnCount".to_string(), Value::from(from_turn_count));
    map.insert("toTurnCount".to_string(), Value::from(to_turn_count));
    map.insert("threadId".to_string(), Value::String(thread_id.to_string()));
    map.insert("diff".to_string(), Value::String(diff.to_string()));
    if let Some(repositories) = repositories {
        map.insert("repositories".to_string(), Value::Array(repositories));
    }
    Value::Object(map)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn f(path: &str, previous_path: Option<&str>, additions: u64, deletions: u64) -> TurnDiffFile {
        TurnDiffFile {
            path: path.to_string(),
            previous_path: previous_path.map(str::to_string),
            additions,
            deletions,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn scope(status: &str, ordinal: i64, checkpoint_ref: &str) -> ScopeCheckpoint {
        ScopeCheckpoint {
            status: status.to_string(),
            ordinal_within_scope: ordinal,
            checkpoint_ref: checkpoint_ref.to_string(),
        }
    }

    #[test]
    fn parse_numstat_sorts_and_counts() {
        let numstat = ["0\t2\tsrc/b.ts", "2\t1\ta.txt", ""].join("\0");
        assert_eq!(
            parse_numstat(&numstat),
            Some(vec![f("a.txt", None, 2, 1), f("src/b.ts", None, 0, 2)])
        );
    }

    #[test]
    fn parse_numstat_preserves_renames_and_copies() {
        let numstat = [
            "0\t0\t",
            "src/old.ts",
            "src/new.ts",
            "2\t1\t",
            "src/source.ts",
            "src/copied.ts",
            "1\t0\tother.ts",
            "",
        ]
        .join("\0");
        assert_eq!(
            parse_numstat(&numstat),
            Some(vec![
                f("other.ts", None, 1, 0),
                f("src/copied.ts", Some("src/source.ts"), 2, 1),
                f("src/new.ts", Some("src/old.ts"), 0, 0),
            ])
        );
    }

    #[test]
    fn parse_numstat_keeps_binary_and_empty_files() {
        let numstat = ["-\t-\timage.png", "0\t0\tempty.txt", ""].join("\0");
        assert_eq!(
            parse_numstat(&numstat),
            Some(vec![f("empty.txt", None, 0, 0), f("image.png", None, 0, 0),])
        );
    }

    #[test]
    fn parse_numstat_preserves_unusual_paths() {
        let path = " café\tline\r\nname.txt ";
        let renamed = format!("3\t2\t\0old\tname\n.txt\0{path}\0");
        assert_eq!(
            parse_numstat(&renamed),
            Some(vec![f(path, Some("old\tname\n.txt"), 3, 2)])
        );
        let plain = format!("1\t0\t{path}\0");
        assert_eq!(parse_numstat(&plain), Some(vec![f(path, None, 1, 0)]));
    }

    #[test]
    fn parse_numstat_uses_node_locale_order() {
        let numstat = [
            "1\t1\tB.txt",
            "1\t1\tsrc/b.ts",
            "1\t1\tä.txt",
            "1\t1\tsrc-b.ts",
            "1\t1\ta.txt",
            "",
        ]
        .join("\0");
        let paths: Vec<String> = parse_numstat(&numstat)
            .unwrap()
            .into_iter()
            .map(|file| file.path)
            .collect();
        assert_eq!(
            paths,
            vec![
                "a.txt".to_string(),
                "ä.txt".to_string(),
                "B.txt".to_string(),
                "src-b.ts".to_string(),
                "src/b.ts".to_string(),
            ]
        );
    }

    #[test]
    fn is_git_import_only_flags_unauthored_files() {
        let authored: HashSet<String> = ["a.txt".to_string()].into_iter().collect();
        assert!(!is_git_import(&f("a.txt", None, 0, 0), None));
        assert!(!is_git_import(&f("a.txt", None, 0, 0), Some(&authored)));
        assert!(is_git_import(&f("b.txt", None, 0, 0), Some(&authored)));
        assert!(!is_git_import(
            &f("new.txt", Some("a.txt"), 0, 0),
            Some(&authored)
        ));
    }

    #[test]
    fn batch_file_paths_respects_the_limit() {
        let first = f(&"a".repeat(11_984), None, 1, 0);
        let second = f(&"b".repeat(11_984), None, 1, 0);
        let small = f("x", None, 1, 0);
        assert_eq!(
            batch_file_paths(&[first, second, small]),
            vec![
                vec!["a".repeat(11_984), "b".repeat(11_984)],
                vec!["x".to_string()],
            ]
        );
        assert_eq!(
            batch_file_paths(&[f("new.ts", Some("old.ts"), 1, 0)]),
            vec![vec!["old.ts".to_string(), "new.ts".to_string()]]
        );
        assert_eq!(batch_file_paths(&[]), Vec::<Vec<String>>::new());
    }

    #[test]
    fn patch_budget_truncates_at_byte_budget() {
        let mut budget = PatchBudget::new(20);
        assert_eq!(budget.next_max_output_bytes(), 21);
        assert!(budget.push("0123456789"));
        assert_eq!(budget.next_max_output_bytes(), 11);
        assert!(!budget.push("abcdefghijk"));
        assert!(!budget.push("later"));
        assert_eq!(budget.into_diff(), "0123456\n\n[truncated]");
    }

    #[test]
    fn patch_budget_cuts_on_utf8_boundaries() {
        let mut budget = PatchBudget::new(16);
        assert!(!budget.push("aé€xxxxxxxxxxxxxxxx"));
        assert_eq!(budget.into_diff(), "aé\n\n[truncated]");

        let mut smaller = PatchBudget::new(15);
        assert!(!smaller.push("aé€xxxxxxxxxxxxxxxx"));
        assert_eq!(smaller.into_diff(), "a\n\n[truncated]");
    }

    #[test]
    fn repository_diff_range_picks_first_and_last_ready() {
        let checkpoints = vec![
            scope("ready", 3, "r3"),
            scope("ready", 1, "r1"),
            scope("missing", 2, "r2"),
            scope("ready", 5, "r5"),
        ];
        assert_eq!(
            repository_diff_range(&checkpoints, 1, 4),
            Some((scope("ready", 1, "r1"), scope("ready", 3, "r3")))
        );
        assert_eq!(repository_diff_range(&checkpoints, 3, 4), None);
        assert_eq!(
            repository_diff_range(&checkpoints, 0, 9),
            Some((scope("ready", 1, "r1"), scope("ready", 5, "r5")))
        );
    }

    #[test]
    fn diff_args_builds_git_argv() {
        assert_eq!(
            diff_args("base", "to", false, true, None, &[]),
            Some(strings(&[
                "-c",
                "diff.relative=false",
                "-c",
                "diff.suppressBlankEmpty=false",
                "diff",
                "--patch",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--submodule=short",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--ignore-all-space",
                "base^{commit}",
                "to^{commit}",
            ]))
        );

        let nested = diff_args("base", "to", true, false, None, &strings(&["nested/repo"]));
        let nested = nested.unwrap();
        assert_eq!(nested[4..7].to_vec(), strings(&["diff", "--numstat", "-z"]));
        assert_eq!(
            nested[nested.len() - 5..].to_vec(),
            strings(&[
                "base^{commit}",
                "to^{commit}",
                "--",
                ":(top)",
                ":(exclude,literal)nested/repo",
            ])
        );

        let literal = diff_args(
            "base",
            "to",
            false,
            false,
            Some(&strings(&["a b.txt"])),
            &strings(&["n"]),
        );
        let literal = literal.unwrap();
        assert_eq!(
            literal[literal.len() - 3..].to_vec(),
            strings(&["--", ":(top,literal)a b.txt", ":(exclude,literal)n"])
        );

        let empty: Vec<String> = Vec::new();
        assert_eq!(
            diff_args("base", "to", false, false, Some(&empty), &[]),
            None
        );
    }

    #[test]
    fn turn_start_args_builds_git_argv() {
        assert_eq!(
            turn_start_args("from", "to"),
            strings(&[
                "-c",
                "log.showSignature=false",
                "log",
                "--no-walk=unsorted",
                "--format=%H %P",
                "from^{commit}",
                "to^2",
            ])
        );
    }

    #[test]
    fn parse_turn_start_reads_the_second_parent_start() {
        assert_eq!(parse_turn_start(0, "aaa p1\nbbb ccc aaa\n", "from"), "bbb");
        assert_eq!(parse_turn_start(0, "aaa p1\nbbb ccc ddd\n", "from"), "from");
        assert_eq!(
            parse_turn_start(128, "aaa p1\nbbb ccc aaa\n", "from"),
            "from"
        );
        assert_eq!(parse_turn_start(0, "aaa p1\n", "from"), "from");
    }

    #[test]
    fn turn_diff_result_matches_wire_order() {
        assert_eq!(
            serde_json::to_string(&turn_diff_result("t1", 0, 2, "d", None)).unwrap(),
            r#"{"fromTurnCount":0,"toTurnCount":2,"threadId":"t1","diff":"d"}"#
        );
        let repositories = vec![repository_diff_json("api", "/p/api", "../api", "x")];
        assert_eq!(
            serde_json::to_string(&turn_diff_result("t1", 0, 2, "d", Some(repositories))).unwrap(),
            r#"{"fromTurnCount":0,"toTurnCount":2,"threadId":"t1","diff":"d","repositories":[{"name":"api","repositoryPath":"/p/api","relativePath":"../api","diff":"x"}]}"#
        );
    }
}
