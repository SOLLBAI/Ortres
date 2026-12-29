//! `installBinary` and `ensureGlobalPackage` in AcpRegistrySupport.ts. Node reads what is written
//! here, so the paths, the lock files and the package receipts are the ones it would write.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use ortres_fs::metadata::strip_verbatim;
use ortres_provider::provider_acp_registry::server_acp_registry_support::package_command_candidates::{
    package_command_candidates, with_preferred_path, without_npm_prefix,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::ResolvedAcpRegistryDistribution;
use ortres_provider::provider_acp_registry::server_acp_registry_support::validate_archive_entries::{
    ArchiveKind, archive_file_name, archive_kind, validate_archive_entries,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::{
    AcpRegistryAgent, AcpRegistryBinaryTarget, AcpRegistryError, AcpRegistryPackageInstallReceipt,
    NpmBin, NpmPackageManifest, compare_text, normalize_registry_command_path, package_manager_for,
    parse_npx_package_spec, parse_uvx_package_spec, resolve_acp_registry_platform_target_candidates,
};
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::cli_release::cli_archive_tar_command;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_shared::shell::resolve_spawn_executable_with_node;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::{mpsc, watch};

use super::OpenArchive;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::ChildProcessSpawner as _;
use crate::vcs_write::Held;

type Environment = HashMap<String, String>;
type Outcome<T> = Result<T, AcpRegistryError>;

/// For the response and again for its body.
const ARCHIVE_REQUEST_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PACKAGE_INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PACKAGE_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ARCHIVE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_ARCHIVE_LISTING_BYTES: usize = 64 * 1024 * 1024;
const MAX_COMMAND_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_ERROR_TAIL_CHARS: usize = 1_000;
const MAX_PACKAGE_MANIFEST_BYTES: u64 = 1024 * 1024;
const INSTALL_LOCK_RETRY_COUNT: usize = 300;
const INSTALL_LOCK_RETRY_DELAY: Duration = Duration::from_millis(100);
const INSTALL_LOCK_STALE: Duration = Duration::from_secs(5 * 60);
const FORCE_KILL_AFTER_MS: u64 = 5_000;
/// Past `FORCE_KILL_AFTER_MS`, so a stopped command no longer writes when its folder is removed.
const ENDED_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Ends an install early: on request, or once the lease is no longer confirmed.
#[derive(Clone)]
pub(crate) struct Stop {
    requested: watch::Receiver<bool>,
    /// `None` for an install under a permit of this process, which cannot lapse.
    held: Option<Arc<Held>>,
}

impl Stop {
    pub(crate) fn new(requested: watch::Receiver<bool>, held: Option<Arc<Held>>) -> Self {
        Self { requested, held }
    }

    pub(super) async fn requested(&self) {
        let mut requested = self.requested.clone();
        let _ = requested.wait_for(|requested| *requested).await;
    }

    pub(super) fn is_stopped(&self) -> bool {
        *self.requested.borrow() || self.held.as_ref().is_some_and(|held| !held.is_held())
    }
}

pub(crate) fn error(reason: &str, detail: impl Into<String>) -> AcpRegistryError {
    AcpRegistryError {
        reason: reason.to_owned(),
        detail: detail.into(),
    }
}

pub(crate) fn install_failed(detail: impl Into<String>) -> AcpRegistryError {
    error("install_failed", detail)
}

/// A step's own error, or one its caller words.
enum Fault {
    Registry(AcpRegistryError),
    Other,
}

impl From<io::Error> for Fault {
    fn from(_: io::Error) -> Self {
        Self::Other
    }
}

impl From<AcpRegistryError> for Fault {
    fn from(error: AcpRegistryError) -> Self {
        Self::Registry(error)
    }
}

impl Fault {
    fn worded(self, detail: impl FnOnce() -> String) -> AcpRegistryError {
        match self {
            Self::Registry(error) => error,
            Self::Other => install_failed(detail()),
        }
    }
}

struct CommandOptions<'a> {
    environment: &'a Environment,
    timeout: Option<Duration>,
    truncated_output_reason: &'static str,
    max_stdout_bytes: usize,
}

struct BinaryPaths {
    platform_target: String,
    install_root: PathBuf,
    command_segments: Vec<String>,
}

impl BinaryPaths {
    fn command_in(&self, root: &Path) -> PathBuf {
        let mut path = root.to_owned();
        path.extend(&self.command_segments);
        path
    }
}

pub(crate) struct Installer {
    pub(crate) platform: String,
    pub(crate) platform_target: Option<&'static str>,
    pub(crate) environment: Environment,
    pub(crate) tools_dir: String,
    pub(crate) receipts_dir: PathBuf,
    pub(crate) open_archive: OpenArchive,
    pub(crate) stop: Stop,
}

/// What an installed agent starts with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Installed {
    pub(crate) command: String,
    /// Of a package, whose command may start others beside it.
    pub(crate) bin_directory: Option<String>,
}

