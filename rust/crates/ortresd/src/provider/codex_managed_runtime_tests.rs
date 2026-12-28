//! `CodexManagedRuntime.test.ts`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::codex_launch_args::codex_app_server_args;
use pretty_assertions::assert_eq;
use serde_json::Value;

use super::*;
use crate::provider::codex_chat_gpt_auth::address::make_codex_chat_gpt_auth_at;
use crate::provider::codex_chat_gpt_auth::address::test_harness::{
    HttpRequest, HttpResponse, Storage, http_client, json_response, within,
};
use crate::provider::codex_chat_gpt_auth::{ChatGptAuthClient, CodexChatGptAuthOptions};
use crate::provider::codex_installation::CodexSource;
use crate::provider::codex_managed_token_broker::tests::ask;
use crate::provider::drivers::codex_home_layout::CodexHomeMode;
use crate::provider::drivers::codex_managed_provider::Scoped;
use crate::provider::provider_credential_store;
use crate::provider_sign_in::chat_gpt::owned_chat_gpt_access;
use crate::workspace_paths::path_resolve;

const ENVIRONMENT: &str = "00000000-0000-4000-8000-000000000001";

struct Installation {
    executable: CodexExecutable,
    leases: Arc<AtomicUsize>,
}

impl ManagedCodexInstallation for Installation {
    fn resolve(&self) -> InstallationFuture {
        std::future::ready(Ok(self.executable.clone())).boxed()
    }

    fn acquire(&self, scope: ProviderAuthScope) -> InstallationFuture {
        let leases = Arc::clone(&self.leases);
        leases.fetch_add(1, Ordering::SeqCst);
        scope.add_finalizer(async move {
            leases.fetch_sub(1, Ordering::SeqCst);
        });
        self.resolve()
    }
}

