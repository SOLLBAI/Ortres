#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 6616–7114: approval and user input
//! requests, and the status changes of subagents that outlived their turn.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpSubagentRef, PendingRuntimeRequest, PendingRuntimeRequestKind,
    acp_subagent_status_is_terminal,
};
use super::acp_negotiated_flag::AcpSubagentUpdateStatus;
use super::acp_session::AcpSession;
use super::acp_session_parts::{AcpAdapterParts, AcpBegunApproval, AcpRequestPart, AcpSessionRef};
use super::acp_session_scope::lock;
use super::close_agent_request::resolve_item_ordinal;
use super::command_exit_code::provider_request_kind;
use super::node_status::{AcpDeferred, AcpTurnRef};
use super::publish_text_segment::subagent_native_task_id;
use super::{AcpAdapterV2UserInputRequest, AcpUserInputResponse};
use crate::acp_tool_call_emission::parse_permission_request;
use crate::adapter_event::{ProviderAdapterV2Event, RuntimeRequestUpdated, SubagentUpdated};
use crate::provider_adapter_input::ProviderApprovalDecision;
use crate::server_acp_session_router::AcpError;

/// `ProviderUserInputAnswers | null`.
pub type AcpUserInputAnswers = Option<Map<String, Value>>;

/// What tells an approval's three records from those of a user input request.
struct RequestRecords<'a> {
    request_id: &'a str,
    node_id: String,
    turn_item_id: String,
    request_kind: &'static str,
    item_type: &'static str,
    native_request_id: &'a str,
    native_item_id: &'a str,
    ordinal_key: &'a str,
    /// The turn item fields of its type.
    item_fields: Map<String, Value>,
}

/// Drops a pending request, also when its waiter is cancelled (`Effect.ensuring`).
pub(super) struct ForgetRuntimeRequest {
    session: AcpSessionRef,
    generation: u64,
    request_id: String,
    armed: bool,
}

impl ForgetRuntimeRequest {
    pub(super) fn new(session: &AcpSessionRef, generation: u64, request_id: &str) -> Self {
        Self {
            session: Arc::clone(session),
            generation,
            request_id: request_id.to_owned(),
            armed: true,
        }
    }

    pub(super) async fn run(mut self) {
        self.session
            .forget_runtime_request(self.generation, &self.request_id)
            .await;
        self.armed = false;
    }
}

impl Drop for ForgetRuntimeRequest {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let session = Arc::clone(&self.session);
            let (generation, request_id) = (self.generation, std::mem::take(&mut self.request_id));
            handle.spawn(async move {
                session
                    .forget_runtime_request(generation, &request_id)
                    .await;
            });
        }
    }
}

impl AcpSession {
    async fn forget_runtime_request(&self, generation: u64, request_id: &str) {
        self.run_runtime_callback_at_generation(generation, async {
            self.with_state(|state| state.pending_runtime_requests.remove(request_id));
        })
        .await;
    }

    /// `activeContext`.
    pub fn active_context(&self) -> Result<AcpTurnRef, AcpError> {
        self.active_turn().ok_or_else(|| {
            AcpError::transport(
                "ACP agent requested input without an active turn",
                "No active ACP turn",
            )
        })
    }

