#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 10: forgetting what is
//! cached, the writes that tell readers, and the service's public reads.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, Weak};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::js_text::{js_trim, locale_compare};
use ortres_store::errors::PullRequestFilesViewedRepositoryError;
use ortres_store::pull_request_files_viewed::{
    PullRequestFilesViewedPage, PullRequestFilesViewedScope, SetPullRequestFilesViewedInput,
};
use serde_json::{Value, json};

use super::caller_context::{caller, ensuring, fork};
use super::effect_cache::{Read, lock};
use super::provider_api::ProviderMethod;
use super::pull_request_merge_event::{
    DIFF_CACHE_CAPACITY, DIFF_CACHE_TTL, Inner, LIST_STATS_CACHE_TTL, PullRequestService,
};
use super::revalidate::{CREDENTIAL_NAMESPACE, make_room, ref_scope};
use super::verdict_labels::{
    SupportedProject, copy_fields, flag, operation_error, optional_text, text,
};
use crate::pull_request_viewed_files::{Dependencies, FileRevisionsDependencies};
use crate::server_diff_file_revisions::parse_diff_file_paths;
use crate::server_pull_request_provider::PullRequestProviderError;

#[derive(Clone)]
struct DiffFiles {
    at: i64,
    files: Arc<HashSet<(String, String)>>,
    next_cursor: Option<String>,
}

/// `diffFiles`: the names of a diff slice's files, kept even when its patch is too large to be, so
/// expanding a file does not fetch the diff again.
#[derive(Default)]
pub struct HeldDiffFiles(Mutex<IndexMap<String, DiffFiles>>);

impl HeldDiffFiles {
    fn record_paths(
        &self,
        key: &str,
        files: impl Iterator<Item = (String, String)>,
        next_cursor: Option<&str>,
        at: i64,
    ) -> DiffFiles {
        let entry = DiffFiles {
            at,
            files: Arc::new(files.collect()),
            next_cursor: next_cursor.map(str::to_owned),
        };
        let mut held = lock(&self.0);
        held.shift_remove(key);
        make_room(&mut held, DIFF_CACHE_CAPACITY);
        held.insert(key.to_owned(), entry.clone());
        entry
    }

    /// `record`. A side without a name has the other's.
    pub fn record(&self, key: &str, slice: &Value, at: i64) {
        self.record_diff(key, slice, at);
    }

    fn record_diff(&self, key: &str, slice: &Value, at: i64) -> DiffFiles {
        let files = parse_diff_file_paths(text(slice, "patch"))
            .into_iter()
            .map(|(old, new)| {
                let old_path = old.clone().or_else(|| new.clone()).unwrap_or_default();
                (old_path, new.or(old).unwrap_or_default())
            });
        self.record_paths(key, files, optional_text(slice, "nextCursor"), at)
    }
}

/// What `ViewedFiles.make` is given. It holds the service weakly: the service owns it.
pub struct ServiceViewedFiles(Weak<Inner>);

fn stopped() -> Value {
    operation_error("filesViewed", "The pull request service has stopped.")
}

impl ServiceViewedFiles {
    pub fn new(service: Weak<Inner>) -> Self {
        Self(service)
    }

    fn service(&self) -> Option<PullRequestService> {
        self.0.upgrade().map(PullRequestService)
    }

    /// Calls the host of a project [`project_json`] made; `None` when it lacks the method.
    fn call(
        &self,
        project: &Value,
        method: ProviderMethod,
        input: Value,
    ) -> Option<BoxFuture<'static, Result<Value, Value>>> {
        let service = self.service()?;
        let registered = service.provider_of(text(&project["api"], "kind"))?;
        if !registered.supports(method) {
            return None;
        }
        let api = service.limited(registered, text(project, "host"));
        Some(Box::pin(async move {
            api.call(method, input)
                .await
                .map_err(|error| serde_json::to_value(error).unwrap_or_default())
        }))
    }
}

