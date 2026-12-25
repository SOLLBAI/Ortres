#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::result_large_err
)]

//! The fakes of `PullRequestService.test.ts`, with `fakePullRequestProvider` from
//! `packages/source-control-testing/src/fakeSourceControlDriver.ts`.

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_store::errors::PullRequestFilesViewedRepositoryError;
use ortres_store::pull_request_files_viewed::{
    PullRequestFilesViewedPage, PullRequestFilesViewedRepository, PullRequestFilesViewedScope,
    SetPullRequestFilesViewedInput,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::super::effect_cache::lock;
use super::super::filter_options_limit::{ResolveContext, SourceControlProviders};
use super::super::provider_api::{
    ProviderAnswer, ProviderMethod, PullRequestProviderApi, VerifiedCredential,
};
use super::super::refresh_after_turn::SummaryOptions;
use super::{
    FilesViewedStore, ProjectShells, PullRequestService, PullRequestServiceDependencies, make,
};
use crate::forge::source_control_core::server_source_control_rate_limit::make_with_clock;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_github::server_git_hub_repository_resolution::is_ssh_remote_url;
use crate::pull_request::pull_request_provider_registry::PullRequestProviderRegistry;
use crate::pull_request::pull_request_read_cache::{MemoryKeyValueStore, PullRequestReadCache};
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    UnavailableRequirement, VerifiedCredentialIdentity,
};
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlProviderError, SourceControlProviderInfo,
};

/// A value a fake and its test both hold.
pub struct Held<T>(Arc<Mutex<T>>);

impl<T> Clone for Held<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T: Clone> Held<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(value)))
    }

    pub fn get(&self) -> T {
        lock(&self.0).clone()
    }

    pub fn set(&self, value: T) {
        *lock(&self.0) = value;
    }
}

impl<T: Clone> Held<Vec<T>> {
    pub fn list() -> Self {
        Self::new(Vec::new())
    }

    pub fn push(&self, value: T) {
        lock(&self.0).push(value);
    }
}

impl Held<i64> {
    pub fn count() -> Self {
        Self::new(0)
    }

    /// Adds one and answers the new count.
    pub fn add(&self) -> i64 {
        let mut held = lock(&self.0);
        *held += 1;
        *held
    }
}

/// A `Deferred<void>`.
#[derive(Clone)]
pub struct Gate(Arc<watch::Sender<bool>>);

impl Gate {
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    pub fn is_open(&self) -> bool {
        *self.0.borrow()
    }

    pub async fn wait(&self) {
        let mut opened = self.0.subscribe();
        opened.wait_for(|open| *open).await.expect("gate");
    }
}

/// `TestClock`: time moves only when the test moves it.
#[derive(Clone)]
pub struct TestClock(Arc<watch::Sender<i64>>);

/// Lets every task that is ready run.
pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

impl TestClock {
    pub fn now(&self) -> i64 {
        *self.0.borrow()
    }

    pub async fn set(&self, millis: i64) {
        self.0.send_replace(millis);
        settle().await;
    }

