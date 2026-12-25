#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `PullRequestService.test.ts`, lines 2063 to 2733.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::provider_api::ProviderMethod;
use super::super::pull_request_merge_event::support::*;
use super::super::refresh_after_turn::SummaryOptions;
use crate::forge::source_control_core::server_source_control_rate_limit::interactively;

const JULY_2: &str = "2026-07-02T00:00:00Z";

fn cloud() -> Value {
    github("p1", "cloud", "/cloud", "acme/web")
}

fn inbox() -> Value {
    without_repository("inbox", "Inbox", "/home/alex")
}

fn without_repository(id: &str, title: &str, root: &str) -> Value {
    project(Project {
        id,
        title,
        root,
        repository: None,
        provider: None,
        host: None,
        remote_url: None,
    })
}

fn reference(project_id: &str, host: &str, repository: &str, number: i64) -> Value {
    json!({
        "projectId": project_id,
        "host": host,
        "repository": repository,
        "number": number,
    })
}

// PullRequestService.test.ts:2063
#[tokio::test]
async fn stops_new_reads_after_a_rate_limit_while_leaving_manual_actions_available() {
    let (lists, actions) = (Held::count(), Held::count());
    let (listed, acted) = (lists.clone(), actions.clone());
    let service = setup(
        [cloud()],
        [fake("github")
            .tries(ProviderMethod::ListChangeRequests, move |_| {
                listed.add();
                Err(provider_error(
                    "github",
                    "listChangeRequests",
                    "rate-limited",
                    "GitHub API rate limit exceeded.",
                ))
            })
            .says(ProviderMethod::RunAction, move |_| {
                acted.add();
                Value::Null
            })],
    )
    .build();
    let list = |involvement: &str| json!({ "state": "open", "involvement": involvement });
    let first = service.list(&list("all")).await.unwrap();
    let paused = service.list(&list("authored")).await.unwrap();
    let close = with(&web_ref(), json!({ "action": "close" }));
    service.run_action(&close).await.unwrap();
    assert_eq!(lists.get(), 1);
    assert_eq!(actions.get(), 1);
    assert_eq!(first["errors"].as_array().unwrap().len(), 1);
    assert_eq!(paused["errors"].as_array().unwrap().len(), 1);
}

// PullRequestService.test.ts:2112
#[tokio::test]
async fn opening_a_pull_request_during_a_rate_limit_pause_still_reads_its_detail_and_activity() {
    let (details, activities) = (Held::count(), Held::count());
    let (detailed, active) = (details.clone(), activities.clone());
    let service = setup(
        [cloud()],
        [fake("github")
            .tries(ProviderMethod::GetChangeRequest, move |input| {
                detailed.add();
                if input["number"] == 1 {
                    return Err(provider_error(
                        "github",
                        "getChangeRequest",
                        "rate-limited",
                        "GitHub API rate limit exceeded.",
                    ));
                }
                Ok(with(
                    &hosted_change_request("Body"),
                    json!({ "number": input["number"] }),
                ))
            })
            .says(ProviderMethod::GetChangeRequestActivity, move |_| {
                active.add();
                empty_activity()
            })],
    )
    .build();
    let wanted = with(&web_ref(), json!({ "number": 2 }));
    assert!(service.detail(&web_ref()).await.is_err());
    assert!(service.detail(&wanted).await.is_err());
    let opened = interactively(service.detail(&wanted)).await.unwrap();
    let timeline = interactively(service.activity(&wanted)).await.unwrap();
    assert_eq!(opened["number"], 2);
    assert_eq!(timeline["commentCount"], 0);
    assert_eq!(details.get(), 2);
    assert_eq!(activities.get(), 1);
}

// PullRequestService.test.ts:2177
#[tokio::test]
async fn refuses_a_repository_that_does_not_belong_to_the_requested_project() {
    let checkout = github("p1", "t3code", "/a", "pingdotgg/t3code");
    let service = setup([checkout], [fake("github")]).build();
    let foreign = with(&web_ref(), json!({ "repository": "attacker/repo" }));
    assert_eq!(tag(service.diff(&foreign).await), OPERATION_ERROR);
}

