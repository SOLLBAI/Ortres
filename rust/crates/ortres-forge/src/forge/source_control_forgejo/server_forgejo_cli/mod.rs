#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/source-control-forgejo/src/server/ForgejoCli.ts`
//! lines 1-494 (part 1 of the split; `authenticateFj` at line 495+ and the
//! returned service object are later parts).
//!
//! Effect services become plain Rust: `SourceControlHost` is the existing
//! trait in `crate::server_source_control_host`, `Semaphore(1)` is a tokio
//! `Mutex<()>`, the `authenticated` map is a `Mutex<HashMap>`, `Config`
//! XDG/APPDATA is read from the injected `ForgejoKeysConfig`, `HttpClient`
//! is `reqwest` (already an ortresd dependency) with manual redirects, and
//! `decodeJsonResult` from `schemaJson.ts` is a local `serde_json` decode
//! (its `Result` failure is `None` here, matching every call site's
//! `Result.isFailure -> []/error` handling).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex as AsyncMutex;

pub use crate::server_source_control_host::{
    SourceControlHost, SourceControlProcessInput, SourceControlProcessOutput,
};

#[path = "authenticate_fj.rs"]
pub mod authenticate_fj;

/// A Gitea list page can hold 50 pull request bodies; CLI output is otherwise capped at 1 MB.
pub const API_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `Schema.encodeEffect(Schema.fromJsonString(Schema.Unknown))`: any value -> JSON string.
pub fn encode_api_body(value: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string(value)
}

/// Browser-safe `URL` parse used by `parseForgejoRemote`/`requestFj`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub href: String,
    pub origin: String,
    pub protocol: String,
    pub host: String,
    pub hostname: String,
    pub pathname: String,
    pub username: String,
    pub password: String,
}

/// Minimal `https?|ssh://` URL parse mirroring the WHATWG fields the TS
/// reads (`host`, `hostname`, `protocol`, `pathname`, `origin`,
/// `username`/`password`). Returns `None` where `new URL` throws.
fn parse_url(value: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ssh" | "git") && scheme.is_empty() {
        return None;
    }
    // Authority ends at first / ? #
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    if hostport.is_empty() {
        return None;
    }
    let (username, password) = match userinfo {
        Some(u) => match u.split_once(':') {
            Some((user, pass)) => (user.to_owned(), pass.to_owned()),
            None => (u.to_owned(), String::new()),
        },
        None => (String::new(), String::new()),
    };
    let hostname = hostport
        .strip_prefix('[')
        .and_then(|h| h.split(']').next())
        .map(str::to_owned)
        .unwrap_or_else(|| hostport.rsplit(':').nth(1).unwrap_or(hostport).to_owned());
    if hostname.is_empty() {
        return None;
    }
    let pathname = match rest[auth_end..].find(['?', '#']) {
        Some(i) => &rest[auth_end..auth_end + i],
        None => &rest[auth_end..],
    };
    let pathname = if pathname.is_empty() { "/" } else { pathname };
    let origin = format!("{scheme}://{hostport}");
    Some(ParsedUrl {
        href: value.to_owned(),
        origin,
        protocol: format!("{scheme}:"),
        host: hostport.to_owned(),
        hostname,
        pathname: pathname.to_owned(),
        username,
        password,
    })
}

/// Resolves `path` against `from` like `URL.parse(path, from)`.
fn resolve_url(path: &str, from: &str) -> Option<ParsedUrl> {
    if let Some(parsed) = parse_url(path) {
        return Some(parsed);
    }
    let base = parse_url(from)?;
    if let Some(stripped) = path.strip_prefix("//") {
        return parse_url(&format!(
            "{}://{}",
            base.protocol.trim_end_matches(':'),
            stripped
        ));
    }
    let absolute = if let Some(rest) = path.strip_prefix('/') {
        format!("{}/{rest}", base.origin)
    } else {
        // Relative to base pathname's directory.
        let dir_end = base.pathname.rfind('/').map(|i| i + 1).unwrap_or(1);
        format!("{}{}{path}", base.origin, &base.pathname[..dir_end])
    };
    parse_url(&normalize_dot_segments(&absolute))
}

