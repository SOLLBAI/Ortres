#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings;
use ortres_shared::server_settings::{ServerProvider, ServerSettings};
use pretty_assertions::assert_eq;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::*;
use crate::issue::issue_service::host_accounts::{
    IssueCommentInput, IssueCreateInput, IssueDetail, IssueRef, IssueSetStateInput,
    ResolvedIssueUrl,
};
use crate::issue::issue_service::{IssueListInput, IssueListResult, IssueScopeRef};
use crate::peer::peer_mcp_client::{
    OrchestratorMcpFailure, PeerCall, PeerLink, PeerLinkError, PeerLinkErrorReason, PeerLinks,
    ResolvedPeerLink, Sleep,
};
use crate::server_issue_tracker::{
    IssueCapabilities, IssueCreateResult, IssueState, IssueStateCategory, IssueTrackerKind,
    IssueViewerPermissions, TrackerIssueDetail, TrackerIssueSummary,
};
use crate::source_control::thread_pull_requests::thread_pull_requests;
use crate::workflows::run_references::ReferenceInput;
use crate::workflows::workflow_agent_links;
use crate::workflows::workflow_forge::{
    WorkflowForgeIssues, WorkflowForgeProjects, WorkflowForgePullRequests, layer, unavailable,
};

/// `Date.parse("2026-09-03T12:00:00.000Z")`.
const NOW: i64 = 1_788_436_800_000;
const HERE: &str = "env-a";
/// `workflow:` and the SHA-256 of `run-1:write`.
const ID: &str = "workflow:04a654b1de15e7357996ba4434529957ec372ecc79dacc879e422c25ee9f9a11";

#[derive(Default)]
struct Threads {
    shell: Option<Value>,
    waits: Mutex<VecDeque<ThreadManagementWaitResult>>,
    /// Answered over and over once `waits` is used up, so a loop with no end stays a loop.
    repeat: Mutex<VecDeque<ThreadManagementWaitResult>>,
    waited: Mutex<Vec<ThreadManagementWaitInput>>,
    sent: Mutex<Vec<ThreadManagementSendInput>>,
    interrupts: Mutex<Vec<ThreadManagementInterruptInput>>,
    nothing_to_stop: bool,
    records: ThreadRecords,
}

impl AgentThreads for Threads {
    fn get_thread_shell<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Value>, String>> {
        std::future::ready(Ok(self.shell.clone())).boxed()
    }

    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.sent.lock().unwrap().push(input.clone());
        std::future::ready(Ok("run-2".to_owned())).boxed()
    }

    fn wait_for_thread<'a>(
        &'a self,
        input: &'a ThreadManagementWaitInput,
    ) -> BoxFuture<'a, Result<ThreadManagementWaitResult, String>> {
        async move {
            // Lets a timeout fire if the code under test never stops asking.
            tokio::task::yield_now().await;
            self.waited.lock().unwrap().push(input.clone());
            let next = self.waits.lock().unwrap().pop_front();
            let next = next.unwrap_or_else(|| {
                let mut repeat = self.repeat.lock().unwrap();
                let next = repeat.pop_front().expect("no wait left");
                repeat.push_back(next.clone());
                next
            });
            Ok(next)
        }
        .boxed()
    }

    fn interrupt_thread<'a>(
        &'a self,
        input: &'a ThreadManagementInterruptInput,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.interrupts.lock().unwrap().push(input.clone());
        std::future::ready(Ok(!self.nothing_to_stop)).boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        std::future::ready(Ok(self.records.clone())).boxed()
    }
}

#[derive(Default)]
struct Launches {
    asked: Mutex<Vec<ThreadLaunchInput>>,
    without_a_run: bool,
}

impl AgentLaunches for Launches {
    fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'_, Result<ThreadLaunchResult, String>> {
        let message = input
            .initial_message
            .as_ref()
            .and_then(|message| message.message_id.clone());
        let runs = if self.without_a_run {
            json!([{ "id": "run-0", "userMessageId": "someone-else" }])
        } else {
            json!([
                { "id": "run-0", "userMessageId": "someone-else" },
                { "id": "run-1", "userMessageId": message },
            ])
        };
        let launched = ThreadLaunchResult {
            thread_id: input.thread_id.clone().unwrap_or_default(),
            projection: json!({ "runs": runs }),
            resumed: false,
            sequence: None,
        };
        self.asked.lock().unwrap().push(input);
        std::future::ready(Ok(launched)).boxed()
    }
}

