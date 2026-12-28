#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `RunFinalizationService.test.ts` and `RunFinalizationQueue.test.ts`. The two cases
//! that resolve a repository's identity run over the real project services, in `ortresd`.

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::json;
use tokio::sync::Notify;

use super::*;
use crate::checkpoint_capture_service::CheckpointCaptureExecutionError;
use crate::effect_outbox::sql::SqlEffectOutbox;
use crate::effect_outbox::{
    EffectOutboxV2Shape, OrchestrationEffectRequestV2, OrchestrationEffectStatusV2,
    OrchestrationEffectV2, PendingOrchestrationEffectV2,
};
use crate::effect_worker::{EffectExecutionError, EffectExecutor, EffectWorker};
use crate::run_execution_service::RunExecutionCause;
use crate::sql_client::{Clock, SqlClient};

type Steps = Arc<Mutex<Vec<String>>>;

fn push(steps: &Steps, step: &str) {
    lock(steps).push(step.to_owned());
}

/// Awaits `work`, which has nothing to wait for unless it waits for a background task.
fn at_once<T>(work: impl Future<Output = T>, waited: &str) -> T {
    work.now_or_never().expect(waited)
}

type Capture =
    Box<dyn Fn() -> BoxFuture<'static, Result<(), CheckpointCaptureExecutionError>> + Send + Sync>;

struct TestCapture(Capture);

impl CheckpointCaptureServiceV2Shape for TestCapture {
    fn execute<'a>(
        &'a self,
        _input: &'a CaptureExecuteInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), CheckpointCaptureExecutionError>> + Send + 'a>>
    {
        (self.0)()
    }
}

#[derive(Default)]
struct TestProjections {
    context: CheckpointContext,
    shell: Option<ThreadShell>,
}

impl RunFinalizationProjections for TestProjections {
    fn get_checkpoint_context<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<CheckpointContext, ProjectionStoreV2Error>> {
        Box::pin(async { Ok(self.context.clone()) })
    }

    fn get_thread_shell<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ThreadShell>, ProjectionStoreV2Error>> {
        Box::pin(async { Ok(self.shell.clone()) })
    }
}

type Refresh =
    Box<dyn Fn() -> BoxFuture<'static, Result<(), RunFinalizationRefreshError>> + Send + Sync>;

struct TestObserver {
    steps: Steps,
    refresh: Refresh,
}

impl RunFinalizationObserver for TestObserver {
    fn refresh<'a>(
        &'a self,
        _input: &'a RunFinalizationRefreshInput,
    ) -> BoxFuture<'a, Result<(), RunFinalizationRefreshError>> {
        (self.refresh)()
    }

    fn refresh_repositories(&self, _thread_id: &str, cwds: Vec<String>) {
        push(&self.steps, &format!("repositories:{}", cwds.join(",")));
    }
}

/// `finalizationLayer`
fn finalization_layer(
    input: &CaptureExecuteInput,
    steps: &Steps,
    refresh: Refresh,
) -> RunFinalizationService {
    let CaptureExecuteInput {
        run_id, scope_id, ..
    } = input;
    let used = format!("{scope_id}_api");
    let idle = format!("{scope_id}_docs");
    let scope = |id: &str, cwd: &str, tracked: bool| CheckpointContextScope {
        id: id.to_owned(),
        cwd: cwd.to_owned(),
        repository_path: tracked.then(|| cwd.to_owned()),
    };
    let checkpoint = |scope_id: &str, run_id: &str| CheckpointContextCheckpoint {
        scope_id: scope_id.to_owned(),
        run_id: Some(run_id.to_owned()),
    };
    let captured = Arc::clone(steps);
    layer(
        Arc::new(TestCapture(Box::new(move || {
            push(&captured, "checkpoint");
            Box::pin(async { Ok(()) })
        }))),
        Arc::new(TestProjections {
            context: CheckpointContext {
                checkpoint_scopes: vec![
                    scope(scope_id, "/repo", false),
                    scope(&used, "/api", true),
                    scope(&idle, "/docs", true),
                ],
                checkpoints: vec![checkpoint(&used, run_id), checkpoint(&idle, "run_before")],
            },
            shell: None,
        }),
        Arc::new(TestObserver {
            steps: Arc::clone(steps),
            refresh,
        }),
    )
}