fn normalize_dot_segments(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let Some(slash) = rest.find('/') else {
        return url.to_owned();
    };
    let (authority, path) = rest.split_at(slash);
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = format!("{scheme}://{authority}/{}", segments.join("/"));
    if path.ends_with('/') && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// `ForgejoCliError` tagged error (lines 26-43).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgejoCliError {
    #[serde(rename = "_tag")]
    pub tag: &'static str,
    pub command: String,
    pub cwd: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_facing_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl ForgejoCliError {
    pub fn new(command: &str, cwd: &str, detail: &str) -> Self {
        Self {
            tag: "ForgejoCliError",
            command: command.to_owned(),
            cwd: cwd.to_owned(),
            detail: detail.to_owned(),
            user_facing_detail: None,
            reason: None,
            http_status: None,
            cause: None,
        }
    }
    pub fn with_reason(mut self, reason: &str) -> Self {
        self.reason = Some(reason.to_owned());
        self
    }
    pub fn with_cause(mut self, cause: impl std::fmt::Display) -> Self {
        self.cause = Some(cause.to_string());
        self
    }
    pub fn with_http_status(mut self, status: i64) -> Self {
        self.http_status = Some(status);
        self
    }
}

impl std::fmt::Display for ForgejoCliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} failed in {}: {}",
            self.command, self.cwd, self.detail
        )
    }
}

impl std::error::Error for ForgejoCliError {}

/// `GtAuthStatusRowSchema` (lines 45-52).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GtAuthStatusRow {
    pub host: String,
    pub user: String,
    pub active: bool,
    #[serde(default)]
    pub credential_available: Option<bool>,
    #[serde(default)]
    pub verified: Option<Option<bool>>,
    #[serde(default)]
    pub error: Option<Option<String>>,
}

/// `ForgejoLogin` (lines 54-62). `default` is a Rust keyword, hence `is_default` with rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgejoLogin {
    pub name: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub user: String,
    #[serde(rename = "default")]
    pub is_default: bool,
}

/// `parseForgejoLogins` (lines 64-81): decode failure -> `[]`.
pub fn parse_forgejo_logins(raw: &str) -> Vec<ForgejoLogin> {
    let rows: Vec<GtAuthStatusRow> = match serde_json::from_str(raw) {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    rows.into_iter()
        .map(|row| {
            let valid = match (row.verified, row.credential_available) {
                (None, None) => None,
                (verified, credential) => {
                    let credential_ok = credential.unwrap_or(true);
                    let verified_ok = match verified {
                        None | Some(None) => true,
                        Some(Some(v)) => v,
                    };
                    Some(credential_ok && verified_ok)
                }
            };
            ForgejoLogin {
                name: if !row.user.is_empty() {
                    format!("{}@{}", row.user, row.host)
                } else {
                    row.host.clone()
                },
                url: row.host.clone(),
                ssh_host: None,
                valid,
                error: row.error.flatten().filter(|e| !e.is_empty()),
                user: row.user.clone(),
                is_default: row.active,
            }
        })
        .collect()
}

/// `ForgejoKeysSchema` (lines 83-92).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ForgejoKeys {
    pub hosts: HashMap<String, ForgejoKeyEntry>,
    #[serde(default)]
    pub aliases: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ForgejoKeyEntry {
    #[serde(rename = "type")]
    pub entry_type: String,
    pub token: String,
}

/// `parseForgejoKeys = decodeJsonResult(ForgejoKeysSchema)`.
pub fn parse_forgejo_keys(raw: &str) -> Option<ForgejoKeys> {
    let keys: ForgejoKeys = serde_json::from_str(raw).ok()?;
    if keys
        .hosts
        .values()
        .any(|entry| entry.entry_type != "Application" && entry.entry_type != "OAuth")
    {
        return None;
    }
    Some(keys)
}

/// `ForgejoKeysConfig`: `XDG_DATA_HOME` / `APPDATA` optional strings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgejoKeysConfig {
    pub data_home: Option<String>,
    pub app_data: Option<String>,
}

impl ForgejoKeysConfig {
    pub fn from_env() -> Self {
        Self {
            data_home: std::env::var("XDG_DATA_HOME").ok(),
            app_data: std::env::var("APPDATA").ok(),
        }
    }
}

/// Input of `forgejoKeysPaths` (`platform`, `home`, `dataHome?`, `appData?`).
#[derive(Debug, Clone)]
pub struct ForgejoKeysPathsInput {
    pub platform: String,
    pub home: String,
    pub data_home: Option<String>,
    pub app_data: Option<String>,
}