fn ssh_forgejo(id: &str, title: &str, root: &str, provider: &str) -> Value {
    project(Project {
        id,
        title,
        root,
        repository: Some("team/repo"),
        provider: Some(provider),
        host: Some("ssh.code.example"),
        remote_url: Some("git@ssh.code.example:team/repo.git"),
    })
}

// PullRequestService.test.ts:2194
#[tokio::test]
async fn routes_explicit_forgejo_http_authorities_through_ssh_checkouts_after_refinement() {
    const WEB: &str = "code.example:3000";
    for provider in ["forgejo", "unknown"] {
        let (seen, viewers) = (Held::list(), Held::list());
        let (summarized, viewed) = (seen.clone(), viewers.clone());
        let service = setup(
            [ssh_forgejo("ssh", "ssh", "/ssh", provider)],
            [fake("forgejo")
                .says(ProviderMethod::GetViewer, move |input| {
                    viewed.push(input["host"].clone());
                    assert_eq!(input["host"], WEB);
                    json!("bilal")
                })
                .says(ProviderMethod::ListChangeRequests, |input| {
                    assert_eq!(input["host"], WEB);
                    page(&[], false, true)
                })
                .says(ProviderMethod::GetChangeRequest, |input| {
                    assert_eq!(input["host"], WEB);
                    with(
                        &hosted_change_request("Forgejo detail"),
                        json!({ "number": 42 }),
                    )
                })
                .says(ProviderMethod::GetChangeRequestSummary, move |input| {
                    summarized.push(input["host"].clone());
                    change_request(42, JULY_2)
                })],
        )
        .resolve_handle(|_, context| match &context.requested_host {
            None => context.clone(),
            Some(requested) => {
                assert_eq!(requested, WEB);
                refined(context, "forgejo", Some("http://code.example:3000"))
            }
        })
        .build();
        let wanted = reference("ssh", WEB, "team/repo", 42);
        service.summary(&wanted, strict()).await.unwrap();
        assert_eq!(seen.get(), [json!(WEB)]);
        let listed = service
            .list(&json!({ "projectId": "ssh", "host": WEB, "state": "open" }))
            .await
            .unwrap();
        assert_eq!(listed["viewers"][WEB], "bilal");
        assert_eq!(service.preview(&wanted).await.unwrap()["number"], 42);
        let detail = service.detail(&wanted).await.unwrap();
        assert_eq!(detail["body"], "Forgejo detail");
        assert_eq!(viewers.get(), [json!(WEB)]);
    }
}

// PullRequestService.test.ts:2286
#[tokio::test]
async fn names_an_ssh_remotes_web_host_from_a_later_checkout_when_the_first_cannot() {
    let hosts = Held::list();
    let listed = hosts.clone();
    let service = setup(
        [
            ssh_forgejo("p0", "checkout 0", "/first", "forgejo"),
            ssh_forgejo("p1", "checkout 1", "/second", "forgejo"),
        ],
        [
            fake("forgejo").says(ProviderMethod::ListChangeRequests, move |input| {
                listed.push(input["host"].clone());
                page(&[], false, true)
            }),
        ],
    )
    .resolve_handle(|cwd, context| {
        if cwd == "/first" {
            context.clone()
        } else {
            refined(context, "forgejo", Some("http://code.example:3000"))
        }
    })
    .build();
    service.list(&json!({ "state": "open" })).await.unwrap();
    assert_eq!(hosts.get(), [json!("code.example:3000")]);
}

