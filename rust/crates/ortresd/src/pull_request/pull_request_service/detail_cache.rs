#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 9: the cached reads.

use std::sync::Arc;

use ortres_shared::js_text::locale_compare;
use serde_json::{Value, json};

use super::effect_cache::{Read, lock};
use super::provider_api::ProviderMethod;
use super::pull_request_merge_event::{
    CHECKS_CACHE_TTL, COMMIT_DIFF_CACHE_TTL, DIFF_CACHE_TTL, DIFF_SWEEP_INTERVAL,
    FILES_VIEWED_CACHE_TTL, LIST_CACHE_TTL, PullRequestService, REPORTED_STATE_DEDUPE_MS,
    detail_time_to_live, diff_cache_evictions, supersedes_reading,
};
use super::read_repository::preview_fields;
use super::revalidate::{REF_EPOCH_CAPACITY, SizedDiff, make_room, ref_of_cache_key, ref_scope};
use super::verdict_labels::{copy_fields, operation_error, optional_text, text};
use crate::pull_request::pull_request_change_breakdown::to_change_breakdown;
use crate::server_pull_request_provider::provider_diff_file_contents::ProviderFileStats;

/// `LIST_POLL_INTERVAL_MS` in `packages/contracts/src/listDelta.ts`.
pub const LIST_POLL_INTERVAL_MS: i64 = 60_000;

/// What `diffCache` holds: a diff with when its read began.
#[derive(Clone)]
pub struct DiffRead {
    pub diff: SizedDiff,
    pub observed_at: i64,
}

const FILTER_FIELDS: [&str; 7] = [
    "draft",
    "review",
    "checks",
    "author",
    "labels",
    "excludedLabels",
    "assignee",
];

/// The parts of a list input that name its cache entry, and the input they stand for.
fn list_key(input: &Value) -> (Vec<Value>, Value) {
    let part = |key: &str| input.get(key).cloned().unwrap_or(Value::Null);
    let mut normalized = json!({});
    copy_fields(
        input,
        &mut normalized,
        &[
            "state",
            "involvement",
            "projectId",
            "host",
            "limit",
            "query",
            "cursors",
        ],
    );
    let filters = input.get("filters").map(|filters| {
        let mut kept = json!({});
        copy_fields(filters, &mut kept, &FILTER_FIELDS);
        normalized["filters"] = kept;
        FILTER_FIELDS
            .iter()
            .map(|key| filters.get(*key).cloned().unwrap_or(Value::Null))
            .collect::<Vec<_>>()
    });
    let project_ids = input["projectIds"].as_array().map(|ids| {
        let mut ids: Vec<String> = ids
            .iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        ids.sort();
        normalized["projectIds"] = json!(ids);
        ids
    });
    let cursors = input["cursors"].as_object().map(|cursors| {
        let mut entries: Vec<(&String, &Value)> = cursors.iter().collect();
        entries.sort_by(|left, right| locale_compare(left.0, right.0));
        entries
    });
    let parts = vec![
        part("state"),
        part("involvement"),
        json!(filters),
        part("projectId"),
        json!(project_ids),
        part("host"),
        part("limit"),
        part("query"),
        json!(cursors),
    ];
    (parts, normalized)
}

/// `summaryFromDetail`. A detail carries no review or check summary, so the last summary's stay.
fn summary_from_detail(detail: &Value, previous: Option<Value>) -> Value {
    let mut summary = previous.unwrap_or_else(|| json!({}));
    copy_fields(
        detail,
        &mut summary,
        &[
            "provider",
            "projectId",
            "repository",
            "number",
            "title",
            "url",
            "state",
            "isDraft",
            "author",
            "additions",
            "deletions",
            "changedFiles",
            "mergeability",
            "rebaseRequired",
            "headBranch",
            "baseBranch",
            "closedAt",
            "mergedAt",
            "updatedAt",
            "observedAt",
        ],
    );
    summary
}

fn thread_pull_request_key(reference: &Value) -> Option<Value> {
    let host = optional_text(reference, "host")?;
    Some(json!({
        "host": host,
        "repository": reference["repository"],
        "number": reference["number"],
    }))
}

