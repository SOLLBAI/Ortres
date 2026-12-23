//! `server.searchAcpRegistry` and `server.uninstallAcpRegistryManagedBinary`, as
//! `AcpRegistryCatalog` answers them in Node
//! (packages/provider-acp-registry/src/server/AcpRegistrySupport.ts).
//!
//! Node still prepares, inspects and launches registry agents, so it keeps what those share with
//! these two methods (apps/server/src/ortresd/OrtresdAcpRegistry.ts):
//!
//! - Search: whether npm and uv resolve on the PATH Node repaired at startup, and the index
//!   Node's own `inspect` and `resolve` read, which each new download here makes it reload.
//! - Uninstall: the settings lock, the install permits and the prepared-binary reservations.
//!   Nothing is deleted without a lease, which Node gives only for an agent no instance uses
//!   and no client just prepared, and which keeps it from being prepared or launched meanwhile.
//!
//! The folder of running agents' temp files is Node's alone: `makeAcpRegistryCatalog` sweeps it
//! at startup, and nothing here may.
//!
//! Every failure hands the request back, so Node's cached index and error texts apply.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_protocol::Failure;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::{
    AcpRegistrySearchInput, search,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::{
    ACP_REGISTRY_MAX_AGENTS, ACP_REGISTRY_URL, AcpRegistryAgent, MAX_REGISTRY_BYTES,
    REGISTRY_SEARCH_MAX_AGE_MS, decode_registry_agent, decode_registry_index_envelope,
    is_bounded_agent_id, resolve_acp_registry_platform_target,
};
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;

pub const SEARCH_HOST: &str = "acpRegistrySearchHost";
pub const UNINSTALL_LEASE: &str = "acpRegistryUninstallLease";
pub const UNINSTALL_LEASE_RENEW: &str = "acpRegistryUninstallLeaseRenew";
pub const UNINSTALL_LEASE_RELEASE: &str = "acpRegistryUninstallLeaseRelease";

/// `ACP_REGISTRY_SEARCH_QUERY_MAX_LENGTH` in packages/contracts/src/acpRegistry.ts.
const QUERY_MAX_LENGTH: usize = 120;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// `REGISTRY_REQUEST_TIMEOUT`, for the response and again for its body.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Past Node's own 30 s wait for the permit (`ACQUIRE_TIMEOUT`), so Node answers first.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(35);
const RENEW_EVERY: Duration = Duration::from_secs(4);
/// Deleting stops this long after the last renewal was sent, well inside Node's 20 s `LEASE_TTL`.
const HELD_FOR: Duration = Duration::from_secs(12);

/// `AcpRegistrySearchInput`. U+0085 and U+FEFF are whitespace to only one of Rust and JavaScript.
pub fn is_valid_search(payload: &Value) -> bool {
    payload
        .get("query")
        .and_then(Value::as_str)
        .is_some_and(|query| {
            !query.contains(['\u{85}', '\u{feff}'])
                && js_trim(query).encode_utf16().count() <= QUERY_MAX_LENGTH
        })
        && payload.get("limit").is_none_or(|limit| {
            limit
                .as_u64()
                .is_some_and(|limit| (1..=ACP_REGISTRY_MAX_AGENTS as u64).contains(&limit))
        })
}

/// `AcpRegistryManagedBinaryUninstallInput` with an id Node's decode keeps as is.
pub fn is_valid_uninstall(payload: &Value) -> bool {
    payload
        .get("agentId")
        .and_then(Value::as_str)
        .is_some_and(is_bounded_agent_id)
}

/// Downloads the index; `None` for anything but a complete successful response.
type FetchIndex = Box<dyn Fn() -> BoxFuture<'static, Option<Vec<u8>>> + Send + Sync>;

#[derive(Clone)]
struct Index {
    agents: Arc<Vec<AcpRegistryAgent>>,
    fetched_at_ms: u64,
    /// Node reloaded it from the cache file.
    adopted: bool,
}

