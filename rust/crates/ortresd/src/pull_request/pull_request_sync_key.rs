#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestSyncKey.ts`, with the
//! `normalizeThreadPullRequestKey` it calls for a key that carries no URL.

use ortres_shared::js_text::js_trim;
use ortres_store::pull_request_review_guides::ThreadPullRequestKey;
use serde::Deserialize;

use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::forge::source_control_core::shared_definition::{
    ChangeRequestHostIdentity, ChangeRequestHostLocator, RepositorySelectorIdentity,
};
use crate::server_source_control_provider::{RepositoryIdentity, RepositoryIdentityLocator};

/// `PullRequestRef`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestRef {
    pub project_id: String,
    pub host: Option<String>,
    pub repository: String,
    pub number: i64,
}

/// An own repository of a project, with the remote to fetch it from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnPullRequestRepository {
    pub host: String,
    pub repository: String,
    pub locator: RepositoryIdentityLocator,
}

fn selector_of(identity: &RepositoryIdentity) -> RepositorySelectorIdentity {
    RepositorySelectorIdentity {
        provider: identity.provider.clone(),
        display_name: identity.display_name.clone(),
        owner: identity.owner.clone(),
        name: identity.name.clone(),
    }
}

pub(crate) fn host_of(identity: &RepositoryIdentity) -> ChangeRequestHostIdentity {
    ChangeRequestHostIdentity {
        canonical_key: Some(identity.canonical_key.clone()),
        locator: Some(ChangeRequestHostLocator {
            remote_url: identity.locator.remote_url.clone(),
        }),
        web_url: identity.web_url.clone(),
    }
}

fn normalize(
    definitions: &SourceControlDefinitionRegistry,
    host: &str,
    repository: &str,
    number: i64,
) -> Option<ThreadPullRequestKey> {
    let canonical = definitions.canonical_repository_key(&format!(
        "{}/{}",
        js_trim(host).to_lowercase(),
        js_trim(repository).to_lowercase()
    ));
    let (host, repository) = canonical.split_once('/')?;
    Some(ThreadPullRequestKey {
        host: host.to_owned(),
        repository: repository.to_owned(),
        number,
    })
}

/// `pullRequestSyncKey`.
pub fn pull_request_sync_key(
    definitions: &SourceControlDefinitionRegistry,
    reference: &PullRequestRef,
    identity: Option<&RepositoryIdentity>,
) -> Option<ThreadPullRequestKey> {
    let host = identity.and_then(|identity| {
        definitions.change_request_host(Some(&host_of(identity)), identity.provider.as_deref())
    });
    // A host whose tools select a repository by something other than its path (Azure DevOps takes
    // the bare name) can only key such a reference through the project's own repository.
    let selected = identity.and_then(|identity| {
        let definition = definitions.find(identity.provider.as_deref()?)?;
        definition.repository_selector(&selector_of(identity))
    });
    if let (Some(identity), Some(selected)) = (identity, selected)
        && !reference.repository.contains('/')
    {
        let named = selected.map(|name| name.to_lowercase());
        if named != Some(reference.repository.to_lowercase())
            || reference
                .host
                .as_ref()
                .is_some_and(|asked| Some(asked.to_lowercase()) != host)
        {
            return None;
        }
        let (project_host, repository) = identity.canonical_key.split_once('/')?;
        if project_host.is_empty() {
            return None;
        }
        return normalize(definitions, project_host, repository, reference.number);
    }
    let resolved_host = reference.host.clone().or(host)?;
    normalize(
        definitions,
        &resolved_host,
        &reference.repository,
        reference.number,
    )
}

/// `ownPullRequestRepositories`: the repositories whose pull requests are the project's own, its
/// primary one, then the fork its `origin` remote names when that is on the same host.
pub fn own_pull_request_repositories(
    definitions: &SourceControlDefinitionRegistry,
    identity: Option<&RepositoryIdentity>,
) -> Vec<OwnPullRequestRepository> {
    let Some(identity) = identity else {
        return Vec::new();
    };
    let mut candidates = vec![identity.clone()];
    if let Some(origin) = &identity.origin
        && let Some((host, path)) = origin.canonical_key.split_once('/')
        && let Some(remote_url) = &origin.remote_url
        && identity.canonical_key.split('/').next() == Some(host)
    {
        candidates.push(RepositoryIdentity {
            canonical_key: origin.canonical_key.clone(),
            display_name: Some(
                origin
                    .display_name
                    .clone()
                    .unwrap_or_else(|| path.to_owned()),
            ),
            locator: RepositoryIdentityLocator {
                source: "git-remote".to_owned(),
                remote_name: "origin".to_owned(),
                remote_url: remote_url.clone(),
            },
            owner: None,
            name: None,
            ..identity.clone()
        });
    }
    candidates
        .into_iter()
        .filter_map(|candidate| {
            let reference = PullRequestRef {
                project_id: "own".to_owned(),
                host: None,
                repository: definitions
                    .repository_selector(Some(&selector_of(&candidate)))
                    .unwrap_or_default(),
                number: 1,
            };
            let key = pull_request_sync_key(definitions, &reference, Some(&candidate))?;
            Some(OwnPullRequestRepository {
                host: key.host,
                repository: key.repository,
                locator: candidate.locator,
            })
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;

    const CANONICAL_KEY: &str = "ssh.dev.azure.com/v3/org/project/web";

    fn reference(host: Option<&str>, repository: &str) -> PullRequestRef {
        PullRequestRef {
            project_id: "project".to_owned(),
            host: host.map(str::to_owned),
            repository: repository.to_owned(),
            number: 7,
        }
    }

    fn key(host: &str, repository: &str) -> Option<ThreadPullRequestKey> {
        Some(ThreadPullRequestKey {
            host: host.to_owned(),
            repository: repository.to_owned(),
            number: 7,
        })
    }

    #[test]
    fn resolves_references_named_by_the_bare_repository() {
        let definitions = built_in_source_control_definitions().expect("definitions");
        let identity = RepositoryIdentity {
            canonical_key: CANONICAL_KEY.to_owned(),
            provider: Some("azure-devops".to_owned()),
            name: Some("web".to_owned()),
            display_name: Some("v3/org/project/web".to_owned()),
            locator: RepositoryIdentityLocator {
                source: "git-remote".to_owned(),
                remote_name: "origin".to_owned(),
                remote_url: format!("https://{CANONICAL_KEY}"),
            },
            ..RepositoryIdentity::default()
        };
        let sync = |host, repository| {
            pull_request_sync_key(&definitions, &reference(host, repository), Some(&identity))
        };
        let expected = key("dev.azure.com", "org/project/_git/web");
        assert_eq!(sync(None, "web"), expected);
        assert_eq!(sync(Some("ssh.dev.azure.com"), "web"), expected);
        assert_eq!(sync(None, "other"), None);
        assert_eq!(sync(Some("unrelated.test"), "web"), None);
    }

    #[test]
    fn normalizes_complete_hosted_aliases_without_a_checkout() {
        let definitions = built_in_source_control_definitions().expect("definitions");
        let sync = |host, repository| {
            pull_request_sync_key(&definitions, &reference(host, repository), None)
        };
        assert_eq!(
            sync(Some("org.visualstudio.com"), "project/_git/web"),
            key("dev.azure.com", "org/project/_git/web")
        );
        assert_eq!(
            sync(Some("github.com"), "acme/web"),
            key("github.com", "acme/web")
        );
        assert_eq!(sync(None, "web"), None);
    }
}
