#![allow(dead_code)]
//! Port of `apps/server/src/provider/Errors.ts`.

use std::fmt;

// `ortresd` does not depend on `ortres-provider`, so its file is included directly.
#[path = "../../../ortres-provider/src/provider_core/server_errors.rs"]
mod server_errors;
#[allow(unused_imports)]
pub use server_errors::ProviderDriverError;

/// `ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE` (packages/contracts/src/orchestrationV2.ts).
pub const ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE: &str = "workspace_missing";

/// `ProviderInstanceNotFoundError`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInstanceNotFoundError {
    pub instance_id: String,
    pub cause: Option<String>,
}

impl ProviderInstanceNotFoundError {
    /// `message`
    pub fn message(&self) -> String {
        format!("No provider instance bound to id '{}'", self.instance_id)
    }
}

impl fmt::Display for ProviderInstanceNotFoundError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProviderInstanceNotFoundError {}

/// `ProviderWorkspaceMissingError`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderWorkspaceMissingError {
    pub thread_id: String,
    pub cwd: String,
}

impl ProviderWorkspaceMissingError {
    /// `code`: read by `makeProviderFailure`, so the chat can offer to relink or recreate the folder.
    pub fn code(&self) -> &'static str {
        ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE
    }

    /// `message`
    pub fn message(&self) -> String {
        format!(
            "This thread's workspace folder no longer exists or is not a directory: {}. Restore the folder at this path before retrying.",
            self.cwd
        )
    }
}

impl fmt::Display for ProviderWorkspaceMissingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProviderWorkspaceMissingError {}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn instance_not_found_names_the_id() {
        let error = ProviderInstanceNotFoundError {
            instance_id: "codex-2".to_string(),
            cause: None,
        };
        assert_eq!(
            error.message(),
            "No provider instance bound to id 'codex-2'"
        );
    }

    #[test]
    fn workspace_missing_carries_its_code_and_path() {
        let error = ProviderWorkspaceMissingError {
            thread_id: "thread-1".to_string(),
            cwd: "/work/app".to_string(),
        };
        assert_eq!(error.code(), "workspace_missing");
        assert_eq!(
            error.message(),
            "This thread's workspace folder no longer exists or is not a directory: /work/app. Restore the folder at this path before retrying."
        );
    }
}
