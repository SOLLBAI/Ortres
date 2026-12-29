//! Port of `apps/server/src/peer/PeerForwarding.ts`: runs a tool in a linked environment for a
//! caller here. The tool's access rule checks the caller first; the linked environment then holds
//! the call to the link's access, narrowed to the caller's modes, which every call carries.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::peer_mcp_client::{
    self, PeerCall, PeerCallLimits, PeerLink, PeerLinks, PeerMcpClient, failure_code,
};
use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::runtime_mode_rank;
use crate::mcp::link_origin::assert_not_linked;
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, OrchestrationV2LinkedSender, OrchestratorMcpFailure,
};
use crate::mcp::mcp_tool_access::linked_environments_off;
use crate::mcp::thread_access::{Caller, ThreadAccessReads, read_caller};
use crate::mcp::tool_listing;

/// As a wait here: it returns before MCP clients time out and before Ortres Connect drops a request
/// that is idle for about 100 s.
const DEFAULT_WAIT_TIMEOUT_MS: f64 = 30_000.0;
const MAX_WAIT_TIMEOUT_MS: f64 = 45_000.0;

/// `Number.MAX_SAFE_INTEGER`.
const NEWEST_POSITION: u64 = 9_007_199_254_740_991;

pub type Arguments = Map<String, Value>;
type Result<T> = std::result::Result<T, OrchestratorMcpFailure>;

pub struct PeerForwarding {
    pub peers: PeerMcpClient,
    pub links: Arc<dyn PeerLinks>,
    pub threads: Arc<dyn ThreadAccessReads>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

fn failure(code: &'static str, message: impl Into<String>) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code,
        message: message.into(),
    }
}

fn from_peer(error: peer_mcp_client::OrchestratorMcpFailure) -> OrchestratorMcpFailure {
    failure(failure_code(&error.code), error.message)
}

pub fn arguments(value: Value) -> Arguments {
    match value {
        Value::Object(arguments) => arguments,
        _ => Arguments::new(),
    }
}

/// `refusesBeforePosition`: older peers reject `beforePosition` while they read the arguments. A
/// thread id can carry the same words, so only the refusal's code and its start count.
fn refuses_before_position(failure: &OrchestratorMcpFailure) -> bool {
    let start = "Invalid parameters for tool 't3_thread_read': Unknown argument";
    let named = failure.message.strip_prefix(start).and_then(|rest| {
        let rest = rest.strip_prefix('s').unwrap_or(rest).strip_prefix(' ')?;
        Some(rest.split_once(". Accepted arguments: ")?.0)
    });
    failure.code == "invalid_request"
        && named.is_some_and(|named| {
            named
                .split(", ")
                .any(|argument| argument == "\"beforePosition\"")
        })
}

/// Every caller here reaches the peer as the one link session, so a retry key is scoped to its
/// caller before it leaves: two agents that use the same key never collide there, and one agent
/// that tries again gets its first result.
fn scoped_request_id(namespace: &str, client_request_id: &str) -> String {
    let digest = Sha256::digest(format!("{namespace}\n{client_request_id}"));
    format!("fwd:{}", hex::encode(digest))
}

/// The keys every result of `tool` has, from the schema it is listed with.
async fn result_keys(tool: &str) -> Vec<String> {
    let listed = tool_listing::advertised().await.unwrap_or_default();
    let listed = listed.iter().find(|listed| listed.listed.name == tool);
    let entry = listed.and_then(|listed| serde_json::from_str::<Value>(&listed.entry).ok());
    let keys = entry
        .as_ref()
        .map(|entry| &entry["outputSchema"]["required"]);
    let keys = keys.and_then(Value::as_array).into_iter().flatten();
    keys.filter_map(|key| key.as_str().map(str::to_owned))
        .collect()
}

