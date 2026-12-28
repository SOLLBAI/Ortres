#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-core/src/server/driver.ts`.
//!
//! Most of the TypeScript file is interface declarations. This port keeps the same declaration
//! names and fields, mapping Effect values to boxed futures and using opaque values for contract
//! or sibling-module interfaces that are not available to `ortres-provider`.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use futures::future::BoxFuture;

use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDriverMetadata {
    pub display_name: String,
    /// Defaults to true; false rejects multiple instances of a global resource.
    pub supports_multiple_instances: Option<bool>,
    pub has_default_instance: Option<bool>,
}

/// `ServerProvider & Pick<ServerProviderWorkspaceSnapshot, "slashCommandsPending" |
/// "optionDescriptors"> & { workspaceModels?, workspaceModelsPending? }`.
///
/// The generated contract types are not available to this crate, so this stays as the JSON shape
/// of the intersection.
pub type ProviderWorkspaceSnapshot = serde_json::Value;

pub struct ProviderInstance {
    pub instance_id: String,
    pub driver_kind: String,
    pub continuation_identity: ProviderContinuationIdentity,
    pub display_name: Option<String>,
    pub accent_color: Option<String>,
    pub enabled: bool,
    pub snapshot: serde_json::Value,
    pub snapshot_for_cwd: Option<
        Box<
            dyn Fn(
                    &str,
                )
                    -> BoxFuture<'static, Result<ProviderWorkspaceSnapshot, ProviderDriverError>>
                + Send
                + Sync,
        >,
    >,
    /// Cwds whose workspace skills or models may have changed. The stream must end when the
    /// instance is torn down.
    pub workspace_rescans: Option<futures::stream::BoxStream<'static, String>>,
    pub refresh_models:
        Option<Box<dyn Fn() -> BoxFuture<'static, Result<(), ProviderDriverError>> + Send + Sync>>,
    pub invalidate_caches: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
    /// Moves a long-lived service onto a newly updated binary before its version is read back.
    pub after_update:
        Option<Box<dyn Fn() -> BoxFuture<'static, Result<(), ProviderDriverError>> + Send + Sync>>,
    pub consume_reset_credit: Option<
        Box<
            dyn Fn(Option<String>) -> BoxFuture<'static, Result<String, ProviderDriverError>>
                + Send
                + Sync,
        >,
    >,
    /// It holds an `Arc<dyn ProviderAdapterV2>`: see [`boxed_adapter`].
    pub orchestration_adapter: Box<dyn Any + Send + Sync>,
    pub text_generation: Box<dyn Any + Send + Sync>,
    pub auth: Option<Box<dyn Any + Send + Sync>>,
    pub acp_session_management: Option<serde_json::Value>,
}

/// An `orchestration_adapter` that the orchestrator can use.
pub fn boxed_adapter(adapter: impl ProviderAdapterV2 + 'static) -> Box<dyn Any + Send + Sync> {
    Box::new(Arc::new(adapter) as Arc<dyn ProviderAdapterV2>)
}

impl ProviderInstance {
    /// `None` when the driver put something else in `orchestration_adapter`.
    pub fn provider_adapter(&self) -> Option<Arc<dyn ProviderAdapterV2>> {
        self.orchestration_adapter
            .downcast_ref::<Arc<dyn ProviderAdapterV2>>()
            .cloned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderContinuationIdentity {
    pub driver_kind: String,
    pub continuation_key: String,
}

pub fn default_provider_continuation_identity(
    driver_kind: &str,
    instance_id: &str,
) -> ProviderContinuationIdentity {
    ProviderContinuationIdentity {
        driver_kind: driver_kind.to_owned(),
        continuation_key: format!("{driver_kind}:instance:{instance_id}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDriverCreateInput<Config> {
    pub instance_id: String,
    pub display_name: Option<String>,
    pub accent_color: Option<String>,
    pub environment: Vec<serde_json::Value>,
    pub enabled: bool,
    pub config: Config,
    /// The enabled inference server this instance is linked to; unset when unlinked or disabled.
    pub inference_server_id: Option<String>,
}

/// create calls with different instanceId/config must share no mutable state.
pub struct ProviderDriver<Config, R = (), UsageR = ()> {
    pub driver_kind: String,
    pub metadata: ProviderDriverMetadata,
    /// `Schema.Codec<Config, unknown>`; schemas are represented as JSON values here.
    pub config_schema: serde_json::Value,
    pub default_config: Box<dyn Fn() -> Config + Send + Sync>,
    /// Failures become unavailable snapshots; never throw defects.
    pub create: Box<
        dyn Fn(
                ProviderDriverCreateInput<Config>,
            ) -> BoxFuture<'static, Result<ProviderInstance, ProviderDriverError>>
            + Send
            + Sync,
    >,
    pub usage: Option<Box<dyn Any + Send + Sync>>,
    requirements: PhantomData<fn() -> (R, UsageR)>,
}

impl<Config, R, UsageR> ProviderDriver<Config, R, UsageR> {
    /// Construct a driver (the phantom `requirements` field is set here).
    pub fn new(
        driver_kind: String,
        metadata: ProviderDriverMetadata,
        config_schema: serde_json::Value,
        default_config: Box<dyn Fn() -> Config + Send + Sync>,
        create: Box<
            dyn Fn(
                    ProviderDriverCreateInput<Config>,
                )
                    -> BoxFuture<'static, Result<ProviderInstance, ProviderDriverError>>
                + Send
                + Sync,
        >,
        usage: Option<Box<dyn Any + Send + Sync>>,
    ) -> Self {
        Self {
            driver_kind,
            metadata,
            config_schema,
            default_config,
            create,
            usage,
            requirements: PhantomData,
        }
    }
}

pub type AnyProviderDriver<R = (), UsageR = serde_json::Value> =
    ProviderDriver<serde_json::Value, R, UsageR>;

/// `Driver extends ProviderDriver<any, any, infer UsageR> ? UsageR : never`.
pub trait ProviderUsageReaderEnv {
    type UsageR;
}

impl<Config, R, UsageR> ProviderUsageReaderEnv for ProviderDriver<Config, R, UsageR> {
    type UsageR = UsageR;
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn default_continuation_identity_uses_driver_kind_and_instance_id() {
        let identity = default_provider_continuation_identity("claude", "default");
        assert_eq!(
            identity,
            ProviderContinuationIdentity {
                driver_kind: "claude".to_owned(),
                continuation_key: "claude:instance:default".to_owned(),
            }
        );
    }
}
