//! `apps/server/src/sourceControl/SourceControlRepositoryService.ts`, lines 1-450: looking a
//! repository up, preparing a clone destination and running `git clone`.
#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

pub mod remote_url;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::clone_url::{CloneProtocol, clone_url_for_protocol, clone_url_protocol};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;
use serde_json::Value;

use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::project::git_clone_progress::{
    GitCloneProgressLine, git_lfs_download_progress_line, is_git_filter_progress_line,
    parse_git_clone_progress_line,
};
use crate::project::project_clone_tracker::{
    SourceControlCloneProtocol, SourceControlRepositoryError, SourceControlRepositoryInfo,
};
use crate::server_source_control_provider::{
    GetRepositoryCloneUrlsInput, SourceControlProvider, SourceControlProviderError,
    SourceControlRepositoryCloneUrls, user_facing_source_control_detail,
};

/// Older and mobile synchronous RPCs need deadlines; tracked clones use progress and Cancel.
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(120);
const CLONE_ENV: [(&str, &str); 3] = [
    // Force piped progress immediately; refuse credential prompts that would hang without a tty.
    ("GIT_PROGRESS_DELAY", "0"),
    ("GIT_TERMINAL_PROMPT", "0"),
    // English progress without overriding LC_CTYPE, which a global post-checkout hook inherits.
    ("LANGUAGE", "C"),
];
/// Well inside the tracker's stall window, at about the pace git itself reports.
pub const LFS_DOWNLOAD_POLL_INTERVAL: Duration = Duration::from_secs(2);
const GENERIC_DETAIL: &str = "The source control operation could not be completed.";
const UNKNOWN: &str = "unknown";

/// The `GitCommandInput` fields this service sets. Without `default_timeout` git has no deadline.
#[derive(Clone)]
pub struct GitCommand {
    pub operation: &'static str,
    pub cwd: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub default_timeout: bool,
    pub max_output_bytes: Option<usize>,
    pub append_truncation_marker: bool,
    pub keep_line_callbacks_after_truncation: bool,
    pub on_stderr_line: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

impl GitCommand {
    pub(super) fn new(operation: &'static str, cwd: &str, args: &[&str]) -> Self {
        Self {
            operation,
            cwd: cwd.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: Vec::new(),
            default_timeout: true,
            max_output_bytes: None,
            append_truncation_marker: false,
            keep_line_callbacks_after_truncation: false,
            on_stderr_line: None,
        }
    }
}

/// The parts of `GitVcsDriver` this service uses. Errors are `GitCommandError` JSON, and
/// dropping a running `execute` kills its git.
pub trait RepositoryGit: Send + Sync {
    fn execute(&self, command: GitCommand) -> BoxFuture<'static, Result<(), Value>>;
    fn invalidate_refs(&self, cwd: String) -> BoxFuture<'static, ()>;
    /// The name of the remote that has `url`.
    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> BoxFuture<'static, Result<String, Value>>;
    /// The pushed branch.
    fn push_current_branch(
        &self,
        cwd: String,
        remote_name: String,
    ) -> BoxFuture<'static, Result<String, Value>>;
    /// `statusDetails(cwd).branch`.
    fn status_branch(&self, cwd: String) -> BoxFuture<'static, Result<Option<String>, Value>>;
}

/// `SourceControlProviderRegistry.get`.
pub type Providers = Arc<dyn Fn(&str) -> Arc<dyn SourceControlProvider> + Send + Sync>;

/// `SourceControlRepositoryError` with its cause, which stays on the server.
#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryFailure {
    pub error: SourceControlRepositoryError,
    pub cause: Option<Value>,
}

impl From<SourceControlRepositoryError> for RepositoryFailure {
    fn from(error: SourceControlRepositoryError) -> Self {
        Self { error, cause: None }
    }
}

impl fmt::Display for RepositoryFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for RepositoryFailure {}

pub(super) fn repository_failure(
    operation: &str,
    provider: &str,
    detail: impl Into<String>,
    cause: Option<Value>,
) -> RepositoryFailure {
    RepositoryFailure {
        error: SourceControlRepositoryError {
            operation: operation.to_owned(),
            provider: provider.to_owned(),
            detail: detail.into(),
        },
        cause,
    }
}

