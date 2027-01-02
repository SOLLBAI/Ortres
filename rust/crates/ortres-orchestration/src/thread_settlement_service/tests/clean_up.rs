//! What follows a settled thread: its terminals close and its settle script runs.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    Harness, NOW, Options, ScriptHook, UnitHook, app_thread, default_project, id_of, make_project,
    merged, settled_event,
};
use crate::provider_session_manager::test_fixture::clock::settle;
use crate::thread_settlement_service::SettleScriptInput;
use crate::thread_settlement_service::full_sweeps::worktree_used_by_other_thread;

/// Options of a case that stores only the threads its events name.
fn holding(threads: &[Value], existing: &[&'static str]) -> Options {
    Options {
        current_threads: Arc::new(Mutex::new(threads.to_vec())),
        existing_worktree_paths: existing.to_vec(),
        ..Options::default()
    }
}

/// `thread` as it is after the user took it back or deleted it.
fn stale(thread: &Value, state: &str) -> Value {
    let change = if state == "re-engaged" {
        json!({ "settledOverride": "active" })
    } else {
        json!({ "deletedAt": NOW })
    };
    merged(thread.clone(), change)
}

#[test]
fn a_worktree_is_used_until_its_last_open_thread_settles() {
    let settling = app_thread("settling", Some("settled"), Some("/worktrees/shared"));
    let open = app_thread("open", None, Some("/worktrees/shared"));
    let settled = app_thread("settled", Some("settled"), Some("/worktrees/shared"));
    let snapshot = |threads: Vec<Value>, archived: Vec<Value>| json!({ "threads": threads, "archivedThreads": archived });
    assert!(worktree_used_by_other_thread(
        "settling",
        &snapshot(vec![settling.clone(), open], vec![]),
    ));
    assert!(!worktree_used_by_other_thread(
        "settling",
        &snapshot(vec![settling.clone(), settled], vec![]),
    ));
    let child = |parent: &str| {
        merged(
            app_thread("child", None, Some("/worktrees/shared")),
            json!({
                "lineage": {
                    "parentThreadId": parent,
                    "relationshipToParent": "subagent",
                    "rootThreadId": parent,
                },
            }),
        )
    };
    assert!(!worktree_used_by_other_thread(
        "settling",
        &snapshot(vec![settling.clone(), child("settling")], vec![]),
    ));
    assert!(worktree_used_by_other_thread(
        "settling",
        &snapshot(vec![settling.clone(), child("parent-elsewhere")], vec![]),
    ));
    let archived_parent = merged(
        app_thread(
            "archived-parent",
            Some("settled"),
            Some("/worktrees/shared"),
        ),
        json!({ "archivedAt": NOW }),
    );
    assert!(!worktree_used_by_other_thread(
        "settling",
        &snapshot(
            vec![settling, child("archived-parent")],
            vec![archived_parent]
        ),
    ));
}

#[tokio::test]
async fn skips_settlement_actions_for_a_thread_re_engaged_or_deleted_before_the_event_ran() {
    for state in ["re-engaged", "deleted"] {
        let settled = app_thread("stale-thread", Some("settled"), Some("/worktrees/stale"));
        let marker = app_thread("marker-thread", Some("settled"), Some("/worktrees/marker"));
        let harness = Harness::started(holding(
            &[stale(&settled, state), marker.clone()],
            &["/worktrees/stale", "/worktrees/marker"],
        ))
        .await;
        let world = &harness.world;
        world.publish_event(settled_event(&settled));
        world.publish_event(settled_event(&marker));
        assert_eq!(world.closed_idle.take().await, "marker-thread", "{state}");
        let run = world.script_runs.take().await;
        assert_eq!(run.thread_id, "marker-thread", "{state}");
    }
}

/// The fields of each warning logged on this thread.
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

#[derive(Default)]
struct Line(String);

impl tracing::field::Visit for Line {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        write!(self.0, "{field}={value:?};").unwrap();
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            let mut line = Line::default();
            event.record(&mut line);
            self.0.lock().unwrap().push(line.0);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn runs_the_settle_script_in_the_threads_own_worktree() {
    let warnings = Warnings::default();
    // With one subscriber alive, a log call that another test's thread reaches first is off for
    // good.
    let _second = tracing::Dispatch::new(Warnings::default());
    let _logging = tracing::subscriber::set_default(warnings.clone());
    let shared = app_thread("shared-checkout-thread", Some("settled"), None);
    let missing = app_thread(
        "removed-worktree-thread",
        Some("settled"),
        Some("/worktrees/removed"),
    );
    let worktree = app_thread(
        "worktree-thread",
        Some("settled"),
        Some("/worktrees/thread"),
    );
    let scriptless = make_project("scriptless-project", "/workspace/project");
    let missing_scriptless = merged(
        app_thread(
            "removed-worktree-scriptless-thread",
            Some("settled"),
            Some("/worktrees/scriptless"),
        ),
        json!({ "projectId": "scriptless-project" }),
    );
    let teardown = json!({
        "id": "teardown",
        "name": "Teardown",
        "command": "docker compose down",
        "icon": "configure",
        "runOnWorktreeCreate": false,
        "runOnSettle": true,
    });
    let with_script = merged(default_project(), json!({ "scripts": [teardown] }));
    let current = [
        shared.clone(),
        missing.clone(),
        missing_scriptless.clone(),
        worktree.clone(),
    ];
    let harness = Harness::started(Options {
        projects: Some(vec![with_script, scriptless]),
        ..holding(&current, &["/worktrees/thread"])
    })
    .await;
    let world = &harness.world;
    world.publish_event(settled_event(&shared));
    world.publish_event(settled_event(&missing));
    world.publish_event(settled_event(&missing_scriptless));
    world.publish_event(settled_event(&worktree));
    // `trigger: "settle"` is what `SettleScripts::run_for_thread` stands for.
    let run = world.script_runs.take().await;
    assert_eq!(run.thread_id, "worktree-thread");
    assert_eq!(run.worktree_path, "/worktrees/thread");
    // A removed worktree skips a configured settle script; the log is its only trace.
    let warnings = warnings.0.lock().unwrap().clone();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(id_of(&missing)));
    assert!(warnings[0].contains("/worktrees/removed"));
}

#[tokio::test]
async fn skips_the_settle_script_for_a_thread_re_engaged_or_deleted_while_its_shells_close() {
    for state in ["re-engaged", "deleted"] {
        let settled = app_thread("stale-thread", Some("settled"), Some("/worktrees/stale"));
        let marker = app_thread("marker-thread", Some("settled"), Some("/worktrees/marker"));
        let current_threads = Arc::new(Mutex::new(vec![settled.clone(), marker.clone()]));
        let on_close_idle: UnitHook = {
            let current_threads = Arc::clone(&current_threads);
            let changed = stale(&settled, state);
            Arc::new(move || {
                current_threads.lock().unwrap()[0] = changed.clone();
                std::future::ready(()).boxed()
            })
        };
        let harness = Harness::started(Options {
            current_threads,
            existing_worktree_paths: vec!["/worktrees/stale", "/worktrees/marker"],
            on_close_idle: Some(on_close_idle),
            ..Options::default()
        })
        .await;
        let world = &harness.world;
        world.publish_event(settled_event(&settled));
        world.publish_event(settled_event(&marker));
        let run = world.script_runs.take().await;
        assert_eq!(run.thread_id, "marker-thread", "{state}");
    }
}

#[tokio::test]
async fn skips_the_settle_script_for_a_subagent_in_its_parents_worktree() {
    let parent = app_thread(
        "subagent-parent",
        Some("settled"),
        Some("/worktrees/parent"),
    );
    let subagent = |id: &str, worktree_path: &str| {
        merged(
            app_thread(id, Some("settled"), Some(worktree_path)),
            json!({
                "lineage": {
                    "parentThreadId": "subagent-parent",
                    "relationshipToParent": "subagent",
                    "rootThreadId": "subagent-parent",
                },
            }),
        )
    };
    let shared = subagent("subagent-shared", "/worktrees/parent");
    let own = subagent("subagent-own", "/worktrees/own");
    let harness = Harness::started(holding(
        &[parent, shared.clone(), own.clone()],
        &["/worktrees/parent", "/worktrees/own"],
    ))
    .await;
    let world = &harness.world;
    // Events run in order, so the first run belongs to the second event
    // only if the shared-worktree child was skipped. Both still close.
    world.publish_event(settled_event(&shared));
    world.publish_event(settled_event(&own));
    assert_eq!(world.closed_idle.take().await, "subagent-shared");
    assert_eq!(world.closed_idle.take().await, "subagent-own");
    assert_eq!(world.script_runs.take().await.thread_id, "subagent-own");
}

#[tokio::test]
async fn runs_the_settle_script_only_after_the_last_thread_in_a_shared_worktree_settles() {
    let first = app_thread("first", Some("settled"), Some("/worktrees/shared"));
    let second_open = app_thread("second", None, Some("/worktrees/shared"));
    let second_settled = app_thread("second", Some("settled"), Some("/worktrees/shared"));
    let current = Arc::new(Mutex::new(vec![first.clone(), second_open]));
    let harness = Harness::started(Options {
        current_threads: Arc::clone(&current),
        existing_worktree_paths: vec!["/worktrees/shared"],
        ..Options::default()
    })
    .await;
    let world = &harness.world;
    world.publish_event(settled_event(&first));
    assert_eq!(world.closed_idle.take().await, "first");
    settle().await;
    assert!(world.script_runs.poll().is_none());

    current.lock().unwrap()[1] = second_settled.clone();
    world.publish_event(settled_event(&second_settled));
    assert_eq!(world.closed_idle.take().await, "second");
    let run = world.script_runs.take().await;
    assert_eq!(run.thread_id, "second");
    assert_eq!(run.worktree_path, "/worktrees/shared");

    // The script that ran covers the first thread's settlement.
    world.publish_event(settled_event(&first));
    assert_eq!(world.closed_idle.take().await, "first");
    settle().await;
    assert!(world.script_runs.poll().is_none());
}

#[tokio::test]
async fn runs_the_settle_script_once_when_a_settlement_is_re_emitted() {
    let repeated = app_thread(
        "repeated-thread",
        Some("settled"),
        Some("/worktrees/repeated"),
    );
    let marker = app_thread("marker-thread", Some("settled"), Some("/worktrees/marker"));
    let harness = Harness::started(holding(
        &[repeated.clone(), marker.clone()],
        &["/worktrees/repeated", "/worktrees/marker"],
    ))
    .await;
    let world = &harness.world;
    world.publish_event(settled_event(&repeated));
    world.publish_event(settled_event(&repeated));
    world.publish_event(settled_event(&marker));
    assert_eq!(world.script_runs.take().await.thread_id, "repeated-thread");
    assert_eq!(world.script_runs.take().await.thread_id, "marker-thread");
}

#[tokio::test]
async fn retries_the_settle_script_on_a_re_emitted_settlement_after_a_failed_start() {
    let thread = app_thread(
        "failed-start-thread",
        Some("settled"),
        Some("/worktrees/failed-start"),
    );
    let starts = Arc::new(AtomicUsize::new(0));
    let on_script_run: ScriptHook = Arc::new(move |_: SettleScriptInput| {
        let is_first = starts.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            assert!(!is_first, "terminal failed to open");
        }
        .boxed()
    });
    let harness = Harness::started(Options {
        on_script_run: Some(on_script_run),
        ..holding(std::slice::from_ref(&thread), &["/worktrees/failed-start"])
    })
    .await;
    let world = &harness.world;
    world.publish_event(settled_event(&thread));
    world.publish_event(settled_event(&thread));
    for _ in 0..2 {
        assert_eq!(
            world.script_runs.take().await.thread_id,
            "failed-start-thread"
        );
    }
}

#[tokio::test]
async fn logs_a_panic_that_ends_the_event_stream() {
    let warnings = Warnings::default();
    let _second = tracing::Dispatch::new(Warnings::default());
    let _logging = tracing::subscriber::set_default(warnings.clone());
    let harness = Harness::started(Options::default()).await;
    let world = &harness.world;
    // The fixture panics on an event without an id.
    world.publish_event(json!({ "type": "run.updated", "threadId": "any" }));
    settle().await;
    let warnings = warnings.0.lock().unwrap().clone();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("Thread settlement event stream failed"));
}
