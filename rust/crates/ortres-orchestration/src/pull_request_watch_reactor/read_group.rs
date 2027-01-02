//! When a pull request is read again, and what a read says about each of its watches.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::{BoxFuture, join};
use ortres_shared::date_parse::date_parse;
use serde_json::Value;
use tokio::sync::Semaphore;

use super::wakes::{HeldWake, Wake};
use super::{Group, Reactor, Target, WatchEndReason, WatchFingerprint, decode};
use crate::orchestrator::helpers::{list, text};
use crate::pull_request_sync_reactor::support::{Failure, caught};
use crate::pull_request_watch::tag_names::{PullRequestWatchEndDetail, pull_request_watch_message};
use crate::pull_request_watch::{
    PULL_REQUEST_WATCH_NO_CHECKS_MS, PullRequestDetail, PullRequestWatchChange,
    evaluate_pull_request_watch,
};

pub(super) const READ_FAILURE_LIMIT: u32 = 8;
/// Without fingerprints, reread quiet PRs on snapshot changes or this interval to catch edits.
const QUIET_REREAD_MS: i64 = 10 * 60_000;
/// Reread despite unchanged fingerprints; they miss review-thread comment edits.
const FINGERPRINT_REREAD_MS: i64 = 30 * 60_000;

#[derive(Debug, Clone)]
pub(super) struct LastRead {
    at: i64,
    fingerprint: String,
    in_flight: bool,
    remarks_complete: bool,
    /// The [`Target::watch_key`]s it was for.
    watches: HashSet<String>,
    host: Option<WatchFingerprint>,
}

impl LastRead {
    fn has_all_of(&self, group: &Group) -> bool {
        let mut targets = group.targets.iter();
        targets.all(|target| self.watches.contains(&target.watch_key()))
    }

    fn remarks(&self) -> Option<&str> {
        self.host.as_ref().map(|host| host.remarks.as_str())
    }

    fn status(&self) -> Option<&str> {
        self.host.as_ref().map(|host| host.status.as_str())
    }
}

/// `ReadPlan`.
struct ReadPlan {
    detail: bool,
    activity: bool,
}

/// The host refuses reads until its rate limit resets.
struct Paused;

/// The reason of the `PullRequestProviderError` that `cause` has.
fn provider_failure_reason(cause: &Failure) -> Option<&str> {
    let Failure::Encoded(error) = cause else {
        return None;
    };
    let is_provider_error = error["_tag"] == "PullRequestOperationError"
        && error["cause"]["_tag"] == "PullRequestProviderError";
    is_provider_error
        .then(|| text(&error["cause"], "reason"))
        .flatten()
}

fn plan_read(
    group: &Group,
    last: Option<&LastRead>,
    fingerprint: Option<&WatchFingerprint>,
    now: i64,
) -> ReadPlan {
    let Some(last) = last.filter(|last| last.has_all_of(group)) else {
        return ReadPlan {
            detail: true,
            activity: true,
        };
    };
    // Nothing on the host changes when the no-checks deadline passes, or when a push to another
    // branch clears a watch's answer, so either alone prompts a read.
    let is_check_due = group.targets.iter().any(|target| {
        let watch = &target.watch;
        let awaited_since = text(watch, "checksAwaitedSince").and_then(date_parse);
        watch.get("checksPending").is_none()
            || awaited_since.is_some_and(|since| now - since >= PULL_REQUEST_WATCH_NO_CHECKS_MS)
    });
    let Some(fingerprint) = fingerprint else {
        let read = last.in_flight
            || !last.remarks_complete
            || last.fingerprint != group.fingerprint
            || now - last.at >= QUIET_REREAD_MS;
        return ReadPlan {
            detail: read || is_check_due,
            activity: read,
        };
    };
    let activity = last.remarks() != Some(fingerprint.remarks.as_str())
        || !last.remarks_complete
        || now - last.at >= FINGERPRINT_REREAD_MS;
    ReadPlan {
        detail: activity
            || is_check_due
            || last.status() != Some(fingerprint.status.as_str())
            || (last.in_flight && !fingerprint.covers_detail),
        activity,
    }
}

