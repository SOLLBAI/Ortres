#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;

use crate::orchestrator::prelude::*;
use crate::orchestrator::service;
use crate::orchestrator::world::services::{WorldAdapters, provider};
use crate::orchestrator::world::{World, claude, codex, create, message};
use crate::provider_adapter_registry::{
    ProviderAdapterMetadata, ProviderAdapterRegistryV2, ProviderAdapterRegistryV2Error,
};

/// Sends `prompt` in `thread` as run `ordinal`, which ends with `status`.
async fn ran(world: &World, thread: &str, ordinal: i64, prompt: &str, status: &str) {
    let id = format!("{thread}-{ordinal}");
    let sent = message(thread, &id, json!({"text": prompt}));
    world.dispatch(&sent).await.unwrap();
    world.attached(thread, ordinal, json!({})).await;
    world.running(thread, ordinal).await;
    let ends_as = if status == "rolled_back" {
        "completed"
    } else {
        status
    };
    let run = world.ended(thread, ordinal, ends_as).await;
    if status == "rolled_back" {
        let event = json!({
            "type": "run.updated",
            "threadId": thread,
            "runId": run["id"],
            "payload": spread(&run, json!({"status": status})),
        });
        world.write(vec![event]).await;
    }
}

/// What `thread.fork` stores: `target` continues `source` after run `at`. Without a run it is a
/// side chat that was opened during the first turn.
async fn fork(world: &World, source: &str, target: &str, at: Option<i64>, side_chat: bool) {
    let thread = world.thread(source).await;
    let now = world.iso();
    let mut lineage = json!({
        "parentThreadId": source,
        "relationshipToParent": "fork",
        "rootThreadId": source,
    });
    if side_chat {
        lineage["sideChat"] = json!(true);
    }
    let mut source_point = json!({"threadId": source});
    let mut forked_from = Value::Null;
    if let Some(ordinal) = at {
        let run_id = world.run(source, ordinal).await["id"].take();
        source_point["runId"] = run_id.clone();
        forked_from = json!({"type": "run", "threadId": source, "runId": run_id});
    }
    let forked = json!({
        "id": target,
        "title": format!("Thread {target}"),
        "activeProviderThreadId": null,
        "lineage": lineage,
        "forkedFrom": forked_from,
        "createdAt": now,
        "updatedAt": now,
    });
    let transfer = json!({
        "id": format!("fork:{target}"),
        "type": "fork",
        "sourceThreadId": source,
        "targetThreadId": target,
        "sourcePoint": source_point,
        "basePoint": null,
        "sourceProviderInstanceId": thread["providerInstanceId"],
        "targetProviderInstanceId": null,
        "targetRunId": null,
        "status": "pending",
        "resolution": null,
        "createdBy": "user",
        "error": null,
        "createdAt": now,
        "updatedAt": now,
        "consumedAt": null,
    });
    let events = [
        ("thread.created", spread(&thread, forked)),
        ("context-transfer.created", transfer),
    ];
    let events = events.map(
        |(event_type, payload)| json!({"type": event_type, "threadId": target, "payload": payload}),
    );
    world.write(events.into()).await;
}

/// What `thread.merge_back` stores for the first run of `source`.
async fn merge_back(world: &World, id: &str, source: &str, target: &str) {
    let now = world.iso();
    let point = async |thread: &str| {
        let run_id = world.run(thread, 1).await["id"].take();
        json!({"threadId": thread, "runId": run_id})
    };
    let transfer = json!({
        "id": id,
        "type": "merge_back",
        "sourceThreadId": source,
        "targetThreadId": target,
        "sourcePoint": point(source).await,
        "basePoint": point(target).await,
        "sourceProviderInstanceId": "codex",
        "targetProviderInstanceId": "codex",
        "targetRunId": null,
        "status": "pending",
        "resolution": null,
        "createdBy": "user",
        "error": null,
        "createdAt": now,
        "updatedAt": now,
        "consumedAt": null,
    });
    let created =
        json!({"type": "context-transfer.created", "threadId": target, "payload": transfer});
    world.write(vec![created]).await;
}

/// Everything a handoff tells the provider.
fn told(handoff: &Value) -> String {
    let history = list(&handoff["history"], "messages").iter();
    let history = history.map(|message| required(message, "text"));
    let parts = std::iter::once(required(handoff, "summaryText")).chain(history);
    parts.collect::<Vec<_>>().join("\n")
}

fn provider_thread_of<'a>(projection: &'a Value, run: &Value) -> &'a Value {
    let provider_threads = list(projection, "providerThreads");
    find(provider_threads, text(run, "providerThreadId")).unwrap()
}

