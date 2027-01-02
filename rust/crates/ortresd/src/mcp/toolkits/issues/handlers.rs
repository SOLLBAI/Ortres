//! Port of `apps/server/src/mcp/toolkits/issues/handlers.ts` over `IssueService` and
//! `ThreadIssueService`. These tools do not return their failures, so a client reads the message
//! of one. Arguments Node would trim or refuse, and reads this process cannot make, are Node's.

use futures::FutureExt as _;
use ortres_orchestration::orchestrator::thread_issue_keys_equal;
use ortres_orchestration::thread_issue_service::{
    LinkThreadIssueInput, LinkedIssueThreads, ThreadIssueKey, ThreadIssueLinkSource,
    ThreadIssueOrchestrator, ThreadIssueService,
};
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::issue::issue_service::host_accounts::{
    IssueCommentInput, IssueCreateInput, IssueDetail, IssueRef, IssueScopeInput, IssueSetStateInput,
};
use crate::issue::issue_service::{IssueError, IssueListInput, IssueScopeRef, IssueService};
use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, require_mcp_capability,
};
use crate::mcp::mcp_tool_access::{Access, Checked, check_here};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::server_issue_tracker::{IssueListState, IssueTrackerKind};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "list_issues" => |call| run(call, Tool::List).boxed(),
        "read_issue" => |call| run(call, Tool::Read).boxed(),
        "create_issue" => |call| run(call, Tool::Create).boxed(),
        "comment_on_issue" => |call| run(call, Tool::Comment).boxed(),
        "set_issue_state" => |call| run(call, Tool::SetState).boxed(),
        "link_issue" => |call| run(call, Tool::Link).boxed(),
        "unlink_issue" => |call| run(call, Tool::Unlink).boxed(),
        "list_thread_issues" => |call| run(call, Tool::ListThread).boxed(),
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy)]
enum Tool {
    List,
    Read,
    Create,
    Comment,
    SetState,
    Link,
    Unlink,
    ListThread,
}