    /// Moves in steps, so a repeating sleep fires as often as it would have.
    pub async fn advance(&self, millis: i64) {
        settle().await;
        let end = self.now() + millis;
        while self.now() < end {
            self.set((self.now() + 60_000).min(end)).await;
        }
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let deadline = self.now() + i64::try_from(duration.as_millis()).expect("duration");
        let mut time = self.0.subscribe();
        Box::pin(async move {
            if time.wait_for(|now| *now >= deadline).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

pub fn millis(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>()
        .expect("timestamp")
        .as_millisecond()
}

type Handler = Arc<dyn Fn(Value) -> ProviderAnswer + Send + Sync>;
type Verify = Arc<
    dyn Fn(Value) -> BoxFuture<'static, Result<VerifiedCredential, PullRequestProviderError>>
        + Send
        + Sync,
>;

pub fn provider_error(
    provider: &str,
    operation: &str,
    reason: &str,
    detail: &str,
) -> PullRequestProviderError {
    PullRequestProviderError {
        provider: provider.to_owned(),
        operation: operation.to_owned(),
        reason: reason.to_owned(),
        detail: detail.to_owned(),
        retry_at: None,
        access_hint: None,
        cause: None,
    }
}

pub fn unusable(provider: &str, reason: &str) -> PullRequestProviderError {
    let detail = format!("{provider} is not usable.");
    provider_error(provider, "getViewer", reason, &detail)
}

pub fn request_failed() -> PullRequestProviderError {
    provider_error("github", "listChangeRequests", "failed", "HTTP 404")
}

pub fn full_review() -> Value {
    json!({
        "inlineComment": true,
        "reply": true,
        "resolve": true,
        "verdicts": ["comment", "approve", "request-changes"],
    })
}

pub fn full_reviewers() -> Value {
    json!({ "request": true, "listCandidates": true })
}

/// A viewer who may do `actions` and everything else.
pub fn permissions(actions: &[&str]) -> Value {
    json!({
        "actions": actions,
        "comment": true,
        "resolve": true,
        "verdicts": ["comment", "approve", "request-changes"],
        "requestReviewers": true,
    })
}

/// `fakePullRequestProvider`.
#[derive(Clone)]
pub struct Fake {
    kind: String,
    capabilities: Value,
    /// The capabilities while the flag is set.
    switched: Option<(Held<bool>, Value)>,
    handlers: HashMap<ProviderMethod, Handler>,
    pub rewrites_merge_messages: bool,
    pub requirement: Option<UnavailableRequirement>,
    pub keyed_by_canonical_key: bool,
    pub reads_public_host: bool,
    pub batches: bool,
    pub serves: Option<fn(&str) -> bool>,
    verify: Option<Verify>,
    pub forgotten: Held<Vec<Option<Value>>>,
    pub on_forget: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
}

pub fn fake(kind: &str) -> Fake {
    let every = ["merge", "ready", "draft", "close", "reopen"];
    let mut provider = Fake {
        kind: kind.to_owned(),
        capabilities: json!({
            "diff": true,
            "comment": true,
            "actions": every,
            "mergeMethods": ["merge"],
            "search": true,
            "reactions": true,
            "review": full_review(),
            "reviewers": full_reviewers(),
            "edit": { "changeRequest": true, "comment": true },
            "withheldFileDiff": true,
        }),
        switched: None,
        handlers: HashMap::new(),
        rewrites_merge_messages: false,
        requirement: None,
        keyed_by_canonical_key: false,
        reads_public_host: false,
        batches: false,
        serves: None,
        verify: None,
        forgotten: Held::list(),
        on_forget: None,
    };
    for method in [
        ProviderMethod::GetChangeRequest,
        ProviderMethod::GetChangeRequestActivity,
        ProviderMethod::GetDiff,
    ] {
        provider = provider.says(method, move |_| panic!("unused {}", method.name()));
    }
    for method in [
        ProviderMethod::RunAction,
        ProviderMethod::UpdateChangeRequest,
        ProviderMethod::Comment,
        ProviderMethod::UpdateComment,
        ProviderMethod::SubmitReview,
        ProviderMethod::ReplyToThread,
        ProviderMethod::SetThreadResolution,
        ProviderMethod::SetReaction,
        ProviderMethod::SetReviewerRequest,
    ] {
        provider = provider.answers(method, Value::Null);
    }
    provider
        .answers(ProviderMethod::GetViewer, json!("bilal"))
        .answers(ProviderMethod::GetViewerPermissions, permissions(&every))
        .answers(ProviderMethod::ListChangeRequests, page(&[], false, true))
        .answers(
            ProviderMethod::ListReviewerCandidates,
            json!({ "candidates": [], "truncated": false }),
        )
}

impl Fake {
    pub fn runs<F, Fut>(mut self, method: ProviderMethod, handler: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value, PullRequestProviderError>> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |input| Box::pin(handler(input)));
        self.handlers.insert(method, handler);
        self
    }

    pub fn tries(
        self,
        method: ProviderMethod,
        handler: impl Fn(&Value) -> Result<Value, PullRequestProviderError> + Send + Sync + 'static,
    ) -> Self {
        let handler = Arc::new(handler);
        self.runs(method, move |input| {
            let handler = Arc::clone(&handler);
            async move { handler(&input) }
        })
    }

    pub fn says(
        self,
        method: ProviderMethod,
        handler: impl Fn(&Value) -> Value + Send + Sync + 'static,
    ) -> Self {
        self.tries(method, move |input| Ok(handler(input)))
    }

    pub fn answers(self, method: ProviderMethod, answer: Value) -> Self {
        self.says(method, move |_| answer.clone())
    }

    pub fn fails(self, method: ProviderMethod, error: PullRequestProviderError) -> Self {
        self.tries(method, move |_| Err(error.clone()))
    }

    /// Replaces the named capabilities; a null one is dropped.
    pub fn capable(mut self, changes: Value) -> Self {
        for (key, value) in changes.as_object().expect("capabilities") {
            if value.is_null() {
                self.capabilities.as_object_mut().unwrap().remove(key);
            } else {
                self.capabilities[key] = value.clone();
            }
        }
        self
    }

    pub fn capable_while(mut self, flag: &Held<bool>, changes: Value) -> Self {
        let switched = self.clone().capable(changes).capabilities;
        self.switched = Some((flag.clone(), switched));
        self
    }

    pub fn verifies(
        mut self,
        verify: impl Fn() -> Result<VerifiedCredentialIdentity, PullRequestProviderError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.verify = Some(Arc::new(move |_| {
            let verified = verify().map(|identity| VerifiedCredential {
                credential_scope: identity.credential_fingerprint.clone(),
                identity,
                context: None,
            });
            Box::pin(std::future::ready(verified))
        }));
        self
    }
}

pub fn identity(account_id: &str, viewer: &str, fingerprint: &str) -> VerifiedCredentialIdentity {
    VerifiedCredentialIdentity {
        account_id: account_id.to_owned(),
        viewer: viewer.to_owned(),
        credential_fingerprint: fingerprint.to_owned(),
    }
}

impl PullRequestProviderApi for Fake {
    fn kind(&self) -> &str {
        &self.kind
    }

    fn capabilities(&self) -> &Value {
        match &self.switched {
            Some((flag, switched)) if flag.get() => switched,
            _ => &self.capabilities,
        }
    }

    fn rewrites_merge_messages(&self) -> bool {
        self.rewrites_merge_messages
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        self.requirement.clone()
    }

    fn keys_repositories(&self) -> bool {
        self.keyed_by_canonical_key
    }

    fn repository_key(&self, canonical_key: &str) -> Option<String> {
        self.keyed_by_canonical_key
            .then(|| canonical_key.to_owned())
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        self.reads_public_host
    }

    fn batches_reads(&self) -> bool {
        self.batches
    }

    fn serves_host(&self, host: &str) -> bool {
        self.serves.is_none_or(|serves| serves(host))
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        self.handlers.contains_key(&method)
    }

    fn call(&self, method: ProviderMethod, input: Value) -> ProviderAnswer {
        self.handlers
            .get(&method)
            .unwrap_or_else(|| panic!("{} is not defined", method.name()))(input)
    }

    fn forget_change_request_reads(&self, scope: Option<Value>) -> BoxFuture<'static, ()> {
        self.forgotten.push(scope);
        match &self.on_forget {
            Some(forget) => forget(),
            None => Box::pin(std::future::ready(())),
        }
    }

    fn change_request_events(&self, _input: Value) -> Option<BoxStream<'static, ()>> {
        None
    }

    fn verifies_credentials(&self) -> bool {
        self.verify.is_some()
    }

    fn verify_credential(
        &self,
        input: Value,
    ) -> BoxFuture<'static, Result<VerifiedCredential, PullRequestProviderError>> {
        self.verify.as_ref().expect("withVerifiedCredential")(input)
    }
}