impl From<AcpRegistryPackageInstallReceipt> for Installed {
    fn from(receipt: AcpRegistryPackageInstallReceipt) -> Self {
        Self {
            command: receipt.executable_path,
            bin_directory: Some(receipt.bin_directory),
        }
    }
}

impl Installer {
    pub(crate) async fn install(
        &self,
        agent: &AcpRegistryAgent,
        distribution: &ResolvedAcpRegistryDistribution,
    ) -> Outcome<Installed> {
        match (&distribution.binary_target, &distribution.package_name) {
            (Some(target), _) => {
                let command = self.install_binary(agent, target).await?;
                Ok(Installed {
                    command,
                    bin_directory: None,
                })
            }
            (None, Some(package)) => {
                self.ensure_global_package(agent, distribution.kind, package)
                    .await
            }
            (None, None) => Err(install_failed(format!(
                "Could not install ACP Registry agent {}.",
                agent.id
            ))),
        }
    }

    /// Whether this version of a binary, or an earlier one, is installed. `None` for a command
    /// path that leaves its folder.
    pub(crate) fn has_binary(
        &self,
        agent: &AcpRegistryAgent,
        target: &AcpRegistryBinaryTarget,
    ) -> Option<Outcome<bool>> {
        let paths = self.binary_paths(agent, target)?;
        let executable = paths.command_in(&paths.install_root);
        if !executable.exists() {
            return Some(Ok(self.has_binary_version(&agent.id)));
        }
        let valid = self.assert_executable_in_root(&paths.install_root, &executable, false);
        Some(valid.map(|_| true).map_err(|fault| {
            fault.worded(|| format!("Could not validate cached ACP Registry agent {}.", agent.id))
        }))
    }

    /// `hasInstalledBinaryVersion`.
    fn has_binary_version(&self, agent_id: &str) -> bool {
        let targets = resolve_acp_registry_platform_target_candidates(self.platform_target);
        let versions = fs::read_dir(join(&self.tools_dir, &[agent_id]));
        versions.is_ok_and(|versions| {
            versions.flatten().any(|version| {
                targets
                    .iter()
                    .any(|target| version.path().join(target).exists())
            })
        })
    }

    fn is_windows(&self) -> bool {
        self.platform == "win32"
    }

    /// `agentInstallRoot`.
    fn agent_install_root(&self, agent: &AcpRegistryAgent) -> String {
        join(
            &self.tools_dir,
            &[&agent.id, &encode_uri_component(&agent.version)],
        )
    }

    fn package_install_root(&self, agent: &AcpRegistryAgent, distribution: &str) -> String {
        let folder = if distribution == "npx" {
            "npm"
        } else {
            "python"
        };
        join(&self.agent_install_root(agent), &[folder])
    }

    fn package_bin_directory(&self, agent: &AcpRegistryAgent, distribution: &str) -> String {
        let root = self.package_install_root(agent, distribution);
        if distribution == "npx" && self.is_windows() {
            root
        } else {
            join(&root, &["bin"])
        }
    }

    async fn resolve_executable(
        &self,
        command: String,
        environment: &Environment,
    ) -> Option<String> {
        let (platform, environment) = (self.platform.clone(), environment.clone());
        tokio::task::spawn_blocking(move || {
            resolve_spawn_executable_with_node(&command, &platform, &environment)
        })
        .await
        .ok()
        .flatten()
    }

