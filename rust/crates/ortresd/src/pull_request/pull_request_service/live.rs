#![allow(dead_code)]

//! The `pull_requests` methods ortresd answers, over the server's own GitHub clients and, without a
//! Node, over the other forges of `forge_adapters`.
//!
//! What the registry holds is what is read here: a project of another forge is not a supported one,
//! and goes back to Node. Beside a Node that is GitHub alone.
//!
//! Node still runs every other pull request method and keeps their caches, so each request first
//! asks Node whether a write of its own has made ortresd's held reads old, and a write made here
//! is reported back to it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use futures::{FutureExt, TryFutureExt};
use ortres_protocol::Failure;
use ortres_store::errors::{PersistenceSqlError, PullRequestFilesViewedRepositoryError};
use ortres_store::pull_request_files_viewed::{
    PullRequestFilesViewedPage, PullRequestFilesViewedRepository, PullRequestFilesViewedScope,
    SetPullRequestFilesViewedInput,
};
use serde_json::{Value, json};

use super::effect_cache::lock;
use super::filter_options_limit::{ResolveContext, SourceControlProviders};
use super::forge_adapters;
use super::github_api::GitHubApi;
use super::live_listings::{self, Listed};
use super::live_writes;
use super::provider_api::PullRequestProviderApi;
use super::pull_request_merge_event::{
    FilesViewedStore, ProjectShells, PullRequestService, PullRequestServiceDependencies, make,
};
use super::pull_request_rpc::{PullRequestRpc, decode_diff, decode_payload};
use super::verdict_labels::{SupportedProject, wire_error};
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::GitHubGraphQlClient;
use crate::forge::source_control_github::server_git_hub_pull_request_provider::GitHubPullRequestProvider;
use crate::forge::source_control_github::server_github_stack_actions::{
    Clock, StackActionServices, make_runner,
};
use crate::methods::hand_back;
use crate::node_calls::NodeCalls;
use crate::project::repository_identity::RepositoryIdentityResolver;
use crate::pull_request::pull_request_provider_registry::PullRequestProviderRegistry;
use crate::pull_request::pull_request_read_cache::{MemoryKeyValueStore, PullRequestReadCache};
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlProviderError,
};
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;
use crate::source_control::source_control_services::SourceControlServices;
use ortres_forge::server_git_hub_pull_request_api::{
    GitHubPullRequestApi, GitHubPullRequestApiServices,
};

pub mod background;
pub mod guides;
pub mod refreshes;
pub mod tools;

use refreshes::{REFRESHES, Refreshes};

/// The mounted methods, each with its scope. A method joins them with a line here and, where it
/// asks a host something new, an arm in the host's adapter.
pub const METHODS: [(&str, &str); 30] = [
    ("pullRequests.activity", "orchestration:read"),
    ("pullRequests.changeBreakdown", "orchestration:read"),
    ("pullRequests.checks", "orchestration:read"),
    ("pullRequests.comment", "source-control:write"),
    ("pullRequests.detail", "orchestration:read"),
    ("pullRequests.diffFileContents", "orchestration:read"),
    ("pullRequests.filesViewed", "orchestration:read"),
    ("pullRequests.filterOptions", "orchestration:read"),
    ("pullRequests.invalidate", "orchestration:read"),
    ("pullRequests.labelCandidates", "orchestration:read"),
    ("pullRequests.list", "orchestration:read"),
    ("pullRequests.listStats", "orchestration:read"),
    ("pullRequests.preview", "orchestration:read"),
    ("pullRequests.replyToThread", "source-control:write"),
    ("pullRequests.reportState", "orchestration:read"),
    ("pullRequests.requestReviewers", "source-control:write"),
    ("pullRequests.reviewerCandidates", "orchestration:read"),
    ("pullRequests.routing", "orchestration:read"),
    ("pullRequests.routingIdentity", "orchestration:read"),
    ("pullRequests.runAction", "source-control:write"),
    ("pullRequests.setFilesViewed", "source-control:write"),
    ("pullRequests.setLabels", "source-control:write"),
    ("pullRequests.setReaction", "source-control:write"),
    ("pullRequests.setThreadResolution", "source-control:write"),
    ("pullRequests.stack", "orchestration:read"),
    ("pullRequests.submitReview", "source-control:write"),
    ("pullRequests.summary", "orchestration:read"),
    ("pullRequests.threadComments", "orchestration:read"),
    ("pullRequests.update", "source-control:write"),
    ("pullRequests.updateComment", "source-control:write"),
];

