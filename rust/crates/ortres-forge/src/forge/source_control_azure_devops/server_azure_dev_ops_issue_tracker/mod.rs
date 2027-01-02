#![allow(dead_code)]
//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsIssueTracker.ts` lines
//! 1–481: the declarations before `make`, and the reads its operations are built from.
//!
//! Azure DevOps work items as an issue tracker, over `az`. Work items belong to a project, so the
//! scope is `organization/project` and every call names the organization. Listing is a WIQL
//! query paged by a `(changedDate, id)` keyset cursor, because WIQL has no offset.

// The error carries what every tracker reports.
#![allow(clippy::result_large_err)]

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::time::Instant;

use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::AzureDevOpsCliError;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{AzureDevOpsCli, ExecuteInput};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::{
    AzureDevOpsWorkItem, ClosedStates, WorkItemTypes, closed_state_names, decode_work_item_json,
    encode_uri_component,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json_to_reactions::{
    IssueComment, IssueEvent, decode_comments_json, decode_updates_json,
};
use crate::server_issue_tracker::{
    IssueCapabilities, IssueInvolvement, IssueListState, IssueTrackerError,
    IssueTrackerErrorReason, IssueTrackerKind, IssueViewerPermissions,
};

/// `make`'s operations, lines 461-1042.
mod updates;

pub const KIND: &str = "azure-devops";

pub const CAPABILITIES: IssueCapabilities = IssueCapabilities {
    create: true,
    edit: true,
    comment: true,
    labels: true,
    assignees: true,
    // On comments only; a work item itself takes none, and `setReaction` says so.
    reactions: true,
    // Azure has no issue templates. Its work item types are picked here, not by the reader.
    templates: false,
    linked_pull_requests: true,
    events: true,
    search: true,
};

/// Everything granted. Azure states no permission anywhere `az boards` reaches: the answer lives
/// in the security namespaces, behind identity descriptors that would be several calls per work
/// item to resolve. Controls stay live and a viewer who may not use one is told so by Azure.
const VIEWER_PERMISSIONS: IssueViewerPermissions = IssueViewerPermissions {
    set_state: true,
    comment: true,
    edit: true,
    labels: true,
    assignees: true,
};

const REST_API_VERSION: &str = "7.1";
const PAGE_SIZE: usize = 100;
const CLOSED_STATES_TTL: Duration = Duration::from_secs(10 * 60);
const CLOSED_STATES_CAPACITY: usize = 256;
/// Updates are read a page per `az` process, oldest first, so a long history is bounded.
const UPDATE_PAGE_LIMIT: usize = 5;
/// Linked pull requests are read one `az` process each, so a work item's links are bounded.
const LINKED_PULL_REQUEST_LIMIT: usize = 10;
/// Which work item type a new issue is filed as, in order of preference across the stock processes.
const CREATE_TYPES: [&str; 5] = ["Issue", "Bug", "Task", "User Story", "Product Backlog Item"];

const LIST_FIELDS: [&str; 11] = [
    "System.Id",
    "System.Title",
    "System.State",
    "System.CreatedDate",
    "System.ChangedDate",
    "System.CreatedBy",
    "System.AssignedTo",
    "System.CommentCount",
    "System.Tags",
    "System.TeamProject",
    "Microsoft.VSTS.Common.ClosedDate",
];

type Decoded<A> = Result<A, String>;

/// `decodeAs`: JSON text into one of the shapes below.
fn decode_as<A: DeserializeOwned>(raw: &str) -> Decoded<A> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

/// `decodeWiql`.
#[derive(Debug, Deserialize)]
struct Wiql {
    #[serde(rename = "workItems", default)]
    work_items: Option<Vec<WiqlRow>>,
}

#[derive(Debug, Deserialize)]
struct WiqlRow {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct WorkItemTypePage {
    value: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct WorkItemTypeEntry {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "isDisabled", default)]
    _is_disabled: bool,
    #[serde(rename = "states", default)]
    _states: Vec<WorkItemTypeState>,
}

#[derive(Debug, Deserialize)]
struct WorkItemTypeState {
    #[serde(rename = "name")]
    _name: String,
    #[serde(rename = "category")]
    _category: String,
}

/// `decodeTypes`. The entries stay JSON, which is what `closed_state_names` reads.
fn decode_types(raw: &str) -> Decoded<WorkItemTypes> {
    let page: WorkItemTypePage = decode_as(raw)?;
    for entry in &page.value {
        WorkItemTypeEntry::deserialize(entry).map_err(|error| error.to_string())?;
    }
    Ok(page.value)
}

/// `decodeTags`.
#[derive(Debug, Deserialize)]
struct Tags {
    value: Vec<Tag>,
}

#[derive(Debug, Deserialize)]
struct Tag {
    name: String,
}

/// An entry of `decodeTeams`.
#[derive(Debug, Deserialize)]
struct Team {
    id: String,
}

/// An entry of `decodeMembers`.
#[derive(Debug, Deserialize)]
struct Member {
    identity: MemberIdentity,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemberIdentity {
    unique_name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    image_url: Option<String>,
    #[serde(default)]
    is_container: Option<bool>,
}

/// An `organization/project` scope, as the organization URL and the project name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProjectScope {
    organization: String,
    project: String,
}

fn parse_scope(host: &str, scope: &str) -> Option<ProjectScope> {
    let parts: Vec<&str> = scope
        .split('/')
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .collect();
    // `az` replaces a value starting with `@` by the contents of that local file.
    if parts.iter().any(|part| part.starts_with('@')) {
        return None;
    }
    // A legacy organization is its hostname, so its scope may be the project alone.
    let legacy = host.to_lowercase().ends_with(".visualstudio.com");
    match parts.as_slice() {
        [project] | [_, project] if legacy => Some(ProjectScope {
            organization: format!("https://{host}"),
            project: (*project).to_owned(),
        }),
        [organization, project] => Some(ProjectScope {
            organization: format!("https://{host}/{}", encode_uri_component(organization)),
            project: (*project).to_owned(),
        }),
        _ => None,
    }
}

/// `/^[1-9]\d{0,9}$/`.
fn parse_number(key: &str) -> Option<i64> {
    let digits = !key.is_empty() && key.len() <= 10 && key.bytes().all(|b| b.is_ascii_digit());
    (digits && !key.starts_with('0'))
        .then(|| key.parse().ok())
        .flatten()
}

/// WIQL string literals are single-quoted and escape a quote by doubling it.
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn involvement_clause(involvement: IssueInvolvement) -> &'static str {
    match involvement {
        IssueInvolvement::Assigned => " AND [System.AssignedTo] = @Me",
        IssueInvolvement::Authored => " AND [System.CreatedBy] = @Me",
        // WIQL over REST has no way to ask who was mentioned (`@RecentMentions` is a web portal
        // macro), so a mention filter has nothing to narrow by.
        IssueInvolvement::Mentioned | IssueInvolvement::All => "",
    }
}

