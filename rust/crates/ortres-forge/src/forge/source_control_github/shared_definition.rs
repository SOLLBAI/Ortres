#![allow(dead_code)]

//! Port of `packages/source-control-github/src/shared/definition.ts` (167 lines).
//!
//! Declarations: `CHECKOUT_COMMAND`, `CHANGE_REQUEST_REFERENCE`,
//! `CHANGE_REQUEST_PATH`, `COMMIT_PATH`, `ISSUE_PATH`, `REPOSITORY_PAGE_PATH`,
//! `KIND`, `isGitHubHost`, `isRepositoryPath`, `APP_SIGN_IN`, `settings`,
//! `GitHubSettings`, `definition`. Depends on the core `definition`
//! (#2000/#2129/#2130), `icon` (#2010), `referenceAutolinks` (#2011), and
//! `gitHubMedia` (#1169) ports; the core helpers (`parseChangeRequestPath`,
//! `buildCommitUrl`, `remoteWebOrigin`, ...) are reimplemented locally over
//! the same inputs.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::forge::source_control_core::shared_definition::http_url::command_pattern;

pub const CHECKOUT_COMMAND: &str = r"^gh\s+pr\s+checkout\s+(.+)$";
pub const CHANGE_REQUEST_REFERENCE: &str =
    r"^https?://[^/?#\s]+/[^/\s]+/[^/\s]+/pull/(\d+)(?:[/?#].*)?$";

// GitHub Enterprise Server runs on any hostname, so the `<owner>/<repo>/pull/<n>` route alone
// identifies a GitHub pull request.
pub const CHANGE_REQUEST_PATH: &str = r"^/([^/]+/[^/]+)/pull/(\d+)(?:/|$)";
pub const COMMIT_PATH: &str = r"^/([^/]+/[^/]+)/(?:commit|pull/\d+/commits)/([0-9a-f]+)/?$";
pub const ISSUE_PATH: &str = r"^/([^/]+/[^/]+)/issues/(\d+)(?:/|$)";
pub const REPOSITORY_PAGE_PATH: &str = r"^/([^/]+/[^/]+)/(?:tree|blob)/[^/]";

/// `KIND`.
pub const KIND: &str = "github";

pub fn is_git_hub_host(hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    host == "github.com"
        || host.ends_with(".ghe.com")
        || host.split('.').any(|label| label == "github")
}

