//! Port of `apps/server/src/mcp/toolkits/pullRequests/handlers.ts`. These tools do not return
//! their failures, so a client reads the message of one. Arguments Node would trim or refuse, a
//! linked environment, and a host this process does not read are Node's.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, StreamExt as _};
use indexmap::IndexMap;
use ortres_orchestration::thread_issue_service::ThreadIssueOrchestrator;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::create::{NewPullRequest, OPERATION, OpensPullRequests, ServerPullRequests};
use super::read::{
    ReadCursor, checks_shown, decode_list_cursors, list_thread_pull_requests, read_sections,
};
use crate::forge::source_control_core::shared_definition::RepositorySelectorIdentity;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::git_run_stacked_action::StepError;
use crate::git_stacked_pull_request::OpenedPullRequest;
use crate::link_created_pull_request::created_pull_request_key;
use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, require_mcp_capability,
};
use crate::mcp::mcp_tool_access::{Access, Checked, check_here};
use crate::mcp::thread_access::{ThreadAccessReads, thread_not_found};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::toolkits::thread::handlers::detached;
use crate::orchestrator_runtime::run::made_services;
use crate::pull_request::pull_request_review_position::{ReviewLineSide, review_position_in_patch};
use crate::pull_request::pull_request_service::filter_options_limit::is_head_sha;
use crate::pull_request::pull_request_service::pull_request_rpc::decode_payload;
use crate::pull_request::pull_request_sync_key::{
    PullRequestRef, own_pull_request_repositories, pull_request_sync_key,
};
use crate::pull_request::pull_request_target::{
    PullRequestTarget, ResolvedTarget, TargetError, identity_of, resolve_target,
};
use crate::pull_request::pull_request_tools::{PullRequestTools, Refusal, Stop, error_message};
use crate::pull_request::pull_request_watch_service::{
    PullRequestWatchService, SetWatching, WatchStop,
};
use crate::source_control::thread_pull_requests::{
    ThreadPullRequestKeySource, ThreadPullRequests, visible_thread_pull_requests,
};

pub const CHILD_PULL_REQUEST_REPORT_NEXT: &str =
    "End your reply with: PR <full URL>, head <SHA>, checks and reviews <state>.";
const CHECKS_ALREADY_PASSED_WATCH_NEXT: &str = "Checks already pass on this head, so no wake will come for them. Act on that now; the watch still wakes you on later changes.";
const THREAD_REQUIRED: &str =
    "Pass threadId: this MCP client is not running inside an Ortres thread.";
const LINK_FAILED: &str = "Could not link the pull request.";
const UNLINK_FAILED: &str = "Could not unlink the pull request.";
const LIST_FAILED: &str = "Could not list the pull request.";
const PROJECT_UNREADABLE: &str = "Could not read this thread's project.";
const NOT_LISTED_YET: &str =
    "The host accepted the PR but does not list it yet. Find it with pull_request_list.";
const BRANCH_HAS_NONE: &str =
    "This thread's branch has no known PR. Pass number, or open one with pull_request_create.";
const PARTLY_DONE: &str = "Part of the change was made, then the rest could not be. Check the pull request before retrying.";
const MERGE_SENT: &str =
    "The merge was sent, but its state could not be read. Read it with pull_request_read.";
/// Diff pages searched for review comment lines; a PR past this is too big to review by line.
const REVIEW_DIFF_PAGES: usize = 10;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn already_ended_watch_next(state: &str) -> String {
    format!(
        "This PR is already {state}, so there is nothing to watch. Report that and end your turn."
    )
}

fn project_not_found(repository: &str) -> String {
    format!(
        "No project in this environment is a checkout of {repository}, so its pull requests cannot be read here. Add one with t3_project_create."
    )
}

fn refused(message: impl Into<String>) -> Stop {
    Stop::Error(message.into())
}

/// The pull request a tool of the thread's own repository names.
#[derive(Debug, Clone, Default)]
pub(super) struct Named {
    number: Option<u64>,
    repository: Option<String>,
}

#[derive(Debug)]
pub(super) struct ReviewComment {
    path: String,
    line: i64,
    start_line: Option<i64>,
    side: ReviewLineSide,
    body: String,
}

#[derive(Debug, Default)]
pub(super) struct Update {
    title: Option<String>,
    body: Option<String>,
    ready: Option<bool>,
    state: Option<&'static str>,
    add_labels: Option<Vec<String>>,
    remove_labels: Option<Vec<String>>,
    request_reviewers: Option<Vec<String>>,
}

#[derive(Debug)]
pub(super) enum Input {
    Link {
        thread_id: Option<String>,
        target: PullRequestTarget,
    },
    LinkMany {
        thread_id: Option<String>,
        urls: Vec<String>,
    },
    Unlink {
        thread_id: Option<String>,
        target: PullRequestTarget,
    },
    UnlinkMany {
        thread_id: Option<String>,
        states: Vec<String>,
    },
    ListThread {
        thread_id: Option<String>,
        states: Option<Vec<String>>,
        cursor: Option<String>,
    },
    Watch {
        thread_id: Option<String>,
        target: PullRequestTarget,
        watching: bool,
        until: Option<&'static str>,
    },
    WriteGuides(Vec<PullRequestTarget>),
    ReadGuide(PullRequestTarget),
    Read {
        named: Named,
        include: Vec<&'static str>,
        include_resolved: bool,
        cursor: Option<String>,
    },
    List {
        state: &'static str,
        involvement: &'static str,
        query: Option<String>,
        limit: u64,
        cursor: Option<String>,
    },
    Create {
        title: String,
        body: String,
        base: Option<String>,
        draft: bool,
        private: bool,
    },
    Update(Named, Box<Update>),
    Respond {
        named: Named,
        review_thread_id: Option<String>,
        body: Option<String>,
        resolved: Option<bool>,
    },
    Review {
        named: Named,
        verdict: &'static str,
        expected_head_sha: Option<String>,
        body: Option<String>,
        comments: Vec<ReviewComment>,
    },
    Merge {
        named: Named,
        expected_head_sha: String,
        method: Option<&'static str>,
        auto: bool,
        stack: bool,
    },
    Logs {
        named: Named,
        check: Option<String>,
        tail_lines: u64,
    },
    Rerun {
        named: Named,
        check: Option<String>,
    },
}

impl Input {
    fn only_reads(&self) -> bool {
        matches!(
            self,
            Self::ListThread { .. }
                | Self::ReadGuide(_)
                | Self::Read { .. }
                | Self::List { .. }
                | Self::Logs { .. }
        )
    }
}

/// A field of an object that declares its own fields; `None` is what only Node can word.
struct Fields<'a>(&'a Map<String, Value>);

/// `TrimmedNonEmptyString`, only as the client wrote it.
fn name(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty() && js_trim(text) == text).then(|| text.to_owned())
}

