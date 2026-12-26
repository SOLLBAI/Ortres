//! Threads that leave a shared session.

use futures::StreamExt;
use ortres_provider::provider_adapter_input::ProviderAdapterV2TurnInput;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ResumeThreadInput;
use pretty_assertions::assert_eq;

use super::super::test_fixture::*;
use super::*;
use crate::provider_event_ingestor::normalize::with;

/// What `makePendingRuntimeRequestEvents` answers.
pub(super) struct PendingRuntimeRequest {
    pub(super) request_id: String,
    pub(super) node_id: String,
    pub(super) events: Vec<Value>,
    pub(super) provider_events: Vec<Value>,
}

/// `makePendingRuntimeRequestEvents`
pub(super) fn pending_runtime_request(
    world: &World,
    thread_id: &str,
    provider_session_id: &str,
    provider_thread: &Value,
) -> PendingRuntimeRequest {
    let request_id = allocate::runtime_request(DRIVER, None, Some("pending-approval"));
    let node_id = derive::approval_node(&request_id);
    let now = world.now();
    let node = json!({
        "id": node_id,
        "threadId": thread_id,
        "runId": null,
        "parentNodeId": null,
        "rootNodeId": node_id,
        "kind": "approval_request",
        "status": "waiting",
        "countsForRun": false,
        "providerThreadId": provider_thread["id"],
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": request_id,
        "checkpointScopeId": null,
        "startedAt": now,
        "completedAt": null,
    });
    let request = json!({
        "id": request_id,
        "nodeId": node_id,
        "providerTurnId": null,
        "nativeRequestRef": {
            "driver": DRIVER,
            "nativeId": "pending-approval",
            "strength": "strong",
        },
        "kind": "command",
        "status": "pending",
        "responseCapability": { "type": "live", "providerSessionId": provider_session_id },
        "createdAt": now,
        "resolvedAt": null,
    });
    let turn_item = json!({
        "id": derive::approval_turn_item(&request_id),
        "threadId": thread_id,
        "runId": null,
        "nodeId": node_id,
        "providerThreadId": provider_thread["id"],
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 1,
        "status": "waiting",
        "title": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
        "type": "approval_request",
        "requestId": request_id,
        "requestKind": "command",
    });
    let stored = |event_type: &str, payload: &Value| {
        let event = world.event(event_type, thread_id, payload.clone());
        with(
            event,
            [("nodeId", json!(node_id)), ("driver", json!(DRIVER))],
        )
    };
    let events = vec![
        stored("node.updated", &node),
        stored("runtime-request.updated", &request),
        stored("turn-item.updated", &turn_item),
    ];
    let provider_events = vec![
        json!({
            "type": "runtime_request.updated",
            "driver": DRIVER,
            "threadId": thread_id,
            "runtimeRequest": request,
        }),
        json!({ "type": "node.updated", "driver": DRIVER, "node": node }),
        json!({ "type": "turn_item.updated", "driver": DRIVER, "turnItem": turn_item }),
    ];
    PendingRuntimeRequest {
        request_id,
        node_id,
        events,
        provider_events,
    }
}

fn shared_world() -> World {
    LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build()
}

fn detach_input(provider_session_id: &str, thread_id: &str) -> DetachProviderSessionInput {
    DetachProviderSessionInput {
        provider_session_id: provider_session_id.to_owned(),
        thread_id: thread_id.to_owned(),
        ..DetachProviderSessionInput::default()
    }
}

impl World {
    async fn detach(&self, provider_session_id: &str, thread_id: &str) {
        let input = detach_input(provider_session_id, thread_id);
        self.manager.detach(input).await.unwrap();
    }

    /// The `provider-turn.updated` of a running turn.
    fn running_turn(
        &self,
        thread_id: &str,
        provider_thread: &Value,
        ordinal: i64,
        native_turn_id: &str,
    ) -> Value {
        let run_id = derive::run(thread_id, ordinal);
        let payload = json!({
            "id": derive::provider_turn(DRIVER, native_turn_id),
            "providerThreadId": provider_thread["id"],
            "nodeId": derive::root_node(&run_id),
            "runAttemptId": null,
            "nativeTurnRef": null,
            "ordinal": ordinal,
            "status": "running",
            "startedAt": self.now(),
            "completedAt": null,
        });
        let event = self.event("provider-turn.updated", thread_id, payload);
        with(event, [("runId", json!(run_id))])
    }

