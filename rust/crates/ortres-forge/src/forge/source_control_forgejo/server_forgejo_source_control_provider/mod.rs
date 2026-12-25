//! Port of `packages/source-control-forgejo/src/server/ForgejoSourceControlProvider.ts`,
//! lines 1-300.
//!
//! [`discovery_spec`] is `discovery` and [`make_discovery`] is `makeDiscovery`. The identity
//! functions take [`unknown_provider_of`] in production.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::Value;

use super::server_forgejo_issue_tracker::repo_path;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::{
    HostServices, is_missing_executable,
};
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, ProviderAuthInput, SourceControlAuthProbeInput, SourceControlCliDiscoverySpec,
    SourceControlManagedCliDiscoverySpec, SourceControlProviderAuth,
    SourceControlProviderAuthStatus, SourceControlProviderDiscoveryItem,
    SourceControlProviderDiscoverySpec, probe_source_control_provider, provider_auth,
};
use crate::forge::source_control_core::shared_definition::http_url::{
    parse_git_remote_host, unknown_remote_provider,
};
use crate::forge::source_control_forgejo::server_forgejo_cli::{
    ForgejoCli, ForgejoCliError, ForgejoLogin, match_forgejo_login, parse_forgejo_logins,
    parse_forgejo_remote,
};
use crate::server_forgejo_pull_requests::ForgejoPullRequestSchema;
use crate::server_source_control_host::SourceControlProcessInput;
use crate::server_source_control_provider::{
    RepositoryIdentity, SourceControlProviderContext, SourceControlProviderError,
    SourceControlProviderInfo, SourceControlRepositoryCloneUrls, repository_path_from_remote_url,
};

const KIND: &str = "forgejo";

/// The fields of the `discovery` CLI spec.
pub struct Discovery {
    pub kind: &'static str,
    pub label: &'static str,
    pub executable: &'static str,
    pub version_args: &'static [&'static str],
    pub auth_args: &'static [&'static str],
    pub remote_refinement_args: &'static [&'static str],
    pub install_hint: &'static str,
}

pub const DISCOVERY: Discovery = Discovery {
    kind: KIND,
    label: "Forgejo / Gitea",
    executable: "gt",
    version_args: &["--version"],
    auth_args: &[
        "auth",
        "status",
        "--verify",
        "--json",
        "host,user,active,credential_available,verified,error",
    ],
    remote_refinement_args: &[
        "auth",
        "status",
        "--json",
        "host,user,active,credential_available",
    ],
    install_hint: "Install `fj` 0.6 or later from https://codeberg.org/forgejo-contrib/forgejo-cli and run `fj --host <server-url> auth add-token`, or install `gt` from https://gitea.com/gitea/cli and run `gt auth login` for each Forgejo or Gitea server.",
};

fn served_by(login: ForgejoLogin) -> SourceControlProviderInfo {
    SourceControlProviderInfo {
        kind: KIND.to_string(),
        name: DISCOVERY.label.to_string(),
        base_url: login.url,
    }
}

/// `discovery.refineUnknownRemote`, over the output of `gt auth status`.
pub fn refine_unknown_remote(
    remote_url: &str,
    requested_host: Option<&str>,
    auth_stdout: &str,
) -> Option<SourceControlProviderInfo> {
    let remote = parse_forgejo_remote(remote_url)?;
    let logins = parse_forgejo_logins(auth_stdout);
    match_forgejo_login(&logins, &remote, requested_host, false).map(served_by)
}

/// `ForgejoCli.getAccount`, as `(cwd, base_url)`.
pub type GetAccount = Arc<
    dyn Fn(String, String) -> BoxFuture<'static, Result<String, ForgejoCliError>> + Send + Sync,
>;

/// The production [`ListLogins`].
pub fn cli_list_logins(cli: Arc<ForgejoCli>) -> ListLogins {
    Arc::new(move |cwd, command, remote_url| {
        let cli = Arc::clone(&cli);
        Box::pin(async move { cli.list_logins(&cwd, command, Some(&remote_url)).await })
    })
}

/// The production [`GetAccount`].
pub fn cli_get_account(cli: Arc<ForgejoCli>) -> GetAccount {
    let auth_lock = Arc::new(tokio::sync::Mutex::new(()));
    Arc::new(move |cwd, base_url| {
        let (cli, auth_lock) = (Arc::clone(&cli), Arc::clone(&auth_lock));
        Box::pin(async move {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis());
            cli.get_account(&cwd, &base_url, &auth_lock, now_ms).await
        })
    })
}