/// Those of [`METHODS`] that write to the host, which Node is told of.
const WRITES: [&str; 11] = [
    "pullRequests.comment",
    "pullRequests.replyToThread",
    "pullRequests.requestReviewers",
    "pullRequests.runAction",
    "pullRequests.setFilesViewed",
    "pullRequests.setLabels",
    "pullRequests.setReaction",
    "pullRequests.setThreadResolution",
    "pullRequests.submitReview",
    "pullRequests.update",
    "pullRequests.updateComment",
];

pub(super) const NODE_TIMEOUT: Duration = Duration::from_secs(10);

struct Shells {
    database_path: String,
}

impl Shells {
    fn read(
        &self,
        project_ids: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
        let path = self.database_path.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                let connection = read_only(&path).ok()?;
                crate::project_shells::list_shells(&connection, project_ids.as_deref())
            })
            .await
            .ok()
            .flatten()
            .ok_or_else(
                || json!({ "name": "Error", "message": "The project shells could not be read." }),
            )
        }
        .boxed()
    }
}

impl ProjectShells for Shells {
    fn list_shells(
        &self,
        project_ids: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
        self.read(project_ids)
    }

    fn get_shell(&self, project_id: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
        self.read(Some(vec![project_id]))
            .map_ok(|shells| shells.into_iter().next())
            .boxed()
    }
}

fn read_only(path: &str) -> rusqlite::Result<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

type StoreAnswer<T> = Result<T, PullRequestFilesViewedRepositoryError>;

fn store_error(operation: &str, detail: &str) -> PullRequestFilesViewedRepositoryError {
    Box::new(PersistenceSqlError {
        operation: operation.to_owned(),
        detail: Some(detail.to_owned()),
        correlation: None,
        cause: None,
    })
}

/// Marks for hosts that keep none themselves, which GitHub does. Beside a Node the other hosts'
/// pull requests are Node's, so there Node is the only writer.
struct ViewedMarks {
    database_path: String,
    node: Arc<NodeCalls>,
}

impl ViewedMarks {
    fn write(path: &str, input: &SetPullRequestFilesViewedInput) -> StoreAnswer<()> {
        let write =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = rusqlite::Connection::open_with_flags(path, write)
            .and_then(|connection| {
                ortres_db::prepare_writer(&connection)?;
                Ok(connection)
            })
            .map_err(|error| store_error("setPullRequestFilesViewed", &error.to_string()))?;
        PullRequestFilesViewedRepository::new(&connection).set(input)
    }
}

impl FilesViewedStore for ViewedMarks {
    fn list(
        &self,
        scope: PullRequestFilesViewedScope,
    ) -> BoxFuture<'static, Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError>>
    {
        const OPERATION: &str = "PullRequestFilesViewedRepository.list";
        let path = self.database_path.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                let connection =
                    read_only(&path).map_err(|error| store_error(OPERATION, &error.to_string()))?;
                PullRequestFilesViewedRepository::new(&connection).list(&scope)
            })
            .await
            .unwrap_or_else(|_| Err(store_error(OPERATION, "The read did not finish.")))
        }
        .boxed()
    }

    fn set(&self, input: SetPullRequestFilesViewedInput) -> BoxFuture<'static, StoreAnswer<()>> {
        const OPERATION: &str = "PullRequestFilesViewedRepository.set";
        if !self.node.answers_here() {
            let error = store_error(OPERATION, "Only the Node server writes this table.");
            return std::future::ready(Err(error)).boxed();
        }
        let path = self.database_path.clone();
        async move {
            tokio::task::spawn_blocking(move || Self::write(&path, &input))
                .await
                .unwrap_or_else(|_| Err(store_error(OPERATION, "The write did not finish.")))
        }
        .boxed()
    }
}

