#![allow(dead_code)]

//! Port of `packages/source-control-bitbucket/src/shared/definition.ts` (169 lines).
//!
//! Declarations: `safeShellArgument`, `repositoryName`, `CHANGE_REQUEST_PATH`,
//! `COMMIT_PATH`, `REPOSITORY_PAGE_PATH`, `KIND`, `CLOUD_SSH_HOST_KEY`,
//! `canonicalRepositoryKey`, `repositoryKeyFromRemote`, `withCanonicalKey`,
//! `isBitbucketHost`, `text`, `secret`, `settings`, `BitbucketSettings`,
//! `definition`. Depends on the core `definition` (#2000/#2129/#2130) and
//! `icon` (#1986) ports; the core helpers (`parseChangeRequestPath`,
//! `buildCommitUrl`, `repositoryUrlFromPagePath`, ...) are reimplemented
//! locally over the same inputs.

use std::collections::HashSet;

pub const SAFE_SHELL_ARGUMENT: &str = "^[A-Za-z0-9._/@+=,-]+$";
pub const REPOSITORY_NAME: &str = "^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$";

pub const CHANGE_REQUEST_PATH: &str = r"^/([^/]+/[^/]+)/pull-requests/(\d+)(?:/|$)";
pub const COMMIT_PATH: &str = r"^/([^/]+/[^/]+)/commits/([0-9a-f]+)/?$";
pub const REPOSITORY_PAGE_PATH: &str = r"^/([^/]+/[^/]+)/src/[^/]";
pub const CHANGE_REQUEST_CLOSE_COMMAND: &str = "";

/// `KIND`.
pub const KIND: &str = "bitbucket";

/// Bitbucket Cloud clones over SSH from these hosts but names every repository on `bitbucket.org`.
pub const CLOUD_SSH_HOST_KEY: &str = r"^(?:alt)?ssh\.bitbucket\.org/([^/]+/[^/]+)$";

pub fn canonical_repository_key(key: &str) -> Option<String> {
    let repository = cloud_ssh_repository(key)?;
    Some(format!("bitbucket.org/{repository}"))
}

fn cloud_ssh_repository(key: &str) -> Option<&str> {
    let (host, repository) = key.split_once('/')?;
    if host == "ssh.bitbucket.org" || host == "altssh.bitbucket.org" {
        let mut segments = repository.split('/');
        let owner = segments.next()?;
        let name = segments.next()?;
        if segments.next().is_some() || owner.is_empty() || name.is_empty() {
            return None;
        }
        Some(repository)
    } else {
        None
    }
}

pub fn repository_key_from_remote(key: &str) -> Option<String> {
    canonical_repository_key(key).map(|canonical| {
        canonical
            .strip_suffix(".git")
            .map(str::to_string)
            .unwrap_or(canonical)
    })
}

/// Saved identities reach the predicates as written, so a key from before this mapping still matches.
pub fn with_canonical_key(canonical_key: &str) -> String {
    canonical_repository_key(canonical_key).unwrap_or_else(|| canonical_key.to_string())
}

pub fn is_bitbucket_host(hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    host == "bitbucket.org"
        || host.ends_with(".bitbucket.org")
        || host.split('.').any(|label| label == "bitbucket")
}

fn is_safe_shell_argument(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '@' | '+' | '=' | ',' | '-')
        })
}

fn is_repository_name(value: &str) -> bool {
    let Some((owner, name)) = value.split_once('/') else {
        return false;
    };
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    valid(owner) && valid(name) && !name.contains('/')
}

/// `SettingsSecretValue` text field (`text` helper): trimmed string, default `""`.
pub fn text(value: Option<&str>) -> String {
    value.unwrap_or("").trim().to_string()
}

/// `secret` helper: secret value, default `""`.
pub fn secret(value: Option<&str>) -> String {
    value.unwrap_or("").to_string()
}

