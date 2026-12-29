#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 8: labels, line counts,
//! results served while a fresh read runs, and the keys and epochs of the caches.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::caller_context::{child, fork};
use super::effect_cache::{Read, lock};
use super::filter_options_limit::{ProjectFilter, for_each};
use super::provider_api::ProviderMethod;
use super::pull_request_merge_event::{
    DIFF_CACHE_CAPACITY, DIFF_STALE_WINDOW, PullRequestService, STALE_DETAIL_WINDOW,
    can_cache_diff, diff_cache_evictions,
};
use super::verdict_labels::{
    LABEL_CHANGE_REFUSAL, SupportedProject, operation_error, operation_error_caused_by,
    optional_text, provider_cause, text,
};

pub const REF_EPOCH_CAPACITY: usize = 2_048;

/// `credentialNamespace`: a TypeScript symbol, so no wire input can carry it; `credential_cached`
/// drops the key from every input before setting it.
pub const CREDENTIAL_NAMESPACE: &str = "pullRequestCredentialNamespace";

/// Drops the oldest entry when a map is full.
pub fn make_room<V>(map: &mut IndexMap<String, V>, capacity: usize) {
    if map.len() >= capacity {
        map.shift_remove_index(0);
    }
}

/// Runs `read` in a task of its own, which outlives the answered caller.
pub fn revalidate(read: impl Future<Output = ()> + Send + 'static) {
    drop(fork(read));
}

/// A diff and the UTF-16 bytes of its patch.
#[derive(Clone)]
pub struct SizedDiff {
    pub value: Arc<Value>,
    pub bytes: usize,
}

impl SizedDiff {
    pub fn new(value: Value) -> Self {
        let bytes = text(&value, "patch").encode_utf16().count() * 2;
        Self {
            value: Arc::new(value),
            bytes,
        }
    }
}

/// `staleDiff`: the last diff read for each key, with when.
#[derive(Default)]
pub struct StaleDiff(Mutex<IndexMap<String, (i64, SizedDiff)>>);

impl StaleDiff {
    /// Answers whether the diff was kept.
    fn record(&self, key: &str, value: SizedDiff, at: i64) -> bool {
        let mut held = lock(&self.0);
        held.shift_remove(key);
        if !can_cache_diff(value.bytes) {
            return false;
        }
        make_room(&mut held, DIFF_CACHE_CAPACITY);
        held.insert(key.to_owned(), (at, value));
        let sizes: Vec<(String, usize)> = held
            .iter()
            .map(|(key, (_, diff))| (key.clone(), diff.bytes))
            .collect();
        for evicted in diff_cache_evictions(&sizes) {
            held.shift_remove(&evicted);
        }
        true
    }

    fn peek(&self, key: &str) -> Option<(i64, SizedDiff)> {
        lock(&self.0).get(key).cloned()
    }

    /// `dropExpired`: answers how many diffs are left.
    pub fn drop_expired(&self, now: i64) -> usize {
        let mut held = lock(&self.0);
        held.retain(|_, (at, _)| now - *at <= DIFF_STALE_WINDOW);
        held.len()
    }
}

/// `makeLastGoodRead`: the last good answer for each key, with when.
pub struct LastGoodRead {
    capacity: usize,
    held: Mutex<IndexMap<String, (i64, Value)>>,
}

impl LastGoodRead {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            held: Mutex::default(),
        }
    }

    pub fn peek(&self, key: &str) -> Option<Value> {
        lock(&self.held).get(key).map(|(_, value)| value.clone())
    }

    pub fn record(&self, key: &str, value: Value, at: i64) {
        let mut held = lock(&self.held);
        held.shift_remove(key);
        make_room(&mut held, self.capacity);
        held.insert(key.to_owned(), (at, value));
    }

    /// What `read` answers when the host failed: a recent answer, for a failure that may pass.
    fn recover(&self, key: &str, error: Value, now: i64) -> Read<Value> {
        let passing = provider_cause(&error)
            .filter(|cause| cause.reason == "failed" || cause.reason == "rate-limited")
            .filter(|_| text(&error, "_tag") == "PullRequestOperationError");
        let Some(cause) = passing else {
            return Err(error);
        };
        let held = lock(&self.held).get(key).cloned();
        match held {
            Some((at, value)) if now - at <= STALE_DETAIL_WINDOW => {
                tracing::warn!(
                    operation = text(&error, "operation"),
                    reason = cause.reason,
                    "using recent pull request data after a failed refresh"
                );
                Ok(value)
            }
            _ => Err(error),
        }
    }
}

