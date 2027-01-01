//! `readHeadMoves` and the start of a turn that switched branches.

use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::repository::{DURABLE_WRITE, INDEX_CONFIG};
use super::run::Run;
use super::{CAPTURE_OPERATION, Capture, GitCheckpoints};

/// The most one list of changed paths may hold.
pub const CHECKPOINT_DIFF_MAX_OUTPUT_BYTES: usize = 10_000_000;

/// How many moves of HEAD a checkpoint looks back.
pub const HEAD_MOVES_SCAN_LIMIT: usize = 512;
pub(super) const HEAD_MARK_TRAILER: &str = "T3-Head-Moved-At";
pub(super) const SKIPPED_PATHS_TRAILER: &str = "T3-Checkpoint-Skipped-Paths";

/// Where HEAD's reflog says it went: the commit, when (Unix seconds), and Git's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HeadMove {
    pub to: String,
    pub at: String,
    pub reason: String,
}

/// One line of `--format=%H %gd %gs`.
fn parse_head_move(line: &str) -> Option<HeadMove> {
    let (to, rest) = line.split_once(" HEAD@{")?;
    let (at, reason) = rest.split_once("} ")?;
    let is_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    // `.` stops at these in JavaScript, so a reason that holds one is no move there.
    let ends_line = |character| matches!(character, '\r' | '\u{2028}' | '\u{2029}');
    if to.is_empty()
        || !to.bytes().all(is_hex)
        || at.is_empty()
        || !at.bytes().all(|byte| byte.is_ascii_digit())
        || reason.contains(ends_line)
    {
        return None;
    }
    Some(HeadMove {
        to: to.to_owned(),
        at: at.to_owned(),
        reason: reason.to_owned(),
    })
}

/// Where the reflog stood when HEAD was `head`. Moves share a second, so the mark also counts how
/// many of that second it has seen.
pub(super) fn head_mark(moves: &[HeadMove], head: &str) -> Option<String> {
    let last = moves.first().filter(|last| last.to == head)?;
    let seen = moves.iter().filter(|moved| moved.at == last.at).count();
    Some(format!("{} {seen}", last.at))
}

/// The message of the commit a checkpoint is.
pub(super) fn checkpoint_message(
    checkpoint_ref: &str,
    head_mark: Option<&str>,
    skipped_paths: &[String],
) -> String {
    let mut message = format!("t3 checkpoint ref={checkpoint_ref}");
    if let Some(mark) = head_mark {
        message.push_str(&format!("\n\n{HEAD_MARK_TRAILER}: {mark}"));
    }
    if !skipped_paths.is_empty()
        && let Ok(paths) = serde_json::to_string(skipped_paths)
    {
        message.push_str(&format!("\n\n{SKIPPED_PATHS_TRAILER}: {paths}"));
    }
    message
}