/// The TypeScript case, whose forks are stored here.
#[tokio::test]
async fn bounds_context_when_continuing_a_fork_of_a_run() {
    for (selection, status) in [(codex(), "interrupted"), (claude(), "failed")] {
        let world = World::new().await;
        let on = json!({"modelSelection": selection});
        world.dispatch(&create("g", on)).await.unwrap();
        ran(&world, "g", 1, "ROLLED_BACK_MARKER", "rolled_back").await;
        ran(&world, "g", 2, "GRANDPARENT_MARKER", "completed").await;
        fork(&world, "g", "a", Some(2), false).await;
        ran(&world, "a", 1, "SOURCE_ROLLED_BACK_MARKER", "rolled_back").await;
        ran(&world, "a", 2, "INCLUDED_SOURCE_MARKER", status).await;
        ran(&world, "a", 3, "EXCLUDED_LATER_MARKER", "completed").await;
        fork(&world, "a", "b", Some(2), false).await;
        let sent = message("b", "continue", json!({}));
        world.dispatch(&sent).await.unwrap();

        let target = world.projection("b").await;
        let [handoff] = list(&target, "contextHandoffs") else {
            panic!("{status}: one handoff");
        };
        let transfer = &target["contextTransfers"][0];
        assert_eq!(
            transfer["resolution"],
            json!({"strategy": "portable_context", "contextHandoffId": handoff["id"]})
        );
        assert_eq!(transfer["status"], "consumed");
        let told = told(handoff);
        for included in ["GRANDPARENT_MARKER", "INCLUDED_SOURCE_MARKER"] {
            assert!(told.contains(included), "{status}: {told}");
        }
        for excluded in ["ROLLED_BACK_MARKER", "EXCLUDED_LATER_MARKER"] {
            assert!(!told.contains(excluded), "{status}: {told}");
        }
        assert!(target["providerThreads"][0]["forkedFrom"].is_null());
        assert_eq!(target["runs"][0]["contextHandoffId"], handoff["id"]);
        let mut items = list(&target, "turnItems").iter();
        let divider = items.find(|item| item["type"] == "handoff").unwrap();
        assert_eq!(divider["title"], "Fork context");
        assert_eq!(divider["contextHandoffId"], handoff["id"]);
        assert_eq!(divider["fromModelSelections"], json!([selection]));
    }
}

/// The start of the TypeScript case `native_fork`, whose provider then refuses to open a session.
#[tokio::test]
async fn a_native_forks_first_compact_is_not_rejected() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    ran(&world, "a", 1, "Work", "completed").await;
    fork(&world, "a", "b", Some(1), false).await;
    let compact = message("b", "compact", json!({"text": "/compact"}));
    world.dispatch(&compact).await.unwrap();
    let forked = world.projection("b").await;
    assert_eq!(forked["contextHandoffs"], json!([]));
    assert_eq!(
        forked["providerThreads"][0]["forkedFrom"],
        json!({
            "providerThreadId": world.run("a", 1).await["providerThreadId"],
            "providerTurnId": "turn:a:1",
        })
    );
    // It is done once the provider has forked its thread.
    let transfer = &forked["contextTransfers"][0];
    assert_eq!(transfer["status"], "pending");
    assert_eq!(transfer["targetRunId"], forked["runs"][0]["id"]);
    assert!(forked["runs"][0]["contextHandoffId"].is_null());
}

#[tokio::test]
async fn a_fresh_send_in_a_fork_that_has_not_run_yet_starts_without_the_forks_context() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    ran(&world, "a", 1, "Work", "completed").await;
    fork(&world, "a", "b", Some(1), false).await;
    let fresh =
        |id: &str, fields: Value| message("b", id, spread(&json!({"freshContext": true}), fields));
    let scheduled = fresh("scheduled", json!({"scheduledTaskId": "task"}));
    let refused = world.refused(&scheduled).await;
    let cause = refused.cause().unwrap().to_string();
    assert!(cause.contains("still being applied"), "{cause}");
    world.dispatch(&fresh("send", json!({}))).await.unwrap();
    let forked = world.projection("b").await;
    assert_eq!(forked["runs"][0]["freshContext"], true);
    let transfers = list(&forked, "contextTransfers").iter();
    let statuses: Vec<&Value> = transfers.map(|transfer| &transfer["status"]).collect();
    assert_eq!(statuses, ["superseded"]);
}