fn literal(value: &Value, allowed: &[&'static str]) -> Option<&'static str> {
    let given = value.as_str()?;
    allowed.iter().copied().find(|allowed| *allowed == given)
}

fn list<T>(
    value: &Value,
    least: usize,
    most: usize,
    item: impl Fn(&Value) -> Option<T>,
) -> Option<Vec<T>> {
    let items = value.as_array()?;
    if !(least..=most).contains(&items.len()) {
        return None;
    }
    items.iter().map(item).collect()
}

fn positive(value: &Value) -> Option<u64> {
    let number = value.as_u64()?;
    (1..=MAX_SAFE_INTEGER).contains(&number).then_some(number)
}

impl Fields<'_> {
    fn only(&self, declared: &[&str]) -> Option<()> {
        let mut names = self.0.keys();
        names
            .all(|name| declared.contains(&name.as_str()))
            .then_some(())
    }

    fn required<T>(&self, key: &str, decode: impl FnOnce(&Value) -> Option<T>) -> Option<T> {
        decode(self.0.get(key)?)
    }

    fn optional<T>(
        &self,
        key: &str,
        decode: impl FnOnce(&Value) -> Option<T>,
    ) -> Option<Option<T>> {
        match self.0.get(key) {
            None => Some(None),
            Some(value) => decode(value).map(Some),
        }
    }

    fn target(&self) -> Option<PullRequestTarget> {
        Some(PullRequestTarget {
            url: self.optional("url", name)?,
            repository: self.optional("repository", name)?,
            number: self.optional("number", positive)?,
            host: self.optional("host", name)?,
        })
    }

    fn named(&self) -> Option<Named> {
        Some(Named {
            number: self.optional("number", positive)?,
            repository: self.optional("repository", name)?,
        })
    }
}

const TARGET: [&str; 4] = ["url", "repository", "number", "host"];

fn states(value: &Value) -> Option<Vec<String>> {
    list(value, 0, usize::MAX, |state| {
        literal(state, &["open", "closed", "merged"]).map(str::to_owned)
    })
}

fn guide_target(value: &Value) -> Option<PullRequestTarget> {
    let fields = Fields(value.as_object()?);
    fields.only(&TARGET)?;
    fields.target()
}

fn review_comment(value: &Value) -> Option<ReviewComment> {
    let fields = Fields(value.as_object()?);
    fields.only(&["path", "line", "startLine", "side", "body"])?;
    let line = |value: &Value| positive(value).and_then(|line| i64::try_from(line).ok());
    let side = fields.optional("side", |side| literal(side, &["new", "old"]))?;
    Some(ReviewComment {
        path: fields.required("path", name)?,
        line: fields.required("line", line)?,
        start_line: fields.optional("startLine", line)?,
        side: match side {
            Some("old") => ReviewLineSide::Old,
            _ => ReviewLineSide::New,
        },
        body: fields.required("body", name)?,
    })
}

/// The fields a tool declares beside `environmentId`; `None` for a tool that does not run here.
fn declared(tool: &str) -> Option<&'static [&'static str]> {
    Some(match tool {
        "link_pull_request" | "unlink_pull_request" | "unwatch_pull_request" => {
            &["threadId", "url", "repository", "number", "host"]
        }
        "watch_pull_request" => &["threadId", "url", "repository", "number", "host", "until"],
        "link_pull_requests" => &["threadId", "urls"],
        "unlink_pull_requests" => &["threadId", "states"],
        "list_thread_pull_requests" => &["threadId", "states", "cursor"],
        "write_pull_request_guides" => &["pullRequests"],
        "read_pull_request_guide" => &TARGET,
        "pull_request_read" => &[
            "number",
            "repository",
            "include",
            "includeResolved",
            "cursor",
        ],
        "pull_request_list" => &["state", "involvement", "query", "limit", "cursor"],
        "pull_request_create" => &["title", "body", "base", "draft", "private"],
        "pull_request_update" => &[
            "number",
            "repository",
            "title",
            "body",
            "ready",
            "state",
            "addLabels",
            "removeLabels",
            "requestReviewers",
        ],
        "pull_request_respond" => &["number", "repository", "reviewThreadId", "body", "resolved"],
        "pull_request_review" => &[
            "number",
            "repository",
            "verdict",
            "expectedHeadSha",
            "body",
            "comments",
        ],
        "pull_request_merge" => &[
            "number",
            "repository",
            "expectedHeadSha",
            "method",
            "auto",
            "stack",
        ],
        "ci_logs" => &["number", "repository", "check", "tailLines"],
        "ci_rerun" => &["number", "repository", "check"],
        _ => return None,
    })
}

