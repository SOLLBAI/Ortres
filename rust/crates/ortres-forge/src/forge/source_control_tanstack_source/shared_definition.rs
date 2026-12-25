#![allow(dead_code)]

//! Port of `packages/source-control-tanstack-source/src/shared/definition.ts` (157 lines).
//!
//! Declarations: `TANSTACK_SOURCE_HOST`, `CHANGE_REQUEST_PATH`, `ISSUE_PATH`,
//! `COMMIT_PATH`, `REPOSITORY_PAGE_PATH`, `CHECKOUT_COMMAND`, `KIND`,
//! `isTanStackSourceHost`, `parseChangeRequestUrl`, `withoutOwnerMark`,
//! `canonicalRepositoryKey`, `repositoryKeyFromRemote`, `settings`,
//! `TanStackSourceSettings`, `definition`, `parsePullRequestUrl`. Depends on
//! the core `definition` (#2000/#2129/#2130) and `icon` (#2020) ports; those
//! core Rust helpers are absent from `origin/main`, so the helpers this file
//! uses (`parseChangeRequestPath`, `buildCommitUrl`, `remoteWebOrigin`, ...)
//! are reimplemented locally over the same inputs, matching the existing
//! provider-definition ports.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::forge::source_control_core::shared_definition::http_url::command_pattern;

pub const TANSTACK_SOURCE_HOST: &str = "source.tanstack.com";

/// Every web page and clone URL names the owner with a leading `@`, as `/@TanStack/router`.
pub const CHANGE_REQUEST_PATH: &str = r"^/(?:@|%40)?([^/@%]+\/[^/]+)\/pull\/(\d+)(?:\/|$)";
pub const ISSUE_PATH: &str = r"^/(?:@|%40)?([^/@%]+\/[^/]+)\/issues\/(\d+)(?:\/|$)";
pub const COMMIT_PATH: &str = r"^/(?:@|%40)?([^/@%]+\/[^/]+)\/commit\/([0-9a-f]+)\/?$";
pub const REPOSITORY_PAGE_PATH: &str = r"^\/(@[^/@]+\/[^/]+)\/(?:tree|blob)\/[^/]";
pub const CHECKOUT_COMMAND: &str = r"^src\s+pr\s+checkout\s+(.+)$";

/// `KIND` (`SourceControlProviderKind.make("tanstack-source")`).
pub const KIND: &str = "tanstack-source";

pub fn is_tan_stack_source_host(hostname: &str) -> bool {
    hostname.to_lowercase() == TANSTACK_SOURCE_HOST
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

pub fn parse_change_request_url(url: &str) -> Option<ChangeRequestLink> {
    let parsed = parse_url(url)?;
    if !is_tan_stack_source_host(&parsed.hostname) {
        return None;
    }
    let link = parse_change_request_path(&parsed)?;
    // The repository URL keeps the web's `@` spelling the link was read from.
    let captured = capture_change_request_repository(&parsed.path)?;
    let mut link = link;
    link.repository_url = format!(
        "{}://{}/@{}",
        parsed.protocol.trim_end_matches(':'),
        parsed.host,
        captured
    );
    Some(link)
}

pub fn parse_pull_request_url(value: &str) -> Option<ChangeRequestLink> {
    parse_change_request_url(value)
}

/**
 * `owner/name` as the API names it. The web spells it `@owner/name`, and a client without this
 * definition percent-encodes that as `%40owner/name`.
 */
pub fn without_owner_mark(repository: &str) -> String {
    let lowered = repository.to_lowercase();
    if let Some(rest) = repository.strip_prefix('@') {
        rest.to_string()
    } else if lowered.starts_with("%40") {
        repository[3..].to_string()
    } else {
        repository.to_string()
    }
}

/** Links stored with the web's spelling compare equal to the project's own key. */
pub fn canonical_repository_key(key: &str) -> Option<String> {
    let (host, repository) = key.split_once('/')?;
    if host.is_empty() || !is_tan_stack_source_host(host) {
        return None;
    }
    Some(format!(
        "{TANSTACK_SOURCE_HOST}/{}",
        without_owner_mark(repository)
    ))
}

/** Keys drop the owner's `@`, so a project's repository is `owner/name` as the API names it. */
pub fn repository_key_from_remote(key: &str) -> Option<String> {
    // Remote parsing spells the `@` percent-encoded.
    let (host, repository) = key.split_once('/')?;
    if host != TANSTACK_SOURCE_HOST {
        return None;
    }
    let lowered = repository.to_lowercase();
    let rest = if let Some(rest) = repository.strip_prefix('@') {
        rest
    } else if lowered.starts_with("%40") {
        &repository[3..]
    } else {
        return None;
    };
    let (owner, name) = rest.split_once('/')?;
    if owner.is_empty() || owner.contains(['@', '%']) || name.is_empty() || name.contains('/') {
        return None;
    }
    let stripped = name.strip_suffix(".git").unwrap_or(name);
    Some(format!("{TANSTACK_SOURCE_HOST}/{owner}/{stripped}"))
}

/// `GitHubSettings`-style credential fields (`hostCredentialSettingsFields`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TanStackSourceSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TanStackSourceDefinition {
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
    pub change_request_list_scope: Option<String>,
    #[serde(
        rename = "hardLineBreaks",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub hard_line_breaks: Option<bool>,
}