/// `project-1` is the one project, registered at `/work/app`.
struct Projects;

impl AgentProjects for Projects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LegacyProjectSettingsFields>, String>> {
        let found = (project_id == "project-1").then(LegacyProjectSettingsFields::default);
        std::future::ready(Ok(found)).boxed()
    }

    fn get_by_workspace_root<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        let found = (workspace_root == "/work/app").then(|| "project-1".to_owned());
        std::future::ready(Ok(found)).boxed()
    }
}

struct Providers(Vec<ServerProvider>);

impl LaunchProviders for Providers {
    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        std::future::ready(self.0.clone()).boxed()
    }
}

struct Settings(ServerSettings);

impl RunExecutionServerSettings for Settings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        std::future::ready(Ok(self.0.clone())).boxed()
    }
}

#[derive(Default)]
struct Linked(Mutex<Vec<LinkThreadIssueInput>>);

impl AgentIssueLinks for Linked {
    fn link<'a>(&'a self, input: &'a LinkThreadIssueInput) -> BoxFuture<'a, Result<(), String>> {
        self.0.lock().unwrap().push(input.clone());
        std::future::ready(Ok(())).boxed()
    }
}

/// The other environment: each tool answers from a list, in order.
#[derive(Default)]
struct Peer {
    left: Mutex<HashMap<&'static str, VecDeque<Result<Value, OrchestratorMcpFailure>>>>,
    calls: Mutex<Vec<(String, Map<String, Value>)>>,
}

impl PeerCalls for Peer {
    fn call<T: DeserializeOwned + Send>(
        &self,
        input: PeerCall,
    ) -> impl Future<Output = Result<T, OrchestratorMcpFailure>> + Send {
        let answer = (self.left.lock().unwrap())
            .get_mut(input.tool.as_str())
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("no answer left for {}", input.tool));
        self.calls
            .lock()
            .unwrap()
            .push((input.tool, input.arguments));
        std::future::ready(answer.map(|value| serde_json::from_value(value).expect("answer")))
    }
}

struct Enabled;

impl PeerLinks for Enabled {
    fn enabled(&self) -> BoxFuture<'_, bool> {
        std::future::ready(true).boxed()
    }

    fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<PeerLink>, PeerLinkError>> {
        std::future::ready(Ok(None)).boxed()
    }

    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>> {
        std::future::ready(Err(PeerLinkError::new(
            PeerLinkErrorReason::UnknownLink,
            String::new(),
        )))
        .boxed()
    }

    fn record_outcome<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, ()> {
        std::future::ready(()).boxed()
    }

    fn record_expiry<'a>(&'a self, _: &'a str, _: i64) -> BoxFuture<'a, ()> {
        std::future::ready(()).boxed()
    }
}

/// What one test sets before the service is made.
struct World {
    threads: Threads,
    launches: Launches,
    providers: Vec<ServerProvider>,
    settings: Value,
    forge: WorkflowForge,
    peer: Peer,
}

impl Default for World {
    fn default() -> Self {
        Self {
            threads: Threads {
                shell: Some(shell()),
                ..Threads::default()
            },
            launches: Launches::default(),
            providers: Vec::new(),
            settings: json!({
                "defaultRuntimeMode": "full-access",
                "defaultModelSelection": { "instanceId": "codex", "model": "gpt-5" },
            }),
            forge: unavailable(),
            peer: Peer::default(),
        }
    }
}

/// Services that no case of another module calls on.
pub(crate) fn idle_services() -> WorkflowAgentThreadsServices<impl PeerCalls + 'static> {
    World::default().make().agents.0
}

struct Made {
    agents: WorkflowAgentThreads<Peer>,
    threads: Arc<Threads>,
    launches: Arc<Launches>,
    linked: Arc<Linked>,
    peer: Arc<Peer>,
}