impl GitCheckpoints {
    /// Newest first: the commit each HEAD move landed on, when, and Git's reason for it. Empty when
    /// Git cannot say.
    pub(super) async fn read_head_moves(&self, cwd: &str) -> Vec<HeadMove> {
        let limit = HEAD_MOVES_SCAN_LIMIT.to_string();
        let mut run = Run::new(
            CAPTURE_OPERATION,
            cwd,
            &[
                "-c",
                "log.showSignature=false",
                "log",
                "--walk-reflogs",
                "-n",
                &limit,
                "--date=unix",
                "--format=%H %gd %gs",
                "HEAD",
                "--",
            ],
        );
        run.allow_non_zero_exit = true;
        match self.execute(run).await {
            Ok(output) if output.exit_code == 0 => output
                .text()
                .split('\n')
                .filter_map(parse_head_move)
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// The checkpoint before this one, as its commit tells it.
struct Previous {
    commit: String,
    tree: String,
    captured_at: String,
    head: String,
    /// The time and the count of its trailer.
    mark: Option<(String, usize)>,
}

/// The output of `--format=%H %T %ct %P%n%B`.
fn parse_previous(shown: &str) -> Option<Previous> {
    let (first, message) = shown.split_once('\n')?;
    let mut fields = first.split(' ').map(str::to_owned);
    let mut field = || fields.next().unwrap_or_default();
    Some(Previous {
        commit: field(),
        tree: field(),
        captured_at: field(),
        head: field(),
        mark: message.split('\n').find_map(parse_head_mark),
    })
}

fn parse_head_mark(line: &str) -> Option<(String, usize)> {
    let mark = line.strip_prefix(HEAD_MARK_TRAILER)?.strip_prefix(": ")?;
    let (at, count) = mark.split_once(' ')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    (is_number(at) && is_number(count)).then_some((at.to_owned(), count.parse().ok()?))
}

/// The branch switches since the previous checkpoint, oldest first, as `(from, to)`. `None` when
/// the reflog does not lead back to it.
fn switches_since<'a>(
    moves: &'a [HeadMove],
    previous: &Previous,
) -> Option<Vec<(&'a str, &'a str)>> {
    let (at, count) = previous.mark.as_ref()?;
    let oldest_marked = moves.iter().rposition(|moved| moved.at == *at)?;
    // The scan ended inside the marked second, so the count cannot be placed.
    if oldest_marked == HEAD_MOVES_SCAN_LIMIT - 1 {
        return None;
    }
    let since = (oldest_marked + 1).checked_sub(*count)?;
    if moves.get(since)?.to != previous.head {
        return None;
    }
    let mut switches: Vec<_> = (moves.iter().zip(moves.iter().skip(1)))
        .take(since)
        .filter(|(moved, before)| {
            moved.reason.starts_with("checkout: moving from ") && moved.to != before.to
        })
        .map(|(moved, before)| (before.to.as_str(), moved.to.as_str()))
        .collect();
    switches.reverse();
    Some(switches)
}

/// A line of `diff-tree -r` as `update-index --index-info` reads it. `None` leaves the path as it
/// is: a switch leaves a submodule's own checkout where it was.
fn index_info(line: &str) -> Option<String> {
    let changed = || {
        let (modes, path) = line.strip_prefix(':')?.split_once('\t')?;
        let mut fields = modes.split(' ');
        let (old_mode, mode) = (fields.next()?, fields.next()?);
        let (_, oid) = (fields.next()?, fields.next()?);
        Some((old_mode, mode, oid, path))
    };
    match changed() {
        _ if line.is_empty() => None,
        Some(("160000", ..) | (_, "160000", ..)) => None,
        // Mode 000000 drops the path.
        Some((_, mode, oid, path)) => Some(format!("{mode} {oid}\t{path}")),
        None => Some(line.to_owned()),
    }
}

impl Capture<'_> {
    /// The commit where a turn that switched branches started: the previous checkpoint with the
    /// switches applied. Switching rewrites files the turn never wrote, and only HEAD's reflog
    /// tells a switch from a reset. `None` when there was no switch, or when Git cannot say.
    pub(super) async fn turn_start(
        &self,
        previous_checkpoint_ref: &str,
        head_moves: &[HeadMove],
    ) -> Option<String> {
        match (self.start_commit(previous_checkpoint_ref, head_moves)).await {
            Ok(start) => start,
            Err(cause) => {
                let (cwd, checkpoint_ref) = (&self.input.cwd, &self.input.checkpoint_ref);
                tracing::warn!(%cwd, %checkpoint_ref, %cause, "checkpoint branch switch turn start failed");
                None
            }
        }
    }

    async fn start_commit(
        &self,
        previous_checkpoint_ref: &str,
        head_moves: &[HeadMove],
    ) -> Result<Option<String>, Value> {
        let cwd = &self.input.cwd;
        let commit = format!("{previous_checkpoint_ref}^{{commit}}");
        let mut run = Run::new(
            CAPTURE_OPERATION,
            cwd,
            &[
                "-c",
                "log.showSignature=false",
                "log",
                "--no-walk",
                "--format=%H %T %ct %P%n%B",
                &commit,
            ],
        );
        run.allow_non_zero_exit = true;
        let shown = self.checkpoints.execute(run).await?;
        if shown.exit_code != 0 {
            return Ok(None);
        }
        let Some(previous) = parse_previous(&shown.text()) else {
            return Ok(None);
        };
        let switches = switches_since(head_moves, &previous).unwrap_or_default();
        let Some((_, landed_on)) = switches.last() else {
            return Ok(None);
        };

        let index = |command: &[&'static str]| {
            let mut args = INDEX_CONFIG.to_vec();
            args.extend(["-c", "index.sparse=false"]);
            args.extend(command);
            args
        };
        let mut read_tree: Vec<&str> = index(&["read-tree"]);
        read_tree.push(&previous.tree);
        self.git(&read_tree).await?;
        for (from, to) in &switches {
            let mut run = Run::new(
                CAPTURE_OPERATION,
                cwd,
                &[
                    "-c",
                    "core.quotePath=true",
                    "diff-tree",
                    "-r",
                    "--no-renames",
                    from,
                    to,
                ],
            );
            run.max_output = CHECKPOINT_DIFF_MAX_OUTPUT_BYTES;
            run.truncate = false;
            let changes = self.checkpoints.execute(run).await?.text();
            // A switch succeeds only where the files it replaces were unmodified, so each changed
            // path takes the destination's version.
            let entries: Vec<String> = changes.split('\n').filter_map(index_info).collect();
            if entries.is_empty() {
                continue;
            }
            let update_index = index(&["update-index", "--index-info"]);
            let mut run = Run::new(CAPTURE_OPERATION, cwd, &update_index);
            run.env = &self.env;
            run.stdin = Some(format!("{}\n", entries.join("\n")).into_bytes());
            self.checkpoints.execute(run).await?;
        }
        let tree = self.write_tree().await?;
        if tree.is_empty() || tree == previous.tree {
            return Ok(None);
        }
        let message = format!("t3 checkpoint turn start ref={}", self.input.checkpoint_ref);
        let mut args = DURABLE_WRITE.to_vec();
        args.extend(["commit-tree", &tree, "-p", landed_on]);
        args.extend(["-p", &previous.commit, "-m", &message]);
        // listAuthoredPaths reads commits newer than the start as the turn's own.
        let mut env = self.env.clone();
        env.push((
            "GIT_COMMITTER_DATE".to_owned(),
            format!("{} +0000", previous.captured_at),
        ));
        let mut run = Run::new(CAPTURE_OPERATION, cwd, &args);
        run.env = &env;
        let start = self.checkpoints.execute(run).await?.text();
        let start = js_trim(&start);
        Ok((!start.is_empty()).then(|| start.to_owned()))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "turn_start_tests.rs"]
mod tests;
