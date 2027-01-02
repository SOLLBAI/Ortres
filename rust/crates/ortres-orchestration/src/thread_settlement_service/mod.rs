//! Ports `orchestration-v2/ThreadSettlementService.ts`: settles the threads whose work is done, and
//! cleans up after a settled one.
//!
//! This file decides when a thread settles. `auto_settlement_settings_key` reads what a decision
//! needs, and `full_sweeps` says when.

#![allow(dead_code)]

use ortres_shared::agent_awareness::{
    background_work_holds_completion, is_pull_request_watch_task,
};
use ortres_shared::date_parse::date_parse;
use ortres_store::thread_pull_requests::{
    ChangeRequestHosts, ThreadPullRequestKeySource, visible_thread_pull_requests,
};
use serde_json::Value;

use crate::orchestrator::helpers::{QUEUED_TURN_START_GRACE_MS, list, number, text};
use crate::pull_request_sync_reactor::support::thread_pull_request_key_of;

mod auto_settlement_settings_key;
mod full_sweeps;
mod inputs;

pub use auto_settlement_settings_key::auto_settlement_settings_key;
pub use full_sweeps::{ThreadSettlementServiceV2, turn_item_update_can_end_background_work};
pub use inputs::*;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

/// `SettlementPullRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettlementPullRequest {
    /// `open`, `closed` or `merged`.
    pub state: String,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
}

impl From<&Value> for SettlementPullRequest {
    /// From a summary, a link's snapshot or a `GitBranchPullRequest`.
    fn from(pull_request: &Value) -> Self {
        let owned = |key: &str| text(pull_request, key).map(str::to_owned);
        Self {
            state: owned("state").unwrap_or_default(),
            closed_at: owned("closedAt"),
            merged_at: owned("mergedAt"),
        }
    }
}

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1_000.0;

/// `toMillis` of an encoded time.
fn to_millis(row: &Value, key: &str) -> Option<i64> {
    text(row, key).and_then(date_parse)
}

/// `latestMillis`.
fn latest_millis<const N: usize>(values: [Option<i64>; N]) -> Option<i64> {
    values.into_iter().flatten().max()
}

fn thread_activity_at_ms(thread: &Value) -> i64 {
    latest_millis([
        to_millis(thread, "latestUserMessageAt"),
        to_millis(thread, "latestRunRequestedAt"),
        to_millis(thread, "latestRunStartedAt"),
        to_millis(thread, "latestRunCompletedAt"),
    ])
    .or_else(|| to_millis(thread, "createdAt"))
    .unwrap_or_default()
}

fn pull_request_matches_project(
    hosts: &dyn ChangeRequestHosts,
    pull_request: &Value,
    project: &Value,
) -> bool {
    let project_key = text(&project["repositoryIdentity"], "canonicalKey");
    match (text(pull_request, "repositoryKey"), project_key) {
        (Some(own), Some(project)) => {
            hosts.canonical_repository_key(own) == hosts.canonical_repository_key(project)
        }
        _ => false,
    }
}

fn branch_pull_request_key(hosts: &dyn ChangeRequestHosts, pull_request: &Value) -> Option<String> {
    let own_number = pull_request["number"].as_u64()?;
    let parsed = text(pull_request, "url")
        .and_then(|url| hosts.parse_change_request_url(url))
        .filter(|parsed| parsed.number == own_number);
    let source = match parsed {
        Some(parsed) => ThreadPullRequestKeySource {
            host: parsed.host,
            repository: parsed.repository,
            number: parsed.number,
            authority: parsed.authority,
            url: None,
        },
        None => {
            let (host, repository) = text(pull_request, "repositoryKey")?.split_once('/')?;
            if host.is_empty() {
                return None;
            }
            ThreadPullRequestKeySource {
                host: host.to_owned(),
                repository: repository.to_owned(),
                number: own_number,
                ..ThreadPullRequestKeySource::default()
            }
        }
    };
    Some(thread_pull_request_key_of(hosts, &source))
}

/// When the linked pull request merged or closed. `None` is TypeScript's `-Infinity`, and is less
/// than every time too.
fn link_terminal_at_ms(link: &Value) -> Option<i64> {
    let snapshot = &link["snapshot"];
    let key = if snapshot["state"] == "merged" {
        "mergedAt"
    } else {
        "closedAt"
    };
    to_millis(snapshot, key)
}

/// Exclude links added after merge or close; they record completed work rather than outcomes this
/// thread awaits.
fn settlement_pull_request_links(links: &[Value]) -> Vec<Value> {
    let mut links = visible_thread_pull_requests(links);
    links.retain(|link| {
        let snapshot = &link["snapshot"];
        if snapshot.is_null() || snapshot["state"] == "open" {
            return true;
        }
        match to_millis(link, "linkedAt") {
            None => true,
            Some(linked_at_ms) => link_terminal_at_ms(link) >= Some(linked_at_ms),
        }
    });
    links
}

/// Absolute age bounds clock skew in both directions and expires stale pre-adoption data.
pub fn thread_has_queued_turn_start(thread: &Value, now_ms: i64) -> bool {
    let Some(message_at_ms) = to_millis(thread, "latestUserMessageAt") else {
        return false;
    };
    if thread["status"] == "failed" || (now_ms - message_at_ms).abs() > QUEUED_TURN_START_GRACE_MS {
        return false;
    }
    if thread["latestRunId"].is_null() {
        return true;
    }
    [
        "latestRunRequestedAt",
        "latestRunStartedAt",
        "latestRunCompletedAt",
    ]
    .iter()
    .all(|key| to_millis(thread, key).is_none_or(|value| value < message_at_ms))
}