pub fn page(items: &[Value], truncated: bool, continues: bool) -> Value {
    json!({ "items": items, "truncated": truncated, "continues": continues })
}

/// `project`, with the optional fields of its input.
pub struct Project<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub root: &'a str,
    pub repository: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub host: Option<&'a str>,
    pub remote_url: Option<&'a str>,
}

pub fn project(input: Project) -> Value {
    let host = input.host.unwrap_or(if input.provider == Some("gitlab") {
        "gitlab.com"
    } else {
        "github.com"
    });
    let mut shell = json!({
        "id": input.id,
        "title": input.title,
        "workspaceRoot": input.root,
        "defaultModelSelection": null,
        "scripts": [],
        "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": "2026-07-01T00:00:00Z",
    });
    if let Some(repository) = input.repository {
        let remote_url = input
            .remote_url
            .map_or_else(|| format!("https://{host}/{repository}.git"), str::to_owned);
        shell["repositoryIdentity"] = json!({
            "canonicalKey": format!("{host}/{repository}"),
            "locator": { "source": "git-remote", "remoteName": "origin", "remoteUrl": remote_url },
            "provider": input.provider.unwrap_or("github"),
            "displayName": repository,
        });
    }
    shell
}

/// A checkout of a github.com repository.
pub fn github(id: &str, title: &str, root: &str, repository: &str) -> Value {
    hosted(id, title, root, repository, "github", "github.com")
}

