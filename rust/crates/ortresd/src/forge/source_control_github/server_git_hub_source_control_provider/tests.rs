#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io;
use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::shared_definition::HostAccountChoice;
use crate::forge::source_control_github::server_git_hub_cli_process::{GhFileSystem, GhRun};
use crate::forge::source_control_github::server_git_hub_credentials::BoxFuture as SettingsFuture;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubApiAuthenticationError;
use crate::server_source_control_host::SourceControlProcessOutput;

struct Settings(Value);

impl HostSettings for Settings {
    fn get(&self) -> SettingsFuture<'_, Result<Value, Value>> {
        let settings = self.0.clone();
        Box::pin(async move { Ok(settings) })
    }
    fn get_with_secrets(&self, _kind: String) -> SettingsFuture<'_, Result<Value, Value>> {
        self.get()
    }
    fn update(&self, _patch: Value) -> SettingsFuture<'_, Result<Value, Value>> {
        self.get()
    }
}

struct NoFiles;

impl GhFileSystem for NoFiles {
    fn exists(&self, _path: &str) -> io::Result<bool> {
        Ok(false)
    }
    fn read_file_string(&self, _path: &str) -> io::Result<String> {
        Err(io::ErrorKind::NotFound.into())
    }
}

type Credential = dyn Fn(&str) -> Result<(), GitHubApiError> + Send + Sync;
type Rest = dyn Fn(&GitHubRestInput) -> Result<String, GitHubApiError> + Send + Sync;

/// Records what it is asked: a host for a credential, a host and a path for a request.
struct Api {
    asked: Arc<Mutex<Vec<String>>>,
    credential: Box<Credential>,
    rest: Box<Rest>,
}

impl DiscoveryRest for Api {
    fn rest(
        &self,
        input: GitHubRestInput,
    ) -> BoxFuture<'_, Result<GitHubRestResponse, GitHubApiError>> {
        let asked = format!("{} {}", input.host, input.path);
        self.asked.lock().unwrap().push(asked);
        let answer = (self.rest)(&input).map(|body| GitHubRestResponse {
            status: 200,
            headers: HashMap::new(),
            body,
            truncated: false,
            invalid_utf8: false,
        });
        Box::pin(async move { answer })
    }

    fn credential(&self, host: String) -> BoxFuture<'_, Result<(), GitHubApiError>> {
        self.asked.lock().unwrap().push(host.clone());
        let answer = (self.credential)(&host);
        Box::pin(async move { answer })
    }
}

fn output(stdout: &str, exit_code: i64) -> SourceControlProcessOutput {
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

struct Scenario {
    settings: Value,
    environment: HashMap<String, String>,
    app_sign_in_enabled: bool,
    credential: Box<Credential>,
    rest: Box<Rest>,
    gh: fn(&[String]) -> SourceControlProcessOutput,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            settings: json!({}),
            environment: HashMap::new(),
            app_sign_in_enabled: false,
            credential: Box::new(|host| panic!("no credential was expected for {host}")),
            rest: Box::new(|input| panic!("no request was expected to {}", input.host)),
            gh: |args| panic!("gh was not expected to run {args:?}"),
        }
    }
}

impl Scenario {
    fn build(
        self,
    ) -> (
        SourceControlManagedCliDiscoverySpec,
        Arc<Mutex<Vec<String>>>,
    ) {
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let gh = self.gh;
        let run: GhRun = Arc::new(move |input| {
            assert_eq!(input.command, "gh");
            assert_eq!(input.concurrency, Some(("gh".to_owned(), 4)));
            let answer = gh(&input.args);
            Box::pin(async move { Ok(answer) })
        });
        let discovery = make_discovery(DiscoveryServices {
            api: Arc::new(Api {
                asked: Arc::clone(&asked),
                credential: self.credential,
                rest: self.rest,
            }),
            settings: Arc::new(Settings(self.settings)),
            process: Arc::new(GhProcess {
                process: run,
                file_system: Arc::new(NoFiles),
                session_bus_address: None,
                platform: "linux".to_owned(),
                user_id: None,
            }),
            host: Arc::new(HostServices {
                platform: "linux".to_owned(),
                architecture: "x64".to_owned(),
                environment: self.environment,
                resolve_executable: Arc::new(|command, _, _| Some(format!("/usr/bin/{command}"))),
            }),
            app_sign_in_enabled: self.app_sign_in_enabled,
        });
        (discovery, asked)
    }
}

