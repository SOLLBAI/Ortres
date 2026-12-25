#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::shared_definition::IssueLink;

fn definitions() -> SourceControlDefinitionRegistry {
    source_control_definitions().unwrap()
}

// sourceControlDefinitions.test.ts:9
#[test]
fn runs_a_driver_for_every_host_the_server_and_clients_read_in_their_order() {
    let definitions = definitions();
    let drivers =
        built_in_source_control_driver_list(&definitions, Arc::new(NodeCalls::default())).unwrap();
    let hosts = definitions.definitions();
    assert_eq!(drivers.len(), hosts.len());
    for (driver, host) in drivers.iter().zip(hosts) {
        assert_eq!(driver.kind, host.definition().kind);
        assert_eq!(
            serde_json::to_value(&driver.definition).unwrap(),
            serde_json::to_value(host.definition()).unwrap()
        );
    }
}

// sourceControlDefinitions.test.ts:15
#[test]
fn finds_no_host_in_a_url_git_does_not_read_as_ssh() {
    let definitions = definitions();
    for remote_url in [
        "C:/repos/project",
        "C:\\repos\\project",
        "/srv/git/repo.git",
        "./team:group/repo",
        "file:///srv/git/repo.git",
        "hg::team/repo",
        "codecommit::us-east-1://repo",
    ] {
        let found = definitions.recognize_remote(remote_url);
        assert!(found.is_none(), "{remote_url}");
    }
}

// sourceControlDefinitions.test.ts:27
#[test]
fn reads_an_issue_on_its_host() {
    let definitions = definitions();
    for (url, kind, host, scope, key) in [
        (
            "https://github.com/Acme/Web/issues/42",
            "github",
            "github.com",
            "acme/web",
            "42",
        ),
        (
            "https://gitlab.acme.test/group/sub/web/-/issues/7",
            "gitlab",
            "gitlab.acme.test",
            "group/sub/web",
            "7",
        ),
        (
            "https://codeberg.org/acme/web/issues/3",
            "forgejo",
            "codeberg.org",
            "acme/web",
            "3",
        ),
        (
            "https://dev.azure.com/acme/Web%20App/_workitems/edit/9",
            "azure-devops",
            "dev.azure.com",
            "acme/web app",
            "9",
        ),
    ] {
        let parsed = definitions.parse_issue_url(url, None).unwrap();
        assert_eq!(parsed.definition.definition().kind, kind);
        let expected = IssueLink {
            host: host.to_owned(),
            scope: scope.to_owned(),
            scope_alias: None,
            key: key.to_owned(),
        };
        assert_eq!(parsed.link, expected);
    }
}

// sourceControlDefinitions.test.ts:50
#[test]
fn does_not_read_other_pages_as_an_issue() {
    let definitions = definitions();
    for url in [
        "https://github.com/acme/web/pull/42",
        "https://example.test/acme/web/issues/42",
        "https://github.com/acme/web/issues/0",
    ] {
        assert!(definitions.parse_issue_url(url, None).is_none(), "{url}");
    }
}

// sourceControlDefinitions.test.ts:58
#[test]
fn names_the_change_requests_a_command_closes() {
    let definitions = definitions();
    let named: [(&str, &[u64]); 14] = [
        ("gh pr merge 19 --squash", &[19]),
        ("gh pr merge \"19\" --squash", &[19]),
        ("/bin/zsh -lc \"gh pr merge 19\"", &[19]),
        ("gh pr merge 19 --squash --subject \"Release 20\"", &[19]),
        (
            "/bin/zsh -lc \"gh pr merge 19 --subject 'Release 20'\"",
            &[19],
        ),
        (
            "gh pr merge 19 --body 'see https://github.com/o/r/pull/20'",
            &[19],
        ),
        (
            "gh pr merge 19 --body https://github.com/o/r/pull/20",
            &[19],
        ),
        ("gh pr merge 19 # then 20", &[19]),
        (
            "gh pr merge --squash --match-head-commit 3b2f958 #19",
            &[19],
        ),
        (
            "gh pr close https://github.com/o/r/pull/19 && gh pr merge 20",
            &[19, 20],
        ),
        (
            "glab mr merge https://gitlab.com/o/r/-/merge_requests/7",
            &[7],
        ),
        ("sleep 30; cafe pr merge 26271", &[26271]),
        ("az repos pr update --id 19 --status completed", &[19]),
        ("az repos pr update --id=19 --status=abandoned", &[19]),
    ];
    for (command, numbers) in named {
        let expected = ClosedChangeRequests::Named(numbers.iter().copied().collect());
        let closed = change_requests_closed_by(&definitions, command);
        assert_eq!(closed, expected, "{command}");
        assert!(is_change_request_close_command(&definitions, command));
    }
    for command in [
        "gh pr merge --squash",
        "gh stack merge",
        "gh pr merge 19 && gh pr merge --auto",
    ] {
        let closed = change_requests_closed_by(&definitions, command);
        assert_eq!(closed, ClosedChangeRequests::Any, "{command}");
    }
}

#[test]
fn a_command_that_closes_nothing_names_none() {
    let definitions = definitions();
    for command in ["gh pr view 19", "gh pr merged 19", "GH PR MERGE 19"] {
        assert!(!is_change_request_close_command(&definitions, command));
        let closed = change_requests_closed_by(&definitions, command);
        assert_eq!(closed, ClosedChangeRequests::Any, "{command}");
    }
    // A comment before any number ends the command.
    assert_eq!(
        change_requests_closed_by(&definitions, "gh pr merge # closes 20"),
        ClosedChangeRequests::Any
    );
}