fn finalize_input(name: &str) -> CaptureExecuteInput {
    CaptureExecuteInput {
        thread_id: format!("thread_{name}"),
        run_id: format!("run_{name}"),
        scope_id: format!("scope_{name}"),
    }
}

#[tokio::test]
async fn completes_finalization_when_the_post_checkpoint_workspace_refresh_fails() {
    let steps = Steps::default();
    let input = finalize_input("refresh_failure");
    let refreshed = Arc::clone(&steps);
    let service = finalization_layer(
        &input,
        &steps,
        Box::new(move || {
            push(&refreshed, "refresh");
            Box::pin(async {
                Err(RunFinalizationRefreshError {
                    cwd: "/repo".to_owned(),
                    cause: Arc::new(std::io::Error::other("Git command timed out")),
                })
            })
        }),
    );
    service.finalize(&input).await.unwrap();
    // Only the tracked repository this run checkpointed is refreshed.
    let expected = ["checkpoint", "refresh", "repositories:/api"];
    assert_eq!(*lock(&steps), expected);
}

#[tokio::test]
async fn completes_finalization_without_waiting_for_the_display_refresh() {
    let steps = Steps::default();
    let input = finalize_input("slow_refresh");
    let release = Arc::new(Notify::new());
    let refreshed = Arc::new(Notify::new());
    let service = {
        let (release, refreshed) = (Arc::clone(&release), Arc::clone(&refreshed));
        let refresh: Refresh = Box::new(move || {
            let (release, refreshed) = (Arc::clone(&release), Arc::clone(&refreshed));
            Box::pin(async move {
                release.notified().await;
                refreshed.notify_one();
                Ok(())
            })
        });
        finalization_layer(&input, &steps, refresh)
    };
    at_once(
        service.finalize(&input),
        "finalization waited on the display refresh, blocking the thread's next turn",
    )
    .unwrap();
    release.notify_one();
    refreshed.notified().await;
}

#[tokio::test]
async fn a_newer_finalization_leaves_the_display_refresh_of_the_last_one_running() {
    let steps = Steps::default();
    let input = finalize_input("back_to_back");
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (refreshed, mut done) = tokio::sync::mpsc::unbounded_channel();
    let service = {
        let release = Arc::clone(&release);
        let refresh: Refresh = Box::new(move || {
            let (release, refreshed) = (Arc::clone(&release), refreshed.clone());
            Box::pin(async move {
                release.acquire().await.unwrap().forget();
                refreshed.send(()).unwrap();
                Ok(())
            })
        });
        finalization_layer(&input, &steps, refresh)
    };
    service.finalize(&input).await.unwrap();
    service.finalize(&input).await.unwrap();
    release.add_permits(2);
    assert_eq!(done.recv().await, Some(()));
    assert_eq!(done.recv().await, Some(()));
}

#[tokio::test]
async fn background_refreshes_end_with_the_service() {
    let input = finalize_input("closed");
    let (running, mut ended) = tokio::sync::mpsc::channel::<()>(1);
    let refresh: Refresh = Box::new(move || {
        let running = running.clone();
        Box::pin(async move {
            let _running = running;
            std::future::pending().await
        })
    });
    let service = finalization_layer(&input, &Steps::default(), refresh);
    service.finalize(&input).await.unwrap();
    assert!(ended.recv().now_or_never().is_none());
    drop(service);
    // Every sender is gone: the refresh was dropped.
    assert_eq!(ended.recv().await, None);
}

