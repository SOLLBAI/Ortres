//! Provider sessions that a command opens, asks about or ends.

use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;

use super::prelude::*;

impl Orchestrator {
    /// `sessionHasBackgroundWork`: detaching kills background work running inside the provider
    /// process. Sessions shared across threads are asked per thread.
    pub(crate) async fn session_has_background_work(
        &self,
        detaching: &Value,
        provider_threads: &[Value],
    ) -> bool {
        let session_id = required(detaching, "id");
        let Ok(Some(runtime)) = self.services.provider_sessions.get(session_id).await else {
            return false;
        };
        let shared = detaching["capabilities"]["sessions"]["supportsMultipleProviderThreadsPerSession"]
            == true;
        if !shared && let Some(probe) = runtime.has_pending_background_work() {
            return probe.await;
        }
        for provider_thread in provider_threads {
            if text(provider_thread, "providerSessionId") == Some(session_id)
                && let Some(probe) =
                    runtime.has_pending_background_work_for_thread(provider_thread.clone(), None)
                && probe.await
            {
                return true;
            }
        }
        false
    }

    /// `providerSessionIdFor`.
    pub(crate) async fn provider_session_id_for(
        &self,
        adapter: &dyn ProviderAdapterV2,
        provider_instance_id: &str,
        thread_id: &str,
    ) -> Result<String, WriteCause> {
        let capabilities = adapter.get_capabilities().await?;
        let shared = capabilities["sessions"]["supportsMultipleProviderThreadsPerSession"] == true;
        Ok(if shared {
            derive::provider_session(provider_instance_id)
        } else {
            self.services
                .id_allocator
                .provider_session(provider_instance_id, thread_id)
        })
    }
}
