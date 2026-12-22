//! Port of `packages/source-control-gitlab/src/server/GitLabCli.ts` lines 303-769.
//!
//! `GitLabCli::layer` is the production constructor.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{
    DEFAULT_TIMEOUT_MS, DecodeContext, ExecutionContext, GitLabCliCommandError, GitLabCliError,
    GitLabMergeRequestDecodeError, GitLabMergeRequestListDecodeError,
    GitLabMergeRequestNotFoundError, GitLabMergeRequestSummary, GitLabRepositoryCloneUrls,
    GitLabRepositoryDecodeError, MERGE_REQUEST_LIST_MAX_BYTES, VcsError, decode_json_array,
};
use crate::forge::source_control_core::shared_definition::GitRemoteHost;
use crate::forge::source_control_core::shared_definition::http_url::parse_git_remote_host;
use crate::server_git_lab_merge_requests::{
    NormalizedGitLabMergeRequestRecord, decode_git_lab_merge_request_json,
    decode_git_lab_merge_request_list_json, with_source_project_path,
};
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::server_source_control_provider::{
    SourceControlRefSelector, repository_not_found_detail,
};

/// `SourceControlHost.process.run`.
pub type ProcessRun = Arc<
    dyn Fn(
            SourceControlProcessInput,
        ) -> BoxFuture<'static, Result<SourceControlProcessOutput, Value>>
        + Send
        + Sync,
>;

/// `parseGitRemoteHost`.
pub type ParseGitRemoteHost = fn(&str) -> Option<GitRemoteHost>;

/// The input of `GitLabCli.execute`.
#[derive(Debug, Clone, Default)]
pub struct ExecuteInput {
    pub cwd: String,
    pub host: Option<String>,
    /// A host named in the arguments instead of through `host`. See `ENVIRONMENT_TOKEN_VARIABLES`.
    pub caller_named_host: Option<String>,
    pub args: Vec<String>,
    pub timeout_ms: Option<u64>,
    /// Keeps sensitive payloads out of argv.
    pub stdin: Option<String>,
    pub max_output_bytes: Option<usize>,
}

impl ExecuteInput {
    pub(super) fn new(cwd: &str, args: &[&str]) -> Self {
        Self {
            cwd: cwd.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            ..Self::default()
        }
    }
}

/// The `GitLabCli` service that `make` builds.
pub struct GitLabCli {
    process_run: ProcessRun,
    environment: HashMap<String, String>,
    parse_git_remote_host: ParseGitRemoteHost,
}

static DRAFT_TITLE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    RegexBuilder::new(r"^\s*(?:\[draft\]|\(draft\)|draft:)")
        .case_insensitive(true)
        .build()
        .ok()
});

/// The create-MR endpoint has no draft attribute; GitLab reads the draft marker from the title.
/// Same markers and case rule as glab's `EnsureTitlePrefix`.
pub(super) fn draft_title(title: &str) -> String {
    if DRAFT_TITLE
        .as_ref()
        .is_some_and(|regex| regex.is_match(title))
    {
        title.to_string()
    } else {
        format!("Draft: {title}")
    }
}

/// `TrimmedNonEmptyString`.
pub(super) fn trimmed_non_empty<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    let trimmed = js_trim(&value);
    if trimmed.is_empty() {
        return Err(serde::de::Error::custom("expected a non-empty string"));
    }
    Ok(trimmed.to_string())
}

