#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::FutureExt;
use serde_json::json;
use tokio::sync::watch;

use super::*;
use crate::forge::source_control_core::server_discovery::{
    ProviderAuthInput, SourceControlApiDiscoverySpec, SourceControlCliDiscoverySpec,
    SourceControlManagedCliDiscoverySpec, SourceControlProviderAuth,
    SourceControlProviderAuthStatus, provider_auth,
};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::server_source_control_provider::SourceControlProviderInfo;
use crate::source_control::test_drivers::SilentProvider;
use crate::source_control::test_host::{ProbeHost, output};

type Run = Arc<
    dyn Fn(
            SourceControlProcessInput,
        ) -> BoxFuture<'static, Result<SourceControlProcessOutput, Value>>
        + Send
        + Sync,
>;

fn answers(stdout: impl Fn(&SourceControlProcessInput) -> String + Send + Sync + 'static) -> Run {
    Arc::new(move |input| {
        let answer = Ok(output(stdout(&input)));
        Box::pin(std::future::ready(answer))
    })
}

fn signed_in_to(host: &'static str) -> Run {
    answers(move |_| format!("  ✓ Logged in to {host} as user\n"))
}

fn auth(status: SourceControlProviderAuthStatus) -> SourceControlProviderAuth {
    provider_auth(ProviderAuthInput::new(status))
}

/// A host CLI that claims every server it is signed in to, as `glab` does.
fn claiming_cli(claims: &'static str, signed_in: Arc<AtomicBool>) -> SourceControlCliDiscoverySpec {
    SourceControlCliDiscoverySpec {
        kind: claims.to_owned(),
        label: claims.to_owned(),
        install_hint: format!("Install {claims}."),
        executable: format!("{claims}-cli"),
        version_args: vec!["--version".to_owned()],
        auth_args: vec!["auth".to_owned(), "status".to_owned()],
        auth_retry_args: None,
        probe_env: None,
        remote_refinement_args: Some(Arc::new(|context| {
            ["auth", "status", "--hostname", &context.provider.name]
                .map(str::to_owned)
                .to_vec()
        })),
        probe_timeout_ms: None,
        parse_auth: Arc::new(move |_| {
            auth(if signed_in.load(Ordering::SeqCst) {
                SourceControlProviderAuthStatus::Authenticated
            } else {
                SourceControlProviderAuthStatus::Unauthenticated
            })
        }),
        refine_unknown_remote: Some(Arc::new(move |input| {
            let logged_in = format!("Logged in to {}", input.context.provider.name);
            Some(
                input
                    .auth
                    .stdout
                    .contains(&logged_in)
                    .then(|| SourceControlProviderInfo {
                        kind: claims.to_owned(),
                        name: format!("{claims} Self-Hosted"),
                        base_url: input.context.provider.base_url.clone(),
                    }),
            )
        })),
    }
}

fn gitlab_cli() -> SourceControlProviderDiscoverySpec {
    SourceControlProviderDiscoverySpec::Cli(claiming_cli("gitlab", Arc::default()))
}

type Refine = Arc<
    dyn Fn(SourceControlProviderContext) -> Result<Option<SourceControlProviderInfo>, Value>
        + Send
        + Sync,
>;

fn managed_github(refine: Refine) -> SourceControlProviderDiscoverySpec {
    SourceControlProviderDiscoverySpec::ManagedCli(SourceControlManagedCliDiscoverySpec {
        kind: "github".to_owned(),
        label: "github".to_owned(),
        install_hint: "Install github.".to_owned(),
        probe: Arc::new(|_| Box::pin(std::future::pending())),
        refine_unknown_remote: Arc::new(move |_, context| {
            let answer = refine(context);
            Box::pin(std::future::ready(answer))
        }),
    })
}

fn github_info(context: &SourceControlProviderContext) -> SourceControlProviderInfo {
    SourceControlProviderInfo {
        kind: "github".to_owned(),
        name: "GitHub".to_owned(),
        base_url: context.provider.base_url.clone(),
    }
}

/// Only GitHub and GitLab read linked subjects, as in production.
const PROVIDERS: [(&str, Option<&str>); 5] = [
    ("github", Some("github")),
    ("gitlab", Some("gitlab")),
    ("forgejo", None),
    ("bitbucket", None),
    ("azure-devops", None),
];

fn registry(
    remotes: &[(&str, &str)],
    discovery: Vec<SourceControlProviderDiscoverySpec>,
    run: Run,
) -> SourceControlProviderRegistry {
    registry_at(remotes, discovery, run, Arc::default())
}