/// The fields of a `SupportedProject` viewed files read.
fn project_json(project: &SupportedProject) -> Value {
    json!({
        "project": { "id": project.id(), "workspaceRoot": project.workspace_root() },
        "api": { "kind": project.api.kind(), "capabilities": project.api.capabilities() },
        "host": project.host,
        "repository": project.repository,
        "remote": project.remote,
    })
}

impl FileRevisionsDependencies for ServiceViewedFiles {
    fn now_millis(&self) -> i64 {
        self.service().map_or(0, |service| service.now())
    }

    fn run_fork(&self, task: BoxFuture<'static, ()>) {
        drop(fork(task));
    }

    fn ref_epoch(&self, reference: &Value) -> i64 {
        self.service()
            .map_or(0, |service| lock(&service.0.epochs).of_ref(reference))
    }

    fn file_revisions_epoch(&self, reference: &Value) -> String {
        self.service().map_or_else(String::new, |service| {
            lock(&service.0.epochs).of_file_revisions(reference)
        })
    }

    fn to_pull_request_error(&self, operation: &str, error: Value) -> Value {
        let decoded = serde_json::from_value::<PullRequestProviderError>(error.clone());
        match (self.service(), decoded) {
            (Some(service), Ok(error)) => service.failed(operation, &error),
            _ => operation_error(operation, text(&error, "detail")),
        }
    }

    fn has_file_revisions(&self, project: &Value) -> bool {
        self.service()
            .and_then(|service| service.provider_of(text(&project["api"], "kind")))
            .is_some_and(|api| api.supports(ProviderMethod::GetFileRevisions))
    }

    fn get_file_revisions(
        &self,
        project: &Value,
        input: Value,
    ) -> BoxFuture<'static, Result<Value, Value>> {
        self.call(project, ProviderMethod::GetFileRevisions, input)
            .unwrap_or_else(|| Box::pin(std::future::ready(Err(stopped()))))
    }
}

impl Dependencies for ServiceViewedFiles {
    fn list_files_viewed(
        &self,
        scope: PullRequestFilesViewedScope,
    ) -> BoxFuture<'static, Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError>>
    {
        match self.service() {
            Some(service) => service.0.dependencies.files_viewed_store.list(scope),
            None => Box::pin(async { Err("The pull request service has stopped.".into()) }),
        }
    }

    fn store_files_viewed(
        &self,
        input: SetPullRequestFilesViewedInput,
    ) -> BoxFuture<'static, Result<(), PullRequestFilesViewedRepositoryError>> {
        match self.service() {
            Some(service) => service.0.dependencies.files_viewed_store.set(input),
            None => Box::pin(async { Err("The pull request service has stopped.".into()) }),
        }
    }

    fn require_project(&self, reference: &Value) -> BoxFuture<'static, Result<Value, Value>> {
        let service = self.service();
        let reference = reference.clone();
        Box::pin(async move {
            let service = service.ok_or_else(stopped)?;
            let project = service.require_project(&reference).await?;
            Ok(project_json(&project))
        })
    }

    fn required_viewer_of(
        &self,
        project: &Value,
        operation: &str,
    ) -> BoxFuture<'static, Result<Option<String>, Value>> {
        let service = self.service();
        let project = project.clone();
        let operation = operation.to_owned();
        Box::pin(async move {
            let service = service.ok_or_else(stopped)?;
            let host = text(&project, "host");
            let api = service
                .provider_of(text(&project["api"], "kind"))
                .ok_or_else(stopped)?;
            let supported = SupportedProject {
                cursor_key: String::new(),
                project: project["project"].clone(),
                kind: api.kind().to_owned(),
                api: service.limited(api, host),
                repository: text(&project, "repository").to_owned(),
                host: host.to_owned(),
                remote: text(&project, "remote").to_owned(),
                repository_key: None,
            };
            service.required_viewer_of(&supported, &operation).await
        })
    }

    fn get_files_viewed(
        &self,
        project: &Value,
        input: Value,
    ) -> Option<BoxFuture<'static, Result<Value, Value>>> {
        self.call(project, ProviderMethod::GetFilesViewed, input)
    }

    fn set_files_viewed(
        &self,
        project: &Value,
        input: Value,
    ) -> Option<BoxFuture<'static, Result<(), Value>>> {
        let write = self.call(project, ProviderMethod::SetFilesViewed, input)?;
        Some(Box::pin(async move { write.await.map(|_| ()) }))
    }
}