    fn open_runtime_request(
        &self,
        context: &AcpTurnRef,
        generation: u64,
        transport_request_id: &str,
        acknowledgement: AcpDeferred<Result<(), AcpError>>,
        kind: PendingRuntimeRequestKind,
        records: RequestRecords<'_>,
    ) {
        let driver = self.driver();
        let now = self.now();
        let native_ref = |native_id: &str| json!({ "driver": driver, "nativeId": native_id, "strength": "weak" });
        let native_item_ref = native_ref(records.native_item_id);
        let (thread_id, runtime_request, node, turn_item) = {
            let mut turn = lock(context);
            let ordinal = resolve_item_ordinal(&mut turn, records.ordinal_key);
            let provider_thread_id = turn.input.provider_thread["id"].clone();
            let runtime_request = json!({
                "id": records.request_id,
                "nodeId": records.node_id,
                "providerTurnId": turn.provider_turn_id,
                "nativeRequestRef": native_ref(records.native_request_id),
                "kind": records.request_kind,
                "status": "pending",
                "responseCapability": {
                    "type": "live",
                    "providerSessionId": self.input.provider_session_id,
                },
                "createdAt": now,
                "resolvedAt": null,
            });
            let node = json!({
                "id": records.node_id,
                "threadId": turn.input.thread_id,
                "runId": turn.input.run_id,
                "parentNodeId": turn.input.root_node_id,
                "rootNodeId": turn.input.root_node_id,
                "kind": records.item_type,
                "status": "waiting",
                "countsForRun": false,
                "providerThreadId": provider_thread_id,
                "providerTurnId": turn.provider_turn_id,
                "nativeItemRef": native_item_ref,
                "runtimeRequestId": records.request_id,
                "checkpointScopeId": null,
                "startedAt": now,
                "completedAt": null,
            });
            let mut turn_item = json!({
                "id": records.turn_item_id,
                "threadId": turn.input.thread_id,
                "runId": turn.input.run_id,
                "nodeId": records.node_id,
                "providerThreadId": provider_thread_id,
                "providerTurnId": turn.provider_turn_id,
                "nativeItemRef": native_item_ref,
                "parentItemId": null,
                "ordinal": ordinal,
                "status": "waiting",
                "title": null,
                "startedAt": now,
                "completedAt": null,
                "updatedAt": now,
                "type": records.item_type,
                "requestId": records.request_id,
            });
            if let Some(item) = turn_item.as_object_mut() {
                item.extend(records.item_fields);
            }
            (
                turn.input.thread_id.clone(),
                runtime_request,
                node,
                turn_item,
            )
        };
        self.with_state(|state| {
            state.pending_runtime_requests.insert(
                records.request_id.to_owned(),
                PendingRuntimeRequest {
                    generation,
                    native_response_acknowledgement: acknowledgement,
                    transport_request_id: transport_request_id.to_owned(),
                    request_id: records.request_id.to_owned(),
                    runtime_request: runtime_request.clone(),
                    node: node.clone(),
                    turn_item: turn_item.clone(),
                    kind,
                },
            );
        });
        self.emit_node(node);
        self.emit_turn_item(turn_item);
        // A response can commit as soon as the actionable request is published.
        self.emit_runtime_request(Some(thread_id), runtime_request);
    }

    fn emit_runtime_request(&self, thread_id: Option<String>, runtime_request: Value) {
        self.emit_provider_event(ProviderAdapterV2Event::RuntimeRequestUpdated(
            RuntimeRequestUpdated {
                driver: self.driver().to_owned(),
                thread_id,
                runtime_request,
            },
        ));
    }

    /// `beginApprovalRequest`.
    pub async fn begin_approval_request(
        &self,
        context: &AcpTurnRef,
        params: &Value,
        generation: u64,
        transport_request_id: &str,
    ) -> AcpBegunApproval {
        self.close_text_streams(context).await;
        let parsed = parse_permission_request(params);
        let approval_options = self
            .flavor()
            .approval_options
            .as_ref()
            .map(|options| options(params));
        let native_request_id = params
            .pointer("/toolCall/toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (provider_turn_id, native_turn_id) = {
            let turn = lock(context);
            (turn.provider_turn_id.clone(), turn.native_turn_id.clone())
        };
        let request_id = self.id_allocator.allocate_runtime_request(
            self.driver(),
            &provider_turn_id,
            native_request_id,
        );
        let decision = AcpDeferred::new();
        let acknowledgement = AcpDeferred::new();
        self.register_native_response_acknowledgement(
            generation,
            transport_request_id,
            acknowledgement.clone(),
        )
        .await;
        let request_kind = provider_request_kind(&parsed.kind).as_str();
        let mut item_fields = Map::new();
        item_fields.insert("requestKind".to_owned(), Value::from(request_kind));
        if let Some(detail) = parsed.detail {
            item_fields.insert("prompt".to_owned(), Value::String(detail));
        }
        if let Some(options) = approval_options {
            item_fields.insert("options".to_owned(), Value::Array(options));
        }
        self.open_runtime_request(
            context,
            generation,
            transport_request_id,
            acknowledgement.clone(),
            PendingRuntimeRequestKind::Approval {
                decision: decision.clone(),
            },
            RequestRecords {
                request_id: &request_id,
                node_id: self.id_allocator.approval_node(&request_id),
                turn_item_id: self.id_allocator.approval_turn_item(&request_id),
                request_kind,
                item_type: "approval_request",
                native_request_id,
                native_item_id: native_request_id,
                ordinal_key: &format!("{native_turn_id}:approval:{native_request_id}"),
                item_fields,
            },
        );
        AcpBegunApproval {
            context: Arc::clone(context),
            decision,
            native_response_acknowledgement: acknowledgement,
            request_id,
            transport_request_id: transport_request_id.to_owned(),
        }
    }

