//! The check every guest request passes: the token's signature, then the live share.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::{self, BoxFuture};
use ortres_orchestration::event_sink::stream::StreamInput;
use ortres_orchestration::orchestrator::OrchestratorV2;
use ortres_orchestration::provider_session_manager::ProviderSessionClock;
use ortres_shared::date_parse::date_parse;
use ortres_store::thread_records::ProjectionRecordFilter;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::stream::ends_share;
use super::{ConnectHostname, GuestShareAccessError, ShareHost};
use crate::auth_server_secret_store::SecretStoreError;
use crate::auth_utils::{
    base64_url_decode, base64_url_decode_utf8, base64_url_encode, timing_safe_equal_base64_url,
};
use crate::payload_signer::PayloadSigner;
use crate::text_generation::text_generators::GetSettings;

/// A truncated HMAC keeps invite links short. 128 bits is still far beyond guessing range.
const INVITE_SIGNATURE_BYTES: usize = 16;
/// How soon an open read notices that Connect stopped serving its link or that the beta was turned
/// off. The end of the share itself ends it at once.
const ACCESS_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenKind {
    Invite,
    Session,
}

/// `SessionClaims`.
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
enum Claims {
    Session { thread_id: String, share_id: String },
}

/// The one share a token opened, as the store had it.
pub(super) struct Shared {
    pub thread_id: String,
    pub share_id: String,
    pub thread: Value,
    pub host: String,
    pub expires_at: i64,
}

/// Tokens are derived from the share id, so nothing secret is stored and replacing or closing the
/// share in the thread projection revokes every token for it. An invite is
/// `<shareId>.<signature>`; a session token carries signed claims.
pub(super) struct Access {
    pub orchestrator: Arc<OrchestratorV2>,
    pub signer: PayloadSigner<SecretStoreError>,
    pub get_settings: GetSettings,
    pub connect_hostname: ConnectHostname,
    pub clock: Arc<dyn ProviderSessionClock>,
}

fn split_token(token: &str) -> Option<(&str, &str)> {
    let (payload, signature) = token.split_once('.')?;
    let whole = !payload.is_empty() && !signature.is_empty() && !signature.contains('.');
    whole.then_some((payload, signature))
}

/// Whether the thread is still shared by this share. A record without a field it must have is not.
pub(super) fn is_shared_by(thread: &Value, share_id: &str) -> bool {
    let unset = |key: &str| thread.get(key) == Some(&Value::Null);
    thread["guestShare"]["id"] == share_id && unset("archivedAt") && unset("deletedAt")
}

fn millis(duration: i64) -> Duration {
    Duration::from_millis(u64::try_from(duration).unwrap_or(0))
}

fn invite_signature(
    signer: &PayloadSigner<SecretStoreError>,
    share_id: &str,
) -> Result<String, SecretStoreError> {
    let signature = signer.sign(&format!("guest-invite:{share_id}"))?;
    let mut bytes = base64_url_decode(&signature).unwrap_or_default();
    bytes.truncate(INVITE_SIGNATURE_BYTES);
    Ok(base64_url_encode(bytes))
}

/// An invite: `<shareId>.<signature>`.
pub fn sign_invite(
    signer: &PayloadSigner<SecretStoreError>,
    share_id: &str,
) -> Result<String, SecretStoreError> {
    let signature = invite_signature(signer, share_id)?;
    Ok(format!("{share_id}.{signature}"))
}

impl ShareHost for Access {
    fn sharing(&self) -> BoxFuture<'_, bool> {
        Box::pin(self.sharing_enabled())
    }

    fn hostname(&self) -> BoxFuture<'_, Option<String>> {
        (self.connect_hostname)()
    }

    fn now_millis(&self) -> i64 {
        self.clock.now()
    }

    fn open_share<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.orchestrator.dispatch(command).await.is_ok() })
    }

    fn thread_record<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>> {
        Box::pin(async move {
            let filter = ProjectionRecordFilter::default();
            let records = self.orchestrator.get_thread_records(thread_id, &[], filter);
            records.await.ok().map(|records| records.thread)
        })
    }

    fn invite(&self, share_id: &str) -> Option<String> {
        sign_invite(&self.signer, share_id).ok()
    }
}

impl Access {
    /// A beta: while it is off, no link opens and every guest request is refused.
    pub async fn sharing_enabled(&self) -> bool {
        let settings = (self.get_settings)().await;
        settings.is_some_and(|settings| settings["guestSharingEnabled"] == true)
    }

    #[cfg(test)]
    pub fn sign_invite(&self, share_id: &str) -> Result<String, SecretStoreError> {
        sign_invite(&self.signer, share_id)
    }

    pub fn sign_session(
        &self,
        thread_id: &str,
        share_id: &str,
    ) -> Result<String, GuestShareAccessError> {
        let claims = serde_json::to_string(&Claims::Session {
            thread_id: thread_id.to_owned(),
            share_id: share_id.to_owned(),
        });
        let payload = base64_url_encode(claims.map_err(|_| GuestShareAccessError::Rejected)?);
        let signature = self.signer.sign(&payload);
        let signature = signature.map_err(|_| GuestShareAccessError::Rejected)?;
        Ok(format!("{payload}.{signature}"))
    }

