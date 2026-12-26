#![allow(dead_code)]

//! Ported from `apps/server/src/workflows/runReferences.ts`.

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value};
use std::sync::Arc;

/// What a run touched, serde form of the TS `ReferenceInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceInput {
    pub kind: String,
    pub key: String,
    pub address: Value,
    pub title: String,
    pub url: Option<String>,
    pub state: Option<String>,
}

/// Mirror of the contract `IssueRef` subset read by `issueReference`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRef {
    pub project_id: String,
    pub tracker: String,
    pub host: Option<String>,
    pub scope: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueState {
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSeen {
    pub title: String,
    pub url: String,
    pub state: IssueState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestRef {
    pub project_id: String,
    pub host: String,
    pub repository: String,
    pub number: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestSeen {
    pub title: Option<String>,
    pub url: Option<String>,
    pub state: Option<String>,
}

/// The store surface `noteFor` needs: `WorkflowStore.referenceNoted`.
/// Ported as a trait so tests can supply a fake; production passes the real store.
pub trait WorkflowStoreReferenceNoted: Send + Sync {
    fn reference_noted<'a>(
        &'a self,
        run_id: &'a str,
        step: Option<&'a str>,
        reference: &'a ReferenceInput,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// What the step whose code is running touches, with a `note` sink.
/// The TS `Context.Service` becomes an explicit handle passed by the caller.
#[derive(Clone)]
pub struct StepReferences {
    inner: Arc<dyn Fn(ReferenceInput) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl StepReferences {
    pub fn new<F>(note: F) -> Self
    where
        F: Fn(ReferenceInput) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    {
        Self {
            inner: Arc::new(note),
        }
    }

    pub async fn note(&self, reference: ReferenceInput) {
        (self.inner)(reference).await;
    }
}

/// Keep that `runId` touched `reference`, from `step` or, with none, from what started it.
/// Errors are swallowed with a warning, matching `Effect.catchCause`.
pub async fn note_for<S: WorkflowStoreReferenceNoted + ?Sized>(
    store: &S,
    run_id: &str,
    step: Option<&str>,
    reference: ReferenceInput,
) {
    if let Err(cause) = store.reference_noted(run_id, step, &reference).await {
        eprintln!(
            "Could not keep what a workflow run touched runId={} step={} kind={} cause={}",
            run_id,
            step.unwrap_or(""),
            reference.kind,
            cause
        );
    }
}

/// Keep that the running step touched `reference`. Outside a step it does nothing.
pub async fn note_reference(current: Option<&StepReferences>, reference: ReferenceInput) {
    if let Some(current) = current {
        current.note(reference).await;
    }
}

pub fn step_references<S: WorkflowStoreReferenceNoted + Send + Sync + 'static>(
    store: Arc<S>,
    run_id: String,
    step: String,
) -> StepReferences {
    StepReferences::new(move |reference| {
        let (store, run_id, step) = (Arc::clone(&store), run_id.clone(), step.clone());
        async move { note_for(store.as_ref(), &run_id, Some(&step), reference).await }.boxed()
    })
}

/// An issue, with its title and where it stands when the toucher read them.
pub fn issue_reference(r#ref: &IssueRef, seen: Option<&IssueSeen>) -> ReferenceInput {
    let key_value = Value::Array(vec![
        Value::String(r#ref.tracker.clone()),
        Value::String(r#ref.host.clone().unwrap_or_default()),
        Value::String(r#ref.scope.to_lowercase()),
        Value::String(r#ref.key.clone()),
    ]);
    let key = serde_json::to_string(&key_value).unwrap_or_default();

    let mut address = Map::new();
    address.insert(
        "projectId".to_string(),
        Value::String(r#ref.project_id.clone()),
    );
    address.insert("tracker".to_string(), Value::String(r#ref.tracker.clone()));
    if let Some(host) = &r#ref.host {
        address.insert("host".to_string(), Value::String(host.clone()));
    }
    address.insert("scope".to_string(), Value::String(r#ref.scope.clone()));
    address.insert("key".to_string(), Value::String(r#ref.key.clone()));

    ReferenceInput {
        kind: "issue".to_string(),
        key,
        address: Value::Object(address),
        title: seen.map(|s| s.title.clone()).unwrap_or_default(),
        url: seen.map(|s| s.url.clone()),
        state: seen.map(|s| s.state.category.clone()),
    }
}

/// A pull request by its normalized host and repository, so every way of naming it is one.
pub fn pull_request_reference(
    r#ref: &PullRequestRef,
    seen: Option<&PullRequestSeen>,
) -> ReferenceInput {
    let key_value = Value::Array(vec![
        Value::String(r#ref.host.clone()),
        Value::String(r#ref.repository.clone()),
        Value::Number(r#ref.number.into()),
    ]);
    let key = serde_json::to_string(&key_value).unwrap_or_default();

    let mut address = Map::new();
    address.insert(
        "projectId".to_string(),
        Value::String(r#ref.project_id.clone()),
    );
    address.insert("host".to_string(), Value::String(r#ref.host.clone()));
    address.insert(
        "repository".to_string(),
        Value::String(r#ref.repository.clone()),
    );
    address.insert("number".to_string(), Value::Number(r#ref.number.into()));

    ReferenceInput {
        kind: "pullRequest".to_string(),
        key,
        address: Value::Object(address),
        title: seen.and_then(|s| s.title.clone()).unwrap_or_default(),
        url: seen.and_then(|s| s.url.clone()),
        state: seen.and_then(|s| s.state.clone()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingStore {
        calls: Mutex<Vec<(String, Option<String>, ReferenceInput)>>,
        fail: bool,
    }

    impl WorkflowStoreReferenceNoted for RecordingStore {
        fn reference_noted<'a>(
            &'a self,
            run_id: &'a str,
            step: Option<&'a str>,
            reference: &'a ReferenceInput,
        ) -> BoxFuture<'a, Result<(), String>> {
            async move {
                if self.fail {
                    return Err("db down".to_string());
                }
                self.calls.lock().unwrap().push((
                    run_id.to_string(),
                    step.map(|s| s.to_string()),
                    reference.clone(),
                ));
                Ok(())
            }
            .boxed()
        }
    }

    fn sample_reference() -> ReferenceInput {
        ReferenceInput {
            kind: "issue".to_string(),
            key: "k".to_string(),
            address: Value::Null,
            title: "t".to_string(),
            url: None,
            state: None,
        }
    }

    #[tokio::test]
    async fn note_for_records_with_step() {
        let store = RecordingStore::default();
        note_for(&store, "run-1", Some("step-a"), sample_reference()).await;
        let calls = store.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "run-1");
        assert_eq!(calls[0].1.as_deref(), Some("step-a"));
        assert_eq!(calls[0].2.kind, "issue");
    }

    #[tokio::test]
    async fn note_for_records_with_none_step() {
        let store = RecordingStore::default();
        note_for(&store, "run-2", None, sample_reference()).await;
        let calls = store.calls.lock().unwrap();
        assert_eq!(calls[0].1, None);
    }

    #[tokio::test]
    async fn note_for_swallows_store_error() {
        let store = RecordingStore {
            calls: Mutex::new(vec![]),
            fail: true,
        };
        // Must not panic.
        note_for(&store, "run-3", Some("step"), sample_reference()).await;
        assert!(store.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn note_reference_does_nothing_without_current() {
        note_reference(None, sample_reference()).await;
    }

    #[tokio::test]
    async fn note_reference_delegates_when_current_present() {
        let seen: Arc<Mutex<Vec<ReferenceInput>>> = Arc::new(Mutex::new(vec![]));
        let seen2 = seen.clone();
        let current = StepReferences::new(move |reference| {
            seen2.lock().unwrap().push(reference);
            std::future::ready(()).boxed()
        });
        note_reference(Some(&current), sample_reference()).await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].key, "k");
    }

    #[tokio::test]
    async fn step_references_binds_run_and_step() {
        let store = Arc::new(RecordingStore::default());
        let bound = step_references(store.clone(), "run-9".to_string(), "inner".to_string());
        bound.note(sample_reference()).await;
        let calls = store.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "run-9");
        assert_eq!(calls[0].1.as_deref(), Some("inner"));
    }

    #[test]
    fn issue_reference_without_seen() {
        let r#ref = IssueRef {
            project_id: "p1".to_string(),
            tracker: "github".to_string(),
            host: Some("GitHub.com".to_string()),
            scope: "Owner/Repo".to_string(),
            key: "42".to_string(),
        };
        let input = issue_reference(&r#ref, None);
        assert_eq!(input.kind, "issue");
        assert_eq!(input.title, "");
        assert_eq!(input.url, None);
        assert_eq!(input.state, None);
        // key lowercases only scope; host/tracker verbatim.
        assert_eq!(
            input.key,
            "[\"github\",\"GitHub.com\",\"owner/repo\",\"42\"]"
        );
        let addr = input.address.as_object().unwrap();
        assert_eq!(addr.get("host").and_then(Value::as_str), Some("GitHub.com"));
        assert_eq!(
            addr.get("scope").and_then(Value::as_str),
            Some("Owner/Repo")
        );
    }

    #[test]
    fn issue_reference_without_host_uses_empty_key_part_and_omits_host() {
        let r#ref = IssueRef {
            project_id: "p1".to_string(),
            tracker: "linear".to_string(),
            host: None,
            scope: "ENG".to_string(),
            key: "ENG-7".to_string(),
        };
        let seen = IssueSeen {
            title: "Fix it".to_string(),
            url: "https://linear.app/ENG-7".to_string(),
            state: IssueState {
                category: "open".to_string(),
            },
        };
        let input = issue_reference(&r#ref, Some(&seen));
        assert_eq!(input.key, "[\"linear\",\"\",\"eng\",\"ENG-7\"]");
        let addr = input.address.as_object().unwrap();
        assert!(!addr.contains_key("host"));
        assert_eq!(input.title, "Fix it");
        assert_eq!(input.url.as_deref(), Some("https://linear.app/ENG-7"));
        assert_eq!(input.state.as_deref(), Some("open"));
    }

    #[test]
    fn pull_request_reference_without_seen() {
        let r#ref = PullRequestRef {
            project_id: "p1".to_string(),
            host: "github.com".to_string(),
            repository: "owner/repo".to_string(),
            number: 7,
        };
        let input = pull_request_reference(&r#ref, None);
        assert_eq!(input.kind, "pullRequest");
        assert_eq!(input.key, "[\"github.com\",\"owner/repo\",7]");
        assert_eq!(input.title, "");
        assert_eq!(input.url, None);
        assert_eq!(input.state, None);
        let addr = input.address.as_object().unwrap();
        assert_eq!(addr.get("number").and_then(Value::as_u64), Some(7));
    }

    #[test]
    fn pull_request_reference_with_seen() {
        let r#ref = PullRequestRef {
            project_id: "p1".to_string(),
            host: "gitlab.example.com".to_string(),
            repository: "group/proj".to_string(),
            number: 99,
        };
        let seen = PullRequestSeen {
            title: Some("Add feature".to_string()),
            url: Some("https://gitlab.example.com/group/proj/-/merge_requests/99".to_string()),
            state: Some("merged".to_string()),
        };
        let input = pull_request_reference(&r#ref, Some(&seen));
        assert_eq!(input.title, "Add feature");
        assert_eq!(
            input.url.as_deref(),
            Some("https://gitlab.example.com/group/proj/-/merge_requests/99")
        );
        assert_eq!(input.state.as_deref(), Some("merged"));
        assert_eq!(input.key, "[\"gitlab.example.com\",\"group/proj\",99]");
    }
}