// PullRequestService.test.ts:2332
#[tokio::test]
async fn rejects_a_different_forgejo_http_port_for_an_http_checkout() {
    let checkout = project(Project {
        id: "http",
        title: "http",
        root: "/http",
        repository: Some("team/repo"),
        provider: Some("forgejo"),
        host: Some("code.example"),
        remote_url: Some("http://code.example:4000/team/repo.git"),
    });
    let service = setup([checkout], [fake("forgejo")]).build();
    let wanted = reference("http", "code.example:3000", "team/repo", 42);
    let failure = service.summary(&wanted, strict()).await;
    assert_eq!(tag(failure), UNAVAILABLE_ERROR);
}

// PullRequestService.test.ts:2363
#[tokio::test]
async fn resolves_a_projects_repository_identity_when_its_shell_has_none_cached() {
    let resolved = github("web", "web", "/web", "acme/web");
    let identity = resolved["repositoryIdentity"].clone();
    let unresolved = with(&resolved, json!({ "repositoryIdentity": null }));
    let service = setup(
        [unresolved],
        [fake("github").answers(
            ProviderMethod::GetChangeRequestSummary,
            change_request(7, JULY_2),
        )],
    )
    .resolve_identity(identity)
    .build();
    let wanted = reference("web", "github.com", "acme/web", 7);
    let summary = service.summary(&wanted, strict()).await.unwrap();
    assert_eq!(summary["number"], 7);
}

// PullRequestService.test.ts:2390
#[tokio::test]
async fn routes_a_hosted_reference_to_another_repository_through_a_project_on_that_host() {
    let seen = Held::list();
    let read = seen.clone();
    let project_reads = Held::count();
    let service = setup(
        [github("frontend", "web", "/web", "acme/web")],
        [
            fake("github").says(ProviderMethod::GetChangeRequestSummary, move |input| {
                read.push(json!([input["cwd"], input["repository"], input["host"]]));
                change_request(7, JULY_2)
            }),
        ],
    )
    .count_project_reads(&project_reads)
    .build();
    let read = async |number: i64| {
        let wanted = reference("frontend", "github.com", "acme/api", number);
        service.summary(&wanted, strict()).await.unwrap()
    };
    assert_eq!(read(7).await["number"], 7);
    assert_eq!(seen.get(), [json!(["/web", "acme/api", "github.com"])]);

    // A sync sweep resolves the project once for all of its references, then reads fresh again.
    let reads_per_reference = project_reads.get();
    assert!(reads_per_reference > 2);
    service
        .with_shared_project_reads(async {
            for number in [8, 9, 10] {
                read(number).await;
            }
        })
        .await;
    // One read of the project and one of the host's projects, for all three references.
    assert_eq!(project_reads.get(), reads_per_reference + 2);
    read(11).await;
    assert_eq!(project_reads.get(), reads_per_reference * 2 + 2);
}

// PullRequestService.test.ts:2436
#[tokio::test]
async fn an_uncached_summary_reaches_the_host_despite_a_cached_read_in_another_project() {
    let missing = Held::new(false);
    let reads = Held::count();
    let (gone, counted) = (missing.clone(), reads.clone());
    let service = setup(
        [
            github("caller", "caller", "/caller", "acme/other"),
            hosted(
                "gitlab",
                "gitlab",
                "/gitlab",
                "team/project",
                "gitlab",
                "gitlab.com",
            ),
        ],
        [
            fake("github"),
            fake("gitlab").tries(ProviderMethod::GetChangeRequestSummary, move |input| {
                counted.add();
                assert_eq!(input["cwd"], "/gitlab");
                assert_eq!(input["repository"], "team/project");
                assert_eq!(input["host"], "gitlab.com");
                if gone.get() {
                    return Err(provider_error(
                        "gitlab",
                        "summary",
                        "missing-tool",
                        "The hosting CLI is unavailable.",
                    ));
                }
                Ok(change_request(42, JULY_2))
            }),
        ],
    )
    .build();
    let wanted = with(
        &reference("caller", "gitlab.com", "team/project", 42),
        json!({ "allowStale": false }),
    );
    service.summary(&wanted, strict()).await.unwrap();
    missing.set(true);
    service.summary(&wanted, strict()).await.unwrap();
    assert_eq!(reads.get(), 1);

    let uncached = SummaryOptions {
        bypass_cache: true,
        ..strict()
    };
    let error = service.summary(&wanted, uncached).await.unwrap_err();
    assert_eq!(error["_tag"], UNAVAILABLE_ERROR);
    assert_eq!(error["reason"], "cli-missing");
    assert_eq!(error["provider"], "gitlab");
    assert_eq!(reads.get(), 2);
}