/// `mapRepositoryError` for an error of the provider: only its fixed explanation is told.
pub(super) fn provider_failure(
    operation: &str,
    provider: &str,
    cause: SourceControlProviderError,
) -> RepositoryFailure {
    let inner = cause
        .cause
        .as_deref()
        .and_then(|cause| serde_json::from_str::<Value>(cause).ok());
    let detail = inner
        .as_ref()
        .and_then(user_facing_source_control_detail)
        .unwrap_or_else(|| GENERIC_DETAIL.to_owned());
    repository_failure(
        operation,
        provider,
        detail,
        serde_json::to_value(cause).ok(),
    )
}

/// `mapRepositoryError` for any other error.
pub(super) fn generic_failure(
    operation: &str,
    provider: &str,
    cause: impl ToString,
) -> RepositoryFailure {
    repository_failure(
        operation,
        provider,
        GENERIC_DETAIL,
        Some(Value::String(cause.to_string())),
    )
}

pub(super) fn to_repository_info(
    provider: &str,
    urls: SourceControlRepositoryCloneUrls,
) -> SourceControlRepositoryInfo {
    SourceControlRepositoryInfo {
        provider: provider.to_owned(),
        name_with_owner: urls.name_with_owner,
        url: urls.url,
        ssh_url: urls.ssh_url,
    }
}

/// Redact credentials from client clone snapshots; git still receives them.
pub(crate) fn redact_remote_url(remote_url: &str) -> String {
    let Ok(mut url) = Url::parse(remote_url) else {
        return remote_url.to_owned();
    };
    // Clone URLs have no legitimate query; when one is present it is a token.
    if url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none_or(str::is_empty)
    {
        return remote_url.to_owned();
    }
    // Both fail only for a URL that cannot carry a login.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.to_string()
}

fn pattern(source: &str) -> Option<Regex> {
    Regex::new(source).ok()
}