/// `watchesEqual`, where an absent field is not `null`.
fn watches_equal(left: &Value, right: &Value) -> bool {
    const FIELDS: [&str; 16] = [
        "startedAt",
        "headSha",
        "failedChecks",
        "passed",
        "passedChecks",
        "remarksThrough",
        "remarkIds",
        "reportedPreMergeFailures",
        "conflicting",
        "rebaseRequired",
        "mergeQueueRemovalId",
        "wakes",
        "awaitingBaseline",
        "checksAwaitedSince",
        "checksPending",
        "until",
    ];
    let is_announced = |watch: &Value| watch["approvalAnnounced"] == true;
    FIELDS.iter().all(|key| left.get(key) == right.get(key))
        && list(left, "owedChecks") == list(right, "owedChecks")
        && list(left, "awaitingApproval") == list(right, "awaitingApproval")
        && is_announced(left) == is_announced(right)
}

/// A step for one target of a group.
type Step<'a> = (Arc<Target>, BoxFuture<'a, Result<(), Failure>>);

impl Reactor {
    pub(super) async fn check_group(&self, group: &Group, has_changed: bool, reads: &Semaphore) {
        let pull_requests = &self.services.pull_requests;
        // The host just reported a change, so a cached fingerprint may predate it.
        if has_changed {
            pull_requests
                .invalidate(group.reference.clone(), false)
                .await;
        }
        let Ok(fingerprint) = self.fingerprint_of(group).await else {
            self.end_merged_snapshots(group).await;
            return;
        };
        // Open pull request views refresh only when the host state moved.
        if has_changed && let Some(host) = &fingerprint {
            let has_moved = {
                let state = self.state();
                let last = state.last_reads.get(&group.key);
                last.is_none_or(|last| {
                    last.status() != Some(host.status.as_str())
                        || last.remarks() != Some(host.remarks.as_str())
                })
            };
            if has_moved {
                pull_requests
                    .invalidate(group.reference.clone(), true)
                    .await;
            }
        }
        let Ok(_permit) = reads.acquire().await else {
            return;
        };
        if let Err(cause) = caught(self.read_group(group, fingerprint)).await {
            tracing::warn!(pull_request = group.key, %cause, "pull request watch check failed");
        }
    }

    async fn fingerprint_of(&self, group: &Group) -> Result<Option<WatchFingerprint>, Paused> {
        let read = async {
            let pull_requests = &self.services.pull_requests;
            let read = pull_requests.watch_fingerprint(group.reference.clone());
            Ok(read.await?)
        };
        match caught(read).await {
            Ok(fingerprint) => Ok(fingerprint),
            Err(cause) if provider_failure_reason(&cause) == Some("rate-limited") => Err(Paused),
            Err(cause) => {
                let pull_request = &group.key;
                tracing::debug!(pull_request, %cause, "pull request watch fingerprint failed");
                Ok(None)
            }
        }
    }

