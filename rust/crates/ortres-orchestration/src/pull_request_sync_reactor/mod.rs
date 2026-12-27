//! Ports `orchestration-v2/PullRequestSyncReactor.ts`: keeps the snapshots of linked pull requests
//! as their hosts have them, and links what an agent opens from a shell.
//!
//! This file has the cadence and what a host's answer looks like in a link. `shell_commands` reads
//! what an agent ran, `native_stack_key_of` sweeps, and `start` says when.

#![allow(dead_code)]

use ortres_shared::url::parse_url;
use serde_json::{Map, Value, json};

use crate::orchestrator::helpers::{list, spread, text};

mod inputs;
mod native_stack_key_of;
mod shell_commands;
mod start;
pub(crate) mod support;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_hosts;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

pub use inputs::*;
pub use shell_commands::ShellCommands;
pub use start::PullRequestSyncReactor;

const SLOW_SYNC_INTERVAL_MS: i64 = 15 * 60 * 1_000;
/// Every server polls every open linked pull request, and most of them sit untouched for days.
/// One nobody has updated for `QUIET_AFTER_MS` is read on the quiet cadence instead of each sweep;
/// requested refreshes, watches and a host CLI's merge command still read it at once.
pub const QUIET_AFTER_MS: i64 = 30 * 60 * 1_000;
pub const QUIET_SYNC_INTERVAL_MS: i64 = 5 * 60 * 1_000;
/// A pull request closed this long ago is rarely reopened, so the sweep stops reading it, as it
/// does merged ones. A reader that sees it open, or a requested refresh, still reads it at once.
const CLOSED_FINAL_AFTER_MS: i64 = 24 * 60 * 60 * 1_000;
/// A link whose host read failed waits a sweep, then twice as long after each further failure.
const FAILED_READ_BACKOFF_MS: i64 = 60 * 1_000;

/// `snapshotFieldsOf`: a `ThreadPullRequestSnapshot` without its `syncedAt`.
fn snapshot_fields_of(summary: &Value) -> Value {
    let mut fields = json!({
        "state": summary["state"],
        "title": summary["title"],
        "headBranch": summary["headBranch"],
        "baseBranch": summary["baseBranch"],
        "isDraft": summary["isDraft"].as_bool().unwrap_or(false),
        "updatedAt": summary["updatedAt"],
        "closedAt": summary["closedAt"],
        "mergedAt": summary["mergedAt"],
    });
    let optional: Map<String, Value> = [
        "author",
        "additions",
        "deletions",
        "changedFiles",
        "reviewDecision",
        "checksState",
        "mergeability",
        "rebaseRequired",
    ]
    .into_iter()
    .filter_map(|key| Some((key.to_owned(), summary.get(key)?.clone())))
    .collect();
    if let Some(fields) = fields.as_object_mut() {
        fields.extend(optional);
    }
    fields
}

/// `withKnownMergeability`. GitHub briefly returns unknown after base pushes; other hosts may mean a
/// lasting condition.
fn with_known_mergeability(previous: &Value, fields: &Value, provider: &Value) -> Value {
    let is_brief = provider == "github"
        && fields["state"] == "open"
        && fields["mergeability"] == "unknown"
        && previous.get("updatedAt") == fields.get("updatedAt")
        && previous["state"] == "open";
    match previous.get("mergeability") {
        Some(known) if is_brief && known != "unknown" => {
            spread(fields, json!({ "mergeability": known }))
        }
        _ => fields.clone(),
    }
}

/// `avatarIdentity`. Rotating ghe.com avatar tokens should not make otherwise identical snapshots
/// differ.
fn avatar_identity(author: &Value) -> Option<String> {
    let avatar_url = text(author, "avatarUrl")?;
    let is_ghe = |host: &str| host == "ghe.com" || host.ends_with(".ghe.com");
    let Some(mut url) =
        parse_url(avatar_url, None).filter(|url| url.host_str().is_some_and(is_ghe))
    else {
        return Some(avatar_url.to_owned());
    };
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| name != "token")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    url.set_query(None);
    if !pairs.is_empty() {
        url.query_pairs_mut().extend_pairs(pairs);
    }
    Some(url.into())
}

/// `snapshotFieldsEqual`.
fn snapshot_fields_equal(left: &Value, right: &Value) -> bool {
    // An absent one of these is the same as `null`.
    const NULLABLE: [&str; 10] = [
        "state",
        "title",
        "headBranch",
        "baseBranch",
        "isDraft",
        "updatedAt",
        "closedAt",
        "mergedAt",
        "reviewDecision",
        "checksState",
    ];
    const OPTIONAL: [&str; 5] = [
        "additions",
        "deletions",
        "changedFiles",
        "mergeability",
        "rebaseRequired",
    ];
    NULLABLE.iter().all(|key| left[*key] == right[*key])
        && OPTIONAL.iter().all(|key| left.get(key) == right.get(key))
        && left["author"]["login"] == right["author"]["login"]
        && avatar_identity(&left["author"]) == avatar_identity(&right["author"])
}

/// `stacksEqual` of two `stack` values, each `null` or a `ThreadPullRequestStack`.
fn stacks_equal(left: &Value, right: &Value) -> bool {
    if left.is_null() || right.is_null() {
        return left.is_null() && right.is_null();
    }
    let have_equal = |left: &Value, right: &Value, keys: &[&str]| {
        keys.iter().all(|key| left.get(key) == right.get(key))
    };
    let (left_layers, right_layers) = (list(left, "layers"), list(right, "layers"));
    have_equal(left, right, &["kind", "id", "number", "url", "base"])
        && left_layers.len() == right_layers.len()
        && left_layers
            .iter()
            .zip(right_layers)
            .all(|(left, right)| have_equal(left, right, &["number", "headBranch", "state"]))
}
