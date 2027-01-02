#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/issue/IssueService.ts`, lines 1-460: resolving projects to their
//! trackers and listing issues. `host_accounts` carries the rest of the file.
//!
//! A project bound to a standalone tracker (Linear) in settings lists it beside its git host's.
//! References outside the project's own repositories (upstream and fork) may be read on the host,
//! but every write must pass through `require_writable`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use indexmap::{IndexMap, IndexSet};
use ortres_shared::js_text::js_trim;
use serde::ser::SerializeStruct as _;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use tokio::sync::OnceCell;

use crate::forge::source_control_core::server_issue_tracker_host::{
    as_issue_tracker_account, scoped_issue_tracker_account,
};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::issue::issue_tracker_connections::{
    IssueTrackerBindingsStore, IssueTrackerProjectBinding,
};
use crate::issue::issue_tracker_registry::IssueTrackerRegistry;
use crate::list_delta::ListDeltaTracker;
use crate::server_issue_tracker::{
    IssueCapabilities, IssueInvolvement, IssueInvolvementFilter, IssueListQuery, IssueListSort,
    IssueListState, IssueScopeTarget, IssueTrackerAccountId, IssueTrackerApi, IssueTrackerError,
    IssueTrackerErrorReason, IssueTrackerKind, TrackerIssueSummary,
};
use crate::server_source_control_provider::RepositoryIdentity;

pub mod host_accounts;
#[cfg(test)]
pub(crate) mod tests;

const DEFAULT_LIST_LIMIT: u32 = 10;
const LIST_POLL_INTERVAL_MS: u64 = 60_000;
const LIST_DELTA_HISTORY: usize = 8;
const SCOPE_CONCURRENCY: usize = 4;

/// What the service reads of an `OrchestrationProjectShell`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackedFolder {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueProject {
    pub id: String,
    pub title: String,
    pub workspace_root: String,
    #[serde(default, deserialize_with = "stored_identity")]
    pub repository_identity: Option<RepositoryIdentity>,
    #[serde(default)]
    pub tracked_folders: Vec<IssueTrackedFolder>,
}

/// Node takes a stored identity as it is, so a row it can use must not hide the other projects.
/// One that cannot be read is resolved from the checkout again.
fn stored_identity<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RepositoryIdentity>, D::Error> {
    let mut stored = Value::deserialize(deserializer)?;
    if let Some(fields) = stored.as_object_mut()
        && fields.get("canonicalKey").is_some_and(Value::is_null)
    {
        fields.remove("canonicalKey");
    }
    Ok(serde_json::from_value(stored).ok())
}

pub trait IssueProjects: Send + Sync {
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<IssueProject>, String>>;
    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<IssueProject>, String>>;
}

/// The projects of the environment's database, opened for each read.
pub struct DatabaseIssueProjects {
    pub database_path: String,
}