fn azure(id: &str, root: &str, repository: &str) -> Value {
    hosted(id, id, root, repository, "azure-devops", "dev.azure.com")
}

/// An Azure host that notes the checkout and repository of each summary read and action.
fn noting_azure(seen: &Held<Vec<String>>) -> Fake {
    let (reads, writes) = (seen.clone(), seen.clone());
    let place = |verb: &str, input: &Value| {
        let field = |key: &str| input[key].as_str().unwrap().to_owned();
        format!("{verb} {} {}", field("cwd"), field("repository"))
    };
    let mut provider = fake("azure-devops")
        .says(ProviderMethod::GetChangeRequestSummary, move |input| {
            reads.push(place("read", input));
            change_request(7, JULY_2)
        })
        .says(ProviderMethod::RunAction, move |input| {
            writes.push(place("write", input));
            Value::Null
        });
    provider.keyed_by_canonical_key = true;
    provider
}

// PullRequestService.test.ts:2502
#[tokio::test]
async fn routes_azure_reads_and_writes_through_the_requested_organizations_checkout() {
    let seen = Held::list();
    let service = setup(
        [
            azure("org-a", "/org-a", "org-a/project/_git/web"),
            azure("org-b", "/org-b", "org-b/project/_git/web"),
        ],
        [noting_azure(&seen)],
    )
    .build();
    let wanted = reference("org-a", "dev.azure.com", "org-b/project/_git/web", 7);
    service.summary(&wanted, strict()).await.unwrap();
    let merge = with(&wanted, json!({ "action": "merge" }));
    service.run_action(&merge).await.unwrap();
    assert_eq!(
        seen.get(),
        ["read /org-b web", "write /org-b web", "read /org-b web"]
    );
}

async fn routes_azure_through(host: &str, repository: &str, remote_url: &str) {
    let seen = Held::list();
    let other = |repository: &str| azure(repository, &format!("/{repository}"), repository);
    let target = project(Project {
        id: "target",
        title: "target",
        root: "/target",
        repository: Some(repository),
        provider: Some("azure-devops"),
        host: Some(host),
        remote_url: Some(remote_url),
    });
    let service = setup(
        [
            other("org-a/project/_git/web"),
            other("org-b/other-project/_git/web"),
            target,
        ],
        [noting_azure(&seen)],
    )
    .build();
    let wanted = reference(
        "org-a/project/_git/web",
        "dev.azure.com",
        "org-b/project/_git/web",
        7,
    );
    service.summary(&wanted, strict()).await.unwrap();
    let merge = with(&wanted, json!({ "action": "merge" }));
    service.run_action(&merge).await.unwrap();
    assert_eq!(
        seen.get(),
        ["read /target web", "write /target web", "read /target web"]
    );
}

// PullRequestService.test.ts:2543, first row
#[tokio::test]
async fn routes_azure_url_reads_and_writes_through_an_ssh_checkout() {
    routes_azure_through(
        "ssh.dev.azure.com",
        "v3/org-b/project/web",
        "git@ssh.dev.azure.com:v3/org-b/project/web",
    )
    .await;
}

// PullRequestService.test.ts:2543, second row
#[tokio::test]
async fn routes_azure_url_reads_and_writes_through_a_legacy_ssh_checkout() {
    routes_azure_through(
        "vs-ssh.visualstudio.com",
        "v3/org-b/project/web",
        "git@vs-ssh.visualstudio.com:v3/org-b/project/web",
    )
    .await;
}

