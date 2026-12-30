//! The review guides. While ortresd fronts Node it alone keeps their runs and writes their table,
//! for the pull requests of every host: Node's own service sends what its tools ask for here
//! (apps/server/src/ortresd/OrtresdReviewGuides.ts).
//!
//! Node is asked for what only it has: the model that writes a guide, the choice of that model,
//! which depends on its providers, and the pull requests of hosts ortresd does not read.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_store::errors::{PersistenceSqlError, PullRequestReviewGuideRepositoryError};
use ortres_store::pull_request_review_guides::{
    PullRequestReviewGuideRepository, ThreadPullRequestKey,
};
use serde_json::{Value, json};

use super::super::effect_cache::Read;
use super::super::live_listings;
use super::super::pull_request_merge_event::ProjectShells;
use super::super::pull_request_rpc::decode_payload;
use super::super::refresh_after_turn::StackOptions;
use super::super::verdict_labels::{operation_error, wire_error};
use super::{PullRequestLive, read_only};
use crate::methods::{hand_back, require_scope};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::owned_tables::{Caller, OwnedTables, Written};
use crate::pull_request::pull_request_review_guide_service::{
    GitDriver, PullRequestReviewGuideDependencies, PullRequestReviewGuideService,
    ReviewGuideGeneration, ReviewGuidePlan, ReviewGuidePullRequests, ReviewGuideStore, UNWRITTEN,
    make,
};

const GET: &str = "pullRequests.reviewGuide";
const GENERATE: &str = "pullRequests.generateReviewGuide";

/// The methods answered here, each with its scope.
pub const METHODS: [(&str, &str); 2] = [
    (GET, "orchestration:read"),
    (GENERATE, "orchestration:operate"),
];

/// What Node's service asks here, by the method it stands for.
const NODE_METHODS: [(&str, &str); 2] = [
    ("internal.reviewGuides.get", GET),
    ("internal.reviewGuides.generate", GENERATE),
];

const PLAN: &str = "reviewGuidePlan";
const PULL_REQUEST: &str = "reviewGuidePullRequest";
const WRITE: &str = "reviewGuideWrite";

/// Past the 40 s Node gives a request itself.
const NODE_TIMEOUT: Duration = Duration::from_secs(45);
/// Far past the 15 minutes the model has, which may first wait for an update of its provider.
const WRITE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

pub fn handles(tag: &str) -> bool {
    METHODS.iter().any(|(method, _)| *method == tag)
}

/// A payload Node's schema would refuse goes there for its error.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    decode_payload(tag, payload).is_some()
}

type ResolveRepositoryIdentity =
    Arc<dyn Fn(String) -> BoxFuture<'static, Option<Value>> + Send + Sync>;

/// Project shells with the repository identity that Node's `ProjectService` adds to them.
struct IdentifiedShells {
    shells: Arc<dyn ProjectShells>,
    resolve: ResolveRepositoryIdentity,
}

impl ProjectShells for IdentifiedShells {
    fn list_shells(
        &self,
        project_ids: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
        self.shells.list_shells(project_ids)
    }

    fn get_shell(&self, project_id: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
        let shell = self.shells.get_shell(project_id);
        let resolve = Arc::clone(&self.resolve);
        async move {
            let Some(mut shell) = shell.await? else {
                return Ok(None);
            };
            if shell["repositoryIdentity"].is_null() {
                let root = shell["workspaceRoot"].as_str().unwrap_or_default();
                shell["repositoryIdentity"] = resolve(root.to_owned()).await.unwrap_or_default();
            }
            Ok(Some(shell))
        }
        .boxed()
    }
}

/// `pull_request_review_guides`, written through the one connection for the tables ortresd owns.
struct Guides {
    database_path: String,
    tables: Arc<OwnedTables>,
}

fn sql_error(operation: &str, detail: String) -> PullRequestReviewGuideRepositoryError {
    Box::new(PersistenceSqlError {
        operation: operation.to_owned(),
        detail: Some(detail),
        correlation: None,
        cause: None,
    })
}