/// The options of `summary`.
#[derive(Debug, Clone, Copy)]
pub struct SummaryOptions {
    pub recover_transient_failure: bool,
    /// Registration preflights must reach the provider despite a successful cached read.
    pub bypass_cache: bool,
}

impl Default for SummaryOptions {
    fn default() -> Self {
        Self {
            recover_transient_failure: true,
            bypass_cache: false,
        }
    }
}

/// The options of `stack`.
#[derive(Debug, Clone, Copy)]
pub struct StackOptions {
    pub include_details: bool,
    /// A merge pins these heads, so it must not read them from the cache.
    pub bypass_cache: bool,
}

impl Default for StackOptions {
    fn default() -> Self {
        Self {
            include_details: true,
            bypass_cache: false,
        }
    }
}

const DEFAULT_CHECK_LOGS: usize = 5;

impl PullRequestService {
    /// `listStats`, of canonical references.
    async fn list_stats_of(&self, refs: Vec<Value>) -> Read<Value> {
        if refs.is_empty() {
            return Ok(json!({ "stats": [] }));
        }
        let now = self.now();
        let mut held = Vec::new();
        let mut missing: IndexMap<String, Value> = IndexMap::new();
        let batch_key = {
            let epochs = lock(&self.0.epochs);
            for reference in refs {
                let key = epochs.stats_cache_key(&epochs.ref_cache_key(&reference));
                match epochs.recent_stats(&key) {
                    Some((at, stat)) if now - at < LIST_STATS_CACHE_TTL => held.push(stat.clone()),
                    _ => {
                        missing.insert(key, reference);
                    }
                }
            }
            let mut batch: Vec<(String, Value)> = missing
                .values()
                .map(|reference| {
                    let (project_id, repository) =
                        (text(reference, "projectId"), text(reference, "repository"));
                    let number = &reference["number"];
                    (
                        format!("{project_id} {repository} {number}"),
                        json!([project_id, repository, number, epochs.of_ref(reference)]),
                    )
                })
                .collect();
            batch.sort_by(|left, right| locale_compare(&left.0, &right.0));
            let batch: Vec<Value> = batch.into_iter().map(|(_, row)| row).collect();
            json!([epochs.listings, batch]).to_string()
        };
        if missing.is_empty() {
            return Ok(json!({ "stats": held }));
        }
        let service = self.clone();
        let refs: Vec<Value> = missing.values().cloned().collect();
        let (result, at) = self
            .0
            .caches
            .list_stats
            .get(
                &batch_key,
                |_| LIST_STATS_CACHE_TTL,
                move || async move {
                    let result = service.list_stats_uncached(refs).await?;
                    Ok((result, service.now()))
                },
            )
            .await?;
        let read = result["stats"].as_array().cloned().unwrap_or_default();
        let mut epochs = lock(&self.0.epochs);
        for (key, reference) in &missing {
            let repository = text(reference, "repository").to_lowercase();
            let stat = read.iter().find(|stat| {
                stat["projectId"] == reference["projectId"]
                    && text(stat, "repository").to_lowercase() == repository
                    && stat["number"] == reference["number"]
            });
            if let Some(stat) = stat {
                epochs.record_stats(key, stat.clone(), at);
            }
        }
        held.extend(read);
        Ok(json!({ "stats": held }))
    }

    /// `listStats`. A reference no project serves is left out.
    pub async fn list_stats(&self, input: &Value) -> Read<Value> {
        let mut refs = Vec::new();
        for reference in input["refs"].as_array().into_iter().flatten() {
            if let Ok(reference) = self.canonical_ref(reference).await {
                refs.push(reference);
            }
        }
        self.list_stats_of(refs).await
    }

