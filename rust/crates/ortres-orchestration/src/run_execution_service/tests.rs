//! `RunExecutionService.test.ts`. A [`World`] stands in for every service and for the provider
//! session, and records what the run execution service does with them.

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2AppContextEntry,
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage, ProviderInteractionMode, RuntimeMode,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2EventSubscription,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot,
};
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::control_reads::{ProjectionStoreReadError, ProjectionStoreV2Error, ReadCause};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

use super::interrupt_lost_tool_calls::ProviderEventRoutingInput;
use super::*;
use crate::effect_outbox::PendingOrchestrationEffectV2;
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::write_effect::{
    ConditionalWriteResult, WriteIfRunCurrentInput, WriteIfUnchangedInput, WriteWithEffectsInput,
};
use crate::provider_commit_batch::{
    AfterFn, BoxError, CanBatchFn, ProcessFn, ProviderCommitBatch, StreamPriority,
};
use crate::provider_event_ingestor::{
    ProviderEventIngestInput, ProviderEventIngestorV2Error, ProviderEventIngestorV2Shape,
    ProviderEventPublishError,
};
use crate::run_finalization_service::RunFinalizationObserver;
use crate::thread_command_executor::{self, ThreadCommandExecutor};
use crate::turn_item_position_store::{TurnItemPositionStoreError, TurnItemPositionStoreV2Shape};

mod children;
mod idle_flush;
mod routing;
mod settling;
mod starting;

type RouteIdentity = ProviderEventRouteIdentity;

const DRIVER: &str = "codex";
const AT: &str = "2026-07-21T12:00:00.000Z";
/// The wall clock when a test starts.
const START_MS: i64 = 1_784_635_200_000;

/// A `Deferred<void>`.
#[derive(Clone)]
struct Latch(Arc<watch::Sender<bool>>);

impl Latch {
    fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    fn open(&self) {
        self.0.send_replace(true);
    }

    fn is_open(&self) -> bool {
        *self.0.borrow()
    }

    fn wait_forever(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut opened = self.0.subscribe();
        async move {
            opened.wait_for(|open| *open).await.unwrap();
        }
    }

    /// Fails the test once nothing opens it: the clock is paused, so an idle runtime gets there at
    /// once.
    fn wait(&self) -> impl Future<Output = ()> + Send + use<> {
        let opened = tokio::time::timeout(Duration::from_secs(600), self.wait_forever());
        async move { opened.await.expect("the test waits for nothing") }
    }
}

type Hook<I, O> = Arc<dyn Fn(I) -> BoxFuture<'static, O> + Send + Sync>;