/// `forgejoKeysPaths` (lines 96-131). Explicit platform layouts via
/// segment joins, independent of this process's platform (NodePath.win32
/// for win32, NodePath.posix-style joins otherwise).
pub fn forgejo_keys_paths(input: &ForgejoKeysPathsInput) -> Vec<PathBuf> {
    if input.platform == "darwin" {
        return ["forgejo-cli", "Cyborus"]
            .iter()
            .map(|org| {
                PathBuf::from(&input.home)
                    .join("Library")
                    .join("Application Support")
                    .join(format!("{org}.forgejo-cli"))
                    .join("keys.json")
            })
            .collect();
    }
    if input.platform == "win32" {
        let base = input
            .app_data
            .clone()
            .unwrap_or_else(|| win32_join(&[&input.home, "AppData", "Roaming"]));
        return ["forgejo-cli", "Cyborus"]
            .iter()
            .map(|org| {
                PathBuf::from(win32_join(&[
                    &base,
                    org,
                    "forgejo-cli",
                    "data",
                    "keys.json",
                ]))
            })
            .collect();
    }
    let base = match &input.data_home {
        Some(home) if Path::new(home).is_absolute() => PathBuf::from(home),
        _ => PathBuf::from(&input.home).join(".local").join("share"),
    };
    vec![base.join("forgejo-cli").join("keys.json")]
}

fn win32_join(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts {
        let part = part.trim_matches('\\');
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\\');
        }
        out.push_str(part);
    }
    out
}

/// `ForgejoRepositoryInput` (lines 133-139).
#[derive(Debug, Clone, Default)]
pub struct ForgejoRepositoryInput {
    pub cwd: String,
    pub repository: Option<String>,
    pub reference: Option<String>,
    pub host: Option<String>,
}

/// `ForgejoRepository` (lines 141-147).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgejoRepository {
    pub command: Option<String>,
    pub login: String,
    pub user: Option<String>,
    pub repository: String,
    pub base_url: String,
}

/// `ForgejoApiInput` (lines 149-153) extends `ForgejoRepositoryInput`.
#[derive(Debug, Clone)]
pub struct ForgejoApiInput {
    pub base: ForgejoRepositoryInput,
    pub path: String,
    pub method: Option<String>,
    pub body: Option<Value>,
}

/// `parseForgejoRemote` URL/SCP rules (lines 185-209).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgejoRemote {
    pub host: String,
    pub hostname: String,
    pub ssh: bool,
    pub path: String,
}

pub fn parse_forgejo_remote(value: &str) -> Option<ForgejoRemote> {
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("ssh://")
    {
        let url = parse_url(value)?;
        let path = url
            .pathname
            .trim_matches('/')
            .trim_end_matches(".git")
            .to_owned();
        let path = path.strip_suffix(".git").unwrap_or(&path).to_owned();
        return Some(ForgejoRemote {
            host: url.host.to_lowercase(),
            hostname: url.hostname.to_lowercase(),
            ssh: url.protocol == "ssh:",
            path,
        });
    }
    // SCP-like: ^(?:[^@/]+@)?([^:/]+):([^/].*)$
    let after_user = match value.find('@') {
        Some(at) if !value[..at].contains('/') && !value[..at].contains(':') => &value[at + 1..],
        _ => value,
    };
    let (host, rest) = after_user.split_once(':')?;
    if host.is_empty() || rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    let path = rest.strip_suffix(".git").unwrap_or(rest).to_owned();
    Some(ForgejoRemote {
        host: host.to_lowercase(),
        hostname: host.to_lowercase(),
        ssh: true,
        path,
    })
}