async fn run(call: ToolCall, tool: Tool) -> ToolOutcome {
    let (Some(threads), Some(services)) = (
        call.host.threads(),
        call.host.services.source_control.clone(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    if services.require_settings().is_err() {
        return ToolOutcome::DeferredTool;
    }
    let tools = Issues {
        scope: &call.scope,
        threads: threads.runtime.threads.as_ref(),
        issues: &services.issues,
        orchestrator: threads.runtime.orchestrator.clone(),
    };
    tools.answer(tool, &call.arguments).await
}

/// Why a call ends without a result.
enum Stop {
    DeferredTool,
    /// A declared failure's message.
    Error(String),
}

impl From<IssueError> for Stop {
    fn from(error: IssueError) -> Self {
        Self::Error(message_of(&error))
    }
}

/// The `message` getters of `IssueUnavailableError` and `IssueOperationError`.
fn message_of(error: &IssueError) -> String {
    use crate::issue::issue_service::IssueUnavailableReason as Reason;
    match error {
        IssueError::Unavailable { reason, .. } => match reason {
            Reason::ToolMissing => {
                "The tool this tracker is read through is not installed or set up."
            }
            Reason::Unauthenticated => "This tracker has no working credentials.",
            Reason::TrackerUnsupported => "Issues cannot be browsed for this project yet.",
        }
        .to_owned(),
        IssueError::Operation {
            operation, detail, ..
        } => format!("Issue operation {operation} failed: {detail}"),
    }
}

const INCOMPLETE: &str =
    "Pass either url, or key (with projectId when not running inside an Ortres thread).";
const PROJECT_REQUIRED: &str =
    "Pass projectId: this MCP client is not running inside an Ortres thread.";
const THREAD_REQUIRED: &str =
    "Pass threadId: this MCP client is not running inside an Ortres thread.";
const LINK_FAILED: &str = "Could not change the issue link.";

fn refused(message: &str) -> Stop {
    Stop::Error(message.to_owned())
}

/// `TrimmedNonEmptyString`, only as the client wrote it.
fn name_of(value: &Value) -> Result<String, Stop> {
    let text = value.as_str().filter(|text| !text.is_empty());
    let text = text.filter(|text| js_trim(text) == *text);
    text.map(str::to_owned).ok_or(Stop::DeferredTool)
}

fn optional<T>(
    arguments: &Map<String, Value>,
    key: &str,
    read: impl FnOnce(&Value) -> Result<T, Stop>,
) -> Result<Option<T>, Stop> {
    arguments.get(key).map(read).transpose()
}

fn text_within(value: &Value, max: usize) -> Result<String, Stop> {
    let text = value.as_str();
    let text = text.filter(|text| text.encode_utf16().count() <= max);
    text.map(str::to_owned).ok_or(Stop::DeferredTool)
}

fn names_within(value: &Value, max: usize) -> Result<Vec<String>, Stop> {
    let list = value.as_array().filter(|list| list.len() <= max);
    list.ok_or(Stop::DeferredTool)?
        .iter()
        .map(name_of)
        .collect()
}

fn takes_only(arguments: &Map<String, Value>, declared: &[&str]) -> Result<(), Stop> {
    let known = arguments
        .keys()
        .all(|name| declared.contains(&name.as_str()));
    known.then_some(()).ok_or(Stop::DeferredTool)
}

/// `IssueTargetInput`.
struct TargetInput {
    url: Option<String>,
    key: Option<String>,
    project_id: Option<String>,
}

fn target_input(arguments: &Map<String, Value>) -> Result<TargetInput, Stop> {
    Ok(TargetInput {
        url: optional(arguments, "url", name_of)?,
        key: optional(arguments, "key", name_of)?,
        project_id: optional(arguments, "projectId", name_of)?,
    })
}

/// A resolved reference, with the host the link stores.
struct Target {
    project_id: String,
    tracker: IssueTrackerKind,
    host: String,
    scope: String,
    key: String,
    url: Option<String>,
    /// Present when resolving the URL already read the issue.
    issue: Option<Box<IssueDetail>>,
}

impl Target {
    fn reference(&self) -> IssueRef {
        IssueRef {
            project_id: self.project_id.clone(),
            tracker: self.tracker.clone(),
            host: Some(self.host.clone()),
            scope: self.scope.clone(),
            key: self.key.clone(),
        }
    }

    fn link_key(&self) -> ThreadIssueKey {
        ThreadIssueKey {
            tracker: self.tracker.0.clone(),
            host: self.host.clone(),
            scope: self.scope.clone(),
            key: self.key.clone(),
        }
    }

    /// `identityOf`, with `url` in place of the target's own when given.
    fn identity(&self, url: Option<&str>) -> Map<String, Value> {
        let mut identity = Map::new();
        identity.insert("projectId".into(), json!(self.project_id));
        identity.insert("tracker".into(), json!(self.tracker.0));
        identity.insert("host".into(), json!(self.host));
        identity.insert("scope".into(), json!(self.scope));
        identity.insert("key".into(), json!(self.key));
        if let Some(url) = url.or(self.url.as_deref()) {
            identity.insert("url".into(), json!(url));
        }
        identity
    }
}

/// `ThreadIssueService.link` and `unlink` never list the threads of an issue.
pub struct NoLinkedThreads;

impl LinkedIssueThreads for NoLinkedThreads {
    type Error = ();

    async fn list_linked_issue_threads(&self, _: &ThreadIssueKey) -> Result<Value, ()> {
        Err(())
    }
}

struct Issues<'a, T: ?Sized, O> {
    scope: &'a McpInvocationScope,
    threads: &'a T,
    issues: &'a IssueService,
    orchestrator: O,
}

fn encoded(value: &impl Serialize) -> Result<Value, Stop> {
    serde_json::to_value(value).map_err(|_| Stop::DeferredTool)
}

/// The members of `value` named in `keys`, in that order. An absent one stays absent.
fn picked(value: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some(((*key).to_owned(), value.get(key)?.clone())))
        .collect()
}

