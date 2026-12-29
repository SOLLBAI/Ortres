#![allow(dead_code, clippy::result_large_err, clippy::large_enum_variant)]

//! Port of `apps/server/src/preview/PreviewBrowser.ts` lines 1–447.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};
use ortres_shared::host_process::{architecture, platform};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, watch};

pub const VERSION: &str = "158.0.8127.88";

struct Archive {
    bytes: u64,
    sha256: &'static str,
}

fn chrome_archive(chrome: &str) -> Option<Archive> {
    match chrome {
        "linux64" => Some(Archive {
            bytes: 132_091_593,
            sha256: "63401333cc587645bfaeea7f0c90958b327d249251e23954a47f30112ca23d5b",
        }),
        "linux-arm64" => Some(Archive {
            bytes: 129_942_265,
            sha256: "9f89b7ef6574e4bbf6ddda9f17f1fab5626e93d6f7d852653232d0d3554df975",
        }),
        "mac-arm64" => Some(Archive {
            bytes: 105_060_087,
            sha256: "69320f6869c4defbbdac8b8fa83aef65dc63975e83bbd06899b75dbea5c464b3",
        }),
        "mac-x64" => Some(Archive {
            bytes: 112_314_759,
            sha256: "dc1ac31965cb2ec7794aed8c66127aceea304ae15353cd56fc4b8bde44091548",
        }),
        "win32" => Some(Archive {
            bytes: 122_509_314,
            sha256: "936ad5e7f530bdd66b7261d0a2ceed76b057d429cf31b770a95fd903a7969856",
        }),
        "win64" => Some(Archive {
            bytes: 127_879_225,
            sha256: "e935ea2d4633495b5e9ab7bc66bcd982806329c0ee9ecbafc1ac9596a3b34cdb",
        }),
        _ => None,
    }
}

fn chrome_platform(platform: &str, arch: &str) -> Option<&'static str> {
    match platform {
        "linux" => match arch {
            "x64" => Some("linux64"),
            "arm64" => Some("linux-arm64"),
            _ => None,
        },
        "darwin" => match arch {
            "arm64" => Some("mac-arm64"),
            "x64" => Some("mac-x64"),
            _ => None,
        },
        "win32" => {
            // There is no Windows arm64 build; Windows on Arm runs the x64 one under emulation.
            match arch {
                "ia32" => Some("win32"),
                "x64" | "arm64" => Some("win64"),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `PreviewBrowserRelease`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewBrowserRelease {
    pub version: String,
    pub platform: String,
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
}

fn preview_browser_release(platform: &str, arch: &str) -> Option<PreviewBrowserRelease> {
    let chrome = chrome_platform(platform, arch)?;
    let archive = chrome_archive(chrome)?;
    Some(PreviewBrowserRelease {
        version: VERSION.to_string(),
        platform: chrome.to_string(),
        url: format!(
            "https://storage.googleapis.com/chrome-for-testing-public/{VERSION}/{chrome}/chrome-headless-shell-{chrome}.zip"
        ),
        bytes: archive.bytes,
        sha256: archive.sha256.to_string(),
    })
}

fn megabytes(bytes: u64) -> u64 {
    (bytes as f64 / 1_000_000.0).round() as u64
}

/// `PreviewBrowserInstallError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewBrowserInstallError {
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl PreviewBrowserInstallError {
    pub fn message(&self) -> String {
        format!(
            "T3 could not install its headless browser: {} Try again.",
            self.detail
        )
    }
}

impl fmt::Display for PreviewBrowserInstallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PreviewBrowserInstallError {}

/// `PreviewBrowserInstallingError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewBrowserInstallingError {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub unpacking: bool,
}

impl PreviewBrowserInstallingError {
    pub fn message(&self) -> String {
        let progress = if self.unpacking {
            "unpacking".to_string()
        } else {
            format!(
                "{} of {} MB downloaded",
                megabytes(self.downloaded_bytes),
                megabytes(self.total_bytes)
            )
        };
        format!("T3 is installing its headless browser ({progress}). Try again in a minute.")
    }
}

impl fmt::Display for PreviewBrowserInstallingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PreviewBrowserInstallingError {}

/// `PreviewBrowserUnsupportedError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewBrowserUnsupportedError {
    pub platform: String,
    pub arch: String,
}

impl PreviewBrowserUnsupportedError {
    pub fn message(&self) -> String {
        format!(
            "T3's headless browser is not available on {}-{}: Chrome for Testing has no headless shell for it.",
            self.platform, self.arch
        )
    }
}

impl fmt::Display for PreviewBrowserUnsupportedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PreviewBrowserUnsupportedError {}

/// `PreviewBrowserInstallError | PreviewBrowserInstallingError | PreviewBrowserUnsupportedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewBrowserError {
    Install(PreviewBrowserInstallError),
    Installing(PreviewBrowserInstallingError),
    Unsupported(PreviewBrowserUnsupportedError),
}

