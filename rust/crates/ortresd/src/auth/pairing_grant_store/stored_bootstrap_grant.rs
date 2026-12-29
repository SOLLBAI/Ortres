#![allow(dead_code)]

//! Port of `apps/server/src/auth/PairingGrantStore.ts` lines 311–880 (part 2): the store itself.
//!
//! Every write runs in its own immediate transaction. rusqlite drops the error of a commit that
//! fails while a `RETURNING` statement is reset, and a credential whose UPDATE was rolled back
//! must never look spent to the caller.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc;
use futures::stream::BoxStream;
use jiff::{SignedDuration, Timestamp};
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_store::auth_connect_devices::{
    self, AuthConnectDeviceRecord, AuthConnectDeviceRepository, TrustInput,
};
use ortres_store::auth_pairing_links::get_active_by_id::{self, AuthPairingLinkService};
use ortres_store::auth_pairing_links::{
    self, AuthPairingLinkMethod, AuthPairingLinkRecord, ConsumeAuthPairingLinkInput,
    CreateAuthPairingLinkInput, FindPendingConnectPairingLinkInput,
    GetActiveAuthPairingLinkByIdInput, GetAuthPairingLinkByCredentialInput,
    ListActiveAuthPairingLinksInput, MCP_APPROVAL_SUBJECT_PREFIX, RecordConnectRequestClientInput,
    RevokeAuthPairingLinkInput, RevokeUnspentByProofKeyInput,
};
use ortres_store::errors::AuthPairingLinkRepositoryError;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::Value;

use super::{
    AuthConnectDevice, AuthConnectDeviceRequest, AuthMcpClientAccess, AuthPairingLink,
    BootstrapCredentialChange, BootstrapCredentialError, BootstrapCredentialInternalError,
    BootstrapCredentialInvalidError, BootstrapGrant, ConnectDevicesOperation, ConsumeInput,
    IssueOneTimeTokenInput, IssuedBootstrapCredential, PairingGrantStore,
    RandomGenerationOperation, RemainingUses, StoreFuture, StoredBootstrapGrant,
};
use crate::auth_desktop_bootstrap_token::{
    DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS, is_valid_desktop_bootstrap_token,
};

/// `AuthStandardClientScopes` of `packages/contracts/src/auth.ts`.
pub const AUTH_STANDARD_CLIENT_SCOPES: [&str; 16] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "source-control:write",
    "filesystem:read",
    "filesystem:write",
    "relay:read",
    "access:read",
    "access:write",
    "relay:write",
];

const AUTH_RELAY_CONFIGURE_SCOPE: &str = "relay:configure";

const PAIRING_CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PAIRING_CODE_LENGTH: usize = 12;
const BASE64URL_ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const DEFAULT_ONE_TIME_TOKEN_TTL_MINUTES: Duration = Duration::from_secs(5 * 60);
const DESKTOP_BOOTSTRAP_TTL_HOURS: Duration = Duration::from_secs(24 * 60 * 60);
const DEV_STARTUP_TTL_HOURS: Duration = Duration::from_secs(24 * 60 * 60);
const PAIRING_TOKEN_REJECTION_LIMIT: usize =
    256 / PAIRING_CODE_ALPHABET.len() * PAIRING_CODE_ALPHABET.len();

/// `AuthAdministrativeClientScopes` of `packages/contracts/src/auth.ts`.
pub(crate) fn administrative_client_scopes() -> Vec<String> {
    AUTH_STANDARD_CLIENT_SCOPES
        .into_iter()
        .chain([AUTH_RELAY_CONFIGURE_SCOPE])
        .map(str::to_owned)
        .collect()
}

pub(crate) fn standard_client_scopes() -> Vec<String> {
    AUTH_STANDARD_CLIENT_SCOPES.map(str::to_owned).to_vec()
}

/// `MCP_APPROVAL_CODE_PREFIXES`.
fn mcp_approval_code_prefix(access: AuthMcpClientAccess) -> &'static str {
    match access {
        AuthMcpClientAccess::ReadOnly => "READ",
        AuthMcpClientAccess::ApprovalRequired => "SUPERVISED",
        AuthMcpClientAccess::AutoAcceptEdits => "EDITS",
        AuthMcpClientAccess::Auto => "AUTO",
        AuthMcpClientAccess::FullAccess => "FULL",
    }
}

fn mcp_approval_code(access: AuthMcpClientAccess, token: &str) -> String {
    format!("{}-{token}", mcp_approval_code_prefix(access))
}

/// `PAIRING_TOKEN_PATTERN`.
fn is_pairing_token(token: &str) -> bool {
    token.len() == PAIRING_CODE_LENGTH
        && token
            .bytes()
            .all(|byte| PAIRING_CODE_ALPHABET.contains(&byte.to_ascii_uppercase()))
}

/// The code as issued from `parseMcpApprovalCode`, or `None` for any other code.
pub fn parse_mcp_approval_code(code: &str) -> Option<String> {
    let (prefix, token) = js_trim(code).split_once('-')?;
    let access = AuthMcpClientAccess::ALL
        .into_iter()
        .find(|access| mcp_approval_code_prefix(*access).eq_ignore_ascii_case(prefix))?;
    is_pairing_token(token).then(|| mcp_approval_code(access, &token.to_ascii_uppercase()))
}