fn state_clause(state: IssueListState, closed_states: &ClosedStates) -> String {
    let mut names: Vec<String> = closed_states.iter().map(|name| quoted(name)).collect();
    // A hash set has no order of its own; the same states must give the same query.
    names.sort_unstable();
    let closed = format!("({})", names.join(", "));
    match state {
        IssueListState::Open => format!(" AND [System.State] NOT IN {closed}"),
        IssueListState::Closed => format!(" AND [System.State] IN {closed}"),
        IssueListState::All => String::new(),
    }
}

/// `<iso date the list is sorted by>|<id>` of the last row handed over, where the next page starts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    date: String,
    id: i64,
}

static CURSOR: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?Z)\|([1-9][0-9]{0,9})$",
    )
    .ok()
});

fn parse_cursor(cursor: &str) -> Option<Cursor> {
    let found = CURSOR.as_ref()?.captures(cursor)?;
    Some(Cursor {
        date: found.get(1)?.as_str().to_owned(),
        id: found.get(2)?.as_str().parse().ok()?,
    })
}

fn reason_for(error: &AzureDevOpsCliError) -> IssueTrackerErrorReason {
    match error {
        AzureDevOpsCliError::Unavailable(_) => IssueTrackerErrorReason::MissingTool,
        AzureDevOpsCliError::Authentication(_) => IssueTrackerErrorReason::Unauthenticated,
        AzureDevOpsCliError::RateLimit(_) => IssueTrackerErrorReason::RateLimited,
        AzureDevOpsCliError::NotFound(_) => IssueTrackerErrorReason::NotFound,
        _ => IssueTrackerErrorReason::Failed,
    }
}

