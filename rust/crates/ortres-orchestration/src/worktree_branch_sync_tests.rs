#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `apps/server/src/orchestration-v2/WorktreeBranchSync.test.ts`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::channel::mpsc;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::thread_management_service::ThreadManagementFailure;

#[derive(Default)]
struct World {
    paths: Vec<(String, String)>,
    threads: Mutex<Vec<Value>>,
    archived: Vec<Value>,
    /// Paths that are links, with what they lead to.
    links: HashMap<String, String>,
    /// The branch checked out at each `cwd`.
    checked_out: HashMap<String, String>,
    commands: Mutex<Vec<Value>>,
    path_reads: AtomicUsize,
    branch_reads: Mutex<Vec<String>>,
    /// The thread whose update the orchestrator rejects.
    rejected: Option<&'static str>,
    /// The thread whose update fails in another way.
    failing: Option<&'static str>,
    /// The thread whose update waits for `release`.
    held: Option<&'static str>,
    entered: Notify,
    release: Notify,
    updated: Notify,
    abandoned: AtomicBool,
}

struct Abandoned<'a>(&'a AtomicBool);

impl Drop for Abandoned<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl WorktreeBranchSyncInputs for World {
    fn get_thread_worktree_paths(
        &self,
        include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<(String, String)>, WriteCause>> {
        assert!(include_archived);
        self.path_reads.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(self.paths.clone()) })
    }

    fn real_path<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move { Some(self.links.get(path).map_or(path, String::as_str).to_owned()) })
    }

    fn current_branch<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, WriteCause>> {
        self.branch_reads.lock().unwrap().push(cwd.to_owned());
        Box::pin(async move { Ok(self.checked_out.get(cwd).cloned()) })
    }

    fn get_shell_snapshot<'a>(
        &'a self,
        _options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, OrchestratorError>> {
        Box::pin(async {
            Ok(json!({
                "threads": *self.threads.lock().unwrap(),
                "archivedThreads": self.archived,
            }))
        })
    }
}

impl ThreadDispatch for World {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        Box::pin(async move {
            assert_eq!(command["type"], "thread.metadata.update");
            let thread_id = command["threadId"].as_str().unwrap();
            self.commands.lock().unwrap().push(command.clone());
            if self.held == Some(thread_id) {
                let _abandoned = Abandoned(&self.abandoned);
                self.entered.notify_one();
                self.release.notified().await;
            }
            let command_id = command["commandId"].as_str().unwrap().to_owned();
            if self.rejected == Some(thread_id) {
                return Err(OrchestratorError::Dispatch {
                    command_id,
                    command_type: "thread.metadata.update".to_owned(),
                    cause: Some("Thread moved before branch metadata could be applied.".into()),
                }
                .into());
            }
            if self.failing == Some(thread_id) {
                return Err(OrchestratorError::Projection {
                    thread_id: thread_id.to_owned(),
                    cause: None,
                }
                .into());
            }
            for thread in self.threads.lock().unwrap().iter_mut() {
                if thread["id"] == thread_id {
                    thread["branch"] = command["branch"].clone();
                }
            }
            self.updated.notify_one();
            Ok(OrchestratorV2DispatchResult::default())
        })
    }
}

fn thread(id: &str, branch: &str, worktree_path: Option<&str>) -> Value {
    json!({ "id": id, "branch": branch, "worktreePath": worktree_path })
}

fn paths_of(threads: &[Value]) -> Vec<(String, String)> {
    threads
        .iter()
        .filter_map(|thread| {
            let id = thread["id"].as_str()?;
            let path = thread["worktreePath"].as_str()?;
            Some((id.to_owned(), path.to_owned()))
        })
        .collect()
}