    fn unloaded(&self) -> Vec<String> {
        self.provider.state().unloaded_native_thread_ids
    }
}

#[tokio::test]
async fn cancels_a_pending_approval_when_a_detach_releases_its_session() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        capabilities: Some(exclusive_capabilities()),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread:provider-session-manager-detach-request";
    let session = world.create_thread(thread_id).await;
    let provider_thread = world.provider_thread(thread_id, &session, "native-thread");
    let pending = pending_runtime_request(&world, thread_id, &session, &provider_thread);
    world.write(pending.events).await;
    world.open(thread_id, &session).await;

    let detached = world.manager.detach(DetachProviderSessionInput {
        detail: Some("Workspace changed.".to_owned()),
        ..detach_input(&session, thread_id)
    });
    detached.await.unwrap();

    assert!(world.get(&session).await.is_none());
    let projection = world.projection(thread_id).await;
    let mut requests = projection["runtimeRequests"].as_array().unwrap().iter();
    let request = requests
        .find(|request| request["id"] == pending.request_id.as_str())
        .unwrap();
    assert_eq!(request["status"], "cancelled");
    assert_eq!(request["responseCapability"]["type"], "not_resumable");
}

#[tokio::test]
async fn detaching_a_parent_keeps_an_attached_delegated_childs_thread_loaded() {
    let world = shared_world();
    let parent = "thread:provider-session-manager-delegated-child-parent";
    let child = "thread:provider-session-manager-delegated-child-child";
    let session = derive::provider_session(INSTANCE);
    let parent_thread = world.provider_thread(parent, &session, "native-parent");
    let child_thread = world.provider_thread(child, &session, "native-child");
    let subagent_id = derive::root_node(&derive::run(child, 2));
    let now = world.now();
    let subagent = json!({
        "id": subagent_id,
        "threadId": parent,
        "runId": null,
        "parentNodeId": derive::root_node(&derive::run(parent, 1)),
        "origin": "app_owned",
        "createdBy": "agent",
        "driver": DRIVER,
        "providerInstanceId": INSTANCE,
        "providerThreadId": child_thread["id"],
        "childThreadId": child,
        "nativeTaskRef": null,
        "prompt": "Delegated work",
        "title": "Delegated child",
        "model": "gpt-5.4",
        "status": "completed",
        "result": "first result",
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
    });
    world
        .write(vec![
            world.thread_created(parent, &ThreadCreated::default()),
            world.thread_created(child, &ThreadCreated::default()),
            world.event("provider-thread.updated", parent, parent_thread),
            world.event("provider-thread.updated", child, child_thread.clone()),
            // The delegated task record already finished; the child was then sent a follow-up and
            // is running a later turn of its own.
            with(
                world.event("subagent.updated", parent, subagent),
                [("nodeId", json!(subagent_id))],
            ),
            world.running_turn(child, &child_thread, 2, "native-child-turn"),
        ])
        .await;
    world.open(parent, &session).await;
    world.open(child, &session).await;

    world.detach(&session, parent).await;
    assert_eq!(world.provider.state().interrupt_count, 0);
    assert_eq!(world.unloaded(), ["native-parent"]);

    world.detach(&session, child).await;
    assert_eq!(world.unloaded(), ["native-parent", "native-child"]);
}

const NATIVE_PARENT: &str = "native-parent";
const NATIVE_CHILD: &str = "native-child";

