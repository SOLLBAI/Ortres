//! Repeats what the real Git services of Node answered (`rust/fixtures/golden/git_without_node`), in
//! repositories made the same way.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ortres_protocol::Failure;
use pretty_assertions::assert_eq;
use serde_json::Map;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use super::*;
use crate::background::background_policy::BackgroundScope;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    SourceControlApiDiscoverySpec, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::methods::{Deferred, hand_back_because};
use crate::owned_tables::testing::{TASK_FOLDERS, TestTables, tables};
use crate::project::project_service::test_fixture::temp_directory;
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, SourceControlProvider, SourceControlProviderError,
    SourceControlRepositoryCloneUrls,
};
use crate::source_control::server_source_control_host::git::HostGit;
use crate::source_control::source_control_provider_registry::{
    SourceControlProviderRegistration, SourceControlProviderRegistryServices,
};
use crate::source_control::test_host::ProbeHost;
use crate::vcs_write::{LOCK_TIMED_OUT, WriteLease, WriteLock, create_ref, pull, switch_ref};

const LIMIT: Duration = Duration::from_secs(20);
/// For what must not happen.
const QUIET: Duration = Duration::from_millis(100);
const DATE: &str = "2026-01-01T00:00:00Z";

fn golden() -> &'static Value {
    static GOLDEN: OnceLock<Value> = OnceLock::new();
    GOLDEN.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/git_without_node/node.json");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    })
}

type Asked<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

/// A GitHub that lists what a step says, by head selector.
struct GitHub {
    work: String,
    lists: Mutex<Value>,
    listed: Mutex<Vec<Value>>,
}

impl GitHub {
    fn list(&self, input: &ListChangeRequestsInput) -> Option<Vec<ChangeRequest>> {
        let selector = &input.head_selector;
        self.listed.lock().unwrap().push(json!({
            "headSelector": selector,
            "state": input.state,
            "limit": input.limit,
            "repository": input.repository,
        }));
        let lists = self.lists.lock().unwrap();
        let lists = lists.as_object()?;
        let key = match &input.repository {
            Some(repository) => format!("{repository} {selector}"),
            None => selector.clone(),
        };
        let found = lists.get(&key).and_then(Value::as_array);
        let read = |pr: &Value| {
            let mut pr = pr.clone();
            pr["provider"] = json!("github");
            if let Some(branch) = pr["headOf"].as_str() {
                pr["headSha"] = json!(git(&self.work, &["rev-parse", branch]));
            }
            serde_json::from_value(pr).unwrap()
        };
        Some(found.into_iter().flatten().map(read).collect())
    }
}

fn unused<T: 'static>() -> Asked<T> {
    Box::pin(std::future::pending())
}

impl SourceControlProvider for GitHub {
    fn kind(&self) -> &str {
        "github"
    }

    fn list_change_requests(&self, input: ListChangeRequestsInput) -> Asked<Vec<ChangeRequest>> {
        let found = self.list(&input).ok_or_else(|| SourceControlProviderError {
            provider: "github".to_owned(),
            operation: "listChangeRequests".to_owned(),
            cwd: input.cwd,
            command: None,
            repository: None,
            reference: None,
            detail: "The host is away.".to_owned(),
            cause: None,
        });
        Box::pin(std::future::ready(found))
    }

    fn get_change_request(&self, _: GetChangeRequestInput) -> Asked<ChangeRequest> {
        unused()
    }

    fn create_change_request(&self, _: CreateChangeRequestInput) -> Asked<()> {
        unused()
    }

    fn get_repository_clone_urls(
        &self,
        _: GetRepositoryCloneUrlsInput,
    ) -> Asked<SourceControlRepositoryCloneUrls> {
        unused()
    }

    fn create_repository(
        &self,
        _: CreateRepositoryInput,
    ) -> Asked<SourceControlRepositoryCloneUrls> {
        unused()
    }

    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Asked<Option<String>> {
        unused()
    }

    fn checkout_change_request(&self, _: CheckoutChangeRequestInput) -> Asked<()> {
        unused()
    }
}