pub fn is_repository_path(repository: &str) -> bool {
    let segments: Vec<&str> = repository.split('/').collect();
    if segments.len() != 2 {
        return false;
    }
    // GitHub owner and repository names are only these characters, so nothing here can
    // be an encoded dot segment, query or fragment that `new URL` would reinterpret.
    segments.iter().all(|segment| {
        !segment.is_empty()
            && *segment != "."
            && *segment != ".."
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

/// `SourceControlAppSignIn`: signing in through the Ortres for GitHub app lifts the per-user API rate limit to the app's.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceControlAppSignIn {
    #[serde(rename = "appName")]
    pub app_name: String,
    pub hosts: Vec<String>,
    #[serde(rename = "installUrl")]
    pub install_url: String,
    #[serde(rename = "revokeUrl")]
    pub revoke_url: String,
}

/// `APP_SIGN_IN`.
pub const APP_SIGN_IN: SourceControlAppSignIn = SourceControlAppSignIn {
    app_name: String::new(),
    hosts: Vec::new(),
    install_url: String::new(),
    revoke_url: String::new(),
};

pub fn app_sign_in() -> SourceControlAppSignIn {
    SourceControlAppSignIn {
        app_name: "Ortres for GitHub".to_string(),
        hosts: vec!["github.com".to_string()],
        install_url: "https://github.com/apps/t3-code-for-github/installations/new".to_string(),
        revoke_url: "https://github.com/settings/apps/authorizations".to_string(),
    }
}

/// `GitHubSettings` (`hostCredentialSettingsFields`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GitHubSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitHubDefinition {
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
    #[serde(rename = "changeRequestListScope")]
    pub change_request_list_scope: String,
    #[serde(rename = "hardLineBreaks")]
    pub hard_line_breaks: bool,
}

pub fn definition() -> GitHubDefinition {
    GitHubDefinition {
        kind: KIND.to_string(),
        label: "GitHub".to_string(),
        picker_label: "GitHub".to_string(),
        search_keywords: vec!["ghes".to_string(), "enterprise".to_string()],
        repository_path_hint: "owner/repo".to_string(),
        public_host: "github.com".to_string(),
        publish_description: "github.com".to_string(),
        default_clone_transport: "https".to_string(),
        change_request_list_scope: "host".to_string(),
        hard_line_breaks: true,
    }
}

/// Parsed change-request link (`parseChangeRequestPath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestLink {
    pub host: String,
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

    pub fn publish_host(&self) -> &'static str {
        "github.com"
    }

    pub fn new_repository_owner(&self, account: &str) -> String {
        account.to_string()
    }

    pub fn change_request_url(
        &self,
        host: &str,
        repository: &str,
        number: u64,
        remote_url: Option<&str>,
        web_url: Option<&str>,
    ) -> Option<String> {
        if !(1..=9_007_199_254_740_991).contains(&number) {
            return None;
        }
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return Some(format!("{}/pull/{}", web_url.trim_end_matches('/'), number));
        }
        if !is_repository_path(repository) {
            return None;
        }
        let origin = remote_web_origin(host, remote_url)?;
        Some(format!("{origin}/{repository}/pull/{number}"))
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
    ) -> Option<String> {
        if !is_repository_path(repository) {
            return None;
        }
        Some(format!(
            "{}/{}/commit/{}",
            remote_web_origin(host, remote_url)?,
            repository,
            commit
        ))
    }

    // A known project's host can be any GitHub Enterprise Server name.
    pub fn parse_commit_url(&self, url: &str, known: bool) -> Option<CommitLink> {
        let parsed = parse_url(url)?;
        if !known && !is_git_hub_host(&parsed.hostname) {
            return None;
        }
        parse_commit_path(&parsed)
    }

    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let parsed = parse_url(url)?;
        parse_change_request_path(&parsed)
    }

    // `/issues/` is too generic a path to believe from a host that is not GitHub's, unless a known
    // project's host vouches for it as a GitHub Enterprise Server.
    pub fn parse_issue_url(&self, url: &str, known: bool) -> Option<IssueLink> {
        let parsed = parse_url(url)?;
        if !known && !is_git_hub_host(&parsed.hostname) {
            return None;
        }
        parse_issue_path(&parsed)
    }

    pub fn repository_url_from_page(&self, url: &str) -> Option<String> {
        let parsed = parse_url(url)?;
        if !is_git_hub_host(&parsed.hostname) {
            return None;
        }
        repository_url_from_page_path(&parsed)
    }

    // GitHub writes every bare reference through `/issues/`, including pull requests.
    pub fn change_request_url_from_reference_autolink(&self, url: &str) -> Option<String> {
        let parsed = parse_url(url)?;
        if !is_git_hub_host(&parsed.hostname) {
            return None;
        }
        let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() != 4 || segments[2] != "issues" {
            return None;
        }
        if !segments[3].chars().all(|c| c.is_ascii_digit()) || segments[3].is_empty() {
            return None;
        }
        let fragment = url.find('#').map(|at| &url[at..]).unwrap_or("");
        let query = url
            .find('?')
            .map(|at| {
                let end = url[at..].find('#').map(|off| at + off).unwrap_or(url.len());
                &url[at..end]
            })
            .unwrap_or("");
        Some(format!(
            "{}://{}/{}/{}/pull/{}{}{}",
            parsed.protocol.trim_end_matches(':'),
            parsed.host,
            segments[0],
            segments[1],
            segments[3],
            query,
            fragment
        ))
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        [
            "merge",
            "ready",
            "draft",
            "close",
            "reopen",
            "delete-branch",
            "update-branch",
            "enable-auto-merge",
            "disable-auto-merge",
            "revert",
            "approve-workflows",
        ]
        .into_iter()
        .collect()
    }

    pub fn change_request_actions_when_unreported(&self) -> HashSet<&'static str> {
        ["close", "merge", "ready", "reopen"].into_iter().collect()
    }

    pub fn checkout_command(&self, number: u64) -> String {
        format!("gh pr checkout {number}")
    }

    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CLOSE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    // `new` is gh's alias for `create`.
    pub fn is_change_request_create_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CREATE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    pub fn author_profile_url(&self, login: &str, repository_url: &str) -> Option<String> {
        if login.ends_with("[bot]") {
            return None;
        }
        let base = parse_url(repository_url)?;
        Some(format!(
            "{}://{}/{}",
            base.protocol.trim_end_matches(':'),
            base.host,
            encode_uri_component(login)
        ))
    }

    pub fn change_request_checks_url(&self, change_request_url: &str) -> String {
        format!("{}/checks", change_request_url.trim_end_matches('/'))
    }

    pub fn review_summary_required(&self) -> bool {
        false
    }

    pub fn checkout_command_argument(&self, input: &str) -> Option<String> {
        let mut words = input.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("gh"))
            && words.next().is_some_and(|w| w.eq_ignore_ascii_case("pr"))
            && words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("checkout"))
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

    pub fn checkout_change_request_host(&self, identity_key: &str) -> Option<String> {
        identity_key
            .split('/')
            .next()
            .filter(|host| !host.is_empty())
            .map(str::to_string)
    }

    pub fn change_request_head_ref(&self, number: u64) -> String {
        format!("refs/pull/{number}/head")
    }

    // `*.ghe.com` is GitHub Enterprise Cloud with data residency, one subdomain per enterprise.
    pub fn recognize_remote(&self, host: &str, hostname: &str) -> Option<RecognizedRemote> {
        if !is_git_hub_host(hostname) {
            return None;
        }
        Some(RecognizedRemote {
            kind: KIND.to_string(),
            name: if hostname == "github.com" {
                "GitHub".to_string()
            } else {
                "GitHub Self-Hosted".to_string()
            },
            base_url: format!("https://{host}"),
        })
    }

    pub fn is_change_request_in_repository(
        &self,
        identity_key: &str,
        link: &ChangeRequestLink,
    ) -> bool {
        is_change_request_in_project_repository(identity_key, link)
    }

    pub fn can_read_change_request_on_host(
        &self,
        identity_key: &str,
        link: &ChangeRequestLink,
    ) -> bool {
        is_change_request_in_project_repository(identity_key, link)
    }
}

