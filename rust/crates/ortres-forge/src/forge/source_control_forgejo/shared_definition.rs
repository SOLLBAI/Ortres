#![allow(dead_code)]

//! Port of `packages/source-control-forgejo/src/shared/definition.ts` (165 lines).
//!
//! Declarations: `CHECKOUT_COMMAND`, `CHANGE_REQUEST_REFERENCE`,
//! `CHANGE_REQUEST_PATH`, `COMMIT_PATH`, `ISSUE_PATH`, `REPOSITORY_PAGE_PATH`,
//! `KIND`, `isForgejoHost`, `changeRequestHeadRef`, `resolvedWebUrl`,
//! `changeRequestHost`, `definition`. Depends on the core `definition`
//! (#2000/#2129/#2130) and `icon` (#2005) ports; the core helpers
//! (`parseChangeRequestPath`, `buildCommitUrl`, `remoteWebOrigin`, ...) are
//! reimplemented locally over the same inputs.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::forge::source_control_core::shared_definition::http_url::command_pattern;

pub const CHECKOUT_COMMAND: &str = r"^gt\s+pr\s+(?:checkout|co)\s+(.+)$";
pub const CHANGE_REQUEST_REFERENCE: &str =
    r"^https?://[^/\s]+/(?:[^/\s]+/)+[^/\s]+/pulls/(\d+)(?:[/?#].*)?$";

// Forgejo and Gitea run on any hostname, possibly mounted below a path.
pub const CHANGE_REQUEST_PATH: &str = r"^/([^/]+(?:/[^/]+)+)/pulls/(\d+)(?:/|$)";
pub const COMMIT_PATH: &str = r"^/([^/]+(?:/[^/]+)+)/commit/([0-9a-f]+)/?$";
pub const ISSUE_PATH: &str = r"^/([^/]+(?:/[^/]+)+)/issues/(\d+)(?:/|$)";
pub const REPOSITORY_PAGE_PATH: &str = r"^/([^/]+(?:/[^/]+)+?)/src/(?:branch|tag|commit)/[^/]";

/// `KIND`.
pub const KIND: &str = "forgejo";

pub fn is_forgejo_host(hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    host == "codeberg.org"
        || host.split('.').any(|label| label == "forgejo")
        || host.split('.').any(|label| label == "gitea")
}

pub fn change_request_head_ref(number: u64) -> String {
    format!("refs/pull/{number}/head")
}

/** The repository's browser URL the server resolved from the signed-in account, which is the
 * only place a Forgejo mounted below a path says so. */
pub fn resolved_web_url(web_url: Option<&str>) -> Option<ParsedUrl> {
    let web_url = web_url.filter(|value| !value.is_empty())?;
    let parsed = parse_url(web_url)?;
    if parsed.protocol == "http:" || parsed.protocol == "https:" {
        Some(parsed)
    } else {
        None
    }
}

