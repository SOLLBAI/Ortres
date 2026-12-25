#![allow(dead_code)]

//! Port of `packages/source-control-core/src/shared/definition.ts` lines 406–729: the URL
//! readers a host definition is built from and the project/link comparisons.

use ortres_shared::git_remote::canonical_repository_path;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;

use super::{
    ChangeRequestHostIdentity, ChangeRequestProjectIdentity, CommitLink, CommitUrlInput, IssueLink,
    ParsedChangeRequestUrl, SourceControlDefinition,
};

/// `SourceControlHostSettingsSchema`: the host's settings fields by name, each with its schema.
pub type SourceControlHostSettingsSchema = serde_json::Map<String, serde_json::Value>;

/// The largest integer `Number.isSafeInteger` accepts.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `FULL_COMMIT_SHA`.
fn is_full_commit_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "http")
}

/// `url.host`: the hostname, with the port unless it is the scheme's default.
fn url_host(url: &Url) -> String {
    let hostname = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{hostname}:{port}"),
        None => hostname.to_owned(),
    }
}

fn hostname(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_lowercase()
}

/// The first two groups of `route` in the path, both non-empty.
fn path_groups<'a>(url: &'a Url, route: &Regex) -> Option<(&'a str, &'a str)> {
    let captures = route.captures(url.path())?;
    let first = captures.get(1)?.as_str();
    let second = captures.get(2)?.as_str();
    (!first.is_empty() && !second.is_empty()).then_some((first, second))
}

/// `Number(text)` when it is a positive safe integer.
fn positive_safe_integer(text: &str) -> Option<u64> {
    let text = js_trim(text);
    let number = text.parse::<f64>().ok()?;
    (number.fract() == 0.0 && number > 0.0 && number <= MAX_SAFE_INTEGER as f64)
        .then_some(number as u64)
}

/// `parseCommitPath`.
pub fn parse_commit_path(url: &Url, route: &Regex) -> Option<CommitLink> {
    if !is_web(url) {
        return None;
    }
    let (repository, sha) = path_groups(url, route)?;
    is_full_commit_sha(sha).then(|| CommitLink {
        host: hostname(url),
        repository: canonical_repository_path(repository),
        sha: sha.to_lowercase(),
        authority: url.port().map(|_| url_host(url).to_lowercase()),
    })
}

