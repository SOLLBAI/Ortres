//! `packages/source-control-gitlab/src/server/GitLabSourceControlProvider.test.ts`.

use std::collections::HashMap;
use std::sync::Mutex;

use ortres_shared::git_remote::normalize_git_remote_url;
use serde_json::Value;

use super::git_tests::GitHost;
use super::*;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::refine_unknown_remote_provider;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_gitlab::shared_definition::Definition;
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::server_source_control_provider::{
    RepositoryIdentityLocator, SourceControlRefSelector, user_facing_source_control_detail,
};

pub(super) fn process_output(stdout: &str, exit_code: i64) -> SourceControlProcessOutput {
    SourceControlProcessOutput {
        exit_code: json!(exit_code),
        stdout: stdout.to_owned(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: None,
        stderr_invalid_utf8: None,
    }
}

pub(super) fn process(
    respond: impl Fn(&SourceControlProcessInput) -> Result<SourceControlProcessOutput, Value>
    + Send
    + Sync
    + 'static,
) -> ProcessRun {
    Arc::new(move |input| {
        let result = respond(&input);
        Box::pin(async move { result })
    })
}

pub(super) fn make_provider(run: ProcessRun) -> GitLabSourceControlProvider {
    make(
        Arc::new(GitLabCli::layer(run, HashMap::new())),
        Arc::new(GitHost),
    )
}

fn unused_provider() -> GitLabSourceControlProvider {
    make_provider(process(|_| panic!("no process expected")))
}

fn auth(exit_code: i64, stdout: &str, stderr: &str) -> SourceControlAuthProbeInput {
    SourceControlAuthProbeInput {
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        exit_code: json!(exit_code),
    }
}

fn unknown_context(host: &str) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: "unknown".into(),
            name: host.into(),
            base_url: format!("https://{host}"),
        },
        remote_name: "origin".into(),
        remote_url: format!("https://{host}/group/project.git"),
        requested_host: None,
    }
}

fn refine(
    context: &SourceControlProviderContext,
    auth: SourceControlAuthProbeInput,
) -> Option<Option<SourceControlProviderInfo>> {
    let refine = discovery().refine_unknown_remote.unwrap();
    refine(SourceControlUnknownRemoteRefinementInput {
        cwd: "/repo",
        context,
        auth,
    })
}

#[test]
fn accepts_authenticated_gitlab_hosts_when_another_configured_host_fails() {
    let parse = discovery().parse_auth;
    let auth = parse(&auth(
        1,
        "gitlab.com
  x gitlab.com: API call failed: 401 Unauthorized
  ! No token found
self-hosted.example.test
  ✓ Logged in to self-hosted.example.test as gitlab-user
  ✓ Token found: ******
",
        "",
    ));
    assert_eq!(auth.status, SourceControlProviderAuthStatus::Authenticated);
    assert_eq!(auth.account.as_deref(), Some("gitlab-user"));
    assert_eq!(auth.host.as_deref(), Some("self-hosted.example.test"));
}

#[test]
fn refines_unknown_gitlab_remotes_with_mixed_case_provider_hosts() {
    let provider = refine(
        &unknown_context("Self-Hosted.Example.Test"),
        auth(
            0,
            "self-hosted.example.test
  ✓ Logged in to self-hosted.example.test as gitlab-user
  ✓ Token found: ******
",
            "",
        ),
    );
    assert_eq!(
        provider,
        Some(Some(SourceControlProviderInfo {
            kind: "gitlab".into(),
            name: "GitLab Self-Hosted".into(),
            base_url: "https://Self-Hosted.Example.Test".into(),
        }))
    );
}

#[test]
fn tells_a_host_glab_has_no_login_for_apart_from_output_that_cannot_say() {
    let refine = |stderr: &str| refine(&unknown_context("git.example.test"), auth(1, "", stderr));
    assert_eq!(
        refine("x git.example.test has not been authenticated with glab. Run `glab auth login`"),
        Some(None)
    );
    assert_eq!(
        refine("No GitLab instances have been authenticated with glab. Run `glab auth login`"),
        Some(None)
    );
    assert_eq!(refine("git.example.test\n  x API call failed: 503"), None);
}