impl World {
    fn make(self) -> Made {
        let threads = Arc::new(self.threads);
        let launches = Arc::new(self.launches);
        let linked = Arc::new(Linked::default());
        let peer = Arc::new(self.peer);
        let sleep: Sleep = Arc::new(|_| std::future::ready(()).boxed());
        let settings = self.settings.as_object().expect("settings").clone();
        let agents = make(WorkflowAgentThreadsServices {
            threads: threads.clone(),
            launches: launches.clone(),
            projects: Arc::new(Projects),
            providers: Arc::new(Providers(self.providers)),
            settings: Arc::new(Settings(settings)),
            links: workflow_agent_links::make(Arc::clone(&peer), Arc::new(Enabled), sleep),
            forge: self.forge,
            hosts: thread_pull_requests().expect("hosts"),
            thread_issues: linked.clone(),
            here: HERE.to_owned(),
            clock: Arc::new(|| NOW),
        });
        Made {
            agents,
            threads,
            launches,
            linked,
            peer,
        }
    }
}

fn shell() -> Value {
    json!({ "projectId": "project-1", "deletedAt": null })
}

fn step<'a>() -> Start<'a> {
    Start {
        key: "run-1:write",
        run_id: "run-1",
        workflow: "fix",
        step: "write",
        title: "fix: write",
        prompt: "Write the fix.",
        output_schema: None,
        model: None,
        project: Some("/work/app"),
        environment: None,
        thread: None,
        issue: None,
        launch: None,
    }
}

fn turn() -> AgentTurn {
    AgentTurn {
        thread_id: "thread-1".to_owned(),
        turn_id: "run-1".to_owned(),
        environment: None,
        started_at: None,
        failed: None,
    }
}

fn run(id: &str, ordinal: i64, status: &str) -> Value {
    json!({ "id": id, "ordinal": ordinal, "status": status })
}

/// A completed turn that still owes the result it was asked for.
fn owing() -> Value {
    let mut run = run("run-1", 1, "completed");
    run["outputSchema"] = json!({ "type": "object" });
    run
}

fn answered() -> Value {
    let mut run = owing();
    run["output"] = json!({ "value": { "branch": "fix/1" } });
    run
}

fn waited(run: Option<Value>, timed_out: bool) -> ThreadManagementWaitResult {
    ThreadManagementWaitResult {
        thread_id: "thread-1".to_owned(),
        run,
        timed_out,
        pending_request_ids: None,
        result_run: None,
    }
}

fn replied(text: &str) -> ThreadRecords {
    ThreadRecords {
        messages: vec![json!({
            "id": "message-1",
            "runId": "run-1",
            "role": "assistant",
            "text": text,
            "createdAt": "2026-09-03T12:00:00.000Z",
            "updatedAt": "2026-09-03T12:00:00.000Z",
        })],
        ..ThreadRecords::default()
    }
}

/// What each wait asked for: the run, how long, and whether for its result.
fn asked(threads: &Threads) -> Vec<(Option<String>, u64, bool)> {
    (threads.waited.lock().unwrap().iter())
        .map(|input| (input.run_id.clone(), input.timeout_ms, input.until_output))
        .collect()
}

const QUIET_MS: f64 = 300_000.0;

async fn quiet_result(made: &Made) -> AgentResult {
    let turn = turn();
    let result = made.agents.result(&turn, Some(QUIET_MS), None);
    tokio::time::timeout(Duration::from_secs(10), result)
        .await
        .expect("the quiet loop ends")
        .expect("result")
}

#[tokio::test]
async fn the_same_step_key_gives_the_same_command_message_and_thread_ids() {
    let made = World::default().make();
    for _ in 0..2 {
        let started = made.agents.start_step(step()).await.expect("started");
        assert_eq!(
            started,
            AgentTurn {
                thread_id: ID.to_owned(),
                ..turn()
            }
        );
    }
    let asked = made.launches.asked.lock().unwrap();
    for input in asked.iter() {
        assert_eq!(input.command_id, ID);
        assert_eq!(input.thread_id.as_deref(), Some(ID));
        let message = input.initial_message.as_ref().expect("message");
        assert_eq!(message.message_id.as_deref(), Some(ID));
    }
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0], asked[1]);
}