impl ReviewGuideStore for Guides {
    fn get(
        &self,
        key: &ThreadPullRequestKey,
    ) -> BoxFuture<'_, Result<Option<Value>, PullRequestReviewGuideRepositoryError>> {
        const OPERATION: &str = "getPullRequestReviewGuide";
        let (path, key) = (self.database_path.clone(), key.clone());
        async move {
            tokio::task::spawn_blocking(move || {
                let connection =
                    read_only(&path).map_err(|error| sql_error(OPERATION, error.to_string()))?;
                PullRequestReviewGuideRepository::new(&connection).get(&key)
            })
            .await
            .unwrap_or_else(|error| Err(sql_error(OPERATION, error.to_string())))
        }
        .boxed()
    }

    fn put(
        &self,
        key: &ThreadPullRequestKey,
        guide: &Value,
    ) -> BoxFuture<'_, Result<(), PullRequestReviewGuideRepositoryError>> {
        let (key, guide) = (key.clone(), guide.clone());
        async move {
            let defect = |error: rusqlite::Error| Failure::Die(json!(error.to_string()));
            self.tables
                .write(Caller::Node, defect, move |connection| {
                    PullRequestReviewGuideRepository::new(connection)
                        .put(&key, &guide)
                        .map(Written::unchanged)
                        .map_err(|error| Failure::Die(json!(error.to_string())))
                })
                .await
                .map_err(|failure| sql_error("putPullRequestReviewGuide", format!("{failure:?}")))
        }
        .boxed()
    }
}

/// Node's `{ value }` or `{ error }`, the error as its contract encodes it.
fn outcome(mut answer: Value) -> Result<Value, Value> {
    match answer.get_mut("error") {
        Some(error) => Err(error.take()),
        None => Ok(answer["value"].take()),
    }
}

/// Reads here what the registry holds a provider for, and everything else through Node.
struct PullRequests(Arc<PullRequestLive>);

impl PullRequests {
    /// The canonical reference of a pull request ortresd reads itself.
    async fn held(&self, input: &Value) -> Option<Value> {
        self.0.services.require_settings().ok()?;
        let service = &self.0.rpc.pull_requests;
        let project = service.require_project(input).await.ok()?;
        Some(live_listings::reference_in(&project, &input["number"]))
    }

    /// Node verifies `expectedAccountId` before each of these.
    async fn ask_node(&self, read: &str, input: &Value) -> Read<Value> {
        let payload = json!({ "read": read, "reference": input });
        match self.0.node.call(PULL_REQUEST, payload, NODE_TIMEOUT).await {
            Ok(answer) => outcome(answer),
            Err(error) => {
                tracing::warn!(
                    read,
                    ?error,
                    "Node did not read a pull request for its guide"
                );
                Err(operation_error(
                    "reviewGuide",
                    "The pull request could not be read. Try again.",
                ))
            }
        }
    }
}

impl ReviewGuidePullRequests for PullRequests {
    fn detail<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>> {
        async move {
            match self.held(input).await {
                Some(_) => Box::pin(self.0.rpc.pull_requests.detail(input)).await,
                None => self.ask_node("detail", input).await,
            }
        }
        .boxed()
    }

    fn activity<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>> {
        async move {
            match self.held(input).await {
                Some(_) => Box::pin(self.0.rpc.pull_requests.activity(input)).await,
                None => self.ask_node("activity", input).await,
            }
        }
        .boxed()
    }

    fn stack<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>> {
        async move {
            let service = &self.0.rpc.pull_requests;
            match self.held(input).await {
                Some(_) => Box::pin(service.stack(input, StackOptions::default())).await,
                None => self.ask_node("stack", input).await,
            }
        }
        .boxed()
    }

    fn invalidate<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, ()> {
        async move {
            let reference = &input["reference"];
            if self.held(reference).await.is_some() {
                Box::pin(self.0.rpc.pull_requests.invalidate(input, false)).await;
            } else {
                // Its failure is told by the read that follows.
                let _ = self.ask_node("invalidate", reference).await;
            }
        }
        .boxed()
    }
}

