//! `detach` and `otherWorkingThreads`: a thread leaves a session that others may still use.

use std::sync::Arc;

use super::manager::Manager;
use super::{DetachProviderSessionInput, ProviderSessionManagerV2Result};

impl Manager {
    /// `detach`. It takes `thread_attachment` of each thread it unloads, one after another.
    pub(super) async fn detach(
        self: Arc<Self>,
        input: DetachProviderSessionInput,
    ) -> ProviderSessionManagerV2Result<()> {
        let _ = input;
        todo!("X198: detach")
    }

    /// `otherWorkingThreads`
    pub(super) async fn other_working_threads(
        self: Arc<Self>,
        provider_session_id: String,
        thread_id: String,
    ) -> Vec<String> {
        let _ = (provider_session_id, thread_id);
        todo!("X198: other_working_threads")
    }
}