fn members<'v>(value: &'v Value, key: &str) -> impl Iterator<Item = &'v Value> {
    value[key].as_array().into_iter().flatten()
}

impl<T, O> Issues<'_, T, O>
where
    T: ThreadAccessReads + ?Sized,
    O: ThreadIssueOrchestrator + Clone + Send + Sync,
{
    async fn answer(&self, tool: Tool, arguments: &Map<String, Value>) -> ToolOutcome {
        let answer = match tool {
            Tool::List => Box::pin(self.list(arguments)).await,
            Tool::Read => Box::pin(self.read(arguments)).await,
            Tool::Create => Box::pin(self.create(arguments)).await,
            Tool::Comment => Box::pin(self.comment(arguments)).await,
            Tool::SetState => Box::pin(self.set_state(arguments)).await,
            Tool::Link => Box::pin(self.link(arguments)).await,
            Tool::Unlink => Box::pin(self.unlink(arguments)).await,
            Tool::ListThread => Box::pin(self.list_thread(arguments)).await,
        };
        match answer {
            Ok(value) => ToolOutcome::Success(value),
            Err(Stop::DeferredTool) => ToolOutcome::DeferredTool,
            Err(Stop::Error(message)) => ToolOutcome::ErrorText(message),
        }
    }

    async fn check(&self, access: Access<'_>) -> Result<Checked<'_>, Stop> {
        let checked = check_here(&access, self.scope, self.threads).await;
        checked.map_err(|failure| Stop::Error(failure.message))
    }

    fn capable(&self) -> Result<(), Stop> {
        let granted = require_mcp_capability(self.scope, McpCapability::Issues);
        granted
            .map(|_| ())
            .map_err(|_| refused("MCP credential does not grant the issues capability."))
    }

    /// The project of the caller's own thread, when it has one that can be read.
    async fn caller_project(&self) -> Result<Option<String>, Stop> {
        self.capable()?;
        let Some(thread) = &self.scope.thread else {
            return Ok(None);
        };
        let shell = self.threads.get_thread_shell(&thread.thread_id).await;
        let shell = shell.ok().flatten();
        Ok(shell.and_then(|shell| shell["projectId"].as_str().map(str::to_owned)))
    }

    async fn require_thread(&self, requested: Option<&str>) -> Result<Value, Stop> {
        self.capable()?;
        let own = self
            .scope
            .thread
            .as_ref()
            .map(|thread| thread.thread_id.as_str());
        let thread_id = requested.or(own).ok_or_else(|| refused(THREAD_REQUIRED))?;
        let shell = self.threads.get_thread_shell(thread_id).await;
        let shell = shell.map_err(|_| refused(LINK_FAILED))?;
        shell
            .filter(|shell| shell["deletedAt"].is_null())
            .ok_or_else(|| Stop::Error(format!("Thread {thread_id} was not found.")))
    }

    async fn project_scope(
        &self,
        requested: Option<String>,
        key: Option<&str>,
        scope: Option<&str>,
    ) -> Result<IssueScopeRef, Stop> {
        self.capable()?;
        let project_id = match requested {
            Some(project_id) => Some(project_id),
            None => self.caller_project().await?,
        };
        let project_id = project_id.ok_or_else(|| refused(PROJECT_REQUIRED))?;
        let found = self.issues.project_scope(&project_id, key, scope).await;
        found.map_err(|error| match error {
            IssueError::Unavailable { .. } => Stop::Error(format!(
                "Project {project_id} was not found or has no issue tracker."
            )),
            error => error.into(),
        })
    }

    async fn resolve(&self, input: TargetInput) -> Result<Target, Stop> {
        self.capable()?;
        if let Some(url) = input.url {
            let preferred = match input.project_id {
                Some(project_id) => Some(project_id),
                None => self.caller_project().await?,
            };
            let found = self.issues.resolve_url(&url, preferred.as_deref()).await?;
            return Ok(Target {
                project_id: found.project_id,
                tracker: found.tracker,
                host: found.host,
                scope: found.scope,
                key: found.key,
                url: Some(url),
                issue: found.issue,
            });
        }
        let key = input.key.ok_or_else(|| refused(INCOMPLETE))?;
        let scope = self
            .project_scope(input.project_id, Some(&key), None)
            .await?;
        Ok(Target {
            project_id: scope.project_id,
            tracker: scope.tracker,
            host: scope.host,
            scope: scope.scope,
            key,
            url: None,
            issue: None,
        })
    }

    async fn list(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(
            arguments,
            &["projectId", "state", "query", "limit", "cursors"],
        )?;
        let project_id = optional(arguments, "projectId", name_of)?;
        let state = optional(arguments, "state", |value| match value.as_str() {
            Some("open") => Ok(IssueListState::Open),
            Some("closed") => Ok(IssueListState::Closed),
            Some("all") => Ok(IssueListState::All),
            _ => Err(Stop::DeferredTool),
        })?;
        let query = optional(arguments, "query", |value| {
            name_of(value)?;
            text_within(value, 200)
        })?;
        let limit = optional(arguments, "limit", |value| {
            let limit = value.as_u64().filter(|limit| (1..=100).contains(limit));
            limit
                .and_then(|limit| u32::try_from(limit).ok())
                .ok_or(Stop::DeferredTool)
        })?;
        let cursors = optional(arguments, "cursors", |value| {
            let entries = value.as_object().ok_or(Stop::DeferredTool)?;
            let text = |(key, value): (&String, &Value)| {
                Ok((
                    key.clone(),
                    value.as_str().ok_or(Stop::DeferredTool)?.to_owned(),
                ))
            };
            entries.iter().map(text).collect()
        })?;
        self.check(Access::Reads).await?;
        let project = self.project_scope(project_id, None, None).await?;
        let input = IssueListInput {
            project_id: Some(project.project_id),
            state: Some(state.unwrap_or(IssueListState::Open)),
            query,
            limit,
            cursors,
            ..IssueListInput::default()
        };
        let result = encoded(&self.issues.list(&input).await?)?;
        let issues: Vec<Value> = members(&result, "entries").map(listed_entry).collect();
        let errors: Vec<Value> = members(&result, "errors")
            .map(|error| Value::Object(picked(error, &["projectId", "message"])))
            .collect();
        Ok(json!({
            "issues": issues,
            "nextCursors": result["nextCursors"],
            "errors": errors,
        }))
    }

    async fn read(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(arguments, &["url", "key", "projectId"])?;
        let input = target_input(arguments)?;
        self.check(Access::Reads).await?;
        let target = self.resolve(input).await?;
        let read;
        let detail = match &target.issue {
            Some(issue) => issue.as_ref(),
            None => {
                read = self.issues.detail(&target.reference()).await?;
                &read
            }
        };
        let detail = encoded(detail)?;
        let url = target.url.as_deref().or_else(|| detail["url"].as_str());
        let mut result = target.identity(url);
        result.extend(picked(
            &detail,
            &[
                "displayKey",
                "title",
                "state",
                "writable",
                "capabilities",
                "states",
            ],
        ));
        result.insert("author".into(), detail["author"]["login"].clone());
        let logins = members(&detail, "assignees").map(|actor| actor["login"].clone());
        result.insert("assignees".into(), logins.collect());
        let labels = members(&detail, "labels").map(|label| label["name"].clone());
        result.insert("labels".into(), labels.collect());
        result.extend(picked(
            &detail,
            &["createdAt", "updatedAt", "closedAt", "body"],
        ));
        let comments = members(&detail, "comments").map(|comment| {
            json!({
                "id": comment["id"],
                "author": comment["author"]["login"],
                "body": comment["body"],
                "createdAt": comment["createdAt"],
            })
        });
        result.insert("comments".into(), comments.collect());
        let truncated = !detail["commentsCursor"].is_null();
        result.insert("commentsTruncated".into(), json!(truncated));
        let pull_requests = members(&detail, "linkedPullRequests").map(|pull_request| {
            Value::Object(picked(
                pull_request,
                &["url", "title", "state", "closesIssue"],
            ))
        });
        result.insert("linkedPullRequests".into(), pull_requests.collect());
        Ok(Value::Object(result))
    }

    async fn create(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(
            arguments,
            &["projectId", "scope", "title", "body", "labels", "assignees"],
        )?;
        let project_id = optional(arguments, "projectId", name_of)?;
        let scope = optional(arguments, "scope", name_of)?;
        let title = arguments.get("title").ok_or(Stop::DeferredTool)?;
        name_of(title)?;
        let title = text_within(title, 1024)?;
        let body = optional(arguments, "body", |value| text_within(value, 65_536))?;
        let labels = optional(arguments, "labels", |value| names_within(value, 50))?;
        let assignees = optional(arguments, "assignees", |value| names_within(value, 25))?;
        self.check(Access::WritesWithCapability).await?;
        let project = self
            .project_scope(project_id, None, scope.as_deref())
            .await?;
        let input = IssueCreateInput {
            scope: IssueScopeInput {
                project_id: project.project_id.clone(),
                tracker: project.tracker.clone(),
                host: Some(project.host.clone()),
                scope: project.scope.clone(),
            },
            title,
            body: body.unwrap_or_default(),
            labels: labels.unwrap_or_default(),
            assignees: assignees.unwrap_or_default(),
        };
        // Encoded first: it can leave the call to Node, which would file the issue again.
        let mut result = encoded(&project)?;
        let created = self.issues.create(&input).await?;
        // Filed: from here Node must not be asked to file it again.
        let created = serde_json::to_value(&created)
            .map_err(|_| refused("Tool execution failed due to an internal server error."))?;
        for (key, value) in picked(&created, &["key", "url", "displayKey"]) {
            result[key] = value;
        }
        Ok(result)
    }

    async fn comment(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(arguments, &["url", "key", "projectId", "body"])?;
        let input = target_input(arguments)?;
        let body = arguments.get("body").ok_or(Stop::DeferredTool)?;
        let body = text_within(body, 65_536)?;
        if body.is_empty() {
            return Err(Stop::DeferredTool);
        }
        self.check(Access::WritesWithCapability).await?;
        let target = self.resolve(input).await?;
        let comment = IssueCommentInput {
            issue: target.reference(),
            body,
        };
        self.issues.comment(&comment).await?;
        Ok(Value::Object(target.identity(None)))
    }

    async fn set_state(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(arguments, &["url", "key", "projectId", "state"])?;
        let input = target_input(arguments)?;
        let state = name_of(arguments.get("state").ok_or(Stop::DeferredTool)?)?;
        self.check(Access::WritesWithCapability).await?;
        let target = self.resolve(input).await?;
        let change = IssueSetStateInput {
            issue: target.reference(),
            state,
        };
        self.issues.set_state(&change).await?;
        Ok(Value::Object(target.identity(None)))
    }

    /// The service that links, over this process's orchestrator.
    fn thread_issues(&self) -> ThreadIssueService<O, NoLinkedThreads> {
        ThreadIssueService::new(self.orchestrator.clone(), NoLinkedThreads, || {
            uuid::Uuid::new_v4().to_string()
        })
    }

    async fn link(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(arguments, &["url", "key", "projectId", "threadId"])?;
        let input = target_input(arguments)?;
        let thread_id = optional(arguments, "threadId", name_of)?;
        let threads = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &threads })
            .await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        let target = self.resolve(in_project_of(input, &thread)).await?;
        // Reading the issue proves it exists and names it for the thread's row.
        let (url, display_key, title) = match &target.issue {
            Some(issue) => {
                let summary = &issue.issue.summary;
                let parts = (&summary.url, &summary.display_key, &summary.title);
                (parts.0.clone(), parts.1.clone(), parts.2.clone())
            }
            None => {
                let link = self.issues.link_metadata(&target.reference()).await?;
                (link.url, link.display_key, link.title)
            }
        };
        let url = target.url.clone().unwrap_or(url);
        let link = LinkThreadIssueInput {
            thread_id: thread["id"].as_str().ok_or(Stop::DeferredTool)?.to_owned(),
            project_id: target.project_id.clone(),
            issue: target.link_key(),
            url: url.clone(),
            display_key,
            title,
            source: ThreadIssueLinkSource::Agent,
        };
        let service = self.thread_issues();
        let linked = checked.limited(service.link(&link)).await;
        let already_linked = linked.map_err(|_| link_failure(&checked))?;
        let mut result = target.identity(Some(&url));
        result.insert("alreadyLinked".into(), json!(already_linked));
        Ok(Value::Object(result))
    }

    async fn unlink(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(arguments, &["url", "key", "projectId", "threadId"])?;
        let input = target_input(arguments)?;
        let thread_id = optional(arguments, "threadId", name_of)?;
        let threads = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &threads })
            .await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        let target = self.resolve(in_project_of(input, &thread)).await?;
        let key = target.link_key();
        let wanted = json!({
            "tracker": key.tracker, "host": key.host, "scope": key.scope, "key": key.key,
        });
        let existing =
            members(&thread, "issues").find(|link| thread_issue_keys_equal(link, &wanted));
        let Some(existing) = existing else {
            let mut result = target.identity(None);
            result.insert("wasLinked".into(), json!(false));
            return Ok(Value::Object(result));
        };
        let thread_id = thread["id"].as_str().ok_or(Stop::DeferredTool)?;
        let service = self.thread_issues();
        let unlinked = checked.limited(service.unlink(thread_id, &key)).await;
        let was_linked = unlinked.map_err(|_| link_failure(&checked))?;
        let mut result = target.identity(existing["url"].as_str());
        result.insert("wasLinked".into(), json!(was_linked));
        Ok(Value::Object(result))
    }

    async fn list_thread(&self, arguments: &Map<String, Value>) -> Result<Value, Stop> {
        takes_only(arguments, &["threadId"])?;
        let thread_id = optional(arguments, "threadId", name_of)?;
        self.check(Access::Reads).await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        const KEYS: [&str; 9] = [
            "projectId",
            "tracker",
            "host",
            "scope",
            "key",
            "url",
            "source",
            "displayKey",
            "title",
        ];
        let issues = members(&thread, "issues").map(|link| {
            let entry = picked(link, &KEYS);
            // Node refuses to encode a link that lacks one.
            (entry.len() == KEYS.len())
                .then_some(Value::Object(entry))
                .ok_or(Stop::DeferredTool)
        });
        let issues: Vec<Value> = issues.collect::<Result<_, _>>()?;
        Ok(json!({ "issues": issues }))
    }
}

/// The reference is read through the thread's project unless it names one.
fn in_project_of(mut input: TargetInput, thread: &Value) -> TargetInput {
    let own = || thread["projectId"].as_str().map(str::to_owned);
    input.project_id = input.project_id.or_else(own);
    input
}

/// A link command the orchestrator refused or failed.
fn link_failure(checked: &Checked<'_>) -> Stop {
    let escalation = checked.escalation_denied();
    Stop::Error(escalation.map_or_else(|| LINK_FAILED.to_owned(), |failure| failure.message))
}

fn listed_entry(entry: &Value) -> Value {
    let mut listed = picked(
        entry,
        &[
            "projectId",
            "tracker",
            "host",
            "scope",
            "key",
            "url",
            "displayKey",
            "title",
            "state",
        ],
    );
    listed.insert("author".into(), entry["author"]["login"].clone());
    let logins = members(entry, "assignees").map(|actor| actor["login"].clone());
    listed.insert("assignees".into(), logins.collect());
    let labels = members(entry, "labels").map(|label| label["name"].clone());
    listed.insert("labels".into(), labels.collect());
    listed.extend(picked(entry, &["updatedAt", "commentCount"]));
    Value::Object(listed)
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
mod tests;