    /// `beginUserInputRequest`; answers the request's answers and id.
    pub async fn begin_user_input_request(
        &self,
        request: AcpAdapterV2UserInputRequest,
        generation: u64,
        transport_request_id: &str,
    ) -> Result<(AcpDeferred<AcpUserInputAnswers>, String), AcpError> {
        let context = self.active_context()?;
        self.close_text_streams(&context).await;
        let provider_turn_id = lock(&context).provider_turn_id.clone();
        let request_id = self.id_allocator.allocate_runtime_request(
            self.driver(),
            &provider_turn_id,
            &request.native_request_id,
        );
        let answers = AcpDeferred::new();
        let acknowledgement = AcpDeferred::new();
        self.register_native_response_acknowledgement(
            generation,
            transport_request_id,
            acknowledgement.clone(),
        )
        .await;
        let ids = self.item_ids();
        let mut item_fields = Map::new();
        item_fields.insert("questions".to_owned(), Value::Array(request.questions));
        self.open_runtime_request(
            &context,
            generation,
            transport_request_id,
            acknowledgement,
            PendingRuntimeRequestKind::UserInput {
                answers: answers.clone(),
            },
            RequestRecords {
                request_id: &request_id,
                node_id: ids.node(&request.native_item_id),
                turn_item_id: ids.turn_item(&request.native_item_id),
                request_kind: "user_input",
                item_type: "user_input_request",
                native_request_id: &request.native_request_id,
                native_item_id: &request.native_item_id,
                ordinal_key: &request.native_item_id,
                item_fields,
            },
        );
        Ok((answers, request_id))
    }

    /// `requestUserInputWithAdmission`. Never resolves once the runtime of `generation` is gone.
    pub async fn request_user_input_with_admission(
        self: &Arc<Self>,
        generation: u64,
        request: BoxFuture<'_, AcpAdapterV2UserInputRequest>,
        transport_request_id: &str,
    ) -> Result<AcpUserInputResponse, AcpError> {
        if !self.await_request_turn(generation).await {
            return Ok(AcpUserInputResponse {
                acknowledge_native_response: Box::pin(std::future::ready(Ok(()))),
                answers: None,
            });
        }
        let pending = self
            .run_runtime_callback_at_generation(generation, async {
                let request = request.await;
                self.begin_user_input_request(request, generation, transport_request_id)
                    .await
            })
            .await;
        let Some(pending) = pending else {
            return std::future::pending().await;
        };
        let (answers, request_id) = pending.map_err(|cause| {
            AcpError::transport("Failed to handle ACP user input request", cause.to_string())
        })?;
        let forget = ForgetRuntimeRequest::new(self, generation, &request_id);
        let result = answers.wait().await;
        let checked = self
            .run_runtime_callback_at_generation(generation, std::future::ready(result))
            .await;
        let Some(answers) = checked else {
            return std::future::pending().await;
        };
        forget.run().await;
        let session = Arc::clone(self);
        let transport_request_id = transport_request_id.to_owned();
        Ok(AcpUserInputResponse {
            acknowledge_native_response: Box::pin(async move {
                session
                    .acknowledge_native_response(generation, &transport_request_id)
                    .await
            }),
            answers,
        })
    }

