#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestViewedFiles.ts`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ortres_store::errors::PullRequestFilesViewedRepositoryError;
use ortres_store::pull_request_files_viewed::{
    PullRequestFileViewedUpdate, PullRequestFilesViewedPage, PullRequestFilesViewedScope,
    SetPullRequestFilesViewedInput,
};
use serde_json::{Map, Value, json};

use crate::settings_plain::js_trim;

pub const FILE_REVISIONS_CACHE_TTL: Duration = Duration::from_secs(60);
pub const FILE_REVISIONS_STALE_WINDOW: Duration = Duration::from_secs(600);
pub const FILE_REVISIONS_CACHE_CAPACITY: usize = 64;
/// Bounds a single scope, not how many scopes are held.
pub const MAX_FILE_REVISION_PATHS: usize = 1_000;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// `FileRevisionsDependencies`, with bridge methods for the Effect services/types not yet ported
/// (Clock, the provider's `getFileRevisions`, and error conversion).
pub trait FileRevisionsDependencies: Send + Sync {
    fn now_millis(&self) -> i64;
    fn run_fork(&self, task: BoxFuture<()>);
    fn ref_epoch(&self, reference: &Value) -> i64;
    fn file_revisions_epoch(&self, reference: &Value) -> String;
    fn to_pull_request_error(&self, operation: &str, error: Value) -> Value;
    fn has_file_revisions(&self, project: &Value) -> bool;
    fn get_file_revisions(&self, project: &Value, input: Value) -> BoxFuture<Result<Value, Value>>;
}

#[derive(Debug, Clone, Default)]
struct HeldFileRevisions {
    at: i64,
    asked: Vec<String>,
    revisions: Vec<(String, String)>,
}

#[derive(Default)]
struct FileRevisionsState {
    /// Insertion order doubles as the LRU order (oldest first).
    held: Vec<(String, HeldFileRevisions)>,
    refreshing: HashSet<String>,
}

