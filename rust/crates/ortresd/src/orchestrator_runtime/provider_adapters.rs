#![allow(dead_code)]
//! The provider instances as `ProviderAdapterRegistry.ts` reads them.
//!
//! A driver puts its adapter in with
//! [`boxed_adapter`](ortres_provider::provider_core::server_driver::boxed_adapter); nothing else
//! registers it with the orchestrator.

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_orchestration::provider_adapter_registry::{
    CompatibilityOf, ProviderAdapterAuth, ProviderAdapterInstances, ProviderAdapterRegistryV2,
    RegisteredProviderInstance, from_provider_instance_registry,
};
use ortres_provider::provider_acp_registry::server_driver::AcpRegistryAuthController;
use ortres_provider::provider_core::server_compatibility::CompatibilityAdvisory;
use ortres_provider::provider_core::server_provider_auth_flow::Controller;
use ortres_provider::provider_cursor::server_auth::ProviderAuthController as CursorController;

use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::model_manifest::{ModelManifestData, provider_compatibility};
use crate::provider::provider_instance_registry::{ProviderInstance, ProviderInstanceRegistry};

/// The model manifest now; it may change while the server runs.
pub type CurrentManifest = Arc<dyn Fn() -> Arc<ModelManifestData> + Send + Sync>;

type AdapterAuth = Option<Arc<dyn ProviderAdapterAuth>>;

/// `ProviderAdapterRegistry.layerFromProviderInstanceRegistry`.
pub fn provider_adapter_registry(
    instances: Arc<dyn ProviderInstanceRegistry>,
    manifest: CurrentManifest,
) -> Arc<dyn ProviderAdapterRegistryV2> {
    let compatibility: CompatibilityOf = Arc::new(move |driver, version| {
        let advisory = provider_compatibility(&manifest(), driver, Some(version))?;
        Some(CompatibilityAdvisory {
            status: advisory.status,
            recommended_version: advisory.recommended_version,
            recommended_range: advisory.recommended_range,
        })
    });
    from_provider_instance_registry(Arc::new(AdapterInstances(instances)), compatibility)
}

struct AdapterInstances(Arc<dyn ProviderInstanceRegistry>);

impl ProviderAdapterInstances for AdapterInstances {
    fn get_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Option<RegisteredProviderInstance>> {
        let found = self.0.get_instance(instance_id).and_then(registered);
        std::future::ready(found).boxed()
    }

    fn list_instances(&self) -> BoxFuture<'static, Vec<RegisteredProviderInstance>> {
        let all = self.0.list_instances();
        std::future::ready(all.into_iter().filter_map(registered).collect()).boxed()
    }
}

/// `None`, with an error in the log, for an instance the orchestrator must not start sessions of:
/// one without an adapter, or with a sign-in this module cannot ask whether it is changing.
fn registered(instance: ProviderInstance) -> Option<RegisteredProviderInstance> {
    let members = instance
        .driver_members
        .downcast_ref::<BuiltInDriverMembers>();
    let adapter = members.and_then(BuiltInDriverMembers::provider_adapter);
    let auth = members.map(|members| adapter_auth(&instance.driver_kind, members));
    let (Some(members), Some(orchestration_adapter), Some(Ok(auth))) = (members, adapter, auth)
    else {
        tracing::error!(
            instance_id = %instance.instance_id,
            driver = %instance.driver_kind,
            "Provider instance has no orchestration adapter"
        );
        return None;
    };
    Some(RegisteredProviderInstance {
        continuation_key: members.continuation_identity.continuation_key.clone(),
        display_name: (instance.display_name)(),
        get_snapshot: instance.snapshot.get_snapshot,
        refresh_snapshot: instance.snapshot.refresh,
        instance_id: instance.instance_id,
        driver_kind: instance.driver_kind,
        enabled: instance.enabled,
        orchestration_adapter,
        auth,
    })
}

struct UnknownAuth;

fn adapter_auth(driver: &str, members: &BuiltInDriverMembers) -> Result<AdapterAuth, UnknownAuth> {
    let Some(auth) = &members.auth else {
        return Ok(None);
    };
    if let Some(auth) = auth.downcast_ref::<Controller>() {
        Ok(Some(Arc::new(auth.clone())))
    } else if let Some(auth) = auth.downcast_ref::<AcpRegistryAuthController>() {
        Ok(Some(Arc::new(auth.controller.clone())))
    } else if let Some(auth) = auth.downcast_ref::<CursorController>() {
        Ok(Some(Arc::new(auth.clone())))
    } else if driver == "antigravity" {
        // Its controller has none of the members a session start asks for.
        Ok(None)
    } else {
        Err(UnknownAuth)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "provider_adapters_tests.rs"]
mod tests;