/// The epochs that make up cache keys. One counter serves them all, so an evicted scope cannot
/// reuse an epoch an old entry still holds.
#[derive(Default)]
pub struct Epochs {
    /// `epochCounter`.
    pub counter: i64,
    /// `listingsEpoch`.
    pub listings: i64,
    refs: IndexMap<String, i64>,
    projects: IndexMap<String, i64>,
    project_floor: i64,
    merged: IndexMap<String, i64>,
    files_viewed: IndexMap<String, i64>,
    file_revisions: IndexMap<String, i64>,
    every_file_revision: i64,
    /// `recentStats`: `PullRequestDiffStat`s with when they were read.
    recent_stats: IndexMap<String, (i64, Value)>,
    /// `detailStates`: the newest `PullRequestReading` of each reference across epochs and
    /// credentials; summary reads would mask the detail changes that follow.
    pub detail_states: IndexMap<String, Value>,
    /// `reportedStates`: what clients reported and when, kept apart so an unverified report does
    /// not outrank this environment's reads.
    pub reported_states: IndexMap<String, (Value, i64)>,
}

/// `refScope`.
pub fn ref_scope(reference: &Value) -> String {
    json!([
        text(reference, "projectId"),
        text(reference, "host").to_lowercase(),
        text(reference, "repository").to_lowercase(),
        reference["number"],
    ])
    .to_string()
}

impl Epochs {
    pub fn next(&mut self) -> i64 {
        self.counter += 1;
        self.counter
    }

    fn of_project(&self, reference: &Value) -> i64 {
        self.projects
            .get(text(reference, "projectId"))
            .copied()
            .unwrap_or(self.project_floor)
    }

    /// `refEpoch`.
    pub fn of_ref(&self, reference: &Value) -> i64 {
        let scope = ref_scope(reference);
        let settled = self.merged.get(&scope).copied();
        settled
            .unwrap_or_else(|| self.of_project(reference))
            .max(self.refs.get(&scope).copied().unwrap_or(0))
    }

    /// `noteMerged`: a merged change request no longer moves with its project.
    pub fn note_merged(&mut self, reference: &Value) {
        let scope = ref_scope(reference);
        if self.merged.contains_key(&scope) {
            return;
        }
        make_room(&mut self.merged, REF_EPOCH_CAPACITY);
        let epoch = self.of_project(reference);
        self.merged.insert(scope, epoch);
    }

    /// `bumpEpoch`.
    fn bump(epochs: &mut IndexMap<String, i64>, scope: String, epoch: i64) {
        if !epochs.contains_key(&scope) {
            make_room(epochs, REF_EPOCH_CAPACITY);
        }
        epochs.insert(scope, epoch);
    }

    pub fn bump_ref(&mut self, reference: &Value) {
        let epoch = self.next();
        Self::bump(&mut self.refs, ref_scope(reference), epoch);
    }

    pub fn bump_files_viewed(&mut self, reference: &Value) {
        let epoch = self.next();
        Self::bump(&mut self.files_viewed, ref_scope(reference), epoch);
    }

    pub fn bump_file_revisions(&mut self, reference: &Value) {
        let epoch = self.next();
        Self::bump(&mut self.file_revisions, ref_scope(reference), epoch);
    }

    /// Every listing is read again; answers the new `listingsEpoch`.
    pub fn bump_listings(&mut self) -> i64 {
        self.listings = self.next();
        self.listings
    }

    pub fn every_file_revision(&self) -> i64 {
        self.every_file_revision
    }

    pub fn bump_every_file_revision(&mut self) {
        self.every_file_revision = self.next();
    }