async fn openai(request: HttpRequest, renewals: Arc<AtomicUsize>) -> HttpResponse {
    let answer = match request.url.as_str() {
        "https://auth.openai.com/api/accounts/oauth/token" => {
            renewals.fetch_add(1, Ordering::SeqCst);
            json!({
                "access_token": "renewed-access",
                "refresh_token": "renewed-refresh",
                "token_type": "Bearer",
                "expires_in": 3600,
                "scope": "chatgpt.tokens.use.direct",
            })
        }
        "https://auth.openai.com/revoke" => Value::Null,
        "https://auth.openai.com/.well-known/openid-configuration" => json!({
            "issuer": "https://auth.openai.com",
            "authorization_endpoint": "https://auth.openai.com/api/accounts/authorize",
            "token_endpoint": "https://auth.openai.com/api/accounts/oauth/token",
            "jwks_uri": "https://auth.openai.com/jwks",
            "revocation_endpoint": "https://auth.openai.com/revoke",
        }),
        other => panic!("unexpected request to {other}"),
    };
    json_response(200, &answer)
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// The command and arguments of the helper that the launch arguments name.
fn helper(provider: &str) -> (String, Vec<String>) {
    let (_, rest) = provider.split_once("auth={command=").unwrap();
    let (rest, _) = rest.split_once(",timeout_ms=").unwrap();
    let (command, args) = rest.split_once(",args=").unwrap();
    (
        serde_json::from_str(command).unwrap(),
        serde_json::from_str(args).unwrap(),
    )
}

/// A saved connection, who keeps it, and what the runtime takes from the server.
struct Server {
    directory: tempfile::TempDir,
    storage: Arc<Storage>,
    instance_id: String,
    credentials: Value,
    renewals: Arc<AtomicUsize>,
    /// Who keeps the connection now.
    owner: Arc<Mutex<Option<ChatGptAuth>>>,
    leases: Arc<AtomicUsize>,
    broker: Arc<CodexManagedTokenBroker>,
    make: MakeCodexManagedRuntime,
    _scope: Scoped,
}

impl Server {
    async fn make(source: CodexSource, instance_id: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let is_managed = source == CodexSource::Managed;
        let leases = Arc::new(AtomicUsize::new(0));
        let installation = Installation {
            executable: CodexExecutable {
                executable_path: executable_path(source).to_owned(),
                source,
                version: "0.156.1".to_owned(),
                managed_version_directory: is_managed
                    .then(|| "/isolated/tools/codex/0.156.1".to_owned()),
            },
            leases: Arc::clone(&leases),
        };
        let renewals = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&renewals);
        let client = ChatGptAuthClient {
            http: http_client(move |request| openai(request, Arc::clone(&counted))),
            ..ChatGptAuthClient::live()
        };
        let credentials = json!({
            "clientId": "oaiapp_test",
            "accessToken": "dummy-owned-access",
            "refreshToken": "dummy-refresh",
            "expiresAt": (client.now_ms)() + 3_600_000,
            "earliestRefreshAt": null,
            "scopes": ["chatgpt.tokens.use.direct"],
            "subject": "test-user",
            "email": null,
        });
        let storage = Storage::of(ENVIRONMENT).await;
        let options = CodexChatGptAuthOptions {
            instance_id: instance_id.to_owned(),
            discovery_url: None,
            resource: None,
            default_return_url: None,
            reconnect_profile: None,
            expected_profile_key: None,
        };
        let secrets = Arc::clone(&storage.secrets);
        let scope = Scoped::make();
        let auth =
            make_codex_chat_gpt_auth_at(options, client, secrets, ENVIRONMENT, &scope.0).await;
        let owner = Arc::new(Mutex::new(auth.ok()));
        let (kept, kept_for) = (Arc::clone(&owner), instance_id.to_owned());
        let owners: ChatGptOwners = Arc::new(move |instance_id| {
            let owner = kept.lock().unwrap().clone();
            owner.filter(|_| instance_id == kept_for)
        });
        let broker = Arc::new(CodexManagedTokenBroker::make(
            ENVIRONMENT,
            owned_chat_gpt_access(Arc::clone(&owners)),
        ));
        let make = make_codex_managed_runtime(CodexManagedRuntimeServices {
            installation: Arc::new(installation),
            broker: Arc::clone(&broker),
            auth: owners,
            environment_id: ENVIRONMENT.to_owned(),
            host_process: HostProcess {
                executable_path: "/ortres/bin/node".to_owned(),
                is_executable: false,
                // The server passes its script as an absolute path, and what that is depends on
                // the system.
                arguments: vec![
                    "/ortres/bin/node".to_owned(),
                    text(&directory.path().join("bin.ts")),
                ],
                platform: "linux".to_owned(),
                environment: HashMap::new(),
            },
            home: text(directory.path()),
            state_dir: text(&directory.path().join("userdata")),
        });
        let server = Self {
            directory,
            storage,
            instance_id: instance_id.to_owned(),
            credentials,
            renewals,
            owner,
            leases,
            broker,
            make,
            _scope: scope,
        };
        server.save(&server.credentials);
        server
    }

    fn shared_home(&self) -> std::path::PathBuf {
        self.directory.path().join("codex-shared-home")
    }

    fn save(&self, credentials: &Value) {
        let secrets = &self.storage.secrets;
        provider_credential_store::make(secrets, "codex-chatgpt", &self.instance_id)
            .set(credentials.to_string().as_bytes())
            .unwrap();
    }

    fn expire(&self) {
        let mut expired = self.credentials.clone();
        expired["expiresAt"] = json!(0);
        self.save(&expired);
    }

    async fn runtime(
        &self,
        instance_id: &str,
        environment: HashMap<String, String>,
    ) -> Result<CodexManagedRuntime, ProviderDriverError> {
        let config = json!({ "setupMode": "managed", "homePath": text(&self.shared_home()) });
        (self.make)(CodexManagedRuntimeOptions {
            instance_id: instance_id.to_owned(),
            enabled: true,
            config: serde_json::from_value(config).unwrap(),
            environment,
        })
        .await
    }

    /// What Codex gets for a session of the connection with `profile_key`.
    async fn token(&self, profile_key: &str) -> Option<Value> {
        let request = json!({
            "version": 1,
            "instanceId": self.instance_id,
            "environmentId": ENVIRONMENT,
            "profileKey": profile_key,
        });
        let endpoint = self.broker.endpoint().unwrap();
        let answer = within(ask(&endpoint, &request.to_string())).await;
        serde_json::from_str(&answer).ok()
    }
}

fn executable_path(source: CodexSource) -> &'static str {
    match source {
        CodexSource::Managed => "/isolated/tools/codex/0.156.1/bin/codex",
        CodexSource::Local => "/user/bin/codex",
    }
}

