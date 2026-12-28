//! `CheckpointService.test.ts`, over a scripted `CheckpointStore`. `golden` replays what Node's
//! capture services did, and `repositories` captures real Git folders.

mod golden;
mod repositories;

use std::future::ready;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt;
use ortres_orchestration::checkpoint_capture_service::{
    CaptureCheckpoints, CaptureInput, CaptureRepositoryInput, MaterializeBaselineInput,
};
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use pretty_assertions::assert_eq;
use tokio::sync::{Notify, mpsc};
use tokio::time::sleep;

use super::*;
use crate::workspace::workspace_folders::{ProjectFolders, WorkspaceFoldersDeps};

type Reply<I, T> = Box<dyn Fn(I) -> BoxFuture<'static, Result<T, Value>> + Send + Sync>;

/// A `CheckpointStore` of closures. The ones a test leaves out must not be called.
struct FakeStore {
    is_git_repository: Reply<String, bool>,
    resolve_clean_head: Reply<String, Option<String>>,
    has_checkpoint_ref: Reply<(String, String), bool>,
    capture_checkpoint: Reply<(CheckpointFolder, Option<String>), ()>,
    capture_head_checkpoint: Reply<CaptureHeadInput, ()>,
    restore_checkpoint: Reply<CheckpointFolder, bool>,
    delete_checkpoint_refs: Reply<(String, Vec<String>), ()>,
    numstat: Reply<(CheckpointRange, Vec<String>), String>,
    list_authored_paths: Reply<CheckpointRange, Option<HashSet<String>>>,
}

fn unscripted<I: 'static, T: 'static>(method: &'static str) -> Reply<I, T> {
    Box::new(move |_| panic!("{method} was not expected"))
}

fn answers<I, T>(answer: impl Fn(I) -> Result<T, Value> + Send + Sync + 'static) -> Reply<I, T>
where
    I: 'static,
    T: Send + 'static,
{
    Box::new(move |input| ready(answer(input)).boxed())
}

impl Default for FakeStore {
    fn default() -> Self {
        Self {
            is_git_repository: unscripted("isGitRepository"),
            resolve_clean_head: unscripted("resolveCleanHead"),
            has_checkpoint_ref: unscripted("hasCheckpointRef"),
            capture_checkpoint: unscripted("captureCheckpoint"),
            capture_head_checkpoint: unscripted("captureHeadCheckpoint"),
            restore_checkpoint: unscripted("restoreCheckpoint"),
            delete_checkpoint_refs: unscripted("deleteCheckpointRefs"),
            numstat: unscripted("diffCheckpoints"),
            list_authored_paths: unscripted("listAuthoredPaths"),
        }
    }
}

impl CheckpointStore for FakeStore {
    fn is_git_repository<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<bool, Value>> {
        (self.is_git_repository)(cwd.to_owned())
    }

    fn resolve_clean_head<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        (self.resolve_clean_head)(cwd.to_owned())
    }

    fn has_checkpoint_ref<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_ref: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        (self.has_checkpoint_ref)((cwd.to_owned(), checkpoint_ref.to_owned()))
    }

    fn capture_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
        previous_ref: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Value>> {
        (self.capture_checkpoint)((folder.clone(), previous_ref.map(str::to_owned)))
    }

    fn capture_head_checkpoint<'a>(
        &'a self,
        input: &'a CaptureHeadInput,
    ) -> BoxFuture<'a, Result<(), Value>> {
        (self.capture_head_checkpoint)(input.clone())
    }

    fn restore_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        (self.restore_checkpoint)(folder.clone())
    }

    fn delete_checkpoint_refs<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_refs: &'a [String],
    ) -> BoxFuture<'a, Result<(), Value>> {
        (self.delete_checkpoint_refs)((cwd.to_owned(), checkpoint_refs.to_vec()))
    }

    fn numstat<'a>(
        &'a self,
        range: &'a CheckpointRange,
        exclude_paths: &'a [String],
    ) -> BoxFuture<'a, Result<String, Value>> {
        (self.numstat)((range.clone(), exclude_paths.to_vec()))
    }

    fn list_authored_paths<'a>(
        &'a self,
        range: &'a CheckpointRange,
    ) -> BoxFuture<'a, Result<Option<HashSet<String>>, Value>> {
        (self.list_authored_paths)(range.clone())
    }
}

