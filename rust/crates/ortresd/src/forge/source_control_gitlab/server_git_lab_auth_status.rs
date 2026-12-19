#![allow(dead_code, clippy::unwrap_used)]

//! Ported from `packages/source-control-gitlab/src/server/gitLabAuthStatus.ts`.

use regex::Regex;
use std::sync::OnceLock;

pub const HOST_LINE_PATTERN: &str =
    r"^(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?|\[[a-f0-9:.]+\])(?::\d+)?$";
pub const LOGGED_IN_PATTERN: &str = r"Logged in to .+? as\s+([^\s(]+)";

fn host_line_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("(?iu){}", HOST_LINE_PATTERN)).unwrap())
}

fn logged_in_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!("(?iu){}", LOGGED_IN_PATTERN)).unwrap())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabAuthStatusHost {
    pub host: String,
    pub account: Option<String>,
}

pub fn parse_git_lab_auth_status_hosts(text: &str) -> Vec<GitLabAuthStatusHost> {
    let mut hosts: Vec<GitLabAuthStatusHost> = Vec::new();
    let mut current_host: Option<String> = None;
    let mut current_lines: Vec<String> = Vec::new();

    let flush = |current_host: &mut Option<String>,
                 current_lines: &mut Vec<String>,
                 hosts: &mut Vec<GitLabAuthStatusHost>| {
        if let Some(host) = current_host.take() {
            let joined = current_lines.join("\n");
            let account = logged_in_regex()
                .captures(&joined)
                .and_then(|caps| caps.get(1))
                .map(|m| m.as_str().trim().to_string())
                .filter(|s| !s.is_empty());
            hosts.push(GitLabAuthStatusHost { host, account });
            current_lines.clear();
        }
    };

    for raw_line in text.split('\n') {
        // Handle \r?\n split: rawLine may end with \r if original had \r\n
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        let is_host_line =
            raw_line.len() == raw_line.trim_start().len() && host_line_regex().is_match(line);

        if is_host_line {
            flush(&mut current_host, &mut current_lines, &mut hosts);
            current_host = Some(line.to_lowercase());
            continue;
        }

        if current_host.is_some() {
            current_lines.push(line.to_string());
        }
    }

    flush(&mut current_host, &mut current_lines, &mut hosts);
    hosts
}

pub fn find_authenticated_git_lab_host(
    hosts: &[GitLabAuthStatusHost],
) -> Option<GitLabAuthStatusHost> {
    hosts.iter().find(|host| host.account.is_some()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn host_line_pattern_matches() {
        assert!(host_line_regex().is_match("gitlab.com"));
        assert!(host_line_regex().is_match("gitlab.example.com:443"));
        assert!(host_line_regex().is_match("[2001:db8::1]"));
        assert!(host_line_regex().is_match("[2001:db8::1]:8080"));
        assert!(!host_line_regex().is_match("  gitlab.com"));
        assert!(!host_line_regex().is_match(""));
    }

    #[test]
    fn logged_in_pattern_extracts_account() {
        let text = "Logged in to gitlab.com as alice (token)";
        let caps = logged_in_regex().captures(text).unwrap();
        assert_eq!(caps.get(1).unwrap().as_str(), "alice");

        let text2 = "LOGGED IN TO gitlab.com AS BOB";
        let caps2 = logged_in_regex().captures(text2).unwrap();
        assert_eq!(caps2.get(1).unwrap().as_str(), "BOB");

        let text3 = "Logged in to https://gitlab.com as carol@example.com";
        let caps3 = logged_in_regex().captures(text3).unwrap();
        assert_eq!(caps3.get(1).unwrap().as_str(), "carol@example.com");
    }

    #[test]
    fn parses_hosts_with_accounts() {
        let text = r#"gitlab.com
  Logged in to gitlab.com as alice

example.org:8080
  Some other info
  Logged in to example.org as bob@example.com (oauth)

[2001:db8::1]
  Logged in to [2001:db8::1] as charlie
"#;
        let hosts = parse_git_lab_auth_status_hosts(text);
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].host, "gitlab.com");
        assert_eq!(hosts[0].account, Some("alice".to_string()));
        assert_eq!(hosts[1].host, "example.org:8080");
        assert_eq!(hosts[1].account, Some("bob@example.com".to_string()));
        assert_eq!(hosts[2].host, "[2001:db8::1]");
        assert_eq!(hosts[2].account, Some("charlie".to_string()));
    }

    #[test]
    fn parses_host_without_account_as_null() {
        let text = r#"gitlab.com
  Not logged in
"#;
        let hosts = parse_git_lab_auth_status_hosts(text);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host, "gitlab.com");
        assert_eq!(hosts[0].account, None);
    }

    #[test]
    fn ignores_lines_before_first_host_and_empty_lines() {
        let text = r#"
Some header

gitlab.com
  Logged in to gitlab.com as alice

"#;
        let hosts = parse_git_lab_auth_status_hosts(text);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host, "gitlab.com");
    }

    #[test]
    fn trims_account_and_lowercases_host() {
        let text = r#"GitLab.COM
  Logged in to GitLab.COM as   alice  
"#;
        let hosts = parse_git_lab_auth_status_hosts(text);
        assert_eq!(hosts[0].host, "gitlab.com");
        assert_eq!(hosts[0].account, Some("alice".to_string()));
    }

    #[test]
    fn handles_crlf_and_leading_spaces_for_host_detection() {
        let text = "gitlab.com\r\n  Logged in to gitlab.com as alice\r\n\r\n  example.com\r\n    Logged in\r\n";
        // Second host line has leading spaces, so not considered host line
        let hosts = parse_git_lab_auth_status_hosts(text);
        // Only first host should be detected because second has leading spaces
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].host, "gitlab.com");
    }

    #[test]
    fn find_authenticated_host_returns_first_with_account() {
        let hosts = vec![
            GitLabAuthStatusHost {
                host: "a.com".to_string(),
                account: None,
            },
            GitLabAuthStatusHost {
                host: "b.com".to_string(),
                account: Some("bob".to_string()),
            },
            GitLabAuthStatusHost {
                host: "c.com".to_string(),
                account: Some("carol".to_string()),
            },
        ];
        let found = find_authenticated_git_lab_host(&hosts).unwrap();
        assert_eq!(found.host, "b.com");
        assert_eq!(found.account, Some("bob".to_string()));
    }

    #[test]
    fn find_authenticated_host_returns_none_when_no_account() {
        let hosts = vec![GitLabAuthStatusHost {
            host: "a.com".to_string(),
            account: None,
        }];
        assert!(find_authenticated_git_lab_host(&hosts).is_none());
        let empty: Vec<GitLabAuthStatusHost> = vec![];
        assert!(find_authenticated_git_lab_host(&empty).is_none());
    }
}