// PullRequestService.test.ts:2543, third row
#[tokio::test]
async fn routes_azure_url_reads_and_writes_through_a_visual_studio_checkout() {
    routes_azure_through(
        "org-b.visualstudio.com",
        "DefaultCollection/project/_git/web",
        "https://org-b.visualstudio.com/DefaultCollection/project/_git/web",
    )
    .await;
}

async fn refuses_azure_without_its_checkout(repository: &str) {
    let mut provider = fake("azure-devops")
        .says(ProviderMethod::GetChangeRequestSummary, |_| {
            panic!("must not read the wrong organization")
        })
        .says(ProviderMethod::RunAction, |_| {
            panic!("must not modify the wrong organization")
        });
    provider.keyed_by_canonical_key = true;
    let checkout = azure("org-a", "/org-a", "org-a/project/_git/web");
    let service = setup([checkout], [provider]).build();
    let wanted = reference("org-a", "dev.azure.com", repository, 7);
    let read = service.summary(&wanted, strict()).await.unwrap_err();
    let close = with(&wanted, json!({ "action": "close" }));
    let write = service.run_action(&close).await.unwrap_err();
    // The contract's `message` names this repository, and only when there is no `host`.
    for error in [read, write] {
        assert_eq!(
            error,
            json!({
                "_tag": UNAVAILABLE_ERROR,
                "reason": "repository-without-project",
                "repository": repository,
            })
        );
    }
}

// PullRequestService.test.ts:2610, first row
#[tokio::test]
async fn refuses_azure_reads_and_writes_in_another_organization_without_its_checkout() {
    refuses_azure_without_its_checkout("org-b/project/_git/web").await;
}

// PullRequestService.test.ts:2610, second row
#[tokio::test]
async fn refuses_azure_reads_and_writes_in_a_sibling_repository_without_its_checkout() {
    refuses_azure_without_its_checkout("org-a/project/_git/web-e2e").await;
}

// PullRequestService.test.ts:2655
#[tokio::test]
async fn names_the_host_when_no_project_has_a_checkout_on_it_for_a_host_routed_read() {
    let service = setup(
        [without_repository("wrapper", "Wrapper", "/work")],
        [
            fake("gitlab").says(ProviderMethod::GetChangeRequestSummary, |_| {
                panic!("no checkout to read through")
            }),
        ],
    )
    .build();
    let wanted = reference("wrapper", "gitlab.com", "acme/web", 7);
    let error = service.summary(&wanted, strict()).await.unwrap_err();
    assert_eq!(
        error,
        json!({
            "_tag": UNAVAILABLE_ERROR,
            "reason": "repository-without-project",
            "host": "gitlab.com",
        })
    );
}

// PullRequestService.test.ts:2682
#[tokio::test]
async fn prefers_a_matching_checkout_over_a_non_repository_projects_directory() {
    let seen = Held::list();
    let read = seen.clone();
    let service = setup(
        [inbox(), github("repo", "API", "/api", "acme/api")],
        [
            fake("github").says(ProviderMethod::GetChangeRequestSummary, move |input| {
                read.push(input["cwd"].clone());
                change_request(7, JULY_2)
            }),
        ],
    )
    .build();
    let wanted = reference("inbox", "github.com", "acme/api", 7);
    service.summary(&wanted, strict()).await.unwrap();
    assert_eq!(seen.get(), [json!("/api")]);
}

// PullRequestService.test.ts:2714
#[tokio::test]
async fn requires_an_explicit_host_for_a_non_repository_projects_linked_pr() {
    let service = setup([inbox()], [fake("github")]).build();
    let wanted = json!({ "projectId": "inbox", "repository": "acme/api", "number": 7 });
    let error = service.summary(&wanted, strict()).await;
    assert_eq!(tag(error), UNAVAILABLE_ERROR);
}
