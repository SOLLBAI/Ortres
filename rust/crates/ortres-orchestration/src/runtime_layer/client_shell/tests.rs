//! The cases of `ShellStream.test.ts` that need no runtime. The others are in
//! `runtime_layer/tests/client_shell.rs`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::payload_scalars::format_iso_millis;
use pretty_assertions::assert_eq;

use super::*;

const DAY: i64 = 24 * 60 * 60 * 1000;
const NOW: i64 = 100 * DAY;
const OLDER: ShellTrims = ShellTrims {
    omit_idle_subagents: false,
    omit_older_settled: true,
};
const IDLE: ShellTrims = ShellTrims {
    omit_idle_subagents: true,
    omit_older_settled: false,
};

fn with(mut base: Value, fields: Value) -> Value {
    for (key, value) in fields.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

fn child(id: &str, parent: Option<&str>, fields: Value) -> Value {
    let base = json!({
        "id": id,
        "projectId": "project-a",
        "archivedAt": null,
        "lineage": {
            "parentThreadId": parent,
            "relationshipToParent": parent.map(|_| "subagent"),
            "rootThreadId": "root",
        },
        "status": "completed",
        "activityRunStatus": null,
        "pendingRuntimeRequest": null,
        "pendingBackgroundTasks": [],
    });
    with(base, fields)
}

/// Settled this many tenths of a day ago.
fn settled(id: &str, tenths_ago: Option<i64>, fields: Value) -> Value {
    let project = if id.starts_with("b-") {
        "project-b"
    } else {
        "project-a"
    };
    let at = tenths_ago.map(|tenths| format_iso_millis(NOW - tenths * DAY / 10));
    let base = json!({
        "projectId": project,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "settledOverride": at.as_ref().map(|_| "settled"),
        "settledAt": at,
    });
    with(with(child(id, None, json!({})), base), fields)
}

fn side_chat(parent: &str) -> Value {
    json!({ "lineage": {
        "parentThreadId": parent,
        "relationshipToParent": "fork",
        "rootThreadId": parent,
        "sideChat": true,
    } })
}

fn newest() -> Vec<Value> {
    (0..25)
        .map(|at| settled(&format!("new-{at}"), Some(at), json!({})))
        .collect()
}

fn trimmed(trims: ShellTrims, threads: &[Value]) -> (Vec<String>, Option<Value>) {
    let rows: Vec<_> = threads.iter().map(TrimRow::of_shell).collect();
    let facts = trims::facts(&rows);
    let read = trims.thread_ids(&rows, &facts);
    let (kept, older) = trims.trim(threads.to_vec(), &facts, 7, NOW);
    let ids: Vec<_> = (kept.iter())
        .map(|shell| shell["id"].as_str().unwrap().to_owned())
        .collect();
    for id in &ids {
        assert!(read.contains(id), "{id} is kept but would not be read");
    }
    (ids, older)
}

/// What is kept after the 25 newest, and the counts.
fn older(threads: Vec<Value>) -> (Vec<String>, Value) {
    let (ids, older) = trimmed(OLDER, &[newest(), threads].concat());
    (ids[25..].to_vec(), older.unwrap()["counts"].clone())
}

fn stored(thread_id: &str, event_type: &str, item_type: &str) -> Value {
    json!({
        "sequence": 1,
        "event": { "threadId": thread_id, "type": event_type, "payload": { "type": item_type } },
    })
}

#[test]
fn a_subagents_transcript_is_left_out_but_not_its_state() {
    let mut subagents = HashSet::from(["child".to_owned()]);
    let mut publishes = |id: &str, event_type: &str, item_type: &str| {
        ShellEvent::read(&stored(id, event_type, item_type), &mut subagents).is_some()
    };
    assert!(publishes(
        "parent",
        "turn-item.updated",
        "command_execution"
    ));
    assert!(!publishes(
        "child",
        "turn-item.updated",
        "command_execution"
    ));
    for item_type in ["secret_request", "link_request", "user_message"] {
        assert!(publishes("child", "turn-item.updated", item_type));
    }
    for event_type in ["node.updated", "provider-turn.updated", "message.updated"] {
        assert!(!publishes("child", event_type, ""), "{event_type}");
    }
    for event_type in ["runtime-request.updated", "run.updated", "thread.deleted"] {
        assert!(publishes("child", event_type, ""), "{event_type}");
    }
}

#[test]
fn a_subagent_created_meanwhile_is_known() {
    let mut subagents = HashSet::new();
    let created = json!({ "sequence": 1, "event": {
        "threadId": "new-child",
        "type": "thread.created",
        "payload": { "lineage": { "relationshipToParent": "subagent" } },
    } });
    assert!(ShellEvent::read(&created, &mut subagents).is_some());
    let message = stored("new-child", "message.updated", "");
    assert!(ShellEvent::read(&message, &mut subagents).is_none());
}

#[tokio::test]
async fn a_slow_client_gets_the_latest_of_each_row_in_order() {
    let thread = |id: &str| json!({ "id": id });
    let updated = |sequence: i64, location: &str, id: &str| {
        json!({
            "kind": "thread.updated", "sequence": sequence, "location": location,
            "thread": thread(id),
        })
    };
    let removed = |sequence: i64, location: &str| {
        json!({
            "kind": "thread.removed", "sequence": sequence, "location": location,
            "threadId": "same",
        })
    };
    let project = |sequence: i64, id: &str| json!({ "kind": "project.updated", "sequence": sequence, "project": { "id": id } });
    let updates = vec![
        project(2, "same"),
        updated(3, "active", "same"),
        updated(4, "archive", "same"),
        updated(5, "active", "other"),
        project(6, "other"),
        json!({ "kind": "project.removed", "sequence": 7, "projectId": "same" }),
        removed(8, "active"),
        project(9, "same"),
        updated(10, "active", "same"),
        removed(11, "archive"),
    ];
    let expected: Vec<_> = [3, 4, 7, 8, 9]
        .map(|at: usize| updates[at].clone())
        .to_vec();
    let source = stream::iter([Ok(updates), Err(json!("over"))]);
    let mut latest = latest_of_each(source.boxed(), delta_key);
    // The whole burst is there before the client reads.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(latest.next().await, Some(Ok(expected)));
    assert_eq!(latest.next().await, Some(Err(json!("over"))));
    assert_eq!(latest.next().await, None);
}

#[test]
fn idle_leaf_children_are_left_out() {
    let request = json!({ "id": "request", "kind": "user_input" });
    let threads = [
        child("root", None, json!({})),
        child("idle", Some("root"), json!({})),
        child(
            "running",
            Some("root"),
            json!({ "activityRunStatus": "running" }),
        ),
        child("queued", Some("root"), json!({ "status": "queued" })),
        child(
            "asking",
            Some("root"),
            json!({ "pendingRuntimeRequest": request }),
        ),
        child(
            "background",
            Some("root"),
            json!({ "pendingBackgroundTasks": [{ "kind": "subagent" }] }),
        ),
        // A woken grandchild walks through it to reach the root's badge.
        child("middle", Some("root"), json!({})),
        child("grandchild", Some("middle"), json!({})),
    ];
    let (ids, older) = trimmed(IDLE, &threads);
    let kept = [
        "root",
        "running",
        "queued",
        "asking",
        "background",
        "middle",
    ];
    assert_eq!(ids, kept);
    assert_eq!(older, None);
    // The omitted ones are still known as subagents.
    let rows: Vec<_> = threads.iter().map(TrimRow::of_shell).collect();
    assert!(trims::facts(&rows).subagents.contains("idle"));
}

#[test]
fn the_newest_settled_threads_are_kept_and_the_rest_counted_per_project() {
    let threads = [
        newest(),
        vec![
            settled("side-chat", Some(0), side_chat("new-0")),
            settled("old", Some(300), json!({})),
            settled("b-old", Some(400), json!({})),
            settled("unsettled", None, json!({})),
        ],
    ];
    let (ids, older) = trimmed(OLDER, &threads.concat());
    assert_eq!(ids[25..], ["side-chat", "unsettled"]);
    assert_eq!(
        older.unwrap(),
        json!({
            "before": format_iso_millis(NOW - 24 * DAY / 10),
            "asOfSequence": 7,
            "counts": [
                { "projectId": "project-a", "count": 1 },
                { "projectId": "project-b", "count": 1 },
            ],
        })
    );
}

#[test]
fn a_tie_with_the_last_kept_one_is_kept() {
    let tie = settled("tie", Some(24), json!({}));
    let (ids, _) = older(vec![tie, settled("older", Some(25), json!({}))]);
    assert_eq!(ids, ["tie"]);
}

#[test]
fn hidden_older_threads_are_not_counted() {
    let team = json!({ "tags": ["agents-team-session"] });
    let archived = json!({ "archivedAt": format_iso_millis(90 * DAY) });
    let (ids, counts) = older(vec![
        settled("team-old", Some(300), team),
        settled("archived-old", Some(300), archived),
        settled("real-old", Some(400), json!({})),
    ]);
    assert_eq!(ids, Vec::<String>::new());
    assert_eq!(counts, json!([{ "projectId": "project-a", "count": 1 }]));
}

#[test]
fn a_few_settled_threads_are_all_kept() {
    let old: Vec<_> = (0..5)
        .map(|at| settled(&format!("old-{at}"), Some(3_000 + at), json!({})))
        .collect();
    let (ids, older) = trimmed(OLDER, &old);
    assert_eq!(ids.len(), 5);
    assert_eq!(older.unwrap()["counts"], json!([]));
}

#[test]
fn an_older_thread_that_is_still_needed_is_kept_and_counted() {
    let until = |days: i64| json!({ "snoozedUntil": format_iso_millis(days * DAY) });
    let (ids, counts) = older(vec![
        settled("snoozed", Some(300), until(101)),
        settled("woke", Some(300), until(99)),
        settled(
            "running",
            Some(300),
            json!({ "activityRunStatus": "running" }),
        ),
        settled("parent", Some(300), json!({})),
        child("child", Some("parent"), json!({})),
        settled("side-chat-parent", Some(300), json!({})),
        settled("side-chat", None, side_chat("side-chat-parent")),
    ]);
    let kept = [
        "snoozed",
        "running",
        "parent",
        "child",
        "side-chat-parent",
        "side-chat",
    ];
    assert_eq!(ids, kept);
    assert_eq!(counts, json!([{ "projectId": "project-a", "count": 5 }]));
}

fn marked(projects: Value, roots: &[&str]) -> Value {
    json!({
        "kind": "snapshot",
        "snapshot": { "projects": projects, "threads": [], "archivedThreads": [] },
        "resolvedRepositoryIdentityRoots": roots,
    })
}

/// The positions of the items that are sent.
fn unique(items: &[Value]) -> Vec<usize> {
    let mut sent = UniqueRefreshes::default();
    (0..items.len())
        .filter(|at| sent.is_new(&items[*at]))
        .collect()
}

#[test]
fn a_repeated_identity_is_sent_once() {
    let project = json!({ "id": "a", "title": "A", "workspaceRoot": "/a" });
    let first = marked(json!([project]), &["/a"]);
    let mut initial = first.clone();
    let _ = initial
        .as_object_mut()
        .unwrap()
        .remove("resolvedRepositoryIdentityRoots");
    let mut repeated = first.clone();
    repeated["snapshot"]["snapshotSequence"] = json!(10);
    let progressed = marked(json!([project]), &["/a", "/b"]);
    let renamed = marked(
        json!([with(project, json!({ "title": "B" }))]),
        &["/a", "/b"],
    );
    let items = [
        initial.clone(),
        first.clone(),
        repeated,
        progressed,
        renamed.clone(),
        renamed,
    ];
    assert_eq!(unique(&items), [0, 1, 3, 4]);

    let removed = json!({ "kind": "project.removed", "projectId": "a", "sequence": 2 });
    let delta = json!({ "kind": "thread.removed", "threadId": "t", "sequence": 2 });
    let items = [
        initial.clone(),
        initial,
        first.clone(),
        removed,
        first.clone(),
        delta,
        first,
    ];
    assert_eq!(unique(&items), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn an_unchanged_thread_is_sent_again_only_after_a_while() {
    let mut sent = SentShells::default();
    let updated = |title: &str, updated_at: i64| {
        let thread = json!({ "id": "a", "title": title, "updatedAt": updated_at });
        json!({ "kind": "thread.updated", "thread": thread })
    };
    assert!(sent.is_new(&updated("A", 1), 0));
    assert!(!sent.is_new(&updated("A", 2), 4_999));
    assert!(sent.is_new(&updated("A", 3), 5_000));
    assert!(sent.is_new(&updated("B", 3), 5_001));
    let removed = json!({ "kind": "thread.removed", "threadId": "a" });
    assert!(sent.is_new(&removed, 5_002));
    assert!(sent.is_new(&updated("B", 3), 5_003));
}

#[test]
fn a_client_that_knows_the_identities_gets_only_the_absent_ones() {
    let projects = [
        json!({ "id": "a", "workspaceRoot": "/a", "repositoryIdentity": null }),
        json!({
            "id": "b", "workspaceRoot": "/b",
            "repositoryIdentity": { "canonicalKey": "example.test/b" },
        }),
    ];
    // `projectIdentitiesDigest` of these in Node.
    let digest = "gFkeYrebURQhRGZVklUFdBNOyk7DY8H6ZZhuNnS6eVM";
    assert_eq!(identities_digest(&projects), digest);
    let roots = || vec!["/a".to_owned(), "/b".to_owned()];
    assert_eq!(
        resume_identity_roots(&projects, roots(), Some(digest)),
        ["/a"]
    );
    assert_eq!(resume_identity_roots(&projects, roots(), None), roots());
}

#[test]
fn a_subscription_that_node_would_refuse_is_not_read() {
    for payload in [
        json!(null),
        json!({ "afterSequence": -1 }),
        json!({ "afterSequence": null }),
        json!({ "httpSnapshotFallback": false }),
        json!({ "knownProjectIdentities": null }),
        json!({ "omitOlderSettled": "yes" }),
    ] {
        assert_eq!(ShellSubscription::read(&payload), None, "{payload}");
    }
    let read = ShellSubscription::read(&json!({}));
    assert_eq!(read, Some(ShellSubscription::default()));
}