/// A registry whose clock reads `elapsed` seconds past its start.
fn registry_at(
    remotes: &[(&str, &str)],
    discovery: Vec<SourceControlProviderDiscoverySpec>,
    run: Run,
    elapsed: Arc<AtomicUsize>,
) -> SourceControlProviderRegistry {
    registry_over(remotes, discovery, run, elapsed, Arc::default())
}

fn registry_over(
    remotes: &[(&str, &str)],
    discovery: Vec<SourceControlProviderDiscoverySpec>,
    run: Run,
    elapsed: Arc<AtomicUsize>,
    settings: Arc<Mutex<Value>>,
) -> SourceControlProviderRegistry {
    let start = Instant::now();
    let remotes: Vec<Value> = remotes
        .iter()
        .map(|(name, url)| json!({ "name": name, "url": url }))
        .collect();
    let registrations = PROVIDERS
        .iter()
        .map(|(kind, link)| SourceControlProviderRegistration {
            kind: (*kind).to_owned(),
            provider: Arc::new(SilentProvider {
                kind: (*kind).to_owned(),
                link: *link,
            }),
            discovery: discovery
                .iter()
                .find(|spec| spec_kind(spec) == *kind)
                .cloned()
                .unwrap_or_else(|| {
                    SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
                        kind: (*kind).to_owned(),
                        label: (*kind).to_owned(),
                        install_hint: "unused".to_owned(),
                        probe_auth: Arc::new(|| {
                            Box::pin(std::future::ready(auth(
                                SourceControlProviderAuthStatus::Unknown,
                            )))
                        }),
                    })
                }),
        })
        .collect();
    SourceControlProviderRegistry::with_providers(
        SourceControlProviderRegistryServices {
            clock: Arc::new(move || {
                start + Duration::from_secs(elapsed.load(Ordering::SeqCst) as u64)
            }),
            cwd: "/server".to_owned(),
            host: Arc::new(ProbeHost {
                run,
                remotes: json!({ "remotes": remotes }),
                settings,
            }),
            definitions: Arc::new(built_in_source_control_definitions().expect("definitions")),
            host_services: Arc::new(|| HostServices {
                platform: "linux".to_owned(),
                architecture: "x64".to_owned(),
                environment: HashMap::new(),
                resolve_executable: Arc::new(|command, _, _| Some(format!("/usr/bin/{command}"))),
            }),
        },
        registrations,
    )
}

fn spec_kind(spec: &SourceControlProviderDiscoverySpec) -> &str {
    match spec {
        SourceControlProviderDiscoverySpec::Cli(spec) => &spec.kind,
        SourceControlProviderDiscoverySpec::ManagedCli(spec) => &spec.kind,
        SourceControlProviderDiscoverySpec::Api(spec) => &spec.kind,
    }
}

fn silent() -> Run {
    answers(|_| String::new())
}

#[tokio::test]
async fn routes_an_unknown_remote_to_the_integration_that_claims_its_server() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&asked);
    let run = answers(move |input| {
        record
            .lock()
            .expect("lock")
            .push(format!("{} {}", input.command, input.args.join(" ")));
        "  ✓ Logged in to self-hosted.example.test as user\n".to_owned()
    });
    let registry = registry(
        &[("origin", "git@self-hosted.example.test:group/project.git")],
        vec![gitlab_cli()],
        run,
    );

    let handle = registry
        .resolve_handle("/repo", None)
        .await
        .expect("handle");

    assert_eq!(handle.provider.kind(), "gitlab");
    assert_eq!(
        handle.context.expect("context").provider,
        SourceControlProviderInfo {
            kind: "gitlab".to_owned(),
            name: "gitlab Self-Hosted".to_owned(),
            base_url: "https://self-hosted.example.test".to_owned(),
        }
    );
    assert_eq!(
        *asked.lock().expect("lock"),
        ["gitlab-cli auth status --hostname self-hosted.example.test"]
    );
}

#[tokio::test]
async fn leaves_a_remote_no_integration_claims_unknown() {
    let registry = registry(
        &[("origin", "git@code.example.test:team/project.git")],
        vec![gitlab_cli()],
        silent(),
    );
    let handle = registry
        .resolve_handle("/repo", None)
        .await
        .expect("handle");
    assert_eq!(handle.provider.kind(), "unknown");
    assert_eq!(
        handle.context.expect("context").provider.base_url,
        "https://code.example.test"
    );
}

