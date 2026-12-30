#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    SourceControlApiDiscoverySpec, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_core::server_driver::SourceControlDriverServices;
use crate::forge::source_control_core::server_source_control_rate_limit::is_interactive;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_gitlab::server_driver as gitlab;
use crate::project::project_service::test_fixture::{git, native, temp_directory};
use crate::server_source_control_provider::{
    CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetDefaultBranchInput, GetRepositoryCloneUrlsInput, ListChangeRequestsInput,
    SourceControlProvider, SourceControlRepositoryCloneUrls, error_cause,
};
use crate::source_control::source_control_provider_registry::{
    SourceControlProviderRegistration, SourceControlProviderRegistryServices,
};
use crate::source_control::test_host::{ProbeHost, output};

type Answer<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

/// A GitHub that knows one pull request, and whether it was asked as a user's action.
struct GitHub {
    answer: Result<ChangeRequest, SourceControlProviderError>,
    asked: Arc<Mutex<Vec<(String, bool)>>>,
}

impl SourceControlProvider for GitHub {
    fn kind(&self) -> &str {
        "github"
    }

    fn list_change_requests(&self, _: ListChangeRequestsInput) -> Answer<Vec<ChangeRequest>> {
        Box::pin(std::future::pending())
    }

    fn get_change_request(&self, input: GetChangeRequestInput) -> Answer<ChangeRequest> {
        let asked = Arc::clone(&self.asked);
        let answer = self.answer.clone();
        Box::pin(async move {
            let mut asked = asked.lock().unwrap();
            asked.push((input.reference, is_interactive()));
            answer
        })
    }

    fn create_change_request(&self, _: CreateChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }

    fn get_repository_clone_urls(
        &self,
        _: GetRepositoryCloneUrlsInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        Box::pin(std::future::pending())
    }

    fn create_repository(
        &self,
        _: CreateRepositoryInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        Box::pin(std::future::pending())
    }

    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Answer<Option<String>> {
        Box::pin(std::future::pending())
    }

    fn checkout_change_request(&self, _: CheckoutChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }
}

fn registry(remotes: Value, github: GitHub) -> SourceControlProviderRegistry {
    let mut host = ProbeHost::versions(|_| None);
    host.remotes = json!({ "remotes": remotes });
    let registration = SourceControlProviderRegistration {
        kind: "github".to_owned(),
        provider: Arc::new(github),
        discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
            kind: "github".to_owned(),
            label: "GitHub".to_owned(),
            install_hint: "unused".to_owned(),
            probe_auth: Arc::new(|| Box::pin(std::future::pending())),
        }),
    };
    registry_of(Arc::new(host), registration, Arc::default())
}

/// A registry of one provider, whose clock reads `seconds` past its start.
fn registry_of(
    host: Arc<ProbeHost>,
    registration: SourceControlProviderRegistration,
    seconds: Arc<AtomicU64>,
) -> SourceControlProviderRegistry {
    let start = Instant::now();
    let services = SourceControlProviderRegistryServices {
        cwd: "/server".to_owned(),
        host,
        definitions: Arc::new(built_in_source_control_definitions().unwrap()),
        host_services: Arc::new(|| HostServices {
            platform: "linux".to_owned(),
            architecture: "x64".to_owned(),
            environment: HashMap::new(),
            resolve_executable: Arc::new(|_, _, _| None),
        }),
        clock: Arc::new(move || start + Duration::from_secs(seconds.load(Ordering::SeqCst))),
    };
    SourceControlProviderRegistry::with_providers(services, vec![registration])
}

