use pretty_assertions::assert_eq;

use super::*;

/// Events after which the provider's stream stays open.
fn open_events(provider_events: impl IntoIterator<Item = Value>) -> ProviderAdapterV2EventStream {
    events(provider_events).chain(stream::pending()).boxed()
}

/// Whether the events are consumed to their end before the run stops consuming them, and what
/// became of the run's items by then. `None` when the end was reached.
async fn released(
    key: &str,
    mocks: Mocks,
    provider_events: impl IntoIterator<Item = Value>,
) -> Option<Vec<String>> {
    let consumed = Latch::new();
    let read = consumed.clone();
    let end = stream::once(async move { read.open() }).filter_map(async |()| None);
    let provider_events = events(provider_events).chain(end).chain(stream::pending());
    tokio::select! {
        biased;
        timeline = background_scenario(key, mocks, provider_events.boxed()) => Some(timeline),
        () = consumed.wait() => None,
    }
}

fn idle_probe() -> Mocks {
    Mocks {
        pending_background_work: Some(hook(|_| async { false })),
        ..Mocks::default()
    }
}

/// A provider thread's snapshot.
fn snapshot(provider_thread_id: &str, thread_id: &str, pending: bool) -> Value {
    json!({
        "type": "provider_thread.updated",
        "driver": DRIVER,
        "providerThread": {
            "id": provider_thread_id,
            "driver": DRIVER,
            "appThreadId": thread_id,
            "status": "idle",
            "pendingBackgroundTasks": [],
        },
        "pendingBackgroundWork": pending,
    })
}

/// Stores every provider thread snapshot, unlike the default.
fn store_snapshots(owner_lost: bool) -> Hook<ProviderEventIngestInput, Ingested> {
    hook(move |input: ProviderEventIngestInput| async move {
        let refused = owner_lost && input.write_if_provider_thread_owner.is_some();
        let is_snapshot = input.event["type"] == "provider_thread.updated";
        Ok(usize::from(is_snapshot && !refused))
    })
}

type Ingested = Result<usize, ProviderEventIngestorV2Error>;

#[tokio::test(start_paused = true)]
async fn ingests_new_member_threads_of_an_owned_child_after_the_root_turn_terminalizes() {
    let ids = scenario_ids("late-child");
    let child_provider_thread = "provider-thread:late-child:child";
    let member = "thread:late-child:member";
    let coordinator = with(
        ids.run_owned_subagent(),
        [(
            "workflow",
            json!({
                "phases": [],
                "agents": [
                    { "index": 0, "label": "Reviewer", "state": "running", "childThreadId": member },
                ],
            }),
        )],
    );
    let order = Arc::new(Mutex::new(Vec::new()));
    let (stored, settled) = (Arc::clone(&order), Arc::clone(&order));
    let mocks = Mocks {
        ingest: hook(move |input: ProviderEventIngestInput| {
            let event = &input.event;
            if event["appThread"]["id"] == member {
                stored.lock().unwrap().push("member-thread");
            }
            if event["message"]["threadId"] == member {
                stored.lock().unwrap().push("child-message");
            }
            async { Ok(0) }
        }),
        on_unguarded_write: hook(move |_| {
            settled.lock().unwrap().push("root-finalized");
            async {}
        }),
        ..Mocks::default()
    };
    let provider_events = events([
        ids.child_thread_created(),
        json!({
            "type": "provider_thread.updated",
            "driver": DRIVER,
            "providerThread": { "id": child_provider_thread, "appThreadId": ids.child_thread },
        }),
        subagent_updated(&coordinator),
        ids.child_turn(child_provider_thread, "running"),
        ids.terminal("completed"),
        ids.created(member, &ids.child_thread),
        json!({
            "type": "message.updated",
            "driver": DRIVER,
            "message": {
                "id": "message:late-child:child",
                "threadId": member,
                "runId": null,
                "role": "assistant",
                "text": "Hello.",
                "streaming": false,
            },
        }),
        ids.child_turn(child_provider_thread, "completed"),
        ids.subagent("completed"),
    ]);
    background_scenario("late-child", mocks, provider_events).await;
    let order = order.lock().unwrap();
    assert_eq!(*order, ["root-finalized", "member-thread", "child-message"]);
}