fn remote_host(url: &str) -> Option<String> {
    parse_forgejo_remote(url).map(|remote| remote.host)
}

fn auth_with(
    status: SourceControlProviderAuthStatus,
    account: Option<&str>,
    host: Option<&str>,
    detail: Option<&str>,
) -> SourceControlProviderAuth {
    provider_auth(ProviderAuthInput {
        account,
        host,
        detail,
        ..ProviderAuthInput::new(status)
    })
}

/// `discovery.parseAuth`, over the output of `gt auth status`.
fn parse_auth(input: &SourceControlAuthProbeInput) -> SourceControlProviderAuth {
    let logins = parse_forgejo_logins(&input.stdout);
    let login = logins
        .iter()
        .find(|entry| entry.is_default)
        .or_else(|| logins.first());
    let Some(login) = login else {
        return auth_with(
            SourceControlProviderAuthStatus::Unauthenticated,
            None,
            None,
            Some("Run `gt auth login` to authenticate a Forgejo or Gitea server."),
        );
    };
    let valid = login.valid == Some(true);
    auth_with(
        if valid {
            SourceControlProviderAuthStatus::Authenticated
        } else {
            SourceControlProviderAuthStatus::Unauthenticated
        },
        Some(&login.user),
        remote_host(&login.url).as_deref(),
        login.error.as_deref().filter(|_| !valid),
    )
}

/// `discovery`.
pub fn discovery_spec() -> SourceControlCliDiscoverySpec {
    let strings = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    SourceControlCliDiscoverySpec {
        kind: DISCOVERY.kind.to_owned(),
        label: DISCOVERY.label.to_owned(),
        install_hint: DISCOVERY.install_hint.to_owned(),
        executable: DISCOVERY.executable.to_owned(),
        version_args: strings(DISCOVERY.version_args),
        auth_args: strings(DISCOVERY.auth_args),
        auth_retry_args: None,
        probe_env: None,
        remote_refinement_args: Some(Arc::new(move |_| strings(DISCOVERY.remote_refinement_args))),
        probe_timeout_ms: None,
        parse_auth: Arc::new(parse_auth),
        refine_unknown_remote: Some(Arc::new(|input| {
            Some(refine_unknown_remote(
                &input.context.remote_url,
                input.context.requested_host.as_deref(),
                &input.auth.stdout,
            ))
        })),
    }
}

/// What the managed probe needs.
struct Probe {
    list_logins: ListLogins,
    get_account: Option<GetAccount>,
    process: ProcessRun,
    host: Arc<HostServices>,
    home_directory: String,
}