struct Providers(Arc<SourceControlProviderRegistry>);

impl SourceControlProviders for Providers {
    fn resolves_remote_web_host(&self, kind: &str) -> BoxFuture<'static, bool> {
        // The providers of `server.ts` that define it.
        std::future::ready(matches!(kind, "github" | "forgejo")).boxed()
    }

    fn resolve_remote_web_host(
        &self,
        kind: &str,
        cwd: &str,
        context: SourceControlProviderContext,
        resolve_context: ResolveContext,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        self.0
            .get(kind)
            .resolve_remote_web_host(cwd.to_owned(), context, resolve_context)
    }

    fn resolve_handle(
        &self,
        cwd: &str,
        context: &SourceControlProviderContext,
    ) -> BoxFuture<'static, Result<Option<SourceControlProviderContext>, SourceControlProviderError>>
    {
        let registry = Arc::clone(&self.0);
        let (cwd, context) = (cwd.to_owned(), context.clone());
        async move { Ok(registry.resolve_handle(&cwd, Some(context)).await?.context) }.boxed()
    }
}

/// What Node last said of one pull request: its epochs of the reads, of the files seen, and of
/// everything at once.
#[derive(Default)]
pub(super) struct Seen {
    pulls: HashMap<String, (Value, Value)>,
    everything: Value,
    pub(super) listings: Value,
    pub(super) listed: HashMap<String, Listed>,
}

pub struct PullRequestLive {
    pub(super) rpc: PullRequestRpc,
    services: Arc<SourceControlServices>,
    pub(super) node: Arc<NodeCalls>,
    pub(super) seen: Mutex<Seen>,
    refreshes: &'static Refreshes,
}

fn pull_requests(
    services: &Arc<SourceControlServices>,
    node: &Arc<NodeCalls>,
    database_path: &str,
) -> Result<PullRequestService, String> {
    let github = &services.github;
    let client = Arc::new(GitHubGraphQlClient::layer(
        Arc::clone(&github.http_client),
        Arc::clone(&github.policy),
    ));
    let app_access = Arc::new(GitHubAppAccess::make(
        Arc::clone(&github.rest),
        Arc::clone(&github.app_sign_in),
    ));
    let host = Arc::clone(&services.host);
    let run_git_hub_stack_action = make_runner(StackActionServices {
        api: Arc::clone(&github.rest),
        client: Arc::clone(&client),
        app_access: Arc::clone(&app_access),
        process: Arc::new(move |input| {
            let host = Arc::clone(&host);
            Box::pin(async move { host.run(input).await })
        }),
        clock: Clock::system(),
    });
    let api = Arc::new(GitHubPullRequestApi::make(GitHubPullRequestApiServices {
        api: Arc::clone(&github.rest),
        app_access,
        client,
        http_client: Arc::clone(&github.http_client),
        run_git_hub_stack_action,
    }));
    let github: Arc<dyn PullRequestProviderApi> =
        Arc::new(GitHubApi::new(GitHubPullRequestProvider::make(api))?);
    let mut providers = vec![("github".to_owned(), github)];
    if node.answers_here() {
        providers.extend(forge_adapters::adapters(
            &services.drivers,
            &services.gitcafe_pull_requests,
            &services.host,
        )?);
    }
    let settings = Arc::clone(services);
    let identities: Arc<RepositoryIdentityResolver> = Arc::clone(&services.repository_identities);
    Ok(make(PullRequestServiceDependencies {
        registry: PullRequestProviderRegistry::from_providers(providers),
        definitions: Arc::clone(&services.definitions),
        get_settings: Arc::new(move || {
            let answer = settings
                .settings()
                .and_then(|settings| settings.as_object().cloned())
                .ok_or_else(|| json!({ "_tag": "ServerSettingsError", "operation": "read-file" }));
            std::future::ready(answer).boxed()
        }),
        projects: Arc::new(Shells {
            database_path: database_path.to_owned(),
        }),
        resolve_repository_identity: Arc::new(move |root| {
            let identities = Arc::clone(&identities);
            async move {
                let identity = identities.resolve(&root, false).await?;
                serde_json::to_value(identity).ok()
            }
            .boxed()
        }),
        source_control_providers: Arc::new(Providers(Arc::clone(&services.providers))),
        rate_limits: Arc::clone(&services.limits),
        files_viewed_store: Arc::new(ViewedMarks {
            database_path: database_path.to_owned(),
            node: Arc::clone(node),
        }),
        // Not Node's folder: each server holds its revisions in memory and would undo the other's.
        read_cache: Arc::new(PullRequestReadCache::new(Arc::new(
            MemoryKeyValueStore::default(),
        ))),
        clock: Arc::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| {
                    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
                })
        }),
        sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
    }))
}