    /// `cancelPendingRuntimeRequests`.
    pub fn cancel_pending_runtime_requests(&self, stop_mcp_calls: bool) {
        let waiting = self.with_state(|state| std::mem::take(&mut state.turn_attached));
        waiting.succeed(false);
        // session/cancel does not end the agent's MCP calls; T3 runs them, so it stops them.
        if stop_mcp_calls
            && let Some(bridge) = self.with_state(|state| state.runtime_mcp_bridge.clone())
        {
            bridge.stop_calls();
        }
        let requests = self.with_state(|state| std::mem::take(&mut state.pending_runtime_requests));
        if requests.is_empty() {
            return;
        }
        let now = self.now();
        for request in requests.values() {
            let cancelled = match &request.kind {
                PendingRuntimeRequestKind::Approval { decision } => {
                    decision.succeed(ProviderApprovalDecision::Cancel)
                }
                PendingRuntimeRequestKind::UserInput { answers } => answers.succeed(None),
            };
            if !cancelled {
                continue;
            }
            let ended = |record: &Value, times: &[&str]| {
                let mut record = record.clone();
                record["status"] = Value::from("cancelled");
                for time in times {
                    record[*time] = Value::from(now.as_str());
                }
                record
            };
            self.emit_runtime_request(
                request.node["threadId"].as_str().map(str::to_owned),
                ended(&request.runtime_request, &["resolvedAt"]),
            );
            self.emit_node(ended(&request.node, &["completedAt"]));
            self.emit_turn_item(ended(&request.turn_item, &["completedAt", "updatedAt"]));
        }
    }

    /// `mutateCarryoverSubagentStatus`. `result_override`: `None` is `undefined`, `Some(None)` is
    /// `null`.
    pub fn mutate_carryover_subagent_status(
        &self,
        subagent: &AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) {
        let now = self.now();
        let mut subagent = lock(subagent);
        let result = match result_override
            .flatten()
            .filter(|result| !result.is_empty())
        {
            Some(result) => Value::String(result),
            None => match &subagent.task["result"] {
                Value::Null if subagent.assistant_text.is_empty() => Value::Null,
                Value::Null => Value::from(subagent.assistant_text.as_str()),
                result => result.clone(),
            },
        };
        let completed_at = if acp_subagent_status_is_terminal(status.as_str()) {
            Value::from(now.as_str())
        } else {
            Value::Null
        };
        subagent.task["status"] = Value::from(status.as_str());
        subagent.task["result"] = result;
        subagent.task["completedAt"] = completed_at;
        subagent.task["updatedAt"] = Value::String(now);
    }

    /// `projectCarryoverSubagentStatus`.
    pub async fn project_carryover_subagent_status(
        &self,
        subagent: &AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) {
        self.flush_subagent_assistant(subagent).await;
        self.mutate_carryover_subagent_status(subagent, status, result_override);
        let driver = self.driver();
        let status = status.as_str();
        let mut current = lock(subagent);
        let task = &current.task;
        let native_item_ref = json!({
            "driver": driver,
            "nativeId": subagent_native_task_id(&current),
            "strength": "strong",
        });
        self.emit_node(json!({
            "id": task["id"],
            "threadId": task["threadId"],
            "runId": task["runId"],
            "parentNodeId": task["parentNodeId"],
            "rootNodeId": task["parentNodeId"],
            "kind": "subagent",
            "status": status,
            "countsForRun": false,
            "providerThreadId": current.parent_provider_thread_id,
            "providerTurnId": current.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
        }));
        self.emit_node(json!({
            "id": current.child_root_node_id,
            "threadId": current.child_thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": current.child_root_node_id,
            "kind": "root_turn",
            "status": status,
            "countsForRun": false,
            "providerThreadId": task["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
        }));
        self.emit_provider_event(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: driver.to_owned(),
            subagent: task.clone(),
        }));
        self.emit_turn_item(json!({
            "id": current.turn_item_id,
            "threadId": task["threadId"],
            "runId": task["runId"],
            "nodeId": task["id"],
            "providerThreadId": current.parent_provider_thread_id,
            "providerTurnId": current.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": current.turn_item_ordinal,
            "status": status,
            "title": task["title"],
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
            "updatedAt": task["updatedAt"],
            "type": "subagent",
            "subagentId": task["id"],
            "origin": "provider_native",
            "driver": driver,
            "providerInstanceId": task["providerInstanceId"],
            "childThreadId": current.child_thread_id,
            "prompt": task["prompt"],
            "result": task["result"],
        }));
        if acp_subagent_status_is_terminal(status) {
            current.terminal_status_projected = true;
        }
    }
}