    async fn run_command(
        &self,
        command: &str,
        args: &[&str],
        options: CommandOptions<'_>,
    ) -> Outcome<String> {
        let not_run = || {
            install_failed(format!(
                "Could not run ACP Registry install command '{command}'."
            ))
        };
        let environment = if cfg!(windows) {
            without_case_variants(options.environment)
        } else {
            options.environment.clone()
        };
        let resolved = tokio::task::spawn_blocking({
            let command = command.to_owned();
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            let options = SpawnCommandOptions {
                env: Some(environment.clone()),
                ..SpawnCommandOptions::default()
            };
            move || resolve_spawn_command(&command, &args, &options)
        })
        .await
        .map_err(|_| not_run())?;
        let child = NodeChildProcessSpawner::default()
            .spawn(
                resolved.command,
                resolved.args,
                None,
                Some(environment),
                false,
                resolved.shell,
                FORCE_KILL_AFTER_MS,
            )
            .await
            .map_err(|_| not_run())?;
        let ran = {
            let output = async {
                tokio::try_join!(
                    collect_output(child.stdout(), options.max_stdout_bytes),
                    collect_error_tail(child.stderr()),
                    child.exit_code(),
                )
            };
            tokio::select! {
                biased;
                () = self.stop.requested() => Err(not_run()),
                () = after(options.timeout) => Err(install_failed(format!(
                    "Timed out running ACP Registry install command '{command}'."
                ))),
                output = output => output.map_err(|_| not_run()),
            }
        };
        let exited = child.exit_code();
        // Ends the command, and what it left running.
        drop(child);
        let _ = tokio::time::timeout(ENDED_COMMAND_TIMEOUT, exited).await;
        let ((stdout, truncated), stderr, exit_code) = ran?;
        if exit_code != 0 {
            return Err(install_failed(format!(
                "ACP Registry install command '{command}' exited with code {exit_code}: {}",
                js_trim(&stderr)
            )));
        }
        // Truncated listings would bypass archive traversal validation.
        if truncated {
            return Err(error(
                options.truncated_output_reason,
                format!(
                    "ACP Registry install command '{command}' produced more output than expected."
                ),
            ));
        }
        Ok(stdout)
    }

    async fn query(
        &self,
        manager: &str,
        args: &[&str],
        environment: &Environment,
    ) -> Outcome<String> {
        self.run_package_manager(manager, args, environment, PACKAGE_QUERY_TIMEOUT)
            .await
    }

    async fn run_package_manager(
        &self,
        manager: &str,
        args: &[&str],
        environment: &Environment,
        timeout: Duration,
    ) -> Outcome<String> {
        self.run_command(
            manager,
            args,
            CommandOptions {
                environment,
                timeout: Some(timeout),
                truncated_output_reason: "install_failed",
                max_stdout_bytes: MAX_COMMAND_OUTPUT_BYTES,
            },
        )
        .await
    }

    async fn install_binary(
        &self,
        agent: &AcpRegistryAgent,
        target: &AcpRegistryBinaryTarget,
    ) -> Outcome<String> {
        let paths = self.binary_paths(agent, target).ok_or_else(|| {
            error(
                "archive_invalid",
                format!(
                    "ACP Registry agent {} declares an unsafe command path '{}'.",
                    agent.id, target.cmd
                ),
            )
        })?;
        let executable = paths.command_in(&paths.install_root);
        if executable.exists() {
            return self
                .assert_executable_in_root(&paths.install_root, &executable, false)
                .map_err(|fault| {
                    fault.worded(|| {
                        format!("Could not validate cached ACP Registry agent {}.", agent.id)
                    })
                });
        }
        let folder = paths.install_root.parent().unwrap_or(&paths.install_root);
        fs::create_dir_all(folder).map_err(|_| {
            install_failed(format!(
                "Could not create ACP Registry cache for {}.",
                agent.id
            ))
        })?;
        let mut lock = paths.install_root.clone().into_os_string();
        lock.push(".lock");
        let lock = self
            .acquire_install_lock(PathBuf::from(lock))
            .await
            .map_err(|fault| {
                fault.worded(|| {
                    format!(
                        "Could not acquire install lock for ACP Registry agent {}.",
                        agent.id
                    )
                })
            })?;
        let installed = self.install_locked(agent, target, &paths, folder).await;
        drop(lock);
        installed.map_err(|fault| {
            fault.worded(|| format!("Could not install ACP Registry agent {}.", agent.id))
        })
    }

    fn binary_paths(
        &self,
        agent: &AcpRegistryAgent,
        target: &AcpRegistryBinaryTarget,
    ) -> Option<BinaryPaths> {
        let command_segments = normalize_registry_command_path(&target.cmd)?;
        let binaries = agent.distribution.binary.as_ref()?;
        let platform_target = resolve_acp_registry_platform_target_candidates(self.platform_target)
            .into_iter()
            .find(|candidate| binaries.contains_key(*candidate))?
            .to_owned();
        let install_root = join(&self.agent_install_root(agent), &[&platform_target]);
        Some(BinaryPaths {
            platform_target,
            install_root: PathBuf::from(install_root),
            command_segments,
        })
    }