impl PullRequestLive {
    /// Nothing is asked of any host here. Runs inside the async runtime.
    pub fn new(
        services: Arc<SourceControlServices>,
        node: Arc<NodeCalls>,
        database_path: &str,
    ) -> Result<Self, String> {
        let rpc = PullRequestRpc {
            pull_requests: pull_requests(&services, &node, database_path)?,
            review_guides: None,
            // Node asks for it on the report of an action, once its own reads are gone.
            sync: None,
        };
        Ok(Self::over(rpc, services, node))
    }

    fn over(
        rpc: PullRequestRpc,
        services: Arc<SourceControlServices>,
        node: Arc<NodeCalls>,
    ) -> Self {
        live_listings::tell_of_details(&rpc.pull_requests, &node);
        let live = Self {
            rpc,
            services,
            node,
            seen: Mutex::default(),
            refreshes: &REFRESHES,
        };
        live.forward_state_changes();
        live
    }

    pub fn service(&self) -> PullRequestService {
        self.rpc.pull_requests.clone()
    }

    /// `servesProject`.
    pub async fn serves_project(&self, project_id: &str) -> bool {
        self.rpc.pull_requests.serves_project(project_id).await
    }

    /// `refreshAfterTurn`. `pushed` when Git just pushed for the project.
    pub async fn refresh_after_turn(&self, project_id: &str, pushed: bool) {
        let refresh = self
            .rpc
            .pull_requests
            .refresh_after_turn(project_id, pushed);
        refresh.boxed().await;
    }

    /// `canonicalRef`; `None` when no project serves the reference.
    pub async fn canonical(&self, reference: &Value) -> Option<Value> {
        let read = self.rpc.pull_requests.canonical_ref(reference).boxed();
        read.await.ok()
    }

    /// Answers one of [`METHODS`]; the caller has checked the scope. Everything that hands the
    /// request back to Node happens before the host is asked anything.
    pub async fn call(self: Arc<Self>, method: &str, payload: Value) -> Result<Value, Failure> {
        self.services.require_settings_for(method, &payload)?;
        let input = decode_payload(method, &payload).ok_or_else(hand_back)?;
        if method == "pullRequests.invalidate" {
            return Box::pin(self.invalidate(&input)).await;
        }
        if live_listings::spans_projects(method) {
            return Box::pin(self.call_across(method, &input, payload)).await;
        }
        let target = input.get("reference").unwrap_or(&input);
        let project = self.served_project(target).await?;
        let reference = live_listings::reference_in(&project, &target["number"]);
        self.catch_up(&reference).await?;
        if !WRITES.contains(&method) {
            return self.rpc.call(method, payload).await;
        }
        let method = method.to_owned();
        let live = Arc::clone(&self);
        // A client that goes away must not leave the write unreported.
        let written = tokio::spawn(async move {
            let merges = live.rpc.pull_requests.0.merged_pull_requests.subscribe();
            let answer = live.rpc.call(&method, payload).await;
            let report = live_writes::report(&method, &input, reference, answer.is_ok(), merges);
            live_writes::tell(&live.node, live.refreshes, report).await;
            answer
        });
        written.await.unwrap_or_else(|error| {
            Err(Failure::Die(
                json!({ "name": "Error", "message": error.to_string() }),
            ))
        })
    }

