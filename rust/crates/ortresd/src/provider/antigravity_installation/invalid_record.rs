#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityInstallation.ts` lines 455–917: resolving and
//! leasing an executable, starting a runtime to validate it, and pruning old releases.

use super::super::runtime_hold::HeldRuntime;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use ortres_paths::expand_home_path;
use ortres_provider::provider_acp::server_adapter::AcpClientInfo;
use ortres_provider::provider_acp::server_adapter::acp_runtime::AcpRuntimeRef;
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use ortres_provider::server_acp_session_router::AcpError;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::resolve_command_path_on;
use regex::Regex;
use serde_json::Value;

use super::super::acp::antigravity_acp_support::{
    AntigravityAcpRuntimeInput, make_antigravity_acp_runtime,
};
use super::super::codex_installation::{STAGING_STALE_AFTER_MS, lock};
use super::cleanup::TempDirectory;
use super::{
    ActiveRelease, AntigravityExecutable, AntigravityInstallation, AntigravityInstallationError,
    AntigravityLease, AntigravitySource, LARGE_PAGE_KERNEL_MESSAGE, ManagedFileState,
    RECORD_MAX_BYTES, RELEASE_RECORD, decode_installed_release, installation_error,
    is_antigravity_cli, is_release_id, is_symlink, wrap_failure,
};
use crate::antigravity_auth_support::rule_copies_json::{
    AntigravityAcpSpawnOptions, AntigravityProfileServices, PrepareAntigravityProfileInput,
    build_antigravity_acp_spawn_input, prepare_antigravity_profile,
};
use crate::workspace_paths::path_resolve;

static IPV6_ERROR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?-u:\b)(?:AF_INET6|enforce_kernel_ipv6_support)(?-u:\b)").ok());

/// `inspectRelease`'s result: its `_tag` and what belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InspectedRelease {
    Valid(AntigravityExecutable),
    Repairable(AntigravityInstallationError),
}

/// `fs.realPath`. `canonicalize` on Windows adds a `\\?\` prefix that Node does not.
pub(super) fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(path)?;
    let text = resolved.to_string_lossy().into_owned();
    Ok(if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        resolved
    })
}

/// `fs.stat`, with `None` for a missing file.
fn stat(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    match std::fs::metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn external(candidate: &str, source: AntigravitySource) -> AntigravityExecutable {
    AntigravityExecutable {
        executable_path: candidate.to_owned(),
        source,
        version: None,
        managed_version_directory: None,
    }
}

fn is_truthy(value: Option<&Value>) -> bool {
    value.is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)))
}

/// Whether the `initialize` result is the one of this Antigravity release.
fn is_expected_runtime(initialized: &Value, expected_version: &str) -> bool {
    let text = |pointer| initialized.pointer(pointer).and_then(Value::as_str);
    let protocol = initialized.get("protocolVersion").and_then(Value::as_u64);
    text("/agentInfo/name") == Some("Antigravity ACP Server")
        && text("/agentInfo/version") == Some(expected_version)
        && matches!(protocol, Some(1 | 2))
        && initialized.pointer("/agentCapabilities/loadSession") == Some(&Value::Bool(true))
        && is_truthy(initialized.pointer("/agentCapabilities/sessionCapabilities/resume"))
        && is_truthy(initialized.pointer("/agentCapabilities/auth/logout"))
        && initialized
            .get("authMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| {
                methods
                    .iter()
                    .any(|method| method["id"] == "oauth-personal")
            })
}

fn validation_failure(cause: anyhow::Error) -> AntigravityInstallationError {
    let stderr = cause
        .downcast_ref::<AcpError>()
        .filter(|error| error.tag() == "AcpProcessExitedError")
        .and_then(|error| error.details.stderr.as_deref())
        .unwrap_or_default();
    let detail = if IPV6_ERROR
        .as_ref()
        .is_some_and(|error| error.is_match(stderr))
    {
        "Antigravity requires IPv6 socket support. Enable IPv6 in this environment. On WSL, remove ipv6.disable=1 from .wslconfig and run wsl --shutdown."
    } else if stderr.contains("page-size.cc")
        || stderr.contains("Compile-time page size does not match")
    {
        LARGE_PAGE_KERNEL_MESSAGE
    } else {
        "The downloaded Antigravity runtime could not start in this environment."
    };
    wrap_failure("verify", detail)(cause)
}

