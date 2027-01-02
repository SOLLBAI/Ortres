#![allow(dead_code, clippy::type_complexity, clippy::result_large_err)]

//! Ported from `packages/source-control-core/src/server/IssueTrackerHost.ts`.
//!
//! The TS file is Effect plumbing: a `Context.Service` (`IssueTrackerHost`) holding
//! `credentials.get` / optional `credentials.getBaseUrl`, a `Context.Reference`
//! (`IssueTrackerAccount`, default `null`) carrying the account the current call is
//! made as, and `asIssueTrackerAccount`, which wraps every `IssueTrackerApi` method
//! so each call runs with that account provided. In Rust the service becomes a
//! struct passed explicitly, the reference becomes a thread-local cell with the
//! same `None`-means-first-account default, and the wrapper becomes an `Arc`-backed
//! decorator that injects the account before delegating.
//!
//! `IssueTrackerApi` and the contract shapes it exchanges live in
//! [`crate::server_issue_tracker`]; this module re-exports them and keeps only the
//! host plumbing.

use std::future::Future;
use std::sync::Arc;

#[allow(unused_imports)]
pub use crate::server_issue_tracker::{
    BoxFuture, IssueActor, IssueAssigneeCandidate, IssueCandidates, IssueCapabilities,
    IssueComment, IssueCommentQuery, IssueCommentsPage, IssueCommentsQuery, IssueCreateQuery,
    IssueCreateResult, IssueEvent, IssueEventKind, IssueEventReference, IssueEventReferenceKind,
    IssueExternalTemplate, IssueInvolvement, IssueInvolvementFilter, IssueLabel,
    IssueLabelCandidate, IssueLinkedPullRequest, IssueListQuery, IssueListSort, IssueListState,
    IssueReaction, IssueReactionContent, IssueReactionQuery, IssueScopeTarget, IssueSetStateQuery,
    IssueState, IssueStateCategory, IssueTarget, IssueTemplate, IssueTemplateList,
    IssueTrackerAccountId, IssueTrackerApi, IssueTrackerError, IssueTrackerErrorReason,
    IssueTrackerKind, IssueTrackerProbeResult, IssueTrackerScope, IssueUpdateQuery,
    IssueViewerPermissions, ParsedIssueUrl, PullRequestState, StandaloneIssueTrackerApi,
    StandaloneIssueTrackerCredential, StandaloneIssueTrackerDescriptor, TrackerIssueDetail,
    TrackerIssueLink, TrackerIssuePage, TrackerIssueSummary, is_standalone_issue_tracker,
};

/// What a standalone tracker package may ask of the server it runs in: the
/// credential the user saved in Settings. Git-host trackers never need it.
#[derive(Clone)]
pub struct IssueTrackerHost {
    pub credentials: IssueTrackerHostCredentials,
}

#[derive(Clone)]
pub struct IssueTrackerHostCredentials {
    inner: Arc<
        dyn Fn(&IssueTrackerKind) -> BoxFuture<'static, Result<Option<String>, IssueTrackerError>>
            + Send
            + Sync,
    >,
    base_url: Option<
        Arc<
            dyn Fn(
                    &IssueTrackerKind,
                ) -> BoxFuture<'static, Result<Option<String>, IssueTrackerError>>
                + Send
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

tokio::task_local! {
    /// `IssueTrackerAccount` (`Context.Reference` default `null`): the account a
    /// standalone tracker call is made as; `None` (the default) is the tracker's
    /// first account. A tracker never reads it: `credentials.get` does.
    static CURRENT_ACCOUNT: Option<IssueTrackerAccountId>;
}

/// The account the current call is made as (`IssueTrackerAccount` default `null`).
pub fn current_issue_tracker_account() -> Option<IssueTrackerAccountId> {
    CURRENT_ACCOUNT.try_with(Clone::clone).ok().flatten()
}

/// Run `f` with `account` as the current `IssueTrackerAccount`, restoring the
/// previous value afterwards (the `Effect.provideService` the TS wrapper applies
/// around every call).
pub fn with_issue_tracker_account<R>(
    account: Option<IssueTrackerAccountId>,
    f: impl FnOnce() -> R,
) -> R {
    CURRENT_ACCOUNT.sync_scope(account, f)
}

/// Run `work` with `account` as the current `IssueTrackerAccount`.
pub async fn scoped_issue_tracker_account<F: Future>(
    account: Option<IssueTrackerAccountId>,
    work: F,
) -> F::Output {
    CURRENT_ACCOUNT.scope(account, work).await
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
            account_id,
        }),
    }
}

struct AccountWrappedApi {
    inner: Arc<dyn IssueTrackerApi>,
    account_id: IssueTrackerAccountId,
}

