#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 6–8.
//!
//! The slice imports three `@ortres/contracts` types: `PullRequestActor`,
//! `PullRequestCheck`, `PullRequestCheckStatus`. Their schemas live in
//! `packages/contracts/src/pullRequest.ts` (lines 89–95, 104–127); the
//! generated `ortres-types` pull-request types are per-RPC variants, so the
//! canonical contract shapes are modelled here with exact JSON field names
//! and literal vocabularies. (The same three types were ported for the GitHub
//! slice #2207; this file carries them for the GitLab part.)

use serde::{Deserialize, Serialize};

/// `PullRequestActor` (`Schema.Struct`, lines 89–95).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `PullRequestCheckStatus` (`Schema.Literals`, lines 104–113).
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
        Some(match value {
            "pending" => Self::Pending,
            "action-required" => Self::ActionRequired,
            "success" => Self::Success,
            "failure" => Self::Failure,
            "skipped" => Self::Skipped,
            "neutral" => Self::Neutral,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }
}

/// `PullRequestCheck` (`Schema.Struct`, lines 115–127).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: PullRequestCheckStatus,
    pub description: Option<String>,
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(rename = "nativeId", default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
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

    // TS contract cases (slice types): actor/check shapes + status literals
    #[test]
    fn actor_decodes_contract_shape() {
        let actor: PullRequestActor = serde_json::from_str(
            r#"{"isBot":true,"login":"dependabot[bot]","name":null,"avatarUrl":"https://example.test/a.png"}"#,
        )
        .expect("decodes");
        assert_eq!(actor.is_bot, Some(true));
        assert_eq!(actor.login, "dependabot[bot]");
        assert_eq!(actor.name, None);
        assert_eq!(
            actor.avatar_url.as_deref(),
            Some("https://example.test/a.png")
        );

        let user: PullRequestActor =
            serde_json::from_str(r#"{"login":"ada","name":"Ada","avatarUrl":null}"#)
                .expect("decodes");
        assert_eq!(user.is_bot, None);
        assert_eq!(user.name.as_deref(), Some("Ada"));
        assert!(
            serde_json::from_str::<PullRequestActor>(r#"{"name":"Ada","avatarUrl":null}"#).is_err()
        );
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
    fn check_decodes_contract_shape() {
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