impl FileRevisionsState {
    fn held_for(&mut self, key: &str, paths: &[String], now: i64) -> Option<HeldFileRevisions> {
        let position = self
            .held
            .iter()
            .position(|(candidate, _)| candidate == key)?;
        let entry = self.held.remove(position);
        let held = entry.1.clone();
        self.held.push(entry);
        if now - held.at > FILE_REVISIONS_STALE_WINDOW.as_millis() as i64 {
            return None;
        }
        if paths.iter().all(|path| held.asked.contains(path)) {
            Some(held)
        } else {
            None
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn string_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn number_text(value: &Value) -> String {
    match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

fn file_revisions_key(
    dependencies: &(dyn FileRevisionsDependencies + Send + Sync),
    project: &Value,
    reference: &Value,
) -> String {
    let host = string_field(project, "host");
    let repository = string_field(project, "repository");
    let mut merged = match reference.as_object() {
        Some(object) => object.clone(),
        None => Map::new(),
    };
    merged.insert("host".to_owned(), Value::String(host.to_owned()));
    merged.insert(
        "repository".to_owned(),
        Value::String(repository.to_owned()),
    );
    let merged = Value::Object(merged);
    format!(
        "{} {} {} {} {}",
        dependencies.ref_epoch(&merged),
        dependencies.file_revisions_epoch(&merged),
        string_field(reference, "projectId"),
        js_trim(repository).to_lowercase(),
        number_text(reference.get("number").unwrap_or(&Value::Null))
    )
}

fn revisions_to_value(revisions: &[(String, String)]) -> Value {
    let mut object = Map::new();
    for (path, revision) in revisions {
        object.insert(path.clone(), Value::String(revision.clone()));
    }
    Value::Object(object)
}

fn answer_revisions(answer: &Value, path: &str) -> Option<String> {
    answer
        .get("revisions")
        .and_then(|revisions| revisions.get(path))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn answer_complete(answer: &Value) -> bool {
    answer.get("complete").and_then(Value::as_bool) == Some(true)
}

fn record_file_revisions(
    state: &Mutex<FileRevisionsState>,
    now: i64,
    key: &str,
    paths: &[String],
    answer: &Value,
) -> Vec<(String, String)> {
    let mut state = lock(state);
    let held = state
        .held
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, held)| held.clone());
    let carried =
        held.filter(|held| now - held.at <= FILE_REVISIONS_STALE_WINDOW.as_millis() as i64);
    let mut revisions: Vec<(String, String)> = carried
        .as_ref()
        .map(|held| held.revisions.clone())
        .unwrap_or_default();
    let mut asked: Vec<String> = carried
        .as_ref()
        .map(|held| held.asked.clone())
        .unwrap_or_default();

    let mut learned: Vec<String> = Vec::new();
    if answer_complete(answer) {
        if let Some(answer_revisions) = answer.get("revisions").and_then(Value::as_object) {
            learned.extend(answer_revisions.keys().cloned());
        }
        learned.extend(paths.iter().cloned());
    } else {
        learned.extend(paths.iter().cloned());
    }
    for path in learned {
        asked.retain(|candidate| candidate != &path);
        asked.push(path.clone());
        if let Some(revision) = answer_revisions(answer, &path) {
            revisions.retain(|(candidate, _)| candidate != &path);
            revisions.push((path, revision));
        }
    }
    while asked.len() > MAX_FILE_REVISION_PATHS {
        let removed = asked.remove(0);
        revisions.retain(|(path, _)| path != &removed);
    }

    state.held.retain(|(candidate, _)| candidate != key);
    if state.held.len() >= FILE_REVISIONS_CACHE_CAPACITY
        && let Some(oldest) = state.held.first().map(|(candidate, _)| candidate.clone())
    {
        state.held.retain(|(candidate, _)| candidate != &oldest);
    }
    let complete_paths = revisions
        .iter()
        .all(|(path, _)| answer_revisions(answer, path).is_some());
    let stamped = if complete_paths {
        now
    } else {
        carried.as_ref().map_or(now, |held| held.at)
    };
    state.held.push((
        key.to_owned(),
        HeldFileRevisions {
            at: stamped,
            asked,
            revisions: revisions.clone(),
        },
    ));
    revisions
}

fn record_file_revisions_into(
    state: &Arc<Mutex<FileRevisionsState>>,
    dependencies: &Arc<dyn FileRevisionsDependencies + Send + Sync>,
    key: String,
    paths: Vec<String>,
    answer: Value,
) -> BoxFuture<Result<Vec<(String, String)>, Value>> {
    let state = state.clone();
    let dependencies = dependencies.clone();
    Box::pin(async move {
        let now = dependencies.now_millis();
        Ok(record_file_revisions(&state, now, &key, &paths, &answer))
    })
}

/// `makeFileRevisions`: returns `fileRevisionsOf(project, ref, paths, operation, freshness)`.
#[allow(clippy::type_complexity)]
pub fn make_file_revisions(
    dependencies: Arc<dyn FileRevisionsDependencies + Send + Sync>,
) -> impl Fn(
    &Value,
    &Value,
    Vec<String>,
    &str,
    Option<&str>,
) -> BoxFuture<Result<Option<Vec<(String, String)>>, Value>>
+ Send
+ Sync {
    let state = Arc::new(Mutex::new(FileRevisionsState::default()));
    move |project: &Value,
          reference: &Value,
          paths: Vec<String>,
          operation: &str,
          freshness: Option<&str>| {
        let dependencies = dependencies.clone();
        let state = state.clone();
        let project = project.clone();
        let reference = reference.clone();
        let operation = operation.to_owned();
        let freshness = freshness.unwrap_or("held").to_owned();
        Box::pin(async move {
            if !dependencies.has_file_revisions(&project) {
                return Ok(None);
            }
            let fetch = {
                let state = state.clone();
                let dependencies = dependencies.clone();
                let project = project.clone();
                let reference = reference.clone();
                let paths = paths.clone();
                let operation = operation.clone();
                async move {
                    let key = file_revisions_key(dependencies.as_ref(), &project, &reference);
                    let mut input = Map::new();
                    input.insert(
                        "cwd".to_owned(),
                        project
                            .get("project")
                            .and_then(|project| project.get("workspaceRoot"))
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                    input.insert(
                        "repository".to_owned(),
                        Value::String(string_field(&project, "repository").to_owned()),
                    );
                    input.insert(
                        "host".to_owned(),
                        Value::String(string_field(&project, "host").to_owned()),
                    );
                    input.insert(
                        "number".to_owned(),
                        reference.get("number").cloned().unwrap_or(Value::Null),
                    );
                    input.insert(
                        "paths".to_owned(),
                        Value::Array(paths.iter().cloned().map(Value::String).collect()),
                    );
                    let answer = dependencies
                        .get_file_revisions(&project, Value::Object(input))
                        .await
                        .map_err(|error| dependencies.to_pull_request_error(&operation, error))?;
                    let now = dependencies.now_millis();
                    Ok::<Vec<(String, String)>, Value>(record_file_revisions(
                        &state, now, &key, &paths, &answer,
                    ))
                }
            };

            let now = dependencies.now_millis();
            let key = file_revisions_key(dependencies.as_ref(), &project, &reference);
            let held = lock(&state).held_for(&key, &paths, now);
            let Some(held) = held else {
                return fetch.await.map(Some);
            };
            if now - held.at <= FILE_REVISIONS_CACHE_TTL.as_millis() as i64 {
                return Ok(Some(held.revisions));
            }
            if freshness == "fresh" {
                return fetch.await.map(Some);
            }
            {
                let mut state_guard = lock(&state);
                if state_guard.refreshing.contains(&key) {
                    return Ok(Some(held.revisions));
                }
                state_guard.refreshing.insert(key.clone());
            }
            let state_for_task = state.clone();
            let dependencies_for_task = dependencies.clone();
            let key_for_task = key.clone();
            let operation_for_task = operation.clone();
            let project_for_task = project.clone();
            let reference_for_task = reference.clone();
            let paths_for_task = paths.clone();
            let task: BoxFuture<()> = Box::pin(async move {
                {
                    let key = file_revisions_key(
                        dependencies_for_task.as_ref(),
                        &project_for_task,
                        &reference_for_task,
                    );
                    let mut input = Map::new();
                    input.insert(
                        "cwd".to_owned(),
                        project_for_task
                            .get("project")
                            .and_then(|project| project.get("workspaceRoot"))
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                    input.insert(
                        "repository".to_owned(),
                        Value::String(string_field(&project_for_task, "repository").to_owned()),
                    );
                    input.insert(
                        "host".to_owned(),
                        Value::String(string_field(&project_for_task, "host").to_owned()),
                    );
                    input.insert(
                        "number".to_owned(),
                        reference_for_task
                            .get("number")
                            .cloned()
                            .unwrap_or(Value::Null),
                    );
                    input.insert(
                        "paths".to_owned(),
                        Value::Array(paths_for_task.iter().cloned().map(Value::String).collect()),
                    );
                    match dependencies_for_task
                        .get_file_revisions(&project_for_task, Value::Object(input))
                        .await
                    {
                        Ok(answer) => {
                            let now = dependencies_for_task.now_millis();
                            record_file_revisions(
                                &state_for_task,
                                now,
                                &key,
                                &paths_for_task,
                                &answer,
                            );
                        }
                        Err(error) => {
                            let operation = operation_for_task;
                            let _ = dependencies_for_task.to_pull_request_error(&operation, error);
                        }
                    }
                }
                lock(&state_for_task).refreshing.remove(&key_for_task);
            });
            dependencies.run_fork(task);
            Ok(Some(held.revisions))
        })
    }
}

type FileRevisionsOf = Box<
    dyn Fn(
            &Value,
            &Value,
            Vec<String>,
            &str,
            Option<&str>,
        ) -> BoxFuture<Result<Option<Vec<(String, String)>>, Value>>
        + Send
        + Sync,
>;

/// `Dependencies`: projects, refs, results and errors are the wire JSON, as in
/// [`FileRevisionsDependencies`]. A provider method that does not exist answers `None`.
pub trait Dependencies: FileRevisionsDependencies {
    fn list_files_viewed(
        &self,
        scope: PullRequestFilesViewedScope,
    ) -> BoxFuture<Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError>>;
    fn store_files_viewed(
        &self,
        input: SetPullRequestFilesViewedInput,
    ) -> BoxFuture<Result<(), PullRequestFilesViewedRepositoryError>>;
    fn require_project(&self, reference: &Value) -> BoxFuture<Result<Value, Value>>;
    fn required_viewer_of(
        &self,
        project: &Value,
        operation: &str,
    ) -> BoxFuture<Result<Option<String>, Value>>;
    fn get_files_viewed(
        &self,
        project: &Value,
        input: Value,
    ) -> Option<BoxFuture<Result<Value, Value>>>;
    fn set_files_viewed(
        &self,
        project: &Value,
        input: Value,
    ) -> Option<BoxFuture<Result<(), Value>>>;
}

struct FilesViewedGate {
    gate: Arc<tokio::sync::Mutex<()>>,
    pending: usize,
}

type FilesViewedGates = Arc<Mutex<HashMap<String, FilesViewedGate>>>;

/// Counts one press on its gate, and removes the gate with the last one.
struct PendingPress {
    gates: FilesViewedGates,
    key: String,
}

impl Drop for PendingPress {
    fn drop(&mut self) {
        let mut gates = lock(&self.gates);
        if let Some(entry) = gates.get_mut(&self.key) {
            entry.pending -= 1;
            if entry.pending == 0 {
                gates.remove(&self.key);
            }
        }
    }
}

/// What `make` returns. Use one instance per service: another would duplicate revision state and
/// gates behind one epoch.
pub struct PullRequestViewedFiles {
    dependencies: Arc<dyn Dependencies>,
    file_revisions_of: FileRevisionsOf,
    files_viewed_gates: FilesViewedGates,
}

pub fn make(dependencies: Arc<dyn Dependencies>) -> PullRequestViewedFiles {
    let revisions: Arc<dyn FileRevisionsDependencies + Send + Sync> = dependencies.clone();
    PullRequestViewedFiles {
        dependencies,
        file_revisions_of: Box::new(make_file_revisions(revisions)),
        files_viewed_gates: FilesViewedGates::default(),
    }
}

fn number_of(reference: &Value) -> i64 {
    reference
        .get("number")
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

fn files_viewed_scope(
    project: &Value,
    number: i64,
    viewer: Option<String>,
) -> PullRequestFilesViewedScope {
    PullRequestFilesViewedScope {
        provider: project
            .get("api")
            .map_or("", |api| string_field(api, "kind"))
            .to_owned(),
        host: string_field(project, "host").to_owned(),
        repository: string_field(project, "remote").to_owned(),
        number,
        viewer: viewer.unwrap_or_default(),
    }
}

fn operation_error(operation: &str, detail: &str) -> Value {
    json!({ "_tag": "PullRequestOperationError", "operation": operation, "detail": detail })
}

fn to_files_viewed_store_error(operation: &str, cause: &str) -> Value {
    let mut error = operation_error(
        operation,
        "This environment could not reach its record of which files you have seen.",
    );
    error["cause"] = json!({ "name": "Error", "message": cause });
    error
}

fn untracked(operation: &str) -> Value {
    operation_error(
        operation,
        "This host does not track which files a reader has seen.",
    )
}

fn viewed_files_capability(project: &Value) -> &str {
    project
        .get("api")
        .and_then(|api| api.get("capabilities"))
        .map_or("", |capabilities| string_field(capabilities, "viewedFiles"))
}

/// The part of a provider call that names the pull request.
fn provider_input(project: &Value, reference: &Value) -> Value {
    json!({
        "cwd": project
            .get("project")
            .and_then(|project| project.get("workspaceRoot"))
            .cloned()
            .unwrap_or(Value::Null),
        "repository": string_field(project, "repository"),
        "host": string_field(project, "host"),
        "number": reference.get("number").cloned().unwrap_or(Value::Null),
    })
}

fn revision_of<'a>(revisions: Option<&'a [(String, String)]>, path: &str) -> Option<&'a str> {
    revisions?
        .iter()
        .find(|(candidate, _)| candidate == path)
        .map(|(_, revision)| revision.as_str())
}

impl PullRequestViewedFiles {
    async fn environment_files_viewed(
        &self,
        project: &Value,
        reference: &Value,
    ) -> Result<Value, Value> {
        let viewer = self
            .dependencies
            .required_viewer_of(project, "filesViewed")
            .await?;
        let held = self
            .dependencies
            .list_files_viewed(files_viewed_scope(project, number_of(reference), viewer))
            .await
            .map_err(|cause| to_files_viewed_store_error("filesViewed", &cause.to_string()))?;
        if held.files.is_empty() {
            return Ok(json!({ "files": [], "truncated": held.truncated }));
        }
        let paths = held.files.iter().map(|mark| mark.path.clone()).collect();
        let revisions = (self.file_revisions_of)(project, reference, paths, "filesViewed", None)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    operation = "filesViewed",
                    reason = string_field(&error, "_tag"),
                    "reporting viewed files without what the head has of them"
                );
                None
            });
        let files: Vec<Value> = held
            .files
            .iter()
            .map(|mark| {
                let dismissed = mark.revision.as_deref().is_some_and(|marked| {
                    revision_of(revisions.as_deref(), &mark.path)
                        .is_some_and(|revision| revision != marked)
                });
                json!({
                    "path": mark.path,
                    "state": if dismissed { "dismissed" } else { "viewed" },
                })
            })
            .collect();
        Ok(json!({ "files": files, "truncated": held.truncated }))
    }

    /// Serialize presses so slower tick lookups cannot overwrite later unticks.
    async fn in_files_viewed_order<T>(
        &self,
        project: &Value,
        number: i64,
        write: impl Future<Output = T>,
    ) -> T {
        let key = format!(
            "{} {} {number}",
            project
                .get("project")
                .map_or("", |project| string_field(project, "id")),
            string_field(project, "remote"),
        );
        // Find, register and count under one lock, so concurrent presses never use separate gates.
        let gate = {
            let mut gates = lock(&self.files_viewed_gates);
            let entry = gates.entry(key.clone()).or_insert_with(|| FilesViewedGate {
                gate: Arc::default(),
                pending: 0,
            });
            entry.pending += 1;
            entry.gate.clone()
        };
        let _pending = PendingPress {
            gates: self.files_viewed_gates.clone(),
            key,
        };
        let _permit = gate.lock().await;
        write.await
    }

    async fn environment_set_files_viewed(
        &self,
        project: &Value,
        input: &Value,
    ) -> Result<(), Value> {
        let viewer = self
            .dependencies
            .required_viewer_of(project, "setFilesViewed")
            .await?;
        let files = input
            .get("files")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let viewed = |file: &Value| file.get("viewed").and_then(Value::as_bool) == Some(true);
        let cleared: Vec<String> = files
            .iter()
            .filter(|file| viewed(file) && file.get("revision").is_none())
            .map(|file| string_field(file, "path").to_owned())
            .collect();
        let revisions = if cleared.is_empty() {
            None
        } else {
            (self.file_revisions_of)(project, input, cleared, "setFilesViewed", Some("fresh"))
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        operation = "setFilesViewed",
                        reason = string_field(&error, "_tag"),
                        "recording viewed files without what the head has of them"
                    );
                    None
                })
        };
        let viewed_at =
            crate::iso::format(self.dependencies.now_millis() as f64).ok_or_else(|| {
                to_files_viewed_store_error("setFilesViewed", "the clock is out of range")
            })?;
        self.dependencies
            .store_files_viewed(SetPullRequestFilesViewedInput {
                scope: files_viewed_scope(project, number_of(input), viewer),
                // Shown revisions win over the head; missing paths have null baselines; empty means
                // deleted.
                files: files
                    .iter()
                    .map(|file| {
                        let path = string_field(file, "path");
                        PullRequestFileViewedUpdate {
                            path: path.to_owned(),
                            revision: file
                                .get("revision")
                                .and_then(Value::as_str)
                                .or_else(|| revision_of(revisions.as_deref(), path))
                                .map(str::to_owned),
                            viewed: viewed(file),
                        }
                    })
                    .collect(),
                viewed_at,
            })
            .await
            .map_err(|cause| to_files_viewed_store_error("setFilesViewed", &cause.to_string()))
    }

    /// `filesViewed`.
    pub async fn files_viewed(&self, input: &Value) -> Result<Value, Value> {
        let project = self.dependencies.require_project(input).await?;
        match viewed_files_capability(&project) {
            "host" => {
                let read = self
                    .dependencies
                    .get_files_viewed(&project, provider_input(&project, input))
                    .ok_or_else(|| untracked("filesViewed"))?;
                read.await.map_err(|error| {
                    self.dependencies
                        .to_pull_request_error("filesViewed", error)
                })
            }
            "environment" => self.environment_files_viewed(&project, input).await,
            _ => Err(untracked("filesViewed")),
        }
    }

    /// `setFilesViewed`.
    pub async fn set_files_viewed(&self, input: &Value) -> Result<(), Value> {
        let project = self.dependencies.require_project(input).await?;
        match viewed_files_capability(&project) {
            "host" => {
                let mut request = provider_input(&project, input);
                request["files"] = input.get("files").cloned().unwrap_or(Value::Null);
                let write = self
                    .dependencies
                    .set_files_viewed(&project, request)
                    .ok_or_else(|| untracked("setFilesViewed"))?;
                write.await.map_err(|error| {
                    self.dependencies
                        .to_pull_request_error("setFilesViewed", error)
                })
            }
            "environment" => {
                self.in_files_viewed_order(
                    &project,
                    number_of(input),
                    self.environment_set_files_viewed(&project, input),
                )
                .await
            }
            _ => Err(untracked("setFilesViewed")),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    type ClipboardFuture = BoxFuture<Result<Option<Vec<(String, String)>>, Value>>;

    struct FakeDeps {
        now: AtomicI64,
        calls: AtomicUsize,
        logs: Mutex<Vec<String>>,
        answers: Mutex<Vec<Result<Value, Value>>>,
        tasks: Mutex<Vec<BoxFuture<()>>>,
        has_read: bool,
        ref_epoch: i64,
        revisions_epoch: String,
    }

    impl FakeDeps {
        fn new(answers: Vec<Result<Value, Value>>) -> Self {
            Self {
                now: AtomicI64::new(1_000_000),
                calls: AtomicUsize::new(0),
                logs: Mutex::new(Vec::new()),
                answers: Mutex::new(answers),
                tasks: Mutex::new(Vec::new()),
                has_read: true,
                ref_epoch: 7,
                revisions_epoch: "epoch-1".to_owned(),
            }
        }

        fn set_now(&self, now: i64) {
            self.now.store(now, Ordering::SeqCst);
        }

        fn take_tasks(&self) -> Vec<BoxFuture<()>> {
            std::mem::take(&mut lock(&self.tasks))
        }

        fn provider_calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl FileRevisionsDependencies for FakeDeps {
        fn now_millis(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }

        fn run_fork(&self, task: BoxFuture<()>) {
            lock(&self.tasks).push(task);
        }

        fn ref_epoch(&self, reference: &Value) -> i64 {
            lock(&self.logs).push(format!(
                "refEpoch {} {} {}",
                string_field(reference, "host"),
                string_field(reference, "repository"),
                string_field(reference, "projectId")
            ));
            self.ref_epoch
        }

        fn file_revisions_epoch(&self, _reference: &Value) -> String {
            self.revisions_epoch.clone()
        }

        fn to_pull_request_error(&self, operation: &str, error: Value) -> Value {
            json!({"operation": operation, "error": error})
        }

        fn has_file_revisions(&self, _project: &Value) -> bool {
            self.has_read
        }

        fn get_file_revisions(
            &self,
            _project: &Value,
            input: Value,
        ) -> BoxFuture<Result<Value, Value>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let answer = lock(&self.answers).remove(0);
            let paths = input
                .get("paths")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Box::pin(async move {
                let answer = answer?;
                let mut revisions = Map::new();
                if let Some(map) = answer.get("revisions").and_then(Value::as_object) {
                    for (key, value) in map {
                        revisions.insert(key.clone(), value.clone());
                    }
                }
                let _ = paths;
                Ok(Value::Object({
                    let mut out = Map::new();
                    out.insert(
                        "complete".to_owned(),
                        answer.get("complete").cloned().unwrap_or(Value::Bool(true)),
                    );
                    out.insert("revisions".to_owned(), Value::Object(revisions));
                    out
                }))
            })
        }
    }

    fn project() -> Value {
        json!({
            "host": "github.com",
            "repository": " Example/Repo ",
            "remote": "example/repo",
            "project": {"id": "project-1", "workspaceRoot": "/work"},
            "api": {"kind": "github"}
        })
    }

    fn reference() -> Value {
        json!({"projectId": "project-1", "number": 42, "host": "local", "repository": "stale"})
    }

    async fn read(
        file_revisions: &impl Fn(&Value, &Value, Vec<String>, &str, Option<&str>) -> ClipboardFuture,
        paths: &[&str],
        freshness: Option<&str>,
    ) -> Result<Option<Vec<(String, String)>>, Value> {
        file_revisions(
            &project(),
            &reference(),
            paths.iter().map(|path| (*path).to_owned()).collect(),
            "filesViewed",
            freshness,
        )
        .await
    }

    #[tokio::test]
    async fn constants_match_the_typescript_cache_limits() {
        assert_eq!(FILE_REVISIONS_CACHE_TTL.as_millis(), 60_000);
        assert_eq!(FILE_REVISIONS_STALE_WINDOW.as_millis(), 600_000);
        assert_eq!(FILE_REVISIONS_CACHE_CAPACITY, 64);
        assert_eq!(MAX_FILE_REVISION_PATHS, 1_000);
    }

    #[tokio::test]
    async fn caches_complete_answers_within_the_ttl_and_keys_on_canonical_ref() {
        let deps = Arc::new(FakeDeps::new(vec![Ok(json!({
            "complete": true,
            "revisions": {"src/a.ts": "r1", "src/b.ts": "r2"}
        }))]));
        let file_revisions = make_file_revisions(deps.clone());

        let first = read(&file_revisions, &["src/a.ts"], None).await.unwrap();
        assert_eq!(
            first,
            Some(vec![
                ("src/b.ts".to_owned(), "r2".to_owned()),
                ("src/a.ts".to_owned(), "r1".to_owned())
            ])
        );
        assert_eq!(deps.provider_calls(), 1);

        let second = read(&file_revisions, &["src/b.ts"], None).await.unwrap();
        assert_eq!(second, first);
        assert_eq!(deps.provider_calls(), 1);
        let logs = lock(&deps.logs);
        assert!(logs[0].starts_with("refEpoch github.com  Example/Repo  project-1"));
    }

    #[tokio::test]
    async fn fresh_bypasses_only_a_stale_cache_entry_and_a_background_refresh_is_single_flight() {
        let deps = Arc::new(FakeDeps::new(vec![
            Ok(json!({"complete": true, "revisions": {"a": "r1"}})),
            Ok(json!({"complete": true, "revisions": {"a": "r2"}})),
            Ok(json!({"complete": true, "revisions": {"a": "r3"}})),
        ]));
        let file_revisions = make_file_revisions(deps.clone());
        read(&file_revisions, &["a"], None).await.unwrap();

        // Within the TTL even a fresh read is served from the cache.
        deps.set_now(1_030_000);
        let cached = read(&file_revisions, &["a"], Some("fresh")).await.unwrap();
        assert_eq!(cached, Some(vec![("a".to_owned(), "r1".to_owned())]));
        assert_eq!(deps.provider_calls(), 1);

        // Past the TTL a held read returns the old value and starts one background refresh.
        deps.set_now(1_100_000);
        let held = read(&file_revisions, &["a"], None).await.unwrap();
        assert_eq!(held, Some(vec![("a".to_owned(), "r1".to_owned())]));
        let again = read(&file_revisions, &["a"], None).await.unwrap();
        assert_eq!(again, Some(vec![("a".to_owned(), "r1".to_owned())]));
        let tasks = deps.take_tasks();
        assert_eq!(tasks.len(), 1);
        for task in tasks {
            task.await;
        }
        // Refreshed data is used by the next fresh read; a fresh read past the TTL bypasses the cache.
        let refreshed = read(&file_revisions, &["a"], Some("fresh")).await.unwrap();
        assert_eq!(refreshed, Some(vec![("a".to_owned(), "r2".to_owned())]));
        deps.set_now(1_200_000);
        let fetched = read(&file_revisions, &["a"], Some("fresh")).await.unwrap();
        assert_eq!(fetched, Some(vec![("a".to_owned(), "r3".to_owned())]));
    }

    #[tokio::test]
    async fn partial_answers_keep_carried_revisions_and_the_oldest_timestamp() {
        let deps = Arc::new(FakeDeps::new(vec![
            Ok(json!({"complete": true, "revisions": {"a": "r1", "b": "r2"}})),
            Ok(json!({"complete": false, "revisions": {"a": "r1b"}})),
        ]));
        let file_revisions = make_file_revisions(deps.clone());
        read(&file_revisions, &["a", "b"], None).await.unwrap();

        // Partial answers only learn the asked paths; other carried revisions survive the stale window.
        deps.set_now(1_500_000);
        let partial = read(&file_revisions, &["a"], Some("fresh")).await.unwrap();
        assert_eq!(
            partial,
            Some(vec![
                ("b".to_owned(), "r2".to_owned()),
                ("a".to_owned(), "r1b".to_owned())
            ])
        );
    }

    #[tokio::test]
    async fn drops_entries_outside_the_stale_window_and_reports_provider_errors() {
        let deps = Arc::new(FakeDeps::new(vec![
            Ok(json!({"complete": true, "revisions": {"a": "r1"}})),
            Err(json!({"kind": "network"})),
        ]));
        let file_revisions = make_file_revisions(deps.clone());
        read(&file_revisions, &["a"], None).await.unwrap();

        deps.set_now(1_000_000 + 600_001);
        let failed = read(&file_revisions, &["a"], None).await;
        assert_eq!(
            failed,
            Err(json!({"operation": "filesViewed", "error": {"kind": "network"}}))
        );
    }

    #[tokio::test]
    async fn ignores_the_provider_when_the_api_cannot_read_file_revisions() {
        let mut fake = FakeDeps::new(vec![]);
        fake.has_read = false;
        let deps = Arc::new(fake);
        let file_revisions = make_file_revisions(deps.clone());
        assert_eq!(read(&file_revisions, &["a"], None).await.unwrap(), None);
        assert_eq!(deps.provider_calls(), 0);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod viewed_files_tests {
    use std::collections::VecDeque;

    use ortres_store::pull_request_files_viewed::PullRequestFileViewedMark;
    use tokio::sync::oneshot;

    use super::*;

    const NOW: i64 = 1_000_000;

    type Revisions = Result<Value, Value>;

    struct Fake {
        capability: &'static str,
        host_methods: bool,
        viewer: Option<String>,
        page: PullRequestFilesViewedPage,
        store_fails: bool,
        revisions: Mutex<VecDeque<oneshot::Receiver<Revisions>>>,
        asked: Mutex<Vec<Value>>,
        scopes: Mutex<Vec<PullRequestFilesViewedScope>>,
        stored: Mutex<Vec<SetPullRequestFilesViewedInput>>,
        host_calls: Mutex<Vec<Value>>,
    }

    impl Fake {
        fn new(capability: &'static str) -> Self {
            Self {
                capability,
                host_methods: true,
                viewer: Some("reader".to_owned()),
                page: PullRequestFilesViewedPage {
                    files: Vec::new(),
                    truncated: false,
                },
                store_fails: false,
                revisions: Mutex::default(),
                asked: Mutex::default(),
                scopes: Mutex::default(),
                stored: Mutex::default(),
                host_calls: Mutex::default(),
            }
        }

        fn marks(mut self, marks: &[(&str, Option<&str>)]) -> Self {
            self.page.files = marks
                .iter()
                .map(|(path, revision)| PullRequestFileViewedMark {
                    path: (*path).to_owned(),
                    revision: revision.map(str::to_owned),
                })
                .collect();
            self
        }

        fn answer_later(&self) -> oneshot::Sender<Revisions> {
            let (send, receive) = oneshot::channel();
            lock(&self.revisions).push_back(receive);
            send
        }

        fn answer(self, answer: Revisions) -> Self {
            self.answer_later().send(answer).unwrap();
            self
        }
    }

    impl FileRevisionsDependencies for Fake {
        fn now_millis(&self) -> i64 {
            NOW
        }

        fn run_fork(&self, _task: BoxFuture<()>) {}

        fn ref_epoch(&self, _reference: &Value) -> i64 {
            0
        }

        fn file_revisions_epoch(&self, _reference: &Value) -> String {
            String::new()
        }

        fn to_pull_request_error(&self, operation: &str, error: Value) -> Value {
            json!({ "_tag": "Converted", "operation": operation, "error": error })
        }

        fn has_file_revisions(&self, _project: &Value) -> bool {
            true
        }

        fn get_file_revisions(&self, _project: &Value, input: Value) -> BoxFuture<Revisions> {
            lock(&self.asked).push(input["paths"].clone());
            let answer = lock(&self.revisions).pop_front().unwrap();
            Box::pin(async move { answer.await.unwrap() })
        }
    }

    impl Dependencies for Fake {
        fn list_files_viewed(
            &self,
            scope: PullRequestFilesViewedScope,
        ) -> BoxFuture<Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError>>
        {
            lock(&self.scopes).push(scope);
            let answer = if self.store_fails {
                Err("disk is gone".into())
            } else {
                Ok(self.page.clone())
            };
            Box::pin(async move { answer })
        }

        fn store_files_viewed(
            &self,
            input: SetPullRequestFilesViewedInput,
        ) -> BoxFuture<Result<(), PullRequestFilesViewedRepositoryError>> {
            lock(&self.stored).push(input);
            let answer = if self.store_fails {
                Err("disk is gone".into())
            } else {
                Ok(())
            };
            Box::pin(async move { answer })
        }

        fn require_project(&self, _reference: &Value) -> BoxFuture<Result<Value, Value>> {
            let project = json!({
                "host": "github.com",
                "repository": "example/repo",
                "remote": "Example/Repo",
                "project": { "id": "project-1", "workspaceRoot": "/work" },
                "api": { "kind": "github", "capabilities": { "viewedFiles": self.capability } },
            });
            Box::pin(async move { Ok(project) })
        }

        fn required_viewer_of(
            &self,
            _project: &Value,
            _operation: &str,
        ) -> BoxFuture<Result<Option<String>, Value>> {
            let viewer = self.viewer.clone();
            Box::pin(async move { Ok(viewer) })
        }

        fn get_files_viewed(&self, _: &Value, input: Value) -> Option<BoxFuture<Revisions>> {
            if !self.host_methods {
                return None;
            }
            lock(&self.host_calls).push(input);
            let fails = self.store_fails;
            Some(Box::pin(async move {
                if fails {
                    Err(json!("offline"))
                } else {
                    Ok(json!({ "files": [], "truncated": false }))
                }
            }))
        }

        fn set_files_viewed(
            &self,
            _: &Value,
            input: Value,
        ) -> Option<BoxFuture<Result<(), Value>>> {
            if !self.host_methods {
                return None;
            }
            lock(&self.host_calls).push(input);
            let fails = self.store_fails;
            Some(Box::pin(async move {
                if fails { Err(json!("offline")) } else { Ok(()) }
            }))
        }
    }

    fn reference() -> Value {
        json!({ "projectId": "project-1", "number": 42 })
    }

    fn press(files: Value) -> Value {
        json!({ "projectId": "project-1", "number": 42, "files": files })
    }

    fn revisions(entries: Value) -> Revisions {
        Ok(json!({ "complete": true, "revisions": entries }))
    }

    fn stored_files(fake: &Fake, index: usize) -> Vec<(String, Option<String>, bool)> {
        lock(&fake.stored)[index]
            .files
            .iter()
            .map(|file| (file.path.clone(), file.revision.clone(), file.viewed))
            .collect()
    }

    #[tokio::test]
    async fn reports_a_mark_dismissed_only_when_the_head_has_another_revision() {
        let fake = Arc::new(
            Fake::new("environment")
                .marks(&[
                    ("same", Some("r1")),
                    ("changed", Some("r1")),
                    ("no-baseline", None),
                    ("unknown", Some("r1")),
                    ("deleted", Some("")),
                ])
                .answer(revisions(json!({
                    "same": "r1", "changed": "r2", "no-baseline": "r9", "deleted": "",
                }))),
        );
        let result = make(fake.clone()).files_viewed(&reference()).await.unwrap();
        assert_eq!(
            result,
            json!({
                "files": [
                    { "path": "same", "state": "viewed" },
                    { "path": "changed", "state": "dismissed" },
                    { "path": "no-baseline", "state": "viewed" },
                    { "path": "unknown", "state": "viewed" },
                    { "path": "deleted", "state": "viewed" },
                ],
                "truncated": false,
            })
        );
        assert_eq!(
            lock(&fake.scopes)[0],
            PullRequestFilesViewedScope {
                provider: "github".to_owned(),
                host: "github.com".to_owned(),
                repository: "Example/Repo".to_owned(),
                number: 42,
                viewer: "reader".to_owned(),
            }
        );
    }

    #[tokio::test]
    async fn does_not_ask_for_revisions_without_marks_and_keeps_an_absent_viewer_empty() {
        let mut fake = Fake::new("environment");
        fake.page.truncated = true;
        fake.viewer = None;
        let fake = Arc::new(fake);
        assert_eq!(
            make(fake.clone()).files_viewed(&reference()).await.unwrap(),
            json!({ "files": [], "truncated": true })
        );
        assert!(lock(&fake.asked).is_empty());
        assert_eq!(lock(&fake.scopes)[0].viewer, "");
    }

    #[tokio::test]
    async fn reports_marks_as_viewed_when_the_revisions_cannot_be_read() {
        let fake = Fake::new("environment")
            .marks(&[("a", Some("r1"))])
            .answer(Err(json!("offline")));
        assert_eq!(
            make(Arc::new(fake))
                .files_viewed(&reference())
                .await
                .unwrap(),
            json!({ "files": [{ "path": "a", "state": "viewed" }], "truncated": false })
        );
    }

    #[tokio::test]
    async fn a_store_failure_is_an_operation_error() {
        let mut fake = Fake::new("environment");
        fake.store_fails = true;
        let files = make(Arc::new(fake));
        let error = |operation: &str| {
            json!({
                "_tag": "PullRequestOperationError",
                "operation": operation,
                "detail": "This environment could not reach its record of which files you have seen.",
                "cause": { "name": "Error", "message": "disk is gone" },
            })
        };
        assert_eq!(
            files.files_viewed(&reference()).await,
            Err(error("filesViewed"))
        );
        assert_eq!(
            files.set_files_viewed(&press(json!([]))).await,
            Err(error("setFilesViewed"))
        );
    }

    #[tokio::test]
    async fn records_shown_revisions_first_and_asks_the_head_only_for_ticks_without_one() {
        let fake = Arc::new(Fake::new("environment").answer(revisions(json!({ "head": "h1" }))));
        make(fake.clone())
            .set_files_viewed(&press(json!([
                { "path": "shown", "viewed": true, "revision": "s1" },
                { "path": "head", "viewed": true },
                { "path": "missing", "viewed": true },
                { "path": "unticked", "viewed": false },
            ])))
            .await
            .unwrap();
        assert_eq!(*lock(&fake.asked), [json!(["head", "missing"])]);
        assert_eq!(
            stored_files(&fake, 0),
            [
                ("shown".to_owned(), Some("s1".to_owned()), true),
                ("head".to_owned(), Some("h1".to_owned()), true),
                ("missing".to_owned(), None, true),
                ("unticked".to_owned(), None, false),
            ]
        );
        assert_eq!(lock(&fake.stored)[0].viewed_at, "1970-01-01T00:16:40.000Z");
    }

    #[tokio::test]
    async fn records_a_tick_without_a_baseline_when_the_head_cannot_be_read() {
        let fake = Arc::new(Fake::new("environment").answer(Err(json!("offline"))));
        make(fake.clone())
            .set_files_viewed(&press(json!([{ "path": "a", "viewed": true }])))
            .await
            .unwrap();
        assert_eq!(stored_files(&fake, 0), [("a".to_owned(), None, true)]);
    }

    #[tokio::test]
    async fn a_later_untick_waits_for_an_earlier_tick() {
        let fake = Arc::new(Fake::new("environment"));
        let answer = fake.answer_later();
        let files = make(fake.clone());
        let tick = press(json!([{ "path": "a", "viewed": true }]));
        let untick = press(json!([{ "path": "a", "viewed": false }]));
        let mut first = Box::pin(files.set_files_viewed(&tick));
        let mut second = Box::pin(files.set_files_viewed(&untick));
        assert!(futures::poll!(&mut first).is_pending());
        assert!(futures::poll!(&mut second).is_pending());
        assert!(lock(&fake.stored).is_empty());
        assert_eq!(lock(&files.files_viewed_gates).len(), 1);

        answer.send(revisions(json!({ "a": "r1" }))).unwrap();
        let (first, second) = futures::join!(first, second);
        first.unwrap();
        second.unwrap();
        assert_eq!(
            stored_files(&fake, 0),
            [("a".to_owned(), Some("r1".to_owned()), true)]
        );
        assert_eq!(stored_files(&fake, 1), [("a".to_owned(), None, false)]);
        assert!(lock(&files.files_viewed_gates).is_empty());
    }

    #[tokio::test]
    async fn a_cancelled_press_releases_its_gate() {
        let fake = Arc::new(Fake::new("environment"));
        let _answer = fake.answer_later();
        let files = make(fake.clone());
        let tick = press(json!([{ "path": "a", "viewed": true }]));
        {
            let mut first = Box::pin(files.set_files_viewed(&tick));
            assert!(futures::poll!(&mut first).is_pending());
        }
        assert!(lock(&files.files_viewed_gates).is_empty());
        files
            .set_files_viewed(&press(json!([{ "path": "a", "viewed": false }])))
            .await
            .unwrap();
        assert_eq!(stored_files(&fake, 0), [("a".to_owned(), None, false)]);
    }

    #[tokio::test]
    async fn a_host_that_tracks_viewed_files_answers_itself() {
        let fake = Arc::new(Fake::new("host"));
        let files = make(fake.clone());
        assert_eq!(
            files.files_viewed(&reference()).await.unwrap(),
            json!({ "files": [], "truncated": false })
        );
        let pressed = json!([{ "path": "a", "viewed": true }]);
        files
            .set_files_viewed(&press(pressed.clone()))
            .await
            .unwrap();
        let named = json!({
            "cwd": "/work", "repository": "example/repo", "host": "github.com", "number": 42,
        });
        let mut with_files = named.clone();
        with_files["files"] = pressed;
        assert_eq!(*lock(&fake.host_calls), [named, with_files]);
        assert!(lock(&fake.stored).is_empty());
    }

    #[tokio::test]
    async fn converts_a_host_failure() {
        let mut fake = Fake::new("host");
        fake.store_fails = true;
        let files = make(Arc::new(fake));
        let error = |operation: &str| {
            Err(json!({ "_tag": "Converted", "operation": operation, "error": "offline" }))
        };
        assert_eq!(files.files_viewed(&reference()).await, error("filesViewed"));
        assert_eq!(
            files
                .set_files_viewed(&press(json!([])))
                .await
                .map(|()| Value::Null),
            error("setFilesViewed")
        );
    }

    #[tokio::test]
    async fn refuses_a_host_that_does_not_track_viewed_files() {
        for capability in ["none", "host"] {
            let mut fake = Fake::new(capability);
            fake.host_methods = false;
            let files = make(Arc::new(fake));
            let error = |operation: &str| {
                json!({
                    "_tag": "PullRequestOperationError",
                    "operation": operation,
                    "detail": "This host does not track which files a reader has seen.",
                })
            };
            assert_eq!(
                files.files_viewed(&reference()).await,
                Err(error("filesViewed"))
            );
            assert_eq!(
                files.set_files_viewed(&press(json!([]))).await,
                Err(error("setFilesViewed"))
            );
        }
    }
}
