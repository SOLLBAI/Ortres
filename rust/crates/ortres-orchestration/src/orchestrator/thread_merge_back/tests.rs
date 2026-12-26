#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::prelude::*;
use crate::orchestrator::thread_fork::tests::{
    fork, ran, refusal, side_chat, world_with_a_finished_run,
};
use crate::orchestrator::world::{World, create, message, on, queue};

/// `target` takes over what the last stable run of its fork `source` found.
pub(crate) fn merge_back(source: &str, target: &str, command_id: &str) -> Value {
    json!({
        "type": "thread.merge_back",
        "createdBy": "user",
        "creationSource": "web",
        "commandId": command_id,
        "sourceThreadId": source,
        "targetThreadId": target,
        "sourcePoint": {"type": "latest_stable"},
    })
}

/// `(sourceThreadId, status)` of every merge into `thread`.
async fn merges(world: &World, thread: &str) -> Vec<(String, String)> {
    let projection = world.projection(thread).await;
    let transfers = list(&projection, "contextTransfers").iter();
    transfers
        .filter(|transfer| transfer["type"] == "merge_back" && transfer["targetThreadId"] == thread)
        .map(|transfer| {
            let field = |field: &str| required(transfer, field).to_owned();
            (field("sourceThreadId"), field("status"))
        })
        .collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    let expected = expected.iter();
    expected
        .map(|(source, status)| ((*source).to_owned(), (*status).to_owned()))
        .collect()
}

/// `status` of a run changes without anything else, as no command of its own would leave it.
async fn becomes(world: &World, thread: &str, ordinal: i64, status: &str) {
    let run = world.run(thread, ordinal).await;
    let updated = json!({
        "type": "run.updated",
        "threadId": thread,
        "runId": run["id"],
        "payload": spread(&run, json!({"status": status})),
    });
    world.write(vec![updated]).await;
}

#[tokio::test]
async fn refuses_busy_merge_back_targets_without_blocking_the_queue() {
    let busy =
        "Finish or stop the target thread's active work and clear its queue before merging back.";
    let world = world_with_a_finished_run().await;
    world.dispatch(&fork("a", "b", json!({}))).await.unwrap();
    ran(&world, "b", 1, "Fork work", "completed").await;
    // A provider may still wait in the run that is merged back.
    becomes(&world, "b", 1, "waiting").await;
    let source = world.projection("b").await;
    let point = json!({"type": "run", "runId": source["runs"][0]["id"]});
    let merge = |id: &str| {
        let fields = json!({"creationSource": "mobile", "sourcePoint": point});
        spread(&merge_back("b", "a", id), fields)
    };

    let work = message("a", "work", json!({"text": "Keep working in the parent."}));
    world.dispatch(&work).await.unwrap();
    world.attached("a", 2, json!({})).await;
    world.running("a", 2).await;
    let before = world.projection("a").await;
    for status in ["preparing", "starting", "waiting", "queued", "running"] {
        becomes(&world, "a", 2, status).await;
        let refused = refusal(&world, &merge(&format!("refused:{status}"))).await;
        assert_eq!(refused, busy, "{status}");
        let after = world.projection("a").await;
        assert_eq!(after["contextTransfers"], before["contextTransfers"]);
        assert_eq!(after["runs"][1]["status"], status);
    }
    let later = queue("a", "later", json!({}));
    world.dispatch(&later).await.unwrap();
    let queued = world.run("a", 3).await;
    assert_eq!(queued["status"], "queued");
    let cancel = on("a", "queued-run.cancel", json!({"runId": queued["id"]}));
    world.dispatch(&cancel).await.unwrap();
    world.ended("a", 2, "completed").await;

    let result = world.dispatch(&merge("merge")).await.unwrap();
    assert_eq!(World::event_types(&result), ["context-transfer.created"]);
    let merged = world.projection("a").await;
    let mut transfers = list(&merged, "contextTransfers").iter();
    let transfer = transfers
        .find(|transfer| transfer["type"] == "merge_back")
        .unwrap();
    assert_eq!(transfer["status"], "pending");
    assert_eq!(transfer["sourceThreadId"], "b");
    assert_eq!(transfer["targetThreadId"], "a");
    assert_eq!(transfer["targetProviderInstanceId"], "codex");
    let point = &transfer["sourcePoint"];
    assert_eq!(point["runId"], source["runs"][0]["id"]);
    assert_eq!(
        point["providerThreadRef"],
        source["providerThreads"][0]["nativeThreadRef"]
    );
    assert_eq!(
        transfer["basePoint"],
        source["contextTransfers"][0]["sourcePoint"]
    );
    assert_eq!(
        transfer["basePoint"]["runId"],
        world.run("a", 1).await["id"]
    );
    assert!(transfer["error"].is_null());
}

