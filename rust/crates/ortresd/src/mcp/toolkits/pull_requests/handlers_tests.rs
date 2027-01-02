//! The cases of `apps/server/src/mcp/toolkits/pullRequests/handlers.test.ts`, over fake
//! services: no host is called.

use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::pull_requests::create::Opened;
use crate::mcp::toolkits::tasks::handlers::tests::scope;
use crate::pull_request::pull_request_tools::Asked;
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::source_control::thread_pull_requests::thread_pull_requests;

const THREAD: &str = "thread:tasks";
const PROJECT: &str = "project-1";

type Answer = Box<dyn FnMut(&str, &Value) -> Option<Result<Value, Refusal>> + Send>;

/// The services, answering from [`Forge::answer`] and recording what they were asked.
struct Forge {
    project: Option<Value>,
    projects: Vec<Value>,
    answer: Mutex<Answer>,
    asked: Mutex<Vec<(String, Value)>>,
}

impl Forge {
    fn ask(&self, method: &str, input: Value) -> Result<Value, Refusal> {
        self.asked
            .lock()
            .unwrap()
            .push((method.to_owned(), input.clone()));
        let answer = (self.answer.lock().unwrap())(method, &input);
        answer.unwrap_or(Ok(Value::Null))
    }

    fn inputs(&self, method: &str) -> Vec<Value> {
        let asked = self.asked.lock().unwrap();
        let of_method = asked.iter().filter(|(asked, _)| asked == method);
        of_method.map(|(_, input)| input.clone()).collect()
    }

    fn methods(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(method, _)| method.clone()).collect()
    }

    fn answered<'a, T: Send + 'a>(&self, answer: Result<T, Refusal>) -> Asked<'a, T> {
        futures::future::ready(answer).boxed()
    }

    fn checks(&self, method: &str, input: Value) -> Asked<'_, Vec<Value>> {
        let answer = self.ask(method, input);
        self.answered(answer.map(|checks| checks.as_array().cloned().unwrap_or_default()))
    }
}

impl PullRequestTools for Forge {
    fn addressed_project<'a>(&'a self, _: &'a str) -> Asked<'a, Option<Value>> {
        self.answered(Ok(self.project.clone()))
    }

    fn project_shells(&self) -> Asked<'_, Vec<Value>> {
        self.answered(Ok(self.projects.clone()))
    }

    fn call(&self, method: &'static str, input: Value) -> Asked<'_, Value> {
        let method = method.trim_start_matches("pullRequests.");
        self.answered(self.ask(method, input))
    }

    fn fresh_summary(&self, input: Value) -> Asked<'_, Value> {
        self.answered(self.ask("freshSummary", input))
    }

    fn fresh_stack(&self, input: Value) -> Asked<'_, Value> {
        self.answered(self.ask("stack", input))
    }

    fn diff(&self, input: Value) -> Asked<'_, Value> {
        self.answered(self.ask("diff", input))
    }

    fn check_logs(&self, input: Value) -> Asked<'_, Vec<Value>> {
        self.checks("checkLogs", input)
    }

    fn rerun_checks(&self, input: Value) -> Asked<'_, Vec<Value>> {
        self.checks("rerunChecks", input)
    }

    fn guides_ready(&self) -> Asked<'_, ()> {
        self.answered(Ok(()))
    }

    fn read_guide(&self, reference: Value) -> Asked<'_, Value> {
        let answer = self.ask("readGuide", reference);
        let none = json!({ "guide": null, "run": null, "currentHeadSha": "head-1" });
        self.answered(answer.map(|answer| if answer.is_null() { none } else { answer }))
    }

    fn generate_guide(&self, reference: Value) -> Asked<'_, Value> {
        let answer = self.ask("generate", reference);
        self.answered(answer.map(|_| json!({ "started": true })))
    }
}

/// Git, answering every request to open a pull request with `answer`.
struct Opener {
    answer: Mutex<Result<Opened, Stop>>,
    asked: Mutex<Vec<NewPullRequest>>,
}

impl OpensPullRequests for Opener {
    fn open<'a>(&'a self, input: &'a NewPullRequest) -> BoxFuture<'a, Result<Opened, Stop>> {
        self.asked.lock().unwrap().push(input.clone());
        futures::future::ready(self.answer.lock().unwrap().clone()).boxed()
    }
}

/// PR 43 of the project's repository.
fn opened(created: bool, creates_drafts: bool) -> Opened {
    Opened {
        pull_request: OpenedPullRequest {
            created,
            url: Some("https://github.com/t3tools/t3code/pull/43".to_owned()),
            number: Some(43),
            base_branch: "main".to_owned(),
            head_branch: "tools".to_owned(),
            title: "Add tools".to_owned(),
        },
        creates_drafts,
    }
}

/// The caller's thread and the commands dispatched to it.
#[derive(Clone)]
struct Orchestrator {
    shell: Arc<Mutex<Value>>,
    dispatched: Arc<Mutex<Vec<Value>>>,
}

impl ThreadIssueOrchestrator for Orchestrator {
    type Error = ();

    async fn get_thread_shell(&self, id: &str) -> Result<Option<Value>, ()> {
        let shell = self.shell.lock().unwrap().clone();
        Ok((shell["id"] == id).then_some(shell))
    }

    async fn dispatch(&self, command: Value) -> Result<(), ()> {
        if command["type"] == "thread.pull-request.watch" {
            let mut link = json!({
                "host": command["host"],
                "repository": command["repository"],
                "number": command["number"],
                "url": command["link"]["url"],
                "source": "agent",
            });
            if command["watching"] == true {
                link["watch"] = json!({ "wakes": 0 });
            }
            self.shell.lock().unwrap()["pullRequests"] = json!([link]);
        }
        self.dispatched.lock().unwrap().push(command);
        Ok(())
    }
}

fn project(id: &str, host: &str, repository: &str, remote: &str, kind: &str) -> Value {
    let owner = repository.split('/').next();
    let name = repository.rsplit('/').next();
    json!({
        "id": id,
        "repositoryIdentity": {
            "canonicalKey": format!("{host}/{repository}").to_lowercase(),
            "locator": { "source": "git-remote", "remoteName": "origin", "remoteUrl": remote },
            "provider": kind,
            "displayName": repository,
            "owner": owner,
            "name": name,
        },
    })
}

fn t3code() -> Value {
    project(
        PROJECT,
        "github.com",
        "T3Tools/T3Code",
        "git@github.com:T3Tools/T3Code.git",
        "github",
    )
}

fn link(number: u64) -> Value {
    json!({
        "host": "github.com",
        "repository": "t3tools/t3code",
        "number": number,
        "url": format!("https://github.com/t3tools/t3code/pull/{number}"),
        "source": "manual",
        "linkedAt": "2026-08-10T00:00:00.000Z",
        "snapshot": null,
        "stack": null,
    })
}

fn branch_link(number: u64, head: &str, base: &str, state: &str) -> Value {
    let mut link = link(number);
    link["snapshot"] = json!({
        "state": state,
        "title": format!("PR {number}"),
        "headBranch": head,
        "baseBranch": base,
        "isDraft": false,
    });
    link
}

fn thread(links: Vec<Value>) -> Value {
    let mut shell = live_thread_shell(THREAD);
    shell["projectId"] = json!(PROJECT);
    shell["branch"] = Value::Null;
    shell["branchPullRequest"] = Value::Null;
    shell["pullRequests"] = json!(links);
    shell
}

