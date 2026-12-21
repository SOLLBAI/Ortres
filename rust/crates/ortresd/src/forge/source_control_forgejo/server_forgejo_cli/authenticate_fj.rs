#![allow(dead_code)]

//! Port of `packages/source-control-forgejo/src/server/ForgejoCli.ts` lines 495–834 (part 2 of 2).
//!
//! Declarations: `authenticateFj`, `getAccount`, `resolveTarget`,
//! `resolveRepository`, `api`, plus its locals (`keys`, `token`, `now`,
//! `cached`, `refreshed`, `logins`, `login`, `currentUser`, `user`,
//! `referenceRemote`, `remoteUrl`, `remote`, `result`, `matchingUrls`,
//! `origins`, `callerNamedRemote`, `schemeSource`, `schemeRemoteUrl`,
//! `fjLogins`, `requestedHost`, `matchHostOnly`, `selectLogin`, `command`,
//! `available`, `auth`). Part 1 (`mod.rs`, #2131) holds the shared types and
//! `execute`/`list_logins`/`request_fj`/`read_keys`; this part adds the
//! remaining service methods on `ForgejoCli`.

use std::sync::Arc;

use super::{
    API_MAX_OUTPUT_BYTES, ForgejoCli, ForgejoCliError, ForgejoExecuteInput, ForgejoLogin,
    ForgejoRemote, match_forgejo_login, parse_forgejo_remote, parse_url,
};
use crate::server_source_control_host::SourceControlProcessInput;

impl ForgejoCli {
    /// `authenticateFj` (lines 495–521): 30s token cache, `fj whoami` renewal
    /// from the home directory, then a keys re-read.
    pub async fn authenticate_fj(
        &self,
        cwd: &str,
        login: &ForgejoLogin,
        now_ms: u128,
        auth_lock: &Arc<tokio::sync::Mutex<()>>,
    ) -> Result<String, ForgejoCliError> {
        let _permit = auth_lock.lock().await;
        let keys = self.read_keys(cwd).await?;
        let token = keys.hosts.get(&login.name).map(|entry| entry.token.clone());
        let cached = self
            .authenticated
            .lock()
            .ok()
            .and_then(|map| map.get(&login.url).cloned());
        if let (Some(token), Some((cached_token, cached_time))) = (&token, &cached)
            && cached_token == token
            && now_ms.saturating_sub(*cached_time) < 30_000
        {
            return Ok(token.clone());
        }
        // fj reads the cwd repository even with --host and fails on an unborn branch.
        self.execute(ForgejoExecuteInput {
            command: Some("fj".to_owned()),
            cwd: self.home.clone(),
            args: vec!["--host".to_owned(), login.url.clone(), "whoami".to_owned()],
            ..Default::default()
        })
        .await?;
        // fj owns OAuth renewal. Re-read the file after it has refreshed an expired token.
        let refreshed = self
            .read_keys(cwd)
            .await?
            .hosts
            .get(&login.name)
            .map(|entry| entry.token.clone());
        let Some(refreshed) = refreshed else {
            return Err(ForgejoCliError::new(
                "fj",
                cwd,
                "fj has no credentials for this server. Authenticate again with fj.",
            )
            .with_reason("authentication"));
        };
        if let Ok(mut map) = self.authenticated.lock() {
            map.insert(login.url.clone(), (refreshed.clone(), now_ms));
        }
        Ok(refreshed)
    }

