//! `OrtresdWriteLeases.ts` over locks of this process.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use ortres_shared::keyed_lock::{self, KeyedLock};
use serde_json::Value;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use super::Repositories;
use super::status_fetch::StatusFetches;
use crate::project::project_service::blocking;
use crate::vcs_branch::VcsState;
use crate::vcs_write::LOCK_TIMED_OUT;
use crate::workspace::workspace_lease::with_workspace_lease;
use crate::workspace_paths::path_resolve;

const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);
pub const LEASE_TTL: Duration = Duration::from_secs(20);
/// At most this many give-backs of leases not yet held are remembered.
const CANCELLED_CAPACITY: usize = 1024;

/// `WriteLock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lock {
    None,
    Repository,
    Config,
    Pull { remote: String },
    Checkout,
    Workspace,
    Library,
    AgentProfiles,
    Keybindings,
}

impl Lock {
    /// The `lock` and `remote` of a `WriteLeaseInput`.
    pub fn read(payload: &Value) -> Result<Self, &'static str> {
        Ok(match payload["lock"].as_str() {
            Some("none") => Self::None,
            Some("repository") => Self::Repository,
            Some("config") => Self::Config,
            Some("pull") => Self::Pull {
                remote: payload["remote"]
                    .as_str()
                    .ok_or("A pull lease needs a remote")?
                    .to_owned(),
            },
            Some("checkout") => Self::Checkout,
            Some("workspace") => Self::Workspace,
            Some("library") => Self::Library,
            Some("agentProfiles") => Self::AgentProfiles,
            Some("keybindings") => Self::Keybindings,
            // Whoever holds this one writes the file itself, past the settings service here.
            Some("settings") => return Err("The settings are only written by their owner"),
            _ => return Err("Expected a write lock"),
        })
    }

    fn has_repository(&self) -> bool {
        !matches!(
            self,
            Self::Workspace | Self::Library | Self::AgentProfiles | Self::Keybindings
        )
    }
}

struct Lease {
    cwd: String,
    lock: Lock,
    renewed_at: Mutex<Instant>,
    /// Set by the give-back of a `pull` lease: its pull fetched what the status fetch would.
    fetched_all: AtomicBool,
    given_back: watch::Sender<bool>,
    ended: watch::Sender<bool>,
}

impl Lease {
    fn renew(&self) {
        *lock(&self.renewed_at) = Instant::now();
    }

    async fn is_given_back(&self) {
        // The sender lives as long as `self`.
        let _ = self.given_back.subscribe().wait_for(|given| *given).await;
    }