/// `ReviewGuideGenerationInput`.
fn generation_input(generation: &ReviewGuideGeneration) -> Value {
    let prompt = &generation.prompt;
    let mut input = json!({
        "cwd": generation.cwd,
        "projectCwd": generation.project_cwd,
        "projectId": generation.project_id,
        "modelSelection": generation.model_selection,
        "number": prompt.number,
        "title": prompt.title,
        "description": prompt.description,
        "baseBranch": prompt.base_branch,
        "baseCommit": prompt.base_commit,
        "settledReview": prompt.settled_review,
    });
    if let Some(instructions) = &prompt.instructions {
        input["instructions"] = json!(instructions);
    }
    if let Some(stack) = &prompt.stack {
        input["stack"] = stack
            .iter()
            .map(|layer| {
                json!({
                    "number": layer.number,
                    "title": layer.title,
                    "headSha": layer.head_sha,
                    "state": layer.state,
                })
            })
            .collect();
    }
    input
}

async fn ask_model(
    node: Arc<NodeCalls>,
    generation: ReviewGuideGeneration,
) -> Result<Value, TextGenerationError> {
    let failed = |detail: &str| TextGenerationError {
        operation: "generateReviewGuide".to_owned(),
        detail: detail.to_owned(),
        cause: None,
    };
    let asked = node.call(WRITE, generation_input(&generation), WRITE_TIMEOUT);
    match asked.await {
        Ok(answer) => {
            outcome(answer).map_err(|error| failed(error["detail"].as_str().unwrap_or(UNWRITTEN)))
        }
        Err(error) => {
            tracing::warn!(?error, "Node did not run the model of a review guide");
            Err(failed(UNWRITTEN))
        }
    }
}

async fn plan(node: Arc<NodeCalls>, project_id: String) -> Result<ReviewGuidePlan, Value> {
    let unread = |message: String| json!({ "name": "Error", "message": message });
    let answer = node
        .call(PLAN, json!({ "projectId": project_id }), NODE_TIMEOUT)
        .await
        .map_err(|error| match error {
            NodeCallError::Failed(_) => unread("Node could not read the settings.".to_owned()),
            other => unread(format!("Node did not answer: {other:?}")),
        })?;
    serde_json::from_value(answer).map_err(|error| unread(error.to_string()))
}

/// What the guides need beside the pull requests.
pub struct ReviewGuideInputs {
    pub live: Arc<PullRequestLive>,
    pub tables: Arc<OwnedTables>,
    pub database_path: String,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    /// The Git executable.
    pub git: String,
}

pub struct ReviewGuides {
    service: PullRequestReviewGuideService,
    pull_requests: PullRequests,
    tables: Arc<OwnedTables>,
}

impl ReviewGuides {
    pub fn new(inputs: ReviewGuideInputs) -> Self {
        let ReviewGuideInputs { live, tables, .. } = inputs;
        let shared = &live.rpc.pull_requests.0.dependencies;
        let (planner, writer) = (Arc::clone(&live.node), Arc::clone(&live.node));
        let service = make(PullRequestReviewGuideDependencies {
            pull_requests: Arc::new(PullRequests(Arc::clone(&live))),
            guides: Arc::new(Guides {
                database_path: inputs.database_path,
                tables: Arc::clone(&tables),
            }),
            projects: Arc::new(IdentifiedShells {
                shells: Arc::clone(&shared.projects),
                resolve: Arc::clone(&shared.resolve_repository_identity),
            }),
            definitions: Arc::clone(&shared.definitions),
            get_plan: Arc::new(move |project_id| plan(Arc::clone(&planner), project_id).boxed()),
            generate_review_guide: Arc::new(move |generation| {
                ask_model(Arc::clone(&writer), generation).boxed()
            }),
            git: Arc::new(GitDriver(inputs.git)),
            worktrees_dir: inputs.worktrees_dir,
            clock: Arc::clone(&shared.clock),
        });
        Self {
            service,
            pull_requests: PullRequests(live),
            tables,
        }
    }

    /// Decides whose the guides of this run are.
    pub async fn owned(&self) -> Result<(), Failure> {
        self.tables.ensure_owned(Caller::Node).await
    }

    /// The service as a tool calls it: for no expected account. After [`Self::owned`].
    pub async fn for_tool(&self, method: &str, input: &Value) -> Read<Value> {
        if let Some(reference) = self.pull_requests.held(input).await {
            let caught_up = self.pull_requests.0.catch_up(&reference).await;
            caught_up.map_err(|_| {
                operation_error(
                    "reviewGuide",
                    "The pull request could not be read. Try again.",
                )
            })?;
        }
        self.run(method, input).await
    }