    /// `forgetProviderReads`.
    async fn forget_provider_reads(&self, scope: Option<Value>) {
        for kind in self.0.dependencies.registry.kinds() {
            if let Some(api) = self.provider_of(kind) {
                api.forget_change_request_reads(scope.clone()).await;
            }
        }
    }

    async fn forget_reference(&self, reference: &Value) {
        self.0
            .dependencies
            .read_cache
            .invalidate(&ref_scope(reference))
            .await;
    }

    /// Moves the reference and every listing to a new epoch; `tell_readers` follows it.
    fn bump_reference(&self, reference: &Value) -> i64 {
        let mut epochs = lock(&self.0.epochs);
        epochs.bump_ref(reference);
        epochs.bump_listings()
    }

    fn tell_readers(&self, revision: i64) {
        self.0.pull_request_refreshes.set(revision);
    }

    /// `invalidate`.
    pub async fn invalidate(&self, input: &Value, notify_readers: bool) {
        let reference = input.get("reference").filter(|value| !value.is_null());
        if flag(input, "filesViewedOnly") {
            match reference {
                None => self.0.caches.files_viewed.invalidate_all(),
                Some(reference) => {
                    if let Ok(reference) = self.canonical_ref(reference).await {
                        lock(&self.0.epochs).bump_files_viewed(&reference);
                    }
                }
            }
            return;
        }
        match reference {
            Some(reference) => {
                if let Ok(reference) = self.canonical_ref(reference).await {
                    let mut scope = json!({});
                    copy_fields(&reference, &mut scope, &["repository", "number"]);
                    self.forget_provider_reads(Some(scope)).await;
                    self.forget_reference(&reference).await;
                    lock(&self.0.epochs).bump_ref(&reference);
                }
            }
            None => {
                self.forget_provider_reads(None).await;
                {
                    let mut epochs = lock(&self.0.epochs);
                    epochs.bump_listings();
                    epochs.bump_every_file_revision();
                }
                lock(&self.0.viewers_by_host).clear();
                self.0.caches.viewer_flights.invalidate_all();
            }
        }
        if notify_readers {
            let revision = lock(&self.0.epochs).next();
            self.tell_readers(revision);
        }
    }

    /// `refreshAfterTurn`. Everything the provider holds is forgotten, not just the project's
    /// repository: a turn can touch a change request reached through another one. No epoch moves
    /// until those reads are gone, or a reader in between keeps the old one under the new epoch.
    pub async fn refresh_after_turn(&self, project_id: &str, pushed: bool) {
        self.forget_provider_reads(None).await;
        let epoch = {
            let mut epochs = lock(&self.0.epochs);
            let epoch = epochs.next();
            // A push can open or move a PR; a plain turn waits for the listing to expire, to spare
            // the API quota.
            if pushed {
                epochs.listings = epoch;
            }
            epochs.bump_project(project_id, epoch);
            epoch
        };
        self.0
            .dependencies
            .read_cache
            .invalidate(&format!("project:{project_id}"))
            .await;
        self.tell_readers(epoch);
    }

    /// `notifyLinkedThreadsChanged`: wakes linked-thread readers only; other pull request reads do
    /// not depend on thread links.
    pub fn notify_linked_threads_changed(&self) {
        self.0
            .linked_thread_refreshes
            .update(|revision| revision + 1);
    }

