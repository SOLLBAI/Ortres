//! A provider whose turns end at once with an answer.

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
const DRIVER: &str = "codex";

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

/// What the provider was asked.
#[derive(Default)]
pub(super) struct Seen {
    pub(super) opened: Mutex<usize>,
    pub(super) prompts: Mutex<Vec<String>>,
    pub(super) unloaded: Mutex<Vec<String>>,
    pub(super) deleted: Mutex<Vec<String>>,
}

pub(super) struct AnsweringAdapter(pub(super) Arc<Seen>);

impl ProviderAdapterV2 for AnsweringAdapter {
    fn instance_id(&self) -> &str {
        INSTANCE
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
        *self.0.opened.lock().unwrap() += 1;
        let (events, received) = unbounded();
        let session: Arc<dyn ProviderAdapterV2SessionRuntime> = Arc::new(AnsweringSession {
            seen: Arc::clone(&self.0),
            session: json!({
                "id": input.provider_session_id,
                "driver": DRIVER,
                "providerInstanceId": INSTANCE,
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
        self.0.deleted.lock().unwrap().push(native_thread_id);
        Some(Box::pin(async { Ok(()) }))
    }
}

struct AnsweringSession {
    seen: Arc<Seen>,
    id: String,
    session: Value,
    events: UnboundedSender<ProviderAdapterV2Event>,
    received: Mutex<Option<UnboundedReceiver<ProviderAdapterV2Event>>>,
}

impl AnsweringSession {
    fn emit(&self, event: Value) {
        let event = serde_json::from_value(event).unwrap();
        self.events.unbounded_send(event).unwrap();
    }

    fn answer(&self, input: &ProviderAdapterV2TurnInput) {
        let turn_id = format!("turn:{}", input.attempt_id);
        let native = json!({ "driver": DRIVER, "nativeId": turn_id, "strength": "strong" });
        let turn = json!({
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
        let updated = |turn: &Value| json!({ "type": "provider_turn.updated", "driver": DRIVER, "providerTurn": turn });
        self.emit(updated(&turn));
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
        let ended = json!({ "status": "completed", "completedAt": AT });
        self.emit(updated(&spread(&turn, ended)));
        self.emit(json!({
            "type": "turn.terminal",
            "driver": DRIVER,
            "providerThreadId": input.provider_thread["id"],
            "providerTurnId": turn_id,
            "runOrdinal": input.run_ordinal,
            "threadDisposition": "reusable",
            "status": "completed",
            "failure": null,
        }));
    }
}

fn not_used<T>(name: &str) -> Answer<T> {
    panic!("{name} is not used")
}

impl ProviderAdapterV2SessionRuntime for AnsweringSession {
    fn instance_id(&self) -> &str {
        INSTANCE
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
        let native = format!("native:{}", input.thread_id);
        let created = json!({
            "id": format!("provider-thread:{native}"),
            "driver": DRIVER,
            "providerInstanceId": INSTANCE,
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
        self.answer(&input);
        Box::pin(async { Ok(()) })
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Answer<()> {
        not_used("steerTurn")
    }

    fn interrupt_turn(&self, _input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        not_used("interruptTurn")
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
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        not_used("rollbackThread")
    }

    fn fork_thread(&self, _input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        not_used("forkThread")
    }
}