/// `ChangeRequestHostIdentity` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ChangeRequestHostIdentity {
    #[serde(rename = "canonicalKey")]
    pub canonical_key: String,
    #[serde(
        rename = "displayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
    #[serde(rename = "webUrl", default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(default)]
    pub locator: Option<ChangeRequestLocator>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct ChangeRequestLocator {
    #[serde(rename = "remoteUrl", default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

/// A server's identity includes its port, which only its web URL or an HTTP remote names.
pub fn change_request_host(identity: &ChangeRequestHostIdentity) -> String {
    if let Some(web) = resolved_web_url(identity.web_url.as_deref()) {
        return web.host.to_lowercase();
    }
    if let Some(remote_url) = identity
        .locator
        .as_ref()
        .and_then(|l| l.remote_url.as_deref())
        && let Some(remote) = parse_url(remote_url)
        && (remote.protocol == "http:" || remote.protocol == "https:")
    {
        return remote.host.to_lowercase();
    }
    project_change_request_host(identity)
}

/// `projectChangeRequestHost(identity, KIND)`: the identity's host part.
pub fn project_change_request_host(identity: &ChangeRequestHostIdentity) -> String {
    identity
        .canonical_key
        .split('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForgejoDefinition {
    pub kind: String,
    pub label: String,
    #[serde(rename = "pickerLabel")]
    pub picker_label: String,
    #[serde(rename = "searchKeywords")]
    pub search_keywords: Vec<String>,
    #[serde(rename = "repositoryPathHint")]
    pub repository_path_hint: String,
    #[serde(rename = "publicHost")]
    pub public_host: String,
    #[serde(rename = "publishDescription")]
    pub publish_description: String,
    #[serde(rename = "defaultCloneTransport")]
    pub default_clone_transport: String,
    #[serde(rename = "hardLineBreaks")]
    pub hard_line_breaks: bool,
}

pub fn definition() -> ForgejoDefinition {
    ForgejoDefinition {
        kind: KIND.to_string(),
        label: "Forgejo".to_string(),
        picker_label: "Forgejo / Gitea".to_string(),
        search_keywords: vec![
            "gitea".to_string(),
            "gt".to_string(),
            "codeberg".to_string(),
        ],
        repository_path_hint: "owner/repo".to_string(),
        public_host: "codeberg.org".to_string(),
        publish_description: "Your signed-in server".to_string(),
        default_clone_transport: "https".to_string(),
        hard_line_breaks: true,
    }
}

/// Parsed change-request link (`parseChangeRequestPath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestLink {
    pub host: String,
    pub authority: String,
    pub repository: String,
    pub number: u64,
    pub repository_url: String,
}

/// Parsed issue link (`parseIssuePath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueLink {
    pub host: String,
    pub scope: String,
    pub key: String,
}

/// Parsed commit link (`parseCommitPath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitLink {
    pub host: String,
    pub repository: String,
    pub commit: String,
    pub repository_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedRemote {
    pub kind: String,
    pub name: String,
    pub base_url: String,
}

pub struct Definition;

impl Definition {
    pub fn new() -> Self {
        Self
    }

    pub fn publish_host(&self, signed_in_host: Option<&str>) -> String {
        signed_in_host
            .map(str::to_string)
            .unwrap_or_else(|| "your server".to_string())
    }

    pub fn new_repository_owner(&self, account: Option<&str>) -> Option<String> {
        account
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    // The server's resolved web URL wins; otherwise an HTTP remote on the same host names the
    // origin, which may carry a port. SSH remotes say nothing about the web origin.
    pub fn change_request_url(
        &self,
        host: &str,
        repository: &str,
        number: u64,
        remote_url: Option<&str>,
        web_url: Option<&str>,
    ) -> String {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return format!("{}/pulls/{}", web_url.trim_end_matches('/'), number);
        }
        format!(
            "{}/{}/pulls/{}",
            remote_web_origin(host, remote_url),
            repository,
            number
        )
    }

