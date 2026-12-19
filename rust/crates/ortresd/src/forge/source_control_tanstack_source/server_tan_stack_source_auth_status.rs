#![allow(dead_code)]

//! Port of
//! `packages/source-control-tanstack-source/src/server/tanStackSourceAuthStatus.ts`.

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TanStackSourceAuthAccount {
    pub host: String,
    pub account: String,
    pub authenticated: bool,
    pub active: bool,
    pub error: Option<String>,
    /// Set when the login is `SRC_TOKEN`, which `src` puts before every saved login.
    pub environment_variable: Option<String>,
}

pub const HOST_LINE: &str = r"^([a-z0-9][a-z0-9.-]*(?::\d+)?)$";
pub const ACCOUNT_LINE: &str = r"^\s*(?:✓|X)\s+(Logged in|Failed to log in) to (\S+) (?:account (\S+)(?: \(([A-Z][A-Z0-9_]*)\))?|using token \(([A-Z][A-Z0-9_]*)\))";
pub const ACTIVE_LINE: &str = r"^\s*-\s+Active account:\s+(true|false)\s*$";
pub const DETAIL_LINE: &str = r"^\s*-\s+(.+)$";
pub const SAFE_DETAIL: &str = r"^(?!Token:|Git operations protocol:)";

static HOST_LINE_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| {
    RegexBuilder::new(HOST_LINE)
        .case_insensitive(true)
        .build()
        .ok()
});
static ACCOUNT_LINE_REGEX: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(ACCOUNT_LINE).ok());
static ACTIVE_LINE_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(ACTIVE_LINE).ok());
static DETAIL_LINE_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(DETAIL_LINE).ok());

fn is_safe_detail(detail: &str) -> bool {
    // Equivalent to `SAFE_DETAIL.test(detail)`; Rust's regex has no lookahead.
    !detail.starts_with("Token:") && !detail.starts_with("Git operations protocol:")
}

/// `src auth status` speaks `gh auth status`'s text (it has no `--json`): a host line, then per
/// login a `✓`/`X` line and indented `- key: value` lines, the last of a failed one its reason.
pub fn parse_tan_stack_source_auth_status(text: &str) -> Vec<TanStackSourceAuthAccount> {
    let mut accounts: Vec<TanStackSourceAuthAccount> = Vec::new();
    let mut current_index: Option<usize> = None;
    for line in text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
    {
        if HOST_LINE_REGEX
            .as_ref()
            .is_some_and(|regex| regex.is_match(line.trim()))
            && !line.starts_with(' ')
        {
            current_index = None;
            continue;
        }
        let login = ACCOUNT_LINE_REGEX
            .as_ref()
            .and_then(|regex| regex.captures(line));
        if let Some(login) = login {
            let variable = login
                .get(4)
                .or_else(|| login.get(5))
                .map(|matched| matched.as_str().to_owned());
            let index = accounts.len();
            accounts.push(TanStackSourceAuthAccount {
                host: login
                    .get(2)
                    .map_or("", |matched| matched.as_str())
                    .to_lowercase(),
                // A refused SRC_TOKEN names no account; it is reported, but is no login to pick.
                account: login
                    .get(3)
                    .map_or("", |matched| matched.as_str())
                    .to_owned(),
                authenticated: login
                    .get(1)
                    .is_some_and(|matched| matched.as_str() == "Logged in"),
                active: false,
                error: None,
                environment_variable: variable,
            });
            current_index = Some(index);
            continue;
        }
        let Some(index) = current_index else {
            continue;
        };
        let active = ACTIVE_LINE_REGEX
            .as_ref()
            .and_then(|regex| regex.captures(line));
        if let Some(active) = active {
            accounts[index].active = active
                .get(1)
                .is_some_and(|matched| matched.as_str() == "true");
            continue;
        }
        let detail = DETAIL_LINE_REGEX
            .as_ref()
            .and_then(|regex| regex.captures(line))
            .and_then(|captures| captures.get(1))
            .map(|matched| matched.as_str().trim());
        if !accounts[index].authenticated
            && let Some(detail) = detail
            && is_safe_detail(detail)
        {
            accounts[index].error = Some(detail.to_owned());
        }
    }
    accounts
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn effective_account<'a>(
        accounts: &'a [TanStackSourceAuthAccount],
        choice: Option<&str>,
    ) -> Option<&'a TanStackSourceAuthAccount> {
        let usable: Vec<&TanStackSourceAuthAccount> = accounts
            .iter()
            .filter(|entry| entry.host == "source.tanstack.com" && entry.authenticated)
            .collect();
        usable
            .iter()
            .copied()
            .find(|entry| entry.environment_variable.is_some())
            .or_else(|| {
                choice
                    .and_then(|choice| usable.iter().copied().find(|entry| entry.account == choice))
            })
            .or_else(|| usable.iter().copied().find(|entry| entry.active))
            .or_else(|| usable.first().copied())
    }

    // Captured from src 0.6.2.
    const SIGNED_IN: &str = "source.tanstack.com
  ✓ Logged in to source.tanstack.com account alice (/home/alice/.config/src/hosts.json)
  - Active account: true
  - Git operations protocol: https
  - Token: tsp_****************************************
  ✓ Logged in to source.tanstack.com account bob (/home/alice/.config/src/hosts.json)
  - Active account: false
  - Git operations protocol: https
  - Token: tsp_****************************************