/// Stores a prompt of `thread` that was imported from an older version.
async fn import_history(world: &World, thread: &str, prompt: &str) {
    let now = world.iso();
    let imported = spread(
        &world.thread(thread).await,
        json!({"historyOrigin": "v1_import"}),
    );
    let item = json!({
        "id": format!("{thread}:imported"),
        "threadId": thread,
        "runId": null,
        "nodeId": null,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 1,
        "status": "completed",
        "title": null,
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
        "type": "user_message",
        "createdBy": "user",
        "creationSource": "web",
        "inputIntent": "turn_start",
        "messageId": format!("{thread}:imported"),
        "text": prompt,
        "attachments": [],
    });
    let events = [
        ("thread.metadata-updated", imported),
        ("turn-item.updated", item),
    ];
    let events = events.map(
        |(event_type, payload)| json!({"type": event_type, "threadId": thread, "payload": payload}),
    );
    world.write(events.into()).await;
}

/// The part of the TypeScript case about the first message.
#[tokio::test]
async fn a_side_chat_opened_during_the_parents_first_turn_starts_from_a_digest() {
    let world = World::new().await;
    world.dispatch(&create("g", json!({}))).await.unwrap();
    ran(&world, "g", 1, "GRANDPARENT_MARKER", "completed").await;
    fork(&world, "g", "a", Some(1), false).await;
    ran(&world, "a", 1, "PARENT_ROLLED_BACK_MARKER", "rolled_back").await;
    let running = message("a", "a-2", json!({"text": "PARENT_RUNNING_MARKER"}));
    world.dispatch(&running).await.unwrap();
    world.running("a", 2).await;
    let queued = json!({
        "text": "PARENT_QUEUED_MARKER",
        "dispatchMode": {"type": "queue_after_active"},
    });
    world.dispatch(&message("a", "a-3", queued)).await.unwrap();
    import_history(&world, "a", "PARENT_IMPORTED_MARKER").await;
    fork(&world, "a", "side", None, true).await;

    let question = json!({"text": "What is the main thread doing?"});
    world
        .dispatch(&message("side", "ask", question))
        .await
        .unwrap();
    let started = world.projection("side").await;
    let [handoff] = list(&started, "contextHandoffs") else {
        panic!("one handoff");
    };
    assert_eq!(
        started["contextTransfers"][0]["resolution"],
        json!({"strategy": "portable_context", "contextHandoffId": handoff["id"]})
    );
    let summary = required(handoff, "summaryText");
    assert!(summary.contains("You are in a side chat beside the main thread."));
    let place = |marker: &str| summary.find(&format!("- User: {marker}"));
    // Inherited rows come first, so the cap truncates them first.
    let inherited = place("GRANDPARENT_MARKER").unwrap();
    assert!(place("PARENT_IMPORTED_MARKER").unwrap() > inherited);
    assert!(place("PARENT_RUNNING_MARKER").is_some());
    assert!(!summary.contains("PARENT_ROLLED_BACK_MARKER"));
    assert!(!summary.contains("PARENT_QUEUED_MARKER"));
    assert!(summary.contains("t3_thread_read on thread a"));
    assert_eq!(
        started["messages"][0]["text"],
        "What is the main thread doing?"
    );
    // The divider "Context from" already marks the copied context.
    let mut items = list(&started, "turnItems").iter();
    assert!(!items.any(|item| item["type"] == "handoff"));
    assert!(started["runs"][0]["contextHandoffId"].is_null());
}