    /// The epoch part of `refreshAfterTurn`; an evicted project's epoch becomes the floor.
    pub fn bump_project(&mut self, project_id: &str, epoch: i64) {
        self.projects.shift_remove(project_id);
        if self.projects.len() >= REF_EPOCH_CAPACITY
            && let Some((_, oldest)) = self.projects.shift_remove_index(0)
        {
            self.project_floor = oldest;
        }
        self.projects.insert(project_id.to_owned(), epoch);
    }

    /// `filesViewedEpoch`.
    pub fn of_files_viewed(&self, reference: &Value) -> i64 {
        self.files_viewed
            .get(&ref_scope(reference))
            .copied()
            .unwrap_or(0)
    }

    /// `fileRevisionsEpoch`.
    pub fn of_file_revisions(&self, reference: &Value) -> String {
        let own = self.file_revisions.get(&ref_scope(reference));
        format!("{}:{}", self.every_file_revision, own.unwrap_or(&0))
    }

    /// `refCacheKey`.
    pub fn ref_cache_key(&self, reference: &Value) -> String {
        json!([
            self.of_ref(reference),
            text(reference, "projectId"),
            optional_text(reference, "host").map(str::to_lowercase),
            text(reference, "repository").to_lowercase(),
            reference["number"],
            optional_text(reference, "expectedAccountId"),
            optional_text(reference, CREDENTIAL_NAMESPACE),
        ])
        .to_string()
    }

    /// `statsCacheKey`.
    pub fn stats_cache_key(&self, key: &str) -> String {
        json!([self.listings, key]).to_string()
    }

    /// `recordStats`.
    pub fn record_stats(&mut self, key: &str, value: Value, at: i64) {
        self.recent_stats.shift_remove(key);
        make_room(&mut self.recent_stats, REF_EPOCH_CAPACITY);
        self.recent_stats.insert(key.to_owned(), (at, value));
    }

    pub fn recent_stats(&self, key: &str) -> Option<&(i64, Value)> {
        self.recent_stats.get(key)
    }
}

/// `refOfCacheKey`: the reference as its key spells it.
pub fn ref_of_cache_key(reference: &Value) -> Value {
    let mut keyed = json!({ "projectId": text(reference, "projectId") });
    if let Some(host) = optional_text(reference, "host") {
        keyed["host"] = json!(host.to_lowercase());
    }
    for key in ["expectedAccountId", CREDENTIAL_NAMESPACE] {
        if let Some(value) = optional_text(reference, key) {
            keyed[key] = json!(value);
        }
    }
    keyed["repository"] = json!(text(reference, "repository").to_lowercase());
    keyed["number"] = reference["number"].clone();
    keyed
}

fn names(value: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| !js_trim(text(value, key)).is_empty()) && value["number"].is_number()
}

/// Whether a payload holds what `PullRequestSummary` requires.
fn is_summary(value: &Value) -> bool {
    let required = [
        "provider",
        "projectId",
        "repository",
        "title",
        "url",
        "state",
        "headBranch",
        "baseBranch",
        "updatedAt",
    ];
    names(value, &required)
}

/// Whether a payload holds what a nullable `PullRequestStack` requires.
fn is_stack(value: &Value) -> bool {
    value.is_null()
        || (names(value, &["id", "url", "base"])
            && value["layers"].as_array().is_some_and(|layers| {
                layers
                    .iter()
                    .all(|layer| names(layer, &["headBranch", "state"]))
            }))
}

impl PullRequestService {
    pub(super) fn ref_cache_key(&self, reference: &Value) -> String {
        lock(&self.0.epochs).ref_cache_key(reference)
    }

    /// The label permission of `labelCandidates` and `setLabels`.
    async fn labelled_project(
        &self,
        input: &Value,
        method: ProviderMethod,
        operation: &str,
    ) -> Read<SupportedProject> {
        let project = self.require_project(input).await?;
        if project.api.capabilities()["labels"] != true || !project.api.supports(method) {
            return Err(operation_error(
                operation,
                "This host cannot change the labels on a change request.",
            ));
        }
        let viewer = self
            .viewer_permissions_of(&project, input, operation, false)
            .await?;
        if viewer["labels"] == false {
            return Err(operation_error(operation, LABEL_CHANGE_REFUSAL));
        }
        Ok(project)
    }