";

    const REFUSED_ENV_TOKEN: &str = "source.tanstack.com
  X Failed to log in to source.tanstack.com using token (SRC_TOKEN)
  - Active account: true
  - The token in SRC_TOKEN is invalid.

  ✓ Logged in to source.tanstack.com account alice (/home/alice/.config/src/hosts.json)
  - Active account: false
  - Git operations protocol: https
  - Token: tsp_****************************************
";

    #[test]
    fn reads_every_login_with_its_active_flag_and_never_a_token_line() {
        let accounts = parse_tan_stack_source_auth_status(SIGNED_IN);
        assert_eq!(
            accounts,
            vec![
                TanStackSourceAuthAccount {
                    host: "source.tanstack.com".to_owned(),
                    account: "alice".to_owned(),
                    authenticated: true,
                    active: true,
                    error: None,
                    environment_variable: None,
                },
                TanStackSourceAuthAccount {
                    host: "source.tanstack.com".to_owned(),
                    account: "bob".to_owned(),
                    authenticated: true,
                    active: false,
                    error: None,
                    environment_variable: None,
                },
            ]
        );
        assert_eq!(
            effective_account(&accounts, None).map(|entry| entry.account.as_str()),
            Some("alice")
        );
        assert_eq!(
            effective_account(&accounts, Some("bob")).map(|entry| entry.account.as_str()),
            Some("bob")
        );
        assert_eq!(
            effective_account(&accounts, Some("carol")).map(|entry| entry.account.as_str()),
            Some("alice")
        );
    }

    #[test]
    fn keeps_a_refused_src_tokens_reason_and_falls_back_to_the_saved_login() {
        let accounts = parse_tan_stack_source_auth_status(REFUSED_ENV_TOKEN);
        assert_eq!(
            accounts[0],
            TanStackSourceAuthAccount {
                host: "source.tanstack.com".to_owned(),
                account: String::new(),
                authenticated: false,
                active: true,
                error: Some("The token in SRC_TOKEN is invalid.".to_owned()),
                environment_variable: Some("SRC_TOKEN".to_owned()),
            }
        );
        assert_eq!(
            effective_account(&accounts, None).map(|entry| entry.account.as_str()),
            Some("alice")
        );
    }

    #[test]
    fn reads_no_login_from_a_signed_out_cli() {
        assert_eq!(
            parse_tan_stack_source_auth_status(
                "You are not logged into any TanStack Source hosts. To log in, run: src auth login\n",
            ),
            Vec::new()
        );
    }
}
