#![allow(dead_code, clippy::type_complexity, clippy::result_large_err)]

//! Ported from `packages/source-control-core/src/server/IssueTrackerHost.ts`.
//!
//! The TS file is Effect plumbing: a `Context.Service` (`IssueTrackerHost`) holding
//! `credentials.get` / optional `credentials.getBaseUrl`, a `Context.Reference`
//! (`IssueTrackerAccount`, default `null`) carrying the account the current call is
//! made as, and `asIssueTrackerAccount`, which wraps every `IssueTrackerApi` method
//! so each call runs with that account provided. In Rust the service becomes a
//! struct passed explicitly, the reference becomes a thread-local / task-local
//! cell with the same `None`-means-first-account default, and the wrapper becomes
//! an `Arc`-backed decorator that injects the account before delegating.
//!
//! `IssueTrackerApi` itself lives in `IssueTracker.ts`, which is not in this
//! issue's scope (imported type only, no Rust port yet). So the wrapper here is
//! generic over a minimal `IssueTrackerApi`-shaped trait defined in this file:
//! `kind`, `capabilities`, and the 12 methods - the 4 required
//! (`get_viewer`, `list_issues`, `get_issue`, `get_comments`) plus the 8 optional
//! ones (`get_issue_link`, `create`, `comment`, `update`, `set_state`,
//! `set_reaction`, `list_templates`, `list_candidates`), each returning
//! `Result<_, IssueTrackerError>`. Optional methods return `None` when absent,
//! exactly like the TS `| undefined` fields that `asIssueTrackerAccount` filters
//! out of the wrapped object. See QUESTIONS in the report.

use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `IssueTrackerKind`: trimmed, max 64 chars, `/^[a-z][a-z0-9-]*$/`
/// (`packages/contracts/src/issue.ts`). Kept as a validated newtype string so
/// the wire spelling is preserved byte for byte.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IssueTrackerKind(pub String);