    async fn acquire_install_lock(&self, path: PathBuf) -> Result<InstallLock, Fault> {
        for _ in 0..INSTALL_LOCK_RETRY_COUNT {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(InstallLock(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            let age = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok());
            if age.is_some_and(|age| age > INSTALL_LOCK_STALE) {
                gone_is_fine(fs::remove_file(&path))?;
                continue;
            }
            tokio::select! {
                () = self.stop.requested() => return Err(Fault::Other),
                () = tokio::time::sleep(INSTALL_LOCK_RETRY_DELAY) => {}
            }
        }
        Err(install_failed(format!(
            "Timed out waiting for ACP Registry install lock {}.",
            path.display()
        ))
        .into())
    }

    async fn install_locked(
        &self,
        agent: &AcpRegistryAgent,
        target: &AcpRegistryBinaryTarget,
        paths: &BinaryPaths,
        folder: &Path,
    ) -> Result<String, Fault> {
        let executable = paths.command_in(&paths.install_root);
        if executable.exists() {
            return self.assert_executable_in_root(&paths.install_root, &executable, false);
        }
        let temporary = tempfile::Builder::new()
            .prefix(&format!(".{}-install-", agent.id))
            .tempdir_in(folder)?;
        let installed = self
            .unpack_and_place(agent, target, paths, temporary.path())
            .await;
        let _ = tokio::task::spawn_blocking(move || temporary.close()).await;
        installed
    }

    async fn unpack_and_place(
        &self,
        agent: &AcpRegistryAgent,
        target: &AcpRegistryBinaryTarget,
        paths: &BinaryPaths,
        temporary: &Path,
    ) -> Result<String, Fault> {
        let extraction = temporary.join("extracted");
        fs::create_dir_all(&extraction)?;
        let kind = archive_kind(&target.archive);
        let archive = temporary.join(archive_file_name(kind));
        let digest = self.save_archive(agent, target, archive.clone()).await?;
        if target
            .sha256
            .as_ref()
            .is_some_and(|expected| digest != expected.to_lowercase())
        {
            return Err(error(
                "checksum_mismatch",
                format!(
                    "ACP Registry agent {} download did not match its declared SHA-256.",
                    agent.id
                ),
            )
            .into());
        }
        let staged = paths.command_in(&extraction);
        if kind == ArchiveKind::Raw {
            fs::create_dir_all(staged.parent().unwrap_or(&extraction))?;
            fs::rename(&archive, &staged)?;
        } else {
            self.extract(agent, paths, kind, &archive, &extraction)
                .await?;
        }
        if !staged.exists() {
            return Err(error(
                "archive_invalid",
                format!(
                    "ACP Registry archive for {} did not contain '{}'.",
                    agent.id, target.cmd
                ),
            )
            .into());
        }
        self.assert_executable_in_root(&extraction, &staged, true)?;
        if self.stop.is_stopped() {
            return Err(Fault::Other);
        }
        let root = paths.install_root.clone();
        tokio::task::spawn_blocking(move || {
            remove_tree(&root)?;
            fs::rename(&extraction, &root)
        })
        .await
        .map_err(|_| Fault::Other)??;
        self.assert_executable_in_root(
            &paths.install_root,
            &paths.command_in(&paths.install_root),
            false,
        )
    }

    /// Streams the archive to `path` and returns its SHA-256.
    async fn save_archive(
        &self,
        agent: &AcpRegistryAgent,
        target: &AcpRegistryBinaryTarget,
        path: PathBuf,
    ) -> Outcome<String> {
        let download_failed = |detail: String| error("download_failed", detail);
        let AcpRegistryAgent { id, version, .. } = agent;
        let opened = tokio::select! {
            biased;
            () = self.stop.requested() => Ok(Err(())),
            opened = tokio::time::timeout(
                ARCHIVE_REQUEST_TIMEOUT,
                (self.open_archive)(target.archive.clone()),
            ) => opened,
        };
        let mut chunks = opened
            .map_err(|_| {
                download_failed(format!(
                    "Timed out downloading ACP Registry agent {id} {version}."
                ))
            })?
            .map_err(|()| {
                download_failed(format!(
                    "Could not download ACP Registry agent {id} {version}."
                ))
            })?;
        let not_saved =
            || download_failed(format!("Could not save ACP Registry agent {id} {version}."));
        let (sender, mut received) = mpsc::channel::<Vec<u8>>(16);
        let writer = tokio::task::spawn_blocking(move || -> io::Result<String> {
            let mut file = fs::File::create(path)?;
            let mut hash = Sha256::new();
            while let Some(chunk) = received.blocking_recv() {
                hash.update(&chunk);
                file.write_all(&chunk)?;
            }
            Ok(hex::encode(hash.finalize()))
        });
        let read = async move {
            let mut downloaded = 0;
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk.map_err(|()| not_saved())?;
                downloaded += chunk.len();
                if downloaded > MAX_ARCHIVE_BYTES {
                    return Err(error(
                        "archive_invalid",
                        format!(
                            "ACP Registry agent {id} archive exceeds {MAX_ARCHIVE_BYTES} bytes."
                        ),
                    ));
                }
                if sender.send(chunk).await.is_err() {
                    break;
                }
            }
            Ok(())
        };
        let read = tokio::select! {
            biased;
            () = self.stop.requested() => Err(not_saved()),
            read = tokio::time::timeout(ARCHIVE_REQUEST_TIMEOUT, read) => read.unwrap_or_else(|_| {
                Err(download_failed(format!(
                    "Timed out reading ACP Registry agent {id} download."
                )))
            }),
        };
        // Joined in every case: the folder it writes to is removed next.
        let written = writer.await;
        read?;
        match written {
            Ok(Ok(digest)) => Ok(digest),
            _ => Err(not_saved()),
        }
    }