impl PreviewBrowserError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Install(_) => "PreviewBrowserInstallError",
            Self::Installing(_) => "PreviewBrowserInstallingError",
            Self::Unsupported(_) => "PreviewBrowserUnsupportedError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Install(error) => error.message(),
            Self::Installing(error) => error.message(),
            Self::Unsupported(error) => error.message(),
        }
    }
}

impl fmt::Display for PreviewBrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PreviewBrowserError {}

fn is_install_error(error: &PreviewBrowserError) -> bool {
    matches!(error, PreviewBrowserError::Install(_))
}

/// `wrapFailure`.
fn wrap_failure(detail: &str, failure: InstallFailure) -> PreviewBrowserError {
    match failure {
        InstallFailure::Install(error) => PreviewBrowserError::Install(error),
        InstallFailure::Cause(cause) => PreviewBrowserError::Install(PreviewBrowserInstallError {
            detail: detail.to_string(),
            cause: Some(cause),
        }),
    }
}

enum InstallFailure {
    Install(PreviewBrowserInstallError),
    Cause(String),
}

impl From<PreviewBrowserInstallError> for InstallFailure {
    fn from(error: PreviewBrowserInstallError) -> Self {
        Self::Install(error)
    }
}

fn install_failure(detail: &str) -> InstallFailure {
    InstallFailure::Install(PreviewBrowserInstallError {
        detail: detail.to_string(),
        cause: None,
    })
}

/// `PreviewBrowserOptions`.
#[derive(Debug, Clone)]
pub struct PreviewBrowserOptions {
    pub base_dir: PathBuf,
    /// `None` picks the pinned release for the host platform and architecture.
    pub release: Option<PreviewBrowserRelease>,
    /// How long a caller waits on an install in progress. Provider tool calls time out near 60s.
    pub wait: Option<Duration>,
}

type HttpBody = Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send>>;

struct HttpResponse {
    status_ok: bool,
    content_length: Option<String>,
    content_encoding: Option<String>,
    body: HttpBody,
}

trait HttpClient: Send + Sync {
    fn get(&self, url: &str) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send>>;
}

struct ReqwestHttp;

impl HttpClient for ReqwestHttp {
    fn get(&self, url: &str) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send>> {
        let url = url.to_string();
        Box::pin(async move {
            let client = ortres_provider::outbound_client::client();
            let response = client
                .get(&url)
                .send()
                .await
                .map_err(|error| error.to_string())?;
            let status_ok = response.status().is_success();
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string)
            };
            let content_length = header("content-length");
            let content_encoding = header("content-encoding");
            let body = response
                .bytes_stream()
                .map(|chunk| {
                    chunk
                        .map(|bytes| bytes.to_vec())
                        .map_err(|error| error.to_string())
                })
                .boxed();
            Ok(HttpResponse {
                status_ok,
                content_length,
                content_encoding,
                body,
            })
        })
    }
}

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const STAGING_STALE_AFTER_MS: i64 = 60 * 60_000;

#[derive(Debug, Clone)]
struct Progress {
    downloaded_bytes: u64,
    unpacking: bool,
}

#[derive(Clone)]
enum InstallState {
    Idle,
    Installing {
        done: watch::Receiver<Option<Result<String, PreviewBrowserInstallError>>>,
    },
    Installed {
        executable: PathBuf,
    },
    Failed {
        error: PreviewBrowserInstallError,
    },
}

struct ServiceState {
    state: InstallState,
    progress: Progress,
}

#[derive(Clone)]
enum JoinOutcome {
    Installing {
        done: watch::Receiver<Option<Result<String, PreviewBrowserInstallError>>>,
    },
    Installed {
        executable: PathBuf,
    },
    Failed {
        error: PreviewBrowserInstallError,
    },
}