#[tokio::test]
async fn names_the_step_a_finalization_failed_at() {
    struct Unreadable;
    impl RunFinalizationProjections for Unreadable {
        fn get_checkpoint_context<'a>(
            &'a self,
            thread_id: &'a str,
        ) -> BoxFuture<'a, Result<CheckpointContext, ProjectionStoreV2Error>> {
            let error = ortres_store::control_reads::ControlReadError::thread_not_found(thread_id);
            Box::pin(async { Err(error.into()) })
        }

        fn get_thread_shell<'a>(
            &'a self,
            _thread_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<ThreadShell>, ProjectionStoreV2Error>> {
            Box::pin(async { Ok(None) })
        }
    }
    let input = finalize_input("failure");
    let cause = RunExecutionCause("disk full".into());
    let failure = CheckpointCaptureExecutionError::new("thread", "run", "scope", cause);
    for (capture, operation, cause) in [
        (
            Err(failure),
            "capture-checkpoint",
            "Checkpoint capture failed.",
        ),
        (
            Ok(()),
            "refresh-workspace",
            "No orchestration projection exists for thread thread_failure.",
        ),
    ] {
        let service = layer(
            Arc::new(TestCapture(Box::new(move || {
                let capture = capture.clone();
                Box::pin(async { capture })
            }))),
            Arc::new(Unreadable),
            Arc::new(DefaultRunFinalizationObserver),
        );
        let error = service.finalize(&input).await.unwrap_err();
        assert_eq!(error.operation.as_str(), operation);
        assert_eq!(error.cause.to_string(), cause);
        let ids = [&error.thread_id, &error.run_id, &error.scope_id];
        assert_eq!(ids, [&input.thread_id, &input.run_id, &input.scope_id]);
    }
}

type Status = Box<dyn Fn(String) -> BoxFuture<'static, Result<Value, BoxError>> + Send + Sync>;
type Lookup = Box<dyn Fn(String) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// The services behind `layerObserver`. `layerNoProject`: there is no project, so nothing may ask
/// for a repository's identity.
struct TestServices {
    local_status: Status,
    lookup: Lookup,
}

impl RunFinalizationCaches for TestServices {
    fn refresh<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn refresh_after_turn<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl RunFinalizationVcsStatus for TestServices {
    fn refresh_local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, BoxError>> {
        (self.local_status)(cwd.to_owned())
    }

    fn refresh_pull_request_status<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        (self.lookup)(cwd.to_owned())
    }
}

impl RunFinalizationProjects for TestServices {
    fn get_by_id<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        Box::pin(async { Ok(None) })
    }

    fn read_repository_identity<'a>(
        &'a self,
        _workspace_root: &'a str,
    ) -> BoxFuture<'a, Option<Value>> {
        panic!("there is no project")
    }

    fn refresh_repository_identity<'a>(&'a self, _workspace_root: &'a str) -> BoxFuture<'a, ()> {
        panic!("there is no project")
    }
}

fn local_status(ref_name: &str) -> Status {
    let status = json!({
        "isRepo": true,
        "hasPrimaryRemote": true,
        "isDefaultRef": ref_name == "main",
        "refName": ref_name,
        "hasWorkingTreeChanges": false,
        "workingTree": { "files": [], "insertions": 0, "deletions": 0 },
    });
    Box::new(move |_| {
        let status = status.clone();
        Box::pin(async { Ok(status) })
    })
}

fn observer_over(
    services: TestServices,
    shell: Option<ThreadShell>,
) -> Arc<dyn RunFinalizationObserver> {
    let services = Arc::new(services);
    Arc::new(layer_observer(
        services.clone(),
        services.clone(),
        Arc::new(TestProjections {
            shell,
            ..Default::default()
        }),
        services,
    ))
}

fn thread_on(branch: &str) -> Option<ThreadShell> {
    Some(ThreadShell {
        branch: Some(branch.to_owned()),
        ..Default::default()
    })
}

fn refresh_input() -> RunFinalizationRefreshInput {
    RunFinalizationRefreshInput {
        cwd: "/repo".to_owned(),
        thread_id: "thread-pr-refresh".to_owned(),
        run_id: "completed-run".to_owned(),
    }
}