/// `BitbucketSettings`: access token, email, API token (in form order).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct BitbucketSettings {
    #[serde(rename = "accessToken", default)]
    pub access_token: String,
    #[serde(default)]
    pub email: String,
    #[serde(rename = "apiToken", default)]
    pub api_token: String,
}

/// `settings` form annotations, in `order: ["accessToken", "email", "apiToken"]`.
pub const SETTINGS_ORDER: [&str; 3] = ["accessToken", "email", "apiToken"];

pub fn settings_annotations() -> Vec<(&'static str, &'static str, &'static str)> {
    vec![
        (
            "accessToken",
            "Access token",
            "Scoped to one repository, project, or workspace. Create it in that item's Bitbucket settings.",
        ),
        (
            "email",
            "Atlassian account email",
            "With an API token instead of an access token.",
        ),
        (
            "apiToken",
            "API token",
            "Reaches every repository your Atlassian account can. Give it read and write access to repositories and pull requests, plus read:user:bitbucket and read:workspace:bitbucket.",
        ),
    ]
}

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BitbucketDefinition {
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

pub fn definition() -> BitbucketDefinition {
    BitbucketDefinition {
        kind: KIND.to_string(),
        label: "Bitbucket".to_string(),
        picker_label: "Bitbucket".to_string(),
        repository_path_hint: "workspace/repository".to_string(),
        public_host: "bitbucket.org".to_string(),
        publish_description: "bitbucket.org".to_string(),
        default_clone_transport: "ssh".to_string(),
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
        "bitbucket.org"
    }

    pub fn new_repository_owner(&self) -> Option<&'static str> {
        None
    }

    pub fn change_request_url(
        &self,
        host: &str,
        repository: &str,
        number: u64,
        web_url: Option<&str>,
    ) -> String {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return format!("{}/pull-requests/{}", web_url.trim_end_matches('/'), number);
        }
        format!("https://{host}/{repository}/pull-requests/{number}")
    }

    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let parsed = parse_url(url)?;
        if !is_bitbucket_host(&parsed.hostname) {
            return None;
        }
        parse_change_request_path(&parsed)
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
    ) -> String {
        let origin = web_origin(host, remote_url);
        format!("{origin}/{repository}/commits/{commit}")
    }

    pub fn parse_commit_url(&self, url: &str) -> Option<CommitLink> {
        let parsed = parse_url(url)?;
        if !is_bitbucket_host(&parsed.hostname) {
            return None;
        }
        parse_commit_path(&parsed)
    }

    pub fn repository_url_from_page(&self, url: &str) -> Option<String> {
        let parsed = parse_url(url)?;
        if !is_bitbucket_host(&parsed.hostname) {
            return None;
        }
        repository_url_from_page_path(&parsed)
    }

    pub fn change_request_url_from_reference_autolink(&self) -> Option<String> {
        None
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        ["merge", "close"].into_iter().collect()
    }

    // Bitbucket has no checkout CLI.
    pub fn checkout_command(
        &self,
        number: u64,
        head_branch: &str,
        head_repository_name_with_owner: Option<&str>,
    ) -> Option<String> {
        let repository = head_repository_name_with_owner?;
        if is_repository_name(repository) && is_safe_shell_argument(head_branch) {
            Some(format!(
                "git clone --single-branch --branch {head_branch} https://bitbucket.org/{repository}.git t3code-pr-{number}"
            ))
        } else {
            None
        }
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

    pub fn is_change_request_reference(&self, reference: &str) -> bool {
        let Some(parsed) = parse_url(reference) else {
            return false;
        };
        is_bitbucket_host(&parsed.hostname) && parse_change_request_path(&parsed).is_some()
    }

    pub fn checkout_change_request_host(&self) -> Option<&'static str> {
        None
    }

    // Cloud also clones from `ssh.bitbucket.org` and `altssh.bitbucket.org`.
    pub fn recognize_remote(&self, host: &str, hostname: &str) -> Option<RecognizedRemote> {
        let lower = hostname.to_lowercase();
        if lower == "bitbucket.org" || lower.ends_with(".bitbucket.org") {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: "Bitbucket".to_string(),
                base_url: "https://bitbucket.org".to_string(),
            })
        } else if lower.split('.').any(|label| label == "bitbucket") {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: "Bitbucket Self-Hosted".to_string(),
                base_url: format!("https://{host}"),
            })
        } else {
            None
        }
    }

    pub fn is_change_request_in_repository(
        &self,
        canonical_key: &str,
        link: &ChangeRequestLink,
    ) -> bool {
        let identity_key = with_canonical_key(canonical_key);
        is_change_request_in_project_repository(&identity_key, KIND, link)
    }

    pub fn can_read_change_request_on_host(
        &self,
        canonical_key: &str,
        link: &ChangeRequestLink,
    ) -> bool {
        let identity_key = with_canonical_key(canonical_key);
        is_change_request_in_project_repository(&identity_key, KIND, link)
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
    path: String,
    origin: String,
}