impl PullRequestService {
    /// `list`.
    pub async fn list(&self, input: &Value) -> Read<Value> {
        let (parts, normalized) = list_key(input);
        let delta_key = json!(parts).to_string();
        let mut keyed = vec![json!(lock(&self.0.epochs).listings)];
        keyed.extend(parts);
        let key = json!(keyed).to_string();
        let service = self.clone();
        let mut result = self
            .0
            .caches
            .list
            .get(
                &key,
                |_| LIST_CACHE_TTL,
                move || async move { service.list_uncached(normalized).await },
            )
            .await?;
        if input.get("cursors").is_some() {
            return Ok(result);
        }
        let entries = result["entries"].as_array().cloned().unwrap_or_default();
        let since = input["since"].as_i64();
        let tracked = lock(&self.0.list_deltas).observe(&delta_key, &entries, since);
        result["entries"] = json!(tracked.entries);
        result["delta"] = json!({
            "version": tracked.version,
            "reset": tracked.delta.reset,
            "added": tracked.delta.added,
            "updated": tracked.delta.updated,
            "removed": tracked.delta.removed,
        });
        result["poll"] = json!({
            "version": tracked.version,
            "notModified": tracked.not_modified,
            "intervalMs": LIST_POLL_INTERVAL_MS,
            "etag": format!("W/\"{}\"", tracked.version),
        });
        Ok(result)
    }

    /// `checks`, of a canonical reference; null where the host has no such read.
    pub(super) async fn checks_of(&self, input: Value) -> Read<Value> {
        let key = self.ref_cache_key(&input);
        let service = self.clone();
        let clock = Arc::clone(&self.0.dependencies.clock);
        // Counted from the read's start, so checks seeded from a slow detail read keep their age.
        let time_to_live = move |checks: &Value| match checks["observedAt"].as_i64() {
            Some(observed_at) => observed_at + CHECKS_CACHE_TTL - clock(),
            None => CHECKS_CACHE_TTL,
        };
        self.0
            .caches
            .checks
            .get(&key, time_to_live, move || async move {
                let input = ref_of_cache_key(&input);
                let project = service.require_project(&input).await?;
                let method = ProviderMethod::GetChangeRequestChecks;
                if !project.api.supports(method) {
                    return Ok(Value::Null);
                }
                let request = project.change_request_ref(&input);
                let (mut checks, observed_at) = service
                    .observe_read(service.ask(&project, method, request, "checks"))
                    .await?;
                checks["observedAt"] = json!(observed_at);
                Ok(checks)
            })
            .await
    }

    /// `watchFingerprint`, of a canonical reference; null where the host has no such read.
    pub(super) async fn watch_fingerprint_of(&self, input: Value) -> Read<Value> {
        let key = self.ref_cache_key(&input);
        let service = self.clone();
        self.0
            .caches
            .watch_fingerprint
            .get(
                &key,
                |_| CHECKS_CACHE_TTL,
                move || async move {
                    let input = ref_of_cache_key(&input);
                    let project = service.require_project(&input).await?;
                    let method = ProviderMethod::GetChangeRequestWatchFingerprint;
                    if !project.api.supports(method) {
                        return Ok(Value::Null);
                    }
                    let request = project.change_request_ref(&input);
                    service
                        .ask(&project, method, request, "watchFingerprint")
                        .await
                },
            )
            .await
    }

    /// The lookup of `detailCache`.
    async fn look_up_detail(&self, input: Value, key: String) -> Read<Value> {
        let stats_key = lock(&self.0.epochs).stats_cache_key(&key);
        let detail = self.detail_uncached(&ref_of_cache_key(&input)).await?;
        // GitHub and Azure detail include the same checks. Azure detail answers a failed policy
        // read with no checks, which must not be cached.
        let has_checks = detail["checks"]
            .as_array()
            .is_some_and(|checks| !checks.is_empty());
        let carries_checks = match text(&detail, "provider") {
            "github" => true,
            "azure-devops" => has_checks,
            _ => false,
        };
        let checks = &self.0.caches.checks;
        if carries_checks
            && let Some(observed_at) = detail["observedAt"].as_i64()
            && !checks.has(&key)
        {
            checks.set(
                &key,
                json!({
                    "state": detail["state"],
                    "checks": detail["checks"],
                    "observedAt": observed_at,
                }),
                observed_at + CHECKS_CACHE_TTL - self.now(),
            );
        }
        let mut stat = json!({});
        copy_fields(
            &detail,
            &mut stat,
            &[
                "projectId",
                "repository",
                "number",
                "additions",
                "deletions",
            ],
        );
        lock(&self.0.epochs).record_stats(&stats_key, stat, self.now());
        Ok(detail)
    }

