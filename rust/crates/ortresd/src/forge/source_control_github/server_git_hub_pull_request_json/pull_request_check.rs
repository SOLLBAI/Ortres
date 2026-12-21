#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 12–14.
//!
//! The slice imports three `@ortres/contracts` types: `PullRequestCheck`,
//! `PullRequestCheckStatus`, `PullRequestChecksState`. Their schemas live in
//! `packages/contracts/src/pullRequest.ts` (lines 53–54, 104–127); the
//! generated `ortres-types` pull-request types are per-RPC variants, so the
//! canonical contract shapes are modelled here with exact JSON field names
//! and literal vocabularies.

use serde::{Deserialize, Serialize};

/// `PullRequestChecksState` (`Schema.Literals(["passing", "failing", "pending"])`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestChecksState {
    Passing,
    Failing,
    Pending,
}

impl PullRequestChecksState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Passing => "passing",
            Self::Failing => "failing",
            Self::Pending => "pending",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "passing" => Some(Self::Passing),
            "failing" => Some(Self::Failing),
            "pending" => Some(Self::Pending),
            _ => None,
        }
    }
}

/// `PullRequestCheckStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestCheckStatus {
    Pending,
    #[serde(rename = "action-required")]
    ActionRequired,
    Success,
    Failure,
    Skipped,
    Neutral,
    Cancelled,
}

impl PullRequestCheckStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::ActionRequired => "action-required",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Skipped => "skipped",
            Self::Neutral => "neutral",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "action-required" => Some(Self::ActionRequired),
            "success" => Some(Self::Success),
            "failure" => Some(Self::Failure),
            "skipped" => Some(Self::Skipped),
            "neutral" => Some(Self::Neutral),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// `PullRequestCheck` (`Schema.Struct`): `name` is a trimmed non-empty string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: PullRequestCheckStatus,
    pub description: Option<String>,
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    /**
     * Not a check: it stands for ones the host could not list, such as workflow runs awaiting
     * approval when that read fails, so nothing waits on it or counts it as passing.
     */
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<bool>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS contract cases (slice types): literal vocabularies round-trip
    #[test]
    fn checks_state_literals_round_trip() {
        for (value, state) in [
            ("passing", PullRequestChecksState::Passing),
            ("failing", PullRequestChecksState::Failing),
            ("pending", PullRequestChecksState::Pending),
        ] {
            assert_eq!(PullRequestChecksState::from_str(value), Some(state));
            assert_eq!(state.as_str(), value);
            assert_eq!(
                serde_json::to_string(&state).expect("encode"),
                format!("\"{value}\"")
            );
            assert_eq!(
                serde_json::from_str::<PullRequestChecksState>(&format!("\"{value}\""))
                    .expect("decode"),
                state
            );
        }
        assert_eq!(PullRequestChecksState::from_str("unknown"), None);
    }

    #[test]
    fn check_status_literals_round_trip() {
        for (value, status) in [
            ("pending", PullRequestCheckStatus::Pending),
            ("action-required", PullRequestCheckStatus::ActionRequired),
            ("success", PullRequestCheckStatus::Success),
            ("failure", PullRequestCheckStatus::Failure),
            ("skipped", PullRequestCheckStatus::Skipped),
            ("neutral", PullRequestCheckStatus::Neutral),
            ("cancelled", PullRequestCheckStatus::Cancelled),
        ] {
            assert_eq!(PullRequestCheckStatus::from_str(value), Some(status));
            assert_eq!(status.as_str(), value);
            assert_eq!(
                serde_json::from_str::<PullRequestCheckStatus>(&format!("\"{value}\""))
                    .expect("decode"),
                status
            );
        }
        assert_eq!(PullRequestCheckStatus::from_str("error"), None);
    }

    #[test]
    fn check_struct_decodes_contract_shape() {
        let check: PullRequestCheck = serde_json::from_str(
            r#"{"name":"ci / build","status":"success","description":null,"url":"https://example.test/runs/1"}"#,
        )
        .expect("decodes");
        assert_eq!(check.name, "ci / build");
        assert_eq!(check.status, PullRequestCheckStatus::Success);
        assert_eq!(check.description, None);
        assert_eq!(check.url.as_deref(), Some("https://example.test/runs/1"));
        assert_eq!(check.required, None);
        assert_eq!(check.placeholder, None);

        let required: PullRequestCheck = serde_json::from_str(
            r#"{"name":"required","status":"pending","description":"d","url":null,"required":true,"placeholder":true}"#,
        )
        .expect("decodes");
        assert_eq!(required.required, Some(true));
        assert_eq!(required.placeholder, Some(true));

        let encoded = serde_json::to_string(&check).expect("encodes");
        assert!(encoded.contains(r#""status":"success""#), "{encoded}");
        assert!(!encoded.contains("required"), "{encoded}");
        assert!(
            serde_json::from_str::<PullRequestCheck>(
                r#"{"name":"x","status":"bogus","description":null,"url":null}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<PullRequestCheck>(
                r#"{"status":"success","description":null,"url":null}"#
            )
            .is_err()
        );
    }
}
