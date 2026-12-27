//! The managed cases of `apps/server/src/provider/Drivers/CodexDriver.test.ts` (`CD`); the line
//! above a test is the one of its TypeScript case. A test without one covers a branch of
//! `CodexManagedProvider.ts` that no TypeScript case reaches.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ortres_provider::provider_core::server_provider_auth_flow::{
    CredentialBinding, ProviderAuthFlowOptions, make,
};
use ortres_provider::provider_core::server_text_generation_operations::{
    GitBranchNames, from_runner,
};
use pretty_assertions::assert_eq;

use super::super::codex_driver::codex_driver;
use super::super::codex_driver::tests::{Machine, create_input, driver_env, no_app_server};
use super::*;
use crate::provider::codex_installation::CodexSource;
use crate::provider::codex_provider::OpenCodexAppServer;
use crate::provider::codex_provider::tests::{
    answers, fake_app_servers, harness, initialize_result, output,
};

const INSTANCE_ID: &str = "restored-managed-account";

type Saved = Arc<Mutex<Option<CodexChatGptCredentials>>>;

fn credentials(client_id: &str, email: &str, token: &str) -> CodexChatGptCredentials {
    CodexChatGptCredentials {
        client_id: client_id.to_owned(),
        access_token: token.to_owned(),
        refresh_token: Some("dummy-refresh".to_owned()),
        expires_at: 9_007_199_254_740_991.0,
        earliest_refresh_at: None,
        scopes: vec![REQUIRED_SCOPE.to_owned()],
        subject: "test-user".to_owned(),
        email: Some(email.to_owned()),
        id_token: None,
        issuer: None,
    }
}

fn owned() -> CodexChatGptCredentials {
    credentials("oaiapp_test", "account@example.test", "dummy-owned-access")
}

fn replacement() -> CodexChatGptCredentials {
    credentials(
        "oaiapp_replacement",
        "replacement@example.test",
        "replacement-access",
    )
}