/// Threads `(id, worktree)` on the branch `old`, each worktree on the branch `new`.
fn old_threads(threads: &[(&str, &str)]) -> World {
    let threads: Vec<_> = threads
        .iter()
        .map(|(id, path)| thread(id, "old", Some(path)))
        .collect();
    let paths = paths_of(&threads);
    let checked_out = paths
        .iter()
        .map(|(_, path)| (path.clone(), "new".to_owned()))
        .collect();
    World {
        paths,
        threads: Mutex::new(threads),
        checked_out,
        ..World::default()
    }
}

fn service(world: &Arc<World>) -> Arc<WorktreeBranchSync> {
    Arc::new(WorktreeBranchSync {
        inputs: Arc::clone(world) as Arc<dyn WorktreeBranchSyncInputs>,
        threads: Arc::clone(world) as Arc<dyn ThreadDispatch>,
    })
}

fn change(cwd: &str, ref_name: Option<&str>) -> BranchChange {
    BranchChange {
        cwd: cwd.to_owned(),
        ref_name: ref_name.map(str::to_owned),
    }
}

async fn run_all(world: &Arc<World>, changes: Vec<BranchChange>) {
    service(world)
        .run(futures::stream::iter(changes).boxed())
        .await;
}

fn updates(world: &World) -> Vec<[Value; 4]> {
    world
        .commands
        .lock()
        .unwrap()
        .iter()
        .map(|command| {
            [
                "threadId",
                "branch",
                "expectedBranch",
                "expectedWorktreePath",
            ]
            .map(|key| command[key].clone())
        })
        .collect()
}

fn updated_threads(world: &World) -> Vec<Value> {
    updates(world).into_iter().map(|[id, ..]| id).collect()
}

#[tokio::test]
async fn reconciles_shared_worktree_branches_without_changing_root_checkouts_or_detached_heads() {
    for conflict in [false, true] {
        let threads = vec![
            thread(
                "generated",
                "t3/unify-converter-branches",
                Some("/worktree"),
            ),
            thread("shared", "t3/bfc349ae", Some("/link/worktree")),
            thread("current", "union", Some("/worktree")),
            thread("root", "main", None),
            thread("other", "feature", Some("/other")),
        ];
        let archived = vec![thread("archived", "t3/bfc349ae", Some("/worktree"))];
        let mut paths = paths_of(&threads);
        paths.extend(paths_of(&archived));
        let world = Arc::new(World {
            paths,
            threads: Mutex::new(threads),
            archived,
            links: HashMap::from([("/link/worktree".to_owned(), "/worktree".to_owned())]),
            checked_out: HashMap::from([("/worktree".to_owned(), "union".to_owned())]),
            rejected: conflict.then_some("generated"),
            ..World::default()
        });

        let changes = [None, Some("t3/bfc349ae"), Some("union")]
            .map(|ref_name| change("/worktree", ref_name));
        run_all(&world, changes.to_vec()).await;

        assert_eq!(
            updates(&world),
            vec![
                [
                    json!("generated"),
                    json!("union"),
                    json!("t3/unify-converter-branches"),
                    json!("/worktree"),
                ],
                [
                    json!("shared"),
                    json!("union"),
                    json!("t3/bfc349ae"),
                    json!("/link/worktree"),
                ],
                [
                    json!("archived"),
                    json!("union"),
                    json!("t3/bfc349ae"),
                    json!("/worktree"),
                ],
            ],
            "conflict={conflict}"
        );
    }
}

#[tokio::test]
async fn takes_a_repeated_branch_change_as_ortresd_and_detailed_status_both_report_it() {
    let world = Arc::new(old_threads(&[("a", "/worktree"), ("b", "/worktree")]));

    run_all(&world, vec![change("/worktree", Some("new")); 3]).await;

    assert_eq!(updated_threads(&world), vec![json!("a"), json!("b")]);
    let commands = world.commands.lock().unwrap();
    assert!(commands.iter().all(|command| command["branch"] == "new"));
    assert_ne!(commands[0]["commandId"], commands[1]["commandId"]);
}

