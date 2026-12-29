//! Node's hold on a managed runtime (`apps/server/src/ortresd/OrtresdInstallation.ts`). Node
//! runs the agents and leases the runtime they use, so nothing of a managed runtime is removed
//! or replaced without this hold, and nothing that is leased.

use std::any::Any;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::node_calls::NodeCalls;
use crate::vcs_write::Held;

pub const HOLD: &str = "providerInstallHold";
pub const HOLD_RENEW: &str = "providerInstallHoldRenew";
pub const HOLD_RELEASE: &str = "providerInstallHoldRelease";
/// Past Node's own 30 s wait for the lock.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(35);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Well inside Node's 20 s `LEASE_TTL`.
const RENEW_EVERY: Duration = Duration::from_secs(5);

/// A hold on one driver's runtime, given back when dropped.
pub struct HeldRuntime {
    leased: Vec<String>,
    alive: Box<dyn Fn() -> bool + Send + Sync>,
    _lease: Box<dyn Any + Send + Sync>,
}

impl HeldRuntime {
    /// `leased` are the keys Node's leases have; `alive` says whether Node still holds for us.
    pub fn new(
        leased: Vec<String>,
        alive: impl Fn() -> bool + Send + Sync + 'static,
        lease: impl Any + Send + Sync,
    ) -> Self {
        Self {
            leased,
            alive: Box::new(alive),
            _lease: Box::new(lease),
        }
    }

    /// For an installation that no other process leases from.
    pub fn unshared() -> Self {
        Self::new(Vec::new(), || true, ())
    }

    pub fn is_held(&self) -> bool {
        (self.alive)()
    }

    pub fn has_leases(&self) -> bool {
        !self.leased.is_empty()
    }

    /// A release folder is named by its version or release id, which is what tells leases apart
    /// however Node spells the folders above it.
    pub fn is_leased(&self, release: &Path) -> bool {
        self.leased
            .iter()
            .any(|key| Path::new(key).file_name() == release.file_name())
    }

    pub fn may_remove(&self, release: &Path) -> bool {
        self.is_held() && !self.is_leased(release)
    }
}

/// `None` when the hold could not be had; nothing may be removed or replaced then.
pub type RuntimeHold = Arc<dyn Fn() -> BoxFuture<'static, Option<HeldRuntime>> + Send + Sync>;

/// The hold of `driver`, asked of Node.
pub fn node_hold(node: Arc<NodeCalls>, driver: &'static str) -> RuntimeHold {
    Arc::new(move || acquire(Arc::clone(&node), driver).boxed())
}

/// The requests of one kind of lease that Node gives.
pub struct LeaseTags {
    pub acquire: &'static str,
    pub renew: &'static str,
    pub release: &'static str,
}

const INSTALL_HOLD: LeaseTags = LeaseTags {
    acquire: HOLD,
    renew: HOLD_RENEW,
    release: HOLD_RELEASE,
};

/// A lease that Node gave, renewed until it is dropped.
pub struct NodeLease {
    node: Arc<NodeCalls>,
    tags: &'static LeaseTags,
    id: String,
    held: Arc<Held>,
    renewer: Option<tokio::task::JoinHandle<()>>,
}

impl NodeLease {
    /// The lease and Node's answer. `None` when Node did not give it; nothing is held then.
    pub async fn acquire(
        node: Arc<NodeCalls>,
        tags: &'static LeaseTags,
        mut payload: Value,
        timeout: Duration,
    ) -> Option<(Self, Value)> {
        let mut lease = Self {
            node,
            tags,
            id: uuid::Uuid::new_v4().to_string(),
            held: Arc::default(),
            renewer: None,
        };
        payload["leaseId"] = json!(lease.id);
        let answer = lease.node.call(tags.acquire, payload, timeout).await.ok()?;
        // The wait may have used up the lease's time, so it counts from a renewal.
        if renew(&lease.node, tags, &lease.id, &lease.held).await != Some(true) {
            return None;
        }
        let (node, id) = (Arc::clone(&lease.node), lease.id.clone());
        let held = Arc::clone(&lease.held);
        lease.renewer = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(RENEW_EVERY).await;
                if renew(&node, tags, &id, &held).await == Some(false) {
                    return;
                }
            }
        }));
        Some((lease, answer))
    }

    /// Resolves once Node no longer has the lease, or has not confirmed it for too long.
    pub async fn lapsed(&mut self) {
        let Some(renewer) = &mut self.renewer else {
            return;
        };
        // The renewer ends by itself only when Node refuses a renewal.
        tokio::select! {
            () = self.held.lapsed() => {}
            _ = renewer => self.renewer = None,
        }
    }
}

/// Also cancels an acquisition Node is still waiting on.
impl Drop for NodeLease {
    fn drop(&mut self) {
        if let Some(renewer) = self.renewer.take() {
            renewer.abort();
        }
        // Without a runtime the process is ending, and the lease lapses in Node.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (node, payload) = (Arc::clone(&self.node), json!({ "leaseId": self.id }));
        let release = self.tags.release;
        runtime.spawn(async move {
            if node.call(release, payload, CALL_TIMEOUT).await.is_err() {
                tracing::debug!(
                    release,
                    "Node did not take back a lease; it lapses on its own"
                );
            }
        });
    }
}

async fn acquire(node: Arc<NodeCalls>, driver: &str) -> Option<HeldRuntime> {
    let payload = json!({ "driver": driver });
    let (lease, answer) = NodeLease::acquire(node, &INSTALL_HOLD, payload, ACQUIRE_TIMEOUT).await?;
    let leased = answer
        .get("leased")?
        .as_array()?
        .iter()
        .map(|key| key.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    let held = Arc::clone(&lease.held);
    Some(HeldRuntime::new(leased, move || held.is_held(), lease))
}

/// Whether Node still has the lease; `None` when it did not say, and the last answer then ages.
async fn renew(node: &NodeCalls, tags: &LeaseTags, id: &str, held: &Held) -> Option<bool> {
    let sent_at = SystemTime::now();
    let answer = node
        .call(tags.renew, json!({ "leaseId": id }), CALL_TIMEOUT)
        .await
        .ok()?;
    let renewed = answer == Value::Bool(true);
    held.set(renewed.then_some(sent_at));
    Some(renewed)
}