/// A thread whose branch has PR 42.
fn branch_thread() -> Value {
    let mut shell = thread(Vec::new());
    shell["branchPullRequest"] = json!({
        "projectId": PROJECT,
        "repository": "t3tools/t3code",
        "number": 42,
        "url": "https://github.com/t3tools/t3code/pull/42",
    });
    shell
}

struct World {
    shell: Value,
    forge: Arc<Forge>,
    opener: Arc<Opener>,
    orchestrator: Orchestrator,
    scope: McpInvocationScope,
}

fn world_of(shell: Value, project: Option<Value>, projects: Vec<Value>) -> World {
    let mut scope = scope();
    scope.capabilities.insert(McpCapability::PullRequests);
    World {
        orchestrator: Orchestrator {
            shell: Arc::new(Mutex::new(shell.clone())),
            dispatched: Arc::default(),
        },
        shell,
        forge: Arc::new(Forge {
            projects,
            project,
            answer: Mutex::new(Box::new(|_, _| None)),
            asked: Mutex::default(),
        }),
        opener: Arc::new(Opener {
            answer: Mutex::new(Ok(opened(true, true))),
            asked: Mutex::default(),
        }),
        scope,
    }
}

fn world(shell: Value) -> World {
    world_of(shell, Some(t3code()), vec![t3code()])
}

impl World {
    fn answering(
        self,
        answer: impl FnMut(&str, &Value) -> Option<Result<Value, Refusal>> + Send + 'static,
    ) -> Self {
        *self.forge.answer.lock().unwrap() = Box::new(answer);
        self
    }

    fn opening(self, answer: Result<Opened, Stop>) -> Self {
        *self.opener.answer.lock().unwrap() = answer;
        self
    }

    async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let definitions = Arc::new(source_control_definitions().unwrap());
        let toolkit = PullRequestToolkit {
            scope: Arc::new(self.scope.clone()),
            // The caller's own thread is there too when the test is about another one.
            threads: Arc::new(Threads::of([live_thread_shell(THREAD), self.shell.clone()])),
            orchestrator: self.orchestrator.clone(),
            pull_requests: Arc::clone(&self.forge) as Arc<dyn PullRequestTools>,
            definitions,
            links: thread_pull_requests().unwrap(),
            opens: Some(Arc::clone(&self.opener) as Arc<dyn OpensPullRequests>),
        };
        match toolkit.answer(tool, arguments.as_object().unwrap()).await {
            ToolOutcome::Success(value) => Ok(value),
            ToolOutcome::ErrorText(message) => Err(message),
            ToolOutcome::DeferredTool => Err("to node".to_owned()),
            _ => Err("another outcome".to_owned()),
        }
    }

    fn commands(&self) -> Vec<Value> {
        self.orchestrator.dispatched.lock().unwrap().clone()
    }

    fn command_numbers(&self) -> Vec<u64> {
        let commands = self.commands();
        let numbers = commands.iter().filter_map(|it| it["number"].as_u64());
        numbers.collect()
    }
}

/// The members of `actual` that `expected` names.
fn assert_has(actual: &Value, expected: Value) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&actual[key], value, "{key} of {actual}");
    }
}

fn operation_error(detail: &str) -> Refusal {
    Refusal::Failed(json!({
        "_tag": "PullRequestOperationError",
        "operation": "setThreadResolution",
        "detail": detail,
    }))
}

const TOOLS: [&str; 18] = [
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
    "ci_rerun",
];

fn some_arguments(tool: &str) -> Value {
    match tool {
        "link_pull_request"
        | "unlink_pull_request"
        | "watch_pull_request"
        | "unwatch_pull_request"
        | "read_pull_request_guide" => {
            json!({ "url": "https://github.com/t3tools/t3code/pull/1" })
        }
        "link_pull_requests" => json!({ "urls": ["https://github.com/t3tools/t3code/pull/1"] }),
        "unlink_pull_requests" => json!({ "states": ["merged"] }),
        "write_pull_request_guides" => json!({ "pullRequests": [{ "number": 1 }] }),
        "pull_request_create" => json!({ "title": "New", "body": "" }),
        "pull_request_update" => json!({ "title": "New" }),
        "pull_request_respond" => json!({ "body": "Done" }),
        "pull_request_review" => json!({ "verdict": "comment" }),
        "pull_request_merge" => json!({ "expectedHeadSha": "abc123" }),
        _ => json!({}),
    }
}

#[tokio::test]
async fn refuses_a_credential_without_the_pull_requests_capability() {
    let mut world = world(branch_thread());
    world
        .scope
        .capabilities
        .remove(&McpCapability::PullRequests);
    for tool in TOOLS {
        assert_eq!(
            world.call(tool, some_arguments(tool)).await.unwrap_err(),
            "MCP credential does not grant the pull-requests capability.",
            "{tool}"
        );
    }
    assert_eq!(world.commands(), Vec::<Value>::new());
    assert_eq!(world.forge.methods(), Vec::<String>::new());
}

#[tokio::test]
async fn leaves_an_argument_it_does_not_declare_to_node() {
    let world = world(branch_thread());
    for tool in TOOLS {
        let mut arguments = some_arguments(tool);
        arguments["surprise"] = json!(true);
        let answer = world.call(tool, arguments).await;
        assert_eq!(answer.unwrap_err(), "to node", "{tool}");
    }
    assert_eq!(world.forge.methods(), Vec::<String>::new());
}

#[tokio::test]
async fn points_a_bare_thread_uuid_at_the_mcp_thread_it_belongs_to() {
    let bare = "5d0b4a3e-8c1f-4a52-9d37-2f6c7e1b9a04";
    let mut shell = thread(Vec::new());
    shell["id"] = json!(format!("mcp:{bare}"));
    let world = world(shell);
    let error = world
        .call(
            "link_pull_request",
            json!({ "threadId": bare, "number": 123 }),
        )
        .await
        .unwrap_err();
    assert!(
        error.starts_with(&format!(
            "Thread {bare} was not found. Did you mean `mcp:{bare}`?"
        )),
        "{error}"
    );
    assert_eq!(world.commands(), Vec::<Value>::new());
}

#[tokio::test]
async fn links_by_url_with_source_agent_on_the_tokens_thread() {
    let world = world(thread(Vec::new()));
    let url = "https://github.com/T3Tools/T3Code/pull/123/files";
    let result = world.call("link_pull_request", json!({ "url": url })).await;
    assert_eq!(
        result.unwrap(),
        json!({
            "host": "github.com",
            "repository": "t3tools/t3code",
            "number": 123,
            "url": url,
            "alreadyLinked": false,
        })
    );
    assert_has(
        &world.commands()[0],
        json!({
            "type": "thread.pull-request.link",
            "threadId": THREAD,
            "number": 123,
            "source": "agent",
        }),
    );
}

#[tokio::test]
async fn asks_a_subagent_thread_to_end_with_its_pr_report_after_it_links() {
    let mut shell = thread(Vec::new());
    shell["lineage"] = json!({ "relationshipToParent": "subagent" });
    let world = world(shell);
    let url = "https://github.com/t3tools/t3code/pull/124";
    let result = world.call("link_pull_request", json!({ "url": url })).await;
    assert_has(
        &result.unwrap(),
        json!({ "number": 124, "next": CHILD_PULL_REQUEST_REPORT_NEXT }),
    );
}

