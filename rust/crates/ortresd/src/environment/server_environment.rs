#![allow(dead_code)]

//! Port of `apps/server/src/environment/ServerEnvironment.ts`: the id this server keeps for
//! life, and the descriptor clients read to learn what it supports.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::cli::invocation::{self, resolve_server_installation};
use crate::cloud::config::read_agent_activity_publishing_active;
use crate::cloud::self_update::resolve_server_self_update_capability;
use crate::cloud::service_launcher_client::{
    ServiceLauncherClientError, ServiceLauncherProcess, resolve_service_launcher_mode,
};
use crate::cloud::service_preflight::database_migration_head;
use crate::mcp_attachment_input::PROVIDER_SEND_TURN_MAX_FILE_BYTES;
use crate::process_runner::ProcessRunner;
use crate::server_environment_label::{
    ResolveServerEnvironmentLabelInput, resolve_server_environment_label,
};
use crate::server_environment_machine::detect_server_environment_machine_kind;
use crate::speech::platform::is_speech_platform_supported;
use crate::turn_diff_repositories::basename;

/// `ORCHESTRATION_PROTOCOL_VERSION` in `packages/contracts/src/environment.ts`.
const ORCHESTRATION_PROTOCOL_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerEnvironmentIdOperation {
    Check,
    Read,
    Write,
    Initialize,
}

impl ServerEnvironmentIdOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Read => "read",
            Self::Write => "write",
            Self::Initialize => "initialize",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEnvironmentIdPersistenceError {
    pub operation: ServerEnvironmentIdOperation,
    pub environment_id_path: PathBuf,
    pub cause: Option<String>,
}

impl fmt::Display for ServerEnvironmentIdPersistenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.environment_id_path.display();
        if self.operation == ServerEnvironmentIdOperation::Initialize {
            return write!(
                formatter,
                "Server environment ID file is missing or empty after initialization at '{path}'."
            );
        }
        write!(
            formatter,
            "Server environment ID {} failed at '{path}'.",
            self.operation.as_str()
        )
    }
}

impl std::error::Error for ServerEnvironmentIdPersistenceError {}

/// What `makeIdentity` fails with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MakeIdentityError {
    Persistence(ServerEnvironmentIdPersistenceError),
    /// `random.uuidV4` failed.
    Random(String),
}

impl From<ServerEnvironmentIdPersistenceError> for MakeIdentityError {
    fn from(error: ServerEnvironmentIdPersistenceError) -> Self {
        Self::Persistence(error)
    }
}

impl fmt::Display for MakeIdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Persistence(error) => error.fmt(formatter),
            Self::Random(cause) => formatter.write_str(cause),
        }
    }
}

impl std::error::Error for MakeIdentityError {}

/// `ServerEnvironmentIdentity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEnvironmentIdentity {
    environment_id: String,
}

impl ServerEnvironmentIdentity {
    pub fn get_environment_id(&self) -> &str {
        &self.environment_id
    }
}

/// What `makeIdentity` reads and creates its id with.
struct IdentityServices<'a> {
    state_dir: &'a Path,
    environment_id_path: &'a Path,
    /// `fileSystem.readFileString`.
    read_file_string: &'a dyn Fn(&Path) -> io::Result<String>,
    /// `random.uuidV4`.
    uuid_v4: &'a dyn Fn() -> Result<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PersistMode {
    Create,
    Recover,
}

