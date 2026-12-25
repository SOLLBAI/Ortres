#![allow(dead_code)]

//! Port of `packages/source-control-gitcafe/src/shared/definition.ts` (119 lines).
//!
//! Declarations: `GITCAFE_HOSTS`, `CHANGE_REQUEST_PATH`, `COMMIT_PATH`,
//! `REPOSITORY_PAGE_PATH`, `parseChangeRequestUrl`, `KIND`, `settings`,
//! `GitCafeSettings`, `definition`, `parsePullRequestUrl`,
//! `canonicalizePullRequestUrl`. Depends on the core `definition`
//! (#2000/#2129/#2130) and `icon` (#2006) ports; the core helpers
//! (`parseChangeRequestPath`, `buildCommitUrl`, `repositoryUrlFromPagePath`,
//! ...) are reimplemented locally over the same inputs.

use std::collections::HashSet;

/// GitCafe has no self-hosted installs: production and staging are its only hosts.
pub const GITCAFE_HOSTS: [&str; 2] = ["git.cafe", "staging.git.cafe"];

/// GitCafe serves pull requests at `/pull/<n>` and redirects the older `/pulls/<n>` there.
pub const CHANGE_REQUEST_PATH: &str = r"^/([^/]+/[^/]+)/pulls?/(\d+)(?:/|$)";
pub const COMMIT_PATH: &str = r"^/([^/]+/[^/]+)/commit/([0-9a-f]+)/?$";
pub const REPOSITORY_PAGE_PATH: &str = r"^/([^/]+/[^/]+)/(?:tree|blob)/[^/]";

/// `KIND`.
pub const KIND: &str = "gitcafe";

/// Parsed change-request link (`parseChangeRequestPath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestLink {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub repository_url: String,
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
    if !GITCAFE_HOSTS.contains(&parsed.hostname.to_lowercase().as_str()) {
        return None;
    }
    parse_change_request_path(&parsed)
}

pub fn parse_pull_request_url(value: &str) -> Option<ChangeRequestLink> {
    parse_change_request_url(value)
}

pub fn canonicalize_pull_request_url(value: &str) -> String {
    match parse_pull_request_url(value) {
        None => value.to_string(),
        Some(link) => {
            Definition::new().change_request_url(&link.host, &link.repository, link.number, None)
        }
    }
}

/// `GitCafeSettings` (`token` secret field).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GitCafeSettings {
    #[serde(default)]
    pub token: String,
}