struct PreviewBrowserInner {
    install_root: PathBuf,
    executable_name: String,
    platform: String,
    arch: String,
    release: Option<PreviewBrowserRelease>,
    wait: Duration,
    http: Arc<dyn HttpClient>,
    state: AsyncMutex<ServiceState>,
    progress: Arc<Mutex<Progress>>,
}

/// `PreviewBrowser`.
#[derive(Clone)]
pub struct PreviewBrowser {
    inner: Arc<PreviewBrowserInner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct TempStaging(PathBuf);

impl Drop for TempStaging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn io_cause(error: impl fmt::Display) -> InstallFailure {
    InstallFailure::Cause(error.to_string())
}

fn installed_executable(
    install_root: &Path,
    release: &PreviewBrowserRelease,
    executable_name: &str,
    platform: &str,
) -> Option<PathBuf> {
    let executable = install_root.join(&release.version).join(executable_name);
    let metadata = fs::metadata(&executable).ok()?;
    if !metadata.is_file() {
        return None;
    }
    if platform != "win32" {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
        }
    }
    Some(executable)
}

fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let mut left = left;
    let mut right = right;
    while !left.is_empty() || !right.is_empty() {
        let take_digits = |text: &str| -> (bool, usize) {
            let is_digits = text.starts_with(|character: char| character.is_ascii_digit());
            let end = text
                .find(|character: char| character.is_ascii_digit() != is_digits)
                .unwrap_or(text.len());
            (is_digits, end)
        };
        let (left_digits, left_end) = take_digits(left);
        let (right_digits, right_end) = take_digits(right);
        let left_chunk = &left[..left_end];
        let right_chunk = &right[..right_end];
        let ordering = if left_digits && right_digits {
            let left_trimmed = left_chunk.trim_start_matches('0');
            let right_trimmed = right_chunk.trim_start_matches('0');
            left_trimmed
                .len()
                .cmp(&right_trimmed.len())
                .then_with(|| left_trimmed.cmp(right_trimmed))
                .then_with(|| left_chunk.len().cmp(&right_chunk.len()))
        } else {
            left_chunk.cmp(right_chunk)
        };
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
        left = &left[left_end..];
        right = &right[right_end..];
    }
    std::cmp::Ordering::Equal
}