#[tokio::test]
async fn canonicalizes_gitcafe_links_independently_of_the_threads_project_host() {
    for host in ["git.cafe", "staging.git.cafe"] {
        for own in [Some(t3code()), None] {
            for target in [
                json!({ "host": host, "repository": "PingDotGG/T3Code", "number": 21353 }),
                json!({ "url": format!("https://{host}/PingDotGG/T3Code/pull/21353") }),
                json!({ "url": format!("https://{host}/PingDotGG/T3Code/pulls/21353") }),
            ] {
                let world = world_of(thread(Vec::new()), own.clone(), Vec::new());
                let result = world.call("link_pull_request", target).await.unwrap();
                let expected = json!({
                    "host": host,
                    "repository": "pingdotgg/t3code",
                    "number": 21353,
                    "url": format!("https://{host}/pingdotgg/t3code/pulls/21353"),
                });
                assert_has(&result, expected.clone());
                assert_has(&world.commands()[0], expected);
            }
        }
    }
}

#[tokio::test]
async fn builds_the_url_in_the_project_hosts_own_shape() {
    let gitlab = project(
        PROJECT,
        "gitlab.com",
        "group/sub/project",
        "git@gitlab.com:group/sub/project.git",
        "gitlab",
    );
    let world = world_of(thread(Vec::new()), Some(gitlab), Vec::new());
    for (target, url) in [
        (
            json!({ "repository": "group/sub/project", "number": 42 }),
            "https://gitlab.com/group/sub/project/-/merge_requests/42",
        ),
        (
            json!({ "host": "gitlab.example.test", "repository": "team/repo", "number": 7 }),
            "https://gitlab.example.test/team/repo/-/merge_requests/7",
        ),
        (
            json!({ "host": "github.com", "repository": "acme/web", "number": 9 }),
            "https://github.com/acme/web/pull/9",
        ),
    ] {
        let result = world.call("link_pull_request", target).await.unwrap();
        assert_eq!(result["url"], url);
    }
}

#[tokio::test]
async fn links_a_url_but_not_a_bare_number_when_the_projects_host_is_unknown() {
    let unknown = project(
        PROJECT,
        "scm.example.test",
        "tfs/collection/project/_git/repo",
        "http://dummy:secret@scm.example.test:8080/tfs/Collection/Project/_git/Repo",
        "unknown",
    );
    let world = world_of(thread(Vec::new()), Some(unknown), Vec::new());
    let bare = json!({ "repository": "tfs/Collection/Project/_git/Repo", "number": 124 });
    let error = world.call("link_pull_request", bare).await.unwrap_err();
    assert_eq!(error, TargetError::UrlUnavailable.message());
    let url = "https://scm.example.test/tfs/Collection/Project/_git/Repo/pullrequest/123";
    let result = world.call("link_pull_request", json!({ "url": url })).await;
    assert_has(
        &result.unwrap(),
        json!({
            "host": "scm.example.test",
            "repository": "tfs/collection/project/_git/repo",
            "number": 123,
            "url": url,
        }),
    );
    assert_eq!(world.command_numbers(), [123]);
}

#[tokio::test]
async fn says_when_repository_is_not_owner_repo_on_a_known_host() {
    let world = world(thread(Vec::new()));
    let target = json!({ "repository": "github.com/org/repo", "number": 1 });
    let error = world.call("link_pull_request", target).await.unwrap_err();
    assert_eq!(error, TargetError::RepositoryInvalid.message());
    assert_eq!(world.commands(), Vec::<Value>::new());
}

#[tokio::test]
async fn treats_a_duplicate_link_as_already_linked_rather_than_an_error() {
    let world = world(thread(vec![link(123)]));
    let url = "https://github.com/t3tools/t3code/pull/123";
    let result = world.call("link_pull_request", json!({ "url": url })).await;
    assert_eq!(result.unwrap()["alreadyLinked"], true);
    assert_eq!(world.commands(), Vec::<Value>::new());
}

#[tokio::test]
async fn unlinks_a_linked_pull_request_and_reports_a_missing_one_as_was_linked_false() {
    let world = world(thread(vec![link(5)]));
    let target = json!({ "repository": "t3tools/t3code", "number": 5 });
    let linked = world.call("unlink_pull_request", target).await.unwrap();
    assert_eq!(
        linked,
        json!({
            "host": "github.com",
            "repository": "t3tools/t3code",
            "number": 5,
            "wasLinked": true,
        })
    );
    let url = json!({ "url": "https://github.com/t3tools/t3code/pull/9" });
    let missing = world.call("unlink_pull_request", url).await.unwrap();
    assert_eq!(missing["wasLinked"], false);
    assert_eq!(world.command_numbers(), [5]);
}

#[tokio::test]
async fn reports_a_dismissed_stack_member_as_not_linked_and_leaves_it_dismissed() {
    let mut dismissed = link(9);
    dismissed["source"] = json!("stack-dismissed");
    let world = world(thread(vec![dismissed]));
    let target = json!({ "repository": "t3tools/t3code", "number": 9 });
    let result = world.call("unlink_pull_request", target).await.unwrap();
    assert_eq!(result["wasLinked"], false);
    assert_eq!(world.commands(), Vec::<Value>::new());
}

#[tokio::test]
async fn links_several_pull_requests_in_one_call() {
    let mut dismissed = link(2);
    dismissed["source"] = json!("stack-dismissed");
    let world = world(thread(vec![link(1), dismissed]));
    let url = |number: u64| format!("https://github.com/t3tools/t3code/pull/{number}");
    let other = "https://example.com/not-a-pr";
    let urls = json!({ "urls": [url(1), url(2), url(3), url(3), other] });
    let result = world.call("link_pull_requests", urls).await.unwrap();
    let group = |numbers: &[u64]| json!([{ "host": "github.com", "repository": "t3tools/t3code", "numbers": numbers }]);
    assert_eq!(
        result,
        json!({
            "linked": group(&[2, 3]),
            "alreadyLinked": group(&[1]),
            "linkedCount": 3,
            "invalidUrls": [other],
        })
    );
    assert_eq!(world.command_numbers(), [2, 3]);
}

#[tokio::test]
async fn unlinks_every_visible_pull_request_in_the_given_states_in_one_call() {
    let state = |number, state| branch_link(number, "head", "main", state);
    let mut dismissed = state(5, "merged");
    dismissed["source"] = json!("stack-dismissed");
    let links = vec![
        state(1, "merged"),
        state(2, "open"),
        state(3, "closed"),
        link(4),
        dismissed,
    ];
    let world = world(thread(links));
    let states = json!({ "states": ["closed", "merged"] });
    let result = world.call("unlink_pull_requests", states).await.unwrap();
    let group = |state: &str, number: u64| {
        json!({
            "host": "github.com",
            "repository": "t3tools/t3code",
            "state": state,
            "numbers": [number],
        })
    };
    assert_eq!(
        result,
        json!({
            "unlinked": [group("merged", 1), group("closed", 3)],
            "unlinkedCount": 2,
            "remaining": 2,
        })
    );
    assert_eq!(world.command_numbers(), [1, 3]);
}

fn listed(links: Vec<Value>, cursor: Option<&str>, states: Option<&[String]>) -> Value {
    let pulls = thread_pull_requests().unwrap();
    list_thread_pull_requests(&pulls, &thread(links), cursor, states)
}

fn numbers(result: &Value) -> Vec<u64> {
    let entries = result["pullRequests"].as_array().unwrap();
    entries
        .iter()
        .map(|it| it["number"].as_u64().unwrap())
        .collect()
}