impl DatabaseIssueProjects {
    async fn read(&self, project_id: Option<String>) -> Result<Vec<IssueProject>, String> {
        let path = self.database_path.clone();
        tokio::task::spawn_blocking(move || {
            let connection = rusqlite::Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|error| error.to_string())?;
            let ids = project_id.map(|id| vec![id]);
            crate::project_shells::list_shells(&connection, ids.as_deref())
                .ok_or_else(|| "The project shells could not be read.".to_string())?
                .into_iter()
                .map(|shell| serde_json::from_value(shell).map_err(|error| error.to_string()))
                .collect()
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

impl IssueProjects for DatabaseIssueProjects {
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<IssueProject>, String>> {
        self.read(None).boxed()
    }

    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<IssueProject>, String>> {
        async move {
            let found = self.read(Some(project_id.to_string())).await?;
            Ok(found.into_iter().next())
        }
        .boxed()
    }
}

/// The part of `RepositoryIdentityResolver` the service uses.
pub trait IssueRepositoryIdentities: Send + Sync {
    fn resolve<'a>(&'a self, workspace_root: &'a str) -> BoxFuture<'a, Option<RepositoryIdentity>>;
}

impl IssueRepositoryIdentities for crate::project::repository_identity::RepositoryIdentityResolver {
    fn resolve<'a>(&'a self, workspace_root: &'a str) -> BoxFuture<'a, Option<RepositoryIdentity>> {
        self.resolve(workspace_root, false).boxed()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueUnavailableReason {
    ToolMissing,
    Unauthenticated,
    TrackerUnsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueOperationReason {
    NotFound,
    ReadOnly,
    RateLimited,
}

/// `IssueUnavailableError | IssueOperationError`.
#[derive(Debug, Clone, PartialEq)]
pub enum IssueError {
    Unavailable {
        reason: IssueUnavailableReason,
        tracker: Option<IssueTrackerKind>,
        cause: Option<Box<IssueTrackerError>>,
    },
    Operation {
        operation: String,
        detail: String,
        reason: Option<IssueOperationReason>,
        retry_at: Option<f64>,
        /// The defect as Node encodes it.
        cause: Option<Value>,
    },
}

impl IssueError {
    pub(super) fn operation(operation: &str, detail: impl Into<String>) -> Self {
        Self::Operation {
            operation: operation.to_string(),
            detail: detail.into(),
            reason: None,
            retry_at: None,
            cause: None,
        }
    }

    pub(super) fn not_found(operation: &str, detail: impl Into<String>) -> Self {
        Self::Operation {
            operation: operation.to_string(),
            detail: detail.into(),
            reason: Some(IssueOperationReason::NotFound),
            retry_at: None,
            cause: None,
        }
    }

    pub(super) fn unsupported_tracker() -> Self {
        Self::Unavailable {
            reason: IssueUnavailableReason::TrackerUnsupported,
            tracker: None,
            cause: None,
        }
    }

    pub(super) fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Operation {
                reason: Some(IssueOperationReason::NotFound),
                ..
            }
        )
    }
}

fn defect(name: &str, message: &str) -> Value {
    serde_json::json!({ "name": name, "message": message })
}

impl Serialize for IssueError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("IssueError", 6)?;
        match self {
            Self::Unavailable {
                reason,
                tracker,
                cause,
            } => {
                state.serialize_field("_tag", "IssueUnavailableError")?;
                state.serialize_field("reason", reason)?;
                if let Some(tracker) = tracker {
                    state.serialize_field("tracker", tracker)?;
                }
                if let Some(cause) = cause {
                    let message = format!(
                        "{} failed in {}: {}",
                        cause.tracker, cause.operation, cause.detail
                    );
                    state.serialize_field("cause", &defect("IssueTrackerError", &message))?;
                }
            }
            Self::Operation {
                operation,
                detail,
                reason,
                retry_at,
                cause,
            } => {
                state.serialize_field("_tag", "IssueOperationError")?;
                state.serialize_field("operation", operation)?;
                state.serialize_field("detail", detail)?;
                if let Some(reason) = reason {
                    state.serialize_field("reason", reason)?;
                }
                if let Some(retry_at) = retry_at {
                    state.serialize_field("retryAt", retry_at)?;
                }
                if let Some(cause) = cause {
                    state.serialize_field("cause", cause)?;
                }
            }
        }
        state.end()
    }
}

/// A tracker may fail with no detail; the wire errors carry a non-empty one.
pub fn tracker_detail(error: &IssueTrackerError) -> String {
    let detail = js_trim(&error.detail);
    if detail.is_empty() {
        "The issue tracker request failed.".to_string()
    } else {
        detail.to_string()
    }
}

fn is_tracker_unusable(error: &IssueTrackerError) -> bool {
    matches!(
        error.reason,
        IssueTrackerErrorReason::MissingTool | IssueTrackerErrorReason::Unauthenticated
    )
}

pub(super) fn to_issue_error(operation: &str, error: IssueTrackerError) -> IssueError {
    if is_tracker_unusable(&error) {
        return IssueError::Unavailable {
            reason: if error.reason == IssueTrackerErrorReason::MissingTool {
                IssueUnavailableReason::ToolMissing
            } else {
                IssueUnavailableReason::Unauthenticated
            },
            tracker: Some(error.tracker.clone()),
            cause: Some(Box::new(error)),
        };
    }
    IssueError::Operation {
        operation: operation.to_string(),
        detail: tracker_detail(&error),
        reason: match error.reason {
            IssueTrackerErrorReason::NotFound => Some(IssueOperationReason::NotFound),
            IssueTrackerErrorReason::RateLimited => Some(IssueOperationReason::RateLimited),
            _ => None,
        },
        retry_at: error.retry_at,
        cause: Some(defect(
            "IssueTrackerError",
            &format!(
                "{} failed in {}: {}",
                error.tracker, error.operation, error.detail
            ),
        )),
    }
}

/// A project the registry has a tracker for, ready to serve reads and writes.
#[derive(Clone)]
pub(super) struct SupportedProject {
    pub(super) project: Arc<IssueProject>,
    pub(super) tracker: IssueTrackerKind,
    pub(super) host: String,
    pub(super) scope: String,
    /// The standalone tracker account the scope is read with; `None` for git hosts and first
    /// accounts.
    pub(super) account_id: Option<IssueTrackerAccountId>,
    pub(super) api: Arc<dyn IssueTrackerApi>,
}

impl SupportedProject {
    pub(super) fn scope_target(&self) -> IssueScopeTarget {
        IssueScopeTarget {
            cwd: self.project.workspace_root.clone(),
            host: self.host.clone(),
            scope: self.scope.clone(),
        }
    }
}

/// One project's resolved tracker: which driver, where it is served from, and its container.
struct ProjectTrackerBinding {
    project: Arc<IssueProject>,
    tracker: IssueTrackerKind,
    host: String,
    scope: String,
    account_id: Option<IssueTrackerAccountId>,
}

/// Lower case, so a scope keeps its cursor whichever project's spelling is read. Clients group by
/// the leading host.
fn list_cursor_key(project: &SupportedProject) -> String {
    let scope = project.scope.to_lowercase();
    match &project.account_id {
        None => format!("{} {scope}", project.host),
        Some(account_id) => format!("{} {}/{scope}", project.host, account_id.0),
    }
}

fn viewer_key(project: &SupportedProject) -> String {
    match &project.account_id {
        None => project.host.clone(),
        Some(account_id) => format!("{} {}", project.host, account_id.0),
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListInput {
    pub state: Option<IssueListState>,
    #[serde(default)]
    pub involvement: Option<IssueInvolvement>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub exclude_project_ids: Option<Vec<String>>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursors: Option<IndexMap<String, String>>,
    #[serde(default)]
    pub refresh: Option<bool>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub sort: Option<IssueListSort>,
    #[serde(default)]
    pub since: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListEntry {
    #[serde(flatten)]
    pub summary: TrackerIssueSummary,
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub scope: String,
    pub project_id: String,
    pub project_title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListEntryIdentity {
    pub project_id: String,
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub scope: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerSummary {
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub project_count: u32,
    pub capabilities: Option<IssueCapabilities>,
    pub configured: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListProjectError {
    pub project_id: String,
    pub project_title: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueScopeRef {
    pub project_id: String,
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub scope: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IssueListDelta {
    pub version: i64,
    pub reset: bool,
    pub added: Vec<IssueListEntry>,
    pub updated: Vec<IssueListEntry>,
    pub removed: Vec<IssueListEntryIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPollMetadata {
    pub version: i64,
    pub not_modified: bool,
    pub interval_ms: u64,
    pub etag: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListResult {
    pub viewers: IndexMap<String, String>,
    pub trackers: Vec<IssueTrackerSummary>,
    pub entries: Vec<IssueListEntry>,
    pub errors: Vec<IssueListProjectError>,
    pub next_cursors: IndexMap<String, String>,
    pub scopes: Vec<IssueScopeRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<IssueListDelta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll: Option<ListPollMetadata>,
}

pub(super) struct ProjectFilter<'a> {
    pub(super) project_id: Option<&'a str>,
    pub(super) exclude_project_ids: Option<&'a [String]>,
    pub(super) host: Option<&'a str>,
    /// The link's `host:port`, for a host whose binding keeps its port.
    pub(super) authority: Option<&'a str>,
}

impl<'a> ProjectFilter<'a> {
    pub(super) fn project(project_id: &'a str) -> Self {
        Self {
            project_id: Some(project_id),
            exclude_project_ids: None,
            host: None,
            authority: None,
        }
    }
}

/// Projects on hosts whose tracker has no implementation, by host.
type Unimplemented = IndexMap<String, (IssueTrackerKind, HashSet<String>)>;

enum ScopeRead {
    Skipped,
    Failed(IssueTrackerError),
    Page(Vec<TrackerIssueSummary>, Option<String>),
}

type Viewer = Arc<OnceCell<Result<String, IssueTrackerError>>>;

pub struct IssueService {
    pub(super) registry: Arc<IssueTrackerRegistry>,
    projects: Arc<dyn IssueProjects>,
    repository_identities: Arc<dyn IssueRepositoryIdentities>,
    pub(super) bindings: Arc<dyn IssueTrackerBindingsStore>,
    pub(super) definitions: SourceControlDefinitionRegistry,
    list_deltas: Mutex<ListDeltaTracker<IssueListEntry, IssueListEntryIdentity>>,
}

impl IssueService {
    /// `version_base` is past any list version an earlier process issued: its start time.
    pub fn new(
        registry: Arc<IssueTrackerRegistry>,
        projects: Arc<dyn IssueProjects>,
        repository_identities: Arc<dyn IssueRepositoryIdentities>,
        bindings: Arc<dyn IssueTrackerBindingsStore>,
        definitions: SourceControlDefinitionRegistry,
        version_base: i64,
    ) -> Self {
        let list_deltas = ListDeltaTracker::new(
            |entry: &IssueListEntry| {
                format!(
                    "{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
                    entry.project_id,
                    entry.tracker,
                    entry.host.to_lowercase(),
                    entry.scope.to_lowercase(),
                    entry.summary.key
                )
            },
            |entry: &IssueListEntry| IssueListEntryIdentity {
                project_id: entry.project_id.clone(),
                tracker: entry.tracker.clone(),
                host: entry.host.clone(),
                scope: entry.scope.clone(),
                key: entry.summary.key.clone(),
            },
            version_base,
            |entry: &IssueListEntry| serde_json::to_string(entry).unwrap_or_default(),
            LIST_DELTA_HISTORY,
        );
        Self {
            registry,
            projects,
            repository_identities,
            bindings,
            definitions,
            list_deltas: Mutex::new(list_deltas),
        }
    }

    async fn standalone_bindings(
        &self,
        project: Arc<IssueProject>,
        binding: Option<IssueTrackerProjectBinding>,
    ) -> Vec<ProjectTrackerBinding> {
        let Some(binding) = binding else {
            return Vec::new();
        };
        let Some(api) = self.registry.standalone_for(&binding.tracker) else {
            return Vec::new();
        };
        let Some(descriptor) = api.standalone() else {
            return Vec::new();
        };
        let account_id = binding.account_id.clone();
        let host = match api.resolve_host() {
            Some(read) => scoped_issue_tracker_account(account_id.clone(), read)
                .await
                .unwrap_or_else(|_| descriptor.host.clone()),
            None => descriptor.host.clone(),
        };
        std::iter::once(&binding.scope)
            .chain(&binding.additional_scopes)
            .map(|scope| ProjectTrackerBinding {
                project: Arc::clone(&project),
                tracker: binding.tracker.clone(),
                host: host.clone(),
                scope: scope.clone(),
                account_id: account_id.clone(),
            })
            .collect()
    }

    /// Where a project's issues live: its bound standalone tracker, and the git host of its root
    /// and each tracked repository. Each tracked repository is its own issue scope and cwd.
    async fn resolve_project_tracker(
        &self,
        project: IssueProject,
        binding: Option<IssueTrackerProjectBinding>,
    ) -> Vec<ProjectTrackerBinding> {
        let identity = match &project.repository_identity {
            Some(identity) => Some(identity.clone()),
            None => {
                self.repository_identities
                    .resolve(&project.workspace_root)
                    .await
            }
        };
        let root = Arc::new(IssueProject {
            repository_identity: identity,
            ..project.clone()
        });
        let mut resolved = self.standalone_bindings(Arc::clone(&root), binding).await;
        let project = &project;
        let lookups: Vec<_> = (project.tracked_folders.iter())
            .map(|folder| async move {
                self.repository_identities
                    .resolve(&folder.path)
                    .await
                    .map(|identity| {
                        Arc::new(IssueProject {
                            id: project.id.clone(),
                            title: project.title.clone(),
                            workspace_root: folder.path.clone(),
                            repository_identity: Some(identity),
                            tracked_folders: Vec::new(),
                        })
                    })
            })
            .collect();
        let tracked: Vec<Arc<IssueProject>> = futures::stream::iter(lookups)
            .buffered(SCOPE_CONCURRENCY)
            .filter_map(|checkout| async move { checkout })
            .collect()
            .await;
        let mut checkouts = vec![root];
        checkouts.extend(tracked);
        for checkout in checkouts {
            resolved.extend(
                self.definitions
                    .issue_bindings(checkout.repository_identity.as_ref())
                    .into_iter()
                    .map({
                        let checkout = Arc::clone(&checkout);
                        move |binding| ProjectTrackerBinding {
                            project: Arc::clone(&checkout),
                            tracker: IssueTrackerKind(binding.tracker),
                            host: binding.host,
                            scope: binding.scope,
                            account_id: None,
                        }
                    }),
            );
        }
        resolved
    }

    pub(super) async fn list_projects(
        &self,
        filter: ProjectFilter<'_>,
    ) -> Result<(Vec<SupportedProject>, Unimplemented), IssueError> {
        let shells = match filter.project_id {
            None => self.projects.list_shells().await,
            Some(project_id) => self
                .projects
                .get_shell(project_id)
                .await
                .map(|found| found.into_iter().collect()),
        }
        .map_err(|cause| IssueError::Operation {
            operation: "listProjects".to_string(),
            detail: "The project list could not be read.".to_string(),
            reason: None,
            retry_at: None,
            cause: Some(defect("Error", &cause)),
        })?;
        let shells: Vec<IssueProject> = shells
            .into_iter()
            .filter(|project| {
                !filter
                    .exclude_project_ids
                    .is_some_and(|excluded| excluded.contains(&project.id))
            })
            .collect();
        let mut supported = Vec::new();
        let mut unimplemented = Unimplemented::new();
        if shells.is_empty() {
            return Ok((supported, unimplemented));
        }
        // One read per listing, not per project, and never cached so Settings changes apply.
        // A failed read is not an unbound project: that would list the git host's issues alone.
        let bound =
            self.bindings
                .list(filter.project_id)
                .map_err(|cause| IssueError::Operation {
                    operation: "listProjects".to_string(),
                    detail: "The project's issue tracker binding could not be read.".to_string(),
                    reason: None,
                    retry_at: None,
                    cause: Some(defect("Error", &cause)),
                })?;
        let mut bound: HashMap<String, IssueTrackerProjectBinding> = bound
            .into_iter()
            .filter_map(|(id, value)| Some((id, serde_json::from_value(value).ok()?)))
            .collect();
        let resolutions: Vec<_> = shells
            .into_iter()
            .map(|project| {
                let binding = bound.remove(&project.id);
                self.resolve_project_tracker(project, binding)
            })
            .collect();
        let resolved: Vec<_> = futures::stream::iter(resolutions)
            .buffered(SCOPE_CONCURRENCY)
            .collect()
            .await;
        let host = filter.host.map(|host| js_trim(host).to_lowercase());
        for candidates in resolved {
            for candidate in candidates {
                if let Some(host) = &host
                    && &candidate.host != host
                    && Some(candidate.host.as_str()) != filter.authority
                {
                    continue;
                }
                let Some(api) = self.registry.get(&candidate.tracker) else {
                    unimplemented
                        .entry(candidate.host)
                        .or_insert_with(|| (candidate.tracker, HashSet::new()))
                        .1
                        .insert(candidate.project.id.clone());
                    continue;
                };
                supported.push(SupportedProject {
                    project: candidate.project,
                    api: as_issue_tracker_account(api, candidate.account_id.clone()),
                    tracker: candidate.tracker,
                    host: candidate.host,
                    scope: candidate.scope,
                    account_id: candidate.account_id,
                });
            }
        }
        Ok((supported, unimplemented))
    }

    /// The project whose checkout and credentials serve a reference, and whether the reference is
    /// one of the project's own scopes. A reference naming another scope on the same tracker and
    /// host is served by the project but marked read-only. A project with two trackers serves the
    /// one the reference names.
    pub(super) async fn require_project(
        &self,
        project_id: &str,
        tracker: &IssueTrackerKind,
        host: Option<&str>,
        scope: &str,
    ) -> Result<(SupportedProject, bool), IssueError> {
        let (supported, _) = self
            .list_projects(ProjectFilter::project(project_id))
            .await?;
        let host = host.map(|host| js_trim(host).to_lowercase());
        let on_host: Vec<SupportedProject> = supported
            .into_iter()
            .filter(|candidate| {
                &candidate.tracker == tracker
                    && host.as_ref().is_none_or(|host| &candidate.host == host)
            })
            .collect();
        let scope = js_trim(scope).to_string();
        let wanted = scope.to_lowercase();
        let own = on_host
            .iter()
            .position(|candidate| candidate.scope.to_lowercase() == wanted);
        let mut served = on_host
            .into_iter()
            .nth(own.unwrap_or(0))
            .ok_or_else(IssueError::unsupported_tracker)?;
        served.scope = scope;
        Ok((served, own.is_some()))
    }

    pub async fn list(&self, input: &IssueListInput) -> Result<IssueListResult, IssueError> {
        let state = input.state.unwrap_or(IssueListState::All);
        // Trackers name every host so a client narrowed to one can switch to another; only the
        // narrowed host's scopes are read.
        let (supported, unimplemented) = self
            .list_projects(ProjectFilter {
                project_id: input.project_id.as_deref(),
                exclude_project_ids: input.exclude_project_ids.as_deref(),
                host: None,
                authority: None,
            })
            .await?;
        let host = input
            .host
            .as_deref()
            .map(|host| js_trim(host).to_lowercase());
        let limit = input.limit.unwrap_or(DEFAULT_LIST_LIMIT);
        // Worktrees of one repository are separate projects, and every repository of an Azure
        // DevOps project shares its work items; read each scope once.
        let mut scopes: IndexMap<String, SupportedProject> = IndexMap::new();
        for project in &supported {
            if host.as_ref().is_some_and(|host| &project.host != host) {
                continue;
            }
            scopes
                .entry(list_cursor_key(project))
                .or_insert_with(|| project.clone());
        }
        let involvement = input.involvement.unwrap_or(IssueInvolvement::All);
        let sort = input.sort.unwrap_or(IssueListSort::Updated);

        let mut trackers: IndexMap<String, IssueTrackerSummary> = IndexMap::new();
        // Every project counts once, including worktrees of a scope read once below and forks.
        let mut counted = HashSet::new();
        for project in &supported {
            if !counted.insert((project.host.clone(), project.project.id.clone())) {
                continue;
            }
            trackers
                .entry(project.host.clone())
                .and_modify(|summary| summary.project_count += 1)
                .or_insert_with(|| IssueTrackerSummary {
                    tracker: project.tracker.clone(),
                    host: project.host.clone(),
                    project_count: 1,
                    capabilities: Some(project.api.capabilities().clone()),
                    configured: true,
                    detail: None,
                });
        }
        // Accounts of one tracker share its host: the host is unusable only when every account
        // read failed for want of a tool or credential. Otherwise a failure stays its projects'
        // error.
        let mut host_accounts: IndexMap<String, IndexSet<String>> = IndexMap::new();
        for project in scopes.values() {
            host_accounts
                .entry(project.host.clone())
                .or_default()
                .insert(viewer_key(project));
        }

        // Only a narrowed listing compares against the signed-in account; `all` never reads it.
        let mut viewer_requests: IndexMap<String, Viewer> = IndexMap::new();
        let reads: Vec<_> = scopes
            .iter()
            .map(|(key, project)| {
                let viewer = Arc::clone(viewer_requests.entry(viewer_key(project)).or_default());
                self.read_scope(input, key, project, viewer, state, limit, sort)
            })
            .collect();
        let pages: Vec<ScopeRead> = futures::stream::iter(reads)
            .buffered(SCOPE_CONCURRENCY)
            .collect()
            .await;

        let mut entries = Vec::new();
        let mut errors = Vec::new();
        let mut next_cursors: IndexMap<String, String> = IndexMap::new();
        let mut unusable: HashMap<String, String> = HashMap::new();
        let mut usable = HashSet::new();
        for ((key, project), page) in scopes.iter().zip(pages) {
            match page {
                ScopeRead::Skipped => {}
                ScopeRead::Failed(failure) => {
                    let cursor = input.cursors.as_ref().and_then(|cursors| cursors.get(key));
                    if let Some(cursor) = cursor {
                        next_cursors.insert(key.clone(), cursor.clone());
                    }
                    if is_tracker_unusable(&failure) {
                        unusable.insert(viewer_key(project), tracker_detail(&failure));
                    } else {
                        usable.insert(project.host.clone());
                    }
                    // A fork or a multi-team binding reads several scopes; the failure names its
                    // own.
                    let forked = supported.iter().any(|other| {
                        other.project.id == project.project.id && other.scope != project.scope
                    });
                    errors.push(IssueListProjectError {
                        project_id: project.project.id.clone(),
                        project_title: if forked {
                            format!("{} ({})", project.project.title, project.scope)
                        } else {
                            project.project.title.clone()
                        },
                        message: tracker_detail(&failure),
                    });
                }
                ScopeRead::Page(items, next_cursor) => {
                    usable.insert(project.host.clone());
                    entries.extend(items.into_iter().map(|summary| IssueListEntry {
                        summary,
                        tracker: project.tracker.clone(),
                        host: project.host.clone(),
                        scope: project.scope.clone(),
                        project_id: project.project.id.clone(),
                        project_title: project.project.title.clone(),
                    }));
                    if let Some(next_cursor) = next_cursor {
                        next_cursors.insert(key.clone(), next_cursor);
                    }
                }
            }
        }

        let viewers = if involvement == IssueInvolvement::All {
            IndexMap::new()
        } else {
            viewer_requests
                .iter()
                .filter_map(|(key, viewer)| {
                    let viewer = viewer.get()?.as_ref().ok()?;
                    Some((key.clone(), viewer.clone()))
                })
                .collect()
        };
        for (host, accounts) in &host_accounts {
            if usable.contains(host) || !accounts.iter().all(|key| unusable.contains_key(key)) {
                continue;
            }
            if let Some(summary) = trackers.get_mut(host) {
                summary.configured = false;
                summary.detail = accounts.first().and_then(|key| unusable.get(key)).cloned();
            }
        }
        for (host, (tracker, project_ids)) in unimplemented {
            trackers.insert(
                host.clone(),
                IssueTrackerSummary {
                    tracker,
                    host,
                    project_count: u32::try_from(project_ids.len()).unwrap_or(u32::MAX),
                    capabilities: None,
                    configured: false,
                    detail: Some("Issues cannot be browsed for this host yet.".to_string()),
                },
            );
        }
        sort_entries(&mut entries, sort);

        let scope_refs = scopes
            .values()
            .map(|project| IssueScopeRef {
                project_id: project.project.id.clone(),
                tracker: project.tracker.clone(),
                host: project.host.clone(),
                scope: project.scope.clone(),
            })
            .collect();
        let mut result = IssueListResult {
            viewers,
            trackers: trackers.into_values().collect(),
            entries,
            errors,
            next_cursors,
            scopes: scope_refs,
            delta: None,
            poll: None,
        };
        if input.cursors.is_some() {
            return Ok(result);
        }
        let key = serde_json::json!([
            state,
            involvement,
            input.project_id,
            input.exclude_project_ids,
            input.host,
            limit,
            input.query,
            input.labels,
            input.assignee,
            sort,
        ])
        .to_string();
        let tracked = self
            .list_deltas
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe(&key, &result.entries, input.since);
        result.entries = tracked.entries;
        result.delta = Some(IssueListDelta {
            version: tracked.version,
            reset: tracked.delta.reset,
            added: tracked.delta.added,
            updated: tracked.delta.updated,
            removed: tracked.delta.removed,
        });
        result.poll = Some(ListPollMetadata {
            version: tracked.version,
            not_modified: tracked.not_modified,
            interval_ms: LIST_POLL_INTERVAL_MS,
            etag: format!("W/\"{}\"", tracked.version),
        });
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    async fn read_scope(
        &self,
        input: &IssueListInput,
        key: &str,
        project: &SupportedProject,
        viewer: Viewer,
        state: IssueListState,
        limit: u32,
        sort: IssueListSort,
    ) -> ScopeRead {
        let involvement = input.involvement.unwrap_or(IssueInvolvement::All);
        let read_viewer = || async {
            viewer
                .get_or_init(|| {
                    project
                        .api
                        .get_viewer(&project.project.workspace_root, &project.host)
                })
                .await
                .clone()
        };
        // A continuation names the scopes it wants; one not named has nothing to add. The account
        // is read for every listed scope even so.
        let cursor = input.cursors.as_ref().and_then(|cursors| cursors.get(key));
        let filter = if involvement == IssueInvolvement::All {
            Ok(IssueInvolvementFilter::All)
        } else {
            read_viewer().await.map(|viewer| match involvement {
                IssueInvolvement::Assigned => IssueInvolvementFilter::Assigned { viewer },
                IssueInvolvement::Authored => IssueInvolvementFilter::Authored { viewer },
                IssueInvolvement::Mentioned => IssueInvolvementFilter::Mentioned { viewer },
                IssueInvolvement::All => IssueInvolvementFilter::All,
            })
        };
        if input.cursors.is_some() && cursor.is_none() {
            return ScopeRead::Skipped;
        }
        let involvement = match filter {
            Ok(filter) => filter,
            Err(error) => return ScopeRead::Failed(error),
        };
        let query = IssueListQuery {
            target: project.scope_target(),
            involvement,
            state,
            limit,
            query: input.query.clone(),
            labels: input.labels.clone(),
            assignee: input.assignee.clone(),
            sort,
            cursor: cursor.cloned(),
            refresh: input.refresh,
        };
        match project.api.list_issues(&query).await {
            Ok(page) => ScopeRead::Page(page.items, page.next_cursor),
            Err(error) => ScopeRead::Failed(error),
        }
    }
}

/// Newest first; a date that does not parse sorts last.
fn sort_entries(entries: &mut [IssueListEntry], sort: IssueListSort) {
    let field = |entry: &IssueListEntry| match sort {
        IssueListSort::Created => entry.summary.created_at.clone(),
        IssueListSort::Updated => entry.summary.updated_at.clone(),
    };
    entries.sort_by_cached_key(|entry| {
        let text = field(entry);
        let time = text
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|time| time.as_millisecond());
        std::cmp::Reverse((time, text))
    });
}