    /// `lastGoodSummary.record`, unless the held summary is newer (`shouldReplaceHeldSummary`).
    pub(super) fn hold_summary(&self, key: &str, summary: &Value) {
        let held = &self.0.last_good_summary;
        if supersedes_reading(held.peek(key).as_ref(), summary) {
            held.record(key, summary.clone(), self.now());
        }
    }

    fn publish_state_change(&self, reference: &Value) {
        if let Some(key) = thread_pull_request_key(reference) {
            // Nobody may be subscribed.
            let _ = self.0.state_changes.send(key);
        }
    }

    /// `noteDetailReading`. Answers whether the reading is another than the last. Whoever is told of
    /// the details publishes the change in its state instead.
    fn note_detail_reading(&self, reference: &Value, next: &Value) -> bool {
        let scope = ref_scope(reference);
        let (changed, another) = {
            let mut epochs = lock(&self.0.epochs);
            let current = epochs.detail_states.get(&scope).cloned();
            if !supersedes_reading(current.as_ref(), next) {
                return false;
            }
            epochs.detail_states.shift_remove(&scope);
            make_room(&mut epochs.detail_states, REF_EPOCH_CAPACITY);
            let mut reading = json!({});
            copy_fields(
                next,
                &mut reading,
                &["state", "isDraft", "updatedAt", "observedAt"],
            );
            epochs.detail_states.insert(scope, reading);
            let differs = |keys: &[&str]| {
                current
                    .as_ref()
                    .is_none_or(|current| keys.iter().any(|key| current[*key] != next[*key]))
            };
            (differs(&["state", "isDraft"]), differs(&["observedAt"]))
        };
        if changed && self.0.detail_readings.get().is_none() {
            self.publish_state_change(reference);
        }
        changed || another
    }

    fn tell_of_detail(&self, reference: &Value, detail: &Value) {
        let Some(tell) = self.0.detail_readings.get() else {
            return;
        };
        let mut named = json!({});
        copy_fields(
            reference,
            &mut named,
            &[
                "projectId",
                "host",
                "repository",
                "number",
                "expectedAccountId",
            ],
        );
        tell(json!({ "reference": named, "summary": summary_from_detail(detail, None) }));
    }

    /// `reportState`: a client read this state through a route of its own.
    pub async fn report_state(&self, input: &Value) -> Read<()> {
        let reference = self.canonical_ref(&input["reference"]).await?;
        let now = self.now();
        let scope = ref_scope(&reference);
        let report = json!([input["state"], input["isDraft"]]);
        {
            let mut epochs = lock(&self.0.epochs);
            if let Some((held, at)) = epochs.reported_states.get(&scope)
                && *held == report
                && now - at < REPORTED_STATE_DEDUPE_MS
            {
                return Ok(());
            }
            epochs.reported_states.shift_remove(&scope);
            make_room(&mut epochs.reported_states, REF_EPOCH_CAPACITY);
            epochs.reported_states.insert(scope, (report, now));
        }
        self.publish_state_change(&reference);
        Ok(())
    }

    /// `detail`, of a canonical reference.
    pub(super) async fn detail_of_ref(&self, input: Value) -> Read<Value> {
        let key = self.ref_cache_key(&input);
        let allow_stale = input["allowStale"] != false;
        let service = self.clone();
        let read_key = key.clone();
        // A read older than a strict summary is not held: caching it would preserve the
        // regression without asking the host again.
        let read = async move {
            let lookup = service.clone();
            let (lookup_key, reference) = (read_key.clone(), input.clone());
            let value = service
                .0
                .caches
                .detail
                .get(
                    &read_key,
                    |detail| detail_time_to_live(optional_text(detail, "state")),
                    move || async move { lookup.look_up_detail(reference, lookup_key).await },
                )
                .await?;
            if value["state"] == "merged" {
                lock(&service.0.epochs).note_merged(&input);
            }
            let previous = service.0.last_good_summary.peek(&read_key);
            let summary = summary_from_detail(&value, previous);
            if service.note_detail_reading(&input, &summary) {
                service.tell_of_detail(&input, &value);
            }
            service.hold_summary(&read_key, &summary);
            Ok(value)
        };
        if allow_stale {
            return self.serve_held_detail(key, read).await;
        }
        let value = read.await?;
        self.0
            .last_good_detail
            .record(&key, value.clone(), self.now());
        Ok(value)
    }

