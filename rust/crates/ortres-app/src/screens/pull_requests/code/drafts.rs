//! Comments that wait for their review, kept in a file beside the preferences so that they
//! survive a restart (`pullRequestReviewStore.ts`).

use std::collections::HashMap;
use std::path::Path;

use ortres_shared::atomic_write::write_file_string_atomically;
use serde_json::{Map, Value, json};

use super::model::{PendingComment, Progress};

pub const FILE: &str = "pull-request-review-drafts.json";
pub const SUMMARIES: &str = "pull-request-review-summaries.json";
/// A plain comment typed on a pull request or issue, by its page key.
pub const COMMENTS: &str = "pull-request-comments.json";

/// `pullRequestReviewKey`
pub fn key(project: &str, host: Option<&str>, repository: &str, number: u64) -> String {
    json!([
        project,
        host.map(str::to_lowercase),
        repository.to_lowercase(),
        number
    ])
    .to_string()
}

/// Every pull request's comments; `None` when the file is there and cannot be read.
fn read(path: &Path) -> Option<Map<String, Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Map::new()),
        Err(_) => None,
    }
}

/// The comments held for `key`.
#[cfg(test)]
pub fn load(path: &Path, key: &str) -> Vec<PendingComment> {
    try_load(path, key).unwrap_or_default()
}

/// [`load`], with `None` when the file is there and cannot be read.
pub fn try_load(path: &Path, key: &str) -> Option<Vec<PendingComment>> {
    let held = read(path)?.remove(key);
    let entries = held.as_ref().and_then(Value::as_array);
    let comments = entries
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some((
                entry["place"].as_str()?,
                entry["body"].as_str()?,
                entry["payload"].as_object()?,
                entry["sent"] == true,
                entry["id"].as_u64(),
            ))
        })
        .zip(1..)
        // A file written before comments kept their number counts them from 1.
        .map(|((place, body, payload, sent, id), at)| PendingComment {
            id: id.unwrap_or(at),
            place: place.to_owned(),
            body: body.to_owned(),
            payload: Value::Object(payload.clone()),
            // The app ended before the host answered.
            progress: if sent {
                Progress::Unsure
            } else {
                Progress::Waiting
            },
        })
        .collect();
    Some(comments)
}

/// How many comments each pull request holds, by its [`key`].
pub fn counts(path: &Path) -> HashMap<String, usize> {
    let held = read(path).unwrap_or_default().into_iter();
    held.filter_map(|(key, comments)| Some((key, comments.as_array()?.len())))
        .collect()
}

/// The review summary that waits for `key`.
pub fn load_summary(path: &Path, key: &str) -> String {
    let held = read(path).and_then(|mut all| all.remove(key));
    held.as_ref()
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub fn store_summary(path: &Path, key: &str, summary: &str) -> std::io::Result<()> {
    let held = (!summary.is_empty()).then(|| Value::from(summary));
    change(path, key, held)
}

/// A file that cannot be read is left as it is.
pub fn store(path: &Path, key: &str, comments: &[PendingComment]) -> std::io::Result<()> {
    let entries = comments.iter().map(|comment| {
        let sent = comment.progress != Progress::Waiting;
        json!({
            "id": comment.id,
            "place": comment.place,
            "body": comment.body,
            "payload": comment.payload,
            "sent": sent,
        })
    });
    let held = (!comments.is_empty()).then(|| entries.collect());
    change(path, key, held)
}

fn change(path: &Path, key: &str, held: Option<Value>) -> std::io::Result<()> {
    let Some(mut all) = read(path) else {
        return Err(std::io::Error::other("the drafts file could not be read"));
    };
    match held {
        Some(held) => {
            all.insert(key.to_owned(), held);
        }
        None => {
            all.remove(key);
        }
    }
    write_file_string_atomically(path, &Value::Object(all).to_string())
        .map_err(|error| std::io::Error::other(error.to_string()))
}