/// A folder a project tracks.
#[derive(Clone)]
struct Tracked {
    name: String,
    path: String,
    is_git_repository: bool,
}

type TrackedFolders = Arc<Mutex<Vec<Tracked>>>;

/// The tracked folders as a disk that holds nothing else.
struct TrackedOnDisk(TrackedFolders);

impl FolderFileSystem for TrackedOnDisk {
    fn read_directory(&self, _: &str) -> io::Result<Vec<String>> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn is_directory(&self, _: &str) -> io::Result<bool> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn exists(&self, path: &str) -> bool {
        // Windows adds the drive and its separators to some of the paths asked for.
        let path = path_resolve(&[path]);
        (self.0.lock().unwrap().iter()).any(|folder| {
            path == path_resolve(&[&folder.path])
                || (folder.is_git_repository && path == path_resolve(&[&folder.path, ".git"]))
        })
    }

    fn real_path(&self, _: &str) -> io::Result<String> {
        Err(io::ErrorKind::NotFound.into())
    }

    fn read_file_string(&self, _: &str) -> io::Result<String> {
        Err(io::ErrorKind::NotFound.into())
    }
}

/// The service of a project in `workspace_root` that tracks `folders`, read at each call.
fn service_with(
    store: Arc<dyn CheckpointStore>,
    workspace_root: &str,
    folders: &TrackedFolders,
    now: Clock,
) -> CheckpointService {
    let workspace_root = workspace_root.to_owned();
    let tracked = Arc::clone(folders);
    CheckpointService::new(CheckpointServiceDeps {
        store,
        workspace_folders: WorkspaceFolders::new(WorkspaceFoldersDeps {
            home_directory: "/nonexistent".to_owned(),
            file_system: Arc::new(TrackedOnDisk(Arc::clone(folders))),
            get_project: Arc::new(move |_| {
                let tracked_folders = (tracked.lock().unwrap().iter())
                    .map(|folder| ProjectTrackedFolder {
                        path: folder.path.clone(),
                        name: folder.name.clone(),
                        discovered: None,
                    })
                    .collect();
                let workspace_root = workspace_root.clone();
                let project = ProjectFolders {
                    workspace_root,
                    tracked_folders,
                };
                ready(Ok(Some(project))).boxed()
            }),
            find_containing_task_folder: Arc::new(|_| ready(Ok(None)).boxed()),
        }),
        now,
    })
}

fn service(store: FakeStore) -> CheckpointService {
    let now: Clock = Arc::new(|| 0);
    service_with(Arc::new(store), "/repo", &TrackedFolders::default(), now)
}

const CREATED_AT: &str = "2026-07-28T00:00:00.000Z";

fn scope(name: &str, cwd: &str) -> Value {
    json!({
        "id": format!("checkpoint-scope:{name}"),
        "threadId": format!("thread:{name}"),
        "runId": format!("run:{name}:1"),
        "nodeId": format!("node:{name}:1"),
        "parentScopeId": null,
        "providerThreadId": format!("provider-thread:{name}"),
        "kind": "root_run",
        "ordinalWithinParent": 0,
        "advancesAppRunCount": true,
        "cwd": cwd,
        "createdAt": CREATED_AT,
    })
}

fn timeout_error() -> Value {
    json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 30_000 })
}

fn exit_error() -> Value {
    json!({ "_tag": "VcsProcessExitError", "exitCode": 128 })
}

/// What a turn's end captures, with run ordinal 1.
fn turn_of(scope: &Value) -> CaptureInput {
    CaptureInput {
        scope: scope.clone(),
        run_id: scope["runId"].as_str().map(str::to_owned),
        node_id: text(&scope["nodeId"]).to_owned(),
        ordinal_within_scope: 1,
        app_run_ordinal: Some(1),
        captured_at: CREATED_AT.to_owned(),
        force_missing: false,
        exclude_paths: Vec::new(),
        captures_before_lock: None,
    }
}