#[tokio::test]
async fn a_detached_head_reads_and_writes_nothing() {
    let world = Arc::new(old_threads(&[("a", "/worktree")]));

    service(&world).reconcile("/worktree", None).await.unwrap();

    assert_eq!(world.path_reads.load(Ordering::SeqCst), 0);
    assert_eq!(updates(&world), Vec::<[Value; 4]>::new());
}

#[tokio::test]
async fn a_branch_that_moved_on_again_is_not_written() {
    let world = Arc::new(old_threads(&[("a", "/worktree")]));

    service(&world)
        .reconcile("/worktree", Some("renamed-before"))
        .await
        .unwrap();

    assert_eq!(*world.branch_reads.lock().unwrap(), vec!["/worktree"]);
    assert_eq!(updates(&world), Vec::<[Value; 4]>::new());
}

#[tokio::test]
async fn a_thread_that_changed_worktree_between_the_two_reads_is_left_alone() {
    let world = old_threads(&[("a", "/worktree"), ("b", "/worktree")]);
    world.threads.lock().unwrap()[0]["worktreePath"] = json!("/elsewhere");
    let world = Arc::new(world);

    service(&world)
        .reconcile("/worktree", Some("new"))
        .await
        .unwrap();

    assert_eq!(updated_threads(&world), vec![json!("b")]);
}

#[tokio::test]
async fn a_failure_that_is_not_a_rejected_dispatch_stops_the_reconcile() {
    let world = Arc::new(World {
        failing: Some("a"),
        ..old_threads(&[("a", "/worktree"), ("b", "/worktree")])
    });

    let failed = service(&world)
        .reconcile("/worktree", Some("new"))
        .await
        .unwrap_err();

    assert_eq!(
        failed.to_string(),
        "Failed to load orchestration projection for thread a."
    );
    assert_eq!(updated_threads(&world), vec![json!("a")]);
}

#[tokio::test]
async fn a_failed_change_does_not_stop_the_later_ones() {
    let world = Arc::new(World {
        failing: Some("a"),
        ..old_threads(&[("a", "/a"), ("b", "/b")])
    });

    let changes = vec![change("/a", Some("new")), change("/b", Some("new"))];
    run_all(&world, changes).await;

    assert_eq!(updated_threads(&world), vec![json!("a"), json!("b")]);
}

#[tokio::test]
async fn a_busy_cwd_delays_its_own_changes_and_no_other() {
    let world = Arc::new(World {
        held: Some("a"),
        ..old_threads(&[("a", "/a"), ("b", "/b")])
    });
    let (changes, stream) = mpsc::unbounded();
    for cwd in ["/a", "/a", "/b"] {
        changes.unbounded_send(change(cwd, Some("new"))).unwrap();
    }
    drop(changes);
    let running = tokio::spawn(service(&world).run(stream.boxed()));

    world.updated.notified().await;
    // `/b` came last, so both changes of `/a` were taken from the stream by now.
    let reads = world.branch_reads.lock().unwrap().clone();
    assert_eq!(reads.iter().filter(|cwd| *cwd == "/a").count(), 1);

    world.release.notify_one();
    running.await.unwrap();
    assert_eq!(updated_threads(&world), vec![json!("a"), json!("b")]);
    // The second change of `/a` found nothing left to write.
    assert_eq!(world.path_reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn dropping_run_drops_a_waiting_dispatch() {
    let world = Arc::new(World {
        held: Some("a"),
        ..old_threads(&[("a", "/a")])
    });
    let stream = futures::stream::iter([change("/a", Some("new"))]).boxed();

    tokio::select! {
        () = service(&world).run(stream) => panic!("the dispatch is held"),
        () = world.entered.notified() => {}
    }

    assert!(world.abandoned.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_change_reported_again_after_a_restart_writes_nothing() {
    let world = Arc::new(old_threads(&[("a", "/a")]));
    for _ in 0..2 {
        run_all(&world, vec![change("/a", Some("new"))]).await;
        assert_eq!(updated_threads(&world), vec![json!("a")]);
    }
}
