#![allow(dead_code)]

//! GitHub auth status parsing, ported from
//! `packages/source-control-github/src/server/gitHubAuthStatus.ts`.

use serde_json::Value;

/// `ENVIRONMENT_TOKEN_SOURCE` (the TypeScript regex, kept for reference).
pub const ENVIRONMENT_TOKEN_SOURCE: &str = r"^(?:GH|GITHUB)_(?:ENTERPRISE_)?TOKEN$";

fn js_trim(value: &str) -> &str {
    value.trim()
}

/// `GitHubAuthStatusAccountSchema`.
pub fn github_auth_status_account_schema(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("state").is_none_or(|value| !value.is_string())
        || object.get("active").is_none_or(|value| !value.is_boolean())
        || object.get("host").is_none_or(|value| !value.is_string())
        || object.get("login").is_none_or(|value| !value.is_string())
    {
        return false;
    }
    for key in ["error", "tokenSource"] {
        if let Some(value) = object.get(key)
            && !value.is_string()
        {
            return false;
        }
    }
    true
}

/// `GitHubAuthStatusSchema`.
pub fn github_auth_status_schema(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object
            .get("hosts")
            .and_then(Value::as_object)
            .is_some_and(|hosts| {
                hosts.values().all(|accounts| {
                    accounts.as_array().is_some_and(|accounts| {
                        accounts.iter().all(github_auth_status_account_schema)
                    })
                })
            })
    })
}

