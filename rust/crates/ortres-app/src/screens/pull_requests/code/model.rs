//! What the Code tab reads and sends, apart from how it is drawn
//! (`pullRequestFilesViewed.logic.ts`, `resolveDiffReviewAnchor` in the web app).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::screens::thread::panel::diff::comment::{Comment, on_diff};
use crate::screens::thread::panel::diff::patch::{Document, Line, LineKind};

/// How far a comment is on its way to the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    #[default]
    Waiting,
    Sending,
    /// It was sent and no answer came, so the host may have it.
    Unsure,
}

/// A comment on lines that goes out with the review, or on its own.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingComment {
    pub id: u64,
    /// `path:12`
    pub place: String,
    pub body: String,
    /// `PullRequestReviewCommentDraft`
    pub payload: Value,
    pub progress: Progress,
}

impl PendingComment {
    /// Whether `path`, `line` and `body` of a comment on the host are this one.
    pub fn is_on_host(&self, path: Option<&str>, line: Option<u64>, body: &str) -> bool {
        let position = &self.payload["position"];
        let number = if position["kind"] == "deleted" {
            &position["oldLine"]
        } else {
            &position["newLine"]
        };
        self.payload["path"].as_str() == path
            && number.as_u64() == line
            && self.body.trim() == body.trim()
    }
}

/// `comment`, written on another diff, as a comment on the pull request's own. `None` when the
/// lines are not the same there.
pub fn on_pull_request(document: &Document, comment: &Comment) -> Option<Comment> {
    let file = document.files.iter().find(|it| it.path == comment.path)?;
    let mut lines = comment.excerpt.lines();
    let mut starts = lines.next()?.split([' ', ',']).filter_map(|word| {
        let number = word.strip_prefix(['-', '+'])?;
        number.parse::<u32>().ok()
    });
    let (old, new) = (starts.next()?, starts.next()?);
    let lines: Vec<&str> = lines.collect();
    let only_removed = lines.iter().all(|line| line.starts_with('-'));
    // The new side says which file was read; a removed line is only found by the old one.
    let (start, skipped) = if only_removed { (old, '+') } else { (new, '-') };
    let wanted = lines.iter().filter(|line| !line.starts_with(skipped));
    let mut found = Vec::new();
    for (number, line) in (start..).zip(wanted) {
        let text = line.get(1..)?;
        let index = file.lines.iter().position(|it| {
            let (kind, at) = if only_removed {
                (it.kind == LineKind::Removed, it.old)
            } else {
                (
                    matches!(it.kind, LineKind::Added | LineKind::Context),
                    it.new,
                )
            };
            kind && at == number && document.text(file, it) == text
        })?;
        found.push(index);
    }
    on_diff(
        document,
        file,
        *found.first()?,
        *found.last()?,
        &comment.text,
    )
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
        progress: Progress::Waiting,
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
