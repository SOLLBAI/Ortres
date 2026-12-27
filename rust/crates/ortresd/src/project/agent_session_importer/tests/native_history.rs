use std::future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::FutureExt;
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2;
use ortres_orchestration::thread_command_executor;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ThreadSnapshot;
use ortres_store::thread_records::ProjectionRecordField;
use ortres_store::timeline_page::{
    TimelinePageOptions, TimelinePageRead, TimelineView, get_timeline_page,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::super::native_history::NativeHistoryError;
use super::fakes::{Adapters, Gate, Session, Snapshots};
use super::fixture::*;
use crate::project::project_service::test_fixture::Fixture;

fn replayed(thread_id: &str, id: &str, role: &str, text: &str) -> Value {
    json!({
        "createdBy": if role == "user" { "user" } else { "agent" },
        "creationSource": "provider",
        "id": format!("replayed:{id}"),
        "threadId": thread_id,
        "runId": null,
        "nodeId": null,
        "role": role,
        "text": text,
        "attachments": [],
        "streaming": false,
        "createdAt": TIMESTAMP,
        "updatedAt": TIMESTAMP,
    })
}

fn snapshot(provider_thread: Value, messages: Vec<Value>) -> ProviderAdapterV2ThreadSnapshot {
    ProviderAdapterV2ThreadSnapshot {
        provider_thread,
        messages,
        reasoning_message_ids: None,
        runtime_requests: Vec::new(),
        provider_payload: None,
    }
}

fn importer_with(fixture: &Fixture, adapters: &Arc<Adapters>) -> Import {
    Import::new(
        fixture,
        Parts {
            registry: Arc::clone(adapters) as Arc<dyn ProviderAdapterRegistryV2>,
            ..Parts::new(Vec::new())
        },
    )
}

async fn history_origin(fixture: &Fixture, thread_id: &str) -> Value {
    records(fixture, thread_id, &[]).await.thread["historyOrigin"].clone()
}

/// Each timeline item's type, run id and text.
async fn timeline(fixture: &Fixture, thread_id: &str, view: TimelineView) -> Vec<[Value; 3]> {
    let options = TimelinePageOptions {
        view: Some(view),
        limit: 10.0,
        ..Default::default()
    };
    let read = fixture
        .deps
        .sql
        .run(|connection| get_timeline_page(connection, thread_id, &options))
        .await
        .unwrap();
    let TimelinePageRead::Page(page) = read else {
        panic!("{read:?}")
    };
    (page.items.iter())
        .map(|row| ["type", "runId", "text"].map(|key| row["item"][key].clone()))
        .collect()
}

#[tokio::test]
async fn copies_native_session_history_into_the_imported_thread_once_retrying_a_failed_read() {
    let fixture = Fixture::new();
    let source = candidate(CODEX, "native-history", "codex");
    let thread_id = seed_owner(&fixture, &source, Lifecycle::Active).await;
    let opened = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(AtomicBool::new(false));
    let fail_read = Arc::new(AtomicBool::new(true));
    let adapters = Adapters::new({
        let opened = Arc::clone(&opened);
        let closed = Arc::clone(&closed);
        let fail_read = Arc::clone(&fail_read);
        let thread_id = thread_id.clone();
        move |input| {
            opened
                .lock()
                .unwrap()
                .push(serde_json::to_value(&input).unwrap());
            let fail_read = Arc::clone(&fail_read);
            let thread_id = thread_id.clone();
            let session: Session = Arc::new(Snapshots {
                closed: Arc::clone(&closed),
                read: Box::new(move |provider_thread| {
                    let answer = if fail_read.load(Ordering::SeqCst) {
                        Err(ProviderAdapterV2Error::ReadThreadSnapshot {
                            driver: provider_thread["driver"].as_str().unwrap().to_owned(),
                            provider_thread_id: provider_thread["id"].as_str().unwrap().to_owned(),
                            cause: None,
                        })
                    } else {
                        let id = "Check the build log";
                        let messages = vec![
                            replayed(&thread_id, "Fix the build", "user", "Fix the build"),
                            replayed(&thread_id, id, "assistant", id),
                            replayed(&thread_id, "Fixed it", "assistant", "Fixed it"),
                            replayed(&thread_id, " ", "assistant", " "),
                        ];
                        Ok(ProviderAdapterV2ThreadSnapshot {
                            reasoning_message_ids: Some(vec![format!("replayed:{id}")]),
                            ..snapshot(provider_thread, messages)
                        })
                    };
                    Box::pin(future::ready(answer))
                }),
            });
            Box::pin(future::ready(Ok(session)))
        }
    });
    let importer = importer_with(&fixture, &adapters);
    let import_history = || importer.importer.import_native_history(&thread_id, ROOT);

    let error = import_history().await.unwrap_err();
    let NativeHistoryError::Adapter(cause) = &error else {
        panic!("{error:?}")
    };
    assert!(
        matches!(**cause, ProviderAdapterV2Error::ReadThreadSnapshot { .. }),
        "{cause:?}"
    );
    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(history_origin(&fixture, &thread_id).await, Value::Null);

    fail_read.store(false, Ordering::SeqCst);
    assert_eq!(import_history().await.unwrap(), 3);
    assert_eq!(*adapters.resolved.lock().unwrap(), [CODEX.0, CODEX.0]);
    let second = opened.lock().unwrap()[1].clone();
    assert_eq!(second["threadId"], json!(thread_id));
    assert_eq!(
        second["initialNativeThreadId"],
        json!(source.source.provider_session_id)
    );
    assert_eq!(second["runtimePolicy"]["cwd"], json!(ROOT));
    // Forks keep run-less history only for this origin.
    assert_eq!(
        history_origin(&fixture, &thread_id).await,
        json!("v1_import")
    );
    assert_eq!(import_history().await.unwrap(), 0);
    assert_eq!(opened.lock().unwrap().len(), 2);
    let item = |kind: &str, text: &str| [json!(kind), Value::Null, json!(text)];
    assert_eq!(
        timeline(&fixture, &thread_id, TimelineView::Activity).await,
        [
            item("user_message", "Fix the build"),
            item("reasoning", "Check the build log"),
            item("assistant_message", "Fixed it"),
        ]
    );
}

/// Records that the open was abandoned.
struct Abandoned(Arc<AtomicBool>);

impl Drop for Abandoned {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn releases_the_acp_import_lock_when_a_native_session_never_answers() {
    let fixture = Fixture::new();
    let coordinator = server_acp_registry_runtime_coordinator::layer();
    let source = candidate(CODEX, "native-history-hang", "codex");
    let thread_id = seed_owner(&fixture, &source, Lifecycle::Active).await;
    let opened = Arc::new(Notify::new());
    let closed = Arc::new(AtomicBool::new(false));
    // An agent that only resumes sessions and never answers its first session/resume.
    let adapters = Adapters::new({
        let opened = Arc::clone(&opened);
        let closed = Arc::clone(&closed);
        let thread_id = thread_id.clone();
        move |_| {
            if !closed.load(Ordering::SeqCst) {
                let opened = Arc::clone(&opened);
                let abandoned = Abandoned(Arc::clone(&closed));
                return async move {
                    let _abandoned = abandoned;
                    opened.notify_one();
                    future::pending().await
                }
                .boxed();
            }
            let thread_id = thread_id.clone();
            let session: Session = Arc::new(Snapshots {
                closed: Arc::clone(&closed),
                read: Box::new(move |provider_thread| {
                    let message = replayed(&thread_id, "hang", "user", "Fix the build");
                    let answer = snapshot(provider_thread, vec![message]);
                    Box::pin(future::ready(Ok(answer)))
                }),
            });
            Box::pin(future::ready(Ok(session)))
        }
    });
    let importer = importer_with(&fixture, &adapters).importer;
    let import_history = || {
        let coordinator = coordinator.clone();
        let importer = Arc::clone(&importer);
        let thread_id = thread_id.clone();
        async move {
            coordinator
                .with_session_mutation(move || async move {
                    importer.import_native_history(&thread_id, ROOT).await
                })
                .await
        }
    };

    let importing = tokio::spawn(import_history());
    opened.notified().await;
    // Any other ACP import or delete waits for the same lock.
    let next = tokio::spawn({
        let coordinator = coordinator.clone();
        async move {
            coordinator
                .with_session_mutation(|| async { Ok::<_, ()>("next") })
                .await
        }
    });

    let error = importing.await.unwrap().unwrap_err();
    assert!(matches!(error, NativeHistoryError::Timeout), "{error:?}");
    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(next.await.unwrap(), Ok("next"));
    assert_eq!(history_origin(&fixture, &thread_id).await, Value::Null);
    assert_eq!(import_history().await.unwrap(), 1);
    assert_eq!(
        history_origin(&fixture, &thread_id).await,
        json!("v1_import")
    );
}

/// Runs a thread command that read the thread before the history load ended and writes once the
/// importer is about to commit, as an unserialized write would.
async fn import_during_command(
    fixture: &Fixture,
    name: &str,
    command: fn(&Value) -> Value,
) -> (usize, String) {
    let source = candidate(CODEX, name, "codex");
    let thread_id = seed_owner(fixture, &source, Lifecycle::Active).await;
    let lock = Arc::new(thread_command_executor::layer());
    let loaded = Arc::new(Notify::new());
    let gate = Gate::new();
    let adapters = Adapters::new({
        let loaded = Arc::clone(&loaded);
        let thread_id = thread_id.clone();
        let name = name.to_owned();
        move |_| {
            let loaded = Arc::clone(&loaded);
            let thread_id = thread_id.clone();
            let name = name.clone();
            let session: Session = Arc::new(Snapshots {
                closed: Arc::default(),
                read: Box::new(move |provider_thread| {
                    let loaded = Arc::clone(&loaded);
                    let message = replayed(&thread_id, &name, "user", "Fix the build");
                    Box::pin(async move {
                        loaded.notified().await;
                        Ok(snapshot(provider_thread, vec![message]))
                    })
                }),
            });
            Box::pin(future::ready(Ok(session)))
        }
    });
    let importer = Import::new(
        fixture,
        Parts {
            gate: Some(Arc::clone(&gate)),
            registry: adapters,
            thread_commands: Arc::clone(&lock),
            ..Parts::new(Vec::new())
        },
    );
    let commanding = lock.with_lock(thread_id.clone(), async {
        let thread = records(fixture, &thread_id, &[]).await.thread;
        loaded.notify_one();
        // An importer that holds no lock reaches the sink; one that waits for this lock never does.
        tokio::select! {
            () = gate.entered.notified() => {}
            () = async {
                for _ in 0..50 {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        write(fixture, vec![command(&thread)]).await;
        gate.open();
    });
    let importing = importer.importer.import_native_history(&thread_id, ROOT);
    let (imported, ()) = tokio::join!(importing, commanding);
    (imported.unwrap(), thread_id)
}

#[tokio::test]
async fn keeps_a_thread_edit_made_while_the_native_history_loads() {
    let fixture = Fixture::new();
    let (imported, thread_id) = import_during_command(&fixture, "renamed-during-load", |thread| {
        let thread_id = thread["id"].as_str().unwrap();
        let mut renamed = thread.clone();
        renamed["title"] = json!("Renamed");
        event(thread_id, "renamed", "thread.metadata-updated", renamed)
    })
    .await;
    assert_eq!(imported, 1);
    let thread = records(&fixture, &thread_id, &[]).await.thread;
    assert_eq!(thread["title"], json!("Renamed"));
    assert_eq!(thread["historyOrigin"], json!("v1_import"));
    let items = timeline(&fixture, &thread_id, TimelineView::Messages).await;
    assert_eq!(items.len(), 1);
}

#[tokio::test]
async fn skips_the_native_history_when_a_run_starts_while_it_loads() {
    let fixture = Fixture::new();
    let (imported, thread_id) = import_during_command(&fixture, "run-during-load", |thread| {
        let thread_id = thread["id"].as_str().unwrap();
        let run = json!({
            "id": format!("{thread_id}:run"),
            "threadId": thread_id,
            "ordinal": 1,
            "providerInstanceId": thread["providerInstanceId"],
            "modelSelection": thread["modelSelection"],
            "providerThreadId": null,
            "userMessageId": format!("{thread_id}:prompt"),
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": "queued",
            "requestedAt": TIMESTAMP,
            "startedAt": null,
            "completedAt": null,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        event(thread_id, "run", "run.updated", run)
    })
    .await;
    assert_eq!(imported, 0);
    let stored = records(&fixture, &thread_id, &[ProjectionRecordField::Runs]).await;
    assert_eq!(stored.runs.len(), 1);
    assert_eq!(stored.thread["historyOrigin"], Value::Null);
    let items = timeline(&fixture, &thread_id, TimelineView::Messages).await;
    assert_eq!(items, Vec::<[Value; 3]>::new());
}
