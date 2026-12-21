#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! Port of `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` lines 606–1093 (part 3 of 5).
//!
//! Declarations: `validateArchiveEntries`, `ArchiveKind`, `archiveKind`,
//! `archiveFileName`, `compareText`, `searchRank`, `makeAcpRegistryCatalog`
//! (with its `random`/`digester`/`sha256Hex`/`fileSystem`/`path`/
//! `httpClient`/`spawner`/`platform`/`architecture`/`hostEnvironment`/
//! `executableResolver`/`resolveExecutable`/`followUpdatedExtension` locals).
//! Part 1 (`mod.rs`, #2265) and part 2 (`package_command_candidates.rs`,
//! #2334, not on this base) hold the shared types — the shapes this slice
//! reads are carried locally below. Effects become futures over injected
//! filesystem/HTTP/spawner slices; refs/semaphores use std/tokio primitives.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    ACP_REGISTRY_URL, AcpRegistryAgent, AcpRegistryError, MAX_REGISTRY_BYTES, decode_json,
    decode_registry_agent, decode_registry_index_envelope, https_url,
};

/// `AcpRegistryErrorReason` literals used by this slice (part 1 keeps `reason` as the wire string).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpRegistryErrorReason {
    RegistryUnavailable,
    InstallFailed,
    ArchiveInvalid,
}

impl AcpRegistryErrorReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RegistryUnavailable => "registry_unavailable",
            Self::InstallFailed => "install_failed",
            Self::ArchiveInvalid => "archive_invalid",
        }
    }
}

/// `validateArchiveEntries` (lines 606–612).
pub fn validate_archive_entries(output: &str) -> bool {
    output
        .split("\n")
        .map(|entry| entry.trim_matches('\r'))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .all(|entry| entry == "./" || normalize_registry_command_path(entry).is_some())
}

/// `ArchiveKind` (line 614).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveKind {
    Raw,
    TarBz2,
    TarGz,
    Zip,
}

impl ArchiveKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::TarBz2 => "tar_bz2",
            Self::TarGz => "tar_gz",
            Self::Zip => "zip",
        }
    }

    pub fn from_name(value: &str) -> Option<Self> {
        Some(match value {
            "raw" => Self::Raw,
            "tar_bz2" => Self::TarBz2,
            "tar_gz" => Self::TarGz,
            "zip" => Self::Zip,
            _ => return None,
        })
    }
}

/// `archiveKind` (lines 616–622): lowercased pathname suffix.
pub fn archive_kind(url: &str) -> ArchiveKind {
    let pathname = url_pathname(url).to_lowercase();
    if pathname.ends_with(".tar.gz") || pathname.ends_with(".tgz") {
        ArchiveKind::TarGz
    } else if pathname.ends_with(".tar.bz2") || pathname.ends_with(".tbz2") {
        ArchiveKind::TarBz2
    } else if pathname.ends_with(".zip") {
        ArchiveKind::Zip
    } else {
        ArchiveKind::Raw
    }
}

fn url_pathname(url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let mut path = &rest[authority_end..];
    if path.is_empty() {
        path = "/";
    }
    let end = path.find(['?', '#']).unwrap_or(path.len());
    path[..end].to_string()
}

/// `archiveFileName` (lines 624–635).
pub fn archive_file_name(kind: ArchiveKind) -> &'static str {
    match kind {
        ArchiveKind::TarGz => "agent.tar.gz",
        ArchiveKind::TarBz2 => "agent.tar.bz2",
        ArchiveKind::Zip => "agent.zip",
        ArchiveKind::Raw => "agent.bin",
    }
}

pub fn compare_text(left: &str, right: &str) -> i64 {
    if left < right {
        -1
    } else if left > right {
        1
    } else {
        0
    }
}

