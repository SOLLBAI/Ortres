//! The ids of `IdAllocatorV2` that differ on every call. The others are `derive::…` functions.

use ortres_provider::provider_core::server_id_allocator::allocate::EventInput;
use ortres_provider::provider_core::server_id_allocator::{IdAllocatorV2, allocate};

/// `idAllocator.allocate`, the members the orchestrator uses. `contextHandoff` belongs to
/// [`crate::context_handoff_service`].
pub trait OrchestratorIds: Send + Sync {
    fn event(&self, input: EventInput<'_>) -> String;
    fn message(&self, thread_id: &str, ordinal: i64) -> String;
    fn provider_session(&self, provider_instance_id: &str, thread_id: &str) -> String;
    fn context_transfer(
        &self,
        source_thread_id: &str,
        target_thread_id: &str,
        transfer_type: &str,
    ) -> String;
}

impl OrchestratorIds for IdAllocatorV2 {
    fn event(&self, input: EventInput<'_>) -> String {
        allocate::event(input)
    }

    fn message(&self, thread_id: &str, ordinal: i64) -> String {
        allocate::message(thread_id, ordinal)
    }

    fn provider_session(&self, provider_instance_id: &str, thread_id: &str) -> String {
        allocate::provider_session(provider_instance_id, thread_id)
    }

    fn context_transfer(
        &self,
        source_thread_id: &str,
        target_thread_id: &str,
        transfer_type: &str,
    ) -> String {
        allocate::context_transfer(source_thread_id, target_thread_id, transfer_type)
    }
}