fn hook<I, O, F>(run: impl Fn(I) -> F + Send + Sync + 'static) -> Hook<I, O>
where
    F: Future<Output = O> + Send + 'static,
{
    Arc::new(move |input| Box::pin(run(input)))
}

fn load<T, F>(run: impl Fn() -> F + Send + Sync + 'static) -> Load<T>
where
    F: Future<Output = T> + Send + 'static,
{
    Arc::new(move || Box::pin(run()))
}

/// A `load` whose answer needs no waiting.
fn answers<T: 'static + Send>(answer: impl Fn() -> T + Send + Sync + 'static) -> Load<T> {
    Arc::new(move || {
        let answer = answer();
        Box::pin(async move { answer })
    })
}

/// `BackgroundScenarioIds`.
#[derive(Debug, Clone)]
struct Ids {
    thread: String,
    child_thread: String,
    run: String,
    attempt: String,
    provider_thread: String,
    root_turn: String,
    root_node: String,
    item: String,
    child_item: String,
    subagent_node: String,
}

fn scenario_ids(key: &str) -> Ids {
    Ids {
        thread: format!("thread:{key}"),
        child_thread: format!("thread:{key}:child"),
        run: format!("run:{key}"),
        attempt: format!("attempt:{key}"),
        provider_thread: format!("provider-thread:{key}"),
        root_turn: format!("provider-turn:{key}"),
        root_node: format!("node:{key}"),
        item: format!("turn-item:{key}"),
        child_item: format!("turn-item:{key}:child"),
        subagent_node: format!("node:{key}:subagent"),
    }
}

impl Ids {
    fn created(&self, child: &str, parent: &str) -> Value {
        json!({
            "type": "app_thread.created",
            "driver": DRIVER,
            "appThread": {
                "id": child,
                "lineage": {
                    "parentThreadId": parent,
                    "relationshipToParent": "subagent",
                    "rootThreadId": self.thread,
                },
            },
        })
    }

    /// `childThreadCreatedEvent`.
    fn child_thread_created(&self) -> Value {
        self.created(&self.child_thread, &self.thread)
    }

    /// `childBackgroundTurnItemEvent`.
    fn child_background_item(&self, status: &str, ordinal: u64) -> Value {
        turn_item_updated(&json!({
            "id": self.child_item,
            "threadId": self.child_thread,
            "runId": null,
            "providerTurnId": null,
            "ordinal": ordinal,
            "type": "command_execution",
            "status": status,
        }))
    }

    /// `backgroundTurnItemEvent`.
    fn background_item(&self, item_type: &str, status: &str, ordinal: u64) -> Value {
        turn_item_updated(&json!({
            "id": self.item,
            "threadId": self.thread,
            "runId": self.run,
            "providerTurnId": self.root_turn,
            "ordinal": ordinal,
            "type": item_type,
            "status": status,
        }))
    }

    /// `subagentEvent`.
    fn subagent(&self, status: &str) -> Value {
        subagent_updated(&json!({
            "id": self.subagent_node,
            "threadId": self.thread,
            "runId": self.run,
            "status": status,
        }))
    }

    /// `subagentEvent`, linked to a child thread.
    fn native_subagent(&self, provider_thread_id: Option<&str>) -> Value {
        let subagent = with(
            self.subagent("running")["subagent"].clone(),
            [
                ("origin", json!("provider_native")),
                ("childThreadId", json!(self.child_thread)),
                ("providerThreadId", json!(provider_thread_id)),
            ],
        );
        subagent_updated(&subagent)
    }

    /// `makeRunOwnedSubagentFixture`.
    fn run_owned_subagent(&self) -> Value {
        json!({
            "id": self.subagent_node,
            "threadId": self.thread,
            "runId": self.run,
            "parentNodeId": self.root_node,
            "origin": "provider_native",
            "createdBy": "agent",
            "driver": DRIVER,
            "providerInstanceId": "codex",
            "providerThreadId": null,
            "childThreadId": self.child_thread,
            "nativeTaskRef": self.native_task(),
            "prompt": "hold",
            "title": "Live-test subagent hold",
            "model": null,
            "status": "running",
            "result": null,
            "startedAt": AT,
            "completedAt": null,
            "updatedAt": AT,
        })
    }

    fn native_task(&self) -> Value {
        json!({
            "driver": DRIVER,
            "nativeId": format!("task:{}", self.subagent_node),
            "strength": "strong",
        })
    }

    /// `makeRunOwnedSubagentTurnItemFixture`.
    fn run_owned_subagent_item(&self) -> Value {
        json!({
            "id": self.item,
            "threadId": self.thread,
            "runId": self.run,
            "nodeId": self.subagent_node,
            "providerThreadId": self.provider_thread,
            "providerTurnId": self.root_turn,
            "nativeItemRef": self.native_task(),
            "parentItemId": null,
            "ordinal": 3,
            "status": "running",
            "title": "Live-test subagent hold",
            "startedAt": AT,
            "completedAt": null,
            "updatedAt": AT,
            "type": "subagent",
            "subagentId": self.subagent_node,
            "origin": "provider_native",
            "driver": DRIVER,
            "providerInstanceId": "codex",
            "childThreadId": self.child_thread,
            "prompt": "hold",
            "result": null,
        })
    }

    /// `makeLinkedChildTurnItemFixture`.
    fn linked_child_item(&self, item_type: &str) -> Value {
        let base = json!({
            "id": self.child_item,
            "threadId": self.child_thread,
            "runId": null,
            "nodeId": format!("{}:child-root", self.subagent_node),
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 1,
            "status": "running",
            "title": "Working",
            "startedAt": AT,
            "completedAt": null,
            "updatedAt": AT,
            "type": item_type,
        });
        if item_type == "assistant_message" {
            return with(
                base,
                [
                    ("messageId", json!(format!("{}:message", self.child_item))),
                    ("text", json!("partial response")),
                    ("streaming", json!(true)),
                ],
            );
        }
        with(base, [("input", json!("sleep 300"))])
    }

    /// `makeRunOwnedSubagentNodeFixture`.
    fn run_owned_subagent_node(&self) -> Value {
        json!({
            "id": self.subagent_node,
            "threadId": self.thread,
            "runId": self.run,
            "parentNodeId": self.root_node,
            "rootNodeId": self.root_node,
            "kind": "subagent",
            "status": "running",
            "countsForRun": false,
            "providerThreadId": self.provider_thread,
            "providerTurnId": self.root_turn,
            "nativeItemRef": self.native_task(),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": AT,
            "completedAt": null,
        })
    }

    /// `makeRunOwnedSubagentChildNodeFixture`.
    fn run_owned_subagent_child_node(&self) -> Value {
        let id = format!("{}:child-root", self.subagent_node);
        json!({
            "id": id,
            "threadId": self.child_thread,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": id,
            "kind": "root_turn",
            "status": "running",
            "countsForRun": false,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": AT,
            "completedAt": null,
        })
    }

    /// `rootTerminalEvent`.
    fn terminal(&self, status: &str) -> Value {
        self.terminal_of(&self.root_turn, status)
    }

    fn terminal_of(&self, provider_turn_id: &str, status: &str) -> Value {
        let common = json!({
            "type": "turn.terminal",
            "driver": DRIVER,
            "providerThreadId": self.provider_thread,
            "providerTurnId": provider_turn_id,
            "runOrdinal": 1,
            "threadDisposition": "reusable",
            "status": status,
            "failure": null,
        });
        if status != "failed" {
            return common;
        }
        let failure = json!({
            "class": "provider_error",
            "message": "Provider failed",
            "code": null,
            "retryable": null,
        });
        with(
            common,
            [("failureItemOrdinal", json!(101)), ("failure", failure)],
        )
    }

    /// A failed root terminal whose children go on.
    fn failed_with_live_children(&self) -> Value {
        with(
            self.terminal("failed"),
            [("childTurnsContinue", json!(true))],
        )
    }

    /// The root turn, as the provider reports it.
    fn root_turn(&self, status: &str, completed_at: Option<&str>) -> Value {
        json!({
            "type": "provider_turn.updated",
            "driver": DRIVER,
            "providerTurn": {
                "id": self.root_turn,
                "providerThreadId": self.provider_thread,
                "nodeId": self.root_node,
                "runAttemptId": self.attempt,
                "nativeTurnRef": null,
                "ordinal": 1,
                "status": status,
                "startedAt": AT,
                "completedAt": completed_at,
            },
        })
    }

    /// A turn on a child's provider thread.
    fn child_turn(&self, provider_thread_id: &str, status: &str) -> Value {
        json!({
            "type": "provider_turn.updated",
            "driver": DRIVER,
            "threadId": self.child_thread,
            "providerTurn": {
                "id": format!("{}:child", self.root_turn),
                "providerThreadId": provider_thread_id,
                "runAttemptId": null,
                "ordinal": 2,
                "status": status,
            },
        })
    }
}

fn subagent_updated(subagent: &Value) -> Value {
    json!({ "type": "subagent.updated", "driver": DRIVER, "subagent": subagent })
}

fn node_updated(node: &Value) -> Value {
    json!({ "type": "node.updated", "driver": DRIVER, "node": node })
}

fn turn_item_updated(item: &Value) -> Value {
    json!({ "type": "turn_item.updated", "driver": DRIVER, "turnItem": item })
}

/// The event with `changes` made to the entity under `key`.
fn changed<const N: usize>(event: &Value, key: &str, changes: [(&str, Value); N]) -> Value {
    with(event.clone(), [(key, with(event[key].clone(), changes))])
}

/// `rootAppThread`.
fn root_app_thread(id: &str) -> Value {
    json!({
        "id": id,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
    })
}

fn provider_event(event: Value) -> ProviderAdapterV2Event {
    serde_json::from_value(event).expect("a provider event")
}

fn events(events: impl IntoIterator<Item = Value>) -> ProviderAdapterV2EventStream {
    let events: Vec<_> = events.into_iter().map(provider_event).collect();
    stream::iter(events).map(Ok).boxed()
}

/// The stream goes on with `next` once `ready` is there.
fn after(
    ready: impl Future<Output = ()> + Send + 'static,
    next: ProviderAdapterV2EventStream,
) -> ProviderAdapterV2EventStream {
    stream::once(ready)
        .map(move |()| ())
        .flat_map({
            let next = Mutex::new(Some(next));
            move |()| next.lock().unwrap().take().expect("one stream")
        })
        .boxed()
}

/// An event stream the adapter failed because its process exited.
fn process_exited() -> ProviderAdapterV2EventStream {
    failed_stream(None, None)
}

fn failed_stream(
    detached_thread_id: Option<&str>,
    raised_by_t3: Option<bool>,
) -> ProviderAdapterV2EventStream {
    stream::iter([Err(ProviderAdapterV2Error::EventStream {
        driver: DRIVER.to_owned(),
        provider_session_id: "session:exited".to_owned(),
        detached_thread_id: detached_thread_id.map(str::to_owned),
        raised_by_t3,
    })])
    .boxed()
}

fn interrupt_failed(input: &ProviderAdapterV2InterruptInput) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Interrupt {
        driver: DRIVER.to_owned(),
        provider_thread_id: field(&input.provider_thread, "id").to_owned(),
        provider_turn_id: input.provider_turn_id.clone(),
    }
}

