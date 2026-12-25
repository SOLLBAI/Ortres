#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 1226–1364 (part 4): `revokeAllExcept`,
//! `awaitInvalidation`, and the remaining service assembly.
//!
//! The `AuthSessions.AuthSessionRepository` port is not on `origin/main` yet, so repository
//! calls and the make-local state are passed in explicitly. The clock is passed in as
//! `now_ms` instead of reading `DateTime.now`. The `SessionStore.of` assembly and `layer`
//! stay out: `make` and `AuthSessions.layer` are not ported.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use futures::StreamExt;
use jiff::Timestamp;

use crate::auth_session_tokens::SessionRow;
use crate::session_store::{SessionCredentialChange, SessionCredentialVerificationError};
use crate::web_socket_token_issue_error::{
    OtherSessionsRevocationError, SessionCredentialInternalError,
};

/// `revokeAllExcept`.
pub fn revoke_all_except<L>(
    session_id: &str,
    revoked_at: Timestamp,
    revoke_all_except: impl FnOnce(&str, Timestamp) -> Result<Vec<String>, L>,
    connected_sessions: &mut HashMap<String, usize>,
    mut emit_removed: impl FnMut(&str),
) -> Result<usize, SessionCredentialInternalError>
where
    L: fmt::Display,
{
    let revoked_session_ids = revoke_all_except(session_id, revoked_at).map_err(|cause| {
        OtherSessionsRevocationError {
            current_session_id: session_id.to_owned(),
            cause: cause.to_string(),
        }
    })?;
    if !revoked_session_ids.is_empty() {
        let mut next = connected_sessions.clone();
        for revoked_session_id in &revoked_session_ids {
            next.remove(revoked_session_id);
        }
        *connected_sessions = next;
        for revoked_session_id in &revoked_session_ids {
            emit_removed(revoked_session_id);
        }
    }
    Ok(revoked_session_ids.len())
}