fn setup_error(detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: INSTANCE_ID.to_owned(),
        operation: "runtime".to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn ready<T: Send + 'static>(value: T) -> BoxFuture<'static, T> {
    std::future::ready(value).boxed()
}

struct Fixture {
    runtime: CodexManagedRuntime,
    saved: Saved,
    has_executable: Arc<AtomicBool>,
    fail_resolve: Arc<AtomicBool>,
}

fn fixture(saved: Option<CodexChatGptCredentials>) -> Fixture {
    let saved: Saved = Arc::new(Mutex::new(saved));
    let has_executable = Arc::new(AtomicBool::new(true));
    let fail_resolve = Arc::new(AtomicBool::new(false));
    let logout = Arc::clone(&saved);
    let controller = make(
        ProviderAuthFlowOptions {
            instance_id: INSTANCE_ID.to_owned(),
            credential_binding: CredentialBinding {
                owner: "t3".to_owned(),
                key: INSTANCE_ID.to_owned(),
            },
            methods: Arc::new(|| ready(Ok(Vec::new()))),
            default_method_id: None,
            refresh_methods_after_auth: false,
            authenticate: Arc::new(|_, _| ready(Err(setup_error("unused")))),
            logout: Arc::new(move || {
                *logout.lock().unwrap() = None;
                ready(Ok(None))
            }),
            remove_method: None,
            timeout_ms: None,
        },
        &ProviderAuthScope::make(),
    );
    let profile_key = |record: &CodexChatGptCredentials| record.client_id.clone();
    let runtime = CodexManagedRuntime {
        auth: CodexChatGptAuth {
            controller,
            read: {
                let saved = Arc::clone(&saved);
                Arc::new(move || ready(Ok(saved.lock().unwrap().clone())))
            },
            access: {
                let saved = Arc::clone(&saved);
                Arc::new(move || {
                    let saved = saved.lock().unwrap().clone();
                    ready(saved.ok_or_else(|| setup_error("Sign in with ChatGPT.")))
                })
            },
            profile_key: Arc::new(profile_key),
        },
        resolve: {
            let (saved, fail) = (Arc::clone(&saved), Arc::clone(&fail_resolve));
            Arc::new(move |_| {
                let saved = saved.lock().unwrap().clone();
                let resolved = match saved {
                    Some(saved) if !fail.load(Ordering::SeqCst) => Ok(CodexEffectiveRuntime {
                        config: CodexSettings {
                            enabled: true,
                            binary_path: "/user/bin/codex".to_owned(),
                            home_path: "/state/shadow".to_owned(),
                            ..CodexSettings::default()
                        },
                        environment: HashMap::new(),
                        revision: profile_key(&saved),
                    }),
                    _ => Err(setup_error("The fixture runtime is unavailable")),
                };
                ready(resolved)
            })
        },
        resolve_installation: {
            let has_executable = Arc::clone(&has_executable);
            Arc::new(move || {
                let executable = CodexExecutable {
                    executable_path: "/user/bin/codex".to_owned(),
                    source: CodexSource::Local,
                    version: "0.156.1".to_owned(),
                    managed_version_directory: None,
                };
                let missing = CodexInstallationError {
                    operation: "resolve".to_owned(),
                    detail: "Codex is not installed.".to_owned(),
                    cause: None,
                };
                let is_installed = has_executable.load(Ordering::SeqCst);
                ready(is_installed.then_some(executable).ok_or(missing))
            })
        },
        home_path: "/state/shadow".to_owned(),
        home_layout: CodexHomeLayout {
            mode: CodexHomeMode::AuthOverlay,
            shared_home_path: "/state/shared".to_owned(),
            effective_home_path: Some("/state/shadow".to_owned()),
            continuation_key: "codex:home:/state/shared".to_owned(),
        },
    };
    Fixture {
        runtime,
        saved,
        has_executable,
        fail_resolve,
    }
}

type CatalogTokens = Arc<Mutex<Vec<String>>>;

/// The catalog answers the native models it was given.
fn managed_env(open: OpenCodexAppServer) -> (CodexDriverEnv, CatalogTokens) {
    let services = harness(open, output("", 1)).services;
    let (mut env, _) = driver_env(services, Machine::default());
    let tokens = CatalogTokens::default();
    env.chat_gpt_models = {
        let tokens = Arc::clone(&tokens);
        Arc::new(move |token, native_models| {
            tokens.lock().unwrap().push(token);
            ready(Ok(native_models))
        })
    };
    (env, tokens)
}

fn managed_check(env: CodexDriverEnv, fixture: &Fixture) -> ManagedCheck {
    ManagedCheck {
        env,
        instance_id: INSTANCE_ID.to_owned(),
        enabled: true,
        config: CodexSettings::default(),
        runtime: fixture.runtime.clone(),
        gateway: make_codex_gateway_source(None, INSTANCE_ID, None),
    }
}

async fn check(fixture: &Fixture) -> Value {
    let (env, _) = managed_env(no_app_server());
    Value::Object(managed_check(env, fixture).check().await)
}

// CD:317 "unchanged"
#[tokio::test]
async fn a_managed_catalog_keeps_its_account_label_and_token_together() {
    let fixture = fixture(Some(owned()));
    let (mut env, catalog_tokens) = managed_env(no_app_server());
    env.make_codex_managed_runtime = {
        let runtime = fixture.runtime.clone();
        Arc::new(move |options| {
            assert_eq!(options.instance_id, INSTANCE_ID);
            assert_eq!(options.environment["OPENAI_API_KEY"], "ambient-key");
            ready(Ok(runtime.clone()))
        })
    };
    let input = ProviderDriverCreateInput {
        enabled: true,
        environment: vec![json!({
            "name": "OPENAI_API_KEY", "value": "ambient-key", "sensitive": true,
        })],
        ..create_input(
            INSTANCE_ID,
            CodexSettings {
                setup_mode: Some(crate::provider::codex_provider::CodexSetupMode::Managed),
                ..CodexSettings::default()
            },
        )
    };
    let (instance, snapshot) =
        super::super::codex_driver::create_codex_provider_instance(input, env)
            .await
            .unwrap();
    snapshot.refresh().await;
    let restored = snapshot_json(&snapshot).await;
    let tokens = catalog_tokens.lock().unwrap().clone();
    assert!(!tokens.is_empty() && tokens.iter().all(|token| token == "dummy-owned-access"));
    assert_eq!(restored["auth"]["email"], "account@example.test");
    assert_eq!(
        restored["runtimePaths"],
        json!({ "homePath": "/state/shared", "shadowHomePath": "/state/shadow" })
    );
    assert_eq!(
        instance.continuation_identity.continuation_key,
        "codex:home:/state/shared"
    );

    let snapshot_for_cwd = instance.snapshot_for_cwd.as_ref().unwrap();
    let error = snapshot_for_cwd("/repo").await.unwrap_err();
    assert_eq!(error.detail, "Failed to probe Codex skills for '/repo'");
    fixture.fail_resolve.store(true, Ordering::SeqCst);
    let error = snapshot_for_cwd("/repo").await.unwrap_err();
    fixture.fail_resolve.store(false, Ordering::SeqCst);
    assert_eq!(
        error.cause.as_deref(),
        Some("The fixture runtime is unavailable")
    );

    let mut changes = snapshot.stream_changes();
    let auth = instance.auth.as_ref().unwrap();
    let controller = auth.downcast_ref::<Controller>().unwrap();
    let state = controller.logout(ready(Ok(()))).await.unwrap();
    assert_eq!(state.phase, "idle");
    let after = loop {
        let provider = json!(changes.next().await.unwrap());
        if provider["auth"]["status"] == "unauthenticated" {
            break provider;
        }
    };
    assert_eq!(after["auth"].get("email"), None);
    assert_eq!(after["installed"], true);
    assert_eq!(after["models"], json!([]));
    let signed_out_scan = snapshot_for_cwd("/repo").await.unwrap();
    assert_eq!(signed_out_scan["skills"], json!([]));
}

// CD:317 "during-probe"
#[tokio::test]
async fn an_account_replaced_during_the_probe_never_reaches_the_catalog() {
    let fixture = fixture(Some(owned()));
    let saved = Arc::clone(&fixture.saved);
    let (env, catalog_tokens) = managed_env(Arc::new(move |_| {
        *saved.lock().unwrap() = Some(replacement());
        Err(std::io::Error::other(
            "The fixture app-server is unavailable",
        ))
    }));
    let restored = managed_check(env, &fixture).check().await;
    assert!(catalog_tokens.lock().unwrap().is_empty());
    assert_eq!(restored["models"], json!([]));
    assert_eq!(restored["auth"]["email"], "replacement@example.test");
    assert_eq!(restored["auth"]["profileId"], "oaiapp_replacement");
}

#[tokio::test]
async fn a_signed_in_check_uses_the_managed_account_and_catalog() {
    let model = json!({
        "model": "gpt-live-codex",
        "displayName": "GPT Live Codex",
        "isDefault": true,
        "defaultReasoningEffort": "medium",
        "supportedReasoningEfforts": [{ "reasoningEffort": "medium", "description": "" }],
        "serviceTiers": [{ "id": "priority", "name": "Fast", "description": "" }],
    });
    let (open, _) = fake_app_servers(answers(json!({
        "initialize": initialize_result("/state/shadow"),
        "account/read": { "account": null, "requiresOpenaiAuth": false },
        "config/read": { "config": {} },
        "model/list": { "data": [model] },
        "skills/list": { "data": [] },
    })));
    let (env, _) = managed_env(open);
    let checked = managed_check(env, &fixture(Some(owned()))).check().await;
    assert_eq!(checked["status"], "ready");
    assert_eq!(checked["version"], "0.167.0");
    assert_eq!(
        checked["auth"],
        json!({
            "subscriptionSharing": true,
            "profileId": "oaiapp_test",
            "status": "authenticated",
            "type": "chatgpt",
            "label": "ChatGPT",
            "email": "account@example.test",
        })
    );
    assert_eq!(checked["models"][0]["slug"], "gpt-live-codex");
    let options = &checked["models"][0]["capabilities"]["optionDescriptors"];
    let ids: Vec<&Value> = options
        .as_array()
        .unwrap()
        .iter()
        .map(|option| &option["id"])
        .collect();
    assert_eq!(ids, ["reasoningEffort"]);
    let commands = checked["slashCommands"].as_array().unwrap();
    assert!(commands.iter().any(|command| command["name"] == "goal"));
    assert!(!commands.iter().any(|command| command["name"] == "feedback"));
    assert_eq!(
        checked["usageLimits"]["unavailable"]["reason"],
        "unsupported"
    );
    assert_eq!(
        checked["usageLimits"]["externalUsage"]["url"],
        "https://chatgpt.com/#settings/Usage"
    );
}

#[tokio::test]
async fn says_what_a_managed_instance_still_needs() {
    let fixture = fixture(None);
    let status = check(&fixture).await;
    assert_eq!(status["message"], "Sign in with ChatGPT to use Codex.");
    assert_eq!(status["installed"], true);
    assert_eq!(status["version"], "0.156.1");
    assert_eq!(status["auth"], json!({ "status": "unauthenticated" }));
    assert_eq!(
        status["setup"],
        json!({ "canAuthenticate": true, "canInstall": true })
    );

    *fixture.saved.lock().unwrap() = Some(CodexChatGptCredentials {
        scopes: Vec::new(),
        email: Some(" a@example.test ".to_owned()),
        ..owned()
    });
    let status = check(&fixture).await;
    assert_eq!(
        status["message"],
        "Signed in with ChatGPT, but token sharing is disabled. Sign in again and enable token sharing, or use another provider."
    );
    assert_eq!(
        status["auth"],
        json!({ "status": "unauthenticated", "label": "ChatGPT", "email": "a@example.test" })
    );

    fixture.has_executable.store(false, Ordering::SeqCst);
    let status = check(&fixture).await;
    assert_eq!(status["message"], "Set up Codex to get started.");
    assert_eq!(status["installed"], false);
    assert_eq!(status["version"], Value::Null);

    let (env, _) = managed_env(no_app_server());
    let disabled = ManagedCheck {
        enabled: false,
        ..managed_check(env, &fixture)
    };
    let status = disabled.check().await;
    assert_eq!(status["message"], "Codex is disabled in Ortres settings.");
}

#[tokio::test]
async fn a_failed_check_reports_the_account_that_is_saved_now() {
    let failing = fixture(Some(owned()));
    failing.fail_resolve.store(true, Ordering::SeqCst);
    let status = check(&failing).await;
    assert_eq!(
        status["message"],
        "Could not check Codex right now. Retry, or reconnect in provider settings."
    );
    assert_eq!(
        status["auth"],
        json!({
            "status": "authenticated",
            "label": "ChatGPT",
            "subscriptionSharing": true,
            "profileId": "oaiapp_test",
            "email": "account@example.test",
        })
    );
    assert_eq!(status["usageLimits"]["windows"], json!([]));

    // The account signs out while the check runs.
    let fixture = fixture(Some(owned()));
    let saved = Arc::clone(&fixture.saved);
    let (env, _) = managed_env(Arc::new(move |_| {
        *saved.lock().unwrap() = None;
        Err(std::io::Error::other("unavailable"))
    }));
    let status = managed_check(env, &fixture).check().await;
    assert_eq!(
        status["auth"],
        json!({ "status": "unauthenticated", "label": "ChatGPT" })
    );
    assert_eq!(status.get("usageLimits"), None);
}

#[tokio::test]
async fn a_runtime_failure_fails_the_instance() {
    let (mut env, _) = managed_env(no_app_server());
    env.make_codex_managed_runtime = Arc::new(|options| {
        ready(Err(ProviderDriverError {
            driver: DRIVER_KIND.to_owned(),
            instance_id: options.instance_id,
            detail: "no runtime".to_owned(),
            cause: None,
        }))
    });
    let config = CodexSettings {
        setup_mode: Some(crate::provider::codex_provider::CodexSetupMode::Managed),
        ..CodexSettings::default()
    };
    let created = (codex_driver(env).create)(create_input(INSTANCE_ID, config)).await;
    assert_eq!(created.err().unwrap().detail, "no runtime");
}

#[tokio::test]
async fn text_generation_runs_inside_the_accounts_access() {
    use ortres_provider::provider_core::server_text_generation_prompts::CommitMessagePromptInput;
    use ortres_provider::provider_options::ModelSelection;

    let controller = fixture(Some(owned())).runtime.auth.controller;
    let native = from_runner(
        Arc::new(|request| {
            let failed = TextGenerationError {
                operation: request.operation.as_str().to_owned(),
                detail: "The run failed.".to_owned(),
                cause: Some("a native cause".to_owned()),
            };
            ready(Err(failed))
        }),
        Arc::new(GitBranchNames),
    );
    let selection: ModelSelection =
        serde_json::from_value(json!({ "instanceId": INSTANCE_ID, "model": "gpt-5.4" })).unwrap();
    let input = CommitMessagePromptInput {
        branch: None,
        staged_summary: String::new(),
        staged_patch: String::new(),
        include_branch: None,
        policy: None,
    };
    let error = protect(native, controller)
        .generate_commit_message("/repo", &selection, input)
        .await
        .err()
        .unwrap();
    assert_eq!(error.operation, "generateCommitMessage");
    assert_eq!(error.detail, "The run failed.");
    assert_eq!(error.cause, None);
}