/// A `ProviderEventPublishError`.
fn publish_error(cause: Value) -> ProviderEventIngestorV2Error {
    let error = ProviderEventPublishError::new("session:test", 1.0, Some(cause));
    ProviderEventIngestorV2Error::Publish(error)
}

fn disk_full() -> ProviderEventIngestorV2Error {
    publish_error(json!({ "name": "Error", "message": "SQLITE_FULL: database or disk is full" }))
}

fn store_unavailable() -> ProjectionStoreV2Error {
    ProjectionStoreV2Error::Read(ProjectionStoreReadError {
        thread_id: "thread:unavailable".to_owned(),
        cause: ReadCause::Rejected,
    })
}

/// What a test replaces. The rest answers as the TypeScript test's default mocks do.
struct Mocks {
    capture_baseline: Hook<CaptureBaselineInput, Result<(), BoxError>>,
    get_settings: Hook<(), Result<ServerSettings, BoxError>>,
    app_context: Hook<(), Vec<ProviderAdapterV2AppContextEntry>>,
    agent_profile: Hook<Option<String>, Vec<ProviderAdapterV2AppContextEntry>>,
    refresh_after_turn: Hook<(), ()>,
    /// How many events the write stored.
    ingest: Hook<ProviderEventIngestInput, Result<usize, ProviderEventIngestorV2Error>>,
    /// `beforeTerminalWrite`: whether the guarded write finds the run current.
    before_guarded_write: Hook<WriteIfRunCurrentInput, Result<bool, EventSinkWriteError>>,
    on_unguarded_write: Hook<Vec<Value>, ()>,
    /// `settleStored`.
    settle_stored: fn(UnsettledWork) -> UnsettledWork,
    /// Consumes through the real commit coordinator, as the event sink does.
    coordinator: Option<ProviderCommitBatch>,
    /// What consuming the events ends with, in place of consuming them.
    consumed: Option<BoxError>,
    /// `false` leaves the session without `subscribeEvents`.
    subscribes: bool,
    start_turn: Hook<ProviderAdapterV2TurnInput, Result<(), ProviderAdapterV2Error>>,
    resume_turn: Option<Hook<ProviderAdapterV2ResumeTurnInput, Result<(), ProviderAdapterV2Error>>>,
    compact_thread: Option<Hook<ProviderAdapterV2TurnInput, Result<(), ProviderAdapterV2Error>>>,
    interrupt_turn: Hook<ProviderAdapterV2InterruptInput, Result<(), ProviderAdapterV2Error>>,
    pending_background_work: Option<Hook<Value, bool>>,
    /// The wall clock, from the time since the test started.
    wall_clock: fn(i64) -> i64,
}