impl Default for Definition {
    fn default() -> Self {
        Self::new()
    }
}

struct ParsedUrl {
    hostname: String,
    host: String,
    protocol: String,
    path: String,
    origin: String,
}

fn parse_url(value: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let hostport = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    let hostport = hostport.to_ascii_lowercase();
    if hostport.is_empty() {
        return None;
    }
    let hostname = hostport
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(hostport.as_str())
        .to_string();
    let pathname = match rest[auth_end..].find(['?', '#']) {
        Some(at) => &rest[auth_end..auth_end + at],
        None => &rest[auth_end..],
    };
    Some(ParsedUrl {
        origin: format!("{scheme}://{hostport}"),
        hostname,
        host: hostport.to_owned(),
        protocol: format!("{scheme}:"),
        path: pathname.to_owned(),
    })
}

fn remote_web_origin(host: &str, remote_url: Option<&str>) -> Option<String> {
    if let Some(remote_url) = remote_url
        && let Some(parsed) = parse_url(remote_url)
        && (parsed.hostname.eq_ignore_ascii_case(host) || parsed.host.eq_ignore_ascii_case(host))
    {
        return Some(parsed.origin);
    }
    if host.is_empty()
        || host.contains('/')
        || host.chars().any(char::is_whitespace)
        || host.contains('?')
        || host.contains('#')
    {
        return None;
    }
    let hostname = host.split_once(':').map(|(h, _)| h).unwrap_or(host);
    if hostname.is_empty() {
        return None;
    }
    Some(format!("https://{host}"))
}