impl IdentityServices<'_> {
    fn error(
        &self,
        operation: ServerEnvironmentIdOperation,
        cause: Option<io::Error>,
    ) -> ServerEnvironmentIdPersistenceError {
        ServerEnvironmentIdPersistenceError {
            operation,
            environment_id_path: self.environment_id_path.to_path_buf(),
            cause: cause.map(|cause| cause.to_string()),
        }
    }

    fn read_persisted_environment_id(
        &self,
    ) -> Result<Option<String>, ServerEnvironmentIdPersistenceError> {
        let exists = self
            .environment_id_path
            .try_exists()
            .map_err(|cause| self.error(ServerEnvironmentIdOperation::Check, Some(cause)))?;
        if !exists {
            return Ok(None);
        }
        let raw = (self.read_file_string)(self.environment_id_path)
            .map_err(|cause| self.error(ServerEnvironmentIdOperation::Read, Some(cause)))?;
        let id = js_trim(&raw);
        Ok((!id.is_empty()).then(|| id.to_owned()))
    }

    fn persist_environment_id(&self, value: &str, mode: PersistMode) -> io::Result<()> {
        let destination_path = match mode {
            PersistMode::Create => self.environment_id_path.to_path_buf(),
            PersistMode::Recover => {
                let mut path = self.environment_id_path.as_os_str().to_owned();
                path.push(".recovery");
                PathBuf::from(path)
            }
        };
        // `makeTempFileScoped` is a file in a directory of its own, removed with the scope.
        let temp_dir = tempfile::Builder::new()
            .prefix(".environment-id-")
            .tempdir_in(self.state_dir)?;
        let temp_path = temp_dir.path().join("environment-id");
        std::fs::write(&temp_path, format!("{value}\n"))?;
        // Publish the completed file without replacing an ID created by another process.
        match std::fs::hard_link(&temp_path, &destination_path) {
            Err(cause) if cause.kind() != ErrorKind::AlreadyExists => return Err(cause),
            _ => {}
        }
        if mode == PersistMode::Recover {
            // Keep the recovery ID so delayed initializers also publish the same winner.
            std::fs::remove_file(&temp_path)?;
            std::fs::copy(&destination_path, &temp_path)?;
            std::fs::rename(&temp_path, self.environment_id_path)?;
        }
        Ok(())
    }
}

fn read_file_string(path: &Path) -> io::Result<String> {
    std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn uuid_v4() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string())
}

/// `makeIdentity`: the id in `serverConfig.environmentIdPath`, or a new one that every
/// concurrent initializer agrees on. `serverConfig.stateDir` must exist.
pub fn make_identity(
    state_dir: &Path,
    environment_id_path: &Path,
) -> Result<ServerEnvironmentIdentity, MakeIdentityError> {
    make_identity_with(&IdentityServices {
        state_dir,
        environment_id_path,
        read_file_string: &read_file_string,
        uuid_v4: &uuid_v4,
    })
}

fn make_identity_with(
    services: &IdentityServices<'_>,
) -> Result<ServerEnvironmentIdentity, MakeIdentityError> {
    let persist = |value: &str, mode| {
        services
            .persist_environment_id(value, mode)
            .map_err(|cause| services.error(ServerEnvironmentIdOperation::Write, Some(cause)))
    };
    if let Some(environment_id) = services.read_persisted_environment_id()? {
        return Ok(ServerEnvironmentIdentity { environment_id });
    }
    let generated = (services.uuid_v4)().map_err(MakeIdentityError::Random)?;
    persist(&generated, PersistMode::Create)?;
    let mut winner = services.read_persisted_environment_id()?;
    if winner.is_none() {
        persist(&generated, PersistMode::Recover)?;
        winner = services.read_persisted_environment_id()?;
    }
    let environment_id =
        winner.ok_or_else(|| services.error(ServerEnvironmentIdOperation::Initialize, None))?;
    Ok(ServerEnvironmentIdentity { environment_id })
}

/// The `ServerConfig` fields the descriptor reads.
#[derive(Debug, Clone)]
pub struct ServerEnvironmentConfig {
    pub cwd: String,
    pub mode: String,
    pub db_path: String,
    pub desktop_app_update: bool,
    pub desktop_host_control_fd: Option<i32>,
}

/// The `HostProcess` facts the descriptor reads.
#[derive(Debug, Clone)]
pub struct ServerEnvironmentHost {
    /// `version` is `packageJson.version`.
    pub process: invocation::HostProcess,
    pub architecture: String,
    /// `HostProcess.LinuxLibc`, read on Linux only.
    pub linux_libc: String,
    pub hostname: String,
}

pub struct ServerEnvironmentServices<'a> {
    pub config: &'a ServerEnvironmentConfig,
    pub host: &'a ServerEnvironmentHost,
    pub identity: &'a ServerEnvironmentIdentity,
    pub secrets: Arc<ServerSecretStore>,
    pub launcher: &'a dyn ServiceLauncherProcess,
    pub process_runner: &'a ProcessRunner,
}

/// `ServerEnvironment`.
pub struct ServerEnvironment {
    environment_id: String,
    descriptor: Map<String, Value>,
    secrets: Arc<ServerSecretStore>,
}