pub fn hosted(
    id: &str,
    title: &str,
    root: &str,
    repository: &str,
    provider: &str,
    host: &str,
) -> Value {
    project(Project {
        id,
        title,
        root,
        repository: Some(repository),
        provider: Some(provider),
        host: Some(host),
        remote_url: None,
    })
}

pub fn web() -> Value {
    github("p1", "web", "/w", "acme/web")
}

/// The reference most tests read.
pub fn web_ref() -> Value {
    json!({ "projectId": "p1", "repository": "acme/web", "number": 1 })
}

/// `{ ...base, ...changes }`.
pub fn with(base: &Value, changes: Value) -> Value {
    let mut merged = base.clone();
    for (key, value) in changes.as_object().expect("an object") {
        merged[key] = value.clone();
    }
    merged
}

pub fn change_request(number: i64, updated_at: &str) -> Value {
    json!({
        "number": number,
        "title": format!("Change request {number}"),
        "url": format!("https://host/pull/{number}"),
        "author": { "login": "octocat", "name": null, "avatarUrl": null },
        "headBranch": format!("feat/{number}"),
        "baseBranch": "main",
        "state": "open",
        "isDraft": false,
        "mergeability": "mergeable",
        "additions": 1,
        "deletions": 0,
        "createdAt": "2026-07-01T00:00:00Z",
        "updatedAt": updated_at,
        "reviewRequestLogins": [],
        "labels": [],
    })
}

pub fn hosted_change_request(body: &str) -> Value {
    with(
        &change_request(1, "2026-07-02T00:00:00Z"),
        json!({
            "body": body,
            "changedFiles": 2,
            "mergedAt": null,
            "closedAt": null,
            "reviewers": [],
            "checks": [],
            "mergeCapabilities": { "merge": true, "squash": true, "rebase": true },
            "viewerPermissions": permissions(&["merge"]),
        }),
    )
}

pub fn empty_activity() -> Value {
    json!({
        "comments": [],
        "commentCount": 0,
        "commentsTruncated": false,
        "reviewThreads": [],
        "commits": [],
    })
}

/// `list.map((item) => item[key])`.
pub fn pluck(list: &Value, key: &str) -> Vec<Value> {
    let items = list.as_array().expect("an array");
    items.iter().map(|item| item[key].clone()).collect()
}

/// `list.map((item) => ({ …keys }))`; a field the item lacks is null.
pub fn pick(list: &Value, keys: &[&str]) -> Value {
    let items = list.as_array().expect("an array");
    let rows: Vec<Value> = items
        .iter()
        .map(|item| Value::Array(keys.iter().map(|key| item[*key].clone()).collect()))
        .collect();
    Value::Array(rows)
}

struct Shells {
    projects: Held<Vec<Value>>,
    reads: Held<i64>,
}