fn baseline_of(scope: &Value) -> MaterializeBaselineInput {
    MaterializeBaselineInput {
        scope: scope.clone(),
        ordinal_within_scope: 0,
        node_id: text(&scope["nodeId"]).to_owned(),
        captured_at: CREATED_AT.to_owned(),
        force_missing: false,
    }
}

impl CheckpointService {
    /// `captureBaseline` without a `thread`.
    async fn baseline(&self, scope: &Value, ordinal: i64) -> Result<(), Value> {
        self.0.capture_baseline(scope.clone(), ordinal, None).await
    }

    async fn turn_status(&self, scope: &Value) -> String {
        let checkpoint = CaptureCheckpoints::capture(self, turn_of(scope)).await;
        text(&checkpoint["status"]).to_owned()
    }

    async fn materialized_baseline(&self, scope: &Value) -> String {
        let checkpoint = self.materialize_baseline_checkpoint(baseline_of(scope));
        text(&checkpoint.await["status"]).to_owned()
    }
}

#[tokio::test]
async fn skips_unsupported_checkpoints_without_swallowing_capture_failures() {
    let scope = scope("capture-failure", "/repo/ignored");
    let unsupported = json!({ "_tag": "VcsUnsupportedOperationError" });
    for (error, turn) in [(timeout_error(), "error"), (unsupported, "missing")] {
        let failure = error.clone();
        let checkpoints = service(FakeStore {
            is_git_repository: answers(|_| Ok(true)),
            resolve_clean_head: answers(|_| Ok(None)),
            has_checkpoint_ref: answers(|_| Ok(false)),
            capture_checkpoint: answers(move |_| Err(failure.clone())),
            ..FakeStore::default()
        });
        let baseline = checkpoints.baseline(&scope, 0).await;
        let checkpoint = checkpoints.capture(turn_of(&scope)).await;
        assert_eq!(checkpoint["status"], turn);
        assert_eq!(checkpoint["files"], json!([]));
        if turn == "error" {
            assert_eq!(baseline.unwrap_err()["cause"], error);
        } else {
            assert_eq!(baseline, Ok(()));
            assert_eq!(checkpoints.materialized_baseline(&scope).await, "missing");
        }
    }
}