    /// How long a read that carries no state of its own is kept: by the last summary's.
    fn time_to_live_of(&self, key: &str) -> impl FnOnce(&Value) -> i64 + Send + 'static {
        let service = self.clone();
        let key = key.to_owned();
        move |_| {
            let summary = service.0.last_good_summary.peek(&key);
            detail_time_to_live(
                summary
                    .as_ref()
                    .and_then(|summary| optional_text(summary, "state")),
            )
        }
    }

    /// `activity`, of a canonical reference.
    pub(super) async fn activity_of(&self, input: Value) -> Read<Value> {
        let key = self.ref_cache_key(&input);
        let service = self.clone();
        self.0
            .caches
            .activity
            .get(&key, self.time_to_live_of(&key), move || async move {
                service.activity_uncached(&ref_of_cache_key(&input)).await
            })
            .await
    }

    /// `changeBreakdown`, of a canonical reference; null where the host has no file stats.
    pub(super) async fn change_breakdown_of(&self, input: Value) -> Read<Value> {
        const OPERATION: &str = "changeBreakdown";
        let key = self.ref_cache_key(&input);
        let service = self.clone();
        self.0
            .caches
            .change_breakdown
            .get(&key, self.time_to_live_of(&key), move || async move {
                let input = ref_of_cache_key(&input);
                let project = service.require_project(&input).await?;
                let method = ProviderMethod::GetFileStats;
                if !project.api.supports(method) {
                    return Ok(Value::Null);
                }
                let request = project.change_request_ref(&input);
                let stats = service.ask(&project, method, request, OPERATION).await?;
                serde_json::from_value::<ProviderFileStats>(stats)
                    .map(|stats| to_change_breakdown(&stats))
                    .map_err(|error| operation_error(OPERATION, &error.to_string()))
            })
            .await
    }

    /// `preview`, of a canonical reference. A detail still being read is not waited for.
    pub(super) async fn preview_of(&self, input: Value) -> Read<Value> {
        let key = self.ref_cache_key(&input);
        if let Some(detail) = self.0.caches.detail.get_success(&key) {
            return Ok(preview_fields(&detail));
        }
        let service = self.clone();
        self.0
            .caches
            .preview
            .get(
                &key,
                |preview| detail_time_to_live(optional_text(preview, "state")),
                move || async move { service.preview_uncached(&ref_of_cache_key(&input)).await },
            )
            .await
    }

    /// `armDiffSweep`. Diffs expire only when their keys are read again, and a key that depends on
    /// the last push is not, so closed pages' patches would stay held.
    pub(super) fn arm_diff_sweep(&self) {
        let mut pending = lock(&self.0.diff_sweep_pending);
        if *pending {
            return;
        }
        *pending = true;
        let sleep = (self.0.dependencies.sleep)(DIFF_SWEEP_INTERVAL);
        let service = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            sleep.await;
            if let Some(inner) = service.upgrade() {
                PullRequestService(inner).sweep_diffs();
            }
        });
    }

    /// `sweepDiffs`.
    fn sweep_diffs(&self) {
        *lock(&self.0.diff_sweep_pending) = false;
        let stale = self.0.stale_diff.drop_expired(self.now());
        if stale + self.0.caches.diff.len() > 0 {
            self.arm_diff_sweep();
        }
    }

    fn evict_diffs(&self) {
        let diffs = &self.0.caches.diff;
        let sizes: Vec<(String, usize)> = diffs
            .entries()
            .into_iter()
            .map(|(key, read)| (key, read.diff.bytes))
            .collect();
        for evicted in diff_cache_evictions(&sizes) {
            diffs.invalidate(&evicted);
        }
    }

    /// `diffFiles.sliceKey`.
    pub(super) fn slice_key(&self, input: &Value) -> String {
        json!([
            self.ref_cache_key(input),
            optional_text(input, "cursor"),
            optional_text(input, "commit"),
        ])
        .to_string()
    }

    /// `readDiff`: the key of the diff, and its read.
    pub(super) fn read_diff(
        &self,
        input: Value,
    ) -> (
        String,
        impl Future<Output = Read<DiffRead>> + Send + 'static,
    ) {
        let reference_key = self.ref_cache_key(&input);
        let commit = optional_text(&input, "commit");
        let revision = match commit {
            Some(_) => Value::Null,
            None => self
                .0
                .last_good_summary
                .peek(&reference_key)
                .map_or(Value::Null, |summary| summary["updatedAt"].clone()),
        };
        let key = json!([
            reference_key,
            optional_text(&input, "cursor"),
            commit,
            revision,
            optional_text(&input, "path"),
        ])
        .to_string();
        let kept_for = if commit.is_some() {
            COMMIT_DIFF_CACHE_TTL
        } else {
            DIFF_CACHE_TTL
        };
        let slice_key = self.slice_key(&input);
        let service = self.clone();
        let read_key = key.clone();
        let read = async move {
            let lookup = service.clone();
            let clock = Arc::clone(&service.0.dependencies.clock);
            let answer = service
                .0
                .caches
                .diff
                .get(
                    &read_key,
                    move |read: &DiffRead| read.observed_at + kept_for - clock(),
                    move || async move {
                        let mut request = ref_of_cache_key(&input);
                        copy_fields(&input, &mut request, &["path", "cursor", "commit"]);
                        let (value, observed_at) =
                            lookup.observe_read(lookup.diff_uncached(&request)).await?;
                        // The loader's epoch and read time stay, should a refresh happen during
                        // the read. One withheld file is not the page's file list.
                        if input.get("path").is_none() {
                            lookup.0.diff_files.record(&slice_key, &value, observed_at);
                        }
                        Ok(DiffRead {
                            diff: SizedDiff::new(value),
                            observed_at,
                        })
                    },
                )
                .await;
            service.evict_diffs();
            service.arm_diff_sweep();
            answer
        };
        (key, read)
    }

    /// `withListedCommit`. A host reads a commit's diff from the repository, not from the change
    /// request, so a named commit is forwarded only as the one oid the change request's own commit
    /// list gives for it.
    pub(super) async fn with_listed_commit(
        &self,
        operation: &str,
        input: Value,
        activity: impl Future<Output = Read<Value>>,
    ) -> Read<Value> {
        let Some(wanted) = optional_text(&input, "commit").map(str::to_lowercase) else {
            return Ok(input);
        };
        let activity = activity.await?;
        let is_oid = (7..=64).contains(&wanted.len())
            && wanted
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let mut listed = activity["commits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|commit| text(commit, "oid"))
            .filter(|oid| is_oid && oid.to_lowercase().starts_with(&wanted));
        match (listed.next(), listed.next()) {
            (Some(oid), None) => {
                let mut input = input;
                input["commit"] = json!(oid);
                Ok(input)
            }
            _ => {
                let mut error =
                    operation_error(operation, "This commit is not part of the change request.");
                error["reason"] = json!("not-found");
                Err(error)
            }
        }
    }

    /// `diff`, of a canonical reference.
    pub(super) async fn diff_of(&self, input: Value) -> Read<Arc<Value>> {
        let activity = self.activity_of(input.clone());
        let input = self.with_listed_commit("diff", input, activity).await?;
        let (key, read) = self.read_diff(input);
        self.serve_diff(key, async move { Ok(read.await?.diff) })
            .await
    }

    /// `filesViewed`, of a canonical reference, whose spelling the epochs are bumped with.
    pub(super) async fn files_viewed_of(&self, input: Value) -> Read<Value> {
        let input = self.canonical_ref(&input).await?;
        let key = {
            let epochs = lock(&self.0.epochs);
            json!([epochs.ref_cache_key(&input), epochs.of_files_viewed(&input)]).to_string()
        };
        let service = self.clone();
        self.0
            .caches
            .files_viewed
            .get(
                &key,
                |_| FILES_VIEWED_CACHE_TTL,
                move || async move {
                    service
                        .0
                        .viewed_files
                        .files_viewed(&ref_of_cache_key(&input))
                        .await
                },
            )
            .await
    }
}

#[cfg(test)]
#[path = "detail_cache_tests.rs"]
mod detail_cache_tests;