#[tokio::test]
async fn a_new_thread_takes_the_projects_default_model_and_names_its_run() {
    let schema = json!({ "type": "object" });
    let made = World::default().make();
    let input = Start {
        output_schema: Some(&schema),
        ..step()
    };
    made.agents.start_step(input).await.expect("started");
    let asked = made.launches.asked.lock().unwrap();
    let input = &asked[0];
    assert_eq!(input.project_id, "project-1");
    assert_eq!(input.title, "fix: write");
    assert_eq!(
        input.model_selection,
        json!({ "instanceId": "codex", "model": "gpt-5" })
    );
    assert_eq!(input.runtime_mode, RuntimeMode::FullAccess);
    assert_eq!(input.interaction_mode, ProviderInteractionMode::Default);
    assert_eq!(
        input.workspace_strategy,
        ThreadLaunchWorkspaceStrategy::Root { branch: None }
    );
    let message = input.initial_message.as_ref().expect("message");
    assert_eq!(message.text, "Write the fix.");
    assert_eq!(message.output_schema.as_ref(), Some(&schema));
    assert_eq!(
        (input.created_by.as_str(), input.creation_source.as_str()),
        ("system", "server")
    );
    assert_eq!(
        input.workflow_run,
        Some(json!({
            "environmentId": HERE,
            "runId": "run-1",
            "workflow": "fix",
            "step": "write",
        }))
    );
}

#[tokio::test]
async fn an_exhausted_default_model_gives_way_to_the_fallback() {
    let made = World {
        settings: json!({
            "defaultRuntimeMode": "full-access",
            "defaultModelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "fallbackModelSelection": { "instanceId": "claudeAgent", "model": "opus" },
            "providerInstances": { "claudeAgent": { "driver": "claudeAgent", "enabled": true } },
        }),
        providers: vec![
            json!({
                "instanceId": "codex",
                "driver": "codex",
                "enabled": true,
                "installed": true,
                "usageLimits": { "windows": [{
                    "id": "primary",
                    "usedPercent": 100,
                    "resetsAt": "2026-09-03T14:00:00.000Z",
                }] },
            }),
            json!({
                "instanceId": "claudeAgent",
                "driver": "claudeAgent",
                "enabled": true,
                "installed": true,
            }),
        ],
        ..World::default()
    }
    .make();
    made.agents.start_step(step()).await.expect("started");
    assert_eq!(
        made.launches.asked.lock().unwrap()[0].model_selection,
        json!({ "instanceId": "claudeAgent", "model": "opus" })
    );
}

