#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/shared/definition.ts` (98 lines).
//!
//! Declarations: `CHECKOUT_COMMAND`, `CHANGE_REQUEST_REFERENCE`,
//! `CHANGE_REQUEST_PATH`, `COMMIT_PATH`, `ISSUE_PATH`, `REPOSITORY_PAGE_PATH`,
//! `KIND`, `definition`. Depends on the core `definition` (#2000/#2129/#2130),
//! `icon` (#2015), and `referenceAutolinks` (#2016) ports; the core helpers
//! (`parseChangeRequestPath`, `buildCommitUrl`, `remoteWebOrigin`, ...) are
//! reimplemented locally over the same inputs, matching the existing
//! provider-definition ports.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::forge::source_control_core::shared_definition::http_url::command_pattern;

pub const CHECKOUT_COMMAND: &str = r"^glab\s+mr\s+checkout\s+(.+)$";
pub const CHANGE_REQUEST_REFERENCE: &str =
    r"^https?://[^/?#\s]+/[^/?#\s]+(?:/[^/?#\s]+)+/-\/merge_requests\/(\d+)(?:[/?#].*)?$";

// Self-managed GitLab runs on any hostname and nests projects in groups.
pub const CHANGE_REQUEST_PATH: &str = r"^/([^/]+(?:/[^/]+)+)/-\/merge_requests\/(\d+)(?:\/|$)";
pub const COMMIT_PATH: &str = r"^/([^/]+(?:/[^/]+)+)/-\/commit\/([0-9a-f]+)\/?$";
pub const ISSUE_PATH: &str = r"^/([^/]+(?:/[^/]+)+)/-\/(?:issues|work_items)\/(\d+)(?:\/|$)";
/// Every GitLab page inside a project sits below its first `/-/`.
pub const REPOSITORY_PAGE_PATH: &str = r"^/([^/]+(?:/[^/]+)+?)/-\/";

/// `KIND` (`SourceControlProviderKind.make("gitlab")`).
pub const KIND: &str = "gitlab";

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

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitLabDefinition {
    pub kind: String,
    pub label: String,
    #[serde(rename = "pickerLabel")]
    pub picker_label: String,
    #[serde(rename = "repositoryPathHint")]
    pub repository_path_hint: String,
    #[serde(rename = "publicHost")]
    pub public_host: String,
    #[serde(rename = "publishDescription")]
    pub publish_description: String,
    #[serde(rename = "defaultCloneTransport")]
    pub default_clone_transport: String,
}