/// The runtime under validation. Dropping it stops its processes.
struct ValidatedRuntime {
    installation: Arc<AntigravityInstallation>,
    runtime: AcpRuntimeRef,
}

impl Drop for ValidatedRuntime {
    fn drop(&mut self) {
        // Stop PyInstaller's tree before ACP closes pipes; after launcher exit, taskkill cannot
        // reach children holding DLLs open.
        if self.installation.windows() {
            let agents = &self.installation.options.host.validation_agents;
            self.installation.cleanups.defer(agents.stop_trees());
        }
        self.installation.cleanups.defer(self.runtime.dispose());
    }
}

impl AntigravityInstallation {
    /// `inspectRelease`.
    pub(crate) fn inspect_release(&self, release_id: &str) -> anyhow::Result<InspectedRelease> {
        let repairable = |detail: String, cause: Option<String>| {
            Ok(InspectedRelease::Repairable(installation_error(
                "resolve", detail, cause,
            )))
        };
        let incomplete = || {
            repairable(
                "The managed Antigravity runtime is incomplete. Reinstall it.".to_owned(),
                None,
            )
        };
        let invalid_record = |cause| {
            repairable(
                "The managed runtime record is invalid. Reinstall Antigravity.".to_owned(),
                cause,
            )
        };
        if self.has_symlinked_managed_root() {
            return incomplete();
        }
        let directory = self.versions_directory.join(release_id);
        if is_symlink(&directory) || !stat(&directory)?.is_some_and(|info| info.is_dir()) {
            return incomplete();
        }
        let record_path = directory.join(RELEASE_RECORD);
        if is_symlink(&record_path) {
            return incomplete();
        }
        let Some(record_info) = stat(&record_path)? else {
            return incomplete();
        };
        if !record_info.is_file() || record_info.len() > RECORD_MAX_BYTES {
            return invalid_record(None);
        }
        let contents = match std::fs::read(&record_path) {
            Ok(contents) => String::from_utf8_lossy(&contents).into_owned(),
            Err(error) if error.kind() == ErrorKind::NotFound => return incomplete(),
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                return invalid_record(Some(error.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
        let Ok(record) = decode_installed_release(&contents) else {
            return invalid_record(None);
        };
        if record.release_id == release_id && record.executable.name != self.executable_name {
            return repairable(
                format!(
                    "Antigravity {} predates the Antigravity CLI and no longer works with this Ortres release. Update it in Antigravity setup.",
                    record.version
                ),
                None,
            );
        }
        if record.release_id != release_id
            || record.executable.bytes == 0
            || js_trim(&record.version).is_empty()
        {
            return incomplete();
        }
        let executable_path = directory.join(&record.executable.name);
        match self.inspect_managed_file(&executable_path, record.executable.bytes)? {
            ManagedFileState::Incomplete => incomplete(),
            ManagedFileState::Changed => repairable(
                "The managed Antigravity runtime changed on disk. Reinstall it in Antigravity setup."
                    .to_owned(),
                None,
            ),
            ManagedFileState::Ok => Ok(InspectedRelease::Valid(AntigravityExecutable {
                executable_path: executable_path.to_string_lossy().into_owned(),
                source: AntigravitySource::Managed,
                version: Some(record.version),
                managed_version_directory: Some(directory.to_string_lossy().into_owned()),
            })),
        }
    }

    /// `completedRelease`.
    pub(crate) fn completed_release(
        &self,
        release_id: &str,
    ) -> anyhow::Result<AntigravityExecutable> {
        match self.inspect_release(release_id)? {
            InspectedRelease::Valid(executable) => Ok(executable),
            InspectedRelease::Repairable(error) => Err(error.into()),
        }
    }

    /// `isManagedVersionCandidate`, with the release it is in.
    fn managed_version_candidate(&self, executable_path: &Path) -> Option<String> {
        let versions = real_path(&self.versions_directory).ok()?;
        let directory = executable_path.parent()?;
        let release_id = directory.file_name()?.to_str()?;
        (directory.parent()? == versions && is_release_id(release_id))
            .then(|| release_id.to_owned())
    }

    /// `fromExternal`.
    #[allow(clippy::wrong_self_convention)] // `fromExternal` in the TS.
    fn from_external(
        &self,
        candidate: &str,
        source: AntigravitySource,
    ) -> anyhow::Result<Option<AntigravityExecutable>> {
        if !self.executable_file(Path::new(candidate), None) {
            return Ok(None);
        }
        let executable_path = real_path(Path::new(candidate))?;
        if let Some(release_id) = self.managed_version_candidate(&executable_path) {
            let installed = self.completed_release(&release_id)?;
            return Ok(Some(AntigravityExecutable {
                source,
                ..installed
            }));
        }
        // Keep launcher symlinks intact: version-manager shims dispatch by their invoked name.
        // Explicit user binaryPath overrides may point at custom wrapper scripts or versioned
        // names.
        let accepted = source == AntigravitySource::Override
            || is_antigravity_cli(&[candidate, &executable_path.to_string_lossy()]);
        Ok(accepted.then(|| external(candidate, source)))
    }

    /// `findVerifiedExternal`: a verified external CLI outside `versions/`, found without the
    /// managed lock, so a read-only managed parent or an active repair does not block unrelated
    /// external executables.
    fn find_verified_external(
        &self,
        candidates: &[String],
        source: AntigravitySource,
    ) -> Option<AntigravityExecutable> {
        for candidate in candidates {
            if !self.executable_file(Path::new(candidate), None) {
                continue;
            }
            let executable_path = real_path(Path::new(candidate)).ok()?;
            if self.managed_version_candidate(&executable_path).is_some() {
                return None;
            }
            if source == AntigravitySource::Override
                || is_antigravity_cli(&[candidate, &executable_path.to_string_lossy()])
            {
                return Some(external(candidate, source));
            }
        }
        None
    }

    /// `commandPath`.
    fn command_path(&self, command: &str, environment: &HashMap<String, String>) -> Option<String> {
        resolve_command_path_on(&self.services.platform, command, environment)
            .map(|resolved| path_resolve(&[&resolved]))
    }

    /// `commandCandidates`: one per PATH entry, so a candidate that is not the CLI falls through
    /// to later entries.
    fn command_candidates(
        &self,
        command: &str,
        environment: Option<&HashMap<String, String>>,
    ) -> Vec<String> {
        let environment = environment.unwrap_or(&self.services.environment);
        if command.contains(['/', '\\']) {
            return self
                .command_path(command, environment)
                .into_iter()
                .collect();
        }
        let windows = self.windows();
        let path = environment.get("PATH").or_else(|| {
            // A map keeps no order, so the last name by spelling stands in for the last one set.
            environment
                .iter()
                .filter(|(name, _)| windows && name.eq_ignore_ascii_case("PATH"))
                .max_by_key(|(name, _)| name.as_str())
                .map(|(_, value)| value)
        });
        path.map_or("", String::as_str)
            .split(if windows { ';' } else { ':' })
            .filter(|entry| !entry.is_empty())
            .filter_map(|entry| {
                let mut environment = environment.clone();
                environment.insert("PATH".to_owned(), entry.to_owned());
                self.command_path(command, &environment)
            })
            .collect()
    }

    /// `expandHomePath(binaryPath?.trim() ?? "", homeDirectory)`.
    fn override_path(&self, binary_path: Option<&str>) -> Option<String> {
        let path = js_trim(binary_path.unwrap_or_default());
        Some(expand_home_path(path, &self.options.host.home_directory))
            .filter(|path| !path.is_empty())
    }

    /// `resolveUnlocked`.
    pub(crate) fn resolve_unlocked(
        &self,
        binary_path: Option<&str>,
        environment: Option<&HashMap<String, String>>,
    ) -> anyhow::Result<AntigravityExecutable> {
        if let Some(command) = self.override_path(binary_path) {
            for candidate in self.command_candidates(&command, environment) {
                if let Some(selected) =
                    self.from_external(&candidate, AntigravitySource::Override)?
                {
                    return Ok(selected);
                }
            }
            return Err(installation_error(
                "resolve",
                "The custom Antigravity executable is missing or not executable, or it is not the agy CLI.",
                None,
            )
            .into());
        }
        if self.active_path.try_exists()? {
            self.ensure_real_managed_root("resolve")?;
            let active: ActiveRelease = self.read_record(&self.active_path)?;
            let installed = self.completed_release(&active.release_id)?;
            let version = installed.version.as_deref().unwrap_or_default();
            if self.is_withdrawn(version) {
                return Err(installation_error(
                    "resolve",
                    format!(
                        "Antigravity {version} no longer works with this Ortres release. Update it in Antigravity setup."
                    ),
                    None,
                )
                .into());
            }
            return Ok(installed);
        }
        for command in ["agy", "antigravity"] {
            for candidate in self.command_candidates(command, environment) {
                if let Some(selected) = self.from_external(&candidate, AntigravitySource::Path)? {
                    return Ok(selected);
                }
            }
        }
        let detail = if self.supported {
            "Antigravity ACP runtime is not installed. Install it in this environment's provider settings or set a custom ACP executable path. The Antigravity app, IDE, and CLI are separate installations.".to_owned()
        } else {
            format!(
                "Google does not publish an Antigravity runtime for {}-{}. Use a supported environment or a custom executable.",
                self.services.platform, self.services.arch
            )
        };
        Err(installation_error("resolve", detail, None).into())
    }

    /// `resolve`.
    pub async fn resolve(
        &self,
        binary_path: Option<&str>,
        environment: Option<&HashMap<String, String>>,
    ) -> Result<AntigravityExecutable, AntigravityInstallationError> {
        self.resolve_locked(binary_path, environment)
            .await
            .map_err(wrap_failure(
                "resolve",
                "Could not read the Antigravity installation. Reinstall it or set a custom executable path.",
            ))
    }

    async fn resolve_locked(
        &self,
        binary_path: Option<&str>,
        environment: Option<&HashMap<String, String>>,
    ) -> anyhow::Result<AntigravityExecutable> {
        let command = self.override_path(binary_path);
        if let Some(command) = &command {
            let candidates = self.command_candidates(command, environment);
            if let Some(found) =
                self.find_verified_external(&candidates, AntigravitySource::Override)
            {
                return Ok(found);
            }
        }
        if !self.options.host.files.exists(&self.managed_directory)? {
            return self.resolve_unlocked(binary_path, environment);
        }
        let lookup = async { self.resolve_unlocked(binary_path, environment) };
        let resolved = match self.with_managed_lock("resolve", lookup).await {
            Ok(resolved) => resolved,
            Err(error) => Err(error.into()),
        };
        if resolved.is_err() && command.is_none() && !self.active_path.try_exists()? {
            let candidates = self.command_candidates("agy", environment);
            if let Some(found) = self.find_verified_external(&candidates, AntigravitySource::Path) {
                return Ok(found);
            }
        }
        resolved
    }

    /// `acquire`. The lease ends the use of a managed release when it is dropped.
    pub async fn acquire(
        &self,
        binary_path: Option<&str>,
        environment: Option<&HashMap<String, String>>,
    ) -> Result<AntigravityLease, AntigravityInstallationError> {
        let _permit = self.gate.lock().await;
        let executable = self.resolve(binary_path, environment).await?;
        // An external executable has no key: nothing waits for it to end.
        let key = executable
            .managed_version_directory
            .clone()
            .unwrap_or_default();
        if !key.is_empty() {
            *lock(&self.leases).entry(key.clone()).or_insert(0) += 1;
        }
        Ok(AntigravityLease {
            executable,
            leases: Arc::clone(&self.leases),
            key,
        })
    }

    /// `validate(…)` in its own scope, `withValidationTimeout`. What the validation started has
    /// ended when this returns.
    pub(crate) async fn validate_in_time(
        self: &Arc<Self>,
        executable: AntigravityExecutable,
        expected_version: &str,
    ) -> Result<(), AntigravityInstallationError> {
        let expected_version = expected_version.to_owned();
        let check: BoxFuture<'static, _> = match &self.options.validate {
            Some(validate) => validate(executable, expected_version),
            None => Box::pin(Arc::clone(self).validate(executable, expected_version)),
        };
        let checked = tokio::time::timeout(self.options.host.timeouts.validation, check).await;
        self.cleanups.settled().await;
        checked.unwrap_or_else(|_| {
            Err(installation_error(
                "verify",
                "Antigravity runtime verification timed out after 90 seconds. Check this environment's server logs for startup errors, then retry installation.",
                None,
            ))
        })
    }

    /// The `validate` used without `options.validate`.
    async fn validate(
        self: Arc<Self>,
        executable: AntigravityExecutable,
        expected_version: String,
    ) -> Result<(), AntigravityInstallationError> {
        self.start_and_identify(&executable, &expected_version)
            .await
            .map_err(validation_failure)
    }

    async fn start_and_identify(
        self: &Arc<Self>,
        executable: &AntigravityExecutable,
        expected_version: &str,
    ) -> anyhow::Result<()> {
        let host = &self.options.host;
        let directory =
            TempDirectory::make(self, &std::env::temp_dir(), "t3-antigravity-validate-")?;
        let profile_directory = directory.path().to_string_lossy().into_owned();
        let profile = prepare_antigravity_profile(
            PrepareAntigravityProfileInput {
                profile_directory: profile_directory.clone(),
                platform: Some(self.services.platform.clone()),
                base_env: Some(self.services.environment.clone()),
                // A shallow scoped profile cleans up unpacked files within Windows' path limit.
                temp_directory: Some(profile_directory.clone()),
                ..PrepareAntigravityProfileInput::default()
            },
            &AntigravityProfileServices {
                host: host.process.clone(),
                own_browser_helper: host.own_browser_helper,
                home_directory: host.home_directory.clone(),
                run_browser_preflight: Arc::clone(&host.run_browser_preflight),
                ..AntigravityProfileServices::current()
            },
        )
        .await
        .map_err(|error| anyhow::anyhow!("{}", error.detail))?;
        let spawn = build_antigravity_acp_spawn_input(&AntigravityAcpSpawnOptions {
            executable_path: &executable.executable_path,
            profile: &profile,
            cwd: &profile_directory,
            base_env: Some(&self.services.environment),
            auth: None,
            runtime_temp_directory: None,
        });
        let spawn = AcpSpawnInput {
            command: spawn.command,
            args: spawn.args,
            cwd: spawn.cwd,
            env: Some(spawn.env),
            extend_env: Some(spawn.extend_env),
            shell: None,
        };
        // `make_antigravity_acp_runtime` names the client itself.
        let client_info = AcpClientInfo {
            name: String::new(),
            title: None,
            version: String::new(),
        };
        let runtime = make_antigravity_acp_runtime(
            &host.session_runtime,
            AntigravityAcpRuntimeInput {
                options: AcpSessionRuntimeOptions::new(spawn, client_info),
                on_authorization_url: None,
                client_file_reads: false,
                runtime_version: Some(expected_version.to_owned()),
                session_system_prompt_append: None,
                auth_method: None,
            },
        )
        .await?;
        let runtime = ValidatedRuntime {
            installation: Arc::clone(self),
            runtime,
        };
        let initialized = runtime.runtime.initialize().await?;
        if !is_expected_runtime(&initialized, expected_version) {
            return Err(installation_error(
                "verify",
                "The downloaded runtime did not identify as the expected Google Antigravity release.",
                None,
            )
            .into());
        }
        Ok(())
    }

    /// `pruneInactiveReleasesBody`. Each update lands in its own directory. Best effort: a busy
    /// gate means a session is resolving, so the next start or update finishes the cleanup.
    pub(crate) async fn prune_inactive_releases_body(
        &self,
        held: &HeldRuntime,
    ) -> anyhow::Result<()> {
        if self.has_symlinked_managed_root() {
            return Ok(());
        }
        let active: ActiveRelease = self.read_record(&self.active_path)?;
        let entries = std::fs::read_dir(&self.versions_directory)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<String>>>()?;
        for name in entries {
            if name == active.release_id || !is_release_id(&name) {
                continue;
            }
            let directory = self.versions_directory.join(&name);
            if lock(&self.leases).contains_key(directory.to_string_lossy().as_ref())
                || !held.may_remove(&directory)
            {
                continue;
            }
            if let Err(error) = self.remove_release_directory(&directory).await {
                tracing::debug!(%error, "Could not prune an Antigravity release");
            }
        }
        Ok(())
    }

    /// Removes the staging directories that an install cut off by a quit left behind. Only old
    /// ones: another process may be downloading into a new one, which it does without the lock.
    pub(crate) async fn sweep_stale_staging(&self) {
        if self.has_symlinked_managed_root() || !self.versions_directory.is_dir() {
            return;
        }
        let Some(held) = self.hold().await else {
            return;
        };
        let Ok(_permit) = self.gate.try_lock() else {
            return;
        };
        let sweep = self.with_managed_lock("activate", async {
            let now = (self.services.now)();
            for entry in std::fs::read_dir(&self.versions_directory)? {
                let entry = entry?;
                if !is_staging_name(&entry.file_name().to_string_lossy()) {
                    continue;
                }
                // Neither call follows a link.
                let metadata = entry.metadata()?;
                let age = metadata
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|since| i64::try_from(since.as_millis()).ok())
                    .map_or(0, |modified| now - modified);
                let path = entry.path();
                if !metadata.is_dir() || age < STAGING_STALE_AFTER_MS || !held.may_remove(&path) {
                    continue;
                }
                if let Err(error) = self.remove_release_directory(&path).await {
                    tracing::debug!(%error, "Could not remove an old Antigravity download");
                }
            }
            anyhow::Ok(())
        });
        if let Err(error) = sweep.await.unwrap_or_else(|error| Err(error.into())) {
            tracing::debug!(%error, "Could not sweep old Antigravity downloads");
        }
    }

    /// `pruneInactiveReleases`.
    pub(crate) async fn prune_inactive_releases(&self) {
        let Some(held) = self.hold().await else {
            return;
        };
        let Ok(_permit) = self.gate.try_lock() else {
            return;
        };
        if !self.active_path.try_exists().unwrap_or(false) {
            return;
        }
        let pruned = self
            .with_managed_lock("activate", self.prune_inactive_releases_body(&held))
            .await
            .unwrap_or_else(|error| Err(error.into()));
        if let Err(error) = pruned {
            tracing::debug!(%error, "Could not prune Antigravity releases");
        }
    }
}

/// `.install-` and the six characters that `TempDirectory` adds.
fn is_staging_name(name: &str) -> bool {
    name.strip_prefix(".install-").is_some_and(|tail| {
        tail.len() == 6 && tail.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_a_record_whose_size_is_any_number() {
        let release_id = "a".repeat(64);
        let read = |bytes: &str| {
            let record = format!(
                r#"{{"releaseId":"{release_id}","version":"1.5.5","executable":{{"name":"agy","bytes":{bytes}}}}}"#
            );
            decode_installed_release(&record).map(|record| record.executable.bytes)
        };
        assert_eq!(read("20").unwrap(), 20);
        assert_eq!(read("20.0").unwrap(), 20);
        for bytes in ["0", "-1", "1.5", "9007199254740992"] {
            assert_eq!(read(bytes).unwrap(), 0, "{bytes}");
        }
        assert!(read(r#""20""#).is_err());
    }

    fn initialized() -> Value {
        json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "Antigravity ACP Server", "version": "1.5.7" },
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": { "resume": {} },
                "auth": { "logout": {} },
            },
            "authMethods": [{ "id": "gemini-api-key" }, { "id": "oauth-personal" }],
        })
    }

    #[test]
    fn a_runtime_must_name_itself_and_offer_what_ortres_needs() {
        assert!(is_expected_runtime(&initialized(), "1.5.7"));
        assert!(!is_expected_runtime(&initialized(), "1.5.8"));
        for (pointer, value, expected) in [
            ("/protocolVersion", json!(2), true),
            ("/protocolVersion", json!(3), false),
            ("/agentInfo/name", json!("Other"), false),
            ("/agentCapabilities/loadSession", json!(false), false),
            (
                "/agentCapabilities/sessionCapabilities/resume",
                Value::Null,
                false,
            ),
            ("/agentCapabilities/auth/logout", Value::Null, false),
            ("/authMethods", json!([{ "id": "gemini-api-key" }]), false),
        ] {
            let mut changed = initialized();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert_eq!(
                is_expected_runtime(&changed, "1.5.7"),
                expected,
                "{pointer}"
            );
        }
    }

    #[test]
    fn a_crash_is_explained_by_what_the_runtime_printed() {
        let detail = |stderr: &str| {
            let exited = AcpError::process_exited(Some(134), None, None, Some(stderr.to_owned()));
            validation_failure(exited.into()).detail
        };
        for stderr in [
            "socket(AF_INET6) failed",
            "Check failed: enforce_kernel_ipv6_support",
        ] {
            assert!(detail(stderr).starts_with("Antigravity requires IPv6"));
        }
        for stderr in [
            "F1111 page-size.cc:19] Check failed",
            "Compile-time page size does not match runtime page size",
        ] {
            assert_eq!(detail(stderr), LARGE_PAGE_KERNEL_MESSAGE);
        }
        assert_eq!(
            detail("MY_AF_INET6X"),
            "The downloaded Antigravity runtime could not start in this environment."
        );
        let own = installation_error("verify", "Own.", None);
        assert_eq!(validation_failure(own.clone().into()), own);
    }
}