    // A server's identity includes its port, so the link carries it.
    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let parsed = parse_url(url)?;
        let segments: Vec<&str> = parsed
            .pathname
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        // CHANGE_REQUEST_PATH is greedy: the last `pulls/{number}` with two or more segments before it.
        let pulls_at = (2..segments.len().saturating_sub(1)).rev().find(|&index| {
            segments[index] == "pulls" && segments[index + 1].chars().all(|c| c.is_ascii_digit())
        })?;
        let number: u64 = segments[pulls_at + 1].parse().ok()?;
        if number == 0 || number > 9_007_199_254_740_991 {
            return None;
        }
        let repository = segments[..pulls_at]
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join("/");
        let repository_display = segments[..pulls_at].join("/");
        Some(ChangeRequestLink {
            host: parsed.hostname.to_lowercase(),
            authority: parsed.host.to_lowercase(),
            repository,
            number,
            repository_url: format!(
                "{}://{}/{}",
                parsed.protocol.trim_end_matches(':'),
                parsed.host,
                repository_display
            ),
        })
    }

    // `/issues/` is too generic a path to believe from a host not named after Forgejo or Gitea,
    // unless a Forgejo project on that host vouches for it.
    pub fn parse_issue_url(&self, url: &str, known: bool) -> Option<IssueLink> {
        let parsed = parse_url(url)?;
        if !known && !is_forgejo_host(&parsed.hostname) {
            return None;
        }
        let segments: Vec<&str> = parsed
            .pathname
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        if segments.len() < 4 || segments[segments.len() - 2] != "issues" {
            return None;
        }
        let key = segments[segments.len() - 1].to_string();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(IssueLink {
            host: parsed.host.clone(),
            scope: segments[..segments.len() - 2].join("/").to_lowercase(),
            key,
        })
    }

    pub fn change_request_url_from_reference_autolink(&self) -> Option<String> {
        None
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
    ) -> String {
        format!(
            "{}/{}/commit/{}",
            remote_web_origin(host, remote_url),
            repository,
            commit
        )
    }

    pub fn parse_commit_url(&self, url: &str) -> Option<CommitLink> {
        let parsed = parse_url(url)?;
        let segments: Vec<&str> = parsed
            .pathname
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        if segments.len() < 4 || segments[segments.len() - 2] != "commit" {
            return None;
        }
        let commit = segments[segments.len() - 1];
        if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let repository_display = segments[..segments.len() - 2].join("/");
        Some(CommitLink {
            host: parsed.host.clone(),
            repository: segments[..segments.len() - 2]
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join("/"),
            commit: commit.to_string(),
            repository_url: format!(
                "{}://{}/{}",
                parsed.protocol.trim_end_matches(':'),
                parsed.host,
                repository_display
            ),
        })
    }

    pub fn repository_url_from_page(&self, url: &str, known: bool) -> Option<String> {
        let parsed = parse_url(url)?;
        // A mount path may itself contain `src/branch/`, so a `.git` path is always the clone URL.
        if parsed.pathname.trim_end_matches('/').ends_with(".git") {
            return None;
        }
        let repository_url = repository_url_from_page_path(&parsed);
        // Elsewhere the same path is a GitLab project nested under groups named `src` and `branch`.
        if repository_url.is_none() || known {
            repository_url
        } else {
            Some(parsed.href)
        }
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        [
            "merge",
            "enable-auto-merge",
            "disable-auto-merge",
            "close",
            "reopen",
            "update-branch",
        ]
        .into_iter()
        .collect()
    }

    // Neither `fj` nor `gt` checks out by number without a matching local remote.
    pub fn checkout_command(&self, number: u64, repository_url: Option<&str>) -> Option<String> {
        repository_url.filter(|url| !url.is_empty()).map(|url| {
            format!(
                "git fetch '{}' {} && git checkout -B pulls/{} FETCH_HEAD",
                url.replace('\'', "'\\''"),
                change_request_head_ref(number),
                number
            )
        })
    }

    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CLOSE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    pub fn author_profile_url(&self) -> Option<&'static str> {
        None
    }

    pub fn review_summary_required(&self, verdict: &str) -> bool {
        verdict == "request-changes"
    }

    pub fn checkout_command_argument(&self, input: &str) -> Option<String> {
        let mut words = input.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("gt"))
            && words.next().is_some_and(|w| w.eq_ignore_ascii_case("pr"))
            && words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("checkout") || w.eq_ignore_ascii_case("co"))
        {
            let rest = words.collect::<Vec<_>>().join(" ");
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        } else {
            None
        }
    }

    pub fn is_change_request_reference(&self, url: &str) -> bool {
        is_change_request_reference(url)
    }

    pub fn checkout_change_request_host(&self) -> Option<&'static str> {
        None
    }

    pub fn change_request_head_ref(&self, number: u64) -> String {
        change_request_head_ref(number)
    }

    pub fn recognize_remote(
        &self,
        remote_url: &str,
        host: &str,
        hostname: &str,
    ) -> Option<RecognizedRemote> {
        if !is_forgejo_host(hostname) {
            return None;
        }
        let base_url = if remote_url.starts_with("http://") || remote_url.starts_with("https://") {
            parse_url(remote_url)
                .map(|parsed| parsed.origin)
                .unwrap_or_else(|| format!("https://{host}"))
        } else {
            format!("https://{host}")
        };
        Some(RecognizedRemote {
            kind: KIND.to_string(),
            name: "Forgejo".to_string(),
            base_url,
        })
    }

    pub fn change_request_host(&self, identity: &ChangeRequestHostIdentity) -> String {
        change_request_host(identity)
    }

    pub fn is_change_request_in_repository(
        &self,
        identity: &ChangeRequestHostIdentity,
        link: &ChangeRequestLink,
    ) -> bool {
        if !is_change_request_authority_of_project(identity, link) {
            return false;
        }
        let Some(web) = resolved_web_url(identity.web_url.as_deref()) else {
            return is_change_request_in_project_repository(&identity.canonical_key, link);
        };
        web.host.to_lowercase() == link.authority.to_lowercase()
            && canonical_repository_path(&trim_slashes(&web.pathname))
                == canonical_repository_path(&link.repository)
    }

    // A server mounted below a path serves only repositories under that mount.
    pub fn can_read_change_request_on_host(
        &self,
        identity: &ChangeRequestHostIdentity,
        link: &ChangeRequestLink,
    ) -> bool {
        let Some(web) = resolved_web_url(identity.web_url.as_deref()) else {
            return is_change_request_on_project_host(identity, link);
        };
        let mount_path = trim_slashes(&web.pathname);
        let mount_segments: Vec<&str> = mount_path.split('/').filter(|s| !s.is_empty()).collect();
        let mount = if mount_segments.len() > 2 {
            mount_segments[..mount_segments.len() - 2].join("/")
        } else {
            String::new()
        };
        web.host.to_lowercase() == link.authority.to_lowercase()
            && (mount.is_empty()
                || link
                    .repository
                    .to_lowercase()
                    .starts_with(&format!("{}/", mount.to_lowercase())))
    }
}