#[tokio::test]
async fn notes_one_clean_head_so_a_wave_of_thread_scopes_captures_no_worktree_per_scope() {
    let scopes: Vec<_> = (0..50)
        .map(|index| scope(&format!("clean-burst:{index}"), "/repo/clean-burst"))
        .collect();
    let snapshots = Arc::new(AtomicUsize::new(0));
    // A capture of the worktree is not scripted, so none may happen.
    let checkpoints = service(FakeStore {
        is_git_repository: answers(|_| Ok(true)),
        resolve_clean_head: answers(|_| Ok(Some("a".repeat(40)))),
        has_checkpoint_ref: answers(|_| Ok(false)),
        capture_head_checkpoint: {
            let snapshots = Arc::clone(&snapshots);
            answers(move |_| {
                snapshots.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
        },
        ..FakeStore::default()
    });
    for scope in &scopes {
        checkpoints.baseline(scope, 0).await.unwrap();
    }
    assert_eq!(snapshots.load(Ordering::Relaxed), 0);
    for scope in &scopes {
        assert_eq!(checkpoints.materialized_baseline(scope).await, "ready");
    }
    assert_eq!(snapshots.load(Ordering::Relaxed), scopes.len());
}

#[tokio::test(start_paused = true)]
async fn bounds_a_slow_baseline_snapshot_but_waits_for_an_in_flight_capture_of_the_same_ref() {
    let scope = scope("slow-baseline", "/repo/slow");
    let refs: Arc<Mutex<HashSet<String>>> = Arc::default();
    let snapshots = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let checkpoints = service(FakeStore {
        is_git_repository: answers(|_| Ok(true)),
        resolve_clean_head: answers(|_| Ok(None)),
        has_checkpoint_ref: {
            let refs = Arc::clone(&refs);
            answers(move |(_, name)| Ok(refs.lock().unwrap().contains(&name)))
        },
        capture_checkpoint: {
            let (refs, snapshots) = (Arc::clone(&refs), Arc::clone(&snapshots));
            let started = Arc::clone(&started);
            Box::new(move |(folder, _)| {
                snapshots.fetch_add(1, Ordering::Relaxed);
                started.notify_one();
                let refs = Arc::clone(&refs);
                async move {
                    sleep(Duration::from_secs(10)).await;
                    refs.lock().unwrap().insert(folder.checkpoint_ref);
                    Ok(())
                }
                .boxed()
            })
        },
        ..FakeStore::default()
    });
    // A stopped run's capture writes the next run's baseline ref while it holds the lock.
    let capture = async {
        let status = checkpoints.turn_status(&scope).await;
        assert_eq!(status, "ready");
    };
    let waiting = async {
        started.notified().await;
        checkpoints.baseline(&scope, 1).await.unwrap();
    };
    tokio::join!(capture, waiting);

    for ordinal in [2, 3] {
        let before = tokio::time::Instant::now();
        let error = checkpoints.baseline(&scope, ordinal).await.unwrap_err();
        assert_eq!(error["cause"]["_tag"], "TimeoutError");
        assert_eq!(before.elapsed().as_secs(), 5);
    }
    assert_eq!(checkpoints.baseline(&scope, 4).await, Ok(()));
    assert_eq!(snapshots.load(Ordering::Relaxed), 3);
    assert_eq!(refs.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn asks_git_about_a_tracked_repository_once_a_turn_and_snapshots_it_only_when_changed() {
    let root = scope("repositories", "/wrapper");
    let thread = json!({ "projectId": "project:repositories", "worktreePath": null });
    let repositories: Vec<_> = (0..30)
        .map(|index| format!("/wrapper/repo-{index}"))
        .collect();
    let (changed, unreadable) = (repositories[3].clone(), repositories[5].clone());
    let slow_repository = repositories[7].clone();
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let heads: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let refs: Arc<Mutex<HashSet<String>>> = Arc::default();
    let slow = Arc::new(AtomicBool::new(true));
    let record = {
        let calls = Arc::clone(&calls);
        move |call: String| calls.lock().unwrap().push(call)
    };
    let store = FakeStore {
        is_git_repository: {
            let record = record.clone();
            answers(move |cwd: String| {
                record(format!("probe {cwd}"));
                Ok(cwd != "/wrapper")
            })
        },
        resolve_clean_head: {
            let (record, heads, slow) = (record.clone(), Arc::clone(&heads), Arc::clone(&slow));
            Box::new(move |cwd| {
                // One repository is too slow for the turn to wait on.
                let waits = cwd == slow_repository && slow.load(Ordering::Relaxed);
                let (record, heads) = (record.clone(), Arc::clone(&heads));
                async move {
                    if waits {
                        sleep(Duration::from_secs(60)).await;
                    }
                    record(format!("status {cwd}"));
                    let head = heads.lock().unwrap().get(&cwd).cloned();
                    Ok(Some(head.unwrap_or_else(|| "a".repeat(40))))
                }
                .boxed()
            })
        },
        has_checkpoint_ref: {
            let refs = Arc::clone(&refs);
            answers(move |(_, name)| Ok(refs.lock().unwrap().contains(&name)))
        },
        capture_head_checkpoint: {
            let (record, refs) = (record.clone(), Arc::clone(&refs));
            answers(move |input: CaptureHeadInput| {
                record(format!("snapshot {} at {}", input.cwd, &input.head[..1]));
                refs.lock().unwrap().insert(input.checkpoint_ref);
                Ok(())
            })
        },
        numstat: {
            let unreadable = unreadable.clone();
            answers(move |(range, _): (CheckpointRange, _)| {
                if range.cwd == unreadable {
                    Err(exit_error())
                } else {
                    Ok("1\t0\tfile.ts\0".to_owned())
                }
            })
        },
        list_authored_paths: answers(|_| Ok(None)),
        ..FakeStore::default()
    };
    let mut folders: Vec<_> = (repositories.iter())
        .map(|path| Tracked {
            name: path.clone(),
            path: path.clone(),
            is_git_repository: true,
        })
        .collect();
    folders.push(Tracked {
        name: "notes".to_owned(),
        path: "/wrapper/notes".to_owned(),
        is_git_repository: false,
    });
    let folders = Arc::new(Mutex::new(folders));
    let checkpoints = service_with(Arc::new(store), "/wrapper", &folders, Arc::new(|| 0));

    let scopes = checkpoints
        .repository_scopes(root.clone(), "project:repositories".to_owned(), None)
        .await;
    // The plain folder gets no scope.
    let cwds: Vec<_> = scopes.iter().map(|scope| text(&scope["cwd"])).collect();
    assert_eq!(cwds, repositories);
    let capture_all = async |ordinal: i64| {
        let mut recorded = Vec::new();
        for scope in &scopes {
            let captured = checkpoints.capture_repository(CaptureRepositoryInput {
                scope: scope.clone(),
                run_id: text(&root["runId"]).to_owned(),
                node_id: text(&root["nodeId"]).to_owned(),
                ordinal_within_scope: ordinal,
                captured_at: CREATED_AT.to_owned(),
                baseline_captured_at: CREATED_AT.to_owned(),
                baseline_recorded: false,
                exclude_paths: Vec::new(),
            });
            let cwd = text(&scope["cwd"]).to_owned();
            recorded.extend(captured.await.map(|captured| (cwd, captured)));
        }
        recorded
    };
    let taken = || std::mem::take(&mut *calls.lock().unwrap());
    let baseline =
        |ordinal| (checkpoints.0).capture_baseline(root.clone(), ordinal, Some(thread.clone()));

    // Every baseline shares the turn's budget; the slow repository is left without one.
    let before = tokio::time::Instant::now();
    baseline(0).await.unwrap();
    assert_eq!(before.elapsed().as_secs(), 5);
    let seen = taken();
    assert_eq!(seen.len(), repositories.len());
    slow.store(false, Ordering::Relaxed);

    // A turn that changes nothing writes nothing and records nothing.
    assert_eq!(capture_all(1).await.len(), 0);
    let snapshots = |calls: &[String]| -> Vec<String> {
        let snapshots = calls.iter().filter(|call| call.starts_with("snapshot"));
        snapshots.cloned().collect()
    };
    assert_eq!(snapshots(&taken()), [""; 0]);

    // The next turn starts from what each repository's last run ended with, so only the thread's
    // own folder is read.
    baseline(1).await.unwrap();
    assert_eq!(taken(), ["probe /wrapper"]);

    // The turn commits in two repositories: each baseline is snapshotted from where it started.
    // One of them cannot list what changed, which is not the same as nothing having changed.
    for cwd in [&changed, &unreadable] {
        heads.lock().unwrap().insert(cwd.clone(), "b".repeat(40));
    }
    let recorded: Vec<_> = (capture_all(2).await.into_iter())
        .map(|(cwd, captured)| {
            let checkpoint = &captured.checkpoint;
            json!([
                cwd,
                captured.baseline.unwrap()["ordinalWithinScope"],
                checkpoint["ordinalWithinScope"],
                checkpoint["files"],
            ])
        })
        .collect();
    let file = json!({ "path": "file.ts", "kind": "modified", "additions": 1, "deletions": 0 });
    assert_eq!(
        recorded,
        [
            json!([changed, 1, 2, [file]]),
            json!([unreadable, 1, 2, []])
        ]
    );
    let seen = taken();
    let expected: Vec<_> = ([&changed, &unreadable].iter())
        .flat_map(|cwd| ["a", "b"].map(|head| format!("snapshot {cwd} at {head}")))
        .collect();
    assert_eq!(snapshots(&seen), expected);
    let statuses = seen.iter().filter(|call| call.starts_with("status"));
    assert_eq!(statuses.count(), repositories.len());
}

#[tokio::test]
async fn records_a_repository_probe_failure_as_an_error_checkpoint_not_a_missing_one() {
    let scope = scope("probe-failure", "/repo/bad-config");
    let checkpoints = service(FakeStore {
        is_git_repository: answers(|_| Err(exit_error())),
        ..FakeStore::default()
    });
    assert_eq!(checkpoints.materialized_baseline(&scope).await, "error");
    assert_eq!(checkpoints.turn_status(&scope).await, "error");
}

#[tokio::test]
async fn backs_off_only_baseline_retries_after_repeated_workspace_capture_timeouts() {
    let scope = scope("slow-capture", "/repo/slow");
    let attempts = Arc::new(AtomicUsize::new(0));
    let outcome: Arc<Mutex<Result<(), Value>>> = Arc::new(Mutex::new(Err(timeout_error())));
    let checkpoints = service(FakeStore {
        is_git_repository: answers(|_| Ok(true)),
        resolve_clean_head: answers(|_| Ok(None)),
        has_checkpoint_ref: answers(|_| Ok(false)),
        capture_checkpoint: {
            let (attempts, outcome) = (Arc::clone(&attempts), Arc::clone(&outcome));
            answers(move |_| {
                attempts.fetch_add(1, Ordering::Relaxed);
                outcome.lock().unwrap().clone()
            })
        },
        ..FakeStore::default()
    });
    let attempts = || attempts.load(Ordering::Relaxed);
    let captures = |next: Result<(), Value>| *outcome.lock().unwrap() = next;

    checkpoints.baseline(&scope, 0).await.unwrap_err();
    assert_eq!(checkpoints.turn_status(&scope).await, "error");
    assert_eq!(attempts(), 2);

    let mut other = scope.clone();
    other["id"] = "checkpoint-scope:other".into();
    assert_eq!(checkpoints.baseline(&other, 0).await, Ok(()));
    assert_eq!(
        attempts(),
        2,
        "a workspace that keeps timing out is retried"
    );
    other["cwd"] = "/repo/other".into();
    checkpoints.baseline(&other, 0).await.unwrap_err();
    assert_eq!(attempts(), 3, "another workspace is still tried");

    assert_eq!(checkpoints.turn_status(&scope).await, "error");
    assert_eq!(attempts(), 4, "a capture after a turn does not back off");
    checkpoints.baseline(&scope, 0).await.unwrap();
    assert_eq!(
        attempts(),
        4,
        "baselines wait for a turn's capture to recover"
    );
    captures(Ok(()));
    assert_eq!(checkpoints.turn_status(&scope).await, "ready");
    assert_eq!(attempts(), 5);
    checkpoints.baseline(&scope, 0).await.unwrap();
    assert_eq!(attempts(), 6, "a turn's capture ends the backoff");

    captures(Err(timeout_error()));
    checkpoints.baseline(&scope, 0).await.unwrap_err();
    checkpoints.baseline(&scope, 0).await.unwrap_err();
    checkpoints.baseline(&scope, 0).await.unwrap();
    assert_eq!(attempts(), 8);
    captures(Err(exit_error()));
    assert_eq!(checkpoints.turn_status(&scope).await, "error");
    captures(Err(timeout_error()));
    checkpoints.baseline(&scope, 0).await.unwrap_err();
    assert_eq!(attempts(), 10, "another failure ends the backoff");
    captures(Ok(()));
    checkpoints.baseline(&scope, 0).await.unwrap();
    captures(Err(timeout_error()));
    checkpoints.baseline(&scope, 0).await.unwrap_err();
    checkpoints.baseline(&scope, 0).await.unwrap_err();
    assert_eq!(attempts(), 13, "a baseline's success ends the streak");
}

/// Lets what waits on nothing but other tasks run, without moving the clock.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn skips_captures_that_waited_out_another_captures_timeout_in_the_folder() {
    let shared = |name: &str| scope(&format!("shared-folder:{name}"), "/repo/shared");
    // Whether upcoming attempts work; one with nothing scripted times out.
    let script: Arc<Mutex<Vec<bool>>> = Arc::default();
    let attempts = Arc::new(AtomicUsize::new(0));
    let (start, mut started) = mpsc::unbounded_channel();
    let checkpoints = service(FakeStore {
        is_git_repository: answers(|_| Ok(true)),
        resolve_clean_head: answers(|_| Ok(None)),
        has_checkpoint_ref: answers(|_| Ok(false)),
        capture_checkpoint: {
            let (attempts, script) = (Arc::clone(&attempts), Arc::clone(&script));
            Box::new(move |_| {
                attempts.fetch_add(1, Ordering::Relaxed);
                start.send(()).unwrap();
                let script = Arc::clone(&script);
                async move {
                    sleep(Duration::from_secs(30)).await;
                    let mut script = script.lock().unwrap();
                    match !script.is_empty() && script.remove(0) {
                        true => Ok(()),
                        false => Err(timeout_error()),
                    }
                }
                .boxed()
            })
        },
        ..FakeStore::default()
    });
    let attempts = || attempts.load(Ordering::Relaxed);
    let capture_turn = |name: &str| {
        let (checkpoints, scope) = (checkpoints.clone(), shared(name));
        tokio::spawn(async move { checkpoints.turn_status(&scope).await })
    };

    // A baseline's short budget running out says nothing about a post-turn capture.
    let baseline = {
        let (checkpoints, scope) = (checkpoints.clone(), shared("baseline"));
        tokio::spawn(async move { checkpoints.baseline(&scope, 0).await })
    };
    started.recv().await.unwrap();
    let after_baseline = capture_turn("after-baseline");
    settle().await;
    baseline.await.unwrap().unwrap_err();
    assert_eq!(after_baseline.await.unwrap(), "error");
    started.recv().await.unwrap();
    assert_eq!(attempts(), 2);

    let first = capture_turn("first");
    started.recv().await.unwrap();
    // Other threads in the same folder finish their turns while the first capture hangs.
    let waiting = [capture_turn("second"), capture_turn("third")];
    let repository = {
        let (checkpoints, scope) = (checkpoints.clone(), shared("repository"));
        tokio::spawn(async move {
            let captured = checkpoints.capture_repository(CaptureRepositoryInput {
                run_id: text(&scope["runId"]).to_owned(),
                node_id: text(&scope["nodeId"]).to_owned(),
                scope,
                ordinal_within_scope: 1,
                captured_at: CREATED_AT.to_owned(),
                baseline_captured_at: CREATED_AT.to_owned(),
                baseline_recorded: true,
                exclude_paths: Vec::new(),
            });
            captured.await.unwrap().checkpoint["status"].clone()
        })
    };
    // A thread's root capture first materializes its baseline, which waits on the lock too.
    let root = {
        let (checkpoints, scope) = (checkpoints.clone(), shared("root"));
        tokio::spawn(async move {
            let captures_before_lock = Some(checkpoints.captures_so_far("/repo/shared"));
            checkpoints
                .materialize_baseline_checkpoint(baseline_of(&scope))
                .await;
            let input = CaptureInput {
                captures_before_lock,
                ..turn_of(&scope)
            };
            CaptureCheckpoints::capture(&checkpoints, input).await["status"].clone()
        })
    };
    settle().await;
    assert_eq!(first.await.unwrap(), "error");
    for waiting in waiting {
        assert_eq!(waiting.await.unwrap(), "error");
    }
    assert_eq!(repository.await.unwrap(), "error");
    assert_eq!(root.await.unwrap(), "error");
    assert_eq!(attempts(), 3, "each waiter spent its own full timeout");

    // A capture that starts after the timeout still probes for recovery.
    assert_eq!(capture_turn("later").await.unwrap(), "error");
    assert_eq!(attempts(), 4);

    // A success ahead in the queue does not hide a timeout that follows it.
    *script.lock().unwrap() = vec![true, false];
    let mut queued = Vec::new();
    for name in ["recovered", "relapsed", "queued-behind"] {
        queued.push(capture_turn(name));
        settle().await;
    }
    let mut statuses = Vec::new();
    for capture in queued {
        statuses.push(capture.await.unwrap());
    }
    assert_eq!(statuses, ["ready", "error", "error"]);
    assert_eq!(attempts(), 6, "the waiter probed after a later timeout");
}

/// Dropping a capture must not free its folder, or hold up this thread, before Git has ended.
#[tokio::test]
async fn an_interrupted_capture_ends_its_git_on_another_thread_before_the_folder_is_free() {
    struct SlowToEnd(Arc<AtomicBool>);
    impl Drop for SlowToEnd {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(200));
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let scope = scope("interrupted", "/repo/interrupted");
    let ended = Arc::new(AtomicBool::new(false));
    let started = Arc::new(Notify::new());
    let first = AtomicBool::new(true);
    let checkpoints = service(FakeStore {
        is_git_repository: answers(|_| Ok(true)),
        capture_checkpoint: {
            let (ended, started) = (Arc::clone(&ended), Arc::clone(&started));
            Box::new(move |_| {
                if !first.swap(false, Ordering::SeqCst) {
                    let ended = ended.load(Ordering::SeqCst);
                    return ready(ended.then_some(()).ok_or_else(exit_error)).boxed();
                }
                let git = SlowToEnd(Arc::clone(&ended));
                started.notify_one();
                async move {
                    let _git = git;
                    std::future::pending().await
                }
                .boxed()
            })
        },
        has_checkpoint_ref: answers(|_| Ok(false)),
        ..FakeStore::default()
    });
    tokio::select! {
        biased;
        _ = checkpoints.turn_status(&scope) => panic!("the capture hangs"),
        () = started.notified() => {}
    }
    assert!(!ended.load(Ordering::SeqCst), "the drop waited here");
    assert_eq!(checkpoints.turn_status(&scope).await, "ready");
}

#[tokio::test]
async fn keeps_the_pre_rewind_snapshot_of_a_folder_a_failed_rewind_could_not_put_back() {
    let targets: Vec<_> = (["first", "second"].iter())
        .map(|name| {
            let scope = scope(&format!("rewind:{name}"), &format!("/repo/{name}"));
            let checkpoint = json!({
                "ordinalWithinScope": 1,
                "ref": format!("refs/t3/test/rewind/{name}"),
                "status": "ready",
            });
            (scope, checkpoint)
        })
        .collect();
    let scopes: Vec<_> = targets.iter().map(|(scope, _)| scope.clone()).collect();
    let target_refs = ["first", "second"].map(|name| format!("refs/t3/test/rewind/{name}"));
    let pre_rewind = |index: usize| scope_ref(text(&scopes[index]["id"]), "pre-rewind");
    let failing = [target_refs[1].clone(), pre_rewind(0)];
    let existing: Arc<Mutex<HashSet<String>>> =
        Arc::new(Mutex::new(target_refs.into_iter().collect()));
    let captured: Arc<Mutex<Vec<String>>> = Arc::default();
    let deleted: Arc<Mutex<Vec<String>>> = Arc::default();
    let checkpoints = service(FakeStore {
        has_checkpoint_ref: {
            let existing = Arc::clone(&existing);
            answers(move |(_, name)| Ok(existing.lock().unwrap().contains(&name)))
        },
        capture_checkpoint: {
            let (existing, captured) = (Arc::clone(&existing), Arc::clone(&captured));
            answers(move |(folder, _): (CheckpointFolder, _)| {
                captured.lock().unwrap().push(folder.cwd);
                existing.lock().unwrap().insert(folder.checkpoint_ref);
                Ok(())
            })
        },
        // The second folder's rewind fails, and then so does putting the first one back.
        restore_checkpoint: answers(move |folder: CheckpointFolder| {
            match failing.contains(&folder.checkpoint_ref) {
                true => Err(timeout_error()),
                false => Ok(true),
            }
        }),
        delete_checkpoint_refs: {
            let (existing, deleted) = (Arc::clone(&existing), Arc::clone(&deleted));
            answers(move |(cwd, refs): (String, Vec<String>)| {
                existing.lock().unwrap().retain(|name| !refs.contains(name));
                let refs = refs.iter().map(|name| format!("{cwd} {name}"));
                deleted.lock().unwrap().extend(refs);
                Ok(())
            })
        },
        ..FakeStore::default()
    });
    let restore = || RollbackCheckpoints::restore(&checkpoints, targets.clone(), scopes.clone());

    restore().await.unwrap_err();
    assert_eq!(
        *deleted.lock().unwrap(),
        [format!("/repo/second {}", pre_rewind(1))]
    );
    // A retry starts from a half-restored folder; the kept snapshot is not taken again.
    restore().await.unwrap_err();
    assert_eq!(
        *captured.lock().unwrap(),
        ["/repo/first", "/repo/second", "/repo/second"]
    );
}
