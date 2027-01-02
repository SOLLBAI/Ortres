//! Port of `apps/server/src/pullRequest/pullRequestTarget.ts`: the pull request a URL, or a
//! repository and number, names.

use serde_json::Value;

use super::pull_request_service::filter_options_limit::{host_identity, selector_identity};
use super::pull_request_sync_key::{PullRequestRef, host_of, pull_request_sync_key};
use crate::forge::source_control_azure_devops::shared_definition as azure_devops;
use crate::forge::source_control_bitbucket::shared_definition as bitbucket;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::forge::source_control_cursor_origin::shared_definition as cursor_origin;
use crate::forge::source_control_definitions::registry::canonicalize_git_cafe_pull_request_url;
use crate::forge::source_control_forgejo::shared_definition as forgejo;
use crate::forge::source_control_gitcafe::shared_definition as gitcafe;
use crate::forge::source_control_github::shared_definition as github;
use crate::forge::source_control_gitlab::shared_definition as gitlab;
use crate::forge::source_control_tanstack_source::shared_definition as tanstack_source;
use crate::server_source_control_provider::RepositoryIdentity;
use crate::source_control::thread_pull_requests::{ThreadPullRequestKeySource, ThreadPullRequests};

/// `PullRequestTarget`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestTarget {
    pub url: Option<String>,
    pub repository: Option<String>,
    pub number: Option<u64>,
    pub host: Option<String>,
}

/// `ResolvedTarget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub url: String,
}

impl ResolvedTarget {
    pub fn key_source(&self) -> ThreadPullRequestKeySource {
        ThreadPullRequestKeySource {
            host: self.host.clone(),
            repository: self.repository.clone(),
            number: self.number,
            authority: None,
            url: Some(self.url.clone()),
        }
    }
}

/// `PullRequestTargetError`, and the identity only Node can decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    UrlInvalid,
    Incomplete,
    HostRequired,
    UrlUnavailable,
    RepositoryInvalid,
    Undecodable,
}

impl TargetError {
    pub fn message(self) -> &'static str {
        match self {
            Self::UrlInvalid => {
                "This is not a recognised pull request URL. Pass repository and number instead."
            }
            Self::Incomplete => "Pass either url, or both repository and number.",
            Self::HostRequired => {
                "This thread's project has no recognised remote. Pass host or url."
            }
            Self::UrlUnavailable => {
                "This thread's project is on a host with no known pull request URL shape. Pass url."
            }
            Self::RepositoryInvalid => "Pass repository as owner/repo, without the host.",
            Self::Undecodable => "The project's repository could not be read.",
        }
    }
}

/// The project's repository; `None` for a project without one.
pub fn identity_of(project: Option<&Value>) -> Result<Option<RepositoryIdentity>, TargetError> {
    let identity = project.map(|project| &project["repositoryIdentity"]);
    match identity.filter(|identity| !identity.is_null()) {
        None => Ok(None),
        Some(identity) => serde_json::from_value(identity.clone())
            .map(Some)
            .map_err(|_| TargetError::Undecodable),
    }
}

fn tracked_repositories_of(
    project: Option<&Value>,
) -> Result<Vec<RepositoryIdentity>, TargetError> {
    let Some(tracked) = project.and_then(|project| project.get("trackedRepositories")) else {
        return Ok(Vec::new());
    };
    if tracked.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(tracked.clone()).map_err(|_| TargetError::Undecodable)
}

/// `definition.changeRequestUrl` of the host of `kind`; `None` for a host with no URL shape.
fn change_request_url(
    kind: &str,
    host: &str,
    repository: &str,
    number: u64,
    remote_url: Option<&str>,
) -> Option<String> {
    Some(match kind {
        github::KIND => {
            let definition = github::Definition::new();
            return definition.change_request_url(host, repository, number, remote_url, None);
        }
        gitlab::KIND => {
            gitlab::Definition::new().change_request_url(host, repository, number, remote_url, None)
        }
        forgejo::KIND => forgejo::Definition::new()
            .change_request_url(host, repository, number, remote_url, None),
        azure_devops::KIND => azure_devops::Definition::new()
            .change_request_url(host, repository, number, remote_url, None),
        bitbucket::KIND => {
            bitbucket::Definition::new().change_request_url(host, repository, number, None)
        }
        gitcafe::KIND => {
            gitcafe::Definition::new().change_request_url(host, repository, number, None)
        }
        cursor_origin::KIND => {
            cursor_origin::Definition::new().change_request_url(repository, number)
        }
        tanstack_source::KIND => {
            let definition = tanstack_source::Definition::new();
            return definition.change_request_url(host, repository, number, None);
        }
        _ => return None,
    })
}