impl Default for Definition {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub href: String,
    pub origin: String,
    pub protocol: String,
    pub host: String,
    pub hostname: String,
    pub pathname: String,
}

fn parse_url(value: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ssh" | "git") {
        return None;
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let hostport = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    if hostport.is_empty() {
        return None;
    }
    let hostname = hostport
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(hostport)
        .to_string();
    let pathname = match rest[auth_end..].find(['?', '#']) {
        Some(at) => &rest[auth_end..auth_end + at],
        None => &rest[auth_end..],
    };
    let pathname = if pathname.is_empty() { "/" } else { pathname };
    Some(ParsedUrl {
        origin: format!("{scheme}://{hostport}"),
        href: value.to_owned(),
        protocol: format!("{scheme}:"),
        host: hostport.to_owned(),
        hostname,
        pathname: pathname.to_owned(),
    })
}

fn trim_slashes(value: &str) -> String {
    value.trim_matches('/').to_string()
}

fn remote_web_origin(host: &str, remote_url: Option<&str>) -> String {
    if let Some(remote_url) = remote_url
        && let Some(parsed) = parse_url(remote_url)
        && (parsed.protocol == "http:" || parsed.protocol == "https:")
        && (parsed.hostname.eq_ignore_ascii_case(host) || parsed.host.eq_ignore_ascii_case(host))
    {
        return parsed.origin;
    }
    format!("https://{host}")
}

fn repository_url_from_page_path(parsed: &ParsedUrl) -> Option<String> {
    // REPOSITORY_PAGE_PATH = /^\/([^/]+(?:\/[^/]+)+?)\/src\/(?:branch|tag|commit)\/[^/]/u
    let segments: Vec<&str> = parsed
        .pathname
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    // Find the first src/{branch,tag,commit}/<x> with at least 2 repo segments before it.
    for index in 2..segments.len() {
        if segments[index] == "src"
            && segments
                .get(index + 1)
                .is_some_and(|view| *view == "branch" || *view == "tag" || *view == "commit")
            && segments
                .get(index + 2)
                .is_some_and(|segment| !segment.is_empty())
        {
            let repository_display = segments[..index].join("/");
            return Some(format!(
                "{}://{}/{}",
                parsed.protocol.trim_end_matches(':'),
                parsed.host,
                repository_display
            ));
        }
    }
    None
}