/// `searchRank` (lines 641–659).
pub fn search_rank(agent: &AcpRegistryAgent, query: &str) -> Option<i64> {
    let normalized = query.trim().to_lowercase();
    if normalized.is_empty() {
        return Some(100);
    }
    let id = agent.id.to_lowercase();
    let name = agent.name.to_lowercase();
    let authors = agent
        .authors
        .clone()
        .unwrap_or_default()
        .join(" ")
        .to_lowercase();
    let description = agent.description.to_lowercase();
    let terms: Vec<&str> = normalized.split_whitespace().collect();
    if id == normalized || name == normalized {
        return Some(0);
    }
    if id.starts_with(&normalized) || name.starts_with(&normalized) {
        return Some(10);
    }
    let identity_tokens: HashSet<String> = format!("{id} {name}")
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect();
    if terms
        .iter()
        .all(|term| identity_tokens.iter().any(|token| token.starts_with(term)))
    {
        return Some(20);
    }
    if terms
        .iter()
        .all(|term| id.contains(term) || name.contains(term))
    {
        return Some(30);
    }
    if terms.iter().all(|term| authors.contains(term)) {
        return Some(40);
    }
    let haystack = format!("{id} {name} {authors} {description}");
    if terms.iter().all(|term| haystack.contains(term)) {
        return Some(50);
    }
    None
}

/// `AcpRegistryCatalogOptions` (part 2 shape carried locally, #2334 not on this base).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpRegistryCatalogOptions {
    pub cache_dir: String,
    pub tools_dir: String,
    pub runtime_temp_dir: Option<String>,
    pub registry_url: Option<String>,
}

/// `AcpRegistryIndex` (`decodeRegistryText` return).
#[derive(Debug, Clone, PartialEq)]
pub struct AcpRegistryIndex {
    pub version: String,
    pub agents: Vec<AcpRegistryAgent>,
}

/// copied from part 2 (`normalizeRegistryCommandPath`, lines 592-604).
pub fn normalize_registry_command_path(command: &str) -> Option<Vec<String>> {
    let trimmed = command.trim();
    let normalized = trimmed.replace('\\', "/");
    let normalized = normalized
        .strip_prefix("./")
        .map(str::to_string)
        .unwrap_or(normalized);
    let segments: Vec<String> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    if segments.is_empty()
        || normalized.starts_with('/')
        || (normalized.len() >= 2
            && normalized.as_bytes()[0].is_ascii_alphabetic()
            && normalized.as_bytes()[1] == b':')
        || segments
            .iter()
            .any(|segment| segment == "." || segment == "..")
    {
        return None;
    }
    Some(segments)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Filesystem slice for the catalog (`FileSystem` + `Path` surfaces this slice uses).
pub struct CatalogFsDeps {
    pub read_file_string: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
            + Send
            + Sync,
    >,
    pub read_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub exists: Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    pub make_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
    >,
    pub rename: Arc<
        dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub remove: Arc<
        dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub make_temp_directory: Arc<
        dyn Fn(String, &str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
            + Send
            + Sync,
    >,
    pub read_link:
        Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>,
}

/// HTTP slice (`HttpClient.execute` equivalent).
pub type HttpGetFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> + Send + Sync,
    >,
}

/// Spawner slice (`ChildProcessSpawner.spawn` equivalent).
pub struct CommandOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i64,
}

pub type SpawnFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            Option<String>,
            Option<HashMap<String, String>>,
        ) -> Pin<Box<dyn Future<Output = Result<CommandOutput, String>> + Send>>
        + Send
        + Sync,
>;

