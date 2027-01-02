//! A session on a fake OpenCode server at 127.0.0.1, with one thread and its running turn.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::turn_item::make_turn;
use super::wake::native_ref;
use super::{
    ActiveTurn, OPENCODE_PROVIDER, OpenCode2Session, OpenCode2SessionContext, OpenCode2Timeouts,
    SubagentCall, SubagentCallFields, ThreadState, Tool, TurnOwner, file_stat, now_iso,
};
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_provider_continuation_requests;
use crate::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use crate::provider_opencode::server_v2_adapter::CallStatus;
use crate::provider_opencode::server_v2_open_code2_client::test_server::{ApiRequest, ApiServer};
use crate::provider_opencode::server_v2_open_code2_server::OpenCode2Connection;
use crate::server_mcp_provider_sessions;

pub const SESSION: &str = "ses_opencode2_adapter";
pub const DIRECTORY: &str = "/work/opencode2";
pub const THREAD: &str = "thread:opencode2-adapter";

pub struct Harness {
    pub session: Arc<OpenCode2Session>,
    pub state: Arc<ThreadState>,
    pub turn: Arc<ActiveTurn>,
    pub requests: mpsc::UnboundedReceiver<ApiRequest>,
}

pub fn located(data: Value) -> (u16, Value) {
    let location = json!({ "directory": DIRECTORY });
    (200, json!({ "location": location, "data": data }))
}

fn owner() -> TurnOwner {
    let selection = json!({ "instanceId": "opencode", "model": "opencode/big-pickle" });
    TurnOwner {
        app_thread: json!({
            "id": THREAD,
            "title": "Thread",
            "lineage": { "rootThreadId": THREAD },
        }),
        thread_id: THREAD.to_owned(),
        run_id: Some("run:1".to_owned()),
        run_ordinal: 1,
        root_node_id: "node:root".to_owned(),
        model_selection: serde_json::from_value(selection).unwrap(),
        cwd: Some(DIRECTORY.to_owned()),
    }
}

impl Harness {
    /// `answer` gives the status and body of each request; `Null` sends no body.
    pub async fn start(
        version: &str,
        runtime_mode: &str,
        answer: impl Fn(&ApiRequest) -> (u16, Value) + Send + Sync + 'static,
    ) -> Self {
        let server = ApiServer::start(move |request, _| answer(request)).await;
        let api = Arc::new(ApiServer::connector().connect(&server.base_url, "secret"));
        let input: ProviderAdapterV2OpenSessionInput = serde_json::from_value(json!({
            "threadId": THREAD,
            "providerSessionId": "provider-session:opencode2-adapter",
            "modelSelection": { "instanceId": "opencode", "model": "opencode/big-pickle" },
            "runtimePolicy": {
                "runtimeMode": runtime_mode,
                "interactionMode": "default",
                "cwd": DIRECTORY,
            },
        }))
        .unwrap();
        let session = OpenCode2Session::new(OpenCode2SessionContext {
            instance_id: "opencode".to_owned(),
            input,
            connection: OpenCode2Connection {
                url: server.base_url.clone(),
                version: version.to_owned(),
                external: true,
                api,
                process_exit: None,
            },
            host: OpenCodeProviderHost {
                cwd: "/base".to_owned(),
                base_dir: "/base".to_owned(),
                compatibility: Arc::new(|_, _| None),
                resolve_attachment_path: Arc::new(|_| None),
                resolve_extracted_text_path: None,
            },
            mcp_sessions: server_mcp_provider_sessions::layer(),
            continuation_requests: server_provider_continuation_requests::layer(),
            id_allocator: Arc::new(IdAllocatorV2::default()),
            log_warning: Arc::new(|_, _| {}),
            log_info: Arc::new(|_, _| {}),
            stat: file_stat(),
            timeouts: OpenCode2Timeouts {
                inventory: Duration::from_secs(5),
                agent_list_retry: Duration::from_millis(1),
                ..OpenCode2Timeouts::default()
            },
        });
        let now = now_iso();
        let provider_thread = json!({
            "id": "provider-thread:1",
            "appThreadId": THREAD,
            "nativeThreadRef": native_ref(SESSION),
            "status": "active",
            "lastRunOrdinal": null,
            "contextUsage": null,
            "createdAt": now,
            "updatedAt": now,
        });
        let state = session.new_thread_state(SESSION, provider_thread, DIRECTORY, None);
        let provider_turn = json!({
            "id": "provider-turn:1",
            "providerThreadId": "provider-thread:1",
            "nodeId": "node:root",
            "nativeTurnRef": native_ref("msg_t3_turn_1"),
            "ordinal": 1,
            "status": "running",
            "startedAt": now,
            "completedAt": null,
        });
        let turn = make_turn(owner(), provider_turn, "attempt:1:", false);
        state.fields().active = Some(Arc::clone(&turn));
        session.state().threads.insert(SESSION, Arc::clone(&state));
        Self {
            session,
            state,
            turn,
            requests: server.requests,
        }
    }

    /// A session whose server must not be asked anything but its models.
    pub async fn quiet() -> Self {
        Self::start("2.2.6", "full-access", |_| located(json!([]))).await
    }

    pub fn tool(&self, id: &str, name: &str, input: Value) {
        let tool = Tool {
            name: name.to_owned(),
            input,
        };
        self.turn.fields().tools.insert(id, tool);
    }

    pub fn call(&self, tool_id: &str, background: bool) -> Arc<SubagentCall> {
        let native_id = format!("{}{tool_id}", self.turn.scope);
        let call = Arc::new(SubagentCall {
            native_id: native_id.clone(),
            state: Arc::clone(&self.state),
            turn: Arc::clone(&self.turn),
            ordinal: 2,
            started_at: now_iso(),
            fields: std::sync::Mutex::new(SubagentCallFields {
                prompt: "Look around".to_owned(),
                title: None,
                agent: None,
                model: None,
                background,
                run: None,
                answer: None,
                child: None,
                status: CallStatus::Running,
                result: None,
                completed_at: None,
            }),
        });
        let mut fields = self.state.fields();
        fields.calls.insert(native_id, Arc::clone(&call));
        call
    }

    /// Every event so far; none can follow.
    pub async fn events(&self) -> Vec<Value> {
        self.session.events.end();
        let events = self.session.events.stream();
        events
            .map(|event| serde_json::to_value(event.unwrap()).unwrap())
            .collect()
            .await
    }
}

/// The `key` of every event of this type.
pub fn rows(events: &[Value], event_type: &str, key: &str) -> Vec<Value> {
    let events = events.iter().filter(|event| event["type"] == event_type);
    events
        .inspect(|event| assert_eq!(event["driver"], OPENCODE_PROVIDER))
        .map(|event| event[key].clone())
        .collect()
}

pub fn turn_items(events: &[Value], item_type: &str) -> Vec<Value> {
    let mut items = rows(events, "turn_item.updated", "turnItem");
    items.retain(|item| item["type"] == item_type);
    items
}