/// Whether an entry stays in the folder it is unpacked to. On Windows also a backslash separates,
/// and a colon names a drive or a stream.
fn stays_inside(relative: &str, windows: bool) -> bool {
    !(windows && relative.contains(['\\', ':']))
        && Path::new(relative)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

fn unpack(
    archive_path: &Path,
    destination: &Path,
    root: &str,
    executable_name: &str,
    windows: bool,
) -> Result<(), InstallFailure> {
    let mut archive =
        crate::zip_archive::open_zip_archive(&archive_path.to_string_lossy(), |detail, cause| {
            PreviewBrowserInstallError {
                detail: detail.to_string(),
                cause,
            }
        })
        .map_err(InstallFailure::Install)?;
    let unsafe_entry = || install_failure("The archive contains an unexpected or unsafe entry.");
    fs::create_dir_all(destination).map_err(io_cause)?;
    let mut found_executable = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(io_cause)?;
        let name = entry.name().to_string();
        let unix_mode = entry.unix_mode().unwrap_or(0);
        let unix_type = unix_mode & 0o170000;
        let is_directory = name.ends_with('/');
        let expected_type = if is_directory { 0o040000 } else { 0o100000 };
        let relative = name.strip_prefix(root).ok_or_else(unsafe_entry)?;
        if !stays_inside(relative, windows)
            || (unix_type != 0 && unix_type != expected_type)
            || entry.encrypted()
            || !matches!(
                entry.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            )
        {
            return Err(unsafe_entry());
        }
        let target = destination.join(relative);
        if is_directory {
            fs::create_dir_all(&target).map_err(io_cause)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_cause)?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(io_cause)?;
        std::io::copy(&mut entry, &mut file).map_err(io_cause)?;
        // The binary and its shared libraries carry exec bits in the archive.
        #[cfg(unix)]
        if !windows && (unix_mode & 0o777) != 0 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(unix_mode & 0o777))
                .map_err(io_cause)?;
        }
        found_executable |= relative == executable_name;
    }
    if found_executable {
        Ok(())
    } else {
        Err(install_failure(
            "The archive does not contain chrome-headless-shell.",
        ))
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// `makePreviewBrowser` with the host platform, architecture, and HTTP client.
pub fn make_preview_browser(options: PreviewBrowserOptions) -> PreviewBrowser {
    make_preview_browser_with(options, platform(), architecture(), Arc::new(ReqwestHttp))
}

fn make_preview_browser_with(
    options: PreviewBrowserOptions,
    platform: &str,
    arch: &str,
    http: Arc<dyn HttpClient>,
) -> PreviewBrowser {
    let release = match options.release {
        Some(release) => Some(release),
        None => preview_browser_release(platform, arch),
    };
    let directory = release
        .as_ref()
        .map(|release| release.platform.clone())
        .unwrap_or_else(|| format!("{platform}-{arch}"));
    let install_root = options
        .base_dir
        .join("tools")
        .join("chrome-headless-shell")
        .join(directory);
    let executable_name = if platform == "win32" {
        "chrome-headless-shell.exe".to_string()
    } else {
        "chrome-headless-shell".to_string()
    };
    PreviewBrowser {
        inner: Arc::new(PreviewBrowserInner {
            install_root,
            executable_name,
            platform: platform.to_string(),
            arch: arch.to_string(),
            release,
            wait: options.wait.unwrap_or(Duration::from_secs(45)),
            http,
            state: AsyncMutex::new(ServiceState {
                state: InstallState::Idle,
                progress: Progress {
                    downloaded_bytes: 0,
                    unpacking: false,
                },
            }),
            progress: Arc::new(Mutex::new(Progress {
                downloaded_bytes: 0,
                unpacking: false,
            })),
        }),
    }
}

impl PreviewBrowser {
    /// The installed executable, without starting an installation.
    pub async fn installed(&self) -> Option<String> {
        let release = self.inner.release.as_ref()?;
        installed_executable(
            &self.inner.install_root,
            release,
            &self.inner.executable_name,
            &self.inner.platform,
        )
        .map(|path| path.to_string_lossy().into_owned())
    }

    async fn join(&self, release: &PreviewBrowserRelease) -> JoinOutcome {
        let mut service = self.inner.state.lock().await;
        match &service.state {
            // An install that is gone without an answer panicked; a new one starts below.
            InstallState::Installing { done } if done.has_changed().is_ok() => {
                return JoinOutcome::Installing { done: done.clone() };
            }
            InstallState::Installing { .. } => {}
            InstallState::Failed { error } => {
                let error = error.clone();
                service.state = InstallState::Idle;
                return JoinOutcome::Failed { error };
            }
            InstallState::Idle | InstallState::Installed { .. } => {}
        }
        if let Some(executable) = installed_executable(
            &self.inner.install_root,
            release,
            &self.inner.executable_name,
            &self.inner.platform,
        ) {
            service.state = InstallState::Installed {
                executable: executable.clone(),
            };
            return JoinOutcome::Installed { executable };
        }
        let (sender, receiver) =
            watch::channel::<Option<Result<String, PreviewBrowserInstallError>>>(None);
        service.state = InstallState::Installing {
            done: receiver.clone(),
        };
        *lock(&self.inner.progress) = Progress {
            downloaded_bytes: 0,
            unpacking: false,
        };
        drop(service);
        let browser = self.clone();
        let release = release.clone();
        tokio::spawn(async move {
            let result = browser.install(&release).await;
            let mut service = browser.inner.state.lock().await;
            match &result {
                Ok(executable) => {
                    service.state = InstallState::Installed {
                        executable: PathBuf::from(executable),
                    };
                }
                Err(PreviewBrowserError::Install(error)) => {
                    service.state = InstallState::Failed {
                        error: error.clone(),
                    };
                }
                Err(_) => {}
            }
            let _ = sender.send(Some(result.map_err(|error| match error {
                PreviewBrowserError::Install(error) => error,
                other => PreviewBrowserInstallError {
                    detail: other.message(),
                    cause: None,
                },
            })));
        });
        JoinOutcome::Installing { done: receiver }
    }

    async fn clear_failure(&self, error: &PreviewBrowserInstallError) {
        let mut service = self.inner.state.lock().await;
        if let InstallState::Failed { error: current } = &service.state
            && current == error
        {
            service.state = InstallState::Idle;
        }
    }

    /// Starts installation on first call; returns progress after a bounded wait while installation continues.
    pub async fn executable(&self) -> Result<String, PreviewBrowserError> {
        let Some(release) = self.inner.release.clone() else {
            return Err(PreviewBrowserError::Unsupported(
                PreviewBrowserUnsupportedError {
                    platform: self.inner.platform.clone(),
                    arch: self.inner.arch.clone(),
                },
            ));
        };
        match self.join(&release).await {
            JoinOutcome::Installed { executable } => Ok(executable.to_string_lossy().into_owned()),
            JoinOutcome::Failed { error } => Err(PreviewBrowserError::Install(error)),
            JoinOutcome::Installing { mut done } => {
                let waited = tokio::time::timeout(self.inner.wait, async move {
                    loop {
                        if let Some(result) = done.borrow().clone() {
                            return result;
                        }
                        if done.changed().await.is_err() {
                            return Err(PreviewBrowserInstallError {
                                detail: "The install stopped.".to_string(),
                                cause: None,
                            });
                        }
                    }
                })
                .await;
                match waited {
                    Ok(Ok(executable)) => Ok(executable),
                    Ok(Err(error)) => {
                        self.clear_failure(&error).await;
                        Err(PreviewBrowserError::Install(error))
                    }
                    Err(_) => {
                        let progress = lock(&self.inner.progress).clone();
                        Err(PreviewBrowserError::Installing(
                            PreviewBrowserInstallingError {
                                downloaded_bytes: progress.downloaded_bytes,
                                total_bytes: release.bytes,
                                unpacking: progress.unpacking,
                            },
                        ))
                    }
                }
            }
        }
    }

    async fn download(
        &self,
        release: &PreviewBrowserRelease,
        archive_path: &Path,
    ) -> Result<(), PreviewBrowserError> {
        let network_detail =
            "The download from storage.googleapis.com failed. Check this machine's network access.";
        let attempt = async {
            let response = self
                .inner
                .http
                .get(&release.url)
                .await
                .map_err(InstallFailure::Cause)?;
            if !response.status_ok {
                return Err(InstallFailure::Cause("unexpected status".to_string()));
            }
            let content_encoding = response
                .content_encoding
                .as_deref()
                .map(|encoding| encoding.trim().to_lowercase());
            if (content_encoding.is_none() || content_encoding.as_deref() == Some("identity"))
                && let Some(content_length) = response.content_length.as_deref()
                && content_length.parse::<u64>().ok() != Some(release.bytes)
            {
                return Err(install_failure(
                    "The download size did not match the pinned release.",
                ));
            }
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(archive_path).map_err(io_cause)?;
            let mut hasher = Sha256::new();
            let mut downloaded_bytes = 0u64;
            let mut body = response.body;
            while let Some(chunk) = body.next().await {
                let chunk = chunk.map_err(InstallFailure::Cause)?;
                {
                    let mut progress = lock(&self.inner.progress);
                    progress.downloaded_bytes += chunk.len() as u64;
                }
                let downloaded = lock(&self.inner.progress).downloaded_bytes;
                if downloaded > release.bytes {
                    return Err(install_failure(
                        "The download was larger than the pinned release.",
                    ));
                }
                hasher.update(&chunk);
                downloaded_bytes += chunk.len() as u64;
                file.write_all(&chunk).map_err(io_cause)?;
            }
            let digest = hex::encode(hasher.finalize());
            if downloaded_bytes != release.bytes || digest != release.sha256 {
                return Err(install_failure(
                    "The download failed its size or SHA-256 check. Nothing was installed.",
                ));
            }
            Ok(())
        };
        match tokio::time::timeout(DOWNLOAD_TIMEOUT, attempt).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(failure)) => Err(wrap_failure(network_detail, failure)),
            Err(_) => Err(wrap_failure(
                network_detail,
                InstallFailure::Cause("timeout".to_string()),
            )),
        }
    }

    /// Off the runtime's thread: the browser is some 250 MB.
    async fn extract(
        &self,
        release: &PreviewBrowserRelease,
        archive_path: &Path,
        destination: &Path,
    ) -> Result<(), PreviewBrowserError> {
        let browser = Arc::clone(&self.inner);
        let root = format!("chrome-headless-shell-{}/", release.platform);
        let (archive, destination) = (archive_path.to_owned(), destination.to_owned());
        let unpacked = tokio::task::spawn_blocking(move || {
            unpack(
                &archive,
                &destination,
                &root,
                &browser.executable_name,
                browser.platform == "win32",
            )
        });
        let unpacked = unpacked.await.unwrap_or_else(|error| Err(io_cause(error)));
        unpacked.map_err(|failure| {
            wrap_failure(
                "Could not unpack the browser. Check free disk space in T3's home directory.",
                failure,
            )
        })
    }

    async fn install(
        &self,
        release: &PreviewBrowserRelease,
    ) -> Result<String, PreviewBrowserError> {
        let save_detail = "Could not save the browser in T3's home directory.";
        let run = async {
            fs::create_dir_all(&self.inner.install_root).map_err(io_cause)?;
            // Staging shares the install root's filesystem so publishing is one rename.
            let staging_path = loop {
                let candidate = self
                    .inner
                    .install_root
                    .join(format!(".install-{}", uuid::Uuid::new_v4()));
                match fs::create_dir(&candidate) {
                    Ok(()) => break candidate,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(io_cause(error)),
                }
            };
            let staging = TempStaging(staging_path);
            let archive_path = staging.0.join("download.zip");
            let unpacked = staging.0.join("browser");
            self.download(release, &archive_path)
                .await
                .map_err(|error| match error {
                    PreviewBrowserError::Install(error) => InstallFailure::Install(error),
                    other => InstallFailure::Cause(other.message()),
                })?;
            lock(&self.inner.progress).unpacking = true;
            self.extract(release, &archive_path, &unpacked)
                .await
                .map_err(|error| match error {
                    PreviewBrowserError::Install(error) => InstallFailure::Install(error),
                    other => InstallFailure::Cause(other.message()),
                })?;
            let destination = self.inner.install_root.join(&release.version);
            let _ = fs::remove_dir_all(&destination);
            fs::rename(&unpacked, &destination).map_err(io_cause)?;
            drop(staging);
            // Shared homes may still use the newest other version or staging directories touched within the last hour.
            let entries: Vec<String> = fs::read_dir(&self.inner.install_root)
                .map_err(io_cause)?
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            let previous = entries
                .iter()
                .filter(|name| *name != &release.version && !name.starts_with('.'))
                .max_by(|left, right| compare_versions(left, right))
                .cloned();
            let now = now_millis();
            for name in entries {
                if name == release.version || Some(&name) == previous.as_ref() {
                    continue;
                }
                let target = self.inner.install_root.join(&name);
                if name.starts_with(".install-") {
                    let modified_at = fs::metadata(&target)
                        .ok()
                        .and_then(|metadata| metadata.modified().ok())
                        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                        .map(|duration| duration.as_millis() as i64)
                        .unwrap_or(now);
                    if now - modified_at < STAGING_STALE_AFTER_MS {
                        continue;
                    }
                }
                let _ = fs::remove_dir_all(&target).or_else(|_| fs::remove_file(&target));
            }
            Ok(self
                .inner
                .install_root
                .join(&release.version)
                .join(&self.inner.executable_name)
                .to_string_lossy()
                .into_owned())
        }
        .await;
        run.map_err(|failure| wrap_failure(save_detail, failure))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
pub(crate) mod tests {
    use std::io::{Cursor, Write};

    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    const ROOT: &str = "chrome-headless-shell-fixture/";
    const FIXTURE_URL: &str = "https://storage.googleapis.com/chrome-headless-shell-fixture.zip";

    pub(crate) fn host_platform() -> &'static str {
        if platform() == "win32" {
            "win32"
        } else {
            "linux"
        }
    }

    pub(crate) fn host_executable_name(host: &str) -> &'static str {
        if host == "win32" {
            "chrome-headless-shell.exe"
        } else {
            "chrome-headless-shell"
        }
    }

    struct FakeHttp {
        requests: Arc<Mutex<Vec<String>>>,
        chunks: Vec<Vec<u8>>,
    }

    impl HttpClient for FakeHttp {
        fn get(
            &self,
            url: &str,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, String>> + Send>> {
            self.requests.lock().unwrap().push(url.to_string());
            let chunks = self.chunks.clone();
            Box::pin(async move {
                let body =
                    futures::stream::iter(chunks.into_iter().map(Ok::<Vec<u8>, String>)).boxed();
                Ok(HttpResponse {
                    status_ok: true,
                    content_length: None,
                    content_encoding: None,
                    body,
                })
            })
        }
    }

    fn make_zip(entries: &[(&str, &str, u32)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data, mode) in entries {
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored)
                .unix_permissions(*mode);
            if name.ends_with('/') {
                writer.add_directory(*name, options).expect("add directory");
            } else {
                writer.start_file(*name, options).expect("start file");
                writer.write_all(data.as_bytes()).expect("write entry");
            }
        }
        writer.finish().expect("finish zip").into_inner()
    }

    pub(crate) fn browser_archive(executable_name: &str) -> Vec<u8> {
        make_zip(&[
            (ROOT, "", 0o40755),
            (&format!("{ROOT}{executable_name}"), "#!/bin/sh\n", 0o100755),
            (&format!("{ROOT}libEGL.so"), "library", 0o100755),
            (&format!("{ROOT}locales/"), "", 0o40755),
            (&format!("{ROOT}locales/en-US.pak"), "strings", 0o100644),
        ])
    }

    struct Harness {
        browser: PreviewBrowser,
        base_dir: PathBuf,
        install_root: PathBuf,
        requests: Arc<Mutex<Vec<String>>>,
        _temp: TempDir,
    }

    struct HarnessOptions {
        version: &'static str,
        archive: Option<Vec<u8>>,
        sha256: Option<String>,
        chunks: Option<Vec<Vec<u8>>>,
        wait: Option<Duration>,
    }

    impl Default for HarnessOptions {
        fn default() -> Self {
            Self {
                version: "1.2.3",
                archive: None,
                sha256: None,
                chunks: None,
                wait: None,
            }
        }
    }

    fn make_harness(options: HarnessOptions) -> Harness {
        let host = host_platform();
        let executable_name = host_executable_name(host);
        let archive = options
            .archive
            .unwrap_or_else(|| browser_archive(executable_name));
        let sha256 = options
            .sha256
            .unwrap_or_else(|| hex::encode(Sha256::digest(&archive)));
        let chunks = options.chunks.unwrap_or_else(|| {
            let split = 40.min(archive.len());
            vec![archive[..split].to_vec(), archive[split..].to_vec()]
        });
        let requests = Arc::new(Mutex::new(Vec::new()));
        let temp = tempfile::tempdir().expect("temp dir");
        let base_dir = temp.path().to_path_buf();
        let install_root = base_dir
            .join("tools")
            .join("chrome-headless-shell")
            .join("fixture");
        let release = PreviewBrowserRelease {
            version: options.version.to_string(),
            platform: "fixture".to_string(),
            url: FIXTURE_URL.to_string(),
            bytes: archive.len() as u64,
            sha256,
        };
        let browser = make_preview_browser_with(
            PreviewBrowserOptions {
                base_dir: base_dir.clone(),
                release: Some(release),
                wait: options.wait,
            },
            host,
            "x64",
            Arc::new(FakeHttp {
                requests: Arc::clone(&requests),
                chunks,
            }),
        );
        Harness {
            browser,
            base_dir,
            install_root,
            requests,
            _temp: temp,
        }
    }

    fn set_directory_modified(path: &Path, time: SystemTime) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let file = OpenOptions::new()
                .write(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)?;
            file.set_modified(time)
        }
        #[cfg(not(windows))]
        {
            std::fs::File::open(path)?.set_modified(time)
        }
    }

    fn unix_mode(path: &Path) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(path)
                .ok()
                .map(|metadata| metadata.permissions().mode() & 0o777)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    }

    async fn retains_another_version(current: &'static str) {
        let harness = make_harness(HarnessOptions {
            version: current,
            ..HarnessOptions::default()
        });
        let install_root = &harness.install_root;
        fs::create_dir_all(install_root.join("0.9.0")).expect("0.9.0");
        fs::create_dir_all(install_root.join("0.10.0")).expect("0.10.0");
        let active = install_root.join(".install-other");
        let abandoned = install_root.join(".install-abandoned");
        fs::create_dir_all(&active).expect("active staging");
        fs::create_dir_all(&abandoned).expect("abandoned staging");
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        set_directory_modified(&abandoned, two_hours_ago).expect("stale mtime");
        assert_eq!(harness.browser.installed().await, None);

        let executable = harness.browser.executable().await.expect("executable");
        let version = install_root.join(current);
        let executable_name = host_executable_name(host_platform());
        assert_eq!(
            executable,
            version.join(executable_name).to_string_lossy().into_owned()
        );
        assert_eq!(
            fs::read_to_string(version.join("locales").join("en-US.pak")).expect("read pak"),
            "strings"
        );
        if host_platform() != "win32" {
            assert_eq!(unix_mode(Path::new(&executable)), Some(0o755));
            assert_eq!(unix_mode(&version.join("libEGL.so")), Some(0o755));
            assert_eq!(
                unix_mode(&version.join("locales").join("en-US.pak")),
                Some(0o644)
            );
        }
        let mut entries: Vec<String> = fs::read_dir(install_root)
            .expect("read install root")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        let mut expected = vec![
            ".install-other".to_string(),
            "0.10.0".to_string(),
            current.to_string(),
        ];
        expected.sort();
        assert_eq!(entries, expected);
        assert_eq!(
            harness.browser.executable().await.expect("cached"),
            executable
        );
        assert_eq!(harness.browser.installed().await, Some(executable));
        assert_eq!(harness.requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn retains_another_version_when_installing_0_8_0() {
        retains_another_version("0.8.0").await;
    }

    #[tokio::test]
    async fn retains_another_version_when_installing_1_2_3() {
        retains_another_version("1.2.3").await;
    }

    async fn rejects_and_retries(options: HarnessOptions) {
        let harness = make_harness(options);
        let error = harness
            .browser
            .executable()
            .await
            .expect_err("install should fail");
        assert_eq!(error.tag(), "PreviewBrowserInstallError");
        let message = error.message();
        assert!(message.starts_with("T3 could not install its headless browser: "));
        assert!(message.ends_with(" Try again."));
        assert_eq!(
            fs::read_dir(&harness.install_root)
                .expect("read install root")
                .count(),
            0
        );
        let second = harness
            .browser
            .executable()
            .await
            .expect_err("install should fail again");
        assert_eq!(second.tag(), "PreviewBrowserInstallError");
        assert_eq!(harness.requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rejects_a_hash_mismatch_installs_nothing_and_retries() {
        rejects_and_retries(HarnessOptions {
            sha256: Some("0".repeat(64)),
            ..HarnessOptions::default()
        })
        .await;
    }

    #[tokio::test]
    async fn rejects_a_short_download_installs_nothing_and_retries() {
        let archive = browser_archive(host_executable_name(host_platform()));
        let short = archive[..archive.len() - 1].to_vec();
        rejects_and_retries(HarnessOptions {
            chunks: Some(vec![short]),
            ..HarnessOptions::default()
        })
        .await;
    }

    #[tokio::test]
    async fn rejects_an_oversized_download_installs_nothing_and_retries() {
        let archive = browser_archive(host_executable_name(host_platform()));
        rejects_and_retries(HarnessOptions {
            chunks: Some(vec![archive, b"extra".to_vec()]),
            ..HarnessOptions::default()
        })
        .await;
    }

    async fn rejects_archive_with_entry(entry: &str) {
        let executable_name = host_executable_name(host_platform());
        let archive = make_zip(&[
            (&format!("{ROOT}{executable_name}"), "#!/bin/sh\n", 0o100755),
            (entry, "escaped", 0o100644),
        ]);
        let harness = make_harness(HarnessOptions {
            archive: Some(archive),
            ..HarnessOptions::default()
        });
        let error = harness
            .browser
            .executable()
            .await
            .expect_err("archive should be rejected");
        assert_eq!(error.tag(), "PreviewBrowserInstallError");
        assert_eq!(
            fs::read_dir(&harness.install_root)
                .expect("read install root")
                .count(),
            0
        );
        assert!(
            !harness
                .base_dir
                .join("tools")
                .join("chrome-headless-shell")
                .join("escape")
                .exists()
        );
    }

    #[tokio::test]
    async fn rejects_an_archive_with_a_parent_directory_entry() {
        rejects_archive_with_entry(&format!("{ROOT}../escape")).await;
    }

    #[test]
    fn an_entry_stays_in_its_folder() {
        for inside in ["", "chrome-headless-shell", "locales/en-US.pak", "locales/"] {
            assert!(stays_inside(inside, true) && stays_inside(inside, false));
        }
        for outside in ["../escape", "locales/../../escape", "/escape"] {
            assert!(!stays_inside(outside, true) && !stays_inside(outside, false));
        }
        for outside in [
            "..\\escape",
            "\\escape",
            "C:\\escape",
            "C:escape",
            "a.pak:stream",
        ] {
            assert!(!stays_inside(outside, true), "{outside}");
        }
    }

    #[tokio::test]
    async fn rejects_an_archive_with_an_absolute_entry() {
        rejects_archive_with_entry("/escape").await;
    }

    #[tokio::test]
    async fn rejects_an_archive_with_an_entry_outside_the_top_directory() {
        rejects_archive_with_entry("escape").await;
    }
}
