#![allow(dead_code)]

//! Port of `apps/server/src/auth/PairingGrantStore.ts` lines 1–310 (part 1): the grant, its
//! errors, and the `PairingGrantStore` service. The service's implementation is part 2.
//!
//! `ortres-types` has no pairing contracts yet, so the wire shapes used here are local.
//! Types that hold a credential print without it.

use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use futures::stream::BoxStream;
use jiff::Timestamp;
use ortres_store::auth_pairing_links::AuthPairingLinkMethod;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `ServerAuthBootstrapMethod`.
pub type ServerAuthBootstrapMethod = AuthPairingLinkMethod;

/// `AuthMcpClientAccess` from `packages/contracts/src/auth.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMcpClientAccess {
    ReadOnly,
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl AuthMcpClientAccess {
    pub const ALL: [Self; 5] = [
        Self::ReadOnly,
        Self::ApprovalRequired,
        Self::AutoAcceptEdits,
        Self::Auto,
        Self::FullAccess,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|access| access.as_str() == value)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }
}

/// `AuthConnectDeviceRequest`. `client` is an `AuthClientMetadata`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthConnectDeviceRequest {
    pub verification_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<Value>,
}

/// `AuthPairingLink`. It never carries the credential.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPairingLink {
    pub id: String,
    pub scopes: Vec<String>,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_device_request: Option<AuthConnectDeviceRequest>,
}

/// `AuthConnectDevice`. `client` is an `AuthClientMetadata`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthConnectDevice {
    pub proof_key_thumbprint: String,
    pub verification_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<Value>,
    pub approved_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapGrant {
    pub method: ServerAuthBootstrapMethod,
    pub scopes: Vec<String>,
    pub subject: String,
    pub label: Option<String>,
    pub proof_key_thumbprint: Option<String>,
    pub expires_at: Timestamp,
}

/// `BootstrapCredentialInvalidError`: the credential itself is the problem.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapCredentialInvalidError {
    UnknownBootstrapCredentialError,
    ExpiredBootstrapCredentialError,
    BootstrapCredentialProofKeyMismatchError,
    UnavailableBootstrapCredentialError,
    /// The credential is valid but its Ortres Connect device key still waits for approval.
    BootstrapCredentialConnectApprovalPendingError {
        pairing_link_id: String,
    },
}

impl BootstrapCredentialInvalidError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::UnknownBootstrapCredentialError => "UnknownBootstrapCredentialError",
            Self::ExpiredBootstrapCredentialError => "ExpiredBootstrapCredentialError",
            Self::BootstrapCredentialProofKeyMismatchError => {
                "BootstrapCredentialProofKeyMismatchError"
            }
            Self::UnavailableBootstrapCredentialError => "UnavailableBootstrapCredentialError",
            Self::BootstrapCredentialConnectApprovalPendingError { .. } => {
                "BootstrapCredentialConnectApprovalPendingError"
            }
        }
    }
}

impl fmt::Display for BootstrapCredentialInvalidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownBootstrapCredentialError => "Unknown bootstrap credential.",
            Self::ExpiredBootstrapCredentialError => "Bootstrap credential expired.",
            Self::BootstrapCredentialProofKeyMismatchError => {
                "Bootstrap credential proof key mismatch."
            }
            Self::UnavailableBootstrapCredentialError => {
                "Bootstrap credential is no longer available."
            }
            Self::BootstrapCredentialConnectApprovalPendingError { .. } => {
                "This Ortres Connect device is waiting for approval."
            }
        })
    }
}

impl std::error::Error for BootstrapCredentialInvalidError {}

/// `PairingCredentialRandomGenerationError.operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RandomGenerationOperation {
    GenerateId,
    GenerateToken,
}

impl RandomGenerationOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GenerateId => "generate-id",
            Self::GenerateToken => "generate-token",
        }
    }
}

/// `ConnectDevicesError.operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectDevicesOperation {
    List,
    Trust,
    Revoke,
    RecordRequest,
}

impl ConnectDevicesOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Trust => "trust",
            Self::Revoke => "revoke",
            Self::RecordRequest => "record-request",
        }
    }
}

/// `BootstrapCredentialInternalError`: the store failed, whatever the credential.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapCredentialInternalError {
    ActivePairingLinksLoadError {
        cause: String,
    },
    PairingLinkRevokeError {
        pairing_link_id: String,
        cause: String,
    },
    PairingCredentialIssueError {
        pairing_link_id: String,
        subject: String,
        label: Option<String>,
        cause: String,
    },
    PairingCredentialRandomGenerationError {
        operation: RandomGenerationOperation,
        cause: String,
    },
    BootstrapCredentialConsumeError {
        cause: String,
    },
    BootstrapCredentialConsumeAvailableError {
        cause: String,
    },
    BootstrapCredentialLookupError {
        cause: String,
    },
    ConnectDevicesError {
        operation: ConnectDevicesOperation,
        cause: String,
    },
}