/// The parts of the TypeScript case that send a message.
#[tokio::test]
async fn merge_back_rejects_a_second_forks_context_until_the_first_is_consumed() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    ran(&world, "a", 1, "Parent work", "completed").await;
    fork(&world, "a", "b", Some(1), true).await;
    ran(&world, "b", 1, "FORK_MARKER", "completed").await;
    merge_back(&world, "merge:1", "b", "a").await;
    let fresh = message("a", "fresh", json!({"freshContext": true}));
    let refused = world.refused(&fresh).await;
    let cause = refused.cause().unwrap().to_string();
    let expected = "Send a message without /clear to apply the merged context first.";
    assert!(cause.contains(expected), "{cause}");

    merge_back(&world, "merge:2", "b", "a").await;
    let sent = message("a", "2", json!({}));
    let result = world.dispatch(&sent).await.unwrap();
    let parent = world.projection("a").await;
    let [handoff] = list(&parent, "contextHandoffs") else {
        panic!("one handoff");
    };
    let told = told(handoff);
    assert!(told.contains("FORK_MARKER"), "{told}");
    assert!(!told.contains("Parent work"), "{told}");
    let transfer = |id: &str| find(list(&parent, "contextTransfers"), Some(id)).unwrap();
    let superseded = transfer("merge:1");
    assert_eq!(superseded["status"], "superseded");
    assert_eq!(
        superseded["error"],
        "Superseded by merge-back transfer merge:2."
    );
    let consumed = transfer("merge:2");
    assert_eq!(consumed["status"], "consumed");
    assert_eq!(
        consumed["resolution"],
        json!({"strategy": "fork_delta_context", "contextHandoffId": handoff["id"]})
    );
    let run = world.run("a", 2).await;
    assert_eq!(run["contextHandoffId"], handoff["id"]);
    assert_eq!(consumed["targetRunId"], run["id"]);
    // The provider thread goes on, so only the run gets the context.
    let provider_thread = provider_thread_of(&parent, &run);
    assert_eq!(provider_thread["handoffIds"], json!([]));
    assert_eq!(
        World::event_types(&result),
        [
            "provider-thread.updated",
            "context-handoff.updated",
            "context-transfer.updated",
            "context-transfer.updated",
            "run.created",
            "run-attempt.created",
            "node.updated",
            "checkpoint-scope.created",
            "turn-item.updated",
            "message.updated",
            "turn-item.updated",
        ]
    );
}

/// Sends run `ordinal` of thread `a` to another model.
async fn switch(world: &World, ordinal: i64, selection: &Value) -> Vec<String> {
    let id = ordinal.to_string();
    let fields = json!({"text": format!("Prompt {id}."), "modelSelection": selection});
    let sent = world.dispatch(&message("a", &id, fields)).await.unwrap();
    World::event_types(&sent)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

async fn completes(world: &World, ordinal: i64) {
    world.attached("a", ordinal, json!({})).await;
    world.running("a", ordinal).await;
    world.ended("a", ordinal, "completed").await;
}

/// The providers of the World, whose accounts of one driver share a home.
struct SharedHome;

impl ProviderAdapterRegistryV2 for SharedHome {
    fn get(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterRegistryV2Error>>
    {
        WorldAdapters.get(instance_id)
    }

    fn list(&self) -> BoxFuture<'static, Vec<String>> {
        WorldAdapters.list()
    }

    fn get_metadata(
        &self,
        instance_id: &str,
    ) -> Option<BoxFuture<'static, Result<ProviderAdapterMetadata, ProviderAdapterRegistryV2Error>>>
    {
        let provider = provider(instance_id)?;
        let driver = required(provider, "driver").to_owned();
        let metadata = ProviderAdapterMetadata {
            continuation_key: format!("{driver}:home:/shared"),
            driver,
            enabled: true,
            capabilities: provider["capabilities"].clone(),
        };
        Some(async move { Ok(metadata) }.boxed())
    }
}

async fn with_shared_home() -> World {
    let mut world = World::new().await;
    let mut services = world.orchestrator.orchestrator.services.clone();
    services.provider_adapters = Arc::new(SharedHome);
    world.orchestrator = service::layer(services).await.unwrap();
    world
}

/// The TypeScript modes `idle` and `separate-home`, up to the start of the turn.
#[tokio::test]
async fn preserves_native_history_only_for_compatible_account_switches() {
    let alternate = json!({"instanceId": "codex_alternate", "model": "gpt-5.4"});
    let world = with_shared_home().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    switch(&world, 1, &codex()).await;
    completes(&world, 1).await;
    let first = world.projection("a").await;
    let original = provider_thread_of(&first, &first["runs"][0]);

    let events = switch(&world, 2, &alternate).await;
    let second = world.projection("a").await;
    let resumed = provider_thread_of(&second, &second["runs"][1]);
    assert_eq!(resumed["id"], original["id"]);
    assert_eq!(resumed["nativeThreadRef"], original["nativeThreadRef"]);
    assert_eq!(resumed["providerInstanceId"], "codex_alternate");
    assert_ne!(resumed["providerSessionId"], original["providerSessionId"]);
    assert_eq!(second["contextHandoffs"], json!([]));
    assert_eq!(second["contextTransfers"], json!([]));
    assert!(
        events
            .iter()
            .any(|event| event == "provider-session.detached")
    );
    let effects = world.effects("send:2").await;
    let started = effects.iter().filter(|effect| {
        matches!(
            effect.request,
            OrchestrationEffectRequestV2::ProviderTurnStart { .. }
        )
    });
    assert_eq!(started.count(), 1);

    completes(&world, 2).await;
    switch(&world, 3, &codex()).await;
    let third = world.projection("a").await;
    let returned = provider_thread_of(&third, &third["runs"][2]);
    assert_eq!(returned["id"], original["id"]);
    assert_eq!(returned["nativeThreadRef"], original["nativeThreadRef"]);
    assert_eq!(returned["providerInstanceId"], "codex");
    assert_eq!(third["contextHandoffs"], json!([]));

    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    switch(&world, 1, &codex()).await;
    completes(&world, 1).await;
    switch(&world, 2, &alternate).await;
    let second = world.projection("a").await;
    let [first_run, second_run] = list(&second, "runs") else {
        panic!("two runs");
    };
    assert_ne!(
        second_run["providerThreadId"],
        first_run["providerThreadId"]
    );
    assert_eq!(list(&second, "contextHandoffs").len(), 1);
    assert_eq!(list(&second, "contextTransfers").len(), 1);
}

#[tokio::test]
async fn a_provider_that_takes_over_is_told_what_it_has_not_seen() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    switch(&world, 1, &codex()).await;
    completes(&world, 1).await;
    switch(&world, 2, &claude()).await;
    let second = world.projection("a").await;
    let [handoff] = list(&second, "contextHandoffs") else {
        panic!("one handoff");
    };
    assert!(told(handoff).contains("Prompt 1."));
    assert_eq!(handoff["coveredRunOrdinals"], json!({"from": 1, "to": 1}));
    assert_eq!(list(&second, "contextTransfers").len(), 1);
    let (codex_thread, claude_thread) = (
        provider_thread_of(&second, &second["runs"][0]),
        provider_thread_of(&second, &second["runs"][1]),
    );
    assert_ne!(claude_thread["id"], codex_thread["id"]);
    assert_eq!(claude_thread["handoffIds"], json!([handoff["id"]]));
    let handoff_items = |projection: &Value| -> Vec<Value> {
        let items = list(projection, "turnItems").iter();
        let handoffs = items.filter(|item| item["type"] == "handoff");
        handoffs
            .map(|item| item["contextHandoffId"].clone())
            .collect()
    };
    assert_eq!(handoff_items(&second), [handoff["id"].clone()]);

    // Codex goes on in its own thread, and has only missed the second run.
    completes(&world, 2).await;
    switch(&world, 3, &codex()).await;
    let third = world.projection("a").await;
    let run = world.run("a", 3).await;
    assert_eq!(run["providerThreadId"], codex_thread["id"]);
    let handoffs = list(&third, "contextHandoffs");
    let missed = find(handoffs, text(&run, "contextHandoffId")).unwrap();
    assert!(told(missed).contains("Prompt 2."));
    assert!(!told(missed).contains("Prompt 1."));
    assert_eq!(missed["coveredRunOrdinals"], json!({"from": 2, "to": 2}));
}