    async fn read_group(
        &self,
        group: &Group,
        fingerprint: Option<WatchFingerprint>,
    ) -> Result<(), Failure> {
        let now = self.services.clock.now();
        let last = self.state().last_reads.get(&group.key).cloned();
        let plan = plan_read(group, last.as_ref(), fingerprint.as_ref(), now);
        if !plan.detail {
            return Ok(());
        }
        // A new watch or changed host remarks needs a fresh view of every tail.
        let has_new_remarks = last.as_ref().is_none_or(|last| {
            !last.has_all_of(group)
                || fingerprint
                    .as_ref()
                    .is_some_and(|host| last.remarks() != Some(host.remarks.as_str()))
        });
        if has_new_remarks {
            self.state().thread_tails.remove(&group.key);
        }
        let (pull_requests, reference) = (&self.services.pull_requests, &group.reference);
        // Invalidate cached reads before using the newer fingerprint; clients receive no
        // notification.
        if fingerprint.is_some() {
            pull_requests.invalidate(reference.clone(), false).await;
        }
        let detail = async { Ok(pull_requests.fresh_detail(reference.clone()).await?) };
        let activity = async {
            if !plan.activity {
                return Ok(None);
            }
            Ok(Some(pull_requests.activity(reference.clone()).await?))
        };
        let (detail, activity) = join(caught(detail), caught(activity)).await;
        let detail: Value = match detail {
            Ok(detail) => detail,
            Err(cause) => return self.fail_read(group, cause).await,
        };
        self.state().read_failures.remove(&group.key);
        self.note_read(group, &detail, now);
        if detail["state"] != "open" {
            self.state().last_reads.remove(&group.key);
            let end: PullRequestWatchEndDetail = decode(&detail)?;
            let targets = group.targets.iter();
            let steps = targets.map(|target| self.end_step(group, target, end.clone()));
            self.each_target(group, steps.collect()).await;
            return Ok(());
        }

        // A failed comments read leaves remarks incomplete, so the next pass reads them again;
        // checks, head and conflicts from the detail still reach the evaluator.
        let activity: Option<Value> = activity.unwrap_or_else(|cause| {
            self.state().thread_tails.remove(&group.key);
            if provider_failure_reason(&cause) != Some("rate-limited") {
                let pull_request = &group.key;
                tracing::warn!(pull_request, %cause, "pull request watch activity read failed");
            }
            None
        });
        // Never advance the remark watermark past comments an incomplete read could have missed.
        let remarks = match &activity {
            Some(activity) => {
                let reread_ms = if fingerprint.is_none() {
                    QUIET_REREAD_MS
                } else {
                    FINGERPRINT_REREAD_MS
                };
                self.read_remarks(&group.key, reference, activity, now, reread_ms)
                    .await?
            }
            None => None,
        };
        let base_branch = text(&detail, "baseBranch").unwrap_or_default().to_owned();
        let detail: PullRequestDetail = decode(&detail)?;
        {
            let mut state = self.state();
            let at = match &last {
                Some(last) if !plan.activity => last.at,
                _ => {
                    let tails = state.thread_tails.get(&group.key);
                    tails.map_or(now, |tails| tails.fetched_at)
                }
            };
            let read = LastRead {
                at,
                fingerprint: group.fingerprint.clone(),
                in_flight: detail.mergeability == "unknown"
                    || detail.checks.iter().any(|check| check.status == "pending"),
                remarks_complete: if plan.activity {
                    remarks.is_some()
                } else {
                    last.is_some_and(|last| last.remarks_complete)
                },
                watches: group.targets.iter().map(|it| it.watch_key()).collect(),
                host: fingerprint,
            };
            state.last_reads.insert(group.key.clone(), read);
        }
        let mut steps: Vec<Step<'_>> = Vec::new();
        for target in &group.targets {
            let (detail, remarks, base_branch) = (&detail, remarks.as_deref(), &base_branch);
            let step = Box::pin(async move {
                let report = evaluate_pull_request_watch(&target.watch, detail, remarks, now);
                if report.changes.is_empty() {
                    if watches_equal(&report.next, &target.watch) {
                        return Ok(());
                    }
                    return self.record(target, Some(&report.next), None, None).await;
                }
                let has_remarks = |change: &PullRequestWatchChange| {
                    matches!(change, PullRequestWatchChange::Remarks { .. })
                };
                let wake = Wake {
                    message: pull_request_watch_message(
                        target.link["number"].as_i64().unwrap_or_default(),
                        target.url(),
                        base_branch,
                        text(&report.next, "headSha"),
                        &report,
                    ),
                    includes_remarks: Some(report.changes.iter().any(has_remarks)),
                };
                let (group_key, target) = (group.key.clone(), Arc::clone(target));
                // An ending watch keeps what this pass saw, so watching again starts from it.
                self.hold(if report.exhausted {
                    HeldWake {
                        group_key,
                        target,
                        next: None,
                        ended_watch: Some(report.next),
                        wake,
                        reason: Some(WatchEndReason::CommentLimit),
                    }
                } else {
                    HeldWake {
                        group_key,
                        target,
                        next: Some(report.next),
                        ended_watch: None,
                        wake,
                        reason: None,
                    }
                });
                Ok(())
            });
            steps.push((Arc::clone(target), step));
        }
        self.each_target(group, steps).await;
        Ok(())
    }

