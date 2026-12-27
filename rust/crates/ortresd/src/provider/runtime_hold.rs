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

struct NodeLease {
    node: Arc<NodeCalls>,
    id: String,
    renewer: Option<tokio::task::JoinHandle<()>>,
}

/// Also cancels an acquisition Node is still waiting on.
impl Drop for NodeLease {
    fn drop(&mut self) {
        if let Some(renewer) = self.renewer.take() {
            renewer.abort();
        }
        // Without a runtime the process is ending, and the hold lapses in Node.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (node, payload) = (Arc::clone(&self.node), json!({ "leaseId": self.id }));
        runtime.spawn(async move {
            if node
                .call(HOLD_RELEASE, payload, CALL_TIMEOUT)
                .await
                .is_err()
            {
                tracing::debug!("Node did not take back an install hold; it lapses on its own");
            }
        });
    }
}

async fn acquire(node: Arc<NodeCalls>, driver: &str) -> Option<HeldRuntime> {
    let id = uuid::Uuid::new_v4().to_string();
    let mut lease = NodeLease {
        node: Arc::clone(&node),
        id: id.clone(),
        renewer: None,
    };
    let payload = json!({ "leaseId": id, "driver": driver });
    let answer = node.call(HOLD, payload, ACQUIRE_TIMEOUT).await.ok()?;
    let leased = answer
        .get("leased")?
        .as_array()?
        .iter()
        .map(|key| key.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    let held = Arc::new(Held::default());
    // The wait may have used up the hold's time, so it counts from a renewal.
    if renew(&node, &id, &held).await != Some(true) {
        return None;
    }
    lease.renewer = Some(tokio::spawn({
        let held = Arc::clone(&held);
        async move {
            loop {
                tokio::time::sleep(RENEW_EVERY).await;
                if renew(&node, &id, &held).await == Some(false) {
                    return;
                }
            }
        }
    }));
    Some(HeldRuntime::new(leased, move || held.is_held(), lease))
}

/// Whether Node still has the hold; `None` when it did not say, and the last answer then ages.
async fn renew(node: &NodeCalls, id: &str, held: &Held) -> Option<bool> {
    let sent_at = SystemTime::now();
    let answer = node
        .call(HOLD_RENEW, json!({ "leaseId": id }), CALL_TIMEOUT)
        .await
        .ok()?;
    let renewed = answer == Value::Bool(true);
    held.set(renewed.then_some(sent_at));
    Some(renewed)
}