/// `matchForgejoLogin` (lines 211-249).
pub fn match_forgejo_login(
    logins: &[ForgejoLogin],
    remote: &ForgejoRemote,
    requested_host: Option<&str>,
    host_only: bool,
) -> Option<ForgejoLogin> {
    // Dedup by name, first wins (Map insertion semantics).
    let mut by_name: Vec<ForgejoLogin> = Vec::new();
    let mut seen_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let requested = requested_host.map(str::to_lowercase);
    for login in logins {
        if !seen_names.insert(login.name.as_str()) {
            continue;
        }
        let Some(url) = parse_forgejo_remote(&login.url) else {
            continue;
        };
        if let Some(req) = &requested
            && &url.host != req
        {
            continue;
        }
        let matched = if remote.ssh {
            login.ssh_host.as_deref().map(str::to_lowercase).as_deref()
                == Some(remote.host.as_str())
                || login.ssh_host.as_deref().map(str::to_lowercase).as_deref()
                    == Some(remote.hostname.as_str())
                || url.hostname == remote.hostname
        } else {
            url.host == remote.host
                && ((host_only && remote.path.is_empty())
                    || url.path.is_empty()
                    || remote.path == url.path
                    || remote.path.starts_with(&format!("{}/", url.path)))
        };
        if matched {
            by_name.push(login.clone());
        }
    }
    let mut matches = by_name;
    if !remote.ssh && !remote.path.is_empty() {
        // A root login matches every path on its host; the instance mounted deepest owns the remote.
        let depth = |login: &ForgejoLogin| {
            parse_forgejo_remote(&login.url)
                .map(|u| u.path.len())
                .unwrap_or(0)
        };
        let deepest = matches.iter().map(&depth).max().unwrap_or(0);
        matches.retain(|login| depth(login) == deepest);
    }
    if matches.len() == 1 {
        return matches.into_iter().next();
    }
    let same_url: std::collections::HashSet<&str> =
        matches.iter().map(|l| l.url.as_str()).collect();
    if same_url.len() == 1 {
        return matches.into_iter().find(|l| l.is_default);
    }
    None
}

/// `ForgejoCli` service (lines 155-183, `make` at 256+ in this part).
/// Effect service -> struct with injected host/config; `execute`,
/// `list_logins`, `read_keys` mirror the TS closures of lines 1-494.
pub struct ForgejoCli {
    process: Arc<dyn SourceControlHost>,
    keys_config: ForgejoKeysConfig,
    pub(in crate::forge::source_control_forgejo) platform: String,
    pub(in crate::forge::source_control_forgejo) home: String,
    http: reqwest::Client,
    authenticated: Arc<Mutex<HashMap<String, (String, u128)>>>,
}

/// `execute` input (the service `execute` signature, lines 158-166).
#[derive(Debug, Clone, Default)]
pub struct ForgejoExecuteInput {
    pub command: Option<String>,
    pub cwd: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
    pub allow_non_zero_exit: Option<bool>,
}