pub struct AcpRegistryCatalog {
    fetch: FetchIndex,
    cache_file: PathBuf,
    tools_dir: PathBuf,
    /// Held during a download, so searches that wait for it share its result.
    index: tokio::sync::Mutex<Option<Index>>,
}

/// `AcpRegistrySearchHost` in AcpRegistrySupport.ts.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchHost {
    platform: String,
    architecture: String,
    package_managers: Vec<String>,
}

impl AcpRegistryCatalog {
    /// For the server whose `stateDir` is given: `deriveServerPaths` (apps/server/src/config.ts)
    /// puts it, `caches` and `tools` side by side in the base directory.
    pub fn new(state_dir: &Path) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .ok();
        let fetch: FetchIndex = Box::new(move || {
            let client = client.clone();
            Box::pin(async move { download(&client?, ACP_REGISTRY_URL).await })
        });
        Self::with_fetch(state_dir, fetch)
    }

    fn with_fetch(state_dir: &Path, fetch: FetchIndex) -> Self {
        let base_dir = state_dir.parent().unwrap_or(state_dir);
        Self {
            fetch,
            cache_file: base_dir.join("caches/acp-registry/registry.json"),
            tools_dir: base_dir.join("tools"),
            index: tokio::sync::Mutex::default(),
        }
    }

    /// `server.searchAcpRegistry`.
    pub async fn search(&self, node: &NodeCalls, payload: &Value) -> Result<Value, Failure> {
        self.search_at(node, payload, now_ms()).await
    }

    async fn search_at(
        &self,
        node: &NodeCalls,
        payload: &Value,
        now_ms: u64,
    ) -> Result<Value, Failure> {
        let index = self
            .recent_index(now_ms)
            .await
            .ok_or_else(|| hand_back_because(HandBack::Io))?;
        let host = node
            .call(
                SEARCH_HOST,
                json!({ "reloadIndex": !index.adopted }),
                CALL_TIMEOUT,
            )
            .await
            .ok()
            .and_then(|host| serde_json::from_value::<SearchHost>(host).ok())
            .ok_or_else(|| hand_back_because(HandBack::NodeCall))?;
        if !index.adopted {
            self.mark_adopted(index.fetched_at_ms).await;
        }
        let input = AcpRegistrySearchInput {
            query: js_trim(payload["query"].as_str().unwrap_or_default()).to_owned(),
            limit: payload["limit"]
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok()),
        };
        let managers = host.package_managers;
        let result = search(
            &index.agents,
            &input,
            resolve_acp_registry_platform_target(&host.platform, &host.architecture),
            &|manager, _| {
                let found = managers.iter().find(|name| *name == manager).cloned();
                Box::pin(std::future::ready(found))
            },
            &std::collections::HashMap::new(),
        )
        .await;
        serde_json::to_value(result).map_err(|_| hand_back_because(HandBack::Unsupported))
    }

    /// `recentRegistry`, without its fallback to the cached index: Node reads that itself.
    async fn recent_index(&self, now_ms: u64) -> Option<Index> {
        let mut current = self.index.lock().await;
        // A clock moved back makes the stamp untrustworthy, so it counts as stale.
        if let Some(index) = current.as_ref()
            && now_ms
                .checked_sub(index.fetched_at_ms)
                .is_some_and(|age| age < REGISTRY_SEARCH_MAX_AGE_MS)
        {
            return Some(index.clone());
        }
        let text = String::from_utf8((self.fetch)().await?).ok()?;
        let agents = decode_index(&text)?;
        let cache_file = self.cache_file.clone();
        // As in Node, an index that cannot be cached still answers.
        let _ = tokio::task::spawn_blocking(move || write_cache(&cache_file, &text)).await;
        let index = Index {
            agents: Arc::new(agents),
            fetched_at_ms: now_ms,
            adopted: false,
        };
        *current = Some(index.clone());
        Some(index)
    }

    async fn mark_adopted(&self, fetched_at_ms: u64) {
        if let Some(index) = self.index.lock().await.as_mut()
            && index.fetched_at_ms == fetched_at_ms
        {
            index.adopted = true;
        }
    }

    /// `server.uninstallAcpRegistryManagedBinary`. Runs to its end even when the client goes
    /// away, so the lease is never given back while files are still being deleted.
    pub async fn uninstall(
        &self,
        node: &Arc<NodeCalls>,
        payload: &Value,
    ) -> Result<Value, Failure> {
        let agent_id = payload["agentId"].as_str().unwrap_or_default().to_owned();
        // The id becomes a path below.
        if !is_bounded_agent_id(&agent_id) {
            return Err(hand_back_because(HandBack::Gate));
        }
        let agent_root = self.tools_dir.join(&agent_id);
        let node = node.clone();
        tokio::spawn(async move {
            let lease = UninstallLease::acquire(&node, &agent_id)
                .await
                .ok_or_else(|| hand_back_because(HandBack::Lease))?;
            let held = lease.held.clone();
            let removed = tokio::task::spawn_blocking(move || {
                remove_managed_binaries(&agent_root, &|| held.is_held())
            })
            .await;
            lease.release().await;
            match removed {
                Ok(Ok(removed)) => Ok(json!({ "agentId": agent_id, "removed": removed })),
                _ => Err(hand_back_because(HandBack::Io)),
            }
        })
        .await
        .unwrap_or_else(|_| Err(hand_back_because(HandBack::Io)))
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_millis()).ok())
        .unwrap_or_default()
}

