//! Port of `packages/source-control-forgejo/src/server/ForgejoSourceControlProvider.ts`,
//! lines 1-300.
//!
//! `providerAuth`, `probeSourceControlProvider`, `parseGitRemoteHost` and
//! `unknownRemoteProvider` are not ported. So `discovery.parseAuth` and the managed `probe` are
//! left out, and the identity functions are handed the unknown provider of a remote.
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
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::is_missing_executable;
use crate::forge::source_control_forgejo::server_forgejo_cli::{
    ForgejoCliError, ForgejoLogin, match_forgejo_login, parse_forgejo_logins, parse_forgejo_remote,
};
use crate::server_forgejo_pull_requests::ForgejoPullRequestSchema;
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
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
