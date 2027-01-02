//! `sessionPages.ts`: agents may return more sessions in one page than the list result carries.
//! The rest is kept from that same response behind a short-lived cursor, so a list that changes
//! between pages can neither repeat nor hide a session. Agent cursors pass through untouched.

use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::acp_registry_probe_result::AcpRegistryOperationError;
use super::management_timeout::AcpRegistryListSessionsResult;

const MAX_LISTED_SESSIONS: usize = 256;
const MAX_CONTINUATIONS: usize = 16;
const CONTINUATION_TTL_MS: u64 = 10 * 60_000;
const CONTINUATION_PREFIX: &str = "t3-sessions-";

struct Continuation {
    cwd: String,
    listed: AcpRegistryListSessionsResult,
    expires_at: u64,
}

/// Keeps the rest of a large agent page behind a short-lived cursor.
pub struct AcpRegistrySessionPages {
    continuations: Mutex<Vec<(String, Continuation)>>,
    now_ms: Box<dyn Fn() -> u64 + Send + Sync>,
    next_token: AtomicU64,
}

impl std::fmt::Debug for AcpRegistrySessionPages {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpRegistrySessionPages")
            .finish_non_exhaustive()
    }
}

impl Default for AcpRegistrySessionPages {
    fn default() -> Self {
        Self::new()
    }
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

impl AcpRegistrySessionPages {
    pub fn new() -> Self {
        Self::with_clock(Box::new(system_now_ms))
    }

    pub fn with_clock(now_ms: Box<dyn Fn() -> u64 + Send + Sync>) -> Self {
        Self {
            continuations: Mutex::new(Vec::new()),
            now_ms,
            next_token: AtomicU64::new(0),
        }
    }

    fn now(&self) -> u64 {
        (self.now_ms)()
    }

    fn token(&self) -> String {
        let counter = self.next_token.fetch_add(1, Ordering::Relaxed);
        let uuid = uuid::Uuid::new_v4();
        format!("{CONTINUATION_PREFIX}{uuid}-{counter}")
    }

    /// `list`. Only membership marks a continuation: agent cursors are opaque and may look like
    /// ours.
    #[allow(clippy::result_large_err)]
    pub async fn list<F, Fut>(
        &self,
        cwd: &str,
        cursor: Option<&str>,
        fetch: F,
    ) -> Result<AcpRegistryListSessionsResult, AcpRegistryOperationError>
    where
        F: FnOnce(Option<String>) -> Fut,
        Fut: Future<Output = Result<AcpRegistryListSessionsResult, AcpRegistryOperationError>>,
    {
        let now = self.now();
        let stored = cursor.and_then(|cursor| {
            self.continuations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .find(|(token, _)| token == cursor)
                .map(|(_, continuation)| {
                    (
                        continuation.cwd.clone(),
                        continuation.listed.clone(),
                        continuation.expires_at,
                    )
                })
        });
        if let Some((stored_cwd, _, expires_at)) = &stored
            && (stored_cwd != cwd || *expires_at <= now)
        {
            return Err(AcpRegistryOperationError::new(
                "probe_failed",
                "The ACP session list expired. List sessions again.",
                None,
            ));
        }
        let listed = match stored {
            Some((_, listed, _)) => listed,
            None => fetch(cursor.map(str::to_owned)).await?,
        };
        if listed.sessions.len() <= MAX_LISTED_SESSIONS {
            return Ok(listed);
        }

        let token = self.token();
        let mut rest = listed.clone();
        rest.sessions = listed.sessions[MAX_LISTED_SESSIONS..].to_vec();
        let continuation = Continuation {
            cwd: cwd.to_owned(),
            listed: rest,
            expires_at: now + CONTINUATION_TTL_MS,
        };
        {
            let mut continuations = self
                .continuations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            continuations.retain(|(_, entry)| entry.expires_at > now);
            let keep = MAX_CONTINUATIONS - 1;
            if continuations.len() > keep {
                let excess = continuations.len() - keep;
                continuations.drain(..excess);
            }
            continuations.push((token.clone(), continuation));
        }
        let mut head = listed;
        head.long_next_cursor = None;
        head.sessions.truncate(MAX_LISTED_SESSIONS);
        head.next_cursor = Some(token);
        Ok(head)
    }