#[tokio::test]
async fn a_new_thread_that_cannot_start_says_why() {
    let made = World {
        settings: json!({ "defaultRuntimeMode": "full-access" }),
        ..World::default()
    }
    .make();
    for (input, expected) in [
        (
            Start {
                project: None,
                ..step()
            },
            "An agent step needs a `project` to start in, or a `thread` to continue.",
        ),
        (
            Start {
                project: Some("/work/other"),
                ..step()
            },
            "No project is registered at /work/other.",
        ),
        (
            Start {
                project: Some("project-9"),
                ..step()
            },
            "Project project-9 was not found.",
        ),
        (
            step(),
            "Project /work/app has no default model. Give the agent step a `model`.",
        ),
    ] {
        let error = made.agents.start_step(input).await.expect_err(expected);
        assert_eq!(error.reason, expected);
    }
    assert!(made.launches.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_thread_launched_without_a_run_for_its_message_is_an_error() {
    let made = World {
        launches: Launches {
            without_a_run: true,
            ..Launches::default()
        },
        ..World::default()
    }
    .make();
    let error = made.agents.start_step(step()).await.expect_err("no run");
    assert_eq!(
        error.reason,
        format!("Thread {ID} started without a turn for its first message.")
    );
}

#[tokio::test]
async fn a_continued_thread_is_queued_the_prompt_under_the_steps_ids() {
    let made = World::default().make();
    let input = Start {
        thread: Some("thread-1"),
        project: None,
        ..step()
    };
    let started = made.agents.start_step(input).await.expect("sent");
    assert_eq!(
        started,
        AgentTurn {
            turn_id: "run-2".to_owned(),
            ..turn()
        }
    );
    let sent = made.threads.sent.lock().unwrap();
    assert_eq!(sent[0].project_id, "project-1");
    assert_eq!(sent[0].command_id, ID);
    assert_eq!(sent[0].message_id, ID);
    assert_eq!(sent[0].thread_id, "thread-1");
    assert_eq!(sent[0].text, "Write the fix.");
    assert_eq!(sent[0].mode, ThreadManagementSendMode::Queue);
    assert_eq!(
        (
            sent[0].created_by.as_str(),
            sent[0].creation_source.as_str()
        ),
        ("system", "server")
    );
}

#[tokio::test]
async fn a_thread_that_is_gone_or_given_launch_options_is_not_continued() {
    let continued = || Start {
        thread: Some("thread-1"),
        ..step()
    };
    for shell in [
        None,
        Some(json!({ "projectId": "project-1", "deletedAt": "2026-09-03T12:00:00.000Z" })),
    ] {
        let made = World {
            threads: Threads {
                shell,
                ..Threads::default()
            },
            ..World::default()
        }
        .make();
        let error = made.agents.start_step(continued()).await.expect_err("gone");
        assert_eq!(
            error.reason,
            "Thread thread-1 no longer exists, so it cannot be continued."
        );
        assert!(made.threads.sent.lock().unwrap().is_empty());
    }

    let made = World::default().make();
    let launch = AgentLaunch::default();
    let input = Start {
        launch: Some(&launch),
        ..continued()
    };
    let error = made.agents.start_step(input).await.expect_err("options");
    assert_eq!(
        error.reason,
        "`workspace`, `runtimeMode` and `interactionMode` shape a new thread. A continued `thread` keeps how it started."
    );
    assert!(made.threads.sent.lock().unwrap().is_empty());
}

/// The tracker behind a forge: only reading an issue is asked of it here.
struct Tracker;

fn unasked<'a, T: Send + 'a>() -> BoxFuture<'a, Result<T, String>> {
    panic!("an agent step only reads an issue")
}

impl WorkflowForgeIssues for Tracker {
    fn list<'a>(&'a self, _: &'a IssueListInput) -> BoxFuture<'a, Result<IssueListResult, String>> {
        unasked()
    }

    fn detail<'a>(&'a self, input: &'a IssueRef) -> BoxFuture<'a, Result<IssueDetail, String>> {
        let detail = IssueDetail {
            issue: TrackerIssueDetail {
                summary: TrackerIssueSummary {
                    key: input.key.clone(),
                    display_key: "#3".to_owned(),
                    title: "It is slow".to_owned(),
                    url: "https://github.com/me/app/issues/3".to_owned(),
                    author: None,
                    state: IssueState {
                        category: IssueStateCategory::Open,
                        name: "Open".to_owned(),
                        close_reason: None,
                    },
                    created_at: "2026-01-01T00:00:00Z".to_owned(),
                    updated_at: "2026-01-02T00:00:00Z".to_owned(),
                    closed_at: None,
                    assignees: Vec::new(),
                    labels: Vec::new(),
                    comment_count: 0,
                },
                body: String::new(),
                viewer: None,
                viewer_permissions: IssueViewerPermissions::default(),
                states: Vec::new(),
                reactions: None,
                comments: Vec::new(),
                comments_cursor: None,
                events: Vec::new(),
                linked_pull_requests: Vec::new(),
            },
            tracker: IssueTrackerKind("github".to_owned()),
            host: "github.com".to_owned(),
            scope: "me/app".to_owned(),
            project_id: input.project_id.clone(),
            project_title: "App".to_owned(),
            writable: true,
            capabilities: IssueCapabilities::default(),
        };
        std::future::ready(Ok(detail)).boxed()
    }

    fn comment<'a>(&'a self, _: &'a IssueCommentInput) -> BoxFuture<'a, Result<(), String>> {
        unasked()
    }

    fn set_state<'a>(&'a self, _: &'a IssueSetStateInput) -> BoxFuture<'a, Result<(), String>> {
        unasked()
    }

    fn create<'a>(
        &'a self,
        _: &'a IssueCreateInput,
    ) -> BoxFuture<'a, Result<IssueCreateResult, String>> {
        unasked()
    }

    fn project_scope<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<IssueScopeRef, String>> {
        unasked()
    }

    fn resolve_url<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ResolvedIssueUrl, String>> {
        unasked()
    }
}

