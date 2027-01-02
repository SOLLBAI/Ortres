//! Two servers that share nothing but the database file, each with connections of its own. Node's
//! service cannot be compared here: it does not keep a second process from the same run.

use std::path::Path;
use std::sync::Barrier;
use std::time::Duration;

use pretty_assertions::assert_eq;
use rusqlite::OpenFlags;

use super::*;
use crate::scheduled_tasks::scheduled_task_service::run::Trigger;

const HOUR: i64 = 3_600_000;
const ROUNDS: usize = 20;

fn connect(path: &Path) -> SqlClient {
    let open = |access| {
        let connection =
            Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX).unwrap();
        connection.busy_timeout(Duration::from_secs(5)).unwrap();
        connection
    };
    SqlClient::new(open(OpenFlags::SQLITE_OPEN_READ_WRITE))
        .with_reader(open(OpenFlags::SQLITE_OPEN_READ_ONLY))
}

/// The same clock and the same record of launches over two sets of connections.
async fn two_worlds(path: &Path) -> [World; 2] {
    let connection = Connection::open(path).unwrap();
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    for (id, _) in MIGRATION_ENTRIES {
        run_migration_module(*id, &connection).unwrap();
    }
    drop(connection);
    let first = World {
        sql: connect(path),
        ..World::new()
    };
    let second = World {
        sql: connect(path),
        ..first.clone()
    };
    let inserted = first.execute(
        "INSERT INTO scheduled_tasks (
           task_id, title, prompt, enabled, schedule_json, project_id, workspace_strategy_json,
           model_selection_json, runtime_mode, interaction_mode, created_by, creation_source,
           created_at, updated_at, next_run_at, last_run_status, run_count
         ) VALUES (
           'one', 'one', 'Run the check.', 1, '{\"type\":\"interval\",\"everyMs\":3600000}',
           'project-1', '{\"type\":\"root\"}', '{\"instanceId\":\"codex\",\"model\":\"gpt-5\"}',
           'full-access', 'default', 'user', 'web', '2026-12-28T11:00:00.000Z',
           '2026-12-28T11:00:00.000Z', '2026-12-28T12:00:00.000Z', 'never', 0
         )",
    );
    inserted.await;
    [first, second]
}

/// Ticks as the hours pass, together with the other server. Returns what failed: a panic would
/// leave the other one waiting.
async fn serve(world: World, together: Arc<Barrier>, moves_the_clock: bool) -> Vec<String> {
    let service = world.service().await;
    let mut failures = Vec::new();
    for _ in 0..ROUNDS {
        together.wait();
        if let Err(error) = service.run_due_tasks().await {
            failures.push(error.to_string());
        }
        service.settle().await;
        together.wait();
        if moves_the_clock {
            world.adjust(HOUR);
        }
    }
    service.close().await;
    failures
}

#[tokio::test]
async fn a_due_run_happens_once_when_both_tick_at_the_same_time() {
    let folder = tempfile::tempdir().unwrap();
    let [first, second] = two_worlds(&folder.path().join("state.sqlite")).await;
    let together = Arc::new(Barrier::new(2));
    let servers = [(first.clone(), true), (second, false)].map(|(world, moves_the_clock)| {
        let together = Arc::clone(&together);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(serve(world, together, moves_the_clock))
        })
    });
    for server in servers {
        assert_eq!(server.join().unwrap(), Vec::<String>::new());
    }
    assert_eq!(first.launches().len(), ROUNDS);
    let runs = first.value("SELECT run_count FROM scheduled_tasks").await;
    assert_eq!(runs, json!(ROUNDS));
}

/// The other server listed the task before the first one took the run, and starts it after.
#[tokio::test]
async fn a_run_that_another_process_took_is_left_to_it() {
    let folder = tempfile::tempdir().unwrap();
    let [first, second] = two_worlds(&folder.path().join("state.sqlite")).await;
    let (one, two) = (first.service().await, second.service().await);
    let listed = two.inner.load_task("one").await.unwrap();
    let gate = Arc::new(Semaphore::new(0));
    *first.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));

    let late = async {
        while first.launches().is_empty() {
            tokio::task::yield_now().await;
        }
        let run = two
            .inner
            .run_task(listed.clone(), Trigger::Scheduled, None, None);
        assert_eq!(run.await.unwrap().thread_id, None);
        gate.add_permits(1);
    };
    let (ran, ()) = tokio::join!(one.run_due_tasks(), late);
    ran.unwrap();
    one.settle().await;
    // And once more after the run was recorded.
    let run = two.inner.run_task(listed, Trigger::Scheduled, None, None);
    assert_eq!(run.await.unwrap().thread_id, None);

    assert_eq!(first.launches().len(), 1);
    let status = "SELECT last_run_status || ' ' || run_count FROM scheduled_tasks";
    assert_eq!(first.value(status).await, json!("succeeded 1"));
    one.close().await;
    two.close().await;
}