impl PeerForwarding {
    /// `forwardingCaller`: the peer sees only the link's credential, so a caller that may not
    /// control threads here is refused here. Work a link started never uses this environment's
    /// links: the peer would see this environment's session instead of that link, whose fence
    /// could not hold.
    async fn caller<'a>(&self, scope: &'a McpInvocationScope) -> Result<Caller<'a>> {
        let caller = read_caller(scope, self.threads.as_ref()).await?;
        assert_not_linked(scope, caller.shell.as_ref(), "use this environment's links")?;
        Ok(caller)
    }

    /// The stored link, without asking the peer whether it answers.
    pub async fn link(&self, environment_id: &str) -> Result<Option<PeerLink>> {
        let link = self.links.get(environment_id).await;
        link.map_err(|error| failure("orchestration_error", error.message))
    }

    /// The peer refuses a mode above the link's access too, but as "broader than parent mode",
    /// which misleads when the parent here is broader. A read-only link refuses the launch there
    /// with its own error, and an expired one is left to say it expired.
    async fn assert_within_link_access(
        &self,
        environment_id: &str,
        requested: Option<&Value>,
    ) -> Result<()> {
        let modes = [
            RuntimeMode::ApprovalRequired,
            RuntimeMode::AutoAcceptEdits,
            RuntimeMode::Auto,
            RuntimeMode::FullAccess,
        ];
        let mode = |text: &str| modes.into_iter().find(|mode| mode.as_str() == text);
        let Some(requested) = requested.and_then(Value::as_str).and_then(mode) else {
            return Ok(());
        };
        let Some(link) = self.link(environment_id).await? else {
            return Ok(());
        };
        let within = mode(&link.access)
            .is_none_or(|access| runtime_mode_rank(requested) <= runtime_mode_rank(access));
        if within || link.expires_at <= (self.now)() {
            return Ok(());
        }
        let (label, access) = (link.label, link.access);
        Err(failure(
            "runtime_mode_escalation_denied",
            format!(
                "Linked environment \"{label}\" was linked with {access} access, so work there cannot run in {}. Omit runtimeMode to run it at a mode up to {access}, or link it again with broader access.",
                requested.as_str()
            ),
        ))
    }

    async fn forward(
        &self,
        scope: &McpInvocationScope,
        tool: &str,
        environment_id: &str,
        mut arguments: Arguments,
    ) -> Result<Value> {
        let caller = self.caller(scope).await?;
        arguments.shift_remove("environmentId");
        self.assert_within_link_access(environment_id, arguments.get("runtimeMode"))
            .await?;
        // A pending upload lives here, so it cannot go with the call.
        let attachments = arguments.get("attachments").and_then(Value::as_array);
        if attachments.is_some_and(|attachments| !attachments.is_empty()) {
            return Err(failure(
                "invalid_request",
                "A launch in a linked environment cannot carry attachments yet.",
            ));
        }
        if let Some(Value::String(id)) = arguments.get_mut("clientRequestId") {
            *id = scoped_request_id(&scope.request_namespace, id);
        }
        // So a message sent there names the thread that sent it, even to a client that cannot
        // reach here.
        let sender = caller.shell.as_ref().and_then(|shell| {
            Some(OrchestrationV2LinkedSender {
                environment_id: scope.environment_id.clone(),
                thread_id: shell["id"].as_str()?.to_owned(),
                title: shell["title"].as_str()?.to_owned(),
            })
        });
        let keys = result_keys(tool).await;
        let call = PeerCall {
            environment_id: environment_id.to_owned(),
            tool: tool.to_owned(),
            arguments,
            limits: PeerCallLimits {
                runtime_mode: caller.limits.runtime_mode,
                interaction_mode: caller.limits.interaction_mode,
            },
            sender,
        };
        let is_result =
            |answer: &Value| answer.is_object() && keys.iter().all(|key| answer.get(key).is_some());
        let answer = self.peers.call_accepting(call, &is_result).await;
        answer.map_err(from_peer)
    }

    /// `t3_thread_read` there.
    pub async fn read_thread(
        &self,
        scope: &McpInvocationScope,
        environment_id: &str,
        input: Value,
    ) -> Result<Value> {
        let input = arguments(input);
        self.forward(scope, "t3_thread_read", environment_id, input)
            .await
    }

    /// `t3_thread_interrupt` there.
    pub async fn interrupt_thread(
        &self,
        scope: &McpInvocationScope,
        environment_id: &str,
        input: Value,
    ) -> Result<Value> {
        let input = arguments(input);
        self.forward(scope, "t3_thread_interrupt", environment_id, input)
            .await
    }

    /// `t3_thread_wait` there, bounded like a wait here.
    pub async fn wait_for_thread(
        &self,
        scope: &McpInvocationScope,
        environment_id: &str,
        mut input: Arguments,
    ) -> Result<Value> {
        let asked = input.get("timeoutMs").and_then(Value::as_f64);
        let bounded = asked
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(1.0, MAX_WAIT_TIMEOUT_MS);
        // A whole number goes as one: `45000.0` is no integer to every reader.
        let bounded = if bounded.fract() == 0.0 {
            json!(bounded as u64)
        } else {
            json!(bounded)
        };
        input.insert("timeoutMs".to_owned(), bounded);
        self.forward(scope, "t3_thread_wait", environment_id, input)
            .await
    }

    /// Runs `tool` there. While the setting is off, agents start nothing over links. A task that
    /// already runs there is still followed through the calls above, so that it finishes.
    pub async fn call(
        &self,
        scope: &McpInvocationScope,
        tool: &str,
        environment_id: &str,
        arguments: Arguments,
    ) -> Result<Value> {
        if !self.links.enabled().await {
            return Err(linked_environments_off());
        }
        if tool == "t3_thread_wait" {
            return self.wait_for_thread(scope, environment_id, arguments).await;
        }
        // Older peers page some reads without a cursor forward; ask for the newest page, as a read
        // here gets.
        let has_cursor = ["afterPosition", "beforePosition"]
            .iter()
            .any(|cursor| arguments.contains_key(*cursor));
        if tool == "t3_thread_read" && !has_cursor {
            let mut newest = arguments.clone();
            newest.insert("beforePosition".to_owned(), json!(NEWEST_POSITION));
            let read = self.forward(scope, tool, environment_id, newest).await;
            if !matches!(&read, Err(refused) if refuses_before_position(refused)) {
                return read;
            }
        }
        self.forward(scope, tool, environment_id, arguments).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "peer_forwarding_tests.rs"]
pub(super) mod tests;