    async fn run(&self, method: &str, input: &Value) -> Read<Value> {
        if method == GENERATE {
            Box::pin(self.service.generate(input)).await
        } else {
            Box::pin(self.service.get(input)).await
        }
    }

    /// `withPullRequestViewer` around the service. A generated answer still says `started`.
    async fn answer(
        &self,
        caller: Caller,
        method: &str,
        payload: &Value,
    ) -> Result<Value, Failure> {
        // Decides for the whole run whose the guides are, before anything is read or claimed.
        self.tables.ensure_owned(caller).await?;
        let input = &decode_payload(method, payload).ok_or_else(hand_back)?;
        let live = &self.pull_requests.0;
        let answered = if let Some(reference) = self.pull_requests.held(input).await {
            live.catch_up(&reference).await?;
            let work = self.run(method, input);
            Box::pin(live.rpc.pull_requests.with_routing_credential(input, work)).await
        } else {
            let verified = match input.get("expectedAccountId") {
                Some(_) => self.pull_requests.ask_node("account", input).await,
                None => Ok(Value::Null),
            };
            match verified {
                Ok(_) => self.run(method, input).await,
                Err(error) => Err(error),
            }
        };
        answered.map_err(|error| Failure::Fail(wire_error(error)))
    }
}

/// Whose the review guides of this run are.
pub struct ReviewGuidesHost {
    /// `None` inside: ortresd has no pull requests in this run, and the guides are Node's.
    settled: OnceLock<Option<Arc<ReviewGuides>>>,
}

pub static REVIEW_GUIDES: ReviewGuidesHost = ReviewGuidesHost::new();

impl ReviewGuidesHost {
    pub const fn new() -> Self {
        Self {
            settled: OnceLock::new(),
        }
    }

    /// For the MCP tools; `None` while the guides are Node's.
    pub fn for_tools(&self) -> Option<Arc<ReviewGuides>> {
        self.settled.get().cloned().flatten()
    }

    /// Once a run and before the first client.
    pub fn settle(&self, guides: Option<ReviewGuides>) {
        let _ = self.settled.set(guides.map(Arc::new));
    }

    /// Interrupts the runs and waits until their checkouts are gone.
    pub async fn close(&self) {
        if let Some(Some(guides)) = self.settled.get() {
            guides.service.close().await;
        }
    }

    /// Waits until no run is left.
    #[cfg(test)]
    pub async fn finished(&self) {
        if let Some(Some(guides)) = self.settled.get() {
            guides.service.settle().await;
        }
    }

    async fn for_client(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        let guides = self.settled.get().cloned().flatten();
        let guides = guides.ok_or_else(hand_back)?;
        let mut answer = guides.answer(Caller::Client, method, &payload).await?;
        // Not in the contract, whose encoding drops it.
        if let Some(answer) = answer.as_object_mut() {
            answer.remove("started");
        }
        Ok(answer)
    }

    /// Only that the guides are Node's may reach Node as a hand-back: its own service would
    /// answer, and start a run ortresd does not know of.
    async fn for_node(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        let unanswered = || Failure::Die(json!(format!("ortresd could not answer {method}")));
        let guides = self.settled.get().ok_or_else(unanswered)?.clone();
        let guides = guides.ok_or_else(hand_back)?;
        guides.tables.ensure_owned(Caller::Node).await?;
        let answer = guides.answer(Caller::Node, method, &payload).await;
        answer.map_err(|failure| match failure {
            Failure::Die(_) => unanswered(),
            failure => failure,
        })
    }
}

/// The two methods as clients call them.
pub fn client_routes(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    host: &'static ReviewGuidesHost,
) -> Router {
    for (method, scope) in METHODS {
        let scopes = Arc::clone(scopes);
        router = router.unary(method, move |payload, _| {
            match require_scope(&scopes, scope) {
                Ok(()) => host.for_client(method, payload).boxed(),
                Err(failure) => std::future::ready(Err(failure)).boxed(),
            }
        });
    }
    router
}

/// What Node's service asks.
pub fn node_routes(mut router: Router, host: &'static ReviewGuidesHost) -> Router {
    for (tag, method) in NODE_METHODS {
        router = router.unary(tag, move |payload, _| {
            host.for_node(method, payload).boxed()
        });
    }
    router
}