fn parse_url(url: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_and_port = match authority.rsplit_once('@') {
        Some((_, host_and_port)) => host_and_port,
        None => authority,
    };
    let hostname = host_and_port
        .split_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_and_port)
        .to_string();
    let after_authority = &rest[authority_end..];
    let path_end = after_authority
        .find(['?', '#'])
        .unwrap_or(after_authority.len());
    Some(ParsedUrl {
        origin: format!("{scheme}://{host_and_port}"),
        host: host_and_port.to_string(),
        hostname,
        path: after_authority[..path_end].to_string(),
    })
}

fn web_origin(host: &str, remote_url: Option<&str>) -> String {
    if let Some(remote_url) = remote_url
        && let Some(parsed) = parse_url(remote_url)
    {
        return parsed.origin;
    }
    format!("https://{host}")
}

fn parse_change_request_path(parsed: &ParsedUrl) -> Option<ChangeRequestLink> {
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || segments[2] != "pull-requests" {
        return None;
    }
    let number: u64 = segments[3].parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    let repository = format!("{}/{}", segments[0], segments[1]);
    Some(ChangeRequestLink {
        host: parsed.host.clone(),
        repository_url: format!(
            "{}://{}/{}",
            parsed.origin.split("://").next().unwrap_or("https"),
            parsed.host,
            repository
        ),
        repository,
        number,
    })
}

fn parse_commit_path(parsed: &ParsedUrl) -> Option<CommitLink> {
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() != 4 || segments[2] != "commits" {
        return None;
    }
    let commit = segments[3];
    if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let repository = format!("{}/{}", segments[0], segments[1]);
    Some(CommitLink {
        host: parsed.host.clone(),
        repository_url: format!(
            "{}://{}/{}",
            parsed.origin.split("://").next().unwrap_or("https"),
            parsed.host,
            repository
        ),
        repository,
        commit: commit.to_string(),
    })
}

fn repository_url_from_page_path(parsed: &ParsedUrl) -> Option<String> {
    // REPOSITORY_PAGE_PATH = /^\/([^/]+\/[^/]+)\/src\/[^/]/u
    let segments: Vec<&str> = parsed.path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || segments[2] != "src" {
        return None;
    }
    Some(format!(
        "{}://{}/{}/{}",
        parsed.origin.split("://").next().unwrap_or("https"),
        parsed.host,
        segments[0],
        segments[1]
    ))
}