/// Userinfo can contain `@`; remove through the last one before the host boundary.
static URL_WITH_USERINFO: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)(?-u:\b)([a-z][a-z0-9+.-]*://)[^\s/?#]+@"));
// Git leaves quotes inside query tokens unescaped; consume through the closing quote.
static SINGLE_QUOTED_URL_QUERY: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)'([a-z][a-z0-9+.-]*://[^\s?]*)\?.*'([\s:]|$)"));
static DOUBLE_QUOTED_URL_QUERY: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r#"(?i)"([a-z][a-z0-9+.-]*://[^\s?]*)\?.*"([\s:]|$)"#));
static URL_QUERY: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)(?-u:\b)([a-z][a-z0-9+.-]*://[^\s?]*)\?[^\s]*"));
static PATHLESS_QUERY: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)^([a-z][a-z0-9+.-]*://[^/?#]+)\?"));

fn replace(text: String, pattern: &LazyLock<Option<Regex>>, with: &str) -> String {
    match pattern.as_ref() {
        Some(pattern) => pattern.replace_all(&text, with).into_owned(),
        // A pattern that did not compile must not let text through unredacted.
        None => String::new(),
    }
}

pub(super) fn redact_url_credentials(text: &str) -> String {
    let text = replace(text.to_owned(), &SINGLE_QUOTED_URL_QUERY, "'${1}'${2}");
    let text = replace(text, &DOUBLE_QUOTED_URL_QUERY, "\"${1}\"${2}");
    let text = replace(text, &URL_QUERY, "${1}");
    replace(text, &URL_WITH_USERINFO, "${1}")
}

/// SSH rejection can be retried over HTTPS when the host's credential helper is available.
/// Explicit SSH requests must not fall back; unknown URL shapes must not be guessed.
pub(super) fn https_fallback_url(
    protocol: Option<SourceControlCloneProtocol>,
    clone_url: &str,
    repository: Option<&SourceControlRepositoryInfo>,
) -> Option<String> {
    if protocol == Some(SourceControlCloneProtocol::Ssh)
        || clone_url_protocol(clone_url) != Some(CloneProtocol::Ssh)
    {
        return None;
    }
    match repository {
        Some(repository) if repository.ssh_url == clone_url => Some(repository.url.clone()),
        _ => clone_url_for_protocol(clone_url, CloneProtocol::Https),
    }
}

pub(super) fn is_ssh_rejection(cause: Option<&Value>) -> bool {
    cause.is_some_and(|cause| {
        cause["_tag"] == "GitCommandError"
            && matches!(
                cause["reason"].as_str(),
                Some("authentication_failed" | "host_key_unverified")
            )
    })
}

pub(super) fn select_remote_url(
    url: &str,
    ssh_url: &str,
    protocol: Option<SourceControlCloneProtocol>,
) -> String {
    match protocol.unwrap_or_default() {
        SourceControlCloneProtocol::Https => url,
        SourceControlCloneProtocol::Ssh | SourceControlCloneProtocol::Auto => ssh_url,
    }
    .to_owned()
}

/// `Duration.format` of a whole number of milliseconds.
pub(crate) fn format_duration(duration: Duration) -> String {
    let total = duration.as_millis();
    let parts = [
        (total / 86_400_000, "d"),
        (total / 3_600_000 % 24, "h"),
        (total / 60_000 % 60, "m"),
        (total / 1_000 % 60, "s"),
        (total % 1_000, "ms"),
    ];
    let text: Vec<String> = parts
        .iter()
        .filter(|(value, _)| *value > 0)
        .map(|(value, unit)| format!("{value}{unit}"))
        .collect();
    if text.is_empty() {
        "0".to_owned()
    } else {
        text.join(" ")
    }
}

#[derive(Debug, Clone, Default)]
pub struct LookupInput {
    pub provider: String,
    pub repository: String,
    pub cwd: Option<String>,
}

#[derive(Clone, Default)]
pub struct CloneInput {
    pub provider: Option<String>,
    pub repository: Option<String>,
    pub remote_url: Option<String>,
    pub destination_path: String,
    pub protocol: Option<SourceControlCloneProtocol>,
}

pub use crate::project::project_clone_tracker::{CloneRepositoryResult, PreparedProjectClone};

pub type CloneProgress = Arc<dyn Fn(GitCloneProgressLine) + Send + Sync>;

#[derive(Clone)]
pub struct CloneOptions {
    pub on_progress: Option<CloneProgress>,
    /// The clone budget; `None` disables the deadline.
    pub timeout: Option<Duration>,
}

impl Default for CloneOptions {
    fn default() -> Self {
        Self {
            on_progress: None,
            timeout: Some(CLONE_TIMEOUT),
        }
    }
}

#[derive(Clone)]
pub struct SourceControlRepositoryService {
    /// `ServerConfig.cwd`.
    pub cwd: String,
    /// The home directory `~` means.
    pub home: String,
    pub git: Arc<dyn RepositoryGit>,
    pub providers: Providers,
    pub lfs_poll_interval: Duration,
}

struct Destination {
    destination_path: String,
    parent_path: String,
}

/// `path.resolve`.
fn resolve_path(path: &str) -> std::io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    Ok(resolved)
}