fn hosts(github: Arc<GitHub>) -> Hosts {
    let definitions = Arc::new(built_in_source_control_definitions().unwrap());
    let mut host = ProbeHost::versions(|_| None);
    host.remotes = json!({
        "remotes": [{ "name": "origin", "url": "https://github.com/acme/shop.git" }],
    });
    let services = SourceControlProviderRegistryServices {
        cwd: "/server".to_owned(),
        host: Arc::new(host),
        definitions: Arc::clone(&definitions),
        host_services: Arc::new(|| HostServices {
            platform: "linux".to_owned(),
            architecture: "x64".to_owned(),
            environment: HashMap::new(),
            resolve_executable: Arc::new(|_, _, _| None),
        }),
        clock: Arc::new(Instant::now),
    };
    let registration = SourceControlProviderRegistration {
        kind: "github".to_owned(),
        provider: github,
        discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
            kind: "github".to_owned(),
            label: "GitHub".to_owned(),
            install_hint: "unused".to_owned(),
            probe_auth: Arc::new(|| Box::pin(std::future::pending())),
        }),
    };
    let providers = SourceControlProviderRegistry::with_providers(services, vec![registration]);
    Hosts {
        providers: Arc::new(providers),
        definitions,
    }
}

fn git(cwd: impl AsRef<Path>, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.args(args).current_dir(cwd);
    command.env("GIT_CONFIG_GLOBAL", "/dev/null");
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Made Up");
        command.env(format!("GIT_{who}_EMAIL"), "made-up@example.com");
        command.env(format!("GIT_{who}_DATE"), DATE);
    }
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {error}");
    let text = String::from_utf8(output.stdout).unwrap();
    text.trim().to_owned()
}

/// The folder that `$` stands for, and a server that works in it.
struct Made {
    root: String,
    vcs: Arc<VcsState>,
    server: Arc<Server>,
    github: Arc<GitHub>,
    _tables: TestTables,
    _folder: tempfile::TempDir,
}

impl Made {
    fn new() -> Self {
        let (folder, root) = temp_directory("git-without-node-");
        let root = root.replace('\\', "/");
        let work = format!("{root}/work");
        let tables = tables().with_projects(&[("shop", &work)]);
        tables.node().execute_batch(TASK_FOLDERS).unwrap();
        let github = Arc::new(GitHub {
            work,
            lists: Mutex::new(json!({})),
            listed: Mutex::default(),
        });
        let vcs = Arc::new(VcsState::default());
        vcs.set_git(Some("git".to_owned()));
        vcs.set_collation_ported(true);
        let settings = Arc::new(placed(&root, &golden()["settings"]));
        let known = hosts(Arc::clone(&github));
        let active = format!("{root}/active");
        let server = Server::new(Inputs {
            vcs: Arc::clone(&vcs),
            tables: Arc::clone(&tables.owned),
            settings: Arc::new(move || Box::pin(std::future::ready(Some(Arc::clone(&settings))))),
            should_run_scope_work: Arc::new(move |scope| {
                let is_active = scope
                    == BackgroundScope::VcsStatus {
                        cwd: active.clone(),
                    };
                Box::pin(std::future::ready(is_active))
            }),
            hosts: Arc::new(move || Some(known.clone())),
            base_dir: format!("{root}/base"),
            home: format!("{root}/home"),
        });
        vcs.node().answer_here(answers_of(Arc::clone(&server)));
        let made = Self {
            root,
            vcs,
            server,
            github,
            _tables: tables,
            _folder: folder,
        };
        made.prepare(&golden()["setup"]);
        made
    }

    fn at(&self, path: &str) -> String {
        format!("{}/{path}", self.root)
    }

    fn placed(&self, value: &Value) -> Value {
        placed(&self.root, value)
    }

    fn named(&self, value: &Value) -> Value {
        let text = value.to_string().replace("\\\\", "/");
        serde_json::from_str(&text.replace(&self.root, "$")).unwrap()
    }

