//! The source control definitions, for tests: the hosts and commands that the cases name.

use ortres_shared::git_remote::canonical_repository_path;
use ortres_shared::url::parse_url;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use regex::Regex;

use super::inputs::{ChangeRequestCreateCommand, ParsedChangeRequest, SourceControlDefinitions};

/// A host's kind, and what stands between the repository and the number in its URLs.
const HOSTS: [(&str, &str); 3] = [
    ("gitlab", "/-/merge_requests/"),
    ("forgejo", "/pulls/"),
    ("github", "/pull/"),
];

/// JavaScript's `\s`.
const JS_SPACE: &str = r"[\s\u{FEFF}--\u{85}]";

pub(crate) const CLOSE_COMMANDS: [&str; 4] = [
    r"\bgh\s+(?:pr\s+(?:merge|close)|stack\s+merge)\b",
    r"\bglab\s+mr\s+(?:merge|accept|close)\b",
    r"\bcafe\s+(?:pr|stack)\s+(?:merge|close)\b",
    r"\baz\s+repos\s+pr\s+update\b.*--status\s+(?:completed|abandoned)\b",
];

pub(crate) struct TestHosts;

fn parse(url: &str) -> Option<ParsedChangeRequest> {
    let url = parse_url(url, None)?;
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let (kind, repository, number) = HOSTS.iter().find_map(|(kind, route)| {
        let (repository, rest) = url.path().split_once(route)?;
        let number = rest.split('/').next()?.parse::<u64>().ok()?;
        Some((*kind, repository.trim_start_matches('/'), number))
    })?;
    let host = url.host_str()?.to_lowercase();
    let port = url.port().filter(|_| kind == "forgejo");
    Some(ParsedChangeRequest {
        kind: kind.to_owned(),
        link: ChangeRequestLink {
            authority: port.map(|port| format!("{host}:{port}")),
            host,
            repository: canonical_repository_path(repository),
            number,
        },
        repository_url: format!("{}/{repository}", url.origin().ascii_serialization()),
    })
}

impl ChangeRequestHosts for TestHosts {
    fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        Some(parse(url)?.link)
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_lowercase()
    }

    fn has_repository_key(&self, key: &str) -> bool {
        key.starts_with("github.com/") || key.starts_with("gitlab.com/")
    }
}

impl SourceControlDefinitions for TestHosts {
    fn change_request_create_commands(&self) -> Vec<ChangeRequestCreateCommand> {
        [("gitlab", "glab", "mr"), ("github", "gh", "pr")]
            .map(|(kind, cli, noun)| ChangeRequestCreateCommand {
                kind: kind.to_owned(),
                pattern: format!(
                    r"(?-u:\b){cli}{JS_SPACE}+{noun}{JS_SPACE}+(?:create|new)(?-u:\b)"
                ),
            })
            .to_vec()
    }

    fn is_change_request_close_command(&self, command: &str) -> bool {
        CLOSE_COMMANDS
            .iter()
            .any(|close| Regex::new(close).unwrap().is_match(command))
    }

    fn parse_change_request(&self, url: &str) -> Option<ParsedChangeRequest> {
        parse(url)
    }

    fn change_request_url(&self, sibling: &ParsedChangeRequest, number: u64) -> Option<String> {
        let (_, route) = HOSTS.iter().find(|(kind, _)| *kind == sibling.kind)?;
        Some(format!("{}{route}{number}", sibling.repository_url))
    }
}
