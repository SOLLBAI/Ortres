//! Port of `packages/provider-core/src/server/IdAllocator.ts`. Stored rows hold these ids, so each
//! one must match the TypeScript byte for byte.

use std::collections::HashSet;
use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::provider_acp::server_adapter::acp_session::AcpIdAllocator;
use crate::provider_failure::encode_uri_component;

/// `IdAllocatorV2Kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdAllocatorV2Kind {
    Command,
    Event,
    RawEvent,
    Project,
    Thread,
    Message,
    Run,
    RunAttempt,
    Node,
    ProviderSession,
    ProviderThread,
    ProviderTurn,
    RuntimeRequest,
    TurnItem,
    CheckpointScope,
    Checkpoint,
    ContextHandoff,
    ContextTransfer,
    Plan,
}

impl IdAllocatorV2Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Event => "event",
            Self::RawEvent => "raw_event",
            Self::Project => "project",
            Self::Thread => "thread",
            Self::Message => "message",
            Self::Run => "run",
            Self::RunAttempt => "run_attempt",
            Self::Node => "node",
            Self::ProviderSession => "provider_session",
            Self::ProviderThread => "provider_thread",
            Self::ProviderTurn => "provider_turn",
            Self::RuntimeRequest => "runtime_request",
            Self::TurnItem => "turn_item",
            Self::CheckpointScope => "checkpoint_scope",
            Self::Checkpoint => "checkpoint",
            Self::ContextHandoff => "context_handoff",
            Self::ContextTransfer => "context_transfer",
            Self::Plan => "plan",
        }
    }
}

/// `IdAllocatorV2AllocationError`. `randomUuidV4` never fails, so [`allocate`] never returns it;
/// services that take an allocating function still name it in their errors.
#[derive(Debug, Clone, PartialEq)]
pub struct IdAllocatorV2AllocationError {
    pub kind: IdAllocatorV2Kind,
    pub input: Option<Value>,
    pub cause: Option<String>,
}

impl IdAllocatorV2AllocationError {
    pub const TAG: &'static str = "IdAllocatorV2AllocationError";
}

impl fmt::Display for IdAllocatorV2AllocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to allocate orchestration {} id.",
            self.kind.as_str()
        )
    }
}

impl std::error::Error for IdAllocatorV2AllocationError {}

fn join_id(prefix: &str, parts: &[&str]) -> String {
    let mut id = prefix.to_owned();
    for part in parts {
        id.push(':');
        id.push_str(&encode_uri_component(part));
    }
    id
}

/// `isDelegatedTaskThread`.
pub fn is_delegated_task_thread(thread_id: &str) -> bool {
    thread_id.starts_with("thread:delegated-task:")
}

/// `IdAllocatorV2Allocate`.
pub mod allocate {
    use super::join_id;

    fn random_id(prefix: &str, parts: &[&str]) -> String {
        format!("{}:{}", join_id(prefix, parts), uuid::Uuid::new_v4())
    }