pub fn definition() -> GitLabDefinition {
    GitLabDefinition {
        kind: KIND.to_string(),
        label: "GitLab".to_string(),
        picker_label: "GitLab".to_string(),
        repository_path_hint: "group/project".to_string(),
        public_host: "gitlab.com".to_string(),
        publish_description: "gitlab.com".to_string(),
        default_clone_transport: "ssh".to_string(),
    }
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
        "gitlab.com"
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
    ) -> String {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return format!(
                "{}/-/merge_requests/{}",
                web_url.trim_end_matches('/'),
                number
            );
        }
        format!(
            "{}/{}/-/merge_requests/{}",
            remote_web_origin(host, remote_url),
            repository,
            number
        )
    }

    // Any host: self-managed GitLab runs on any hostname and nests projects in groups.
    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let parsed = parse_url(url)?;
        parse_change_request_path(&parsed)
    }

    pub fn parse_issue_url(&self, url: &str) -> Option<IssueLink> {
        let parsed = parse_url(url)?;
        parse_issue_path(&parsed)
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
        web_url: Option<&str>,
    ) -> Option<String> {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return Some(format!(
                "{}/-/commit/{}",
                web_url.trim_end_matches('/'),
                commit
            ));
        }
        Some(format!(
            "{}/{}/-/commit/{}",
            remote_web_origin(host, remote_url),
            repository,
            commit
        ))
    }

    pub fn parse_commit_url(&self, url: &str) -> Option<CommitLink> {
        let parsed = parse_url(url)?;
        parse_commit_path(&parsed)
    }

    pub fn repository_url_from_page(&self, url: &str) -> Option<String> {
        let parsed = parse_url(url)?;
        repository_url_from_page_path(&parsed)
    }

    // `!12` already links the merge request itself; `#12` is always an issue.
    pub fn change_request_url_from_reference_autolink(&self, url: &str) -> Option<String> {
        if is_change_request_path_matches(url) {
            Some(url.to_string())
        } else {
            None
        }
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        [
            "merge",
            "ready",
            "draft",
            "close",
            "reopen",
            "update-branch",
            "enable-auto-merge",
            "disable-auto-merge",
            "revert",
            "delete-branch",
        ]
        .into_iter()
        .collect()
    }

    pub fn checkout_command(&self, number: u64) -> String {
        format!("glab mr checkout {number}")
    }

    // `accept` is glab's alias for `merge`.
    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CLOSE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    // `new` is glab's alias for `create`.
    pub fn is_change_request_create_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CREATE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    // Bot users, unlike GitHub's, have real profile pages.
    pub fn author_profile_url(&self, login: &str, repository_url: &str) -> String {
        let origin = parse_url(repository_url)
            .map(|parsed| parsed.origin)
            .unwrap_or_else(|| repository_url.trim_end_matches('/').to_string());
        format!("{origin}/{}", encode_uri_component(login))
    }

    pub fn review_summary_required(&self) -> bool {
        false
    }

    pub fn checkout_command_argument(&self, input: &str) -> Option<String> {
        let mut words = input.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("glab"))
            && words.next().is_some_and(|w| w.eq_ignore_ascii_case("mr"))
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

    pub fn checkout_change_request_host(&self) -> Option<&'static str> {
        None
    }

    pub fn change_request_head_ref(&self, number: u64) -> String {
        format!("refs/merge-requests/{number}/head")
    }

    pub fn recognize_remote(&self, host: &str, hostname: &str) -> Option<RecognizedRemote> {
        if hostname == "gitlab.com" || hostname.split('.').any(|label| label == "gitlab") {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: if hostname == "gitlab.com" {
                    "GitLab".to_string()
                } else {
                    "GitLab Self-Hosted".to_string()
                },
                base_url: format!("https://{host}"),
            })
        } else {
            None
        }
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
    if scheme != "http" && scheme != "https" && scheme != "ssh" && scheme != "git" {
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
    Some(ParsedUrl {
        origin: format!("{scheme}://{hostport}"),
        hostname,
        host: hostport.to_owned(),
        protocol: format!("{scheme}:"),
        path: pathname.to_owned(),
    })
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

fn gitlab_route_segments(path: &str) -> Option<(Vec<&str>, usize, &str)> {
    // CHANGE_REQUEST_PATH / ISSUE_PATH / COMMIT_PATH share: /<repo...>/-/ <route> / <id>
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let route_at = segments.iter().position(|segment| *segment == "-")?;
    if route_at < 2 {
        return None;
    }
    segments.get(route_at + 1)?;
    let id = *segments.get(route_at + 2)?;
    // The second segment after `-/` must be the id itself (or a trailing segment must not exist
    // before the id position): route is exactly segments[route_at+1], id at route_at+2.
    Some((segments, route_at, id))
}

fn parse_change_request_path(parsed: &ParsedUrl) -> Option<ChangeRequestLink> {
    let (segments, route_at, id) = gitlab_route_segments(&parsed.path)?;
    if segments[route_at + 1] != "merge_requests" {
        return None;
    }
    let number: u64 = id.parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    let repository_display = segments[..route_at].join("/");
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
    let (segments, route_at, id) = gitlab_route_segments(&parsed.path)?;
    if !matches!(segments[route_at + 1], "issues" | "work_items") {
        return None;
    }
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(IssueLink {
        host: parsed.host.clone(),
        scope: segments[..route_at].join("/").to_lowercase(),
        key: (*id).to_string(),
    })
}

fn parse_commit_path(parsed: &ParsedUrl) -> Option<CommitLink> {
    let path = parsed.path.trim_end_matches('/');
    let (segments, route_at, commit) = gitlab_route_segments(path)?;
    if segments[route_at + 1] != "commit" {
        return None;
    }
    if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    // COMMIT_PATH ends at the commit: no trailing segments.
    if segments.len() != route_at + 3 {
        return None;
    }
    let repository_display = segments[..route_at].join("/");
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
    // REPOSITORY_PAGE_PATH = /^\/([^/]+(?:\/[^/]+)+?)\/-\//u — the first `/-/` ends the repo.
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    let route_at = segments.iter().position(|segment| *segment == "-")?;
    if route_at < 2 {
        return None;
    }
    Some(format!(
        "{}://{}/{}",
        parsed.protocol.trim_end_matches(':'),
        parsed.host,
        segments[..route_at].join("/")
    ))
}

fn is_change_request_path_matches(url: &str) -> bool {
    parse_url(url).is_some_and(|parsed| parse_change_request_path(&parsed).is_some())
}

pub fn is_change_request_reference(url: &str) -> bool {
    // CHANGE_REQUEST_REFERENCE with /i.
    let Some(parsed) = parse_url(url) else {
        return false;
    };
    if parsed.protocol != "http:" && parsed.protocol != "https:" {
        return false;
    }
    // The reference must be a full URL whose PATH carries the MR route (query/fragment don't count).
    parse_change_request_path_reference(&parsed.path)
}

fn parse_change_request_path_reference(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 5 {
        return false;
    }
    let route_at = segments.iter().position(|segment| *segment == "-");
    let Some(route_at) = route_at else {
        return false;
    };
    if route_at < 2 {
        return false;
    }
    segments.get(route_at + 1) == Some(&"merge_requests")
        && segments
            .get(route_at + 2)
            .is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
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
    LazyLock::new(|| command_pattern(r"\bglab\s+mr\s+(?:merge|accept|close)\b"));

/// `changeRequestCreateCommand`; `new` is the CLI's alias for `create`.
pub static CHANGE_REQUEST_CREATE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| command_pattern(r"\bglab\s+mr\s+(?:create|new)\b"));

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: "reads a merge request on any host, nested groups and all"
    #[test]
    fn reads_merge_requests_on_any_host() {
        let definition = Definition::new();
        let link = definition
            .parse_change_request_url(
                "https://gitlab.com/t3tools/platform/t3code/-/merge_requests/42",
            )
            .expect("link");
        assert_eq!(link.host, "gitlab.com");
        assert_eq!(link.repository, "t3tools/platform/t3code");
        assert_eq!(link.number, 42);
        assert_eq!(
            link.repository_url,
            "https://gitlab.com/t3tools/platform/t3code"
        );
        let other = definition
            .parse_change_request_url("https://code.acme.test/team/project/-/merge_requests/9")
            .expect("link");
        assert_eq!(other.host, "code.acme.test");
        assert_eq!(other.repository, "team/project");
        assert_eq!(other.number, 9);
    }

    // TS: "keeps pull-like segments inside nested repository paths"
    #[test]
    fn keeps_pull_like_segments_in_paths() {
        let definition = Definition::new();
        let link = definition
            .parse_change_request_url(
                "https://gitlab.example.test/group/pull/123/repo/-/merge_requests/42",
            )
            .expect("link");
        assert_eq!(
            link.repository_url,
            "https://gitlab.example.test/group/pull/123/repo"
        );
    }

    // TS: "leaves issues and single-segment paths alone"
    #[test]
    fn leaves_issues_and_single_segments_alone() {
        let definition = Definition::new();
        assert_eq!(
            definition.parse_change_request_url("https://gitlab.com/t3tools/t3code/-/issues/12"),
            None
        );
        assert_eq!(
            definition.parse_change_request_url("https://gitlab.com/t3code/-/merge_requests/12"),
            None
        );
    }

    // TS: "recognizes only merge request URLs it can parse"
    #[test]
    fn recognises_only_parseable_mr_urls() {
        let definition = Definition::new();
        for url in [
            "https://gitlab.com/g/p?x=/-/merge_requests/5",
            "https://gitlab.com/g/p#/-/merge_requests/5",
            "https://gitlab.com?x=/g/p/-/merge_requests/5",
            "https://gitlab.com#/g/p/-/merge_requests/5",
            "https://gitlab.com/t3code/-/merge_requests/12",
            "https://gitlab.com/g//-/merge_requests/5",
        ] {
            assert!(!definition.is_change_request_reference(url), "{url}");
            assert_eq!(definition.parse_change_request_url(url), None, "{url}");
        }
        for url in [
            "https://code.acme.test/a/b/c/-/merge_requests/7?tab=diffs",
            "http://git.internal/a/b/c/-/merge_requests/7#note_1",
            "https://code.acme.test/a/b/c/-/merge_requests/7/diffs",
        ] {
            assert!(definition.is_change_request_reference(url), "{url}");
            let link = definition.parse_change_request_url(url).expect("link");
            assert_eq!(link.repository, "a/b/c");
            assert_eq!(link.number, 7);
        }
    }

    // TS: "builds merge request URLs below the repository"
    #[test]
    fn builds_merge_request_urls_below_the_repository() {
        let definition = Definition::new();
        assert_eq!(
            definition.change_request_url("gitlab.com", "group/sub/project", 4, None, None),
            "https://gitlab.com/group/sub/project/-/merge_requests/4"
        );
        assert_eq!(
            definition.change_request_url(
                "gitlab.internal",
                "team/app",
                5,
                Some("http://gitlab.internal:8080/team/app.git"),
                None,
            ),
            "http://gitlab.internal:8080/team/app/-/merge_requests/5"
        );
        assert_eq!(
            definition.change_request_url(
                "gitlab.internal",
                "team/app",
                5,
                Some("git@gitlab.internal:team/app.git"),
                None,
            ),
            "https://gitlab.internal/team/app/-/merge_requests/5"
        );
        assert_eq!(
            definition.change_request_url(
                "gitlab.com",
                "group/sub/project",
                4,
                None,
                Some("https://gitlab.com/group/sub/project"),
            ),
            "https://gitlab.com/group/sub/project/-/merge_requests/4"
        );
    }

    // TS: "links authors, bots included, to their profile on the repository's host"
    #[test]
    fn links_authors_to_their_profiles() {
        let definition = Definition::new();
        assert_eq!(
            definition.author_profile_url("TonybynMp4", "https://gitlab.com/group/sub/project"),
            "https://gitlab.com/TonybynMp4"
        );
        assert_eq!(
            definition.author_profile_url(
                "project_278964_bot_89f97e2c",
                "http://gitlab.internal:8080/team/app/-/merge_requests/5",
            ),
            "http://gitlab.internal:8080/project_278964_bot_89f97e2c"
        );
    }

    // TS: "recognizes shell merges and closes, including glab's `accept` alias" +
    // "recognizes shell creates, including glab's `new` alias"
    #[test]
    fn recognises_glab_cli_commands() {
        let definition = Definition::new();
        for command in [
            "glab mr merge 7 --yes",
            "glab mr accept 7 --yes",
            "glab mr close 7",
        ] {
            assert!(
                definition.is_change_request_close_command(command),
                "{command}"
            );
        }
        assert!(!definition.is_change_request_close_command("glab mr view 7"));
        for command in ["glab mr create --fill --yes", "glab mr new --fill --yes"] {
            assert!(
                definition.is_change_request_create_command(command),
                "{command}"
            );
        }
        assert!(!definition.is_change_request_create_command("glab mr view 7"));
        assert!(definition.is_change_request_create_command("(glab mr create)"));
        assert!(!definition.is_change_request_create_command("GLAB MR CREATE"));
        assert_eq!(definition.checkout_command(7), "glab mr checkout 7");
        assert_eq!(
            definition
                .checkout_command_argument("glab mr checkout 7")
                .as_deref(),
            Some("7")
        );
        assert_eq!(
            definition.checkout_command_argument("gh pr checkout 7"),
            None
        );
    }

    // TS: "keeps an HTTP port in the base URL and drops an SSH one" +
    // "matches complete DNS labels only"
    #[test]
    fn recognises_gitlab_remotes() {
        let definition = Definition::new();
        let cloud = definition
            .recognize_remote("gitlab.com:8443", "gitlab.com")
            .expect("cloud");
        assert_eq!(cloud.kind, "gitlab");
        assert_eq!(cloud.name, "GitLab");
        assert_eq!(cloud.base_url, "https://gitlab.com:8443");
        let ssh = definition
            .recognize_remote("gitlab.example.test", "gitlab.example.test")
            .expect("ssh");
        assert_eq!(ssh.name, "GitLab Self-Hosted");
        assert_eq!(ssh.base_url, "https://gitlab.example.test");
        assert_eq!(
            definition.recognize_remote("notgitlab.example.com", "notgitlab.example.com"),
            None
        );
    }

    #[test]
    fn definition_identity_fields() {
        let definition = definition();
        assert_eq!(definition.kind, "gitlab");
        assert_eq!(definition.label, "GitLab");
        assert_eq!(definition.repository_path_hint, "group/project");
        assert_eq!(definition.public_host, "gitlab.com");
        assert_eq!(definition.default_clone_transport, "ssh");
        let helper = Definition::new();
        assert_eq!(helper.publish_host(), "gitlab.com");
        assert_eq!(helper.change_request_actions().len(), 10);
        assert_eq!(
            helper.change_request_head_ref(7),
            "refs/merge-requests/7/head"
        );
        let issue = helper
            .parse_issue_url("https://gitlab.com/g/p/-/issues/12")
            .expect("issue");
        assert_eq!(issue.scope, "g/p");
        assert_eq!(issue.key, "12");
        let work_item = helper
            .parse_issue_url("https://gitlab.com/g/p/-/work_items/3")
            .expect("work item");
        assert_eq!(work_item.key, "3");
    }
}