/// `makeNativeChildFixture`: the parent's session, open, and the child's provider thread.
async fn native_child_fixture(
    world: &World,
) -> (String, Arc<dyn ProviderAdapterV2SessionRuntime>, Value) {
    let session = derive::provider_session(INSTANCE);
    let child_thread = world.provider_thread(NATIVE_CHILD, &session, "native-child-thread");
    let created = world.thread_created(
        NATIVE_CHILD,
        &ThreadCreated {
            delegated_by: Some(NATIVE_PARENT),
            ..ThreadCreated::default()
        },
    );
    let child = with(
        created["payload"].clone(),
        [
            ("createdBy", json!("agent")),
            ("creationSource", json!("provider")),
            ("activeProviderThreadId", Value::Null),
        ],
    );
    let parent_run_id = derive::run(NATIVE_PARENT, 1);
    let now = world.now();
    let subagent = json!({
        "id": derive::node_from_provider_item(DRIVER, "native-child-task"),
        "threadId": NATIVE_PARENT,
        "runId": parent_run_id,
        "parentNodeId": derive::root_node(&parent_run_id),
        "origin": "provider_native",
        "createdBy": "agent",
        "driver": DRIVER,
        "providerInstanceId": INSTANCE,
        "providerThreadId": child_thread["id"],
        "childThreadId": NATIVE_CHILD,
        "nativeTaskRef": {
            "driver": DRIVER,
            "nativeId": "native-child-task",
            "strength": "strong",
        },
        "prompt": "Reply READY",
        "title": "Native child",
        "model": null,
        "status": "completed",
        "result": "READY",
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
    });
    world
        .write(vec![
            world.thread_created(NATIVE_PARENT, &ThreadCreated::default()),
            with(created, [("payload", child)]),
            world.event(
                "provider-thread.updated",
                NATIVE_CHILD,
                child_thread.clone(),
            ),
            world.event("subagent.updated", NATIVE_PARENT, subagent),
        ])
        .await;
    let runtime = world.open(NATIVE_PARENT, &session).await;
    (session, runtime, child_thread)
}

#[tokio::test]
async fn unloads_an_unattached_native_child_when_its_parent_detaches() {
    let world = shared_world();
    let (session, _, _) = native_child_fixture(&world).await;
    world.detach(&session, NATIVE_PARENT).await;
    assert_eq!(world.unloaded(), ["native-child-thread"]);
}

fn resume_input(
    thread_id: &str,
    provider_thread: &Value,
    model_selection: ModelSelection,
    runtime_policy: ProviderAdapterV2RuntimePolicy,
) -> ProviderAdapterV2ResumeThreadInput {
    ProviderAdapterV2ResumeThreadInput {
        provider_thread: provider_thread.clone(),
        thread_id: Some(thread_id.to_owned()),
        model_selection: Some(model_selection),
        runtime_policy: Some(runtime_policy),
        imported_native_session: None,
    }
}

fn with_option(id: &str, value: &str) -> ModelSelection {
    let selection = with(
        json!(model_selection()),
        [("options", json!([{ "id": id, "value": value }]))],
    );
    serde_json::from_value(selection).unwrap()
}

/// `normalizeCodexThreadLoadModelSelection` of `CodexAdapterV2.ts`, which is not ported yet.
fn normalize_codex_thread_load_model_selection(mut selection: ModelSelection) -> ModelSelection {
    let mut options = selection.options.take().unwrap_or_default();
    options.retain(|option| option.id != "reasoningEffort");
    selection.options = Some(options).filter(|options| !options.is_empty());
    selection
}