#[test]
fn reports_an_older_forgejo_links_http_port_when_listing_thread_links() {
    let mut old = link(42);
    old["host"] = json!("forge.example");
    old["url"] = json!("http://forge.example:3000/t3tools/t3code/pulls/42");
    let result = listed(vec![old], None, None);
    assert_eq!(result["pullRequests"][0]["host"], "forge.example:3000");
}

#[tokio::test]
async fn lists_visible_links_with_host_state_and_derived_chain_order() {
    let mut dismissed = link(9);
    dismissed["source"] = json!("stack-dismissed");
    let links = vec![
        branch_link(3, "feat-c", "feat-b", "open"),
        branch_link(1, "feat-a", "main", "open"),
        branch_link(2, "feat-b", "feat-a", "open"),
        dismissed,
        link(10),
    ];
    let world = world(thread(links));
    let result = world.call("list_thread_pull_requests", json!({})).await;
    let result = result.unwrap();
    assert_eq!(numbers(&result), [1, 2, 3, 10]);
    assert_has(
        &result["pullRequests"][2],
        json!({
            "watching": false,
            "state": "open",
            "title": "PR 3",
            "headBranch": "feat-c",
            "baseBranch": "feat-b",
            "stack": { "kind": "derived", "position": 3, "size": 3 },
        }),
    );
    assert_has(
        &result["pullRequests"][3],
        json!({ "state": null, "title": null, "headBranch": null, "stack": null }),
    );
    assert_eq!(
        result["chains"],
        json!([
            { "kind": "derived", "numbers": [1, 2, 3] },
            { "kind": "derived", "numbers": [10] },
        ])
    );
}

#[test]
fn reports_a_native_stack_position_for_each_member() {
    let stack = json!({
        "kind": "native",
        "id": "stack-1",
        "number": 1,
        "url": "https://github.com/t3tools/t3code/stack/1",
        "base": "main",
        "layers": [
            { "number": 1, "headBranch": "a", "state": "open" },
            { "number": 2, "headBranch": "b", "state": "open" },
        ],
    });
    let member = |number| {
        let mut link = link(number);
        link["stack"] = stack.clone();
        link
    };
    let result = listed(vec![member(2), member(1)], None, None);
    let position = |at: u64| json!({ "kind": "native", "position": at, "size": 2 });
    assert_eq!(result["pullRequests"][0]["stack"], position(1));
    assert_eq!(result["pullRequests"][1]["stack"], position(2));
    assert_eq!(
        result["chains"],
        json!([{ "kind": "native", "numbers": [1, 2] }])
    );
}

#[test]
fn gives_pull_requests_built_on_the_same_one_the_same_position() {
    let links = vec![
        branch_link(1, "feat-a", "main", "open"),
        branch_link(2, "feat-b", "feat-a", "open"),
        branch_link(3, "feat-c", "feat-a", "open"),
    ];
    let result = listed(links, None, None);
    let positions: Vec<_> = (0..3)
        .map(|at| result["pullRequests"][at]["stack"]["position"].as_u64())
        .collect();
    assert_eq!(positions, [Some(1), Some(2), Some(2)]);
    assert_eq!(
        result["chains"],
        json!([{ "kind": "derived", "numbers": [1, 2, 3] }])
    );
}

#[test]
fn pages_a_large_list_once_through_with_each_pages_stacks_whole() {
    let mut links = vec![branch_link(1, "feat-a", "main", "open")];
    links.extend((2..120).map(link));
    links.push(branch_link(120, "feat-z", "feat-a", "open"));
    let mut pages = vec![listed(links.clone(), None, None)];
    while let Some(next) = pages.last().unwrap()["nextCursor"].as_str() {
        let next = next.to_owned();
        pages.push(listed(links.clone(), Some(&next), None));
    }
    let sizes: Vec<_> = pages.iter().map(|page| numbers(page).len()).collect();
    assert_eq!(sizes, [50, 50, 20]);
    let all: Vec<_> = pages.iter().flat_map(numbers).collect();
    assert_eq!(all, (1..=120).collect::<Vec<_>>());
    let stacks: Vec<usize> = pages
        .iter()
        .map(|page| {
            let chains = page["chains"].as_array().unwrap().iter();
            chains
                .filter(|chain| chain["numbers"] == json!([1, 120]))
                .count()
        })
        .collect();
    assert_eq!(stacks, [1, 0, 1]);
    // Unlinking the first page must not shift the cursor past PRs not yet seen.
    let cursor = pages[0]["nextCursor"].as_str();
    let after = listed(links.split_off(50), cursor, None);
    assert_eq!(numbers(&after), (51..=100).collect::<Vec<_>>());
}

#[test]
fn filters_by_state_before_paging_counting_a_pr_with_no_known_state_as_open() {
    let mut links: Vec<_> = (1..=50)
        .map(|number| branch_link(number, "head", "main", "merged"))
        .collect();
    links.extend((51..=60).map(link));
    let open = listed(links.clone(), None, Some(&["open".to_owned()]));
    assert_eq!(numbers(&open), (51..=60).collect::<Vec<_>>());
    assert_eq!(open["nextCursor"], Value::Null);
    let merged = listed(links, None, Some(&["merged".to_owned()]));
    assert_eq!(merged["nextCursor"], Value::Null);
}

#[tokio::test]
async fn writes_guides_through_the_project_whose_checkout_is_each_pull_requests_repository() {
    let web = project(
        "project-web",
        "github.com",
        "acme/web",
        "git@github.com:acme/web.git",
        "github",
    );
    // A fork's canonical key follows its upstream; its own repository is `origin`.
    let mut fork = project(
        "project-fork",
        "github.com",
        "acme/web",
        "https://github.com/acme/web.git",
        "github",
    );
    fork["repositoryIdentity"]["locator"]["remoteName"] = json!("upstream");
    fork["repositoryIdentity"]["origin"] = json!({
        "canonicalKey": "github.com/someone/web",
        "remoteUrl": "https://github.com/someone/web.git",
    });
    let world = world_of(
        thread(Vec::new()),
        Some(t3code()),
        vec![t3code(), web, fork],
    );
    let targets = json!({ "pullRequests": [
        { "url": "https://github.com/acme/web/pull/7" },
        { "repository": "t3tools/t3code", "number": 12 },
        { "url": "https://github.com/someone/else/pull/1" },
        { "url": "https://github.com/someone/web/pull/3" },
    ] });
    let result = world.call("write_pull_request_guides", targets).await;
    let guides = result.unwrap()["guides"].clone();
    let outcomes: Vec<_> = (0..4).map(|at| guides[at]["outcome"].clone()).collect();
    assert_eq!(outcomes, ["started", "started", "failed", "started"]);
    let detail = guides[2]["detail"].as_str().unwrap();
    assert!(
        detail.contains("No project in this environment"),
        "{detail}"
    );
    let mut written: Vec<_> = world
        .forge
        .inputs("generate")
        .iter()
        .map(|it| (it["number"].as_u64(), it["projectId"].clone()))
        .collect();
    written.sort_by_key(|(number, _)| *number);
    assert_eq!(
        written,
        [
            (Some(3), json!("project-fork")),
            (Some(7), json!("project-web")),
            (Some(12), json!(PROJECT)),
        ]
    );
}