    /// `labelCandidates`.
    pub async fn label_candidates(&self, input: &Value) -> Read<Value> {
        let method = ProviderMethod::ListLabelCandidates;
        let project = self
            .labelled_project(input, method, "labelCandidates")
            .await?;
        let request = project.change_request_ref(input);
        self.ask(&project, method, request, "labelCandidates").await
    }

    pub(super) async fn set_labels_uncached(&self, input: &Value) -> Read<()> {
        let method = ProviderMethod::SetLabels;
        let project = self.labelled_project(input, method, "setLabels").await?;
        self.send(&project, input, method, &["labels", "applied"], "setLabels")
            .await
    }

    /// `listStatsUncached`: the line counts for rows already on the page, which the listing left
    /// out because on GitHub they cost more than everything else on the row put together.
    pub(super) async fn list_stats_uncached(&self, refs: Vec<Value>) -> Read<Value> {
        if refs.is_empty() {
            return Ok(json!({ "stats": [] }));
        }
        let workspace = self
            .list_workspace_projects(ProjectFilter::default())
            .await?;
        let by_project: HashMap<&str, &SupportedProject> = workspace
            .supported
            .iter()
            .map(|project| (project.id(), project))
            .collect();
        let mut wanted: IndexMap<String, (SupportedProject, i64)> = IndexMap::new();
        for reference in &refs {
            let Some(project) = by_project.get(text(reference, "projectId")) else {
                continue;
            };
            let Some(number) = reference["number"].as_i64() else {
                continue;
            };
            if !project.api.supports(ProviderMethod::ListChangeRequestStats)
                || project.repository.to_lowercase()
                    != js_trim(text(reference, "repository")).to_lowercase()
            {
                continue;
            }
            wanted.insert(
                format!("{} {number}", project.id()),
                ((*project).clone(), number),
            );
        }
        let mut by_host: IndexMap<String, Vec<(SupportedProject, i64)>> = IndexMap::new();
        for entry in wanted.into_values() {
            by_host.entry(entry.0.host.clone()).or_default().push(entry);
        }
        let stats = for_each(by_host.into_values().collect(), |entries| async move {
            let Some((first, _)) = entries.first() else {
                return Vec::new();
            };
            let change_requests: Vec<Value> = entries
                .iter()
                .map(|(project, number)| {
                    json!({ "repository": project.repository, "number": number })
                })
                .collect();
            let request = json!({
                "cwd": first.workspace_root(),
                "host": first.host,
                "changeRequests": change_requests,
            });
            let read = first
                .api
                .call(ProviderMethod::ListChangeRequestStats, request)
                .await
                .unwrap_or_default();
            let mut stats = Vec::new();
            for stat in read.as_array().into_iter().flatten() {
                let repository = text(stat, "repository").to_lowercase();
                let Some((project, number)) = entries.iter().rev().find(|(project, number)| {
                    project.repository.to_lowercase() == repository
                        && stat["number"].as_i64() == Some(*number)
                }) else {
                    continue;
                };
                stats.push(json!({
                    "projectId": project.id(),
                    "repository": project.repository,
                    "number": number,
                    "additions": stat["additions"],
                    "deletions": stat["deletions"],
                }));
            }
            stats
        })
        .await;
        Ok(json!({ "stats": stats.into_iter().flatten().collect::<Vec<_>>() }))
    }

    /// `staleDiff.serve`.
    pub(super) async fn serve_diff(
        &self,
        key: String,
        read: impl Future<Output = Read<SizedDiff>> + Send + 'static,
    ) -> Read<Arc<Value>> {
        let service = self.clone();
        let recorded_key = key.clone();
        let recorded = async move {
            let diff = read.await?;
            let kept = service
                .0
                .stale_diff
                .record(&recorded_key, diff.clone(), service.now());
            if kept {
                service.arm_diff_sweep();
            }
            Ok::<_, Value>(diff.value)
        };
        match self.0.stale_diff.peek(&key) {
            Some((at, diff)) if self.now() - at <= DIFF_STALE_WINDOW => {
                revalidate(async move {
                    // The reader was answered; the next one meets the failure itself.
                    let _ = recorded.await;
                });
                Ok(diff.value)
            }
            _ => recorded.await,
        }
    }

