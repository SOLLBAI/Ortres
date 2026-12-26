//! `readHeadMoves` and the start of a turn that switched branches.

use super::run::Run;
use super::{CAPTURE_OPERATION, GitCheckpoints};

/// How many moves of HEAD a checkpoint looks back.
pub const HEAD_MOVES_SCAN_LIMIT: usize = 512;
pub(super) const HEAD_MARK_TRAILER: &str = "T3-Head-Moved-At";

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
pub(super) fn checkpoint_message(checkpoint_ref: &str, head_mark: Option<&str>) -> String {
    let trailer = head_mark.map_or_else(String::new, |mark| {
        format!("\n\n{HEAD_MARK_TRAILER}: {mark}")
    });
    format!("t3 checkpoint ref={checkpoint_ref}{trailer}")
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
