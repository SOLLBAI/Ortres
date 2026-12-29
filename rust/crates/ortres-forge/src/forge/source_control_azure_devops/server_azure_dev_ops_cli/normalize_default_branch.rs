//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsCli.ts` lines 308–781
//! (part 2), with `toAzureStatus` that only this part calls.
//!
//! `SourceControlHost.process.run` is the one host operation used, so the service takes it as a
//! closure.

// The callbacks mirror the TS services one to one.
#![allow(clippy::type_complexity)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::{
    AzureDevOpsCliError, AzureDevOpsCommandContext, AzureDevOpsCommandFailedError,
    AzureDevOpsDecodeContext, AzureDevOpsPullRequestDecodeError,
    AzureDevOpsPullRequestListDecodeError, AzureDevOpsRepositoryCloneUrls,
    AzureDevOpsRepositoryDecodeError, DEFAULT_TIMEOUT_MS, VcsError, normalize_change_request_id,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_requests::{
    AzureDevOpsPullRequest, NormalizedAzureDevOpsPullRequestRecord, decode_single_json,
    normalize_record,
};
use crate::server_azure_cli_launcher::AzureCliInstall;
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::server_source_control_provider::{SourceControlRefSelector, source_branch};
use ortres_shared::js_text::js_trim;

/// `"open" | "closed" | "merged" | "all"`.
fn to_azure_status(state: &str) -> &str {
    match state {
        "open" => "active",
        "closed" => "abandoned",
        "merged" => "completed",
        other => other,
    }
}

fn trimmed_non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    let value = js_trim(&value);
    if value.is_empty() {
        return Err(serde::de::Error::custom("trimmed string is empty"));
    }
    Ok(value.to_string())
}

