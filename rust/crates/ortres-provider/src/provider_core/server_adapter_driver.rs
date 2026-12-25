#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/adapterDriver.ts`.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderAdapterDriverCreateError {
    pub driver: String,
    pub instance_id: String,
    pub detail: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for ProviderAdapterDriverCreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Failed to create orchestration-v2 provider adapter {} ({}): {}",
            self.instance_id, self.driver, self.detail
        )
    }
}

impl std::error::Error for ProviderAdapterDriverCreateError {}

pub type ProviderAdapterDriverCreateInput<Config> = ProviderDriverCreateInput<Config>;

/// `configSchema`'s decoding.
pub type DecodeConfigFn<Config> = Box<dyn Fn(&Value) -> Result<Config, String> + Send + Sync>;

/// Decodes the settings struct of a driver. Serde would also fill the struct from an array.
pub fn decode_config<Config: DeserializeOwned>(value: &Value) -> Result<Config, String> {
    if !value.is_object() {
        return Err(format!("not a settings object: {value}"));
    }
    Config::deserialize(value).map_err(|error| error.to_string())
}

pub type CreateAdapterFn<Config> = Box<
    dyn Fn(
            ProviderAdapterDriverCreateInput<Config>,
        ) -> BoxFuture<
            'static,
            Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterDriverCreateError>,
        > + Send
        + Sync,
>;

/// `ProviderAdapterDriver`. `create` holds the services TypeScript takes from its context.
pub struct ProviderAdapterDriver<Config> {
    pub driver_kind: String,
    pub config_schema: DecodeConfigFn<Config>,
    pub default_config: Box<dyn Fn() -> Config + Send + Sync>,
    pub create: CreateAdapterFn<Config>,
}

pub type AnyProviderAdapterDriver = ProviderAdapterDriver<Value>;

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn error_message() {
        let err = ProviderAdapterDriverCreateError {
            driver: "claude".to_string(),
            instance_id: "default".to_string(),
            detail: "missing api key".to_string(),
            cause: None,
        };
        assert_eq!(
            err.to_string(),
            "Failed to create orchestration-v2 provider adapter default (claude): missing api key"
        );
    }
}
