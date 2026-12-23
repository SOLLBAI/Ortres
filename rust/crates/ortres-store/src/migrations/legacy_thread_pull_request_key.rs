//! Frozen for migrations 050 and 064: the change request URL parsing and key normalization they
//! shipped with. Migrations are history, so they must not follow the live source control hosts.

use ortres_shared::url::parse_url;

use crate::payload_scalars::js_trim;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

struct FrozenLink {
    host: String,
    repository: String,
    number: u64,
    authority: Option<String>,
}

/// `ThreadPullRequestKey`; its `number` is always the linked one.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LegacyThreadPullRequestKey {
    pub host: String,
    pub repository: String,
}

fn azure_repository(key: &str) -> Option<String> {
    let parts: Vec<&str> = key.split('/').collect();
    if let [
        "ssh.dev.azure.com" | "vs-ssh.visualstudio.com",
        "v3",
        organization,
        project,
        repository,
    ] = parts[..]
        && ![organization, project, repository].contains(&"")
    {
        return Some(format!(
            "dev.azure.com/{organization}/{project}/_git/{repository}"
        ));
    }
    let (organization, rest) = key.split_once('.')?;
    let rest: Vec<&str> = rest.strip_prefix("visualstudio.com/")?.split('/').collect();
    let ([project, "_git", repository] | ["defaultcollection", project, "_git", repository]) =
        rest[..]
    else {
        return None;
    };
    (![organization, project, repository].contains(&""))
        .then(|| format!("dev.azure.com/{organization}/{project}/_git/{repository}"))
}

fn canonical_repository_key(key: &str) -> String {
    azure_repository(key).unwrap_or_else(|| key.to_owned())
}

fn is_host_of(hostname: &str, apex: &str, label: &str) -> bool {
    hostname == apex
        || hostname
            .strip_suffix(apex)
            .is_some_and(|rest| rest.ends_with('.'))
        || hostname.split('.').any(|part| part == label)
}

/// The repository path and number around the last `marker` that `accepts` the segments before it:
/// `^\/(<repository>)\/<marker>\/(\d+)(?:\/|$)`.
fn change_request<'a>(
    segments: &[&'a str],
    marker: &[&str],
    accepts: impl Fn(&[&str]) -> bool,
) -> Option<(String, &'a str)> {
    (1..segments.len()).rev().find_map(|at| {
        let (repository, rest) = segments.split_at(at);
        let number = *rest.get(marker.len())?;
        let digits = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
        (digits && rest.starts_with(marker) && !repository.contains(&"") && accepts(repository))
            .then(|| (repository.join("/"), number))
    })
}

fn claim(host: &str, (repository, number): (String, &str)) -> Option<FrozenLink> {
    let number = number.parse::<u64>().ok()?;
    (1..=MAX_SAFE_INTEGER)
        .contains(&number)
        .then(|| FrozenLink {
            host: host.to_owned(),
            repository: repository.to_lowercase(),
            number,
            authority: None,
        })
}

fn parse_change_request_url(target_url: &str) -> Option<FrozenLink> {
    let url = parse_url(target_url, None)?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let host = url.host_str()?.to_lowercase();
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.clone(),
    };
    let segments: Vec<&str> = url.path().strip_prefix('/')?.split('/').collect();
    let owner_and_name = |repository: &[&str]| repository.len() == 2;
    let nested = |repository: &[&str]| repository.len() >= 2;
    if host == "git.cafe" || host == "staging.git.cafe" {
        for marker in ["pull", "pulls"] {
            if let Some(found) = change_request(&segments, &[marker], owner_and_name) {
                return claim(&host, found);
            }
        }
    } else {
        if is_host_of(&host, "github.com", "github")
            && let Some(found) = change_request(&segments, &["pull"], owner_and_name)
        {
            return claim(&host, found);
        }
        if let Some(found) = change_request(&segments, &["pulls"], nested) {
            return claim(&host, found).map(|link| FrozenLink {
                authority: Some(authority),
                ..link
            });
        }
        if let Some(found) = change_request(&segments, &["-", "merge_requests"], nested) {
            return claim(&host, found);
        }
        if is_host_of(&host, "bitbucket.org", "bitbucket")
            && let Some(found) = change_request(&segments, &["pull-requests"], owner_and_name)
        {
            return claim(&host, found);
        }
    }
    let azure = change_request(&segments, &["pullrequest"], |repository| {
        repository.len() >= 2 && repository[repository.len() - 2] == "_git"
    })?;
    claim(&host, azure).map(|link| FrozenLink {
        authority: url.port().map(|_| authority),
        ..link
    })
}