impl BootstrapCredentialInternalError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::ActivePairingLinksLoadError { .. } => "ActivePairingLinksLoadError",
            Self::PairingLinkRevokeError { .. } => "PairingLinkRevokeError",
            Self::PairingCredentialIssueError { .. } => "PairingCredentialIssueError",
            Self::PairingCredentialRandomGenerationError { .. } => {
                "PairingCredentialRandomGenerationError"
            }
            Self::BootstrapCredentialConsumeError { .. } => "BootstrapCredentialConsumeError",
            Self::BootstrapCredentialConsumeAvailableError { .. } => {
                "BootstrapCredentialConsumeAvailableError"
            }
            Self::BootstrapCredentialLookupError { .. } => "BootstrapCredentialLookupError",
            Self::ConnectDevicesError { .. } => "ConnectDevicesError",
        }
    }
}

impl fmt::Display for BootstrapCredentialInternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActivePairingLinksLoadError { .. } => {
                f.write_str("Failed to load active pairing links.")
            }
            Self::PairingLinkRevokeError {
                pairing_link_id, ..
            } => write!(f, "Failed to revoke pairing link '{pairing_link_id}'."),
            Self::PairingCredentialIssueError {
                pairing_link_id,
                subject,
                ..
            } => write!(
                f,
                "Failed to issue pairing credential '{pairing_link_id}' for '{subject}'."
            ),
            Self::PairingCredentialRandomGenerationError { operation, .. } => write!(
                f,
                "Failed to generate pairing credential data during '{}'.",
                operation.as_str()
            ),
            Self::BootstrapCredentialConsumeError { .. } => {
                f.write_str("Failed to consume bootstrap credential.")
            }
            Self::BootstrapCredentialConsumeAvailableError { .. } => {
                f.write_str("Failed to atomically consume an available bootstrap credential.")
            }
            Self::BootstrapCredentialLookupError { .. } => {
                f.write_str("Failed to look up bootstrap credential state.")
            }
            Self::ConnectDevicesError { operation, .. } => write!(
                f,
                "Failed to {} Ortres Connect devices.",
                operation.as_str()
            ),
        }
    }
}

impl std::error::Error for BootstrapCredentialInternalError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapCredentialError {
    Invalid(BootstrapCredentialInvalidError),
    Internal(BootstrapCredentialInternalError),
    BootstrapCredentialScopeNotGrantedError,
}

impl BootstrapCredentialError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Invalid(error) => error.tag(),
            Self::Internal(error) => error.tag(),
            Self::BootstrapCredentialScopeNotGrantedError => {
                "BootstrapCredentialScopeNotGrantedError"
            }
        }
    }
}

impl fmt::Display for BootstrapCredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(f),
            Self::Internal(error) => error.fmt(f),
            Self::BootstrapCredentialScopeNotGrantedError => {
                f.write_str("The requested authentication scope was not granted.")
            }
        }
    }
}

impl std::error::Error for BootstrapCredentialError {}

impl From<BootstrapCredentialInvalidError> for BootstrapCredentialError {
    fn from(error: BootstrapCredentialInvalidError) -> Self {
        Self::Invalid(error)
    }
}

impl From<BootstrapCredentialInternalError> for BootstrapCredentialError {
    fn from(error: BootstrapCredentialInternalError) -> Self {
        Self::Internal(error)
    }
}

pub fn is_bootstrap_credential_internal_error(error: &BootstrapCredentialError) -> bool {
    matches!(error, BootstrapCredentialError::Internal(_))
}

#[derive(Clone, PartialEq, Eq)]
pub struct IssuedBootstrapCredential {
    pub id: String,
    pub credential: String,
    pub label: Option<String>,
    pub proof_key_thumbprint: Option<String>,
    pub expires_at: Timestamp,
}

impl fmt::Debug for IssuedBootstrapCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedBootstrapCredential")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("proof_key_thumbprint", &self.proof_key_thumbprint)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
#[allow(clippy::large_enum_variant)]
pub enum BootstrapCredentialChange {
    #[serde(rename = "pairingLinkUpserted")]
    PairingLinkUpserted {
        #[serde(rename = "pairingLink")]
        pairing_link: AuthPairingLink,
    },
    #[serde(rename = "pairingLinkRemoved")]
    PairingLinkRemoved { id: String },
    #[serde(rename = "connectDevicesChanged")]
    ConnectDevicesChanged,
}