impl IssueTrackerKind {
    pub fn new(value: &str) -> Option<Self> {
        let trimmed = js_trim(value);
        if trimmed.is_empty()
            || trimmed.chars().count() > 64
            || !trimmed.starts_with(|c: char| c.is_ascii_lowercase())
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return None;
        }
        Some(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for IssueTrackerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `IssueTrackerAccountId`: trimmed, max 64 chars, `/^[a-z0-9][a-z0-9-]*$/`
/// (`packages/contracts/src/issue.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IssueTrackerAccountId(pub String);

impl IssueTrackerAccountId {
    pub fn new(value: &str) -> Option<Self> {
        let trimmed = js_trim(value);
        if trimmed.is_empty()
            || trimmed.chars().count() > 64
            || !trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return None;
        }
        Some(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for IssueTrackerAccountId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

/// `IssueTrackerError` (`IssueTracker.ts`): `message` reads
/// `` `${tracker} failed in ${operation}: ${detail}` ``.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueTrackerError {
    pub tracker: IssueTrackerKind,
    pub operation: String,
    pub reason: String,
    pub detail: String,
    pub retry_at: Option<f64>,
    pub cause: Option<String>,
}

impl IssueTrackerError {
    pub fn message(&self) -> String {
        format!(
            "{} failed in {}: {}",
            self.tracker.as_str(),
            self.operation,
            self.detail
        )
    }
}

impl std::fmt::Display for IssueTrackerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for IssueTrackerError {}

/// `IssueCapabilities` (`@ortres/contracts` `issue.ts`): what a tracker can do at all.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCapabilities {
    pub create: bool,
    pub edit: bool,
    pub comment: bool,
    pub labels: bool,
    pub assignees: bool,
    pub reactions: bool,
    pub templates: bool,
    pub linked_pull_requests: bool,
    pub events: bool,
    pub search: bool,
}

/// Placeholder for the service-layer argument types. `IssueTracker.ts` defines them
/// against `@ortres/contracts` types that the generated `ortres-types` crate does
/// not yet expose as named structs (see QUESTIONS); the wrapper only needs to
/// forward them unchanged, so each is an opaque JSON value here.
pub type IssueTarget = Value;
pub type IssueScopeTarget = Value;
pub type TrackerIssueSummary = Value;
pub type TrackerIssuePage = Value;
pub type TrackerIssueDetail = Value;
pub type TrackerIssueLink = Value;
pub type IssueCommentsPage = Value;
pub type IssueCreateResult = Value;
pub type IssueTemplateList = Value;
pub type IssueCandidates = Value;

/// Minimal `IssueTrackerApi` surface (`IssueTracker.ts`), with `Effect` calls
/// becoming `impl Future`s returning `Result<_, IssueTrackerError>`. Optional
/// methods return `Option<Box<dyn Fn...>>`-equivalent `None` via a `has_*`
/// presence flag plus the boxed future - modelled as methods returning
/// `Option<Pin<Box<dyn Future>>>` so a missing method stays missing, exactly
/// like the TS `undefined` fields `asIssueTrackerAccount` filters out.
pub trait IssueTrackerApi: Send + Sync {
    fn kind(&self) -> &IssueTrackerKind;
    fn capabilities(&self) -> &IssueCapabilities;

    fn get_viewer<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, IssueTrackerError>> + Send + 'a>>;
    fn list_issues<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<TrackerIssuePage, IssueTrackerError>> + Send + 'a>,
    >;
    fn get_issue<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<TrackerIssueDetail, IssueTrackerError>> + Send + 'a>,
    >;
    fn get_comments<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<IssueCommentsPage, IssueTrackerError>> + Send + 'a>,
    >;

    fn get_issue_link<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<TrackerIssueLink, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        None
    }
    fn create<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<IssueCreateResult, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        None
    }
    fn comment<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        None
    }
    fn update<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        None
    }
    fn set_state<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        None
    }
    fn set_reaction<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        None
    }
    fn list_templates<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<IssueTemplateList, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        None
    }
    fn list_candidates<'a>(
        &'a self,
        _input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<IssueCandidates, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        None
    }
}

/// What a standalone tracker package may ask of the server it runs in: the
/// credential the user saved in Settings. Git-host trackers never need it.
#[derive(Clone)]
pub struct IssueTrackerHost {
    pub credentials: IssueTrackerHostCredentials,
}

#[derive(Clone)]
pub struct IssueTrackerHostCredentials {
    inner: Arc<
        dyn Fn(
                &IssueTrackerKind,
            ) -> std::pin::Pin<
                Box<dyn Future<Output = Result<Option<String>, IssueTrackerError>> + Send>,
            > + Send
            + Sync,
    >,
    base_url: Option<
        Arc<
            dyn Fn(
                    &IssueTrackerKind,
                ) -> std::pin::Pin<
                    Box<dyn Future<Output = Result<Option<String>, IssueTrackerError>> + Send>,
                > + Send
                + Sync,
        >,
    >,
}

impl IssueTrackerHostCredentials {
    pub fn new<F, Fut>(get: F) -> Self
    where
        F: Fn(&IssueTrackerKind) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<String>, IssueTrackerError>> + Send + 'static,
    {
        Self {
            inner: Arc::new(move |tracker| Box::pin(get(tracker))),
            base_url: None,
        }
    }

    /// Read fresh on each call, so a credential saved in Settings applies without a restart.
    pub async fn get(
        &self,
        tracker: &IssueTrackerKind,
    ) -> Result<Option<String>, IssueTrackerError> {
        (self.inner)(tracker).await
    }

    /// Stored instance base URL for self-hosted standalone trackers, scoped to the active account.
    pub async fn get_base_url(
        &self,
        tracker: &IssueTrackerKind,
    ) -> Result<Option<String>, IssueTrackerError> {
        match &self.base_url {
            Some(f) => f(tracker).await,
            None => Ok(None),
        }
    }