/// The checkouts whose pull request a completed run looks up.
async fn looked_up(branch: &str, checked_out: &str, active_run: Option<&str>) -> Vec<String> {
    let refreshed = Steps::default();
    let services = TestServices {
        local_status: local_status(checked_out),
        // Requested by refresh itself; the lookup goes on in the background.
        lookup: Box::new({
            let refreshed = Arc::clone(&refreshed);
            move |cwd| {
                push(&refreshed, &cwd);
                Box::pin(async { Ok(()) })
            }
        }),
    };
    let shell = thread_on(branch).map(|shell| ThreadShell {
        active_run_id: active_run.map(str::to_owned),
        ..shell
    });
    let observer = observer_over(services, shell);
    observer.refresh(&refresh_input()).await.unwrap();
    lock(&refreshed).clone()
}

#[tokio::test]
async fn discovers_a_new_pr_for_the_completed_runs_branch() {
    assert_eq!(looked_up("feature", "feature", None).await, ["/repo"]);
    // The completed run itself may still be the active one.
    let active = Some("completed-run");
    assert_eq!(looked_up("feature", "feature", active).await, ["/repo"]);
}

#[tokio::test]
async fn leaves_the_default_branchs_pr_cache_alone() {
    assert!(looked_up("main", "main", None).await.is_empty());
}

#[tokio::test]
async fn does_not_refresh_another_threads_checkout() {
    assert!(looked_up("feature", "other", None).await.is_empty());
}

#[tokio::test]
async fn does_not_refresh_during_a_newer_active_run() {
    let looked_up = looked_up("feature", "feature", Some("newer-run"));
    assert!(looked_up.await.is_empty());
}

#[tokio::test]
async fn returns_from_the_post_turn_refresh_without_waiting_for_the_pr_lookup() {
    let services = TestServices {
        local_status: local_status("feature"),
        lookup: Box::new(|_| Box::pin(std::future::pending())),
    };
    let observer = observer_over(services, thread_on("feature"));
    at_once(
        observer.refresh(&refresh_input()),
        "turn finalization waited on the forge PR lookup, blocking the thread's next turn",
    )
    .unwrap();
}