fn unknown_context(base_url: &str, remote_url: &str) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: "unknown".to_owned(),
            name: "Unknown".to_owned(),
            base_url: base_url.to_owned(),
        },
        remote_name: "origin".to_owned(),
        remote_url: remote_url.to_owned(),
        requested_host: None,
    }
}

const CUSTOM_REMOTE: &str = "git@code.example.test:team/project.git";

fn unavailable(error: GitHubCredentialUnavailableError) -> Result<(), GitHubApiError> {
    Err(GitHubApiError::CredentialUnavailable(error))
}

fn not_signed_in(host: &str) -> Result<(), GitHubApiError> {
    unavailable(GitHubCredentialUnavailableError::GitHubNotSignedInError {
        host: host.to_owned(),
        account: None,
    })
}

// gitHubDiscovery.test.ts:40
#[tokio::test]
async fn claims_a_custom_host_remote() {
    type Answer = fn(&str) -> Result<(), GitHubApiError>;
    let answers: [(Answer, bool); 3] = [
        (|_| Ok(()), true),
        (
            |host| {
                unavailable(GitHubCredentialUnavailableError::GitHubHostDisabledError {
                    host: host.to_owned(),
                })
            },
            true,
        ),
        (not_signed_in, false),
    ];
    for (credential, claimed) in answers {
        let (discovery, hosts) = Scenario {
            credential: Box::new(credential),
            ..Scenario::default()
        }
        .build();
        let context = unknown_context("https://code.example.test", CUSTOM_REMOTE);
        let provider = (discovery.refine_unknown_remote)("/repo".to_owned(), context).await;
        assert_eq!(
            provider,
            Ok(claimed.then(|| SourceControlProviderInfo {
                kind: "github".to_owned(),
                name: "GitHub Self-Hosted".to_owned(),
                base_url: "https://code.example.test".to_owned(),
            }))
        );
        assert_eq!(*hosts.lock().unwrap(), ["code.example.test"]);
    }
}

#[tokio::test]
async fn a_credential_that_could_not_be_read_is_no_answer() {
    let (discovery, _) = Scenario {
        credential: Box::new(|host| {
            unavailable(GitHubCredentialUnavailableError::GitHubCliFailedError {
                host: host.to_owned(),
                cause: Value::Null,
            })
        }),
        ..Scenario::default()
    }
    .build();
    let context = unknown_context("https://code.example.test", CUSTOM_REMOTE);
    let answer = (discovery.refine_unknown_remote)("/repo".to_owned(), context).await;
    assert_eq!(answer.unwrap_err()["_tag"], "GitHubCliFailedError");
}

// gitHubDiscovery.test.ts:74
#[tokio::test]
async fn asks_for_no_credential_when_the_identity_resolver_left_the_base_url_empty() {
    let (discovery, hosts) = Scenario {
        credential: Box::new(|_| Ok(())),
        ..Scenario::default()
    }
    .build();
    let context = unknown_context("", CUSTOM_REMOTE);
    let provider = (discovery.refine_unknown_remote)("/repo".to_owned(), context).await;
    assert_eq!(provider, Ok(None));
    assert!(hosts.lock().unwrap().is_empty());
}

