#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderInstanceRegistryMutator.ts`.
//!
//! Reconcile closes removed/replaced scopes before creating replacements: at most one live
//! instance per id.
//!
//! The TS file declares only the service's shape. `ProviderInstanceRegistry.ts` implements it.

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::settings_secret_value::SecretReference;

/// `ProviderInstanceConfigMap`: instance configurations by instance id, as settings hold them.
pub type ProviderInstanceConfigMap = Map<String, Value>;

/// `ProviderInstanceRegistryMutator`
pub trait ProviderInstanceRegistryMutator: Send + Sync {
    fn reconcile(&self, config_map: ProviderInstanceConfigMap) -> BoxFuture<'_, ()>;

    /// Re-reads the secrets of every instance, or one, and rebuilds those whose secrets changed.
    fn reload_secrets(&self, instance_id: Option<String>) -> BoxFuture<'_, ()>;

    /// Rebuilds these live instances from their current configuration and the host environment.
    fn rebuild(&self, instance_ids: Vec<String>) -> BoxFuture<'_, ()>;

    /// Rebuilds the instances that read `reference` with `value`, keeping the other secrets a live
    /// instance holds, and returns them. A parked instance reads its other secrets from the
    /// resolver.
    fn apply_secret(&self, reference: SecretReference, value: String)
    -> BoxFuture<'_, Vec<String>>;
}