/// `None` where Node decodes, forwards or refuses the call.
pub(super) fn decode(
    tool: &str,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> Option<Input> {
    let mut own = arguments.clone();
    if let Some(environment_id) = own.shift_remove("environmentId")
        && environment_id.as_str() != Some(scope.environment_id.as_str())
    {
        return None;
    }
    let fields = Fields(&own);
    fields.only(declared(tool)?)?;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let flag = Value::as_bool;
    let thread_id = || fields.optional("threadId", name);
    let names = |value: &Value| list(value, 1, 25, name);
    Some(match tool {
        "link_pull_request" => Input::Link {
            thread_id: thread_id()?,
            target: fields.target()?,
        },
        "link_pull_requests" => Input::LinkMany {
            thread_id: thread_id()?,
            urls: fields.required("urls", |urls| list(urls, 1, usize::MAX, name))?,
        },
        "unlink_pull_request" => Input::Unlink {
            thread_id: thread_id()?,
            target: fields.target()?,
        },
        "unlink_pull_requests" => Input::UnlinkMany {
            thread_id: thread_id()?,
            states: fields.required("states", |given| states(given).filter(|it| !it.is_empty()))?,
        },
        "list_thread_pull_requests" => Input::ListThread {
            thread_id: thread_id()?,
            states: fields.optional("states", states)?,
            cursor: fields.optional("cursor", text)?,
        },
        "watch_pull_request" | "unwatch_pull_request" => Input::Watch {
            thread_id: thread_id()?,
            target: fields.target()?,
            watching: tool == "watch_pull_request",
            until: fields.optional("until", |until| literal(until, &["checks", "merged"]))?,
        },
        "write_pull_request_guides" => Input::WriteGuides(
            fields.required("pullRequests", |all| list(all, 1, 20, guide_target))?,
        ),
        "read_pull_request_guide" => Input::ReadGuide(fields.target()?),
        "pull_request_read" => {
            let sections = ["body", "checks", "threads", "comments", "diff"];
            let include = fields.optional("include", |include| {
                list(include, 0, usize::MAX, |one| literal(one, &sections))
            })?;
            Input::Read {
                named: fields.named()?,
                include: include.unwrap_or_default(),
                include_resolved: fields.optional("includeResolved", flag)?.unwrap_or(false),
                cursor: fields.optional("cursor", name)?,
            }
        }
        "pull_request_list" => {
            let state = fields.optional("state", |state| {
                literal(state, &["all", "open", "closed", "merged"])
            })?;
            let involvement = fields.optional("involvement", |involvement| {
                literal(involvement, &["all", "reviewing", "authored"])
            })?;
            let query = |value: &Value| name(value).filter(|it| it.encode_utf16().count() <= 200);
            let limit = |value: &Value| positive(value).filter(|limit| *limit <= 100);
            Input::List {
                state: state.unwrap_or("open"),
                involvement: involvement.unwrap_or("all"),
                query: fields.optional("query", query)?,
                limit: fields.optional("limit", limit)?.unwrap_or(30),
                cursor: fields.optional("cursor", name)?,
            }
        }
        "pull_request_create" => Input::Create {
            title: fields.required("title", name)?,
            body: fields.required("body", text)?,
            base: fields.optional("base", name)?,
            draft: fields.optional("draft", flag)?.unwrap_or(false),
            private: fields.optional("private", flag)?.unwrap_or(false),
        },
        "pull_request_update" => {
            let state = fields.optional("state", |state| literal(state, &["open", "closed"]))?;
            let update = Update {
                title: fields.optional("title", name)?,
                body: fields.optional("body", text)?,
                ready: fields.optional("ready", flag)?,
                state,
                add_labels: fields.optional("addLabels", names)?,
                remove_labels: fields.optional("removeLabels", names)?,
                request_reviewers: fields.optional("requestReviewers", names)?,
            };
            Input::Update(fields.named()?, Box::new(update))
        }
        "pull_request_respond" => Input::Respond {
            named: fields.named()?,
            review_thread_id: fields.optional("reviewThreadId", name)?,
            body: fields.optional("body", name)?,
            resolved: fields.optional("resolved", flag)?,
        },
        "pull_request_review" => {
            let verdicts = ["approve", "request-changes", "comment"];
            let comments = fields.optional("comments", |all| list(all, 0, 50, review_comment))?;
            Input::Review {
                named: fields.named()?,
                verdict: fields.required("verdict", |verdict| literal(verdict, &verdicts))?,
                expected_head_sha: fields.optional("expectedHeadSha", name)?,
                body: fields.optional("body", text)?,
                comments: comments.unwrap_or_default(),
            }
        }
        "pull_request_merge" => {
            let methods = ["merge", "squash", "rebase", "fast-forward"];
            Input::Merge {
                named: fields.named()?,
                expected_head_sha: fields.required("expectedHeadSha", name)?,
                method: fields.optional("method", |method| literal(method, &methods))?,
                auto: fields.optional("auto", flag)?.unwrap_or(false),
                stack: fields.optional("stack", flag)?.unwrap_or(false),
            }
        }
        "ci_logs" => {
            let tail = |value: &Value| positive(value).filter(|lines| *lines <= 2000);
            Input::Logs {
                named: fields.named()?,
                check: fields.optional("check", name)?,
                tail_lines: fields.optional("tailLines", tail)?.unwrap_or(200),
            }
        }
        "ci_rerun" => Input::Rerun {
            named: fields.named()?,
            check: fields.optional("check", name)?,
        },
        _ => return None,
    })
}

pub fn handler(tool: &str) -> Option<ToolHandler> {
    macro_rules! tools {
        ($($tool:literal),+) => {
            match tool {
                $($tool => |call| run($tool, call).boxed(),)+
                _ => return None,
            }
        };
    }
    Some(tools!(
        "link_pull_request",
        "link_pull_requests",
        "unlink_pull_request",
        "unlink_pull_requests",
        "list_thread_pull_requests",
        "watch_pull_request",
        "unwatch_pull_request",
        "write_pull_request_guides",
        "read_pull_request_guide",
        "pull_request_read",
        "pull_request_list",
        "pull_request_create",
        "pull_request_update",
        "pull_request_respond",
        "pull_request_review",
        "pull_request_merge",
        "ci_logs",
        "ci_rerun"
    ))
}

async fn run(tool: &'static str, call: ToolCall) -> ToolOutcome {
    let (Some(threads), Some(source_control), Some(pull_requests)) = (
        call.host.threads(),
        call.host.services.source_control.clone(),
        call.host.services.pull_requests.clone(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    if source_control.require_settings().is_err() {
        return ToolOutcome::DeferredTool;
    }
    let toolkit = PullRequestToolkit {
        scope: Arc::clone(&call.scope),
        threads: threads.runtime.threads.clone(),
        orchestrator: threads.runtime.orchestrator.clone(),
        pull_requests: Arc::new(pull_requests),
        links: ThreadPullRequests::over(Arc::clone(&source_control.definitions)),
        definitions: Arc::clone(&source_control.definitions),
        opens: made_services().map(|services| {
            Arc::new(ServerPullRequests::from(services)) as Arc<dyn OpensPullRequests>
        }),
    };
    toolkit.answer(tool, &call.arguments).await
}

/// What the tools work over.
pub(super) struct PullRequestToolkit<O> {
    pub scope: Arc<McpInvocationScope>,
    pub threads: Arc<dyn ThreadAccessReads>,
    pub orchestrator: O,
    pub pull_requests: Arc<dyn PullRequestTools>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    pub links: ThreadPullRequests,
    /// `None` without the Git this process runs threads with.
    pub opens: Option<Arc<dyn OpensPullRequests>>,
}

/// The thread's checkout, its project, and the PR the input names (default: the branch's).
pub(super) struct Located {
    thread: Value,
    target: ResolvedTarget,
    /// `PullRequestRef`.
    pub reference: Value,
}

/// One pull request of the guide tools.
struct Entry {
    input: PullRequestTarget,
    target: Result<ResolvedTarget, &'static str>,
    project: Option<Value>,
    caller_project: Option<Value>,
}

impl Located {
    fn identity(&self) -> Map<String, Value> {
        identity(&self.target)
    }

    fn with(&self, fields: Value) -> Value {
        with(&self.reference, fields)
    }
}

/// `reference` with the members of `fields`, a null one left out.
pub(super) fn with(reference: &Value, fields: Value) -> Value {
    let mut all = reference.clone();
    if let (Some(all), Value::Object(fields)) = (all.as_object_mut(), fields) {
        all.extend(fields.into_iter().filter(|(_, value)| !value.is_null()));
    }
    all
}

fn identity(target: &ResolvedTarget) -> Map<String, Value> {
    let mut identity = Map::new();
    identity.insert("host".into(), json!(target.host));
    identity.insert("repository".into(), json!(target.repository));
    identity.insert("number".into(), json!(target.number));
    identity.insert("url".into(), json!(target.url));
    identity
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn guide_reference(project: &Value, target: &ResolvedTarget) -> Value {
    json!({
        "projectId": project["id"],
        "host": target.host,
        "repository": target.repository,
        "number": target.number,
    })
}

/// The service error's own `detail`, else its message.
fn guide_failure_detail(error: &Value) -> String {
    error["detail"]
        .as_str()
        .map_or_else(|| error_message(error), str::to_owned)
}

/// A service's failure, worded as `fixed` where TypeScript wraps it.
fn worded(refusal: Refusal, fixed: &str) -> Stop {
    match refusal {
        Refusal::Failed(_) => refused(fixed),
        other => other.into(),
    }
}

fn target_stop(error: TargetError) -> Stop {
    match error {
        TargetError::Undecodable => Stop::DeferredTool,
        error => refused(error.message()),
    }
}

/// Node must not be asked to run again what already wrote.
fn after_write(stop: Stop) -> Stop {
    match stop {
        Stop::DeferredTool => refused(PARTLY_DONE),
        other => other,
    }
}

impl<O> PullRequestToolkit<O>
where
    O: ThreadIssueOrchestrator + Send + Sync + 'static,
{
    pub(super) async fn answer(self, tool: &str, arguments: &Map<String, Value>) -> ToolOutcome {
        let Some(input) = decode(tool, &self.scope, arguments) else {
            return ToolOutcome::DeferredTool;
        };
        let reads = input.only_reads();
        let work = async move {
            match Box::pin(self.handle(input)).await {
                Ok(value) => ToolOutcome::Success(value),
                Err(Stop::DeferredTool) => ToolOutcome::DeferredTool,
                Err(Stop::Error(message)) => ToolOutcome::ErrorText(message),
                Err(Stop::Defect) => ToolOutcome::Defect,
            }
        };
        // A write ends even when its caller goes away.
        if reads {
            work.await
        } else {
            detached(work).await
        }
    }

    async fn handle(&self, input: Input) -> Result<Value, Stop> {
        match input {
            Input::Link { thread_id, target } => self.link(thread_id, target).await,
            Input::LinkMany { thread_id, urls } => self.link_many(thread_id, urls).await,
            Input::Unlink { thread_id, target } => self.unlink(thread_id, target).await,
            Input::UnlinkMany { thread_id, states } => self.unlink_many(thread_id, states).await,
            Input::ListThread {
                thread_id,
                states,
                cursor,
            } => {
                self.check(Access::Reads).await?;
                let thread = self.require_thread(thread_id.as_deref()).await?;
                Ok(list_thread_pull_requests(
                    &self.links,
                    &thread,
                    cursor.as_deref(),
                    states.as_deref(),
                ))
            }
            Input::Watch {
                thread_id,
                target,
                watching,
                until,
            } => self.watch(thread_id, target, watching, until).await,
            Input::WriteGuides(targets) => self.write_guides(targets).await,
            Input::ReadGuide(target) => self.read_guide(target).await,
            Input::Read {
                named,
                include,
                include_resolved,
                cursor,
            } => self.read(named, include, include_resolved, cursor).await,
            Input::List {
                state,
                involvement,
                query,
                limit,
                cursor,
            } => {
                let fields = json!({
                    "state": state, "involvement": involvement, "limit": limit, "query": query,
                });
                self.list(fields, cursor).await
            }
            Input::Create {
                title,
                body,
                base,
                draft,
                private,
            } => {
                let input = NewPullRequest {
                    cwd: String::new(),
                    title,
                    body,
                    base,
                    draft,
                    private,
                };
                self.create(input).await
            }
            Input::Update(named, update) => self.update(named, *update).await,
            Input::Respond {
                named,
                review_thread_id,
                body,
                resolved,
            } => self.respond(named, review_thread_id, body, resolved).await,
            Input::Review {
                named,
                verdict,
                expected_head_sha,
                body,
                comments,
            } => {
                self.review(named, verdict, expected_head_sha, body, comments)
                    .await
            }
            Input::Merge {
                named,
                expected_head_sha,
                method,
                auto,
                stack,
            } => {
                self.merge(named, expected_head_sha, method, auto, stack)
                    .await
            }
            Input::Logs {
                named,
                check,
                tail_lines,
            } => self.logs(named, check, tail_lines).await,
            Input::Rerun { named, check } => self.rerun(named, check).await,
        }
    }

    async fn check(&self, access: Access<'_>) -> Result<Checked<'_>, Stop> {
        let checked = check_here(&access, &self.scope, self.threads.as_ref()).await;
        checked.map_err(|failure| Stop::Error(failure.message))
    }

    fn capable(&self) -> Result<(), Stop> {
        require_mcp_capability(&self.scope, McpCapability::PullRequests)
            .map(|_| ())
            .map_err(|error| Stop::Error(error.to_string()))
    }

    async fn not_found(&self, thread_id: &str, message: &str) -> Stop {
        let failure =
            thread_not_found(self.threads.as_ref(), &self.scope, thread_id, message).await;
        Stop::Error(failure.message)
    }

    async fn require_thread(&self, requested: Option<&str>) -> Result<Value, Stop> {
        self.capable()?;
        let own = self.scope.thread.as_ref();
        let own = own.map(|thread| thread.thread_id.as_str());
        let thread_id = requested.or(own).ok_or_else(|| refused(THREAD_REQUIRED))?;
        // Nothing is written yet, so Node can word a read that failed.
        let shell = self.threads.get_thread_shell(thread_id).await;
        match shell
            .map_err(|_| Stop::DeferredTool)?
            .filter(|shell| shell["deletedAt"].is_null())
        {
            Some(shell) => Ok(shell),
            None => {
                let message = format!("Thread {thread_id} was not found.");
                Err(self.not_found(thread_id, &message).await)
            }
        }
    }

    async fn project_of(&self, thread: &Value, fixed: &str) -> Result<Option<Value>, Stop> {
        let project = self
            .pull_requests
            .addressed_project(text_of(thread, "projectId"))
            .await;
        project.map_err(|refusal| worded(refusal, fixed))
    }

    fn resolve(
        &self,
        input: &PullRequestTarget,
        project: Option<&Value>,
    ) -> Result<ResolvedTarget, TargetError> {
        resolve_target(&self.definitions, &self.links, input, project)
    }

    fn is_linked(&self, links: &[Value], target: &ResolvedTarget) -> bool {
        links.iter().any(|link| {
            link["source"] != "stack-dismissed"
                && self
                    .links
                    .thread_pull_request_keys_equal(&link.into(), &target.key_source())
        })
    }

    /// Dispatches `command`, which names its thread's link; a refusal by the caller's mode limit
    /// replaces `fixed`.
    async fn dispatch(
        &self,
        checked: &Checked<'_>,
        command: Value,
        fixed: &str,
    ) -> Result<(), Stop> {
        let dispatched = checked.limited(self.orchestrator.dispatch(command)).await;
        dispatched.map_err(|_| {
            let escalation = checked.escalation_denied();
            refused(escalation.map_or_else(|| fixed.to_owned(), |failure| failure.message))
        })
    }

    fn link_command(tag: &str, thread: &Value, target: &ResolvedTarget, source: &str) -> Value {
        let thread_id = text_of(thread, "id");
        json!({
            "type": "thread.pull-request.link",
            "commandId": format!("server:{tag}:{thread_id}:{}", uuid::Uuid::new_v4()),
            "threadId": thread_id,
            "host": target.host,
            "repository": target.repository,
            "number": target.number,
            "url": target.url,
            "source": source,
        })
    }

    fn unlink_command(thread: &Value, host: &str, repository: &str, number: u64) -> Value {
        let thread_id = text_of(thread, "id");
        json!({
            "type": "thread.pull-request.unlink",
            "commandId": format!("server:mcp-pr-unlink:{thread_id}:{}", uuid::Uuid::new_v4()),
            "threadId": thread_id,
            "host": host,
            "repository": repository,
            "number": number,
        })
    }

    async fn link(
        &self,
        thread_id: Option<String>,
        input: PullRequestTarget,
    ) -> Result<Value, Stop> {
        let named = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &named })
            .await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        let project = self.project_of(&thread, LINK_FAILED).await?;
        let target = self
            .resolve(&input, project.as_ref())
            .map_err(target_stop)?;
        let links = self.links.thread_pull_requests_of(&thread);
        let existing = links.iter().find(|link| {
            self.links
                .thread_pull_request_keys_equal(&(*link).into(), &target.key_source())
        });
        let already_linked = existing.is_some_and(|link| link["source"] != "stack-dismissed");
        if !already_linked {
            let command = Self::link_command("mcp-pr-link", &thread, &target, "agent");
            self.dispatch(&checked, command, LINK_FAILED).await?;
        }
        let mut result = identity(&target);
        result.insert("alreadyLinked".into(), json!(already_linked));
        if thread["lineage"]["relationshipToParent"] == "subagent" {
            result.insert("next".into(), json!(CHILD_PULL_REQUEST_REPORT_NEXT));
        }
        Ok(Value::Object(result))
    }

    async fn create(&self, mut input: NewPullRequest) -> Result<Value, Stop> {
        let checked = self.check(Access::WritesWithCapability).await?;
        let thread = self.require_thread(None).await?;
        let project = self.project_of(&thread, PROJECT_UNREADABLE).await?;
        let project = project.ok_or_else(|| refused(project_not_found("")))?;
        let own_checkout = thread["worktreePath"].as_str();
        input.cwd = own_checkout
            .or(project["workspaceRoot"].as_str())
            .ok_or(Stop::DeferredTool)?
            .to_owned();
        let opens = self.opens.as_ref().ok_or(Stop::DeferredTool)?;
        let opened = opens.open(&input).await?;
        let pull_request = opened.pull_request;
        if input.draft && !(pull_request.created && opened.creates_drafts) {
            self.draft(&input.cwd, &project, &pull_request).await?;
        }
        let url = pull_request.url.ok_or_else(|| refused(NOT_LISTED_YET))?;
        let named = PullRequestTarget {
            url: Some(url),
            ..PullRequestTarget::default()
        };
        let target = self.resolve(&named, Some(&project));
        let target = target.map_err(|error| after_write(target_stop(error)))?;
        if !self.is_linked(&self.links.thread_pull_requests_of(&thread), &target) {
            let command = Self::link_command("mcp-pr-create", &thread, &target, "created");
            self.dispatch(&checked, command, LINK_FAILED).await?;
        }
        let mut result = identity(&target);
        result.insert("created".into(), json!(pull_request.created));
        if thread["lineage"]["relationshipToParent"] == "subagent" {
            result.insert("next".into(), json!(CHILD_PULL_REQUEST_REPORT_NEXT));
        }
        Ok(Value::Object(result))
    }

    /// `draftOpened`: a retry after a failed draft finds the PR it opened, so an open one is
    /// checked too.
    async fn draft(
        &self,
        cwd: &str,
        project: &Value,
        pull_request: &OpenedPullRequest,
    ) -> Result<(), Stop> {
        let fail = |detail: &str| refused(StepError::manager(OPERATION, cwd, detail).message);
        let identity = identity_of(Some(project)).unwrap_or(None);
        let encoded = pull_request.encode();
        let key = created_pull_request_key(&self.definitions, &encoded, identity.as_ref());
        let key = key.ok_or_else(|| {
            fail("Opened the pull request, but the host does not list it yet to make it a draft.")
        })?;
        let reference = json!({
            "projectId": project["id"],
            "host": key.host,
            "repository": key.repository,
            "number": key.number,
        });
        let ask = |method, fields| self.pull_requests.call(method, with(&reference, fields));
        let drafted = async {
            if !pull_request.created {
                let summary = ask("pullRequests.summary", json!({ "allowStale": false })).await?;
                if summary["isDraft"] == true {
                    return Ok(());
                }
            }
            ask("pullRequests.runAction", json!({ "action": "draft" }))
                .await
                .map(|_| ())
        };
        drafted.await.map_err(|refusal| {
            let message = match refusal {
                Refusal::Defect => return Stop::Defect,
                Refusal::Failed(error) => error_message(&error),
                // The pull request is open, so Node must not be asked to open it again.
                Refusal::Node => PARTLY_DONE.to_owned(),
            };
            fail(&format!(
                "Opened the pull request, but could not make it a draft: {message}"
            ))
        })
    }

    async fn link_many(&self, thread_id: Option<String>, urls: Vec<String>) -> Result<Value, Stop> {
        let named = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &named })
            .await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        let mut targets: Vec<ResolvedTarget> = Vec::new();
        let mut invalid_urls = Vec::new();
        for url in urls {
            let input = PullRequestTarget {
                url: Some(url.clone()),
                ..PullRequestTarget::default()
            };
            match self.resolve(&input, None) {
                Err(_) => invalid_urls.push(url),
                Ok(target) => {
                    let seen = targets.iter().any(|seen| {
                        self.links.thread_pull_request_keys_equal(
                            &seen.key_source(),
                            &target.key_source(),
                        )
                    });
                    if !seen {
                        targets.push(target);
                    }
                }
            }
        }
        let links = self.links.thread_pull_requests_of(&thread);
        let (already_linked, fresh): (Vec<_>, Vec<_>) = targets
            .iter()
            .partition(|target| self.is_linked(&links, target));
        for target in &fresh {
            let command = Self::link_command("mcp-pr-link", &thread, target, "agent");
            self.dispatch(&checked, command, LINK_FAILED).await?;
        }
        let by_repository = |targets: &[&ResolvedTarget]| {
            let mut groups: IndexMap<(&str, &str), Vec<u64>> = IndexMap::new();
            for target in targets {
                let key = (target.host.as_str(), target.repository.as_str());
                groups.entry(key).or_default().push(target.number);
            }
            let groups = groups.into_iter().map(|((host, repository), numbers)| {
                json!({ "host": host, "repository": repository, "numbers": numbers })
            });
            Value::Array(groups.collect())
        };
        let mut result = Map::new();
        result.insert("linked".into(), by_repository(&fresh));
        result.insert("alreadyLinked".into(), by_repository(&already_linked));
        result.insert("linkedCount".into(), json!(targets.len()));
        if !invalid_urls.is_empty() {
            result.insert("invalidUrls".into(), json!(invalid_urls));
        }
        if thread["lineage"]["relationshipToParent"] == "subagent" {
            result.insert("next".into(), json!(CHILD_PULL_REQUEST_REPORT_NEXT));
        }
        Ok(Value::Object(result))
    }

    async fn unlink(
        &self,
        thread_id: Option<String>,
        input: PullRequestTarget,
    ) -> Result<Value, Stop> {
        let named = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &named })
            .await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        let project = self.project_of(&thread, UNLINK_FAILED).await?;
        let target = self
            .resolve(&input, project.as_ref())
            .map_err(target_stop)?;
        let linked = self.is_linked(&self.links.thread_pull_requests_of(&thread), &target);
        if linked {
            let command =
                Self::unlink_command(&thread, &target.host, &target.repository, target.number);
            self.dispatch(&checked, command, UNLINK_FAILED).await?;
        }
        Ok(json!({
            "host": target.host,
            "repository": target.repository,
            "number": target.number,
            "wasLinked": linked,
        }))
    }

    async fn unlink_many(
        &self,
        thread_id: Option<String>,
        states: Vec<String>,
    ) -> Result<Value, Stop> {
        let named = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &named })
            .await?;
        let thread = self.require_thread(thread_id.as_deref()).await?;
        let visible = visible_thread_pull_requests(&self.links.thread_pull_requests_of(&thread));
        let matching: Vec<_> = visible
            .iter()
            .filter_map(|link| {
                let state = link["snapshot"]["state"].as_str()?;
                states.iter().any(|wanted| wanted == state).then(|| {
                    let source = ThreadPullRequestKeySource::from(link);
                    let key = self.links.normalize_thread_pull_request_key(&source);
                    (key, state)
                })
            })
            .collect();
        for (key, _) in &matching {
            let command = Self::unlink_command(&thread, &key.host, &key.repository, key.number);
            self.dispatch(&checked, command, UNLINK_FAILED).await?;
        }
        // Numbers grouped by repository and state keep a large batch's result small.
        let mut groups: IndexMap<(&str, &str, &str), Vec<u64>> = IndexMap::new();
        for (key, state) in &matching {
            let group = (key.host.as_str(), key.repository.as_str(), *state);
            groups.entry(group).or_default().push(key.number);
        }
        let unlinked: Vec<Value> = groups
            .into_iter()
            .map(|((host, repository, state), numbers)| {
                json!({
                    "host": host, "repository": repository, "state": state, "numbers": numbers,
                })
            })
            .collect();
        Ok(json!({
            "unlinked": unlinked,
            "unlinkedCount": matching.len(),
            "remaining": visible.len() - matching.len(),
        }))
    }

    async fn watch(
        &self,
        thread_id: Option<String>,
        target: PullRequestTarget,
        watching: bool,
        until: Option<&str>,
    ) -> Result<Value, Stop> {
        let named = [thread_id.as_deref()];
        let checked = self
            .check(Access::WritesThreads { threads: &named })
            .await?;
        self.capable()?;
        let own = self.scope.thread.as_ref();
        let own = own.map(|thread| thread.thread_id.as_str());
        let thread_id = thread_id
            .as_deref()
            .or(own)
            .ok_or_else(|| refused(THREAD_REQUIRED))?;
        let service = PullRequestWatchService {
            orchestrator: &self.orchestrator,
            pull_requests: self.pull_requests.as_ref(),
            definitions: &self.definitions,
            links: &self.links,
        };
        let input = SetWatching {
            thread_id,
            target: &target,
            watching,
            until,
        };
        let watched = checked.limited(service.set_watching(input)).await;
        let mut result = match watched {
            Ok(result) => result,
            Err(WatchStop::ThreadNotFound(thread_id)) => {
                let message = format!("Thread {thread_id} was not found.");
                return Err(self.not_found(&thread_id, &message).await);
            }
            Err(WatchStop::Stop(stop)) => {
                let escalation = checked.escalation_denied();
                return Err(escalation.map_or(stop, |failure| Stop::Error(failure.message)));
            }
        };
        let next = match result.get("state").and_then(Value::as_str) {
            Some(state) => Some(already_ended_watch_next(state)),
            None => result
                .get("checksState")
                .is_some_and(|state| state == "passing")
                .then(|| CHECKS_ALREADY_PASSED_WATCH_NEXT.to_owned()),
        };
        if let Some(next) = next {
            result.insert("next".into(), json!(next));
        }
        Ok(Value::Object(result))
    }

    /// `projectForPullRequest`: `preferred` when it is a checkout of the repository, else the
    /// first project that is.
    fn project_for_pull_request<'p>(
        &self,
        projects: &'p [Value],
        host: &str,
        repository: &str,
        preferred: Option<&'p Value>,
    ) -> Option<&'p Value> {
        let matches = |project: &&Value| {
            let own = identity_of(Some(project)).ok().flatten();
            let tracked: Vec<_> = serde_json::from_value(
                project
                    .get("trackedRepositories")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .unwrap_or_default();
            let reference = PullRequestRef {
                project_id: text_of(project, "id").to_owned(),
                host: Some(host.to_owned()),
                repository: repository.to_owned(),
                number: 1,
            };
            own.into_iter().chain(tracked).any(|identity| {
                let own = pull_request_sync_key(&self.definitions, &reference, Some(&identity));
                own.is_some_and(|own| {
                    own_pull_request_repositories(&self.definitions, Some(&identity))
                        .iter()
                        .any(|it| own.host == it.host && own.repository == it.repository)
                })
            })
        };
        preferred
            .filter(matches)
            .or_else(|| projects.iter().find(matches))
    }

    async fn locate_all(&self, inputs: Vec<PullRequestTarget>) -> Result<Vec<Entry>, Stop> {
        self.capable()?;
        let caller_thread = match &self.scope.thread {
            None => None,
            Some(thread) => {
                let shell = self.threads.get_thread_shell(&thread.thread_id).await;
                shell.ok().flatten()
            }
        };
        let known = self.pull_requests.project_shells().await;
        let known = known.map_err(|refusal| worded(refusal, LIST_FAILED))?;
        let caller_project = match &caller_thread {
            None => None,
            Some(thread) => self.project_of(thread, LIST_FAILED).await?,
        };
        let caller = caller_project.as_ref();
        inputs
            .into_iter()
            .map(|input| {
                // A pull request named by host and repository builds its URL through the project
                // that holds it, which need not be the caller's.
                let url_project = match (&input.url, &input.host, &input.repository) {
                    (None, Some(host), Some(repository)) => self
                        .project_for_pull_request(&known, host, repository, caller)
                        .or(caller),
                    _ => caller,
                };
                let target = match self.resolve(&input, url_project) {
                    Ok(target) => Ok(target),
                    Err(TargetError::Undecodable) => return Err(Stop::DeferredTool),
                    Err(error) => Err(error.message()),
                };
                let project = target.as_ref().ok().and_then(|target| {
                    let (host, repository) = (&target.host, &target.repository);
                    self.project_for_pull_request(&known, host, repository, caller)
                });
                Ok(Entry {
                    project: project.cloned(),
                    caller_project: caller_project.clone(),
                    input,
                    target,
                })
            })
            .collect()
    }

    async fn write_guides(&self, inputs: Vec<PullRequestTarget>) -> Result<Value, Stop> {
        self.check(Access::WritesWithCapability).await?;
        let located = self.locate_all(inputs).await?;
        self.pull_requests.guides_ready().await?;
        // Collected first: a lazy `map` over borrowed futures cannot be spawned.
        let writes: Vec<BoxFuture<'_, Value>> = located
            .into_iter()
            .map(|entry| self.write_guide(entry).boxed())
            .collect();
        let guides: Vec<Value> = stream::iter(writes).buffered(4).collect().await;
        Ok(json!({ "guides": guides }))
    }

    async fn write_guide(&self, entry: Entry) -> Value {
        let failed = |mut identity: Map<String, Value>, detail: String| {
            identity.insert("outcome".into(), json!("failed"));
            identity.insert("detail".into(), json!(detail));
            Value::Object(identity)
        };
        let target = match entry.target {
            Ok(target) => target,
            Err(failure) => {
                let input = entry.input;
                let mut named = Map::new();
                named.insert("host".into(), json!(input.host.unwrap_or_default()));
                let repository = input.repository.unwrap_or_default();
                named.insert("repository".into(), json!(repository));
                named.insert("number".into(), json!(input.number.unwrap_or(0)));
                named.insert("url".into(), json!(input.url.unwrap_or_default()));
                return failed(named, failure.to_owned());
            }
        };
        let Some(project) = entry.project else {
            return failed(identity(&target), project_not_found(&target.repository));
        };
        let reference = guide_reference(&project, &target);
        match self.pull_requests.generate_guide(reference).await {
            Ok(run) => {
                let mut result = identity(&target);
                let outcome = if run["started"] == true {
                    "started"
                } else {
                    "running"
                };
                result.insert("outcome".into(), json!(outcome));
                result.insert("detail".into(), Value::Null);
                Value::Object(result)
            }
            Err(Refusal::Failed(error)) => failed(identity(&target), guide_failure_detail(&error)),
            Err(_) => {
                let detail = "The pull request could not be read. Try again.".to_owned();
                failed(identity(&target), detail)
            }
        }
    }

    async fn read_guide(&self, input: PullRequestTarget) -> Result<Value, Stop> {
        self.check(Access::Reads).await?;
        let repository = input.repository.clone().unwrap_or_default();
        let mut located = self.locate_all(vec![input]).await?;
        let entry = located.pop().ok_or(Stop::Defect)?;
        let target = entry.target.map_err(refused)?;
        // Hosts readable without a checkout (GitHub, Bitbucket, Forgejo) are read through the
        // caller's project; `PullRequestService` decides whether the host allows that.
        let without_project = entry.project.is_none();
        let Some(project) = entry.project.or(entry.caller_project) else {
            let named = if target.repository.is_empty() {
                &repository
            } else {
                &target.repository
            };
            return Err(refused(project_not_found(named)));
        };
        self.pull_requests.guides_ready().await?;
        let reference = guide_reference(&project, &target);
        let answer = self.pull_requests.read_guide(reference).await;
        let answer = answer.map_err(|refusal| match refusal {
            Refusal::Failed(error)
                if without_project
                    && error["_tag"] == "PullRequestUnavailableError"
                    && matches!(
                        error["reason"].as_str(),
                        Some("provider-unsupported" | "repository-without-project")
                    ) =>
            {
                refused(project_not_found(&target.repository))
            }
            Refusal::Failed(error) => refused(guide_failure_detail(&error)),
            other => other.into(),
        })?;
        let guide = &answer["guide"];
        let current = &answer["currentHeadSha"];
        let stale = !guide.is_null() && !current.is_null() && guide["headSha"] != *current;
        let mut result = identity(&target);
        result.insert("guide".into(), guide.clone());
        result.insert("run".into(), answer["run"].clone());
        result.insert("currentHeadSha".into(), current.clone());
        result.insert("stale".into(), json!(stale));
        Ok(Value::Object(result))
    }

    /// The thread, its project and the pull request `named` names.
    async fn locate(&self, named: &Named) -> Result<Located, Stop> {
        let thread = self.require_thread(None).await?;
        let project = self
            .pull_requests
            .addressed_project(text_of(&thread, "projectId"))
            .await
            .map_err(Stop::from)?;
        let Some(project) = project else {
            let repository = named.repository.as_deref().unwrap_or_default();
            return Err(refused(project_not_found(repository)));
        };
        // Status sync sets `branchPullRequest` later, so a PR this thread just opened counts too,
        // unless it is another branch's.
        let opened = thread["branchPullRequest"]
            .is_null()
            .then(|| {
                let links = self.links.thread_pull_requests_of(&thread);
                links.into_iter().rev().find(|link| {
                    link["source"] == "created"
                        && (link["snapshot"].is_null()
                            || link["snapshot"]["headBranch"] == thread["branch"])
                })
            })
            .flatten();
        let branch = Some(&thread["branchPullRequest"])
            .filter(|linked| !linked.is_null())
            .or(opened.as_ref());
        let identity = identity_of(Some(&project)).map_err(target_stop)?;
        let selector = identity.map(|identity| RepositorySelectorIdentity {
            provider: identity.provider,
            display_name: identity.display_name,
            owner: identity.owner,
            name: identity.name,
        });
        let wanted = match (named.number, branch) {
            (Some(number), _) => {
                let repository = named
                    .repository
                    .clone()
                    .or_else(|| self.definitions.repository_selector(selector.as_ref()));
                (number, repository)
            }
            (None, Some(linked)) => (
                linked["number"].as_u64().ok_or(Stop::DeferredTool)?,
                linked["repository"].as_str().map(str::to_owned),
            ),
            (None, None) => return Err(refused(BRANCH_HAS_NONE)),
        };
        let input = PullRequestTarget {
            number: Some(wanted.0),
            repository: wanted.1,
            ..PullRequestTarget::default()
        };
        let target = self.resolve(&input, Some(&project)).map_err(target_stop)?;
        let reference = guide_reference(&project, &target);
        let unsynced = opened
            .as_ref()
            .is_some_and(|link| link["snapshot"].is_null());
        if named.number.is_none() && unsynced {
            // Not synced yet, so only the host knows which branch it was opened from.
            let summary = self
                .pull_requests
                .call("pullRequests.summary", reference.clone())
                .await?;
            if summary["headBranch"] != thread["branch"] {
                return Err(refused(BRANCH_HAS_NONE));
            }
        }
        Ok(Located {
            thread,
            target,
            reference,
        })
    }

    async fn read(
        &self,
        named: Named,
        include: Vec<&'static str>,
        include_resolved: bool,
        cursor: Option<String>,
    ) -> Result<Value, Stop> {
        self.check(Access::Reads).await?;
        let cursor = cursor.as_deref().map(ReadCursor::decode).transpose()?;
        let located = self.locate(&named).await?;
        // A cursor continues the one section it came from, with that read's options.
        let sections = cursor.as_ref().map_or(include, ReadCursor::sections);
        let include_resolved = match &cursor {
            Some(ReadCursor::Conversation {
                include_resolved, ..
            }) => *include_resolved,
            _ => include_resolved,
        };
        let read = read_sections(
            self.pull_requests.as_ref(),
            &located.reference,
            &sections,
            include_resolved,
            cursor.as_ref(),
        )
        .await?;
        let mut result = located.identity();
        result.extend(read);
        Ok(Value::Object(result))
    }

    async fn list(&self, mut input: Value, cursor: Option<String>) -> Result<Value, Stop> {
        self.check(Access::Reads).await?;
        let thread = self.require_thread(None).await?;
        input["projectId"] = thread["projectId"].clone();
        if let Some(cursor) = cursor {
            input["cursors"] = decode_list_cursors(&cursor)?;
        }
        let input = with(&json!({}), input);
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .map(|query| query.trim().to_lowercase())
            .filter(|query| !query.is_empty());
        let listed = self.pull_requests.call("pullRequests.list", input).await?;
        let entries = listed["entries"].as_array().map(Vec::as_slice);
        let entries = entries.unwrap_or_default();
        let failure = listed["errors"].get(0);
        if let (true, Some(failure)) = (entries.is_empty(), failure) {
            return Err(refused(text_of(failure, "message")));
        }
        let unsearched_hosts: Vec<String> = listed["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|provider| {
                provider.get("searchesOnHost").and_then(Value::as_bool) == Some(false)
            })
            .filter_map(|provider| provider["host"].as_str().map(str::to_owned))
            .collect();
        let entries: Vec<&Value> = entries
            .iter()
            .filter(|entry| {
                let Some(query) = query.as_deref() else {
                    return true;
                };
                let host = entry["host"].as_str().unwrap_or_default();
                if !unsearched_hosts.iter().any(|unsearched| unsearched == host) {
                    return true;
                }
                let title = entry["title"].as_str().unwrap_or_default().to_lowercase();
                let number = entry["number"].to_string().to_lowercase();
                let author = entry["author"]["login"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase();
                title.contains(query)
                    || author.contains(query)
                    || number.contains(query.trim_start_matches('#'))
            })
            .collect();
        let pull_requests: Vec<Value> = entries
            .iter()
            .map(|entry| {
                json!({
                    "number": entry["number"],
                    "title": entry["title"],
                    "url": entry["url"],
                    "author": entry["author"]["login"],
                    "headBranch": entry["headBranch"],
                    "baseBranch": entry["baseBranch"],
                    "state": entry["state"],
                    "isDraft": entry["isDraft"],
                    "reviewDecision": entry["reviewDecision"],
                    "checksState": entry["checksState"],
                    "updatedAt": entry["updatedAt"],
                })
            })
            .collect();
        let next = listed["nextCursors"]
            .as_object()
            .filter(|cursors| !cursors.is_empty())
            .map(|_| super::read::encode_cursor(&listed["nextCursors"]));
        let mut result = json!({
            "pullRequests": pull_requests,
            "truncated": listed["truncated"],
            "nextCursor": next,
        });
        if query.is_some() && !unsearched_hosts.is_empty() {
            let more = listed["truncated"] == true || next.is_some();
            let hosts = unsearched_hosts.join(", ");
            result["note"] = json!(if more {
                format!(
                    "query was only checked on the PRs in this page for {hosts}, which cannot search PRs. More PRs may match: follow nextCursor."
                )
            } else {
                format!("query was checked in this process for {hosts}, which cannot search PRs.")
            });
        }
        Ok(result)
    }

    /// A login or org/team, matched to the host's own reviewer id.
    async fn reviewer_named(&self, located: &Located, name: &str) -> Result<Value, Stop> {
        let input = located.with(json!({ "query": name }));
        let answer = self
            .pull_requests
            .call("pullRequests.reviewerCandidates", input)
            .await?;
        let wanted = name.to_lowercase();
        let candidates = answer["candidates"].as_array().into_iter().flatten();
        let found = candidates.into_iter().find(|candidate| {
            text_of(candidate, "login").to_lowercase() == wanted
                || text_of(candidate, "id").to_lowercase() == wanted
        });
        let found = found.ok_or_else(|| {
            refused(format!(
                "No reviewer named {name} can be requested on this PR."
            ))
        })?;
        Ok(json!({ "id": found["id"], "kind": found["kind"] }))
    }

    async fn update(&self, named: Named, input: Update) -> Result<Value, Stop> {
        self.check(Access::WritesWithCapability).await?;
        let Update {
            title,
            body,
            ready,
            state,
            add_labels,
            remove_labels,
            request_reviewers,
        } = input;
        if title.is_none()
            && body.is_none()
            && ready.is_none()
            && state.is_none()
            && add_labels.is_none()
            && remove_labels.is_none()
            && request_reviewers.is_none()
        {
            return Err(refused(
                "Pass title, body, ready, state, addLabels, removeLabels, or requestReviewers.",
            ));
        }
        let located = self.locate(&named).await?;
        let mut writes = Vec::new();
        if title.is_some() || body.is_some() {
            let fields = json!({ "title": title, "body": body });
            writes.push(("pullRequests.update", located.with(fields)));
        }
        for (labels, applied) in [(add_labels, true), (remove_labels, false)] {
            if let Some(labels) = labels {
                let fields = json!({ "labels": labels, "applied": applied });
                writes.push(("pullRequests.setLabels", located.with(fields)));
            }
        }
        let mut actions = Vec::new();
        if let Some(ready) = ready {
            actions.push(if ready { "ready" } else { "draft" });
        }
        if let Some(state) = state {
            actions.push(if state == "closed" { "close" } else { "reopen" });
        }
        let actions: Vec<_> = actions
            .into_iter()
            .map(|action| {
                let input = located.with(json!({ "action": action }));
                ("pullRequests.runAction", input)
            })
            .collect();
        // Asked before the first write, after which Node cannot take the call over.
        let reviewers = request_reviewers.unwrap_or_default();
        let held = writes
            .iter()
            .chain(&actions)
            .all(|(method, input)| decode_payload(method, input).is_some())
            && reviewers.iter().all(|name| {
                let input = located.with(json!({ "query": name }));
                decode_payload("pullRequests.reviewerCandidates", &input).is_some()
            });
        if !held {
            return Err(Stop::DeferredTool);
        }
        let mut wrote = false;
        for (method, input) in writes {
            self.write(method, input, &mut wrote).await?;
        }
        if !reviewers.is_empty() {
            let mut found = Vec::new();
            for name in &reviewers {
                let reviewer = self.reviewer_named(&located, name).await;
                found.push(reviewer.map_err(
                    |stop| {
                        if wrote { after_write(stop) } else { stop }
                    },
                )?);
            }
            let input = located.with(json!({ "reviewers": found, "requested": true }));
            self.write("pullRequests.requestReviewers", input, &mut wrote)
                .await?;
        }
        for (method, input) in actions {
            self.write(method, input, &mut wrote).await?;
        }
        Ok(Value::Object(located.identity()))
    }

    async fn write(
        &self,
        method: &'static str,
        input: Value,
        wrote: &mut bool,
    ) -> Result<(), Stop> {
        let written = self.pull_requests.call(method, input).await;
        written.map_err(|refusal| {
            let stop = Stop::from(refusal);
            if *wrote { after_write(stop) } else { stop }
        })?;
        *wrote = true;
        Ok(())
    }

    async fn respond(
        &self,
        named: Named,
        review_thread_id: Option<String>,
        body: Option<String>,
        resolved: Option<bool>,
    ) -> Result<Value, Stop> {
        self.check(Access::WritesWithCapability).await?;
        if body.is_none() && (review_thread_id.is_none() || resolved.is_none()) {
            return Err(refused("Pass body, or reviewThreadId with resolved."));
        }
        if review_thread_id.is_none() && resolved.is_some() {
            return Err(refused("resolved needs reviewThreadId."));
        }
        let located = self.locate(&named).await?;
        let reply = body.as_ref().map(|body| {
            let method = if review_thread_id.is_some() {
                "pullRequests.replyToThread"
            } else {
                "pullRequests.comment"
            };
            let fields = json!({ "threadId": review_thread_id, "body": body });
            (method, located.with(fields))
        });
        let resolution = review_thread_id
            .as_ref()
            .zip(resolved)
            .map(|(id, resolved)| {
                let fields = json!({ "threadId": id, "resolved": resolved });
                ("pullRequests.setThreadResolution", located.with(fields))
            });
        let held = reply
            .iter()
            .chain(&resolution)
            .all(|(method, input)| decode_payload(method, input).is_some());
        if !held {
            return Err(Stop::DeferredTool);
        }
        if let Some((method, input)) = reply {
            self.pull_requests.call(method, input).await?;
        }
        if let Some((method, input)) = resolution {
            let set = self.pull_requests.call(method, input).await;
            set.map_err(|refusal| {
                if body.is_none() {
                    return Stop::from(refusal);
                }
                // A retry with the body would post the reply twice.
                let message = match Stop::from(refusal) {
                    Stop::Error(message) => message,
                    _ => PARTLY_DONE.to_owned(),
                };
                refused(format!(
                    "The reply was posted, but setting resolved failed: {message} Retry without body."
                ))
            })?;
        }
        let mut result = located.identity();
        result.insert("replied".into(), json!(body.is_some()));
        result.insert("resolved".into(), json!(resolved));
        Ok(Value::Object(result))
    }

    /// Line comments placed by the PR's diff, which says whether each line was added, removed, or
    /// kept.
    async fn review_comments(
        &self,
        reference: &Value,
        comments: &[ReviewComment],
    ) -> Result<Vec<Value>, Stop> {
        let mut placed: Vec<Option<Value>> = vec![None; comments.len()];
        // Comments whose end line some page showed, so a failure names the line that is missing.
        let mut line_shown = vec![false; comments.len()];
        let mut cursor = Value::Null;
        for _ in 0..REVIEW_DIFF_PAGES {
            if placed.iter().all(Option::is_some) {
                break;
            }
            let input = with(reference, json!({ "cursor": cursor }));
            let diff = self.pull_requests.diff(input).await?;
            let patch = text_of(&diff, "patch");
            for ((comment, placed), shown) in comments.iter().zip(&mut placed).zip(&mut line_shown)
            {
                if placed.is_some() {
                    continue;
                }
                let at = |line| review_position_in_patch(patch, &comment.path, line, comment.side);
                let position = at(comment.line);
                let start = comment.start_line.map(at);
                *shown |= position.is_some();
                let (Some(position), false) = (position, matches!(start, Some(None))) else {
                    continue;
                };
                let fields = json!({
                    "path": comment.path,
                    "position": position,
                    "startPosition": start.flatten(),
                    "body": comment.body,
                });
                *placed = Some(with(&json!({}), fields));
            }
            cursor = diff["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        let missing = comments
            .iter()
            .zip(&placed)
            .zip(&line_shown)
            .find(|((_, placed), _)| placed.is_none());
        if let Some(((missing, _), shown)) = missing {
            let line = missing
                .start_line
                .filter(|_| *shown)
                .unwrap_or(missing.line);
            let side = match missing.side {
                ReviewLineSide::Old => "old",
                ReviewLineSide::New => "new",
            };
            return Err(refused(format!(
                "{} line {line} ({side} side) is not in this PR's diff. Comment on a changed line or one shown around it.",
                missing.path
            )));
        }
        Ok(placed.into_iter().flatten().collect())
    }

    async fn review(
        &self,
        named: Named,
        verdict: &str,
        expected_head_sha: Option<String>,
        body: Option<String>,
        comments: Vec<ReviewComment>,
    ) -> Result<Value, Stop> {
        self.check(Access::WritesWithCapability).await?;
        if verdict == "approve" && expected_head_sha.is_none() {
            return Err(refused(
                "Approving needs expectedHeadSha: the headSha pull_request_read reported for the commits you reviewed.",
            ));
        }
        let located = self.locate(&named).await?;
        let comments = self.review_comments(&located.reference, &comments).await?;
        let input = located.with(json!({
            "verdict": verdict,
            "body": body.unwrap_or_default(),
            "comments": comments,
            "expectedHeadSha": expected_head_sha,
        }));
        self.pull_requests
            .call("pullRequests.submitReview", input)
            .await?;
        Ok(Value::Object(located.identity()))
    }

    /// Layers below the target are pinned to the heads read here; the host refuses if any moved.
    async fn stack_merge_scope(
        &self,
        located: &Located,
        expected_head_sha: &str,
    ) -> Result<(Value, Vec<Value>), Stop> {
        let stack = self
            .pull_requests
            .fresh_stack(located.reference.clone())
            .await?;
        let number = located.target.number;
        let layers = stack["layers"].as_array().map(Vec::as_slice);
        let layers = layers.unwrap_or_default();
        let end = layers.iter().position(|layer| layer["number"] == number);
        let Some(end) = end else {
            return Err(refused(format!(
                "PR #{number} is not in a stack this host can merge. Merge it without stack."
            )));
        };
        let mut heads = Vec::new();
        for layer in layers.iter().take(end + 1) {
            if layer["state"] == "merged" {
                continue;
            }
            let own = layer["headSha"].as_str();
            let head = if layer["number"] != number {
                own
            } else {
                own.filter(|head| is_head_sha(head, expected_head_sha))
                    .or(Some(expected_head_sha))
            };
            let Some(head) = head else {
                return Err(refused(format!(
                    "The host did not report PR #{}'s head, so the stack cannot be pinned. Try again.",
                    layer["number"]
                )));
            };
            heads.push(json!({ "number": layer["number"], "headSha": head }));
        }
        Ok((stack["number"].clone(), heads))
    }

    async fn merge(
        &self,
        named: Named,
        expected_head_sha: String,
        method: Option<&str>,
        auto: bool,
        stack: bool,
    ) -> Result<Value, Stop> {
        self.check(Access::WritesWithCapability).await?;
        let located = self.locate(&named).await?;
        let scope = if stack {
            Some(self.stack_merge_scope(&located, &expected_head_sha).await?)
        } else {
            None
        };
        let (stack_number, heads) = scope.unzip();
        let input = located.with(json!({
            "action": if auto { "enable-auto-merge" } else { "merge" },
            "expectedHeadSha": expected_head_sha,
            "mergeMethod": method,
            "stackNumber": stack_number,
            "expectedStackHeads": heads,
        }));
        self.pull_requests
            .call("pullRequests.runAction", input)
            .await?;
        let fresh = located.with(json!({ "allowStale": false }));
        let after = self
            .pull_requests
            .call("pullRequests.summary", fresh)
            .await
            .map_err(|refusal| match Stop::from(refusal) {
                Stop::DeferredTool => refused(MERGE_SENT),
                other => other,
            })?;
        let mut result = located.identity();
        result.insert("state".into(), after["state"].clone());
        Ok(Value::Object(result))
    }

    async fn logs(
        &self,
        named: Named,
        check: Option<String>,
        tail_lines: u64,
    ) -> Result<Value, Stop> {
        self.check(Access::Reads).await?;
        let located = self.locate(&named).await?;
        let input = located.with(json!({ "tailLines": tail_lines, "check": check }));
        let checks = self.pull_requests.check_logs(input).await?;
        let mut result = located.identity();
        let shown = ["name", "url", "log", "truncated", "detail"];
        result.insert("checks".into(), checks_shown(&checks, &shown));
        Ok(Value::Object(result))
    }

    async fn rerun(&self, named: Named, check: Option<String>) -> Result<Value, Stop> {
        self.check(Access::WritesWithCapability).await?;
        let located = self.locate(&named).await?;
        let input = located.with(json!({ "check": check }));
        let checks = self.pull_requests.rerun_checks(input).await?;
        // Like a push, a rerun makes a watch's finished checks stale, so the thread keeps working
        // until a read sees them run. The rerun already happened, so a failed reopen only logs.
        let links = self.links.thread_pull_requests_of(&located.thread);
        if checks.iter().any(|check| check["rerun"] == true)
            && links
                .iter()
                .any(|link| !link["watch"]["checksPending"].is_null())
        {
            let thread_id = text_of(&located.thread, "id");
            let command = json!({
                "type": "thread.pull-request-watch.checks-reopen",
                "commandId": format!("server:mcp-ci-rerun-checks:{thread_id}:{}", uuid::Uuid::new_v4()),
                "threadId": thread_id,
            });
            if self.orchestrator.dispatch(command).await.is_err() {
                tracing::warn!("reopening a watch's checks after a rerun failed");
            }
        }
        let mut result = located.identity();
        let shown = ["name", "rerun", "detail"];
        result.insert("checks".into(), checks_shown(&checks, &shown));
        Ok(Value::Object(result))
    }
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
