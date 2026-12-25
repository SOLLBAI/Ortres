#![allow(dead_code)]
//! Vikunja issue URLs, ported from
//! `packages/issue-tracker-vikunja/src/shared/issueUrl.ts`. The small URL parser below
//! covers the http/https forms these helpers accept, following Node's `URL` behaviour
//! for scheme/host/port normalization.

/// `VIKUNJA_KIND`.
pub const VIKUNJA_KIND: &str = "vikunja";

pub const VIKUNJA_DEFAULT_HOST: &str = "vikunja.io";

struct ParsedUrl {
    origin: String,
    host: String,
    pathname: String,
    has_userinfo: bool,
}

fn parse_url(input: &str) -> Option<ParsedUrl> {
    // Node's URL parser removes ASCII tab/newline and trims leading/trailing C0 or space.
    let cleaned: String = input
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c <= ' ');
    let (scheme_raw, rest) = trimmed.split_once(':')?;
    if scheme_raw.is_empty()
        || !scheme_raw.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme_raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let scheme = scheme_raw.to_ascii_lowercase();
    let rest = rest.strip_prefix("//")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let after_authority = &rest[authority_end..];
    let pathname = if after_authority.starts_with('/') {
        after_authority
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .to_string()
    } else {
        "/".to_string()
    };
    let (userinfo, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, host_port)) => (Some(userinfo), host_port),
        None => (None, authority),
    };
    let has_userinfo = userinfo.is_some_and(|userinfo| {
        let (username, password) = match userinfo.split_once(':') {
            Some((username, password)) => (username, Some(password)),
            None => (userinfo, None),
        };
        !username.is_empty() || password.is_some_and(|password| !password.is_empty())
    });
    let (host, port) = split_host_port(host_port)?;
    if host.is_empty()
        || host
            .chars()
            .any(|c| c <= ' ' || matches!(c, '#' | '/' | '?' | '@' | '^' | '|'))
    {
        return None;
    }
    let is_default_port = matches!(
        (scheme.as_str(), port),
        ("http", Some(80)) | ("https", Some(443))
    );
    let host_serialized = match port {
        Some(port) if !is_default_port => format!("{host}:{port}"),
        _ => host,
    };
    Some(ParsedUrl {
        origin: format!("{scheme}://{host_serialized}"),
        host: host_serialized,
        pathname,
        has_userinfo,
    })
}

fn split_host_port(host_port: &str) -> Option<(String, Option<u32>)> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let host = format!("[{}]", host.to_ascii_lowercase());
        return match tail.strip_prefix(':') {
            Some(port) => Some((host, parse_port(port)?)),
            None if tail.is_empty() => Some((host, None)),
            _ => None,
        };
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) => match parse_port(port) {
            Some(parsed) => Some((host.to_ascii_lowercase(), parsed)),
            None if port.is_empty() => Some((host.to_ascii_lowercase(), None)),
            _ => None,
        },
        None => Some((host_port.to_ascii_lowercase(), None)),
    }
}