fn tracker_error(
    operation: &str,
    reason: IssueTrackerErrorReason,
    detail: impl Into<String>,
    cause: Option<String>,
) -> IssueTrackerError {
    IssueTrackerError {
        tracker: IssueTrackerKind(KIND.to_owned()),
        operation: operation.to_owned(),
        reason,
        detail: detail.into(),
        retry_at: None,
        cause,
    }
}

fn fail(operation: &str, error: &AzureDevOpsCliError) -> IssueTrackerError {
    tracker_error(
        operation,
        reason_for(error),
        error.detail(),
        Some(error.message()),
    )
}

fn refused(operation: &str, detail: &str, cause: Option<String>) -> IssueTrackerError {
    tracker_error(operation, IssueTrackerErrorReason::Failed, detail, cause)
}

fn unreadable(operation: &str, cause: String) -> IssueTrackerError {
    refused(
        operation,
        &format!("Azure DevOps returned an unreadable {operation} response."),
        Some(cause),
    )
}

fn not_found(operation: &str) -> IssueTrackerError {
    tracker_error(
        operation,
        IssueTrackerErrorReason::NotFound,
        "Azure DevOps could not find the requested work item.",
        None,
    )
}

fn scoped(operation: &str, host: &str, scope: &str) -> Result<ProjectScope, IssueTrackerError> {
    parse_scope(host, scope).ok_or_else(|| {
        refused(
            operation,
            "An Azure DevOps scope is named `organization/project`.",
            None,
        )
    })
}

/// The work item as `az` addresses it, or a not-found for a key that names no id.
fn target(
    operation: &str,
    host: &str,
    scope: &str,
    key: &str,
) -> Result<(ProjectScope, i64), IssueTrackerError> {
    let scope = scoped(operation, host, scope)?;
    let number = parse_number(key).ok_or_else(|| not_found(operation))?;
    Ok((scope, number))
}

/// A `wit` REST route, addressed by resource and route parameters rather than by URL.
#[derive(Debug, Default)]
struct Invocation<'a> {
    resource: &'a str,
    route: Vec<String>,
    query: Vec<String>,
    method: Option<&'a str>,
    api_version: Option<&'a str>,
}