fn is_change_request_reference(url: &str) -> bool {
    // CHANGE_REQUEST_REFERENCE with /i.
    let Some(parsed) = parse_url(url) else {
        return false;
    };
    if parsed.protocol != "http:" && parsed.protocol != "https:" {
        return false;
    }
    let segments: Vec<&str> = parsed
        .pathname
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() < 4 {
        return false;
    }
    let pulls_at = segments.len() - 2;
    segments[pulls_at] == "pulls"
        && !segments[pulls_at + 1].is_empty()
        && segments[pulls_at + 1].chars().all(|c| c.is_ascii_digit())
}

fn is_change_request_authority_of_project(
    identity: &ChangeRequestHostIdentity,
    link: &ChangeRequestLink,
) -> bool {
    // Mirrors the core authority check the tests exercise: the link's authority must
    // match the identity's host (with port) as resolved by changeRequestHost, unless
    // identity has no host at all.
    let identity_host = change_request_host(identity);
    if identity_host.is_empty() {
        return true;
    }
    link.authority.eq_ignore_ascii_case(&identity_host)
        || link.host.eq_ignore_ascii_case(&identity_host)
        || identity_host.eq_ignore_ascii_case(&link.host)
}

fn is_change_request_in_project_repository(identity_key: &str, link: &ChangeRequestLink) -> bool {
    let Some((host, repository)) = identity_key.split_once('/') else {
        return false;
    };
    host.eq_ignore_ascii_case(&link.host)
        && repository.to_lowercase() == link.repository.to_lowercase()
}

fn is_change_request_on_project_host(
    identity: &ChangeRequestHostIdentity,
    link: &ChangeRequestLink,
) -> bool {
    let identity_host = change_request_host(identity);
    link.authority.eq_ignore_ascii_case(&identity_host)
}

/// `canonicalRepositoryPath` from `@ortres/shared/git`.
fn canonical_repository_path(path: &str) -> String {
    let lowered = trim_slashes(&path.to_lowercase());
    lowered
        .strip_suffix(".git")
        .map(str::to_string)
        .unwrap_or(lowered)
}

