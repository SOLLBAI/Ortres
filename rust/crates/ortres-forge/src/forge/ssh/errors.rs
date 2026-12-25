#![allow(dead_code)]

//! SSH error types, ported from `packages/ssh/src/errors.ts`.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `SshHostDiscoveryError` (`Schema.TaggedError` "SshHostDiscoveryError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHostDiscoveryError {
    pub message: String,
    pub cause: Value,
}

impl fmt::Display for SshHostDiscoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshHostDiscoveryError {}

/// `SshInvalidTargetError` (`Schema.TaggedError` "SshInvalidTargetError").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshInvalidTargetError {
    pub message: String,
}

impl fmt::Display for SshInvalidTargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshInvalidTargetError {}

/// `SshCommandError` (`Schema.TaggedError` "SshCommandError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshCommandError {
    pub message: String,
    pub command: Vec<String>,
    pub exit_code: Option<f64>,
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl fmt::Display for SshCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshCommandError {}

/// `SshLaunchError` (`Schema.TaggedError` "SshLaunchError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshLaunchError {
    pub message: String,
    pub stdout: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl fmt::Display for SshLaunchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshLaunchError {}

/// `SshPairingError` (`Schema.TaggedError` "SshPairingError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshPairingError {
    pub message: String,
    pub stdout: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl fmt::Display for SshPairingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshPairingError {}

/// `SshHttpBridgeError` (`Schema.TaggedError` "SshHttpBridgeError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHttpBridgeError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl fmt::Display for SshHttpBridgeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshHttpBridgeError {}

/// `SshReadinessError` (`Schema.TaggedError` "SshReadinessError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshReadinessError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl fmt::Display for SshReadinessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshReadinessError {}

/// `SshPasswordPromptError` (`Schema.TaggedError` "SshPasswordPromptError").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshPasswordPromptError {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl fmt::Display for SshPasswordPromptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SshPasswordPromptError {}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message_for<T: std::error::Error>(error: &T) -> String {
        error.to_string()
    }

    #[test]
    fn host_discovery_error_keeps_message_and_cause() {
        let error = SshHostDiscoveryError {
            message: "SshHostDiscoveryError".to_string(),
            cause: json!({"message": "SshHostDiscoveryError"}),
        };
        assert_eq!(message_for(&error), "SshHostDiscoveryError");
        assert_eq!(error.cause, json!({"message": "SshHostDiscoveryError"}));
    }

    #[test]
    fn invalid_target_error_keeps_message() {
        let error = SshInvalidTargetError {
            message: "SshInvalidTargetError".to_string(),
        };
        assert_eq!(message_for(&error), "SshInvalidTargetError");
    }

    #[test]
    fn command_error_serializes_optional_fields_with_camel_case_names() {
        let error = SshCommandError {
            message: "SshCommandError".to_string(),
            command: vec!["SshCommandError".to_string()],
            exit_code: Some(255.0),
            stderr: "SshCommandError".to_string(),
            stdout: Some("SshCommandError".to_string()),
            cause: Some(json!("SshCommandError")),
        };
        assert_eq!(message_for(&error), "SshCommandError");
        let encoded = serde_json::to_value(&error).expect("serialize");
        assert_eq!(encoded["exitCode"], json!(255.0));
        assert_eq!(encoded["stdout"], json!("SshCommandError"));
        assert!(encoded.get("exit_code").is_none());
    }

    #[test]
    fn command_error_allows_null_exit_code_and_omits_absent_optional_fields() {
        let error = SshCommandError {
            message: "SshCommandError".to_string(),
            command: Vec::new(),
            exit_code: None,
            stderr: String::new(),
            stdout: None,
            cause: None,
        };
        let encoded = serde_json::to_value(&error).expect("serialize");
        assert_eq!(encoded["exitCode"], Value::Null);
        assert!(encoded.get("stdout").is_none());
        assert!(encoded.get("cause").is_none());
    }

    #[test]
    fn launch_and_pairing_errors_keep_stdout_and_optional_cause() {
        let launch = SshLaunchError {
            message: "SshLaunchError".to_string(),
            stdout: "SshLaunchError".to_string(),
            cause: Some(json!("SshLaunchError")),
        };
        assert_eq!(message_for(&launch), "SshLaunchError");
        let encoded = serde_json::to_value(&launch).expect("serialize");
        assert_eq!(encoded["stdout"], json!("SshLaunchError"));
        assert_eq!(encoded["cause"], json!("SshLaunchError"));

        let pairing = SshPairingError {
            message: "SshPairingError".to_string(),
            stdout: "SshPairingError".to_string(),
            cause: None,
        };
        assert_eq!(message_for(&pairing), "SshPairingError");
        let encoded = serde_json::to_value(&pairing).expect("serialize");
        assert!(encoded.get("cause").is_none());
    }

    #[test]
    fn bridge_error_keeps_optional_status_and_cause() {
        let error = SshHttpBridgeError {
            message: "SshHttpBridgeError".to_string(),
            status: Some(502.0),
            cause: Some(json!("SshHttpBridgeError")),
        };
        assert_eq!(message_for(&error), "SshHttpBridgeError");
        let encoded = serde_json::to_value(&error).expect("serialize");
        assert_eq!(encoded["status"], json!(502.0));
        let no_status = SshHttpBridgeError {
            message: "SshHttpBridgeError".to_string(),
            status: None,
            cause: None,
        };
        let encoded = serde_json::to_value(&no_status).expect("serialize");
        assert!(encoded.get("status").is_none());
        assert!(encoded.get("cause").is_none());
    }

    #[test]
    fn readiness_and_password_prompt_errors_keep_optional_cause() {
        let readiness = SshReadinessError {
            message: "SshReadinessError".to_string(),
            cause: Some(json!("SshReadinessError")),
        };
        assert_eq!(message_for(&readiness), "SshReadinessError");
        let prompt = SshPasswordPromptError {
            message: "SshPasswordPromptError".to_string(),
            cause: None,
        };
        assert_eq!(message_for(&prompt), "SshPasswordPromptError");
        let encoded = serde_json::to_value(&prompt).expect("serialize");
        assert!(encoded.get("cause").is_none());
    }
}
