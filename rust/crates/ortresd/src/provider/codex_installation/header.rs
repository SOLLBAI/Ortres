#![allow(dead_code)]
//! Port of `apps/server/src/provider/CodexInstallation.ts` lines 459–912: resolving the local
//! Codex, and downloading, verifying and activating a managed release.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, UNIX_EPOCH};

use futures::StreamExt;
use ortres_shared::cli_release::cli_archive_tar_command;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::resolve_command_path::resolve_command_paths_for_platform;
use regex::Regex;
use sha2::{Digest, Sha256};

use super::super::runtime_hold::HeldRuntime;
use super::{
    ActiveRelease, CodexExecutable, CodexInstallation, CodexInstallationError, CodexLease,
    CodexReleaseAsset, CodexSource, HttpClientError, InstalledRelease, LocalKind, LocalProbe,
    Offer, ProviderInstallPhase, UPSTREAM_MAX_ARCHIVE_BYTES, decode_local_probe,
    decode_npm_codex_package, decode_version, encode_active, encode_local_probe, encode_record,
    installation_error, lock, wrap_failure,
};

const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROGRESS_INTERVAL_MS: i64 = 250;
const RENAME_RETRIES: usize = 10;
const RENAME_RETRY_DELAY: Duration = Duration::from_millis(100);
const MAX_ARCHIVE_ENTRIES: usize = 10_000;

static CLI_VERSION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^codex-cli ([0-9]+\.[0-9]+\.[0-9]+)$").ok());

/// The last local Codex probed at a path, and what its files looked like then.
#[derive(Clone)]
pub(crate) struct LocalCacheEntry {
    fingerprint: String,
    executable: Option<CodexExecutable>,
}

/// `realPath`. `canonicalize` on Windows adds a `\\?\` prefix that Node does not.
pub(crate) fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(path)?;
    let text = resolved.to_string_lossy();
    Ok(if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        resolved
    })
}

pub(crate) fn is_inside(candidate: &Path, directory: &Path) -> bool {
    candidate != directory && candidate.starts_with(directory)
}

fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn write_private(path: &Path, content: &str) -> std::io::Result<()> {
    create_private(path)?.write_all(content.as_bytes())
}

#[cfg(unix)]
fn inode(info: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    info.ino().to_string()
}

/// std does not expose the file index on Windows; size, time and version still tell a switch.
#[cfg(not(unix))]
fn inode(_: &std::fs::Metadata) -> String {
    "undefined".to_owned()
}

fn modified_ms(info: &std::fs::Metadata) -> Option<u128> {
    let modified = info.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(modified.as_millis())
}