    fn labelled<'a>(parts: &mut Vec<&'a str>, label: &'a str, value: Option<&'a str>) {
        if let Some(value) = value {
            parts.extend([label, value]);
        }
    }

    pub fn command(fixture_name: &str, command_name: &str) -> String {
        random_id("command", &["fixture", fixture_name, command_name])
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct EventInput<'a> {
        pub thread_id: Option<&'a str>,
        pub command_id: Option<&'a str>,
        pub provider_session_id: Option<&'a str>,
    }

    pub fn event(input: EventInput<'_>) -> String {
        let mut parts = Vec::new();
        labelled(&mut parts, "thread", input.thread_id);
        labelled(&mut parts, "command", input.command_id);
        labelled(&mut parts, "provider-session", input.provider_session_id);
        random_id("event", &parts)
    }

    pub fn raw_event(provider_session_id: &str, method: Option<&str>) -> String {
        let mut parts = vec!["provider-session", provider_session_id];
        labelled(&mut parts, "method", method);
        random_id("raw-event", &parts)
    }

    pub fn project(fixture_name: &str) -> String {
        random_id("project", &["fixture", fixture_name])
    }

    pub fn thread(fixture_name: Option<&str>, project_id: Option<&str>) -> String {
        let mut parts = Vec::new();
        labelled(&mut parts, "fixture", fixture_name);
        labelled(&mut parts, "project", project_id);
        random_id("thread", &parts)
    }

    pub fn message(thread_id: &str, ordinal: i64) -> String {
        random_id(
            "message",
            &["thread", thread_id, "ordinal", &ordinal.to_string()],
        )
    }

    pub fn provider_session(provider_instance_id: &str, thread_id: &str) -> String {
        random_id(
            "provider-session",
            &[
                "provider-instance",
                provider_instance_id,
                "thread",
                thread_id,
            ],
        )
    }

    pub fn runtime_request(
        driver: &str,
        provider_turn_id: Option<&str>,
        native_request_id: Option<&str>,
    ) -> String {
        let mut parts = vec!["provider", driver];
        labelled(&mut parts, "provider-turn", provider_turn_id);
        labelled(&mut parts, "native-request", native_request_id);
        random_id("runtime-request", &parts)
    }

    pub fn checkpoint_scope(thread_id: &str, name: &str) -> String {
        join_id("checkpoint-scope", &["thread", thread_id, "name", name])
    }

    pub fn checkpoint(checkpoint_scope_id: &str, name: &str) -> String {
        join_id("checkpoint", &["scope", checkpoint_scope_id, "name", name])
    }

    pub fn context_handoff(
        thread_id: &str,
        from_provider_instance_id: &str,
        to_provider_instance_id: &str,
    ) -> String {
        random_id(
            "context-handoff",
            &[
                "thread",
                thread_id,
                "from-provider-instance",
                from_provider_instance_id,
                "to-provider-instance",
                to_provider_instance_id,
            ],
        )
    }

    pub fn context_transfer(
        source_thread_id: &str,
        target_thread_id: &str,
        transfer_type: &str,
    ) -> String {
        random_id(
            "context-transfer",
            &[
                "type",
                transfer_type,
                "source-thread",
                source_thread_id,
                "target-thread",
                target_thread_id,
            ],
        )
    }

    pub fn plan(thread_id: &str, run_id: Option<&str>, driver: &str) -> String {
        let mut parts = vec!["thread", thread_id, "provider", driver];
        labelled(&mut parts, "run", run_id);
        random_id("plan", &parts)
    }
}

/// `derive`; `subagentThread` is [`IdAllocatorV2::subagent_thread`], which knows the legacy ids.
pub mod derive {
    use super::join_id;

    fn native_thread(
        prefix: &str,
        driver: &str,
        provider_instance_id: Option<&str>,
        native_thread_id: &str,
    ) -> String {
        let mut parts = vec!["provider", driver];
        if let Some(instance) = provider_instance_id {
            parts.extend(["provider-instance", instance]);
        }
        parts.extend(["native-thread", native_thread_id]);
        join_id(prefix, &parts)
    }

    pub fn provider_session(provider_instance_id: &str) -> String {
        join_id(
            "provider-session",
            &["provider-instance", provider_instance_id, "shared"],
        )
    }

    pub fn delegated_task_node(command_id: &str) -> String {
        join_id("node", &["delegated-task", command_id])
    }

    pub fn delegated_task_thread(command_id: &str) -> String {
        join_id("thread", &["delegated-task", command_id])
    }

    pub fn delegated_task_message(command_id: &str) -> String {
        join_id("message", &["delegated-task", command_id])
    }

    pub fn delegated_task_turn_item(command_id: &str) -> String {
        join_id("turn-item", &["delegated-task", command_id])
    }

    pub fn created_thread_turn_item(command_id: &str) -> String {
        join_id("turn-item", &["created-thread", command_id])
    }

    /// `deriveThreadFromProviderThread`.
    pub fn thread_from_provider_thread(
        driver: &str,
        provider_instance_id: Option<&str>,
        native_thread_id: &str,
    ) -> String {
        native_thread("thread", driver, provider_instance_id, native_thread_id)
    }

    pub fn run(thread_id: &str, ordinal: i64) -> String {
        join_id(
            "run",
            &["thread", thread_id, "ordinal", &ordinal.to_string()],
        )
    }

    pub fn run_attempt(run_id: &str, attempt_ordinal: i64) -> String {
        join_id(
            "run-attempt",
            &["run", run_id, "attempt", &attempt_ordinal.to_string()],
        )
    }

    pub fn root_node(run_id: &str) -> String {
        join_id("node", &["run", run_id, "root"])
    }

    pub fn root_node_attempt(run_id: &str, attempt_ordinal: i64) -> String {
        join_id(
            "node",
            &[
                "run",
                run_id,
                "attempt",
                &attempt_ordinal.to_string(),
                "root",
            ],
        )
    }