#[tokio::test]
async fn replaces_a_still_running_pr_lookup_when_a_newer_turn_finishes() {
    /// Tells of the lookup's interruption.
    struct Interrupted(Arc<Notify>);
    impl Drop for Interrupted {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }
    let first_interrupted = Arc::new(Notify::new());
    let second_looked_up = Arc::new(Notify::new());
    let lookups = Arc::new(AtomicUsize::new(0));
    let services = TestServices {
        local_status: local_status("feature"),
        lookup: {
            let interrupted = Arc::clone(&first_interrupted);
            let looked_up = Arc::clone(&second_looked_up);
            let lookups = Arc::clone(&lookups);
            Box::new(move |_| {
                if lookups.fetch_add(1, Ordering::SeqCst) == 0 {
                    let interrupted = Interrupted(Arc::clone(&interrupted));
                    Box::pin(async move {
                        let _interrupted = interrupted;
                        std::future::pending().await
                    })
                } else {
                    looked_up.notify_one();
                    Box::pin(async { Ok(()) })
                }
            })
        },
    };
    let observer = observer_over(services, thread_on("feature"));
    observer.refresh(&refresh_input()).await.unwrap();
    observer.refresh(&refresh_input()).await.unwrap();
    first_interrupted.notified().await;
    second_looked_up.notified().await;
    assert_eq!(lookups.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn refreshes_a_few_repositories_at_a_time_and_goes_on_after_a_failure() {
    let started = Steps::default();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (finished, mut done) = tokio::sync::mpsc::unbounded_channel();
    let services = TestServices {
        local_status: {
            let (started, release) = (Arc::clone(&started), Arc::clone(&release));
            Box::new(move |cwd| {
                push(&started, &cwd);
                let (release, finished) = (Arc::clone(&release), finished.clone());
                Box::pin(async move {
                    release.acquire().await.unwrap().forget();
                    finished.send(cwd).unwrap();
                    Err(Arc::new(std::io::Error::other("Git command timed out")) as BoxError)
                })
            })
        },
        lookup: Box::new(|_| Box::pin(async { Ok(()) })),
    };
    let observer = observer_over(services, None);
    let cwds: Vec<_> = (1..=6).map(|index| format!("/repo-{index}")).collect();
    // Returns before any of them is done, with the first four started.
    observer.refresh_repositories("thread", cwds.clone());
    assert_eq!(*lock(&started), cwds[..4]);
    release.add_permits(6);
    for _ in &cwds {
        done.recv().await.unwrap();
    }
    assert_eq!(*lock(&started), cwds);

    // A newer turn's refresh replaces a running one of its thread, not another thread's.
    observer.refresh_repositories("other", vec!["/other".to_owned()]);
    observer.refresh_repositories("thread", vec!["/old".to_owned()]);
    observer.refresh_repositories("thread", vec!["/new".to_owned()]);
    release.add_permits(3);
    let mut finished = [done.recv().await.unwrap(), done.recv().await.unwrap()];
    finished.sort();
    assert_eq!(finished, ["/new", "/other"]);
    drop(observer);
    assert_eq!(done.recv().await, None);
}

#[tokio::test]
async fn a_failed_local_status_names_its_folder_and_looks_nothing_up() {
    let services = TestServices {
        local_status: Box::new(|_| {
            Box::pin(async {
                Err(Arc::new(std::io::Error::other("Git command timed out")) as BoxError)
            })
        }),
        lookup: Box::new(|_| panic!("nothing is looked up without a status")),
    };
    let observer = observer_over(services, thread_on("feature"));
    let error = observer.refresh(&refresh_input()).await.unwrap_err();
    assert_eq!(error.cwd, "/repo");
    assert_eq!(error.cause.to_string(), "Git command timed out");
}

/// One project, or none, whose calls are recorded.
struct TestProjects {
    workspace_root: Result<Option<&'static str>, &'static str>,
    identity: Option<Value>,
    calls: Steps,
}

impl RunFinalizationProjects for TestProjects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, BoxError>> {
        push(&self.calls, &format!("get:{project_id}"));
        let found = match self.workspace_root {
            Ok(root) => Ok(root.map(str::to_owned)),
            Err(error) => Err(Arc::new(std::io::Error::other(error)) as BoxError),
        };
        Box::pin(async { found })
    }

    fn read_repository_identity<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Option<Value>> {
        push(&self.calls, &format!("read:{workspace_root}"));
        Box::pin(async { self.identity.clone() })
    }

    fn refresh_repository_identity<'a>(&'a self, workspace_root: &'a str) -> BoxFuture<'a, ()> {
        push(&self.calls, &format!("refresh:{workspace_root}"));
        Box::pin(async {})
    }
}

#[tokio::test]
async fn asks_again_only_for_a_repository_identity_that_is_missing() {
    let known = json!({ "canonicalKey": "example.test/known" });
    for (workspace_root, identity, expected) in [
        (
            Ok(Some("/root")),
            None,
            &["get:project", "read:/root", "refresh:/root"][..],
        ),
        (
            Ok(Some("/root")),
            Some(known),
            &["get:project", "read:/root"],
        ),
        (Ok(None), None, &["get:project"]),
        (Err("database is locked"), None, &["get:project"]),
    ] {
        let calls = Steps::default();
        let services = Arc::new(TestServices {
            local_status: local_status("main"),
            lookup: Box::new(|_| panic!("the default branch has no pull request")),
        });
        let shell = Some(ThreadShell {
            project_id: "project".to_owned(),
            ..Default::default()
        });
        let observer = layer_observer(
            services.clone(),
            services,
            Arc::new(TestProjections {
                shell,
                ..Default::default()
            }),
            Arc::new(TestProjects {
                workspace_root,
                identity,
                calls: Arc::clone(&calls),
            }),
        );
        observer.refresh(&refresh_input()).await.unwrap();
        assert_eq!(*lock(&calls), expected);
    }
}

const CAPTURE: &str = "effect:finalization-queue:capture";
const START: &str = "effect:finalization-queue:start";

fn effect(id: &str, request: OrchestrationEffectRequestV2) -> PendingOrchestrationEffectV2 {
    PendingOrchestrationEffectV2 {
        id: id.to_owned(),
        command_id: id.replace("effect:", "command:"),
        thread_id: "thread:finalization-queue".to_owned(),
        request,
        available_at: None,
    }
}

fn capture_effect() -> PendingOrchestrationEffectV2 {
    let request = OrchestrationEffectRequestV2::CheckpointCapture {
        run_id: "run:finalization-queue".to_owned(),
        scope_id: "scope:finalization-queue".to_owned(),
    };
    effect(CAPTURE, request)
}

fn start_effect() -> PendingOrchestrationEffectV2 {
    let run_id = "run:next".to_owned();
    effect(
        START,
        OrchestrationEffectRequestV2::ProviderTurnStart { run_id },
    )
}

/// The two cases of `layerExecutor` the queue tests go through.
struct Executor {
    finalization: RunFinalizationService,
    calls: Steps,
}

impl EffectExecutor for Executor {
    fn execute(
        &self,
        effect: OrchestrationEffectV2,
        _will_retry: bool,
    ) -> BoxFuture<'_, Result<(), EffectExecutionError>> {
        Box::pin(async move {
            match effect.request {
                OrchestrationEffectRequestV2::CheckpointCapture { run_id, scope_id } => {
                    let input = CaptureExecuteInput {
                        thread_id: effect.thread_id,
                        run_id,
                        scope_id,
                    };
                    let finalized = self.finalization.finalize(&input).await;
                    finalized.map_err(|error| {
                        let cause = error
                            .cause
                            .downcast_ref::<CheckpointCaptureExecutionError>();
                        let cause = cause.map(|cause| cause.cause.to_string());
                        EffectExecutionError::Retry(cause.unwrap())
                    })
                }
                OrchestrationEffectRequestV2::ProviderTurnStart { .. } => {
                    push(&self.calls, "start");
                    Ok(())
                }
                request => panic!("not queued: {request:?}"),
            }
        })
    }
}