fn text_of(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The size of the files git-lfs is still downloading.
async fn partial_bytes(incomplete: &Path) -> u64 {
    // No directory means no LFS download; a part that landed mid-read counts on the next poll.
    let read = async {
        let mut entries = tokio::fs::read_dir(incomplete).await?;
        let mut total = 0;
        while let Some(entry) = entries.next_entry().await? {
            total += tokio::fs::metadata(entry.path()).await?.len();
        }
        std::io::Result::Ok(total)
    };
    read.await.unwrap_or(0)
}

/// Git and git-lfs print nothing while one object downloads, so a healthy transfer reads as a
/// stall. Its partial files growing are the only sign of life a plain clone gives.
async fn watch_lfs_download(
    destination_path: &str,
    interval: Duration,
    filter_percent: &Mutex<Option<f64>>,
    on_progress: &CloneProgress,
) {
    let incomplete = Path::new(destination_path)
        .join(".git")
        .join("lfs")
        .join("incomplete");
    let mut previous = 0;
    loop {
        tokio::time::sleep(interval).await;
        let current = partial_bytes(&incomplete).await;
        if current > 0 && current != previous {
            let percent = *filter_percent
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            on_progress(git_lfs_download_progress_line(current as f64, percent));
        }
        previous = current;
    }
}

impl SourceControlRepositoryService {
    pub(super) fn concrete_provider(
        operation: &str,
        provider: &str,
    ) -> Result<(), RepositoryFailure> {
        if provider == UNKNOWN {
            return Err(repository_failure(
                operation,
                provider,
                "Choose a source control provider before continuing.",
                None,
            ));
        }
        Ok(())
    }

    /// `outer` is the operation a provider's failure is reported under.
    async fn lookup(
        &self,
        outer: &str,
        input: &LookupInput,
    ) -> Result<SourceControlRepositoryInfo, RepositoryFailure> {
        Self::concrete_provider("lookupRepository", &input.provider)?;
        let provider = (self.providers)(&input.provider);
        let request = GetRepositoryCloneUrlsInput {
            cwd: input.cwd.clone().unwrap_or_else(|| self.cwd.clone()),
            context: None,
            repository: js_trim(&input.repository).to_owned(),
            host: None,
        };
        // Someone adding or cloning a repository is waiting, so a background rate-limit pause
        // must not refuse the lookup.
        let urls = interactively(provider.get_repository_clone_urls(request))
            .await
            .map_err(|cause| provider_failure(outer, &input.provider, cause))?;
        Ok(to_repository_info(&input.provider, urls))
    }

    pub async fn lookup_repository(
        &self,
        input: &LookupInput,
    ) -> Result<SourceControlRepositoryInfo, RepositoryFailure> {
        self.lookup("lookupRepository", input).await
    }

    pub(super) fn normalize_destination_path(
        &self,
        destination_path: &str,
        operation: &str,
    ) -> Result<PathBuf, RepositoryFailure> {
        let trimmed = js_trim(destination_path);
        if trimmed.is_empty() {
            return Err(repository_failure(
                "cloneRepository",
                UNKNOWN,
                "Choose a destination path before cloning.",
                None,
            ));
        }
        resolve_path(&ortres_paths::expand_home_path(trimmed, &self.home))
            .map_err(|error| generic_failure(operation, UNKNOWN, error))
    }

    async fn prepare_destination(
        &self,
        destination_path: &str,
        provider: &str,
    ) -> Result<Destination, RepositoryFailure> {
        let destination = self.normalize_destination_path(destination_path, "cloneRepository")?;
        let failed = |error: std::io::Error| generic_failure("cloneRepository", provider, error);
        let parent = destination
            .parent()
            .map_or_else(|| destination.clone(), Path::to_path_buf);
        if tokio::fs::try_exists(&destination).await.map_err(failed)? {
            let not_a_directory = |error: std::io::Error| {
                repository_failure(
                    "cloneRepository",
                    UNKNOWN,
                    "Destination path already exists and is not a directory.",
                    Some(Value::String(error.to_string())),
                )
            };
            let mut entries = tokio::fs::read_dir(&destination)
                .await
                .map_err(not_a_directory)?;
            if entries
                .next_entry()
                .await
                .map_err(not_a_directory)?
                .is_some()
            {
                return Err(repository_failure(
                    "cloneRepository",
                    UNKNOWN,
                    "Destination path already exists and is not empty.",
                    None,
                ));
            }
        } else if !tokio::fs::try_exists(&parent).await.map_err(failed)? {
            // Skip existing parents: recursive mkdir on a Windows drive root fails with EPERM.
            tokio::fs::create_dir_all(&parent).await.map_err(failed)?;
        }
        Ok(Destination {
            destination_path: text_of(&destination),
            parent_path: text_of(&parent),
        })
    }

    pub async fn prepare_clone(
        &self,
        input: &CloneInput,
    ) -> Result<PreparedProjectClone, RepositoryFailure> {
        let mut provider = input.provider.clone().unwrap_or_else(|| UNKNOWN.to_owned());
        let destination = self
            .prepare_destination(&input.destination_path, &provider)
            .await?;
        let mut repository = None;
        let mut remote_url = input
            .remote_url
            .as_deref()
            .map(|url| js_trim(url).to_owned());
        if let (Some(kind), Some(name)) = (&input.provider, &input.repository)
            && !name.is_empty()
        {
            let found = self
                .lookup(
                    "cloneRepository",
                    &LookupInput {
                        provider: kind.clone(),
                        repository: name.clone(),
                        cwd: Some(destination.parent_path.clone()),
                    },
                )
                .await?;
            remote_url = Some(select_remote_url(
                &found.url,
                &found.ssh_url,
                input.protocol,
            ));
            repository = Some(found);
            provider = kind.clone();
        }
        let Some(remote_url) = remote_url.filter(|url| !url.is_empty()) else {
            return Err(repository_failure(
                "cloneRepository",
                &provider,
                "Enter a repository path or clone URL before cloning.",
                None,
            ));
        };
        Ok(PreparedProjectClone {
            destination_path: destination.destination_path,
            remote_url: redact_remote_url(&remote_url),
            clone_url: remote_url,
            repository,
        })
    }

    pub(super) async fn run_clone(
        &self,
        provider: &str,
        destination_path: &str,
        clone_url: &str,
        options: &CloneOptions,
    ) -> Result<(), RepositoryFailure> {
        // Git mixes progress and diagnostics on stderr; keep the last other lines for failures.
        let stderr_tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
        let filter_percent = Arc::new(Mutex::new(None));
        let on_stderr_line = {
            let stderr_tail = Arc::clone(&stderr_tail);
            let filter_percent = Arc::clone(&filter_percent);
            let on_progress = options.on_progress.clone();
            move |line: &str| {
                if let Some(parsed) = parse_git_clone_progress_line(line) {
                    if is_git_filter_progress_line(line) {
                        *filter_percent
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = parsed.percent;
                    }
                    if let Some(on_progress) = &on_progress {
                        on_progress(parsed);
                    }
                    return;
                }
                let trimmed = js_trim(line);
                if trimmed.is_empty() || trimmed.starts_with("Cloning into") {
                    return;
                }
                // Git echoes the remote in some failures; the tail becomes user-facing text.
                let mut tail = stderr_tail.lock().unwrap_or_else(PoisonError::into_inner);
                tail.push_back(redact_url_credentials(trimmed));
                if tail.len() > 4 {
                    tail.pop_front();
                }
            }
        };
        // Git misreads `@` in a pathless URL's query as userinfo and echoes its suffix as the
        // host.
        let normalized = match PATHLESS_QUERY.as_ref() {
            Some(pattern) => pattern.replace(clone_url, "${1}/?").into_owned(),
            None => clone_url.to_owned(),
        };
        let destination = Path::new(destination_path);
        let parent = text_of(destination.parent().unwrap_or(destination));
        let name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut command = GitCommand::new(
            "SourceControlRepositoryService.cloneRepository",
            &parent,
            &["clone", "--progress", "--", &normalized, &name],
        );
        command.env = CLONE_ENV
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        // The deadline is applied below, so a timeout is reported as one, not as git's last line.
        command.default_timeout = false;
        // Buffered output is unused and progress can be huge; cap it, keeping line callbacks.
        command.max_output_bytes = Some(256 * 1024);
        command.append_truncation_marker = true;
        command.keep_line_callbacks_after_truncation = true;
        command.on_stderr_line = Some(Arc::new(on_stderr_line));

        let clone = async {
            self.git.execute(command).await.map_err(|cause| {
                let tail = stderr_tail.lock().unwrap_or_else(PoisonError::into_inner);
                let detail = if tail.is_empty() {
                    "The repository could not be cloned.".to_owned()
                } else {
                    tail.iter().cloned().collect::<Vec<_>>().join(" ")
                };
                repository_failure("cloneRepository", provider, detail, Some(cause))
            })
        };
        let watched = async {
            let Some(on_progress) = &options.on_progress else {
                return clone.await;
            };
            tokio::select! {
                biased;
                result = clone => result,
                () = watch_lfs_download(
                    destination_path,
                    self.lfs_poll_interval,
                    &filter_percent,
                    on_progress,
                ) => Ok(()),
            }
        };
        let Some(timeout) = options.timeout else {
            return watched.await;
        };
        // Dropping the clone kills git.
        tokio::time::timeout(timeout, watched)
            .await
            .unwrap_or_else(|_| {
                Err(repository_failure(
                    "cloneRepository",
                    provider,
                    format!("The clone timed out after {}.", format_duration(timeout)),
                    None,
                ))
            })
    }
}
