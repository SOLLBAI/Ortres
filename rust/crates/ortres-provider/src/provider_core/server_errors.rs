#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/errors.ts`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDriverError {
    pub driver: String,
    pub instance_id: String,
    pub detail: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for ProviderDriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Provider driver '{}' failed to create instance '{}': {}",
            self.driver, self.instance_id, self.detail
        )
    }
}

impl std::error::Error for ProviderDriverError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCredentialError {
    pub operation: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for ProviderCredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Could not {} stored provider credentials.",
            self.operation
        )
    }
}

impl std::error::Error for ProviderCredentialError {}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn driver_error_message() {
        let err = ProviderDriverError {
            driver: "claude".to_string(),
            instance_id: "default".to_string(),
            detail: "missing key".to_string(),
            cause: None,
        };
        assert_eq!(
            err.to_string(),
            "Provider driver 'claude' failed to create instance 'default': missing key"
        );
    }

    #[test]
    fn credential_error_message() {
        let err = ProviderCredentialError {
            operation: "get".to_string(),
            cause: None,
        };
        assert_eq!(
            err.to_string(),
            "Could not get stored provider credentials."
        );
    }
}