/// `connectDeviceVerificationCode`: a short code both sides show for an Ortres Connect device.
fn connect_device_verification_code(proof_key_thumbprint: &str) -> String {
    let mut code = String::with_capacity(9);
    for (index, character) in proof_key_thumbprint.chars().take(8).enumerate() {
        if index == 4 {
            code.push('-');
        }
        let value = BASE64URL_ALPHABET.find(character).unwrap_or(0);
        code.push(char::from(
            PAIRING_CODE_ALPHABET[value % PAIRING_CODE_ALPHABET.len()],
        ));
    }
    if !code.contains('-') {
        code.push('-');
    }
    code
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn format_iso(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

fn parse_iso(at: &str) -> Result<Timestamp, String> {
    at.parse().map_err(|error: jiff::Error| error.to_string())
}

fn add(at: Timestamp, duration: Duration) -> Result<Timestamp, String> {
    let millis = i64::try_from(duration.as_millis()).map_err(|error| error.to_string())?;
    at.checked_add(SignedDuration::from_millis(millis))
        .map_err(|error| error.to_string())
}

fn is_mcp_approval_subject(subject: &str) -> bool {
    subject.starts_with(MCP_APPROVAL_SUBJECT_PREFIX)
}

fn to_pairing_link(row: AuthPairingLinkRecord) -> AuthPairingLink {
    let thumbprint =
        non_empty(row.proof_key_thumbprint).filter(|_| row.requires_connect_approval == 1);
    AuthPairingLink {
        id: row.id,
        scopes: row.scopes,
        subject: row.subject,
        label: non_empty(row.label),
        created_at: row.created_at,
        expires_at: row.expires_at,
        connect_device_request: thumbprint.map(|thumbprint| AuthConnectDeviceRequest {
            verification_code: connect_device_verification_code(&thumbprint),
            client: row.requested_client.filter(|client| !client.is_null()),
        }),
    }
}

/// What `listActive` shows of the stored rows.
pub(crate) fn active_pairing_links(rows: Vec<AuthPairingLinkRecord>) -> Vec<AuthPairingLink> {
    // An approved request only waits for its device to come back and spend it.
    rows.into_iter()
        .filter(|row| !(row.requires_connect_approval == 1 && row.connect_approved == 1))
        .map(to_pairing_link)
        .collect()
}

pub(crate) fn to_connect_devices(rows: Vec<AuthConnectDeviceRecord>) -> Vec<AuthConnectDevice> {
    rows.into_iter()
        .map(|row| AuthConnectDevice {
            verification_code: connect_device_verification_code(&row.proof_key_thumbprint),
            proof_key_thumbprint: row.proof_key_thumbprint,
            client: row.client.filter(|client| !client.is_null()),
            approved_at: row.approved_at,
        })
        .collect()
}

/// Whether `scopes` lack what the request asks for.
fn is_scope_missing(scopes: &[String], input: &ConsumeInput) -> bool {
    input
        .requested_scopes
        .as_ref()
        .is_some_and(|requested| !requested.iter().any(|scope| scopes.contains(scope)))
        || input
            .required_scopes
            .as_ref()
            .is_some_and(|required| !required.iter().all(|scope| scopes.contains(scope)))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `ServerConfig` fields the store reads. The first two are secrets, so this has no `Debug`.
#[derive(Clone, Default)]
pub struct PairingGrantStoreConfig {
    pub desktop_bootstrap_token: Option<String>,
    pub desktop_bootstrap_secret: Option<String>,
    pub dev_url: Option<String>,
}

/// `SecureRandom.randomBytes`: fills the buffer from a cryptographic source, or fails.
pub type RandomBytes = Arc<dyn Fn(&mut [u8]) -> Result<(), String> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

pub struct PairingGrantStoreDeps {
    pub connection: Arc<Mutex<Connection>>,
    pub config: PairingGrantStoreConfig,
    pub random: RandomBytes,
    pub now: Clock,
}

impl PairingGrantStoreDeps {
    /// The system's random source and clock.
    pub fn new(connection: Arc<Mutex<Connection>>, config: PairingGrantStoreConfig) -> Self {
        Self {
            connection,
            config,
            random: Arc::new(|bytes| getrandom::fill(bytes).map_err(|error| error.to_string())),
            now: Arc::new(Timestamp::now),
        }
    }
}

/// `ConsumeResult` of a seeded grant; `NotFound` leaves the answer to the stored links.
enum ConsumeResult {
    NotFound,
    Error(BootstrapCredentialError),
    Success(BootstrapGrant),
}

struct Inner {
    deps: PairingGrantStoreDeps,
    seeded_grants: Mutex<HashMap<String, StoredBootstrapGrant>>,
    subscribers: Mutex<Vec<mpsc::UnboundedSender<BootstrapCredentialChange>>>,
}

type RepositoryResult<T> = Result<T, AuthPairingLinkRepositoryError>;

impl Inner {
    /// Now, to the millisecond that stored times keep.
    fn now(&self) -> Timestamp {
        let now = (self.deps.now)();
        Timestamp::from_millisecond(now.as_millisecond()).unwrap_or(now)
    }

    fn read_links<T>(
        &self,
        read: impl FnOnce(&AuthPairingLinkService<'_>) -> RepositoryResult<T>,
    ) -> Result<T, String> {
        let connection = lock(&self.deps.connection);
        let repository = auth_pairing_links::make(&connection);
        read(&get_active_by_id::make(&repository)).map_err(|cause| cause.to_string())
    }

    fn read_devices<T>(
        &self,
        read: impl FnOnce(&AuthConnectDeviceRepository<'_>) -> RepositoryResult<T>,
    ) -> Result<T, String> {
        let connection = lock(&self.deps.connection);
        read(&auth_connect_devices::make(&connection)).map_err(|cause| cause.to_string())
    }

    fn write<T>(
        &self,
        write: impl FnOnce(&Connection) -> RepositoryResult<T>,
    ) -> Result<T, String> {
        let mut connection = lock(&self.deps.connection);
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|cause| cause.to_string())?;
        let result = write(&transaction).map_err(|cause| cause.to_string())?;
        transaction.commit().map_err(|cause| cause.to_string())?;
        Ok(result)
    }

    fn write_links<T>(
        &self,
        write: impl FnOnce(&AuthPairingLinkService<'_>) -> RepositoryResult<T>,
    ) -> Result<T, String> {
        self.write(|connection| {
            let repository = auth_pairing_links::make(connection);
            write(&get_active_by_id::make(&repository))
        })
    }

    fn write_devices<T>(
        &self,
        write: impl FnOnce(&AuthConnectDeviceRepository<'_>) -> RepositoryResult<T>,
    ) -> Result<T, String> {
        self.write(|connection| write(&auth_connect_devices::make(connection)))
    }

    fn publish(&self, change: BootstrapCredentialChange) {
        lock(&self.subscribers)
            .retain(|subscriber| subscriber.unbounded_send(change.clone()).is_ok());
    }

    fn emit_upsert(&self, pairing_link: AuthPairingLink) {
        self.publish(BootstrapCredentialChange::PairingLinkUpserted { pairing_link });
    }

    fn emit_removed(&self, id: String) {
        self.publish(BootstrapCredentialChange::PairingLinkRemoved { id });
    }

    fn emit_connect_devices_changed(&self) {
        self.publish(BootstrapCredentialChange::ConnectDevicesChanged);
    }

    fn generate_pairing_token(&self) -> Result<String, BootstrapCredentialInternalError> {
        let mut credential = String::with_capacity(PAIRING_CODE_LENGTH);
        loop {
            let mut bytes = [0_u8; PAIRING_CODE_LENGTH];
            (self.deps.random)(&mut bytes).map_err(|cause| {
                BootstrapCredentialInternalError::PairingCredentialRandomGenerationError {
                    operation: RandomGenerationOperation::GenerateToken,
                    cause,
                }
            })?;
            for byte in bytes.map(usize::from) {
                if byte >= PAIRING_TOKEN_REJECTION_LIMIT {
                    continue;
                }
                credential.push(char::from(
                    PAIRING_CODE_ALPHABET[byte % PAIRING_CODE_ALPHABET.len()],
                ));
                if credential.len() == PAIRING_CODE_LENGTH {
                    return Ok(credential);
                }
            }
        }
    }

    fn seed_grant(&self, credential: String, grant: StoredBootstrapGrant) {
        lock(&self.seeded_grants).insert(credential, grant);
    }

    /// Accept tokens derived from the rotating desktop secret; older desktops send only a token.
    fn consume_rotating_desktop_token(&self, credential: &str, now: Timestamp) -> bool {
        self.deps
            .config
            .desktop_bootstrap_secret
            .as_deref()
            .is_some_and(|secret| {
                is_valid_desktop_bootstrap_token(secret, credential, now.as_millisecond())
            })
    }

    fn list_active(&self) -> Result<Vec<AuthPairingLink>, String> {
        let now = format_iso(self.now());
        let rows =
            self.read_links(|links| links.list_active(&ListActiveAuthPairingLinksInput { now }))?;
        Ok(active_pairing_links(rows))
    }

    fn revoke(&self, id: String) -> Result<bool, String> {
        let revoked_at = format_iso(self.now());
        let input = RevokeAuthPairingLinkInput { id, revoked_at };
        let revoked = self.write_links(|links| links.revoke(&input))?;
        if revoked {
            self.emit_removed(input.id);
        }
        Ok(revoked)
    }

    fn issue_one_time_token(
        &self,
        input: IssueOneTimeTokenInput,
    ) -> Result<IssuedBootstrapCredential, BootstrapCredentialInternalError> {
        let mut id_bytes = [0_u8; 16];
        (self.deps.random)(&mut id_bytes).map_err(|cause| {
            BootstrapCredentialInternalError::PairingCredentialRandomGenerationError {
                operation: RandomGenerationOperation::GenerateId,
                cause,
            }
        })?;
        let id = uuid::Builder::from_random_bytes(id_bytes)
            .into_uuid()
            .to_string();
        let token = self.generate_pairing_token()?;
        let credential = match input.mcp_approval {
            Some(access) => mcp_approval_code(access, &token),
            None => token,
        };
        let is_dev_startup_token = self.deps.config.dev_url.is_some() && input.is_startup;
        let ttl = input.ttl.unwrap_or(if is_dev_startup_token {
            DEV_STARTUP_TTL_HOURS
        } else {
            DEFAULT_ONE_TIME_TOKEN_TTL_MINUTES
        });
        let subject = match input.mcp_approval {
            Some(access) => format!("{MCP_APPROVAL_SUBJECT_PREFIX}{}", access.as_str()),
            None => input.subject.unwrap_or_else(|| "one-time-token".to_owned()),
        };
        let label = non_empty(input.label.clone());
        let proof_key_thumbprint = non_empty(input.proof_key_thumbprint.clone());
        let scopes = input.scopes.unwrap_or_else(standard_client_scopes);
        let now = self.now();
        let failed =
            |cause: String| BootstrapCredentialInternalError::PairingCredentialIssueError {
                pairing_link_id: id.clone(),
                subject: subject.clone(),
                label: label.clone(),
                cause,
            };
        let expires_at = add(now, ttl).map_err(failed)?;
        self.write_links(|links| {
            links.create(&CreateAuthPairingLinkInput {
                id: id.clone(),
                credential: credential.clone(),
                method: AuthPairingLinkMethod::OneTimeToken,
                scopes: scopes.clone(),
                subject: subject.clone(),
                label: input.label,
                proof_key_thumbprint: input.proof_key_thumbprint,
                requires_connect_approval: input.requires_connect_approval.then_some(true),
                created_at: format_iso(now),
                expires_at: format_iso(expires_at),
            })
        })
        .map_err(failed)?;
        // Purpose-bound codes stay out of the pairing links and QR codes that clients show.
        if !is_mcp_approval_subject(&subject) {
            self.emit_upsert(AuthPairingLink {
                id: id.clone(),
                scopes,
                subject,
                label: label.clone(),
                created_at: format_iso(now),
                expires_at: format_iso(expires_at),
                connect_device_request: proof_key_thumbprint
                    .as_deref()
                    .filter(|_| input.requires_connect_approval)
                    .map(|thumbprint| AuthConnectDeviceRequest {
                        verification_code: connect_device_verification_code(thumbprint),
                        client: None,
                    }),
            });
        }
        Ok(IssuedBootstrapCredential {
            id,
            credential,
            label,
            proof_key_thumbprint,
            expires_at,
        })
    }

    fn consume_seeded(
        &self,
        credential: &str,
        input: &ConsumeInput,
        now: Timestamp,
    ) -> ConsumeResult {
        let mut grants = lock(&self.seeded_grants);
        let Some(stored) = grants.get_mut(credential) else {
            return ConsumeResult::NotFound;
        };
        let grant = BootstrapGrant {
            label: non_empty(stored.grant.label.clone()),
            proof_key_thumbprint: non_empty(stored.grant.proof_key_thumbprint.clone()),
            ..stored.grant.clone()
        };
        if now >= grant.expires_at {
            grants.remove(credential);
            return ConsumeResult::Error(
                BootstrapCredentialInvalidError::ExpiredBootstrapCredentialError.into(),
            );
        }
        if grant.proof_key_thumbprint.is_some()
            && grant.proof_key_thumbprint != input.proof_key_thumbprint
        {
            return ConsumeResult::NotFound;
        }
        if is_scope_missing(&grant.scopes, input) {
            return ConsumeResult::Error(
                BootstrapCredentialError::BootstrapCredentialScopeNotGrantedError,
            );
        }
        match &mut stored.remaining_uses {
            RemainingUses::Unbounded => {}
            RemainingUses::Count(uses) if *uses > 1 => *uses -= 1,
            RemainingUses::Count(_) => {
                grants.remove(credential);
            }
        }
        ConsumeResult::Success(grant)
    }

    fn consume(
        &self,
        credential: &str,
        input: ConsumeInput,
    ) -> Result<BootstrapGrant, BootstrapCredentialError> {
        let now = self.now();
        if self.consume_rotating_desktop_token(credential, now) {
            let window = Duration::from_millis(DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS.unsigned_abs());
            return Ok(BootstrapGrant {
                method: AuthPairingLinkMethod::DesktopBootstrap,
                scopes: administrative_client_scopes(),
                subject: "desktop-bootstrap".to_owned(),
                label: None,
                proof_key_thumbprint: None,
                expires_at: add(now, window).map_err(|cause| {
                    BootstrapCredentialInternalError::BootstrapCredentialConsumeError { cause }
                })?,
            });
        }
        match self.consume_seeded(credential, &input, now) {
            ConsumeResult::Success(grant) => return Ok(grant),
            ConsumeResult::Error(error) => return Err(error),
            ConsumeResult::NotFound => {}
        }

        // Only credentials in the issued pairing-code formats are case-insensitive.
        // People type codes in groups such as XXXX-XXXX-XXXX.
        let compact_credential: String = credential
            .chars()
            .filter(|character| *character != '-' && !is_js_space(*character))
            .collect();
        let pairing_credential = if is_pairing_token(&compact_credential) {
            compact_credential.to_ascii_uppercase()
        } else {
            parse_mcp_approval_code(credential).unwrap_or_else(|| credential.to_owned())
        };

        // Check scopes in the UPDATE so rejected requests cannot spend one-time links.
        let unavailable = |cause| {
            BootstrapCredentialInternalError::BootstrapCredentialConsumeAvailableError { cause }
        };
        let consumed = self
            .write_links(|links| {
                links.consume_available(&ConsumeAuthPairingLinkInput {
                    credential: pairing_credential.clone(),
                    proof_key_thumbprint: input.proof_key_thumbprint.clone(),
                    requested_scopes: input.requested_scopes.clone(),
                    required_scopes: input.required_scopes.clone(),
                    allowed_subject: non_empty(input.allowed_subject.clone()),
                    consumed_at: format_iso(now),
                    now: format_iso(now),
                })
            })
            .map_err(unavailable)?;
        if let Some(link) = consumed {
            let expires_at = parse_iso(&link.expires_at).map_err(unavailable)?;
            if !is_mcp_approval_subject(&link.subject) {
                self.emit_removed(link.id);
            }
            return Ok(BootstrapGrant {
                method: link.method,
                scopes: link.scopes,
                subject: link.subject,
                label: non_empty(link.label),
                proof_key_thumbprint: non_empty(link.proof_key_thumbprint),
                expires_at,
            });
        }
        Err(self.explain_unspent(pairing_credential, &input, now))
    }

    /// Why no link was spent. The order decides what a caller may learn about a credential.
    fn explain_unspent(
        &self,
        credential: String,
        input: &ConsumeInput,
        now: Timestamp,
    ) -> BootstrapCredentialError {
        use BootstrapCredentialInvalidError as Invalid;
        let lookup = |cause| {
            BootstrapCredentialInternalError::BootstrapCredentialLookupError { cause }.into()
        };
        let matching = match self.read_links(|links| {
            links.get_by_credential(&GetAuthPairingLinkByCredentialInput { credential })
        }) {
            Ok(Some(matching)) => matching,
            Ok(None) => return Invalid::UnknownBootstrapCredentialError.into(),
            Err(cause) => return lookup(cause),
        };
        let expires_at = match parse_iso(&matching.expires_at) {
            Ok(expires_at) => expires_at,
            Err(cause) => return lookup(cause),
        };
        if matching.revoked_at.is_some() {
            return Invalid::UnavailableBootstrapCredentialError.into();
        }
        if matching.consumed_at.is_some() {
            return Invalid::UnknownBootstrapCredentialError.into();
        }
        if now >= expires_at {
            return Invalid::ExpiredBootstrapCredentialError.into();
        }
        if matching.proof_key_thumbprint.is_some()
            && matching.proof_key_thumbprint != input.proof_key_thumbprint
        {
            return Invalid::BootstrapCredentialProofKeyMismatchError.into();
        }
        if is_scope_missing(&matching.scopes, input) {
            return BootstrapCredentialError::BootstrapCredentialScopeNotGrantedError;
        }
        if matching.requires_connect_approval == 1 && matching.connect_approved == 0 {
            return Invalid::BootstrapCredentialConnectApprovalPendingError {
                pairing_link_id: matching.id,
            }
            .into();
        }
        Invalid::UnavailableBootstrapCredentialError.into()
    }

    fn find_pending_connect(
        &self,
        proof_key_thumbprint: String,
    ) -> Result<Option<IssuedBootstrapCredential>, String> {
        let input = FindPendingConnectPairingLinkInput {
            proof_key_thumbprint,
            now: format_iso(self.now()),
        };
        let link = self.read_links(|links| links.find_pending_connect(&input))?;
        link.map(|link| {
            Ok(IssuedBootstrapCredential {
                id: link.id,
                credential: link.credential,
                label: non_empty(link.label),
                proof_key_thumbprint: Some(input.proof_key_thumbprint),
                expires_at: parse_iso(&link.expires_at)?,
            })
        })
        .transpose()
    }

    fn active_link(
        &self,
        id: &str,
        now: Timestamp,
    ) -> Result<Option<AuthPairingLinkRecord>, BootstrapCredentialInternalError> {
        self.read_links(|links| {
            links.get_active_by_id(&GetActiveAuthPairingLinkByIdInput {
                id: id.to_owned(),
                now: format_iso(now),
            })
        })
        .map_err(|cause| BootstrapCredentialInternalError::BootstrapCredentialLookupError { cause })
    }

    fn record_connect_request_client(
        &self,
        id: String,
        client: Value,
    ) -> Result<(), BootstrapCredentialInternalError> {
        let input = RecordConnectRequestClientInput { id, client };
        let recorded = self
            .write_links(|links| links.record_connect_request_client(&input))
            .map_err(connect_devices_error(
                ConnectDevicesOperation::RecordRequest,
            ))?;
        if recorded && let Some(row) = self.active_link(&input.id, self.now())? {
            self.emit_upsert(to_pairing_link(row));
        }
        Ok(())
    }

    fn trust(
        &self,
        proof_key_thumbprint: String,
        client: Option<Value>,
        approved_at: Timestamp,
    ) -> Result<(), BootstrapCredentialInternalError> {
        self.write_devices(|devices| {
            devices.trust(&TrustInput {
                proof_key_thumbprint,
                client,
                approved_at: format_iso(approved_at),
            })
        })
        .map_err(connect_devices_error(ConnectDevicesOperation::Trust))
    }

    fn approve_connect_request(
        &self,
        pairing_link_id: String,
    ) -> Result<bool, BootstrapCredentialInternalError> {
        let now = self.now();
        let Some(row) = self
            .active_link(&pairing_link_id, now)?
            .filter(|row| row.requires_connect_approval == 1)
        else {
            return Ok(false);
        };
        let Some(proof_key_thumbprint) = row.proof_key_thumbprint else {
            return Ok(false);
        };
        self.trust(proof_key_thumbprint, row.requested_client, now)?;
        self.emit_removed(pairing_link_id);
        self.emit_connect_devices_changed();
        Ok(true)
    }

    fn list_connect_devices(&self) -> Result<Vec<AuthConnectDevice>, String> {
        let rows = self.read_devices(|devices| devices.list())?;
        Ok(to_connect_devices(rows))
    }

    /// A credential minted before revocation is still spendable; it must die with the trust,
    /// or exchanging it would trust the key again without approval.
    fn revoke_unspent_links(
        &self,
        proof_key_thumbprint: Option<&str>,
        keep_proof_key_thumbprint: Option<&str>,
        include_unbound: bool,
    ) -> Result<(), String> {
        let input = RevokeUnspentByProofKeyInput {
            proof_key_thumbprint: proof_key_thumbprint.map(str::to_owned),
            keep_proof_key_thumbprint: keep_proof_key_thumbprint.map(str::to_owned),
            include_unbound,
            revoked_at: format_iso(self.now()),
        };
        let ids = self.write_links(|links| links.revoke_unspent_by_proof_key(&input))?;
        ids.into_iter().for_each(|id| self.emit_removed(id));
        Ok(())
    }

    fn revoke_connect_device(&self, proof_key_thumbprint: &str) -> Result<bool, String> {
        self.revoke_unspent_links(Some(proof_key_thumbprint), None, false)?;
        let removed = self.write_devices(|devices| devices.remove(proof_key_thumbprint))?;
        if removed {
            self.emit_connect_devices_changed();
        }
        Ok(removed)
    }

    fn revoke_connect_devices_except(&self, keep: Option<&str>) -> Result<usize, String> {
        // "Revoke all others" promises every other way in is gone, so unspent codes go too.
        self.revoke_unspent_links(None, keep, true)?;
        let removed = self.write_devices(|devices| devices.remove_all_except(keep))?;
        if removed > 0 {
            self.emit_connect_devices_changed();
        }
        Ok(removed)
    }
}

fn connect_devices_error(
    operation: ConnectDevicesOperation,
) -> impl Fn(String) -> BootstrapCredentialInternalError {
    move |cause| BootstrapCredentialInternalError::ConnectDevicesError { operation, cause }
}

/// `PairingGrantStore` over the server's database.
#[derive(Clone)]
pub struct StoredPairingGrantStore {
    inner: Arc<Inner>,
}

/// `make`. `layer` also binds the repositories to the connection, which happens per call here.
pub fn make(deps: PairingGrantStoreDeps) -> Result<StoredPairingGrantStore, String> {
    let inner = Inner {
        deps,
        seeded_grants: Mutex::default(),
        subscribers: Mutex::default(),
    };
    let config = &inner.deps.config;
    if let Some(token) = non_empty(config.desktop_bootstrap_token.clone())
        && config.desktop_bootstrap_secret.is_none()
    {
        let grant = BootstrapGrant {
            method: AuthPairingLinkMethod::DesktopBootstrap,
            scopes: administrative_client_scopes(),
            subject: "desktop-bootstrap".to_owned(),
            label: None,
            proof_key_thumbprint: None,
            expires_at: add(inner.now(), DESKTOP_BOOTSTRAP_TTL_HOURS)?,
        };
        inner.seed_grant(
            token,
            StoredBootstrapGrant {
                grant,
                // Reloads and expired bearer sessions must be able to re-exchange the desktop seed.
                remaining_uses: RemainingUses::Unbounded,
            },
        );
    }
    Ok(StoredPairingGrantStore {
        inner: Arc::new(inner),
    })
}

impl StoredPairingGrantStore {
    /// Runs one operation to its end off the async threads, so a dropped request cannot leave a
    /// link spent or revoked without its change event.
    fn run<T, E>(
        &self,
        operation: impl FnOnce(&Inner) -> Result<T, E> + Send + 'static,
        failed: impl FnOnce(String) -> E + Send + 'static,
    ) -> StoreFuture<'static, T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            match tokio::task::spawn_blocking(move || operation(&inner)).await {
                Ok(result) => result,
                Err(error) => Err(failed(error.to_string())),
            }
        })
    }
}

fn lookup_error(cause: String) -> BootstrapCredentialInternalError {
    BootstrapCredentialInternalError::BootstrapCredentialLookupError { cause }
}

impl PairingGrantStore for StoredPairingGrantStore {
    fn issue_one_time_token(
        &self,
        input: IssueOneTimeTokenInput,
    ) -> StoreFuture<'_, IssuedBootstrapCredential> {
        self.run(
            move |inner| inner.issue_one_time_token(input),
            |cause| BootstrapCredentialInternalError::PairingCredentialRandomGenerationError {
                operation: RandomGenerationOperation::GenerateToken,
                cause,
            },
        )
    }

    fn find_pending_connect<'a>(
        &'a self,
        proof_key_thumbprint: &'a str,
    ) -> StoreFuture<'a, Option<IssuedBootstrapCredential>> {
        let thumbprint = proof_key_thumbprint.to_owned();
        self.run(
            move |inner| inner.find_pending_connect(thumbprint).map_err(lookup_error),
            lookup_error,
        )
    }

    fn record_connect_request_client<'a>(
        &'a self,
        pairing_link_id: &'a str,
        client: Value,
    ) -> StoreFuture<'a, ()> {
        let id = pairing_link_id.to_owned();
        self.run(
            move |inner| inner.record_connect_request_client(id, client),
            connect_devices_error(ConnectDevicesOperation::RecordRequest),
        )
    }

    fn approve_connect_request<'a>(&'a self, pairing_link_id: &'a str) -> StoreFuture<'a, bool> {
        let id = pairing_link_id.to_owned();
        self.run(
            move |inner| inner.approve_connect_request(id),
            connect_devices_error(ConnectDevicesOperation::Trust),
        )
    }

    fn is_connect_device_trusted<'a>(
        &'a self,
        proof_key_thumbprint: &'a str,
    ) -> StoreFuture<'a, bool> {
        let thumbprint = proof_key_thumbprint.to_owned();
        self.run(
            move |inner| {
                inner
                    .read_devices(|devices| devices.is_trusted(&thumbprint))
                    .map_err(lookup_error)
            },
            lookup_error,
        )
    }

    fn trust_connect_device<'a>(
        &'a self,
        proof_key_thumbprint: &'a str,
        client: Value,
    ) -> StoreFuture<'a, ()> {
        let thumbprint = proof_key_thumbprint.to_owned();
        self.run(
            move |inner| {
                inner.trust(thumbprint, Some(client), inner.now())?;
                inner.emit_connect_devices_changed();
                Ok(())
            },
            connect_devices_error(ConnectDevicesOperation::Trust),
        )
    }

    fn list_connect_devices(&self) -> StoreFuture<'_, Vec<AuthConnectDevice>> {
        let failed = || connect_devices_error(ConnectDevicesOperation::List);
        self.run(
            move |inner| inner.list_connect_devices().map_err(failed()),
            failed(),
        )
    }

    fn revoke_connect_device<'a>(&'a self, proof_key_thumbprint: &'a str) -> StoreFuture<'a, bool> {
        let thumbprint = proof_key_thumbprint.to_owned();
        let failed = || connect_devices_error(ConnectDevicesOperation::Revoke);
        self.run(
            move |inner| inner.revoke_connect_device(&thumbprint).map_err(failed()),
            failed(),
        )
    }

    fn revoke_connect_devices_except<'a>(
        &'a self,
        keep_proof_key_thumbprint: Option<&'a str>,
    ) -> StoreFuture<'a, usize> {
        let keep = keep_proof_key_thumbprint.map(str::to_owned);
        let failed = || connect_devices_error(ConnectDevicesOperation::Revoke);
        self.run(
            move |inner| {
                inner
                    .revoke_connect_devices_except(keep.as_deref())
                    .map_err(failed())
            },
            failed(),
        )
    }

    fn list_active(&self) -> StoreFuture<'_, Vec<AuthPairingLink>> {
        let failed =
            |cause| BootstrapCredentialInternalError::ActivePairingLinksLoadError { cause };
        self.run(move |inner| inner.list_active().map_err(failed), failed)
    }

    fn stream_changes(&self) -> BoxStream<'static, BootstrapCredentialChange> {
        let (sender, receiver) = mpsc::unbounded();
        lock(&self.inner.subscribers).push(sender);
        receiver.boxed()
    }

    fn revoke<'a>(&'a self, id: &'a str) -> StoreFuture<'a, bool> {
        let id = id.to_owned();
        let pairing_link_id = id.clone();
        let failed = move |cause| BootstrapCredentialInternalError::PairingLinkRevokeError {
            pairing_link_id,
            cause,
        };
        let on_error = failed.clone();
        self.run(move |inner| inner.revoke(id).map_err(on_error), failed)
    }

    fn consume<'a>(
        &'a self,
        credential: &'a str,
        input: ConsumeInput,
    ) -> StoreFuture<'a, BootstrapGrant, BootstrapCredentialError> {
        let credential = credential.to_owned();
        self.run(
            move |inner| inner.consume(&credential, input),
            |cause| {
                BootstrapCredentialInternalError::BootstrapCredentialConsumeError { cause }.into()
            },
        )
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::auth_desktop_bootstrap_token::current_desktop_bootstrap_token;

    const HOUR_MS: i64 = 60 * 60 * 1000;

    /// The two tables as migrations 031, 032, 112 and 113 leave them.
    const TABLES: &str = "CREATE TABLE IF NOT EXISTS auth_pairing_links (
           id TEXT PRIMARY KEY,
           credential TEXT NOT NULL UNIQUE,
           method TEXT NOT NULL,
           scopes TEXT NOT NULL,
           subject TEXT NOT NULL,
           label TEXT,
           created_at TEXT NOT NULL,
           expires_at TEXT NOT NULL,
           consumed_at TEXT,
           revoked_at TEXT,
           proof_key_thumbprint TEXT,
           requires_connect_approval INTEGER NOT NULL DEFAULT 0,
           requested_client_json TEXT,
           connect_denied INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS auth_connect_devices (
           proof_key_thumbprint TEXT PRIMARY KEY,
           client_json TEXT,
           approved_at TEXT NOT NULL
         );";

    struct Fixture {
        store: StoredPairingGrantStore,
        now_ms: Arc<Mutex<i64>>,
    }

    impl Fixture {
        fn advance(&self, ms: i64) {
            *lock(&self.now_ms) += ms;
        }
    }

    fn fixture_on(connection: Connection, config: PairingGrantStoreConfig) -> Fixture {
        connection.execute_batch(TABLES).unwrap();
        let now_ms = Arc::new(Mutex::new(0));
        let clock = Arc::clone(&now_ms);
        let store = make(PairingGrantStoreDeps {
            now: Arc::new(move || Timestamp::from_millisecond(*lock(&clock)).unwrap()),
            ..PairingGrantStoreDeps::new(Arc::new(Mutex::new(connection)), config)
        })
        .unwrap();
        Fixture { store, now_ms }
    }

    fn fixture(config: PairingGrantStoreConfig) -> Fixture {
        fixture_on(Connection::open_in_memory().unwrap(), config)
    }

    fn scopes(names: &[&str]) -> Option<Vec<String>> {
        Some(names.iter().map(|name| (*name).to_owned()).collect())
    }

    fn requested(names: &[&str]) -> ConsumeInput {
        ConsumeInput {
            requested_scopes: scopes(names),
            ..ConsumeInput::default()
        }
    }

    async fn issue(
        store: &StoredPairingGrantStore,
        input: IssueOneTimeTokenInput,
    ) -> IssuedBootstrapCredential {
        store.issue_one_time_token(input).await.unwrap()
    }

    async fn consume(
        store: &StoredPairingGrantStore,
        credential: &str,
    ) -> Result<BootstrapGrant, BootstrapCredentialError> {
        store.consume(credential, ConsumeInput::default()).await
    }

    async fn refusal(store: &StoredPairingGrantStore, credential: &str) -> &'static str {
        consume(store, credential).await.unwrap_err().tag()
    }

    fn grouped(credential: &str, separator: &str) -> String {
        [&credential[..4], &credential[4..8], &credential[8..]].join(separator)
    }

    fn drain(changes: &mut BoxStream<'static, BootstrapCredentialChange>) -> Vec<Value> {
        let mut drained = Vec::new();
        while let Some(Some(change)) = futures::FutureExt::now_or_never(changes.next()) {
            drained.push(serde_json::to_value(change).unwrap());
        }
        drained
    }

    #[tokio::test]
    async fn accepts_lowercase_one_time_tokens_exactly_once() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(TABLES).unwrap();
        let store = make(PairingGrantStoreDeps {
            random: Arc::new(|bytes| {
                bytes.fill(8);
                Ok(())
            }),
            ..PairingGrantStoreDeps::new(Arc::new(Mutex::new(connection)), Default::default())
        })
        .unwrap();
        let issued = issue(
            &store,
            IssueOneTimeTokenInput {
                label: Some("Julius iPhone".into()),
                ..Default::default()
            },
        )
        .await;
        let first = consume(&store, &issued.credential.to_lowercase())
            .await
            .unwrap();
        let second = consume(&store, &issued.credential).await.unwrap_err();

        assert_eq!(first.method.as_str(), "one-time-token");
        assert_eq!(first.scopes, AUTH_STANDARD_CLIENT_SCOPES);
        assert_eq!(first.subject, "one-time-token");
        assert_eq!(first.label.as_deref(), Some("Julius iPhone"));
        assert_eq!(issued.label.as_deref(), Some("Julius iPhone"));
        assert_eq!(second.tag(), "UnknownBootstrapCredentialError");
        assert_eq!(second.to_string(), "Unknown bootstrap credential.");
    }

    #[tokio::test]
    async fn accepts_a_one_time_token_typed_in_hyphen_or_space_separated_groups() {
        let store = fixture(Default::default()).store;
        let issued = issue(&store, Default::default()).await;
        let formatted = grouped(&issued.credential, "-").to_lowercase();
        let consumed = consume(&store, &formatted).await.unwrap();
        let second = issue(&store, Default::default()).await;
        let spaced = consume(&store, &grouped(&second.credential, " "))
            .await
            .unwrap();
        assert_eq!(consumed.method.as_str(), "one-time-token");
        assert_eq!(spaced.method.as_str(), "one-time-token");
    }

    fn assert_one_winner(results: Vec<Result<BootstrapGrant, BootstrapCredentialError>>) {
        let (successes, failures): (Vec<_>, Vec<_>) =
            results.into_iter().partition(|result| result.is_ok());
        assert_eq!(successes.len(), 1);
        assert_eq!(failures.len(), 7);
        for failure in failures {
            let error = failure.unwrap_err();
            assert_eq!(error.tag(), "UnknownBootstrapCredentialError");
            assert_eq!(error.to_string(), "Unknown bootstrap credential.");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn atomically_consumes_a_one_time_token_when_multiple_requests_race() {
        let store = fixture(Default::default()).store;
        let token = issue(&store, Default::default()).await;
        let results = futures::future::join_all(
            (0..8).map(|_| store.consume(&token.credential, requested(&["orchestration:read"]))),
        )
        .await;
        assert_one_winner(results);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_servers_on_one_database_spend_a_token_once() {
        let directory = tempfile::tempdir().unwrap();
        let open = || {
            let connection = Connection::open(directory.path().join("grants.sqlite")).unwrap();
            connection
                .execute_batch("PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL;")
                .unwrap();
            fixture_on(connection, Default::default()).store
        };
        let stores = [open(), open()];
        let token = issue(&stores[0], Default::default()).await;
        let results = futures::future::join_all((0..8).map(|index| {
            stores[index % 2].consume(&token.credential, requested(&["orchestration:read"]))
        }))
        .await;
        assert_one_winner(results);
    }

    #[tokio::test]
    async fn requires_the_bound_proof_key_thumbprint_when_present() {
        let store = fixture(Default::default()).store;
        let token = issue(
            &store,
            IssueOneTimeTokenInput {
                proof_key_thumbprint: Some("client-proof-key-thumbprint".into()),
                scopes: scopes(&["orchestration:read"]),
                ..Default::default()
            },
        )
        .await;
        let with = |thumbprint: &str, scope: &str| ConsumeInput {
            proof_key_thumbprint: Some(thumbprint.into()),
            ..requested(&[scope])
        };
        let missing = consume(&store, &token.credential).await.unwrap_err();
        let wrong = store
            .consume(
                &token.credential,
                with("other-proof-key-thumbprint", "access:write"),
            )
            .await
            .unwrap_err();
        let forbidden_scope = store
            .consume(
                &token.credential,
                with("client-proof-key-thumbprint", "access:write"),
            )
            .await
            .unwrap_err();
        let consumed = store
            .consume(
                &token.credential,
                with("client-proof-key-thumbprint", "orchestration:read"),
            )
            .await
            .unwrap();

        assert!(missing.to_string().contains("proof key mismatch"));
        assert!(wrong.to_string().contains("proof key mismatch"));
        assert_eq!(
            forbidden_scope.tag(),
            "BootstrapCredentialScopeNotGrantedError"
        );
        assert_eq!(
            consumed.proof_key_thumbprint.as_deref(),
            Some("client-proof-key-thumbprint")
        );
    }

    #[tokio::test]
    async fn matches_a_seeded_desktop_bootstrap_credential_exactly() {
        let store = fixture(PairingGrantStoreConfig {
            desktop_bootstrap_token: Some("abcdefghjkmn".into()),
            ..Default::default()
        })
        .store;
        let exact = consume(&store, "abcdefghjkmn").await.unwrap();
        assert_eq!(exact.method.as_str(), "desktop-bootstrap");
        assert_eq!(exact.scopes, administrative_client_scopes());
        assert_eq!(
            refusal(&store, "ABCDEFGHJKMN").await,
            "UnknownBootstrapCredentialError"
        );
    }

    #[tokio::test]
    async fn reports_seeded_desktop_bootstrap_credentials_as_expired_after_their_ttl() {
        let fixture = fixture(PairingGrantStoreConfig {
            desktop_bootstrap_token: Some("desktop-bootstrap-token".into()),
            ..Default::default()
        });
        fixture.advance(12 * HOUR_MS);
        let still_valid = consume(&fixture.store, "desktop-bootstrap-token")
            .await
            .unwrap();
        assert_eq!(still_valid.method.as_str(), "desktop-bootstrap");

        fixture.advance(13 * HOUR_MS);
        let expired = consume(&fixture.store, "desktop-bootstrap-token")
            .await
            .unwrap_err();
        assert_eq!(expired.tag(), "ExpiredBootstrapCredentialError");
        assert_eq!(expired.to_string(), "Bootstrap credential expired.");
        // The expired seed is gone, so a repeat finds nothing.
        assert_eq!(
            refusal(&fixture.store, "desktop-bootstrap-token").await,
            "UnknownBootstrapCredentialError"
        );
    }

    #[tokio::test]
    async fn accepts_rotating_desktop_bootstrap_tokens_derived_from_the_desktop_secret() {
        let fixture = fixture(PairingGrantStoreConfig {
            desktop_bootstrap_token: Some("desktop-bootstrap-token".into()),
            desktop_bootstrap_secret: Some("desktop-secret".into()),
            ..Default::default()
        });
        let now = 5 * 24 * HOUR_MS;
        fixture.advance(now);
        let token = |at: i64| current_desktop_bootstrap_token("desktop-secret", at).unwrap();
        let current = consume(&fixture.store, &token(now)).await.unwrap();
        assert_eq!(current.method.as_str(), "desktop-bootstrap");
        assert_eq!(
            current.expires_at.as_millisecond(),
            now + DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS
        );
        let stale = token(now - 2 * DESKTOP_BOOTSTRAP_TOKEN_WINDOW_MS);
        assert_eq!(
            refusal(&fixture.store, &stale).await,
            "UnknownBootstrapCredentialError"
        );
        assert_eq!(
            refusal(&fixture.store, "desktop-bootstrap-token").await,
            "UnknownBootstrapCredentialError"
        );
    }

    #[tokio::test]
    async fn keeps_credentials_out_of_pairing_lists_and_change_events() {
        let store = fixture(Default::default()).store;
        let mut changes = store.stream_changes();
        // An app approval code sends no update, issued or spent; the next belongs to a plain code.
        let approval = issue(
            &store,
            IssueOneTimeTokenInput {
                mcp_approval: Some(AuthMcpClientAccess::Auto),
                ..Default::default()
            },
        )
        .await;
        store
            .consume(
                &approval.credential,
                ConsumeInput {
                    allowed_subject: Some(format!("{MCP_APPROVAL_SUBJECT_PREFIX}auto")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        for label in [None, Some("Synthetic phone".to_owned())] {
            let issued = issue(
                &store,
                IssueOneTimeTokenInput {
                    label,
                    ..Default::default()
                },
            )
            .await;
            let Some(BootstrapCredentialChange::PairingLinkUpserted { pairing_link }) =
                changes.next().await
            else {
                panic!("Expected a pairing link update");
            };
            assert_eq!(pairing_link.id, issued.id);
            let wire = serde_json::to_string(&pairing_link).unwrap();
            assert!(!wire.contains("\"credential\""));
            assert!(!wire.contains(&issued.credential));
            let listed = store.list_active().await.unwrap();
            assert_eq!(
                listed.iter().find(|link| link.id == issued.id),
                Some(&pairing_link)
            );
            let consumed = consume(&store, &issued.credential).await.unwrap();
            assert_eq!(consumed.scopes, pairing_link.scopes);
            assert_eq!(
                changes.next().await,
                Some(BootstrapCredentialChange::PairingLinkRemoved { id: issued.id })
            );
        }
    }

    #[tokio::test]
    async fn a_one_time_token_expires_at_its_ttl() {
        let fixture = fixture(PairingGrantStoreConfig {
            dev_url: Some("http://localhost:5733".into()),
            ..Default::default()
        });
        let startup = issue(
            &fixture.store,
            IssueOneTimeTokenInput {
                is_startup: true,
                ..Default::default()
            },
        )
        .await;
        let plain = issue(&fixture.store, Default::default()).await;
        let short = issue(
            &fixture.store,
            IssueOneTimeTokenInput {
                ttl: Some(Duration::from_millis(1)),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(startup.expires_at.as_millisecond(), 24 * HOUR_MS);
        assert_eq!(plain.expires_at.as_millisecond(), 5 * 60 * 1000);
        fixture.advance(1);
        assert_eq!(
            refusal(&fixture.store, &short.credential).await,
            "ExpiredBootstrapCredentialError"
        );
        fixture.advance(5 * 60 * 1000 - 2);
        assert!(consume(&fixture.store, &plain.credential).await.is_ok());
        assert!(consume(&fixture.store, &startup.credential).await.is_ok());
    }

    #[tokio::test]
    async fn a_revoked_token_is_unavailable_and_revokes_once() {
        let store = fixture(Default::default()).store;
        let issued = issue(&store, Default::default()).await;
        let mut changes = store.stream_changes();
        assert!(store.revoke(&issued.id).await.unwrap());
        assert!(!store.revoke(&issued.id).await.unwrap());
        assert_eq!(
            drain(&mut changes),
            [json!({ "type": "pairingLinkRemoved", "id": issued.id })]
        );
        assert_eq!(
            refusal(&store, &issued.credential).await,
            "UnavailableBootstrapCredentialError"
        );
    }

    #[tokio::test]
    async fn an_approval_code_is_spent_only_for_its_own_level() {
        let store = fixture(Default::default()).store;
        let issued = issue(
            &store,
            IssueOneTimeTokenInput {
                mcp_approval: Some(AuthMcpClientAccess::ApprovalRequired),
                ..Default::default()
            },
        )
        .await;
        assert!(issued.credential.starts_with("SUPERVISED-"));
        let as_level = |level: &str| ConsumeInput {
            allowed_subject: Some(format!("{MCP_APPROVAL_SUBJECT_PREFIX}{level}")),
            ..Default::default()
        };
        assert_eq!(
            refusal(&store, &issued.credential).await,
            "UnavailableBootstrapCredentialError"
        );
        let wrong = store
            .consume(&issued.credential, as_level("full-access"))
            .await
            .unwrap_err();
        assert_eq!(wrong.tag(), "UnavailableBootstrapCredentialError");
        let typed = format!(" {} ", issued.credential.to_lowercase());
        let grant = store
            .consume(&typed, as_level("approval-required"))
            .await
            .unwrap();
        assert_eq!(grant.subject, "mcp-approval:approval-required");
    }

    #[tokio::test]
    async fn required_scopes_must_all_be_granted() {
        let store = fixture(Default::default()).store;
        let issued = issue(
            &store,
            IssueOneTimeTokenInput {
                scopes: scopes(&["orchestration:read"]),
                ..Default::default()
            },
        )
        .await;
        let required = |names: &[&str]| ConsumeInput {
            required_scopes: scopes(names),
            ..Default::default()
        };
        for input in [
            required(&["orchestration:read", "access:write"]),
            requested(&[]),
        ] {
            let refused = store.consume(&issued.credential, input).await.unwrap_err();
            assert_eq!(refused.tag(), "BootstrapCredentialScopeNotGrantedError");
        }
        assert!(
            store
                .consume(&issued.credential, required(&["orchestration:read"]))
                .await
                .is_ok()
        );
    }

    #[test]
    fn a_counted_seed_is_spent_and_a_bound_one_needs_its_key() {
        let inner = fixture(Default::default()).store.inner;
        let grant = |thumbprint: Option<&str>| BootstrapGrant {
            method: AuthPairingLinkMethod::DesktopBootstrap,
            scopes: vec!["orchestration:read".into()],
            subject: "seed".into(),
            label: None,
            proof_key_thumbprint: thumbprint.map(str::to_owned),
            expires_at: Timestamp::from_millisecond(1).unwrap(),
        };
        let seed = |thumbprint, uses| StoredBootstrapGrant {
            grant: grant(thumbprint),
            remaining_uses: RemainingUses::Count(uses),
        };
        inner.seed_grant("twice".into(), seed(None, 2));
        inner.seed_grant("bound".into(), seed(Some("key"), 1));
        let refused = inner
            .consume("twice", requested(&["access:write"]))
            .unwrap_err();
        assert_eq!(refused.tag(), "BootstrapCredentialScopeNotGrantedError");
        assert!(inner.consume("twice", Default::default()).is_ok());
        assert!(inner.consume("twice", Default::default()).is_ok());
        let spent = inner.consume("twice", Default::default()).unwrap_err();
        assert_eq!(spent.tag(), "UnknownBootstrapCredentialError");
        let unbound = inner.consume("bound", Default::default()).unwrap_err();
        assert_eq!(unbound.tag(), "UnknownBootstrapCredentialError");
        let with_key = ConsumeInput {
            proof_key_thumbprint: Some("key".into()),
            ..Default::default()
        };
        assert!(inner.consume("bound", with_key).is_ok());
    }

    #[tokio::test]
    async fn a_connect_request_waits_for_approval_and_dies_with_the_device() {
        let store = fixture(Default::default()).store;
        let key = "AAAABBBBrest";
        let request = |key: &str| IssueOneTimeTokenInput {
            proof_key_thumbprint: Some(key.to_owned()),
            requires_connect_approval: true,
            ..Default::default()
        };
        let spend = || ConsumeInput {
            proof_key_thumbprint: Some(key.to_owned()),
            ..Default::default()
        };
        let mut changes = store.stream_changes();
        let issued = issue(&store, request(key)).await;
        assert_eq!(
            drain(&mut changes)[0]["pairingLink"]["connectDeviceRequest"],
            json!({ "verificationCode": "2222-3333" })
        );
        assert_eq!(
            store.find_pending_connect(key).await.unwrap(),
            Some(issued.clone())
        );
        assert_eq!(store.find_pending_connect("other").await.unwrap(), None);
        let pending = store.consume(&issued.credential, spend()).await;
        assert_eq!(
            pending.unwrap_err(),
            BootstrapCredentialInvalidError::BootstrapCredentialConnectApprovalPendingError {
                pairing_link_id: issued.id.clone()
            }
            .into()
        );

        // Only the first description sticks, and only that one is announced.
        let client = json!({ "deviceType": "mobile" });
        for described in [client.clone(), json!({ "deviceType": "desktop" })] {
            store
                .record_connect_request_client(&issued.id, described)
                .await
                .unwrap();
        }
        let described = drain(&mut changes);
        assert_eq!(described.len(), 1);
        assert_eq!(
            described[0]["pairingLink"]["connectDeviceRequest"]["client"],
            client
        );

        assert!(!store.approve_connect_request("missing").await.unwrap());
        assert!(!store.is_connect_device_trusted(key).await.unwrap());
        assert!(store.approve_connect_request(&issued.id).await.unwrap());
        assert!(store.is_connect_device_trusted(key).await.unwrap());
        assert_eq!(
            drain(&mut changes),
            [
                json!({ "type": "pairingLinkRemoved", "id": issued.id }),
                json!({ "type": "connectDevicesChanged" }),
            ]
        );
        // An approved request is no longer shown, but its device can still spend it.
        assert_eq!(store.list_active().await.unwrap(), []);
        let devices = store.list_connect_devices().await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].verification_code, "2222-3333");
        assert_eq!(devices[0].client, Some(client));

        assert!(store.revoke_connect_device(key).await.unwrap());
        assert!(!store.revoke_connect_device(key).await.unwrap());
        assert_eq!(
            drain(&mut changes),
            [
                json!({ "type": "pairingLinkRemoved", "id": issued.id }),
                json!({ "type": "connectDevicesChanged" }),
            ]
        );
        let revoked = store.consume(&issued.credential, spend()).await;
        assert_eq!(
            revoked.unwrap_err().tag(),
            "UnavailableBootstrapCredentialError"
        );
    }

    #[tokio::test]
    async fn revoking_all_other_devices_revokes_unspent_codes_too() {
        let store = fixture(Default::default()).store;
        let client = || json!({ "deviceType": "desktop" });
        store.trust_connect_device("keep", client()).await.unwrap();
        store.trust_connect_device("drop", client()).await.unwrap();
        let bound = |key: Option<&str>| IssueOneTimeTokenInput {
            proof_key_thumbprint: key.map(str::to_owned),
            ..Default::default()
        };
        let kept = issue(&store, bound(Some("keep"))).await;
        let dropped = issue(&store, bound(Some("drop"))).await;
        let unbound = issue(&store, bound(None)).await;
        assert_eq!(
            store
                .revoke_connect_devices_except(Some("keep"))
                .await
                .unwrap(),
            1
        );
        let left: Vec<String> = store
            .list_active()
            .await
            .unwrap()
            .into_iter()
            .map(|link| link.id)
            .collect();
        assert_eq!(left, [kept.id]);
        for gone in [dropped, unbound] {
            assert_eq!(
                refusal(&store, &gone.credential).await,
                "UnavailableBootstrapCredentialError"
            );
        }
        assert!(store.is_connect_device_trusted("keep").await.unwrap());
        assert!(!store.is_connect_device_trusted("drop").await.unwrap());
        assert_eq!(store.revoke_connect_devices_except(None).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_failed_random_source_or_database_issues_and_spends_nothing() {
        let connection = Arc::new(Mutex::new(Connection::open_in_memory().unwrap()));
        let broken_random = make(PairingGrantStoreDeps {
            random: Arc::new(|_| Err("no entropy".into())),
            ..PairingGrantStoreDeps::new(Arc::clone(&connection), Default::default())
        })
        .unwrap();
        let error = broken_random
            .issue_one_time_token(Default::default())
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "PairingCredentialRandomGenerationError");

        let no_tables = make(PairingGrantStoreDeps::new(connection, Default::default())).unwrap();
        let issue = no_tables.issue_one_time_token(Default::default()).await;
        assert_eq!(issue.unwrap_err().tag(), "PairingCredentialIssueError");
        assert_eq!(
            refusal(&no_tables, "ABCDEFGHJKMN").await,
            "BootstrapCredentialConsumeAvailableError"
        );
        let list = no_tables.list_active().await;
        assert_eq!(list.unwrap_err().tag(), "ActivePairingLinksLoadError");
        let revoke = no_tables.revoke("id").await;
        assert_eq!(revoke.unwrap_err().tag(), "PairingLinkRevokeError");
    }

    #[test]
    fn codes_match_the_contracts() {
        assert_eq!(connect_device_verification_code("_9zA~bcdef"), "ZXM2-2VWX");
        assert_eq!(connect_device_verification_code("AB"), "23-");
        assert_eq!(
            parse_mcp_approval_code(" auto-q8rz3nwd5ktc ").as_deref(),
            Some("AUTO-Q8RZ3NWD5KTC")
        );
        for other in [
            "AUTO-Q8RZ3NWD5KT",
            "NONE-Q8RZ3NWD5KTC",
            "AUTO-Q8RZ3NWD5KT0",
            "",
        ] {
            assert_eq!(parse_mcp_approval_code(other), None);
        }
    }
}