// regression: #15395 self-hosted GitLab remotes resolve bare MR numbers once glab is signed in
#[tokio::test]
async fn resolves_mr_numbers_for_self_hosted_remotes() {
    for (remote_url, authenticated, expected_provider, expected_auth_host) in [
        (
            "https://code.example.test:8443@Code.Example.Test:8443/Team/Repo.git",
            true,
            "gitlab",
            "Code.Example.Test:8443",
        ),
        (
            "git@code.example.test:team/repo.git",
            true,
            "gitlab",
            "code.example.test",
        ),
        (
            "https://code.example.test/team/repo.git",
            false,
            "unknown",
            "code.example.test",
        ),
        (
            "https://github.com/team/repo.git",
            true,
            "github",
            "code.example.test",
        ),
    ] {
        let identity = RepositoryIdentity {
            canonical_key: normalize_git_remote_url(remote_url),
            locator: RepositoryIdentityLocator {
                source: "git-remote".into(),
                remote_name: "upstream".into(),
                remote_url: remote_url.into(),
            },
            root_path: Some("/repo".into()),
            // Only a remote no host recognised is left for glab to refine.
            provider: Some(
                if expected_provider == "github" {
                    "github"
                } else {
                    "unknown"
                }
                .into(),
            ),
            ..RepositoryIdentity::default()
        };
        let auth_calls = Arc::new(Mutex::new(0));
        let calls = auth_calls.clone();
        let run = process(move |input| {
            *calls.lock().unwrap() += 1;
            assert_eq!(input.command, "glab");
            assert_eq!(
                input.args,
                ["auth", "status", "--hostname", expected_auth_host]
            );
            assert_eq!(input.cwd, "/repo");
            Ok(if authenticated {
                process_output(
                    &format!(
                        "{expected_auth_host}\n  ✓ Logged in to {expected_auth_host} as gitlab-user\n"
                    ),
                    0,
                )
            } else {
                process_output(
                    "x code.example.test has not been authenticated with glab.",
                    1,
                )
            })
        });
        let resolve = Arc::new(move |cwd: &str, context: &SourceControlProviderContext| {
            let (run, cwd, mut context) = (run.clone(), cwd.to_owned(), context.clone());
            let resolved: BoxFuture<'static, _> = Box::pin(async move {
                let verdict = refine_unknown_remote_provider(
                    &[SourceControlProviderDiscoverySpec::Cli(discovery())],
                    &run,
                    &HashMap::new(),
                    &cwd,
                    &context,
                )
                .await;
                if let Some(provider) = verdict.provider {
                    context.provider = provider;
                }
                Ok(Some(context))
            });
            resolved
        });
        let refined = unused_provider()
            .refine_repository_identity(identity.clone(), resolve)
            .await
            .unwrap();
        if expected_provider == "gitlab" {
            let (host, repository) = refined.canonical_key.split_once('/').unwrap();
            assert_eq!(
                Definition::new().change_request_url(host, repository, 42, None, None),
                "https://code.example.test/team/repo/-/merge_requests/42"
            );
        }
        assert_eq!(
            refined,
            RepositoryIdentity {
                provider: Some(expected_provider.into()),
                ..identity
            }
        );
        if expected_provider == "github" {
            assert_eq!(*auth_calls.lock().unwrap(), 0);
        }
    }
}

#[test]
fn parses_authenticated_auth_status_hosts_with_ports_and_single_label_names() {
    let hosts: Vec<_> = parse_git_lab_auth_status_hosts(
        "localhost:8080
  ✓ Logged in to localhost:8080 as local-user
selfhosted
  ✓ Logged in to selfhosted as single-label-user
",
    )
    .into_iter()
    .map(|entry| (entry.host, entry.account))
    .collect();
    assert_eq!(
        hosts,
        [
            ("localhost:8080".to_owned(), Some("local-user".to_owned())),
            (
                "selfhosted".to_owned(),
                Some("single-label-user".to_owned())
            ),
        ]
    );
}

#[test]
fn looks_up_a_branchs_merge_requests_a_full_page_at_a_time() {
    let provider = unused_provider();
    let probe = |selectors: [&str; 2]| {
        provider
            .head_branch_probe(HeadBranchProbeInput {
                head_selectors: selectors.map(str::to_owned).to_vec(),
                state: "open".into(),
                owner_head_selector: None,
            })
            .unwrap()
    };
    let expected = |selector: &str| HeadBranchProbeResult {
        head_selectors: vec![selector.to_owned()],
        limit: 100,
    };
    assert_eq!(
        probe(["octocat:feature", "feature"]),
        expected("octocat:feature")
    );
    assert_eq!(probe(["feature", "octocat:feature"]), expected("feature"));
}