async fn download(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let response = tokio::time::timeout(REQUEST_TIMEOUT, client.get(url).send())
        .await
        .ok()?
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    tokio::time::timeout(REQUEST_TIMEOUT, async {
        let mut chunks = response.bytes_stream();
        let mut body = Vec::new();
        while let Some(chunk) = chunks.next().await {
            body.extend_from_slice(&chunk.ok()?);
            if body.len() > MAX_REGISTRY_BYTES {
                return None;
            }
        }
        Some(body)
    })
    .await
    .ok()?
}

/// `decodeRegistryText`.
fn decode_index(text: &str) -> Option<Vec<AcpRegistryAgent>> {
    let envelope = decode_registry_index_envelope(&serde_json::from_str(text).ok()?)?;
    let agents: Vec<_> = envelope
        .agents
        .iter()
        .filter_map(decode_registry_agent)
        .collect();
    let discarded = envelope.agents.len() - agents.len();
    if discarded > 0 {
        eprintln!("ortresd: ignored {discarded} invalid ACP Registry entries");
    }
    Some(agents)
}

/// `writeRegistryCache`: Node may read or replace the file at any time.
fn write_cache(cache_file: &Path, text: &str) -> io::Result<()> {
    let directory = cache_file.parent().unwrap_or(cache_file);
    std::fs::create_dir_all(directory)?;
    let temporary = directory.join(format!(
        "registry.json.{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let written =
        std::fs::write(&temporary, text).and_then(|()| std::fs::rename(&temporary, cache_file));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// When the last renewal Node confirmed was sent. By the wall clock, as Node's lease is, so time
/// spent asleep counts.
struct Held(Mutex<Option<SystemTime>>);

impl Held {
    fn set(&self, renewed_at: Option<SystemTime>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = renewed_at;
    }

    fn is_held(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .and_then(|renewed_at| renewed_at.elapsed().ok())
            .is_some_and(|age| age < HELD_FOR)
    }
}

/// Node's settings lock and the agent's install permit, held until `release`.
struct UninstallLease {
    node: Arc<NodeCalls>,
    id: String,
    held: Arc<Held>,
    renewer: tokio::task::JoinHandle<()>,
}

impl UninstallLease {
    /// `None` when Node did not give it, because the agent is in use, was just prepared or is
    /// still being installed. Nothing is held then.
    async fn acquire(node: &Arc<NodeCalls>, agent_id: &str) -> Option<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let held = Arc::new(Held(Mutex::new(None)));
        let given = node
            .call(
                UNINSTALL_LEASE,
                json!({ "leaseId": id, "agentId": agent_id }),
                ACQUIRE_TIMEOUT,
            )
            .await
            .is_ok();
        // The wait may have used up the lease's time, so it counts from a renewal.
        if !given || !renew(node, &id, &held).await {
            // Cancels an acquisition still running in Node, or a lease it took late.
            give_back(node, &id).await;
            return None;
        }
        let renewer = tokio::spawn({
            let (node, id, held) = (node.clone(), id.clone(), held.clone());
            async move {
                loop {
                    tokio::time::sleep(RENEW_EVERY).await;
                    if !renew(&node, &id, &held).await {
                        return;
                    }
                }
            }
        });
        Some(Self {
            node: node.clone(),
            id,
            held,
            renewer,
        })
    }

    async fn release(self) {
        self.renewer.abort();
        give_back(&self.node, &self.id).await;
    }
}

/// Any answer but `true` ends the lease here, even when Node may still hold it.
async fn renew(node: &NodeCalls, id: &str, held: &Held) -> bool {
    let sent_at = SystemTime::now();
    let answer = node
        .call(
            UNINSTALL_LEASE_RENEW,
            json!({ "leaseId": id }),
            CALL_TIMEOUT,
        )
        .await;
    let renewed = answer == Ok(Value::Bool(true));
    held.set(renewed.then_some(sent_at));
    renewed
}

async fn give_back(node: &NodeCalls, id: &str) {
    let released = node
        .call(
            UNINSTALL_LEASE_RELEASE,
            json!({ "leaseId": id }),
            CALL_TIMEOUT,
        )
        .await;
    if released.is_err() {
        eprintln!("ortresd: Node did not take back an ACP uninstall lease; it lapses on its own");
    }
}

/// The deletion in `uninstallManagedBinary`: every version's platform folders, then the folders
/// left empty. Packages npm and uv installed beside them stay. `held` is asked before each step.
fn remove_managed_binaries(agent_root: &Path, held: &dyn Fn() -> bool) -> io::Result<bool> {
    if !agent_root.try_exists()? {
        return Ok(false);
    }
    let mut removed = false;
    for version in std::fs::read_dir(agent_root)? {
        let version_root = version?.path();
        for entry in std::fs::read_dir(&version_root)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(is_platform_target) {
                remove_tree(&entry.path(), held)?;
                removed = true;
            }
        }
        remove_if_empty(&version_root, held)?;
    }
    remove_if_empty(agent_root, held)?;
    Ok(removed)
}

/// `/^(?:darwin|linux|windows)-(?:aarch64|x86_64)$/u`
fn is_platform_target(name: &str) -> bool {
    name.split_once('-').is_some_and(|(os, architecture)| {
        matches!(os, "darwin" | "linux" | "windows") && matches!(architecture, "aarch64" | "x86_64")
    })
}

fn check(held: &dyn Fn() -> bool) -> io::Result<()> {
    if held() {
        Ok(())
    } else {
        Err(io::Error::other("the uninstall lease ended"))
    }
}

fn remove_if_empty(directory: &Path, held: &dyn Fn() -> bool) -> io::Result<()> {
    if std::fs::read_dir(directory)?.next().is_none() {
        check(held)?;
        std::fs::remove_dir(directory)?;
    }
    Ok(())
}

/// `fs.rm(path, { recursive, force })`: a link goes, what it points to stays.
fn remove_tree(path: &Path, held: &dyn Fn() -> bool) -> io::Result<()> {
    let gone_is_fine = |result: io::Result<()>| match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    let kind = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        metadata => metadata?.file_type(),
    };
    if kind.is_dir() {
        for entry in std::fs::read_dir(path)? {
            remove_tree(&entry?.path(), held)?;
        }
        check(held)?;
        return gone_is_fine(std::fs::remove_dir(path));
    }
    check(held)?;
    gone_is_fine(std::fs::remove_file(path).or_else(|error| {
        // Windows removes a link to a folder as a folder.
        if kind.is_symlink() {
            std::fs::remove_dir(path)
        } else {
            Err(error)
        }
    }))
}

#[cfg(test)]
#[path = "acp_registry_catalog_tests.rs"]
mod tests;