/// `makeWorker`
fn make_worker(calls: &Steps, capture: Capture) -> (Arc<SqlEffectOutbox>, EffectWorker) {
    let connection = Connection::open_in_memory().unwrap();
    let schema: Value = serde_json::from_str(include_str!(
        "../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    let mut statements = (schema["statements"].as_array().unwrap().iter()).map(|statement| {
        let statement = statement.as_str();
        statement.unwrap()
    });
    let outbox_table = "CREATE TABLE \"orchestration_v2_effect_outbox\"";
    let statement = statements.find(|statement| statement.starts_with(outbox_table));
    connection.execute_batch(statement.unwrap()).unwrap();
    let now: Clock = Arc::new(|| 1_777_593_600_000);
    let client = SqlClient::new(connection);
    let outbox = Arc::new(SqlEffectOutbox::new(client, Arc::clone(&now)));

    let refreshed = Arc::clone(calls);
    let services = TestServices {
        local_status: Box::new(move |_| {
            push(&refreshed, "refresh");
            let timed_out = std::io::Error::other("VCS process timed out after 30000ms");
            Box::pin(async { Err(Arc::new(timed_out) as BoxError) })
        }),
        lookup: Box::new(|_| panic!("nothing is looked up without a status")),
    };
    let context = CheckpointContext {
        checkpoint_scopes: vec![CheckpointContextScope {
            id: "scope:finalization-queue".to_owned(),
            cwd: "/repo".to_owned(),
            repository_path: None,
        }],
        checkpoints: Vec::new(),
    };
    let captured = Arc::clone(calls);
    let finalization = layer(
        Arc::new(TestCapture(Box::new(move || {
            push(&captured, "capture");
            capture()
        }))),
        Arc::new(TestProjections {
            context,
            shell: None,
        }),
        observer_over(services, None),
    );
    let executor = Arc::new(Executor {
        finalization,
        calls: Arc::clone(calls),
    });
    let worker = EffectWorker::new(outbox.clone(), executor, "worker".to_owned(), now);
    (outbox, worker)
}