    async fn extract(
        &self,
        agent: &AcpRegistryAgent,
        paths: &BinaryPaths,
        kind: ArchiveKind,
        archive: &Path,
        extraction: &Path,
    ) -> Result<(), Fault> {
        let archive = archive.to_str().ok_or(Fault::Other)?;
        let extraction = extraction.to_str().ok_or(Fault::Other)?;
        let options = |max_stdout_bytes| CommandOptions {
            environment: &self.environment,
            timeout: None,
            truncated_output_reason: "archive_invalid",
            max_stdout_bytes,
        };
        let emulated = self.platform_target == Some("windows-aarch64")
            && paths.platform_target == "windows-x86_64";
        let tar = if emulated && kind == ArchiveKind::Zip {
            cli_archive_tar_command(&self.platform, &self.environment)
        } else {
            "tar".to_owned()
        };
        let unzips = kind == ArchiveKind::Zip && !self.is_windows();
        let (list, extract) = match kind {
            ArchiveKind::TarGz => ("-tzf", "-xzf"),
            ArchiveKind::TarBz2 => ("-tjf", "-xjf"),
            ArchiveKind::Zip | ArchiveKind::Raw => ("-tf", "-xf"),
        };
        let listing = options(MAX_ARCHIVE_LISTING_BYTES);
        let entries = if unzips {
            self.run_command("unzip", &["-Z1", archive], listing).await
        } else {
            self.run_command(&tar, &[list, archive], listing).await
        }?;
        if !validate_archive_entries(&entries) {
            return Err(error(
                "archive_invalid",
                format!(
                    "ACP Registry agent {} archive contains an unsafe path.",
                    agent.id
                ),
            )
            .into());
        }
        let output = options(MAX_COMMAND_OUTPUT_BYTES);
        if unzips {
            self.run_command("unzip", &["-q", archive, "-d", extraction], output)
                .await?;
        } else {
            self.run_command(&tar, &[extract, archive, "-C", extraction], output)
                .await?;
        }
        Ok(())
    }

    /// The real path of the executable.
    fn assert_executable_in_root(
        &self,
        root: &Path,
        executable: &Path,
        make_executable: bool,
    ) -> Result<String, Fault> {
        let invalid = |detail: &str| Err(error("archive_invalid", detail).into());
        let executable = fs::canonicalize(executable)?;
        if !executable.starts_with(fs::canonicalize(root)?) {
            return invalid(
                "ACP Registry archive command resolves outside its installation directory.",
            );
        }
        // chmod follows links, so the mode changes only once the real path is known to be inside.
        if make_executable && !self.is_windows() {
            set_executable(&executable)?;
        }
        let metadata = fs::metadata(&executable)?;
        if !metadata.is_file() || !(self.is_windows() || has_executable_mode(&metadata)) {
            return invalid("ACP Registry archive command is not a regular executable file.");
        }
        let executable = executable.to_str().ok_or(Fault::Other)?;
        Ok(strip_verbatim(executable))
    }