impl Probe {
    async fn run(&self, cwd: String) -> SourceControlProviderDiscoveryItem {
        let git = SourceControlProcessInput {
            operation: "source-control.discovery.remote".to_owned(),
            command: "git".to_owned(),
            args: ["remote", "get-url", "origin"].map(str::to_owned).to_vec(),
            cwd: cwd.clone(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: None,
            allow_non_zero_exit: Some(true),
            timeout_ms: Some(5_000),
            max_output_bytes: Some(8_000),
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        };
        let remote_url = (self.process)(git)
            .await
            .map(|output| js_trim(&output.stdout).to_owned())
            .unwrap_or_default();
        let credentials = (self.list_logins)(cwd.clone(), "fj", remote_url.clone()).await;
        let logins = credentials.as_deref().unwrap_or_default();
        let remote = parse_forgejo_remote(&remote_url);
        let login = remote
            .as_ref()
            .and_then(|remote| match_forgejo_login(logins, remote, None, false))
            .or_else(|| logins.iter().find(|entry| entry.is_default).cloned())
            .or_else(|| logins.first().cloned());
        let failed = credentials.is_err();

        let signed_in = login.clone();
        let parse = move |result: &SourceControlAuthProbeInput| {
            use SourceControlProviderAuthStatus::{Authenticated, Unauthenticated, Unknown};
            if failed {
                return auth_with(
                    Unknown,
                    None,
                    None,
                    Some("Could not read fj authentication storage. Authenticate again with fj."),
                );
            }
            if let Some(login) = &signed_in {
                let host = remote_host(&login.url);
                if result.exit_code.as_i64() == Some(0) {
                    return auth_with(Authenticated, Some(&login.user), host.as_deref(), None);
                }
                // fj prints this for transport failures (TLS, connect, DNS), never for a rejected
                // token.
                if result.stderr.contains("error sending request for url") {
                    let detail = format!("Could not reach {} to verify the fj login.", login.url);
                    return auth_with(Unknown, None, host.as_deref(), Some(&detail));
                }
            }
            auth_with(
                Unauthenticated,
                None,
                None,
                Some(
                    "Authenticate this server with `fj --host <server-url> auth add-token`. For a server under a URL subpath, such as `https://example.com/forgejo`, use `gt auth login` instead.",
                ),
            )
        };
        let auth_args = match &login {
            Some(login) => vec!["--host".to_owned(), login.url.clone(), "whoami".to_owned()],
            None => vec!["auth".to_owned(), "list".to_owned()],
        };
        let spec = SourceControlProviderDiscoverySpec::Cli(SourceControlCliDiscoverySpec {
            executable: "fj".to_owned(),
            version_args: vec!["version".to_owned()],
            auth_args,
            parse_auth: Arc::new(parse),
            ..discovery_spec()
        });
        // fj reads the cwd repository even with --host and fails on an unborn branch.
        let mut fj =
            probe_source_control_provider(&spec, &self.process, &self.host, &self.home_directory)
                .await;
        if fj.status == "available" && (login.is_some() || failed) {
            let verified = fj.auth.status == SourceControlProviderAuthStatus::Authenticated;
            if let (Some(login), Some(get_account), true) = (&login, &self.get_account, verified) {
                let host = remote_host(&login.url);
                fj.auth = match get_account(cwd, login.url.clone()).await {
                    Ok(account) => auth_with(
                        SourceControlProviderAuthStatus::Authenticated,
                        Some(&account),
                        host.as_deref(),
                        None,
                    ),
                    Err(failure) => auth_with(
                        SourceControlProviderAuthStatus::Unknown,
                        None,
                        host.as_deref(),
                        Some(&failure.detail),
                    ),
                };
            }
            return fj;
        }
        let gt = probe_source_control_provider(
            &SourceControlProviderDiscoverySpec::Cli(discovery_spec()),
            &self.process,
            &self.host,
            &cwd,
        )
        .await;
        // Discovery keeps the install hint only for an absent executable; a slow or broken fj
        // explains itself better than gt's install advice.
        let fj_absent = fj.status == "missing" && fj.install_hint == DISCOVERY.install_hint;
        if gt.status == "available" || fj_absent {
            gt
        } else {
            fj
        }
    }
}

/// `makeDiscovery`.
pub fn make_discovery(
    list_logins: Option<ListLogins>,
    get_account: Option<GetAccount>,
    process: ProcessRun,
    host: Arc<HostServices>,
    home_directory: String,
) -> SourceControlProviderDiscoverySpec {
    let Some(list_logins) = list_logins else {
        return SourceControlProviderDiscoverySpec::Cli(discovery_spec());
    };
    let probe = Arc::new(Probe {
        list_logins: Arc::clone(&list_logins),
        get_account,
        process,
        host,
        home_directory,
    });
    SourceControlProviderDiscoverySpec::ManagedCli(SourceControlManagedCliDiscoverySpec {
        kind: DISCOVERY.kind.to_owned(),
        label: DISCOVERY.label.to_owned(),
        install_hint: DISCOVERY.install_hint.to_owned(),
        probe: Arc::new(move |cwd| {
            let probe = Arc::clone(&probe);
            Box::pin(async move { probe.run(cwd).await })
        }),
        refine_unknown_remote: Arc::new(move |cwd, context| {
            let list_logins = Arc::clone(&list_logins);
            Box::pin(async move {
                refine_unknown_remote_with_logins(&list_logins, &cwd, &context)
                    .await
                    .map_err(|error| serde_json::to_value(error).unwrap_or(Value::Null))
            })
        }),
    })
}

/// `ForgejoCli.listLogins`, as `(cwd, command, remote_url)`.
pub type ListLogins = Arc<
    dyn Fn(
            String,
            &'static str,
            String,
        ) -> BoxFuture<'static, Result<Vec<ForgejoLogin>, ForgejoCliError>>
        + Send
        + Sync,
>;

fn lacks_executable(error: &ForgejoCliError) -> bool {
    error
        .cause
        .as_deref()
        .and_then(|cause| serde_json::from_str::<Value>(cause).ok())
        .is_some_and(|cause| is_missing_executable(&cause))
}

/// `refineUnknownRemote` of the spec `makeDiscovery` builds.
pub async fn refine_unknown_remote_with_logins(
    list_logins: &ListLogins,
    cwd: &str,
    context: &SourceControlProviderContext,
) -> Result<Option<SourceControlProviderInfo>, ForgejoCliError> {
    let Some(remote) = parse_forgejo_remote(&context.remote_url) else {
        return Ok(None);
    };
    let mut failure = None;
    for command in ["fj", "gt"] {
        let logins = match list_logins(cwd.to_string(), command, context.remote_url.clone()).await {
            Ok(logins) => logins,
            Err(error) if lacks_executable(&error) => Vec::new(),
            Err(error) => {
                failure.get_or_insert(error);
                continue;
            }
        };
        let requested = context.requested_host.as_deref();
        if let Some(login) = match_forgejo_login(&logins, &remote, requested, false) {
            return Ok(Some(served_by(login)));
        }
    }
    match failure {
        Some(failure) => Err(failure),
        None => Ok(None),
    }
}

static HTTP_URL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    RegexBuilder::new(r"^https?://")
        .case_insensitive(true)
        .build()
        .ok()
});