fn parse_port(port: &str) -> Option<Option<u32>> {
    if port.is_empty() {
        return Some(None);
    }
    if !port.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let value: u32 = port.parse().ok()?;
    if value > 65535 {
        return None;
    }
    Some(Some(value))
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

/**
 * Normalizes a self-hosted Vikunja instance URL (e.g. `https://vikunja.example.com`,
 * `https://vikunja.example.com/api/v1`, or `http://localhost:3456/`) into a clean origin + optional
 * base path without a trailing slash.
 */
pub fn normalize_vikunja_base_url(input: &str) -> Option<String> {
    let trimmed = js_trim(input);
    if trimmed.is_empty() {
        return None;
    }
    let parsed = parse_url(trimmed)?;
    if parsed.origin.starts_with("http://") || parsed.origin.starts_with("https://") {
        // scheme already restricted below by origin prefix check on the parsed scheme
    } else {
        return None;
    }
    if parsed.has_userinfo {
        return None;
    }
    let mut pathname = parsed.pathname.trim_end_matches('/').to_string();
    let lowered = pathname.to_ascii_lowercase();
    if lowered.ends_with("/api/v1") {
        pathname.truncate(pathname.len() - "/api/v1".len());
    }
    let pathname = pathname.trim_end_matches('/');
    Some(format!("{}{pathname}", parsed.origin.to_lowercase()))
}

/// `vikunjaHostFromBaseUrl`.
pub fn vikunja_host_from_base_url(base_url: &str) -> String {
    match parse_url(base_url) {
        Some(parsed) => parsed.host,
        None => VIKUNJA_DEFAULT_HOST.to_string(),
    }
}

/// `vikunjaTaskUrl`.
pub fn vikunja_task_url(base_url: &str, task_id: i64) -> String {
    let normalized = normalize_vikunja_base_url(base_url)
        .unwrap_or_else(|| base_url.trim_end_matches('/').to_string());
    format!("{normalized}/tasks/{task_id}")
}

/// The result of `parseVikunjaIssueUrl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVikunjaIssueUrl {
    pub host: String,
    pub workspace: String,
    pub scope: String,
    pub key: String,
}

/**
 * Parses a Vikunja task URL: `<baseUrl>/tasks/<id>`.
 * When `baseUrl` is supplied, the URL must match its origin and base path prefix so links to
 * unrelated hosts are never claimed as Vikunja issues.
 */
