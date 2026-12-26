#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 1226–1364 (part 4): revoking every other
//! session, watching a live socket's session, the change stream and `layer`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use futures::stream::BoxStream;
use ortres_store::auth_sessions::{AuthSessionRecord, RevokeOtherAuthSessionsInput};
use rusqlite::Connection;

use super::replaced_session_ids::verification_error;
use super::web_socket_token_issue_error::{Inner, get_by_id, system_deps};
use super::{
    MakeSessionStoreError, SessionCredentialChange, SessionCredentialInternalError, SessionStore,
    SessionStoreConfig, make,
};
use crate::auth_server_secret_store::ServerSecretStore;

/// The sessions a live socket has used, newest last. Revoking any of them closes it.
struct Chain {
    original: AuthSessionRecord,
    renewal_key: Option<String>,
    session_ids: Vec<String>,
}

impl Inner {
    fn revoke_all_except(&self, session_id: &str) -> Result<usize, String> {
        self.with_sessions(|sessions, memory| {
            let revoked_session_ids = sessions
                .revoke_all_except(&RevokeOtherAuthSessionsInput {
                    current_session_id: session_id.to_owned(),
                    revoked_at_ms: self.now_ms(),
                })
                .map_err(|cause| cause.to_string())?;
            self.remove_sessions(memory, &revoked_session_ids);
            Ok(revoked_session_ids.len())
        })
    }

    fn start_chain(
        &self,
        session_id: &str,
        proof_key_thumbprint: Option<String>,
    ) -> Result<Option<Chain>, SessionCredentialInternalError> {
        self.with_sessions(|sessions, _| {
            let input = get_by_id(session_id);
            let Some(original) = sessions.get_by_id(&input)? else {
                return Ok(None);
            };
            // Media tickets carry no proof key, so their streams follow the session's own.
            let renewal_key = match proof_key_thumbprint {
                Some(key) => Some(key),
                None => sessions.get_proof_key_thumbprint(&input)?,
            };
            Ok(Some(Chain {
                original,
                renewal_key,
                session_ids: vec![session_id.to_owned()],
            }))
        })
        .map_err(|cause: ortres_store::errors::AuthSessionRepositoryError| {
            verification_error(session_id, cause)
        })
    }

    /// How long the socket may stay open before this has to be asked again; `None` closes it.
    ///
    /// The clock is read before the rows. A session that has expired by then cannot be renewed
    /// afterwards, so an expiry seen here is final.
    fn remaining(
        &self,
        chain: &mut Chain,
    ) -> Result<Option<Duration>, SessionCredentialInternalError> {
        self.with_sessions(|sessions, memory| {
            let read_row = |session_id: &str| {
                sessions
                    .get_by_id(&get_by_id(session_id))
                    .map_err(|cause| verification_error(session_id, cause))
            };
            loop {
                let now_ms = self.now_ms();
                let mut current = None;
                for session_id in &chain.session_ids {
                    match read_row(session_id)? {
                        Some(row) if row.revoked_at_ms.is_none() => current = Some(row),
                        _ => return Ok(None),
                    }
                }
                let Some(current) = current else {
                    return Ok(None);
                };
                if let Ok(remaining) = u64::try_from(current.expires_at_ms - now_ms)
                    && remaining > 0
                {
                    return Ok(Some(Duration::from_millis(remaining)));
                }
                let successor_id = chain
                    .renewal_key
                    .as_ref()
                    .and_then(|key| memory.latest_session_by_proof_key.get(key))
                    .filter(|successor_id| **successor_id != current.session_id);
                let Some(successor_id) = successor_id else {
                    return Ok(None);
                };
                // The socket keeps its original scopes, so the renewal must still grant them all.
                let continues = read_row(successor_id)?.is_some_and(|successor| {
                    successor.subject == chain.original.subject
                        && chain
                            .original
                            .scopes
                            .iter()
                            .all(|scope| successor.scopes.contains(scope))
                });
                if !continues {
                    return Ok(None);
                }
                chain.session_ids.push(successor_id.clone());
            }
        })
    }
}

/// Resolves when one of the chain's sessions is reported as removed.
async fn next_removal(
    subscription: &mut UnboundedReceiver<SessionCredentialChange>,
    chain: &Chain,
) {
    while let Some(change) = subscription.next().await {
        if let SessionCredentialChange::ClientRemoved { session_id } = change
            && chain.session_ids.contains(&session_id)
        {
            return;
        }
    }
    std::future::pending().await
}

impl SessionStore {
    /// Revokes every session but this one and returns how many there were.
    pub async fn revoke_all_except(
        &self,
        session_id: &str,
    ) -> Result<usize, SessionCredentialInternalError> {
        let id = session_id.to_owned();
        self.run(move |inner| inner.revoke_all_except(&id), |cause| cause)
            .await
            .map_err(
                |cause| SessionCredentialInternalError::OtherSessionsRevocationError {
                    current_session_id: session_id.to_owned(),
                    cause,
                },
            )
    }

    /// Completes when a live socket's session is revoked or expires without a renewal for its
    /// DPoP key.
    ///
    /// Events only wake it and the rows decide: revocations are written before they are
    /// published, and `clientRemoved` also reports an expired session losing its last socket.
    pub async fn await_invalidation(
        &self,
        session_id: &str,
        proof_key_thumbprint: Option<&str>,
    ) -> Result<(), SessionCredentialInternalError> {
        // Subscribe before reading: revocation can race with the WebSocket upgrade.
        let mut subscription = self.inner.subscribe();
        let id = session_id.to_owned();
        let proof_key_thumbprint = proof_key_thumbprint.map(str::to_owned);
        let failed = |cause| verification_error(session_id, cause);
        let started = self
            .run(
                move |inner| inner.start_chain(&id, proof_key_thumbprint),
                failed,
            )
            .await?;
        let Some(mut chain) = started else {
            return Ok(());
        };
        loop {
            let remaining;
            (chain, remaining) = self
                .run(
                    move |inner| {
                        let remaining = inner.remaining(&mut chain)?;
                        Ok((chain, remaining))
                    },
                    failed,
                )
                .await?;
            let Some(remaining) = remaining else {
                return Ok(());
            };
            tokio::select! {
                () = next_removal(&mut subscription, &chain) => {}
                () = (self.inner.deps.sleep)(remaining) => {}
            }
        }
    }

    /// Every change from now on.
    pub fn stream_changes(&self) -> BoxStream<'static, SessionCredentialChange> {
        self.inner.subscribe().boxed()
    }
}

/// `layer`: the store on the system's random source, clock and timer.
pub fn layer(
    connection: Arc<Mutex<Connection>>,
    config: SessionStoreConfig,
    secret_store: &ServerSecretStore,
) -> Result<SessionStore, MakeSessionStoreError> {
    make(system_deps(connection, config), secret_store)
}