    /// Drops a deleted session from every held continuation.
    pub fn forget_session(&self, session_id: &str) {
        let mut continuations = self
            .continuations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, continuation) in continuations.iter_mut() {
            continuation
                .listed
                .sessions
                .retain(|session| session.session_id != session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::provider_acp_registry::server_probe::management_timeout::AcpRegistrySession;

    const CWD: &str = "/workspace/demo";

    fn session(id: &str) -> AcpRegistrySession {
        AcpRegistrySession {
            session_id: id.to_owned(),
            cwd: CWD.to_owned(),
            additional_directories: Vec::new(),
            title: None,
            updated_at: None,
            imported_thread_id: None,
        }
    }

    fn listing(ids: &[String], next_cursor: Option<&str>) -> AcpRegistryListSessionsResult {
        AcpRegistryListSessionsResult {
            sessions: ids.iter().map(|id| session(id)).collect(),
            next_cursor: next_cursor.map(str::to_owned),
            long_next_cursor: None,
            can_load: true,
            can_resume: false,
            can_delete: true,
        }
    }

    #[tokio::test]
    async fn splits_a_large_page_without_losing_a_session() {
        let pages = AcpRegistrySessionPages::new();
        let ids: Vec<String> = (0..300).map(|index| format!("native-{index}")).collect();
        let requested = Arc::new(Mutex::new(0));
        let first = {
            let requested = Arc::clone(&requested);
            let ids = ids.clone();
            pages
                .list(CWD, None, move |_| {
                    *requested.lock().unwrap() += 1;
                    std::future::ready(Ok(listing(&ids, None)))
                })
                .await
                .unwrap()
        };
        assert_eq!(first.sessions.len(), 256);
        let cursor = first.next_cursor.clone().expect("continuation cursor");

        let requested_second = Arc::clone(&requested);
        let rest = pages
            .list(CWD, Some(&cursor), move |_| {
                *requested_second.lock().unwrap() += 1;
                std::future::ready(Ok(listing(&[], None)))
            })
            .await
            .unwrap();
        assert_eq!(rest.sessions.len(), 44);
        assert_eq!(rest.sessions[43].session_id, "native-299");
        assert_eq!(rest.next_cursor, None);
        assert_eq!(*requested.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn passes_long_agent_cursors_back_unchanged() {
        let pages = AcpRegistrySessionPages::new();
        let long = "o".repeat(4_000);
        let seen = Arc::new(Mutex::new(None));
        let page = {
            let seen = Arc::clone(&seen);
            let long = long.clone();
            pages
                .list(CWD, None, move |_| {
                    *seen.lock().unwrap() = Some(long.clone());
                    std::future::ready(Ok(listing(&["native-1".to_owned()], Some(&long))))
                })
                .await
                .unwrap()
        };
        assert_eq!(page.next_cursor.as_deref(), Some(long.as_str()));

        let passed = Arc::new(Mutex::new(None::<String>));
        let next = {
            let passed = Arc::clone(&passed);
            pages
                .list(CWD, Some(&long), move |cursor| {
                    *passed.lock().unwrap() = cursor;
                    std::future::ready(Ok(listing(&["native-2".to_owned()], None)))
                })
                .await
                .unwrap()
        };
        assert_eq!(next.sessions[0].session_id, "native-2");
        assert_eq!(passed.lock().unwrap().as_deref(), Some(long.as_str()));
    }

    #[tokio::test]
    async fn expires_continuations_and_forgets_deleted_sessions() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock = Arc::clone(&now);
        let pages =
            AcpRegistrySessionPages::with_clock(Box::new(move || clock.load(Ordering::SeqCst)));
        let ids: Vec<String> = (0..257).map(|index| format!("native-{index}")).collect();
        let first = pages
            .list(CWD, None, |_| std::future::ready(Ok(listing(&ids, None))))
            .await
            .unwrap();
        let cursor = first.next_cursor.clone().unwrap();
        pages.forget_session("native-256");
        let rest = pages
            .list(CWD, Some(&cursor), |_| {
                std::future::ready(Ok(listing(&[], None)))
            })
            .await
            .unwrap();
        assert_eq!(rest.sessions.len(), 0);

        now.store(CONTINUATION_TTL_MS + 1, Ordering::SeqCst);
        let error = pages
            .list(CWD, Some(&cursor), |_| {
                std::future::ready(Ok(listing(&[], None)))
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "The ACP session list expired. List sessions again."
        );
        let same = pages
            .list("/workspace/other", Some(&cursor), |_| {
                std::future::ready(Ok(listing(&[], None)))
            })
            .await
            .unwrap_err();
        assert_eq!(
            same.message,
            "The ACP session list expired. List sessions again."
        );
    }
}