    /// `getAccount` (lines 523–553).
    pub async fn get_account(
        &self,
        cwd: &str,
        base_url: &str,
        auth_lock: &Arc<tokio::sync::Mutex<()>>,
        now_ms: u128,
    ) -> Result<String, ForgejoCliError> {
        let logins = self.list_logins(cwd, "fj", Some(base_url)).await?;
        let login = logins
            .iter()
            .find(|item| trim_trailing_slashes(&item.url) == trim_trailing_slashes(base_url));
        let Some(login) = login else {
            return Err(
                ForgejoCliError::new("fj", cwd, "fj has no credentials for this server.")
                    .with_reason("authentication"),
            );
        };
        let token = self.authenticate_fj(cwd, login, now_ms, auth_lock).await?;
        let current_user = self
            .request_fj(
                cwd,
                &trim_trailing_slashes(&login.url),
                &token,
                "user",
                None,
                None,
            )
            .await?;
        let user: Result<String, ()> =
            serde_json::from_str::<serde_json::Value>(&current_user.stdout)
                .ok()
                .and_then(|value| {
                    value
                        .get("login")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .ok_or(());
        match user {
            Ok(login) if !login.trim().is_empty() => Ok(login),
            _ => Err(ForgejoCliError::new(
                "fj",
                cwd,
                "Forgejo returned an invalid account response.",
            )
            .with_reason("invalid-response")),
        }
    }

    /// `resolveTarget` (lines 555–726).
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn resolve_target(
        &self,
        cwd: &str,
        repository: Option<&str>,
        reference: Option<&str>,
        host: Option<&str>,
        context_remote_url: Option<&str>,
        context_requested_host: Option<&str>,
        context_provider_base_url: Option<&str>,
        host_only: bool,
        auth_lock: &Arc<tokio::sync::Mutex<()>>,
        now_ms: u128,
    ) -> Result<ResolvedTarget, ForgejoCliError> {
        let reference_remote = reference.and_then(parse_forgejo_remote);
        let mut remote_url: Option<String> = [reference, repository, context_remote_url]
            .into_iter()
            .flatten()
            .find(|value| parse_forgejo_remote(value).is_some())
            .map(str::to_string);
        let mut remote: Option<ForgejoRemote> = reference_remote.clone();
        if remote.is_none() {
            remote = repository
                .and_then(parse_forgejo_remote)
                .or_else(|| context_remote_url.and_then(parse_forgejo_remote));
        }
        if remote.is_none() && (repository.is_none() || host.is_some()) {
            let result = self
                .process
                .run(SourceControlProcessInput {
                    operation: "ForgejoCli.remote".to_owned(),
                    command: "git".to_owned(),
                    args: if host.is_some() {
                        vec!["remote".to_owned(), "-v".to_owned()]
                    } else {
                        vec![
                            "remote".to_owned(),
                            "get-url".to_owned(),
                            "origin".to_owned(),
                        ]
                    },
                    cwd: cwd.to_owned(),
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
                .await
                .map_err(|cause| {
                    ForgejoCliError::new(
                        "gt",
                        cwd,
                        "Could not resolve the Forgejo repository remote.",
                    )
                    .with_cause(serde_json::to_string(&cause).unwrap_or_default())
                })?;
            if host.is_some() {
                let host_lower = host.unwrap().to_lowercase();
                let mut matching_urls: Vec<String> = Vec::new();
                for line in result.stdout.lines() {
                    // Partial clones append the promisor filter, e.g. `(fetch) [blob:none]`.
                    if let Some(url) = parse_fetch_line(line.trim())
                        && parse_forgejo_remote(&url).is_some_and(|r| r.host == host_lower)
                        && !matching_urls.contains(&url)
                    {
                        matching_urls.push(url);
                    }
                }
                let mut origins: Vec<String> = Vec::new();
                for url in &matching_urls {
                    if let Some(parsed) = parse_url(url)
                        && !origins.contains(&parsed.origin)
                    {
                        origins.push(parsed.origin);
                    }
                }
                remote_url = if matching_urls.len() == 1 {
                    matching_urls.into_iter().next()
                } else if origins.len() == 1 {
                    origins.into_iter().next()
                } else {
                    None
                };
            } else {
                remote_url = Some(result.stdout.trim().to_string());
            }
            remote = remote_url.as_deref().and_then(parse_forgejo_remote);
        }
        if let Some(host_value) = host
            && !remote.as_ref().is_some_and(|r| r.ssh)
            && remote.as_ref().map(|r| r.host.as_str()) != Some(host_value.to_lowercase().as_str())
            && remote.as_ref().map(|r| r.hostname.as_str())
                != Some(host_value.to_lowercase().as_str())
        {
            remote = Some(ForgejoRemote {
                host: host_value.to_lowercase(),
                hostname: host_value
                    .split(':')
                    .next()
                    .unwrap_or(host_value)
                    .to_string(),
                ssh: false,
                path: remote.map(|r| r.path).unwrap_or_default(),
            });
        }
        // A reference or repository URL names the host; the project's own remote decides the scheme.
        let caller_named_remote = reference_remote
            .clone()
            .or_else(|| repository.and_then(parse_forgejo_remote));
        let scheme_source = if caller_named_remote.is_some() {
            context_remote_url
        } else {
            remote_url.as_deref()
        };
        let scheme_remote_url_owned: Option<String> =
            if scheme_source.is_some_and(|s| parse_forgejo_remote(s).is_some_and(|r| r.ssh)) {
                context_provider_base_url.map(str::to_string)
            } else {
                scheme_source.map(str::to_string)
            };
        let fj_logins = self
            .list_logins(cwd, "fj", scheme_remote_url_owned.as_deref())
            .await?;
        let requested_host = host.or(context_requested_host);
        let match_host_only =
            host_only || (host.is_some() && remote.as_ref().is_none_or(|r| r.path.is_empty()));
        let select_login = |logins: &[ForgejoLogin]| -> Option<ForgejoLogin> {
            match &remote {
                Some(remote) => match_forgejo_login(
                    logins,
                    remote,
                    if remote.ssh { requested_host } else { None },
                    match_host_only,
                ),
                None => {
                    let unique_urls: std::collections::HashSet<&str> =
                        logins.iter().map(|item| item.url.as_str()).collect();
                    if unique_urls.len() == 1 {
                        logins
                            .iter()
                            .find(|item| item.is_default)
                            .or_else(|| logins.first())
                            .cloned()
                    } else {
                        None
                    }
                }
            }
        };
        let mut login = select_login(&fj_logins);
        let mut command = "fj";
        if login.is_none()
            && fj_logins.iter().any(|item| {
                remote.is_none()
                    || match_forgejo_login(
                        std::slice::from_ref(item),
                        remote.as_ref().unwrap(),
                        if remote.as_ref().unwrap().ssh {
                            requested_host
                        } else {
                            None
                        },
                        match_host_only,
                    )
                    .is_some()
            })
        {
            let available = self
                .execute(ForgejoExecuteInput {
                    command: Some("fj".to_owned()),
                    cwd: cwd.to_owned(),
                    args: vec!["version".to_owned()],
                    ..Default::default()
                })
                .await;
            if available.is_ok() {
                return Err(ForgejoCliError::new(
                    "fj",
                    cwd,
                    "Multiple fj logins match this repository. Specify its full server URL.",
                )
                .with_reason("authentication"));
            }
            if let Err(error) = available
                && error.reason.as_deref() != Some("missing-cli")
            {
                return Err(error);
            }
        }
        if let Some(candidate) = &login {
            match self
                .authenticate_fj(cwd, candidate, now_ms, auth_lock)
                .await
            {
                Ok(_) => {}
                Err(error) if error.reason.as_deref() == Some("missing-cli") => {
                    login = None;
                }
                Err(error) => return Err(error),
            }
        }
        if login.is_none() {
            command = "gt";
            login = select_login(&self.list_logins(cwd, "gt", None).await?);
        }
        let Some(mut login) = login else {
            return Err(ForgejoCliError::new(
                "gt",
                cwd,
                "No matching Forgejo login. Use `fj auth login`, `fj auth add-token`, or `gt auth login` for this server. For a server under a URL subpath, use `gt auth login`. Choose an active account with `gt auth switch` when multiple gt accounts match.",
            )
            .with_reason("authentication"));
        };
        if host_only {
            return Ok(ResolvedTarget {
                command: command.to_string(),
                login: login.name.clone(),
                user: if login.user.is_empty() {
                    None
                } else {
                    Some(login.user.clone())
                },
                repository: String::new(),
                base_url: trim_trailing_slashes(&login.url),
            });
        }
        let path = reference_remote
            .as_ref()
            .map(|r| r.path.clone())
            .or_else(|| {
                repository
                    .filter(|value| parse_forgejo_remote(value).is_none())
                    .map(str::to_string)
            })
            .or_else(|| remote.as_ref().map(|r| r.path.clone()))
            .unwrap_or_default();
        let base_path = parse_url(&login.url)
            .map(|parsed| parsed.pathname.trim_matches('/').to_string())
            .unwrap_or_default();
        let relative_path = if !base_path.is_empty()
            && path.split('/').count() > 2
            && path.starts_with(&format!("{base_path}/"))
        {
            path[base_path.len() + 1..].to_string()
        } else {
            path
        };
        let repository_path = strip_pulls_segment(&relative_path)
            .strip_suffix(".git")
            .unwrap_or(&strip_pulls_segment(&relative_path))
            .to_string();
        if command == "fj" && !repository_path.contains('/') {
            let user = self.get_account(cwd, &login.url, auth_lock, now_ms).await?;
            login.user = user;
        }
        let repository = if repository_path.contains('/') {
            repository_path.clone()
        } else {
            format!("{}/{}", login.user, repository_path)
        };
        if !is_owner_repo(&repository) {
            return Err(ForgejoCliError::new(
                command,
                cwd,
                "Specify a Forgejo repository as owner/repository or its full server URL.",
            ));
        }
        Ok(ResolvedTarget {
            command: command.to_string(),
            login: login.name.clone(),
            user: if login.user.is_empty() {
                None
            } else {
                Some(login.user.clone())
            },
            repository,
            base_url: trim_trailing_slashes(&login.url),
        })
    }

    /// `resolveRepository` (line 727).
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_repository(
        &self,
        cwd: &str,
        repository: Option<&str>,
        reference: Option<&str>,
        host: Option<&str>,
        context_remote_url: Option<&str>,
        context_requested_host: Option<&str>,
        context_provider_base_url: Option<&str>,
        auth_lock: &Arc<tokio::sync::Mutex<()>>,
        now_ms: u128,
    ) -> Result<ResolvedTarget, ForgejoCliError> {
        self.resolve_target(
            cwd,
            repository,
            reference,
            host,
            context_remote_url,
            context_requested_host,
            context_provider_base_url,
            false,
            auth_lock,
            now_ms,
        )
        .await
    }

    /// `api` (lines 728–830).
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn api(
        &self,
        cwd: &str,
        repository_input: Option<&str>,
        reference: Option<&str>,
        host: Option<&str>,
        context_remote_url: Option<&str>,
        context_requested_host: Option<&str>,
        context_provider_base_url: Option<&str>,
        path: &str,
        method: Option<&str>,
        body: Option<&serde_json::Value>,
        auth_lock: &Arc<tokio::sync::Mutex<()>>,
        now_ms: u128,
    ) -> Result<crate::server_source_control_host::SourceControlProcessOutput, ForgejoCliError>
    {
        let host_only = path.trim_start_matches('/') == "user" && method.is_none_or(|m| m == "GET");
        let repository = self
            .resolve_target(
                cwd,
                repository_input,
                reference,
                host,
                context_remote_url,
                context_requested_host,
                context_provider_base_url,
                host_only,
                auth_lock,
                now_ms,
            )
            .await?;
        let stdin = match body {
            None => None,
            Some(value) => Some(super::encode_api_body(value).map_err(|cause| {
                ForgejoCliError::new("gt", cwd, "Could not encode the Forgejo request body.")
                    .with_cause(cause)
            })?),
        };
        let mut api_path = path.trim_start_matches('/').to_string();
        if let Some(input_repository) = repository_input
            && input_repository != repository.repository
        {
            // Repository identities retain the server mount path; API routes do not.
            let prefix = format!(
                "repos/{}",
                input_repository
                    .split('/')
                    .map(encode_uri_component)
                    .collect::<Vec<_>>()
                    .join("/")
            );
            if api_path == prefix
                || api_path.starts_with(&format!("{prefix}/"))
                || api_path.starts_with(&format!("{prefix}?"))
            {
                api_path = format!(
                    "repos/{}{}",
                    repository
                        .repository
                        .split('/')
                        .map(encode_uri_component)
                        .collect::<Vec<_>>()
                        .join("/"),
                    &api_path[prefix.len()..]
                );
            }
        }
        if repository.command == "fj" {
            let token = self
                .read_keys(cwd)
                .await?
                .hosts
                .get(&repository.login)
                .map(|entry| entry.token.clone());
            let Some(token) = token else {
                return Err(ForgejoCliError::new(
                    "fj",
                    cwd,
                    "fj has no credentials for this server.",
                )
                .with_reason("authentication"));
            };
            return self
                .request_fj(
                    cwd,
                    &repository.base_url,
                    &token,
                    &api_path,
                    method,
                    stdin.as_deref(),
                )
                .await;
        }
        let mut args: Vec<String> = vec![
            "api".to_owned(),
            "--include".to_owned(),
            "--host".to_owned(),
            repository.baseUrl_for_args(),
            "--method".to_owned(),
            method.unwrap_or("GET").to_owned(),
        ];
        if let Some(user) = &repository.user {
            args.push("--user".to_owned());
            args.push(user.clone());
        }
        if !repository.repository.is_empty() {
            args.push("--repo".to_owned());
            args.push(repository.repository.clone());
        }
        if body.is_some() {
            args.push("--input".to_owned());
            args.push("-".to_owned());
        }
        args.push(format!("{}/api/v1/{}", repository.base_url, api_path));
        let result = self
            .execute(ForgejoExecuteInput {
                cwd: cwd.to_owned(),
                args,
                stdin,
                allow_non_zero_exit: Some(true),
                max_output_bytes: Some(API_MAX_OUTPUT_BYTES),
                ..Default::default()
            })
            .await?;
        // gt api exits non-zero on non-2xx responses while printing status headers to stderr.
        let status = parse_http_status(&result.stderr);
        let status_value = status.unwrap_or(0);
        if status_value == 0 || status_value >= 400 {
            let body_text = result.stdout.trim().to_string();
            let detail = if status_value == 401 || status_value == 403 {
                "Forgejo denied access. Check this server's `gt auth` credentials and permissions."
                    .to_string()
            } else if status_value == 404 {
                "Forgejo repository or pull request was not found.".to_string()
            } else if status_value == 429 {
                "Forgejo API rate limit exceeded.".to_string()
            } else if status_value == 0 {
                "Forgejo API request failed without an HTTP status.".to_string()
            } else if !body_text.is_empty() {
                format!("Forgejo API request failed (HTTP {status_value}): {body_text}")
            } else {
                format!("Forgejo API request failed (HTTP {status_value}).")
            };
            let mut error = ForgejoCliError::new("gt", cwd, &detail);
            if status_value != 0 {
                error = error.with_http_status(i64::from(status_value));
            }
            error.reason = match status_value {
                401 => Some("authentication".to_owned()),
                403 => Some("forbidden".to_owned()),
                404 => Some("not-found".to_owned()),
                429 => Some("rate-limit".to_owned()),
                _ => None,
            };
            return Err(error);
        }
        if result.stdout_truncated {
            return Err(ForgejoCliError::new(
                "gt",
                cwd,
                "Forgejo API response exceeded the output size limit.",
            )
            .with_reason("invalid-response"));
        }
        Ok(result)
    }
}

/// `resolveTarget` return value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub command: String,
    pub login: String,
    pub user: Option<String>,
    pub repository: String,
    pub base_url: String,
}

impl ResolvedTarget {
    fn baseUrl_for_args(&self) -> String {
        self.base_url.clone()
    }
}

fn trim_trailing_slashes(value: &str) -> String {
    value.trim_end_matches('/').to_string()
}

fn parse_fetch_line(line: &str) -> Option<String> {
    // /^\S+\s+(https?:\/\/\S+)\s+\(fetch\)(?:\s+\[[^\]]+\])?$/
    let mut parts = line.split_whitespace();
    let _name = parts.next()?;
    let url = parts.next()?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    if parts.next() != Some("(fetch)") {
        return None;
    }
    if let Some(rest) = parts.next() {
        if !(rest.starts_with('[') && rest.ends_with(']')) {
            return None;
        }
        if parts.next().is_some() {
            return None;
        }
    }
    Some(url.to_string())
}

fn strip_pulls_segment(path: &str) -> String {
    // path.replace(/\/pulls\/\d+.*$/, "")
    let segments: Vec<&str> = path.split('/').collect();
    for index in 0..segments.len().saturating_sub(1) {
        if segments[index] == "pulls"
            && !segments[index + 1].is_empty()
            && segments[index + 1].chars().all(|c| c.is_ascii_digit())
        {
            return segments[..index].join("/");
        }
    }
    path.to_string()
}

fn is_owner_repo(value: &str) -> bool {
    // /^[^/\s]+\/[^/\s]+$/
    let Some((owner, repo)) = value.split_once('/') else {
        return false;
    };
    !owner.is_empty()
        && !repo.is_empty()
        && !owner.contains('/')
        && !repo.contains('/')
        && !owner.chars().any(char::is_whitespace)
        && !repo.chars().any(char::is_whitespace)
}

fn parse_http_status(stderr: &str) -> Option<i64> {
    // /^HTTP\/\S+ (\d{3})/m
    for line in stderr.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(first), Some(code)) = (parts.next(), parts.next())
            && first.starts_with("HTTP/")
            && code.len() == 3
            && code.chars().all(|c| c.is_ascii_digit())
        {
            return code.parse().ok();
        }
    }
    None
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fetch_lines_parse_promisor_suffixes() {
        assert_eq!(
            parse_fetch_line("origin https://git.example.com/a/b.git (fetch) [blob:none]")
                .as_deref(),
            Some("https://git.example.com/a/b.git")
        );
        assert_eq!(
            parse_fetch_line("origin https://git.example.com/a/b.git (fetch)").as_deref(),
            Some("https://git.example.com/a/b.git")
        );
        assert_eq!(
            parse_fetch_line("origin ssh://git@git.example.com/a/b (fetch)"),
            None
        );
        assert_eq!(parse_fetch_line("garbage line"), None);
    }

    #[test]
    fn pulls_segments_and_owner_repo_checks() {
        assert_eq!(
            strip_pulls_segment("owner/repo/pulls/42/files?x=1"),
            "owner/repo"
        );
        assert_eq!(strip_pulls_segment("owner/repo"), "owner/repo");
        assert_eq!(strip_pulls_segment("owner/pulls/abc"), "owner/pulls/abc");
        assert!(is_owner_repo("owner/repo"));
        assert!(!is_owner_repo("repo"));
        assert!(!is_owner_repo("a/b/c"));
        assert!(!is_owner_repo("a b/c"));
    }

    #[test]
    fn http_status_parsing_follows_the_ts_regex() {
        assert_eq!(parse_http_status("HTTP/1.1 404 Not Found"), Some(404));
        assert_eq!(parse_http_status("noise\nHTTP/2 200\n"), Some(200));
        assert_eq!(parse_http_status("no status here"), None);
        assert_eq!(parse_http_status("HTTP/1.1 OK"), None);
    }

    #[test]
    fn trailing_slash_trimming_matches_the_ts_replace() {
        assert_eq!(
            trim_trailing_slashes("https://git.example.com/"),
            "https://git.example.com"
        );
        assert_eq!(
            trim_trailing_slashes("https://git.example.com///"),
            "https://git.example.com"
        );
        assert_eq!(
            trim_trailing_slashes("https://git.example.com"),
            "https://git.example.com"
        );
    }

    #[test]
    fn uri_components_are_percent_encoded() {
        assert_eq!(encode_uri_component("a b"), "a%20b");
        assert_eq!(encode_uri_component("owner/repo"), "owner%2Frepo");
        assert_eq!(trim_trailing_slashes(""), "");
    }
}