/// The parts of the TypeScript case about `thread.merge_back`; the messages are in
/// `message::handoff`.
#[tokio::test]
async fn merge_back_rejects_a_second_forks_context_until_the_first_is_consumed() {
    let world = world_with_a_finished_run().await;
    for id in ["first", "second"] {
        world.dispatch(&side_chat("a", id)).await.unwrap();
        ran(&world, id, 1, id, "completed").await;
    }
    let merge = async |source: &str, target: &str, id: &str| {
        let command = merge_back(source, target, id);
        world.dispatch(&command).await.unwrap()
    };
    merge("first", "a", "merge:1").await;
    assert_eq!(
        refusal(&world, &merge_back("second", "a", "merge:2")).await,
        "Thread a already has pending context from another side chat or fork. Send a message there first."
    );
    let again = merge("first", "a", "merge:3").await;
    assert_eq!(
        World::event_types(&again),
        ["context-transfer.updated", "context-transfer.created"]
    );
    // That pending merge-back targets the parent, so it does not block one into `first`.
    let nested = fork("first", "nested", json!({}));
    world.dispatch(&nested).await.unwrap();
    ran(&world, "nested", 1, "nested", "completed").await;
    merge("nested", "first", "merge:4").await;
    let expected = pairs(&[("first", "superseded"), ("first", "pending")]);
    assert_eq!(merges(&world, "a").await, expected);
    assert_eq!(
        merges(&world, "first").await,
        pairs(&[("nested", "pending")])
    );
    let parent = world.projection("a").await;
    let transfers = list(&parent, "contextTransfers").iter();
    let merges_into_parent: Vec<&Value> = transfers
        .filter(|transfer| transfer["targetThreadId"] == "a")
        .collect();
    let [superseded, pending] = merges_into_parent[..] else {
        panic!("two merges: {merges_into_parent:?}");
    };
    let error = format!(
        "Superseded by merge-back transfer {}.",
        required(pending, "id")
    );
    assert_eq!(superseded["error"], error);

    // Archiving or deleting a parent cascades only to side chats, so the full fork can still merge
    // back.
    for (index, kind) in ["thread.archive", "thread.delete"].into_iter().enumerate() {
        world.dispatch(&on("first", kind, json!({}))).await.unwrap();
        assert!(world.thread("nested").await["deletedAt"].is_null());
        let into = merge_back("nested", "first", &format!("into:{index}"));
        assert_eq!(
            refusal(&world, &into).await,
            "Thread first is archived or deleted.",
            "{kind}"
        );
    }
}

#[tokio::test]
async fn merges_only_a_finished_run_of_a_fork_into_the_thread_it_came_from() {
    let world = world_with_a_finished_run().await;
    world.dispatch(&create("other", json!({}))).await.unwrap();
    world.dispatch(&fork("a", "b", json!({}))).await.unwrap();
    let merge = |target: &str| merge_back("b", target, "merge");
    assert_eq!(
        refusal(&world, &merge("other")).await,
        "Thread b is not a fork of other."
    );
    assert_eq!(
        refusal(&world, &merge("a")).await,
        "No stable source run was found for merge-back source latest_stable."
    );
    ran(&world, "b", 1, "Fork work", "failed").await;
    let run_id = world.run("b", 1).await["id"].take();
    let failed = json!({"sourcePoint": {"type": "run", "runId": run_id}});
    let cause = refusal(&world, &spread(&merge("a"), failed)).await;
    assert_eq!(
        cause,
        format!(
            "Merge-back source run {} is failed; only provider-finished runs are supported.",
            run_id.as_str().unwrap()
        )
    );
    assert!(merges(&world, "a").await.is_empty());

    ran(&world, "b", 2, "Fork work", "completed").await;
    world.dispatch(&merge("a")).await.unwrap();
    assert_eq!(merges(&world, "a").await, pairs(&[("b", "pending")]));
    let delete = on("b", "thread.delete", json!({}));
    world.dispatch(&delete).await.unwrap();
    let deleted = merge_back("b", "a", "deleted");
    assert_eq!(refusal(&world, &deleted).await, "Thread b was deleted.");
}