/// What the `glab` of the recording answered: it knows one merge request, and is signed in to one
/// server of its own once `signed_in` says so.
#[derive(Default)]
struct Glab {
    signed_in: Arc<AtomicBool>,
    seconds: Arc<AtomicU64>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Glab {
    async fn registry(&self, origin: &str) -> SourceControlProviderRegistry {
        let (signed_in, asked) = (Arc::clone(&self.signed_in), Arc::clone(&self.asked));
        let mut host = ProbeHost::versions(|_| None);
        host.remotes = json!({ "remotes": [{ "name": "origin", "url": origin }] });
        host.run = Arc::new(move |input| {
            assert_eq!(input.command, "glab");
            let asked_for = input.args.join(" ");
            let mut answer = output(String::new());
            match asked_for.as_str() {
                "mr view --output json -- 42" => MERGE_REQUEST.clone_into(&mut answer.stdout),
                "auth status --hostname git.example.internal" => {
                    if signed_in.load(Ordering::SeqCst) {
                        SIGNED_IN.clone_into(&mut answer.stderr);
                    } else {
                        SIGNED_OUT.clone_into(&mut answer.stderr);
                        answer.exit_code = json!(1);
                    }
                }
                other => panic!("glab {other}"),
            }
            asked.lock().unwrap().push(asked_for);
            Box::pin(std::future::ready(Ok(answer)))
        });
        let host = Arc::new(host);
        let definitions = built_in_source_control_definitions().unwrap();
        let definition = definitions.find("gitlab").unwrap().definition().clone();
        let services = SourceControlDriverServices {
            host: Arc::clone(&host) as _,
        };
        let instance = (gitlab::driver(definition).make)(services).await;
        let registration = SourceControlProviderRegistration {
            kind: "gitlab".to_owned(),
            provider: instance.source_control,
            discovery: instance.discovery,
        };
        registry_of(host, registration, Arc::clone(&self.seconds))
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

const MERGE_REQUEST: &str = r#"{"iid":42,"title":" Fix it ","web_url":"https://gitlab.com/o/r/-/merge_requests/42","target_branch":"main","source_branch":"fix/it","state":"opened","draft":false,"updated_at":"2026-06-21T00:00:00.000Z","source_project_id":7,"target_project_id":7}
"#;
const SIGNED_IN: &str = "git.example.internal
  ✓ Logged in to git.example.internal as octocat (config.yml)
";
const SIGNED_OUT: &str =
    "x git.example.internal has not been authenticated with glab. Run glab auth login\n";

fn pull_request() -> ChangeRequest {
    ChangeRequest {
        provider: "github".to_owned(),
        number: 42,
        title: " Fix it ".to_owned(),
        url: "https://github.com/o/r/pull/42".to_owned(),
        base_ref_name: " main\n".to_owned(),
        // Git allows this space in a name, so it is not trimmed.
        head_ref_name: "fix\u{a0}".to_owned(),
        head_sha: Some("abc".to_owned()),
        state: "merged".to_owned(),
        is_draft: Some(false),
        ..Default::default()
    }
}

struct Repositories {
    root: String,
    _folder: tempfile::TempDir,
}

impl Repositories {
    fn new() -> Self {
        let (folder, root) = temp_directory("resolve-pull-request-");
        std::fs::create_dir_all(Path::new(&root).join("repos/plain")).unwrap();
        for name in ["norem", "gitlab", "self"] {
            let repository = Path::new(&root).join("repos").join(name);
            std::fs::create_dir_all(&repository).unwrap();
            git(&repository, &["init", "--initial-branch=main"]);
        }
        Self {
            root,
            _folder: folder,
        }
    }

    fn repository(&self) -> String {
        native(format!("{}/repos/norem", self.root))
    }

    /// The recorded cases whose name starts with `prefix`, in these folders.
    fn recorded(&self, prefix: &str) -> Vec<Value> {
        let recorded =
            include_str!("../../../../fixtures/golden/git.resolvePullRequest/node.ndjson");
        let root = serde_json::to_string(&self.root).unwrap();
        let recorded = recorded.replace("<root>", root.trim_matches('"'));
        let cases = (recorded.lines()).map(|line| serde_json::from_str(line).unwrap());
        cases
            .filter(|case: &Value| case["name"].as_str().unwrap().starts_with(prefix))
            .collect()
    }
}

async fn resolve(
    registry: &SourceControlProviderRegistry,
    payload: Value,
) -> Result<Value, Failure> {
    let input = ResolvePullRequestInput::read(&payload).expect("payload");
    resolve_pull_request(&crate::vcs_driver_registry::layer(), registry, input, false).await
}

#[tokio::test]
async fn answers_the_recorded_requests_as_node_does() {
    let repositories = Repositories::new();
    let failed = ["resolve.no", "resolve.missing"].map(|prefix| repositories.recorded(prefix));
    let failed = failed.concat();
    assert_eq!(failed.len(), 4);
    for case in failed {
        let github = GitHub {
            answer: Ok(pull_request()),
            asked: Arc::default(),
        };
        let answer = resolve(&registry(json!([]), github), case["payload"].clone()).await;
        let Err(Failure::Fail(error)) = answer else {
            panic!("{}: {answer:?}", case["name"]);
        };
        let answer = json!({
            "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
        });
        assert_eq!(answer, case["exit"], "{}", case["name"]);
    }
}

#[tokio::test]
async fn answers_a_recorded_merge_request_as_node_does() {
    let repositories = Repositories::new();
    let cases = repositories.recorded("resolve.gitlab");
    let [case] = cases.as_slice() else {
        panic!("one case is recorded: {cases:?}");
    };
    let glab = Glab::default();
    let registry = glab.registry("https://gitlab.com/o/r.git").await;

    let answer = resolve(&registry, case["payload"].clone()).await;

    assert_eq!(answer.as_ref(), Ok(&case["exit"]["ok"]));
    assert_eq!(glab.asked(), ["mr view --output json -- 42"]);
}

/// Node was asked signed out, again after `glab` signed in, and once more after a rescan, which
/// `server.discoverSourceControl` is and ortresd does not see.
#[tokio::test]
async fn leaves_a_server_nobody_claimed_to_node_whose_rescan_forgets_it() {
    let repositories = Repositories::new();
    let cases = repositories.recorded("resolve.selfHosted.");
    let [signed_out, signed_in, rescanned] = cases.as_slice() else {
        panic!("three cases are recorded: {cases:?}");
    };
    let glab = Glab::default();
    let origin = "https://git.example.internal/o/r.git";
    let registry = glab.registry(origin).await;
    let to_node = || Err(hand_back_because(HandBack::Unsupported));
    let ask = "auth status --hostname git.example.internal";

    assert!(signed_out["exit"]["err"].is_object());
    let answer = resolve(&registry, signed_out["payload"].clone()).await;
    assert_eq!(answer, to_node());
    assert_eq!(glab.asked(), [ask]);

    glab.signed_in.store(true, Ordering::SeqCst);
    for case in [signed_in, rescanned] {
        // Past the seconds a checkout's remotes are remembered, within the minute of its server.
        glab.seconds.fetch_add(6, Ordering::SeqCst);
        let answer = resolve(&registry, case["payload"].clone()).await;
        assert_eq!(answer, to_node(), "{}", case["name"]);
    }
    // ortresd never asked again, so its own answer to the last would have been the first one.
    assert_eq!(glab.asked(), [""; 0]);
    let found = &rescanned["exit"]["ok"];
    assert!(found.is_object());

    // Claimed from the start, the server is ortresd's to answer.
    let registry = glab.registry(origin).await;
    let answer = resolve(&registry, rescanned["payload"].clone()).await;
    assert_eq!(answer.as_ref(), Ok(found));
    assert_eq!(glab.asked(), [ask, "mr view --output json -- 42"]);
}

#[tokio::test]
async fn tells_the_pull_request_of_the_origins_host_as_a_users_action() {
    let repositories = Repositories::new();
    let asked = Arc::default();
    let github = GitHub {
        answer: Ok(pull_request()),
        asked: Arc::clone(&asked),
    };
    let registry = registry(
        json!([{ "name": "origin", "url": "https://user:secret@github.com/o/r.git" }]),
        github,
    );
    for reference in ["#42", " 42 ", "#4x", "https://github.com/o/r/pull/42"] {
        let payload = json!({ "cwd": repositories.repository(), "reference": reference });
        assert_eq!(
            resolve(&registry, payload).await,
            Ok(json!({ "pullRequest": {
                "number": 42,
                "title": "Fix it",
                "url": "https://github.com/o/r/pull/42",
                "baseBranch": "main",
                "headBranch": "fix\u{a0}",
                "state": "merged",
            } }))
        );
    }
    let asked: Vec<_> = asked.lock().unwrap().clone();
    let expected = ["42", "42", "#4x", "https://github.com/o/r/pull/42"];
    assert_eq!(
        asked,
        expected.map(|reference| (reference.to_owned(), true))
    );
}

/// The causes as the providers of `ortres-forge` write them, and what Node sends for each.
fn told_causes() -> Vec<(Option<String>, Option<Value>)> {
    let exit = json!({
        "_tag": "VcsProcessExitError",
        "operation": "GitLabCli.execute",
        "command": "glab",
        "cwd": "/repo",
        "argumentCount": 4,
        "exitCode": 1,
        "detail": "Merge request not found.",
        "failureKind": "not-found",
        "retryable": false,
        "stderrLength": 12,
        "stderrTruncated": false,
    });
    let not_found = "GitLab CLI failed in execute: Merge request 42 was not found. Check the MR number or URL and try again.";
    let git_lab = error_cause(
        "GitLabMergeRequestNotFoundError",
        not_found,
        Some(&Value::String(exit.to_string())),
    );
    let missing = json!({
        "_tag": "VcsProcessSpawnError",
        "operation": "OriginCli.execute",
        "command": "origin",
        "cwd": "/repo",
        "argumentCount": 2,
        "cause": {
            "_tag": "PlatformError",
            "reason": { "_tag": "NotFound", "module": "ChildProcess", "method": "spawn" },
            "message": "NotFound: ChildProcess.spawn (origin api)",
        },
    });
    let unavailable = "Cursor Origin failed in getChangeRequest: Cursor Origin is not installed.";
    let origin = error_cause("OriginCliError", unavailable, Some(&missing));
    let forgejo = json!({
        "_tag": "ForgejoCliError",
        "command": "fj",
        "cwd": "/repo",
        "detail": "Forgejo pull request not found.",
        "reason": "not-found",
    });
    vec![
        (
            Some(
                json!({ "_tag": "Error", "message": "The pull request does not exist." })
                    .to_string(),
            ),
            Some(json!({ "name": "Error", "message": "The pull request does not exist." })),
        ),
        (
            Some(git_lab),
            Some(json!({
                "name": "GitLabMergeRequestNotFoundError",
                "message": not_found,
                "cause": {
                    "name": "VcsProcessExitError",
                    "message": "VCS process failed in GitLabCli.execute: glab (/repo) exited with 1 - Merge request not found.",
                },
            })),
        ),
        (
            Some(origin),
            Some(json!({
                "name": "OriginCliError",
                "message": unavailable,
                "cause": {
                    "name": "VcsProcessSpawnError",
                    "message": "VCS process failed to spawn in OriginCli.execute: origin (/repo)",
                    "cause": {
                        "name": "PlatformError",
                        "message": "NotFound: ChildProcess.spawn (origin api)",
                    },
                },
            })),
        ),
        (
            Some(forgejo.to_string()),
            Some(json!({ "name": "ForgejoCliError", "message": "" })),
        ),
        (
            Some("expected value at line 1".to_owned()),
            Some(json!({ "name": "Error", "message": "expected value at line 1" })),
        ),
        (None, None),
    ]
}

#[tokio::test]
async fn a_failed_read_tells_its_causes_by_name_and_message_only() {
    let repositories = Repositories::new();
    for (cause, told) in told_causes() {
        let github = GitHub {
            answer: Err(SourceControlProviderError {
                provider: "github".to_owned(),
                operation: "getChangeRequest".to_owned(),
                cwd: repositories.repository(),
                command: Some("gh".to_owned()),
                repository: None,
                reference: Some("42".to_owned()),
                detail: "Pull request not found.".to_owned(),
                cause,
            }),
            asked: Arc::default(),
        };
        let registry = registry(
            json!([{ "name": "origin", "url": "https://user:secret@github.com/o/r.git" }]),
            github,
        );
        let payload = json!({ "cwd": repositories.repository(), "reference": "42" });
        let mut expected = json!({
            "_tag": "SourceControlProviderError",
            "provider": "github",
            "operation": "getChangeRequest",
            "cwd": repositories.repository(),
            "command": "gh",
            "reference": "42",
            "detail": "Pull request not found.",
        });
        if let Some(told) = told {
            expected["cause"] = told;
        }
        assert_eq!(
            resolve(&registry, payload).await,
            Err(Failure::Fail(expected))
        );
    }
}

#[test]
fn refuses_what_node_refuses() {
    for payload in [
        json!({ "cwd": "/repo" }),
        json!({ "cwd": "/repo", "reference": " " }),
        json!({ "cwd": "\n", "reference": "1" }),
        json!({ "cwd": "/repo", "reference": 1 }),
    ] {
        assert_eq!(ResolvePullRequestInput::read(&payload), None, "{payload}");
    }
}