#[tokio::test(start_paused = true)]
async fn ends_a_nested_native_subagent_and_its_thread_when_the_root_run_is_interrupted() {
    let ids = scenario_ids("nested-native");
    let grandchild = "thread:nested-native:grandchild";
    let nested = json!({
        "id": "node:nested-native:nested",
        "threadId": ids.child_thread,
        "runId": null,
        "origin": "provider_native",
        "childThreadId": grandchild,
        "status": "running",
    });
    let grandchild_root = json!({
        "id": "node:nested-native:grandchild-root",
        "threadId": grandchild,
        "runId": null,
        "kind": "root_turn",
        "status": "running",
    });
    let provider_events = events([
        ids.child_thread_created(),
        ids.created(grandchild, &ids.child_thread),
        subagent_updated(&nested),
        node_updated(&grandchild_root),
        ids.terminal("interrupted"),
    ]);
    let world = World::new("nested-native", Mocks::default(), provider_events);
    world.run(world.input()).await;
    let statuses = |event_type, record: &Value| world.statuses(event_type, field(record, "id"));
    assert_eq!(statuses("subagent.updated", &nested), ["interrupted"]);
    assert_eq!(statuses("node.updated", &grandchild_root), ["interrupted"]);
}

#[tokio::test(start_paused = true)]
async fn drains_queued_child_output_after_the_root_loses_provider_thread_ownership() {
    let ids = scenario_ids("queued-child-output");
    let child_provider_thread = "provider-thread:queued-child-output:child";
    let root_snapshot = |pending| snapshot(&ids.provider_thread, &ids.thread, pending);
    let child_snapshot = |pending| snapshot(child_provider_thread, &ids.child_thread, pending);
    let message = |text: &str| {
        json!({
            "type": "message.updated",
            "driver": DRIVER,
            "message": { "threadId": ids.child_thread, "runId": null, "text": text },
        })
    };
    let child_events = Arc::new(Mutex::new(Vec::new()));
    let stored = Arc::clone(&child_events);
    let store = store_snapshots(true);
    let mocks = Mocks {
        ingest: hook(move |input: ProviderEventIngestInput| {
            let turn = text(&input.event["providerTurn"], "status");
            let message = text(&input.event["message"], "text");
            if let Some(entry) = turn.or(message) {
                stored.lock().unwrap().push(entry.to_owned());
            }
            store(input)
        }),
        ..idle_probe()
    };
    let provider_events = open_events([
        ids.child_thread_created(),
        root_snapshot(true),
        child_snapshot(true),
        ids.subagent("running"),
        ids.terminal("completed"),
        root_snapshot(true),
        ids.subagent("completed"),
        ids.child_turn(child_provider_thread, "running"),
        message("GRANDCHILD_OK"),
        ids.child_turn(child_provider_thread, "completed"),
        child_snapshot(false),
        root_snapshot(false),
        message("after-drain"),
    ]);
    background_scenario("queued-child-output", mocks, provider_events).await;
    let child_events = child_events.lock().unwrap();
    assert_eq!(*child_events, ["running", "GRANDCHILD_OK", "completed"]);
}

#[tokio::test(start_paused = true)]
async fn keeps_ingesting_until_queued_background_work_clears_after_the_probe_goes_idle() {
    // The adapter's probe runs ahead of its event queue, so only the queued update may release. A
    // child transferred to another run takes its pending work with it.
    let ids = scenario_ids("queued-background-work");
    let child_provider_thread = format!("{}:child", ids.provider_thread);
    let child_turn = format!("{}:child", ids.root_turn);
    let linked = ids.native_subagent(Some(&child_provider_thread));
    let background_work = |provider_turn_id: &str, pending: bool| {
        json!({
            "type": "background_work.updated",
            "driver": DRIVER,
            "providerTurnId": provider_turn_id,
            "pending": pending,
        })
    };
    let settled = Latch::new();
    let finalized = settled.clone();
    let mocks = Mocks {
        pending_background_work: Some(hook(move |_| {
            let pending = !settled.is_open();
            async move { pending }
        })),
        on_unguarded_write: hook(move |_| {
            finalized.open();
            async {}
        }),
        ..Mocks::default()
    };
    let timeline = released(
        "queued-background-work",
        mocks,
        [
            ids.child_thread_created(),
            linked.clone(),
            ids.child_turn(&child_provider_thread, "completed"),
            background_work(&child_turn, true),
            background_work(&ids.root_turn, true),
            ids.terminal("completed"),
            changed(&linked, "subagent", [("runId", json!("run:replacement"))]),
            ids.background_item("dynamic_tool", "completed", 1),
            background_work(&ids.root_turn, false),
        ],
    )
    .await;
    let expected = ["subagent:running", "root-finalized", "turn_item:completed"];
    assert_eq!(timeline.expect("released"), expected);
}