impl ServerEnvironment {
    pub fn get_environment_id(&self) -> &str {
        &self.environment_id
    }

    /// The `ExecutionEnvironmentDescriptor`. Publishing opt-in and relay links change at
    /// runtime, so that capability is read from the secret files on every call.
    pub fn get_descriptor(&self) -> Value {
        let mut descriptor = self.descriptor.clone();
        if let Some(Value::Object(capabilities)) = descriptor.get_mut("capabilities") {
            capabilities.insert(
                "agentActivityPublishing".to_owned(),
                Value::Bool(read_agent_activity_publishing_active(&self.secrets)),
            );
        }
        Value::Object(descriptor)
    }
}

fn platform_os(platform: &str) -> &'static str {
    match platform {
        "darwin" => "darwin",
        "linux" => "linux",
        "win32" => "windows",
        _ => "unknown",
    }
}

fn platform_arch(architecture: &str) -> &'static str {
    match architecture {
        "arm64" => "arm64",
        "x64" => "x64",
        _ => "other",
    }
}

/// `make`.
pub async fn make(
    services: ServerEnvironmentServices<'_>,
) -> Result<ServerEnvironment, ServiceLauncherClientError> {
    let ServerEnvironmentServices {
        config,
        host,
        identity,
        secrets,
        launcher,
        process_runner,
    } = services;
    let environment: &HashMap<String, String> = &host.process.environment;
    let platform = host.process.platform.as_str();
    let read_file =
        |path: &str| read_file_string(Path::new(path)).map_err(|error| error.to_string());
    let file_exists = |path: &str| {
        Path::new(path)
            .try_exists()
            .map_err(|error| error.to_string())
    };
    let label = resolve_server_environment_label(
        &ResolveServerEnvironmentLabelInput {
            cwd_base_name: js_trim(&basename(&config.cwd)).to_owned(),
        },
        platform,
        &host.hostname,
        environment,
        &file_exists,
        &read_file,
        process_runner,
    )
    .await;
    let machine =
        detect_server_environment_machine_kind(platform, environment, process_runner, &read_file)
            .await;
    let launcher_managed =
        resolve_service_launcher_mode(launcher, environment, &host.process.version)?;
    let server_self_update =
        resolve_server_self_update_capability(config.mode == "desktop", launcher_managed);
    let server_installation = match server_self_update {
        None => resolve_server_installation(&host.process),
        Some(_) => None,
    };
    // The desktop reports whether it can install updates; requests travel over its control fd.
    let desktop_app_update = server_self_update == Some("desktop-managed")
        && config.desktop_app_update
        && config.desktop_host_control_fd.is_some();
    let boot_service = server_self_update == Some("boot-service");
    let linux_libc = (platform == "linux").then_some(host.linux_libc.as_str());

    let mut descriptor = Map::new();
    let mut put = |key: &str, value: Value| descriptor.insert(key.to_owned(), value);
    put("environmentId", json!(identity.get_environment_id()));
    put("label", json!(label));
    let mut platform_fields = Map::new();
    platform_fields.insert("os".to_owned(), json!(platform_os(platform)));
    platform_fields.insert("arch".to_owned(), json!(platform_arch(&host.architecture)));
    if let Some(machine) = machine {
        platform_fields.insert("machine".to_owned(), Value::String(machine));
    }
    put("platform", Value::Object(platform_fields));
    put("serverVersion", json!(host.process.version));
    put(
        "orchestrationProtocolVersion",
        json!(ORCHESTRATION_PROTOCOL_VERSION),
    );
    if let Some(database_migration) = database_migration_head(&config.db_path) {
        put("databaseMigration", json!(database_migration));
    }

    let mut capabilities = Map::new();
    let mut put_all = |entries: &[(&str, Option<Value>)]| {
        for (key, value) in entries {
            if let Some(value) = value {
                capabilities.insert((*key).to_owned(), value.clone());
            }
        }
    };
    let yes = || Some(Value::Bool(true));
    let when = |condition: bool| condition.then_some(Value::Bool(true));
    put_all(&[
        ("repositoryIdentity", yes()),
        ("connectionProbe", yes()),
        ("attachmentUploads", yes()),
        ("accessTokenRenewal", yes()),
        ("questionAttachments", yes()),
        (
            "fileAttachments",
            Some(json!({ "maxUploadBytes": PROVIDER_SEND_TURN_MAX_FILE_BYTES })),
        ),
        ("pullRequests", yes()),
        ("pullRequestChecks", yes()),
        ("issues", yes()),
        ("linkedThreadRefreshes", yes()),
        ("issueLinkedThreads", yes()),
        ("issueTrackerAccounts", yes()),
        ("sideChats", yes()),
        ("vcsBranchStatus", yes()),
        ("inlineMessageContext", yes()),
        ("requiredWorktreeBootstrap", yes()),
        ("threadSettlement", yes()),
        ("threadAutoSettlement", yes()),
        ("storageCleanup", yes()),
        ("storageCleanupRun", yes()),
        ("databaseStorage", yes()),
        ("secretSourceCheck", yes()),
        ("projectWorktreeCleanup", yes()),
        ("settledWorktreeCleanup", yes()),
        ("worktreesDirectory", yes()),
        ("fastWorktreeCheckout", when(platform == "darwin")),
        ("threadAutoSettlementScope", yes()),
        ("threadRestartContinuation", yes()),
        ("projectSettingsOverrides", yes()),
        ("projectProviderInstanceOverrides", yes()),
        ("threadSnooze", yes()),
        ("threadForceStop", yes()),
        ("environmentThemes", yes()),
        ("usageLimitSources", yes()),
        ("providerWorkspaceSnapshotsOnDemand", yes()),
        ("modelCatalogRefresh", yes()),
        ("usagePriceOverrides", yes()),
        ("usageModelAliases", yes()),
        ("threadPinning", yes()),
        ("threadPinReorder", yes()),
        ("threadActiveReorder", yes()),
        ("threadAutoSettleOptOut", yes()),
        ("threadProjectFromScratch", yes()),
        ("threadTitleRegeneration", yes()),
        ("commandOutputStreaming", yes()),
        ("threadVisitedTracking", yes()),
        ("threadPullRequests", yes()),
        ("threadPullRequestWatch", yes()),
        ("pullRequestStackActions", yes()),
        ("threadPullRequestLinking", yes()),
        ("serverResolvedCommandContext", yes()),
        ("threadStop", yes()),
        ("localServerStop", when(platform != "win32")),
        ("previewTunnelSetting", yes()),
        ("environmentIcon", yes()),
        ("projectCloneTracking", yes()),
        ("projectOrganization", yes()),
        ("ignoredFileListing", yes()),
        ("ignoredFileSearch", yes()),
        ("triage", yes()),
        ("oneTimeSchedules", yes()),
        ("freshContext", yes()),
        ("scheduledTaskThreadModes", yes()),
        ("npmReleaseLookup", yes()),
        (
            "voiceTranscription",
            Some(Value::Bool(is_speech_platform_supported(
                platform,
                &host.architecture,
                linux_libc,
            ))),
        ),
        ("cloudVoiceTranscription", yes()),
        (
            "serverSelfUpdate",
            server_self_update.map(|capability| json!(capability)),
        ),
        (
            "serverInstallation",
            server_installation.map(|installation| json!(installation)),
        ),
        (
            "serverSelfUpdateProgress",
            when(boot_service || desktop_app_update),
        ),
        ("serverUpdateStaging", when(boot_service)),
        ("desktopAppUpdate", when(desktop_app_update)),
        ("desktopAppChannelSwitch", when(desktop_app_update)),
        ("serverBrowser", yes()),
        ("peerLinks", yes()),
        ("mcpModeLimitHeader", yes()),
        ("linkFence", yes()),
        ("linkThreadStream", yes()),
        ("linkClientPairing", yes()),
        ("linkPairingForLink", yes()),
        ("mcpApprovalCodes", yes()),
        ("peerLinkPairingCodes", yes()),
        ("mcpHostedApproval", yes()),
        ("shellThreadFamilies", yes()),
        ("shellOlderSettled", yes()),
    ]);
    descriptor.insert("capabilities".to_owned(), Value::Object(capabilities));

    Ok(ServerEnvironment {
        environment_id: identity.get_environment_id().to_owned(),
        descriptor,
        secrets,
    })
}

#[cfg(test)]
#[path = "server_environment_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