#[tokio::test]
async fn a_provider_that_takes_over_an_imported_thread_reads_its_history() {
    for status in ["failed", "completed"] {
        let world = World::new().await;
        world.dispatch(&create("a", json!({}))).await.unwrap();
        import_history(&world, "a", "IMPORTED_MARKER").await;
        switch(&world, 1, &codex()).await;
        world.attached("a", 1, json!({})).await;
        world.running("a", 1).await;
        world.ended("a", 1, status).await;
        switch(&world, 2, &claude()).await;

        let second = world.projection("a").await;
        let run = &second["runs"][1];
        let handoffs = list(&second, "contextHandoffs").iter();
        let handoffs: Vec<&Value> = handoffs
            .filter(|handoff| handoff["targetRunId"] == run["id"])
            .collect();
        let switched = find(
            list(&second, "contextHandoffs"),
            text(run, "contextHandoffId"),
        );
        let switched = told(switched.unwrap());
        assert!(switched.contains("Prompt 1."), "{status}: {switched}");
        let recovered: Vec<&&Value> = handoffs
            .iter()
            .filter(|handoff| handoff["id"] != run["contextHandoffId"])
            .collect();
        // A completed run carries the imported history; without one it is handed over by itself.
        if status == "completed" {
            assert!(switched.contains("IMPORTED_MARKER"), "{switched}");
            assert!(recovered.is_empty());
        } else {
            assert!(!switched.contains("IMPORTED_MARKER"), "{switched}");
            let [recovered] = recovered[..] else {
                panic!("one handoff of the import");
            };
            assert!(told(recovered).contains("IMPORTED_MARKER"));
            assert_eq!(
                provider_thread_of(&second, run)["handoffIds"],
                json!([run["contextHandoffId"], recovered["id"]])
            );
        }
    }
}
