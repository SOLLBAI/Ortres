#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestViewedFiles.ts` (file-revision cache core).

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Map, Value};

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
