#![allow(dead_code)]
//! Port of apps/server/src/cloud/pinnedRuntime.ts lines 1–336
//! Declarations: PINNED_RUNTIME_DIR, PINNED_RUNTIME_INSTALL_TIMEOUT, PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT, PINNED_RUNTIME_ARCHIVE_FILE, pinnedRuntimeInstallLock, PinnedRuntimePaths, pinnedRuntimeCommand, pinnedRuntimeVersionsDir, pinnedRuntimePaths, versionDir, PinnedRuntimeInstallError, PinnedRuntimePreflightBlockedError, PinnedRuntimeProgress, PinnedRuntimeInstallInput, DOWNLOAD_RETRY, isTransientDownloadFailure, status, CONTENT_RANGE, concatChunks, bytes, offset, fetchReleaseAsset, chunks, received, contentRange, length, total, attemptStart, downloadArchive, platformKey
//! This file is split into parts that run in parallel. Part 1 (mod.rs) holds shared types and mod lines.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use ortres_protocol::message::error_defect;
use ortres_shared::cli_release::{
    cli_archive_platform_key, cli_archive_tar_command, cli_release_asset_url,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};

pub const PINNED_RUNTIME_DIR: &str = "runtime";
pub const PINNED_RUNTIME_INSTALL_TIMEOUT_SECS: u64 = 10 * 60;
pub const PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT_SECS: u64 = 60;
pub const PINNED_RUNTIME_ARCHIVE_FILE: &str = "t3-runtime-archive";

pub mod write_posix_launcher;

#[derive(Debug, Clone)]
pub struct PinnedRuntimePaths {
    pub version_dir: String,
    pub entry_path: String,
    pub sentinel_path: String,
}

pub fn pinned_runtime_command(paths: &PinnedRuntimePaths) -> (String, Vec<String>) {
    (paths.entry_path.clone(), vec![])
}

pub fn pinned_runtime_versions_dir(base_dir: &str) -> PathBuf {
    Path::new(base_dir)
        .join(PINNED_RUNTIME_DIR)
        .join("versions")
}