/// `buildCommitUrl`.
pub fn build_commit_url(input: &CommitUrlInput, route: &str) -> Option<String> {
    if input.repository.is_empty() || !is_full_commit_sha(&input.sha) {
        return None;
    }
    let base = match input.web_url.as_deref().filter(|url| !url.is_empty()) {
        Some(web_url) => web_url.to_owned(),
        None => format!(
            "{}/{}",
            remote_web_origin(&input.host, input.remote_url.as_deref()),
            input.repository
        ),
    };
    let mut url = Url::parse(&base).ok()?;
    if !is_web(&url) {
        return None;
    }
    let path =
        change_request_url_below(url.path(), &format!("{route}/{}", input.sha.to_lowercase()));
    url.set_path(&path);
    // Only URLs without a host refuse these, and a web URL has one.
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

/// Reads a change request from `url` with `route`, whose first group is the repository path and
/// second the number.
pub fn parse_change_request_path(url: &Url, route: &Regex) -> Option<ParsedChangeRequestUrl> {
    if !is_web(url) {
        return None;
    }
    let (repository, number) = path_groups(url, route)?;
    let number = positive_safe_integer(number)?;
    Some(ParsedChangeRequestUrl {
        host: hostname(url),
        repository: canonical_repository_path(repository),
        number,
        authority: None,
        repository_url: format!("{}/{repository}", url.origin().ascii_serialization()),
    })
}

/// Reads an issue from `url` with `route`, whose groups are the scope and the issue number.
pub fn parse_issue_path(url: &Url, route: &Regex) -> Option<IssueLink> {
    if !is_web(url) {
        return None;
    }
    let (scope, number) = path_groups(url, route)?;
    let number = positive_safe_integer(number)?;
    Some(IssueLink {
        host: hostname(url),
        scope: scope.to_lowercase(),
        scope_alias: None,
        key: number.to_string(),
    })
}

/// Reads a repository page from `url` with `route`, whose first group is the repository path.
pub fn repository_url_from_page_path(url: &Url, route: &Regex) -> Option<String> {
    let repository = route.captures(url.path())?.get(1)?.as_str();
    if repository.is_empty() {
        return None;
    }
    // Keeps the credentials and port a private clone relies on.
    let mut repository_url = url.clone();
    repository_url.set_path(&format!("/{repository}"));
    repository_url.set_query(None);
    repository_url.set_fragment(None);
    Some(repository_url.to_string())
}

/// `changeRequestUrlBelow`.
pub fn change_request_url_below(web_url: &str, route: &str) -> String {
    format!("{}/{route}", web_url.trim_end_matches('/'))
}

/// An HTTP remote on `host` names the server's web origin, port included; SSH remotes do not.
pub fn remote_web_origin(host: &str, remote_url: Option<&str>) -> String {
    let wanted = host.to_lowercase();
    // SSH remotes do not specify the server's web origin.
    if let Ok(remote) = Url::parse(remote_url.unwrap_or_default())
        && is_web(&remote)
        && (hostname(&remote) == wanted || url_host(&remote).to_lowercase() == wanted)
    {
        return remote.origin().ascii_serialization();
    }
    format!("https://{host}")
}

/// `defineSourceControl`.
pub fn define_source_control(definition: SourceControlDefinition) -> SourceControlDefinition {
    definition
}

/// `isChangeRequestAuthorityOfProject`, given the link's `authority`.
pub fn is_change_request_authority_of_project(
    identity: &ChangeRequestProjectIdentity,
    authority: Option<&str>,
) -> bool {
    let Some(authority) = authority else {
        return true;
    };
    // SSH remotes do not specify the server's HTTP port.
    if let Some(locator) = &identity.locator
        && let Ok(remote) = Url::parse(&locator.remote_url)
        && is_web(&remote)
    {
        return url_host(&remote).to_lowercase() == authority;
    }
    true
}

/// The host of the project's repository key, or `kind` when the key has none.
pub fn project_change_request_host(
    identity: Option<&ChangeRequestHostIdentity>,
    kind: Option<&str>,
) -> Option<String> {
    let host = identity
        .and_then(|identity| identity.canonical_key.as_deref())
        .and_then(|key| key.split('/').next())
        .map(js_trim)
        .filter(|host| !host.is_empty());
    match host {
        Some(host) => Some(host.to_lowercase()),
        None => kind.map(str::to_owned),
    }
}

/// `projectHost` is the project's `changeRequestHost`.
pub fn is_change_request_on_project_host(
    project_host: &str,
    identity: &ChangeRequestProjectIdentity,
    link_host: &str,
    link_authority: Option<&str>,
) -> bool {
    if !is_change_request_authority_of_project(identity, link_authority) {
        return false;
    }
    project_host == link_host.to_lowercase() || Some(project_host) == link_authority
}

fn project_repository_path(identity: &ChangeRequestProjectIdentity) -> Option<String> {
    if let Some(display_name) = &identity.display_name {
        return Some(display_name.clone());
    }
    match (identity.owner.as_deref(), identity.name.as_deref()) {
        (Some(owner), Some(name)) if !owner.is_empty() && !name.is_empty() => {
            Some(format!("{owner}/{name}"))
        }
        _ => None,
    }
}

/// `isChangeRequestInProjectRepository`.
pub fn is_change_request_in_project_repository(
    project_host: &str,
    identity: &ChangeRequestProjectIdentity,
    link_host: &str,
    link_repository: &str,
    link_authority: Option<&str>,
) -> bool {
    project_repository_path(identity).is_some_and(|repository| {
        canonical_repository_path(&repository) == canonical_repository_path(link_repository)
            && is_change_request_on_project_host(project_host, identity, link_host, link_authority)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::ChangeRequestHostLocator;
    use super::*;

    const SHA: &str = "0123456789ABCDEF0123456789abcdef01234567";

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    fn route(pattern: &str) -> Regex {
        Regex::new(pattern).unwrap()
    }

    fn identity(remote_url: &str) -> ChangeRequestProjectIdentity {
        ChangeRequestProjectIdentity {
            canonical_key: None,
            locator: Some(ChangeRequestHostLocator {
                remote_url: remote_url.to_owned(),
            }),
            web_url: None,
            display_name: None,
            owner: Some("Acme".to_owned()),
            name: Some("Web".to_owned()),
        }
    }

    #[test]
    fn reads_commit_change_request_and_issue_paths() {
        let commit = parse_commit_path(
            &url(&format!("http://Host.test:8080/Acme/Web/commit/{SHA}")),
            &route(r"^/(.+)/commit/([^/]+)$"),
        )
        .unwrap();
        assert_eq!(commit.host, "host.test");
        assert_eq!(commit.repository, "acme/web");
        assert_eq!(commit.sha, SHA.to_lowercase());
        assert_eq!(commit.authority.as_deref(), Some("host.test:8080"));

        let change = parse_change_request_path(
            &url("https://host.test/Acme/Web/pull/7"),
            &route(r"^/(.+)/pull/(\d+)$"),
        )
        .unwrap();
        assert_eq!(change.number, 7);
        assert_eq!(change.repository_url, "https://host.test/Acme/Web");

        let issues = route(r"^/(.+)/issues/(\d+)$");
        let issue = parse_issue_path(&url("https://host.test/Acme/Web/issues/3"), &issues).unwrap();
        assert_eq!(
            (issue.scope.as_str(), issue.key.as_str()),
            ("acme/web", "3")
        );
        assert_eq!(
            parse_issue_path(&url("https://host.test/a/b/issues/0"), &issues),
            None
        );
        assert_eq!(
            parse_issue_path(&url("ssh://host.test/a/b/issues/1"), &issues),
            None
        );
    }

    #[test]
    fn builds_commit_urls_below_the_web_or_remote_origin() {
        let mut input = CommitUrlInput {
            host: "host.test".to_owned(),
            repository: "acme/web".to_owned(),
            remote_url: Some("http://user@host.test:8080/acme/web.git".to_owned()),
            web_url: None,
            sha: SHA.to_owned(),
        };
        assert_eq!(
            build_commit_url(&input, "commit"),
            Some(format!(
                "http://host.test:8080/acme/web/commit/{}",
                SHA.to_lowercase()
            ))
        );
        input.web_url = Some("https://u:p@other.test/base/?q=1#h".to_owned());
        assert_eq!(
            build_commit_url(&input, "commit"),
            Some(format!(
                "https://other.test/base/commit/{}",
                SHA.to_lowercase()
            ))
        );
        input.sha = "abc".to_owned();
        assert_eq!(build_commit_url(&input, "commit"), None);
        assert_eq!(
            remote_web_origin("host.test", Some("git@host.test:acme/web")),
            "https://host.test"
        );
        assert_eq!(
            repository_url_from_page_path(
                &url("https://u@host.test:8443/acme/web/tree/main?x=1"),
                &route(r"^/([^/]+/[^/]+)/tree/"),
            ),
            Some("https://u@host.test:8443/acme/web".to_owned())
        );
    }

    #[test]
    fn compares_links_with_the_project() {
        let project = identity("https://host.test:8443/Acme/Web");
        assert!(is_change_request_in_project_repository(
            "host.test",
            &project,
            "Host.test",
            "acme/web",
            None,
        ));
        assert!(!is_change_request_on_project_host(
            "host.test",
            &project,
            "host.test",
            Some("host.test:9000"),
        ));
        assert!(is_change_request_authority_of_project(
            &identity("git@host.test:acme/web"),
            Some("host.test:9000"),
        ));
        let keyed = ChangeRequestHostIdentity {
            canonical_key: Some("Host.test/acme/web".to_owned()),
            locator: None,
            web_url: None,
        };
        assert_eq!(
            project_change_request_host(Some(&keyed), Some("unknown")),
            Some("host.test".to_owned())
        );
        assert_eq!(
            project_change_request_host(None, Some("unknown")),
            Some("unknown".to_owned())
        );
    }
}
