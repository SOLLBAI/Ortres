#![allow(dead_code)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketApi.ts` lines 1–313: the
//! constants, environment config, errors and the raw repository schema.
//! `isBitbucketApiError` is the `BitbucketApiError` type itself.

// Variants are named after the TS error classes.
#![allow(clippy::enum_variant_names)]

use std::collections::HashMap;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::forge::source_control_core::server_source_control_rate_limit::SourceControlRateLimitPausedError;
use crate::settings_secret_value::SettingsSecretUnresolvedError;

pub const DEFAULT_API_BASE_URL: &str = "https://api.bitbucket.org/2.0";
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REDIRECTS: u32 = 3;
/// The cause of an answer over the limit.
const TOO_LARGE: &str = "Bitbucket sent a response too large to read.";
pub const BITBUCKET_API_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A sweep over many branches would otherwise reach Bitbucket as one burst of lookups.
pub const CONCURRENCY: usize = 4;

const BASE_URL_VARIABLE: &str = "ORTRES_BITBUCKET_API_BASE_URL";

/// `BitbucketApiEnvConfig`. No `Debug`: it holds tokens.
#[derive(Clone)]
pub struct BitbucketApiEnvConfig {
    pub base_url: String,
    pub access_token: Option<String>,
    pub email: Option<String>,
    pub api_token: Option<String>,
}

impl BitbucketApiEnvConfig {
    pub fn read(env: &HashMap<String, String>) -> Self {
        Self {
            base_url: env
                .get(BASE_URL_VARIABLE)
                .cloned()
                .unwrap_or_else(|| DEFAULT_API_BASE_URL.to_string()),
            access_token: env.get("ORTRES_BITBUCKET_ACCESS_TOKEN").cloned(),
            email: env.get("ORTRES_BITBUCKET_EMAIL").cloned(),
            api_token: env.get("ORTRES_BITBUCKET_API_TOKEN").cloned(),
        }
    }
}

/// Server and Data Center use a different API; a custom Cloud endpoint must be explicit.
pub fn bitbucket_serves_host(env: &HashMap<String, String>, host: &str) -> bool {
    env.contains_key(BASE_URL_VARIABLE)
        || host == "bitbucket.org"
        || host.ends_with(".bitbucket.org")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitbucketApiOperation {
    ResolveRepository,
    GetRepository,
    GetBranchingModel,
    GetPullRequest,
    ListPullRequests,
    CreateRepository,
    CreatePullRequest,
    ProbeAuth,
    CheckoutPullRequest,
    Request,
}

impl BitbucketApiOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ResolveRepository => "resolveRepository",
            Self::GetRepository => "getRepository",
            Self::GetBranchingModel => "getBranchingModel",
            Self::GetPullRequest => "getPullRequest",
            Self::ListPullRequests => "listPullRequests",
            Self::CreateRepository => "createRepository",
            Self::CreatePullRequest => "createPullRequest",
            Self::ProbeAuth => "probeAuth",
            Self::CheckoutPullRequest => "checkoutPullRequest",
            Self::Request => "request",
        }
    }
}

/// `BitbucketApiError`.
#[derive(Debug, Clone, PartialEq)]
pub enum BitbucketApiError {
    /// Reject response-supplied URLs that could leak credentials.
    BitbucketUntrustedUrlError {
        /// Host only; signed URL queries can contain credentials.
        host: String,
    },
    BitbucketRepositoryLocatorError {
        repository: String,
    },
    BitbucketRequestError {
        operation: BitbucketApiOperation,
        cause: Value,
    },
    BitbucketResponseError {
        operation: BitbucketApiOperation,
        status: i64,
        response_body_length: u64,
        retry_at: Option<f64>,
        user_facing_detail: Option<String>,
    },
    BitbucketResponseBodyReadError {
        operation: BitbucketApiOperation,
        status: i64,
        retry_at: Option<f64>,
        cause: Value,
    },
    BitbucketResponseDecodeError {
        operation: BitbucketApiOperation,
        status: i64,
        cause: Value,
    },
    BitbucketRepositoryVcsResolveError {
        cwd: String,
        cause: Value,
    },
    BitbucketRepositoryRemotesListError {
        cwd: String,
        cause: Value,
    },
    BitbucketRepositoryRemoteNotFoundError {
        cwd: String,
    },
    BitbucketPullRequestBodyReadError {
        cwd: String,
        body_file: String,
        cause: Value,
    },
    BitbucketCheckoutError {
        cwd: String,
        reference: String,
        cause: Value,
    },
    SourceControlRateLimitPausedError(SourceControlRateLimitPausedError),
    SettingsSecretUnresolvedError(SettingsSecretUnresolvedError),
}