fn pull_request_settles(
    thread: &Value,
    pull_request: &SettlementPullRequest,
    auto_settle_on_merge: bool,
) -> bool {
    let terminal_at = match pull_request.state.as_str() {
        "closed" => &pull_request.closed_at,
        "merged" if auto_settle_on_merge => &pull_request.merged_at,
        _ => return false,
    };
    let user_anchor_ms = latest_millis([
        to_millis(thread, "createdAt"),
        to_millis(thread, "latestResumingMessageAt"),
    ]);
    match (terminal_at.as_deref().and_then(date_parse), user_anchor_ms) {
        (Some(pull_request_at_ms), Some(user_anchor_ms)) => pull_request_at_ms >= user_anchor_ms,
        _ => false,
    }
}

pub fn is_auto_settlement_candidate(thread: &Value, now_ms: i64) -> bool {
    let is_set = |key: &str| !thread[key].is_null();
    if is_set("archivedAt") || is_set("settledOverride") {
        return false;
    }
    if is_set("pinnedAt") || is_set("autoSettleDisabledAt") {
        return false;
    }
    if is_set("pendingRuntimeRequest") {
        return false;
    }
    // A guest is waiting on the owner; settling would hide the Request.
    if number(thread, "pendingGuestMessageCount") > 0 {
        return false;
    }
    if is_set("activityRunStatus") {
        return false;
    }
    let pending_tasks = list(thread, "pendingBackgroundTasks");
    if background_work_holds_completion(pending_tasks) {
        return false;
    }
    // Settling ends a watch, which would silently drop a reviewer's later comments.
    if pending_tasks.iter().any(is_pull_request_watch_task) {
        return false;
    }
    if thread_has_queued_turn_start(thread, now_ms) {
        return false;
    }
    // Interrupted runs must keep the same snooze protection the sidebar shows.
    !is_snoozed(thread, now_ms)
}

/// Match client effectiveSnoozed so agents and sidebar agree.
pub fn is_snoozed(thread: &Value, now_ms: i64) -> bool {
    let indefinite = thread["snoozedIndefinitely"] == true;
    if !indefinite && to_millis(thread, "snoozedUntil").is_none_or(|until_ms| until_ms <= now_ms) {
        return false;
    }
    // Same as the client: a waiting guest message wakes the thread, and the snooze stays stored.
    if number(thread, "pendingGuestMessageCount") > 0 {
        return false;
    }
    let snoozed_at_ms = to_millis(thread, "snoozedAt");
    // Whether something at `at_ms` came after the snooze. Without its time, everything did.
    let is_later = |at_ms: Option<i64>| match (at_ms, snoozed_at_ms) {
        (_, None) => true,
        (at_ms, Some(snoozed_at_ms)) => at_ms.is_some_and(|at_ms| at_ms > snoozed_at_ms),
    };
    let request = &thread["pendingRuntimeRequest"];
    if !request.is_null()
        && (request["kind"] != "user_input" || is_later(to_millis(request, "createdAt")))
    {
        return false;
    }
    let woke_on_error =
        thread["status"] == "failed" && is_later(to_millis(thread, "latestRunCompletedAt"));
    !woke_on_error
}

/// The settings that decide, of the thread's project.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoSettlementSettings {
    pub auto_settle_after_days: Option<f64>,
    pub auto_settle_on_merge: bool,
    pub auto_settle_keep_pull_requests: bool,
}

/// `resolveAutoSettlementAt`: when `thread` was done, in epoch milliseconds, or `None` when it does
/// not settle now.
pub fn resolve_auto_settlement_at(
    thread: &Value,
    pull_request: Option<&SettlementPullRequest>,
    now_ms: i64,
    settings: AutoSettlementSettings,
) -> Option<i64> {
    let links = settlement_pull_request_links(list(thread, "pullRequests"));
    if links.iter().any(|link| link["snapshot"].is_null()) {
        return None;
    }
    // An open link means the pull request has not finished, so only inactivity
    // can settle the thread, never a merged or closed lookup.
    let has_open_link = links.iter().any(|link| link["snapshot"]["state"] == "open");
    // `reduce` keeps the first of equal ones, unlike `max_by_key`.
    let latest_link = links.iter().reduce(|current, candidate| {
        if link_terminal_at_ms(candidate) > link_terminal_at_ms(current) {
            candidate
        } else {
            current
        }
    });
    let pull_request = match latest_link {
        _ if has_open_link => None,
        Some(latest) => Some(SettlementPullRequest::from(&latest["snapshot"])),
        None => pull_request.cloned(),
    };
    if !is_auto_settlement_candidate(thread, now_ms) {
        return None;
    }
    let activity_at_ms = thread_activity_at_ms(thread);
    let has_settling_pull_request = pull_request.as_ref().is_some_and(|pull_request| {
        pull_request_settles(thread, pull_request, settings.auto_settle_on_merge)
    });
    if has_settling_pull_request {
        return Some(activity_at_ms);
    }
    let has_pull_request = has_open_link
        || pull_request.is_some()
        || !thread["linkedPullRequest"].is_null()
        || !thread["branchPullRequest"].is_null();
    if settings.auto_settle_keep_pull_requests && has_pull_request {
        return None;
    }
    let after_days = settings.auto_settle_after_days?;
    let timer_wake_at_ms = to_millis(thread, "snoozedUntil").filter(|until_ms| *until_ms <= now_ms);
    let inactivity_at_ms = latest_millis([
        Some(activity_at_ms),
        to_millis(thread, "lastSnoozeWakeAt"),
        timer_wake_at_ms,
    ])?;
    ((inactivity_at_ms as f64) < now_ms as f64 - after_days * DAY_MS).then_some(inactivity_at_ms)
}