    async fn verify_invite(&self, token: &str) -> Result<Option<Claims>, GuestShareAccessError> {
        let Some((share_id, signature)) = split_token(token) else {
            return Ok(None);
        };
        let expected = invite_signature(&self.signer, share_id);
        let expected = expected.map_err(|_| GuestShareAccessError::Rejected)?;
        if !timing_safe_equal_base64_url(signature, &expected) {
            return Ok(None);
        }
        let thread_id = self.orchestrator.find_guest_share_thread_id(share_id).await;
        let thread_id = thread_id.map_err(|_| GuestShareAccessError::Inactive)?;
        Ok(thread_id.map(|thread_id| Claims::Session {
            thread_id,
            share_id: share_id.to_owned(),
        }))
    }

    fn verify_session(&self, token: &str) -> Result<Option<Claims>, GuestShareAccessError> {
        let Some((payload, signature)) = split_token(token) else {
            return Ok(None);
        };
        let verified = self.signer.verify(payload, signature);
        if !verified.map_err(|_| GuestShareAccessError::Rejected)? {
            return Ok(None);
        }
        let claims = base64_url_decode_utf8(payload);
        Ok(claims.and_then(|claims| serde_json::from_str(&claims).ok()))
    }

    /// Checks a token against the live share: same id, not expired, and Connect still serving it.
    pub async fn authorize(
        &self,
        token: &str,
        kind: TokenKind,
    ) -> Result<Shared, GuestShareAccessError> {
        let claims = match kind {
            TokenKind::Invite => self.verify_invite(token).await?,
            TokenKind::Session => self.verify_session(token)?,
        };
        let Some(Claims::Session {
            thread_id,
            share_id,
        }) = claims
        else {
            return Err(GuestShareAccessError::Invalid);
        };
        let records = self.orchestrator.get_thread_records(
            &thread_id,
            &[],
            ProjectionRecordFilter::default(),
        );
        let records = records.await.map_err(|_| GuestShareAccessError::Inactive)?;
        let thread = records.thread;
        let share = &thread["guestShare"];
        let joined = kind == TokenKind::Invite || share["guestName"].is_string();
        let (Some(host), Some(expires_at)) = (
            share["host"].as_str().map(str::to_owned),
            share["expiresAt"].as_str().and_then(date_parse),
        ) else {
            return Err(GuestShareAccessError::Inactive);
        };
        if !is_shared_by(&thread, &share_id)
            || !joined
            || self.clock.now() >= expires_at
            || !self.sharing_enabled().await
            || (self.connect_hostname)().await.as_deref() != Some(host.as_str())
        {
            return Err(GuestShareAccessError::Inactive);
        }
        Ok(Shared {
            thread_id,
            share_id,
            thread,
            host,
            expires_at,
        })
    }

    /// `dispatchGuestCommand`.
    pub async fn dispatch(&self, command: &Value) -> Result<(), GuestShareAccessError> {
        let dispatched = self.orchestrator.dispatch(command).await;
        dispatched
            .map(drop)
            .map_err(|error| GuestShareAccessError::of_dispatch(&error))
    }

    /// Completes when the share expires.
    pub fn expiry(&self, shared: &Shared) -> BoxFuture<'static, ()> {
        self.clock
            .sleep(millis(shared.expires_at - self.clock.now()))
    }

    /// Completes once the beta is off or Connect no longer serves `host`.
    pub async fn until_unserved(self: Arc<Self>, host: String) {
        while (self.connect_hostname)().await.as_deref() == Some(host.as_str())
            && self.sharing_enabled().await
        {
            self.clock.sleep(ACCESS_RECHECK_INTERVAL).await;
        }
    }

    /// `untilRevoked`: completes once the session no longer opens its share. Node looks every 30
    /// seconds; this also looks when the share ends or expires.
    pub async fn until_revoked(self: Arc<Self>, session: String, thread_id: String) {
        // Read before the check, so an end that comes after the check is among the events.
        while let Ok(sequence) = self
            .orchestrator
            .get_thread_event_sequence(&thread_id)
            .await
            && let Ok(shared) = self.authorize(&session, TokenKind::Session).await
        {
            let mut events = self.orchestrator.stream_stored_events_from(StreamInput {
                thread_id: Some(thread_id.clone()),
                after_sequence: Some(sequence),
                ..StreamInput::default()
            });
            let ended = async {
                while let Some(Ok(stored)) = events.next().await {
                    if ends_share(&stored["event"], &shared.share_id) {
                        return;
                    }
                }
                future::pending().await
            };
            let recheck = self.clock.sleep(ACCESS_RECHECK_INTERVAL);
            let due = future::select(recheck, self.expiry(&shared));
            future::select(Box::pin(ended), due).await;
        }
    }
}