pub fn parse_vikunja_issue_url(url: &str, base_url: Option<&str>) -> Option<ParsedVikunjaIssueUrl> {
    let parsed = parse_url(url)?;
    if !(parsed.origin.starts_with("http://") || parsed.origin.starts_with("https://")) {
        return None;
    }
    let normalized_base = match base_url {
        Some(base) => Some(normalize_vikunja_base_url(base)?),
        None => None,
    };
    let mut relative_path = parsed.pathname.clone();
    let mut host = parsed.host.clone();
    let mut workspace = parsed.origin.to_lowercase();
    if let Some(normalized_base) = &normalized_base {
        let base = parse_url(normalized_base)?;
        if parsed.origin.to_lowercase() != base.origin.to_lowercase() {
            return None;
        }
        let base_path = base.pathname.trim_end_matches('/');
        if !base_path.is_empty() {
            if !parsed.pathname.starts_with(&format!("{base_path}/")) {
                return None;
            }
            relative_path = parsed.pathname[base_path.len()..].to_string();
        }
        host = base.host.clone();
        workspace = normalized_base.clone();
    }
    let after = relative_path.strip_prefix("/tasks/")?;
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || !digits.starts_with(|c: char| ('1'..='9').contains(&c)) {
        return None;
    }
    let rest = &after[digits.len()..];
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    Some(ParsedVikunjaIssueUrl {
        host,
        workspace,
        scope: String::new(),
        key: digits,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_api_suffix_and_trailing_slashes() {
        assert_eq!(
            normalize_vikunja_base_url(" https://Vikunja.Example.com/api/v1/ "),
            Some("https://vikunja.example.com".to_string())
        );
        assert_eq!(
            normalize_vikunja_base_url("http://localhost:3456/"),
            Some("http://localhost:3456".to_string())
        );
        assert_eq!(
            normalize_vikunja_base_url("https://h.example.com/api/v1/api/v1"),
            Some("https://h.example.com/api/v1".to_string())
        );
        assert_eq!(
            normalize_vikunja_base_url("https://h.example.com/API/V1"),
            Some("https://h.example.com".to_string())
        );
        assert_eq!(
            normalize_vikunja_base_url("https://h.example.com/sub/"),
            Some("https://h.example.com/sub".to_string())
        );
        assert_eq!(
            normalize_vikunja_base_url("https://h.example.com:443/x"),
            Some("https://h.example.com/x".to_string())
        );
    }

    #[test]
    fn normalize_rejects_non_http_empty_and_userinfo() {
        assert_eq!(normalize_vikunja_base_url(""), None);
        assert_eq!(normalize_vikunja_base_url("   "), None);
        assert_eq!(normalize_vikunja_base_url("not a url"), None);
        assert_eq!(normalize_vikunja_base_url("ftp://h.example.com"), None);
        assert_eq!(
            normalize_vikunja_base_url("https://user:pass@h.example.com"),
            None
        );
        assert_eq!(
            normalize_vikunja_base_url("https://user@h.example.com"),
            None
        );
        assert_eq!(
            normalize_vikunja_base_url("https://@h.example.com"),
            Some("https://h.example.com".to_string())
        );
    }

    #[test]
    fn host_from_base_url_falls_back_to_the_default_host() {
        assert_eq!(
            vikunja_host_from_base_url("https://EXAMPLE.com:8443/x"),
            "example.com:8443"
        );
        assert_eq!(
            vikunja_host_from_base_url("https://EXAMPLE.com:443/x"),
            "example.com"
        );
        assert_eq!(
            vikunja_host_from_base_url("not a url"),
            VIKUNJA_DEFAULT_HOST
        );
        assert_eq!(vikunja_host_from_base_url(""), VIKUNJA_DEFAULT_HOST);
    }

    #[test]
    fn task_url_uses_the_normalized_or_raw_base() {
        assert_eq!(
            vikunja_task_url("https://try.vikunja.io/", 42),
            "https://try.vikunja.io/tasks/42"
        );
        assert_eq!(
            vikunja_task_url("https://try.vikunja.io/api/v1", 42),
            "https://try.vikunja.io/tasks/42"
        );
        assert_eq!(vikunja_task_url("nope///", 7), "nope/tasks/7");
    }

    #[test]
    fn parse_matches_task_urls_without_a_base() {
        let parsed = parse_vikunja_issue_url("https://try.vikunja.io/tasks/42", None)
            .expect("task url parses");
        assert_eq!(parsed.host, "try.vikunja.io");
        assert_eq!(parsed.workspace, "https://try.vikunja.io");
        assert_eq!(parsed.scope, "");
        assert_eq!(parsed.key, "42");
        assert!(parse_vikunja_issue_url("https://try.vikunja.io/tasks/42/sub", None).is_some());
        assert_eq!(
            parse_vikunja_issue_url("https://try.vikunja.io/tasks/0", None),
            None
        );
        assert_eq!(
            parse_vikunja_issue_url("https://try.vikunja.io/tasks/12abc", None),
            None
        );
        assert_eq!(
            parse_vikunja_issue_url("ftp://try.vikunja.io/tasks/42", None),
            None
        );
    }

    #[test]
    fn parse_requires_the_base_origin_and_path_prefix() {
        let base = "https://h.example.com/sub/api/v1";
        let parsed = parse_vikunja_issue_url("https://h.example.com/sub/tasks/9", Some(base))
            .expect("prefixed task url parses");
        assert_eq!(parsed.host, "h.example.com");
        assert_eq!(parsed.workspace, "https://h.example.com/sub");
        assert_eq!(parsed.key, "9");
        assert_eq!(
            parse_vikunja_issue_url("https://other.example.com/sub/tasks/9", Some(base)),
            None
        );
        assert_eq!(
            parse_vikunja_issue_url("https://h.example.com/tasks/9", Some(base)),
            None
        );
        assert_eq!(
            parse_vikunja_issue_url("https://h.example.com/sub/tasks/9", Some("not a url")),
            None
        );
        let root_base = parse_vikunja_issue_url(
            "https://try.vikunja.io/tasks/42",
            Some("https://try.vikunja.io/api/v1"),
        )
        .expect("api-suffixed base parses");
        assert_eq!(root_base.key, "42");
        assert_eq!(root_base.workspace, "https://try.vikunja.io");
    }
}