pub fn pinned_runtime_paths(base_dir: &str, version: &str, platform: &str) -> PinnedRuntimePaths {
    let version_dir = pinned_runtime_versions_dir(base_dir).join(version);
    let entry_name = if platform == "win32" { "t3.exe" } else { "t3" };
    PinnedRuntimePaths {
        version_dir: version_dir.to_string_lossy().to_string(),
        entry_path: version_dir.join(entry_name).to_string_lossy().to_string(),
        sentinel_path: version_dir
            .join(".install-complete")
            .to_string_lossy()
            .to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct PinnedRuntimeInstallError {
    pub step: String,
    pub exit_code: Option<i32>,
    pub stdout_length: Option<usize>,
    pub stderr_length: Option<usize>,
    pub http_status: Option<u16>,
    pub download_host: Option<Box<str>>,
    pub message: String,
    /// The error behind this one, as `Schema.Defect` sends it.
    pub cause: Option<Box<Value>>,
}

impl PinnedRuntimeInstallError {
    pub fn new(step: &str) -> Self {
        Self {
            step: step.to_string(),
            exit_code: None,
            stdout_length: None,
            stderr_length: None,
            http_status: None,
            download_host: None,
            message: format!("Pinned runtime install failed while {step}."),
            cause: None,
        }
    }

    pub fn with_exit_code(step: &str, exit_code: i32) -> Self {
        Self {
            step: step.to_string(),
            exit_code: Some(exit_code),
            stdout_length: None,
            stderr_length: None,
            http_status: None,
            download_host: None,
            message: format!("Pinned runtime install failed while {step} (exit code {exit_code})."),
            cause: None,
        }
    }
}

impl std::fmt::Display for PinnedRuntimeInstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for PinnedRuntimeInstallError {}

#[derive(Debug, Clone)]
pub struct PinnedRuntimePreflightBlockedError {
    pub version: String,
    pub reason: String,
}

impl std::fmt::Display for PinnedRuntimePreflightBlockedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for PinnedRuntimePreflightBlockedError {}

#[derive(Debug, Clone)]
pub enum PinnedRuntimeProgress {
    Download {
        received: u64,
        total: Option<u64>,
        bytes_per_second: Option<u64>,
    },
    Verify,
    Extract,
    Validate,
    Cached,
}

#[derive(Debug, Clone)]
pub enum PinnedRuntimeError {
    Install(PinnedRuntimeInstallError),
    Preflight(PinnedRuntimePreflightBlockedError),
}

impl From<PinnedRuntimeInstallError> for PinnedRuntimeError {
    fn from(error: PinnedRuntimeInstallError) -> Self {
        Self::Install(error)
    }
}

impl From<PinnedRuntimePreflightBlockedError> for PinnedRuntimeError {
    fn from(error: PinnedRuntimePreflightBlockedError) -> Self {
        Self::Preflight(error)
    }
}

impl std::fmt::Display for PinnedRuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Install(error) => error.fmt(f),
            Self::Preflight(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for PinnedRuntimeError {}

impl PinnedRuntimeError {
    /// This error as `Schema.Defect` sends it.
    pub fn defect(&self) -> Value {
        match self {
            Self::Install(error) => {
                let mut defect = error_defect("PinnedRuntimeInstallError", &error.message);
                if let Some(cause) = &error.cause {
                    defect["cause"] = cause.as_ref().clone();
                }
                defect
            }
            Self::Preflight(error) => {
                error_defect("PinnedRuntimePreflightBlockedError", &error.reason)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinnedRuntimeHttpError {
    Transport { message: String },
    Status { status: u16 },
    Decode { message: String },
    Timeout,
}

pub struct PinnedRuntimeHttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub chunks: BoxStream<'static, Result<Vec<u8>, PinnedRuntimeHttpError>>,
}

impl PinnedRuntimeHttpResponse {
    pub fn from_bytes(status: u16, headers: HashMap<String, String>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            chunks: futures::stream::iter(vec![Ok(body)]).boxed(),
        }
    }

    pub fn from_chunks(
        status: u16,
        headers: HashMap<String, String>,
        chunks: Vec<Result<Vec<u8>, PinnedRuntimeHttpError>>,
    ) -> Self {
        Self {
            status,
            headers,
            chunks: futures::stream::iter(chunks).boxed(),
        }
    }

    pub fn from_stream(
        status: u16,
        headers: HashMap<String, String>,
        chunks: BoxStream<'static, Result<Vec<u8>, PinnedRuntimeHttpError>>,
    ) -> Self {
        Self {
            status,
            headers,
            chunks,
        }
    }
}

type HttpExecute = Arc<
    dyn Fn(
            String,
            Option<String>,
        ) -> BoxFuture<'static, Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct PinnedRuntimeHttpClient {
    execute: HttpExecute,
}

impl PinnedRuntimeHttpClient {
    pub fn new<F>(execute: F) -> Self
    where
        F: Fn(
                String,
                Option<String>,
            )
                -> BoxFuture<'static, Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            execute: Arc::new(execute),
        }
    }

    pub fn execute(
        &self,
        url: &str,
        range: Option<&str>,
    ) -> BoxFuture<'static, Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError>> {
        (self.execute)(url.to_owned(), range.map(str::to_owned))
    }
}

type ProcessRunFuture = Arc<
    dyn Fn(ProcessRunInput) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct PinnedRuntimeRunner {
    run: ProcessRunFuture,
}

impl PinnedRuntimeRunner {
    pub fn new<F>(run: F) -> Self
    where
        F: Fn(ProcessRunInput) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>>
            + Send
            + Sync
            + 'static,
    {
        Self { run: Arc::new(run) }
    }

    pub fn run(
        &self,
        input: ProcessRunInput,
    ) -> BoxFuture<'static, Result<ProcessRunOutput, ProcessRunError>> {
        (self.run)(input)
    }
}

pub type PinnedRuntimeValidateFn = Arc<
    dyn Fn(PinnedRuntimePaths) -> BoxFuture<'static, Result<(), PinnedRuntimeError>> + Send + Sync,
>;

pub type PinnedRuntimeProgressCallback = Arc<dyn Fn(PinnedRuntimeProgress) + Send + Sync>;

#[derive(Clone)]
pub struct PinnedRuntimeInstallInput {
    pub base_dir: String,
    pub version: String,
    pub platform: String,
    pub arch: String,
    pub release_base_url: Option<String>,
    pub require_published_release: Option<bool>,
    pub http_client: PinnedRuntimeHttpClient,
    pub runner: PinnedRuntimeRunner,
    pub validate: PinnedRuntimeValidateFn,
    pub on_progress: Option<PinnedRuntimeProgressCallback>,
    pub retry_delay_ms: Option<u64>,
    pub stall_timeout_ms: Option<u64>,
}