    async fn ensure_global_package(
        &self,
        agent: &AcpRegistryAgent,
        distribution: &str,
        package_spec: &str,
    ) -> Outcome<Installed> {
        let manager_name = package_manager_for(distribution).unwrap_or_default();
        let manager = self
            .resolve_executable(manager_name.to_owned(), &self.environment)
            .await
            .ok_or_else(|| {
                error(
                    "runner_unavailable",
                    format!(
                        "ACP Registry agent {} requires '{manager_name}', but it is not available on this environment's PATH.",
                        agent.id
                    ),
                )
            })?;
        let package = Package {
            agent,
            distribution,
            spec: package_spec,
            manager: &manager,
        };
        let receipt = self.read_package_receipt(&package);
        let recorded = receipt.is_some();
        if let Some(receipt) = receipt
            && distribution == "npx"
        {
            return Ok(receipt.into());
        }
        let package_root = self.package_install_root(agent, distribution);
        fs::create_dir_all(&package_root).map_err(|_| {
            install_failed(format!(
                "Could not create the managed install directory for {}.",
                agent.id
            ))
        })?;
        let environment = if distribution == "npx" {
            let mut environment = without_npm_prefix(&self.environment, &self.platform);
            environment.insert("npm_config_prefix".to_owned(), package_root);
            environment
        } else {
            let mut environment = self.environment.clone();
            let bin_directory = self.package_bin_directory(agent, distribution);
            environment.insert("UV_TOOL_DIR".to_owned(), package_root);
            environment.insert("UV_TOOL_BIN_DIR".to_owned(), bin_directory);
            environment
        };
        if let Some(existing) = self.discover(&package, &environment).await? {
            if !recorded {
                self.write_package_receipt(&existing)?;
            }
            return Ok(existing.into());
        }
        let install_environment = with_preferred_path(
            &environment,
            &manager_bin_directory(&manager),
            &self.platform,
        );
        let install: &[&str] = if distribution == "npx" {
            &["install", "--global", package_spec]
        } else {
            &["tool", "install", "--force", package_spec]
        };
        self.run_package_manager(
            &manager,
            install,
            &install_environment,
            PACKAGE_INSTALL_TIMEOUT,
        )
        .await?;
        let installed = self
            .discover(&package, &environment)
            .await?
            .ok_or_else(|| {
                install_failed(format!(
                    "ACP Registry installed {package_spec}, but could not resolve its global command."
                ))
            })?;
        self.write_package_receipt(&installed)?;
        Ok(installed.into())
    }

    async fn discover(
        &self,
        package: &Package<'_>,
        environment: &Environment,
    ) -> Outcome<Option<AcpRegistryPackageInstallReceipt>> {
        if package.distribution == "npx" {
            self.discover_npm_global_package(package, environment).await
        } else {
            self.discover_uv_global_package(package, environment).await
        }
    }

    async fn discover_npm_global_package(
        &self,
        package: &Package<'_>,
        environment: &Environment,
    ) -> Outcome<Option<AcpRegistryPackageInstallReceipt>> {
        let identity = parse_npx_package_spec(package.spec);
        let manager = package.manager;
        let root = self.query(manager, &["root", "--global"], environment);
        let root = parse_package_manager_path(manager, &root.await?)?;
        let prefix = self.query(manager, &["prefix", "--global"], environment);
        let prefix = parse_package_manager_path(manager, &prefix.await?)?;
        let names: Vec<&str> = identity.name.split('/').collect();
        let package_root = join(&root, &names);
        let Some(manifest) = read_manifest(&package_root, Some(MAX_PACKAGE_MANIFEST_BYTES))
            .filter(|found| found.name == identity.name && found.version == identity.version)
        else {
            return Ok(None);
        };
        let Some(command) = npm_command_name(package.agent, &identity.name, &manifest.bin) else {
            return Ok(None);
        };
        let bin_directory = if self.is_windows() {
            prefix
        } else {
            join(&prefix, &["bin"])
        };
        let executable = self
            .resolve_executable(join(&bin_directory, &[&command]), environment)
            .await;
        Ok(
            executable.map(|executable_path| AcpRegistryPackageInstallReceipt {
                bin_directory,
                executable_path,
                package_root: Some(package_root),
                package_version: Some(manifest.version),
                ..package.receipt()
            }),
        )
    }

    async fn discover_uv_global_package(
        &self,
        package: &Package<'_>,
        environment: &Environment,
    ) -> Outcome<Option<AcpRegistryPackageInstallReceipt>> {
        let identity = parse_uvx_package_spec(package.spec);
        let manager = package.manager;
        let tools = self.query(manager, &["tool", "list"], environment).await?;
        let name = normalized_package_name(&identity.name);
        if !tools.lines().any(|line| {
            installed_tool(line).is_some_and(|(tool, version)| {
                normalized_package_name(tool) == name && version == identity.version
            })
        }) {
            return Ok(None);
        }
        let directory = self.query(manager, &["tool", "dir", "--bin"], environment);
        let bin_directory = parse_package_manager_path(manager, &directory.await?)?;
        let mut managed = environment.clone();
        managed.insert("PATH".to_owned(), bin_directory.clone());
        for candidate in package_command_candidates(package.agent, &identity.name) {
            if let Some(executable_path) = self.resolve_executable(candidate, &managed).await {
                return Ok(Some(AcpRegistryPackageInstallReceipt {
                    bin_directory,
                    executable_path,
                    package_version: Some(identity.version),
                    ..package.receipt()
                }));
            }
        }
        Ok(None)
    }

