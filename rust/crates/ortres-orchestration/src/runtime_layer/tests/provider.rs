//! A provider whose turns end at once with an answer, or when a case ends them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::future::BoxFuture;
use futures::stream;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::*;
use serde_json::{Value, json};

use super::AT;
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::services::provider;

const INSTANCE: &str = "codex";
/// Another account of the same provider.
pub(super) const ALTERNATE: &str = "codex_alternate";
const DRIVER: &str = "codex";

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

/// What the provider was asked.
#[derive(Default)]
pub(super) struct Seen {
    pub(super) opened: Mutex<usize>,
    pub(super) prompts: Mutex<Vec<String>>,
    pub(super) unloaded: Mutex<Vec<String>>,
    pub(super) deleted: Mutex<Vec<String>>,
    pub(super) steers: Mutex<Vec<String>>,
    pub(super) interrupted: Mutex<Vec<String>>,
    pub(super) rollbacks: Mutex<Vec<ProviderAdapterV2RollbackThreadInput>>,
    pub(super) fails_rollback: AtomicBool,
    /// Turns run until [`Seen::finish`] or an interrupt.
    holds_turns: AtomicBool,
    running: Mutex<Vec<Turn>>,
    /// The turns of processes that are gone. They keep their streams open: nothing ends them.
    lost: Mutex<Vec<Turn>>,
}

impl Seen {
    pub(super) fn hold_turns(&self) {
        self.holds_turns.store(true, Ordering::SeqCst);
    }

    /// The texts of the prompts of all turns, in order.
    pub(super) fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    /// Ends the only running turn with an answer.
    pub(super) fn finish(&self) {
        let mut running = self.running.lock().unwrap();
        assert_eq!(running.len(), 1);
        running.remove(0).complete();
    }

    pub(super) fn lose_turns(&self) {
        let running = std::mem::take(&mut *self.running.lock().unwrap());
        self.lost.lock().unwrap().extend(running);
    }
}

/// A turn that the provider accepted.
struct Turn {
    input: ProviderAdapterV2TurnInput,
    record: Value,
    events: UnboundedSender<ProviderAdapterV2Event>,
}

struct AnsweringAdapter {
    instance_id: &'static str,
    seen: Arc<Seen>,
}

/// The adapters of both instances.
pub(super) fn adapters(seen: &Arc<Seen>) -> Vec<Arc<dyn ProviderAdapterV2>> {
    let instances = [INSTANCE, ALTERNATE].into_iter();
    let adapters = instances.map(|instance_id| -> Arc<dyn ProviderAdapterV2> {
        let seen = Arc::clone(seen);
        Arc::new(AnsweringAdapter { instance_id, seen })
    });
    adapters.collect()
}

impl ProviderAdapterV2 for AnsweringAdapter {
    fn instance_id(&self) -> &str {
        self.instance_id
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn get_capabilities(&self) -> Answer<Value> {
        let capabilities = provider(INSTANCE).unwrap()["capabilities"].clone();
        Box::pin(async move { Ok(capabilities) })
    }

    fn plan_selection_transition(&self, _input: Value) -> Answer<Value> {
        Box::pin(async { Ok(json!({ "type": "apply_on_next_turn" })) })
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Answer<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        *self.seen.opened.lock().unwrap() += 1;
        let (events, received) = unbounded();
        let session: Arc<dyn ProviderAdapterV2SessionRuntime> = Arc::new(AnsweringSession {
            seen: Arc::clone(&self.seen),
            instance_id: self.instance_id,
            session: json!({
                "id": input.provider_session_id,
                "driver": DRIVER,
                "providerInstanceId": self.instance_id,
                "status": "ready",
                "cwd": input.runtime_policy.cwd,
                "model": "gpt-5.4",
                "capabilities": provider(INSTANCE).unwrap()["capabilities"],
                "createdAt": AT,
                "updatedAt": AT,
                "lastError": null,
            }),
            id: input.provider_session_id,
            events,
            received: Mutex::new(Some(received)),
        });
        Box::pin(async move { Ok(session) })
    }

    fn delete_native_thread(&self, native_thread_id: String) -> Option<Answer<()>> {
        self.seen.deleted.lock().unwrap().push(native_thread_id);
        Some(Box::pin(async { Ok(()) }))
    }
}

struct AnsweringSession {
    seen: Arc<Seen>,
    instance_id: &'static str,
    id: String,
    session: Value,
    events: UnboundedSender<ProviderAdapterV2Event>,
    received: Mutex<Option<UnboundedReceiver<ProviderAdapterV2Event>>>,
}

impl Turn {
    fn start(
        input: ProviderAdapterV2TurnInput,
        events: UnboundedSender<ProviderAdapterV2Event>,
    ) -> Self {
        let turn_id = format!("turn:{}", input.attempt_id);
        let native = json!({ "driver": DRIVER, "nativeId": turn_id, "strength": "strong" });
        let record = json!({
            "id": turn_id,
            "providerThreadId": input.provider_thread["id"],
            "nodeId": input.root_node_id,
            "runAttemptId": input.attempt_id,
            "nativeTurnRef": native,
            "ordinal": input.provider_turn_ordinal,
            "status": "running",
            "startedAt": AT,
            "completedAt": null,
        });
        let turn = Self {
            input,
            record,
            events,
        };
        turn.emit_updated(json!({}));
        turn
    }

    fn emit(&self, event: Value) {
        let event = serde_json::from_value(event).unwrap();
        self.events.unbounded_send(event).unwrap();
    }