    /// Ends with the give-back, or once nobody renewed the lease for [`LEASE_TTL`].
    async fn hold(&self, acquired: oneshot::Sender<()>) {
        self.renew();
        let _ = acquired.send(());
        loop {
            let expires_at = *lock(&self.renewed_at) + LEASE_TTL;
            if expires_at <= Instant::now() {
                tracing::warn!(lock = ?self.lock, "a write lease expired without a renewal");
                return;
            }
            tokio::select! {
                biased;
                () = self.is_given_back() => return,
                () = tokio::time::sleep_until(expires_at) => {}
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The locks themselves. A workspace is always locked before the lease of
/// `workspace_lease.rs`: whoever holds a `workspace` lease takes that one too, for the same path.
struct Locks {
    repositories: Repositories,
    fetches: Arc<StatusFetches>,
    /// By the real path of the common Git directory, which all worktrees of a repository share.
    configs: KeyedLock<String>,
    workspaces: KeyedLock<String>,
    files: KeyedLock<&'static str>,
}

impl Locks {
    /// Runs `work` under the lock of `lease`, or not at all where that cannot be had.
    async fn under(&self, lease: &Lease, work: impl Future<Output = ()>) {
        let cwd = lease.cwd.as_str();
        let file = match &lease.lock {
            Lock::None | Lock::Repository => return work.await,
            Lock::Config => {
                let Some(common_dir) = self.repositories.common_dir(cwd).await else {
                    return;
                };
                let _held = self.configs.lock(common_dir).await;
                return work.await;
            }
            Lock::Pull { remote } => {
                let Some(common_dir) = self.repositories.common_dir(cwd).await else {
                    return;
                };
                let claim = self.fetches.claim(common_dir, remote.clone()).await;
                work.await;
                claim.settle(lease.fetched_all.load(Ordering::SeqCst));
                return;
            }
            Lock::Checkout => {
                let Ok(root) = self.repositories.root(cwd).await else {
                    return;
                };
                let root = blocking(move || node_realpath(&root).unwrap_or(root)).await;
                let _held = self.workspaces.lock(root.clone()).await;
                return with_workspace_lease(&root, work).await;
            }
            Lock::Workspace => {
                let _held = self.workspaces.lock(path_resolve(&[cwd])).await;
                return work.await;
            }
            Lock::Library => "library",
            Lock::AgentProfiles => "agentProfiles",
            Lock::Keybindings => "keybindings",
        };
        let _held = self.files.lock(file).await;
        work.await;
    }
}

#[derive(Default)]
struct Known {
    leases: HashMap<String, Arc<Lease>>,
    cancelled: VecDeque<String>,
}

pub struct WriteLeases {
    vcs: Arc<VcsState>,
    locks: Locks,
    known: Mutex<Known>,
}

/// A lease that is known. Dropped after the lock it waits for or holds.
struct Entry {
    leases: Arc<WriteLeases>,
    id: String,
    lease: Arc<Lease>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        lock(&self.leases.known).leases.remove(&self.id);
        self.lease.ended.send_replace(true);
    }
}

/// The holder of a lease whose caller still waits for it.
struct Awaited(Option<tokio::task::AbortHandle>);

impl Drop for Awaited {
    fn drop(&mut self) {
        if let Some(holder) = &self.0 {
            holder.abort();
        }
    }
}

impl WriteLeases {
    pub fn new(
        vcs: Arc<VcsState>,
        repositories: Repositories,
        fetches: Arc<StatusFetches>,
    ) -> Arc<Self> {
        Arc::new(Self {
            vcs,
            locks: Locks {
                repositories,
                fetches,
                configs: keyed_lock::make(),
                workspaces: keyed_lock::make(),
                files: keyed_lock::make(),
            },
            known: Mutex::default(),
        })
    }

    /// Succeeds once the lock is held. Otherwise, and when dropped before that, nothing is held.
    pub async fn acquire(
        self: &Arc<Self>,
        id: &str,
        cwd: &str,
        wanted: Lock,
    ) -> Result<(), String> {
        let taken = || format!("Write lease {id} is already taken");
        let given_back = || format!("Write lease {id} was given back before it was held");
        if lock(&self.known).leases.contains_key(id) {
            return Err(taken());
        }
        if wanted.has_repository() {
            self.locks.repositories.root(cwd).await?;
        }
        let lease = Arc::new(Lease {
            cwd: cwd.to_owned(),
            lock: wanted,
            renewed_at: Mutex::new(Instant::now()),
            fetched_all: AtomicBool::new(false),
            given_back: watch::Sender::new(false),
            ended: watch::Sender::new(false),
        });
        {
            let mut known = lock(&self.known);
            if let Some(position) = known.cancelled.iter().position(|other| other == id) {
                known.cancelled.remove(position);
                return Err(given_back());
            }
            if known.leases.contains_key(id) {
                return Err(taken());
            }
            known.leases.insert(id.to_owned(), Arc::clone(&lease));
        }
        let entry = Entry {
            leases: Arc::clone(self),
            id: id.to_owned(),
            lease,
        };
        let (acquired, is_acquired) = oneshot::channel();
        let holder = tokio::spawn(async move {
            let lease = &entry.lease;
            tokio::select! {
                // First, so that a claim is settled before the give-back ends the wait.
                biased;
                () = entry.leases.locks.under(lease, lease.hold(acquired)) => {}
                () = lease.is_given_back() => {}
            }
        });
        let mut awaited = Awaited(Some(holder.abort_handle()));
        match tokio::time::timeout(ACQUIRE_TIMEOUT, is_acquired).await {
            Ok(Ok(())) => {
                awaited.0 = None;
                Ok(())
            }
            Ok(Err(_)) => Err(given_back()),
            Err(_) => {
                holder.abort();
                let _ = holder.await;
                Err(format!("Write lease {id} {LOCK_TIMED_OUT}"))
            }
        }
    }

    /// Whether the lease is still held, or waited for.
    pub fn renew(&self, id: &str) -> bool {
        let known = lock(&self.known);
        let lease = known.leases.get(id);
        if let Some(lease) = lease {
            lease.renew();
        }
        lease.is_some()
    }

    /// Returns once the lock is free. A lease not yet asked for is cancelled.
    pub async fn release(&self, id: &str, fetched_all: bool) {
        let lease = {
            let mut known = lock(&self.known);
            let lease = known.leases.get(id).cloned();
            if lease.is_none() {
                known.cancelled.push_back(id.to_owned());
                if known.cancelled.len() > CANCELLED_CAPACITY {
                    known.cancelled.pop_front();
                }
            }
            lease
        };
        let Some(lease) = lease else {
            return;
        };
        lease.fetched_all.store(fetched_all, Ordering::SeqCst);
        // Inside the lock, so that the next holder reads the refs again.
        if lease.lock.has_repository() {
            self.vcs.status_caches().forget_refs(&lease.cwd);
        }
        let mut ended = lease.ended.subscribe();
        lease.given_back.send_replace(true);
        let _ = ended.wait_for(|ended| *ended).await;
    }

    /// How many leases are held or waited for.
    #[cfg(test)]
    pub fn size(&self) -> usize {
        lock(&self.known).leases.len()
    }
}