    pub fn with_base_url<F, Fut>(mut self, get_base_url: F) -> Self
    where
        F: Fn(&IssueTrackerKind) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<String>, IssueTrackerError>> + Send + 'static,
    {
        self.base_url = Some(Arc::new(move |tracker| Box::pin(get_base_url(tracker))));
        self
    }
}

thread_local! {
    /// `IssueTrackerAccount` (`Context.Reference` default `null`): the account a
    /// standalone tracker call is made as; `None` (the default) is the tracker's
    /// first account. A tracker never reads it: `credentials.get` does.
    static CURRENT_ACCOUNT: RefCell<Option<IssueTrackerAccountId>> = const { RefCell::new(None) };
}

/// The account the current call is made as (`IssueTrackerAccount` default `null`).
pub fn current_issue_tracker_account() -> Option<IssueTrackerAccountId> {
    CURRENT_ACCOUNT.with(|cell| cell.borrow().clone())
}

/// Run `f` with `account` as the current `IssueTrackerAccount`, restoring the
/// previous value afterwards (the `Effect.provideService` the TS wrapper applies
/// around every call).
pub fn with_issue_tracker_account<R>(
    account: Option<IssueTrackerAccountId>,
    f: impl FnOnce() -> R,
) -> R {
    let previous = CURRENT_ACCOUNT.with(|cell| cell.borrow().clone());
    CURRENT_ACCOUNT.with(|cell| *cell.borrow_mut() = account);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CURRENT_ACCOUNT.with(|cell| *cell.borrow_mut() = previous);
    match result {
        Ok(v) => v,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// The tracker with every call made as one account, so no call site can forget to name it.
/// With `account_id == None` the api is returned unwrapped, exactly as in TS.
pub fn as_issue_tracker_account(
    api: Arc<dyn IssueTrackerApi>,
    account_id: Option<IssueTrackerAccountId>,
) -> Arc<dyn IssueTrackerApi> {
    match account_id {
        None => api,
        Some(account_id) => Arc::new(AccountWrappedApi {
            inner: api,
            account_id: Some(account_id),
        }),
    }
}

struct AccountWrappedApi {
    inner: Arc<dyn IssueTrackerApi>,
    account_id: Option<IssueTrackerAccountId>,
}

impl AccountWrappedApi {
    fn with_account<'a, Fut>(
        &'a self,
        fut: Fut,
    ) -> std::pin::Pin<Box<dyn Future<Output = Fut::Output> + Send + 'a>>
    where
        Fut: Future + Send + 'a,
        Fut::Output: Send + 'a,
    {
        let account = self.account_id.clone();
        Box::pin(async move {
            let previous =
                CURRENT_ACCOUNT.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), account));
            let result = fut.await;
            CURRENT_ACCOUNT.with(|cell| *cell.borrow_mut() = previous);
            result
        })
    }
}

impl IssueTrackerApi for AccountWrappedApi {
    fn kind(&self) -> &IssueTrackerKind {
        self.inner.kind()
    }

    fn capabilities(&self) -> &IssueCapabilities {
        self.inner.capabilities()
    }

    fn get_viewer<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, IssueTrackerError>> + Send + 'a>>
    {
        let inner_fut = self.inner.get_viewer(input);
        self.with_account(inner_fut)
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<TrackerIssuePage, IssueTrackerError>> + Send + 'a>,
    > {
        let inner_fut = self.inner.list_issues(input);
        self.with_account(inner_fut)
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<TrackerIssueDetail, IssueTrackerError>> + Send + 'a>,
    > {
        let inner_fut = self.inner.get_issue(input);
        self.with_account(inner_fut)
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a Value,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<IssueCommentsPage, IssueTrackerError>> + Send + 'a>,
    > {
        let inner_fut = self.inner.get_comments(input);
        self.with_account(inner_fut)
    }

    fn get_issue_link<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<TrackerIssueLink, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        self.inner
            .get_issue_link(input)
            .map(|fut| self.with_account(fut))
    }

    fn create<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<IssueCreateResult, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        self.inner.create(input).map(|fut| self.with_account(fut))
    }

    fn comment<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        self.inner.comment(input).map(|fut| self.with_account(fut))
    }