impl ProjectShells for Shells {
    fn list_shells(
        &self,
        project_ids: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
        self.reads.add();
        let wanted: Option<HashSet<String>> = project_ids.map(|ids| ids.into_iter().collect());
        let shells = self
            .projects
            .get()
            .into_iter()
            .filter(|project| {
                wanted
                    .as_ref()
                    .is_none_or(|wanted| wanted.contains(project["id"].as_str().unwrap()))
            })
            .collect();
        Box::pin(std::future::ready(Ok(shells)))
    }

    fn get_shell(&self, project_id: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
        self.reads.add();
        let shell = self
            .projects
            .get()
            .into_iter()
            .find(|project| project["id"] == json!(project_id));
        Box::pin(std::future::ready(Ok(shell)))
    }
}

type ResolveHandle =
    Arc<dyn Fn(&str, &SourceControlProviderContext) -> SourceControlProviderContext + Send + Sync>;

/// `SourceControlProviderRegistry`, where Forgejo is `sshAliasHost`.
struct Providers(ResolveHandle);

impl SourceControlProviders for Providers {
    fn resolves_remote_web_host(&self, kind: &str) -> BoxFuture<'static, bool> {
        Box::pin(std::future::ready(kind == "forgejo"))
    }

    fn resolve_remote_web_host(
        &self,
        kind: &str,
        cwd: &str,
        context: SourceControlProviderContext,
        resolve_context: ResolveContext,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        if kind != "forgejo" || !is_ssh_remote_url(&context.remote_url) {
            return Box::pin(std::future::ready(Ok(None)));
        }
        let unknown = SourceControlProviderContext {
            provider: SourceControlProviderInfo {
                kind: "unknown".to_owned(),
                name: String::new(),
                base_url: String::new(),
            },
            ..context
        };
        let resolved = resolve_context(cwd, &unknown);
        Box::pin(async move {
            Ok(resolved
                .await?
                .filter(|resolved| resolved.provider.kind != "unknown")
                .map(|resolved| {
                    let url = reqwest::Url::parse(&resolved.provider.base_url).expect("base url");
                    let host = url.host_str().expect("host");
                    match url.port() {
                        Some(port) => format!("{host}:{port}"),
                        None => host.to_owned(),
                    }
                }))
        })
    }

    fn resolve_handle(
        &self,
        cwd: &str,
        context: &SourceControlProviderContext,
    ) -> BoxFuture<'static, Result<Option<SourceControlProviderContext>, SourceControlProviderError>>
    {
        Box::pin(std::future::ready(Ok(Some((self.0)(cwd, context)))))
    }
}

/// `context` as a provider that recognised its remote answers it.
pub fn refined(
    context: &SourceControlProviderContext,
    kind: &str,
    base_url: Option<&str>,
) -> SourceControlProviderContext {
    let mut context = context.clone();
    context.provider.kind = kind.to_owned();
    if let Some(base_url) = base_url {
        context.provider.base_url = base_url.to_owned();
    }
    context
}

struct Marks(Mutex<Connection>);

impl FilesViewedStore for Marks {
    fn list(
        &self,
        scope: PullRequestFilesViewedScope,
    ) -> BoxFuture<'static, Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError>>
    {
        let page = PullRequestFilesViewedRepository::new(&lock(&self.0)).list(&scope);
        Box::pin(std::future::ready(page))
    }

    fn set(
        &self,
        input: SetPullRequestFilesViewedInput,
    ) -> BoxFuture<'static, Result<(), PullRequestFilesViewedRepositoryError>> {
        let written = PullRequestFilesViewedRepository::new(&lock(&self.0)).set(&input);
        Box::pin(std::future::ready(written))
    }
}

/// `makeService`.
pub struct Setup {
    settings: Value,
    projects: Held<Vec<Value>>,
    providers: Vec<Fake>,
    resolve_handle: ResolveHandle,
    resolve_identity: Value,
    project_reads: Held<i64>,
}

pub struct Harness {
    service: PullRequestService,
    pub clock: TestClock,
}

impl Deref for Harness {
    type Target = PullRequestService;

    fn deref(&self) -> &PullRequestService {
        &self.service
    }
}