#[tokio::test]
async fn reports_an_unreadable_entry_on_its_own_and_still_writes_the_rest_of_the_batch() {
    let world = world(thread(Vec::new()));
    let targets = json!({ "pullRequests": [
        { "url": "https://example.com/not-a-pull-request" },
        { "repository": "t3tools/t3code" },
        { "repository": "t3tools/t3code", "number": 5 },
    ] });
    let result = world.call("write_pull_request_guides", targets).await;
    let guides = result.unwrap()["guides"].clone();
    let detail = |at: usize| guides[at]["detail"].clone();
    assert_eq!(detail(0), TargetError::UrlInvalid.message());
    assert_eq!(detail(1), TargetError::Incomplete.message());
    assert_eq!(guides[2]["outcome"], "started");
    assert_eq!(world.forge.inputs("generate").len(), 1);
}

#[tokio::test]
async fn reads_a_guide_on_a_host_readable_without_a_checkout_through_the_callers_project() {
    let api = project(
        PROJECT,
        "bitbucket.org",
        "acme/api",
        "git@bitbucket.org:acme/api.git",
        "bitbucket",
    );
    let world = world_of(thread(Vec::new()), Some(api.clone()), vec![api]);
    let url = "https://bitbucket.org/acme/web/pull-requests/123";
    let result = world
        .call("read_pull_request_guide", json!({ "url": url }))
        .await;
    assert_has(
        &result.unwrap(),
        json!({
            "host": "bitbucket.org",
            "repository": "acme/web",
            "number": 123,
            "guide": null,
            "currentHeadSha": "head-1",
            "stale": false,
        }),
    );
}

#[tokio::test]
async fn finds_an_azure_dev_ops_checkout_for_a_pull_request_named_by_its_full_path() {
    let azure = project(
        "project-azure",
        "dev.azure.com",
        "org/project/_git/web",
        "https://dev.azure.com/org/project/_git/web",
        "azure-devops",
    );
    let world = world_of(thread(Vec::new()), Some(t3code()), vec![t3code(), azure]);
    let targets = json!({ "pullRequests": [
        { "host": "dev.azure.com", "repository": "org/project/_git/web", "number": 9 },
    ] });
    let result = world.call("write_pull_request_guides", targets).await;
    assert_eq!(result.unwrap()["guides"][0]["outcome"], "started");
    assert_eq!(
        world.forge.inputs("generate")[0]["projectId"],
        "project-azure"
    );
}

fn detail() -> Value {
    let check = |name: &str, status: &str| json!({ "name": name, "status": status, "description": null, "url": null });
    let mut approval = check("Approval", "action-required");
    approval["placeholder"] = json!(true);
    json!({
        "title": "Add tools",
        "body": "Adds tools.",
        "state": "open",
        "isDraft": false,
        "visibility": "private",
        "author": null,
        "headBranch": "tools",
        "baseBranch": "main",
        "headSha": "abc123",
        "mergeability": "mergeable",
        "checks": [
            check("CI", "success"),
            check("Lint", "failure"),
            check("E2E", "cancelled"),
            check("Deploy", "pending"),
            approval,
            check("Docs", "skipped"),
            check("Preview", "neutral"),
        ],
    })
}

fn review_thread(id: &str, resolved: bool) -> Value {
    json!({
        "id": id,
        "path": "a.ts",
        "line": 1,
        "isResolved": resolved,
        "isOutdated": false,
        "comments": [],
    })
}

fn activity(threads: Vec<Value>) -> Value {
    json!({
        "comments": [],
        "commentsTruncated": false,
        "reviewThreads": threads,
    })
}

fn reads(method: &str, threads: Vec<Value>) -> Option<Result<Value, Refusal>> {
    match method {
        "detail" => Some(Ok(detail())),
        "activity" => Some(Ok(activity(threads))),
        _ => None,
    }
}