    async fn fail_read(&self, group: &Group, cause: Failure) -> Result<(), Failure> {
        self.state().last_reads.remove(&group.key);
        let unended = self.end_merged_snapshots(group).await;
        if unended.is_empty() {
            self.state().read_failures.remove(&group.key);
            return Ok(());
        }
        match provider_failure_reason(&cause) {
            Some("rate-limited") => return Ok(()),
            // Transport and host failures can outlast the failure limit; keep the watch for
            // recovery.
            Some("failed") => {
                self.state().read_failures.remove(&group.key);
                return Err(cause);
            }
            _ => {}
        }
        let failures = {
            let mut state = self.state();
            let failures = state.read_failures.entry(group.key.clone()).or_default();
            *failures += 1;
            *failures
        };
        if failures >= READ_FAILURE_LIMIT {
            let mut steps: Vec<Step<'_>> = Vec::new();
            for target in unended {
                let step = Box::pin(self.give_up(Arc::clone(&target), cause.clone()));
                steps.push((target, step));
            }
            if self.each_target(group, steps).await {
                self.state().read_failures.remove(&group.key);
            }
        }
        Err(cause)
    }

    fn note_read(&self, group: &Group, detail: &Value, now: i64) {
        let mut state = self.state();
        for target in &group.targets {
            let life = state.life_of(target);
            life.reads += 1;
            let Some(head_sha) = text(detail, "headSha") else {
                continue;
            };
            let known = life.head_sha.as_deref();
            if known.is_some_and(|known| known != head_sha) {
                life.longest_quiet_ms = life.longest_quiet_ms.max(now - life.pushed_at);
                life.pushed_at = now;
            }
            life.head_sha = Some(head_sha.to_owned());
        }
    }

    /// Whether every step succeeded.
    async fn each_target(&self, group: &Group, steps: Vec<Step<'_>>) -> bool {
        let mut has_landed = true;
        for (target, step) in steps {
            if let Err(cause) = caught(step).await {
                self.state().last_reads.remove(&group.key);
                has_landed = false;
                tracing::warn!(
                    thread_id = target.thread_id,
                    pull_request = group.key,
                    %cause,
                    "pull request watch update failed"
                );
            }
        }
        has_landed
    }

    fn end_step<'a>(
        &'a self,
        group: &Group,
        target: &Arc<Target>,
        detail: PullRequestWatchEndDetail,
    ) -> Step<'a> {
        let (group_key, owned) = (group.key.clone(), Arc::clone(target));
        let step = async move { self.finish(group_key, owned, &detail).await };
        (Arc::clone(target), Box::pin(step))
    }

    /// A merged PR's watch holds its thread from settling, so it must not wait out the host.
    /// Returns the targets that are not merged.
    async fn end_merged_snapshots(&self, group: &Group) -> Vec<Arc<Target>> {
        let mut steps: Vec<Step<'_>> = Vec::new();
        let mut unended = Vec::new();
        for target in &group.targets {
            let snapshot = &target.link["snapshot"];
            if snapshot["state"] != "merged" {
                unended.push(Arc::clone(target));
                continue;
            }
            steps.push(match decode(snapshot) {
                Ok(detail) => self.end_step(group, target, detail),
                Err(cause) => (Arc::clone(target), Box::pin(async move { Err(cause) })),
            });
        }
        self.each_target(group, steps).await;
        unended
    }
}