    /// `packageReceiptPath`.
    fn package_receipt_path(&self, agent_id: &str, distribution: &str, manager: &str) -> PathBuf {
        let digest = hex::encode(Sha256::digest(format!("{distribution}\0{manager}")));
        self.receipts_dir
            .join(format!("{agent_id}-{}.json", &digest[..16]))
    }

    /// `readPackageReceipt`, whose receipt is still good.
    fn read_package_receipt(
        &self,
        package: &Package<'_>,
    ) -> Option<AcpRegistryPackageInstallReceipt> {
        let path =
            self.package_receipt_path(&package.agent.id, package.distribution, package.manager);
        let receipt = AcpRegistryPackageInstallReceipt::decode_json(&read_text(&path)?)?;
        let expected = AcpRegistryPackageInstallReceipt {
            bin_directory: self.package_bin_directory(package.agent, package.distribution),
            executable_path: receipt.executable_path.clone(),
            package_root: receipt.package_root.clone(),
            package_version: receipt.package_version.clone(),
            ..package.receipt()
        };
        let executable = Path::new(&receipt.executable_path);
        if receipt != expected
            || executable.parent() != Some(Path::new(&receipt.bin_directory))
            || !executable.exists()
        {
            return None;
        }
        if package.distribution != "npx" {
            return Some(receipt);
        }
        let identity = parse_npx_package_spec(package.spec);
        let found = read_manifest(receipt.package_root.as_deref()?, None)?;
        let is_same = receipt.package_version.as_ref() == Some(&identity.version)
            && found.name == identity.name
            && found.version == identity.version;
        is_same.then_some(receipt)
    }

    fn write_package_receipt(&self, receipt: &AcpRegistryPackageInstallReceipt) -> Outcome<()> {
        let path = self.package_receipt_path(
            &receipt.agent_id,
            &receipt.distribution,
            &receipt.manager_path,
        );
        let write = || {
            let mut temporary = path.clone().into_os_string();
            temporary.push(format!(".{}.tmp", std::process::id()));
            fs::create_dir_all(&self.receipts_dir)?;
            gone_is_fine(fs::remove_file(&temporary))?;
            fs::write(&temporary, format!("{}\n", receipt.encode_json()))?;
            gone_is_fine(fs::remove_file(&path))?;
            fs::rename(&temporary, &path)
        };
        write().map_err(|_: io::Error| {
            install_failed("Could not record the globally installed ACP Registry command.")
        })
    }
}

struct Package<'a> {
    agent: &'a AcpRegistryAgent,
    distribution: &'a str,
    spec: &'a str,
    manager: &'a str,
}

impl Package<'_> {
    /// The fields known before anything is installed.
    fn receipt(&self) -> AcpRegistryPackageInstallReceipt {
        AcpRegistryPackageInstallReceipt {
            agent_id: self.agent.id.clone(),
            agent_version: self.agent.version.clone(),
            distribution: self.distribution.to_owned(),
            package_spec: self.spec.to_owned(),
            manager_path: self.manager.to_owned(),
            bin_directory: String::new(),
            executable_path: String::new(),
            package_root: None,
            package_version: None,
        }
    }
}

/// Removed on drop, so also when the server ends in the middle of an install.
struct InstallLock(PathBuf);

impl Drop for InstallLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Node's `path.join`.
fn join(root: &str, parts: &[&str]) -> String {
    let separator = if cfg!(windows) { "\\" } else { "/" };
    let joined = std::iter::once(root)
        .chain(parts.iter().copied())
        .collect::<Vec<_>>()
        .join(separator);
    if cfg!(windows) {
        ortres_paths::normalize_win32_path(&joined)
    } else {
        ortres_paths::normalize_posix_path(&joined)
    }
}

/// Of names that differ only in case, Node gives a Windows child the first in sorted order.
pub(super) fn without_case_variants(environment: &Environment) -> Environment {
    let mut names: Vec<&String> = environment.keys().collect();
    names.sort_by(|left, right| compare_text(left, right));
    let mut seen = HashSet::new();
    names
        .into_iter()
        .filter(|name| seen.insert(name.to_uppercase()))
        .filter_map(|name| Some((name.clone(), environment.get(name)?.clone())))
        .collect()
}

async fn after(timeout: Option<Duration>) {
    match timeout {
        Some(timeout) => tokio::time::sleep(timeout).await,
        None => std::future::pending().await,
    }
}

/// The first `max_bytes` as text, and whether there was more.
async fn collect_output(
    mut chunks: BoxStream<'static, Result<Vec<u8>, Value>>,
    max_bytes: usize,
) -> Result<(String, bool), Value> {
    let mut output = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        let kept = chunk.len().min(max_bytes - output.len());
        output.extend_from_slice(&chunk[..kept]);
        truncated |= kept < chunk.len();
    }
    Ok((String::from_utf8_lossy(&output).into_owned(), truncated))
}

