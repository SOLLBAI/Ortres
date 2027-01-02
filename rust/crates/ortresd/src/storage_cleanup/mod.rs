#![allow(dead_code)]

//! Port of `apps/server/src/storageCleanup.ts`: deletes the worktrees, scratch folders, logs and
//! checkpoint refs that nothing needs any more. It deletes the user's files, so a condition that
//! cannot be read keeps.

use std::collections::{HashMap, HashSet};
use std::path::MAIN_SEPARATOR as SEP;

use ortres_fs::read_file::resolve_absolute;
use ortres_orchestration::thread_settlement_service::thread_has_queued_turn_start;
use ortres_orchestration::usage_limit_recovery_worker::MAX_OVERDUE_ARM_MS;
use ortres_shared::date_parse::date_parse;
use ortres_shared::project_settings::{WorktreeCleanupRules, resolve_worktree_cleanup};
use ortres_shared::server_settings::ServerSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod checkpoint_scratch;
pub mod files;
#[cfg(test)]
mod folder_report_tests;
#[cfg(test)]
mod folder_tests;
pub mod git_checks;
pub mod inputs;
pub mod leftovers;
pub mod live;
pub mod measure;
pub mod orphans;
pub mod rebuildable;
pub mod records;
pub mod service;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod thread_branch_tests;
#[cfg(test)]
mod thread_tests;
pub mod worktrees;

/// Title left on a deleted thread once its content is purged.
pub const DELETED_THREAD_TITLE: &str = "Deleted thread";

pub const DAY_MS: i64 = 86_400_000;
/// Give settle scripts time to open terminals that protect the worktree.
pub const SETTLE_SCRIPT_GRACE_MS: i64 = 60_000;
/// Worktree creation can precede its thread row, including review-guide checkouts.
pub const ORPHAN_WORKTREE_GRACE_MS: i64 = 60 * 60 * 1_000;
pub const REPORT_ENTRY_LIMIT: usize = 200;
/// `TEAM_SESSION_THREAD_TAG` of the contracts.
pub const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";

/// What `sentence` does.
pub fn sentence(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// `Intl.ListFormat("en")`: `a`, `a and b`, `a, b, and c`.
pub fn format_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// An error that ends one worktree's cleanup: a `GitCommandError` as JSON, or the message of any
/// other error.
#[derive(Debug, Clone, PartialEq)]
pub enum CleanupError {
    Git(Value),
    Failed(String),
}

fn first_line(text: &str) -> &str {
    let line = text.split('\n').next().unwrap_or_default();
    line.strip_suffix('\r').unwrap_or(line)
}

impl CleanupError {
    /// `cleanupFailureReason`.
    pub fn reason(&self) -> String {
        match self {
            Self::Git(error) => {
                let text = |key: &str| error[key].as_str().unwrap_or_default();
                let reason = match error["reason"].as_str() {
                    Some(reason) => format!(" ({reason})"),
                    None => String::new(),
                };
                format!(
                    "{}: {}{reason}",
                    text("command"),
                    first_line(text("detail"))
                )
            }
            Self::Failed(message) => first_line(message).to_owned(),
        }
    }

    /// The message of a failed file operation, worded as Effect's `PlatformError`.
    pub fn file(method: &str, path: &str, error: &std::io::Error) -> Self {
        let tag = match error.kind() {
            std::io::ErrorKind::NotFound => "NotFound",
            std::io::ErrorKind::PermissionDenied => "PermissionDenied",
            std::io::ErrorKind::AlreadyExists => "AlreadyExists",
            std::io::ErrorKind::WouldBlock => "WouldBlock",
            std::io::ErrorKind::TimedOut => "TimedOut",
            std::io::ErrorKind::InvalidData => "InvalidData",
            _ => "Unknown",
        };
        Self::Failed(format!("{tag}: FileSystem.{method} ({path}): {error}"))
    }
}

impl std::fmt::Display for CleanupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[serde(rename = "worktree")]
    Worktree,
    #[serde(rename = "browser-artifacts")]
    BrowserArtifacts,
    #[serde(rename = "logs")]
    Logs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Removed,
    Kept,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    Automatic,
    Manual,
}

/// `Schema.NullOr` without a decoding default: the key must be there.
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

/// `StorageCleanupReportEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportEntry {
    pub kind: Kind,
    pub outcome: Outcome,
    pub reason: String,
    #[serde(deserialize_with = "present")]
    pub path: Option<String>,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(deserialize_with = "present")]
    pub thread_id: Option<String>,
    #[serde(deserialize_with = "present")]
    pub thread_title: Option<String>,
    #[serde(default)]
    pub bytes: Option<u64>,
    #[serde(default)]
    pub files: Option<u64>,
    /// Space freed inside a worktree that was kept; `bytes` is the size of what was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_freed: Option<u64>,
}