#[tokio::test(start_paused = true)]
async fn keeps_ingesting_while_the_last_stored_root_snapshot_reports_pending_work() {
    // The live probe is already idle, as when it reads adapter state ahead of the queued events.
    let ids = scenario_ids("root-snapshot-pending-work");
    let root_snapshot = |pending| snapshot(&ids.provider_thread, &ids.thread, pending);
    let timeline = released(
        "root-snapshot-pending-work",
        Mocks {
            ingest: store_snapshots(false),
            ..idle_probe()
        },
        [
            root_snapshot(true),
            ids.terminal("completed"),
            ids.background_item("dynamic_tool", "completed", 1),
            root_snapshot(false),
        ],
    )
    .await;
    let expected = ["root-finalized", "turn_item:completed"];
    assert_eq!(timeline.expect("released"), expected);
}

#[tokio::test(start_paused = true)]
async fn keeps_ingesting_a_child_threads_late_background_item_completion() {
    let ids = scenario_ids("bg-child-item");
    let provider_events = events([
        ids.child_thread_created(),
        ids.subagent("running"),
        ids.child_background_item("running", 1),
        ids.terminal("completed"),
        ids.subagent("completed"),
        ids.child_background_item("completed", 2),
    ]);
    assert_eq!(
        background_scenario("bg-child-item", Mocks::default(), provider_events).await,
        [
            "subagent:running",
            "turn_item:running",
            "root-finalized",
            "subagent:completed",
            "turn_item:completed",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn releases_a_settled_run_when_its_live_child_transfers_to_another_run() {
    for nested_run_id in [json!(null), json!("run:nested-sdk")] {
        let ids = scenario_ids("child-transfer-release");
        let linked = ids.native_subagent(None);
        let nested = [
            ("id", json!("node:child-transfer-release:nested")),
            ("threadId", json!(ids.child_thread)),
            ("runId", nested_run_id.clone()),
            ("childThreadId", json!(null)),
        ];
        let timeline = released(
            "child-transfer-release",
            Mocks::default(),
            [
                ids.child_thread_created(),
                linked.clone(),
                changed(&linked, "subagent", nested),
                ids.child_background_item("running", 1),
                ids.terminal("completed"),
                changed(&linked, "subagent", [("runId", json!("run:replacement"))]),
            ],
        )
        .await;
        assert_eq!(
            timeline.expect("the transferred child must release its prior subscription"),
            [
                "subagent:running",
                "subagent:running",
                "turn_item:running",
                "root-finalized",
            ],
            "{nested_run_id}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn drops_a_transferred_childs_pending_snapshot_but_keeps_other_owned_pending_work() {
    let ids = scenario_ids("child-transfer-pending");
    let child_provider_thread = "provider-thread:child-transfer-pending:child";
    let child_snapshot = |pending| snapshot(child_provider_thread, &ids.child_thread, pending);
    let linked = ids.native_subagent(Some(child_provider_thread));
    let other = "thread:child-transfer-pending:other";
    let other_provider_thread = "provider-thread:child-transfer-pending:other";
    // A grandchild stays with this run when its parent moves; a sibling was never the child's.
    for (name, other_parent) in [
        ("none", None),
        ("sibling", Some(&ids.thread)),
        ("grandchild", Some(&ids.child_thread)),
    ] {
        let mut provider_events = vec![
            ids.child_thread_created(),
            linked.clone(),
            child_snapshot(true),
        ];
        if let Some(parent) = other_parent {
            provider_events.push(ids.created(other, parent));
            provider_events.push(snapshot(other_provider_thread, other, true));
        }
        provider_events.extend([
            ids.terminal("completed"),
            changed(&linked, "subagent", [("runId", json!("run:replacement"))]),
            child_snapshot(false),
        ]);
        let mocks = Mocks {
            ingest: store_snapshots(false),
            ..idle_probe()
        };
        let timeline = released("child-transfer-pending", mocks, provider_events).await;
        assert_eq!(
            timeline.is_some(),
            name == "none",
            "only pending work this run still owns may keep the prior subscription open: {name}",
        );
    }
}

/// The handover event is not this run's, yet it is what settles the run's agent turns.
#[tokio::test(start_paused = true)]
async fn ends_preview_activity_when_a_transferred_child_settles_a_run_kept_open_by_background_work()
{
    let ids = scenario_ids("child-transfer-preview");
    let linked = ids.native_subagent(None);
    let consumed = Latch::new();
    let read = consumed.clone();
    let end = stream::once(async move { read.open() }).filter_map(async |()| None);
    let provider_events = events([
        ids.child_thread_created(),
        linked.clone(),
        ids.background_item("command_execution", "running", 1),
        ids.terminal("completed"),
        changed(&linked, "subagent", [("runId", json!("run:replacement"))]),
    ]);
    let provider_events = provider_events.chain(end).chain(stream::pending());
    let world = World::new(
        "child-transfer-preview",
        Mocks::default(),
        provider_events.boxed(),
    );
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    consumed.wait().await;
    assert!(!world.is_active(&ids.thread));
    assert!(!world.closed.is_open());
}

#[tokio::test(start_paused = true)]
async fn keeps_ingesting_a_failed_roots_background_item_when_its_work_continues() {
    let ids = scenario_ids("bg-failed-continues");
    let provider_events = events([
        ids.background_item("command_execution", "running", 1),
        ids.failed_with_live_children(),
        ids.background_item("command_execution", "completed", 2),
    ]);
    assert_eq!(
        background_scenario("bg-failed-continues", Mocks::default(), provider_events).await,
        ["turn_item:running", "root-finalized", "turn_item:completed"]
    );
}

#[tokio::test(start_paused = true)]
async fn does_not_pin_ingestion_on_background_items_when_the_root_turn_did_not_complete() {
    for status in ["interrupted", "failed"] {
        let key = format!("bg-{status}");
        let ids = scenario_ids(&key);
        let provider_events = events([
            ids.background_item("command_execution", "running", 1),
            ids.terminal(status),
            ids.background_item("command_execution", "completed", 2),
        ]);
        assert_eq!(
            background_scenario(&key, Mocks::default(), provider_events).await,
            ["turn_item:running", "root-finalized"],
            "{status}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn seeds_inherited_background_items_before_their_next_update() {
    let ids = scenario_ids("inherited-background-seeded");
    let item = ids.background_item("subagent", "completed", 1);
    let provider_events = events([
        ids.terminal("completed"),
        changed(&item, "turnItem", [("runId", json!("run:prior"))]),
    ]);
    let world = World::new(
        "inherited-background-seeded",
        Mocks::default(),
        provider_events,
    );
    let mut input = world.input();
    let inherited = InheritedBackgroundTurnItemRoute {
        id: ids.item,
        run_id: "run:prior".to_owned(),
    };
    input.load_inherited_background_turn_items = Some(answers(move || Ok(vec![inherited.clone()])));
    world.run(input).await;
    assert_eq!(world.timeline(), ["root-finalized", "turn_item:completed"]);
}

#[tokio::test(start_paused = true)]
async fn refreshes_inherited_background_items_after_event_subscription() {
    let ids = scenario_ids("inherited-background-refresh");
    let inherited = {
        let ids = ids.clone();
        move |item_status: &str| {
            select_inherited_background_turn_items(SelectInheritedBackgroundTurnItemsInput {
                thread_id: &ids.thread,
                current_provider_thread_id: &ids.provider_thread,
                current_run_ordinal: 2,
                runs: &[json!({
                    "id": "run:prior",
                    "threadId": ids.thread,
                    "ordinal": 1,
                    "status": "interrupted",
                })],
                turn_items: &[json!({
                    "id": ids.item,
                    "threadId": ids.thread,
                    "runId": "run:prior",
                    "providerThreadId": ids.provider_thread,
                    "type": "subagent",
                    "status": item_status,
                })],
            })
        }
    };
    assert_eq!(inherited("running").len(), 1);
    // The item completes while the run subscribes.
    let world = World::new(
        "inherited-background-refresh",
        Mocks::default(),
        open_events([ids.terminal("completed")]),
    );
    let subscribing = Arc::downgrade(&world);
    let mut input = world.input();
    input.load_inherited_background_turn_items = Some(answers(move || {
        let world = subscribing.upgrade().unwrap();
        let subscribed = world.events.lock().unwrap().is_none();
        Ok(inherited(if subscribed { "completed" } else { "running" }))
    }));
    world.run(input).await;
    assert_eq!(world.timeline(), ["root-finalized"]);
}

#[tokio::test(start_paused = true)]
async fn cascade_terminalizes_run_owned_subagent_rows_on_interrupt_before_root_finalization() {
    let ids = scenario_ids("cascade");
    let unrelated_thread = "thread:cascade:unrelated-child";
    let member_thread = "thread:cascade:member";
    let foreign_run = json!("run:cascade:foreign");
    let id = |id: &str| ("id", json!(id));
    let thread = |id: &str| ("threadId", json!(id));

    let subagent = ids.run_owned_subagent();
    let item = ids.run_owned_subagent_item();
    let node = ids.run_owned_subagent_node();
    let child_node = ids.run_owned_subagent_child_node();
    let member = with(
        subagent.clone(),
        [
            id("node:cascade:member"),
            thread(&ids.child_thread),
            ("runId", json!(null)),
            ("parentNodeId", child_node["id"].clone()),
            ("childThreadId", json!(member_thread)),
        ],
    );
    let foreign_subagent = with(
        member.clone(),
        [
            id("node:cascade:foreign-subagent"),
            ("runId", foreign_run.clone()),
            ("childThreadId", json!(unrelated_thread)),
        ],
    );
    let member_root = with(
        child_node.clone(),
        [
            id("node:cascade:member-root"),
            thread(member_thread),
            ("rootNodeId", json!("node:cascade:member-root")),
        ],
    );
    let foreign_child_node = with(
        child_node.clone(),
        [
            id("node:cascade:foreign-child"),
            ("runId", foreign_run.clone()),
        ],
    );
    let child_item = ids.linked_child_item("command_execution");
    let foreign_child_item = with(
        child_item.clone(),
        [
            id("turn-item:cascade:foreign-child"),
            ("runId", foreign_run),
        ],
    );
    let suppressed_item = with(
        ids.linked_child_item("assistant_message"),
        [id("turn-item:cascade:suppressed-assistant")],
    );
    let unrelated_node = with(
        child_node.clone(),
        [
            id("node:cascade:unrelated-child"),
            thread(unrelated_thread),
            ("runId", json!(ids.run)),
            ("rootNodeId", json!("node:cascade:unrelated-child")),
        ],
    );
    let unrelated_item = with(
        child_item.clone(),
        [
            id("turn-item:cascade:unrelated-child"),
            thread(unrelated_thread),
            ("nodeId", unrelated_node["id"].clone()),
        ],
    );
    let late = |record: &Value| {
        with(
            record.clone(),
            [
                ("status", json!("completed")),
                ("result", json!("should-not-apply")),
                ("completedAt", json!(AT)),
            ],
        )
    };

    let provider_events = events([
        ids.child_thread_created(),
        subagent_updated(&subagent),
        node_updated(&node),
        node_updated(&child_node),
        node_updated(&unrelated_node),
        turn_item_updated(&item),
        turn_item_updated(&child_item),
        turn_item_updated(&suppressed_item),
        turn_item_updated(&unrelated_item),
        subagent_updated(&member),
        subagent_updated(&foreign_subagent),
        node_updated(&member_root),
        node_updated(&foreign_child_node),
        turn_item_updated(&foreign_child_item),
        ids.terminal("interrupted"),
        subagent_updated(&late(&subagent)),
        turn_item_updated(&late(&item)),
        turn_item_updated(&late(&child_item)),
        node_updated(&late(&child_node)),
    ]);
    let world = World::new("cascade", Mocks::default(), provider_events);
    let mut input = world.input();
    input.related_thread_ids = vec![unrelated_thread.to_owned(), member_thread.to_owned()];
    world.run(input).await;

    let written = world.final_events();
    let run_updated = (written.iter())
        .position(|event| event["type"] == "run.updated")
        .expect("root run.updated must be written");
    // Every row the run owns ends once, before the run; the rest is left alone.
    let mut cascaded: Vec<_> = (written[..run_updated].iter())
        .filter(|event| event["payload"]["id"] != json!(ids.attempt))
        .filter(|event| event["payload"]["type"] != "run_interrupt_result")
        .map(|event| {
            assert_eq!(event["payload"]["status"], "interrupted", "{event}");
            assert!(event["payload"]["completedAt"].is_string(), "{event}");
            let event_type = field(event, "type");
            format!("{event_type} {}", field(&event["payload"], "id"))
        })
        .collect();
    cascaded.sort();
    let mut expected = [
        ("subagent.updated", &subagent),
        ("subagent.updated", &member),
        ("node.updated", &node),
        ("node.updated", &child_node),
        ("node.updated", &member_root),
        ("turn-item.updated", &item),
        ("turn-item.updated", &child_item),
    ]
    .map(|(event_type, record)| format!("{event_type} {}", field(record, "id")));
    expected.sort();
    assert_eq!(cascaded, expected);

    let event_of = |record: &Value| {
        let mut of_record = (written.iter()).filter(|event| event["payload"]["id"] == record["id"]);
        of_record.next().expect("an event").clone()
    };
    let subagent_event = event_of(&subagent);
    assert_eq!(subagent_event["payload"]["childThreadId"], ids.child_thread);
    assert_eq!(subagent_event["payload"]["result"], json!(null));
    let member_event = event_of(&member);
    assert_eq!(member_event["payload"]["runId"], json!(null));
    assert_eq!(member_event["payload"]["childThreadId"], member_thread);
    let item_event = event_of(&item);
    assert_eq!(item_event["payload"]["childThreadId"], ids.child_thread);
    assert_eq!(item_event["payload"]["result"], json!(null));
    let child_item_event = event_of(&child_item);
    assert_eq!(child_item_event["threadId"], ids.child_thread);
    assert_eq!(child_item_event["payload"]["threadId"], ids.child_thread);
    assert_eq!(child_item_event["payload"]["runId"], json!(null));
    assert_eq!(event_of(&child_node)["runId"], ids.run);

    // The provider's late completions are not even ingested.
    let recorded = world.recorded();
    for ingested in &recorded.ingested {
        for key in ["subagent", "turnItem", "node"] {
            assert_ne!(ingested.event[key]["status"], "completed");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn settles_native_subagents_when_a_workspace_handoff_completes_the_root_run() {
    let ids = scenario_ids("workspace-handoff");
    let child_node = ids.run_owned_subagent_child_node();
    // The provider event stream stays open: only settled children may end ingestion.
    let provider_events = open_events([
        ids.child_thread_created(),
        subagent_updated(&ids.run_owned_subagent()),
        node_updated(&ids.run_owned_subagent_node()),
        node_updated(&child_node),
        turn_item_updated(&ids.run_owned_subagent_item()),
        ids.terminal("interrupted"),
    ]);
    let world = World::new("workspace-handoff", Mocks::default(), provider_events);
    let mut input = world.input();
    input.should_finalize_run = Some(answers(|| Ok(true)));
    input.has_workspace_moved = Some(answers(|| true));
    world.run(input).await;

    let interrupted = ["interrupted"];
    assert_eq!(
        world.statuses("subagent.updated", &ids.subagent_node),
        interrupted
    );
    assert_eq!(world.statuses("turn-item.updated", &ids.item), interrupted);
    assert_eq!(
        world.statuses("node.updated", &ids.subagent_node),
        interrupted
    );
    assert_eq!(
        world.statuses("node.updated", field(&child_node, "id")),
        interrupted
    );
    assert_eq!(world.statuses("run.updated", &ids.run), ["completed"]);
    assert_eq!(
        world.statuses("run-attempt.updated", &ids.attempt),
        ["completed"]
    );
    assert_eq!(world.written_item_types(), ["subagent"]);
    let guard = world.recorded().guarded_writes[0].clone();
    assert!(guard.unless_interrupt_requested.is_some());
}

#[tokio::test(start_paused = true)]
async fn keeps_a_failed_roots_still_running_native_children_live_while_the_run_settles() {
    let ids = scenario_ids("failed-root-live-child");
    let child_provider_thread = format!("{}:child", ids.provider_thread);
    let provider_events = open_events([
        ids.child_thread_created(),
        ids.subagent("running"),
        ids.child_turn(&child_provider_thread, "running"),
        ids.failed_with_live_children(),
        ids.subagent("completed"),
        ids.child_turn(&child_provider_thread, "completed"),
    ]);
    let world = World::new("failed-root-live-child", Mocks::default(), provider_events);
    world.run(world.input()).await;
    let expected = ["subagent:running", "root-finalized", "subagent:completed"];
    assert_eq!(world.timeline(), expected);
    assert_eq!(world.statuses("run.updated", &ids.run), ["failed"]);
    assert_eq!(
        world.payloads("subagent.updated"),
        Vec::<Value>::new(),
        "a child that outlives the failed root must not be settled with it",
    );
}
