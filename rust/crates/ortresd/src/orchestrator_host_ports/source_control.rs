#![allow(dead_code)]

//! The source control hosts as the pull request reactors and settlement read them.

use ortres_orchestration::pull_request_sync_reactor::{
    ChangeRequestCreateCommand, ParsedChangeRequest, SourceControlDefinitions,
};
use ortres_orchestration::pull_request_watch_reactor::{ClosedChangeRequests, WatchSourceControl};
use ortres_store::thread_pull_requests::ChangeRequestLink;

use crate::forge::source_control_core::shared_definition::source_control_host_settings_schema::change_request_url_below;
use crate::forge::source_control_cursor_origin::shared_definition::CURSOR_ORIGIN_WEB_BASE_URL;
use crate::forge::source_control_github::shared_definition as github;
use crate::forge::source_control_gitlab::shared_definition as gitlab;
use crate::forge::source_control_tanstack_source::shared_definition as tanstack_source;
use crate::source_control::source_control_definitions as definitions;
use crate::source_control::thread_pull_requests::Hosts;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

impl SourceControlDefinitions for Hosts {
    fn change_request_create_commands(&self) -> Vec<ChangeRequestCreateCommand> {
        let hosts = self.0.definitions().iter();
        hosts
            .filter_map(|host| {
                let kind = &host.definition().kind;
                let command = match kind.as_str() {
                    "github" => &github::CHANGE_REQUEST_CREATE_COMMAND,
                    "gitlab" => &gitlab::CHANGE_REQUEST_CREATE_COMMAND,
                    "tanstack-source" => &tanstack_source::CHANGE_REQUEST_CREATE_COMMAND,
                    _ => return None,
                };
                Some(ChangeRequestCreateCommand {
                    kind: kind.clone(),
                    pattern: command.as_ref()?.as_str().to_owned(),
                })
            })
            .collect()
    }

    fn is_change_request_close_command(&self, command: &str) -> bool {
        definitions::is_change_request_close_command(&self.0, command)
    }

    fn parse_change_request(&self, url: &str) -> Option<ParsedChangeRequest> {
        let parsed = self.0.parse_change_request_url(url)?;
        Some(ParsedChangeRequest {
            kind: parsed.definition.definition().kind.clone(),
            link: ChangeRequestLink {
                host: parsed.link.host,
                repository: parsed.link.repository,
                number: parsed.link.number,
                authority: parsed.link.authority,
            },
            repository_url: parsed.link.repository_url,
        })
    }

    fn change_request_url(&self, sibling: &ParsedChangeRequest, number: u64) -> Option<String> {
        if !(1..=MAX_SAFE_INTEGER).contains(&number) {
            return None;
        }
        let route = match sibling.kind.as_str() {
            "github" | "tanstack-source" => "pull",
            "gitlab" => "-/merge_requests",
            "forgejo" | "gitcafe" => "pulls",
            "bitbucket" => "pull-requests",
            "azure-devops" => "pullrequest",
            "cursor-origin" => {
                let repository = &sibling.link.repository;
                return Some(format!(
                    "{CURSOR_ORIGIN_WEB_BASE_URL}/{repository}/pull/{number}"
                ));
            }
            _ => return None,
        };
        let route = format!("{route}/{number}");
        Some(change_request_url_below(&sibling.repository_url, &route))
    }
}

impl WatchSourceControl for Hosts {
    fn change_requests_closed_by(&self, command: &str) -> ClosedChangeRequests {
        match definitions::change_requests_closed_by(&self.0, command) {
            definitions::ClosedChangeRequests::Any => ClosedChangeRequests::Any,
            definitions::ClosedChangeRequests::Named(numbers) => {
                ClosedChangeRequests::Named(numbers.into_iter().collect())
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use ortres_orchestration::pull_request_sync_reactor::ShellCommands;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::source_control::source_control_definitions::source_control_definitions;

    fn hosts() -> Hosts {
        Hosts(Arc::new(source_control_definitions().unwrap()))
    }

    #[test]
    fn a_sibling_has_the_url_of_its_own_host() {
        let hosts = hosts();
        for url in [
            "https://github.com/acme/web/pull/7",
            "https://gitlab.com/acme/tools/web/-/merge_requests/7",
            "https://codeberg.org/acme/web/pulls/7",
            "https://gitcafe.com/acme/web/pulls/7",
            "https://bitbucket.org/acme/web/pull-requests/7",
            "https://dev.azure.com/acme/shop/_git/web/pullrequest/7",
            "https://cursor.com/codebase/acme/web/pull/7",
        ] {
            let parsed = hosts.parse_change_request(url).expect(url);
            assert_eq!(parsed.link.number, 7, "{url}");
            let sibling = hosts.change_request_url(&parsed, 12);
            assert_eq!(sibling, Some(url.replace("/7", "/12")), "{url}");
            assert_eq!(hosts.change_request_url(&parsed, 0), None);
        }
        assert_eq!(hosts.parse_change_request("https://example.test/a"), None);
    }

    #[test]
    fn the_hosts_with_a_create_command_are_in_their_order() {
        let hosts = hosts();
        let kinds: Vec<String> = (hosts.change_request_create_commands().into_iter())
            .map(|command| command.kind)
            .collect();
        assert_eq!(kinds, ["github", "gitlab", "tanstack-source"]);
        assert!(ShellCommands::new(Arc::new(hosts)).is_ok());
    }

    #[test]
    fn a_close_command_names_its_change_request() {
        let hosts = hosts();
        assert!(hosts.is_change_request_close_command("gh pr merge 19 --squash"));
        assert!(!hosts.is_change_request_close_command("gh pr view 19"));
        assert_eq!(
            hosts.change_requests_closed_by("gh pr merge 19 && gh pr close 20"),
            ClosedChangeRequests::Named(HashSet::from([19, 20]))
        );
        assert_eq!(
            hosts.change_requests_closed_by("gh pr merge"),
            ClosedChangeRequests::Any
        );
    }
}