impl Default for Mocks {
    fn default() -> Self {
        Self {
            capture_baseline: hook(|_| async { Ok(()) }),
            get_settings: hook(|()| async {
                Ok(ServerSettings::from_iter([(
                    "responseStreamingMode".to_owned(),
                    json!("paragraph"),
                )]))
            }),
            app_context: hook(|()| async { Vec::new() }),
            agent_profile: hook(|_| async { Vec::new() }),
            refresh_after_turn: hook(|()| async {}),
            ingest: hook(|_| async { Ok(0) }),
            before_guarded_write: hook(|_| async { Ok(true) }),
            on_unguarded_write: hook(|_| async {}),
            settle_stored: |work| work,
            coordinator: None,
            consumed: None,
            subscribes: true,
            start_turn: hook(|_| async { Ok(()) }),
            resume_turn: None,
            compact_thread: None,
            interrupt_turn: hook(|_| async { Ok(()) }),
            pending_background_work: None,
            wall_clock: |elapsed| elapsed,
        }
    }
}

#[derive(Default)]
struct Recorded {
    /// `observed` of `captureRootRunTermination`: settled runs and refreshes.
    observed: Vec<String>,
    /// `observed` of `runBackgroundItemScenario`: stored items and subagents, and the root's end.
    timeline: Vec<String>,
    /// The domain events of every committed write.
    final_events: Vec<Value>,
    submitted_effects: Vec<PendingOrchestrationEffectV2>,
    committed_effects: Vec<PendingOrchestrationEffectV2>,
    guarded_writes: Vec<WriteIfRunCurrentInput>,
    ingested: Vec<ProviderEventIngestInput>,
    /// The turn items a position was taken for.
    allocated: Vec<String>,
    /// Threads an agent works in, for the preview browser.
    active_threads: Vec<String>,
    interrupts: Vec<ProviderAdapterV2InterruptInput>,
    turns: Vec<ProviderAdapterV2TurnInput>,
    /// When the thread's MCP credential was touched, in milliseconds from the start.
    touches: Vec<i64>,
    closes: usize,
    /// The rows the provider's events stored.
    subagents: Records,
    nodes: Records,
    turn_items: Records,
}

