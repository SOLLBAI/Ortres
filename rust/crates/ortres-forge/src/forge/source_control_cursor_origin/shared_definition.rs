#![allow(dead_code)]

//! Port of `packages/source-control-cursor-origin/src/shared/definition.ts` (82 lines).
//!
//! Declarations: `CURSOR_ORIGIN_GIT_HOST`, `CURSOR_ORIGIN_WEB_BASE_URL`,
//! `CHECKOUT_COMMAND`, `CHANGE_REQUEST_PATH`, `KIND`, `parseChangeRequestUrl`,
//! `definition`. Depends on the core `definition` (#2000/#2129/#2130) and
//! `icon` (#2001) ports; `projectChangeRequestHost` is reimplemented locally.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::forge::source_control_core::shared_definition::http_url::command_pattern;

/// Origin's git host; its browser pages live under `cursor.com/codebase` instead.
pub const CURSOR_ORIGIN_GIT_HOST: &str = "origin.cursor.com";
pub const CURSOR_ORIGIN_WEB_BASE_URL: &str = "https://cursor.com/codebase";

pub const CHECKOUT_COMMAND: &str = r"^origin\s+pr\s+checkout\s+(.+)$";
pub const CHANGE_REQUEST_PATH: &str = r"^/codebase/([^/]+/[^/]+)/pull/(\d+)(?:/|$)";

/// `KIND`.
pub const KIND: &str = "cursor-origin";

/// `ParsedChangeRequestUrl`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParsedChangeRequestUrl {
    pub host: String,
    pub repository: String,
    pub number: u64,
    #[serde(rename = "repositoryUrl")]
    pub repository_url: String,
}

/** A cursor.com page names a repository on Origin's git host, which is what projects key under. */
pub fn parse_change_request_url(url: &str) -> Option<ParsedChangeRequestUrl> {
    let (protocol, rest) = url.split_once("://")?;
    if !protocol.eq_ignore_ascii_case("https") && !protocol.eq_ignore_ascii_case("http") {
        return None;
    }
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
        .to_lowercase();
    if hostname != "cursor.com" && hostname != "www.cursor.com" {
        return None;
    }
    let after_authority = &rest[authority_end..];
    let path_end = after_authority
        .find(['?', '#'])
        .unwrap_or(after_authority.len());
    let path = &after_authority[..path_end];
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || segments[0] != "codebase" || segments[3] != "pull" {
        return None;
    }
    let repository = format!("{}/{}", segments[1], segments[2]);
    let number: u64 = segments.get(4)?.parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    Some(ParsedChangeRequestUrl {
        host: CURSOR_ORIGIN_GIT_HOST.to_string(),
        repository: repository.to_lowercase(),
        repository_url: format!("{CURSOR_ORIGIN_WEB_BASE_URL}/{repository}"),
        number,
    })
}

/// `definition` static fields.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CursorOriginDefinition {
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
}

pub fn definition() -> CursorOriginDefinition {
    CursorOriginDefinition {
        kind: KIND.to_string(),
        label: "Cursor Origin".to_string(),
        picker_label: "Cursor Origin".to_string(),
        search_keywords: vec!["cursor".to_string(), "origin".to_string()],
        repository_path_hint: "owner/repo".to_string(),
        public_host: CURSOR_ORIGIN_GIT_HOST.to_string(),
        publish_description: CURSOR_ORIGIN_GIT_HOST.to_string(),
        default_clone_transport: "https".to_string(),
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
        CURSOR_ORIGIN_GIT_HOST
    }

    pub fn new_repository_owner(&self, account: &str) -> String {
        account.to_string()
    }

    pub fn change_request_url(&self, repository: &str, number: u64) -> String {
        format!("{CURSOR_ORIGIN_WEB_BASE_URL}/{repository}/pull/{number}")
    }

    pub fn parse_change_request_url(&self, url: &str) -> Option<ParsedChangeRequestUrl> {
        parse_change_request_url(url)
    }

    pub fn change_request_url_from_reference_autolink(&self) -> Option<String> {
        None
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        ["merge", "ready", "draft", "close", "reopen"]
            .into_iter()
            .collect()
    }

    pub fn checkout_command(&self, number: u64) -> String {
        format!("origin pr checkout {number}")
    }

    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        CHANGE_REQUEST_CLOSE_COMMAND
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(input))
    }

    pub fn author_profile_url(&self) -> Option<&'static str> {
        None
    }

    pub fn review_summary_required(&self) -> bool {
        false
    }

    pub fn checkout_command_argument(&self, input: &str) -> Option<String> {
        let mut words = input.split_whitespace();
        if words
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("origin"))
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
        parse_change_request_url(url).is_some()
    }

    pub fn checkout_change_request_host(&self, identity_key: &str) -> Option<String> {
        project_change_request_host(identity_key)
    }

    pub fn recognize_remote(&self, hostname: &str) -> Option<RecognizedRemote> {
        if hostname == CURSOR_ORIGIN_GIT_HOST {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: "Cursor Origin".to_string(),
                base_url: CURSOR_ORIGIN_WEB_BASE_URL.to_string(),
            })
        } else {
            None
        }
    }

    pub fn is_change_request_in_repository(
        &self,
        identity_key: &str,
        link: &ParsedChangeRequestUrl,
    ) -> bool {
        is_change_request_in_project_repository(identity_key, link)
    }

    pub fn can_read_change_request_on_host(
        &self,
        identity_key: &str,
        link: &ParsedChangeRequestUrl,
    ) -> bool {
        is_change_request_in_project_repository(identity_key, link)
    }
}