const LOCATOR_DETAIL: &str = "Bitbucket repositories must be specified as workspace/repository.";

impl BitbucketApiError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::BitbucketUntrustedUrlError { .. } => "BitbucketUntrustedUrlError",
            Self::BitbucketRepositoryLocatorError { .. } => "BitbucketRepositoryLocatorError",
            Self::BitbucketRequestError { .. } => "BitbucketRequestError",
            Self::BitbucketResponseError { .. } => "BitbucketResponseError",
            Self::BitbucketResponseBodyReadError { .. } => "BitbucketResponseBodyReadError",
            Self::BitbucketResponseDecodeError { .. } => "BitbucketResponseDecodeError",
            Self::BitbucketRepositoryVcsResolveError { .. } => "BitbucketRepositoryVcsResolveError",
            Self::BitbucketRepositoryRemotesListError { .. } => {
                "BitbucketRepositoryRemotesListError"
            }
            Self::BitbucketRepositoryRemoteNotFoundError { .. } => {
                "BitbucketRepositoryRemoteNotFoundError"
            }
            Self::BitbucketPullRequestBodyReadError { .. } => "BitbucketPullRequestBodyReadError",
            Self::BitbucketCheckoutError { .. } => "BitbucketCheckoutError",
            Self::SourceControlRateLimitPausedError(error) => error.tag(),
            Self::SettingsSecretUnresolvedError(_) => "SettingsSecretUnresolvedError",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::BitbucketUntrustedUrlError { host } => {
                format!("The response pointed at {host}, outside the configured Bitbucket.")
            }
            Self::BitbucketRepositoryLocatorError { .. } => LOCATOR_DETAIL.to_string(),
            Self::BitbucketRequestError { .. } => {
                "Failed to send the Bitbucket request.".to_string()
            }
            Self::BitbucketResponseError { status, .. }
            | Self::BitbucketResponseBodyReadError { status, .. } => {
                format!("Bitbucket returned HTTP {status}.")
            }
            Self::BitbucketResponseDecodeError { cause, .. } if cause["message"] == TOO_LARGE => {
                TOO_LARGE.to_string()
            }
            Self::BitbucketResponseDecodeError { .. } => {
                "Bitbucket returned invalid JSON for the requested resource.".to_string()
            }
            Self::BitbucketRepositoryVcsResolveError { cwd, .. } => {
                format!("Failed to resolve VCS repository for {cwd}.")
            }
            Self::BitbucketRepositoryRemotesListError { cwd, .. } => {
                format!("Failed to list remotes for {cwd}.")
            }
            Self::BitbucketRepositoryRemoteNotFoundError { cwd } => {
                format!("No Bitbucket repository remote was detected for {cwd}.")
            }
            Self::BitbucketPullRequestBodyReadError { body_file, .. } => {
                format!("Failed to read pull request body file {body_file}.")
            }
            Self::BitbucketCheckoutError { .. } => {
                "Failed to check out the Bitbucket pull request.".to_string()
            }
            Self::SourceControlRateLimitPausedError(error) => error.detail(),
            Self::SettingsSecretUnresolvedError(error) => error.message(),
        }
    }

    pub fn user_facing_detail(&self) -> Option<&str> {
        match self {
            Self::BitbucketRepositoryLocatorError { .. } => Some(LOCATOR_DETAIL),
            Self::BitbucketResponseError {
                user_facing_detail, ..
            } => user_facing_detail.as_deref(),
            _ => None,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::BitbucketRepositoryLocatorError { .. } => {
                format!("Bitbucket API failed: {}", self.detail())
            }
            Self::BitbucketRequestError { operation, .. }
            | Self::BitbucketResponseError { operation, .. }
            | Self::BitbucketResponseBodyReadError { operation, .. }
            | Self::BitbucketResponseDecodeError { operation, .. } => format!(
                "Bitbucket API failed in {}: {}",
                operation.as_str(),
                self.detail()
            ),
            Self::BitbucketRepositoryVcsResolveError { .. }
            | Self::BitbucketRepositoryRemotesListError { .. }
            | Self::BitbucketRepositoryRemoteNotFoundError { .. } => format!(
                "Bitbucket API failed in resolveRepository: {}",
                self.detail()
            ),
            Self::BitbucketPullRequestBodyReadError { .. } => format!(
                "Bitbucket API failed in createPullRequest: {}",
                self.detail()
            ),
            Self::BitbucketCheckoutError { .. } => format!(
                "Bitbucket API failed in checkoutPullRequest: {}",
                self.detail()
            ),
            Self::BitbucketUntrustedUrlError { .. } => {
                format!("Bitbucket API failed in request: {}", self.detail())
            }
            Self::SourceControlRateLimitPausedError(error) => error.message(),
            Self::SettingsSecretUnresolvedError(error) => error.message(),
        }
    }
}