/// `issueOneTimeToken`'s input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueOneTimeTokenInput {
    pub ttl: Option<Duration>,
    pub scopes: Option<Vec<String>>,
    pub subject: Option<String>,
    pub label: Option<String>,
    pub proof_key_thumbprint: Option<String>,
    /// `purpose: "startup"`.
    pub is_startup: bool,
    /// Issues a hidden `<LEVEL>-` code that only an agent sign-in at this level can spend.
    pub mcp_approval: Option<AuthMcpClientAccess>,
    /// Spendable only after someone trusts `proofKeyThumbprint` as an Ortres Connect device.
    pub requires_connect_approval: bool,
}

/// `consume`'s input. `None` scopes are not checked; `Some` of an empty list is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsumeInput {
    pub proof_key_thumbprint: Option<String>,
    pub requested_scopes: Option<Vec<String>>,
    /// All scopes must be granted; `requested_scopes` only requires an overlap for OAuth.
    pub required_scopes: Option<Vec<String>>,
    pub allowed_subject: Option<String>,
}

pub type StoreFuture<'a, T, E = BootstrapCredentialInternalError> =
    Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

pub trait PairingGrantStore: Send + Sync {
    fn issue_one_time_token(
        &self,
        input: IssueOneTimeTokenInput,
    ) -> StoreFuture<'_, IssuedBootstrapCredential>;
    /// A device's open or denied request, reused so retries keep one request and one code.
    fn find_pending_connect<'a>(
        &'a self,
        proof_key_thumbprint: &'a str,
    ) -> StoreFuture<'a, Option<IssuedBootstrapCredential>>;
    /// Shows approvers what a waiting device says it is. Only its first description sticks.
    /// `client` is an `AuthClientMetadata`.
    fn record_connect_request_client<'a>(
        &'a self,
        pairing_link_id: &'a str,
        client: Value,
    ) -> StoreFuture<'a, ()>;
    /// Trusts the device key behind a waiting request. False when it is gone or not a request.
    fn approve_connect_request<'a>(&'a self, pairing_link_id: &'a str) -> StoreFuture<'a, bool>;
    fn is_connect_device_trusted<'a>(
        &'a self,
        proof_key_thumbprint: &'a str,
    ) -> StoreFuture<'a, bool>;
    /// `client` is an `AuthClientMetadata`.
    fn trust_connect_device<'a>(
        &'a self,
        proof_key_thumbprint: &'a str,
        client: Value,
    ) -> StoreFuture<'a, ()>;
    fn list_connect_devices(&self) -> StoreFuture<'_, Vec<AuthConnectDevice>>;
    fn revoke_connect_device<'a>(&'a self, proof_key_thumbprint: &'a str) -> StoreFuture<'a, bool>;
    fn revoke_connect_devices_except<'a>(
        &'a self,
        keep_proof_key_thumbprint: Option<&'a str>,
    ) -> StoreFuture<'a, usize>;
    fn list_active(&self) -> StoreFuture<'_, Vec<AuthPairingLink>>;
    fn stream_changes(&self) -> BoxStream<'static, BootstrapCredentialChange>;
    fn revoke<'a>(&'a self, id: &'a str) -> StoreFuture<'a, bool>;
    fn consume<'a>(
        &'a self,
        credential: &'a str,
        input: ConsumeInput,
    ) -> StoreFuture<'a, BootstrapGrant, BootstrapCredentialError>;
}

/// `StoredBootstrapGrant.remainingUses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemainingUses {
    Count(u32),
    Unbounded,
}

/// A grant seeded in memory rather than stored as a pairing link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBootstrapGrant {
    pub grant: BootstrapGrant,
    pub remaining_uses: RemainingUses,
}