#[tokio::test]
async fn reads_the_host_of_an_ssh_remote_that_leaves_its_user_to_ssh_config() {
    for (url, expected) in [
        ("github.com:team/project.git", "github"),
        ("gitlab.com:team/project.git", "gitlab"),
        ("bitbucket.org:team/project.git", "bitbucket"),
        ("code.example.test:team/project.git", "unknown"),
    ] {
        let registry = registry(&[("origin", url)], vec![gitlab_cli()], silent());
        let handle = registry
            .resolve_handle("/repo", None)
            .await
            .expect("handle");
        assert_eq!(handle.provider.kind(), expected, "{url}");
        assert_eq!(handle.context.expect("context").remote_url, url);
    }
}

fn unknown_context(name: &str, base_url: &str, remote_url: &str) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: "unknown".to_owned(),
            name: name.to_owned(),
            base_url: base_url.to_owned(),
        },
        remote_name: "origin".to_owned(),
        remote_url: remote_url.to_owned(),
        requested_host: None,
    }
}

#[tokio::test]
async fn refines_the_caller_selected_remote() {
    let registry = registry(
        &[("origin", "git@github.com:fork/project.git")],
        vec![gitlab_cli()],
        signed_in_to("self-hosted.example.test"),
    );
    let context = SourceControlProviderContext {
        remote_name: "upstream".to_owned(),
        ..unknown_context(
            "self-hosted.example.test",
            "https://self-hosted.example.test",
            "https://self-hosted.example.test/group/project.git",
        )
    };

    let handle = registry
        .resolve_handle("/repo", Some(context))
        .await
        .expect("handle");

    let context = handle.context.expect("context");
    assert_eq!(context.provider.kind, "gitlab");
    assert_eq!(context.remote_name, "upstream");
}

#[tokio::test]
async fn falls_back_to_a_non_origin_remote_when_origin_is_not_configured() {
    let registry = registry(
        &[("upstream", "https://dev.azure.com/acme/project/_git/repo")],
        vec![gitlab_cli()],
        silent(),
    );
    let provider = registry.resolve("/repo").await.expect("provider");
    assert_eq!(provider.kind(), "azure-devops");
}

#[tokio::test]
async fn routes_linked_subjects_to_the_host_that_serves_them() {
    let registry = registry(
        &[("origin", "https://github.com/unrelated/checkout.git")],
        vec![gitlab_cli()],
        silent(),
    );
    let link =
        |url: &str| registry.resolve_link("/unrelated", &reqwest::Url::parse(url).expect("url"));
    for (url, host) in [
        ("https://github.com/team/project/issues/1", "github"),
        (
            "https://gitlab.com/team/sub/project/-/merge_requests/2",
            "gitlab",
        ),
    ] {
        let subject = link(url).expect("reads links").await.expect("subject");
        assert_eq!(subject.title, format!("{host} subject"));
    }
    for url in [
        "https://example.test/team/project/issues/1",
        "https://codeberg.org/team/project/issues/1",
        "https://bitbucket.org/team/project/pull-requests/1",
        "https://dev.azure.com/org/project/_git/repo/pullrequest/1",
        "http://github.com/team/project/issues/1",
        "https://user:secret@github.com/team/project/issues/1",
    ] {
        assert!(link(url).is_none(), "{url}");
    }
}