fn parse_change_request_path(parsed: &ParsedUrl) -> Option<ChangeRequestLink> {
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || segments[2] != "pull" {
        return None;
    }
    let number: u64 = segments[3].parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    let repository_display = format!("{}/{}", segments[0], segments[1]);
    Some(ChangeRequestLink {
        host: parsed.hostname.to_lowercase(),
        repository: repository_display.to_lowercase(),
        number,
        repository_url: format!(
            "{}://{}/{}",
            parsed.protocol.trim_end_matches(':'),
            parsed.host,
            repository_display
        ),
    })
}

fn parse_issue_path(parsed: &ParsedUrl) -> Option<IssueLink> {
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || segments[2] != "issues" {
        return None;
    }
    let key = segments[3].to_string();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(IssueLink {
        host: parsed.host.clone(),
        scope: format!("{}/{}", segments[0], segments[1]).to_lowercase(),
        key,
    })
}

fn parse_commit_path(parsed: &ParsedUrl) -> Option<CommitLink> {
    let path = parsed.path.trim_end_matches('/');
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // COMMIT_PATH: /owner/repo/(commit|pull/<n>/commits)/<sha>
    let (repository_segments, commit) = if segments.len() >= 4 && segments[2] == "commit" {
        (&segments[..2], segments[3])
    } else if segments.len() >= 6 && segments[2] == "pull" && segments[4] == "commits" {
        (&segments[..2], segments[5])
    } else {
        return None;
    };
    if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let repository_display = format!("{}/{}", repository_segments[0], repository_segments[1]);
    Some(CommitLink {
        host: parsed.host.clone(),
        repository: repository_display.to_lowercase(),
        commit: commit.to_string(),
        repository_url: format!(
            "{}://{}/{}",
            parsed.protocol.trim_end_matches(':'),
            parsed.host,
            repository_display
        ),
    })
}

fn repository_url_from_page_path(parsed: &ParsedUrl) -> Option<String> {
    // REPOSITORY_PAGE_PATH = /^\/([^/]+\/[^/]+)\/(?:tree|blob)\/[^/]/u
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || (segments[2] != "tree" && segments[2] != "blob") {
        return None;
    }
    Some(format!(
        "{}://{}/{}/{}",
        parsed.protocol.trim_end_matches(':'),
        parsed.host,
        segments[0],
        segments[1]
    ))
}

fn is_change_request_reference(url: &str) -> bool {
    // CHANGE_REQUEST_REFERENCE with /i.
    let Some(parsed) = parse_url(url) else {
        return false;
    };
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || segments[2] != "pull" {
        return false;
    }
    !segments[3].is_empty() && segments[3].chars().all(|c| c.is_ascii_digit())
}

fn is_change_request_in_project_repository(identity_key: &str, link: &ChangeRequestLink) -> bool {
    let Some((host, repository)) = identity_key.split_once('/') else {
        return false;
    };
    host.eq_ignore_ascii_case(&link.host)
        && repository.to_lowercase() == link.repository.to_lowercase()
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

/// `changeRequestCloseCommand`.
pub static CHANGE_REQUEST_CLOSE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| command_pattern(r"\bgh\s+(?:pr\s+(?:merge|close)|stack\s+merge)\b"));