/// `awaitInvalidation`.
pub async fn await_invalidation<L, R, P, M, S>(
    session_id: &str,
    proof_key_thumbprint: Option<&str>,
    mut read_row: R,
    mut get_proof_key_thumbprint: P,
    mut latest_session_by_proof_key: M,
    subscribe_changes: impl FnOnce() -> S,
    mut now_ms: impl FnMut() -> i64,
) -> Result<(), SessionCredentialVerificationError>
where
    L: fmt::Display,
    R: FnMut(&str) -> Result<Option<SessionRow>, L>,
    P: FnMut(&str) -> Result<Option<String>, L>,
    M: FnMut(&str) -> Option<String>,
    S: futures::Stream<Item = SessionCredentialChange> + Unpin,
{
    // Subscribe before reading: revocation can race with the WebSocket upgrade.
    let mut changes = subscribe_changes();
    let original = read_row(session_id).map_err(|cause| SessionCredentialVerificationError {
        session_id: session_id.to_owned(),
        cause: cause.to_string(),
    })?;
    let Some(original) = original else {
        return Ok(());
    };
    let renewal_key = match proof_key_thumbprint {
        Some(key) => Some(key.to_owned()),
        None => get_proof_key_thumbprint(session_id).map_err(|cause| {
            SessionCredentialVerificationError {
                session_id: session_id.to_owned(),
                cause: cause.to_string(),
            }
        })?,
    };
    let mut chain = vec![session_id.to_owned()];
    let mut current = original.clone();
    'outer: loop {
        let mut rows = Vec::with_capacity(chain.len());
        for id in &chain {
            rows.push(
                read_row(id).map_err(|cause| SessionCredentialVerificationError {
                    session_id: id.clone(),
                    cause: cause.to_string(),
                })?,
            );
        }
        if rows.iter().any(|row| match row {
            None => true,
            Some(row) => row.revoked_at_ms.is_some(),
        }) {
            return Ok(());
        }
        // Renewal moves a session's expiry in place, so the snapshot can be stale.
        if let Some(Some(current_row)) = rows.last() {
            current = current_row.clone();
        }
        let now = now_ms();
        let remaining = current.expires_at_ms - now;
        if remaining > 0 {
            let sleep = tokio::time::sleep(Duration::from_millis(remaining as u64));
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    change = changes.next() => match change {
                        Some(SessionCredentialChange::ClientRemoved { session_id: removed })
                            if chain.contains(&removed) =>
                        {
                            break;
                        }
                        Some(_) => {}
                        None => return Ok(()),
                    },
                    _ = &mut sleep => break,
                }
            }
            continue 'outer;
        }
        // A renewal can land between the read above and the clock sample.
        let latest =
            read_row(&current.session_id).map_err(|cause| SessionCredentialVerificationError {
                session_id: current.session_id.clone(),
                cause: cause.to_string(),
            })?;
        if let Some(latest) = latest
            && latest.expires_at_ms > current.expires_at_ms
        {
            current = latest;
            continue 'outer;
        }
        let Some(renewal_key) = renewal_key.as_deref() else {
            return Ok(());
        };
        let Some(successor_id) = latest_session_by_proof_key(renewal_key) else {
            return Ok(());
        };
        if successor_id == current.session_id {
            return Ok(());
        }
        let successor =
            read_row(&successor_id).map_err(|cause| SessionCredentialVerificationError {
                session_id: successor_id.clone(),
                cause: cause.to_string(),
            })?;
        let Some(successor) = successor else {
            return Ok(());
        };
        // The socket keeps its original scopes, so the renewal must still grant all of them.
        if successor.subject != original.subject
            || !original
                .scopes
                .iter()
                .all(|scope| successor.scopes.contains(scope))
        {
            return Ok(());
        }
        chain.push(successor_id);
        current = successor;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use futures::channel::mpsc;

    use super::*;
    use crate::auth_session_tokens::SessionClientRecord;

    fn row(session_id: &str, expires_at_ms: i64, revoked_at_ms: Option<i64>) -> SessionRow {
        SessionRow {
            session_id: session_id.into(),
            subject: "owner".into(),
            scopes: vec!["orchestration:read".into()],
            method: "browser-session-cookie".into(),
            client: SessionClientRecord {
                label: None,
                ip_address: None,
                user_agent: None,
                device_type: "desktop".into(),
                os: None,
                browser: None,
            },
            expires_at_ms,
            revoked_at_ms,
        }
    }

    fn no_changes() -> mpsc::UnboundedReceiver<SessionCredentialChange> {
        mpsc::unbounded::<SessionCredentialChange>().1
    }

    #[test]
    fn revoke_all_except_removes_connected_sessions_and_emits_removed() {
        let mut connected = HashMap::from([
            ("owner".to_owned(), 1),
            ("first".to_owned(), 2),
            ("second".to_owned(), 1),
        ]);
        let mut emitted = Vec::new();
        let count = revoke_all_except(
            "owner",
            Timestamp::UNIX_EPOCH,
            |session_id, revoked_at| {
                assert_eq!(session_id, "owner");
                assert_eq!(revoked_at, Timestamp::UNIX_EPOCH);
                Ok::<_, String>(vec!["first".into(), "second".into()])
            },
            &mut connected,
            |session_id| emitted.push(session_id.to_owned()),
        )
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(connected, HashMap::from([("owner".to_owned(), 1)]));
        assert_eq!(emitted, ["first", "second"]);
    }

    #[test]
    fn revoke_all_except_maps_repository_errors() {
        let mut connected = HashMap::from([("owner".to_owned(), 1)]);
        let error = revoke_all_except(
            "owner",
            Timestamp::UNIX_EPOCH,
            |_, _| Err::<Vec<String>, _>("db"),
            &mut connected,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(error.tag(), "OtherSessionsRevocationError");
        assert_eq!(error.message(), "Failed to revoke other sessions.");
        assert_eq!(connected.get("owner"), Some(&1));
    }

    #[tokio::test]
    async fn await_invalidation_returns_when_the_session_is_missing() {
        let mut thumbprints_read = 0;
        await_invalidation(
            "missing",
            Some("key"),
            |_| Ok::<Option<SessionRow>, String>(None),
            |_| {
                thumbprints_read += 1;
                Ok::<Option<String>, String>(None)
            },
            |_| None,
            no_changes,
            || 1000,
        )
        .await
        .unwrap();
        assert_eq!(thumbprints_read, 0);
    }

    #[tokio::test]
    async fn await_invalidation_returns_when_a_session_is_revoked() {
        let error = await_invalidation(
            "session",
            Some("key"),
            |_| Err::<Option<SessionRow>, _>("db"),
            |_| Ok::<Option<String>, String>(None),
            |_| None,
            no_changes,
            || 1000,
        )
        .await
        .unwrap_err();
        assert_eq!(error.tag(), "SessionCredentialVerificationError");
        assert_eq!(error.message(), "Failed to verify session credential.");

        await_invalidation(
            "session",
            Some("key"),
            |_| Ok::<Option<SessionRow>, String>(Some(row("session", 5000, Some(1500)))),
            |_| Ok::<Option<String>, String>(None),
            |_| None,
            no_changes,
            || 1000,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn await_invalidation_follows_a_renewal_until_it_ends() {
        await_invalidation(
            "session",
            Some("key"),
            |session_id| {
                Ok::<Option<SessionRow>, String>(
                    (session_id == "session").then(|| row("session", 1000, None)),
                )
            },
            |_| Ok::<Option<String>, String>(Some("key".into())),
            |_| None,
            no_changes,
            || 1000,
        )
        .await
        .unwrap();

        await_invalidation(
            "session",
            Some("key"),
            |session_id| {
                Ok::<Option<SessionRow>, String>(match session_id {
                    "session" => Some(row("session", 1000, None)),
                    "renewed" => Some(row("renewed", 1000, None)),
                    _ => None,
                })
            },
            |_| Ok::<Option<String>, String>(Some("key".into())),
            |key| (key == "key").then(|| "renewed".to_owned()),
            no_changes,
            || 1000,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn await_invalidation_wakes_on_a_removal_event() {
        let (sender, receiver) = mpsc::unbounded::<SessionCredentialChange>();
        sender
            .unbounded_send(SessionCredentialChange::ClientRemoved {
                session_id: "session".into(),
            })
            .unwrap();
        let mut reads = 0;
        await_invalidation(
            "session",
            Some("key"),
            |_| {
                reads += 1;
                let revoked_at_ms = (reads > 1).then_some(500);
                Ok::<Option<SessionRow>, String>(Some(row("session", 10_000, revoked_at_ms)))
            },
            |_| Ok::<Option<String>, String>(Some("key".into())),
            |_| None,
            move || receiver,
            || 1000,
        )
        .await
        .unwrap();
        assert_eq!(reads, 2);
    }
}
