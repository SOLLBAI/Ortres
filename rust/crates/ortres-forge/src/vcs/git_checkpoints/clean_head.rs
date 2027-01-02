//! `resolveCleanHead` and `captureHeadCheckpoint`: a checkpoint of a folder that matches HEAD.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::Value;

use super::repository::DURABLE_WRITE;
use super::run::Run;
use super::turn_start::{checkpoint_message, head_mark};
use super::{CAPTURE_OPERATION, GitCheckpoints};

const CLEAN_HEAD_OPERATION: &str = "GitVcsDriver.checkpoints.resolveCleanHead";

/// `checkpointIdentity`.
pub(super) const CHECKPOINT_IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Ortres"),
    ("GIT_AUTHOR_EMAIL", "t3code@users.noreply.github.com"),
    ("GIT_COMMITTER_NAME", "Ortres"),
    ("GIT_COMMITTER_EMAIL", "t3code@users.noreply.github.com"),
];

/// Index files known to hold no assume-unchanged or skip-worktree entry, by their stat. Setting
/// either flag rewrites the index, so a matching stat spares the scan that looks for them.
#[derive(Default)]
pub(super) struct UnflaggedIndexes(Mutex<HashMap<String, IndexStat>>);

type IndexStat = (SystemTime, u64);

impl UnflaggedIndexes {
    fn knows(&self, cwd: &str, stat: IndexStat) -> bool {
        let known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(cwd) == Some(&stat)
    }

    fn set(&self, cwd: &str, unflagged: Option<IndexStat>) {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match unflagged {
            Some(stat) => known.insert(cwd.to_owned(), stat),
            None => known.remove(cwd),
        };
    }
}

/// `VcsCaptureHeadCheckpointInput`.
#[derive(Debug, Clone, Default)]
pub struct CaptureHeadInput {
    pub cwd: String,
    pub checkpoint_ref: String,
    pub head: String,
    /// When the folder was seen to match `head`, in seconds.
    pub seen_at: Option<i64>,
}

/// Finds a lower-case tag (assume-unchanged) or `S` (skip-worktree) in `git ls-files -v -z`. Only
/// each record's leading tag matters; scans NUL-delimited records in chunks of any size.
struct FlagScan {
    flagged: bool,
    record_start: bool,
}

impl FlagScan {
    fn push(&mut self, chunk: &[u8]) {
        for byte in chunk {
            if self.record_start && matches!(byte, b'a'..=b'z' | b'S') {
                self.flagged = true;
                return;
            }
            self.record_start = *byte == 0;
        }
    }
}

const CLEAN_HEAD_STATUS_ARGS: [&str; 8] = [
    "-c",
    "core.fsmonitor=false",
    "status",
    "--porcelain=v2",
    "--branch",
    "--no-ahead-behind",
    "--untracked-files=normal",
    "--ignore-submodules=none",
];

impl GitCheckpoints {
    /// The commit that the folder matches, with nothing changed, staged or untracked. `None`: it
    /// does not match, or Git has reasons not to say.
    pub async fn resolve_clean_head(&self, cwd: &str) -> Result<Option<String>, Value> {
        // One status reads both, so a moving HEAD cannot pair one commit with another's cleanliness.
        let args = CLEAN_HEAD_STATUS_ARGS;
        let mut run = Run::new(CLEAN_HEAD_OPERATION, cwd, &args);
        // A status that refreshes the index would take the lock a user's Git command needs.
        let env = [("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned())];
        run.env = &env;
        run.max_output = 4_096;
        let status = self.execute(run).await?;
        if status.stdout_truncated {
            return Ok(None);
        }
        let text = status.text();
        let mut lines = text.split('\n').filter(|line| !line.is_empty());
        if lines.clone().any(|line| !line.starts_with("# ")) {
            return Ok(None);
        }
        let is_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        let head = lines
            .find_map(|line| line.strip_prefix("# branch.oid "))
            .filter(|head| (40..=64).contains(&head.len()) && head.bytes().all(is_hex));
        match head {
            Some(head) if !self.has_flagged_index_entries(cwd).await? => Ok(Some(head.to_owned())),
            _ => Ok(None),
        }
    }

    /// Status hides edits to assume-unchanged and skip-worktree entries; a capture reads them.
    async fn has_flagged_index_entries(&self, cwd: &str) -> Result<bool, Value> {
        // A linked worktree keeps its index elsewhere; it is scanned every time.
        let stat = std::fs::metadata(Path::new(cwd).join(".git").join("index"))
            .and_then(|index| Ok((index.modified()?, index.len())))
            .ok();
        if stat.is_some_and(|stat| self.unflagged_indexes.knows(cwd, stat)) {
            return Ok(false);
        }
        let mut scan = FlagScan {
            flagged: false,
            record_start: true,
        };
        let mut push = |chunk: &[u8]| scan.push(chunk);
        let mut run = Run::new(CLEAN_HEAD_OPERATION, cwd, &["ls-files", "-v", "-z"]);
        run.max_output = 1;
        run.on_stdout_chunk = Some(&mut push);
        self.execute(run).await?;
        if scan.flagged || stat.is_some() {
            let unflagged = stat.filter(|_| !scan.flagged);
            self.unflagged_indexes.set(cwd, unflagged);
        }
        Ok(scan.flagged)
    }

    /// The checkpoint of a folder that matches the commit `head`: no file is read.
    pub async fn capture_head_checkpoint(&self, input: &CaptureHeadInput) -> Result<(), Value> {
        // Where HEAD's reflog stood when the folder was seen: the next capture needs the mark to
        // tell a branch switch. Later moves in that same second count only if they end on `head`.
        let mut moves = self.read_head_moves(&input.cwd).await;
        if let Some(seen_at) = input.seen_at {
            moves.retain(|moved| moved.at.parse::<i64>().is_ok_and(|at| at <= seen_at));
        }
        let mark = head_mark(&moves, &input.head);
        let message = checkpoint_message(&input.checkpoint_ref, mark.as_deref(), &[]);
        let tree = format!("{}^{{tree}}", input.head);
        let mut env = CHECKPOINT_IDENTITY
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec();
        if let Some(seen_at) = input.seen_at {
            env.push(("GIT_COMMITTER_DATE".to_owned(), format!("@{seen_at} +0000")));
        }
        let args = ["commit-tree", &tree, "-p", &input.head, "-m", &message];
        let args = [DURABLE_WRITE, &args].concat();
        let mut run = Run::new(CAPTURE_OPERATION, &input.cwd, &args);
        run.env = &env;
        let commit = self.execute(run).await?.text();
        let args = ["update-ref", &input.checkpoint_ref, commit.trim()];
        let args = [DURABLE_WRITE, &args].concat();
        self.execute(Run::new(CAPTURE_OPERATION, &input.cwd, &args))
            .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "clean_head_tests.rs"]
mod tests;