/// `changeRequestCreateCommand`; `new` is the CLI's alias for `create`.
pub static CHANGE_REQUEST_CREATE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| command_pattern(r"\bgh\s+pr\s+(?:create|new)\b"));

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: "reads a pull request on any host, lower-casing host and repository"
    #[test]
    fn reads_pull_requests_on_any_host() {
        let definition = Definition::new();
        let link = definition
            .parse_change_request_url("https://github.com/T3Tools/T3Code/pull/123/files?w=1#diff")
            .expect("link");
        assert_eq!(link.host, "github.com");
        assert_eq!(link.repository, "t3tools/t3code");
        assert_eq!(link.number, 123);
        assert_eq!(link.repository_url, "https://github.com/T3Tools/T3Code");
        let ghe = definition
            .parse_change_request_url("https://GHE.Example.com:8443/acme/web/pull/42/")
            .expect("link");
        assert_eq!(ghe.host, "ghe.example.com");
        assert_eq!(ghe.repository, "acme/web");
        assert_eq!(ghe.number, 42);
        assert_eq!(ghe.repository_url, "https://ghe.example.com:8443/acme/web");
    }

    // TS: "claims only the two-segment pull route"
    #[test]
    fn claims_only_the_two_segment_pull_route() {
        let definition = Definition::new();
        for url in [
            "https://github.com/t3tools/t3code/issues/123",
            "https://github.com/t3tools/t3code/pulls/123",
            "https://github.com/t3tools/t3code/pull/abc",
            "https://github.com/t3tools/t3code/pull/0",
            "https://github.com/group/sub/repo/pull/1",
            "ftp://github.com/t3tools/t3code/pull/1",
        ] {
            assert_eq!(definition.parse_change_request_url(url), None, "{url}");
        }
    }

    // TS: "builds pull request URLs below the repository, keeping an HTTP remote's origin"
    #[test]
    fn builds_pull_request_urls_keeping_http_origins() {
        let definition = Definition::new();
        assert_eq!(
            definition
                .change_request_url(
                    "github.acme.test",
                    "platform/api",
                    7,
                    Some("http://token@github.acme.test:8443/team/default.git"),
                    None,
                )
                .as_deref(),
            Some("http://github.acme.test:8443/platform/api/pull/7")
        );
        for remote_url in [
            "git@github.acme.test:team/default.git",
            "git://github.acme.test/team/default.git",
            "http://other.test/team/default.git",
        ] {
            assert_eq!(
                definition
                    .change_request_url(
                        "github.acme.test",
                        "platform/api",
                        9,
                        Some(remote_url),
                        None
                    )
                    .as_deref(),
                Some("https://github.acme.test/platform/api/pull/9"),
                "{remote_url}"
            );
        }
        assert_eq!(
            definition
                .change_request_url(
                    "github.com",
                    "pull/1",
                    43,
                    None,
                    Some("https://github.com/pull/1"),
                )
                .as_deref(),
            Some("https://github.com/pull/1/pull/43")
        );
    }

    // TS: "builds nothing from an invalid repository, number, or host"
    #[test]
    fn builds_nothing_from_invalid_inputs() {
        let definition = Definition::new();
        for (host, repository, number) in [
            ("github.com", "acme", 1u64),
            ("github.com", "../repository", 1),
            ("github.com", "acme/%2e%2e", 1),
            ("github.com", "acme/repository?tab=1", 1),
            ("github.com", "acme/repository", 0),
            ("bad host", "acme/repository", 1),
        ] {
            assert_eq!(
                definition.change_request_url(host, repository, number, None, None),
                None,
                "{host} {repository} {number}"
            );
        }
    }

    // TS: "turns GitHub's shared issue route into a pull request candidate"
    #[test]
    fn turns_issue_routes_into_pull_candidates() {
        let definition = Definition::new();
        assert_eq!(
            definition
                .change_request_url_from_reference_autolink(
                    "https://github.com/pingdotgg/t3code/issues/8600#issuecomment-1",
                )
                .as_deref(),
            Some("https://github.com/pingdotgg/t3code/pull/8600#issuecomment-1")
        );
        assert_eq!(
            definition
                .change_request_url_from_reference_autolink(
                    "https://code.github.example.com/acme/web/issues/42",
                )
                .as_deref(),
            Some("https://code.github.example.com/acme/web/pull/42")
        );
        assert_eq!(
            definition.change_request_url_from_reference_autolink(
                "https://github.com/pingdotgg/t3code/issues/not-a-number",
            ),
            None
        );
        assert_eq!(
            definition.change_request_url_from_reference_autolink(
                "https://code.example.test/acme/web/issues/42",
            ),
            None
        );
    }

    // TS: "recognizes shell pull request creates, including gh's `new` alias"
    #[test]
    fn recognises_shell_creates() {
        let definition = Definition::new();
        for command in ["gh pr create --fill", "gh pr new --fill"] {
            assert!(
                definition.is_change_request_create_command(command),
                "{command}"
            );
        }
        assert!(!definition.is_change_request_create_command("gh pr view 7"));
        assert!(definition.is_change_request_create_command("(gh pr create)"));
        assert!(!definition.is_change_request_create_command("GH PR CREATE"));
        assert!(definition.is_change_request_close_command("gh pr merge 7"));
        assert!(definition.is_change_request_close_command("gh stack merge 7"));
        assert!(!definition.is_change_request_close_command("gh pr checkout 7"));
    }

    // TS: "leaves the tree route on other hosts to them"
    #[test]
    fn leaves_tree_routes_on_other_hosts_alone() {
        let definition = Definition::new();
        assert_eq!(
            definition.repository_url_from_page("https://scm.example.test/o/r/tree/main"),
            None
        );
        assert_eq!(
            definition
                .repository_url_from_page("https://github.com/o/r/tree/main")
                .as_deref(),
            Some("https://github.com/o/r")
        );
    }

    // TS remotess: recognised + not claimed
    #[test]
    fn recognises_github_remotes() {
        let definition = Definition::new();
        let cloud = definition
            .recognize_remote("github.com", "github.com")
            .expect("cloud");
        assert_eq!(cloud.kind, "github");
        assert_eq!(cloud.name, "GitHub");
        assert_eq!(cloud.base_url, "https://github.com");
        let ghe = definition
            .recognize_remote("acme.ghe.com", "acme.ghe.com")
            .expect("ghe");
        assert_eq!(ghe.name, "GitHub Self-Hosted");
        assert_eq!(ghe.base_url, "https://acme.ghe.com");
        let enterprise = definition
            .recognize_remote("github.example.com:8443", "github.example.com")
            .expect("enterprise");
        assert_eq!(enterprise.base_url, "https://github.example.com:8443");
        assert_eq!(definition.recognize_remote("ghe.com", "ghe.com"), None);
        assert_eq!(
            definition.recognize_remote("notgithub.example.com", "notgithub.example.com"),
            None
        );
    }

    #[test]
    fn definition_and_app_sign_in_identity() {
        let definition = definition();
        assert_eq!(definition.kind, "github");
        assert_eq!(definition.label, "GitHub");
        assert_eq!(definition.search_keywords, ["ghes", "enterprise"]);
        assert_eq!(definition.public_host, "github.com");
        assert_eq!(definition.default_clone_transport, "https");
        assert_eq!(definition.change_request_list_scope, "host");
        let app = app_sign_in();
        assert_eq!(app.app_name, "Ortres for GitHub");
        assert_eq!(app.hosts, ["github.com"]);
        assert_eq!(
            app.install_url,
            "https://github.com/apps/t3-code-for-github/installations/new"
        );
        assert_eq!(
            app.revoke_url,
            "https://github.com/settings/apps/authorizations"
        );
        let helper = Definition::new();
        assert_eq!(helper.checkout_command(7), "gh pr checkout 7");
        assert_eq!(
            helper
                .checkout_command_argument("gh pr checkout 7")
                .as_deref(),
            Some("7")
        );
        assert_eq!(
            helper.change_request_checks_url("https://github.com/a/b/pull/7/"),
            "https://github.com/a/b/pull/7/checks"
        );
        assert_eq!(helper.change_request_actions().len(), 11);
        assert_eq!(helper.change_request_actions_when_unreported().len(), 4);
        assert_eq!(
            helper
                .author_profile_url("octocat", "https://github.com/acme/web")
                .as_deref(),
            Some("https://github.com/octocat")
        );
        assert_eq!(
            helper.author_profile_url("dependabot[bot]", "https://github.com/acme/web"),
            None
        );
        assert!(is_git_hub_host("github.com"));
        assert!(is_git_hub_host("acme.ghe.com"));
        assert!(is_git_hub_host("code.github.example.com"));
        assert!(!is_git_hub_host("ghe.com"));
        assert!(!is_git_hub_host("notgithub.example.com"));
        assert!(is_repository_path("owner/repo"));
        assert!(!is_repository_path("../repo"));
        assert!(!is_repository_path("acme/%2e%2e"));
        assert!(!is_repository_path("acme/repository?tab=1"));
    }
}
