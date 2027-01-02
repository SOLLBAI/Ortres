#![allow(dead_code)]

//! `provider.install.*` of `apps/server/src/ws.ts`, over `ProviderInstallation`.
//!
//! A `read_*` function answers `None` for a payload Node refuses.

use std::future::Future;

use futures::StreamExt;
use futures::stream::BoxStream;
use ortres_protocol::Failure;
use ortres_protocol::server::ChunkStream;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use super::codex_installation::ProviderInstallState;
use super::provider_auth_rpc::read_instance;
use super::provider_installation::ProviderInstallation;
use crate::methods::{Deferred, hand_back_because, setup_failure};
use crate::settings_plain::utf16_len;

/// `SetupOperationId`.
const OPERATION_ID_MAX_LENGTH: usize = 128;

/// The methods of `ProviderInstallation`.
pub trait ProviderInstallationMethods {
    fn start(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>>;
    fn cancel(
        &self,
        instance_id: &str,
        operation_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>>;
    fn subscribe(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, ProviderSetupError>>;
    fn remove(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>>;
}

impl ProviderInstallationMethods for ProviderInstallation {
    fn start(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>> {
        ProviderInstallation::start(self, instance_id)
    }

    fn cancel(
        &self,
        instance_id: &str,
        operation_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>> {
        ProviderInstallation::cancel(self, instance_id, operation_id)
    }

    fn subscribe(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, ProviderSetupError>> {
        ProviderInstallation::subscribe(self, instance_id)
    }

    fn remove(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>> {
        ProviderInstallation::remove(self, instance_id)
    }
}

/// `ProviderInstallCancelInput`, as `(instanceId, operationId)`. The other three methods take
/// `ProviderSetupInput`, which [`read_instance`] reads.
pub fn read_cancel(payload: &Value) -> Option<(String, String)> {
    let operation_id = js_trim(payload.get("operationId")?.as_str()?);
    if operation_id.is_empty() || utf16_len(operation_id) > OPERATION_ID_MAX_LENGTH {
        return None;
    }
    Some((read_instance(payload)?, operation_id.to_owned()))
}

fn answer(result: Result<ProviderInstallState, ProviderSetupError>) -> Result<Value, Failure> {
    match result {
        Ok(state) => {
            serde_json::to_value(state).map_err(|_| hand_back_because(Deferred::Unsupported))
        }
        Err(error) => Err(setup_failure(&error)),
    }
}

/// `provider.install.start`.
pub async fn start<S: ProviderInstallationMethods>(
    service: &S,
    instance_id: String,
) -> Result<Value, Failure> {
    answer(service.start(&instance_id).await)
}

/// `provider.install.cancel`.
pub async fn cancel<S: ProviderInstallationMethods>(
    service: &S,
    (instance_id, operation_id): (String, String),
) -> Result<Value, Failure> {
    answer(service.cancel(&instance_id, &operation_id).await)
}

/// `provider.install.subscribe`. It stops watching when it is dropped.
pub fn subscribe<S: ProviderInstallationMethods>(service: &S, instance_id: &str) -> ChunkStream {
    service
        .subscribe(instance_id)
        .map(|state| answer(state).map(|state| vec![state]))
        .boxed()
}

/// `provider.install.remove`.
pub async fn remove<S: ProviderInstallationMethods>(
    service: &S,
    instance_id: String,
) -> Result<Value, Failure> {
    answer(service.remove(&instance_id).await)
}

#[cfg(test)]
#[path = "provider_installation_rpc_tests.rs"]
mod tests;