async fn collect_error_tail(
    mut chunks: BoxStream<'static, Result<Vec<u8>, Value>>,
) -> Result<String, Value> {
    // No character takes more than four bytes, and the cut may fall inside one more.
    let most = (MAX_COMMAND_ERROR_TAIL_CHARS + 1) * 4;
    let mut tail = Vec::new();
    while let Some(chunk) = chunks.next().await {
        tail.extend_from_slice(&chunk?);
        let extra = tail.len().saturating_sub(most);
        tail.drain(..extra);
    }
    let units: Vec<u16> = String::from_utf8_lossy(&tail).encode_utf16().collect();
    let start = units.len().saturating_sub(MAX_COMMAND_ERROR_TAIL_CHARS);
    Ok(String::from_utf16_lossy(&units[start..]))
}

fn gone_is_fine(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// `fs.rm(path, { recursive, force })`.
fn remove_tree(path: &Path) -> io::Result<()> {
    gone_is_fine(fs::symlink_metadata(path).and_then(|metadata| {
        if metadata.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        }
    }))
}

#[cfg(unix)]
fn set_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn set_executable(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn has_executable_mode(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn has_executable_mode(_: &fs::Metadata) -> bool {
    true
}

fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_manifest(package_root: &str, max_bytes: Option<u64>) -> Option<NpmPackageManifest> {
    let path = PathBuf::from(join(package_root, &["package.json"]));
    let size = fs::metadata(&path).ok()?.len();
    if max_bytes.is_some_and(|max_bytes| size > max_bytes) {
        return None;
    }
    NpmPackageManifest::decode_json(&read_text(&path)?)
}

fn parse_package_manager_path(manager: &str, output: &str) -> Outcome<String> {
    let mut lines = output
        .split('\n')
        .map(js_trim)
        .filter(|line| !line.is_empty());
    match (lines.next(), lines.next()) {
        (Some(line), None) if is_absolute(line) => Ok(line.to_owned()),
        _ => Err(install_failed(format!(
            "ACP Registry package manager '{manager}' returned an invalid global path."
        ))),
    }
}

/// Node's `path.isAbsolute`, to which a Windows path without a drive is absolute too.
fn is_absolute(path: &str) -> bool {
    Path::new(path).is_absolute() || (cfg!(windows) && path.starts_with(['/', '\\']))
}

/// `npmCommandName`.
fn npm_command_name(agent: &AcpRegistryAgent, package_name: &str, bin: &NpmBin) -> Option<String> {
    let base_name = package_name.rsplit('/').next().unwrap_or(package_name);
    let commands = match bin {
        NpmBin::Single(_) => return Some(base_name.to_owned()),
        NpmBin::Map(commands) => commands,
    };
    if commands.len() > 1 {
        for name in [base_name, agent.id.as_str()] {
            if commands.contains_key(name) {
                return Some(name.to_owned());
            }
        }
        if commands.values().collect::<HashSet<_>>().len() > 1 {
            return None;
        }
    }
    commands
        .keys()
        .min_by(|left, right| compare_text(left, right))
        .cloned()
}

/// `/^(\S+) v(\S+)(?:\s|$)/u` on a line of `uv tool list`.
fn installed_tool(line: &str) -> Option<(&str, &str)> {
    let (tool, rest) = line.split_once(char::is_whitespace)?;
    if tool.is_empty() || line.as_bytes().get(tool.len()) != Some(&b' ') {
        return None;
    }
    let version = rest.strip_prefix('v')?.split(char::is_whitespace).next()?;
    (!version.is_empty()).then_some((tool, version))
}

/// `toLowerCase().replace(/[._-]+/gu, "-")`
fn normalized_package_name(name: &str) -> String {
    let mut normalized = String::new();
    for character in name.to_lowercase().chars() {
        if !matches!(character, '.' | '_' | '-') {
            normalized.push(character);
        } else if !normalized.ends_with('-') {
            normalized.push('-');
        }
    }
    normalized
}

/// `managerBinDirectory`.
fn manager_bin_directory(runner: &str) -> String {
    let runner = Path::new(runner);
    let directory = runner.parent().unwrap_or(runner);
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let Ok(linked) = fs::read_link(runner) else {
        return text(directory);
    };
    let target = PathBuf::from(join(&text(&directory.join(linked)), &[]));
    // Wrapper symlinks may identify the toolchain bin directory; npm-cli.js points inside npm
    // instead.
    if target.file_name() == runner.file_name() {
        text(target.parent().unwrap_or(&target))
    } else {
        text(directory)
    }
}