pub fn repository_name_from_remote_url(url: &str) -> Option<String> {
    let path = repository_path_from_remote_url(Some(url))?;
    let is_http = HTTP_URL
        .as_ref()
        .is_some_and(|regex| regex.is_match(js_trim(url)));
    if !is_http {
        return Some(path);
    }
    let segments: Vec<&str> = path.split('/').collect();
    Some(segments[segments.len().saturating_sub(2)..].join("/"))
}

/// `unknownRemoteProvider(parseGitRemoteHost(remoteUrl))`, `None` for a URL naming no host.
pub type UnknownProvider<'a> = &'a (dyn Fn(&str) -> Option<SourceControlProviderInfo> + Sync);

/// The production [`UnknownProvider`].
pub fn unknown_provider_of(remote_url: &str) -> Option<SourceControlProviderInfo> {
    parse_git_remote_host(remote_url).map(|remote| unknown_remote_provider(&remote))
}

type Resolved =
    BoxFuture<'static, Result<Option<SourceControlProviderContext>, SourceControlProviderError>>;
pub type ResolveContext<'a> = &'a (dyn Fn(&str, &SourceControlProviderContext) -> Resolved + Sync);

/// Resolve browser URLs from the serving login to handle SSH aliases and mounts.
pub async fn refine_repository_identity(
    identity: RepositoryIdentity,
    unknown_provider: UnknownProvider<'_>,
    resolve_context: ResolveContext<'_>,
) -> Result<RepositoryIdentity, SourceControlProviderError> {
    let remote_url = identity.locator.remote_url.as_str();
    let (Some(remote), Some(provider), Some(root_path)) = (
        parse_forgejo_remote(remote_url),
        unknown_provider(remote_url),
        identity
            .root_path
            .as_deref()
            .filter(|path| !path.is_empty()),
    ) else {
        return Ok(identity);
    };
    if !matches!(
        identity.provider.as_deref(),
        None | Some("unknown" | "forgejo")
    ) {
        return Ok(identity);
    }
    let request = SourceControlProviderContext {
        provider,
        remote_name: identity.locator.remote_name.clone(),
        remote_url: remote_url.to_string(),
        requested_host: None,
    };
    let Some(context) = resolve_context(root_path, &request)
        .await?
        .filter(|context| context.provider.kind == KIND)
    else {
        return Ok(identity);
    };
    let base_url = context.provider.base_url.trim_end_matches('/');
    let Ok(base) = reqwest::Url::parse(base_url) else {
        return Ok(identity);
    };
    let base_path = base.path().trim_matches('/');
    let mounted = if remote.ssh || base_path.is_empty() {
        None
    } else {
        remote.path.strip_prefix(&format!("{base_path}/"))
    };
    let path = mounted.unwrap_or(&remote.path);
    let web_url = format!("{base_url}/{path}");
    Ok(RepositoryIdentity {
        provider: Some(KIND.to_string()),
        web_url: Some(web_url),
        ..identity
    })
}

