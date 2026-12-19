#![allow(dead_code)]

//! `packages/issue-tracker-linear/src/shared/issueUrl.ts`: parse a Linear issue URL into the
//! tracker fields the Linear module uses.

use serde_json::{Map, Value};

pub const LINEAR_KIND: &str = "linear";
pub const LINEAR_HOST: &str = "linear.app";

fn scope_of(key: &str) -> Option<&str> {
    let (scope, number) = key.split_once('-')?;
    let mut scope_bytes = scope.bytes();
    let first = scope_bytes.next()?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    if !scope_bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_') {
        return None;
    }
    let mut number_bytes = number.bytes();
    let first_number = number_bytes.next()?;
    if !(b'1'..=b'9').contains(&first_number) || !number_bytes.all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(scope)
}

/// `https://linear.app/<workspace>/issue/<TEAM>-<n>[/<slug>]`, keeping the workspace.
/// `url` is the URL string (the Rust equivalent of `URL`); returns `None` for any other URL.
pub fn parse_linear_issue_url(url: &str) -> Option<Value> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_and_port = match authority.rsplit_once('@') {
        Some((_, host_and_port)) => host_and_port,
        None => authority,
    };
    let host = match host_and_port.split_once(':') {
        Some((host, "443")) => host,
        Some(_) => return None,
        None => host_and_port,
    };
    if !host.eq_ignore_ascii_case(LINEAR_HOST) {
        return None;
    }
    let after_authority = &rest[authority_end..];
    let path_end = after_authority
        .find(['?', '#'])
        .unwrap_or(after_authority.len());
    let path = &after_authority[..path_end];
    let parts: Vec<&str> = path.split('/').collect();
    let workspace = *parts.get(1)?;
    let resource = parts.get(2).copied();
    let key = parts.get(3).copied()?;
    if workspace.is_empty() || resource != Some("issue") {
        return None;
    }
    let scope = scope_of(key)?;
    let mut parsed = Map::new();
    parsed.insert("host".to_owned(), Value::String(LINEAR_HOST.to_owned()));
    parsed.insert("workspace".to_owned(), Value::String(workspace.to_owned()));
    parsed.insert("scope".to_owned(), Value::String(scope.to_owned()));
    parsed.insert("key".to_owned(), Value::String(key.to_owned()));
    Some(Value::Object(parsed))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn exposes_the_linear_constants_and_parses_a_full_issue_url() {
        assert_eq!(LINEAR_KIND, "linear");
        assert_eq!(LINEAR_HOST, "linear.app");
        assert_eq!(
            parse_linear_issue_url("https://linear.app/acme/issue/ENG-123/fix-the-parser"),
            Some(json!({
                "host": "linear.app",
                "workspace": "acme",
                "scope": "ENG",
                "key": "ENG-123"
            }))
        );
        assert_eq!(
            parse_linear_issue_url("https://linear.app/acme/issue/ENG-1"),
            Some(json!({
                "host": "linear.app",
                "workspace": "acme",
                "scope": "ENG",
                "key": "ENG-1"
            }))
        );
        assert_eq!(
            parse_linear_issue_url("HTTPS://LINEAR.APP/acme/issue/OPS_ONLY_2-12?x=1#frag"),
            Some(json!({
                "host": "linear.app",
                "workspace": "acme",
                "scope": "OPS_ONLY_2",
                "key": "OPS_ONLY_2-12"
            }))
        );
    }

    #[test]
    fn accepts_the_default_port_and_user_info_but_rejects_other_hosts() {
        assert_eq!(
            parse_linear_issue_url("https://linear.app:443/acme/issue/ENG-7"),
            Some(json!({
                "host": "linear.app",
                "workspace": "acme",
                "scope": "ENG",
                "key": "ENG-7"
            }))
        );
        assert_eq!(
            parse_linear_issue_url("https://user@linear.app/acme/issue/ENG-7"),
            Some(json!({
                "host": "linear.app",
                "workspace": "acme",
                "scope": "ENG",
                "key": "ENG-7"
            }))
        );
        for url in [
            "http://linear.app/acme/issue/ENG-1",
            "https://linear.app:8443/acme/issue/ENG-1",
            "https://example.com/acme/issue/ENG-1",
            "https://linear.app.example.com/acme/issue/ENG-1",
            "linear.app/acme/issue/ENG-1",
        ] {
            assert_eq!(parse_linear_issue_url(url), None, "reject {url}");
        }
    }

    #[test]
    fn rejects_missing_workspace_resource_or_key() {
        for url in [
            "https://linear.app",
            "https://linear.app/",
            "https://linear.app//issue/ENG-1",
            "https://linear.app/acme",
            "https://linear.app/acme/issue",
            "https://linear.app/acme/issue/",
            "https://linear.app/acme/project/ENG-1",
        ] {
            assert_eq!(parse_linear_issue_url(url), None, "reject {url}");
        }
    }

    #[test]
    fn rejects_keys_that_are_not_an_uppercase_scope_and_positive_number() {
        for key in [
            "eng-1", "ENG-0", "ENG-01", "-1", "ENG-", "1ENG-1", "ENG-1-2", "ENG-1x", "ENG!.A-1",
            "ENG",
        ] {
            let url = format!("https://linear.app/acme/issue/{key}");
            assert_eq!(parse_linear_issue_url(&url), None, "reject {key}");
        }
    }
}