/// `opens one shared runtime, broadcasts events, and detaches threads independently ($name)`
async fn shares_one_runtime(normalize: Option<fn(ModelSelection) -> ModelSelection>) {
    let settings = FakeServerSettings::new(&json!({}));
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        normalize_thread_load_model_selection: normalize,
        server_settings: Some(Arc::clone(&settings)),
        ..LayerTest::default()
    }
    .build();
    let first = "thread:provider-session-manager-shared-runtime-a";
    let second = "thread:provider-session-manager-shared-runtime-b";
    let session = derive::provider_session(INSTANCE);
    world.create_thread(first).await;
    world.create_thread(second).await;
    let first_thread = world.provider_thread(first, &session, "native-thread");
    let second_thread = world.provider_thread(second, &session, "native-thread");
    world
        .write(vec![
            world.event("provider-thread.updated", first, first_thread.clone()),
            world.running_turn(first, &first_thread, 1, "native-turn-shared-runtime-a"),
        ])
        .await;
    let first_runtime = world.open(first, &session).await;
    let second_runtime = world.open(second, &session).await;
    assert!(Arc::ptr_eq(&first_runtime, &second_runtime));
    assert_eq!(world.provider.state().open_count, 1);

    let resume = async |selection: ModelSelection, policy: ProviderAdapterV2RuntimePolicy| {
        let input = resume_input(second, &second_thread, selection, policy);
        second_runtime.resume_thread(input).await.unwrap();
        world.provider.state().resume_count
    };
    let effort = |effort: &str| with_option("reasoningEffort", effort);
    assert_eq!(resume(effort("medium"), runtime_policy()).await, 1);
    assert_eq!(resume(effort("medium"), runtime_policy()).await, 1);
    let mut resume_count = 1;
    let queue = world.events_of(&session);
    for (run_ordinal, name) in [(1, "medium"), (2, "high"), (3, "medium")] {
        resume(effort(name), runtime_policy()).await;
        let turn = ProviderAdapterV2TurnInput {
            model_selection: effort(name),
            ..world.turn_input(second, &second_thread, run_ordinal)
        };
        second_runtime.start_turn(turn).await.unwrap();
        let subscription = second_runtime.subscribe_events().unwrap().await.unwrap();
        let provider_thread_id = second_thread["id"].as_str().unwrap();
        let native_turn_id = format!("native-effort-turn-{run_ordinal}");
        queue.offer(with(
            world.turn_terminal(provider_thread_id, run_ordinal),
            [(
                "providerTurnId",
                json!(derive::provider_turn(DRIVER, &native_turn_id)),
            )],
        ));
        let mut terminals = subscription.events.filter(|event| {
            let terminal = matches!(event, Ok(ProviderAdapterV2Event::TurnTerminal(_)));
            std::future::ready(terminal)
        });
        assert!(terminals.next().await.is_some());
        if normalize.is_none() && run_ordinal > 1 {
            resume_count += 1;
        }
        let resumed = world.provider.state().resume_count;
        assert_eq!(resumed, resume_count, "{name} effort reload");
    }
    let other_model = ModelSelection {
        model: "gpt-5.4-mini".to_owned(),
        ..model_selection()
    };
    resume_count += 1;
    assert_eq!(resume(other_model, runtime_policy()).await, resume_count);
    resume_count += 1;
    let resumed = resume(effort("medium"), runtime_policy()).await;
    assert_eq!(resumed, resume_count);
    // regression: #26722 a Linked environments change reloads only the idle thread's tools.
    settings.update(&json!({ "linkedEnvironmentsEnabled": true }));
    resume_count += 1;
    let resumed = resume(effort("medium"), runtime_policy()).await;
    assert_eq!(resumed, resume_count);
    assert_eq!(world.unloaded(), ["native-thread"]);

    let mut first_events = first_runtime.subscribe_events().unwrap().await.unwrap();
    let mut second_events = first_runtime.subscribe_events().unwrap().await.unwrap();
    queue.offer(json!({
        "type": "provider_session.updated",
        "driver": DRIVER,
        "providerSession": first_runtime.provider_session(),
    }));
    for subscription in [&mut first_events, &mut second_events] {
        let received = subscription.events.next().await;
        assert!(matches!(
            received,
            Some(Ok(ProviderAdapterV2Event::ProviderSessionUpdated(_)))
        ));
    }

    world.detach(&session, second).await;
    world.open(second, &session).await;
    resume_count += 1;
    let resumed = resume(effort("medium"), runtime_policy()).await;
    assert_eq!(resumed, resume_count);
    assert_eq!(world.unloaded(), ["native-thread"]);

    let mut plan = runtime_policy();
    plan.interaction_mode = serde_json::from_value(json!("plan")).unwrap();
    for (name, selection, policy) in [
        (
            "other model options",
            with_option("serviceTier", "priority"),
            runtime_policy(),
        ),
        ("runtime policy", model_selection(), plan),
    ] {
        resume_count += 1;
        let resumed = resume(selection, policy).await;
        assert_eq!(resumed, resume_count, "{name} did not reload");
    }

    world.detach(&session, first).await;
    assert!(world.get(&session).await.is_some());
    assert_eq!(world.provider.state().close_count, 0);
    assert_eq!(world.provider.state().interrupt_count, 1);
    assert_eq!(world.unloaded(), ["native-thread", "native-thread"]);

    world.detach(&session, second).await;
    world.clock.adjust(1000).await;
    assert_eq!(world.provider.state().close_count, 1);
}

#[tokio::test]
async fn opens_one_shared_runtime_broadcasts_events_and_detaches_threads_independently_default_load_key()
 {
    shares_one_runtime(None).await;
}

#[tokio::test]
async fn opens_one_shared_runtime_broadcasts_events_and_detaches_threads_independently_codex_load_key()
 {
    shares_one_runtime(Some(normalize_codex_thread_load_model_selection)).await;
}