// gitHubDiscovery.test.ts:90
#[tokio::test]
async fn recognizes_a_git_hub_ssh_alias() {
    for (host, remote_url) in [
        ("github-work", "git@github-work:team/project.git"),
        ("github-ci", "git@github-ci:team/project.git"),
        ("github-work", "ssh://git@github-work:22/team/project.git"),
        ("github.com-work", "git@github.com-work:team/project.git"),
    ] {
        let (discovery, _) = Scenario {
            credential: Box::new(|host| {
                if host == "github.com" {
                    Ok(())
                } else {
                    not_signed_in(host)
                }
            }),
            ..Scenario::default()
        }
        .build();
        let context = unknown_context(&format!("https://{host}"), remote_url);
        let provider = (discovery.refine_unknown_remote)("/repo".to_owned(), context).await;
        assert_eq!(
            provider,
            Ok(Some(SourceControlProviderInfo {
                kind: "github".to_owned(),
                name: "GitHub".to_owned(),
                base_url: "https://github.com".to_owned(),
            })),
            "{remote_url}"
        );
    }
}

fn octocat(avatar_url: Option<&str>) -> String {
    match avatar_url {
        Some(avatar_url) => json!({ "login": "octocat", "avatar_url": avatar_url }),
        None => json!({ "login": "octocat" }),
    }
    .to_string()
}

fn gh_token() -> HashMap<String, String> {
    HashMap::from([("GH_TOKEN".to_owned(), "environment-token".to_owned())])
}

fn saved_token(token: Value) -> Value {
    json!({ "sourceControlHosts": { "github": { "tokens": { "github.com": token } } } })
}

// gitHubDiscovery.test.ts:122
#[tokio::test]
async fn reports_the_saved_git_hub_token_instead_of_another_credential() {
    use SourceControlProviderAuthStatus::{Authenticated, Unauthenticated};
    for (token, status, detail) in [
        (
            json!("resolved-token"),
            Authenticated,
            "the token saved in Settings",
        ),
        (
            json!(""),
            Authenticated,
            "GH_TOKEN from the server environment",
        ),
        // getWithSecrets leaves a reference its secret provider could not read in place.
        (
            json!({ "provider": "vault", "reference": "op://v/gh" }),
            Unauthenticated,
            "secret provider \"vault\"",
        ),
    ] {
        let (discovery, asked) = Scenario {
            settings: saved_token(token),
            environment: gh_token(),
            rest: Box::new(|_| Ok(octocat(None))),
            gh: |_| output("", 1),
            ..Scenario::default()
        }
        .build();
        let item = (discovery.probe)("/repo".to_owned()).await;
        let authenticated = status == Authenticated;
        let requests: &[&str] = if authenticated {
            &["github.com user"]
        } else {
            &[]
        };
        assert_eq!(*asked.lock().unwrap(), requests);
        assert_eq!(item.auth.status, status);
        assert_eq!(
            item.auth.account.as_deref(),
            authenticated.then_some("octocat")
        );
        let said = item.auth.detail.unwrap();
        assert!(said.contains(detail), "{said}");
        assert_eq!(item.app_sign_in, None);
    }
}

fn gh_auth_status(args: &[String]) -> SourceControlProcessOutput {
    if !args.iter().any(|arg| arg == "auth") {
        return output("gh version 2.80.0", 0);
    }
    let status = json!({
        "hosts": {
            "github.example.test": [{
                "state": "success",
                "active": true,
                "host": "github.example.test",
                "login": "octocat",
                "tokenSource": "keyring",
                "gitProtocol": "https",
            }]
        }
    });
    output(&status.to_string(), 0)
}

// gitHubDiscovery.test.ts:228
#[tokio::test]
async fn filters_the_avatar_url_for_a_git_hub_cli_login() {
    for (avatar_url, shown) in [
        ("https://avatars.example.test/u/1?v=4", true),
        ("javascript:alert(1)", false),
        ("http://avatars.example.test/u/1", false),
        ("https://user:pass@avatars.example.test/u/1", false),
    ] {
        let (discovery, asked) = Scenario {
            rest: Box::new(move |_| Ok(octocat(Some(avatar_url)))),
            gh: gh_auth_status,
            ..Scenario::default()
        }
        .build();
        let item = (discovery.probe)("/repo".to_owned()).await;
        assert_eq!(*asked.lock().unwrap(), ["github.example.test user"]);
        assert_eq!(
            item.auth.status,
            SourceControlProviderAuthStatus::Authenticated
        );
        assert_eq!(item.auth.account.as_deref(), Some("octocat"));
        assert_eq!(item.auth.avatar_url.as_deref(), shown.then_some(avatar_url));
    }
}