    fn emit_updated(&self, fields: Value) {
        self.emit(json!({
            "type": "provider_turn.updated",
            "driver": DRIVER,
            "providerTurn": spread(&self.record, fields),
        }));
    }

    fn complete(self) {
        let Self { input, record, .. } = &self;
        let turn_id = record["id"].as_str().unwrap();
        self.emit(json!({
            "type": "turn_item.updated",
            "driver": DRIVER,
            "turnItem": {
                "id": format!("item:{turn_id}"),
                "type": "assistant_message",
                "threadId": input.thread_id,
                "runId": input.run_id,
                "nodeId": input.root_node_id,
                "providerThreadId": input.provider_thread["id"],
                "providerTurnId": turn_id,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 2,
                "status": "completed",
                "title": null,
                "startedAt": AT,
                "completedAt": AT,
                "updatedAt": AT,
                "messageId": format!("answer:{turn_id}"),
                "text": format!("Answer to {}", input.message.text),
                "streaming": false,
            },
        }));
        self.end("completed");
    }

    fn end(self, status: &str) {
        self.emit_updated(json!({ "status": status, "completedAt": AT }));
        self.emit(json!({
            "type": "turn.terminal",
            "driver": DRIVER,
            "providerThreadId": self.input.provider_thread["id"],
            "providerTurnId": self.record["id"],
            "runOrdinal": self.input.run_ordinal,
            "threadDisposition": "reusable",
            "status": status,
            "failure": null,
        }));
    }
}

fn not_used<T>(name: &str) -> Answer<T> {
    panic!("{name} is not used")
}

impl ProviderAdapterV2SessionRuntime for AnsweringSession {
    fn instance_id(&self) -> &str {
        self.instance_id
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn provider_session_id(&self) -> &str {
        &self.id
    }

    fn provider_session(&self) -> Value {
        self.session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        match self.received.lock().unwrap().take() {
            Some(events) => events.map(Ok).boxed(),
            None => stream::pending().boxed(),
        }
    }

    fn ensure_thread(&self, input: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        let known = input.existing_provider_thread.as_ref();
        let known = known.and_then(|thread| thread["nativeThreadRef"]["nativeId"].as_str());
        let native = known.map_or_else(|| format!("native:{}", input.thread_id), str::to_owned);
        let created = json!({
            "id": format!("provider-thread:{native}"),
            "driver": DRIVER,
            "providerInstanceId": self.instance_id,
            "providerSessionId": self.id,
            "appThreadId": input.thread_id,
            "ownerNodeId": null,
            "nativeConversationHeadRef": null,
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": AT,
        });
        let thread = spread(
            &input.existing_provider_thread.unwrap_or(created),
            json!({
                "nativeThreadRef": { "driver": DRIVER, "nativeId": native, "strength": "strong" },
                "status": "idle",
                "updatedAt": AT,
            }),
        );
        Box::pin(async move { Ok(thread) })
    }

    fn resume_thread(&self, input: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        Box::pin(async move { Ok(input.provider_thread) })
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Answer<()> {
        (self.seen.prompts.lock().unwrap()).push(input.message.text.clone());
        let turn = Turn::start(input, self.events.clone());
        if self.seen.holds_turns.load(Ordering::SeqCst) {
            self.seen.running.lock().unwrap().push(turn);
        } else {
            turn.complete();
        }
        Box::pin(async { Ok(()) })
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Answer<()> {
        self.seen.steers.lock().unwrap().push(input.message.text);
        Box::pin(async { Ok(()) })
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        let mut running = self.seen.running.lock().unwrap();
        let of_input = |turn: &Turn| turn.record["id"] == input.provider_turn_id.as_str();
        if let Some(index) = running.iter().position(of_input) {
            running.remove(index).end("interrupted");
        }
        let mut interrupted = self.seen.interrupted.lock().unwrap();
        interrupted.push(input.provider_turn_id);
        Box::pin(async { Ok(()) })
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        not_used("respondToRuntimeRequest")
    }

    fn unload_thread(&self, input: ProviderAdapterV2UnloadThreadInput) -> Option<Answer<()>> {
        let seen = Arc::clone(&self.seen);
        Some(Box::pin(async move {
            assert!(seen.deleted.lock().unwrap().is_empty());
            let native = &input.provider_thread["nativeThreadRef"]["nativeId"];
            let native = native.as_str().unwrap().to_owned();
            seen.unloaded.lock().unwrap().push(native);
            Ok(())
        }))
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        not_used("readThreadSnapshot")
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        let rewound =
            json!({ "driver": DRIVER, "nativeId": "native:rewound", "strength": "strong" });
        let provider_thread = spread(
            &input.provider_thread,
            json!({ "nativeThreadRef": rewound }),
        );
        self.seen.rollbacks.lock().unwrap().push(input);
        let rolled_back = if self.seen.fails_rollback.load(Ordering::SeqCst) {
            Err(ProviderAdapterV2Error::RollbackThread {
                driver: DRIVER.to_owned(),
                provider_thread_id: provider_thread["id"].as_str().unwrap().to_owned(),
                checkpoint_id: None,
                cause: None,
            })
        } else {
            Ok(ProviderAdapterV2ThreadSnapshot {
                provider_thread,
                messages: Vec::new(),
                reasoning_message_ids: None,
                runtime_requests: Vec::new(),
                provider_payload: None,
            })
        };
        Box::pin(async { rolled_back })
    }

    fn fork_thread(&self, _input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        not_used("forkThread")
    }
}
