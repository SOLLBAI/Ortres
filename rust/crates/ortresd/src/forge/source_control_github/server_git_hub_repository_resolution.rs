//! Port of `packages/source-control-github/src/server/gitHubRepositoryResolution.ts`.
#![allow(dead_code)]

use std::sync::LazyLock;

use indexmap::IndexMap;
use ortres_shared::git_remote::normalize_git_remote_url;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;

use super::server_git_hub_credentials::is_git_hub_host;
use super::shared_definition::Definition;
use crate::forge::source_control_core::shared_definition::http_url::parse_git_remote_host;
use crate::vcs_status::local::userless_scp_host;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepositoryLocator {
    pub host: String,
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchRemote {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepositoryName {
    pub owner: String,
    pub name: String,
}

static FETCH_REMOTE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(\S+)\s+(\S+)\s+\(fetch\)(?:\s+\[[^\]]+\])?$").ok());
static RESOLVED_MARK: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^remote\.(.+)\.gh-resolved\s+(\S+)$").ok());
static SCP_SSH_REMOTE_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+@([^:/]+):").ok());
static GIT_SUFFIX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)\.git/*$").ok());
static HTTP_SCHEME: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)^https?://").ok());
static PULL_REQUEST_NUMBER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^#?([1-9][0-9]*)$").ok());
static PULL_REQUEST_PATH: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/([^/]+)/([^/]+)/pull/([1-9][0-9]*)(?:/.*)?$").ok());
/// An additional dot is a real DNS host, never a github.com SSH alias.
static GITHUB_DOT_COM_SSH_ALIAS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^github\.com-[a-z0-9_-]+$").ok());

fn is_match(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(text))
}

/// The first two groups of a match.
fn pair(pattern: &LazyLock<Option<Regex>>, text: &str) -> Option<(String, String)> {
    let captures = pattern.as_ref()?.captures(text)?;
    Some((
        captures.get(1)?.as_str().into(),
        captures.get(2)?.as_str().into(),
    ))
}

/// `isSshRemoteUrl` in packages/shared/src/sourceControl.ts.
pub(crate) fn is_ssh_remote_url(remote_url: &str) -> bool {
    let trimmed = js_trim(remote_url);
    is_match(&SCP_SSH_REMOTE_PATTERN, trimmed)
        || trimmed.to_lowercase().starts_with("ssh://")
        || userless_scp_host(trimmed).is_some()
}

/// `owner/name` when both are there and nothing follows them.
fn owner_and_name<'a>(mut segments: impl Iterator<Item = &'a str>) -> Option<GitHubRepositoryName> {
    let owner = segments.next().filter(|owner| !owner.is_empty())?;
    let name = segments.next().filter(|name| !name.is_empty())?;
    segments.next().is_none().then(|| GitHubRepositoryName {
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

fn normalized_host(remote_url: &str) -> String {
    let key = normalize_git_remote_url(remote_url);
    key.split('/').next().unwrap_or_default().to_string()
}

/// `URL.host`: the port only when it is not the scheme's own.
fn url_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default().to_lowercase();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

pub fn parse_fetch_remotes(remotes: &str) -> Vec<FetchRemote> {
    // Partial clones append the promisor filter, e.g. `(fetch) [blob:none]`.
    remotes
        .split('\n')
        .filter_map(|line| pair(&FETCH_REMOTE, js_trim(line)))
        .map(|(name, url)| FetchRemote { name, url })
        .collect()
}

/// gh priority: marked default, upstream/github/origin, sole remote. `None` if ambiguous.
pub fn select_git_hub_base_repository(
    remotes: &str,
    resolved: &str,
    host: &str,
) -> Option<GitHubRepositoryName> {
    let host = host.to_lowercase();
    let mut repositories: IndexMap<String, GitHubRepositoryName> = IndexMap::new();
    for remote in parse_fetch_remotes(remotes) {
        let key = normalize_git_remote_url(&remote.url);
        let mut segments = key.split('/');
        let normalized_host = segments.next().unwrap_or_default();
        let remote_host = if !normalized_host.is_empty() && is_ssh_remote_url(&remote.url) {
            api_host_for_ssh_alias(normalized_host)
                .flatten()
                .unwrap_or(normalized_host)
        } else {
            normalized_host
        };
        if remote_host != host {
            return None;
        }
        repositories.insert(remote.name, owner_and_name(segments)?);
    }
    let mut marks = resolved
        .split('\n')
        .filter_map(|line| pair(&RESOLVED_MARK, js_trim(line)))
        .filter(|(name, _)| repositories.contains_key(name));
    let mark = marks.next();
    if marks.next().is_some() {
        return None;
    }
    if let Some((name, target)) = mark {
        if target == "base" {
            return repositories.get(&name).cloned();
        }
        return owner_and_name(target.to_lowercase().split('/'));
    }
    // gh ranks these names case-insensitively; a top-ranked tie has no defined winner.
    let score = |name: &str| {
        let name = name.to_lowercase();
        ["origin", "github", "upstream"]
            .iter()
            .position(|known| *known == name)
            .map_or(0, |index| index + 1)
    };
    let mut ranked: Vec<_> = repositories
        .into_iter()
        .map(|(name, repository)| (score(&name), repository))
        .collect();
    ranked.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let mut ranked = ranked.into_iter();
    let (top_score, top) = ranked.next()?;
    ranked
        .next()
        .is_none_or(|(next_score, _)| top_score > next_score)
        .then_some(top)
}

#[derive(Debug, Clone, Copy)]
pub struct ResolveGitHubRepositoryInput<'a> {
    pub remotes: &'a str,
    pub resolved: &'a str,
    pub host_hint: Option<&'a str>,
    pub default_host: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGitHubRepository {
    pub host: String,
    pub locator: Option<GitHubRepositoryLocator>,
}

/// Check `GH_REPO` first; host is available even without a repository.
pub fn resolve_git_hub_repository(
    input: &ResolveGitHubRepositoryInput<'_>,
) -> ResolvedGitHubRepository {
    let fetch_remotes: Vec<(FetchRemote, Option<String>)> = parse_fetch_remotes(input.remotes)
        .into_iter()
        .map(|remote| {
            let host = git_hub_api_host_for_remote(&remote.url);
            (remote, host)
        })
        .collect();
    let host = input
        .host_hint
        .map(|hint| api_host_for_hint(hint, &fetch_remotes))
        .or_else(|| {
            fetch_remotes
                .iter()
                .filter(|(remote, _)| remote.name == "origin")
                .find_map(|(_, host)| host.clone())
        })
        .or_else(|| fetch_remotes.iter().find_map(|(_, host)| host.clone()))
        .unwrap_or_else(|| input.default_host.to_string());
    let locate = |repository: GitHubRepositoryName| ResolvedGitHubRepository {
        host: host.clone(),
        locator: Some(GitHubRepositoryLocator {
            host: host.clone(),
            owner: repository.owner,
            name: repository.name,
        }),
    };
    if let Some(selected) = select_git_hub_base_repository(input.remotes, input.resolved, &host) {
        return locate(selected);
    }
    // Match gh's host-filtered priority: upstream, github, origin, then the first remote.
    let rank = |name: &str| {
        let name = name.to_lowercase();
        ["upstream", "github", "origin"]
            .iter()
            .position(|known| *known == name)
            .unwrap_or(99)
    };
    let mut candidates: Vec<&FetchRemote> = fetch_remotes
        .iter()
        .filter(|(remote, remote_host)| match remote_host {
            Some(remote_host) => *remote_host == host,
            None => normalized_host(&remote.url) == host,
        })
        .map(|(remote, _)| remote)
        .collect();
    candidates.sort_by_key(|remote| rank(&remote.name));
    candidates
        .into_iter()
        .find_map(|remote| owner_and_name(normalize_git_remote_url(&remote.url).split('/').skip(1)))
        .map(locate)
        .unwrap_or_else(|| ResolvedGitHubRepository {
            host: host.clone(),
            locator: None,
        })
}

pub fn parse_git_hub_repository_selector(
    selector: &str,
    default_host: &str,
) -> Option<GitHubRepositoryLocator> {
    // Like gh, a clone URL's `.git` comes off the path, before any trailing slash, query or fragment.
    let without_git_suffix = |path: &str| match GIT_SUFFIX.as_ref() {
        Some(regex) => regex.replace(path, "").into_owned(),
        None => path.to_string(),
    };
    let trimmed = js_trim(selector);
    if is_match(&HTTP_SCHEME, trimmed) {
        let url = Url::parse(trimmed).ok()?;
        let path = without_git_suffix(url.path());
        let repository = owner_and_name(path.split('/').filter(|part| !part.is_empty()))?;
        return Some(GitHubRepositoryLocator {
            host: url_host(&url),
            owner: repository.owner,
            name: repository.name,
        });
    }
    let path = without_git_suffix(trimmed);
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let (host, owner, name) = match parts.as_slice() {
        [owner, name] => (default_host.to_string(), owner, name),
        [host, owner, name] => {
            let host = host.to_lowercase();
            if !is_git_hub_host(&host) {
                return None;
            }
            (host, owner, name)
        }
        _ => return None,
    };
    Some(GitHubRepositoryLocator {
        host,
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestReference {
    Number {
        number: u64,
    },
    Url {
        locator: GitHubRepositoryLocator,
        number: u64,
    },
    Branch {
        head_selector: String,
    },
}

fn pull_request_number(digits: &str) -> u64 {
    digits.parse().unwrap_or(u64::MAX)
}

pub fn parse_pull_request_reference(reference: &str) -> PullRequestReference {
    let trimmed = js_trim(reference);
    if let Some(digits) = PULL_REQUEST_NUMBER
        .as_ref()
        .and_then(|regex| regex.captures(trimmed))
        .and_then(|captures| captures.get(1))
    {
        return PullRequestReference::Number {
            number: pull_request_number(digits.as_str()),
        };
    }
    let from_url = || {
        if !is_match(&HTTP_SCHEME, trimmed) {
            return None;
        }
        let url = Url::parse(trimmed).ok()?;
        let captures = PULL_REQUEST_PATH.as_ref()?.captures(url.path())?;
        Some(PullRequestReference::Url {
            locator: GitHubRepositoryLocator {
                host: url_host(&url),
                owner: captures.get(1)?.as_str().to_string(),
                name: captures.get(2)?.as_str().to_string(),
            },
            number: pull_request_number(captures.get(3)?.as_str()),
        })
    };
    from_url().unwrap_or_else(|| PullRequestReference::Branch {
        head_selector: trimmed.to_string(),
    })
}

/// The outer `None` is the TS `undefined` (a real host), the inner one its `null` (an alias that
/// names no GitHub host).
fn api_host_for_ssh_alias(host: &str) -> Option<Option<&'static str>> {
    if !host.contains('.') {
        return Some(host.contains("github").then_some("github.com"));
    }
    is_match(&GITHUB_DOT_COM_SSH_ALIAS, host).then_some(Some("github.com"))
}

/// Recognized GitHub SSH aliases use github.com for API requests.
pub fn git_hub_api_host_for_remote(remote_url: &str) -> Option<String> {
    let remote = parse_git_remote_host(remote_url)?;
    let host = url_host(&Url::parse(&format!("https://{}", remote.host)).ok()?);
    if is_ssh_remote_url(remote_url)
        && let Some(aliased) = api_host_for_ssh_alias(&host)
    {
        return aliased.map(str::to_string);
    }
    Definition::new()
        .recognize_remote(&remote.host, &remote.hostname)
        .map(|_| host)
}

fn api_host_for_hint(host: &str, remotes: &[(FetchRemote, Option<String>)]) -> String {
    let normalized = host.to_lowercase();
    if is_match(&GITHUB_DOT_COM_SSH_ALIAS, &normalized) {
        let mut matching = remotes
            .iter()
            .filter(|(remote, _)| normalized_host(&remote.url) == normalized)
            .peekable();
        // A hint carries no transport; an HTTPS remote or missing evidence must not select
        // the github.com endpoint and credentials for a dotted host.
        if matching.peek().is_none() || matching.any(|(remote, _)| !is_ssh_remote_url(&remote.url))
        {
            return normalized;
        }
    }
    match api_host_for_ssh_alias(&normalized) {
        Some(Some(aliased)) => aliased.to_string(),
        _ => normalized,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn remotes(entries: &[(&str, &str)]) -> String {
        entries
            .iter()
            .flat_map(|(name, url)| {
                [
                    format!("{name}\t{url} (fetch)"),
                    format!("{name}\t{url} (push)"),
                ]
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn select(remotes: &str, resolved: &str) -> Option<GitHubRepositoryName> {
        select_git_hub_base_repository(remotes, resolved, "github.com")
    }

    fn repository(owner: &str, name: &str) -> Option<GitHubRepositoryName> {
        Some(GitHubRepositoryName {
            owner: owner.into(),
            name: name.into(),
        })
    }

    fn locator(host: &str, owner: &str, name: &str) -> GitHubRepositoryLocator {
        GitHubRepositoryLocator {
            host: host.into(),
            owner: owner.into(),
            name: name.into(),
        }
    }

    fn resolve(
        remotes: &str,
        resolved: &str,
        host_hint: Option<&str>,
        default_host: &str,
    ) -> ResolvedGitHubRepository {
        resolve_git_hub_repository(&ResolveGitHubRepositoryInput {
            remotes,
            resolved,
            host_hint,
            default_host,
        })
    }

    fn found(host: &str, owner: &str, name: &str) -> ResolvedGitHubRepository {
        ResolvedGitHubRepository {
            host: host.into(),
            locator: Some(locator(host, owner, name)),
        }
    }

    fn host_only(host: &str) -> ResolvedGitHubRepository {
        ResolvedGitHubRepository {
            host: host.into(),
            locator: None,
        }
    }

    #[test]
    fn picks_the_repository_gh_reads_without_a_prompt() {
        assert_eq!(
            select(&remotes(&[("fork", "git@github.com:me/web.git")]), ""),
            repository("me", "web")
        );
        let fork = remotes(&[
            ("origin", "git@github.com:me/web.git"),
            ("upstream", "https://github.com/Acme/Web.git"),
        ]);
        assert_eq!(select(&fork, ""), repository("acme", "web"));
        assert_eq!(
            select(&fork, "remote.origin.gh-resolved base"),
            repository("me", "web")
        );
        assert_eq!(
            select(&fork, "remote.origin.gh-resolved acme/other"),
            repository("acme", "other")
        );
        let partial_clone = fork.replace("(fetch)", "(fetch) [blob:none]");
        assert_eq!(
            select(&partial_clone, "remote.origin.gh-resolved base"),
            repository("me", "web")
        );
        assert_eq!(
            select(
                &remotes(&[
                    ("origin", "git@github.com:me/web.git"),
                    ("Upstream", "git@github.com:acme/web.git"),
                ]),
                ""
            ),
            repository("acme", "web")
        );
    }

    #[test]
    fn honors_a_marked_ssh_alias_origin_over_upstream() {
        for url in [
            "git@github.com-scale:me/web.git",
            "ssh://git@github.com-scale:22/me/web.git",
            "git@github-work:me/web.git",
        ] {
            let remotes = remotes(&[
                ("origin", url),
                ("upstream", "https://github.com/acme/web.git"),
            ]);
            let resolved = "remote.origin.gh-resolved base";
            assert_eq!(select(&remotes, resolved), repository("me", "web"), "{url}");
            assert_eq!(
                resolve(&remotes, resolved, None, "github.com"),
                found("github.com", "me", "web"),
                "{url}"
            );
        }
    }

    #[test]
    fn does_not_honor_a_github_com_mark_on_a_different_or_unrecognized_host() {
        for url in [
            "git@github.com-evil.example:me/web.git",
            "git@github.com.evil.example:me/web.git",
            "git@evil-github.com:me/web.git",
            "https://github.com-scale/me/web.git",
            "git@work:me/web.git",
        ] {
            let remotes = remotes(&[
                ("origin", url),
                ("upstream", "https://github.com/acme/web.git"),
            ]);
            let resolved = "remote.origin.gh-resolved base";
            assert_eq!(select(&remotes, resolved), None, "{url}");
            assert_eq!(
                resolve(&remotes, resolved, Some("github.com"), "github.com"),
                found("github.com", "acme", "web"),
                "{url}"
            );
        }
    }

    #[test]
    fn preserves_selection_behavior_for_real_hosts_with_explicit_ports() {
        let remotes = remotes(&[("origin", "https://github.example.com:8443/me/web.git")]);
        let resolved = "remote.origin.gh-resolved acme/other";
        assert_eq!(
            select_git_hub_base_repository(&remotes, resolved, "github.example.com:8443"),
            None
        );
        assert_eq!(
            resolve(&remotes, resolved, None, "github.com"),
            found("github.example.com:8443", "me", "web")
        );
    }

    #[test]
    fn leaves_gh_to_choose_when_it_might_weigh_the_remotes_differently() {
        for (remotes, resolved) in [
            (String::new(), ""),
            (
                remotes(&[
                    ("a", "git@github.com:me/web.git"),
                    ("b", "git@github.com:acme/web.git"),
                ]),
                "",
            ),
            (
                remotes(&[
                    ("origin", "git@github.com:me/web.git"),
                    ("mirror", "git@gitlab.com:me/web.git"),
                ]),
                "",
            ),
            (remotes(&[("origin", "git@work:me/web.git")]), ""),
            (
                remotes(&[
                    ("origin", "git@github.com:me/web.git"),
                    ("Origin", "git@github.com:acme/web.git"),
                ]),
                "",
            ),
            (
                remotes(&[
                    ("origin", "git@github.com:me/web.git"),
                    ("upstream", "git@github.com:acme/web.git"),
                ]),
                "remote.origin.gh-resolved base\nremote.upstream.gh-resolved base",
            ),
        ] {
            assert_eq!(select(&remotes, resolved), None, "{remotes}");
        }
    }

    #[test]
    fn drops_a_clone_urls_git_suffix_wherever_the_selector_ends() {
        for (selector, host, name) in [
            ("https://github.com/acme/web.git", "github.com", "web"),
            ("https://github.com/acme/web.git/", "github.com", "web"),
            (
                "https://github.com/acme/web.git?tab=readme",
                "github.com",
                "web",
            ),
            (
                "https://github.com/acme/web.git.git",
                "github.com",
                "web.git",
            ),
            (
                "https://github.com/acme/web.git.git/",
                "github.com",
                "web.git",
            ),
            ("acme/web.git/", "github.com", "web"),
            ("ghe.example.com/acme/web.git/", "ghe.example.com", "web"),
        ] {
            assert_eq!(
                parse_git_hub_repository_selector(selector, "github.com"),
                Some(locator(host, "acme", name)),
                "{selector}"
            );
        }
    }

    #[test]
    fn reads_an_ssh_alias_through_github_com_and_a_real_host_as_itself() {
        assert_eq!(
            git_hub_api_host_for_remote("git@github:acme/web.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            git_hub_api_host_for_remote("git@github.example.com:a/b.git").as_deref(),
            Some("github.example.com")
        );
        assert_eq!(git_hub_api_host_for_remote("git@gitlab.com:a/b.git"), None);
    }

    #[test]
    fn ignores_a_secondary_remote_whose_host_is_not_a_valid_url_host() {
        for url in [
            "git@nas.08:team/repo.git",
            "git@08:team/repo.git",
            "git@node.256:team/repo.git",
            "git@[2001:db8::1]:team/repo.git",
        ] {
            let remotes = format!(
                "origin\tgit@github.com:pingdotgg/t3code.git (fetch)\nbackup\t{url} (fetch)"
            );
            assert_eq!(
                resolve(&remotes, "", None, "github.com"),
                found("github.com", "pingdotgg", "t3code"),
                "{url}"
            );
        }
    }

    #[test]
    fn reads_a_per_account_alias_through_github_com() {
        for url in [
            "git@github.com-scale:scalable-so/scalablev2.git",
            "git@GitHub.com-Work:acme/web.git",
            "ssh://git@github.com-personal/acme/web.git",
            "ssh://git@github.com-scale:22/acme/web.git",
        ] {
            assert_eq!(
                git_hub_api_host_for_remote(url).as_deref(),
                Some("github.com"),
                "{url}"
            );
        }
    }

    #[test]
    fn never_maps_a_hostile_or_real_dns_host_onto_github_com() {
        for (url, host) in [
            (
                "git@github.com-evil.example:acme/web.git",
                Some("github.com-evil.example"),
            ),
            (
                "ssh://git@github.com-evil.example/acme/web.git",
                Some("github.com-evil.example"),
            ),
            (
                "git@github.com.evil.example:acme/web.git",
                Some("github.com.evil.example"),
            ),
            ("git@evil-github.com:acme/web.git", None),
            (
                "https://github.com-scale/acme/web.git",
                Some("github.com-scale"),
            ),
        ] {
            assert_eq!(git_hub_api_host_for_remote(url).as_deref(), host, "{url}");
        }
    }

    #[test]
    fn resolves_the_api_host_and_repository_from_an_alias_remote_and_its_host_hint() {
        let remotes = "origin\tgit@github.com-scale:scalable-so/scalablev2.git (fetch)\n\
                       origin\tgit@github.com-scale:scalable-so/scalablev2.git (push)";
        for hint in [Some("github.com-scale"), None] {
            assert_eq!(
                resolve(remotes, "", hint, "github.com"),
                found("github.com", "scalable-so", "scalablev2")
            );
        }
    }

    #[test]
    fn preserves_an_https_alias_shaped_host_hint() {
        for upstream in [false, true] {
            let mut remotes = "origin\thttps://github.com-scale/me/web.git (fetch)".to_string();
            if upstream {
                remotes.push_str("\nupstream\thttps://github.com/acme/web.git (fetch)");
            }
            assert_eq!(
                resolve(&remotes, "", Some("github.com-scale"), "github.com"),
                found("github.com-scale", "me", "web"),
                "upstream: {upstream}"
            );
        }
    }

    #[test]
    fn requires_matching_ssh_evidence_to_normalize_a_dotted_hint() {
        for remotes in [
            "",
            "origin\tgit@github.com-work:me/web.git (fetch)",
            "origin\tgit@github.com-scale:me/web.git (push)",
        ] {
            assert_eq!(
                resolve(remotes, "", Some("GitHub.com-Scale"), "github.com"),
                host_only("github.com-scale"),
                "{remotes}"
            );
        }
    }

    #[test]
    fn preserves_a_dotted_hint_when_matching_remotes_use_both_transports() {
        let origin = "origin\thttps://github.com-scale/me/web.git (fetch)";
        let upstream = "upstream\tgit@github.com-scale:acme/web.git (fetch)";
        let forward = format!("{origin}\n{upstream}");
        let reversed = format!("{upstream}\n{origin}");
        for (remotes, hint, resolved) in [
            (
                &forward,
                Some("github.com-scale"),
                "remote.origin.gh-resolved base",
            ),
            (&forward, Some("github.com-scale"), ""),
            (&reversed, None, "remote.origin.gh-resolved base"),
            (&reversed, None, ""),
        ] {
            assert_eq!(
                resolve(remotes, resolved, hint, "github.com"),
                found("github.com-scale", "me", "web"),
                "{remotes} {hint:?} {resolved}"
            );
        }
    }

    #[test]
    fn retains_dotless_hint_compatibility_without_remote_evidence() {
        for hint in ["github", "github-work", "workgithub"] {
            assert_eq!(resolve("", "", Some(hint), hint), host_only("github.com"));
        }
    }

    #[test]
    fn keeps_a_hostile_host_hint_and_its_remote_off_github_com() {
        assert_eq!(
            resolve(
                "origin\tgit@github.com-evil.example:acme/web.git (fetch)",
                "",
                Some("github.com-evil.example"),
                "github.com-evil.example"
            ),
            found("github.com-evil.example", "acme", "web")
        );
    }

    #[test]
    fn reads_host_owner_name_only_when_the_host_is_a_plain_hostname() {
        assert_eq!(
            parse_git_hub_repository_selector("GHE.corp:8443/acme/web", "github.com"),
            Some(locator("ghe.corp:8443", "acme", "web"))
        );
        for selector in [
            "evil.com#.ghe.com/acme/web",
            "evil.com?.ghe.com/acme/web",
            "token@evil.com/acme/web",
            "evil.com\\.ghe.com/acme/web",
            "-evil.com/acme/web",
        ] {
            assert_eq!(
                parse_git_hub_repository_selector(selector, "github.com"),
                None,
                "{selector}"
            );
        }
    }

    #[test]
    fn reads_a_pull_request_reference_as_a_number_url_or_branch() {
        for reference in ["12", " #12 "] {
            assert_eq!(
                parse_pull_request_reference(reference),
                PullRequestReference::Number { number: 12 }
            );
        }
        assert_eq!(
            parse_pull_request_reference("https://GHE.corp:8443/acme/web/pull/7/files"),
            PullRequestReference::Url {
                locator: locator("ghe.corp:8443", "acme", "web"),
                number: 7,
            }
        );
        for reference in ["#0", "feature/x", "https://github.com/acme/web/issues/7"] {
            assert_eq!(
                parse_pull_request_reference(reference),
                PullRequestReference::Branch {
                    head_selector: reference.to_string(),
                }
            );
        }
    }
}