#[tokio::test]
async fn says_why_git_hub_did_not_take_a_credential() {
    let refused = || {
        GitHubApiError::Authentication(GitHubApiAuthenticationError {
            host: "github.com".to_owned(),
            operation: "discovery".to_owned(),
        })
    };
    let signed_in = json!({
        "sourceControlHosts": { "github": { "signIns": { "github.com": "session" } } }
    });
    let environment = json!({});
    let token = saved_token(json!("token"));
    let unread = GitHubApiError::CredentialUnavailable(
        GitHubCredentialUnavailableError::GitHubHostDisabledError {
            host: "github.com".to_owned(),
        },
    );
    for (settings, error, status, detail) in [
        (
            &token,
            refused(),
            SourceControlProviderAuthStatus::Unauthenticated,
            "GitHub refused the token saved in Settings. Replace or remove it in Settings → Source control & issues.",
        ),
        (
            &signed_in,
            refused(),
            SourceControlProviderAuthStatus::Unauthenticated,
            "GitHub refused the Ortres for GitHub sign-in. Sign in again in Settings → Source control & issues.",
        ),
        (
            &environment,
            refused(),
            SourceControlProviderAuthStatus::Unauthenticated,
            "GitHub refused the token in GH_TOKEN. Replace it, or unset it to use `gh auth login`.",
        ),
        (
            &environment,
            unread,
            SourceControlProviderAuthStatus::Unknown,
            "Could not check the token in GH_TOKEN: GitHub host github.com is turned off in Settings → Source control & issues.",
        ),
    ] {
        let (discovery, _) = Scenario {
            settings: settings.clone(),
            environment: gh_token(),
            app_sign_in_enabled: true,
            rest: Box::new(move |_| Err(error.clone())),
            gh: gh_auth_status,
            ..Scenario::default()
        }
        .build();
        let item = (discovery.probe)("/repo".to_owned()).await;
        assert_eq!(item.auth.status, status);
        assert_eq!(item.auth.host.as_deref(), Some("github.com"));
        assert_eq!(item.auth.detail.as_deref(), Some(detail));
        assert_eq!(item.auth.accounts.unwrap().len(), 1);
        assert_eq!(item.app_sign_in, Some(true));
    }
}

fn multi_account_status(extra: Option<Value>) -> SourceControlAuthProbeInput {
    let mut accounts = vec![
        json!({ "state": "success", "active": true, "host": "github.com", "login": "personal" }),
        json!({ "state": "success", "active": false, "host": "github.com", "login": "work" }),
    ];
    accounts.extend(extra);
    let status = json!({
        "hosts": {
            "github.com": accounts,
            "ghe.acme.test": [{
                "state": "error",
                "active": true,
                "host": "ghe.acme.test",
                "login": "jm",
                "error": "expired"
            }]
        }
    });
    output(&status.to_string(), 0).into()
}

fn github_com(account: Option<&str>, enabled: bool) -> GitHubHostSettings {
    let choice = HostAccountChoice {
        account: account.map(str::to_owned),
        enabled,
    };
    GitHubHostSettings {
        hosts: HashMap::from([("github.com".to_owned(), choice)]),
        ..GitHubHostSettings::default()
    }
}

// GitHubSourceControlProvider.test.ts:1121
#[test]
fn reports_every_gh_login_and_leads_with_the_account_settings_pin() {
    let auth = parse_git_hub_auth(&multi_account_status(None), &github_com(Some("work"), true));
    assert_eq!(auth.account.as_deref(), Some("work"));
    assert_eq!(
        json!(auth.accounts),
        json!([
            {
                "host": "github.com",
                "account": "personal",
                "active": true,
                "authenticated": true
            },
            { "host": "github.com", "account": "work", "active": false, "authenticated": true },
            {
                "host": "ghe.acme.test",
                "account": "jm",
                "active": true,
                "authenticated": false,
                "error": "expired"
            },
        ])
    );
}