    pub fn user_turn_item(message_id: &str) -> String {
        join_id("turn-item", &["message", message_id])
    }

    pub fn run_signal_turn_item(run_id: &str, signal: &str) -> String {
        join_id("turn-item", &["run", run_id, "signal", signal])
    }

    /// `deriveProviderThread`.
    pub fn provider_thread(
        driver: &str,
        provider_instance_id: Option<&str>,
        native_thread_id: &str,
    ) -> String {
        native_thread(
            "provider-thread",
            driver,
            provider_instance_id,
            native_thread_id,
        )
    }

    pub fn provider_turn(driver: &str, native_turn_id: &str) -> String {
        join_id(
            "provider-turn",
            &["provider", driver, "native-turn", native_turn_id],
        )
    }

    pub fn node_from_provider_item(driver: &str, native_item_id: &str) -> String {
        join_id("node", &["provider", driver, "native-item", native_item_id])
    }

    pub fn message_from_provider_item(driver: &str, native_item_id: &str) -> String {
        join_id(
            "message",
            &["provider", driver, "native-item", native_item_id],
        )
    }

    pub fn turn_item_from_provider_item(driver: &str, native_item_id: &str) -> String {
        join_id(
            "turn-item",
            &["provider", driver, "native-item", native_item_id],
        )
    }

    pub fn approval_node(request_id: &str) -> String {
        join_id("node", &["runtime-request", request_id])
    }

    pub fn approval_turn_item(request_id: &str) -> String {
        join_id("turn-item", &["runtime-request", request_id])
    }
}

/// `IdAllocatorV2`; the default is `layer`.
#[derive(Debug, Clone, Default)]
pub struct IdAllocatorV2 {
    legacy_thread_ids: HashSet<String>,
}

/// `layerWithLegacySubagentThreads`, for adapters: subagent threads already stored under a legacy
/// derived id keep that id.
pub fn layer_with_legacy_subagent_threads(legacy_thread_ids: HashSet<String>) -> IdAllocatorV2 {
    IdAllocatorV2 { legacy_thread_ids }
}

impl IdAllocatorV2 {
    /// Agents quote subagent thread ids back to thread tools, and the native id often nests the
    /// parent's encoded ids, so a new id is a short stable hash. Adapters re-derive child ids on
    /// resume, so a child stored under its legacy id keeps it.
    pub fn subagent_thread(
        &self,
        driver: &str,
        provider_instance_id: Option<&str>,
        native_thread_id: &str,
    ) -> String {
        let legacy =
            derive::thread_from_provider_thread(driver, provider_instance_id, native_thread_id);
        if self.legacy_thread_ids.contains(&legacy) {
            return legacy;
        }
        let digest: String = Sha256::digest(legacy.as_bytes())
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("thread:subagent:{digest}")
    }
}

impl AcpIdAllocator for IdAllocatorV2 {
    fn node_from_provider_item(&self, driver: &str, native_item_id: &str) -> String {
        derive::node_from_provider_item(driver, native_item_id)
    }

    fn message_from_provider_item(&self, driver: &str, native_item_id: &str) -> String {
        derive::message_from_provider_item(driver, native_item_id)
    }

    fn turn_item_from_provider_item(&self, driver: &str, native_item_id: &str) -> String {
        derive::turn_item_from_provider_item(driver, native_item_id)
    }

    fn provider_turn(&self, driver: &str, native_turn_id: &str) -> String {
        derive::provider_turn(driver, native_turn_id)
    }

    fn provider_thread(
        &self,
        driver: &str,
        provider_instance_id: &str,
        native_thread_id: &str,
    ) -> String {
        derive::provider_thread(driver, Some(provider_instance_id), native_thread_id)
    }

    fn subagent_thread(
        &self,
        driver: &str,
        provider_instance_id: &str,
        native_thread_id: &str,
    ) -> String {
        self.subagent_thread(driver, Some(provider_instance_id), native_thread_id)
    }

    fn approval_node(&self, request_id: &str) -> String {
        derive::approval_node(request_id)
    }

    fn approval_turn_item(&self, request_id: &str) -> String {
        derive::approval_turn_item(request_id)
    }

    fn allocate_plan(&self, thread_id: &str, run_id: &str, driver: &str) -> String {
        allocate::plan(thread_id, Some(run_id), driver)
    }