/// `Schema.optional` without `NullOr`: the key may be missing but not `null`.
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct RawProjectName {
    #[serde(deserialize_with = "trimmed_non_empty")]
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAzureDevOpsRepository {
    #[serde(deserialize_with = "trimmed_non_empty")]
    name: String,
    #[serde(rename = "webUrl", deserialize_with = "trimmed_non_empty")]
    _web_url: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    remote_url: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    ssh_url: String,
    #[serde(default, deserialize_with = "not_null")]
    project: Option<RawProjectName>,
    #[serde(default)]
    default_branch: Option<String>,
}

fn normalize_default_branch(value: Option<&str>) -> Option<String> {
    let trimmed = js_trim(value.unwrap_or(""));
    let trimmed = trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_repository_clone_urls(
    raw: RawAzureDevOpsRepository,
) -> AzureDevOpsRepositoryCloneUrls {
    AzureDevOpsRepositoryCloneUrls {
        name_with_owner: match &raw.project {
            Some(project) => format!("{}/{}", project.name, raw.name),
            None => raw.name,
        },
        url: raw.remote_url,
        ssh_url: raw.ssh_url,
    }
}

struct RepositorySpecifier {
    project: Option<String>,
    name: String,
}

fn parse_repository_specifier(repository: &str) -> RepositorySpecifier {
    let mut parts: Vec<&str> = repository
        .split('/')
        .map(js_trim)
        .filter(|part| !part.is_empty())
        .collect();
    let name = parts.pop().unwrap_or_else(|| js_trim(repository));
    RepositorySpecifier {
        project: parts.pop().map(str::to_string),
        name: name.to_string(),
    }
}

fn decode_azure_dev_ops_json<T: DeserializeOwned>(
    raw: &str,
    operation: &str,
    cwd: &str,
) -> Result<T, AzureDevOpsCliError> {
    serde_json::from_str(raw).map_err(|error| {
        AzureDevOpsCliError::RepositoryDecode(AzureDevOpsRepositoryDecodeError {
            operation: operation.to_string(),
            context: decode_context(cwd, raw, error.to_string()),
        })
    })
}

fn decode_context(cwd: &str, raw: &str, cause: String) -> AzureDevOpsDecodeContext {
    AzureDevOpsDecodeContext {
        command: "az".to_string(),
        cwd: cwd.to_string(),
        output_length: i64::try_from(raw.encode_utf16().count()).unwrap_or(i64::MAX),
        cause: Some(cause),
    }
}

/// The remote that scopes `az` when T3 selected none, from `git remote -v` output.
pub fn primary_remote_url(output: &str) -> Option<String> {
    if !output.ends_with('\n') {
        return None;
    }
    let mut remotes: Vec<(&str, &str)> = Vec::new();
    for line in output.split('\n') {
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed
            .split(ortres_shared::js_text::is_js_space)
            .filter(|field| !field.is_empty());
        let (Some(name), Some(url), Some(kind), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return None;
        };
        if kind != "(fetch)" && kind != "(push)" {
            return None;
        }
        if kind == "(fetch)" && !remotes.iter().any(|(known, _)| *known == name) {
            remotes.push((name, url));
        }
    }
    // Match the provider context SourceControlProviderRegistry binds, and `az`'s own detection.
    remotes
        .iter()
        .find(|(name, _)| *name == "origin")
        .or_else(|| {
            remotes
                .iter()
                .find(|(_, url)| scope_from_remote_url(url).is_some())
        })
        .map(|(_, url)| (*url).to_string())
}

struct RemoteScope {
    organization: String,
    project: String,
    repository: String,
}

/// `/^(?:[^@/]+@)?([^/:]+):(.+)$/u`
fn scp_parts(remote: &str) -> Option<(&str, &str)> {
    let host_and_path = |value| {
        let (host, path) = str::split_once(value, ':')?;
        let plain = !path.contains(['\n', '\r', '\u{2028}', '\u{2029}']);
        (!host.is_empty() && !host.contains('/') && !path.is_empty() && plain)
            .then_some((host, path))
    };
    remote
        .split_once('@')
        .filter(|(user, _)| !user.is_empty() && !user.contains('/'))
        .and_then(|(_, rest)| host_and_path(rest))
        .or_else(|| host_and_path(remote))
}

/// `decodeURIComponent`; `None` where it throws.
fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn scope_from_remote_url(remote: &str) -> Option<RemoteScope> {
    let rewritten = match scp_parts(remote) {
        Some((host, path)) if !remote.contains("://") => format!("ssh://{host}/{path}"),
        _ => remote.to_string(),
    };
    let url = reqwest::Url::parse(&rewritten).ok()?;
    if url.query().is_some_and(|query| !query.is_empty())
        || url.fragment().is_some_and(|hash| !hash.is_empty())
    {
        return None;
    }
    let hostname = url.host_str().unwrap_or("");
    let legacy = hostname.ends_with(".visualstudio.com");
    let path = url.path();
    let mut parts = path
        .strip_prefix('/')
        .unwrap_or(path)
        .split('/')
        .map(decode_uri_component)
        .collect::<Option<Vec<_>>>()?;
    let shift = |parts: &mut Vec<String>| (!parts.is_empty()).then(|| parts.remove(0));
    let organization;
    match url.scheme() {
        "ssh" if hostname == "ssh.dev.azure.com" || hostname == "vs-ssh.visualstudio.com" => {
            if parts.len() != 4 || shift(&mut parts)? != "v3" {
                return None;
            }
            organization = shift(&mut parts)?;
        }
        "https" => {
            if hostname == "dev.azure.com" {
                organization = shift(&mut parts)?;
            } else {
                let name = hostname.strip_suffix(".visualstudio.com")?;
                if name.is_empty() || name.contains('.') {
                    return None;
                }
                organization = name.to_string();
                if parts
                    .first()
                    .is_some_and(|part| part.to_lowercase() == "defaultcollection")
                {
                    parts.remove(0);
                }
            }
            if parts.len() != 3 || parts[1] != "_git" {
                return None;
            }
            parts.remove(1);
        }
        _ => return None,
    }
    let mut parts = parts.into_iter();
    let (project, repository) = (parts.next()?, parts.next()?);
    if organization.is_empty() || project.is_empty() || repository.is_empty() {
        return None;
    }
    // `az` replaces a value starting with `@` by the contents of that local file.
    if [&organization, &project, &repository].iter().any(|part| {
        part.starts_with('@')
            || part
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\')
    }) {
        return None;
    }
    let edge = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_alphanumeric);
    if legacy
        && !(organization.len() <= 63
            && edge(organization.as_bytes().first())
            && edge(organization.as_bytes().last())
            && organization
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    {
        return None;
    }
    Some(RemoteScope {
        // az keys organization-scoped credentials by the original host family.
        organization: if legacy {
            format!("https://{organization}.visualstudio.com")
        } else {
            format!(
                "https://dev.azure.com/{}",
                encode_uri_component(&organization)
            )
        },
        project,
        repository,
    })
}

fn has_option(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        names.iter().any(|name| {
            arg.strip_prefix(name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        })
    })
}

/// Whether `az` would run `--detect true`, which inspects the checkout from wherever `az` runs.
fn detects_scope(args: &[String]) -> bool {
    let detect = args.iter().position(|arg| arg == "--detect");
    args.first().is_none_or(|arg| arg != "account")
        && detect.is_some_and(|index| args.get(index + 1).is_some_and(|value| value == "true"))
        && !has_option(args, &["--organization", "--org"])
}

/// Replaces `--detect true` with the scope of an Azure remote.
pub fn scope_azure_cli_args(args: &[String], remote_url: &str) -> Vec<String> {
    let mut scoped = args.to_vec();
    let Some(scope) = detects_scope(args)
        .then(|| scope_from_remote_url(remote_url))
        .flatten()
    else {
        return scoped;
    };
    if let Some(detect) = args.iter().position(|arg| arg == "--detect") {
        scoped[detect + 1] = "false".to_string();
    }
    scoped.push("--organization".to_string());
    scoped.push(scope.organization);
    let arg = |index: usize| args.get(index).map(String::as_str);
    // PR-ID commands and devops invoke accept only organization scope.
    let accepts_project = arg(0) == Some("repos")
        && (arg(1) == Some("show")
            || arg(1) == Some("create")
            || (arg(1) == Some("pr") && (arg(2) == Some("list") || arg(2) == Some("create"))));
    if !accepts_project {
        return scoped;
    }
    // Joined so a name starting with `-` stays the option's value.
    if !has_option(args, &["--project", "-p"]) {
        scoped.push(format!("--project={}", scope.project));
    }
    if arg(1) != Some("create") && !has_option(args, &["--repository", "-r"]) {
        scoped.push(format!("--repository={}", scope.repository));
    }
    scoped
}

fn classify_az_failure(stderr: &str) -> Option<String> {
    let normalized = stderr.to_lowercase();
    let az_login = ["please run az login", "please run 'az login"];
    let kind = if normalized.contains("az devops login")
        || az_login.iter().any(|phrase| normalized.contains(phrase))
    {
        "authentication"
    } else if normalized.contains("tf400733") {
        // Azure DevOps reports usage-limit throttling as TF400733, often without an HTTP status.
        "rate-limited"
    } else if normalized.contains("pull request")
        && (normalized.contains("not found") || normalized.contains("does not exist"))
    {
        "not-found"
    } else {
        return None;
    };
    Some(kind.to_string())
}

/// `AzureCliInvocation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureCliInvocation {
    pub command: String,
    /// Arguments `az` needs before the caller's, to run the CLI in UTF-8 mode.
    pub args: Vec<String>,
    pub env: Option<HashMap<String, Option<String>>>,
}