#[tokio::test]
async fn resolves_subjects_on_the_linked_host_without_using_the_checkout() {
    for kind in ["merge_requests", "issues"] {
        let provider = make_provider(process(move |input| {
            assert_eq!(
                input.args,
                [
                    "api",
                    "--hostname",
                    "gitlab.com",
                    &format!("projects/group%2Fsubgroup%2Fproject/{kind}/42"),
                ]
            );
            assert_eq!(input.max_output_bytes, Some(32_000));
            assert_eq!(input.timeout_ms, Some(3_000));
            Ok(process_output(
                &json!({"title": "Pairing expiry", "description": "Preserve remote access"})
                    .to_string(),
                0,
            ))
        }));
        let url = |url: &str| reqwest::Url::parse(url).unwrap();
        let linked = url(&format!(
            "https://gitlab.com/group/subgroup/project/-/{kind}/42"
        ));
        let subject = provider
            .resolve_link("/unrelated", &linked)
            .expect("a lookup")
            .await
            .unwrap();
        assert_eq!(
            subject,
            SourceControlLinkSubject {
                title: "Pairing expiry".into(),
                body: Some("Preserve remote access".into()),
            }
        );
        for other in [
            "https://gitlab.com/owner/repo",
            "https://gitlab.attacker.test/team/project/-/issues/1",
        ] {
            assert!(provider.resolve_link("/unrelated", &url(other)).is_none());
        }
    }
}

#[tokio::test]
async fn retains_the_failure_without_exposing_its_raw_contents() {
    for stage in ["read", "decode"] {
        let provider = make_provider(process(move |_| {
            if stage == "read" {
                Err(json!({"message": "private response text"}))
            } else {
                Ok(process_output("private response text", 0))
            }
        }));
        let url = reqwest::Url::parse("https://gitlab.com/owner/repo/-/issues/42").unwrap();
        let error = provider
            .resolve_link("/repo", &url)
            .expect("a lookup")
            .await
            .unwrap_err();
        let expected = if stage == "read" {
            "resolveLink"
        } else {
            "resolveLink.decode"
        };
        assert_eq!(error.operation, expected);
        assert_eq!(error.detail, "The linked subject could not be read.");
        assert!(!error.message().contains("private response text"));
        let cause = error.cause.unwrap();
        if stage == "read" {
            assert_eq!(
                cause,
                "GitLab CLI failed in execute: GitLab CLI command failed."
            );
        } else {
            let cause: Value = serde_json::from_str(&cause).unwrap();
            assert_eq!(cause["_tag"], "SchemaError");
        }
    }
}

#[tokio::test]
async fn creates_a_fork_mr_from_the_source_project_into_the_current_project() {
    for (head_selector, source, source_project) in [
        ("octocat:feature/fix", None, "octocat/t3code"),
        (
            "feature/fix",
            Some((Some("team/subgroup"), None)),
            "team/subgroup/t3code",
        ),
        (
            "feature/fix",
            Some((None, Some("octocat/renamed-fork"))),
            "octocat/renamed-fork",
        ),
    ] {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let provider = make_provider(process(move |input| {
            seen.lock().unwrap().push(input.args.clone());
            if input
                .args
                .get(1)
                .is_some_and(|arg| arg == "projects/:fullpath")
            {
                return Ok(process_output(
                    &json!({"id": 100, "path": "t3code"}).to_string(),
                    0,
                ));
            }
            assert_eq!(
                input.args,
                [
                    "api",
                    "--method",
                    "POST",
                    &format!(
                        "projects/{}/merge_requests",
                        encode_uri_component(source_project)
                    ),
                    "--raw-field",
                    "source_branch=feature/fix",
                    "--raw-field",
                    "target_branch=main",
                    "--raw-field",
                    "target_project_id=100",
                    "--raw-field",
                    "title=Fix remote flow",
                    "--field",
                    "description=@-",
                ]
            );
            assert_eq!(input.stdin.as_deref(), Some("Body"));
            Ok(process_output("{}", 0))
        }));
        let body = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(body.path(), "Body").unwrap();
        provider
            .create_change_request(CreateChangeRequestInput {
                cwd: "/repo".into(),
                base_ref_name: "main".into(),
                head_selector: head_selector.into(),
                source: source.map(|(owner, repository): (Option<&str>, Option<&str>)| {
                    SourceControlRefSelector {
                        ref_name: "feature/fix".into(),
                        owner: owner.map(str::to_owned),
                        repository: repository.map(str::to_owned),
                    }
                }),
                title: "Fix remote flow".into(),
                body_file: body.path().to_string_lossy().into_owned(),
                ..CreateChangeRequestInput::default()
            })
            .await
            .unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], ["api", "projects/:fullpath"]);
    }
}