/// `resolveTarget`.
pub fn resolve_target(
    definitions: &SourceControlDefinitionRegistry,
    links: &ThreadPullRequests,
    input: &PullRequestTarget,
    project: Option<&Value>,
) -> Result<ResolvedTarget, TargetError> {
    if let Some(url) = &input.url {
        let parsed = definitions.parse_change_request_url(url);
        let link = parsed.ok_or(TargetError::UrlInvalid)?.link;
        let key = links.normalize_thread_pull_request_key(&ThreadPullRequestKeySource {
            host: link.host,
            repository: link.repository,
            number: link.number,
            authority: link.authority,
            url: None,
        });
        return Ok(ResolvedTarget {
            host: key.host,
            repository: key.repository,
            number: key.number,
            url: canonicalize_git_cafe_pull_request_url(url),
        });
    }
    let (Some(repository), Some(number)) = (&input.repository, input.number) else {
        return Err(TargetError::Incomplete);
    };
    let mut identity = identity_of(project)?;
    if identity.is_none() {
        let named = repository.to_lowercase();
        let named_host = input.host.as_deref().map(str::to_lowercase);
        // The root's own remote, when it has one, stays the host: a selector carries no host.
        identity = tracked_repositories_of(project)?
            .into_iter()
            .find(|candidate| {
                let matches_repository = definitions
                    .repository_selector(Some(&selector_identity(candidate)))
                    .is_some_and(|selector| selector.to_lowercase() == named);
                let matches_host = named_host.as_ref().is_none_or(|named_host| {
                    definitions
                        .change_request_host(
                            Some(&host_identity(candidate)),
                            candidate.provider.as_deref(),
                        )
                        .is_some_and(|candidate_host| candidate_host.to_lowercase() == *named_host)
                });
                matches_repository && matches_host
            });
    }
    // Azure DevOps tools name the project's repository by its bare name, which no URL can be
    // built from, so it is read as the project's full repository path.
    let own = match (&identity, project) {
        (Some(identity), Some(project)) if !repository.contains('/') => {
            let reference = PullRequestRef {
                project_id: project["id"].as_str().unwrap_or_default().to_owned(),
                host: input.host.clone(),
                repository: repository.clone(),
                number: i64::try_from(number).unwrap_or(i64::MAX),
            };
            pull_request_sync_key(definitions, &reference, Some(identity))
        }
        _ => None,
    };
    let project_kind = identity.as_ref().and_then(|it| it.provider.as_deref());
    let project_host = identity
        .as_ref()
        .zip(project_kind)
        .and_then(|(it, kind)| definitions.change_request_host(Some(&host_of(it)), Some(kind)));
    let host = own
        .as_ref()
        .map(|key| key.host.clone())
        .or_else(|| input.host.clone())
        .or(project_host)
        .ok_or(TargetError::HostRequired)?
        .to_lowercase();
    let repository = own
        .map(|key| key.repository)
        .unwrap_or_else(|| repository.clone())
        .to_lowercase();
    // Without a URL, a public forge host says what shape its change request URLs take; any other
    // host is taken to run the project's own forge.
    let recognized = definitions.recognize_remote(&format!("https://{host}"));
    let kind = definitions
        .find_by_public_host(&host)
        .map(|definition| definition.definition().kind.clone())
        .or_else(|| {
            let recognized = recognized.map(|provider| provider.kind);
            recognized
                .filter(|kind| *kind == gitcafe::KIND)
                .or_else(|| project_kind.map(str::to_owned))
        });
    let remote_url = identity.as_ref().map(|it| it.locator.remote_url.as_str());
    let definition = kind.as_deref().map(|kind| definitions.get(Some(kind)));
    let url = definition.and_then(|definition| {
        let kind = &definition.definition().kind;
        change_request_url(kind, &host, &repository, number, remote_url)
    });
    let Some(url) = url else {
        // A known forge returns no URL when the repository is not in its shape.
        return Err(
            match definition.map(|definition| definition.definition().kind.as_str()) {
                None | Some("unknown") => TargetError::UrlUnavailable,
                Some(_) => TargetError::RepositoryInvalid,
            },
        );
    };
    let key = links.normalize_thread_pull_request_key(&ThreadPullRequestKeySource {
        host,
        repository,
        number,
        authority: None,
        url: Some(url.clone()),
    });
    Ok(ResolvedTarget {
        host: key.host,
        repository: key.repository,
        number: key.number,
        url: canonicalize_git_cafe_pull_request_url(&url),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use serde_json::json;

    use super::*;
    use crate::source_control::thread_pull_requests::thread_pull_requests;

    #[test]
    fn resolves_a_repository_that_only_a_tracked_folder_has_a_remote_for() {
        let definitions =
            crate::forge::source_control_definitions::registry::built_in_source_control_definitions()
                .unwrap();
        let links = thread_pull_requests().unwrap();
        let project = json!({
            "id": "multi",
            "workspaceRoot": "/w/multi",
            "repositoryIdentity": null,
            "trackedFolders": [{ "path": "/w/multi/mobile", "name": "mobile" }],
            "trackedRepositories": [{
                "canonicalKey": "github.com/acme/mobile",
                "locator": {
                    "source": "git-remote",
                    "remoteName": "origin",
                    "remoteUrl": "https://github.com/acme/mobile.git"
                },
                "provider": "github",
                "displayName": "acme/mobile",
                "owner": "acme",
                "name": "mobile"
            }]
        });
        let input = PullRequestTarget {
            repository: Some("acme/mobile".to_owned()),
            number: Some(12),
            ..PullRequestTarget::default()
        };
        let resolved = resolve_target(&definitions, &links, &input, Some(&project)).unwrap();
        assert_eq!(resolved.host, "github.com");
        assert_eq!(resolved.repository, "acme/mobile");
        assert_eq!(resolved.url, "https://github.com/acme/mobile/pull/12");
    }
}