/// `decodeGitHubAuthStatusJson`.
pub fn decode_github_auth_status_json(text: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    github_auth_status_schema(&value).then_some(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubAuthStatusAccount {
    pub host: String,
    pub account: String,
    pub authenticated: bool,
    pub active: bool,
    pub error: Option<String>,
    pub environment_variable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubAuthStatus {
    pub parsed: bool,
    pub accounts: Vec<GitHubAuthStatusAccount>,
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn is_environment_token_source(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("GITHUB_")
        .or_else(|| value.strip_prefix("GH_"))
    else {
        return false;
    };
    rest == "TOKEN" || rest == "ENTERPRISE_TOKEN"
}

/// `parseGitHubAuthStatus`.
pub fn parse_github_auth_status(text: &str) -> GitHubAuthStatus {
    let Some(status) = decode_github_auth_status_json(text) else {
        return GitHubAuthStatus {
            parsed: false,
            accounts: Vec::new(),
        };
    };
    let Some(hosts) = status.get("hosts").and_then(Value::as_object) else {
        return GitHubAuthStatus {
            parsed: true,
            accounts: Vec::new(),
        };
    };
    let mut accounts = Vec::new();
    for raw_accounts in hosts.values() {
        let Some(raw_accounts) = raw_accounts.as_array() else {
            continue;
        };
        for raw_account in raw_accounts {
            let Some(account) = raw_account.as_object() else {
                continue;
            };
            let Some(host) = account
                .get("host")
                .and_then(Value::as_str)
                .and_then(non_empty_string)
            else {
                continue;
            };
            let Some(login) = account
                .get("login")
                .and_then(Value::as_str)
                .and_then(non_empty_string)
            else {
                continue;
            };
            let error = account
                .get("error")
                .and_then(Value::as_str)
                .and_then(non_empty_string);
            let token_source = account.get("tokenSource").and_then(Value::as_str);
            let environment_variable = token_source
                .filter(|source| is_environment_token_source(source))
                .map(str::to_string);
            accounts.push(GitHubAuthStatusAccount {
                host: host.to_lowercase(),
                account: login,
                authenticated: account.get("state").and_then(Value::as_str) == Some("success"),
                active: account
                    .get("active")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                error,
                environment_variable,
            });
        }
    }
    GitHubAuthStatus {
        parsed: true,
        accounts,
    }
}

/// `findAuthenticatedGitHubAccount`.
pub fn find_authenticated_github_account(
    accounts: &[GitHubAuthStatusAccount],
) -> Option<&GitHubAuthStatusAccount> {
    accounts
        .iter()
        .find(|account| account.authenticated && account.active)
        .or_else(|| accounts.iter().find(|account| account.authenticated))
}

/// `effectiveGitHubAccount`.
pub fn effective_github_account<'a>(
    host: &str,
    accounts: &'a [GitHubAuthStatusAccount],
    settings: &Value,
) -> Option<&'a GitHubAuthStatusAccount> {
    let choice = settings
        .get("hosts")
        .and_then(Value::as_object)
        .and_then(|hosts| hosts.get(host))
        .and_then(Value::as_object);
    if choice
        .and_then(|choice| choice.get("enabled"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return None;
    }
    let usable: Vec<&GitHubAuthStatusAccount> = accounts
        .iter()
        .filter(|account| account.host == host && account.authenticated)
        .collect();
    if let Some(account) = usable
        .iter()
        .copied()
        .find(|account| account.environment_variable.is_some())
    {
        return Some(account);
    }
    if let Some(chosen_account) = choice
        .and_then(|choice| choice.get("account"))
        .and_then(Value::as_str)
        && let Some(account) = usable
            .iter()
            .copied()
            .find(|account| account.account == chosen_account)
    {
        return Some(account);
    }
    usable
        .iter()
        .copied()
        .find(|account| account.active)
        .or_else(|| usable.first().copied())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn decodes_the_schema_and_rejects_invalid_json_or_fields() {
        assert!(!github_auth_status_schema(&json!({})));
        assert!(!github_auth_status_schema(&json!({"hosts": []})));
        assert!(!github_auth_status_account_schema(&json!({
            "state": "success", "active": true, "host": "github.com", "login": "ada", "error": null,
        })));
        assert!(github_auth_status_account_schema(&json!({
            "state": "success", "active": true, "host": "github.com", "login": "ada", "tokenSource": "GH_TOKEN",
        })));
        assert_eq!(decode_github_auth_status_json("not json"), None);
        assert_eq!(
            decode_github_auth_status_json(r#"{"hosts":{}}"#),
            Some(json!({"hosts": {}}))
        );
    }

    #[test]
    fn parses_status_accounts_and_environment_token_sources() {
        let status = parse_github_auth_status(
            r#"{
                "hosts": {
                    "github.com": [
                        {"state": "success", "active": false, "host": " GitHub.COM ", "login": " ada ", "error": " ", "tokenSource": "GH_TOKEN"},
                        {"state": "failure", "active": true, "host": "github.com", "login": "bob", "error": " Authentication failed ", "tokenSource": "GITHUB_ENTERPRISE_TOKEN"},
                        {"state": "success", "active": true, "host": " ", "login": "skip"},
                        {"state": "success", "active": true, "host": "github.com", "login": " ", "tokenSource": "OTHER"}
                    ]
                }
            }"#,
        );
        assert!(status.parsed);
        assert_eq!(
            status.accounts,
            vec![
                GitHubAuthStatusAccount {
                    host: "github.com".to_string(),
                    account: "ada".to_string(),
                    authenticated: true,
                    active: false,
                    error: None,
                    environment_variable: Some("GH_TOKEN".to_string()),
                },
                GitHubAuthStatusAccount {
                    host: "github.com".to_string(),
                    account: "bob".to_string(),
                    authenticated: false,
                    active: true,
                    error: Some("Authentication failed".to_string()),
                    environment_variable: Some("GITHUB_ENTERPRISE_TOKEN".to_string()),
                },
            ]
        );
        let invalid = parse_github_auth_status("{}");
        assert_eq!(
            invalid,
            GitHubAuthStatus {
                parsed: false,
                accounts: Vec::new(),
            }
        );
    }

    #[test]
    fn finds_an_active_authenticated_account_or_falls_back_to_any_authenticated() {
        let accounts = vec![
            GitHubAuthStatusAccount {
                host: "github.com".to_string(),
                account: "inactive".to_string(),
                authenticated: true,
                active: false,
                error: None,
                environment_variable: None,
            },
            GitHubAuthStatusAccount {
                host: "github.com".to_string(),
                account: "active".to_string(),
                authenticated: true,
                active: true,
                error: None,
                environment_variable: None,
            },
        ];
        assert_eq!(
            find_authenticated_github_account(&accounts).map(|account| account.account.as_str()),
            Some("active")
        );
        let only_inactive = &accounts[..1];
        assert_eq!(
            find_authenticated_github_account(only_inactive)
                .map(|account| account.account.as_str()),
            Some("inactive")
        );
        let none = vec![GitHubAuthStatusAccount {
            host: "github.com".to_string(),
            account: "failed".to_string(),
            authenticated: false,
            active: true,
            error: None,
            environment_variable: None,
        }];
        assert_eq!(find_authenticated_github_account(&none), None);
    }

    #[test]
    fn picks_the_effective_account_by_env_token_choice_or_active_fallback() {
        let accounts = vec![
            GitHubAuthStatusAccount {
                host: "github.com".to_string(),
                account: "chosen".to_string(),
                authenticated: true,
                active: false,
                error: None,
                environment_variable: None,
            },
            GitHubAuthStatusAccount {
                host: "github.com".to_string(),
                account: "env".to_string(),
                authenticated: true,
                active: false,
                error: None,
                environment_variable: Some("GITHUB_TOKEN".to_string()),
            },
            GitHubAuthStatusAccount {
                host: "other".to_string(),
                account: "other".to_string(),
                authenticated: true,
                active: true,
                error: None,
                environment_variable: None,
            },
        ];
        let disabled = json!({"hosts": {"github.com": {"enabled": false, "account": "chosen"}}});
        assert_eq!(
            effective_github_account("github.com", &accounts, &disabled),
            None
        );
        let chosen = json!({"hosts": {"github.com": {"account": "chosen"}}});
        assert_eq!(
            effective_github_account("github.com", &accounts[..1], &chosen)
                .map(|account| account.account.as_str()),
            Some("chosen")
        );
        let fallback = json!({"hosts": {}});
        assert_eq!(
            effective_github_account("github.com", &accounts, &fallback)
                .map(|account| account.account.as_str()),
            Some("env")
        );
        assert_eq!(
            effective_github_account("github.com", &accounts[..1], &fallback)
                .map(|account| account.account.as_str()),
            Some("chosen")
        );
        assert_eq!(
            effective_github_account("github.com", &accounts[2..], &fallback),
            None
        );
    }

    #[test]
    fn extracts_only_wholly_matching_environment_token_sources() {
        for source in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ] {
            let status = parse_github_auth_status(
                &json!({"hosts": {"h": [{
                    "state": "success", "active": true, "host": "h", "login": "l", "tokenSource": source,
                }]}})
                .to_string(),
            );
            assert_eq!(
                status.accounts[0].environment_variable.as_deref(),
                Some(source)
            );
        }
        for source in ["", "GH_OTHER_TOKEN", "github_token", " GH_TOKEN "] {
            let status = parse_github_auth_status(
                &json!({"hosts": {"h": [{
                    "state": "success", "active": true, "host": "h", "login": "l", "tokenSource": source,
                }]}})
                .to_string(),
            );
            assert_eq!(status.accounts[0].environment_variable, None);
        }
    }
}