impl AcpRequestPart for AcpAdapterParts {
    fn active_context(&self, session: &AcpSessionRef) -> Result<AcpTurnRef, AcpError> {
        session.active_context()
    }
    fn begin_approval_request<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        params: &'a Value,
        generation: u64,
        transport_request_id: &'a str,
    ) -> BoxFuture<'a, AcpBegunApproval> {
        Box::pin(session.begin_approval_request(context, params, generation, transport_request_id))
    }
    fn request_user_input_with_admission<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        request: BoxFuture<'a, AcpAdapterV2UserInputRequest>,
        transport_request_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpUserInputResponse, AcpError>> {
        Box::pin(session.request_user_input_with_admission(
            generation,
            request,
            transport_request_id,
        ))
    }
    fn cancel_pending_runtime_requests<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        stop_mcp_calls: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { session.cancel_pending_runtime_requests(stop_mcp_calls) })
    }
    fn mutate_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagent: &'a AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            session.mutate_carryover_subagent_status(subagent, status, result_override);
        })
    }
    fn project_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagent: &'a AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.project_carryover_subagent_status(subagent, status, result_override))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::acp_session_test_support::{TestSession, subagent, turn};
    use super::super::node_status::AcpRuntimeTeardownState;
    use super::*;

    async fn with_turn() -> TestSession {
        let test = TestSession::open(|_| {}).await;
        test.session
            .with_state(|state| state.active_turn = Some(turn()));
        test
    }

    fn permission() -> Value {
        json!({
            "sessionId": "root",
            "toolCall": { "toolCallId": "tool", "kind": "execute", "title": "Run tests" },
            "options": [],
        })
    }

    fn question_request() -> AcpAdapterV2UserInputRequest {
        AcpAdapterV2UserInputRequest {
            native_item_id: "question".to_owned(),
            native_request_id: "native".to_owned(),
            questions: vec![json!({ "id": "q" })],
        }
    }

    fn summary(events: &[Value]) -> Vec<Value> {
        events
            .iter()
            .map(|event| {
                let record = ["runtimeRequest", "node", "turnItem", "subagent"]
                    .into_iter()
                    .find_map(|key| event.get(key))
                    .unwrap();
                json!([event["type"], record["id"], record["status"]])
            })
            .collect()
    }

    #[tokio::test]
    async fn asking_without_a_turn_is_an_error() {
        let test = TestSession::open(|_| {}).await;
        let error = test.session.active_context().err().unwrap();
        assert_eq!(
            error.error_message,
            "ACP transport operation failed: ACP agent requested input without an active turn."
        );
        assert_eq!(error.cause.as_deref(), Some("No active ACP turn"));
        let error = test
            .session
            .request_user_input_with_admission(
                0,
                Box::pin(std::future::ready(question_request())),
                "transport",
            )
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.error_message,
            "ACP transport operation failed: Failed to handle ACP user input request."
        );
    }

    #[tokio::test]
    async fn an_approval_opens_its_three_records() {
        let mut test = TestSession::open(|flavor| {
            flavor.approval_options = Some(Arc::new(|_| vec![json!({ "decision": "accept" })]));
        })
        .await;
        let context = turn();
        let approval = test
            .session
            .begin_approval_request(&context, &permission(), 0, "transport")
            .await;
        assert_eq!(approval.request_id, "request:tool");
        assert_eq!(approval.transport_request_id, "transport");
        let events = test.drain();
        assert_eq!(
            summary(&events),
            [
                json!(["node.updated", "approval-node:request:tool", "waiting"]),
                json!(["turn_item.updated", "approval-item:request:tool", "waiting"]),
                json!(["runtime_request.updated", "request:tool", "pending"]),
            ]
        );
        let item = &events[1]["turnItem"];
        assert_eq!(item["type"], "approval_request");
        assert_eq!(item["requestKind"], "command");
        assert_eq!(item["options"], json!([{ "decision": "accept" }]));
        assert_eq!(item["ordinal"], 201);
        assert_eq!(
            events[2]["runtimeRequest"]["responseCapability"],
            json!({ "type": "live", "providerSessionId": "provider-session" })
        );
        test.session.with_state(|state| {
            assert!(state.pending_runtime_requests.contains_key("request:tool"));
            assert!(
                state
                    .native_response_acknowledgements
                    .contains_key("transport")
            );
        });
    }

    /// "cancels pending permission requests while interrupting an ACP turn", the request's part.
    #[tokio::test]
    async fn cancelling_ends_every_open_request_once() {
        let mut test = with_turn().await;
        let context = turn();
        let approval = test
            .session
            .begin_approval_request(&context, &permission(), 0, "a")
            .await;
        let (answers, _) = test
            .session
            .begin_user_input_request(question_request(), 0, "b")
            .await
            .unwrap();
        test.drain();
        let waiting = test.session.with_state(|state| state.turn_attached.clone());
        test.session.cancel_pending_runtime_requests(true);
        assert_eq!(waiting.poll(), Some(false));
        assert_eq!(
            approval.decision.poll(),
            Some(ProviderApprovalDecision::Cancel)
        );
        assert_eq!(answers.poll(), Some(None));
        assert_eq!(
            summary(&test.drain()),
            [
                json!(["runtime_request.updated", "request:tool", "cancelled"]),
                json!(["node.updated", "approval-node:request:tool", "cancelled"]),
                json!([
                    "turn_item.updated",
                    "approval-item:request:tool",
                    "cancelled"
                ]),
                json!(["runtime_request.updated", "request:native", "cancelled"]),
                json!(["node.updated", "node:question", "cancelled"]),
                json!(["turn_item.updated", "item:question", "cancelled"]),
            ]
        );
        test.session.cancel_pending_runtime_requests(false);
        assert_eq!(test.drain(), Vec::<Value>::new());
    }

    #[tokio::test]
    async fn an_answered_request_is_not_cancelled() {
        let mut test = with_turn().await;
        let approval = test
            .session
            .begin_approval_request(&turn(), &permission(), 0, "a")
            .await;
        approval.decision.succeed(ProviderApprovalDecision::Accept);
        test.drain();
        test.session.cancel_pending_runtime_requests(false);
        assert_eq!(test.drain(), Vec::<Value>::new());
        assert_eq!(
            approval.decision.poll(),
            Some(ProviderApprovalDecision::Accept)
        );
    }

    #[tokio::test]
    async fn answers_reach_the_waiting_request_and_forget_it() {
        let test = with_turn().await;
        let session = Arc::clone(&test.session);
        let asking = tokio::spawn(async move {
            session
                .request_user_input_with_admission(
                    0,
                    Box::pin(std::future::ready(question_request())),
                    "transport",
                )
                .await
                .map(|response| response.answers)
        });
        test.settle().await;
        let kind = test.session.with_state(|state| {
            state
                .pending_runtime_requests
                .get("request:native")
                .unwrap()
                .kind
                .clone()
        });
        let PendingRuntimeRequestKind::UserInput { answers } = kind else {
            panic!("expected a user input request");
        };
        let mut given = Map::new();
        given.insert("q".to_owned(), json!("yes"));
        answers.succeed(Some(given.clone()));
        assert_eq!(asking.await.unwrap().unwrap(), Some(given));
        assert!(
            test.session
                .with_state(|state| state.pending_runtime_requests.is_empty())
        );
    }

    #[tokio::test]
    async fn a_dropped_waiter_forgets_its_request() {
        let test = with_turn().await;
        let session = Arc::clone(&test.session);
        let asking = tokio::spawn(async move {
            session
                .request_user_input_with_admission(
                    0,
                    Box::pin(std::future::ready(question_request())),
                    "transport",
                )
                .await
                .map(|response| response.answers)
        });
        test.settle().await;
        asking.abort();
        test.settle().await;
        assert!(
            test.session
                .with_state(|state| state.pending_runtime_requests.is_empty())
        );
    }

    #[tokio::test]
    async fn a_replaced_runtime_never_gets_an_answer() {
        let test = with_turn().await;
        let session = Arc::clone(&test.session);
        let asking = tokio::spawn(async move {
            session
                .request_user_input_with_admission(
                    7,
                    Box::pin(std::future::ready(question_request())),
                    "transport",
                )
                .await
                .map(|response| response.answers)
        });
        test.settle().await;
        assert!(!asking.is_finished());
        asking.abort();
        assert!(matches!(
            test.session
                .with_state(|state| state.runtime_teardown_state.clone()),
            AcpRuntimeTeardownState::Idle
        ));
    }

    #[tokio::test]
    async fn a_carryover_result_prefers_the_override_then_the_task_then_the_text() {
        let test = TestSession::open(|_| {}).await;
        let result = |task: Value, text: &str, given: Option<Option<&str>>| {
            let subagent = subagent();
            {
                let mut subagent = lock(&subagent);
                subagent.task["result"] = task;
                subagent.assistant_text = text.to_owned();
            }
            test.session.mutate_carryover_subagent_status(
                &subagent,
                AcpSubagentUpdateStatus::Completed,
                given.map(|given| given.map(str::to_owned)),
            );
            let task = lock(&subagent).task.clone();
            assert_eq!(task["status"], "completed");
            assert_eq!(task["completedAt"], "1970-01-01T00:00:00.000Z");
            task["result"].clone()
        };
        assert_eq!(result(json!("task"), "text", Some(Some("given"))), "given");
        assert_eq!(result(json!("task"), "text", Some(Some(""))), "task");
        assert_eq!(result(json!("task"), "text", Some(None)), "task");
        assert_eq!(result(Value::Null, "text", None), "text");
        assert_eq!(result(Value::Null, "", None), Value::Null);
    }

    #[tokio::test]
    async fn a_carryover_status_updates_child_and_parent_records() {
        let mut test = TestSession::open(|_| {}).await;
        let subagent = subagent();
        test.session
            .project_carryover_subagent_status(&subagent, AcpSubagentUpdateStatus::Running, None)
            .await;
        assert!(!lock(&subagent).terminal_status_projected);
        assert_eq!(lock(&subagent).task["completedAt"], Value::Null);
        test.drain();
        test.session
            .project_carryover_subagent_status(
                &subagent,
                AcpSubagentUpdateStatus::Failed,
                Some(Some("broken".to_owned())),
            )
            .await;
        assert!(lock(&subagent).terminal_status_projected);
        let events = test.drain();
        assert_eq!(
            summary(&events),
            [
                json!(["node.updated", "node:task", "failed"]),
                json!(["node.updated", "child-root", "failed"]),
                json!(["subagent.updated", "node:task", "failed"]),
                json!(["turn_item.updated", "item:task", "failed"]),
            ]
        );
        assert_eq!(events[3]["turnItem"]["result"], "broken");
    }
}