struct World {
    key: String,
    ids: Ids,
    mocks: Mocks,
    events: Mutex<Option<ProviderAdapterV2EventStream>>,
    provider_session: Value,
    recorded: Mutex<Recorded>,
    /// Opens when the event subscription closes: the run's events are no longer consumed.
    closed: Latch,
    thread_commands: Arc<ThreadCommandExecutor>,
    started: Instant,
    this: std::sync::Weak<World>,
}

impl World {
    fn new(key: &str, mocks: Mocks, events: ProviderAdapterV2EventStream) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            key: key.to_owned(),
            ids: scenario_ids(key),
            mocks,
            events: Mutex::new(Some(events)),
            provider_session: Value::Null,
            recorded: Mutex::default(),
            closed: Latch::new(),
            thread_commands: Arc::new(thread_command_executor::make()),
            started: Instant::now(),
            this: this.clone(),
        })
    }

    fn recorded(&self) -> MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap()
    }

    fn elapsed(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap()
    }

    fn is_active(&self, thread_id: &str) -> bool {
        (self.recorded().active_threads.iter()).any(|active| active == thread_id)
    }

    fn observed(&self) -> Vec<String> {
        self.recorded().observed.clone()
    }

    fn timeline(&self) -> Vec<String> {
        self.recorded().timeline.clone()
    }

    fn final_events(&self) -> Vec<Value> {
        self.recorded().final_events.clone()
    }

    /// The payloads of committed events of a type.
    fn payloads(&self, event_type: &str) -> Vec<Value> {
        (self.recorded().final_events.iter())
            .filter(|event| event["type"] == event_type)
            .map(|event| event["payload"].clone())
            .collect()
    }

    /// The statuses committed for an entity.
    fn statuses(&self, event_type: &str, id: &str) -> Vec<String> {
        (self.payloads(event_type).iter())
            .filter(|payload| payload["id"] == id)
            .map(|payload| status(payload).to_owned())
            .collect()
    }

    fn written_item_types(&self) -> Vec<String> {
        (self.payloads("turn-item.updated").iter())
            .map(|item| field(item, "type").to_owned())
            .collect()
    }

    /// The message of the error item the run ended with.
    fn failure_message(&self) -> String {
        let items = self.payloads("turn-item.updated");
        let error = items.iter().find(|item| item["type"] == "error");
        field(&error.expect("an error item")["failure"], "message").to_owned()
    }

    fn service(self: &Arc<Self>) -> RunExecutionServiceV2 {
        let world = Arc::clone(self);
        layer(RunExecutionServices {
            checkpoint_service: self.clone(),
            event_sink: self.clone(),
            provider_event_ingestor: self.clone(),
            server_settings: self.clone(),
            mcp_app_model_context: self.clone(),
            agent_profiles: self.clone(),
            preview_agent_activity: self.clone(),
            mcp_sessions: self.clone(),
            turn_item_positions: self.clone(),
            finalization_observer: self.clone(),
            thread_commands: Arc::clone(&self.thread_commands),
            now: Arc::new(move || START_MS + (world.mocks.wall_clock)(world.elapsed())),
        })
    }

    /// The input of a first run that nothing else works on.
    fn input(self: &Arc<Self>) -> RunExecutionServiceV2StartRootRunInput {
        let ids = &self.ids;
        RunExecutionServiceV2StartRootRunInput {
            command_id: format!("command:{}", self.key),
            app_thread: root_app_thread(&ids.thread),
            provider_session_id: format!("session:{}", self.key),
            session: self.clone(),
            run: json!({
                "id": ids.run,
                "threadId": ids.thread,
                "ordinal": 1,
                "providerInstanceId": "codex",
            }),
            root_node: json!({ "id": ids.root_node, "providerTurnId": ids.root_turn }),
            checkpoint_scope: json!({ "id": format!("checkpoint-scope:{}", self.key) }),
            provider_thread: json!({ "id": ids.provider_thread, "driver": DRIVER }),
            attempt: json!({ "id": ids.attempt, "providerTurnId": ids.root_turn }),
            attempt_id: ids.attempt.clone(),
            baseline: None,
            provider_turn_ordinal: 1,
            native_thread_has_turns: None,
            resume: None,
            load_inherited_background_turn_items: None,
            related_thread_ids: Vec::new(),
            related_provider_thread_ids: Vec::new(),
            should_start_provider_turn: None,
            should_finalize_run: None,
            has_unpaired_run_interrupt_request: None,
            load_run_interrupt_reason: None,
            has_workspace_moved: None,
            load_dropped_inline_handoffs: None,
            load_unsettled_work: None,
            message: ProviderAdapterV2TurnMessage {
                message_id: format!("message:{}", self.key),
                text: "Start the work.".to_owned(),
                attachments: Vec::new(),
                created_by: OrchestrationV2Actor::User,
                creation_source: OrchestrationV2CreationSource::Web,
                scheduled_task_id: None,
                sender_thread_id: None,
            },
            model_selection: ModelSelection {
                instance_id: "codex".to_owned(),
                model: "gpt-5.4".to_owned(),
                options: None,
            },
            runtime_policy: ProviderAdapterV2RuntimePolicy {
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: ProviderInteractionMode::Default,
                cwd: None,
                approval_policy: Some(json!("never")),
                sandbox_policy: None,
                max_runtime_mode: None,
                workspace: None,
            },
        }
    }

    /// The input of `captureRootRunTermination`: the run is this attempt's to settle, and the
    /// stored rows can be read back.
    fn settling_input(self: &Arc<Self>) -> RunExecutionServiceV2StartRootRunInput {
        let world = Arc::clone(self);
        RunExecutionServiceV2StartRootRunInput {
            should_finalize_run: Some(answers(|| Ok(true))),
            load_unsettled_work: Some(Arc::new(move |thread_id, _| {
                let work = world.unsettled_work(&thread_id);
                Box::pin(async move { Ok(work) })
            })),
            ..self.input()
        }
    }

    fn unsettled_work(&self, thread_id: &str) -> UnsettledWork {
        let recorded = self.recorded();
        let of_thread = |records: &Records| -> Vec<Value> {
            (records.values())
                .filter(|row| row["threadId"] == thread_id)
                .cloned()
                .collect()
        };
        (self.mocks.settle_stored)(UnsettledWork {
            subagents: of_thread(&recorded.subagents),
            nodes: of_thread(&recorded.nodes),
            turn_items: of_thread(&recorded.turn_items),
        })
    }

    /// Runs `input` until its events are no longer consumed.
    async fn run(self: &Arc<Self>, input: RunExecutionServiceV2StartRootRunInput) {
        let service = self.service();
        service.start_root_run(input).await.unwrap();
        self.closed.wait().await;
    }

    fn commit(&self, written: &[Value]) {
        let mut recorded = self.recorded();
        for event in written {
            if event["type"] == "run.updated" {
                let status = status(&event["payload"]).to_owned();
                recorded.observed.push(format!("run:{status}"));
                recorded.timeline.push("root-finalized".to_owned());
            }
        }
        recorded.final_events.extend(written.iter().cloned());
    }

    /// Committed only against the row that was read, as the real conditional writes are.
    fn commit_if_unchanged(
        &self,
        stored: Option<Value>,
        input: &WriteIfUnchangedInput,
    ) -> ConditionalWriteResult {
        let committed = stored.as_ref() == Some(&input.expected);
        if committed {
            self.commit(&input.events);
        }
        ConditionalWriteResult {
            committed,
            stored_events: Vec::new(),
        }
    }
}