/// Injected dependencies for `makeAcpRegistryCatalog`.
pub struct MakeCatalogDeps {
    pub uuid_v4: Arc<dyn Fn() -> String + Send + Sync>,
    pub pid: i64,
    pub platform: String,
    pub architecture: String,
    pub host_environment: HashMap<String, String>,
    pub resolve_executable:
        Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>,
    pub extension_location: Arc<dyn Fn(&str) -> Option<ExtensionLocation> + Send + Sync>,
    pub updated_extension_binary_candidates:
        Arc<dyn Fn(&str, &[String]) -> Vec<String> + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
    pub fs: Arc<CatalogFsDeps>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionLocation {
    pub extensions_directory: String,
}

/// The assembled catalog service (fields the slice builds).
pub struct AcpRegistryCatalogService {
    pub registry_url: String,
    pub registry_directory: String,
    pub registry_cache_path: String,
    pub installs_directory: String,
    pub agent_install_root: Arc<dyn Fn(&AcpRegistryAgent) -> String + Send + Sync>,
    pub package_install_root: Arc<dyn Fn(&AcpRegistryAgent, &str) -> String + Send + Sync>,
    pub package_bin_directory: Arc<dyn Fn(&AcpRegistryAgent, &str) -> String + Send + Sync>,
    pub package_receipts_directory: String,
    pub registry_ref: Arc<Mutex<Option<AcpRegistryIndex>>>,
    pub registry_fetched_at_ms: Arc<Mutex<Option<i64>>>,
    pub registry_revision: Arc<Mutex<i64>>,
    pub registry_semaphore: Arc<tokio::sync::Semaphore>,
    pub install_permits: Arc<Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>>,
    pub prepared_binary_reservations: Arc<Mutex<HashMap<String, i64>>>,
    pub deps: Arc<MakeCatalogDeps>,
    pub options: AcpRegistryCatalogOptions,
    pub http: HttpGetFn,
    pub spawn: SpawnFn,
}

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const REGISTRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub const REGISTRY_SEARCH_MAX_AGE_MS: i64 = 5 * 60 * 1_000;
pub const MAX_COMMAND_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_COMMAND_ERROR_TAIL_CHARS: usize = 4_000;

pub fn registry_error(
    reason: AcpRegistryErrorReason,
    detail: impl Into<String>,
) -> AcpRegistryError {
    AcpRegistryError {
        reason: reason.as_str().to_string(),
        detail: detail.into(),
    }
}

pub fn registry_error_with_cause(
    reason: AcpRegistryErrorReason,
    detail: impl Into<String>,
    _cause: impl Into<String>,
) -> AcpRegistryError {
    registry_error(reason, detail)
}

fn lock_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl AcpRegistryCatalogService {
    /// `makeAcpRegistryCatalog` (lines 661–1093): builds the service over injected slices.
    pub async fn make(
        options: AcpRegistryCatalogOptions,
        http: HttpGetFn,
        spawn: SpawnFn,
        deps: Arc<MakeCatalogDeps>,
    ) -> Self {
        let registry_directory = join_path(&[&options.cache_dir, "acp-registry"]);
        let registry_cache_path = join_path(&[&registry_directory, "registry.json"]);
        let installs_directory = options.tools_dir.clone();
        let package_receipts_directory = join_path(&[&registry_directory, "package-installs"]);
        let registry_url = options
            .registry_url
            .clone()
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| ACP_REGISTRY_URL.to_string());
        let platform = deps.platform.clone();

        let agent_install_root: Arc<dyn Fn(&AcpRegistryAgent) -> String + Send + Sync> = {
            let installs = installs_directory.clone();
            Arc::new(move |agent: &AcpRegistryAgent| {
                join_path(&[&installs, &agent.id, &encode_uri_component(&agent.version)])
            })
        };
        let package_install_root: Arc<dyn Fn(&AcpRegistryAgent, &str) -> String + Send + Sync> = {
            let agent_install_root = Arc::clone(&agent_install_root);
            Arc::new(move |agent: &AcpRegistryAgent, distribution: &str| {
                join_path(&[
                    &agent_install_root(agent),
                    if distribution == "npx" {
                        "npm"
                    } else {
                        "python"
                    },
                ])
            })
        };
        let package_bin_directory: Arc<dyn Fn(&AcpRegistryAgent, &str) -> String + Send + Sync> = {
            let package_install_root = Arc::clone(&package_install_root);
            let platform = platform.clone();
            Arc::new(move |agent: &AcpRegistryAgent, distribution: &str| {
                if distribution == "npx" && platform == "win32" {
                    package_install_root(agent, distribution)
                } else {
                    join_path(&[&package_install_root(agent, distribution), "bin"])
                }
            })
        };

        let service = Self {
            registry_url,
            registry_directory,
            registry_cache_path,
            installs_directory,
            agent_install_root,
            package_install_root,
            package_bin_directory,
            package_receipts_directory,
            registry_ref: Arc::new(Mutex::new(None)),
            registry_fetched_at_ms: Arc::new(Mutex::new(None)),
            registry_revision: Arc::new(Mutex::new(0)),
            registry_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
            install_permits: Arc::new(Mutex::new(HashMap::new())),
            prepared_binary_reservations: Arc::new(Mutex::new(HashMap::new())),
            deps: Arc::clone(&deps),
            options,
            http,
            spawn,
        };
        service.retire_runtime_temp_leftovers().await;
        service
    }