fn invoke_args(scope: &ProjectScope, input: Invocation<'_>) -> Vec<String> {
    let mut args = strings(&["devops", "invoke", "--detect", "false", "--organization"]);
    args.push(scope.organization.clone());
    args.extend(strings(&[
        "--area",
        "wit",
        "--resource",
        input.resource,
        "--api-version",
        input.api_version.unwrap_or(REST_API_VERSION),
        "--route-parameters",
    ]));
    args.push(format!("project={}", scope.project));
    args.extend(input.route);
    if !input.query.is_empty() {
        args.push("--query-parameters".to_owned());
        args.extend(input.query);
    }
    if let Some(method) = input.method {
        args.extend(strings(&["--http-method", method]));
    }
    args
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WorkflowKey {
    cwd: String,
    scope: ProjectScope,
}

type WorkflowRead = BoxFuture<'static, Result<ClosedStates, IssueTrackerError>>;

struct KnownClosedStates {
    key: WorkflowKey,
    closed: ClosedStates,
    expires_at: Instant,
}

/// Each `az` call costs seconds of startup, and a project's states rarely change.
#[derive(Default)]
struct WorkflowCache {
    /// Held weakly, so a read nobody waits for any more is started afresh, not resumed.
    reads: Vec<(WorkflowKey, WeakShared<WorkflowRead>)>,
    /// `listClosedStates`, least recently used first.
    known: Vec<KnownClosedStates>,
}

impl WorkflowCache {
    fn known(&mut self, key: &WorkflowKey) -> Option<ClosedStates> {
        let now = Instant::now();
        self.known.retain(|entry| entry.expires_at > now);
        let index = self.known.iter().position(|entry| entry.key == *key)?;
        let entry = self.known.remove(index);
        let closed = entry.closed.clone();
        self.known.push(entry);
        Some(closed)
    }

    fn settle(&mut self, key: &WorkflowKey, closed: Option<&ClosedStates>) {
        self.reads.retain(|(reading, _)| reading != key);
        // Only a success replaces the cached states.
        let Some(closed) = closed else { return };
        self.known.retain(|entry| entry.key != *key);
        if self.known.len() >= CLOSED_STATES_CAPACITY {
            self.known.remove(0);
        }
        self.known.push(KnownClosedStates {
            key: key.clone(),
            closed: closed.clone(),
            expires_at: Instant::now() + CLOSED_STATES_TTL,
        });
    }
}

/// What `make` returns.
#[derive(Clone)]
pub struct AzureDevOpsIssueTracker {
    azure: Arc<AzureDevOpsCli>,
    /// Where request bodies are written for `az` to read.
    temp_dir: PathBuf,
    workflows: Arc<Mutex<WorkflowCache>>,
}

/// `make`.
pub fn make(azure: Arc<AzureDevOpsCli>, temp_dir: PathBuf) -> AzureDevOpsIssueTracker {
    AzureDevOpsIssueTracker {
        azure,
        temp_dir,
        workflows: Arc::default(),
    }
}

impl AzureDevOpsIssueTracker {
    async fn run(
        &self,
        cwd: &str,
        operation: &str,
        mut args: Vec<String>,
        stdin: Option<String>,
    ) -> Result<String, IssueTrackerError> {
        args.extend(strings(&["--only-show-errors", "--output", "json"]));
        let result = self
            .azure
            .execute(ExecuteInput {
                cwd: cwd.to_owned(),
                args,
                stdin,
                ..ExecuteInput::default()
            })
            .await
            .map_err(|error| fail(operation, &error))?;
        Ok(js_trim(&result.stdout).to_owned())
    }

    async fn read<A>(
        &self,
        cwd: &str,
        operation: &str,
        args: Vec<String>,
        stdin: Option<String>,
        decode: impl FnOnce(&str) -> Decoded<A>,
    ) -> Result<A, IssueTrackerError> {
        let raw = self.run(cwd, operation, args, stdin).await?;
        decode(&raw).map_err(|cause| unreadable(operation, cause))
    }

    /// A request with a body, which `az devops invoke` only takes from a file.
    async fn invoke_with_body(
        &self,
        cwd: &str,
        operation: &str,
        mut args: Vec<String>,
        body: &Value,
    ) -> Result<String, IssueTrackerError> {
        let unwritable = |cause: String| {
            refused(
                operation,
                "Could not write the Azure DevOps request body.",
                Some(cause),
            )
        };
        let temp_dir = self.temp_dir.clone();
        let contents = body.to_string();
        let file = tokio::task::spawn_blocking(move || {
            let mut file = tempfile::Builder::new()
                .prefix("t3-azure-issue-")
                .tempfile_in(temp_dir)?;
            file.write_all(contents.as_bytes())?;
            // Closed before `az` opens it; the path still removes the file when dropped.
            std::io::Result::Ok(file.into_temp_path())
        })
        .await
        .map_err(|error| unwritable(error.to_string()))?
        .map_err(|error| unwritable(error.to_string()))?;
        args.push("--in-file".to_owned());
        args.push(file.to_string_lossy().into_owned());
        args.extend(strings(&["--media-type", "application/json"]));
        self.run(cwd, operation, args, None).await
    }

    async fn work_item_types(
        &self,
        cwd: &str,
        operation: &str,
        scope: &ProjectScope,
    ) -> Result<WorkItemTypes, IssueTrackerError> {
        let mut args = invoke_args(
            scope,
            Invocation {
                resource: "workitemtypes",
                ..Invocation::default()
            },
        );
        // Form layouts can exceed the CLI output cap; only workflow metadata is needed.
        args.extend(strings(&[
            "--query",
            "{value: value[].{name: name, isDisabled: isDisabled || `false`, states: (states || `[]`)[].{name: name, category: category}}}",
        ]));
        self.read(cwd, operation, args, None, decode_types).await
    }

    fn workflows(&self) -> std::sync::MutexGuard<'_, WorkflowCache> {
        self.workflows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// `workflowReads`: one in-flight workflow read per project, shared by everyone who asks.
    fn workflow_read(&self, key: &WorkflowKey) -> Shared<WorkflowRead> {
        let mut workflows = self.workflows();
        let running = workflows
            .reads
            .iter()
            .find(|(reading, _)| reading == key)
            .and_then(|(_, read)| read.upgrade());
        if let Some(running) = running {
            return running;
        }
        let tracker = self.clone();
        let reading = key.clone();
        let read: WorkflowRead = Box::pin(async move {
            let types = tracker
                .work_item_types(&reading.cwd, "listIssues", &reading.scope)
                .await;
            let closed = types.map(|types| closed_state_names(&types));
            tracker.workflows().settle(&reading, closed.as_ref().ok());
            closed
        });
        let read = read.shared();
        workflows.reads.retain(|(reading, _)| reading != key);
        if let Some(weak) = read.downgrade() {
            workflows.reads.push((key.clone(), weak));
        }
        read
    }

    /// The project's finished states; `refresh` rereads them past the cached ones.
    async fn list_closed_states(
        &self,
        cwd: &str,
        scope: &ProjectScope,
        refresh: bool,
    ) -> Result<ClosedStates, IssueTrackerError> {
        let key = WorkflowKey {
            cwd: cwd.to_owned(),
            scope: scope.clone(),
        };
        if !refresh {
            let known = self.workflows().known(&key);
            if let Some(closed) = known {
                return Ok(closed);
            }
        }
        self.workflow_read(&key).await
    }

    async fn work_item(
        &self,
        cwd: &str,
        operation: &str,
        scope: &ProjectScope,
        number: i64,
        closed: &ClosedStates,
    ) -> Result<AzureDevOpsWorkItem, IssueTrackerError> {
        let mut args = strings(&["boards", "work-item", "show", "--detect", "false"]);
        args.extend(["--organization".to_owned(), scope.organization.clone()]);
        args.extend(["--id".to_owned(), number.to_string()]);
        args.extend(strings(&["--expand", "relations"]));
        self.read(cwd, operation, args, None, |raw| {
            decode_work_item_json(raw, closed)
        })
        .await?
        // `az` addresses a work item by organization and id alone, so one from another project
        // answers too; the scope names a project, and an item outside it is not this scope's.
        .filter(|item| {
            item.project
                .as_ref()
                .is_some_and(|project| project.to_lowercase() == scope.project.to_lowercase())
        })
        .ok_or_else(|| not_found(operation))
    }

    /// Newest first, so the first page is the current discussion and a cursor leads to older ones.
    async fn comments(
        &self,
        cwd: &str,
        operation: &str,
        scope: &ProjectScope,
        number: i64,
        cursor: Option<&str>,
    ) -> Result<(Vec<IssueComment>, Option<String>), IssueTrackerError> {
        let mut query = vec![format!("$top={PAGE_SIZE}")];
        query.extend(strings(&[
            "order=desc",
            "$expand=reactions",
            "api-version=7.1-preview.4",
        ]));
        query.extend(cursor.map(|cursor| format!("continuationToken={cursor}")));
        let args = invoke_args(
            scope,
            Invocation {
                resource: "comments",
                route: vec![format!("workItemId={number}")],
                query,
                api_version: Some("7.1-preview"),
                ..Invocation::default()
            },
        );
        let (mut comments, next_cursor) = self
            .read(cwd, operation, args, None, decode_comments_json)
            .await?;
        comments.reverse();
        Ok((comments, next_cursor))
    }

    async fn updates(
        &self,
        cwd: &str,
        scope: &ProjectScope,
        number: i64,
        closed: &ClosedStates,
    ) -> Result<Vec<IssueEvent>, IssueTrackerError> {
        let mut events = Vec::new();
        for page in 0..UPDATE_PAGE_LIMIT {
            let mut query = vec![format!("$top={PAGE_SIZE}")];
            if page > 0 {
                query.push(format!("$skip={}", page * PAGE_SIZE));
            }
            let args = invoke_args(
                scope,
                Invocation {
                    resource: "updates",
                    route: vec![format!("id={number}")],
                    query,
                    ..Invocation::default()
                },
            );
            let (page_events, count) = self
                .read(cwd, "getIssue", args, None, |raw| {
                    decode_updates_json(raw, closed)
                })
                .await?;
            events.extend(page_events);
            if count < PAGE_SIZE {
                break;
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
