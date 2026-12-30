#![allow(dead_code)]

//! Port of `apps/server/src/guest/GuestShareService.ts`: one unauthenticated browser watches one
//! thread and proposes messages, for as long as the owner shares it.

mod access;
pub mod reads;
mod sent_replies;
pub mod stream;
pub mod submit;

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::command_output_hub::CommandOutputHub;
use ortres_orchestration::guest_share_decider::{GUEST_FAILURE, failure};
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2};
use ortres_orchestration::provider_session_manager::ProviderSessionClock;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth_server_secret_store::SecretStoreError;
use crate::auth_utils::base64_url_encode;
use crate::iso;
use crate::payload_signer::{self, PayloadSigner};
use crate::provider::document_text::DocumentText;
use crate::text_generation::text_generators::GetSettings;
pub use access::sign_invite;
use access::{Access, TokenKind};
use sent_replies::SentReplies;

const SHARE_ID_BYTES: usize = 16;
const GUEST_SHARE_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// `GuestShareAccessError` by its `reason`. A guest is told only this, never a cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestShareAccessError {
    Invalid,
    Inactive,
    Used,
    Busy,
    StalePage,
    Unavailable,
    Rejected,
    Empty,
    TooManyFiles,
    TooLarge,
    UnsupportedFile,
    FilesBusy,
}

impl GuestShareAccessError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Inactive => "inactive",
            Self::Used => "used",
            Self::Busy => "busy",
            Self::StalePage => "stale_page",
            Self::Unavailable => "unavailable",
            Self::Rejected => "rejected",
            Self::Empty => "empty",
            Self::TooManyFiles => "too_many_files",
            Self::TooLarge => "too_large",
            Self::UnsupportedFile => "unsupported_file",
            Self::FilesBusy => "files_busy",
        }
    }

    /// `guestFailureReason`.
    fn of_dispatch(error: &OrchestratorError) -> Self {
        let cause = error.cause().map(ToString::to_string);
        let known = GUEST_FAILURE
            .iter()
            .find(|(_, message)| Some(*message) == cause.as_deref());
        match known {
            Some(("inactive", _)) => Self::Inactive,
            Some(("used", _)) => Self::Used,
            Some(("busy", _)) => Self::Busy,
            Some(("filesBusy", _)) => Self::FilesBusy,
            _ => Self::Rejected,
        }
    }
}

impl fmt::Display for GuestShareAccessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Invalid => "This guest link is not valid.",
            Self::Inactive => failure("inactive"),
            Self::Used => failure("used"),
            Self::Busy => failure("busy"),
            Self::StalePage => "This page is for an older guest link. Reload it to continue.",
            Self::Unavailable => "This item is not available.",
            Self::Rejected => "The owner's server rejected this request.",
            Self::Empty => "Write a message or attach a file.",
            Self::TooManyFiles => "Attach up to 4 files to a message.",
            Self::TooLarge => "Attached files can total up to 10 MB per message.",
            Self::UnsupportedFile => {
                "This file cannot be attached. Images must be PNG, JPEG, GIF, or WebP."
            }
            Self::FilesBusy => failure("filesBusy"),
        })
    }
}

impl std::error::Error for GuestShareAccessError {}

/// `GuestShareCreateError` by its `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestShareCreateError {
    Disabled,
    ConnectUnavailable,
    ThreadUnavailable,
    ReadFailed,
    Changed,
}

impl GuestShareCreateError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::ConnectUnavailable => "connect_unavailable",
            Self::ThreadUnavailable => "thread_unavailable",
            Self::ReadFailed => "read_failed",
            Self::Changed => "changed",
        }
    }
}

impl fmt::Display for GuestShareCreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Disabled => "Guest links are off. Turn them on in Settings > Labs.",
            Self::ConnectUnavailable => "Guest links need a running Ortres Connect tunnel.",
            Self::ThreadUnavailable => "This thread cannot be shared.",
            Self::ReadFailed => "Failed to read the shared thread.",
            Self::Changed => "The guest link changed while it was being created.",
        })
    }
}

impl std::error::Error for GuestShareCreateError {}

/// `GuestShareCreateResult`. The URL holds the invite, so this has no `Debug`.
pub struct GuestShareCreateResult {
    pub url: String,
    /// The encoded `ThreadGuestShare`.
    pub share: Value,
}

/// What a guest's cookie needs. The token opens the thread, so this has no `Debug`.
pub struct GuestSession {
    pub token: String,
    pub share_id: String,
}

pub type GetProviders = Arc<dyn Fn() -> BoxFuture<'static, Vec<Value>> + Send + Sync>;
/// The hostname that `inspectConnector` reports, `None` without a running tunnel.
pub type ConnectHostname = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

pub struct GuestShareInputs {
    pub orchestrator: Arc<OrchestratorV2>,
    pub command_outputs: CommandOutputHub,
    /// The encoded `ServerProvider`s.
    pub get_providers: GetProviders,
    pub get_settings: GetSettings,
    pub connect_hostname: ConnectHostname,
    pub documents: DocumentText,
    /// Made by [`guest_share_signer`].
    pub signer: PayloadSigner<SecretStoreError>,
    pub clock: Arc<dyn ProviderSessionClock>,
    pub attachments_dir: String,
}