/// `settings` form annotation for the token field.
pub fn settings_token_annotation() -> (&'static str, &'static str) {
    (
        "Token",
        "A git.cafe token, used before CAFE_TOKEN and the cafe login, so GitCafe works without the CLI signed in.",
    )
}

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitCafeDefinition {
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

pub fn definition() -> GitCafeDefinition {
    GitCafeDefinition {
        kind: KIND.to_string(),
        label: "GitCafe".to_string(),
        picker_label: "GitCafe".to_string(),
        repository_path_hint: "owner/repo".to_string(),
        public_host: "git.cafe".to_string(),
        publish_description: "git.cafe".to_string(),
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
        "git.cafe"
    }

    pub fn new_repository_owner(&self, account: Option<&str>) -> Option<String> {
        account
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    pub fn change_request_url(
        &self,
        host: &str,
        repository: &str,
        number: u64,
        web_url: Option<&str>,
    ) -> String {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return format!("{}/pulls/{}", web_url.trim_end_matches('/'), number);
        }
        format!("https://{host}/{repository}/pulls/{number}")
    }

    // `/pull/` and `/pulls/` are GitHub's and Forgejo's shapes too, so only GitCafe's own hosts
    // claim them.
    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        parse_change_request_url(url)
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
    ) -> String {
        let origin = web_origin(host, remote_url);
        format!("{origin}/{repository}/commit/{commit}")
    }

    pub fn parse_commit_url(&self, url: &str) -> Option<CommitLink> {
        let parsed = parse_url(url)?;
        if !GITCAFE_HOSTS.contains(&parsed.hostname.to_lowercase().as_str()) {
            return None;
        }
        parse_commit_path(&parsed)
    }

    pub fn repository_url_from_page(&self, url: &str) -> Option<String> {
        let parsed = parse_url(url)?;
        if !GITCAFE_HOSTS.contains(&parsed.hostname.to_lowercase().as_str()) {
            return None;
        }
        repository_url_from_page_path(&parsed)
    }

    pub fn change_request_url_from_reference_autolink(&self) -> Option<String> {
        None
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        [
            "ready",
            "draft",
            "close",
            "reopen",
            "merge",
            "update-branch",
        ]
        .into_iter()
        .collect()
    }

    pub fn checkout_command(&self, number: u64) -> String {
        format!("cafe pr checkout {number}")
    }

    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        // /\bcafe\s+(?:pr|stack)\s+(?:merge|close)\b/u
        let words: Vec<&str> = input.split_whitespace().collect();
        words.windows(3).any(|window| {
            window[0].eq_ignore_ascii_case("cafe")
                && (window[1].eq_ignore_ascii_case("pr") || window[1].eq_ignore_ascii_case("stack"))
                && (window[2].eq_ignore_ascii_case("merge")
                    || window[2].eq_ignore_ascii_case("close"))
        })
    }

    pub fn author_profile_url(&self) -> Option<&'static str> {
        None
    }

    pub fn review_summary_required(&self) -> bool {
        false
    }

    pub fn checkout_command_argument(&self) -> Option<String> {
        None
    }

    pub fn is_change_request_reference(&self, url: &str) -> bool {
        parse_pull_request_url(url).is_some()
    }

    pub fn checkout_change_request_host(&self) -> Option<&'static str> {
        None
    }

    pub fn recognize_remote(&self, hostname: &str) -> Option<RecognizedRemote> {
        if GITCAFE_HOSTS.contains(&hostname) {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: "GitCafe".to_string(),
                base_url: format!("https://{hostname}"),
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

fn parse_change_request_path(parsed: &ParsedUrl) -> Option<ChangeRequestLink> {
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || (segments[2] != "pull" && segments[2] != "pulls") {
        return None;
    }
    let number: u64 = segments[3].parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    let repository_display = format!("{}/{}", segments[0], segments[1]);
    Some(ChangeRequestLink {
        host: parsed.host.clone(),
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

fn parse_commit_path(parsed: &ParsedUrl) -> Option<CommitLink> {
    let path = parsed.path.trim_end_matches('/');
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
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

fn is_change_request_in_project_repository(identity_key: &str, link: &ChangeRequestLink) -> bool {
    let Some((host, repository)) = identity_key.split_once('/') else {
        return false;
    };
    host.eq_ignore_ascii_case(&link.host)
        && repository.to_lowercase() == link.repository.to_lowercase()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: "normalizes links for storage on %s"
    #[test]
    fn normalizes_links_for_storage_on_each_host() {
        let definition = Definition::new();
        for host in ["git.cafe", "staging.git.cafe"] {
            for repository in ["web", "pull", "pulls"] {
                for route in ["pull", "pulls"] {
                    let url = format!("https://{host}/Acme/{repository}/{route}/42/files?w=1#diff");
                    let link = parse_pull_request_url(&url).expect("link");
                    assert_eq!(link.host, host);
                    assert_eq!(link.repository, format!("acme/{repository}"));
                    assert_eq!(link.number, 42);
                    assert!(definition.is_change_request_reference(&url));
                    assert_eq!(
                        canonicalize_pull_request_url(&url),
                        format!("https://{host}/acme/{repository}/pulls/42")
                    );
                }
            }
        }
    }

    // TS: "preserves other URLs and rejects invalid GitCafe references"
    #[test]
    fn preserves_other_urls_and_rejects_invalid_references() {
        let definition = Definition::new();
        for url in [
            "https://github.com/team/repo/pull/7",
            "https://forge.example/team/repo/pulls/7",
            "https://not.git.cafe/team/repo/pull/7",
            "https://git.cafe.evil.test/team/repo/pull/7",
            "https://git.cafe/tfs/collection/project/_git/repo/pullrequest/7",
            "https://git.cafe/team/repo/pull/0",
            "https://git.cafe/team/repo/pulls/9007199254740992",
            "https://staging.git.cafe/team/repo/pull/7suffix",
            "ftp://git.cafe/team/repo/pull/7",
            "not a url",
        ] {
            assert_eq!(parse_pull_request_url(url), None, "{url}");
            assert!(!definition.is_change_request_reference(url), "{url}");
            assert_eq!(canonicalize_pull_request_url(url), url);
        }
    }

    // TS: "reads its canonical /pull/ path and the older /pulls/ path on its own hosts"
    #[test]
    fn reads_pull_and_pulls_paths_on_own_hosts() {
        let definition = Definition::new();
        for path in ["pull", "pulls"] {
            let link = definition
                .parse_change_request_url(&format!(
                    "https://git.cafe/PingDotGG/T3Code/{path}/23897"
                ))
                .expect("link");
            assert_eq!(link.host, "git.cafe");
            assert_eq!(link.repository, "pingdotgg/t3code");
            assert_eq!(link.number, 23897);
            assert_eq!(link.repository_url, "https://git.cafe/PingDotGG/T3Code");
        }
        let staging = definition
            .parse_change_request_url("https://staging.git.cafe/team/repo/pull/7/files")
            .expect("link");
        assert_eq!(staging.host, "staging.git.cafe");
        assert_eq!(staging.repository, "team/repo");
        assert_eq!(staging.number, 7);
    }

    // TS: "leaves other hosts and routes alone"
    #[test]
    fn leaves_other_hosts_and_routes_alone() {
        let definition = Definition::new();
        for url in [
            "https://github.com/team/repo/pull/7",
            "https://forge.example/team/repo/pulls/7",
            "https://git.cafe/pingdotgg/t3code/issues/23897",
            "https://git.cafe/pingdotgg/t3code/pull/abc",
            "https://git.cafe/pingdotgg/t3code",
        ] {
            assert_eq!(definition.parse_change_request_url(url), None, "{url}");
        }
    }

    // TS: "builds pull request URLs below the repository"
    #[test]
    fn builds_pull_request_urls_below_the_repository() {
        let definition = Definition::new();
        assert_eq!(
            definition.change_request_url("git.cafe", "team/repo", 8, None),
            "https://git.cafe/team/repo/pulls/8"
        );
        assert_eq!(
            definition.change_request_url(
                "git.cafe",
                "team/repo",
                8,
                Some("https://git.cafe/Team/Repo/"),
            ),
            "https://git.cafe/Team/Repo/pulls/8"
        );
    }

    // TS: "recognises its own hosts only, without a port"
    #[test]
    fn recognises_own_hosts_only_without_a_port() {
        let definition = Definition::new();
        let recognized = definition.recognize_remote("git.cafe").expect("recognized");
        assert_eq!(recognized.kind, "gitcafe");
        assert_eq!(recognized.name, "GitCafe");
        assert_eq!(recognized.base_url, "https://git.cafe");
        assert!(definition.recognize_remote("staging.git.cafe").is_some());
        assert_eq!(definition.recognize_remote("cafe.example"), None);
    }

    #[test]
    fn definition_and_settings_identity() {
        let definition = definition();
        assert_eq!(definition.kind, "gitcafe");
        assert_eq!(definition.label, "GitCafe");
        assert_eq!(definition.public_host, "git.cafe");
        assert_eq!(definition.default_clone_transport, "ssh");
        let helper = Definition::new();
        assert_eq!(helper.publish_host(), "git.cafe");
        assert_eq!(helper.checkout_command(7), "cafe pr checkout 7");
        assert!(helper.is_change_request_close_command("cafe pr merge 7"));
        assert!(helper.is_change_request_close_command("cafe stack close 7"));
        assert!(!helper.is_change_request_close_command("cafe pr checkout 7"));
        assert_eq!(helper.change_request_actions().len(), 6);
        assert_eq!(
            helper.new_repository_owner(Some("acme")).as_deref(),
            Some("acme")
        );
        let (title, description) = settings_token_annotation();
        assert_eq!(title, "Token");
        assert!(description.contains("CAFE_TOKEN"));
        assert_eq!(GITCAFE_HOSTS, ["git.cafe", "staging.git.cafe"]);
    }
}