    fn forgets(&self, reference: &Value) -> impl Future<Output = ()> + Send + 'static {
        let service = self.clone();
        let reference = reference.clone();
        async move { service.forget_reference(&reference).await }
    }

    /// `invalidatedByMutation`.
    async fn mutate(&self, input: &Value, write: impl Future<Output = Read<()>>) -> Read<()> {
        let reference = self.canonical_ref(input).await?;
        self.forget_reference(&reference).await;
        let written = ensuring(write, self.forgets(&reference)).await;
        // The host may have taken a write that failed, as one that timed out, so readers ask it
        // again either way.
        let revision = self.bump_reference(&reference);
        self.tell_readers(revision);
        written
    }

    /// `selectChecks`: the failing checks, or those of the name `input` gives.
    async fn select_checks(
        &self,
        project: &SupportedProject,
        input: &Value,
        operation: &str,
    ) -> Read<Vec<Value>> {
        let method = if project.api.supports(ProviderMethod::GetChangeRequestChecks) {
            ProviderMethod::GetChangeRequestChecks
        } else {
            ProviderMethod::GetChangeRequest
        };
        let request = project.change_request_ref(input);
        let read = self.ask(project, method, request, operation).await?;
        let checks = read["checks"].as_array().cloned().unwrap_or_default();
        let named = |check: &Value| {
            let mut named = json!({ "name": check["name"], "url": check["url"] });
            if !check["nativeId"].is_null() {
                named["nativeId"] = check["nativeId"].clone();
            }
            named
        };
        let Some(asked) = optional_text(input, "check") else {
            return Ok(checks
                .iter()
                .filter(|check| matches!(text(check, "status"), "failure" | "cancelled"))
                .map(named)
                .collect());
        };
        let wanted = js_trim(asked).to_lowercase();
        let matches: Vec<Value> = checks
            .iter()
            .filter(|check| text(check, "name").to_lowercase() == wanted)
            .map(named)
            .collect();
        if matches.is_empty() {
            let names: Vec<&str> = checks.iter().map(|check| text(check, "name")).collect();
            let names = names.join(", ");
            let names = if names.is_empty() { "none" } else { &names };
            return Err(operation_error(
                operation,
                &format!("No check is named {asked}. Checks: {names}."),
            ));
        }
        Ok(matches)
    }

    /// `checkLogs`: tails of the failing checks' logs, or only the named check's.
    pub async fn check_logs(&self, input: &Value) -> Read<Vec<Value>> {
        const OPERATION: &str = "checkLogs";
        let project = self.require_project(input).await?;
        if !project.api.supports(ProviderMethod::GetCheckLogs) {
            return Err(operation_error(
                OPERATION,
                "This host cannot read check logs.",
            ));
        }
        let mut checks = self.select_checks(&project, input, OPERATION).await?;
        if checks.is_empty() {
            return Ok(Vec::new());
        }
        // Many failing checks would flood the agent's context; the rest stay a name away.
        let rest = if input.get("check").is_none() {
            checks.split_off(checks.len().min(DEFAULT_CHECK_LOGS))
        } else {
            Vec::new()
        };
        let mut request = project.repository_ref();
        request["checks"] = json!(checks);
        copy_fields(input, &mut request, &["tailLines"]);
        let logs = self
            .ask(&project, ProviderMethod::GetCheckLogs, request, OPERATION)
            .await?;
        let mut logs = logs.as_array().cloned().unwrap_or_default();
        logs.extend(rest.into_iter().map(|mut check| {
            check["log"] = Value::Null;
            check["truncated"] = json!(false);
            check["detail"] =
                json!("Not read, to keep the reply short. Ask for this check by name.");
            check
        }));
        Ok(logs)
    }

    /// `rerunChecks`: re-runs the failing checks, or only the named check.
    pub async fn rerun_checks(&self, input: &Value) -> Read<Vec<Value>> {
        const OPERATION: &str = "rerunChecks";
        let project = self.require_project(input).await?;
        if !project.api.supports(ProviderMethod::RerunChecks) {
            return Err(operation_error(
                OPERATION,
                "This host cannot re-run checks.",
            ));
        }
        // A cached failed job may have been retried or superseded since it was displayed.
        let reference = self.canonical_ref(input).await?;
        self.forget_reference(&reference).await;
        let checks = self.select_checks(&project, input, OPERATION).await?;
        if checks.is_empty() {
            return Ok(Vec::new());
        }
        let mut request = project.repository_ref();
        request["checks"] = json!(checks);
        let service = self.clone();
        // A failure can follow a run that already restarted, so readers refresh either way.
        let reruns = ensuring(
            self.ask(&project, ProviderMethod::RerunChecks, request, OPERATION),
            async move {
                service.forget_reference(&reference).await;
                let revision = service.bump_reference(&reference);
                service.tell_readers(revision);
            },
        )
        .await?;
        Ok(reruns.as_array().cloned().unwrap_or_default())
    }

    /// `runActionAndInvalidate`. Answers the host's summary only when the input asks for it.
    pub async fn run_action(&self, input: &Value) -> Read<Option<Value>> {
        let reference = self.canonical_ref(input).await?;
        self.forget_reference(&reference).await;
        let outcome = ensuring(self.run_action_uncached(input), self.forgets(&reference)).await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                // A refusal (e.g. a merge conflict) means readers hold stale state, so refresh
                // them too.
                let revision = self.bump_reference(&reference);
                self.tell_readers(revision);
                return Err(error);
            }
        };
        let mut acted_on = reference;
        acted_on["repository"] = json!(outcome.repository);
        let revision = self.bump_reference(&acted_on);
        self.tell_readers(revision);
        if text(input, "action") == "merge" {
            self.publish_merge(input, &outcome.repository, outcome.summary.as_ref())
                .await;
        }
        Ok(outcome.summary.filter(|_| flag(input, "replyWithSummary")))
    }

    /// A successful merge action can merely enqueue the PR or enable auto-merge, so the merge is
    /// published once the host says the PR is merged.
    async fn publish_merge(&self, input: &Value, repository: &str, summary: Option<&Value>) {
        let merged = summary
            .filter(|summary| summary["state"] == "merged")
            .cloned();
        let confirmed = match merged {
            Some(merged) if !merged["mergedAt"].is_null() => Some(merged),
            merged => {
                let mut reference = input.clone();
                reference["repository"] = json!(repository);
                match self.summary_uncached(reference).await {
                    Ok(reread) if reread["state"] == "merged" => Some(reread),
                    Ok(_) => merged,
                    Err(error) => {
                        tracing::warn!(
                            detail = text(&error, "detail"),
                            "failed to confirm pull request merge"
                        );
                        merged
                    }
                }
            }
        };
        let Some(confirmed) = confirmed else {
            return;
        };
        let merged_at = optional_text(&confirmed, "mergedAt")
            .map(str::to_owned)
            .or_else(|| crate::iso::format(self.now() as f64));
        // Nobody may be subscribed.
        let _ = self.0.merged_pull_requests.send(json!({
            "projectId": input["projectId"],
            "repository": repository,
            "number": input["number"],
            "mergedAt": merged_at,
        }));
    }

    /// `credentialCached`: the canonical reference, kept apart for a pinned credential.
    async fn credential_ref(&self, input: &Value) -> Read<Value> {
        let mut reference = self.canonical_ref(input).await?;
        if let Some(fields) = reference.as_object_mut() {
            fields.shift_remove(CREDENTIAL_NAMESPACE);
        }
        if let Some(credential) = caller().routing_credential {
            reference[CREDENTIAL_NAMESPACE] = json!(credential.credential_fingerprint);
        }
        Ok(reference)
    }

    /// `diffFiles.read`.
    async fn read_diff_files(&self, input: &Value) -> Read<DiffFiles> {
        let input = self.credential_ref(input).await?;
        let key = self.slice_key(&input);
        let now = self.now();
        let cached = lock(&self.0.diff_files.0).get(&key).cloned();
        if let Some(cached) = cached
            && now - cached.at <= DIFF_CACHE_TTL
        {
            return Ok(cached);
        }
        let project = self.require_project(&input).await?;
        let method = ProviderMethod::GetDiffFilePaths;
        if flag(project.api.capabilities(), "diff") && project.api.supports(method) {
            let mut request = project.change_request_ref(&input);
            copy_fields(&input, &mut request, &["cursor", "commit"]);
            let slice = self
                .ask(&project, method, request, "diffFileContents")
                .await?;
            let files = slice["files"].as_array().into_iter().flatten().map(|file| {
                (
                    text(file, "oldPath").to_owned(),
                    text(file, "newPath").to_owned(),
                )
            });
            let next_cursor = optional_text(&slice, "nextCursor");
            return Ok(self
                .0
                .diff_files
                .record_paths(&key, files, next_cursor, now));
        }
        let (_, read) = self.read_diff(input);
        let read = read.await?;
        Ok(self
            .0
            .diff_files
            .record_diff(&key, &read.diff.value, read.observed_at))
    }

    /// `changesFile`: walks the diff's slices until one names the file.
    async fn changes_file(&self, input: &Value) -> Read<bool> {
        let wanted = (
            text(input, "oldPath").to_owned(),
            text(input, "newPath").to_owned(),
        );
        // The slices are the whole diff's, whatever file the reader expands.
        let mut request = input.clone();
        loop {
            let slice = self.read_diff_files(&request).await?;
            if slice.files.contains(&wanted) {
                return Ok(true);
            }
            match slice.next_cursor {
                Some(cursor) => request["cursor"] = json!(cursor),
                None => return Ok(false),
            }
        }
    }

    /// `diffFileContents`. Reading a PR does not grant arbitrary repository reads with the
    /// project's credential, so only its changed files are read.
    pub async fn diff_file_contents(&self, input: &Value) -> Read<Value> {
        const OPERATION: &str = "diffFileContents";
        let activity = async { self.activity_of(self.credential_ref(input).await?).await };
        let input = self
            .with_listed_commit(OPERATION, input.clone(), activity)
            .await?;
        if !self.changes_file(&input).await? {
            let mut error =
                operation_error(OPERATION, "This file is not part of the change request.");
            error["reason"] = json!("not-found");
            return Err(error);
        }
        self.read_diff_file_contents(&input).await
    }

    pub async fn summary(&self, input: &Value, options: SummaryOptions) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.summary_of(
            reference,
            options.recover_transient_failure,
            options.bypass_cache,
        )
        .await
    }

    /// Null when the change request is in no stack, or its host has none.
    pub async fn stack(&self, input: &Value, options: StackOptions) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.stack_of(reference, options.include_details, options.bypass_cache)
            .await
    }

    pub async fn detail(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.detail_of_ref(reference).await
    }

    pub async fn preview(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.preview_of(reference).await
    }

    pub async fn checks(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.checks_of(reference).await
    }

    pub async fn watch_fingerprint(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.watch_fingerprint_of(reference).await
    }

    pub async fn activity(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.activity_of(reference).await
    }

    pub async fn diff(&self, input: &Value) -> Read<Arc<Value>> {
        let reference = self.credential_ref(input).await?;
        self.diff_of(reference).await
    }

    pub async fn files_viewed(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.files_viewed_of(reference).await
    }

    pub async fn change_breakdown(&self, input: &Value) -> Read<Value> {
        let reference = self.credential_ref(input).await?;
        self.change_breakdown_of(reference).await
    }

    pub async fn update(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.update_uncached(input)).await
    }

    pub async fn comment(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.comment_uncached(input)).await
    }

    pub async fn update_comment(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.update_comment_uncached(input))
            .await
    }

    pub async fn submit_review(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.submit_review_uncached(input)).await
    }

    pub async fn reply_to_thread(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.reply_to_thread_uncached(input))
            .await
    }

    pub async fn set_thread_resolution(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.set_thread_resolution_uncached(input))
            .await
    }

    pub async fn set_reaction(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.set_reaction_uncached(input)).await
    }

    pub async fn request_reviewers(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.request_reviewers_uncached(input))
            .await
    }

    pub async fn set_labels(&self, input: &Value) -> Read<()> {
        self.mutate(input, self.set_labels_uncached(input)).await
    }
}

#[cfg(test)]
#[path = "refresh_after_turn_tests.rs"]
mod refresh_after_turn_tests;