    fn update<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        self.inner.update(input).map(|fut| self.with_account(fut))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        self.inner
            .set_state(input)
            .map(|fut| self.with_account(fut))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<std::pin::Pin<Box<dyn Future<Output = Result<(), IssueTrackerError>> + Send + 'a>>>
    {
        self.inner
            .set_reaction(input)
            .map(|fut| self.with_account(fut))
    }

    fn list_templates<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<IssueTemplateList, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        self.inner
            .list_templates(input)
            .map(|fut| self.with_account(fut))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a Value,
    ) -> Option<
        std::pin::Pin<
            Box<dyn Future<Output = Result<IssueCandidates, IssueTrackerError>> + Send + 'a>,
        >,
    > {
        self.inner
            .list_candidates(input)
            .map(|fut| self.with_account(fut))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::sync::Arc;

    /// Records the account seen on each call and the input it arrived with.
    #[derive(Debug, Clone)]
    struct Recorder {
        seen: Arc<std::sync::Mutex<Vec<(String, Option<IssueTrackerAccountId>, Value)>>>,
    }

    impl Recorder {
        fn record(&self, op: &str, input: &Value) {
            self.seen.lock().unwrap().push((
                op.to_string(),
                current_issue_tracker_account(),
                input.clone(),
            ));
        }
    }

    struct FakeApi {
        recorder: Recorder,
        with_optionals: bool,
    }

    impl IssueTrackerApi for FakeApi {
        fn kind(&self) -> &IssueTrackerKind {
            static KIND: std::sync::OnceLock<IssueTrackerKind> = std::sync::OnceLock::new();
            KIND.get_or_init(|| IssueTrackerKind("linear".to_string()))
        }

        fn capabilities(&self) -> &IssueCapabilities {
            static CAPS: std::sync::OnceLock<IssueCapabilities> = std::sync::OnceLock::new();
            CAPS.get_or_init(|| IssueCapabilities {
                create: true,
                edit: true,
                comment: true,
                labels: true,
                assignees: true,
                reactions: true,
                templates: true,
                linked_pull_requests: true,
                events: true,
                search: true,
            })
        }

        fn get_viewer<'a>(
            &'a self,
            input: &'a Value,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, IssueTrackerError>> + Send + 'a>>
        {
            let recorder = self.recorder.clone();
            let input = input.clone();
            Box::pin(async move {
                recorder.record("getViewer", &input);
                Ok("alice".to_string())
            })
        }

        fn list_issues<'a>(
            &'a self,
            input: &'a Value,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<TrackerIssuePage, IssueTrackerError>> + Send + 'a>,
        > {
            let recorder = self.recorder.clone();
            let input = input.clone();
            Box::pin(async move {
                recorder.record("listIssues", &input);
                Ok(json!({ "items": [] }))
            })
        }

        fn get_issue<'a>(
            &'a self,
            input: &'a Value,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<TrackerIssueDetail, IssueTrackerError>> + Send + 'a>,
        > {
            let recorder = self.recorder.clone();
            let input = input.clone();
            Box::pin(async move {
                recorder.record("getIssue", &input);
                Ok(json!({ "id": "1" }))
            })
        }

        fn get_comments<'a>(
            &'a self,
            input: &'a Value,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<IssueCommentsPage, IssueTrackerError>> + Send + 'a>,
        > {
            let recorder = self.recorder.clone();
            let input = input.clone();
            Box::pin(async move {
                recorder.record("getComments", &input);
                Ok(json!({ "items": [] }))
            })
        }

        fn create<'a>(
            &'a self,
            input: &'a Value,
        ) -> Option<
            std::pin::Pin<
                Box<dyn Future<Output = Result<IssueCreateResult, IssueTrackerError>> + Send + 'a>,
            >,
        > {
            if !self.with_optionals {
                return None;
            }
            let recorder = self.recorder.clone();
            let input = input.clone();
            Some(Box::pin(async move {
                recorder.record("create", &input);
                Ok(json!({ "id": "2" }))
            }))
        }

        fn get_issue_link<'a>(
            &'a self,
            input: &'a Value,
        ) -> Option<
            std::pin::Pin<
                Box<dyn Future<Output = Result<TrackerIssueLink, IssueTrackerError>> + Send + 'a>,
            >,
        > {
            if !self.with_optionals {
                return None;
            }
            let recorder = self.recorder.clone();
            let input = input.clone();
            Some(Box::pin(async move {
                recorder.record("getIssueLink", &input);
                Ok(json!({ "title": "t", "url": "u", "displayKey": "ENG-1" }))
            }))
        }
    }

    fn fake(
        with_optionals: bool,
    ) -> (
        Arc<dyn IssueTrackerApi>,
        Arc<std::sync::Mutex<Vec<(String, Option<IssueTrackerAccountId>, Value)>>>,
    ) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let api: Arc<dyn IssueTrackerApi> = Arc::new(FakeApi {
            recorder: Recorder { seen: seen.clone() },
            with_optionals,
        });
        (api, seen)
    }

    #[test]
    fn kind_and_account_id_validation_copies_contract_patterns() {
        assert_eq!(
            IssueTrackerKind::new("linear").map(|k| k.as_str().to_string()),
            Some("linear".to_string())
        );
        assert_eq!(IssueTrackerKind::new("Linear"), None);
        assert_eq!(IssueTrackerKind::new("1linear"), None);
        assert_eq!(IssueTrackerKind::new(""), None);
        assert_eq!(IssueTrackerKind::new(&"a".repeat(65)), None);
        assert_eq!(
            IssueTrackerAccountId::new("acct-1").map(|a| a.as_str().to_string()),
            Some("acct-1".to_string())
        );
        assert_eq!(IssueTrackerAccountId::new("Acct"), None);
        assert_eq!(IssueTrackerAccountId::new("-acct"), None);
        assert_eq!(IssueTrackerAccountId::new(&"a".repeat(65)), None);
    }

    #[tokio::test]
    async fn as_issue_tracker_account_null_returns_api_unchanged() {
        let (api, seen) = fake(true);
        let wrapped = as_issue_tracker_account(api.clone(), None);
        let out = wrapped
            .get_viewer(&json!({ "cwd": "/repo", "host": "linear.app" }))
            .await;
        assert_eq!(out.unwrap(), "alice");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "getViewer");
        assert_eq!(seen[0].1, None);
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[tokio::test]
    async fn as_issue_tracker_account_injects_account_into_every_call() {
        let (api, seen) = fake(true);
        let account = IssueTrackerAccountId::new("work").unwrap();
        let wrapped = as_issue_tracker_account(api, Some(account.clone()));

        wrapped
            .get_viewer(&json!({ "cwd": "/repo", "host": "linear.app" }))
            .await
            .unwrap();
        wrapped
            .list_issues(&json!({ "cwd": "/repo" }))
            .await
            .unwrap();
        wrapped.get_issue(&json!({ "key": "ENG-1" })).await.unwrap();
        wrapped
            .get_comments(&json!({ "key": "ENG-1", "cursor": "c" }))
            .await
            .unwrap();
        wrapped
            .create(&json!({ "title": "t" }))
            .unwrap()
            .await
            .unwrap();
        wrapped
            .get_issue_link(&json!({ "key": "ENG-1" }))
            .unwrap()
            .await
            .unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 6);
        for (op, acct, _) in seen.iter() {
            assert_eq!(*acct, Some(account.clone()), "op {}", op);
        }
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[tokio::test]
    async fn as_issue_tracker_account_omits_missing_optional_methods() {
        let (api, seen) = fake(false);
        let wrapped =
            as_issue_tracker_account(api, Some(IssueTrackerAccountId::new("work").unwrap()));
        assert!(wrapped.create(&json!({})).is_none());
        assert!(wrapped.get_issue_link(&json!({})).is_none());
        assert!(wrapped.comment(&json!({})).is_none());
        assert!(wrapped.update(&json!({})).is_none());
        assert!(wrapped.set_state(&json!({})).is_none());
        assert!(wrapped.set_reaction(&json!({})).is_none());
        assert!(wrapped.list_templates(&json!({})).is_none());
        assert!(wrapped.list_candidates(&json!({})).is_none());
        assert!(seen.lock().unwrap().is_empty());
        // Required methods still delegate with the account provided.
        let viewer = wrapped.get_viewer(&json!(null)).await.unwrap();
        assert_eq!(viewer, "alice");
    }

    #[tokio::test]
    async fn credentials_get_is_fresh_and_get_base_url_defaults_to_none() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = calls.clone();
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(move |_tracker| {
                let calls = calls2.clone();
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(Some(format!("token-{}", n)))
                }
            }),
        };
        let tracker = IssueTrackerKind::new("linear").unwrap();
        assert_eq!(
            host.credentials.get(&tracker).await.unwrap().as_deref(),
            Some("token-1")
        );
        assert_eq!(
            host.credentials.get(&tracker).await.unwrap().as_deref(),
            Some("token-2")
        );
        assert_eq!(host.credentials.get_base_url(&tracker).await.unwrap(), None);
    }

    #[tokio::test]
    async fn credentials_get_base_url_reads_stored_base_url() {
        let host = IssueTrackerHost {
            credentials: IssueTrackerHostCredentials::new(|_| async {
                Ok(Some("secret".to_string()))
            })
            .with_base_url(|tracker: &IssueTrackerKind| {
                let owned = tracker.as_str().to_string();
                async move {
                    assert_eq!(owned, "linear");
                    Ok(Some("https://linear.example.com".to_string()))
                }
            }),
        };
        let tracker = IssueTrackerKind::new("linear").unwrap();
        assert_eq!(
            host.credentials
                .get_base_url(&tracker)
                .await
                .unwrap()
                .as_deref(),
            Some("https://linear.example.com")
        );
        assert_eq!(
            host.credentials.get(&tracker).await.unwrap().as_deref(),
            Some("secret")
        );
    }

    #[test]
    fn with_issue_tracker_account_restores_previous_value() {
        let outer = IssueTrackerAccountId::new("outer").unwrap();
        let inner = IssueTrackerAccountId::new("inner").unwrap();
        let after = with_issue_tracker_account(Some(outer), || {
            assert_eq!(
                current_issue_tracker_account().map(|a| a.as_str().to_string()),
                Some("outer".to_string())
            );
            with_issue_tracker_account(Some(inner), || {
                assert_eq!(
                    current_issue_tracker_account().map(|a| a.as_str().to_string()),
                    Some("inner".to_string())
                );
            });
            assert_eq!(
                current_issue_tracker_account().map(|a| a.as_str().to_string()),
                Some("outer".to_string())
            );
            current_issue_tracker_account()
        });
        assert_eq!(
            after.map(|a| a.as_str().to_string()),
            Some("outer".to_string())
        );
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[test]
    fn issue_tracker_error_message_format() {
        let err = IssueTrackerError {
            tracker: IssueTrackerKind::new("linear").unwrap(),
            operation: "listIssues".to_string(),
            reason: "failed".to_string(),
            detail: "boom".to_string(),
            retry_at: None,
            cause: None,
        };
        assert_eq!(err.message(), "linear failed in listIssues: boom");
        assert_eq!(
            IssueCapabilities::default(),
            IssueCapabilities {
                create: false,
                edit: false,
                comment: false,
                labels: false,
                assignees: false,
                reactions: false,
                templates: false,
                linked_pull_requests: false,
                events: false,
                search: false,
            }
        );
    }
}