/// `runBackgroundItemScenario`: what became of the run's items, once its events are consumed.
async fn background_scenario(
    key: &str,
    mocks: Mocks,
    provider_events: ProviderAdapterV2EventStream,
) -> Vec<String> {
    let world = World::new(key, mocks, provider_events);
    world.run(world.input()).await;
    world.timeline()
}

impl RunExecutionCheckpoints for World {
    fn capture_baseline(&self, input: CaptureBaselineInput) -> BoxFuture<'_, Result<(), BoxError>> {
        (self.mocks.capture_baseline)(input)
    }
}

impl RunExecutionServerSettings for World {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        (self.mocks.get_settings)(())
    }
}

impl RunExecutionMcpAppModelContext for World {
    fn for_provider<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        (self.mocks.app_context)(())
    }
}

impl RunExecutionAgentProfiles for World {
    fn agent_profile_model_context<'a>(
        &'a self,
        profile_id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        (self.mocks.agent_profile)(profile_id.map(str::to_owned))
    }
}

impl RunExecutionPreviewAgentActivity for World {
    fn begin(&self, thread_id: &str) -> Box<dyn FnOnce() + Send> {
        let thread_id = thread_id.to_owned();
        self.recorded().active_threads.push(thread_id.clone());
        let world = self.this.upgrade().unwrap();
        Box::new(move || {
            let mut recorded = world.recorded();
            let active = recorded.active_threads.iter();
            let index = active.rev().position(|active| *active == thread_id);
            recorded.active_threads.remove(index.expect("ended once"));
        })
    }
}