/// An SSH remote names an alias rather than the web server, so the login that serves it says which.
pub async fn resolve_remote_web_host(
    cwd: &str,
    context: &SourceControlProviderContext,
    unknown_provider: UnknownProvider<'_>,
    resolve_context: ResolveContext<'_>,
) -> Result<Option<String>, SourceControlProviderError> {
    let is_ssh = parse_forgejo_remote(&context.remote_url).is_some_and(|remote| remote.ssh);
    let Some(provider) = unknown_provider(&context.remote_url).filter(|_| is_ssh) else {
        return Ok(None);
    };
    let request = SourceControlProviderContext {
        provider,
        ..context.clone()
    };
    let resolved = resolve_context(cwd, &request).await?;
    Ok(resolved
        .filter(|context| context.provider.kind == KIND)
        .and_then(|context| {
            let url = reqwest::Url::parse(&context.provider.base_url).ok()?;
            let host = url.host_str()?;
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            })
        })
        .map(|host| host.to_lowercase()))
}

/// `RepositorySchema`.
#[derive(Debug, Clone, Deserialize)]
pub struct Repository {
    pub full_name: String,
    pub clone_url: String,
    pub ssh_url: String,
    pub default_branch: Option<String>,
}

pub fn clone_urls(raw: &Repository) -> SourceControlRepositoryCloneUrls {
    SourceControlRepositoryCloneUrls {
        name_with_owner: raw.full_name.clone(),
        url: raw.clone_url.clone(),
        ssh_url: raw.ssh_url.clone(),
    }
}

pub fn repository_path(repository: &str) -> String {
    repo_path(repository)
}

pub fn updated_millis(pull: &ForgejoPullRequestSchema) -> Option<i64> {
    let updated_at = pull.updated_at.as_ref()?.as_deref()?;
    crate::iso::parse(&crate::server_pull_request_utils::to_iso_utc(updated_at))
}

