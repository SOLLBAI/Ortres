#![allow(dead_code)]
//! `ProviderAuthService` for the ported orchestrator, which runs the sessions a sign-in stops.

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_orchestration::provider_runtime_recovery_service::inputs::RecoveryProjections;
use ortres_orchestration::provider_turn_start_service::{
    ProviderTurnStartAuth, TryHandlePromptCommandInput,
};
use ortres_orchestration::runtime_layer::MakeProviderAuth;
use ortres_orchestration::sql_client::SqlClient;
use ortres_store::recovery_thread_ids::RecoveryKind;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::provider_auth_service::{
    PromptCommandInput, ProviderAuthProjections, ProviderAuthService,
};

/// For when ortresd owns the provider instances and their sign-ins. Until then Node does, and
/// `NodeInstances` (orchestrator_runtime/node_instances.rs) asks it.
///
/// `HostPorts::make_provider_auth`. The `provider.auth.*` methods must use this same `auth`:
/// another would not wait for its changes, and would not stop these sessions.
pub fn make_provider_auth(auth: ProviderAuthService, sql: SqlClient) -> MakeProviderAuth {
    Box::new(move |sessions| {
        if !auth.run_sessions(Arc::new(sql), Arc::new(sessions)) {
            tracing::error!("The sign-ins already stop the sessions of other threads");
        }
        Arc::new(auth)
    })
}

impl ProviderAuthProjections for SqlClient {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
    ) -> BoxFuture<'static, Option<Vec<String>>> {
        let sql = self.clone();
        async move {
            RecoveryProjections::get_recovery_thread_ids(&sql, kind, None, None)
                .await
                .ok()
        }
        .boxed()
    }

    fn get_thread_records(&self, thread_id: &str) -> BoxFuture<'static, Option<Vec<Value>>> {
        let sql = self.clone();
        let thread_id = thread_id.to_owned();
        async move {
            let fields = [ProjectionRecordField::ProviderSessions];
            let filter = ProjectionRecordFilter::default();
            RecoveryProjections::get_thread_records(&sql, &thread_id, &fields, filter)
                .await
                .ok()
                .map(|records| records.provider_sessions)
        }
        .boxed()
    }
}

impl ProviderTurnStartAuth for ProviderAuthService {
    fn try_handle_prompt_command(
        &self,
        input: TryHandlePromptCommandInput,
    ) -> BoxFuture<'_, Result<bool, String>> {
        let input = PromptCommandInput {
            instance_id: input.instance_id,
            text: input.text,
            has_attachments: input.has_attachments,
            sent_by_person: input.sent_by_person,
        };
        async move {
            ProviderAuthService::try_handle_prompt_command(self, input)
                .await
                .map_err(|error| error.detail)
        }
        .boxed()
    }
}

#[cfg(test)]
#[path = "provider_turn_start_auth_tests.rs"]
mod tests;
