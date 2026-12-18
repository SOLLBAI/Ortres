#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/adapterDriver.ts`.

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

#[derive(Debug, Clone)]
pub struct ProviderAdapterDriverCreateInput {
    pub driver: String,
    pub instance_id: String,
    pub config: serde_json::Value,
}

/// Mirrors `ProviderAdapterDriver`
#[derive(Debug, Clone)]
pub struct ProviderAdapterDriver {
    pub driver_kind: String,
    // config schema and default config omitted for brevity — represented as generic in TS, here we keep minimal
}

pub type AnyProviderAdapterDriver = ProviderAdapterDriver;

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
