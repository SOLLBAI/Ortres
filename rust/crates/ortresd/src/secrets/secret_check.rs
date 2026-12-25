#![allow(dead_code)]

//! Port of `apps/server/src/secrets/SecretCheck.ts`.

use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde::Serialize;

use crate::provider::provider_registry::ProviderRegistry;
use crate::server_secret_resolver::{self, SecretResolver};
use crate::settings_secret_value::SecretReference;

/// `SecretSourceCheckResult` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag")]
pub enum SecretSourceCheckResult {
    Resolved,
    Failed { detail: String },
}

/// `SecretCheck`.
pub struct SecretCheck {
    resolver: SecretResolver,
    provider_registry: Arc<dyn ProviderRegistry>,
}

/// `layer`.
pub fn layer(
    resolver: SecretResolver,
    provider_registry: Arc<dyn ProviderRegistry>,
) -> SecretCheck {
    SecretCheck {
        resolver,
        provider_registry,
    }
}

impl SecretCheck {
    /// Reads one secret fresh for the Settings "check" button and never returns the value. A
    /// readable secret also rebuilds the provider instances that read it, from that same read.
    pub async fn check(&self, reference: &SecretReference) -> SecretSourceCheckResult {
        let wanted = server_secret_resolver::SecretReference {
            provider: reference.provider.clone(),
            reference: reference.reference.clone(),
        };
        let mut values = self.resolver.read(&[wanted], true).await;
        let value = values.pop().flatten();
        let Some(value) = value.filter(|value| !js_trim(value).is_empty()) else {
            let label = self.resolver.label(&reference.provider);
            return SecretSourceCheckResult::Failed {
                detail: format!(
                    "Could not read this secret from \"{label}\". Check the provider's settings and that its store is unlocked."
                ),
            };
        };
        self.provider_registry
            .apply_secret_and_refresh(reference, &value)
            .await;
        SecretSourceCheckResult::Resolved
    }
}

#[cfg(test)]
#[path = "secret_check_tests.rs"]
mod secret_check_tests;