/// `trim().split(/\r?\n/u)`.
fn lines(output: &str) -> Vec<&str> {
    js_trim(output)
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn is_unsafe_entry(entry: &str) -> bool {
    entry.is_empty()
        || entry.contains('\\')
        || entry.starts_with('/')
        || entry
            .strip_suffix('/')
            .unwrap_or(entry)
            .split('/')
            .any(|part| matches!(part, ".." | "." | "") || part.contains(':'))
}

fn install_failure(failure: anyhow::Error) -> CodexInstallationError {
    let detail = match failure.downcast_ref::<HttpClientError>() {
        None => {
            return wrap_failure(
                "install",
                "Could not install Codex. Check disk space and directory access, then try again.",
            )(failure);
        }
        Some(HttpClientError::StatusCode(status)) => {
            format!("The Codex download server returned HTTP {status}. Try again later.")
        }
        Some(HttpClientError::Transport(_)) => {
            "The Codex download was interrupted. Check your internet connection, then retry installation."
                .to_owned()
        }
    };
    CodexInstallationError {
        cause: Some(format!("{failure:#}")),
        ..installation_error("download", detail)
    }
}

impl CodexInstallation {
    /// npm's shim (Windows) or bin symlink (POSIX) stays the same across upgrades; its package does
    /// not.
    fn npm_codex_version(executable_path: &Path, real_executable_path: &Path) -> Option<String> {
        let shim_package = executable_path
            .parent()?
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("package.json");
        // Joined by hand: `bin/..` must not go through a link.
        let linked_package = real_executable_path
            .parent()?
            .parent()?
            .join("package.json");
        [shim_package, linked_package].iter().find_map(|manifest| {
            decode_npm_codex_package(&std::fs::read_to_string(manifest).ok()?).ok()
        })
    }

    pub(crate) async fn resolve_local(&self) -> Option<CodexExecutable> {
        let command = resolve_command_paths_for_platform(
            "codex",
            &self.services.platform,
            &self.services.environment,
            |_| true,
        )
        .into_iter()
        .next()?;
        let executable_path = Path::new(&command);
        // Keep launcher symlinks intact: version-manager shims dispatch by their invoked name.
        let real_executable_path = real_path(executable_path).ok()?;
        let managed =
            real_path(&self.managed_directory).unwrap_or_else(|_| self.managed_directory.clone());
        if is_inside(&real_executable_path, &managed) {
            return None;
        }
        let kind = self.local_kind(&real_executable_path)?;
        // A launcher's own file cannot show a Codex switch, so only a native binary or npm's package
        // persists.
        let npm_version = (kind == LocalKind::Launcher)
            .then(|| Self::npm_codex_version(executable_path, &real_executable_path))
            .flatten();
        let persists = kind == LocalKind::Native || npm_version.is_some();
        let info = std::fs::metadata(executable_path).ok()?;
        let fingerprint = format!(
            "{}:{}:{}:{}:{}",
            real_executable_path.display(),
            info.len(),
            modified_ms(&info).map_or_else(|| "undefined".to_owned(), |ms| ms.to_string()),
            inode(&info),
            npm_version.unwrap_or_default(),
        );
        let cached = lock(&self.local_cache)
            .get(&command)
            .filter(|cached| cached.fingerprint == fingerprint)
            .cloned();
        let executable = match cached {
            Some(cached) => cached.executable,
            None => match self.persisted_probe(&command, &fingerprint) {
                Some(executable) => Some(executable),
                None => self.probe_local(&command, &fingerprint, persists).await,
            },
        };
        lock(&self.local_cache).insert(
            command,
            LocalCacheEntry {
                fingerprint,
                executable: executable.clone(),
            },
        );
        executable.filter(|executable| self.is_supported(&executable.version))
    }

    fn local(executable_path: &str, version: String) -> CodexExecutable {
        CodexExecutable {
            executable_path: executable_path.to_owned(),
            source: CodexSource::Local,
            version,
            managed_version_directory: None,
        }
    }

    /// Only successful probes persist, so a slow or failed one is retried on the next start.
    fn persisted_probe(&self, executable_path: &str, fingerprint: &str) -> Option<CodexExecutable> {
        let text = std::fs::read_to_string(&self.local_probe_path).ok()?;
        let record = decode_local_probe(&text).ok()?;
        (record.executable_path == executable_path && record.fingerprint == fingerprint)
            .then(|| Self::local(executable_path, record.version))
    }

    async fn probe_local(
        &self,
        executable_path: &str,
        fingerprint: &str,
        persists: bool,
    ) -> Option<CodexExecutable> {
        let probe = async {
            let output = self
                .run_command(executable_path, &["--version".to_owned()])
                .await
                .ok()?;
            let version = CLI_VERSION
                .as_ref()?
                .captures(js_trim(&output))?
                .get(1)?
                .as_str()
                .to_owned();
            self.run_command(
                executable_path,
                &["app-server".to_owned(), "--help".to_owned()],
            )
            .await
            .ok()?;
            Some(version)
        };
        let version = tokio::time::timeout(LOCAL_PROBE_TIMEOUT, probe)
            .await
            .ok()
            .flatten()?;
        if persists {
            let record = LocalProbe {
                executable_path: executable_path.to_owned(),
                fingerprint: fingerprint.to_owned(),
                version: version.clone(),
            };
            if let Err(error) = self.persist_probe(&record) {
                tracing::debug!(%error, "Could not save the local Codex probe");
            }
        }
        Some(Self::local(executable_path, version))
    }

    fn persist_probe(&self, record: &LocalProbe) -> anyhow::Result<()> {
        if let Some(directory) = self.local_probe_path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        std::fs::write(&self.local_probe_path, encode_local_probe(record)?)?;
        Ok(())
    }

    pub async fn resolve(&self) -> Result<CodexExecutable, CodexInstallationError> {
        match self.resolve_local().await {
            Some(local) => Ok(local),
            None => self.resolve_managed(),
        }
    }

    /// Resolves Codex and holds it until the lease is dropped.
    pub async fn acquire(&self) -> Result<CodexLease, CodexInstallationError> {
        self.acquire_with(|| self.resolve()).await
    }

    /// Publishes a usable local Codex as the install, and says whether there was one.
    pub(crate) async fn reuse_local(&self) -> bool {
        let Some(local) = self.resolve_local().await else {
            return false;
        };
        self.state.send_modify(|state| {
            state.phase = ProviderInstallPhase::Succeeded;
            state.source = Some(Some(CodexSource::Local));
            state.operation_id = None;
            state.installed_version = Some(local.version);
            state.executable_path = Some(Some(local.executable_path));
            state.downloaded_bytes = 0;
            state.total_bytes = None;
            state.message = None;
        });
        true
    }

    async fn validate_version(
        &self,
        executable: &CodexExecutable,
        version: &str,
    ) -> Result<(), CodexInstallationError> {
        let output = self
            .run_command(&executable.executable_path, &["--version".to_owned()])
            .await
            .map_err(wrap_failure(
                "verify",
                "The downloaded Codex runtime could not start.",
            ))?;
        if js_trim(&output) == format!("codex-cli {version}") {
            Ok(())
        } else {
            Err(installation_error(
                "verify",
                "The downloaded Codex executable has the wrong version.",
            ))
        }
    }

    async fn validate(&self, executable: &CodexExecutable) -> Result<(), CodexInstallationError> {
        let version = &executable.version;
        let check = async {
            match &self.validate {
                Some(validate) => validate(executable.clone(), version.clone()).await,
                None => self.validate_version(executable, version).await,
            }
        };
        tokio::time::timeout(self.timeouts.validation, check)
            .await
            .unwrap_or_else(|_| {
                Err(installation_error(
                    "verify",
                    "Codex runtime verification timed out after 90 seconds. Check this environment's server logs for startup errors, then retry installation.",
                ))
            })
    }

    /// Each update lands in its own directory. Best effort: a busy gate means a session is
    /// resolving, so the next start or update finishes the cleanup.
    pub(crate) fn prune_inactive_releases(&self, held: &HeldRuntime) {
        let Ok(_permit) = self.gate.try_lock() else {
            return;
        };
        let Ok(active) = self.read_record::<ActiveRelease>(&self.active_path) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&self.managed_directory) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == active.version || decode_version(&name).is_err() {
                continue;
            }
            let directory = self.managed_directory.join(&name);
            if lock(&self.leases).contains_key(directory.to_string_lossy().as_ref())
                || !held.may_remove(&directory)
            {
                continue;
            }
            if let Err(error) = std::fs::remove_dir_all(&directory) {
                tracing::debug!(%error, version = name, "Could not prune a Codex release");
            }
        }
    }

    pub(crate) fn publish_offer(&self, offered: Offer) {
        self.state.send_modify(|state| {
            state.version = offered.version;
            state.total_bytes = offered.total_bytes;
        });
    }

    fn publish_managed(&self, executable: CodexExecutable, offered: Offer) {
        self.state.send_modify(|state| {
            state.version = offered.version;
            state.total_bytes = offered.total_bytes;
            state.phase = ProviderInstallPhase::Succeeded;
            state.source = Some(Some(CodexSource::Managed));
            state.installed_version = Some(executable.version);
            state.executable_path = Some(Some(executable.executable_path));
            state.message = None;
        });
    }

    fn publish_phase(&self, phase: ProviderInstallPhase, message: &str) {
        self.state.send_modify(|state| {
            state.phase = phase;
            state.message = Some(message.to_owned());
        });
    }

    fn ensure_eligible(&self, release: &CodexReleaseAsset) -> Result<(), CodexInstallationError> {
        let is_pinned = self
            .asset
            .as_ref()
            .is_some_and(|asset| asset.version == release.version);
        if is_pinned || self.is_supported(&release.version) {
            Ok(())
        } else {
            Err(withdrawn())
        }
    }

    /// Awaits only Node's hold, before anything is written, so a cancelled installation cannot
    /// stop halfway through it.
    async fn activate(&self, release: &CodexReleaseAsset) -> anyhow::Result<()> {
        let held = self.hold().await.ok_or_else(not_held)?;
        let executable = self.completed_release(&release.version)?;
        let temporary = tempfile::Builder::new()
            .prefix(".active-")
            .tempdir_in(&self.managed_directory)?;
        let pointer = temporary.path().join("active.json");
        let active = ActiveRelease {
            version: release.version.clone(),
        };
        write_private(&pointer, &encode_active(&active)?)?;
        self.ensure_eligible(release)?;
        anyhow::ensure!(held.is_held(), not_held());
        std::fs::rename(&pointer, &self.active_path)?;
        self.prune_inactive_releases(&held);
        self.publish_managed(executable, self.offer(Some(&release.version)));
        Ok(())
    }

    pub(crate) async fn install(
        &self,
        release: &CodexReleaseAsset,
    ) -> Result<(), CodexInstallationError> {
        self.install_release(release).await.map_err(install_failure)
    }

    async fn install_release(&self, release: &CodexReleaseAsset) -> anyhow::Result<()> {
        decode_version(&release.version)?;
        std::fs::create_dir_all(&self.managed_directory)?;
        self.state.send_modify(|state| state.can_remove = true);
        let destination = self.managed_directory.join(&release.version);
        if destination.try_exists()? {
            let existing = self.completed_release(&release.version)?;
            let record: InstalledRelease =
                self.read_record(&destination.join(".install-complete.json"))?;
            if record.sha256 != release.sha256 || record.target != release.target {
                return Err(installation_error(
                    "verify",
                    "The existing managed Codex release differs from the official package. Remove it and reinstall.",
                )
                .into());
            }
            self.ensure_eligible(release)?;
            self.validate(&existing).await?;
            return self.activate(release).await;
        }
        let staging = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(&self.managed_directory)?;
        let archive_path = staging.path().join("download.tar.gz");
        let runtime = staging.path().join("runtime");
        std::fs::create_dir(&runtime)?;
        self.download(release, &archive_path).await?;
        self.publish_phase(ProviderInstallPhase::Extracting, "Extracting Codex.");
        self.extract(&archive_path, &runtime).await?;
        self.publish_phase(ProviderInstallPhase::Verifying, "Checking Codex.");
        let executable = self.from_directory(&runtime, &release.version, &release.target)?;
        self.ensure_eligible(release)?;
        self.validate(&executable).await?;
        let record = InstalledRelease {
            version: release.version.clone(),
            target: release.target.clone(),
            sha256: release.sha256.clone(),
        };
        write_private(
            &runtime.join(".install-complete.json"),
            &encode_record(&record)?,
        )?;
        self.rename_runtime(&runtime, &destination).await?;
        self.activate(release).await
    }

    async fn download(
        &self,
        release: &CodexReleaseAsset,
        archive_path: &Path,
    ) -> anyhow::Result<()> {
        let max_archive_bytes = release.archive_bytes.unwrap_or(UPSTREAM_MAX_ARCHIVE_BYTES);
        let mut last_progress_at = (self.services.now)();
        let mut body = (self.services.http)(release.url.clone())
            .await?
            .filter_status_ok()?
            .body;
        let receive = async {
            let mut file = create_private(archive_path)?;
            let mut hash = Sha256::new();
            let mut downloaded_bytes = 0;
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                downloaded_bytes += chunk.len() as u64;
                if downloaded_bytes > max_archive_bytes {
                    return Err(installation_error(
                        "download",
                        "The Codex download exceeded the expected release size.",
                    )
                    .into());
                }
                hash.update(&chunk);
                file.write_all(&chunk)?;
                let now = (self.services.now)();
                if now - last_progress_at >= PROGRESS_INTERVAL_MS
                    || Some(downloaded_bytes) == release.archive_bytes
                {
                    last_progress_at = now;
                    self.state
                        .send_modify(|state| state.downloaded_bytes = downloaded_bytes);
                }
            }
            Ok::<_, anyhow::Error>((downloaded_bytes, hex::encode(hash.finalize())))
        };
        let (downloaded_bytes, sha256) = tokio::time::timeout(self.timeouts.download, receive)
            .await
            .map_err(|cause| CodexInstallationError {
                cause: Some(cause.to_string()),
                ..installation_error(
                    "download",
                    "The Codex download timed out. Retry installation.",
                )
            })??;
        if release
            .archive_bytes
            .is_some_and(|expected| expected != downloaded_bytes)
            || sha256 != release.sha256
        {
            return Err(installation_error(
                "download",
                "The Codex download failed its size or SHA-256 check. Nothing was installed.",
            )
            .into());
        }
        Ok(())
    }

    async fn extract(&self, archive_path: &Path, runtime: &Path) -> anyhow::Result<()> {
        // Bare `tar` on Windows can resolve to Git's MSYS tar, which reads `C:\...` as a remote
        // host.
        let tar = cli_archive_tar_command(&self.services.platform, &self.services.environment);
        let archive = archive_path.to_string_lossy().into_owned();
        let listing = self
            .run_command(&tar, &["-tzf".to_owned(), archive.clone()])
            .await?;
        let details = self
            .run_command(&tar, &["-tvzf".to_owned(), archive.clone()])
            .await?;
        let (entries, types) = (lines(&listing), lines(&details));
        if entries.len() > MAX_ARCHIVE_ENTRIES
            || entries.len() != types.len()
            || types.iter().any(|line| !line.starts_with(['-', 'd']))
            || entries.iter().any(|entry| is_unsafe_entry(entry))
        {
            return Err(installation_error(
                "extract",
                "The Codex archive contains unsafe entries.",
            )
            .into());
        }
        let destination = runtime.to_string_lossy().into_owned();
        self.run_command(
            &tar,
            &["-xzf".to_owned(), archive, "-C".to_owned(), destination],
        )
        .await?;
        Ok(())
    }

    /// Windows Defender or process rundown may retain codex.exe handles briefly after `--version`
    /// exits.
    async fn rename_runtime(&self, runtime: &Path, destination: &Path) -> std::io::Result<()> {
        let retries = if self.services.platform == "win32" {
            RENAME_RETRIES
        } else {
            0
        };
        for _ in 0..retries {
            if std::fs::rename(runtime, destination).is_ok() {
                return Ok(());
            }
            tokio::time::sleep(RENAME_RETRY_DELAY).await;
        }
        std::fs::rename(runtime, destination)
    }

    /// Nothing newer is known, so "reinstall" re-checks the active runtime rather than replacing it
    /// with an older pinned release.
    pub(crate) async fn reverify(&self) -> Result<(), CodexInstallationError> {
        self.reverify_active().await.map_err(wrap_failure(
            "verify",
            "The installed Codex runtime could not start. Remove it and reinstall.",
        ))
    }

    async fn reverify_active(&self) -> anyhow::Result<()> {
        let active: ActiveRelease = self.read_record(&self.active_path)?;
        let executable = self.completed_release(&active.version)?;
        self.validate(&executable).await?;
        let kept = self.kept_install(Some(&executable.version));
        let offered = self.offer(kept);
        if kept.is_none() {
            self.publish_offer(offered);
            return Err(withdrawn().into());
        }
        self.publish_managed(executable, offered);
        Ok(())
    }
}

fn not_held() -> CodexInstallationError {
    installation_error(
        "activate",
        "Could not install Codex. Check disk space and directory access, then try again.",
    )
}

fn withdrawn() -> CodexInstallationError {
    installation_error(
        "verify",
        "This Codex release was withdrawn. Check for updates and try again.",
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn rejects_archive_entries_that_could_leave_the_runtime() {
        for entry in ["bin/", "bin/codex", "codex-package.json", "a b/c"] {
            assert!(!is_unsafe_entry(entry), "{entry}");
        }
        for entry in [
            "", "/", "/bin", "../x", "bin/../x", "./bin", "bin//x", "bin\\x", "C:/x", "x/y:z",
        ] {
            assert!(is_unsafe_entry(entry), "{entry}");
        }
        assert_eq!(lines("a\r\nb\nc\n"), ["a", "b", "c"]);
    }

    #[test]
    fn a_path_is_not_inside_itself_or_a_sibling_with_its_prefix() {
        let managed = Path::new("/tools/codex");
        assert!(is_inside(Path::new("/tools/codex/1.0.0/bin"), managed));
        assert!(!is_inside(managed, managed));
        assert!(!is_inside(Path::new("/tools/codex-other"), managed));
    }
}