    /// The project of a pull request that is read here. Node says why another one is not served;
    /// without a Node, this does.
    pub(super) async fn served_project(
        &self,
        reference: &Value,
    ) -> Result<SupportedProject, Failure> {
        let project = self.rpc.pull_requests.require_project(reference).await;
        project.map_err(|error| {
            if self.node.answers_here() {
                Failure::Fail(wire_error(error))
            } else {
                hand_back()
            }
        })
    }

    /// Whether the schema of the diff takes `payload`.
    pub fn reads_diff(payload: &Value) -> bool {
        decode_diff(payload).is_some()
    }

    /// `POST /api/pull-requests/diff`. `None` for a body that its schema refuses.
    pub async fn diff_for_http(&self, payload: &Value) -> Option<Result<Value, Failure>> {
        let input = decode_diff(payload)?;
        let work = async {
            self.services
                .require_settings_for("pullRequests.diff", payload)?;
            let project = self.served_project(&input).await?;
            let reference = live_listings::reference_in(&project, &input["number"]);
            self.catch_up(&reference).await?;
            let diff = self.rpc.pull_requests.diff(&input).await;
            diff.map(Arc::unwrap_or_clone)
                .map_err(|error| Failure::Fail(wire_error(error)))
        };
        Some(work.boxed().await)
    }

    /// Forgets the reads that Node's writes, refreshes and turns have made old.
    async fn catch_up(&self, reference: &Value) -> Result<(), Failure> {
        let now = self
            .node
            .call("pullRequestEpochs", reference.clone(), NODE_TIMEOUT)
            .await
            .map_err(|_| hand_back())?;
        self.forget_everything_old(&now).await;
        self.forget_listings_old(&now);
        self.forget_reads_old(reference, &now).await;
        Ok(())
    }

    pub(super) async fn forget_everything_old(&self, now: &Value) {
        let everything = json!([now["instance"], now["everything"]]);
        if lock(&self.seen).everything == everything {
            return;
        }
        self.rpc.pull_requests.invalidate(&json!({}), false).await;
        lock(&self.seen).everything = everything;
    }

    pub(super) async fn forget_reads_old(&self, reference: &Value, now: &Value) {
        let pull = json!([now["instance"], now["reads"]]);
        let files = json!([now["instance"], now["filesViewed"]]);
        let key = live_listings::seen_key(reference);
        let (reads_old, files_old) = {
            let seen = lock(&self.seen);
            let held = seen.pulls.get(&key);
            // Only a listing can have read something of a pull request not asked about before.
            let listed = held.is_none() && seen.listed.get(&key).is_some_and(|it| it.is_fresh(now));
            (
                !listed && held.is_none_or(|(held, _)| *held != pull),
                held.is_none_or(|(_, held)| *held != files),
            )
        };
        let service = &self.rpc.pull_requests;
        if reads_old {
            service
                .invalidate(&json!({ "reference": reference }), false)
                .await;
        }
        if files_old {
            let input = json!({ "reference": reference, "filesViewedOnly": true });
            service.invalidate(&input, false).await;
        }
        lock(&self.seen).pulls.insert(key, (pull, files));
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