pub mod unfiltered_pulls_max_age_ms;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::forge::source_control_core::server_discovery::first_non_empty_line;
    use crate::server_source_control_host::SourceControlProcessOutput;
    use crate::server_source_control_provider::RepositoryIdentityLocator;
    use std::sync::Mutex;

    fn info(kind: &str, name: &str, base_url: &str) -> SourceControlProviderInfo {
        SourceControlProviderInfo {
            kind: kind.into(),
            name: name.into(),
            base_url: base_url.into(),
        }
    }

    fn unknown(_: &str) -> Option<SourceControlProviderInfo> {
        Some(info(
            "unknown",
            "forge.test:3000",
            "https://forge.test:3000",
        ))
    }

    fn context(provider: SourceControlProviderInfo, url: &str) -> SourceControlProviderContext {
        SourceControlProviderContext {
            provider,
            remote_name: "origin".into(),
            remote_url: url.into(),
            requested_host: Some("forge.test:3000".into()),
        }
    }

    fn served(base_url: &'static str) -> impl Fn(&str, &SourceControlProviderContext) -> Resolved {
        move |_, _| {
            let context = context(info("forgejo", "Forgejo / Gitea", base_url), "");
            Box::pin(async move { Ok(Some(context)) })
        }
    }

    fn identity(remote_url: &str, provider: Option<&str>) -> RepositoryIdentity {
        RepositoryIdentity {
            canonical_key: "forge.test/team/repo".into(),
            locator: RepositoryIdentityLocator {
                source: "git-remote".into(),
                remote_name: "origin".into(),
                remote_url: remote_url.into(),
            },
            root_path: Some("/repo".into()),
            provider: provider.map(str::to_string),
            ..RepositoryIdentity::default()
        }
    }

    fn output(stdout: &str, exit_code: i64) -> SourceControlProcessOutput {
        SourceControlProcessOutput {
            exit_code: serde_json::json!(exit_code),
            stdout: stdout.to_owned(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        }
    }

    fn gt_status(rows: serde_json::Value) -> SourceControlAuthProbeInput {
        output(&rows.to_string(), 0).into()
    }

    fn login_row(port: u16, active: bool) -> serde_json::Value {
        serde_json::json!({
            "host": format!("http://forgejo.local:{port}"), "user": "maria",
            "active": active, "credential_available": true,
        })
    }

    #[test]
    fn discovers_forgejo_accounts_and_retains_the_server_port() {
        let mut row = login_row(3000, true);
        row["verified"] = true.into();
        let auth = parse_auth(&gt_status(serde_json::json!([row])));
        assert_eq!(auth.status, SourceControlProviderAuthStatus::Authenticated);
        assert_eq!(auth.account.as_deref(), Some("maria"));
        assert_eq!(auth.host.as_deref(), Some("forgejo.local:3000"));
        assert_eq!(
            first_non_empty_line("\u{1b}[1mgt version 0.1.0\u{1b}[0m\n").as_deref(),
            Some("gt version 0.1.0")
        );
        row["verified"] = false.into();
        row["error"] = "401 Unauthorized".into();
        let revoked = parse_auth(&gt_status(serde_json::json!([row])));
        assert_eq!(
            revoked.status,
            SourceControlProviderAuthStatus::Unauthenticated
        );
        let refined = refine_unknown_remote(
            "git@forgejo.local:maria/project.git",
            None,
            &serde_json::json!([login_row(3000, true)]).to_string(),
        );
        assert_eq!(
            refined,
            Some(info(
                "forgejo",
                "Forgejo / Gitea",
                "http://forgejo.local:3000"
            ))
        );
    }

    #[test]
    fn does_not_choose_a_default_login_across_ambiguous_ssh_server_ports() {
        let raw = serde_json::json!([login_row(3000, true), login_row(4000, false)]).to_string();
        let logins = parse_forgejo_logins(&raw);
        let remote = parse_forgejo_remote("git@forgejo.local:maria/project.git").unwrap();
        assert_eq!(
            parse_forgejo_remote("forgejo.local:maria/project.git")
                .map(|other| (other.host, other.ssh, other.path)),
            Some((remote.host.clone(), remote.ssh, remote.path.clone()))
        );
        let url_of = |remote: &_, requested, host_only| {
            match_forgejo_login(&logins, remote, requested, host_only).map(|login| login.url)
        };
        let second = Some("http://forgejo.local:4000".to_owned());
        assert_eq!(url_of(&remote, None, false), None);
        assert_eq!(url_of(&remote, Some("forgejo.local:4000"), false), second);
        assert_eq!(url_of(&remote, Some("other.local:4000"), false), None);
        let alias = parse_forgejo_remote("git@ssh.forgejo.local:maria/project.git").unwrap();
        assert_eq!(url_of(&alias, Some("forgejo.local:4000"), false), None);
        let refined = refine_unknown_remote(
            "git@forgejo.local:maria/project.git",
            Some("forgejo.local:4000"),
            &raw,
        );
        assert_eq!(refined.map(|info| info.base_url), second);
        let https = parse_forgejo_remote("http://forgejo.local:4000/maria/project.git").unwrap();
        assert_eq!(url_of(&https, None, false), second);
        let host_only = parse_forgejo_remote("http://forgejo.local:4000");
        if let Some(host_only) = &host_only {
            assert_eq!(url_of(host_only, None, true), second);
        }
        let mut mounted = logins.clone();
        mounted[0].name = "maria@one".to_owned();
        mounted[0].url = "http://forgejo.local:4000/one".to_owned();
        mounted[1].name = "maria@two".to_owned();
        mounted[1].url = "http://forgejo.local:4000/two".to_owned();
        assert!(
            host_only
                .as_ref()
                .is_some_and(|remote| match_forgejo_login(&mounted, remote, None, true).is_none())
        );
        let mut root_and_mounted = vec![logins[1].clone(), logins[0].clone()];
        root_and_mounted[1].url = "http://forgejo.local:4000/gitea".to_owned();
        let under =
            parse_forgejo_remote("http://forgejo.local:4000/gitea/maria/project.git").unwrap();
        assert_eq!(
            match_forgejo_login(&root_and_mounted, &under, None, false).map(|login| login.url),
            Some("http://forgejo.local:4000/gitea".to_owned())
        );
    }

    fn host_on_path() -> Arc<HostServices> {
        Arc::new(HostServices {
            platform: "linux".into(),
            architecture: "x64".into(),
            environment: Default::default(),
            resolve_executable: Arc::new(|command, _, _| Some(command.to_owned())),
        })
    }

    async fn probe(
        list_logins: ListLogins,
        get_account: Option<GetAccount>,
        process: ProcessRun,
    ) -> SourceControlProviderDiscoveryItem {
        let spec = make_discovery(
            Some(list_logins),
            get_account,
            process,
            host_on_path(),
            "/home/maria".into(),
        );
        let SourceControlProviderDiscoverySpec::ManagedCli(spec) = spec else {
            panic!("expected a managed CLI");
        };
        (spec.probe)("/repo".into()).await
    }

    fn login(url: &str) -> ForgejoLogin {
        ForgejoLogin {
            name: "forgejo.local:3000".into(),
            url: url.into(),
            ssh_host: None,
            valid: None,
            error: None,
            user: String::new(),
            is_default: false,
        }
    }

    fn spawn_error() -> Value {
        serde_json::json!({
            "_tag": "VcsProcessSpawnError",
            "cause": { "reason": { "_tag": "NotFound", "module": "ChildProcess" } },
        })
    }

    #[tokio::test]
    async fn discovers_fj_first_and_retains_configured_authentication_failures() {
        use SourceControlProviderAuthStatus::{Authenticated, Unauthenticated, Unknown};
        for (scenario, status, account) in [
            ("authenticated", Authenticated, Some("maria")),
            ("revoked", Unauthenticated, None),
            ("missing", Authenticated, Some("maria")),
            ("invalid-storage", Unknown, None),
        ] {
            let commands = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&commands);
            let list_logins: ListLogins = Arc::new(move |cwd, _, remote_url| {
                assert_eq!(remote_url, "http://forgejo.local:3000/maria/project.git");
                let result = if scenario == "invalid-storage" {
                    Err(
                        ForgejoCliError::new("fj", &cwd, "fj authentication storage is invalid.")
                            .with_reason("authentication"),
                    )
                } else {
                    Ok(vec![login("http://forgejo.local:3000")])
                };
                Box::pin(async move { result })
            });
            let get_account: GetAccount = Arc::new(move |cwd, base_url| {
                assert_eq!(scenario, "authenticated");
                assert_eq!(
                    (cwd.as_str(), base_url.as_str()),
                    ("/repo", "http://forgejo.local:3000")
                );
                Box::pin(async { Ok("maria".to_owned()) })
            });
            let process: ProcessRun = Arc::new(move |input| {
                seen.lock()
                    .unwrap()
                    .push(format!("{} {}", input.command, input.args.join(" ")));
                let result = match (input.command.as_str(), input.args[0].as_str()) {
                    ("git", _) => Ok(output("http://forgejo.local:3000/maria/project.git\n", 0)),
                    ("fj", _) if scenario == "missing" => Err(spawn_error()),
                    ("fj", "version") => Ok(output("fj 0.10.0", 0)),
                    ("fj", "auth") => Ok(output("", 0)),
                    ("fj", _) => Ok(output("", i64::from(scenario == "revoked"))),
                    (_, "--version") => Ok(output("gt version 0.1.0", 0)),
                    _ => {
                        let mut row = login_row(3000, true);
                        row["verified"] = true.into();
                        Ok(output(&serde_json::json!([row]).to_string(), 0))
                    }
                };
                Box::pin(async move { result })
            });
            let item = probe(list_logins, Some(get_account), process).await;
            let expected = if scenario == "missing" { "gt" } else { "fj" };
            assert_eq!(item.executable.as_deref(), Some(expected), "{scenario}");
            assert_eq!(item.auth.status, status, "{scenario}");
            if scenario == "authenticated" || scenario == "missing" {
                assert_eq!(item.auth.host.as_deref(), Some("forgejo.local:3000"));
            }
            assert_eq!(item.auth.account.as_deref(), account, "{scenario}");
            let commands = commands.lock().unwrap();
            assert_eq!(
                commands.iter().any(|command| command.starts_with("gt ")),
                scenario == "missing"
            );
            assert!(commands.iter().any(|command| command == "fj version"));
        }
    }

    #[tokio::test]
    async fn explains_a_slow_fj_instead_of_advising_an_install_when_gt_is_absent() {
        let list_logins: ListLogins = Arc::new(|_, _, _| Box::pin(async { Ok(Vec::new()) }));
        let process: ProcessRun = Arc::new(|input| {
            let result = match input.command.as_str() {
                "git" => Ok(output("", 0)),
                "fj" => Err(serde_json::json!({
                    "_tag": "VcsProcessTimeoutError", "timeoutMs": 5000,
                })),
                _ => Err(spawn_error()),
            };
            Box::pin(async move { result })
        });
        let item = probe(list_logins, None, process).await;
        assert_eq!(item.status, "missing");
        assert_eq!(item.executable.as_deref(), Some("fj"));
        assert!(item.install_hint.contains("`fj version` timed out"));
        assert!(!item.install_hint.contains("Install"));
    }

    #[tokio::test]
    async fn does_not_call_a_valid_fj_login_on_an_http_only_server_unauthenticated() {
        let list_logins: ListLogins =
            Arc::new(|_, _, _| Box::pin(async { Ok(vec![login("http://forgejo.local:3000")]) }));
        let process: ProcessRun = Arc::new(|input| {
            let result = match (input.command.as_str(), input.args[0].as_str()) {
                ("git", _) => Ok(output("", 2)),
                ("fj", "version") => Ok(output("fj v0.7.0", 0)),
                ("fj", _) => Ok(output("currently signed into maria@forgejo.local:3000", 0)),
                _ => Err(spawn_error()),
            };
            Box::pin(async move { result })
        });
        let item = probe(list_logins, None, process).await;
        assert_eq!(item.executable.as_deref(), Some("fj"));
        assert_ne!(
            item.auth.status,
            SourceControlProviderAuthStatus::Unauthenticated
        );
    }

    #[tokio::test]
    async fn gives_identities_the_browser_url_of_the_login_that_serves_them() {
        for (remote, base_url) in [
            (
                "http://forge.test:3000/git/team/repo.git",
                "http://forge.test:3000/git/",
            ),
            (
                "ssh://git@ssh.forge.test/team/repo.git",
                "http://forge.test:3000/git",
            ),
        ] {
            let refined =
                refine_repository_identity(identity(remote, None), &unknown, &served(base_url))
                    .await
                    .unwrap();
            assert_eq!(refined.provider.as_deref(), Some("forgejo"));
            assert_eq!(
                refined.web_url.as_deref(),
                Some("http://forge.test:3000/git/team/repo")
            );
        }
        let github = identity("https://github.com/team/repo.git", Some("github"));
        let refined =
            refine_repository_identity(github.clone(), &unknown, &served("http://forge.test"))
                .await
                .unwrap();
        assert_eq!(refined, github);
        let unserved = identity("http://forge.test:3000/team/repo.git", None);
        let asked = Mutex::new(Vec::new());
        let nobody = |_: &str, context: &SourceControlProviderContext| -> Resolved {
            asked.lock().unwrap().push(context.provider.clone());
            Box::pin(async { Ok(None) })
        };
        let refined = refine_repository_identity(unserved.clone(), &unknown, &nobody)
            .await
            .unwrap();
        assert_eq!(refined, unserved);
        assert_eq!(*asked.lock().unwrap(), [unknown("").unwrap()]);
    }

    #[tokio::test]
    async fn names_the_web_server_behind_an_ssh_alias() {
        let forgejo = info("forgejo", "Forgejo", "https://ssh.forge.test");
        let ssh = context(forgejo.clone(), "git@ssh.forge.test:team/repo.git");
        let resolve = served("http://forge.test:3000/git");
        let host = resolve_remote_web_host("/repo", &ssh, &unknown, &resolve)
            .await
            .unwrap();
        assert_eq!(host.as_deref(), Some("forge.test:3000"));
        let http = context(forgejo, "https://forge.test:3000/team/repo.git");
        let host = resolve_remote_web_host("/repo", &http, &unknown, &resolve)
            .await
            .unwrap();
        assert_eq!(host, None);
        let nobody = |_: &str, _: &SourceControlProviderContext| -> Resolved {
            Box::pin(async { Ok(None) })
        };
        let host = resolve_remote_web_host("/repo", &ssh, &unknown, &nobody)
            .await
            .unwrap();
        assert_eq!(host, None);
    }

    #[test]
    fn refines_an_unknown_remote_from_the_gt_logins() {
        let logins = |ports: &[u16]| {
            let rows: Vec<_> = ports
                .iter()
                .enumerate()
                .map(|(index, port)| {
                    serde_json::json!({
                        "host": format!("http://forgejo.local:{port}"), "user": "maria",
                        "active": index == 0, "credential_available": true,
                    })
                })
                .collect();
            Value::from(rows).to_string()
        };
        let remote = "git@forgejo.local:maria/project.git";
        assert_eq!(
            refine_unknown_remote(remote, None, &logins(&[3000])),
            Some(info(
                "forgejo",
                "Forgejo / Gitea",
                "http://forgejo.local:3000"
            ))
        );
        let refined =
            refine_unknown_remote(remote, Some("forgejo.local:4000"), &logins(&[3000, 4000]));
        assert_eq!(refined.unwrap().base_url, "http://forgejo.local:4000");
    }
}