async fn shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides(
    source: CodexSource,
    is_primary: bool,
) {
    let instance_id = if is_primary {
        "codex"
    } else {
        "codex-personal"
    };
    let server = Server::make(source, instance_id).await;
    let (directory, shared_home) = (&server.directory, server.shared_home());
    std::fs::create_dir(&shared_home).unwrap();
    std::fs::write(shared_home.join("auth.json"), "native-auth-unchanged").unwrap();
    std::fs::write(shared_home.join("config.toml"), "# shared config\n").unwrap();
    let (is_managed, executable_path) = (source == CodexSource::Managed, executable_path(source));
    let (leases, broker) = (&server.leases, &server.broker);
    let entrypoint = text(&directory.path().join("bin.ts"));
    let wrong_server_home = shared_home.join("wrong-server-home");
    let ambient: HashMap<String, String> = [
        ("CODEX_HOME", "/user/.codex".to_owned()),
        ("ACCESS_TOKEN", "ambient-bearer".to_owned()),
        ("ORTRES_HOME", text(&wrong_server_home)),
        ("OPENAI_API_KEY", "dummy-global-key".to_owned()),
        ("OPENAI_BASE_URL", "https://user-proxy.test".to_owned()),
        (
            "ORTRES_CODEX_LAUNCH_ARGS",
            "--config model_provider=global-proxy".to_owned(),
        ),
        ("PATH", "/usr/bin".to_owned()),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    let runtime = server.runtime(instance_id, ambient.clone()).await;
    let runtime = runtime.ok().unwrap();

    let scope = ProviderAuthScope::make();
    let effective = (runtime.resolve)(scope.clone()).await.ok().unwrap();
    assert_eq!(leases.load(Ordering::SeqCst), 1);
    assert_eq!(effective.config.binary_path, executable_path);
    assert_ne!(effective.config.home_path, ambient["CODEX_HOME"]);
    assert_eq!(
        effective.environment["CODEX_HOME"],
        effective.config.home_path
    );
    assert_eq!(runtime.home_layout.shared_home_path, text(&shared_home));
    if is_primary {
        assert_eq!(effective.config.home_path, text(&shared_home));
        assert_eq!(runtime.home_layout.mode, CodexHomeMode::Direct);
    } else {
        assert_eq!(
            effective.config.home_path,
            path_resolve(&[
                &text(directory.path()),
                "userdata/providers/codex",
                instance_id,
                "shadow",
            ])
        );
        assert_eq!(runtime.home_layout.mode, CodexHomeMode::AuthOverlay);
        let home = Path::new(&effective.config.home_path);
        for name in ["sessions", "config.toml"] {
            assert_eq!(
                std::fs::read_link(home.join(name)).unwrap(),
                shared_home.join(name)
            );
        }
        assert!(!home.join("auth.json").exists());
    }
    for name in AMBIENT_OVERRIDES {
        assert_eq!(effective.environment.get(name), None, "{name}");
    }
    let args = codex_app_server_args(Some(&effective.config.launch_args));
    let has = |expected: &str| args.iter().any(|arg| arg == expected);
    assert!(has(r#"model_provider="openai_token_sharing""#));
    let provider = args
        .iter()
        .find(|arg| arg.starts_with("model_providers.openai_token_sharing="))
        .unwrap();
    for expected in [
        r#"base_url="https://api.openai.com/v1""#,
        r#"model_catalog_url="https://api.openai.com/v1/models""#,
        "refresh_interval_ms=0",
        "supports_websockets=false",
        "requires_openai_auth=false",
    ] {
        assert!(provider.contains(expected), "{expected}");
    }
    assert!(!provider.contains("env_key"));
    let (command, helper_args) = helper(provider);
    assert_eq!(command, "/ortres/bin/node");
    assert_eq!(
        helper_args,
        [
            entrypoint.as_str(),
            "__managed-chatgpt-token",
            broker.endpoint().unwrap().as_str(),
            instance_id,
            ENVIRONMENT,
            effective.revision.as_str(),
        ]
    );
    // Regression #16132: Codex fetches each token through this helper, so a running session picks
    // up renewals. ortresd has no such command yet; the test asks the broker as the helper does.
    if is_managed && is_primary {
        let token = async || server.token(&helper_args[5]).await;
        assert_eq!(
            token().await,
            Some(json!({ "token": "dummy-owned-access" }))
        );
        let read = async || (runtime.auth.read)().await.ok().flatten().unwrap();
        server.expire();
        assert_eq!(token().await, Some(json!({ "token": "renewed-access" })));
        assert_eq!(server.renewals.load(Ordering::SeqCst), 1);
        assert_eq!(
            read().await.refresh_token.as_deref(),
            Some("renewed-refresh")
        );
        let again = (runtime.resolve)(scope.clone()).await.ok().unwrap();
        assert_eq!(again.revision, effective.revision);
        let mut replaced = server.credentials.clone();
        replaced["subject"] = json!("replacement-user");
        server.save(&replaced);
        assert_eq!(token().await, None);
        assert!(!wrong_server_home.exists());
    }
    for expected in [
        "features.api_key_model_discovery=true",
        "features.multi_agent=false",
        "features.multi_agent_v2=false",
    ] {
        assert!(has(expected), "{expected}");
    }
    for unexpected in [
        "model_catalog_json",
        "x-openai-chatpass-test",
        "dummy-owned-access",
        "dummy-refresh",
        "ambient-bearer",
    ] {
        assert!(!effective.config.launch_args.contains(unexpected));
        assert!(
            !effective
                .environment
                .values()
                .any(|value| value.contains(unexpected))
        );
    }
    within(scope.close()).await;
    assert_eq!(leases.load(Ordering::SeqCst), 0);
    let stop_sessions = std::future::ready(Ok(())).boxed();
    within(runtime.auth.controller.logout(stop_sessions))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(shared_home.join("auth.json")).unwrap(),
        "native-auth-unchanged"
    );
    within(broker.close()).await;
}

#[tokio::test]
async fn managed_codex_primary_account_shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides()
 {
    shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides(
        CodexSource::Managed,
        true,
    )
    .await;
}

// The shadow home of an additional account is made of links, which Windows may refuse.
#[cfg(unix)]
#[tokio::test]
async fn managed_codex_additional_account_shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides()
 {
    shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides(
        CodexSource::Managed,
        false,
    )
    .await;
}

#[tokio::test]
async fn local_codex_primary_account_shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides()
 {
    shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides(
        CodexSource::Local,
        true,
    )
    .await;
}

// The shadow home of an additional account is made of links, which Windows may refuse.
#[cfg(unix)]
#[tokio::test]
async fn local_codex_additional_account_shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides()
 {
    shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides(
        CodexSource::Local,
        false,
    )
    .await;
}

#[tokio::test]
async fn a_start_and_a_running_session_spend_one_refresh_token() {
    let server = Server::make(CodexSource::Local, "codex").await;
    let runtime = server.runtime("codex", HashMap::new()).await.ok().unwrap();
    let (first, scope) = (ProviderAuthScope::make(), ProviderAuthScope::make());
    let revision = (runtime.resolve)(first.clone())
        .await
        .ok()
        .unwrap()
        .revision;
    server.expire();
    let (effective, token, access) = within(async {
        tokio::join!(
            (runtime.resolve)(scope.clone()),
            server.token(&revision),
            (runtime.auth.access)(),
        )
    })
    .await;
    assert_eq!(effective.ok().unwrap().revision, revision);
    assert_eq!(token, Some(json!({ "token": "renewed-access" })));
    assert_eq!(access.ok().unwrap().access_token, "renewed-access");
    assert_eq!(server.renewals.load(Ordering::SeqCst), 1);
    first.close().await;
    scope.close().await;
    within(server.broker.close()).await;
}

#[tokio::test]
async fn a_sign_out_ends_the_runtime_that_exists() {
    let server = Server::make(CodexSource::Local, "codex").await;
    let runtime = server.runtime("codex", HashMap::new()).await.ok().unwrap();
    let scope = ProviderAuthScope::make();
    let revision = (runtime.resolve)(scope.clone())
        .await
        .ok()
        .unwrap()
        .revision;
    let owner = server.owner.lock().unwrap().clone().unwrap();
    let stop_sessions = std::future::ready(Ok(())).boxed();
    within(owner.controller.logout(stop_sessions))
        .await
        .unwrap();
    assert_eq!(server.token(&revision).await, None);
    let refused = (runtime.resolve)(scope.clone()).await.err().unwrap();
    assert_eq!(refused.detail, "Sign in with ChatGPT to use managed Codex.");
    assert!((runtime.auth.read)().await.ok().unwrap().is_none());
    scope.close().await;
    within(server.broker.close()).await;
}

#[tokio::test]
async fn an_instance_whose_connection_nobody_keeps_gets_no_token() {
    let server = Server::make(CodexSource::Local, "codex").await;
    let unknown = server
        .runtime("another", HashMap::new())
        .await
        .err()
        .unwrap();
    assert_eq!(unknown.detail, UNPREPARED);

    let runtime = server.runtime("codex", HashMap::new()).await.ok().unwrap();
    let scope = ProviderAuthScope::make();
    let revision = (runtime.resolve)(scope.clone())
        .await
        .ok()
        .unwrap()
        .revision;
    let owner = server.owner.lock().unwrap().take();
    let refused = (runtime.resolve)(scope.clone()).await.err().unwrap();
    assert_eq!(refused.detail, UNPREPARED);
    assert_eq!(
        (runtime.auth.access)().await.err().unwrap().detail,
        UNPREPARED
    );
    assert_eq!(server.token(&revision).await, None);

    // Node registers the instance again.
    *server.owner.lock().unwrap() = owner;
    let again = (runtime.resolve)(scope.clone()).await.ok().unwrap();
    assert_eq!(again.revision, revision);
    scope.close().await;
    within(server.broker.close()).await;
}

#[test]
fn the_launch_arguments_keep_the_backslashes_of_a_windows_helper() {
    let command = r"C:\Program Files\Ortres\node.exe";
    let args = [
        r"C:\Program Files\Ortres\bin.mjs",
        "__managed-chatgpt-token",
        r"\\.\pipe\ortres-token",
    ]
    .map(str::to_owned);
    let launch_args = managed_codex_launch_args(command, &args);
    let parsed = codex_app_server_args(Some(&launch_args));
    let provider = parsed
        .iter()
        .find(|arg| arg.starts_with("model_providers.openai_token_sharing="))
        .unwrap();
    assert_eq!(helper(provider), (command.to_owned(), args.to_vec()));
}