    fn git(&self, folder: &Value, args: &Value) -> String {
        let args = self.placed(args);
        let args: Vec<&str> = (args.as_array().unwrap().iter())
            .map(|arg| arg.as_str().unwrap())
            .collect();
        git(self.at(folder.as_str().unwrap()), &args)
    }

    fn prepare(&self, steps: &Value) {
        for step in steps.as_array().unwrap() {
            self.step(step);
        }
    }

    fn step(&self, step: &Value) {
        if let Some(path) = step["write"].as_str() {
            let path = self.at(path);
            std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            std::fs::write(path, step["text"].as_str().unwrap()).unwrap();
        } else {
            self.git(&step["in"], &step["git"]);
            // As the recording: the caches of refs are not what it is about.
            self.vcs.status_caches().forget_refs(&self.at("work"));
        }
    }

    fn ask(&self, step: &Value) -> BoxFuture<'static, Answer> {
        let payload = self.placed(&step["payload"]);
        let answer = self.server.answer(step["ask"].as_str().unwrap(), &payload);
        answer.unwrap()
    }

    fn worktree(&self) -> String {
        let beside = self.at("beside");
        let args = ["worktree", "add", "-q", "-b", "beside", &beside, "main"];
        git(self.at("work"), &args);
        beside
    }
}

fn placed(root: &str, value: &Value) -> Value {
    serde_json::from_str(&value.to_string().replace('$', root)).unwrap()
}

/// The numbers as JavaScript has them, where `30000.0` is `30000`.
fn plain(value: &Value) -> Value {
    match value {
        Value::Number(number) => json!(number.as_f64()),
        Value::Array(values) => values.iter().map(plain).collect(),
        Value::Object(values) => {
            let values = values
                .iter()
                .map(|(key, value)| (key.clone(), plain(value)));
            Value::Object(values.collect())
        }
        other => other.clone(),
    }
}

/// The leases somebody asked for, and how that ended.
#[derive(Default)]
struct Leases {
    asked: Vec<(String, JoinHandle<Answer>)>,
    settled: Map<String, Value>,
}

impl Leases {
    async fn settle(&mut self) {
        let mut waiting = Vec::new();
        for (name, asked) in std::mem::take(&mut self.asked) {
            if asked.is_finished() {
                let ended = if asked.await.unwrap().is_ok() {
                    "held"
                } else {
                    "died"
                };
                self.settled.insert(name, json!(ended));
            } else {
                waiting.push((name, asked));
            }
        }
        self.asked = waiting;
    }

    fn seen(&self) -> Value {
        let waiting: Vec<&String> = self.asked.iter().map(|(name, _)| name).collect();
        json!({ "waiting": waiting, "settled": self.settled })
    }