impl Default for Definition {
    fn default() -> Self {
        Self::new()
    }
}

/// `projectChangeRequestHost(identity, KIND)`: the identity's host part.
pub fn project_change_request_host(identity_key: &str) -> Option<String> {
    identity_key
        .split('/')
        .next()
        .filter(|host| !host.is_empty())
        .map(str::to_string)
}

fn is_change_request_in_project_repository(
    identity_key: &str,
    link: &ParsedChangeRequestUrl,
) -> bool {
    let Some(host) = project_change_request_host(identity_key) else {
        return false;
    };
    if !host.eq_ignore_ascii_case(&link.host) {
        return false;
    }
    let identity_repository = identity_key
        .split_once('/')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    identity_repository.eq_ignore_ascii_case(&link.repository)
}

/// `changeRequestCloseCommand`.
pub static CHANGE_REQUEST_CLOSE_COMMAND: LazyLock<Option<Regex>> =
    LazyLock::new(|| command_pattern(r"\borigin\s+pr\s+(?:merge|close)\b"));

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_cursor_com_pages_onto_the_git_host() {
        let link =
            parse_change_request_url("https://cursor.com/codebase/Acme/Web/pull/42").expect("link");
        assert_eq!(link.host, "origin.cursor.com");
        assert_eq!(link.repository, "acme/web");
        assert_eq!(link.number, 42);
        assert_eq!(link.repository_url, "https://cursor.com/codebase/Acme/Web");
        let www = parse_change_request_url("http://www.cursor.com/codebase/acme/web/pull/7/diff")
            .expect("link");
        assert_eq!(www.number, 7);
    }

    #[test]
    fn rejects_other_hosts_schemes_and_numbers() {
        assert_eq!(
            parse_change_request_url("https://origin.cursor.com/codebase/a/b/pull/1"),
            None
        );
        assert_eq!(
            parse_change_request_url("ftp://cursor.com/codebase/a/b/pull/1"),
            None
        );
        assert_eq!(
            parse_change_request_url("https://cursor.com/codebase/a/b/pull/0"),
            None
        );
        assert_eq!(
            parse_change_request_url("https://cursor.com/codebase/a/b/pull/abc"),
            None
        );
        assert_eq!(
            parse_change_request_url("https://cursor.com/acme/web/pull/1"),
            None
        );
        assert_eq!(
            parse_change_request_url("https://cursor.com/codebase/a/b/pull/9007199254740992"),
            None
        );
        assert_eq!(parse_change_request_url("not a url"), None);
    }

    #[test]
    fn builds_urls_and_checkout_commands() {
        let definition = Definition::new();
        assert_eq!(
            definition.change_request_url("acme/web", 42),
            "https://cursor.com/codebase/acme/web/pull/42"
        );
        assert_eq!(definition.checkout_command(42), "origin pr checkout 42");
        assert_eq!(
            definition
                .checkout_command_argument("origin pr checkout 42")
                .as_deref(),
            Some("42")
        );
        assert_eq!(definition.checkout_command_argument("origin pr list"), None);
        assert!(definition.is_change_request_close_command("origin pr merge 42"));
        assert!(definition.is_change_request_close_command("origin pr close 42"));
        assert!(!definition.is_change_request_close_command("origin pr checkout 42"));
        assert!(definition.is_change_request_reference("https://cursor.com/codebase/a/b/pull/3"));
        assert!(
            !definition.is_change_request_reference("https://example.test/codebase/a/b/pull/3")
        );
    }

    #[test]
    fn recognition_and_identity_fields() {
        let origin_definition = Definition::new();
        let recognized = origin_definition
            .recognize_remote("origin.cursor.com")
            .expect("recognized");
        assert_eq!(recognized.kind, "cursor-origin");
        assert_eq!(recognized.name, "Cursor Origin");
        assert_eq!(recognized.base_url, "https://cursor.com/codebase");
        assert_eq!(origin_definition.recognize_remote("cursor.com"), None);
        assert_eq!(origin_definition.publish_host(), "origin.cursor.com");
        assert_eq!(origin_definition.new_repository_owner("acme"), "acme");
        let actions = origin_definition.change_request_actions();
        assert_eq!(actions.len(), 5);
        assert!(actions.contains("merge") && actions.contains("reopen"));
        let fields = definition();
        assert_eq!(fields.kind, "cursor-origin");
        assert_eq!(fields.search_keywords, ["cursor", "origin"]);
        assert_eq!(fields.public_host, "origin.cursor.com");
        assert_eq!(fields.default_clone_transport, "https");
    }

    #[test]
    fn repository_matching_uses_the_git_host() {
        let definition = Definition::new();
        let link =
            parse_change_request_url("https://cursor.com/codebase/Acme/Web/pull/42").expect("link");
        assert!(definition.is_change_request_in_repository("origin.cursor.com/acme/web", &link));
        assert!(definition.can_read_change_request_on_host("origin.cursor.com/acme/web", &link));
        assert!(!definition.is_change_request_in_repository("origin.cursor.com/acme/other", &link));
        assert!(!definition.is_change_request_in_repository("cursor.com/acme/web", &link));
    }
}