#[tokio::test]
async fn reads_the_threads_branch_pr_compactly_adding_only_the_sections_asked() {
    let truncated = Arc::new(Mutex::new(false));
    let shared = Arc::clone(&truncated);
    let world = world(branch_thread()).answering(move |method, _| {
        let threads = vec![
            review_thread("open-thread", false),
            review_thread("done-thread", true),
        ];
        let mut answer = reads(method, threads)?;
        if method == "activity" {
            let truncated = *shared.lock().unwrap();
            answer = answer.map(|mut activity| {
                activity["reviewThreadsTruncated"] = json!(truncated);
                activity
            });
        }
        Some(answer)
    });
    let read = |arguments| world.call("pull_request_read", arguments);
    let compact = read(json!({})).await.unwrap();
    assert_has(
        &compact,
        json!({
            "visibility": "private",
            "headSha": "abc123",
            "checks": {
                "passed": 1, "skipped": 1, "neutral": 1, "pending": 1,
                "failed": ["Lint", "E2E"], "incomplete": true,
            },
            "unresolvedThreads": 1,
        }),
    );
    for key in [
        "body",
        "checkRuns",
        "conversation",
        "unresolvedThreadsTruncated",
    ] {
        assert!(compact.get(key).is_none(), "{key}");
    }
    let result = read(json!({ "include": ["body", "threads"] }))
        .await
        .unwrap();
    assert_eq!(
        world.forge.inputs("detail")[1],
        json!({
            "projectId": PROJECT,
            "host": "github.com",
            "repository": "t3tools/t3code",
            "number": 42,
            "allowStale": false,
        })
    );
    assert_eq!(result["body"], "Adds tools.");
    assert!(result.get("checkRuns").is_none());
    assert!(result["conversation"].get("comments").is_none());
    let threads = result["conversation"]["reviewThreads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], "open-thread");
    // Unfetched threads may be unresolved, so the compact count says it is partial.
    *truncated.lock().unwrap() = true;
    let partial = read(json!({})).await.unwrap();
    assert_eq!(partial["unresolvedThreadsTruncated"], true);
    let comments = read(json!({ "include": ["comments"] })).await.unwrap();
    assert_eq!(comments["conversation"]["truncated"], false);
    let threads = read(json!({ "include": ["threads"] })).await.unwrap();
    assert_eq!(threads["conversation"]["truncated"], true);
}

#[tokio::test]
async fn reads_an_azure_dev_ops_pr_by_number_at_its_organization_and_project() {
    let azure = project(
        PROJECT,
        "dev.azure.com",
        "contoso/project/_git/repo",
        "https://contoso@dev.azure.com/contoso/project/_git/repo",
        "azure-devops",
    );
    let world = world_of(thread(Vec::new()), Some(azure), Vec::new())
        .answering(|method, _| reads(method, Vec::new()));
    let result = world
        .call("pull_request_read", json!({ "number": 123 }))
        .await
        .unwrap();
    let repository = "contoso/project/_git/repo";
    assert_has(
        &result,
        json!({
            "host": "dev.azure.com",
            "repository": repository,
            "number": 123,
            "url": "https://dev.azure.com/contoso/project/_git/repo/pullrequest/123",
        }),
    );
    assert_has(
        &world.forge.inputs("detail")[0],
        json!({ "host": "dev.azure.com", "repository": repository, "number": 123 }),
    );
}

#[tokio::test]
async fn pages_a_long_conversation_and_the_pr_list_through_the_cursors_they_return() {
    let resolved = Arc::new(Mutex::new(false));
    let shared = Arc::clone(&resolved);
    let comment = |body: String| json!({ "id": "c", "author": null, "body": body, "createdAt": "2026-11-01T00:00:00Z" });
    let world = world(branch_thread()).answering(move |method, input| {
        let long = |id: &str| {
            let mut thread = review_thread(id, false);
            thread["comments"] = json!([comment("x".repeat(20_000))]);
            thread
        };
        let mut first = long("first");
        first["isResolved"] = json!(*shared.lock().unwrap());
        first["nextCommentsCursor"] = json!("later");
        let threads = vec![first, long("second"), review_thread("done-thread", true)];
        match method {
            "threadComments" => Some(Ok(json!({
                "comments": [comment("reply".to_owned())],
                "nextCursor": null,
            }))),
            "list" => {
                let first = input.get("cursors").is_none();
                let next = if first {
                    json!({ "t3tools/t3code": "page-2" })
                } else {
                    json!({})
                };
                Some(Ok(json!({
                    "entries": [], "errors": [], "truncated": first, "nextCursors": next,
                })))
            }
            _ => reads(method, threads),
        }
    });
    let read = |arguments| world.call("pull_request_read", arguments);
    let first = read(json!({ "include": ["threads"] })).await.unwrap();
    let threads = &first["conversation"]["reviewThreads"];
    assert_has(&threads[0], json!({ "id": "first", "moreComments": false }));
    assert_eq!(threads[0]["comments"][1]["body"], "reply");
    let cursor = first["conversation"]["nextCursor"].as_str().unwrap();
    // The agent resolves what it read; the next page still starts at the next thread.
    *resolved.lock().unwrap() = true;
    let second = read(json!({ "cursor": cursor })).await.unwrap();
    assert!(second["conversation"].get("comments").is_none());
    let threads = second["conversation"]["reviewThreads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], "second");
    assert_eq!(second["conversation"]["nextCursor"], Value::Null);
    // A cursor past the current end finishes instead of repeating an empty page.
    let stale = json!({ "threads": 99, "comments": null, "includeResolved": false });
    let stale = super::super::read::encode_cursor(&stale);
    let past = read(json!({ "cursor": stale })).await.unwrap();
    assert_has(
        &past["conversation"],
        json!({ "reviewThreads": [], "nextCursor": null }),
    );
    let page = world.call("pull_request_list", json!({})).await.unwrap();
    let cursor = json!({ "cursor": page["nextCursor"] });
    world.call("pull_request_list", cursor).await.unwrap();
    let listed = world.forge.inputs("list");
    assert!(listed[0].get("cursors").is_none());
    assert_eq!(listed[1]["cursors"], json!({ "t3tools/t3code": "page-2" }));
    let invalid = read(json!({ "cursor": "not-a-cursor" })).await;
    assert_eq!(
        invalid.unwrap_err(),
        "This cursor is not from this tool. Pass a nextCursor from its last result."
    );
}

#[tokio::test]
async fn filters_matching_pull_requests_when_the_host_cannot_search() {
    let entry = |number: u64, title: &str, author: &str| {
        json!({
            "host": "dev.azure.com", "number": number, "title": title,
            "url": format!("https://dev.azure.com/contoso/project/_git/repo/pullrequest/{number}"),
            "author": { "login": author }, "headBranch": "feature", "baseBranch": "main",
            "state": "open", "isDraft": false, "reviewDecision": null, "checksState": null,
            "updatedAt": "2026-11-01T00:00:00Z",
        })
    };
    let entries = vec![
        entry(7, "Other change", "bob"),
        entry(8, "TICKET-4711 Fix the login", "ana"),
        entry(9, "Another change", "sam"),
    ];
    let world = world(branch_thread()).answering(move |method, _| {
        (method == "list").then(|| {
            Ok(json!({
                "providers": [
                    { "host": "dev.azure.com", "searchesOnHost": false },
                ],
                "entries": entries.clone(), "errors": [], "truncated": true,
                "nextCursors": { "contoso/project/_git/repo": "page-2" },
            }))
        })
    });
    let by_title = world
        .call("pull_request_list", json!({ "query": "ticket-4711" }))
        .await
        .unwrap();
    assert_eq!(by_title["pullRequests"].as_array().unwrap().len(), 1);
    assert_eq!(by_title["pullRequests"][0]["number"], 8);
    assert!(by_title["note"].as_str().unwrap().contains("only checked"));
    assert!(by_title["nextCursor"].is_string());

    let by_author = world
        .call("pull_request_list", json!({ "query": "bob" }))
        .await
        .unwrap();
    assert_eq!(by_author["pullRequests"].as_array().unwrap().len(), 1);
    assert_eq!(by_author["pullRequests"][0]["number"], 7);
    let by_number = world
        .call("pull_request_list", json!({ "query": "#9" }))
        .await
        .unwrap();
    assert_eq!(by_number["pullRequests"].as_array().unwrap().len(), 1);
    assert_eq!(by_number["pullRequests"][0]["number"], 9);

    let searched =
        world_of(branch_thread(), Some(t3code()), vec![t3code()]).answering(move |method, _| {
            (method == "list").then(|| {
                Ok(json!({
                    "providers": [{ "host": "github.com", "searchesOnHost": true }],
                    "entries": [entry(7, "Other", "bob"), entry(8, "TICKET-4711", "ana")],
                    "errors": [], "truncated": false, "nextCursors": {},
                }))
            })
        });
    let result = searched
        .call("pull_request_list", json!({ "query": "TICKET-4711" }))
        .await
        .unwrap();
    assert_eq!(result["pullRequests"].as_array().unwrap().len(), 2);
    assert!(result.get("note").is_none());
}

#[tokio::test]
async fn asks_for_a_number_when_the_threads_branch_has_no_pr() {
    let world = world(thread(Vec::new()));
    let error = world.call("pull_request_read", json!({})).await;
    assert_eq!(error.unwrap_err(), BRANCH_HAS_NONE);
}

#[tokio::test]
async fn reads_the_pr_this_thread_opened_before_status_sync_reports_it() {
    let opened = |head: &'static str| {
        let mut created = link(43);
        created["source"] = json!("created");
        let mut shell = thread(vec![created]);
        shell["branch"] = json!("tools");
        world(shell).answering(move |method, _| match method {
            "summary" => Some(Ok(json!({ "state": "open", "headBranch": head }))),
            _ => reads(method, Vec::new()),
        })
    };
    let synced = opened("tools");
    synced.call("pull_request_read", json!({})).await.unwrap();
    assert_eq!(synced.forge.inputs("detail")[0]["number"], 43);
    // Before sync, the host says which branch it came from; another branch's is not this one.
    let moved = opened("old").call("pull_request_read", json!({})).await;
    assert_eq!(moved.unwrap_err(), BRANCH_HAS_NONE);
    // After a switch to another branch, the PR opened from the old one is not the branch's.
    let mut old = branch_link(43, "old", "main", "open");
    old["source"] = json!("created");
    let mut shell = thread(vec![old]);
    shell["branch"] = json!("new");
    let switched = world(shell);
    let title = json!({ "title": "New title" });
    let error = switched.call("pull_request_update", title).await;
    assert_eq!(error.unwrap_err(), BRANCH_HAS_NONE);
}

#[tokio::test]
async fn merges_pinned_to_the_head_the_agent_checked() {
    let world = world(branch_thread())
        .answering(|method, _| (method == "summary").then(|| Ok(json!({ "state": "open" }))));
    let arguments = json!({ "expectedHeadSha": "abc123", "method": "squash", "auto": true });
    let result = world.call("pull_request_merge", arguments).await.unwrap();
    assert_has(&result, json!({ "number": 42, "state": "open" }));
    assert_has(
        &world.forge.inputs("runAction")[0],
        json!({
            "number": 42,
            "action": "enable-auto-merge",
            "expectedHeadSha": "abc123",
            "mergeMethod": "squash",
        }),
    );
}

#[tokio::test]
async fn a_stack_merge_pins_every_open_layer_up_to_the_pr() {
    let heads = Arc::new(Mutex::new((Some("bbb"), "stale")));
    let shared = Arc::clone(&heads);
    let world = world(branch_thread()).answering(move |method, _| {
        let (lower, target) = *shared.lock().unwrap();
        let layer = |number: u64, state: &str, head: Option<&str>| {
            let mut layer = json!({ "number": number, "state": state });
            if let Some(head) = head {
                layer["headSha"] = json!(head);
            }
            layer
        };
        match method {
            "stack" => Some(Ok(json!({ "number": 7, "layers": [
                layer(40, "merged", Some("aaa")),
                layer(41, "open", lower),
                layer(42, "open", Some(target)),
                layer(43, "open", Some("ddd")),
            ] }))),
            "summary" => Some(Ok(json!({ "state": "merged" }))),
            _ => None,
        }
    });
    let merge = |head: &str| {
        world.call(
            "pull_request_merge",
            json!({ "expectedHeadSha": head, "stack": true }),
        )
    };
    let pinned = |head: &str| {
        json!([
            { "number": 41, "headSha": "bbb" },
            { "number": 42, "headSha": head },
        ])
    };
    merge("ccc").await.unwrap();
    assert_has(
        &world.forge.inputs("runAction")[0],
        json!({ "action": "merge", "stackNumber": 7, "expectedStackHeads": pinned("ccc") }),
    );
    let full = "c0ffee1234567890abcdef1234567890abcdef12";
    heads.lock().unwrap().1 = full;
    merge("c0ffee1").await.unwrap();
    assert_eq!(
        world.forge.inputs("runAction")[1]["expectedStackHeads"],
        pinned(full)
    );
    heads.lock().unwrap().0 = None;
    let unpinned = merge("ccc").await.unwrap_err();
    assert!(unpinned.contains("cannot be pinned"), "{unpinned}");
    assert_eq!(world.forge.inputs("runAction").len(), 2);
}

#[tokio::test]
async fn re_running_checks_reopens_a_watch_that_saw_its_checks_finish() {
    for (checks_pending, reran, reopened) in [
        (Some(false), true, 1),
        // Nothing re-ran, or the watch has no answer to clear.
        (Some(false), false, 0),
        (None, true, 0),
    ] {
        let mut watched = link(42);
        watched["watch"] = json!({ "headSha": "abc123" });
        if let Some(pending) = checks_pending {
            watched["watch"]["checksPending"] = json!(pending);
        }
        let mut shell = branch_thread();
        shell["pullRequests"] = json!([watched]);
        let world = world(shell).answering(move |method, _| {
            (method == "rerunChecks")
                .then(|| Ok(json!([{ "name": "test", "rerun": reran, "detail": null }])))
        });
        world.call("ci_rerun", json!({})).await.unwrap();
        let commands = world.commands();
        assert_eq!(commands.len(), reopened);
        if let Some(command) = commands.first() {
            assert_eq!(command["type"], "thread.pull-request-watch.checks-reopen");
        }
    }
}

/// A thread in a worktree of its own, with the arguments of its new pull request.
fn creating(draft: bool, private: bool) -> (Value, Value) {
    let mut shell = thread(Vec::new());
    shell["worktreePath"] = json!("/workspace/worktree");
    let arguments = json!({
        "title": "Add tools", "body": "Adds tools.", "draft": draft, "private": private,
    });
    (shell, arguments)
}

#[tokio::test]
async fn creates_a_pr_from_the_threads_checkout_and_links_it() {
    let (mut shell, arguments) = creating(true, true);
    shell["lineage"] = json!({ "relationshipToParent": "subagent" });
    let world = world(shell);
    let result = world.call("pull_request_create", arguments).await;
    assert_eq!(
        result.unwrap(),
        json!({
            "host": "github.com",
            "repository": "t3tools/t3code",
            "number": 43,
            "url": "https://github.com/t3tools/t3code/pull/43",
            "created": true,
            "next": CHILD_PULL_REQUEST_REPORT_NEXT,
        })
    );
    let input = NewPullRequest {
        cwd: "/workspace/worktree".to_owned(),
        title: "Add tools".to_owned(),
        body: "Adds tools.".to_owned(),
        base: None,
        draft: true,
        private: true,
    };
    assert_eq!(*world.opener.asked.lock().unwrap(), [input]);
    assert_eq!(world.commands().len(), 1);
    assert_has(
        &world.commands()[0],
        json!({ "type": "thread.pull-request.link", "number": 43, "source": "created" }),
    );
    // The host opened it as a draft itself.
    assert_eq!(world.forge.methods(), Vec::<String>::new());
}

#[tokio::test]
async fn drafts_the_pr_a_host_opened_as_ready_once() {
    let (shell, arguments) = creating(true, false);
    let ready = world(shell.clone()).opening(Ok(opened(true, false)));
    let result = ready.call("pull_request_create", arguments.clone()).await;
    assert_eq!(result.unwrap()["created"], true);
    assert_eq!(
        ready.forge.inputs("runAction"),
        [json!({
            "projectId": PROJECT,
            "host": "github.com",
            "repository": "t3tools/t3code",
            "number": 43,
            "action": "draft",
        })]
    );
    // A retry finds the draft it made.
    let again = world(shell)
        .opening(Ok(opened(false, false)))
        .answering(|method, _| (method == "summary").then(|| Ok(json!({ "isDraft": true }))));
    let result = again.call("pull_request_create", arguments).await;
    assert_eq!(result.unwrap()["created"], false);
    assert_eq!(again.forge.methods(), ["summary"]);
}

#[tokio::test]
async fn an_opened_pr_is_never_left_to_node() {
    let (shell, arguments) = creating(true, false);
    let world = world(shell)
        .opening(Ok(opened(true, false)))
        .answering(|_, _| Some(Err(Refusal::Node)));
    let refused = world.call("pull_request_create", arguments).await;
    assert_eq!(
        refused.unwrap_err(),
        format!(
            "Git manager failed in createPullRequest: Opened the pull request, but could not make it a draft: {PARTLY_DONE}"
        )
    );
    assert_eq!(world.commands(), Vec::<Value>::new());
}

#[tokio::test]
async fn says_why_a_pr_was_not_opened_or_not_found() {
    let (shell, arguments) = creating(false, false);
    let failed = "Git manager failed in runPrStep: No.".to_owned();
    let refused = world(shell.clone()).opening(Err(Stop::Error(failed.clone())));
    let answer = refused.call("pull_request_create", arguments.clone()).await;
    assert_eq!(answer.unwrap_err(), failed);

    let mut unlisted = opened(true, true);
    unlisted.pull_request.url = None;
    let unlisted = world(shell.clone()).opening(Ok(unlisted));
    let answer = unlisted
        .call("pull_request_create", arguments.clone())
        .await;
    assert_eq!(answer.unwrap_err(), NOT_LISTED_YET);
    assert_eq!(unlisted.commands(), Vec::<Value>::new());

    let homeless = world_of(shell, None, Vec::new());
    let answer = homeless.call("pull_request_create", arguments).await;
    assert_eq!(answer.unwrap_err(), project_not_found(""));
    assert!(homeless.opener.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn replies_to_and_resolves_a_review_thread_and_refuses_resolving_without_one() {
    let world = world(branch_thread()).answering(|method, input| {
        (method == "setThreadResolution" && input["threadId"] == "locked-thread")
            .then(|| Err(operation_error("Locked.")))
    });
    let respond = |arguments| world.call("pull_request_respond", arguments);
    let reply =
        |thread: &str| json!({ "reviewThreadId": thread, "body": "Fixed.", "resolved": true });
    let result = respond(reply("open-thread")).await.unwrap();
    assert_has(&result, json!({ "replied": true, "resolved": true }));
    assert_eq!(
        world.forge.methods(),
        ["replyToThread", "setThreadResolution"]
    );
    let partial = respond(reply("locked-thread")).await.unwrap_err();
    assert!(partial.starts_with("The reply was posted"), "{partial}");
    let bare = respond(json!({ "body": "Done", "resolved": true })).await;
    assert_eq!(bare.unwrap_err(), "resolved needs reviewThreadId.");
}

#[tokio::test]
async fn places_review_comments_by_the_diff_page_that_shows_their_line() {
    let world = world(branch_thread()).answering(|method, input| {
        let first = concat!(
            "diff --git a/a.ts b/a.ts\n--- a/a.ts\n+++ b/a.ts\n",
            "@@ -1,2 +1,2 @@\n-old\n+new\n same\n"
        );
        let second = concat!(
            "diff --git a/b.ts b/b.ts\n--- a/b.ts\n+++ b/b.ts\n",
            "@@ -9,1 +9,2 @@\n kept\n+added\n"
        );
        (method == "diff").then(|| {
            Ok(if input["cursor"] == "second" {
                json!({ "patch": second, "nextCursor": null })
            } else {
                json!({ "patch": first, "nextCursor": "second" })
            })
        })
    });
    let review = |arguments| world.call("pull_request_review", arguments);
    let placed = json!({
        "verdict": "request-changes",
        "body": "Two things.",
        "comments": [
            { "path": "b.ts", "line": 10, "startLine": 9, "body": "Why?" },
            { "path": "a.ts", "line": 1, "side": "old", "body": "Keep this." },
        ],
    });
    review(placed).await.unwrap();
    let comments = world.forge.inputs("submitReview")[0]["comments"].clone();
    assert_eq!(comments[0]["position"]["kind"], "added");
    assert_eq!(comments[0]["startPosition"]["kind"], "context");
    assert_eq!(comments[1]["position"]["kind"], "deleted");
    for (path, line, start, missing) in [
        ("a.ts", 40, None, "a.ts line 40 (new side)"),
        // A range whose start the diff shows names its end, the line that is missing.
        ("b.ts", 40, Some(9), "b.ts line 40 (new side)"),
        // A range whose end the diff shows still names its start.
        ("b.ts", 10, Some(2), "b.ts line 2 (new side)"),
    ] {
        let mut comment = json!({ "path": path, "line": line, "body": "Here?" });
        if let Some(start) = start {
            comment["startLine"] = json!(start);
        }
        let error = review(json!({ "verdict": "comment", "comments": [comment] })).await;
        let error = error.unwrap_err();
        assert!(error.starts_with(missing), "{error}");
    }
    assert_eq!(world.forge.inputs("submitReview").len(), 1);
}

#[tokio::test]
async fn pins_a_review_to_the_head_the_caller_read_and_approves_only_with_one() {
    let world = world(branch_thread());
    let review = |arguments| world.call("pull_request_review", arguments);
    let pinned = json!({ "verdict": "approve", "expectedHeadSha": "abc1234def5678" });
    review(pinned).await.unwrap();
    let unpinned = review(json!({ "verdict": "approve" })).await.unwrap_err();
    assert!(unpinned.contains("expectedHeadSha"), "{unpinned}");
    review(json!({ "verdict": "comment", "body": "A question." }))
        .await
        .unwrap();
    let reviews = world.forge.inputs("submitReview");
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0]["expectedHeadSha"], "abc1234def5678");
    assert!(reviews[1].get("expectedHeadSha").is_none());
}

#[tokio::test]
async fn updates_labels_requests_reviewers_by_login_and_closes_the_pr() {
    let world = world(branch_thread()).answering(|method, input| {
        (method == "reviewerCandidates").then(|| {
            let login = if input["query"] == "Octo" {
                "octo"
            } else {
                "x"
            };
            Ok(json!({ "candidates": [
                { "id": "MDQ6VXNlcjE=", "kind": "user", "login": login },
                { "id": "core", "kind": "team", "login": "acme/core" },
            ] }))
        })
    });
    let update = json!({
        "addLabels": ["bug"],
        "removeLabels": ["wip"],
        "requestReviewers": ["Octo", "acme/core"],
        "state": "closed",
    });
    world.call("pull_request_update", update).await.unwrap();
    assert_eq!(
        world.forge.methods(),
        [
            "setLabels",
            "setLabels",
            "reviewerCandidates",
            "reviewerCandidates",
            "requestReviewers",
            "runAction",
        ]
    );
    assert_eq!(
        world.forge.inputs("requestReviewers")[0]["reviewers"],
        json!([{ "id": "MDQ6VXNlcjE=", "kind": "user" }, { "id": "core", "kind": "team" }])
    );
    assert_eq!(world.forge.inputs("runAction")[0]["action"], "close");
    let nobody = json!({ "requestReviewers": ["nobody"] });
    let unknown = world.call("pull_request_update", nobody).await.unwrap_err();
    assert!(unknown.contains("No reviewer named nobody"), "{unknown}");
}

#[tokio::test]
async fn watches_a_pull_request_and_stops() {
    let world = world(thread(Vec::new())).answering(|method, _| {
        (method == "freshSummary").then(|| Ok(json!({ "state": "open", "checksState": "passing" })))
    });
    let url = "https://github.com/t3tools/t3code/pull/8";
    let watched = world
        .call(
            "watch_pull_request",
            json!({ "url": url, "until": "merged" }),
        )
        .await
        .unwrap();
    assert_has(
        &watched,
        json!({
            "watching": true,
            "wasWatching": false,
            "checksState": "passing",
            "next": CHECKS_ALREADY_PASSED_WATCH_NEXT,
        }),
    );
    assert_has(
        &world.commands()[0],
        json!({ "type": "thread.pull-request.watch", "until": "merged", "checksPending": false }),
    );
}

#[tokio::test]
async fn does_not_watch_a_pull_request_that_ended_or_from_a_subagent() {
    let url = json!({ "url": "https://github.com/t3tools/t3code/pull/8" });
    let ended = world(thread(Vec::new())).answering(|method, _| {
        (method == "freshSummary").then(|| Ok(json!({ "state": "closed" })))
    });
    let result = ended.call("watch_pull_request", url.clone()).await.unwrap();
    assert_has(&result, json!({ "watching": false, "state": "closed" }));
    assert_eq!(ended.commands(), Vec::<Value>::new());
    let mut shell = thread(Vec::new());
    shell["lineage"] = json!({ "relationshipToParent": "subagent" });
    let child = world(shell);
    let refused = child.call("watch_pull_request", url).await.unwrap_err();
    assert!(
        refused.starts_with("This thread is a subagent"),
        "{refused}"
    );
}

#[tokio::test]
async fn keeps_a_call_it_already_wrote_from_going_to_node() {
    let world = world(branch_thread())
        .answering(|method, _| (method == "runAction").then(|| Err(Refusal::Node)));
    let update = json!({ "title": "New", "state": "closed" });
    let error = world.call("pull_request_update", update).await;
    assert_eq!(error.unwrap_err(), PARTLY_DONE);
    let untouched = json!({ "state": "closed" });
    let handed = world.call("pull_request_update", untouched).await;
    assert_eq!(handed.unwrap_err(), "to node");
}