async fn stored(outbox: &SqlEffectOutbox, id: &str) -> OrchestrationEffectV2 {
    outbox.get(id.to_owned()).await.unwrap().unwrap()
}

#[tokio::test]
async fn starts_the_next_turn_after_a_post_capture_git_status_failure() {
    let calls = Steps::default();
    let (outbox, worker) = make_worker(&calls, Box::new(|| Box::pin(async { Ok(()) })));
    let effects = vec![capture_effect(), start_effect()];
    outbox.enqueue(effects).await.unwrap();
    assert_eq!(worker.drain(2).await.unwrap(), 2);
    for id in [CAPTURE, START] {
        let settled = stored(&outbox, id).await;
        assert_eq!(settled.status, OrchestrationEffectStatusV2::Succeeded);
        assert_eq!(settled.attempt_count, 1);
        assert_eq!(settled.last_error, None);
    }
    assert_eq!(*lock(&calls), ["capture", "refresh", "start"]);
}

#[tokio::test]
async fn keeps_the_next_turn_queued_when_checkpoint_capture_fails() {
    let calls = Steps::default();
    let capture: Capture = Box::new(|| {
        let failure = CheckpointCaptureExecutionError::new(
            "thread:finalization-queue",
            "run:finalization-queue",
            "scope:finalization-queue",
            RunExecutionCause("checkpoint storage unavailable".into()),
        );
        Box::pin(async { Err(failure) })
    });
    let (outbox, worker) = make_worker(&calls, capture);
    let effects = vec![capture_effect(), start_effect()];
    outbox.enqueue(effects).await.unwrap();
    assert_eq!(worker.drain(2).await.unwrap(), 1);
    let captured = stored(&outbox, CAPTURE).await;
    assert_eq!(captured.status, OrchestrationEffectStatusV2::Pending);
    assert_eq!(captured.attempt_count, 1);
    let last_error = captured.last_error.unwrap();
    assert!(last_error.contains("checkpoint storage unavailable"));
    let started = stored(&outbox, START).await;
    assert_eq!(started.status, OrchestrationEffectStatusV2::Pending);
    assert_eq!(started.attempt_count, 0);
    assert_eq!(*lock(&calls), ["capture"]);
}

// A run completes before its capture, so the next turn's start is enqueued while capture runs.
#[tokio::test]
async fn keeps_a_next_turn_started_during_capture_behind_that_capture() {
    let calls = Steps::default();
    let capture_started = Arc::new(Notify::new());
    let release_capture = Arc::new(Notify::new());
    let capture: Capture = {
        let (started, release) = (Arc::clone(&capture_started), Arc::clone(&release_capture));
        Box::new(move || {
            let (started, release) = (Arc::clone(&started), Arc::clone(&release));
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                Ok(())
            })
        })
    };
    let (outbox, worker) = make_worker(&calls, capture);
    outbox.enqueue(vec![capture_effect()]).await.unwrap();
    let draining = tokio::spawn(async move { worker.drain(2).await });
    capture_started.notified().await;

    outbox.enqueue(vec![start_effect()]).await.unwrap();
    let claimed = outbox
        .claim_next("second-slot".to_owned(), None, None)
        .await;
    assert!(claimed.unwrap().is_none());
    assert_eq!(*lock(&calls), ["capture"]);

    release_capture.notify_one();
    assert_eq!(draining.await.unwrap().unwrap(), 2);
    assert_eq!(*lock(&calls), ["capture", "refresh", "start"]);
}