impl RunExecutionMcpSessions for World {
    fn touch_active_mcp_thread(&self, thread_id: &str) -> BoxFuture<'static, ()> {
        assert_eq!(thread_id, self.ids.thread);
        let elapsed = self.elapsed();
        self.recorded().touches.push(elapsed);
        Box::pin(async {})
    }
}

impl RunFinalizationObserver for World {
    fn refresh_after_turn<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, ()> {
        let refreshed = "pull-requests-refreshed".to_owned();
        self.recorded().observed.push(refreshed);
        (self.mocks.refresh_after_turn)(())
    }
}

impl TurnItemPositionStoreV2Shape for World {
    fn allocate(
        &self,
        _thread_id: &str,
        turn_item_id: &str,
        _run_id: Option<&str>,
        _run_ordinal: Option<i64>,
        _placement: Option<&str>,
        _keep_existing: bool,
    ) -> Result<i64, TurnItemPositionStoreError> {
        self.recorded().allocated.push(turn_item_id.to_owned());
        Ok(1)
    }

    fn normalize(
        &self,
        _item: &Value,
        _run_ordinal: Option<i64>,
    ) -> Result<Value, TurnItemPositionStoreError> {
        panic!("not mocked")
    }
}

impl ProviderEventIngestorV2Shape for World {
    fn normalize(
        &self,
        _input: &ProviderEventIngestInput,
    ) -> BoxFuture<'static, Result<Vec<Value>, ProviderEventIngestorV2Error>> {
        panic!("not mocked")
    }

    fn ingest_normalized(
        &self,
        input: &ProviderEventIngestInput,
    ) -> BoxFuture<'static, Result<Vec<Value>, ProviderEventIngestorV2Error>> {
        let world = self.this.upgrade().unwrap();
        let input = input.clone();
        let event = input.event.clone();
        let write = async move {
            {
                let mut recorded = world.recorded();
                let recorded = &mut *recorded;
                recorded.ingested.push(input.clone());
                for (event_type, key, records) in [
                    ("subagent.updated", "subagent", &mut recorded.subagents),
                    ("node.updated", "node", &mut recorded.nodes),
                    ("turn_item.updated", "turnItem", &mut recorded.turn_items),
                ] {
                    if event["type"] == event_type {
                        let row = event[key].clone();
                        records.insert(field(&row, "id").to_owned(), row);
                    }
                }
            }
            let stored = (world.mocks.ingest)(input).await?;
            let entry = match field(&event, "type") {
                "turn_item.updated" => Some(("turn_item", &event["turnItem"])),
                "subagent.updated" => Some(("subagent", &event["subagent"])),
                _ => None,
            };
            if let Some((name, entity)) = entry {
                let entry = format!("{name}:{}", status(entity));
                world.recorded().timeline.push(entry);
            }
            // Only the count of stored events matters to the run.
            Ok(vec![json!({}); stored])
        };
        match self.mocks.coordinator.clone() {
            None => Box::pin(write),
            // A write outside a batch waits for queued snapshots, as the event sink's does.
            Some(coordinator) => Box::pin(async move {
                let write = async move { Ok(write.await) };
                (coordinator.barrier(write, None).await).expect("an open coordinator")
            }),
        }
    }
}