pub fn definition() -> TanStackSourceDefinition {
    TanStackSourceDefinition {
        kind: KIND.to_string(),
        label: "TanStack Source".to_string(),
        picker_label: "TanStack Source".to_string(),
        search_keywords: vec!["tanstack".to_string(), "src".to_string()],
        repository_path_hint: "owner/repo".to_string(),
        public_host: TANSTACK_SOURCE_HOST.to_string(),
        publish_description: TANSTACK_SOURCE_HOST.to_string(),
        default_clone_transport: "https".to_string(),
        change_request_list_scope: None,
        hard_line_breaks: None,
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
        TANSTACK_SOURCE_HOST
    }

    // `newRepositoryOwner: (account) => ({ owner: account })`.
    pub fn new_repository_owner(&self, account: &str) -> String {
        account.trim_start_matches(['@']).to_string()
    }

    pub fn change_request_url(
        &self,
        host: &str,
        repository: &str,
        number: u64,
        web_url: Option<&str>,
    ) -> Option<String> {
        if number == 0 || number > 9_007_199_254_740_991 {
            return None;
        }
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return Some(format!("{}/pull/{}", web_url.trim_end_matches('/'), number));
        }
        Some(format!(
            "https://{host}/@{}/pull/{}",
            without_owner_mark(repository),
            number
        ))
    }

    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        parse_change_request_url(url)
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
        web_url: Option<&str>,
    ) -> String {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return format!("{}/commit/{}", web_url.trim_end_matches('/'), commit);
        }
        let origin = web_origin(host, remote_url);
        format!(
            "{origin}/@{}/commit/{}",
            without_owner_mark(repository),
            commit
        )
    }

    pub fn parse_commit_url(&self, url: &str) -> Option<CommitLink> {
        let parsed = parse_url(url)?;
        if !is_tan_stack_source_host(&parsed.hostname) {
            return None;
        }
        parse_commit_path(&parsed)
    }

    pub fn parse_issue_url(&self, url: &str) -> Option<IssueLink> {
        let parsed = parse_url(url)?;
        if !is_tan_stack_source_host(&parsed.hostname) {
            return None;
        }
        parse_issue_path(&parsed)
    }

    pub fn repository_url_from_page(&self, url: &str) -> Option<String> {
        let parsed = parse_url(url)?;
        if !is_tan_stack_source_host(&parsed.hostname) {
            return None;
        }
        repository_url_from_page_path(&parsed)
    }

    pub fn change_request_url_from_reference_autolink(&self) -> Option<String> {
        None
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
        ]
        .into_iter()
        .collect()
    }

    pub fn checkout_command(&self, number: u64) -> String {
        format!("src pr checkout {number}")
    }

    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CLOSE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    pub fn is_change_request_create_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CREATE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    pub fn author_profile_url(&self, login: &str) -> Option<String> {
        if login.ends_with("[bot]") {
            None
        } else {
            Some(format!(
                "https://{TANSTACK_SOURCE_HOST}/@{}",
                encode_uri_component(login)
            ))
        }
    }

    pub fn review_summary_required(&self) -> bool {
        false
    }

    pub fn checkout_command_argument(&self, input: &str) -> Option<String> {
        let mut words = input.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("src"))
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
        parse_pull_request_url(url).is_some()
    }

    pub fn checkout_change_request_host(&self) -> Option<&'static str> {
        None
    }

    pub fn change_request_head_ref(&self, number: u64) -> String {
        format!("refs/pull/{number}/head")
    }

    pub fn recognize_remote(&self, hostname: &str) -> Option<RecognizedRemote> {
        if is_tan_stack_source_host(hostname) {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: "TanStack Source".to_string(),
                base_url: format!("https://{TANSTACK_SOURCE_HOST}"),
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
    if scheme != "http" && scheme != "https" {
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

fn web_origin(host: &str, remote_url: Option<&str>) -> String {
    if let Some(remote_url) = remote_url
        && let Some(parsed) = parse_url(remote_url)
        && parsed.host.eq_ignore_ascii_case(host)
    {
        return parsed.origin;
    }
    format!("https://{host}")
}

fn strip_owner_mark_segment(path: &str) -> String {
    // CHANGE_REQUEST_PATH's optional (?:@|%40)? prefix, case-insensitive.
    let without_slash = path.strip_prefix('/').unwrap_or(path);
    if let Some(rest) = without_slash.strip_prefix('@') {
        rest.to_string()
    } else if without_slash.len() >= 3 && without_slash[..3].eq_ignore_ascii_case("%40") {
        without_slash[3..].to_string()
    } else {
        without_slash.to_string()
    }
}

fn capture_change_request_repository(pathname: &str) -> Option<String> {
    // CHANGE_REQUEST_PATH capture group 1 (with original case).
    let stripped = strip_owner_mark_segment(pathname);
    let segments: Vec<&str> = stripped.split('/').collect();
    if segments.len() < 4 || segments[2] != "pull" {
        return None;
    }
    if segments[0].contains(['@', '%']) {
        return None;
    }
    Some(format!("{}/{}", segments[0], segments[1]))
}

fn parse_change_request_path(parsed: &ParsedUrl) -> Option<ChangeRequestLink> {
    let stripped = strip_owner_mark_segment(&parsed.path);
    let segments: Vec<&str> = stripped.split('/').collect();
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
    let stripped = strip_owner_mark_segment(&parsed.path);
    let segments: Vec<&str> = stripped.split('/').collect();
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
    let stripped = strip_owner_mark_segment(path);
    let segments: Vec<&str> = stripped.split('/').collect();
    if segments.len() != 4 || segments[2] != "commit" {
        return None;
    }
    let commit = segments[3];
    if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let repository_display = format!("{}/{}", segments[0], segments[1]);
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
    // REPOSITORY_PAGE_PATH = /^\/(@[^/@]+\/[^/]+)\/(?:tree|blob)\/[^/]/u
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4
        || !segments[0].starts_with('@')
        || (segments[2] != "tree" && segments[2] != "blob")
    {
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

fn is_change_request_in_project_repository(identity_key: &str, link: &ChangeRequestLink) -> bool {
    let Some(canonical) = canonical_repository_key(identity_key) else {
        return false;
    };
    canonical.split_once('/').is_some_and(|(host, repository)| {
        host.eq_ignore_ascii_case(&link.host) && repository.eq_ignore_ascii_case(&link.repository)
    })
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
    LazyLock::new(|| command_pattern(r"\bsrc\s+pr\s+(?:merge|close)\b"));

/// `changeRequestCreateCommand`; `new` is the CLI's alias for `create`.
pub static CHANGE_REQUEST_CREATE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| command_pattern(r"\bsrc\s+pr\s+(?:create|new)\b"));

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: "reads pull requests and commits only on its own host"
    #[test]
    fn reads_pull_requests_and_commits_only_on_own_host() {
        let definition = Definition::new();
        let commit = definition
            .parse_commit_url(
                "https://source.tanstack.com/@TanStack/router/commit/cebaf84a4fe3776f27359ef1d978f0650d6b0e51",
            )
            .expect("commit");
        assert_eq!(commit.repository, "tanstack/router");
        for url in [
            "https://github.com/TanStack/router/pull/1",
            "https://source.tanstack.com.evil.test/@TanStack/router/pull/1",
            "https://source.tanstack.com/@TanStack/router/pull/0",
        ] {
            assert_eq!(parse_pull_request_url(url), None, "{url}");
        }
        // Some clients send the owner's `@` percent-encoded.
        let issue = definition
            .parse_issue_url("https://source.tanstack.com/%40TanStack/ai/issues/12")
            .expect("issue");
        assert_eq!(issue.host, "source.tanstack.com");
        assert_eq!(issue.scope, "tanstack/ai");
        assert_eq!(issue.key, "12");
    }

    // TS: "builds links with the owner's @ and reads src's checkout command"
    #[test]
    fn builds_links_with_owner_mark_and_reads_checkout() {
        let definition = Definition::new();
        assert_eq!(
            definition
                .change_request_url("source.tanstack.com", "TanStack/router", 7, None)
                .as_deref(),
            Some("https://source.tanstack.com/@TanStack/router/pull/7")
        );
        // A stored link or an older client may name the repository as the web spells it.
        for repository in ["@TanStack/router", "%40TanStack/router"] {
            assert_eq!(
                definition
                    .change_request_url("source.tanstack.com", repository, 7, None)
                    .as_deref(),
                Some("https://source.tanstack.com/@TanStack/router/pull/7"),
                "{repository}"
            );
        }
        assert_eq!(
            definition
                .checkout_command_argument("src pr checkout 7")
                .as_deref(),
            Some("7")
        );
        assert_eq!(
            definition.checkout_command_argument("gh pr checkout 7"),
            None
        );
    }

    // TS: "keys %s as the API's owner/name" (it.each matrix)
    #[test]
    fn keys_repositories_as_api_owner_names() {
        for repository in ["tanstack/router", "@tanstack/router", "%40tanstack/router"] {
            assert_eq!(
                canonical_repository_key(&format!("source.tanstack.com/{repository}")).as_deref(),
                Some("source.tanstack.com/tanstack/router"),
                "{repository}"
            );
            assert_eq!(
                canonical_repository_key(&format!("github.com/{repository}")),
                None,
                "{repository}"
            );
        }
    }

    #[test]
    fn remote_keys_and_owner_marks() {
        for key in [
            "source.tanstack.com/@TanStack/router",
            "source.tanstack.com/%40TanStack/router",
            "source.tanstack.com/%40TanStack/router.git",
        ] {
            assert_eq!(
                repository_key_from_remote(key).as_deref(),
                Some("source.tanstack.com/TanStack/router"),
                "{key}"
            );
        }
        assert_eq!(
            repository_key_from_remote("source.tanstack.com/TanStack/router"),
            None
        );
        assert_eq!(
            repository_key_from_remote("github.com/@TanStack/router"),
            None
        );
        assert_eq!(without_owner_mark("@TanStack/router"), "TanStack/router");
        assert_eq!(without_owner_mark("%40TanStack/router"), "TanStack/router");
        assert_eq!(without_owner_mark("TanStack/router"), "TanStack/router");
        assert!(is_tan_stack_source_host("source.tanstack.com"));
        assert!(is_tan_stack_source_host("SOURCE.TANSTACK.COM"));
        assert!(!is_tan_stack_source_host("source.tanstack.com.evil.test"));
    }

    #[test]
    fn definition_identity_and_cli_commands() {
        let definition = definition();
        assert_eq!(definition.kind, "tanstack-source");
        assert_eq!(definition.label, "TanStack Source");
        assert_eq!(definition.picker_label, "TanStack Source");
        assert_eq!(definition.search_keywords, ["tanstack", "src"]);
        assert_eq!(definition.public_host, "source.tanstack.com");
        assert_eq!(definition.default_clone_transport, "https");
        let helper = Definition::new();
        assert_eq!(helper.publish_host(), "source.tanstack.com");
        assert_eq!(helper.checkout_command(7), "src pr checkout 7");
        assert!(helper.is_change_request_close_command("src pr merge 7"));
        assert!(helper.is_change_request_create_command("src pr new --fill"));
        assert!(helper.is_change_request_create_command("(src pr create)"));
        assert!(!helper.is_change_request_create_command("SRC PR CREATE"));
        assert!(!helper.is_change_request_close_command("src pr checkout 7"));
        assert_eq!(helper.change_request_actions().len(), 9);
        assert_eq!(
            helper.author_profile_url("octocat").as_deref(),
            Some("https://source.tanstack.com/@octocat")
        );
        assert_eq!(helper.author_profile_url("dependabot[bot]"), None);
        let recognized = helper
            .recognize_remote("source.tanstack.com")
            .expect("recognized");
        assert_eq!(recognized.kind, "tanstack-source");
        assert_eq!(recognized.name, "TanStack Source");
        assert_eq!(recognized.base_url, "https://source.tanstack.com");
        assert_eq!(helper.recognize_remote("github.com"), None);
        assert_eq!(helper.change_request_head_ref(7), "refs/pull/7/head");
    }

    #[test]
    fn pull_request_parsing_keeps_web_repository_url() {
        let link =
            parse_pull_request_url("https://source.tanstack.com/@TanStack/router/pull/42/files")
                .expect("link");
        assert_eq!(link.host, "source.tanstack.com");
        assert_eq!(link.repository, "tanstack/router");
        assert_eq!(link.number, 42);
        assert_eq!(
            link.repository_url,
            "https://source.tanstack.com/@TanStack/router"
        );
        assert_eq!(parse_pull_request_url("not a url"), None);
        assert_eq!(
            parse_pull_request_url("https://source.tanstack.com/@TanStack/router/pull/abc"),
            None
        );
    }
}