    /// `lastGoodDetail.serveHeld`: the held detail at once, with a fresh read behind it.
    pub(super) async fn serve_held_detail(
        &self,
        key: String,
        read: impl Future<Output = Read<Value>> + Send + 'static,
    ) -> Read<Value> {
        let service = self.clone();
        let held = self.0.last_good_detail.peek(&key);
        let read = async move {
            let last_good = &service.0.last_good_detail;
            match read.await {
                Ok(value) => {
                    last_good.record(&key, value.clone(), service.now());
                    Ok(value)
                }
                Err(error) => last_good.recover(&key, error, service.now()),
            }
        };
        match held {
            Some(value) => {
                revalidate(async move {
                    let _ = read.await;
                });
                Ok(value)
            }
            None => read.await,
        }
    }

    /// `persistedRead`: `read` through the cache that outlives the server.
    async fn persisted_read(
        &self,
        input: &Value,
        operation: &str,
        is_valid: fn(&Value) -> bool,
        read: BoxFuture<'static, Read<Value>>,
    ) -> Read<Value> {
        let project = self.require_project(input).await?;
        let key = [
            operation,
            project.api.kind(),
            &project.host.to_lowercase(),
            &project.repository.to_lowercase(),
            project.id(),
            project.workspace_root(),
            &input["number"].to_string(),
            text(input, "expectedAccountId"),
            text(input, CREDENTIAL_NAMESPACE),
        ]
        .map(encode_uri_component)
        .join(":");
        let lookup = child(read)
            .map(|answer| {
                answer.unwrap_or_else(|| {
                    Err(operation_error(
                        "cache",
                        "The read stopped before it answered.",
                    ))
                })
            })
            .boxed()
            .shared();
        let encoded = lookup.clone().map(move |answer| {
            let value = answer?;
            if is_valid(&value) {
                Ok(value.to_string())
            } else {
                Err(operation_error_caused_by(
                    "cache",
                    "Could not encode PR cache data.",
                    json!({ "name": "SchemaError", "message": "The read is missing required fields." }),
                ))
            }
        });
        let scopes = [
            format!("project:{}", text(input, "projectId")),
            ref_scope(input),
        ];
        let payload = self
            .0
            .dependencies
            .read_cache
            .get(&key, encoded.boxed(), &[&scopes[0], &scopes[1]])
            .await?;
        match serde_json::from_str::<Value>(&payload) {
            Ok(value) if is_valid(&value) => Ok(value),
            _ => lookup.await,
        }
    }

    /// `summary`, of a canonical reference.
    pub(super) async fn summary_of(
        &self,
        input: Value,
        recover_transient_failure: bool,
        bypass_cache: bool,
    ) -> Read<Value> {
        let key = self.ref_cache_key(&input);
        if !bypass_cache
            && input["allowStale"] != false
            && let Some(held) = self.0.last_good_summary.peek(&key)
            && (recover_transient_failure || held["state"] == "merged")
        {
            return Ok(held);
        }
        let read = self.summary_uncached(input.clone());
        let value = if bypass_cache {
            read.await?
        } else {
            self.persisted_read(&input, "summary", is_summary, read)
                .await?
        };
        self.hold_summary(&key, &value);
        Ok(value)
    }

    /// `batchesReads`: whether the reference's host batches summary reads; false when it cannot be
    /// resolved.
    pub async fn batches_reads(&self, input: &Value) -> bool {
        self.require_project(input)
            .await
            .is_ok_and(|project| project.api.api.batches_reads())
    }

    /// `stack`, of a canonical reference.
    pub(super) async fn stack_of(
        &self,
        input: Value,
        include_details: bool,
        bypass_cache: bool,
    ) -> Read<Value> {
        if bypass_cache {
            return self.stack_uncached(&input, include_details).await;
        }
        let service = self.clone();
        let reference = input.clone();
        let read = async move { service.stack_uncached(&reference, include_details).await }.boxed();
        let operation = format!("stack:{include_details}");
        self.persisted_read(&input, &operation, is_stack, read)
            .await
    }
}

#[cfg(test)]
#[path = "revalidate_tests.rs"]
mod revalidate_tests;