#[tokio::test]
async fn does_not_refine_a_context_whose_server_address_is_empty() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let remote_url = "git@githubenterprise.dev.example.com:team/workspace.git";
    let registry = registry(
        &[("origin", remote_url)],
        vec![managed_github(Arc::new(move |context| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok((!context.provider.base_url.is_empty()).then(|| github_info(&context)))
        }))],
        silent(),
    );
    let context = unknown_context("Unknown", "", remote_url);
    let handle = registry
        .resolve_handle("/repo", Some(context.clone()))
        .await
        .expect("handle");
    assert_eq!(handle.context, Some(context));

    let resolved = registry
        .resolve_handle("/repo", None)
        .await
        .expect("handle");
    assert_eq!(resolved.provider.kind(), "github");
    assert_eq!(
        resolved.context.expect("context").provider.base_url,
        "https://githubenterprise.dev.example.com"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

async fn resolve_unknown(registry: &SourceControlProviderRegistry, repository: &str) -> String {
    let context = unknown_context(
        "git.example.internal",
        "https://git.example.internal",
        &format!("git@Git.Example.Internal:team/{repository}.git"),
    );
    let handle = registry
        .resolve_handle(&format!("/{repository}"), Some(context))
        .await
        .expect("handle");
    handle.provider.kind().to_owned()
}

#[tokio::test]
async fn asks_once_for_every_checkout_of_a_server_no_integration_claims() {
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let (release, released) = watch::channel(false);
    let record = Arc::clone(&asked);
    let run: Run = Arc::new(move |input| {
        record
            .lock()
            .expect("lock")
            .push(format!("{} {}", input.command, input.args.join(" ")));
        let mut released = released.clone();
        async move {
            let _ = released.wait_for(|released| *released).await;
            Err(json!({
                "_tag": "VcsProcessSpawnError",
                "cause": { "reason": { "_tag": "NotFound", "module": "ChildProcess" } },
            }))
        }
        .boxed()
    });
    let managed = Arc::clone(&asked);
    let elapsed = Arc::new(AtomicUsize::new(0));
    let registry = registry_at(
        &[],
        vec![
            gitlab_cli(),
            managed_github(Arc::new(move |context| {
                managed
                    .lock()
                    .expect("lock")
                    .push(format!("managed {}", context.provider.name));
                Ok(None)
            })),
        ],
        run,
        Arc::clone(&elapsed),
    );

    let (kinds, ()) = tokio::join!(
        join_all(["a", "b", "c"].map(|repository| resolve_unknown(&registry, repository))),
        async {
            release.send_replace(true);
        }
    );
    resolve_unknown(&registry, "d").await;
    assert_eq!(kinds, ["unknown", "unknown", "unknown"]);
    let once = asked.lock().expect("lock").clone();
    let mut sorted = once.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "gitlab-cli auth status --hostname git.example.internal",
            "managed git.example.internal",
        ]
    );

    elapsed.fetch_add(59, Ordering::SeqCst);
    join_all(["a", "b", "e"].map(|repository| resolve_unknown(&registry, repository))).await;
    assert_eq!(*asked.lock().expect("lock"), once);

    // The next minute costs one check for the server, not one for each project on it.
    elapsed.fetch_add(1, Ordering::SeqCst);
    join_all(["a", "b", "e"].map(|repository| resolve_unknown(&registry, repository))).await;
    assert_eq!(*asked.lock().expect("lock"), [once.clone(), once].concat());
}