impl RunExecutionEventSink for World {
    fn consume_provider_events(
        &self,
        mut source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        can_batch: CanBatchFn,
        priority: Option<StreamPriority>,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async move {
            if let Some(error) = &self.mocks.consumed {
                return Err(Arc::clone(error));
            }
            if let Some(coordinator) = &self.mocks.coordinator {
                let consumed = coordinator.consume(source, process, after, can_batch, priority);
                return consumed.await;
            }
            while let Some(event) = source.next().await {
                process(event?).await?;
                if after().await? {
                    break;
                }
            }
            Ok(())
        })
    }

    fn write_with_effects(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, EventSinkWriteError>> {
        Box::pin(async move {
            {
                let mut recorded = self.recorded();
                let effects = &input.effects;
                recorded.submitted_effects.extend(effects.iter().cloned());
                recorded.committed_effects.extend(effects.iter().cloned());
            }
            self.commit(&input.events);
            (self.mocks.on_unguarded_write)(input.events).await;
            Ok(Vec::new())
        })
    }

    fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> BoxFuture<'_, Result<ConditionalWriteResult, EventSinkWriteError>> {
        Box::pin(async move {
            {
                let mut recorded = self.recorded();
                recorded.guarded_writes.push(input.clone());
                let effects = input.effects.iter().cloned();
                recorded.submitted_effects.extend(effects);
            }
            let committed = (self.mocks.before_guarded_write)(input.clone()).await?;
            if committed {
                self.recorded().committed_effects.extend(input.effects);
                self.commit(&input.events);
            }
            Ok(ConditionalWriteResult {
                committed,
                stored_events: Vec::new(),
            })
        })
    }

    fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> BoxFuture<'_, Result<ConditionalWriteResult, EventSinkWriteError>> {
        let id = field(&input.expected, "id");
        let stored = self.recorded().turn_items.get(id).cloned();
        let result = self.commit_if_unchanged(stored, &input);
        Box::pin(async move { Ok(result) })
    }

    fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> BoxFuture<'_, Result<ConditionalWriteResult, EventSinkWriteError>> {
        let id = field(&input.expected, "id");
        let stored = self.recorded().subagents.get(id).cloned();
        let result = self.commit_if_unchanged(stored, &input);
        Box::pin(async move { Ok(result) })
    }
}

type Adapted<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

impl ProviderAdapterV2SessionRuntime for World {
    fn instance_id(&self) -> &str {
        "codex"
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn provider_session_id(&self) -> &str {
        &self.key
    }

    fn provider_session(&self) -> &Value {
        &self.provider_session
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        let events = self.events.lock().unwrap().take();
        events.expect("events are read once")
    }

    fn subscribe_events(&self) -> Option<Adapted<ProviderAdapterV2EventSubscription>> {
        if !self.mocks.subscribes {
            return None;
        }
        let events = self.events();
        let world = self.this.upgrade().unwrap();
        let close = move || -> BoxFuture<'static, ()> {
            let world = Arc::clone(&world);
            Box::pin(async move {
                assert!(
                    !world.is_active(&world.ids.thread),
                    "the preview turn ends first"
                );
                world.recorded().closes += 1;
                world.closed.open();
            })
        };
        Some(Box::pin(async move {
            Ok(ProviderAdapterV2EventSubscription {
                events,
                close: Box::new(close),
            })
        }))
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: Value,
        options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        assert_eq!(options, None);
        let pending = self.mocks.pending_background_work.as_ref();
        pending.map(|pending| pending(provider_thread))
    }

    fn ensure_thread(&self, _input: ProviderAdapterV2EnsureThreadInput) -> Adapted<Value> {
        panic!("not mocked")
    }

    fn resume_thread(&self, _input: ProviderAdapterV2ResumeThreadInput) -> Adapted<Value> {
        panic!("not mocked")
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Adapted<()> {
        self.recorded().turns.push(input.clone());
        (self.mocks.start_turn)(input)
    }

    fn resume_turn(&self, input: ProviderAdapterV2ResumeTurnInput) -> Option<Adapted<()>> {
        (self.mocks.resume_turn.as_ref()).map(|resume| resume(input))
    }

    fn compact_thread(&self, input: ProviderAdapterV2TurnInput) -> Option<Adapted<()>> {
        (self.mocks.compact_thread.as_ref()).map(|compact| compact(input))
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Adapted<()> {
        panic!("not mocked")
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Adapted<()> {
        self.recorded().interrupts.push(input.clone());
        (self.mocks.interrupt_turn)(input)
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Adapted<()> {
        panic!("not mocked")
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Adapted<ProviderAdapterV2ThreadSnapshot> {
        panic!("not mocked")
    }

    fn rollback_thread(
        &self,
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Adapted<ProviderAdapterV2ThreadSnapshot> {
        panic!("not mocked")
    }

    fn fork_thread(&self, _input: ProviderAdapterV2ForkThreadInput) -> Adapted<Value> {
        panic!("not mocked")
    }
}