fn is_change_request_in_project_repository(
    identity_key: &str,
    _kind: &str,
    link: &ChangeRequestLink,
) -> bool {
    let Some(identity_host) = identity_key.split('/').next() else {
        return false;
    };
    if !identity_host.eq_ignore_ascii_case(&link.host) {
        return false;
    }
    let identity_repository = identity_key
        .split_once('/')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    identity_repository.eq_ignore_ascii_case(&link.repository)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn definition_under_test() -> Definition {
        Definition::new()
    }

    // TS: "reads a pull request on Bitbucket hosts"
    #[test]
    fn reads_pull_requests_on_bitbucket_hosts() {
        let definition = definition_under_test();
        assert!(definition.is_change_request_reference(
            "https://bitbucket.org/workspace/repo/pull-requests/5/diff"
        ));
        let link = definition
            .parse_change_request_url("https://bitbucket.org/workspace/repo/pull-requests/5/diff")
            .expect("link");
        assert_eq!(link.host, "bitbucket.org");
        assert_eq!(link.repository, "workspace/repo");
        assert_eq!(link.number, 5);
        assert_eq!(link.repository_url, "https://bitbucket.org/workspace/repo");
        let self_hosted = definition
            .parse_change_request_url(
                "https://code.bitbucket.example.test/team/repo/pull-requests/6",
            )
            .expect("link");
        assert_eq!(self_hosted.host, "code.bitbucket.example.test");
        assert_eq!(self_hosted.number, 6);
    }

    // TS: "leaves other hosts alone"
    #[test]
    fn leaves_other_hosts_alone() {
        let definition = definition_under_test();
        assert_eq!(
            definition.parse_change_request_url(
                "https://scm.example.test/workspace/repo/pull-requests/5"
            ),
            None
        );
        assert!(!definition.is_change_request_reference(
            "https://scm.example.test/workspace/repo/pull-requests/5"
        ));
        assert!(
            !definition
                .is_change_request_reference("https://bitbucket.org/workspace/repo/src/main")
        );
    }

    // TS: "builds pull request URLs below the repository"
    #[test]
    fn builds_pull_request_urls_below_the_repository() {
        let definition = definition_under_test();
        assert_eq!(
            definition.change_request_url("bitbucket.org", "w/repo", 5, None),
            "https://bitbucket.org/w/repo/pull-requests/5"
        );
        assert_eq!(
            definition.change_request_url(
                "bitbucket.org",
                "w/repo",
                5,
                Some("https://bitbucket.org/w/repo"),
            ),
            "https://bitbucket.org/w/repo/pull-requests/5"
        );
    }

    // TS: "reads the repository from a source view on Bitbucket hosts only"
    #[test]
    fn reads_repository_from_source_views_on_bitbucket_hosts_only() {
        let definition = definition_under_test();
        assert_eq!(
            definition
                .repository_url_from_page("https://bitbucket.org/workspace/repo/src/main/")
                .as_deref(),
            Some("https://bitbucket.org/workspace/repo")
        );
        assert_eq!(
            definition.repository_url_from_page("https://bitbucket.org/workspace/repo"),
            None
        );
        assert_eq!(
            definition
                .repository_url_from_page("https://scm.example.test/workspace/repo/src/main/"),
            None
        );
    }

    // TS: "recognises bitbucket.org and hosts with a bitbucket label" + SSH hosts
    #[test]
    fn recognises_bitbucket_remotes() {
        let definition = definition_under_test();
        let cloud = definition
            .recognize_remote("bitbucket.org", "bitbucket.org")
            .expect("cloud");
        assert_eq!(cloud.kind, "bitbucket");
        assert_eq!(cloud.name, "Bitbucket");
        assert_eq!(cloud.base_url, "https://bitbucket.org");
        let self_hosted = definition
            .recognize_remote("bitbucket.example.com", "bitbucket.example.com")
            .expect("self-hosted");
        assert_eq!(self_hosted.name, "Bitbucket Self-Hosted");
        assert_eq!(
            definition.recognize_remote("notbitbucket.example.com", "notbitbucket.example.com"),
            None
        );
        for hostname in ["ssh.bitbucket.org", "altssh.bitbucket.org"] {
            let recognized = definition
                .recognize_remote(hostname, hostname)
                .expect("ssh cloud");
            assert_eq!(recognized.name, "Bitbucket");
            assert_eq!(recognized.base_url, "https://bitbucket.org");
        }
    }

    // TS: "names %s on bitbucket.org, where its pull requests live"
    #[test]
    fn names_cloud_remotes_on_bitbucket_org() {
        let definition = definition_under_test();
        let link = definition
            .parse_change_request_url("https://bitbucket.org/workspace/repo/pull-requests/5")
            .expect("link");
        for remote_key in [
            "bitbucket.org/Workspace/Repo.git",
            "ssh.bitbucket.org/Workspace/Repo.git",
            "altssh.bitbucket.org/Workspace/Repo.git",
        ] {
            let key = remote_key.to_lowercase();
            let canonical = repository_key_from_remote(&key)
                .unwrap_or_else(|| key.strip_suffix(".git").map(str::to_string).unwrap_or(key));
            assert_eq!(canonical, "bitbucket.org/workspace/repo", "{remote_key}");
            assert!(definition.is_change_request_in_repository(&canonical, &link));
        }
    }

    // TS: "matches pull requests for a key saved under %s" (ssh/altssh)
    #[test]
    fn matches_pull_requests_for_saved_ssh_keys() {
        let definition = definition_under_test();
        let link = definition
            .parse_change_request_url("https://bitbucket.org/workspace/repo/pull-requests/5")
            .expect("link");
        for host in ["ssh.bitbucket.org", "altssh.bitbucket.org"] {
            let saved_key = format!("{host}/workspace/repo");
            assert_eq!(
                canonical_repository_key(&saved_key).as_deref(),
                Some("bitbucket.org/workspace/repo")
            );
            assert!(definition.is_change_request_in_repository(&saved_key, &link));
            assert!(definition.can_read_change_request_on_host(&saved_key, &link));
        }
    }

    // TS: "leaves self-hosted keys alone"
    #[test]
    fn leaves_self_hosted_keys_alone() {
        assert_eq!(
            canonical_repository_key("bitbucket.example.com/team/repo"),
            None
        );
        assert_eq!(
            with_canonical_key("bitbucket.example.com/team/repo"),
            "bitbucket.example.com/team/repo"
        );
    }

    #[test]
    fn checkout_command_requires_safe_arguments() {
        let definition = definition_under_test();
        assert_eq!(
            definition
                .checkout_command(5, "feat/page", Some("workspace/repo"))
                .as_deref(),
            Some(
                "git clone --single-branch --branch feat/page https://bitbucket.org/workspace/repo.git t3code-pr-5"
            )
        );
        assert_eq!(definition.checkout_command(5, "feat/page", None), None);
        assert_eq!(
            definition.checkout_command(5, "bad;rm -rf", Some("workspace/repo")),
            None
        );
        assert_eq!(
            definition.checkout_command(5, "feat/page", Some("not-a-repo")),
            None
        );
    }

    #[test]
    fn settings_and_definition_identity() {
        let annotations = settings_annotations();
        assert_eq!(annotations.len(), 3);
        assert_eq!(annotations[0].0, "accessToken");
        assert_eq!(annotations[1].0, "email");
        assert_eq!(annotations[2].0, "apiToken");
        assert_eq!(SETTINGS_ORDER, ["accessToken", "email", "apiToken"]);
        let definition = definition();
        assert_eq!(definition.kind, "bitbucket");
        assert_eq!(definition.label, "Bitbucket");
        assert_eq!(definition.public_host, "bitbucket.org");
        assert_eq!(definition.default_clone_transport, "ssh");
        let actions = Definition::new().change_request_actions();
        assert!(actions.contains("merge") && actions.contains("close"));
        assert_eq!(actions.len(), 2);
        assert!(is_bitbucket_host("bitbucket.org"));
        assert!(is_bitbucket_host("code.bitbucket.example.test"));
        assert!(!is_bitbucket_host("notbitbucket.example.com"));
    }
}