/// `-X utf8` is the only way in: the launcher's `-I` implies `-E`, so `PYTHONUTF8` and
/// `PYTHONIOENCODING` are ignored, and the ANSI code page loses text `az` cannot encode.
/// Resolved once when the service is built: installing `az` later needs a restart.
pub fn azure_cli_invocation(
    platform: &str,
    env: &HashMap<String, String>,
    resolve_executable: &dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String>,
    install_for: &dyn Fn(&str) -> Option<AzureCliInstall>,
) -> AzureCliInvocation {
    let plain = AzureCliInvocation {
        command: "az".to_string(),
        args: Vec::new(),
        env: None,
    };
    if platform != "win32" {
        return plain;
    }
    // Unrecognized installs (pipx's Scripts\az.exe) keep the launcher and today's decode.
    let Some(install) =
        resolve_executable("az", "win32", env).and_then(|launcher| install_for(&launcher))
    else {
        return plain;
    };
    AzureCliInvocation {
        command: install.interpreter,
        args: strings(&["-X", "utf8", "-IBm", "azure.cli"]),
        // What the launcher sets before running this same interpreter.
        env: Some(HashMap::from([(
            "AZ_INSTALLER".to_string(),
            Some(install.installer),
        )])),
    }
}

/// `--option=value` for free text. az replaces a value starting with `@` by that file's
/// contents; `@-` reads it from stdin instead, which reaches az wherever it runs (WSL included).
pub fn text_option(option: &str, value: &str) -> (String, Option<String>) {
    if value.starts_with('@') {
        (format!("{option}=@-"), Some(value.to_string()))
    } else {
        (format!("{option}={value}"), None)
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// `SourceControlHost.process.run`.
pub type RunProcess = Arc<
    dyn Fn(
            SourceControlProcessInput,
        )
            -> Pin<Box<dyn Future<Output = Result<SourceControlProcessOutput, Value>> + Send>>
        + Send
        + Sync,
>;

/// The input of `execute`.
#[derive(Debug, Clone, Default)]
pub struct ExecuteInput {
    pub cwd: String,
    pub args: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
    pub remote_url: Option<String>,
    pub stdin: Option<String>,
}

/// The input of `createPullRequest`.
#[derive(Debug, Clone, Default)]
pub struct CreatePullRequestInput {
    pub cwd: String,
    pub base_branch: String,
    pub head_selector: String,
    pub source: Option<SourceControlRefSelector>,
    pub target: Option<SourceControlRefSelector>,
    pub title: String,
    pub body_file: String,
    pub draft: Option<bool>,
    pub remote_url: Option<String>,
}

fn process_input(operation: &str, command: &str, cwd: &str) -> SourceControlProcessInput {
    SourceControlProcessInput {
        operation: operation.to_string(),
        command: command.to_string(),
        args: Vec::new(),
        cwd: cwd.to_string(),
        spawn_cwd: None,
        stdin: None,
        on_stdout_chunk: None,
        env: None,
        allow_non_zero_exit: None,
        timeout_ms: None,
        max_output_bytes: None,
        output_mode: None,
        append_truncation_marker: None,
        classify_failure: None,
        concurrency: None,
        not_found_detail: None,
    }
}

/// `AzureDevOpsCli`.
pub struct AzureDevOpsCli {
    run: RunProcess,
    invocation: AzureCliInvocation,
}

impl AzureDevOpsCli {
    /// `make`.
    pub fn make(run: RunProcess, invocation: AzureCliInvocation) -> Self {
        Self { run, invocation }
    }

    /// The remote `git` reports, or `None` when its output cannot be trusted.
    async fn resolve_scope(&self, input: &ExecuteInput) -> Option<String> {
        let mut git = process_input("AzureDevOpsCli.resolveScope", "git", &input.cwd);
        git.args = strings(&["remote", "-v"]);
        git.env = Some(
            [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_COMMON_DIR",
                "GIT_INDEX_FILE",
                "GIT_OBJECT_DIRECTORY",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            ]
            .into_iter()
            .map(|name| (name.to_string(), None))
            .collect(),
        );
        git.timeout_ms = Some(input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
        git.max_output_bytes = Some(64 * 1024);
        git.allow_non_zero_exit = Some(true);
        let remotes = (self.run)(git).await.ok()?;
        if remotes.exit_code.as_i64() != Some(0)
            || remotes.stdout_truncated
            || remotes.stdout_invalid_utf8 == Some(true)
        {
            return None;
        }
        primary_remote_url(&remotes.stdout)
    }

    pub async fn execute(
        &self,
        input: ExecuteInput,
    ) -> Result<SourceControlProcessOutput, AzureDevOpsCliError> {
        let mut args = input.args.clone();
        if detects_scope(&args) {
            // Windows az running in WSL cannot inspect the server's Linux checkout.
            let remote_url = match &input.remote_url {
                Some(remote_url) => Some(remote_url.clone()),
                None => self.resolve_scope(&input).await,
            };
            if let Some(remote_url) = remote_url {
                args = scope_azure_cli_args(&args, &remote_url);
            }
        }
        let mut process = process_input(
            "AzureDevOpsCli.execute",
            &self.invocation.command,
            &input.cwd,
        );
        process.args = self.invocation.args.iter().cloned().chain(args).collect();
        process.env = self.invocation.env.clone();
        process.stdin = input.stdin;
        process.classify_failure = Some(Arc::new(classify_az_failure));
        process.not_found_detail = Some("Pull request not found.".to_string());
        process.timeout_ms = Some(input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
        process.max_output_bytes = input.max_output_bytes;
        (self.run)(process).await.map_err(|error| {
            let cause = VcsError::read(&error);
            AzureDevOpsCommandFailedError::from_vcs_error(
                AzureDevOpsCommandContext {
                    operation: "execute".to_string(),
                    command: "az".to_string(),
                    cwd: input.cwd.clone(),
                    argument_count: i64::try_from(input.args.len()).unwrap_or(i64::MAX),
                    cause: Some(error.to_string()),
                },
                &cause,
            )
        })
    }

    /// `executeJson`, returning the trimmed stdout.
    async fn execute_json(
        &self,
        cwd: &str,
        remote_url: Option<String>,
        args: Vec<String>,
    ) -> Result<String, AzureDevOpsCliError> {
        let mut args = args;
        args.extend(strings(&["--only-show-errors", "--output", "json"]));
        let result = self
            .execute(ExecuteInput {
                cwd: cwd.to_string(),
                args,
                remote_url,
                ..ExecuteInput::default()
            })
            .await?;
        Ok(js_trim(&result.stdout).to_string())
    }

    pub async fn list_pull_requests(
        &self,
        cwd: &str,
        head_selector: &str,
        source: Option<&SourceControlRefSelector>,
        state: &str,
        limit: Option<u64>,
        remote_url: Option<String>,
    ) -> Result<Vec<NormalizedAzureDevOpsPullRequestRecord>, AzureDevOpsCliError> {
        let branch = source_branch(head_selector, source);
        // az checks literal ref prefixes before constructing the request URL.
        let ref_prefix = ["refs/heads/", "refs/pull/", "refs/tags/"]
            .into_iter()
            .find(|prefix| branch.starts_with(prefix))
            .unwrap_or("");
        let mut args = strings(&["repos", "pr", "list", "--detect", "true", "--source-branch"]);
        // az puts this in the query string unescaped; a `#` would cut the request.
        args.push(format!(
            "{ref_prefix}{}",
            encode_uri_component(&branch[ref_prefix.len()..])
        ));
        args.push("--status".to_string());
        args.push(to_azure_status(state).to_string());
        args.push("--top".to_string());
        args.push(limit.unwrap_or(20).to_string());
        let raw = self.execute_json(cwd, remote_url, args).await?;
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        // `decodeAzureDevOpsPullRequestListJson`: a bare array, skipping rows that do not decode.
        let entries: Vec<Value> = serde_json::from_str(&raw).map_err(|error| {
            AzureDevOpsCliError::PullRequestListDecode(AzureDevOpsPullRequestListDecodeError {
                context: decode_context(cwd, &raw, error.to_string()),
            })
        })?;
        Ok(entries
            .into_iter()
            .filter_map(|entry| serde_json::from_value::<AzureDevOpsPullRequest>(entry).ok())
            .map(|pull_request| normalize_record(&pull_request))
            .collect())
    }

    pub async fn get_pull_request(
        &self,
        cwd: &str,
        reference: &str,
        remote_url: Option<String>,
    ) -> Result<NormalizedAzureDevOpsPullRequestRecord, AzureDevOpsCliError> {
        let mut args = strings(&["repos", "pr", "show", "--detect", "true", "--id"]);
        args.push(normalize_change_request_id(reference));
        let raw = self.execute_json(cwd, remote_url, args).await?;
        decode_single_json(&raw).map_err(|cause| {
            AzureDevOpsCliError::PullRequestDecode(AzureDevOpsPullRequestDecodeError {
                context: decode_context(cwd, &raw, cause),
            })
        })
    }

    pub async fn get_repository_clone_urls(
        &self,
        cwd: &str,
        repository: &str,
        remote_url: Option<String>,
    ) -> Result<AzureDevOpsRepositoryCloneUrls, AzureDevOpsCliError> {
        let repository = parse_repository_specifier(repository);
        let mut args = strings(&["repos", "show", "--detect", "true", "--repository"]);
        args.push(repository.name);
        if let Some(project) = repository.project {
            args.extend(["--project".to_string(), project]);
        }
        let raw = self.execute_json(cwd, remote_url, args).await?;
        decode_azure_dev_ops_json(&raw, "getRepositoryCloneUrls", cwd)
            .map(normalize_repository_clone_urls)
    }

    /// Project/organization permissions control visibility; `az repos create` has no flag.
    pub async fn create_repository(
        &self,
        cwd: &str,
        repository: &str,
    ) -> Result<AzureDevOpsRepositoryCloneUrls, AzureDevOpsCliError> {
        let repository = parse_repository_specifier(repository);
        let mut args = strings(&["repos", "create", "--detect", "true", "--name"]);
        args.push(repository.name);
        if let Some(project) = repository.project {
            args.extend(["--project".to_string(), project]);
        }
        let raw = self.execute_json(cwd, None, args).await?;
        decode_azure_dev_ops_json(&raw, "createRepository", cwd)
            .map(normalize_repository_clone_urls)
    }

    pub async fn create_pull_request(
        &self,
        input: CreatePullRequestInput,
    ) -> Result<(), AzureDevOpsCliError> {
        // A full ref keeps a branch named `@...` from reading as a file; az accepts either form.
        let branch = |name: &str| {
            if name.starts_with('@') {
                format!("refs/heads/{name}")
            } else {
                name.to_string()
            }
        };
        let (title, stdin) = text_option("--title", &input.title);
        let target = input
            .target
            .as_ref()
            .map_or(input.base_branch.as_str(), |target| &target.ref_name);
        let mut args = strings(&[
            "repos",
            "pr",
            "create",
            "--only-show-errors",
            "--detect",
            "true",
        ]);
        args.push(format!("--target-branch={}", branch(target)));
        args.push(format!(
            "--source-branch={}",
            branch(&source_branch(&input.head_selector, input.source.as_ref()))
        ));
        args.push(title);
        // Joined: az expands a separate `@file` value again, so a body of `@path` read that file.
        args.push(format!("--description=@{}", input.body_file));
        if input.draft == Some(true) {
            args.extend(strings(&["--draft", "true"]));
        }
        self.execute(ExecuteInput {
            cwd: input.cwd,
            args,
            remote_url: input.remote_url,
            stdin,
            ..ExecuteInput::default()
        })
        .await
        .map(drop)
    }

    pub async fn get_default_branch(
        &self,
        cwd: &str,
        repository: &str,
        remote_url: Option<String>,
    ) -> Result<Option<String>, AzureDevOpsCliError> {
        let repository = parse_repository_specifier(repository);
        let mut args = strings(&["repos", "show", "--detect", "true"]);
        // Joined so a name starting with `-` stays the option's value.
        args.push(format!("--repository={}", repository.name));
        if let Some(project) = repository.project {
            args.extend(["--project".to_string(), project]);
        }
        let raw = self.execute_json(cwd, remote_url, args).await?;
        decode_azure_dev_ops_json::<RawAzureDevOpsRepository>(&raw, "getDefaultBranch", cwd)
            .map(|repo| normalize_default_branch(repo.default_branch.as_deref()))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::process::node_child_process_spawner::to_platform_error;
    use serde_json::json;
    use std::sync::Mutex;

    type Calls = Arc<Mutex<Vec<SourceControlProcessInput>>>;

    /// A host with no remotes: these cases leave `--detect true` to az.
    fn cli(az: Vec<Result<String, Value>>) -> (AzureDevOpsCli, Calls) {
        let calls: Calls = Calls::default();
        let seen = calls.clone();
        let replies = Arc::new(Mutex::new(az.into_iter()));
        let run: RunProcess = Arc::new(move |input: SourceControlProcessInput| {
            let reply = if input.command == "git" {
                Ok(String::new())
            } else {
                seen.lock().unwrap().push(input);
                replies.lock().unwrap().next().unwrap()
            };
            Box::pin(async move {
                reply.map(|stdout| SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        });
        let invocation = azure_cli_invocation("linux", &HashMap::new(), &|_, _, _| None, &|_| None);
        (AzureDevOpsCli::make(run, invocation), calls)
    }

    fn ok(value: Value) -> Result<String, Value> {
        Ok(value.to_string())
    }

    fn last(calls: &Calls) -> SourceControlProcessInput {
        calls.lock().unwrap().last().unwrap().clone()
    }

    #[tokio::test]
    async fn parses_pull_request_view_output() {
        let (az, calls) = cli(vec![ok(json!({
            "pullRequestId": 42,
            "title": "Add Azure provider",
            "sourceRefName": "refs/heads/feature/source-control",
            "targetRefName": "refs/heads/main",
            "lastMergeSourceCommit": { "commitId": "a".repeat(40) },
            "status": "active",
            "creationDate": "2026-01-02T00:00:00.000Z",
            "closedDate": null,
            "_links": { "web": {
                "href": "https://dev.azure.com/acme/project/_git/repo/pullrequest/42",
            } },
        }))]);
        let result = az
            .get_pull_request(
                "/repo",
                "#42",
                Some("git@ssh.dev.azure.com:v3/acme/project/repo".to_string()),
            )
            .await
            .unwrap();
        assert_eq!(result.number, 42);
        assert_eq!(result.title, "Add Azure provider");
        assert_eq!(
            result.url,
            "https://dev.azure.com/acme/project/_git/repo/pullrequest/42"
        );
        assert_eq!(result.base_ref_name, "main");
        assert_eq!(result.head_ref_name, "feature/source-control");
        assert_eq!(result.head_sha, Some("a".repeat(40)));
        assert_eq!(result.state, "open");
        assert!(result.updated_at.is_some());
        assert!(!result.is_cross_repository);
        let call = last(&calls);
        let classify = call.classify_failure.unwrap();
        for (stderr, kind) in [
            ("Please run az login to setup account.", "authentication"),
            ("Please run 'az login' to setup account.", "authentication"),
            (
                "TF401180: The requested pull request was not found.",
                "not-found",
            ),
            (
                "ERROR: TF400733: The request has been canceled: Request was blocked due to exceeding usage of resource 'Global' in namespace 'User'.",
                "rate-limited",
            ),
        ] {
            assert_eq!(classify(stderr).as_deref(), Some(kind));
        }
        assert_eq!(call.operation, "AzureDevOpsCli.execute");
        assert_eq!(call.command, "az");
        assert_eq!(
            call.args,
            strings(&[
                "repos",
                "pr",
                "show",
                "--detect",
                "false",
                "--id",
                "42",
                "--only-show-errors",
                "--output",
                "json",
                "--organization",
                "https://dev.azure.com/acme",
            ])
        );
        assert_eq!(call.cwd, "/repo");
        assert_eq!(
            call.not_found_detail.as_deref(),
            Some("Pull request not found.")
        );
        assert_eq!(call.timeout_ms, Some(30_000));
    }

    #[tokio::test]
    async fn marks_a_pull_request_from_a_fork_as_cross_repository() {
        let (az, _) = cli(vec![ok(json!({
            "pullRequestId": 43,
            "title": "From a fork",
            "sourceRefName": "refs/heads/main",
            "targetRefName": "refs/heads/main",
            "status": "active",
            "forkSource": { "name": "refs/heads/main", "repository": { "name": "repo-fork" } },
        }))]);
        let result = az.get_pull_request("/repo", "43", None).await.unwrap();
        assert!(result.is_cross_repository);
    }

    #[tokio::test]
    async fn builds_a_web_url_from_the_rest_url() {
        let (az, _) = cli(vec![ok(json!({
            "pullRequestId": 863,
            "title": "Fix Azure link",
            "url": "https://dev.azure.com/saplyai/a8fe4088-ad76-4eda-aaaa-e3329713a097/_apis/git/repositories/16108a25-93a3-4eff-b77d-85e894ee0fe4/pullRequests/863",
            "repository": { "name": "CV-engine", "project": { "name": "CV-engine" } },
            "sourceRefName": "refs/heads/feature/azure-pr-link",
            "targetRefName": "refs/heads/main",
            "status": "active",
        }))]);
        let result = az.get_pull_request("/repo", "863", None).await.unwrap();
        assert_eq!(
            result.url,
            "https://dev.azure.com/saplyai/CV-engine/_git/CV-engine/pullrequest/863"
        );
    }

    fn repository() -> Value {
        json!({
            "name": "repo",
            "webUrl": "https://dev.azure.com/acme/project/_git/repo",
            "remoteUrl": "https://dev.azure.com/acme/project/_git/repo",
            "sshUrl": "git@ssh.dev.azure.com:v3/acme/project/repo",
            "project": { "name": "project" },
        })
    }

    #[tokio::test]
    async fn reads_repository_clone_urls() {
        let (az, _) = cli(vec![ok(repository())]);
        let result = az
            .get_repository_clone_urls("/repo", "repo", None)
            .await
            .unwrap();
        assert_eq!(result.name_with_owner, "project/repo");
        assert_eq!(result.url, "https://dev.azure.com/acme/project/_git/repo");
        assert_eq!(result.ssh_url, "git@ssh.dev.azure.com:v3/acme/project/repo");
    }

    #[tokio::test]
    async fn looks_up_a_project_repository_path() {
        let (az, calls) = cli(vec![ok(repository())]);
        az.get_repository_clone_urls("/somewhere", "project/repo", None)
            .await
            .unwrap();
        assert_eq!(
            last(&calls).args,
            strings(&[
                "repos",
                "show",
                "--detect",
                "true",
                "--repository",
                "repo",
                "--project",
                "project",
                "--only-show-errors",
                "--output",
                "json",
            ])
        );
    }

    #[tokio::test]
    async fn percent_encodes_the_source_branch() {
        let (az, calls) = cli(vec![ok(json!([])); 4]);
        let source_argument = |calls: &Calls| {
            let args = last(calls).args;
            let index = args
                .iter()
                .position(|arg| arg == "--source-branch")
                .unwrap();
            args[index + 1].clone()
        };
        az.list_pull_requests(
            "/somewhere",
            "user/feat/1-(#2)-slug",
            None,
            "open",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(source_argument(&calls), "user%2Ffeat%2F1-(%232)-slug");
        for prefix in ["refs/heads/", "refs/pull/", "refs/tags/"] {
            let source = SourceControlRefSelector {
                ref_name: format!("{prefix}user/feat/1-(#2)-slug"),
                owner: None,
                repository: None,
            };
            az.list_pull_requests("/somewhere", "fallback", Some(&source), "open", None, None)
                .await
                .unwrap();
            assert_eq!(
                source_argument(&calls),
                format!("{prefix}user%2Ffeat%2F1-(%232)-slug")
            );
        }
    }

    #[tokio::test]
    async fn sends_a_title_that_looks_like_a_path_as_text() {
        let (az, calls) = cli(vec![ok(json!({})); 3]);
        let input = |title: &str, draft| CreatePullRequestInput {
            cwd: "/somewhere".to_string(),
            base_branch: "main".to_string(),
            head_selector: "feature".to_string(),
            title: title.to_string(),
            body_file: "/tmp/body.md".to_string(),
            draft,
            ..CreatePullRequestInput::default()
        };
        for title in ["@notes.txt", "a=@notes.txt"] {
            az.create_pull_request(input(title, None)).await.unwrap();
            let call = last(&calls);
            let reads_notes = call.args.iter().any(|arg| {
                let value = if arg.starts_with('@') {
                    arg.as_str()
                } else {
                    arg.split_once('=').map_or(arg.as_str(), |(_, value)| value)
                };
                (arg.starts_with('@') || arg.contains('=')) && value == "@notes.txt"
            });
            assert!(!reads_notes);
            assert_eq!(
                call.stdin,
                title.starts_with('@').then(|| title.to_string())
            );
            assert!(
                call.args
                    .contains(&"--description=@/tmp/body.md".to_string())
            );
        }
        az.create_pull_request(input("Draft", Some(true)))
            .await
            .unwrap();
        assert!(last(&calls).args.join(" ").contains("--draft true"));
    }

    async fn failure(cwd: &str, cause: Value) -> AzureDevOpsCliError {
        let (az, _) = cli(vec![Err(cause)]);
        az.execute(ExecuteInput {
            cwd: cwd.to_string(),
            args: strings(&["repos", "list"]),
            ..ExecuteInput::default()
        })
        .await
        .unwrap_err()
    }

    #[tokio::test]
    async fn keeps_upstream_details_out_of_messages() {
        let cause = json!({ "_tag": "VcsProcessExitError", "detail": "sensitive-upstream-detail" });
        let error = failure("/repo", cause.clone()).await;
        assert!(!error.message().contains("sensitive-upstream-detail"));
        let AzureDevOpsCliError::CommandFailed(failed) = error else {
            panic!("expected a command failure");
        };
        assert_eq!(failed.context.operation, "execute");
        assert_eq!(failed.context.command, "az");
        assert_eq!(failed.context.cwd, "/repo");
        assert_eq!(failed.context.argument_count, 2);
        assert_eq!(failed.detail(), "Azure DevOps CLI command failed.");
        assert_eq!(failed.context.cause, Some(cause.to_string()));
    }

    #[tokio::test]
    async fn does_not_report_a_missing_working_directory_as_a_missing_cli() {
        let cause = json!({
            "_tag": "VcsProcessSpawnError",
            "cause": {
                "_tag": "PlatformError",
                "reason": {
                    "_tag": "NotFound",
                    "module": "FileSystem",
                    "method": "access",
                    "pathOrDescriptor": "/missing/repo",
                    "syscall": "access",
                },
            },
        });
        let error = failure("/missing/repo", cause).await;
        assert_eq!(error.tag(), "AzureDevOpsCommandFailedError");
    }

    #[tokio::test]
    async fn reports_a_missing_cli() {
        let cause = |reason: &str| {
            let error = std::io::Error::from(std::io::ErrorKind::NotFound);
            let mut cause = to_platform_error("spawn", &error, "az", &strings(&["repos", "list"]));
            cause["reason"]["_tag"] = json!(reason);
            json!({ "_tag": "VcsProcessSpawnError", "cause": cause })
        };
        let error = failure("/repo", cause("NotFound")).await;
        assert_eq!(error.tag(), "AzureDevOpsCliUnavailableError");
        let error = failure("/repo", cause("PermissionDenied")).await;
        assert_eq!(error.tag(), "AzureDevOpsCommandFailedError");
    }

    #[tokio::test]
    async fn preserves_rate_limit_failures() {
        let cause = json!({ "_tag": "VcsProcessExitError", "failureKind": "rate-limited" });
        let error = failure("/repo", cause).await;
        assert_eq!(error.tag(), "AzureDevOpsCliRateLimitError");
    }

    const LAUNCHER: &str = "C:\\Program Files\\Microsoft SDKs\\Azure\\CLI2\\wbin\\az.cmd";
    const INTERPRETER: &str = "C:\\Program Files\\Microsoft SDKs\\Azure\\CLI2\\python.exe";

    fn invocation_for(platform: &str, install: Option<AzureCliInstall>) -> AzureCliInvocation {
        let env = HashMap::from([("PATH".to_string(), "C:\\tools".to_string())]);
        azure_cli_invocation(
            platform,
            &env,
            &|_, _, _| Some(LAUNCHER.to_string()),
            &|_| install.clone(),
        )
    }

    fn msi() -> AzureCliInstall {
        AzureCliInstall {
            interpreter: INTERPRETER.to_string(),
            installer: "MSI".to_string(),
        }
    }

    #[test]
    fn runs_the_interpreter_in_utf8_mode() {
        let invocation = invocation_for("win32", Some(msi()));
        assert_eq!(invocation.command, INTERPRETER);
        assert_eq!(
            invocation.args,
            strings(&["-X", "utf8", "-IBm", "azure.cli"])
        );
        assert_eq!(
            invocation.env,
            Some(HashMap::from([(
                "AZ_INSTALLER".to_string(),
                Some("MSI".to_string())
            )]))
        );
    }

    #[test]
    fn keeps_the_launcher_when_unrecognized_or_off_windows() {
        for invocation in [
            invocation_for("win32", None),
            invocation_for("linux", Some(msi())),
        ] {
            assert_eq!(invocation.command, "az");
            assert!(invocation.args.is_empty());
            assert_eq!(invocation.env, None);
        }
    }

    const ORIGIN: &str = "https://dev.azure.com/acme/Project/_git/Repo";

    fn show() -> Vec<String> {
        strings(&["repos", "show", "--detect", "true"])
    }

    #[test]
    fn scopes_commands_to_their_supported_arguments() {
        let cases: [(&[&str], &[&str]); 6] = [
            (
                &["repos", "show"],
                &["--project=Project", "--repository=Repo"],
            ),
            (
                &["repos", "create", "--name", "New"],
                &["--project=Project"],
            ),
            (
                &["repos", "pr", "list"],
                &["--project=Project", "--repository=Repo"],
            ),
            (
                &["repos", "pr", "create"],
                &["--project=Project", "--repository=Repo"],
            ),
            (&["repos", "pr", "show", "--id", "42"], &[]),
            (&["devops", "invoke", "--area", "git"], &[]),
        ];
        for (command, scope) in cases {
            let mut args = strings(command);
            args.extend(strings(&["--detect", "true"]));
            let mut expected = strings(command);
            expected.extend(strings(&[
                "--detect",
                "false",
                "--organization",
                "https://dev.azure.com/acme",
            ]));
            expected.extend(strings(scope));
            assert_eq!(scope_azure_cli_args(&args, ORIGIN), expected);
        }
    }

    #[test]
    fn reads_the_organization_of_each_remote_form() {
        for (url, organization) in [
            (
                "https://dev.azure.com/acme/My%20Project/_git/My%20Repo",
                "https://dev.azure.com/acme",
            ),
            (
                "https://user@dev.azure.com/acme/My%20Project/_git/My%20Repo",
                "https://dev.azure.com/acme",
            ),
            (
                "https://acme.visualstudio.com/DefaultCollection/My%20Project/_git/My%20Repo",
                "https://acme.visualstudio.com",
            ),
            (
                "https://acme.visualstudio.com/My%20Project/_git/My%20Repo",
                "https://acme.visualstudio.com",
            ),
            (
                "git@ssh.dev.azure.com:v3/acme/My%20Project/My%20Repo",
                "https://dev.azure.com/acme",
            ),
            (
                "ssh://git@ssh.dev.azure.com:22/v3/acme/My%20Project/My%20Repo",
                "https://dev.azure.com/acme",
            ),
            (
                "git@vs-ssh.visualstudio.com:v3/acme/My%20Project/My%20Repo",
                "https://acme.visualstudio.com",
            ),
        ] {
            assert_eq!(
                scope_azure_cli_args(&show(), url),
                strings(&[
                    "repos",
                    "show",
                    "--detect",
                    "false",
                    "--organization",
                    organization,
                    "--project=My Project",
                    "--repository=My Repo",
                ])
            );
        }
    }

    #[test]
    fn joins_names_starting_with_a_dash() {
        let scoped = scope_azure_cli_args(
            &strings(&["repos", "pr", "list", "--detect", "true"]),
            "https://dev.azure.com/acme/-Project/_git/-Repo",
        );
        assert!(scoped.contains(&"--project=-Project".to_string()));
        assert!(scoped.contains(&"--repository=-Repo".to_string()));
    }

    #[test]
    fn keeps_the_callers_project_and_repository() {
        let selections: [&[&str]; 3] = [
            &["--project", "Chosen", "--repository", "Chosen"],
            &["-p", "Chosen", "-r", "Chosen"],
            &["--repository=Chosen", "--project", "Chosen"],
        ];
        for selection in selections {
            let mut args = strings(&["repos", "show"]);
            args.extend(strings(selection));
            args.extend(strings(&["--detect", "true"]));
            let mut expected = strings(&["repos", "show"]);
            expected.extend(strings(selection));
            expected.extend(strings(&[
                "--detect",
                "false",
                "--organization",
                "https://dev.azure.com/acme",
            ]));
            assert_eq!(scope_azure_cli_args(&args, ORIGIN), expected);
        }
    }

    #[test]
    fn leaves_args_to_az_without_a_scope() {
        let cases: [(&[&str], &str); 10] = [
            (&["account", "show", "--detect", "true"], ORIGIN),
            (&["repos", "show"], ORIGIN),
            (&["repos", "show", "--detect", "false"], ORIGIN),
            (
                &[
                    "repos",
                    "show",
                    "--detect",
                    "true",
                    "--org",
                    "https://dev.azure.com/explicit",
                ],
                ORIGIN,
            ),
            (
                &["repos", "show", "--detect", "true"],
                "https://github.com/acme/repo",
            ),
            (
                &["repos", "show", "--detect", "true"],
                "https://dev.azure.com/acme",
            ),
            (
                &["repos", "show", "--detect", "true"],
                "https://dev.azure.com/acme/%XX/_git/Repo",
            ),
            (
                &["repos", "show", "--detect", "true"],
                "git@ssh.dev.azure.com:v4/acme/Project/Repo",
            ),
            (
                &["repos", "show", "--detect", "true"],
                "git@vs-ssh.visualstudio.com:v3/acme.invalid/Project/Repo",
            ),
            (
                &["repos", "show", "--detect", "true"],
                "https://dev.azure.com/acme/Project/_git/%40.env",
            ),
        ];
        for (args, url) in cases {
            assert_eq!(scope_azure_cli_args(&strings(args), url), strings(args));
        }
    }

    #[test]
    fn picks_the_scoping_remote() {
        let remotes = |entries: &[(&str, &str)]| {
            entries
                .iter()
                .map(|(name, url)| format!("{name}\t{url} (fetch)\n{name}\tpush-url (push)\n"))
                .collect::<String>()
        };
        let azure = |name: &str| format!("https://dev.azure.com/{name}/P/_git/R");
        let (upstream, origin, zebra, alpha) = (
            azure("upstream"),
            azure("origin"),
            azure("zebra"),
            azure("alpha"),
        );
        let github = "https://github.com/acme/repo";
        assert_eq!(
            primary_remote_url(&remotes(&[("upstream", &upstream), ("origin", &origin)])),
            Some(origin.clone())
        );
        assert_eq!(
            primary_remote_url(&remotes(&[
                ("github", github),
                ("zebra", &zebra),
                ("alpha", &alpha)
            ])),
            Some(zebra.clone())
        );
        assert_eq!(
            primary_remote_url(&remotes(&[("upstream", &upstream), ("origin", github)])),
            Some(github.to_string())
        );
        assert_eq!(primary_remote_url(""), None);
        assert_eq!(
            primary_remote_url(&format!("origin\t{origin} (fetch)")),
            None
        );
    }
}