    async fn come_to(&mut self, expected: &Value, place: &str) {
        let expected = json!({
            "waiting": expected["waiting"],
            "settled": expected["settled"],
        });
        let reached = async {
            loop {
                self.settle().await;
                if self.seen() == expected {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        };
        let is_reached = timeout(LIMIT, reached).await.is_ok();
        assert!(is_reached, "{place}: {} not {expected}", self.seen());
        sleep(QUIET).await;
        self.settle().await;
        assert_eq!(self.seen(), expected, "{place}");
    }
}

/// Only what fails for the client's sake has the words of Node.
fn has_the_words_of_node(tag: &str) -> bool {
    matches!(tag, "storageCleanupPullRequest" | BRANCH_PULL_REQUEST)
}

async fn repeat(case: &Value) {
    let name = case["name"].as_str().unwrap();
    let made = Made::new();
    let mut leases = Leases::default();
    let mut states = made.server.feed("gitPullRequestStates").unwrap();
    let mut results = case["results"].as_array().unwrap().iter();
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let place = format!("{name}, step {index}");
        if let Some(wait) = step["wait"].as_u64() {
            // Paused only here: a paused clock runs ahead while Git works.
            tokio::time::pause();
            tokio::time::advance(Duration::from_millis(wait)).await;
            tokio::time::resume();
        } else if let Some(lists) = step.get("host") {
            *made.github.lists.lock().unwrap() = lists.clone();
        } else if step.get("look").is_some() {
            let seen = made.git(&step["in"], &step["look"]);
            assert_eq!(&json!(seen), results.next().unwrap(), "{place}");
        } else if let Some(path) = step["exists"].as_str() {
            let exists = Path::new(&made.at(path)).exists();
            assert_eq!(&json!(exists), results.next().unwrap(), "{place}");
        } else if let Some(lease) = step["start"].as_str() {
            leases
                .asked
                .push((lease.to_owned(), tokio::spawn(made.ask(step))));
            leases.come_to(results.next().unwrap(), &place).await;
        } else if let Some(tag) = step["ask"].as_str() {
            let expected = results.next().unwrap();
            let answer = timeout(LIMIT, made.ask(step)).await.expect("an answer");
            match (&answer, expected.get("died")) {
                (Err(error), Some(message)) if has_the_words_of_node(tag) => {
                    assert_eq!(&made.named(&json!(error)), message, "{place}");
                }
                (Err(_), Some(_)) => {}
                (Ok(answer), None) => {
                    let answer = plain(&made.named(answer));
                    assert_eq!(answer, plain(&expected["answer"]), "{place}");
                }
                _ => panic!("{place}: {answer:?}, not {expected}"),
            }
            let listed = std::mem::take(&mut *made.github.listed.lock().unwrap());
            let expected_lists = expected["listed"].as_array().cloned().unwrap_or_default();
            assert_eq!(listed, expected_lists, "{place}");
            let mut announced = Vec::new();
            while let Some(Some(change)) = states.next().now_or_never() {
                announced.push(change);
            }
            let expected_changes = expected["announced"].as_array().cloned();
            assert_eq!(announced, expected_changes.unwrap_or_default(), "{place}");
            if expected.get("waiting").is_some() {
                leases.come_to(expected, &place).await;
            }
        } else {
            made.step(step);
        }
    }
    assert!(results.next().is_none(), "{name}");
    assert_eq!(made.server.leases.size(), 0, "{name}");
}

/// The recorded cases about one request, so that they run beside each other.
async fn repeat_all(tag: &str) {
    let is_about = |case: &&Value| {
        let steps = case["steps"].as_array().unwrap();
        let first = steps.iter().find_map(|step| step["ask"].as_str());
        first.is_some_and(|first| first.starts_with(tag))
    };
    let cases = golden()["cases"].as_array().unwrap();
    let mut repeated = 0;
    for case in cases.iter().filter(is_about) {
        repeat(case).await;
        repeated += 1;
    }
    assert!(repeated > 0, "{tag}");
}

#[tokio::test]
async fn reads_and_fetches_for_a_status_as_node_does() {
    repeat_all("fetchForStatus").await;
    repeat_all("statusPolicy").await;
}

#[tokio::test]
async fn pulls_automatically_as_node_does() {
    repeat_all("autoPull").await;
}

#[tokio::test]
async fn finds_the_pull_request_of_a_status_as_node_does() {
    repeat_all("pullRequestStatus").await;
}

#[tokio::test]
async fn forgets_the_pull_request_of_a_folder_with_another_spelling() {
    let cases = golden()["cases"].as_array().unwrap();
    let is_kept = |case: &&Value| case["name"] == "an open one, kept until it is forgotten";
    let mut case = cases.iter().find(is_kept).unwrap().clone();
    let mut asked = 0;
    for step in case["steps"].as_array_mut().unwrap() {
        if step["ask"] == "pullRequestStatus" {
            step["payload"]["cwd"] = json!("$/work/../work");
            asked += 1;
        }
    }
    assert_eq!(asked, 3);
    repeat(&case).await;
}

#[tokio::test]
async fn finds_the_pull_request_of_a_branch_to_clean_up_as_node_does() {
    repeat_all("storageCleanupPullRequest").await;
}

#[tokio::test]
async fn finds_the_pull_request_of_a_thread_as_node_does() {
    repeat_all(BRANCH_PULL_REQUEST).await;
}

#[tokio::test]
async fn asks_git_and_the_host_about_a_branch_as_often_as_node_does() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/git_without_node/branch_memory.json");
    let recorded: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let cases = recorded["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 14);
    for case in cases {
        repeat(case).await;
    }
}

#[tokio::test]
async fn a_host_writes_no_config_while_another_writer_holds_it() {
    let made = Made::new();
    let work = made.at("work");
    let node = made.vcs.node();
    let definitions = Arc::new(built_in_source_control_definitions().unwrap());
    let host = HostGit::new("git".to_owned(), definitions).locked_by(Arc::clone(node));
    let held = WriteLease::acquire(node, &work, WriteLock::SharedConfig).await;
    let mut write = std::pin::pin!(host.write_config_value(&work, "made.up", "value"));
    assert!(timeout(QUIET * 5, &mut write).await.is_err());
    held.unwrap().release().await;
    timeout(LIMIT, write).await.unwrap().unwrap();
    assert_eq!(git(&work, &["config", "made.up"]), "value");
}

#[tokio::test]
async fn clears_caches_and_plans_worktrees_as_node_does() {
    repeat_all("vcsClearCaches").await;
    repeat_all("taskFolderContext").await;
}

#[tokio::test]
async fn gives_leases_as_node_does() {
    repeat_all("vcsWrite").await;
}

#[tokio::test]
async fn refuses_a_busy_checkout_as_node_does() {
    let made = Made::new();
    made.prepare(&golden()["checkoutSetup"]);
    for checkout in golden()["checkouts"].as_array().unwrap() {
        let name = checkout["name"].as_str().unwrap();
        let checkout = made.placed(checkout);
        let input = json!({ "operation": "made-up", "cwd": checkout["cwd"] });
        let archived = checkout.get("archivedThreads").cloned();
        let snapshot = json!({
            "threads": checkout["threads"],
            "archivedThreads": archived.unwrap_or_else(|| json!([])),
        });
        let projects = checkout["projects"].as_array().unwrap();
        let read = |_| std::future::ready(Some(snapshot.clone()));
        let answer = made.server.idle_among(&input, projects, read).await;
        let expected = match &checkout["error"] {
            Value::Null => json!(true),
            error => json!({ "error": error }),
        };
        assert_eq!(answer, Ok(expected), "{name}");
    }
}

#[tokio::test]
async fn refuses_a_switch_while_a_thread_works_in_a_folder_of_the_checkout() {
    let made = Made::new();
    made.prepare(&golden()["checkoutSetup"]);
    let work = made.at("work");
    let sub = format!("{work}/apps/web");
    std::fs::create_dir_all(Path::new(&sub)).unwrap();
    let other = made.at("other");
    std::fs::create_dir_all(Path::new(&other)).unwrap();

    let check = |worktree_path: &str| {
        let snapshot = json!({
            "threads": [{
                "id": "t1",
                "title": "running",
                "projectId": "p1",
                "worktreePath": worktree_path,
                "activityRunStatus": "running",
            }],
            "archivedThreads": [],
        });
        let input = json!({ "operation": "switchRef", "cwd": work.clone() });
        let read = move |_| std::future::ready(Some(snapshot.clone()));
        let projects = Vec::new();
        async move {
            made.server
                .idle_among(&input, &projects, read)
                .await
                .unwrap()
        }
    };
    let blocked = check(&sub).await;
    assert!(
        blocked["error"]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("'running' is still working")),
        "{blocked}"
    );
    assert_eq!(check(&other).await, json!(true));
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_a_switch_while_a_thread_works_in_a_symlinked_project_folder() {
    let made = Made::new();
    made.prepare(&golden()["checkoutSetup"]);
    let work = made.at("work");
    let sub = format!("{work}/apps/web");
    std::fs::create_dir_all(Path::new(&sub)).unwrap();
    let alias_sub = made.at("alias-sub");
    std::os::unix::fs::symlink(&sub, &alias_sub).unwrap();
    let alias_root = made.at("alias-root");
    std::os::unix::fs::symlink(&work, &alias_root).unwrap();
    let other = made.at("other");
    std::fs::create_dir_all(Path::new(&other)).unwrap();

    let check_path = |worktree_path: &str| {
        let snapshot = json!({
            "threads": [{
                "id": "t1",
                "title": "running",
                "projectId": "p1",
                "worktreePath": worktree_path,
                "activityRunStatus": "running",
            }],
            "archivedThreads": [],
        });
        let input = json!({ "operation": "switchRef", "cwd": work.clone() });
        let read = move |_| std::future::ready(Some(snapshot.clone()));
        let projects = Vec::new();
        async move {
            made.server
                .idle_among(&input, &projects, read)
                .await
                .unwrap()
        }
    };
    for path in [&sub, &alias_sub] {
        let answer = check_path(path).await;
        assert!(
            answer["error"]["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("'running' is still working")),
            "{answer}"
        );
    }
    assert_eq!(check_path(&other).await, json!(true));

    let snapshot = json!({
        "threads": [{
            "id": "t2",
            "title": "running",
            "projectId": "symlinked",
            "worktreePath": null,
            "activityRunStatus": "running",
        }],
        "archivedThreads": [],
    });
    let projects = vec![json!({ "id": "symlinked", "workspaceRoot": alias_root })];
    let input = json!({ "operation": "switchRef", "cwd": work.clone() });
    let read = move |_| std::future::ready(Some(snapshot.clone()));
    let answer = made
        .server
        .idle_among(&input, &projects, read)
        .await
        .unwrap();
    assert!(
        answer["error"]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("'running' is still working")),
        "{answer}"
    );
    let other_project = vec![json!({ "id": "unrelated", "workspaceRoot": other })];
    let snapshot = json!({
        "threads": [{
            "id": "t3",
            "title": "running",
            "projectId": "unrelated",
            "worktreePath": null,
            "activityRunStatus": "running",
        }],
        "archivedThreads": [],
    });
    let read = move |_| std::future::ready(Some(snapshot.clone()));
    let answer = made
        .server
        .idle_among(&input, &other_project, read)
        .await
        .unwrap();
    assert_eq!(answer, json!(true));
}

#[tokio::test]
async fn leaves_what_is_not_about_git() {
    let made = Made::new();
    for (tag, payload) in [
        ("anotherTag", json!({})),
        (node_dispatch::TAG, json!({ "op": "ready" })),
        (
            node_dispatch::TAG,
            json!({ "op": "projectCreate", "input": {} }),
        ),
    ] {
        assert!(made.server.answer(tag, &payload).is_none(), "{payload}");
    }
    assert_eq!(node_dispatch::ready_for_git(made.vcs.node()).await, Ok(()));
    assert!(node_dispatch::ready(made.vcs.node()).await.is_err());
}

fn new_branch(cwd: &str, name: &str) -> Value {
    json!({ "cwd": cwd, "refName": name })
}

#[tokio::test]
async fn two_writers_at_once_in_two_worktrees_both_write() {
    let made = Made::new();
    let (work, beside) = (made.at("work"), made.worktree());
    let created = futures::future::join_all((0..8).map(|index| {
        let cwd = if index % 2 == 0 { &work } else { &beside };
        let (vcs, payload) = (&made.vcs, new_branch(cwd, &format!("new-{index}")));
        async move { create_ref(vcs, "git", &payload).await }
    }));
    for created in created.await {
        created.unwrap();
    }
    let branches = git(&work, &["branch", "--list", "new-*"]);
    assert_eq!(branches.lines().count(), 8);
    assert_eq!(made.server.leases.size(), 0);
}

#[tokio::test]
async fn a_switch_waits_for_the_one_before_it() {
    let made = Made::new();
    let work = made.at("work");
    git(&work, &["branch", "side"]);
    let node = made.vcs.node();
    let held = WriteLease::acquire(node, &work, WriteLock::Checkout).await;
    let payload = new_branch(&work, "side");
    let mut switch = std::pin::pin!(switch_ref(&made.vcs, "git", &payload));
    assert!(timeout(QUIET * 5, &mut switch).await.is_err());
    assert_eq!(git(&work, &["branch", "--show-current"]), "main");
    held.unwrap().release().await;
    timeout(LIMIT, switch).await.unwrap().unwrap();
    assert_eq!(git(&work, &["branch", "--show-current"]), "side");
}

#[tokio::test]
async fn a_refused_switch_says_who_works_there() {
    let vcs = Arc::new(VcsState::default());
    let error = json!({ "_tag": "GitCommandError", "detail": "busy" });
    let answer = json!({ "error": error });
    vcs.node().answer_here(Box::new(move |tag, _| {
        assert_eq!(tag, CHECKOUT_IDLE);
        let answer = answer.clone();
        Some(Box::pin(async move { Ok(answer) }))
    }));
    let refused = switch_ref(&vcs, "git", &new_branch("/made-up", "side")).await;
    assert_eq!(refused, Err(Failure::Fail(error)));
}

/// Without Node, with `busy` a lock that somebody else keeps.
fn kept_busy(busy: &'static str) -> Arc<VcsState> {
    let vcs = Arc::new(VcsState::default());
    vcs.node().answer_here(Box::new(move |tag, payload| {
        let answer = match tag {
            CHECKOUT_IDLE => Ok(json!(true)),
            WRITE_LEASE if payload["lock"] == busy => {
                let message = format!("Write lease a {LOCK_TIMED_OUT}");
                Err(vec![CauseReason::Die(json!(message))])
            }
            _ => Ok(Value::Null),
        };
        Some(std::future::ready(answer).boxed())
    }));
    vcs
}

#[tokio::test]
async fn a_lock_that_stays_busy_is_told_apart_from_a_git_that_did_not_start() {
    let busy = Err(hand_back_because(Deferred::Busy));
    let mut create = new_branch("/made-up", "side");
    let created = create_ref(&kept_busy("config"), "no-such-git", &create).await;
    assert_eq!(created, busy);
    create["switchRef"] = json!(true);
    for lock in ["checkout", "config"] {
        let created = create_ref(&kept_busy(lock), "no-such-git", &create).await;
        assert_eq!(created, busy, "{lock}");
    }
    let switch = new_branch("/made-up", "side");
    let switched = switch_ref(&kept_busy("checkout"), "no-such-git", &switch).await;
    assert_eq!(switched, busy);
    let cwd = json!({ "cwd": "/made-up" });
    let pulled = pull(&kept_busy("repository"), "no-such-git", &cwd).await;
    assert_eq!(pulled, busy);

    let told = refusals::settle("GitWorkflowService.pullCurrentBranch", &cwd, pulled).await;
    assert_eq!(
        told,
        Err(Failure::Fail(json!({
            "_tag": "GitCommandError",
            "operation": "GitWorkflowService.pullCurrentBranch",
            "command": "git",
            "cwd": "/made-up",
            "detail": "The checkout is busy with another Git action. Try again when it is done.",
        })))
    );
}

/// Whether a lease on the config is free now.
async fn is_free(made: &Made, cwd: &str) -> bool {
    let lease = WriteLease::acquire(made.vcs.node(), cwd, WriteLock::SharedConfig);
    match timeout(Duration::from_secs(2), lease).await {
        Ok(Some(lease)) => {
            lease.release().await;
            true
        }
        _ => false,
    }
}

#[tokio::test]
async fn a_writer_that_is_cancelled_while_it_waits_leaves_nothing() {
    let made = Made::new();
    let (work, beside) = (made.at("work"), made.worktree());
    let node = made.vcs.node();
    let held = WriteLease::acquire(node, &work, WriteLock::SharedConfig).await;
    let payload = new_branch(&beside, "never");
    let waits = create_ref(&made.vcs, "git", &payload);
    assert!(timeout(QUIET * 5, waits).await.is_err());
    assert!(!is_free(&made, &work).await);
    held.unwrap().release().await;
    assert!(is_free(&made, &beside).await);
    assert_eq!(git(&work, &["branch", "--list", "never"]), "");
}

#[tokio::test]
async fn a_writer_that_fails_or_panics_gives_its_lock_back() {
    let made = Made::new();
    let work = made.at("work");
    let refused = create_ref(&made.vcs, "git", &new_branch(&work, "main")).await;
    assert!(matches!(refused, Err(Failure::Fail(_))));
    assert!(is_free(&made, &work).await);

    let (node, cwd) = (Arc::clone(made.vcs.node()), work.clone());
    let panics = tokio::spawn(async move {
        let _held = WriteLease::acquire(&node, &cwd, WriteLock::SharedConfig)
            .await
            .unwrap();
        panic!("a made-up failure");
    });
    assert!(panics.await.is_err());
    assert!(is_free(&made, &work).await);
}

// Only locks without Git: the paused clock runs ahead of a process.
#[tokio::test(start_paused = true)]
async fn a_lease_lasts_as_long_as_it_is_renewed() {
    let made = Made::new();
    let leases = &made.server.leases;
    let plain = made.at("plain");
    leases.acquire("a", &plain, Lock::Workspace).await.unwrap();
    let waits = {
        let (leases, plain) = (Arc::clone(leases), plain.clone());
        tokio::spawn(async move { leases.acquire("b", &plain, Lock::Workspace).await })
    };
    for _ in 0..2 {
        sleep(leases::LEASE_TTL - Duration::from_secs(8)).await;
        assert!(leases.renew("a"));
        assert!(!waits.is_finished());
    }
    sleep(leases::LEASE_TTL + Duration::from_secs(1)).await;
    assert!(!leases.renew("a"));
    // It gave up after its own half minute.
    let late = waits.await.unwrap();
    assert!(
        late.unwrap_err()
            .ends_with("timed out waiting for the lock")
    );
    leases.acquire("c", &plain, Lock::Workspace).await.unwrap();
    leases.release("c", false).await;
    assert_eq!(leases.size(), 0);
}

#[tokio::test]
async fn a_pull_takes_over_the_queued_fetch_of_its_remote() {
    let made = Made::new();
    let work = made.at("work");
    let fetches = &made.server.fetches;
    let common_dir = made.server.repositories.common_dir(&work).await.unwrap();
    git(&made.root, &["clone", "-q", "origin.git", "other"]);
    let push = |name: &str| {
        let other = made.at("other");
        git(&other, &["commit", "-q", "--allow-empty", "-m", name]);
        git(&other, &["push", "-q", "origin", "main"]);
    };
    let known = || git(&work, &["log", "-1", "--format=%s", "origin/main"]);

    // `fetched`: whether the pull says it fetched all, so that the fetch need not run.
    for (index, fetched) in [true, false].into_iter().enumerate() {
        push(&format!("theirs-{index}"));
        let turns = fetches.hold_turns().await;
        let fetch = {
            let (fetches, common_dir) = (Arc::clone(fetches), common_dir.clone());
            tokio::spawn(async move { fetches.refresh(common_dir, "origin".to_owned()).await })
        };
        while !fetches.is_pending(&common_dir, "origin") {
            sleep(Duration::from_millis(5)).await;
        }
        let pull = Lock::Pull {
            remote: "origin".to_owned(),
        };
        let pulled = made.server.leases.acquire("pull", &work, pull).await;
        pulled.unwrap();
        drop(turns);
        sleep(QUIET).await;
        assert!(fetches.is_pending(&common_dir, "origin"));
        assert_ne!(known(), format!("theirs-{index}"));
        made.server.leases.release("pull", fetched).await;
        timeout(LIMIT, fetch).await.unwrap().unwrap();
        assert_eq!(known() == format!("theirs-{index}"), !fetched);
        fetches.expire();
    }
}