#[tokio::test]
async fn sees_a_sign_in_a_minute_after_nobody_claimed_the_server() {
    let signed_in = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicUsize::new(0));
    let (claims, count) = (Arc::clone(&signed_in), Arc::clone(&checks));
    let elapsed = Arc::new(AtomicUsize::new(0));
    let registry = registry_at(
        &[],
        vec![managed_github(Arc::new(move |context| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(claims.load(Ordering::SeqCst).then(|| github_info(&context)))
        }))],
        silent(),
        Arc::clone(&elapsed),
    );
    assert_eq!(resolve_unknown(&registry, "a").await, "unknown");
    signed_in.store(true, Ordering::SeqCst);
    elapsed.fetch_add(59, Ordering::SeqCst);
    assert_eq!(resolve_unknown(&registry, "a").await, "unknown");
    elapsed.fetch_add(1, Ordering::SeqCst);
    assert_eq!(resolve_unknown(&registry, "a").await, "github");
    assert_eq!(checks.load(Ordering::SeqCst), 2);

    // A server that was claimed is not asked about again for an hour.
    elapsed.fetch_add(60 * 60 - 1, Ordering::SeqCst);
    assert_eq!(resolve_unknown(&registry, "b").await, "github");
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    elapsed.fetch_add(1, Ordering::SeqCst);
    assert_eq!(resolve_unknown(&registry, "b").await, "github");
    assert_eq!(checks.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn asks_again_after_a_check_that_could_not_answer() {
    let asks = Arc::new(AtomicUsize::new(0));
    let managed_asks = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asks);
    let run: Run = Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        let timeout = Err(json!({ "_tag": "VcsProcessTimeoutError", "timeoutMs": 1 }));
        Box::pin(std::future::ready(timeout))
    });
    let managed = Arc::clone(&managed_asks);
    let registry = registry(
        &[],
        vec![
            gitlab_cli(),
            managed_github(Arc::new(move |_| {
                managed.fetch_add(1, Ordering::SeqCst);
                Err(json!({ "_tag": "NotAnswered" }))
            })),
        ],
        run,
    );
    resolve_unknown(&registry, "a").await;
    resolve_unknown(&registry, "b").await;
    assert_eq!(asks.load(Ordering::SeqCst), 2);
    assert_eq!(managed_asks.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn asks_again_once_the_saved_settings_differ() {
    let claims = Arc::new(AtomicBool::new(false));
    let claiming = Arc::clone(&claims);
    let settings = Arc::new(Mutex::new(json!({ "token": "first" })));
    let registry = registry_over(
        &[],
        vec![managed_github(Arc::new(move |context| {
            Ok(claiming
                .load(Ordering::SeqCst)
                .then(|| github_info(&context)))
        }))],
        silent(),
        Arc::default(),
        Arc::clone(&settings),
    );
    assert_eq!(resolve_unknown(&registry, "a").await, "unknown");
    claims.store(true, Ordering::SeqCst);
    assert_eq!(resolve_unknown(&registry, "b").await, "unknown");

    *settings.lock().expect("settings") = json!({ "token": "second" });
    assert_eq!(resolve_unknown(&registry, "c").await, "github");
}

#[tokio::test]
async fn refines_an_identity_by_the_first_provider_that_changes_it() {
    let registry = Arc::new(registry(
        &[],
        vec![gitlab_cli()],
        signed_in_to("self-hosted.example.test"),
    ));
    let refined = registry
        .refine_repository_identity(RepositoryIdentity::default())
        .await
        .expect("identity");
    assert_eq!(refined.display_name.as_deref(), Some("forgejo saw gitlab"));
}

#[tokio::test]
async fn asks_again_once_settings_change() {
    let claims = Arc::new(AtomicBool::new(false));
    let claiming = Arc::clone(&claims);
    let registry = registry(
        &[],
        vec![managed_github(Arc::new(move |context| {
            Ok(claiming
                .load(Ordering::SeqCst)
                .then(|| github_info(&context)))
        }))],
        silent(),
    );
    assert_eq!(resolve_unknown(&registry, "a").await, "unknown");
    claims.store(true, Ordering::SeqCst);
    assert_eq!(resolve_unknown(&registry, "b").await, "unknown");

    registry.lookups.settings_changed();
    assert_eq!(resolve_unknown(&registry, "c").await, "github");
}

#[tokio::test]
async fn asks_again_once_discovery_finds_a_new_sign_in_not_on_every_discovery() {
    let signed_in = Arc::new(AtomicBool::new(false));
    let refinements = Arc::new(AtomicUsize::new(0));
    let (state, count) = (Arc::clone(&signed_in), Arc::clone(&refinements));
    let run = answers(move |input| {
        if input.args.iter().any(|arg| arg == "--hostname") {
            count.fetch_add(1, Ordering::SeqCst);
        }
        if state.load(Ordering::SeqCst) {
            "  ✓ Logged in to git.example.internal as user\n".to_owned()
        } else {
            String::new()
        }
    });
    let registry = registry(
        &[],
        vec![SourceControlProviderDiscoverySpec::Cli(claiming_cli(
            "gitlab",
            Arc::clone(&signed_in),
        ))],
        run,
    );
    assert!(!registry.discover().await.1);
    assert_eq!(resolve_unknown(&registry, "a").await, "unknown");
    assert!(!registry.discover().await.1);
    assert_eq!(resolve_unknown(&registry, "b").await, "unknown");
    assert_eq!(refinements.load(Ordering::SeqCst), 1);

    signed_in.store(true, Ordering::SeqCst);
    assert!(registry.discover().await.1);
    assert_eq!(resolve_unknown(&registry, "c").await, "gitlab");
    assert_eq!(refinements.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn answers_discovery_without_waiting_on_a_hosting_api_that_stalls() {
    let stalled = SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
        kind: "bitbucket".to_owned(),
        label: "Bitbucket".to_owned(),
        install_hint: "unused".to_owned(),
        probe_auth: Arc::new(|| Box::pin(std::future::pending())),
    });
    let registry = registry(&[], vec![gitlab_cli(), stalled], silent());
    let (items, _) = registry.discover().await;
    let item = |kind: &str| {
        items
            .iter()
            .find(|item| item.kind == kind)
            .expect("discovered")
    };
    assert_eq!(item("bitbucket").status, "available");
    assert_eq!(
        item("bitbucket").auth.status,
        SourceControlProviderAuthStatus::Unknown
    );
    assert_eq!(item("gitlab").status, "available");
}

#[test]
fn keys_a_server_without_the_repository_path() {
    assert_eq!(server_of_remote("git@host:team/a.git"), "git@host:");
    assert_eq!(
        server_of_remote("https://host/group/project.git"),
        "https://host/"
    );
    assert_eq!(server_of_remote("https://host/repo"), "https://host/repo");
}