    async fn retire_runtime_temp_leftovers(&self) {
        let Some(runtime_temp_dir) = self.options.runtime_temp_dir.clone() else {
            return;
        };
        let parent = dirname_of(&runtime_temp_dir).to_string();
        let base_name = basename_of(&runtime_temp_dir);
        let prefix = format!("{base_name}.old-");
        // Move leftovers of a previous server aside so the slow delete cannot race new runs.
        if (self.deps.fs.exists)(&runtime_temp_dir).await {
            let retire = async {
                let retired = (self.deps.fs.make_temp_directory)(parent.clone(), &prefix).await?;
                let destination = join_path(&[&retired, "runtime"]);
                (self.deps.fs.rename)(runtime_temp_dir.clone(), destination).await
            };
            if retire.await.is_err() {
                let _ = (self.deps.fs.remove)(runtime_temp_dir.clone(), true).await;
            }
        }
        let entries = (self.deps.fs.read_directory)(parent.clone())
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.starts_with(&prefix))
            .collect::<Vec<_>>();
        for entry in entries {
            let path = join_path(&[&parent, &entry]);
            if (self.deps.fs.remove)(path.clone(), true).await.is_err() {
                eprintln!("Could not remove leftover ACP agent temp files.");
            }
        }
    }

    /// `resolveExecutable` (lines 687–692): PATH lookup via the injected resolver.
    pub fn resolve_executable(
        &self,
        command: &str,
        environment: &HashMap<String, String>,
    ) -> Option<String> {
        (self.deps.resolve_executable)(command, &self.deps.platform, environment)
    }

    /// `followUpdatedExtension` (lines 694–710).
    pub async fn follow_updated_extension(&self, command: &str) -> String {
        if !command.starts_with('/') && !is_absolute_path(command) {
            return command.to_string();
        }
        if (self.deps.fs.exists)(command).await {
            return command.to_string();
        }
        let Some(location) = (self.deps.extension_location)(command) else {
            return command.to_string();
        };
        let folders = (self.deps.fs.read_directory)(location.extensions_directory.clone())
            .await
            .unwrap_or_default();
        for candidate in (self.deps.updated_extension_binary_candidates)(command, &folders) {
            if (self.deps.fs.exists)(&candidate).await {
                return candidate;
            }
        }
        command.to_string()
    }

    fn is_absolute_command(command: &str) -> bool {
        is_absolute_path(command)
    }

    pub async fn with_install_permit(
        &self,
        agent_id: &str,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, tokio::sync::AcquireError> {
        let semaphore = {
            let mut permits = lock_mutex(&self.install_permits);
            Arc::clone(
                permits
                    .entry(agent_id.to_string())
                    .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1))),
            )
        };
        semaphore.acquire_owned().await
    }

    /// `reservePreparedBinary` (lines 820–829).
    pub fn reserve_prepared_binary(&self, agent_id: &str) {
        let now = (self.deps.now_ms)();
        if let Ok(mut reservations) = self.prepared_binary_reservations.lock() {
            reservations.retain(|_, expires_at| *expires_at > now);
            reservations.insert(agent_id.to_string(), now + PREPARED_BINARY_RESERVATION_MS);
        }
    }

    /// `consumePreparedBinaryReservation` (lines 831–837).
    pub fn consume_prepared_binary_reservation(&self, agent_id: &str) {
        if let Ok(mut reservations) = self.prepared_binary_reservations.lock() {
            reservations.remove(agent_id);
        }
    }

    /// `hasPreparedBinaryReservation` (lines 839–853).
    pub fn has_prepared_binary_reservation(&self, agent_id: &str) -> bool {
        let now = (self.deps.now_ms)();
        let Ok(mut reservations) = self.prepared_binary_reservations.lock() else {
            return false;
        };
        match reservations.get(agent_id) {
            None => false,
            Some(expires_at) if *expires_at <= now => {
                reservations.remove(agent_id);
                false
            }
            Some(_) => true,
        }
    }

    /// `assertHttpsUrl` (lines 855–864).
    pub fn assert_https_url(&self, value: &str, detail: &str) -> Result<String, AcpRegistryError> {
        https_url(value).map(|_| value.to_string()).map_err(|_| {
            registry_error(
                AcpRegistryErrorReason::RegistryUnavailable,
                detail.to_string(),
            )
        })
    }

    /// `decodeRegistryText` (lines 866–898).
    pub fn decode_registry_text(&self, text: &str) -> Result<AcpRegistryIndex, AcpRegistryError> {
        let decoded = decode_json(text).ok_or_else(|| {
            registry_error(
                AcpRegistryErrorReason::RegistryUnavailable,
                "ACP Registry returned invalid JSON.",
            )
        })?;
        let envelope = decode_registry_index_envelope(&decoded).ok_or_else(|| {
            registry_error(
                AcpRegistryErrorReason::RegistryUnavailable,
                "ACP Registry returned an invalid index.",
            )
        })?;
        let total = envelope.agents.len();
        let agents: Vec<AcpRegistryAgent> = envelope
            .agents
            .iter()
            .filter_map(decode_registry_agent)
            .collect();
        let discarded = total - agents.len();
        if discarded > 0 {
            eprintln!("ignored invalid ACP Registry entries: {discarded}");
        }
        Ok(AcpRegistryIndex {
            version: envelope.version,
            agents,
        })
    }

    async fn read_cached_registry(&self) -> Option<AcpRegistryIndex> {
        let text = (self.deps.fs.read_file_string)(self.registry_cache_path.clone())
            .await
            .ok()?;
        self.decode_registry_text(&text).ok()
    }

    async fn write_registry_cache(&self, text: &str) {
        let temporary_path = format!(
            "{}.{}-{}.tmp",
            self.registry_cache_path,
            self.deps.pid,
            (self.deps.uuid_v4)()
        );
        let _ = (self.deps.fs.make_directory)(self.registry_directory.clone()).await;
        let _ = (self.deps.fs.read_file_string)(temporary_path.clone()).await;
        let write = async {
            // writeFileString equivalent via read_file slice's sibling: use std fs through atomic write.
            ortres_shared::atomic_write::write_file_string_atomically(
                std::path::Path::new(&temporary_path),
                text,
            )
            .map_err(|error| error.to_string())?;
            (self.deps.fs.rename)(temporary_path.clone(), self.registry_cache_path.clone()).await
        };
        let _ = write.await;
        let _ = (self.deps.fs.remove)(temporary_path, false).await;
    }

    /// `fetchRegistry` (lines 919–980).
    pub async fn fetch_registry(&self) -> Result<AcpRegistryIndex, AcpRegistryError> {
        self.assert_https_url(
            &self.registry_url.clone(),
            "ACP Registry index URL must use HTTPS.",
        )?;
        let detail = format!(
            "Could not fetch ACP Registry index from {}.",
            self.registry_url
        );
        let response = match tokio::time::timeout(
            REGISTRY_REQUEST_TIMEOUT,
            (self.http)(self.registry_url.clone()),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(cause)) => {
                return Err(registry_error_with_cause(
                    AcpRegistryErrorReason::RegistryUnavailable,
                    detail,
                    cause,
                ));
            }
            Err(_) => {
                return Err(registry_error(
                    AcpRegistryErrorReason::RegistryUnavailable,
                    "Timed out fetching ACP Registry index.",
                ));
            }
        };
        if !(200..300).contains(&response.status) {
            return Err(registry_error_with_cause(
                AcpRegistryErrorReason::RegistryUnavailable,
                detail,
                format!("HTTP {}", response.status),
            ));
        }
        let read_body = Arc::clone(&response.body);
        let collected = match tokio::time::timeout(REGISTRY_REQUEST_TIMEOUT, read_body()).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(cause)) => {
                return Err(registry_error_with_cause(
                    AcpRegistryErrorReason::RegistryUnavailable,
                    "Could not read ACP Registry response body.",
                    cause,
                ));
            }
            Err(_) => {
                return Err(registry_error(
                    AcpRegistryErrorReason::RegistryUnavailable,
                    "Timed out reading ACP Registry response body.",
                ));
            }
        };
        if collected.len() > MAX_REGISTRY_BYTES {
            return Err(registry_error(
                AcpRegistryErrorReason::RegistryUnavailable,
                format!("ACP Registry index exceeds {MAX_REGISTRY_BYTES} bytes."),
            ));
        }
        let text = match String::from_utf8(collected) {
            Ok(text) => text,
            Err(_) => {
                return Err(registry_error(
                    AcpRegistryErrorReason::RegistryUnavailable,
                    "ACP Registry index is not valid UTF-8.",
                ));
            }
        };
        let registry = self.decode_registry_text(&text)?;
        self.write_registry_cache(&text).await;
        Ok(registry)
    }

    /// `refreshRegistry` (lines 982–1009).
    pub async fn refresh_registry(&self) -> Result<AcpRegistryIndex, AcpRegistryError> {
        let observed_revision = *lock_mutex(&self.registry_revision);
        let _permit = self.registry_semaphore.acquire().await.map_err(|_| {
            registry_error(
                AcpRegistryErrorReason::RegistryUnavailable,
                "ACP Registry returned an invalid index.",
            )
        })?;
        let current_revision = *lock_mutex(&self.registry_revision);
        if let Some(current) = lock_mutex(&self.registry_ref).clone()
            && current_revision != observed_revision
        {
            return Ok(current);
        }
        let outcome = match self.fetch_registry().await {
            Ok(registry) => Ok((registry, true)),
            Err(network_error) => match self.read_cached_registry().await {
                Some(registry) => Ok((registry, false)),
                None => Err(network_error),
            },
        };
        let (registry, fetched) = outcome?;
        *lock_mutex(&self.registry_ref) = Some(registry.clone());
        *lock_mutex(&self.registry_fetched_at_ms) = if fetched {
            Some((self.deps.now_ms)())
        } else {
            None
        };
        *lock_mutex(&self.registry_revision) += 1;
        Ok(registry)
    }

    /// `recentRegistry` (lines 1011–1025).
    pub async fn recent_registry(&self) -> Result<AcpRegistryIndex, AcpRegistryError> {
        let current = lock_mutex(&self.registry_ref).clone();
        let fetched_at_ms = *lock_mutex(&self.registry_fetched_at_ms);
        let now = (self.deps.now_ms)();
        // A clock moved back makes the stamp untrustworthy, so it counts as stale.
        if let (Some(current), Some(fetched)) = (current, fetched_at_ms)
            && now >= fetched
            && now - fetched < REGISTRY_SEARCH_MAX_AGE_MS
        {
            return Ok(current);
        }
        self.refresh_registry().await
    }

    /// `loadRegistry` (lines 1027–1035).
    pub async fn load_registry(&self) -> Result<AcpRegistryIndex, AcpRegistryError> {
        if let Some(current) = lock_mutex(&self.registry_ref).clone() {
            return Ok(current);
        }
        if let Some(cached) = self.read_cached_registry().await {
            *lock_mutex(&self.registry_ref) = Some(cached.clone());
            return Ok(cached);
        }
        self.refresh_registry().await
    }

    /// `runCommand` (lines 1037–1093): collects stdout (bounded), stderr tail, exit code.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_command(
        &self,
        command: &str,
        args: &[String],
        cwd: Option<&str>,
        env: Option<&HashMap<String, String>>,
        timeout: Option<std::time::Duration>,
        truncated_output_reason: Option<AcpRegistryErrorReason>,
        max_stdout_bytes: Option<usize>,
    ) -> Result<String, AcpRegistryError> {
        let effective_env: HashMap<String, String> = env
            .cloned()
            .unwrap_or_else(|| self.deps.host_environment.clone());
        let resolved = self.resolve_executable(command, &effective_env);
        let (resolved_command, resolved_args) = match &resolved {
            Some(resolved) => (resolved.clone(), args.to_vec()),
            None => (command.to_string(), args.to_vec()),
        };
        let timeout_duration = timeout.unwrap_or(DEFAULT_TIMEOUT);
        let run = (self.spawn)(
            resolved_command.clone(),
            resolved_args,
            cwd.map(str::to_string),
            Some(effective_env),
        );
        let output = match tokio::time::timeout(timeout_duration, run).await {
            Ok(Ok(output)) => output,
            Ok(Err(cause)) => {
                return Err(registry_error_with_cause(
                    AcpRegistryErrorReason::InstallFailed,
                    format!("ACP Registry install command '{command}' failed to run."),
                    cause,
                ));
            }
            Err(_) => {
                return Err(registry_error_with_cause(
                    AcpRegistryErrorReason::InstallFailed,
                    format!("ACP Registry install command '{command}' timed out."),
                    "timed out",
                ));
            }
        };
        if output.exit_code != 0 {
            let stderr_tail = tail_chars(&output.stderr, MAX_COMMAND_ERROR_TAIL_CHARS);
            return Err(registry_error(
                AcpRegistryErrorReason::InstallFailed,
                format!(
                    "ACP Registry install command '{command}' exited with code {}: {}",
                    output.exit_code,
                    stderr_tail.trim()
                ),
            ));
        }
        let max_bytes = max_stdout_bytes.unwrap_or(MAX_COMMAND_OUTPUT_BYTES);
        if output.stdout.len() > max_bytes {
            return Err(registry_error(
                truncated_output_reason.unwrap_or(AcpRegistryErrorReason::ArchiveInvalid),
                format!(
                    "ACP Registry install command '{command}' produced more output than expected."
                ),
            ));
        }
        Ok(output.stdout)
    }
}