#[tokio::test]
async fn keeps_an_attached_native_child_loaded_when_its_parent_detaches() {
    let world = shared_world();
    let (session, runtime, child_thread) = native_child_fixture(&world).await;
    let resume_child = async || {
        let input = resume_input(
            NATIVE_CHILD,
            &child_thread,
            model_selection(),
            runtime_policy(),
        );
        runtime.resume_thread(input).await.unwrap();
    };
    resume_child().await;
    world.detach(&session, NATIVE_PARENT).await;
    assert!(world.unloaded().is_empty());
    // The child's next turn trusts the manager's loaded cache, so the native thread must still be
    // loaded for that turn to be heard.
    resume_child().await;
    assert_eq!(world.provider.state().resume_count, 1);
    assert!(world.manager.is_live(&session));
}

/// The rest checks what the TypeScript suite does not reach.
#[tokio::test]
async fn a_detach_leaves_a_replacement_of_its_session_alone() {
    let (unloading, go_on) = (Latch::default(), Latch::default());
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        before_unload: Some(hook({
            let (unloading, go_on) = (unloading.clone(), go_on.clone());
            move || {
                unloading.open();
                go_on.wait()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let session = derive::provider_session(INSTANCE);
    world.create_thread("thread-1").await;
    world.create_thread("thread-2").await;
    for native_thread_id in ["native-1", "native-2"] {
        let provider_thread = world.provider_thread("thread-1", &session, native_thread_id);
        let updated = world.event("provider-thread.updated", "thread-1", provider_thread);
        world.write(vec![updated]).await;
    }
    world.open("thread-1", &session).await;
    let detaching = tokio::spawn(world.manager.detach(detach_input(&session, "thread-1")));
    unloading.wait().await;
    world.close(&session).await.unwrap();
    world.open("thread-2", &session).await;
    go_on.open();
    detaching.await.unwrap().unwrap();
    // The first unload was on its way; the replacement keeps the other thread.
    assert_eq!(world.unloaded(), ["native-1"]);
    assert!(world.manager.is_live(&session));
    let entry = world.manager.manager.sessions.get(&session).unwrap();
    assert_eq!(entry.attached_thread_ids, ["thread-2"]);
}

#[tokio::test]
async fn a_detach_goes_on_when_the_provider_answers_neither_its_stop_nor_its_unload() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        interrupt_turn: Some(hook(std::future::pending)),
        before_unload: Some(hook(std::future::pending)),
        ..LayerTest::default()
    }
    .build();
    let session = derive::provider_session(INSTANCE);
    world.create_thread("thread-1").await;
    let provider_thread = world.provider_thread("thread-1", &session, "native-1");
    world
        .write(vec![
            world.event(
                "provider-thread.updated",
                "thread-1",
                provider_thread.clone(),
            ),
            world.running_turn("thread-1", &provider_thread, 1, "native-turn"),
        ])
        .await;
    world.open("thread-1", &session).await;
    let detaching = tokio::spawn(world.manager.detach(detach_input(&session, "thread-1")));
    let is_attached = || {
        let entry = world.manager.manager.sessions.get(&session).unwrap();
        entry.is_attached("thread-1")
    };
    world.clock.adjust(PROVIDER_INTERRUPT_TIMEOUT_MS - 1).await;
    // A thread stays attached until its turns had their chance to stop.
    assert!(is_attached());
    world.clock.adjust(1).await;
    assert!(!is_attached());
    assert!(!detaching.is_finished());
    world.clock.adjust(UNLOAD_THREAD_TIMEOUT_MS).await;
    detaching.await.unwrap().unwrap();
    assert!(world.unloaded().is_empty());
    // The session has no threads left, so it goes once it was idle long enough.
    world.clock.adjust(59_999).await;
    assert!(world.manager.is_live(&session));
    world.clock.adjust(1).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn a_thread_that_comes_back_does_not_meet_the_unload_timer_it_left() {
    let world = shared_world();
    let session = derive::provider_session(INSTANCE);
    world.create_thread("thread-1").await;
    world.create_thread("thread-2").await;
    let runtime = world.open("thread-1", &session).await;
    world.open("thread-2", &session).await;
    let provider_thread = world.provider_thread("thread-1", &session, "native-1");
    let turn = world.turn_input("thread-1", &provider_thread, 1);
    runtime.start_turn(turn).await.unwrap();
    let provider_thread_id = provider_thread["id"].as_str().unwrap();
    let queue = world.events_of(&session);
    queue.offer(world.turn_terminal(provider_thread_id, 1));
    world.clock.adjust(500).await;
    world.detach(&session, "thread-1").await;
    world.open("thread-1", &session).await;
    world.clock.adjust(500).await;
    assert!(world.manager.is_live(&session));
    assert!(world.unloaded().is_empty());
}

#[tokio::test]
async fn names_the_other_threads_that_still_work_on_the_session() {
    let world = shared_world();
    let session = derive::provider_session(INSTANCE);
    let threads = [
        "thread-asking",
        "thread-idle",
        "thread-running",
        "thread-in-background",
        "thread-unreadable",
        "thread-asking-too",
    ];
    for thread_id in threads {
        world.create_thread(thread_id).await;
        world.open(thread_id, &session).await;
    }
    let run = |thread_id: &str, status: &str| {
        let run_id = derive::run(thread_id, 1);
        let completed_at = (status == "completed").then(|| world.now());
        let payload = json!({
            "id": run_id,
            "threadId": thread_id,
            "ordinal": 1,
            "providerInstanceId": INSTANCE,
            "modelSelection": model_selection(),
            "providerThreadId": null,
            "userMessageId": format!("message:{run_id}"),
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": status,
            "queuePosition": null,
            "requestedAt": world.now(),
            "startedAt": world.now(),
            "completedAt": completed_at,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        world.event("run.created", thread_id, payload)
    };
    let in_background = with(
        world.provider_thread("thread-in-background", &session, "native-thread"),
        [(
            "pendingBackgroundTasks",
            json!([{ "taskId": "dev-server", "kind": "command" }]),
        )],
    );
    world
        .write(vec![
            run("thread-asking", "running"),
            run("thread-idle", "completed"),
            run("thread-running", "running"),
            run("thread-in-background", "completed"),
            world.event(
                "provider-thread.updated",
                "thread-in-background",
                in_background,
            ),
            run("thread-unreadable", "completed"),
        ])
        .await;
    let damage = "UPDATE orchestration_v2_projection_runs SET payload_json = '{}' \
                  WHERE thread_id = 'thread-unreadable'";
    let damaged = world.projections.run(|sql| sql.execute(damage, []));
    assert_eq!(damaged.await.unwrap(), 1);
    let working = world
        .manager
        .other_working_threads(&session, "thread-asking");
    assert_eq!(
        working.await,
        [
            "thread-running",
            "thread-in-background",
            "thread-unreadable"
        ]
    );
    let of_no_session = world.manager.other_working_threads("unknown", "thread-1");
    assert!(of_no_session.await.is_empty());
}

#[tokio::test]
async fn only_a_detach_that_revokes_takes_the_credential_of_its_own_thread() {
    let world = shared_world();
    let session = derive::provider_session(INSTANCE);
    for thread_id in ["thread-1", "thread-2"] {
        world.create_thread(thread_id).await;
        world.open(thread_id, &session).await;
    }
    let credential_ids = || {
        let id = |thread_id| Some(world.mcp_sessions.read(thread_id)?.provider_session_id);
        ["thread-1", "thread-2"].map(id)
    };
    let recorded = || {
        let entry = world.manager.manager.sessions.get(&session).unwrap();
        let ids = entry.mcp_credential_id_by_thread;
        ["thread-1", "thread-2"].map(|thread_id| ids.get(thread_id).cloned())
    };
    let [first, second] = credential_ids();
    assert!(first.is_some() && second.is_some());
    assert_eq!(recorded(), [first.clone(), second.clone()]);
    let revoke = async |thread_id: &str| {
        let detached = world.manager.detach(DetachProviderSessionInput {
            revoke_mcp_credential: Some(true),
            ..detach_input(&session, thread_id)
        });
        detached.await.unwrap();
    };

    revoke("thread-1").await;
    assert_eq!(credential_ids(), [None, second.clone()]);
    assert_eq!(recorded(), [None, second.clone()]);

    // A workspace handoff keeps the credential, which a later revocation still finds.
    world.detach(&session, "thread-2").await;
    assert_eq!(credential_ids(), [None, second.clone()]);
    assert_eq!(recorded(), [None, second]);
    revoke("thread-2").await;
    assert_eq!(credential_ids(), [None, None]);
}