impl ForgejoCli {
    /// `make` (ForgejoKeysConfig suspension + host/fileSystem/httpClient wiring).
    pub fn make(process: Arc<dyn SourceControlHost>, keys_config: ForgejoKeysConfig) -> Self {
        Self {
            process,
            platform: ortres_shared::host_process::platform().to_owned(),
            home: ortres_shared::host_process::home_directory(),
            keys_config,
            http: ortres_provider::outbound_client::client(),
            authenticated: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// `execute`: spawn errors -> `missing-cli`; auth exit failures ->
    /// `authentication`; `cause` is only carried for non-`fj` commands.
    pub async fn execute(
        &self,
        input: ForgejoExecuteInput,
    ) -> Result<SourceControlProcessOutput, ForgejoCliError> {
        let command = input.command.clone().unwrap_or_else(|| "gt".to_owned());
        let result = self
            .process
            .run(SourceControlProcessInput {
                operation: "ForgejoCli.execute".to_owned(),
                command: command.clone(),
                args: input.args.clone(),
                cwd: input.cwd.clone(),
                spawn_cwd: None,
                stdin: input.stdin.clone(),
                on_stdout_chunk: None,
                env: None,
                allow_non_zero_exit: input.allow_non_zero_exit,
                timeout_ms: Some(input.timeout_ms.unwrap_or(30_000)),
                max_output_bytes: input.max_output_bytes,
                output_mode: None,
                append_truncation_marker: None,
                classify_failure: None,
                concurrency: None,
                not_found_detail: None,
            })
            .await;
        result.map_err(|cause| {
            let tag = cause.get("_tag").and_then(Value::as_str).unwrap_or("").to_owned();
            let mut error = ForgejoCliError::new(&command, &input.cwd, "");
            if command != "fj" {
                error = error.with_cause(serde_json::to_string(&cause).unwrap_or_default());
            }
            if tag == "VcsProcessSpawnError" {
                error.reason = Some("missing-cli".to_owned());
                error.detail = "Install Forgejo CLI (`fj` 0.6 or later) or Gitea CLI (`gt`) and retry.".to_owned();
            } else if tag == "VcsProcessExitError" && cause.get("failureKind").and_then(Value::as_str) == Some("authentication") {
                error.reason = Some("authentication".to_owned());
                error.detail = "Authenticate this server with `fj auth login`, `fj auth add-token`, or `gt auth login`.".to_owned();
            } else {
                error.detail = "Forgejo CLI command failed.".to_owned();
            }
            error
        })
    }

    /// `readKeys` (lines 294-336).
    pub async fn read_keys(&self, cwd: &str) -> Result<ForgejoKeys, ForgejoCliError> {
        for path in forgejo_keys_paths(&ForgejoKeysPathsInput {
            platform: self.platform.clone(),
            home: self.home.clone(),
            data_home: self.keys_config.data_home.clone(),
            app_data: self.keys_config.app_data.clone(),
        }) {
            if !path.exists() {
                let _ = cwd;
                continue;
            }
            let raw = match std::fs::read_to_string(&path) {
                Ok(raw) => raw,
                Err(_) => {
                    return Err(ForgejoCliError::new(
                        "fj",
                        cwd,
                        "Could not read fj authentication storage.",
                    )
                    .with_reason("authentication"));
                }
            };
            return parse_forgejo_keys(&raw).ok_or_else(|| {
                ForgejoCliError::new(
                    "fj",
                    cwd,
                    "fj authentication storage is invalid. Authenticate again with fj.",
                )
                .with_reason("authentication")
            });
        }
        Ok(ForgejoKeys {
            hosts: HashMap::new(),
            aliases: Some(HashMap::new()),
        })
    }

    /// `publicLogins` (lines 338-358, internal helper of this part).
    pub fn public_logins(keys: &ForgejoKeys, remote_url: Option<&str>) -> Vec<ForgejoLogin> {
        let remote = remote_url.and_then(parse_forgejo_remote);
        let mut out = Vec::new();
        for host in keys.hosts.keys() {
            let Some(url) = parse_forgejo_remote(&format!("https://{host}")) else {
                continue;
            };
            // fj drops URL mounts during whoami and OAuth renewal; gt supports them.
            if !url.path.is_empty() {
                continue;
            }
            // fj omits the scheme in storage. Only an explicit matching HTTP remote opts into HTTP.
            let scheme = match &remote {
                Some(remote)
                    if !remote.ssh
                        && remote.host == url.host
                        && remote_url
                            .is_some_and(|u| u.to_ascii_lowercase().starts_with("http://")) =>
                {
                    "http"
                }
                _ => "https",
            };
            let login = ForgejoLogin {
                name: host.clone(),
                url: format!("{scheme}://{host}"),
                ssh_host: None,
                valid: None,
                error: None,
                user: String::new(),
                is_default: false,
            };
            let mut aliases: Vec<ForgejoLogin> = keys
                .aliases
                .as_ref()
                .map(|aliases| {
                    aliases
                        .iter()
                        .filter(|(_, target)| *target == host)
                        .map(|(alias, _)| ForgejoLogin {
                            ssh_host: Some(alias.clone()),
                            ..login.clone()
                        })
                        .collect()
                })
                .unwrap_or_default();
            if aliases.is_empty() {
                aliases.push(login);
            }
            out.extend(aliases);
        }
        out
    }

    /// `listLogins` (lines 360-381).
    pub async fn list_logins(
        &self,
        cwd: &str,
        command: &str,
        remote_url: Option<&str>,
    ) -> Result<Vec<ForgejoLogin>, ForgejoCliError> {
        if command == "fj" {
            match self.read_keys(cwd).await {
                Ok(keys) => return Ok(Self::public_logins(&keys, remote_url)),
                Err(failure) => {
                    // Stale credentials from an uninstalled fj must not disable an available gt login.
                    let available = self
                        .execute(ForgejoExecuteInput {
                            command: Some("fj".to_owned()),
                            cwd: cwd.to_owned(),
                            args: vec!["version".to_owned()],
                            ..Default::default()
                        })
                        .await;
                    if let Err(error) = available
                        && error.reason.as_deref() == Some("missing-cli")
                    {
                        return Ok(Vec::new());
                    }
                    return Err(failure);
                }
            }
        }
        let output = self
            .execute(ForgejoExecuteInput {
                cwd: cwd.to_owned(),
                args: vec![
                    "auth".to_owned(),
                    "status".to_owned(),
                    "--json".to_owned(),
                    "host,user,active,credential_available".to_owned(),
                ],
                ..Default::default()
            })
            .await?;
        Ok(parse_forgejo_logins(&output.stdout))
    }

    /// `requestFj` (lines 383-493): same-origin API requests with manual
    /// redirect following (max 5 hops), token never leaves the API base.
    pub async fn request_fj(
        &self,
        cwd: &str,
        base_url: &str,
        token: &str,
        path: &str,
        method: Option<&str>,
        body: Option<&str>,
    ) -> Result<SourceControlProcessOutput, ForgejoCliError> {
        let request_fj_inner = async {
            let base = parse_url(&format!("{base_url}/api/v1/"))
                .ok_or_else(|| ForgejoCliError::new("fj", cwd, "Invalid Forgejo API path."))?;
            let api_url = |candidate: &str, from: &str| -> Option<ParsedUrl> {
                let url = resolve_url(candidate, from)?;
                (url.origin == base.origin
                    && url.pathname.starts_with(&base.pathname)
                    && url.username.is_empty()
                    && url.password.is_empty())
                .then_some(url)
            };
            let mut url = api_url(path, &base.href)
                .ok_or_else(|| ForgejoCliError::new("fj", cwd, "Invalid Forgejo API path."))?;

            let send = |target: &ParsedUrl| {
                let client = self.http.clone();
                let method = method.unwrap_or("GET").to_owned();
                let token = token.to_owned();
                let body = body.map(str::to_owned);
                let href = target.href.clone();
                async move {
                    let mut request = match method.as_str() {
                        "POST" => client.post(&href),
                        "PUT" => client.put(&href),
                        "PATCH" => client.patch(&href),
                        "DELETE" => client.delete(&href),
                        _ => client.get(&href),
                    }
                    .header("Authorization", format!("token {token}"));
                    if let Some(body) = body {
                        request = request
                            .header("Content-Type", "application/json")
                            .body(body);
                    }
                    client
                        .execute(request.build().map_err(|e| e.to_string())?)
                        .await
                        .map_err(|e| e.to_string())
                }
            };

            let mut response = send(&url).await.map_err(|_| {
                ForgejoCliError::new("fj", cwd, "Forgejo API request failed or timed out.")
            })?;
            // Forgejo redirects a renamed repository's API paths before running the handler,
            // so the same method and body are re-sent. The token never leaves the API base.
            for _hop in 0..5 {
                let status = response.status().as_u16();
                let location = response
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let next = match (&location, status) {
                    (Some(loc), 301 | 302 | 307 | 308) => api_url(loc, &url.href),
                    _ => None,
                };
                let Some(next) = next else { break };
                url = next;
                response = send(&url).await.map_err(|_| {
                    ForgejoCliError::new("fj", cwd, "Forgejo API request failed or timed out.")
                })?;
            }
            let status = response.status().as_u16();
            let link_header = response
                .headers()
                .get("link")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let body_text = if status == 204 || status == 205 {
                String::new()
            } else {
                let bytes = response.bytes().await.map_err(|_| {
                    ForgejoCliError::new("fj", cwd, "Forgejo API request failed or timed out.")
                })?;
                if bytes.len() > 8 * 1024 * 1024 {
                    return Err(ForgejoCliError::new(
                        "fj",
                        cwd,
                        "Forgejo returned an oversized or invalid response.",
                    )
                    .with_reason("invalid-response"));
                }
                match String::from_utf8(bytes.to_vec()) {
                    Ok(text) => text,
                    Err(_) => {
                        return Err(ForgejoCliError::new(
                            "fj",
                            cwd,
                            "Forgejo returned an oversized or invalid response.",
                        )
                        .with_reason("invalid-response"));
                    }
                }
            };
            if !(200..300).contains(&status) {
                let detail = if status == 404 {
                    "Forgejo repository or pull request was not found.".to_owned()
                } else if !body_text.is_empty() {
                    format!("Forgejo API request failed (HTTP {status}): {body_text}")
                } else {
                    format!(
                        "Forgejo API request failed (HTTP {status}). Check this server's fj credentials and permissions."
                    )
                };
                let mut error =
                    ForgejoCliError::new("fj", cwd, &detail).with_http_status(i64::from(status));
                error.reason = Some(
                    match status {
                        401 => "authentication",
                        403 => "forbidden",
                        404 => "not-found",
                        429 => "rate-limit",
                        _ => return Err(error),
                    }
                    .to_owned(),
                );
                return Err(error);
            }
            let mut stderr = format!("HTTP/1.1 {status}\n");
            if let Some(link) = link_header {
                stderr.push_str(&format!("link: {link}\n"));
            }
            Ok(SourceControlProcessOutput {
                exit_code: serde_json::json!(0),
                stdout: body_text,
                stderr,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: None,
                stderr_invalid_utf8: None,
            })
        };
        tokio::time::timeout(Duration::from_millis(30_000), request_fj_inner)
            .await
            .map_err(|_| {
                ForgejoCliError::new("fj", cwd, "Forgejo API request failed or timed out.")
            })?
    }
}

// `authenticated` token cache + `authLock` semaphore are part-2 state
// (authenticateFj, line 495+); the fields above keep the cache in the
// part-1 struct so later parts share one instance without redefining it.
#[allow(dead_code)]
type AuthLock = AsyncMutex<()>;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn login(name: &str, url: &str) -> ForgejoLogin {
        ForgejoLogin {
            name: name.to_owned(),
            url: url.to_owned(),
            ssh_host: None,
            valid: None,
            error: None,
            user: String::new(),
            is_default: false,
        }
    }

    #[test]
    fn api_max_and_encode_body() {
        assert_eq!(API_MAX_OUTPUT_BYTES, 16 * 1024 * 1024);
        assert_eq!(
            encode_api_body(&json!({"a": 1})).expect("encode"),
            "{\"a\":1}"
        );
    }

    #[test]
    fn parse_logins_failure_and_valid_rules() {
        assert!(parse_forgejo_logins("oops").is_empty());
        let rows = r#"[{"host":"git.example.com","user":"me","active":true},{"host":"h2","user":"","active":false},{"host":"h3","user":"u","active":false,"verified":null,"credential_available":false,"error":"bad"}]"#;
        let logins = parse_forgejo_logins(rows);
        assert_eq!(logins.len(), 3);
        assert_eq!(logins[0].name, "me@git.example.com");
        assert!(logins[0].valid.is_none() && logins[0].is_default);
        assert_eq!(logins[1].name, "h2");
        assert_eq!(logins[2].valid, Some(false));
        assert_eq!(logins[2].error.as_deref(), Some("bad"));
        let rows = r#"[{"host":"h","user":"u","active":true,"verified":false}]"#;
        assert_eq!(parse_forgejo_logins(rows)[0].valid, Some(false));
        let rows = r#"[{"host":"h","user":"u","active":true,"verified":true}]"#;
        assert_eq!(parse_forgejo_logins(rows)[0].valid, Some(true));
    }

    #[test]
    fn keys_paths_platform_layouts() {
        let darwin = forgejo_keys_paths(&ForgejoKeysPathsInput {
            platform: "darwin".into(),
            home: "/Users/me".into(),
            data_home: None,
            app_data: None,
        });
        assert_eq!(darwin.len(), 2);
        assert!(darwin[0].ends_with("forgejo-cli.forgejo-cli/keys.json"));
        assert!(darwin[1].ends_with("Cyborus.forgejo-cli/keys.json"));
        let win = forgejo_keys_paths(&ForgejoKeysPathsInput {
            platform: "win32".into(),
            home: r"C:\Users\me".into(),
            data_home: None,
            app_data: None,
        });
        assert_eq!(win.len(), 2);
        assert!(
            win[0]
                .to_string_lossy()
                .contains("forgejo-cli\\forgejo-cli\\data\\keys.json")
        );
        assert!(win[0].to_string_lossy().contains("AppData\\Roaming"));
        let linux = forgejo_keys_paths(&ForgejoKeysPathsInput {
            platform: "linux".into(),
            home: "/home/me".into(),
            data_home: Some("/data".into()),
            app_data: None,
        });
        assert_eq!(linux.len(), 1);
        assert!(linux[0].ends_with(Path::new("forgejo-cli").join("keys.json")));
        let linux_rel = forgejo_keys_paths(&ForgejoKeysPathsInput {
            platform: "linux".into(),
            home: "/home/me".into(),
            data_home: Some("rel".into()),
            app_data: None,
        });
        assert_eq!(linux_rel.len(), 1);
        assert!(
            linux_rel[0].ends_with(
                Path::new(".local")
                    .join("share")
                    .join("forgejo-cli")
                    .join("keys.json")
            )
        );
    }

    #[test]
    fn parse_forgejo_keys_type_gate() {
        assert!(
            parse_forgejo_keys(r#"{"hosts":{"h":{"type":"Application","token":"t"}}}"#).is_some()
        );
        assert!(parse_forgejo_keys(r#"{"hosts":{"h":{"type":"Bogus","token":"t"}}}"#).is_none());
        assert!(parse_forgejo_keys("nope").is_none());
    }

    #[test]
    fn parse_remote_url_and_scp_rules() {
        let url = parse_forgejo_remote("https://Git.Example.COM:8443/Owner/Repo.git").expect("url");
        assert_eq!(url.host, "git.example.com:8443");
        assert_eq!(url.hostname, "git.example.com");
        assert!(!url.ssh);
        assert_eq!(url.path, "Owner/Repo");
        let ssh_url =
            parse_forgejo_remote("ssh://git@git.example.com/owner/repo").expect("ssh url");
        assert!(ssh_url.ssh && ssh_url.path == "owner/repo");
        let scp = parse_forgejo_remote("git@Git.Example.com:owner/repo.git").expect("scp");
        assert!(scp.ssh && scp.host == "git.example.com" && scp.path == "owner/repo");
        let scp_no_user = parse_forgejo_remote("git.example.com:owner/repo").expect("scp bare");
        assert_eq!(scp_no_user.path, "owner/repo");
        assert!(parse_forgejo_remote("http://").is_none());
        assert!(parse_forgejo_remote("/local/path").is_none());
        assert!(
            parse_forgejo_remote("https://h/")
                .expect("root")
                .path
                .is_empty()
        );
    }

    #[test]
    fn match_login_dedup_deepest_and_default() {
        let remote = parse_forgejo_remote("https://git.example.com/inst/sub/repo").expect("remote");
        let root = login("root", "https://git.example.com");
        let deep = ForgejoLogin {
            is_default: false,
            ..login("deep", "https://git.example.com/inst")
        };
        let other = ForgejoLogin {
            is_default: true,
            ..login("other", "https://other.example.com")
        };
        let matched =
            match_forgejo_login(&[root.clone(), deep.clone(), other], &remote, None, false)
                .expect("deepest");
        assert_eq!(matched.name, "deep");
        // Same-url duplicates dedup by name; single url with several logins -> default.
        let a = ForgejoLogin {
            is_default: false,
            ..login("a", "https://git.example.com/inst")
        };
        let b = ForgejoLogin {
            is_default: true,
            ..login("b", "https://git.example.com/inst")
        };
        let picked = match_forgejo_login(&[a, b], &remote, None, false).expect("default picked");
        assert_eq!(picked.name, "b");
        // SSH remote matches via hostname even without ssh_host.
        let ssh_remote =
            parse_forgejo_remote("git@git.example.com:inst/repo.git").expect("ssh remote");
        let via_host = match_forgejo_login(
            &[login("x", "https://git.example.com/inst")],
            &ssh_remote,
            None,
            false,
        );
        assert_eq!(via_host.expect("ssh hostname match").name, "x");
        // requestedHost filter.
        let none = match_forgejo_login(
            &[login("x", "https://git.example.com")],
            &remote,
            Some("nope.example.com"),
            false,
        );
        assert!(none.is_none());
    }

    #[test]
    fn public_logins_scheme_and_aliases() {
        let mut hosts = HashMap::new();
        hosts.insert(
            "git.example.com".to_owned(),
            ForgejoKeyEntry {
                entry_type: "Application".into(),
                token: "t".into(),
            },
        );
        let mut aliases = HashMap::new();
        aliases.insert("git.example.com".to_owned(), "git.example.com".to_owned());
        let keys = ForgejoKeys {
            hosts,
            aliases: Some(aliases),
        };
        let logins = ForgejoCli::public_logins(&keys, Some("http://git.example.com/repo"));
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].url, "http://git.example.com");
        assert_eq!(logins[0].ssh_host.as_deref(), Some("git.example.com"));
        let https = ForgejoCli::public_logins(&keys, None);
        assert_eq!(https[0].url, "https://git.example.com");
    }
}