impl AccountWrappedApi {
    fn with_account<'a, Fut>(&'a self, fut: Fut) -> BoxFuture<'a, Fut::Output>
    where
        Fut: Future + Send + 'a,
        Fut::Output: Send + 'a,
    {
        let account = Some(self.account_id.clone());
        Box::pin(CURRENT_ACCOUNT.scope(account, fut))
    }
}

impl IssueTrackerApi for AccountWrappedApi {
    fn kind(&self) -> &IssueTrackerKind {
        self.inner.kind()
    }

    fn capabilities(&self) -> &IssueCapabilities {
        self.inner.capabilities()
    }

    fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
        self.inner.standalone()
    }

    fn get_viewer<'a>(
        &'a self,
        cwd: &'a str,
        host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
        let inner_fut = self.inner.get_viewer(cwd, host);
        self.with_account(inner_fut)
    }

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
        let inner_fut = self.inner.list_issues(input);
        self.with_account(inner_fut)
    }

    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
        let inner_fut = self.inner.get_issue(input);
        self.with_account(inner_fut)
    }

    fn get_issue_link<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> Option<BoxFuture<'a, Result<TrackerIssueLink, IssueTrackerError>>> {
        let inner_fut = self.inner.get_issue_link(input)?;
        Some(self.with_account(inner_fut))
    }

    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
        let inner_fut = self.inner.get_comments(input);
        self.with_account(inner_fut)
    }

    fn create<'a>(
        &'a self,
        input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        let inner_fut = self.inner.create(input)?;
        Some(self.with_account(inner_fut))
    }

    fn comment<'a>(
        &'a self,
        input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        let inner_fut = self.inner.comment(input)?;
        Some(self.with_account(inner_fut))
    }

    fn update<'a>(
        &'a self,
        input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        let inner_fut = self.inner.update(input)?;
        Some(self.with_account(inner_fut))
    }

    fn set_state<'a>(
        &'a self,
        input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        let inner_fut = self.inner.set_state(input)?;
        Some(self.with_account(inner_fut))
    }

    fn set_reaction<'a>(
        &'a self,
        input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        let inner_fut = self.inner.set_reaction(input)?;
        Some(self.with_account(inner_fut))
    }

    fn list_templates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueTemplateList, IssueTrackerError>>> {
        let inner_fut = self.inner.list_templates(input)?;
        Some(self.with_account(inner_fut))
    }

    fn list_candidates<'a>(
        &'a self,
        input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueCandidates, IssueTrackerError>>> {
        let inner_fut = self.inner.list_candidates(input)?;
        Some(self.with_account(inner_fut))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq)]
    enum Op {
        GetViewer,
        ListIssues,
        GetIssue,
        GetComments,
        Create,
        GetIssueLink,
    }

    type Seen = Arc<Mutex<Vec<(Op, Option<IssueTrackerAccountId>, String)>>>;

    /// Records the account seen on each call and the issue key or host it arrived with.
    #[derive(Debug, Clone)]
    struct Recorder {
        seen: Seen,
    }

    impl Recorder {
        fn record(&self, op: Op, key: &str) {
            self.seen
                .lock()
                .unwrap()
                .push((op, current_issue_tracker_account(), key.to_owned()));
        }
    }

    struct FakeApi {
        recorder: Recorder,
        with_optionals: bool,
    }

    impl FakeApi {
        fn kind() -> &'static IssueTrackerKind {
            static KIND: std::sync::OnceLock<IssueTrackerKind> = std::sync::OnceLock::new();
            KIND.get_or_init(|| IssueTrackerKind::new("linear").unwrap())
        }

        fn capabilities() -> &'static IssueCapabilities {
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
    }

    impl IssueTrackerApi for FakeApi {
        fn kind(&self) -> &IssueTrackerKind {
            Self::kind()
        }

        fn capabilities(&self) -> &IssueCapabilities {
            Self::capabilities()
        }

        fn get_viewer<'a>(
            &'a self,
            _cwd: &'a str,
            host: &'a str,
        ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
            let recorder = self.recorder.clone();
            let host = host.to_owned();
            Box::pin(async move {
                recorder.record(Op::GetViewer, &host);
                Ok("alice".to_owned())
            })
        }

        fn list_issues<'a>(
            &'a self,
            input: &'a IssueListQuery,
        ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
            let recorder = self.recorder.clone();
            let key = input.target.scope.clone();
            Box::pin(async move {
                recorder.record(Op::ListIssues, &key);
                Ok(TrackerIssuePage {
                    items: Vec::new(),
                    next_cursor: None,
                })
            })
        }

        fn get_issue<'a>(
            &'a self,
            input: &'a IssueTarget,
        ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
            let recorder = self.recorder.clone();
            let key = input.key.clone();
            Box::pin(async move {
                recorder.record(Op::GetIssue, &key);
                Err(test_error("getIssue"))
            })
        }

        fn get_comments<'a>(
            &'a self,
            input: &'a IssueCommentsQuery,
        ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
            let recorder = self.recorder.clone();
            let key = input.target.key.clone();
            Box::pin(async move {
                recorder.record(Op::GetComments, &key);
                Ok(IssueCommentsPage {
                    comments: Vec::new(),
                    next_cursor: None,
                })
            })
        }

        fn create<'a>(
            &'a self,
            input: &'a IssueCreateQuery,
        ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
            if !self.with_optionals {
                return None;
            }
            let recorder = self.recorder.clone();
            let key = input.target.scope.clone();
            Some(Box::pin(async move {
                recorder.record(Op::Create, &key);
                Ok(IssueCreateResult {
                    key: "2".to_owned(),
                    display_key: "ENG-2".to_owned(),
                    url: "https://linear.app/issue/ENG-2".to_owned(),
                })
            }))
        }

        fn get_issue_link<'a>(
            &'a self,
            input: &'a IssueTarget,
        ) -> Option<BoxFuture<'a, Result<TrackerIssueLink, IssueTrackerError>>> {
            if !self.with_optionals {
                return None;
            }
            let recorder = self.recorder.clone();
            let key = input.key.clone();
            Some(Box::pin(async move {
                recorder.record(Op::GetIssueLink, &key);
                Ok(TrackerIssueLink {
                    title: "t".to_owned(),
                    url: "u".to_owned(),
                    display_key: "ENG-1".to_owned(),
                })
            }))
        }
    }

    fn test_error(operation: &str) -> IssueTrackerError {
        IssueTrackerError {
            tracker: IssueTrackerKind::new("linear").unwrap(),
            operation: operation.to_owned(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "boom".to_owned(),
            retry_at: None,
            cause: None,
        }
    }

    fn fake(with_optionals: bool) -> (Arc<dyn IssueTrackerApi>, Seen) {
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let api: Arc<dyn IssueTrackerApi> = Arc::new(FakeApi {
            recorder: Recorder { seen: seen.clone() },
            with_optionals,
        });
        (api, seen)
    }

    fn scope_target() -> IssueScopeTarget {
        IssueScopeTarget {
            cwd: "/repo".to_owned(),
            host: "linear.app".to_owned(),
            scope: "ENG".to_owned(),
        }
    }

    fn target(key: &str) -> IssueTarget {
        IssueTarget {
            cwd: "/repo".to_owned(),
            host: "linear.app".to_owned(),
            scope: "ENG".to_owned(),
            key: key.to_owned(),
        }
    }

    fn list_query() -> IssueListQuery {
        IssueListQuery {
            target: scope_target(),
            involvement: IssueInvolvementFilter::All,
            state: IssueListState::Open,
            limit: 20,
            query: None,
            labels: None,
            assignee: None,
            sort: IssueListSort::Updated,
            cursor: None,
            refresh: None,
        }
    }

    fn create_query() -> IssueCreateQuery {
        IssueCreateQuery {
            target: scope_target(),
            title: "t".to_owned(),
            body: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
        }
    }

    #[test]
    fn kind_and_account_id_validation_copies_contract_patterns() {
        assert_eq!(
            IssueTrackerKind::new("linear").map(|k| k.as_str().to_owned()),
            Some("linear".to_owned())
        );
        assert_eq!(IssueTrackerKind::new("Linear"), None);
        assert_eq!(IssueTrackerKind::new("1linear"), None);
        assert_eq!(IssueTrackerKind::new(""), None);
        assert_eq!(IssueTrackerKind::new(&"a".repeat(65)), None);
        assert_eq!(
            IssueTrackerAccountId::new("acct-1").map(|a| a.as_str().to_owned()),
            Some("acct-1".to_owned())
        );
        assert_eq!(IssueTrackerAccountId::new("Acct"), None);
        assert_eq!(IssueTrackerAccountId::new("-acct"), None);
        assert_eq!(IssueTrackerAccountId::new(&"a".repeat(65)), None);
    }

    #[tokio::test]
    async fn as_issue_tracker_account_null_returns_api_unchanged() {
        let (api, seen) = fake(true);
        let wrapped = as_issue_tracker_account(api.clone(), None);
        let out = wrapped.get_viewer("/repo", "linear.app").await;
        assert_eq!(out.unwrap(), "alice");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0], (Op::GetViewer, None, "linear.app".to_owned()));
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[tokio::test]
    async fn as_issue_tracker_account_injects_account_into_every_call() {
        let (api, seen) = fake(true);
        let account = IssueTrackerAccountId::new("work").unwrap();
        let wrapped = as_issue_tracker_account(api, Some(account.clone()));

        wrapped.get_viewer("/repo", "linear.app").await.unwrap();
        wrapped.list_issues(&list_query()).await.unwrap();
        assert!(wrapped.get_issue(&target("ENG-1")).await.is_err());
        wrapped
            .get_comments(&IssueCommentsQuery {
                target: target("ENG-1"),
                cursor: "c".to_owned(),
            })
            .await
            .unwrap();
        wrapped.create(&create_query()).unwrap().await.unwrap();
        wrapped
            .get_issue_link(&target("ENG-1"))
            .unwrap()
            .await
            .unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 6);
        for (op, acct, _) in seen.iter() {
            assert_eq!(*acct, Some(account.clone()), "op {:?}", op);
        }
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[tokio::test]
    async fn as_issue_tracker_account_omits_missing_optional_methods() {
        let (api, seen) = fake(false);
        let wrapped =
            as_issue_tracker_account(api, Some(IssueTrackerAccountId::new("work").unwrap()));
        assert!(wrapped.create(&create_query()).is_none());
        assert!(wrapped.get_issue_link(&target("ENG-1")).is_none());
        assert!(
            wrapped
                .comment(&IssueCommentQuery {
                    target: target("ENG-1"),
                    body: "b".to_owned(),
                })
                .is_none()
        );
        assert!(
            wrapped
                .update(&IssueUpdateQuery {
                    target: target("ENG-1"),
                    title: Some("t".to_owned()),
                    body: None,
                    labels: None,
                    assignees: None,
                    held_assignees: None,
                })
                .is_none()
        );
        assert!(
            wrapped
                .set_state(&IssueSetStateQuery {
                    target: target("ENG-1"),
                    state: "Done".to_owned(),
                })
                .is_none()
        );
        assert!(
            wrapped
                .set_reaction(&IssueReactionQuery {
                    target: target("ENG-1"),
                    subject_id: None,
                    content: IssueReactionContent::Heart,
                    reacted: true,
                })
                .is_none()
        );
        assert!(wrapped.list_templates(&scope_target()).is_none());
        assert!(wrapped.list_candidates(&scope_target()).is_none());
        assert!(seen.lock().unwrap().is_empty());
        // Required methods still delegate with the account provided.
        let viewer = wrapped.get_viewer("/repo", "linear.app").await.unwrap();
        assert_eq!(viewer, "alice");
        assert_eq!(
            seen.lock().unwrap()[0].1,
            Some(IssueTrackerAccountId::new("work").unwrap())
        );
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
                Ok(Some("secret".to_owned()))
            })
            .with_base_url(|tracker: &IssueTrackerKind| {
                let owned = tracker.as_str().to_owned();
                async move {
                    assert_eq!(owned, "linear");
                    Ok(Some("https://linear.example.com".to_owned()))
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

    #[tokio::test]
    async fn calls_that_take_turns_keep_their_own_account() {
        let (api, _) = fake(true);
        let wrapped = |name: &str| AccountWrappedApi {
            inner: api.clone(),
            account_id: IssueTrackerAccountId::new(name).unwrap(),
        };
        let read = || async {
            tokio::task::yield_now().await;
            current_issue_tracker_account().map(|a| a.as_str().to_owned())
        };
        let (one, two) = (wrapped("first"), wrapped("second"));
        let (first, second) = tokio::join!(one.with_account(read()), two.with_account(read()));
        assert_eq!(first.as_deref(), Some("first"));
        assert_eq!(second.as_deref(), Some("second"));
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[test]
    fn with_issue_tracker_account_restores_previous_value() {
        let outer = IssueTrackerAccountId::new("outer").unwrap();
        let inner = IssueTrackerAccountId::new("inner").unwrap();
        let after = with_issue_tracker_account(Some(outer), || {
            assert_eq!(
                current_issue_tracker_account().map(|a| a.as_str().to_owned()),
                Some("outer".to_owned())
            );
            with_issue_tracker_account(Some(inner), || {
                assert_eq!(
                    current_issue_tracker_account().map(|a| a.as_str().to_owned()),
                    Some("inner".to_owned())
                );
            });
            assert_eq!(
                current_issue_tracker_account().map(|a| a.as_str().to_owned()),
                Some("outer".to_owned())
            );
            current_issue_tracker_account()
        });
        assert_eq!(
            after.map(|a| a.as_str().to_owned()),
            Some("outer".to_owned())
        );
        assert_eq!(current_issue_tracker_account(), None);
    }

    #[test]
    fn issue_tracker_error_message_format() {
        let err = IssueTrackerError {
            tracker: IssueTrackerKind::new("linear").unwrap(),
            operation: "listIssues".to_owned(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "boom".to_owned(),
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
