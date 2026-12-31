//! What the Code tab reads and sends, apart from how it is drawn
//! (`pullRequestFilesViewed.logic.ts`, `resolveDiffReviewAnchor` in the web app).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::screens::thread::panel::diff::comment::Comment;
use crate::screens::thread::panel::diff::patch::{Document, Line, LineKind};

/// A comment on lines that goes out with the review.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingComment {
    pub id: u64,
    /// `path:12`
    pub place: String,
    pub body: String,
    /// `PullRequestReviewCommentDraft`
    pub payload: Value,
}

fn position(line: &Line) -> Value {
    match line.kind {
        LineKind::Added => json!({ "kind": "added", "newLine": line.new }),
        LineKind::Removed => json!({ "kind": "deleted", "oldLine": line.old }),
        _ => json!({
            "kind": "context",
            "oldLine": line.old,
            "newLine": line.new,
            "side": "right",
        }),
    }
}

/// `comment` as the host wants it. A host without comments on a range gets the last line.
pub fn pending_comment(
    id: u64,
    document: &Document,
    comment: &Comment,
    ranges: bool,
) -> Option<PendingComment> {
    let file = document.files.iter().find(|it| it.path == comment.path)?;
    // A comment counts the lines of the file, without the hunk headers between them.
    let line = |index: usize| {
        file.lines
            .iter()
            .filter(|line| !matches!(line.kind, LineKind::Hunk | LineKind::Note))
            .nth(index)
    };
    let last = line(comment.end)?;
    let mut payload = json!({
        "path": comment.path,
        "position": position(last),
        "body": comment.text,
    });
    if let Some(previous) = file.previous.as_ref().filter(|it| **it != file.path) {
        payload["oldPath"] = json!(previous);
    }
    if ranges && comment.start != comment.end {
        payload["startPosition"] = position(line(comment.start)?);
    }
    let number = if last.kind == LineKind::Removed {
        last.old
    } else {
        last.new
    };
    Some(PendingComment {
        id,
        place: format!("{}:{number}", comment.path),
        body: comment.text.clone(),
        payload,
    })
}

/// Which files the reader ticked.
#[derive(Debug, Default)]
pub struct Viewed {
    states: HashMap<String, String>,
    /// Ticks the host has not confirmed yet.
    pressed: HashMap<String, bool>,
    pub truncated: bool,
    pub error: Option<String>,
}

impl Viewed {
    /// Takes over `pullRequests.filesViewed`. Ticks still on their way stay as pressed.
    pub fn read(&mut self, answer: &Value) {
        self.error = None;
        self.truncated = answer["truncated"].as_bool() == Some(true);
        let files = answer["files"].as_array();
        self.states = files
            .into_iter()
            .flatten()
            .filter_map(|file| {
                Some((
                    file["path"].as_str()?.to_owned(),
                    file["state"].as_str()?.to_owned(),
                ))
            })
            .collect();
    }

    pub fn press(&mut self, path: &str, viewed: bool) {
        self.pressed.insert(path.to_owned(), viewed);
    }

    /// The write is over. A later press of the same file is left alone.
    pub fn settle(&mut self, path: &str, viewed: bool, saved: bool) {
        if self.pressed.get(path) != Some(&viewed) {
            return;
        }
        self.pressed.remove(path);
        if saved {
            let state = if viewed { "viewed" } else { "unviewed" };
            self.states.insert(path.to_owned(), state.to_owned());
        }
    }

    pub fn is_viewed(&self, path: &str) -> bool {
        self.pressed
            .get(path)
            .copied()
            .unwrap_or_else(|| self.states.get(path).is_some_and(|it| it == "viewed"))
    }

    /// Ticked once, and pushed to since.
    pub fn is_stale(&self, path: &str) -> bool {
        !self.pressed.contains_key(path)
            && self.states.get(path).is_some_and(|it| it == "dismissed")
    }
}

pub fn is_rate_limit(error: &str) -> bool {
    let error = error.to_lowercase();
    [
        "rate limit",
        "rate_limited",
        "rate-limited",
        "too many requests",
    ]
    .iter()
    .any(|words| error.contains(words))
}