fn normalize_thread_pull_request_key(link: &FrozenLink) -> LegacyThreadPullRequestKey {
    let host = link.authority.as_ref().unwrap_or(&link.host);
    let canonical = canonical_repository_key(&format!("{host}/{}", link.repository));
    let (host, repository) = canonical.split_once('/').unwrap_or((&canonical, ""));
    LegacyThreadPullRequestKey {
        host: host.to_owned(),
        repository: repository.to_owned(),
    }
}

/// `legacyThreadPullRequestKey`
pub(crate) fn legacy_thread_pull_request_key(
    repository: &str,
    number: f64,
    url: &str,
) -> LegacyThreadPullRequestKey {
    if let Some(parsed) =
        parse_change_request_url(url).filter(|parsed| parsed.number as f64 == number)
    {
        let canonical = canonical_repository_key(&format!("{}/{}", parsed.host, parsed.repository));
        if parsed.authority.is_some() || canonical.starts_with("dev.azure.com/") {
            return normalize_thread_pull_request_key(&parsed);
        }
    }
    let host = match parse_url(url, None) {
        Some(url) => js_trim(url.host_str().unwrap_or_default()).to_lowercase(),
        None => "unknown".to_owned(),
    };
    LegacyThreadPullRequestKey {
        host: if host.is_empty() {
            "unknown".to_owned()
        } else {
            host
        },
        repository: js_trim(repository).to_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(url: &str) -> (String, String) {
        let key = legacy_thread_pull_request_key(" Linked/Repo ", 7.0, url);
        (key.host, key.repository)
    }

    #[test]
    fn takes_the_repository_from_urls_that_name_one_more_exactly() {
        for (url, host, repository) in [
            (
                "http://Forge.example:3000/Acme/Web/pulls/7/files",
                "forge.example:3000",
                "acme/web",
            ),
            (
                "https://forge.example/a/b/pulls/3/pulls/7",
                "forge.example",
                "a/b/pulls/3",
            ),
            (
                "https://dev.azure.com/Org/Project/_git/Web/pullrequest/7",
                "dev.azure.com",
                "org/project/_git/web",
            ),
            (
                "https://org.visualstudio.com/DefaultCollection/Project/_git/Web/pullrequest/7",
                "dev.azure.com",
                "org/project/_git/web",
            ),
            (
                "https://org.visualstudio.com/project/_git/web/pullrequest/7",
                "dev.azure.com",
                "org/project/_git/web",
            ),
            (
                "https://tfs.example:8443/_git/web/pullrequest/7?view=files",
                "tfs.example:8443",
                "_git/web",
            ),
        ] {
            assert_eq!(key(url), (host.to_owned(), repository.to_owned()), "{url}");
        }
    }

    #[test]
    fn keeps_the_linked_repository_otherwise() {
        for (url, host) in [
            ("https://GitHub.com/acme/web/pull/7", "github.com"),
            ("https://git.cafe/acme/web/pulls/7", "git.cafe"),
            ("https://gitlab.com/a/b/c/-/merge_requests/7", "gitlab.com"),
            (
                "https://bitbucket.org/acme/web/pull-requests/7",
                "bitbucket.org",
            ),
            ("https://tfs.example/_git/web/pullrequest/7", "tfs.example"),
            (
                "https://forge.example:3000/acme/web/pulls/8",
                "forge.example",
            ),
            ("https://forge.example:3000/web/pulls/7", "forge.example"),
            ("ftp://forge.example/acme/web/pulls/7", "forge.example"),
            ("mailto:someone", "unknown"),
            ("not a url", "unknown"),
        ] {
            assert_eq!(
                key(url),
                (host.to_owned(), "linked/repo".to_owned()),
                "{url}"
            );
        }
    }
}