fn optional_trimmed_non_empty<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Trimmed(#[serde(deserialize_with = "trimmed_non_empty")] String);
    Ok(Option::<Trimmed>::deserialize(deserializer)?.map(|value| value.0))
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawGitLabRepositoryCloneUrlsSchema {
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub path_with_namespace: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub web_url: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub http_url_to_repo: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub ssh_url_to_repo: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawGitLabDefaultBranchSchema {
    #[serde(default, deserialize_with = "optional_trimmed_non_empty")]
    pub default_branch: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitLabMergeRequestProject {
    pub id: i64,
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub path: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitLabProjectPath {
    #[serde(deserialize_with = "trimmed_non_empty")]
    pub path_with_namespace: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawGitLabNamespaceSchema {
    pub id: i64,
}

/// The `decodeGitLab*` schema decoders.
pub(super) fn decode<A: DeserializeOwned>(json: &str) -> Result<A, String> {
    serde_json::from_str(json).map_err(|cause| cause.to_string())
}

pub(super) fn repository_decode_error(
    operation: &'static str,
    cwd: &str,
    repository: Option<&str>,
    cause: String,
) -> GitLabCliError {
    GitLabCliError::RepositoryDecode(GitLabRepositoryDecodeError {
        context: DecodeContext {
            command: "glab",
            cwd: cwd.to_string(),
            cause: Some(cause),
        },
        operation,
        repository: repository.map(str::to_string),
    })
}

pub(super) fn normalize_repository_clone_urls(
    raw: RawGitLabRepositoryCloneUrlsSchema,
) -> GitLabRepositoryCloneUrls {
    GitLabRepositoryCloneUrls {
        name_with_owner: raw.path_with_namespace,
        url: raw.web_url,
        ssh_url: raw.ssh_url_to_repo,
    }
}

/// `state` is one of "open", "closed", "merged" and "all".
pub(super) fn state_args(state: &str) -> &'static [&'static str] {
    match state {
        "closed" => &["--closed"],
        "merged" => &["--merged"],
        "all" => &["--all"],
        _ => &[],
    }
}

pub(super) fn normalize_head_selector(head_selector: &str) -> String {
    let trimmed = js_trim(head_selector);
    trimmed
        .split_once(':')
        .filter(|(owner, _)| !owner.is_empty())
        .map(|(_, branch)| js_trim(branch))
        .filter(|branch| !branch.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

pub(super) fn source_ref_name(
    head_selector: &str,
    source: Option<&SourceControlRefSelector>,
) -> String {
    match source {
        Some(source) => source.ref_name.clone(),
        None => normalize_head_selector(head_selector),
    }
}

pub(super) fn to_summary_with_optional_updated_at(
    record: NormalizedGitLabMergeRequestRecord,
) -> GitLabMergeRequestSummary {
    GitLabMergeRequestSummary {
        number: record.number,
        title: record.title,
        url: record.url,
        base_ref_name: record.base_ref_name,
        head_ref_name: record.head_ref_name,
        head_sha: record.head_sha,
        state: Some(record.state),
        is_draft: record.is_draft,
        closed_at: Some(record.closed_at),
        merged_at: Some(record.merged_at),
        updated_at: record.updated_at.map(Some),
        is_cross_repository: record.is_cross_repository,
        head_repository_name_with_owner: record.head_repository_name_with_owner.map(Some),
        head_repository_owner_login: record.head_repository_owner_login.map(Some),
    }
}

/// The namespace path, if any, and the project path.
pub(super) fn parse_repository_path(repository: &str) -> (Option<String>, String) {
    let parts: Vec<&str> = repository
        .split('/')
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .collect();
    match parts.split_last() {
        Some((project, namespace)) => (
            (!namespace.is_empty()).then(|| namespace.join("/")),
            project.to_string(),
        ),
        None => (None, js_trim(repository).to_string()),
    }
}

/// `decodeURIComponent`, `None` where it throws.
fn decode_uri_component(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte != b'%' {
            bytes.push(byte);
            rest = after;
            continue;
        }
        let (digits, after) = after.split_at_checked(2)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        bytes.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
        rest = after;
    }
    String::from_utf8(bytes).ok()
}

pub(super) fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The host a repository URL names, if any, and the project path.
pub(super) fn parse_repository_lookup(repository: &str) -> (Option<String>, String) {
    let unnamed = || (None, repository.to_string());
    let trimmed = js_trim(repository);
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return unnamed();
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return unnamed();
    };
    let (Some(host), Some(path)) = (url.host_str(), decode_uri_component(url.path())) else {
        return unnamed();
    };
    // `/\/-(?:\/.*)?$/`: everything from the first `-` segment on.
    let path = match path.find("/-/") {
        Some(at) => &path[..at],
        None => path.strip_suffix("/-").unwrap_or(&path),
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() {
        return unnamed();
    }
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    (Some(host), path.to_string())
}

/// glab prints a missing project or merge request as a bare 404, and an expired
/// OAuth login as an `invalid_grant` refresh failure without suggesting `glab auth login`.
pub(super) fn classify_glab_failure(stderr: &str) -> Option<String> {
    let normalized = stderr.to_lowercase();
    if normalized.contains("glab auth login") || normalized.contains("invalid_grant") {
        return Some("authentication".to_string());
    }
    if normalized.contains("not found") || normalized.contains("404") {
        return Some("not-found".to_string());
    }
    None
}

/// These are the login for glab's default host (GITLAB_HOST, else gitlab.com). glab would use
/// them for whichever host a command resolves to, so a command for any other host runs without
/// them and uses that host's own `glab auth login`.
const ENVIRONMENT_TOKEN_VARIABLES: [&str; 3] =
    ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN", "OAUTH_TOKEN"];

/// `WITHOUT_ENVIRONMENT_TOKEN`.
pub fn without_environment_token() -> Vec<(String, Option<String>)> {
    ENVIRONMENT_TOKEN_VARIABLES
        .iter()
        .map(|name| (name.to_string(), Some(String::new())))
        .collect()
}

pub fn has_environment_token(environment: &HashMap<String, String>) -> bool {
    ENVIRONMENT_TOKEN_VARIABLES.iter().any(|name| {
        environment
            .get(*name)
            .is_some_and(|value| !js_trim(value).is_empty())
    })
}

pub fn default_host(environment: &HashMap<String, String>) -> String {
    let named = environment.get("GITLAB_HOST").map(|host| js_trim(host));
    host_of(
        named
            .filter(|host| !host.is_empty())
            .unwrap_or("gitlab.com"),
    )
}

static SCHEME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9+.-]*://").ok());

pub fn host_of(value: &str) -> String {
    let lower = js_trim(value).to_lowercase();
    let rest = SCHEME
        .as_ref()
        .and_then(|regex| regex.find(&lower))
        .map_or(lower.as_str(), |scheme| &lower[scheme.end()..]);
    rest.split('/').next().unwrap_or_default().to_string()
}

fn without_port(host: &str) -> &str {
    host.rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()))
        .map_or(host, |(name, _)| name)
}

fn is_http_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

impl GitLabCli {
    /// `make`.
    pub fn make(
        process_run: ProcessRun,
        environment: HashMap<String, String>,
        parse_git_remote_host: ParseGitRemoteHost,
    ) -> Self {
        Self {
            process_run,
            environment,
            parse_git_remote_host,
        }
    }

    /// With no host named, glab picks one from the checkout's remotes.
    async fn checkout_has_other_host(&self, cwd: &str) -> bool {
        let remotes = (self.process_run)(SourceControlProcessInput {
            operation: "GitLabCli.remotes".to_string(),
            command: "git".to_string(),
            args: vec!["remote".to_string(), "-v".to_string()],
            cwd: cwd.to_string(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: None,
            allow_non_zero_exit: Some(true),
            timeout_ms: None,
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await;
        let Ok(result) = remotes else {
            return true;
        };
        let default = default_host(&self.environment);
        let default_hostname = without_port(&default);
        result.stdout.split('\n').any(|line| {
            let url = js_trim(line).split_whitespace().nth(1).unwrap_or("");
            (self.parse_git_remote_host)(url)
                .is_some_and(|remote| remote.hostname != default_hostname)
        })
    }

    async fn run(
        &self,
        input: ExecuteInput,
    ) -> Result<SourceControlProcessOutput, (ExecutionContext, VcsError)> {
        let named_hosts: Vec<&String> = [&input.host, &input.caller_named_host]
            .into_iter()
            .flatten()
            .collect();
        let default = default_host(&self.environment);
        let withhold_token = if named_hosts.is_empty() {
            has_environment_token(&self.environment)
                && self.checkout_has_other_host(&input.cwd).await
        } else {
            named_hosts.iter().any(|host| host_of(host) != default)
        };
        let mut env: HashMap<String, Option<String>> = HashMap::new();
        // glab may otherwise prefer a different checkout remote.
        if let Some(host) = &input.host {
            env.insert("GITLAB_HOST".to_string(), Some(host.clone()));
        }
        if withhold_token {
            env.extend(without_environment_token());
        }
        let cwd = input.cwd.clone();
        (self.process_run)(SourceControlProcessInput {
            operation: "GitLabCli.execute".to_string(),
            command: "glab".to_string(),
            args: input.args,
            cwd: input.cwd,
            spawn_cwd: None,
            stdin: input.stdin,
            on_stdout_chunk: None,
            env: Some(env),
            allow_non_zero_exit: None,
            timeout_ms: Some(input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS)),
            max_output_bytes: input.max_output_bytes,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: Some(Arc::new(classify_glab_failure)),
            concurrency: None,
            not_found_detail: Some("Merge request not found.".to_string()),
        })
        .await
        .map_err(|cause| {
            let context = ExecutionContext {
                operation: "execute",
                command: "glab",
                cwd,
                cause: Some(cause.to_string()),
            };
            let error = serde_json::from_value(cause).unwrap_or_default();
            (context, error)
        })
    }

    pub async fn execute(
        &self,
        input: ExecuteInput,
    ) -> Result<SourceControlProcessOutput, GitLabCliError> {
        self.run(input)
            .await
            .map_err(|(context, error)| GitLabCliCommandError::from_vcs_error(context, &error))
    }

    pub(super) async fn execute_merge_request(
        &self,
        cwd: &str,
        reference: &str,
        args: &[&str],
    ) -> Result<SourceControlProcessOutput, GitLabCliError> {
        // glab takes the host from a merge request URL, not from the checkout.
        let input = ExecuteInput {
            caller_named_host: is_http_url(reference).then(|| host_of(reference)),
            ..ExecuteInput::new(cwd, args)
        };
        self.run(input).await.map_err(|(context, error)| {
            GitLabMergeRequestNotFoundError::from_vcs_error(context, reference, &error)
        })
    }

    /// glab's MR JSON names a fork's source project only by `source_project_id`.
    pub(super) async fn resolve_source_project_paths(
        &self,
        cwd: &str,
        records: Vec<NormalizedGitLabMergeRequestRecord>,
        paths: &mut HashMap<i64, Option<String>>,
    ) -> Vec<NormalizedGitLabMergeRequestRecord> {
        let mut ids: Vec<i64> = Vec::new();
        for record in &records {
            if let Some(id) = record.unresolved_source_project_id
                && !paths.contains_key(&id)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        let lookups: Vec<_> = ids
            .into_iter()
            .map(|id| async move {
                let endpoint = format!("projects/{id}");
                let input = ExecuteInput::new(cwd, &["api", &endpoint]);
                let path = self.execute(input).await.ok().and_then(|result| {
                    decode::<GitLabProjectPath>(js_trim(&result.stdout))
                        .ok()
                        .map(|project| project.path_with_namespace)
                });
                (id, path)
            })
            .collect();
        let found: Vec<_> = futures::stream::iter(lookups)
            .buffer_unordered(8)
            .collect()
            .await;
        paths.extend(found);
        records
            .into_iter()
            .map(|record| match record.unresolved_source_project_id {
                Some(id) => {
                    let path = paths.get(&id).cloned().flatten();
                    with_source_project_path(&record, path.as_deref())
                }
                None => record,
            })
            .collect()
    }

    /// `GitLabCli.layer`.
    pub fn layer(run: ProcessRun, environment: HashMap<String, String>) -> Self {
        Self::make(run, environment, parse_git_remote_host)
    }

    pub async fn list_merge_requests(
        &self,
        cwd: &str,
        head_selector: &str,
        source: Option<&SourceControlRefSelector>,
        state: &str,
        limit: Option<usize>,
    ) -> Result<Vec<GitLabMergeRequestSummary>, GitLabCliError> {
        let limit = limit.unwrap_or(20);
        let mut page_size = limit;
        let mut page = 1;
        let mut items = Vec::new();
        let wants_paths = source
            .and_then(|source| source.owner.as_deref())
            .is_some_and(|owner| !owner.is_empty());
        let mut paths = HashMap::new();
        let branch = source_ref_name(head_selector, source);
        while items.len() < limit {
            let per_page = page_size.to_string();
            let page_number = page.to_string();
            let mut args = vec!["mr", "list", "--source-branch", &branch];
            args.extend_from_slice(state_args(state));
            args.extend(["--per-page", &per_page]);
            if page > 1 {
                args.extend(["--page", &page_number]);
            }
            args.extend(["--output", "json"]);
            let input = ExecuteInput {
                max_output_bytes: Some(MERGE_REQUEST_LIST_MAX_BYTES),
                ..ExecuteInput::new(cwd, &args)
            };
            let result = self.execute(input).await?;
            if result.stdout_truncated && page_size > 1 {
                page_size = (page_size / 2).max(1);
                page = 1;
                items.clear();
                continue;
            }
            let raw = js_trim(&result.stdout);
            if raw.is_empty() {
                break;
            }
            let decoded = match decode_git_lab_merge_request_list_json(raw) {
                Ok(records) if !result.stdout_truncated => records,
                decoded => {
                    let cause = decoded
                        .err()
                        .unwrap_or_else(|| "MR list output was truncated".to_string());
                    return Err(GitLabCliError::ListDecode(
                        GitLabMergeRequestListDecodeError {
                            context: DecodeContext {
                                command: "glab",
                                cwd: cwd.to_string(),
                                cause: Some(cause),
                            },
                        },
                    ));
                }
            };
            // Only a fork head can match a fork's merge request, so other lookups skip the API calls.
            let records = if wants_paths {
                self.resolve_source_project_paths(cwd, decoded, &mut paths)
                    .await
            } else {
                decoded
            };
            items.extend(records.into_iter().map(to_summary_with_optional_updated_at));
            // Count raw entries: the decoder drops invalid ones, which would end paging early.
            if page * page_size >= limit
                || decode_json_array(raw).is_ok_and(|entries| entries.len() < page_size)
            {
                break;
            }
            page += 1;
        }
        items.truncate(limit);
        Ok(items)
    }

    pub async fn get_merge_request(
        &self,
        cwd: &str,
        reference: &str,
    ) -> Result<GitLabMergeRequestSummary, GitLabCliError> {
        let args = ["mr", "view", "--output", "json", "--", reference];
        let result = self.execute_merge_request(cwd, reference, &args).await?;
        let record =
            decode_git_lab_merge_request_json(js_trim(&result.stdout)).map_err(|cause| {
                GitLabCliError::MergeRequestDecode(GitLabMergeRequestDecodeError {
                    context: DecodeContext {
                        command: "glab",
                        cwd: cwd.to_string(),
                        cause: Some(cause),
                    },
                    reference: reference.to_string(),
                })
            })?;
        let record = self
            .resolve_source_project_paths(cwd, vec![record], &mut HashMap::new())
            .await
            .pop();
        // One record in, one record out.
        record
            .map(to_summary_with_optional_updated_at)
            .ok_or_else(|| {
                GitLabCliError::MergeRequestDecode(GitLabMergeRequestDecodeError {
                    context: DecodeContext {
                        command: "glab",
                        cwd: cwd.to_string(),
                        cause: None,
                    },
                    reference: reference.to_string(),
                })
            })
    }

    pub async fn get_repository_clone_urls(
        &self,
        cwd: &str,
        repository: &str,
    ) -> Result<GitLabRepositoryCloneUrls, GitLabCliError> {
        let (host, project_path) = parse_repository_lookup(repository);
        let endpoint = format!("projects/{}", encode_uri_component(&project_path));
        let mut args = vec!["api"];
        if let Some(host) = &host {
            args.extend(["--hostname", host]);
        }
        args.push(&endpoint);
        let input = ExecuteInput {
            caller_named_host: host.clone(),
            ..ExecuteInput::new(cwd, &args)
        };
        let result = self.execute(input).await.map_err(|error| match error {
            GitLabCliError::Command(command) if is_not_found(&command.context) => {
                GitLabCliError::Command(GitLabCliCommandError {
                    context: command.context,
                    user_facing_detail: Some(repository_not_found_detail(repository)),
                })
            }
            error => error,
        })?;
        decode(js_trim(&result.stdout))
            .map(normalize_repository_clone_urls)
            .map_err(|cause| {
                repository_decode_error("getRepositoryCloneUrls", cwd, Some(repository), cause)
            })
    }

    pub async fn checkout_merge_request(
        &self,
        cwd: &str,
        reference: &str,
    ) -> Result<(), GitLabCliError> {
        self.execute_merge_request(cwd, reference, &["mr", "checkout", "--", reference])
            .await
            .map(|_| ())
    }
}

/// `isVcsProcessExitError(error.cause) && error.cause.failureKind === "not-found"`.
fn is_not_found(context: &ExecutionContext) -> bool {
    context
        .cause
        .as_deref()
        .and_then(|cause| serde_json::from_str::<VcsError>(cause).ok())
        .is_some_and(|error| {
            super::is_vcs_process_exit_error(&error)
                && error.failure_kind.as_deref() == Some("not-found")
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    pub(crate) fn output(stdout: &str) -> SourceControlProcessOutput {
        SourceControlProcessOutput {
            exit_code: json!(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        }
    }

    fn fake_parse(url: &str) -> Option<GitRemoteHost> {
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        let rest = rest.rsplit_once('@').map_or(rest, |(_, rest)| rest);
        let hostname = rest
            .split(['/', ':'])
            .next()
            .filter(|host| !host.is_empty())?;
        Some(GitRemoteHost {
            remote_url: url.to_string(),
            host: hostname.to_string(),
            hostname: hostname.to_string(),
        })
    }

    pub(crate) type Calls = Arc<Mutex<Vec<SourceControlProcessInput>>>;

    pub(crate) fn cli(
        environment: &[(&str, &str)],
        respond: impl Fn(&SourceControlProcessInput) -> Result<SourceControlProcessOutput, Value>
        + Send
        + Sync
        + 'static,
    ) -> (GitLabCli, Calls) {
        let calls: Calls = Arc::default();
        let recorded = calls.clone();
        let run: ProcessRun = Arc::new(move |input| {
            let result = respond(&input);
            recorded.lock().unwrap().push(input);
            Box::pin(async move { result })
        });
        let environment = environment
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        (GitLabCli::make(run, environment, fake_parse), calls)
    }

    fn exit_error(kind: &str) -> Value {
        json!({ "_tag": "VcsProcessExitError", "failureKind": kind })
    }

    fn env(entries: &[(&str, &str)]) -> HashMap<String, Option<String>> {
        entries
            .iter()
            .map(|(name, value)| (name.to_string(), Some(value.to_string())))
            .collect()
    }

    const WITHHELD: [(&str, &str); 3] = [
        ("GITLAB_TOKEN", ""),
        ("GITLAB_ACCESS_TOKEN", ""),
        ("OAUTH_TOKEN", ""),
    ];

    #[test]
    fn classifies_authentication_failures() {
        for stderr in [
            "x gitlab.example.test has not been authenticated with glab. Run `glab auth login`",
            "Failed to get merge request 42: oauth2: \"invalid_grant\"",
        ] {
            assert_eq!(
                classify_glab_failure(stderr).as_deref(),
                Some("authentication")
            );
        }
    }

    fn page_output(stdout: String, truncated: bool) -> SourceControlProcessOutput {
        SourceControlProcessOutput {
            exit_code: json!(0),
            stdout,
            stderr: String::new(),
            stdout_truncated: truncated,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        }
    }

    #[tokio::test]
    async fn parses_merge_request_view_output() {
        let (glab, calls) = cli(&[], |_| {
            Ok(page_output(
                json!({
                    "iid": 42, "title": "Add MR thread creation",
                    "web_url": "https://gitlab.com/pingdotgg/t3code/-/merge_requests/42",
                    "target_branch": "main", "source_branch": "feature/mr-threads",
                    "sha": "a".repeat(40), "state": "closed", "closed_at": "2026-08-23T10:00:00Z",
                    "source_project_id": 101, "target_project_id": 100,
                    "source_project": { "path_with_namespace": "octocat/t3code" },
                })
                .to_string(),
                false,
            ))
        });
        let result = glab.get_merge_request("/repo", "42").await.unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({
                "number": 42, "title": "Add MR thread creation",
                "url": "https://gitlab.com/pingdotgg/t3code/-/merge_requests/42",
                "baseRefName": "main", "headRefName": "feature/mr-threads",
                "headSha": "a".repeat(40), "state": "closed",
                "closedAt": "2026-08-23T10:00:00Z", "mergedAt": null, "isCrossRepository": true,
                "headRepositoryNameWithOwner": "octocat/t3code",
                "headRepositoryOwnerLogin": "octocat",
            })
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0].command, "glab");
        assert_eq!(
            calls[0].args,
            ["mr", "view", "--output", "json", "--", "42"]
        );
    }

    #[tokio::test]
    async fn skips_invalid_entries_when_parsing_mr_lists() {
        let (glab, _) = cli(&[], |_| {
            Ok(page_output(
                json!([
                    {
                        "iid": 0, "title": "invalid",
                        "web_url": "https://gitlab.com/pingdotgg/t3code/-/merge_requests/0",
                        "target_branch": "main", "source_branch": "feature/invalid",
                    },
                    {
                        "iid": 43, "title": "  Valid MR  ",
                        "web_url": " https://gitlab.com/pingdotgg/t3code/-/merge_requests/43 ",
                        "target_branch": " main ", "source_branch": " feature/mr-list ",
                        "state": "merged", "merged_at": "2026-08-23T11:00:00Z",
                    },
                ])
                .to_string(),
                false,
            ))
        });
        let result = glab
            .list_merge_requests("/repo", "feature/mr-list", None, "all", None)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!([{
                "number": 43, "title": "Valid MR",
                "url": "https://gitlab.com/pingdotgg/t3code/-/merge_requests/43",
                "baseRefName": "main", "headRefName": "feature/mr-list", "state": "merged",
                "closedAt": null, "mergedAt": "2026-08-23T11:00:00Z",
            }])
        );
    }

    #[tokio::test]
    async fn retries_oversized_mr_lists_with_smaller_pages() {
        let entries: Vec<Value> = (0..4)
            .map(|index| {
                let description = if index == 0 {
                    "\"".repeat(600_000)
                } else {
                    "x".repeat(3_000_000)
                };
                json!({
                    "iid": index + 1, "title": format!("MR {index}"), "description": description,
                    "web_url": format!("https://gitlab.com/acme/web/-/merge_requests/{}", index + 1),
                    "target_branch": "main", "source_branch": "feature",
                    "source_project_id": if index == 3 { 100 } else { 101 },
                    "target_project_id": 100,
                })
            })
            .collect();
        let (glab, _) = cli(&[], move |input| {
            let value_of = |flag: &str| {
                let at = input.args.iter().position(|arg| arg == flag)?;
                input.args.get(at + 1)?.parse::<usize>().ok()
            };
            let size = value_of("--per-page").unwrap();
            let page = value_of("--page").unwrap_or(1);
            let slice: Vec<&Value> = entries.iter().skip((page - 1) * size).take(size).collect();
            let mut raw = serde_json::to_string(&slice).unwrap();
            let cap = input.max_output_bytes.unwrap_or(1_000_000);
            let truncated = raw.len() > cap;
            raw.truncate(cap);
            Ok(page_output(raw, truncated))
        });
        let result = glab
            .list_merge_requests("/repo", "feature", None, "open", Some(4))
            .await
            .unwrap();
        let numbers: Vec<_> = result.iter().map(|mr| mr.number).collect();
        assert_eq!(numbers, [1, 2, 3, 4]);
        assert_eq!(result[3].is_cross_repository, Some(false));
    }

    #[tokio::test]
    async fn surfaces_a_friendly_error_when_the_merge_request_is_not_found() {
        let (glab, _) = cli(&[], |_| Err(exit_error("not-found")));
        let error = glab.get_merge_request("/repo", "4888").await.unwrap_err();
        assert!(error.message().contains("Merge request 4888 was not found"));
        assert_eq!(error.tag(), "GitLabMergeRequestNotFoundError");
    }

    #[tokio::test]
    async fn looks_up_repositories_by_their_project_path() {
        for (repository, args, withheld) in [
            (
                "group/project",
                vec!["api", "projects/group%2Fproject"],
                false,
            ),
            (
                "https://gitlab.example.com:8443/group/sub/project.git",
                vec![
                    "api",
                    "--hostname",
                    "gitlab.example.com:8443",
                    "projects/group%2Fsub%2Fproject",
                ],
                true,
            ),
            (
                "https://gitlab.com/group/project/-/tree/main",
                vec![
                    "api",
                    "--hostname",
                    "gitlab.com",
                    "projects/group%2Fproject",
                ],
                false,
            ),
        ] {
            let (api, calls) = cli(&[], |_| {
                Ok(output(
                    r#"{"path_with_namespace":"group/project","web_url":"https://sourcecontrol.example.com/group/project","http_url_to_repo":"https://sourcecontrol.example.com/group/project.git","ssh_url_to_repo":"git@sourcecontrol.example.com:group/project.git"}"#,
                ))
            });
            api.get_repository_clone_urls("/repo", repository)
                .await
                .unwrap();
            let calls = calls.lock().unwrap();
            assert_eq!(calls[0].command, "glab");
            assert_eq!(calls[0].args, args);
            let expected = if withheld { env(&WITHHELD) } else { env(&[]) };
            assert_eq!(calls[0].env, Some(expected));
        }
    }

    #[tokio::test]
    async fn sends_the_environment_token_only_to_the_default_host() {
        for (host, withheld) in [("gitlab.com", false), ("gitlab.example.com", true)] {
            let (api, calls) = cli(&[], |_| Ok(output("{}")));
            let input = ExecuteInput {
                host: Some(host.to_string()),
                ..ExecuteInput::new("/repo", &["api", "user"])
            };
            api.execute(input).await.unwrap();
            let mut expected = env(&[("GITLAB_HOST", host)]);
            if withheld {
                expected.extend(env(&WITHHELD));
            }
            assert_eq!(calls.lock().unwrap()[0].env, Some(expected));
        }
    }

    #[tokio::test]
    async fn keeps_the_environment_token_from_the_host_glab_picks() {
        for (remote, reference, withheld) in [
            ("git@gitlab.com:group/project.git", "42", false),
            ("https://gitlab.example.com/group/project.git", "42", true),
            ("git+ssh://git@gitlab.example.com/project.git", "42", true),
            (
                "git@gitlab.com:group/project.git",
                "https://gitlab.example.com/group/project/-/merge_requests/42",
                true,
            ),
        ] {
            let (api, calls) = cli(&[("GITLAB_TOKEN", "default-host-token")], move |input| {
                Ok(output(&if input.command == "git" {
                    format!("origin\t{remote} (fetch)\n")
                } else {
                    "{}".to_string()
                }))
            });
            api.checkout_merge_request("/repo", reference)
                .await
                .unwrap();
            let calls = calls.lock().unwrap();
            let environments: Vec<_> = calls
                .iter()
                .filter(|call| call.command == "glab")
                .map(|call| call.env.clone())
                .collect();
            let expected = if withheld { env(&WITHHELD) } else { env(&[]) };
            assert_eq!(environments, [Some(expected)], "{remote} {reference}");
        }
    }

    #[tokio::test]
    async fn exposes_repository_lookup_details_only_for_not_found() {
        for kind in ["not-found", "command-failed"] {
            let (api, _) = cli(&[], move |_| Err(exit_error(kind)));
            let error = api
                .get_repository_clone_urls("/repo", "missing/\tproject")
                .await
                .unwrap_err();
            let GitLabCliError::Command(command) = error else {
                panic!("expected a command error");
            };
            let expected = (kind == "not-found").then(|| {
                "Repository missing/ project was not found. Check the owner and name and try again."
                    .to_string()
            });
            assert_eq!(command.user_facing_detail, expected);
        }
    }

    #[tokio::test]
    async fn preserves_rate_limit_failures() {
        let (api, _) = cli(&[], |_| Err(exit_error("rate-limited")));
        let error = api
            .execute(ExecuteInput::new("/repo", &["api", "projects"]))
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "GitLabCliRateLimitError");
    }
}