pub fn setup(
    projects: impl IntoIterator<Item = Value>,
    providers: impl IntoIterator<Item = Fake>,
) -> Setup {
    Setup {
        settings: json!({}),
        projects: Held::new(projects.into_iter().collect()),
        providers: providers.into_iter().collect(),
        resolve_handle: Arc::new(|_, _| panic!("Unexpected provider refinement")),
        resolve_identity: Value::Null,
        project_reads: Held::count(),
    }
}

impl Setup {
    pub fn settings(mut self, settings: Value) -> Self {
        self.settings = settings;
        self
    }

    pub fn resolve_handle(
        mut self,
        resolve: impl Fn(&str, &SourceControlProviderContext) -> SourceControlProviderContext
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.resolve_handle = Arc::new(resolve);
        self
    }

    pub fn resolve_identity(mut self, identity: Value) -> Self {
        self.resolve_identity = identity;
        self
    }

    /// The projects, for a test that adds one later.
    pub fn projects(&self) -> Held<Vec<Value>> {
        self.projects.clone()
    }

    pub fn count_project_reads(mut self, reads: &Held<i64>) -> Self {
        self.project_reads = reads.clone();
        self
    }

    pub fn build(self) -> Harness {
        let clock = TestClock(Arc::new(watch::Sender::new(0)));
        let time = |clock: &TestClock| {
            let clock = clock.clone();
            move || clock.now()
        };
        let connection = Connection::open_in_memory().expect("open db");
        connection
            .execute_batch(
                "CREATE TABLE pull_request_files_viewed (
                    provider TEXT NOT NULL,
                    host TEXT NOT NULL,
                    repository TEXT NOT NULL,
                    number INTEGER NOT NULL,
                    viewer TEXT NOT NULL,
                    path TEXT NOT NULL,
                    revision TEXT,
                    viewed_at TEXT NOT NULL,
                    PRIMARY KEY (provider, host, repository, number, viewer, path)
                );",
            )
            .expect("schema");
        let providers = self
            .providers
            .into_iter()
            .map(|provider| {
                let api: Arc<dyn PullRequestProviderApi> = Arc::new(provider);
                (api.kind().to_owned(), api)
            })
            .collect();
        let settings = self.settings.as_object().cloned().expect("settings");
        let identity = Some(self.resolve_identity).filter(|identity| !identity.is_null());
        let sleeper = clock.clone();
        let service = make(PullRequestServiceDependencies {
            registry: PullRequestProviderRegistry::from_providers(providers),
            definitions: Arc::new(built_in_source_control_definitions().expect("definitions")),
            get_settings: Arc::new(move || Box::pin(std::future::ready(Ok(settings.clone())))),
            projects: Arc::new(Shells {
                projects: self.projects,
                reads: self.project_reads,
            }),
            resolve_repository_identity: Arc::new(move |_| {
                Box::pin(std::future::ready(identity.clone()))
            }),
            source_control_providers: Arc::new(Providers(self.resolve_handle)),
            rate_limits: Arc::new(make_with_clock(Box::new(time(&clock)))),
            files_viewed_store: Arc::new(Marks(Mutex::new(connection))),
            read_cache: Arc::new(PullRequestReadCache::with_clock(
                Arc::new(MemoryKeyValueStore::default()),
                Arc::new(time(&clock)),
            )),
            clock: Arc::new(time(&clock)),
            sleep: Arc::new(move |duration| sleeper.sleep(duration)),
        });
        Harness { service, clock }
    }
}

pub const OPERATION_ERROR: &str = "PullRequestOperationError";
pub const UNAVAILABLE_ERROR: &str = "PullRequestUnavailableError";

/// The `_tag` of the error a read failed with.
pub fn tag<T>(answer: Result<T, Value>) -> String {
    let error = answer.err().expect("the read should fail");
    error["_tag"].as_str().expect("_tag").to_owned()
}

pub fn detail<T>(answer: Result<T, Value>) -> String {
    let error = answer.err().expect("the read should fail");
    error["detail"].as_str().expect("detail").to_owned()
}

/// `{ recoverTransientFailure: false }`.
pub fn strict() -> SummaryOptions {
    SummaryOptions {
        recover_transient_failure: false,
        bypass_cache: false,
    }
}