    fn allocate_runtime_request(
        &self,
        driver: &str,
        provider_turn_id: &str,
        native_request_id: &str,
    ) -> String {
        allocate::runtime_request(driver, Some(provider_turn_id), Some(native_request_id))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// The id without its last part, which must be a version 4 UUID.
    fn stem(id: &str) -> &str {
        let (stem, last) = id.rsplit_once(':').unwrap();
        assert_eq!(last.len(), 36, "{id}");
        assert_eq!(uuid::Uuid::parse_str(last).unwrap().get_version_num(), 4);
        assert_eq!(last, last.to_lowercase());
        stem
    }

    // apps/server/src/provider/ProviderOrchestrationAdapterInfrastructure.test.ts:17, the
    // allocator's half.
    #[test]
    fn subagent_threads_stored_under_a_legacy_id_keep_it_when_re_derived() {
        let legacy_id = derive::thread_from_provider_thread("claudeAgent", None, "parent:task-1");
        assert_eq!(
            legacy_id,
            "thread:provider:claudeAgent:native-thread:parent%3Atask-1"
        );
        let ids = layer_with_legacy_subagent_threads(HashSet::from([legacy_id.clone()]));
        assert_eq!(
            ids.subagent_thread("claudeAgent", None, "parent:task-1"),
            legacy_id
        );
        let fresh = ids.subagent_thread("claudeAgent", None, "parent:task-2");
        let digest = fresh.strip_prefix("thread:subagent:").unwrap();
        assert_eq!(digest.len(), 16);
        assert!(digest.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    }

    // The digests are what Node's `createHash("sha256")` gives for the legacy ids.
    #[test]
    fn subagent_thread_digests_match_node() {
        let ids = IdAllocatorV2::default();
        assert_eq!(
            ids.subagent_thread("claudeAgent", None, "parent:task-1"),
            "thread:subagent:e96e5d65df04f7cd"
        );
        assert_eq!(
            ids.subagent_thread("codex", Some("codex:1"), "é/ü 🚀"),
            "thread:subagent:612713ae16c24cc8"
        );
    }

    #[test]
    fn encodes_parts_as_encode_uri_component_does() {
        assert_eq!(
            derive::user_turn_item("a b/c:é🚀!'()*~-_.%"),
            "turn-item:message:a%20b%2Fc%3A%C3%A9%F0%9F%9A%80!'()*~-_.%25"
        );
        assert_eq!(derive::user_turn_item(""), "turn-item:message:");
    }

    #[test]
    fn derives_every_id() {
        for (id, expected) in [
            (
                derive::provider_session("i:1"),
                "provider-session:provider-instance:i%3A1:shared",
            ),
            (
                derive::delegated_task_node("c:1"),
                "node:delegated-task:c%3A1",
            ),
            (
                derive::delegated_task_thread("c:1"),
                "thread:delegated-task:c%3A1",
            ),
            (
                derive::delegated_task_message("c:1"),
                "message:delegated-task:c%3A1",
            ),
            (
                derive::delegated_task_turn_item("c:1"),
                "turn-item:delegated-task:c%3A1",
            ),
            (
                derive::created_thread_turn_item("c:1"),
                "turn-item:created-thread:c%3A1",
            ),
            (
                derive::thread_from_provider_thread("codex", Some("i"), "n"),
                "thread:provider:codex:provider-instance:i:native-thread:n",
            ),
            (
                derive::thread_from_provider_thread("codex", None, "n"),
                "thread:provider:codex:native-thread:n",
            ),
            (derive::run("t:1", 2), "run:thread:t%3A1:ordinal:2"),
            (
                derive::run_attempt("r:1", 3),
                "run-attempt:run:r%3A1:attempt:3",
            ),
            (derive::root_node("r:1"), "node:run:r%3A1:root"),
            (
                derive::root_node_attempt("r:1", 3),
                "node:run:r%3A1:attempt:3:root",
            ),
            (derive::user_turn_item("m:1"), "turn-item:message:m%3A1"),
            (
                derive::run_signal_turn_item("r:1", "s t"),
                "turn-item:run:r%3A1:signal:s%20t",
            ),
            (
                derive::provider_thread("codex", Some("i"), "n"),
                "provider-thread:provider:codex:provider-instance:i:native-thread:n",
            ),
            (
                derive::provider_thread("codex", None, "n"),
                "provider-thread:provider:codex:native-thread:n",
            ),
            (
                derive::provider_turn("codex", "n"),
                "provider-turn:provider:codex:native-turn:n",
            ),
            (
                derive::node_from_provider_item("codex", "n"),
                "node:provider:codex:native-item:n",
            ),
            (
                derive::message_from_provider_item("codex", "n"),
                "message:provider:codex:native-item:n",
            ),
            (
                derive::turn_item_from_provider_item("codex", "n"),
                "turn-item:provider:codex:native-item:n",
            ),
            (derive::approval_node("q:1"), "node:runtime-request:q%3A1"),
            (
                derive::approval_turn_item("q:1"),
                "turn-item:runtime-request:q%3A1",
            ),
        ] {
            assert_eq!(id, expected);
        }
    }

    #[test]
    fn allocates_every_random_id() {
        for (id, expected) in [
            (allocate::command("f", "c d"), "command:fixture:f:c%20d"),
            (allocate::event(allocate::EventInput::default()), "event"),
            (
                allocate::event(allocate::EventInput {
                    thread_id: Some("t"),
                    command_id: Some("c"),
                    provider_session_id: Some("s"),
                }),
                "event:thread:t:command:c:provider-session:s",
            ),
            (
                allocate::raw_event("s", None),
                "raw-event:provider-session:s",
            ),
            (
                allocate::raw_event("s", Some("turn/start")),
                "raw-event:provider-session:s:method:turn%2Fstart",
            ),
            (allocate::project("f"), "project:fixture:f"),
            (allocate::thread(None, None), "thread"),
            (
                allocate::thread(Some("f"), Some("p")),
                "thread:fixture:f:project:p",
            ),
            (allocate::message("t", 4), "message:thread:t:ordinal:4"),
            (
                allocate::provider_session("i", "t"),
                "provider-session:provider-instance:i:thread:t",
            ),
            (
                allocate::runtime_request("codex", None, None),
                "runtime-request:provider:codex",
            ),
            (
                allocate::runtime_request("codex", Some("u"), Some("n")),
                "runtime-request:provider:codex:provider-turn:u:native-request:n",
            ),
            (
                allocate::context_handoff("t", "a", "b"),
                "context-handoff:thread:t:from-provider-instance:a:to-provider-instance:b",
            ),
            (
                allocate::context_transfer("a", "b", "fork"),
                "context-transfer:type:fork:source-thread:a:target-thread:b",
            ),
            (
                allocate::plan("t", None, "codex"),
                "plan:thread:t:provider:codex",
            ),
            (
                allocate::plan("t", Some("r"), "codex"),
                "plan:thread:t:provider:codex:run:r",
            ),
        ] {
            assert_eq!(stem(&id), expected);
        }
        assert_ne!(allocate::project("f"), allocate::project("f"));
    }

    #[test]
    fn checkpoint_ids_are_stable() {
        let scope = allocate::checkpoint_scope("t:1", "main");
        assert_eq!(scope, "checkpoint-scope:thread:t%3A1:name:main");
        assert_eq!(
            allocate::checkpoint(&scope, "turn 1"),
            "checkpoint:scope:checkpoint-scope%3Athread%3At%253A1%3Aname%3Amain:name:turn%201"
        );
    }

    #[test]
    fn recognizes_delegated_task_threads() {
        assert!(is_delegated_task_thread(&derive::delegated_task_thread(
            "c"
        )));
        assert!(!is_delegated_task_thread("thread:delegated-task"));
        assert!(!is_delegated_task_thread(&allocate::thread(None, None)));
    }

    #[test]
    fn gives_the_acp_adapter_the_same_ids() {
        let ids: &dyn AcpIdAllocator = &IdAllocatorV2::default();
        assert_eq!(
            ids.provider_thread("codex", "i", "n"),
            derive::provider_thread("codex", Some("i"), "n")
        );
        assert_eq!(
            ids.subagent_thread("codex", "codex:1", "é/ü 🚀"),
            "thread:subagent:612713ae16c24cc8"
        );
        assert_eq!(
            stem(&ids.allocate_plan("t", "r", "codex")),
            "plan:thread:t:provider:codex:run:r"
        );
        assert_eq!(
            stem(&ids.allocate_runtime_request("codex", "u", "n")),
            "runtime-request:provider:codex:provider-turn:u:native-request:n"
        );
    }

    #[test]
    fn names_the_kind_in_the_error() {
        let error = IdAllocatorV2AllocationError {
            kind: IdAllocatorV2Kind::RawEvent,
            input: None,
            cause: None,
        };
        assert_eq!(
            error.to_string(),
            "Failed to allocate orchestration raw_event id."
        );
    }
}