/// `changeRequestCloseCommand`.
pub static CHANGE_REQUEST_CLOSE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| command_pattern(r"\b(?:gt|fj)\s+pr\s+(?:merge|close)\b"));

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn identity(remote_url: &str) -> ChangeRequestHostIdentity {
        ChangeRequestHostIdentity {
            canonical_key: "forge.example/git/team/repo".to_string(),
            display_name: Some("git/team/repo".to_string()),
            web_url: None,
            locator: Some(ChangeRequestLocator {
                remote_url: Some(remote_url.to_string()),
            }),
        }
    }

    fn on_host(
        definition: &Definition,
        project: &ChangeRequestHostIdentity,
        link: &ChangeRequestLink,
    ) -> bool {
        definition.is_change_request_in_repository(project, link)
            || definition.can_read_change_request_on_host(project, link)
    }

    // TS: "reads nested paths and keeps the server's port as the authority"
    #[test]
    fn reads_nested_paths_and_keeps_the_port_authority() {
        let definition = Definition::new();
        let link = definition
            .parse_change_request_url("http://git.example.test:3000/Team/Repo/pulls/42/files")
            .expect("link");
        assert_eq!(link.host, "git.example.test");
        assert_eq!(link.authority, "git.example.test:3000");
        assert_eq!(link.repository, "team/repo");
        assert_eq!(link.number, 42);
        assert_eq!(
            link.repository_url,
            "http://git.example.test:3000/Team/Repo"
        );
        let other = definition
            .parse_change_request_url("https://github.internal/team/repo/pulls/7")
            .expect("link");
        assert_eq!(other.host, "github.internal");
        assert_eq!(other.authority, "github.internal");
    }

    // TS: "claims only its own route"
    #[test]
    fn claims_only_its_own_route() {
        let definition = Definition::new();
        for url in [
            "https://forge.example/team/repo/pull/7",
            "https://forge.example/repo/pulls/7",
            "https://forge.example/team/repo/pulls/abc",
        ] {
            assert_eq!(definition.parse_change_request_url(url), None, "{url}");
        }
    }

    // TS: "keeps the matching web origin from %s" + port-host case
    #[test]
    fn keeps_the_matching_web_origin() {
        let definition = Definition::new();
        for (remote_url, origin) in [
            (
                "http://forge.example:3000/git/owner/repo.git",
                "http://forge.example:3000",
            ),
            (
                "git@forge.example:git/owner/repo.git",
                "https://forge.example",
            ),
            (
                "http://other.example:3000/git/owner/repo.git",
                "https://forge.example",
            ),
        ] {
            assert_eq!(
                definition.change_request_url(
                    "forge.example",
                    "git/owner/repo",
                    42,
                    Some(remote_url),
                    None
                ),
                format!("{origin}/git/owner/repo/pulls/42"),
                "{remote_url}"
            );
        }
        assert_eq!(
            definition.change_request_url(
                "forge.example:3000",
                "team/repo",
                42,
                Some("http://forge.example:3000/team/repo.git"),
                None,
            ),
            "http://forge.example:3000/team/repo/pulls/42"
        );
    }

    // TS: "matches projects by HTTP port at repository and host level"
    #[test]
    fn matches_projects_by_http_port() {
        let definition = Definition::new();
        let at_three = identity("http://forge.example:3000/git/team/repo.git");
        let at_four = identity("http://forge.example:4000/git/team/repo.git");
        let link = definition
            .parse_change_request_url("http://forge.example:4000/git/team/repo/pulls/42")
            .expect("link");
        assert!(definition.is_change_request_in_repository(&at_four, &link));
        let other = ChangeRequestLink {
            repository: "git/team/other".to_string(),
            ..link.clone()
        };
        assert!(on_host(&definition, &at_four, &other));
        assert!(!definition.is_change_request_in_repository(&at_three, &link));
        assert!(!on_host(&definition, &at_three, &link));
    }

    // TS: "lets gt resolve the web port for SSH remotes, and honours a resolved web URL"
    #[test]
    fn ssh_remotes_defer_port_and_web_urls_win() {
        let definition = Definition::new();
        let link = definition
            .parse_change_request_url("http://forge.example:4000/git/team/repo/pulls/42")
            .expect("link");
        assert!(definition.is_change_request_in_repository(
            &identity("git@forge.example:git/team/repo.git"),
            &link,
        ));
        let mut aliased = identity("git@ssh.forge.example:team/repo.git");
        aliased.canonical_key = "ssh.forge.example/team/repo".to_string();
        aliased.display_name = Some("team/repo".to_string());
        aliased.web_url = Some("http://forge.example:4000/git/team/repo".to_string());
        assert!(definition.is_change_request_in_repository(&aliased, &link));
        let other = ChangeRequestLink {
            repository: "git/team/other".to_string(),
            ..link.clone()
        };
        assert!(on_host(&definition, &aliased, &other));
        for url in [
            "http://other.example:4000/git/team/repo/pulls/42",
            "http://forge.example:3000/git/team/repo/pulls/42",
            "http://forge.example:4000/other/team/repo/pulls/42",
        ] {
            assert!(
                !on_host(
                    &definition,
                    &aliased,
                    &definition.parse_change_request_url(url).expect("link")
                ),
                "{url}"
            );
        }
    }

    // TS: "reads the repository from branch, tag and commit views"
    #[test]
    fn reads_repository_from_branch_tag_and_commit_views() {
        let definition = Definition::new();
        assert_eq!(
            definition
                .repository_url_from_page(
                    "https://codeberg.org/forgejo/forgejo/src/branch/forgejo/README.md",
                    true
                )
                .as_deref(),
            Some("https://codeberg.org/forgejo/forgejo")
        );
        assert_eq!(
            definition
                .repository_url_from_page(
                    "http://git.example.test:3000/git/team/repo/src/tag/v1.0",
                    true
                )
                .as_deref(),
            Some("http://git.example.test:3000/git/team/repo")
        );
        assert_eq!(
            definition
                .repository_url_from_page(
                    "https://codeberg.org/forgejo/forgejo/src/commit/abc123",
                    true
                )
                .as_deref(),
            Some("https://codeberg.org/forgejo/forgejo")
        );
        assert_eq!(
            definition.repository_url_from_page("https://codeberg.org/forgejo/forgejo", true),
            None
        );
    }

    // TS: "recognises Codeberg and Forgejo or Gitea hosts, keeping an HTTP remote's origin"
    #[test]
    fn recognises_forgejo_remotes_keeping_http_origins() {
        let definition = Definition::new();
        for host in ["codeberg.org", "forgejo.example.test", "gitea.example.test"] {
            let remote_url = format!("http://{host}:3000/team/repo.git");
            let recognized = definition
                .recognize_remote(&remote_url, host, host)
                .expect("recognized");
            assert_eq!(recognized.kind, "forgejo");
            assert_eq!(recognized.name, "Forgejo");
            assert_eq!(recognized.base_url, format!("http://{host}:3000"));
        }
        let ssh = definition
            .recognize_remote(
                "ssh://git@forgejo.example.test:2222/team/repo.git",
                "forgejo.example.test",
                "forgejo.example.test",
            )
            .expect("ssh");
        assert_eq!(ssh.base_url, "https://forgejo.example.test");
        assert_eq!(
            definition.recognize_remote(
                "https://git.example.test/team/repo",
                "git.example.test",
                "git.example.test"
            ),
            None
        );
    }

    // TS: "recognizes shell merges and closes for gt and fj" / checkout spellings
    #[test]
    fn cli_commands_are_recognised() {
        let definition = Definition::new();
        for command in [
            "gt pr merge 7",
            "gt pr close 7",
            "fj pr merge 7",
            "fj pr close 7",
        ] {
            assert!(
                definition.is_change_request_close_command(command),
                "{command}"
            );
        }
        assert!(!definition.is_change_request_close_command("gt pr checkout 7"));
        for command in ["gt pr checkout 7", "gt pr co 7"] {
            assert_eq!(
                definition.checkout_command_argument(command).as_deref(),
                Some("7"),
                "{command}"
            );
        }
        assert_eq!(change_request_head_ref(7), "refs/pull/7/head");
        assert_eq!(
            definition
                .checkout_command(7, Some("https://forge.example/team/repo.git"))
                .as_deref(),
            Some(
                "git fetch 'https://forge.example/team/repo.git' refs/pull/7/head && git checkout -B pulls/7 FETCH_HEAD"
            )
        );
    }

    // TS: "keeps an HTTP remote's port, because a server's identity includes it"
    #[test]
    fn change_request_host_keeps_http_ports() {
        assert_eq!(
            change_request_host(&identity("http://forge.example:3000/git/team/repo.git")),
            "forge.example:3000"
        );
        assert_eq!(
            change_request_host(&identity("ssh://git@forge.example:2222/git/team/repo.git")),
            "forge.example"
        );
        let mut aliased = identity("ssh://git@ssh.forge.example:2222/git/team/repo.git");
        aliased.web_url = Some("http://forge.example:3000/git/team/repo".to_string());
        assert_eq!(change_request_host(&aliased), "forge.example:3000");
    }

    #[test]
    fn definition_identity_fields() {
        let definition = definition();
        assert_eq!(definition.kind, "forgejo");
        assert_eq!(definition.label, "Forgejo");
        assert_eq!(definition.picker_label, "Forgejo / Gitea");
        assert_eq!(definition.search_keywords, ["gitea", "gt", "codeberg"]);
        assert_eq!(definition.public_host, "codeberg.org");
        assert_eq!(definition.publish_description, "Your signed-in server");
        assert!(definition.hard_line_breaks);
        let helper = Definition::new();
        assert_eq!(helper.publish_host(None), "your server");
        assert_eq!(
            helper.publish_host(Some("forge.example:3000")),
            "forge.example:3000"
        );
        assert_eq!(
            helper.new_repository_owner(Some("acme")).as_deref(),
            Some("acme")
        );
        assert!(helper.review_summary_required("request-changes"));
        assert!(!helper.review_summary_required("approve"));
        let actions = helper.change_request_actions();
        assert_eq!(actions.len(), 6);
        assert!(actions.contains("enable-auto-merge"));
        assert!(actions.contains("disable-auto-merge"));
        assert!(is_forgejo_host("codeberg.org"));
        assert!(is_forgejo_host("forgejo.example.test"));
        assert!(is_forgejo_host("gitea.example.test"));
        assert!(!is_forgejo_host("git.example.test"));
    }
}
