//! Whose thread a session of a shared harness process belongs to. Node's gateway asks it, for the
//! requests that such a process sends with the credential of its provider instance.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::ready;
use ortres_provider::provider_core::server_inference_gateway::{CredentialLease, ThreadOf};

pub static HARNESS_SESSIONS: LazyLock<Arc<HarnessSessions>> = LazyLock::new(Arc::default);

#[derive(Default)]
pub struct HarnessSessions {
    next: AtomicU64,
    /// By provider instance, so that a session id never crosses instances.
    known: Mutex<HashMap<String, Vec<(u64, ThreadOf)>>>,
}

impl HarnessSessions {
    fn known(&self) -> MutexGuard<'_, HashMap<String, Vec<(u64, ThreadOf)>>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `attributeSessions`: lasts as long as the lease.
    pub fn attribute(self: &Arc<Self>, instance_id: &str, thread_of: ThreadOf) -> CredentialLease {
        let key = self.next.fetch_add(1, Ordering::Relaxed);
        let mut known = self.known();
        let entries = known.entry(instance_id.to_owned()).or_default();
        entries.push((key, thread_of));
        drop(known);
        let (sessions, instance_id) = (Arc::clone(self), instance_id.to_owned());
        CredentialLease::new(move || {
            let mut known = sessions.known();
            if let Some(entries) = known.get_mut(&instance_id) {
                entries.retain(|(held, _)| *held != key);
                if entries.is_empty() {
                    known.remove(&instance_id);
                }
            }
            drop(known);
            ready(()).boxed()
        })
    }

    pub fn thread_of(&self, instance_id: &str, session_id: &str) -> Option<String> {
        let entries = self.known().get(instance_id).cloned().unwrap_or_default();
        entries
            .iter()
            .find_map(|(_, thread_of)| thread_of(session_id))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn names_the_thread_of_an_instance_until_the_lease_ends() {
        let sessions = Arc::<HarnessSessions>::default();
        let thread_of = |session: &'static str, thread: &'static str| -> ThreadOf {
            Arc::new(move |asked| (asked == session).then(|| thread.to_owned()))
        };
        let first = sessions.attribute("opencode", thread_of("ses_a", "thread-a"));
        let second = sessions.attribute("opencode", thread_of("ses_b", "thread-b"));
        let found = |id: &str| sessions.thread_of("opencode", id);
        assert_eq!(found("ses_a").as_deref(), Some("thread-a"));
        assert_eq!(found("ses_b").as_deref(), Some("thread-b"));
        assert_eq!(found("ses_c"), None);
        assert_eq!(sessions.thread_of("other", "ses_a"), None);
        first.release().await;
        assert_eq!(found("ses_a"), None);
        assert_eq!(found("ses_b").as_deref(), Some("thread-b"));
        second.release().await;
        assert!(sessions.known().is_empty());
    }
}