pub const PREPARED_BINARY_RESERVATION_MS: i64 = 30_000;

fn tail_chars(value: &str, max_chars: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= max_chars {
        value.to_string()
    } else {
        chars[chars.len() - max_chars..].iter().collect()
    }
}

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && (path.as_bytes()[2] == b'\\' || path.as_bytes()[2] == b'/'))
        || path.starts_with("\\\\")
}

fn dirname_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(at) => &path[..at],
        None => ".",
    }
}

fn basename_of(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn join_path(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts {
        if path.is_empty() {
            path.push_str(part);
        } else {
            path.push('/');
            path.push_str(part.trim_start_matches('/'));
        }
    }
    path
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: validateArchiveEntries / archiveKind / searchRank branches (part-3 slice)
    #[test]
    fn archive_validation_accepts_safe_entries_only() {
        assert!(validate_archive_entries("./\nbin/codex\nlib/tool"));
        assert!(validate_archive_entries(""));
        assert!(!validate_archive_entries("../escape"));
        assert!(!validate_archive_entries("/abs/path"));
        assert!(!validate_archive_entries("a/../b"));
        assert!(!validate_archive_entries("C:\\bin\\codex"));
    }

    #[test]
    fn archive_kinds_follow_the_url_suffix() {
        assert_eq!(archive_kind("https://x.test/a.tar.gz"), ArchiveKind::TarGz);
        assert_eq!(
            archive_kind("https://x.test/a.TGZ?dl=1"),
            ArchiveKind::TarGz
        );
        assert_eq!(
            archive_kind("https://x.test/a.tar.bz2"),
            ArchiveKind::TarBz2
        );
        assert_eq!(archive_kind("https://x.test/a.tbz2"), ArchiveKind::TarBz2);
        assert_eq!(archive_kind("https://x.test/a.zip"), ArchiveKind::Zip);
        assert_eq!(archive_kind("https://x.test/a.bin"), ArchiveKind::Raw);
        assert_eq!(archive_file_name(ArchiveKind::TarGz), "agent.tar.gz");
        assert_eq!(archive_file_name(ArchiveKind::TarBz2), "agent.tar.bz2");
        assert_eq!(archive_file_name(ArchiveKind::Zip), "agent.zip");
        assert_eq!(archive_file_name(ArchiveKind::Raw), "agent.bin");
        assert_eq!(compare_text("a", "b"), -1);
        assert_eq!(compare_text("b", "a"), 1);
        assert_eq!(compare_text("a", "a"), 0);
    }

    fn rank_agent(id: &str, name: &str) -> AcpRegistryAgent {
        AcpRegistryAgent {
            id: id.to_string(),
            name: name.to_string(),
            version: "1".to_string(),
            description: "A handy coding agent".to_string(),
            authors: Some(vec!["Acme".to_string()]),
            license: None,
            website: None,
            repository: None,
            icon: None,
            distribution: Default::default(),
        }
    }

    #[test]
    fn search_rank_follows_the_ts_ladder() {
        let agent = rank_agent("codex", "Codex CLI");
        assert_eq!(search_rank(&agent, ""), Some(100));
        assert_eq!(search_rank(&agent, "codex"), Some(0));
        assert_eq!(search_rank(&agent, "cod"), Some(10));
        assert_eq!(search_rank(&agent, "cli"), Some(20));
        assert_eq!(search_rank(&agent, "odex"), Some(30));
        assert_eq!(search_rank(&agent, "acme"), Some(40));
        assert_eq!(search_rank(&agent, "handy"), Some(50));
        assert_eq!(search_rank(&agent, "zzz"), None);
    }

    #[test]
    fn command_path_normalization_matches_part2_rules() {
        assert_eq!(
            normalize_registry_command_path("bin/codex"),
            Some(vec!["bin".to_string(), "codex".to_string()])
        );
        assert_eq!(normalize_registry_command_path("../escape"), None);
        assert_eq!(
            normalize_registry_command_path("bin/codex"),
            normalize_registry_command_path("bin/codex")
        );
    }

    #[tokio::test]
    async fn fetch_registry_decodes_and_caches() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cache_dir = directory.path().join("cache");
        std::fs::create_dir_all(&cache_dir).expect("mkdir");
        let http: HttpGetFn = Arc::new(|url| {
            assert!(url.contains("registry.json"), "{url}");
            Box::pin(async {
                Ok(HttpResponse {
                    status: 200,
                    body: Arc::new(|| {
                        Box::pin(async { Ok(br#"{"version":"1","agents":[]}"#.to_vec()) })
                    }),
                })
            })
        });
        let spawn: SpawnFn = Arc::new(|_, _, _, _| {
            Box::pin(async {
                Ok(CommandOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: 0,
                })
            })
        });
        let deps = Arc::new(MakeCatalogDeps {
            uuid_v4: Arc::new(|| "uuid-1".to_string()),
            pid: 42,
            platform: "linux".to_string(),
            architecture: "x64".to_string(),
            host_environment: HashMap::new(),
            resolve_executable: Arc::new(|command, _, _| Some(command.to_string())),
            extension_location: Arc::new(|_| None),
            updated_extension_binary_candidates: Arc::new(|_, _| Vec::new()),
            now_ms: Arc::new(|| 1_700_000_000_000),
            now_iso: Arc::new(|| "2026-01-01T00:00:00Z".to_string()),
            fs: Arc::new(CatalogFsDeps {
                read_file_string: Arc::new(|path| {
                    Box::pin(
                        async move { std::fs::read_to_string(path).map_err(|e| e.to_string()) },
                    )
                }),
                read_directory: Arc::new(|dir| {
                    Box::pin(async move {
                        std::fs::read_dir(&dir)
                            .map(|entries| {
                                entries
                                    .flatten()
                                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                                    .collect()
                            })
                            .map_err(|e| e.to_string())
                    })
                }),
                exists: Arc::new(|path| {
                    let path = path.to_string();
                    Box::pin(async move { std::path::Path::new(&path).exists() })
                }),
                make_directory: Arc::new(|dir| {
                    Box::pin(async move { std::fs::create_dir_all(dir).map_err(|e| e.to_string()) })
                }),
                rename: Arc::new(|from, to| {
                    Box::pin(async move { std::fs::rename(from, to).map_err(|e| e.to_string()) })
                }),
                remove: Arc::new(|path, recursive| {
                    Box::pin(async move {
                        if recursive {
                            std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path))
                        } else {
                            std::fs::remove_file(&path)
                        }
                        .map_err(|e| e.to_string())
                    })
                }),
                make_temp_directory: Arc::new(|dir, prefix| {
                    let prefix = prefix.to_string();
                    Box::pin(async move {
                        let candidate = format!("{dir}/{prefix}{}", std::process::id());
                        std::fs::create_dir_all(&candidate)
                            .map(|_| candidate)
                            .map_err(|e| e.to_string())
                    })
                }),
                read_link: Arc::new(|path| {
                    let path = path.to_string();
                    Box::pin(async move {
                        std::fs::read_link(&path)
                            .ok()
                            .map(|target| target.to_string_lossy().into_owned())
                    })
                }),
            }),
        });
        let service = AcpRegistryCatalogService::make(
            AcpRegistryCatalogOptions {
                cache_dir: cache_dir.to_string_lossy().into_owned(),
                tools_dir: "/tools".to_string(),
                runtime_temp_dir: None,
                registry_url: Some("https://example.test/registry.json".to_string()),
            },
            http,
            spawn,
            deps,
        )
        .await;
        let registry = service.fetch_registry().await.expect("fetch");
        assert_eq!(registry.version, "1");
        let cached_path = cache_dir.join("acp-registry/registry.json");
        assert!(cached_path.exists(), "cache written");
        let recent = service.recent_registry().await.expect("recent");
        assert_eq!(recent.version, "1");
    }
}