// GitHubSourceControlProvider.test.ts:1135
#[test]
fn reports_unauthenticated_when_settings_turn_off_every_signed_in_host() {
    let auth = parse_git_hub_auth(&multi_account_status(None), &github_com(None, false));
    assert_eq!(
        auth.status,
        SourceControlProviderAuthStatus::Unauthenticated
    );
    assert_eq!(
        auth.detail.as_deref(),
        Some(
            "Every GitHub host gh is signed in to is turned off in Settings → Source control & issues."
        )
    );
}

// GitHubSourceControlProvider.test.ts:1150
#[test]
fn names_the_environment_token_that_overrides_the_settings_choice() {
    let bot = json!({
        "state": "success",
        "active": false,
        "host": "github.com",
        "login": "bot",
        "tokenSource": "GH_TOKEN"
    });
    let auth = parse_git_hub_auth(
        &multi_account_status(Some(bot)),
        &github_com(Some("work"), true),
    );
    assert_eq!(auth.account.as_deref(), Some("bot"));
    assert_eq!(
        auth.detail.as_deref(),
        Some(
            "Using GH_TOKEN from the server environment; it overrides the account chosen in Settings."
        )
    );
    let accounts = auth.accounts.unwrap();
    assert_eq!(
        accounts[2].environment_variable.as_deref(),
        Some("GH_TOKEN")
    );
}

#[test]
fn explains_an_answer_without_accounts() {
    let auth = |stdout: &str, stderr: &str, exit_code: i64| {
        let input = SourceControlAuthProbeInput {
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
            exit_code: json!(exit_code),
        };
        let auth = parse_git_hub_auth(&input, &GitHubHostSettings::default());
        (auth.status, auth.detail.unwrap())
    };
    use SourceControlProviderAuthStatus::{Unauthenticated, Unknown};
    let (status, detail) = auth("", "unknown flag: --json", 1);
    assert_eq!(status, Unknown);
    assert!(detail.starts_with("GitHub CLI is too old to report sign-in status."));
    for (stdout, exit_code, status, detail) in [
        (
            r#"{"hosts":{}}"#,
            0,
            Unauthenticated,
            "Run `gh auth login` to authenticate GitHub CLI with an active account.",
        ),
        (
            "",
            1,
            Unauthenticated,
            "Run `gh auth login` to authenticate GitHub CLI.",
        ),
        (
            "",
            0,
            Unknown,
            "GitHub CLI auth status could not be parsed.",
        ),
        ("Token: secret\nnot json", 0, Unknown, "not json"),
    ] {
        assert_eq!(auth(stdout, "", exit_code), (status, detail.to_owned()));
    }
}

#[test]
fn decodes_a_pull_request_node_only_when_whole() {
    let node = json!({
        "number": 42,
        "title": "Title",
        "url": "https://github.com/acme/web/pull/42",
        "baseRefName": "main",
        "headRefName": "feature",
        "headRefOid": "abc",
        "state": "OPEN",
        "isDraft": false,
        "mergedAt": null,
        "closedAt": null,
        "updatedAt": "2026-07-01T00:00:00Z",
        "isCrossRepository": false,
        "headRepository": null,
        "headRepositoryOwner": { "__typename": "User", "login": "acme" }
    });
    let decoded = decode_pull_request_node(&node).unwrap();
    assert_eq!(decoded.head_repository_owner.unwrap().login, "acme");
    for field in ["mergedAt", "headRepository", "title"] {
        let mut partial = node.clone();
        partial.as_object_mut().unwrap().shift_remove(field);
        assert_eq!(decode_pull_request_node(&partial), None, "{field}");
    }
    let subject = decode_link_subject(r#"{"title":"T","body":null}"#).unwrap();
    assert_eq!(subject.body, None);
    assert!(decode_link_subject(r#"{"body":""}"#).is_err());
}