impl WorkflowForgePullRequests for Tracker {
    fn list<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        unasked()
    }

    fn detail<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        unasked()
    }

    fn comment<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Result<(), String>> {
        unasked()
    }

    fn run_action<'a>(&'a self, _: &'a Value) -> BoxFuture<'a, Result<(), String>> {
        unasked()
    }
}

impl WorkflowForgeProjects for Tracker {
    fn get_by_workspace_root<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        unasked()
    }
}

fn issue() -> Value {
    json!({
        "projectId": "project-1",
        "tracker": "github",
        "host": "github.com",
        "scope": "me/app",
        "key": "3",
    })
}

#[tokio::test]
async fn the_steps_issue_shows_on_its_thread_and_a_tracker_that_is_down_costs_nothing() {
    let tracker = Arc::new(Tracker);
    let made = World {
        forge: layer(tracker.clone(), tracker.clone(), tracker).expect("forge"),
        ..World::default()
    }
    .make();
    let issue = issue();
    let input = Start {
        issue: Some(&issue),
        ..step()
    };
    made.agents.start_step(input).await.expect("started");
    assert_eq!(
        *made.linked.0.lock().unwrap(),
        [LinkThreadIssueInput {
            thread_id: ID.to_owned(),
            project_id: "project-1".to_owned(),
            issue: ThreadIssueKey {
                tracker: "github".to_owned(),
                host: "github.com".to_owned(),
                scope: "me/app".to_owned(),
                key: "3".to_owned(),
            },
            url: "https://github.com/me/app/issues/3".to_owned(),
            display_key: "#3".to_owned(),
            title: "It is slow".to_owned(),
            source: ThreadIssueLinkSource::Agent,
        }]
    );

    let down = World::default().make();
    let input = Start {
        issue: Some(&issue),
        ..step()
    };
    down.agents.start_step(input).await.expect("started anyway");
    assert!(down.linked.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_wait_that_times_out_is_asked_again_and_a_completed_turn_gives_output_and_reply() {
    let made = World {
        threads: Threads {
            shell: Some(shell()),
            waits: Mutex::new(
                [
                    waited(Some(run("run-1", 1, "running")), true),
                    waited(None, false),
                    waited(Some(answered()), false),
                ]
                .into(),
            ),
            records: replied("Done."),
            ..Threads::default()
        },
        ..World::default()
    }
    .make();
    let result = made
        .agents
        .result(&turn(), None, None)
        .await
        .expect("result");
    assert_eq!(
        result,
        AgentResult {
            ending: "completed".to_owned(),
            detail: String::new(),
            reply: "Done.".to_owned(),
            output: Some(json!({ "branch": "fix/1" })),
            usage_limited: None,
            reset_at: None,
        }
    );
    let slice = (Some("run-1".to_owned()), 600_000, false);
    assert_eq!(asked(&made.threads), [slice.clone(), slice.clone(), slice]);
}

#[tokio::test]
async fn a_turn_that_owes_its_output_is_waited_on_until_it_delivers() {
    let made = World {
        threads: Threads {
            shell: Some(shell()),
            waits: Mutex::new(
                [
                    waited(Some(owing()), false),
                    // Quiet ran out, with a later turn under way...
                    waited(Some(owing()), true),
                    waited(Some(run("run-2", 2, "running")), true),
                    // ...so quiet starts over, and the result comes.
                    waited(Some(answered()), false),
                ]
                .into(),
            ),
            records: replied("Done."),
            ..Threads::default()
        },
        ..World::default()
    }
    .make();
    let result = quiet_result(&made).await;
    assert_eq!(result.output, Some(json!({ "branch": "fix/1" })));
    let first = Some("run-1".to_owned());
    assert_eq!(
        asked(&made.threads),
        [
            (first.clone(), 600_000, false),
            (first.clone(), 300_000, true),
            (None, 600_000, false),
            (first, 300_000, true),
        ]
    );
}

#[tokio::test]
async fn a_thread_that_stays_quiet_gives_the_turn_back_without_an_output() {
    let made = World {
        threads: Threads {
            shell: Some(shell()),
            waits: Mutex::new(
                [
                    waited(Some(owing()), false),
                    waited(Some(owing()), true),
                    // Nothing has run since the step's turn.
                    waited(Some(owing()), false),
                ]
                .into(),
            ),
            records: replied("Waiting."),
            ..Threads::default()
        },
        ..World::default()
    }
    .make();
    let result = quiet_result(&made).await;
    assert_eq!(result.ending, "completed");
    assert_eq!(result.reply, "Waiting.");
    assert_eq!(result.output, None);
    assert_eq!(made.threads.waited.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_later_turn_already_seen_does_not_start_quiet_over() {
    let made = World {
        threads: Threads {
            shell: Some(shell()),
            waits: Mutex::new([waited(Some(owing()), false)].into()),
            // The same ended later turn is the newest one every time it is looked at.
            repeat: Mutex::new(
                [
                    waited(Some(owing()), true),
                    waited(Some(run("run-2", 2, "completed")), false),
                ]
                .into(),
            ),
            ..Threads::default()
        },
        ..World::default()
    }
    .make();
    let result = quiet_result(&made).await;
    assert_eq!(result.output, None);
    assert_eq!(made.threads.waited.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn a_failed_turn_failed_and_an_interrupted_or_cancelled_one_was_stopped() {
    for (status, ending) in [
        ("failed", "failed"),
        ("interrupted", "stopped"),
        ("cancelled", "stopped"),
    ] {
        let made = World {
            threads: Threads {
                shell: Some(shell()),
                waits: Mutex::new([waited(Some(run("run-1", 1, status)), false)].into()),
                records: replied("Half."),
                ..Threads::default()
            },
            ..World::default()
        }
        .make();
        let result = quiet_result(&made).await;
        assert_eq!(
            result,
            AgentResult {
                ending: ending.to_owned(),
                detail: status.to_owned(),
                reply: String::new(),
                output: None,
                usage_limited: None,
                reset_at: None,
            }
        );
    }
}

#[tokio::test]
async fn the_result_of_a_thread_that_is_gone_is_an_error() {
    let made = World {
        threads: Threads::default(),
        ..World::default()
    }
    .make();
    let error = made
        .agents
        .result(&turn(), None, None)
        .await
        .expect_err("gone");
    assert_eq!(error.reason, "Thread thread-1 no longer exists.");
}

#[tokio::test]
async fn what_the_thread_was_linked_to_while_the_step_ran_is_noted() {
    let link = |number: u64, linked_at: &str| {
        json!({
            "host": "github.com",
            "repository": "me/app",
            "number": number,
            "url": format!("https://github.com/me/app/pull/{number}"),
            "source": "agent",
            "linkedAt": linked_at,
            "snapshot": null,
        })
    };
    let mut shell = shell();
    shell["pullRequests"] = json!([
        link(1, "2026-09-03T11:00:00.000Z"),
        link(2, "2026-09-03T12:30:00.000Z"),
    ]);
    let made = World {
        threads: Threads {
            shell: Some(shell),
            waits: Mutex::new([waited(Some(run("run-1", 1, "failed")), false)].into()),
            ..Threads::default()
        },
        ..World::default()
    }
    .make();
    let noted: Arc<Mutex<Vec<ReferenceInput>>> = Arc::default();
    let kept = Arc::clone(&noted);
    let references = StepReferences::new(move |reference| {
        kept.lock().unwrap().push(reference);
        std::future::ready(()).boxed()
    });
    let turn = AgentTurn {
        started_at: Some(1_788_436_800_000.0),
        ..turn()
    };
    made.agents
        .result(&turn, None, Some(&references))
        .await
        .expect("result");
    let keys: Vec<String> = (noted.lock().unwrap().iter())
        .map(|reference| reference.key.clone())
        .collect();
    assert_eq!(keys, [r#"["github.com","me/app",2]"#]);
}

#[tokio::test]
async fn interrupting_a_thread_that_is_gone_finds_it_ended() {
    let made = World {
        threads: Threads::default(),
        ..World::default()
    }
    .make();
    let outcome = made
        .agents
        .interrupt("thread-1", None, Some("run-1"))
        .await
        .expect("interrupt");
    assert_eq!(outcome, "ended");
    assert!(made.threads.interrupts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn interrupting_a_live_turn_stops_it_under_a_command_of_its_own() {
    for (turn_id, nothing_to_stop, outcome, command) in [
        (
            Some("run-1"),
            false,
            "stopped",
            "workflow:interrupt:thread-1:run-1:1788436800000",
        ),
        (
            None,
            true,
            "ended",
            "workflow:interrupt:thread-1::1788436800000",
        ),
    ] {
        let made = World {
            threads: Threads {
                shell: Some(shell()),
                nothing_to_stop,
                ..Threads::default()
            },
            ..World::default()
        }
        .make();
        // This environment's own id is not another environment.
        let answer = made
            .agents
            .interrupt("thread-1", Some(HERE), turn_id)
            .await
            .expect("interrupt");
        assert_eq!(answer, outcome);
        assert_eq!(
            *made.threads.interrupts.lock().unwrap(),
            [ThreadManagementInterruptInput {
                project_id: "project-1".to_owned(),
                command_id: command.to_owned(),
                thread_id: "thread-1".to_owned(),
                run_id: turn_id.map(str::to_owned),
                reason: Some("Its workflow run was cancelled".to_owned()),
            }]
        );
    }
}

#[tokio::test]
async fn another_environments_step_goes_to_the_link() {
    let peer = Peer::default();
    peer.left.lock().unwrap().extend([
        (
            "t3_thread_launch",
            VecDeque::from([Ok(json!({ "threadId": "thread-9", "runId": "run-9" }))]),
        ),
        (
            "t3_thread_wait",
            VecDeque::from([Err(OrchestratorMcpFailure {
                code: "capability_denied".to_owned(),
                message: "link revoked".to_owned(),
            })]),
        ),
        (
            "t3_thread_interrupt",
            VecDeque::from([Ok(
                json!({ "threadId": "thread-9", "runId": "run-9", "status": "interrupt_requested" }),
            )]),
        ),
    ]);
    let made = World {
        peer,
        ..World::default()
    }
    .make();
    let input = Start {
        environment: Some("env-b"),
        project: Some("project-there"),
        ..step()
    };
    let started = made.agents.start_step(input).await.expect("started");
    assert_eq!(
        started,
        AgentTurn {
            thread_id: "thread-9".to_owned(),
            turn_id: "run-9".to_owned(),
            environment: Some("env-b".to_owned()),
            ..turn()
        }
    );
    made.agents
        .result(&started, None, None)
        .await
        .expect_err("revoked");
    let outcome = made
        .agents
        .interrupt("thread-9", Some("env-b"), Some("run-9"))
        .await
        .expect("interrupt");
    assert_eq!(outcome, "stopped");

    let calls = made.peer.calls.lock().unwrap();
    let tools: Vec<&str> = calls.iter().map(|(tool, _)| tool.as_str()).collect();
    assert_eq!(
        tools,
        ["t3_thread_launch", "t3_thread_wait", "t3_thread_interrupt"]
    );
    assert_eq!(calls[0].1["clientRequestId"], json!(ID));
    assert_eq!(calls[0].1["workflowRun"]["environmentId"], json!(HERE));
    assert!(made.launches.asked.lock().unwrap().is_empty());
    assert!(made.threads.waited.lock().unwrap().is_empty());
    assert!(made.threads.interrupts.lock().unwrap().is_empty());
}