impl PinnedRuntimeInstallInput {
    pub fn emit_progress(&self, progress: PinnedRuntimeProgress) {
        if let Some(callback) = &self.on_progress {
            callback(progress);
        }
    }

    pub fn retry_delay_ms(&self) -> u64 {
        self.retry_delay_ms.unwrap_or(DOWNLOAD_RETRY_DELAY_MS)
    }

    pub fn stall_timeout_ms(&self) -> u64 {
        self.stall_timeout_ms
            .unwrap_or(PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT_SECS * 1000)
    }
}

pub const DOWNLOAD_RETRY_TIMES: usize = 3;
pub const DOWNLOAD_RETRY_DELAY_MS: u64 = 2_000;
pub const DOWNLOAD_RETRY_SCHEDULE: &str = "2 seconds";
/// A download that stays below this rate for a slow window reconnects and resumes.
pub const PINNED_RUNTIME_DOWNLOAD_MIN_BYTES_PER_SECOND: u64 = 1_024;
const PINNED_RUNTIME_DOWNLOAD_SLOW_WINDOW_MS: u64 = 2_000;

fn slow_download_window_ms(stall_timeout_ms: u64) -> u64 {
    (stall_timeout_ms / 10).clamp(50, PINNED_RUNTIME_DOWNLOAD_SLOW_WINDOW_MS)
}
pub static PINNED_RUNTIME_INSTALL_LOCK: Semaphore = Semaphore::const_new(1);

pub fn is_transient_download_failure(
    status: Option<u16>,
    is_timeout: bool,
    is_decode_error: bool,
) -> bool {
    if is_timeout {
        return true;
    }
    if is_decode_error {
        return true;
    }
    if let Some(s) = status {
        s >= 500 || s == 429 || s == 408
    } else {
        false
    }
}

pub const CONTENT_RANGE_REGEX: &str = r"^bytes (\d+)-\d+/(\d+|\*)$";

pub fn concat_chunks(chunks: &[Vec<u8>], length: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(length);
    for chunk in chunks {
        bytes.extend_from_slice(chunk);
    }
    bytes
}

#[derive(Debug, Clone)]
pub struct FetchReleaseAssetState {
    pub chunks: Vec<Vec<u8>>,
    pub received: u64,
}

struct DownloadAttemptFailure {
    error: Box<PinnedRuntimeInstallError>,
    transient: bool,
}

fn emit_progress(
    on_progress: Option<&PinnedRuntimeProgressCallback>,
    progress: PinnedRuntimeProgress,
) {
    if let Some(callback) = on_progress {
        callback(progress);
    }
}

fn download_host_from_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if host_port.is_empty() {
        return None;
    }
    Some(host_port.to_string())
}

fn header_value<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.strip_prefix("bytes ")?;
    let (range, total_part) = rest.split_once('/')?;
    let (start_text, end_text) = range.split_once('-')?;
    if start_text.is_empty()
        || end_text.is_empty()
        || !start_text.bytes().all(|byte| byte.is_ascii_digit())
        || !end_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let start = start_text.parse::<u64>().ok()?;
    end_text.parse::<u64>().ok()?;
    let total = if total_part == "*" {
        None
    } else if !total_part.is_empty() && total_part.bytes().all(|byte| byte.is_ascii_digit()) {
        Some(total_part.parse::<u64>().ok()?)
    } else {
        return None;
    };
    Some((start, total))
}