impl std::fmt::Display for BitbucketApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for BitbucketApiError {}

fn trimmed_non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    let value = js_trim(&value);
    if value.is_empty() {
        return Err(serde::de::Error::custom("trimmed string is empty"));
    }
    Ok(value.to_string())
}

/// `Schema.optional` without `NullOr`: the key may be missing but not `null`.
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketHtmlLink {
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub href: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketCloneLink {
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub name: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub href: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketRepositoryLinks {
    #[serde(default, deserialize_with = "not_null")]
    pub html: Option<RawBitbucketHtmlLink>,
    #[serde(default, deserialize_with = "not_null")]
    pub clone: Option<Vec<RawBitbucketCloneLink>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketMainBranch {
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub name: String,
}

/// `RawBitbucketRepositorySchema`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawBitbucketRepository {
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub full_name: String,
    pub links: RawBitbucketRepositoryLinks,
    #[serde(default)]
    pub mainbranch: Option<RawBitbucketMainBranch>,
}

pub mod locator;
pub mod origin_of;
pub mod raw_bitbucket_branching_model_schema;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn serves_cloud_hosts_unless_an_endpoint_is_configured() {
        let none = env(&[]);
        assert!(bitbucket_serves_host(&none, "bitbucket.org"));
        assert!(bitbucket_serves_host(&none, "api.bitbucket.org"));
        assert!(!bitbucket_serves_host(&none, "bitbucket.example.com"));
        let custom = env(&[(BASE_URL_VARIABLE, "https://bitbucket.example.com/2.0")]);
        assert!(bitbucket_serves_host(&custom, "bitbucket.example.com"));
        assert_eq!(
            BitbucketApiEnvConfig::read(&none).base_url,
            DEFAULT_API_BASE_URL
        );
    }

    #[test]
    fn errors_carry_the_typescript_messages() {
        let locator = BitbucketApiError::BitbucketRepositoryLocatorError {
            repository: "x".to_string(),
        };
        assert_eq!(
            locator.message(),
            "Bitbucket API failed: Bitbucket repositories must be specified as workspace/repository."
        );
        assert_eq!(locator.user_facing_detail(), Some(LOCATOR_DETAIL));
        let response = BitbucketApiError::BitbucketResponseError {
            operation: BitbucketApiOperation::GetPullRequest,
            status: 404,
            response_body_length: 0,
            retry_at: None,
            user_facing_detail: None,
        };
        assert_eq!(
            response.message(),
            "Bitbucket API failed in getPullRequest: Bitbucket returned HTTP 404."
        );
        let remote = BitbucketApiError::BitbucketRepositoryRemoteNotFoundError {
            cwd: "/repo".to_string(),
        };
        assert_eq!(
            remote.message(),
            "Bitbucket API failed in resolveRepository: No Bitbucket repository remote was detected for /repo."
        );
    }

    #[test]
    fn reads_a_repository() {
        let repository = RawBitbucketRepository::deserialize(json!({
            "full_name": " team/repo ",
            "links": {},
            "mainbranch": null,
        }))
        .unwrap();
        assert_eq!(repository.full_name, "team/repo");
        assert_eq!(repository.mainbranch, None);
        assert!(
            RawBitbucketRepository::deserialize(
                json!({ "full_name": "a/b", "links": { "html": null } })
            )
            .is_err()
        );
    }
}