pub mod stored_bootstrap_grant;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cause() -> String {
        "disk".to_string()
    }

    #[test]
    fn invalid_errors_keep_their_tags_and_messages() {
        use BootstrapCredentialInvalidError as Error;
        for (error, tag, message) in [
            (
                Error::UnknownBootstrapCredentialError,
                "UnknownBootstrapCredentialError",
                "Unknown bootstrap credential.",
            ),
            (
                Error::ExpiredBootstrapCredentialError,
                "ExpiredBootstrapCredentialError",
                "Bootstrap credential expired.",
            ),
            (
                Error::BootstrapCredentialProofKeyMismatchError,
                "BootstrapCredentialProofKeyMismatchError",
                "Bootstrap credential proof key mismatch.",
            ),
            (
                Error::UnavailableBootstrapCredentialError,
                "UnavailableBootstrapCredentialError",
                "Bootstrap credential is no longer available.",
            ),
            (
                Error::BootstrapCredentialConnectApprovalPendingError {
                    pairing_link_id: "link".into(),
                },
                "BootstrapCredentialConnectApprovalPendingError",
                "This Ortres Connect device is waiting for approval.",
            ),
        ] {
            let error = BootstrapCredentialError::from(error);
            assert_eq!(error.tag(), tag);
            assert_eq!(error.to_string(), message);
            assert!(!is_bootstrap_credential_internal_error(&error));
        }
        let scope = BootstrapCredentialError::BootstrapCredentialScopeNotGrantedError;
        assert!(!is_bootstrap_credential_internal_error(&scope));
        assert_eq!(
            scope.to_string(),
            "The requested authentication scope was not granted."
        );
    }

    #[test]
    fn internal_errors_describe_the_operation_and_not_the_cause() {
        use BootstrapCredentialInternalError as Error;
        for (error, message) in [
            (
                Error::ActivePairingLinksLoadError { cause: cause() },
                "Failed to load active pairing links.",
            ),
            (
                Error::PairingLinkRevokeError {
                    pairing_link_id: "link".into(),
                    cause: cause(),
                },
                "Failed to revoke pairing link 'link'.",
            ),
            (
                Error::PairingCredentialIssueError {
                    pairing_link_id: "link".into(),
                    subject: "one-time-token".into(),
                    label: None,
                    cause: cause(),
                },
                "Failed to issue pairing credential 'link' for 'one-time-token'.",
            ),
            (
                Error::PairingCredentialRandomGenerationError {
                    operation: RandomGenerationOperation::GenerateToken,
                    cause: cause(),
                },
                "Failed to generate pairing credential data during 'generate-token'.",
            ),
            (
                Error::BootstrapCredentialConsumeError { cause: cause() },
                "Failed to consume bootstrap credential.",
            ),
            (
                Error::BootstrapCredentialConsumeAvailableError { cause: cause() },
                "Failed to atomically consume an available bootstrap credential.",
            ),
            (
                Error::BootstrapCredentialLookupError { cause: cause() },
                "Failed to look up bootstrap credential state.",
            ),
            (
                Error::ConnectDevicesError {
                    operation: ConnectDevicesOperation::RecordRequest,
                    cause: cause(),
                },
                "Failed to record-request Ortres Connect devices.",
            ),
        ] {
            let error = BootstrapCredentialError::from(error);
            assert_eq!(error.to_string(), message);
            assert!(is_bootstrap_credential_internal_error(&error));
        }
    }

    #[test]
    fn changes_serialize_as_the_client_reads_them() {
        let link = AuthPairingLink {
            id: "link".into(),
            scopes: vec!["orchestration:read".into()],
            subject: "one-time-token".into(),
            label: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            expires_at: "2026-01-01T00:05:00.000Z".into(),
            connect_device_request: Some(AuthConnectDeviceRequest {
                verification_code: "12-34".into(),
                client: None,
            }),
        };
        for (change, expected) in [
            (
                BootstrapCredentialChange::PairingLinkUpserted { pairing_link: link },
                json!({
                    "type": "pairingLinkUpserted",
                    "pairingLink": {
                        "id": "link",
                        "scopes": ["orchestration:read"],
                        "subject": "one-time-token",
                        "createdAt": "2026-01-01T00:00:00.000Z",
                        "expiresAt": "2026-01-01T00:05:00.000Z",
                        "connectDeviceRequest": { "verificationCode": "12-34" },
                    },
                }),
            ),
            (
                BootstrapCredentialChange::PairingLinkRemoved { id: "link".into() },
                json!({ "type": "pairingLinkRemoved", "id": "link" }),
            ),
            (
                BootstrapCredentialChange::ConnectDevicesChanged,
                json!({ "type": "connectDevicesChanged" }),
            ),
        ] {
            assert_eq!(serde_json::to_value(change).unwrap(), expected);
        }
    }

    #[test]
    fn an_issued_credential_does_not_print_its_secret() {
        let issued = IssuedBootstrapCredential {
            id: "link".into(),
            credential: "SECRETCODE23".into(),
            label: None,
            proof_key_thumbprint: None,
            expires_at: Timestamp::UNIX_EPOCH,
        };
        assert!(!format!("{issued:?}").contains("SECRETCODE23"));
    }
}
