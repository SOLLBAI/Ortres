//! `CodexManagedRuntime.test.ts`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::codex_launch_args::codex_app_server_args;
use pretty_assertions::assert_eq;
use serde_json::Value;

use super::*;
use crate::provider::codex_chat_gpt_auth::ChatGptAuthClient;
use crate::provider::codex_chat_gpt_auth::address::chat_gpt_auth_access;
use crate::provider::codex_chat_gpt_auth::address::test_harness::{
    HttpRequest, HttpResponse, Storage, http_client, json_response, within,
};
use crate::provider::codex_installation::CodexSource;
use crate::provider::codex_managed_token_broker::tests::ask;
use crate::provider::drivers::codex_home_layout::CodexHomeMode;
use crate::provider::provider_credential_store;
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

async fn shares_home_state_without_routing_owned_tokens_through_ambient_cli_overrides(
    source: CodexSource,
    is_primary: bool,
) {
    let instance_id = if is_primary {
        "codex"
    } else {
        "codex-personal"
    };
    let directory = tempfile::tempdir().unwrap();
    let shared_home = directory.path().join("codex-shared-home");
    std::fs::create_dir(&shared_home).unwrap();
    std::fs::write(shared_home.join("auth.json"), "native-auth-unchanged").unwrap();
    std::fs::write(shared_home.join("config.toml"), "# shared config\n").unwrap();
    let is_managed = source == CodexSource::Managed;
    let executable_path = if is_managed {
        "/isolated/tools/codex/0.156.1/bin/codex"
    } else {
        "/user/bin/codex"
    };
    let leases = Arc::new(AtomicUsize::new(0));
    let installation = Installation {
        executable: CodexExecutable {
            executable_path: executable_path.to_owned(),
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
    let storage = Storage::of(ENVIRONMENT).await;
    let save = |credentials: &Value| {
        provider_credential_store::make(&storage.secrets, "codex-chatgpt", instance_id)
            .set(credentials.to_string().as_bytes())
            .unwrap();
    };
    save(&json!({
        "clientId": "oaiapp_test",
        "accessToken": "dummy-owned-access",
        "refreshToken": "dummy-refresh",
        "expiresAt": (client.now_ms)() + 3_600_000,
        "earliestRefreshAt": null,
        "scopes": ["chatgpt.tokens.use.direct"],
        "subject": "test-user",
        "email": null,
    }));
    // The server passes its script as an absolute path, and what that is depends on the system.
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
    let auth = CodexChatGptAuthServices {
        client,
        secrets: Arc::clone(&storage.secrets),
        environment: storage.environment.clone(),
    };
    let broker = Arc::new(CodexManagedTokenBroker::make(
        ENVIRONMENT,
        chat_gpt_auth_access(auth.clone()),
    ));
    let make = make_codex_managed_runtime(CodexManagedRuntimeServices {
        installation: Arc::new(installation),
        broker: Arc::clone(&broker),
        auth,
        host_process: HostProcess {
            executable_path: "/ortres/bin/node".to_owned(),
            is_executable: false,
            arguments: vec!["/ortres/bin/node".to_owned(), entrypoint.clone()],
            platform: "linux".to_owned(),
            environment: HashMap::new(),
        },
        home: text(directory.path()),
        state_dir: text(&directory.path().join("userdata")),
        dev_url: None,
        host: None,
        port: 3773,
    });
    let runtime = make(CodexManagedRuntimeOptions {
        instance_id: instance_id.to_owned(),
        enabled: true,
        config: serde_json::from_value(json!({
            "setupMode": "managed",
            "homePath": text(&shared_home),
        }))
        .unwrap(),
        environment: ambient.clone(),
    })
    .await
    .ok()
    .unwrap();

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
        let request = json!({
            "version": 1,
            "instanceId": helper_args[3],
            "environmentId": helper_args[4],
            "profileKey": helper_args[5],
        })
        .to_string();
        let token = async || {
            let answer = within(ask(&helper_args[2], &request)).await;
            serde_json::from_str::<Value>(&answer).ok()
        };
        assert_eq!(
            token().await,
            Some(json!({ "token": "dummy-owned-access" }))
        );
        let read = async || (runtime.auth.read)().await.ok().flatten().unwrap();
        let saved = serde_json::to_value(read().await).unwrap();
        let mut expired = saved.clone();
        expired["expiresAt"] = json!(0);
        save(&expired);
        assert_eq!(token().await, Some(json!({ "token": "renewed-access" })));
        assert_eq!(renewals.load(Ordering::SeqCst), 1);
        assert_eq!(
            read().await.refresh_token.as_deref(),
            Some("renewed-refresh")
        );
        let again = (runtime.resolve)(scope.clone()).await.ok().unwrap();
        assert_eq!(again.revision, effective.revision);
        let mut replaced = saved;
        replaced["subject"] = json!("replacement-user");
        save(&replaced);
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