#[tokio::test]
async fn the_remaining_calls_ask_glab_and_name_what_failed() {
    let failing = make_provider(process(|_| Err(json!({ "message": "private text" }))));
    let cwd = || "/repo".to_owned();
    let get = GetChangeRequestInput {
        cwd: cwd(),
        reference: "42".into(),
        ..GetChangeRequestInput::default()
    };
    let checkout = CheckoutChangeRequestInput {
        cwd: cwd(),
        reference: "42".into(),
        ..CheckoutChangeRequestInput::default()
    };
    let clone_urls = GetRepositoryCloneUrlsInput {
        cwd: cwd(),
        repository: "team/repo".into(),
        ..GetRepositoryCloneUrlsInput::default()
    };
    let create = CreateRepositoryInput {
        cwd: cwd(),
        repository: "team/repo".into(),
        visibility: "private".into(),
    };
    let default_branch = GetDefaultBranchInput {
        cwd: cwd(),
        ..GetDefaultBranchInput::default()
    };
    let errors = [
        failing.get_change_request(get).await.unwrap_err(),
        failing.checkout_change_request(checkout).await.unwrap_err(),
        failing
            .get_repository_clone_urls(clone_urls)
            .await
            .unwrap_err(),
        failing.create_repository(create).await.unwrap_err(),
        failing
            .get_default_branch(default_branch)
            .await
            .unwrap_err(),
    ];
    let cause: Value = serde_json::from_str(errors[0].cause.as_deref().unwrap()).unwrap();
    assert_eq!(
        cause,
        json!({
            "_tag": "GitLabCliCommandError",
            "message": "GitLab CLI failed in execute: GitLab CLI command failed.",
            "cause": json!({ "message": "private text" }).to_string(),
        })
    );
    let named: Vec<_> = (errors.iter())
        .map(|error| {
            assert_eq!(error.command.as_deref(), Some("glab"));
            assert!(!error.message().contains("private text"));
            (
                error.operation.as_str(),
                error.reference.as_deref(),
                error.repository.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            ("getChangeRequest", Some("42"), None),
            ("checkoutChangeRequest", Some("42"), None),
            ("getRepositoryCloneUrls", None, Some("team/repo")),
            ("createRepository", None, Some("team/repo")),
            ("getDefaultBranch", None, None),
        ]
    );

    let provider = make_provider(process(|input| {
        assert_eq!(input.command, "glab");
        if input.args[0] == "mr" {
            assert_eq!(input.args, ["mr", "checkout", "--", "42"]);
        }
        Ok(process_output(
            &json!({
                "path_with_namespace": "team/repo",
                "web_url": "https://gitlab.com/team/repo",
                "http_url_to_repo": "https://gitlab.com/team/repo.git",
                "ssh_url_to_repo": "git@gitlab.com:team/repo.git",
                "default_branch": "trunk",
            })
            .to_string(),
            0,
        ))
    }));
    assert_eq!(provider.kind(), "gitlab");
    assert!(provider.creates_draft_change_requests());
    let branch = provider.get_default_branch(GetDefaultBranchInput {
        cwd: cwd(),
        ..GetDefaultBranchInput::default()
    });
    assert_eq!(branch.await.unwrap().as_deref(), Some("trunk"));
    let urls = provider.get_repository_clone_urls(GetRepositoryCloneUrlsInput {
        cwd: cwd(),
        repository: "team/repo".into(),
        ..GetRepositoryCloneUrlsInput::default()
    });
    assert_eq!(urls.await.unwrap().ssh_url, "git@gitlab.com:team/repo.git");
    provider
        .checkout_change_request(CheckoutChangeRequestInput {
            cwd: cwd(),
            reference: "42".into(),
            ..CheckoutChangeRequestInput::default()
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn explains_the_lookup_of_a_project_that_does_not_exist() {
    let missing = json!({ "_tag": "VcsProcessExitError", "failureKind": "not-found" });
    let provider = make_provider(process(move |_| Err(missing.clone())));
    let lookup = provider.get_repository_clone_urls(GetRepositoryCloneUrlsInput {
        cwd: "/repo".into(),
        repository: "missing/project".into(),
        ..GetRepositoryCloneUrlsInput::default()
    });
    let error = lookup.await.unwrap_err();
    let cause: Value = serde_json::from_str(error.cause.as_deref().unwrap()).unwrap();
    assert_eq!(
        user_facing_source_control_detail(&cause).as_deref(),
        Some("Repository missing/project was not found. Check the owner and name and try again.")
    );
}