fn parse_length(text: &str) -> Option<f64> {
    let value = text.trim().parse::<f64>().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn download_failure(step: &str, url: &str, kind: PinnedRuntimeHttpError) -> DownloadAttemptFailure {
    let http_failure = |message: String| Some(error_defect("HttpClientError", &message));
    let (step, status, transient, cause) = match kind {
        PinnedRuntimeHttpError::Timeout => (format!("{step} (timed out)"), None, true, None),
        PinnedRuntimeHttpError::Decode { message } => {
            let cause = http_failure(format!("Decode: {message} (GET {url})"));
            (step.to_owned(), None, true, cause)
        }
        PinnedRuntimeHttpError::Status { status } => (
            step.to_owned(),
            Some(status),
            is_transient_download_failure(Some(status), false, false),
            http_failure(format!(
                "StatusCode: non 2xx status code ({status} GET {url})"
            )),
        ),
        PinnedRuntimeHttpError::Transport { message } => {
            let mut cause =
                error_defect("HttpClientError", &format!("Transport error (GET {url})"));
            cause["cause"] = error_defect("Error", &message);
            (step.to_owned(), None, false, Some(cause))
        }
    };
    let mut error = PinnedRuntimeInstallError::new(&step);
    error.http_status = status;
    error.download_host = download_host_from_url(url).map(String::into_boxed_str);
    error.cause = cause.map(Box::new);
    DownloadAttemptFailure {
        error: Box::new(error),
        transient,
    }
}

async fn fetch_release_asset_attempt(
    http_client: &PinnedRuntimeHttpClient,
    url: &str,
    step: &str,
    resume: bool,
    on_progress: Option<&PinnedRuntimeProgressCallback>,
    stall_timeout_ms: u64,
    state: &mut FetchReleaseAssetState,
) -> Result<Vec<u8>, DownloadAttemptFailure> {
    let range = (resume && state.received > 0).then(|| format!("bytes={}-", state.received));
    let stall_timeout = Duration::from_millis(stall_timeout_ms);
    let response =
        match tokio::time::timeout(stall_timeout, http_client.execute(url, range.as_deref())).await
        {
            Err(_) => {
                return Err(download_failure(step, url, PinnedRuntimeHttpError::Timeout));
            }
            Ok(Err(error)) => return Err(download_failure(step, url, error)),
            Ok(Ok(response)) => response,
        };

    if state.received > 0 && response.status == 416 {
        return Ok(concat_chunks(&state.chunks, state.received as usize));
    }
    if !(200..300).contains(&response.status) {
        return Err(download_failure(
            step,
            url,
            PinnedRuntimeHttpError::Status {
                status: response.status,
            },
        ));
    }

    let content_range = if response.status == 206 {
        header_value(&response.headers, "content-range").and_then(parse_content_range)
    } else {
        None
    };
    if response.status == 206
        && content_range.as_ref().map(|(start, _)| *start) != Some(state.received)
    {
        state.chunks.clear();
        state.received = 0;
        return Err(download_failure(
            step,
            url,
            PinnedRuntimeHttpError::Decode {
                message: "partial content does not resume the bytes already received".to_string(),
            },
        ));
    }
    if content_range.is_none() {
        state.chunks.clear();
        state.received = 0;
    }
    let length = match content_range.as_ref() {
        Some((_, Some(total))) => Some(*total as f64),
        Some((_, None)) => Some(f64::NAN),
        None => header_value(&response.headers, "content-length").and_then(parse_length),
    };
    let total = length
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value as u64);

    emit_progress(
        on_progress,
        PinnedRuntimeProgress::Download {
            received: state.received,
            total,
            bytes_per_second: None,
        },
    );
    let attempt_start = state.received;
    let attempt_started = std::time::Instant::now();
    let slow_window = Duration::from_millis(slow_download_window_ms(stall_timeout_ms));
    let mut speed_window_started = attempt_started;
    let mut speed_window_received = state.received;
    let mut chunks = response.chunks;
    loop {
        let next = match tokio::time::timeout(stall_timeout, chunks.next()).await {
            Err(_) => {
                return Err(download_failure(step, url, PinnedRuntimeHttpError::Timeout));
            }
            Ok(None) => break,
            Ok(Some(Err(error))) => return Err(download_failure(step, url, error)),
            Ok(Some(Ok(chunk))) => chunk,
        };
        state.received += next.len() as u64;
        state.chunks.push(next);
        let attempt_elapsed_ms = attempt_started.elapsed().as_millis().max(1) as u64;
        let speed = (state.received - attempt_start).saturating_mul(1_000) / attempt_elapsed_ms;
        emit_progress(
            on_progress,
            PinnedRuntimeProgress::Download {
                received: state.received,
                total,
                bytes_per_second: Some(speed),
            },
        );
        if speed_window_started.elapsed() >= slow_window {
            let window_ms = speed_window_started.elapsed().as_millis().max(1) as u64;
            let window_bytes = state.received.saturating_sub(speed_window_received);
            if window_bytes.saturating_mul(1_000)
                < PINNED_RUNTIME_DOWNLOAD_MIN_BYTES_PER_SECOND.saturating_mul(window_ms)
            {
                return Err(download_failure(
                    step,
                    url,
                    PinnedRuntimeHttpError::Decode {
                        message: format!(
                            "download speed stayed below {} bytes per second",
                            PINNED_RUNTIME_DOWNLOAD_MIN_BYTES_PER_SECOND
                        ),
                    },
                ));
            }
            speed_window_started = std::time::Instant::now();
            speed_window_received = state.received;
        }
    }

    if resume
        && content_range.is_some()
        && total.is_some_and(|total| state.received > attempt_start && state.received < total)
    {
        return Err(download_failure(
            step,
            url,
            PinnedRuntimeHttpError::Decode {
                message: "partial content ended before the declared total".to_string(),
            },
        ));
    }
    if total.is_none() && state.received > 0 {
        emit_progress(
            on_progress,
            PinnedRuntimeProgress::Download {
                received: state.received,
                total: Some(state.received),
                bytes_per_second: None,
            },
        );
    }
    Ok(concat_chunks(&state.chunks, state.received as usize))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn fetch_release_asset_with_timing(
    http_client: &PinnedRuntimeHttpClient,
    url: &str,
    step: &str,
    resume: bool,
    on_progress: Option<&PinnedRuntimeProgressCallback>,
    retry_delay_ms: u64,
    stall_timeout_ms: u64,
) -> Result<Vec<u8>, PinnedRuntimeInstallError> {
    let mut state = FetchReleaseAssetState {
        chunks: Vec::new(),
        received: 0,
    };
    let mut retries = 0usize;
    loop {
        if !resume {
            state.chunks.clear();
            state.received = 0;
        }
        match fetch_release_asset_attempt(
            http_client,
            url,
            step,
            resume,
            on_progress,
            stall_timeout_ms,
            &mut state,
        )
        .await
        {
            Ok(bytes) => return Ok(bytes),
            Err(failure) => {
                if failure.transient && retries < DOWNLOAD_RETRY_TIMES {
                    let multiplier = 1u64 << retries;
                    tokio::time::sleep(Duration::from_millis(
                        retry_delay_ms.saturating_mul(multiplier),
                    ))
                    .await;
                    retries += 1;
                    continue;
                }
                return Err(*failure.error);
            }
        }
    }
}

pub async fn fetch_release_asset(
    http_client: &PinnedRuntimeHttpClient,
    url: &str,
    step: &str,
    resume: bool,
    on_progress: Option<&PinnedRuntimeProgressCallback>,
) -> Result<Vec<u8>, PinnedRuntimeInstallError> {
    fetch_release_asset_with_timing(
        http_client,
        url,
        step,
        resume,
        on_progress,
        DOWNLOAD_RETRY_DELAY_MS,
        PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT_SECS * 1000,
    )
    .await
}

pub async fn download_archive(
    input: &PinnedRuntimeInstallInput,
) -> Result<Vec<u8>, PinnedRuntimeInstallError> {
    let platform_key = cli_archive_platform_key(&input.platform, &input.arch).ok_or_else(|| {
        PinnedRuntimeInstallError::new(&format!(
            "selecting a t3 release archive for {}-{}",
            input.platform, input.arch
        ))
    })?;
    input.emit_progress(PinnedRuntimeProgress::Download {
        received: 0,
        total: None,
        bytes_per_second: None,
    });
    let (file_name, expected) =
        crate::cloud::published_archive::published_archive(input, platform_key).await?;
    let url = cli_release_asset_url(
        &input.version,
        &file_name,
        input.release_base_url.as_deref(),
    )
    .map_err(|_| PinnedRuntimeInstallError::new("downloading the t3 release archive"))?;
    let archive = fetch_release_asset_with_timing(
        &input.http_client,
        &url,
        "downloading the t3 release archive",
        true,
        input.on_progress.as_ref(),
        input.retry_delay_ms(),
        input.stall_timeout_ms(),
    )
    .await?;
    input.emit_progress(PinnedRuntimeProgress::Verify);
    let digest = Sha256::digest(&archive);
    if hex::encode(digest) != expected {
        return Err(PinnedRuntimeInstallError::new(
            "verifying the t3 release archive checksum",
        ));
    }
    Ok(archive)
}

pub async fn install_from_archive(
    input: &PinnedRuntimeInstallInput,
    staging_dir: &str,
    archive: Vec<u8>,
) -> Result<(), PinnedRuntimeInstallError> {
    let archive_path = Path::new(staging_dir).join(PINNED_RUNTIME_ARCHIVE_FILE);
    std::fs::write(&archive_path, archive)
        .map_err(|_| PinnedRuntimeInstallError::new("writing the t3 release archive"))?;
    input.emit_progress(PinnedRuntimeProgress::Extract);
    let extract_step = "extracting the t3 release archive";
    let environment = std::env::vars().collect::<HashMap<_, _>>();
    let result = input
        .runner
        .run(ProcessRunInput {
            command: cli_archive_tar_command(&input.platform, &environment),
            args: vec![
                "-xf".to_string(),
                archive_path.to_string_lossy().to_string(),
                "-C".to_string(),
                staging_dir.to_string(),
                "--strip-components=1".to_string(),
            ],
            cwd: None,
            spawn_cwd: None,
            timeout: Some(format!("{PINNED_RUNTIME_INSTALL_TIMEOUT_SECS} seconds")),
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        })
        .await
        .map_err(|_| PinnedRuntimeInstallError::new(extract_step))?;
    if result.code != Some(0) {
        let mut error = match result.code {
            Some(code) => PinnedRuntimeInstallError::with_exit_code(extract_step, code),
            None => PinnedRuntimeInstallError::new(extract_step),
        };
        error.stdout_length = Some(result.stdout.len());
        error.stderr_length = Some(result.stderr.len());
        return Err(error);
    }
    let _ = std::fs::remove_file(&archive_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_runtime_versions_dir_appends_runtime_versions() {
        let dir = pinned_runtime_versions_dir("/base");
        assert!(dir.to_string_lossy().contains("runtime"));
        assert!(dir.to_string_lossy().contains("versions"));
    }

    #[test]
    fn pinned_runtime_paths_uses_exe_on_win32() {
        let paths_win = pinned_runtime_paths("/base", "1.0.0", "win32");
        assert!(paths_win.entry_path.ends_with("t3.exe"));
        assert!(paths_win.sentinel_path.ends_with(".install-complete"));

        let paths_unix = pinned_runtime_paths("/base", "1.0.0", "linux");
        // Portable assertion: on Windows host, PathBuf uses backslash, so "/t3" fails.
        // Check file name equals "t3" while win32 case already checked t3.exe, still tests both target names.
        let file_name = std::path::Path::new(&paths_unix.entry_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        assert_eq!(file_name, "t3");
        assert!(!paths_unix.entry_path.ends_with("t3.exe"));
    }

    #[test]
    fn pinned_runtime_command_returns_entry_path() {
        let paths = PinnedRuntimePaths {
            version_dir: "/base/runtime/versions/1.0.0".to_string(),
            entry_path: "/base/runtime/versions/1.0.0/t3".to_string(),
            sentinel_path: "/base/runtime/versions/1.0.0/.install-complete".to_string(),
        };
        let (cmd, args) = pinned_runtime_command(&paths);
        assert_eq!(cmd, paths.entry_path);
        assert!(args.is_empty());
    }

    #[test]
    fn pinned_runtime_install_error_message_with_and_without_exit_code() {
        let err = PinnedRuntimeInstallError::new("downloading");
        assert_eq!(
            err.message,
            "Pinned runtime install failed while downloading."
        );
        let err2 = PinnedRuntimeInstallError::with_exit_code("extracting", 1);
        assert_eq!(
            err2.message,
            "Pinned runtime install failed while extracting (exit code 1)."
        );
        assert_eq!(err2.exit_code, Some(1));
    }

    #[test]
    fn is_transient_download_failure_cases() {
        assert!(is_transient_download_failure(None, true, false));
        assert!(is_transient_download_failure(None, false, true));
        assert!(is_transient_download_failure(Some(500), false, false));
        assert!(is_transient_download_failure(Some(429), false, false));
        assert!(is_transient_download_failure(Some(408), false, false));
        assert!(!is_transient_download_failure(Some(404), false, false));
        assert!(!is_transient_download_failure(Some(200), false, false));
        assert!(!is_transient_download_failure(None, false, false));
    }

    #[test]
    fn concat_chunks_combines() {
        let chunks = vec![vec![1, 2], vec![3, 4]];
        let result = concat_chunks(&chunks, 4);
        assert_eq!(result, vec![1, 2, 3, 4]);
    }

    #[test]
    fn constants_match_ts() {
        assert_eq!(PINNED_RUNTIME_DIR, "runtime");
        assert_eq!(PINNED_RUNTIME_ARCHIVE_FILE, "t3-runtime-archive");
        assert_eq!(PINNED_RUNTIME_INSTALL_TIMEOUT_SECS, 600);
        assert_eq!(PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT_SECS, 60);
        assert_eq!(DOWNLOAD_RETRY_TIMES, 3);
        assert_eq!(CONTENT_RANGE_REGEX, r"^bytes (\d+)-\d+/(\d+|\*)$");
    }
}