impl ReportEntry {
    /// A kept worktree entry nothing is known about yet.
    pub fn worktree(path: Option<String>) -> Self {
        Self {
            kind: Kind::Worktree,
            outcome: Outcome::Kept,
            reason: String::new(),
            path,
            project_path: None,
            thread_id: None,
            thread_title: None,
            bytes: None,
            files: None,
            bytes_freed: None,
        }
    }

    pub fn with(&self, outcome: Outcome, reason: impl Into<String>) -> Self {
        Self {
            outcome,
            reason: reason.into(),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub removed: u64,
    pub kept: u64,
    pub failed: u64,
}

/// `StorageCleanupReport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub trigger: Trigger,
    pub started_at: String,
    pub finished_at: String,
    pub entries: Vec<ReportEntry>,
    pub counts: Counts,
    pub omitted_count: usize,
    pub bytes_freed: u64,
}

pub fn worktree_cleanup_enabled(rules: &WorktreeCleanupRules) -> bool {
    rules.worktree_after_days.is_some()
        || rules.worktree_settled_after_days.is_some()
        || rules.worktree_on_merge
        || rules.worktree_on_delete
        || rules.worktree_unchanged
}

fn overrides(settings: &ServerSettings) -> impl Iterator<Item = (&String, &Value)> {
    (settings.get("projectSettingsOverrides"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

pub fn any_worktree_policy(
    settings: &ServerSettings,
    predicate: impl Fn(&WorktreeCleanupRules) -> bool,
) -> bool {
    predicate(&resolve_worktree_cleanup(settings, None))
        || overrides(settings)
            .any(|(project_id, _)| predicate(&resolve_worktree_cleanup(settings, Some(project_id))))
}

pub fn same_project_worktree_policies(left: &ServerSettings, right: &ServerSettings) -> bool {
    let policies = |settings: &ServerSettings| -> HashMap<String, Value> {
        overrides(settings)
            .filter_map(|(id, record)| Some((id.clone(), record.get("worktreeCleanup")?.clone())))
            .collect()
    };
    policies(left) == policies(right)
}

/// `LimitRecoverySettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitRecoverySettings {
    pub auto_resume_limited_threads: bool,
    pub snooze_limited_threads: bool,
}

impl LimitRecoverySettings {
    pub fn read(settings: &ServerSettings) -> Self {
        let flag = |key: &str| settings.get(key).and_then(Value::as_bool) == Some(true);
        Self {
            auto_resume_limited_threads: flag("autoResumeLimitedThreads"),
            snooze_limited_threads: flag("snoozeLimitedThreads"),
        }
    }
}

pub fn text<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record[key].as_str()
}

pub fn millis(record: &Value, key: &str) -> Option<i64> {
    record[key].as_str().and_then(date_parse)
}

pub fn storage_cleanup_thread_idle(
    thread: &Value,
    now: i64,
    settings: LimitRecoverySettings,
) -> bool {
    !thread["worktreePath"].is_null() && thread_idle(thread, now, settings)
}

pub fn thread_idle(thread: &Value, now: i64, settings: LimitRecoverySettings) -> bool {
    thread["activeRunId"].is_null()
        && matches!(
            text(thread, "status"),
            Some("idle" | "completed" | "interrupted" | "failed" | "cancelled" | "rolled_back")
        )
        && thread["pendingBackgroundTasks"]
            .as_array()
            .is_none_or(Vec::is_empty)
        && thread["pendingRuntimeRequest"].is_null()
        && !thread_has_queued_turn_start(thread, now)
        && !held_for_limit_recovery(thread, now, settings)
}

/// A run held for its usage-limit reset has its work still ahead of it, and a fresh worktree would
/// otherwise look unchanged and be removed before it runs.
fn held_for_limit_recovery(thread: &Value, now: i64, settings: LimitRecoverySettings) -> bool {
    let Some(reset_at) = text(thread, "usageLimitResetAt").filter(|value| !value.is_empty()) else {
        return false;
    };
    if text(thread, "status") != Some("failed")
        || text(thread, "lastErrorClass") != Some("usage_limit")
        || !thread["archivedAt"].is_null()
        || text(thread, "settledOverride") == Some("settled")
    {
        return false;
    }
    let reset_ms = date_parse(reset_at);
    let recovery = &thread["limitRecovery"];
    if recovery.is_object()
        && recovery["runId"] == thread["latestRunId"]
        && recovery["resetAt"] == thread["usageLimitResetAt"]
    {
        // An auto-resume holds until its continuation replaces the failed run.
        return recovery["autoResume"] == true
            || (recovery["snooze"] == true && reset_ms.is_some_and(|reset| reset > now));
    }
    // The recovery worker arms this failure on a later tick; hold it until then. Like the worker,
    // skip a reset that had already passed when the run ended or that is too overdue to arm.
    let ended = millis(thread, "latestRunCompletedAt").or_else(|| millis(thread, "updatedAt"));
    let Some(reset_ms) = reset_ms else {
        return false;
    };
    if ended.is_some_and(|ended| reset_ms <= ended) || now - reset_ms > MAX_OVERDUE_ARM_MS {
        return false;
    }
    settings.auto_resume_limited_threads || (settings.snooze_limited_threads && reset_ms > now)
}

/// PR metadata refreshes must not reset the inactivity clock. `None` when no date can be read.
pub fn storage_cleanup_activity_at(thread: &Value) -> Option<i64> {
    [
        "createdAt",
        "latestUserMessageAt",
        "latestRunRequestedAt",
        "latestRunStartedAt",
        "latestRunCompletedAt",
    ]
    .iter()
    .filter_map(|key| millis(thread, key))
    .max()
}

fn parent_id(thread: &Value) -> Option<&str> {
    thread["lineage"]["parentThreadId"].as_str()
}

/// Only a complete subagent or side chat chain within this worktree shares ownership. The index of
/// the owner in `threads`.
pub fn worktree_owner(threads: &[&Value]) -> Option<usize> {
    if threads.len() == 1 {
        return Some(0);
    }
    let by_id: HashMap<&str, &Value> = threads
        .iter()
        .filter_map(|thread| Some((text(thread, "id")?, *thread)))
        .collect();
    let tops: Vec<usize> = (0..threads.len())
        .filter(|&index| parent_id(threads[index]).is_none_or(|id| !by_id.contains_key(id)))
        .collect();
    let [owner_index] = tops[..] else {
        return None;
    };
    let owner = threads[owner_index];
    for thread in threads {
        let mut current: &Value = thread;
        let mut seen = HashSet::new();
        while text(current, "id") != text(owner, "id") {
            let lineage = &current["lineage"];
            if !seen.insert(text(current, "id"))
                || (lineage["relationshipToParent"] != "subagent" && lineage["sideChat"] != true)
                || lineage["rootThreadId"] != owner["lineage"]["rootThreadId"]
            {
                return None;
            }
            current = parent_id(current).and_then(|id| by_id.get(id))?;
        }
    }
    Some(owner_index)
}

/// The thread and the parents that settle it, ending with the settled one; empty when none does.
pub fn worktree_settlement_chain<'a>(
    thread: &'a Value,
    by_id: &HashMap<&str, &'a Value>,
    now: i64,
    settings: LimitRecoverySettings,
) -> Vec<&'a Value> {
    let mut chain = vec![thread];
    let mut current = thread;
    while current["settledAt"].is_null() {
        if current["lineage"]["relationshipToParent"] != "subagent"
            || current["settledOverride"] == "active"
            || !current["pinnedAt"].is_null()
        {
            return Vec::new();
        }
        let Some(parent) = parent_id(current).and_then(|id| by_id.get(id).copied()) else {
            return Vec::new();
        };
        if chain.iter().any(|member| member["id"] == parent["id"])
            || parent["projectId"] != thread["projectId"]
            || parent["lineage"]["rootThreadId"] != thread["lineage"]["rootThreadId"]
            || !thread_idle(parent, now, settings)
        {
            return Vec::new();
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

/// `GitBranchPullRequest`, as far as cleanup reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPullRequest {
    pub state: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_sha: Option<String>,
}

/// What the merged check needs to know about a worktree.
#[derive(Debug, Clone, Copy)]
pub struct MergedWorktree<'a> {
    pub branch: &'a str,
    pub default_branch: &'a str,
    pub head_sha: &'a str,
    pub integrated: bool,
}

/// Squash/rebase merges require the merged PR to name this exact head commit.
pub fn storage_cleanup_pull_request_merged(
    pull_request: Option<&BranchPullRequest>,
    worktree: MergedWorktree<'_>,
) -> bool {
    pull_request.is_some_and(|pull_request| {
        pull_request.state == "merged"
            && (worktree.integrated
                || (pull_request.head_ref == worktree.branch
                    && pull_request.base_ref == worktree.default_branch
                    && pull_request.head_sha.as_deref() == Some(worktree.head_sha)))
    })
}

/// `path.resolve`.
pub fn resolve(target: &str) -> String {
    resolve_absolute(target)
}

/// What paths are compared by. Never opened.
pub fn path_key(target: &str) -> String {
    let resolved = resolve(target);
    if cfg!(windows) {
        resolved.to_lowercase()
    } else {
        resolved
    }
}

/// Whether `target` is below `root`; a folder is not inside itself.
pub fn inside(root: &str, target: &str) -> bool {
    let (mut root, target) = (path_key(root), path_key(target));
    if !root.ends_with(SEP) {
        root.push(SEP);
    }
    target.len() > root.len() && target.starts_with(&root)
}