/// What making a share asks of the server, wherever the command is written.
pub trait ShareHost: Send + Sync {
    fn sharing(&self) -> BoxFuture<'_, bool>;
    fn hostname(&self) -> BoxFuture<'_, Option<String>>;
    /// Epoch milliseconds.
    fn now_millis(&self) -> i64;
    /// `false` is a refused command.
    fn open_share<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, bool>;
    /// The stored thread record.
    fn thread_record<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>>;
    /// `<shareId>.<signature>`.
    fn invite(&self, share_id: &str) -> Option<String>;
}

/// `GuestShareService.create`.
pub async fn create_share(
    server: &impl ShareHost,
    thread_id: &str,
) -> Result<GuestShareCreateResult, GuestShareCreateError> {
    if !server.sharing().await {
        return Err(GuestShareCreateError::Disabled);
    }
    let host = server.hostname().await;
    let host = host.ok_or(GuestShareCreateError::ConnectUnavailable)?;
    let mut id = [0; SHARE_ID_BYTES];
    getrandom::fill(&mut id).map_err(|_| GuestShareCreateError::ReadFailed)?;
    let share_id = base64_url_encode(id);
    let expires_at = iso::format((server.now_millis() + GUEST_SHARE_TTL_MS) as f64);
    let open = json!({
        "type": "thread.guest-share.open",
        "commandId": command_id("open"),
        "threadId": thread_id,
        "shareId": share_id,
        "host": host,
        "expiresAt": expires_at.ok_or(GuestShareCreateError::ReadFailed)?,
    });
    if !server.open_share(&open).await {
        return Err(GuestShareCreateError::ThreadUnavailable);
    }
    let thread = server.thread_record(thread_id).await;
    let mut thread = thread.ok_or(GuestShareCreateError::ReadFailed)?;
    if thread["guestShare"]["id"] != share_id.as_str() {
        return Err(GuestShareCreateError::Changed);
    }
    let credential = server.invite(&share_id);
    let credential = credential.ok_or(GuestShareCreateError::ReadFailed)?;
    Ok(GuestShareCreateResult {
        url: format!("https://{host}/guest#{credential}"),
        share: thread["guestShare"].take(),
    })
}

/// The signer of every guest token, keyed by its own server secret.
pub fn guest_share_signer(
    get_or_create_random: impl Fn(&str, usize) -> Result<Vec<u8>, SecretStoreError>
    + Send
    + Sync
    + 'static,
) -> PayloadSigner<SecretStoreError> {
    payload_signer::make("guest-share-signing-key", get_or_create_random)
}

fn command_id(label: &str) -> String {
    format!("server:guest-share:{label}:{}", Uuid::new_v4())
}

/// `GuestShareService`.
pub struct GuestShareService {
    access: Arc<Access>,
    command_outputs: CommandOutputHub,
    get_providers: GetProviders,
    documents: DocumentText,
    attachments_dir: String,
    sent: Arc<SentReplies>,
}

impl GuestShareService {
    pub fn new(inputs: GuestShareInputs) -> Self {
        Self {
            access: Arc::new(Access {
                orchestrator: inputs.orchestrator,
                signer: inputs.signer,
                get_settings: inputs.get_settings,
                connect_hostname: inputs.connect_hostname,
                clock: inputs.clock,
            }),
            command_outputs: inputs.command_outputs,
            get_providers: inputs.get_providers,
            documents: inputs.documents,
            attachments_dir: inputs.attachments_dir,
            sent: Arc::default(),
        }
    }

    /// `create`.
    pub async fn create(
        &self,
        thread_id: &str,
    ) -> Result<GuestShareCreateResult, GuestShareCreateError> {
        create_share(&*self.access, thread_id).await
    }

    /// `redeem`: spends an invite and returns the session for the guest's cookie. `name` is a
    /// decoded `GuestRedeemRequest.name`.
    pub async fn redeem(
        &self,
        credential: &str,
        name: &str,
    ) -> Result<GuestSession, GuestShareAccessError> {
        let shared = self.access.authorize(credential, TokenKind::Invite).await?;
        self.access
            .dispatch(&json!({
                "type": "thread.guest-share.redeem",
                "commandId": command_id("redeem"),
                "threadId": shared.thread_id,
                "shareId": shared.share_id,
                "guestName": name,
            }))
            .await?;
        Ok(GuestSession {
            token: self
                .access
                .sign_session(&shared.thread_id, &shared.share_id)?,
            share_id: shared.share_id,
        })
    }

    /// `check`: succeeds while the session can still open its share.
    pub async fn check(&self, session: &str) -> Result<(), GuestShareAccessError> {
        let shared = self.access.authorize(session, TokenKind::Session);
        shared.await.map(drop)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;
