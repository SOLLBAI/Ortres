#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;

use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_provider::provider_cursor::server_driver::CursorSessions;
use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::*;
use crate::provider::built_in_drivers::tests::{antigravity, no_name, no_name_with, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::provider_instance_registry::AnyProviderDriver;
use crate::provider_sign_in::antigravity::LaunchPayload;
use crate::without_node::js_helper::{self, JsHelper};
use crate::without_node::node_scripts::tests::install_script;
use crate::without_node::node_scripts::{refusal, saying_what_needs_node};
use crate::without_node::session_instances::tests::providers;

/// With one instance, `lab`, by default of a provider without a sign-in.
struct Asked {
    answer: AnswerHere,
    _fixture: Fixture,
    _scope: crate::provider::provider_instance_registry::Scope,
}

impl Asked {
    async fn new() -> Self {
        Self::with(|fixture| no_name(fixture).0, "noname").await
    }

    async fn with(driver: impl FnOnce(&Fixture) -> Arc<dyn AnyProviderDriver>, kind: &str) -> Self {
        let entry = json!({ "driver": kind, "enabled": true, "displayName": "Lab" });
        Self::of(driver, entry).await
    }

    async fn of(driver: impl FnOnce(&Fixture) -> Arc<dyn AnyProviderDriver>, entry: Value) -> Self {
        let fixture = Fixture::new();
        let driver = driver(&fixture);
        let (services, scope) = registry(driver, entry).await;
        Self::over(fixture, providers(services.registry), scope)
    }

    fn over(
        fixture: Fixture,
        providers: Providers,
        scope: crate::provider::provider_instance_registry::Scope,
    ) -> Self {
        let (_, registered) = watch::channel(Some(Arc::new(providers)));
        let settings: ReadSettings = Arc::new(|| std::future::ready(None).boxed());
        Self {
            answer: answer_here(registered, settings),
            _fixture: fixture,
            _scope: scope,
        }
    }

    async fn ask(&self, tag: &str, payload: Value) -> Answer {
        soon((self.answer)(tag, &payload).unwrap()).await
    }
}

#[tokio::test]
async fn answers_about_an_instance_as_node_does() {
    let asked = Asked::new().await;
    let lab = json!({ "instanceId": "lab" });
    assert_eq!(
        asked.ask("orchestrationSignInChanging", lab.clone()).await,
        Ok(json!({ "changing": false, "refusesProcesses": false, "stops": 0 }))
    );
    let refreshed = asked.ask("orchestrationProviderRefresh", lab).await;
    assert_eq!(refreshed.unwrap()["instanceId"], "lab");
    let gone = json!({ "instanceId": "gone" });
    assert_eq!(
        asked.ask("orchestrationSignInChanging", gone).await,
        Err(defect("This provider instance is no longer available"))
    );
    let command = json!({
        "instanceId": "lab",
        "text": "Hello",
        "hasAttachments": false,
        "sentByPerson": true,
    });
    assert_eq!(
        asked.ask("orchestrationPromptCommand", command).await,
        Ok(json!({ "handled": false }))
    );
}

/// An instance `lab` of a provider without a sign-in, on a computer with this Node.
async fn on_computer(js_helper: Arc<JsHelper>) -> Asked {
    let fixture = Fixture::new();
    let entry = json!({ "driver": "noname", "enabled": true });
    let (services, scope) = registry(no_name(&fixture).0, entry).await;
    let providers = Providers {
        js_helper,
        ..providers(services.registry)
    };
    Asked::over(fixture, providers, scope)
}

#[tokio::test]
async fn an_sdk_runs_in_the_node_of_the_user_or_says_which_it_needs() {
    let ask = async |asked: &Asked, worker: &str| {
        let request = json!({ "worker": worker });
        asked.ask("orchestrationSdkWorker", request).await
    };
    let without = on_computer(js_helper::tests::without_node()).await;
    for sdk in [Sdk::Cursor, Sdk::Muse] {
        let refused = json!({ "refused": js_helper::tests::refusal(sdk) });
        let name = if sdk == Sdk::Muse { "muse" } else { "cursor" };
        assert_eq!(ask(&without, name).await, Ok(refused));
    }
    let folder = tempfile::tempdir().unwrap();
    let answer = json!(["v24.0.0", "/node"]).to_string();
    let (helper, _) = js_helper::tests::with_node(folder.path(), Ok(&answer));
    let with = on_computer(helper).await;
    let started = ask(&with, "muse").await.unwrap();
    assert_eq!(started["command"], "/node");
    assert_eq!(started["args"][1], "muse");
    assert_eq!(
        ask(&with, "another").await,
        Err(defect("Unknown SDK worker"))
    );
}

#[tokio::test]
async fn a_cursor_session_gets_the_key_of_its_instance() {
    let signed_out = |instance_id: String| ProviderSetupError {
        instance_id,
        operation: "credentials".to_owned(),
        detail: "Sign in with Cursor.".to_owned(),
        cause: None,
    };
    for (key, expected) in [
        (Ok("scenario-key"), json!({ "apiKey": "scenario-key" })),
        (Err(()), json!({ "refused": "Sign in with Cursor." })),
    ] {
        let sessions = CursorSessions {
            catalog: Arc::new(|| Value::Null),
            api_key: Arc::new(move || {
                let key = key.map(str::to_owned);
                std::future::ready(key.map_err(|()| signed_out("lab".to_owned()))).boxed()
            }),
        };
        let asked = Asked::with(|fixture| no_name_with(fixture, sessions), "noname").await;
        let lab = json!({ "instanceId": "lab" });
        assert_eq!(asked.ask("orchestrationCursorKey", lab).await, Ok(expected));
    }
}

#[tokio::test]
async fn an_instance_answers_only_for_its_own_provider() {
    let asked = Asked::new().await;
    let lab = json!({ "instanceId": "lab" });
    assert_eq!(
        asked.ask("orchestrationCursorKey", lab).await,
        Err(defect("Not a Cursor instance"))
    );
    let launch = json!({ "instanceId": "lab", "op": "launch" });
    assert_eq!(
        asked.ask("orchestrationAntigravity", launch).await,
        Err(defect("Not an Antigravity instance"))
    );
}

#[tokio::test]
async fn a_thread_is_refused_where_its_program_lacks_node() {
    let folder = tempfile::tempdir().unwrap();
    let program = install_script(folder.path());
    let path = folder.path().to_string_lossy().into_owned();
    let environment = HashMap::from([("PATH".to_owned(), path)]);
    let config = json!({ "binaryPath": program });
    let driver = |fixture: &Fixture| {
        let drivers = vec![antigravity(fixture)];
        let helper = js_helper::tests::without_node();
        saying_what_needs_node(drivers, environment, "/home/someone", &helper).remove(0)
    };
    let entry = json!({ "driver": "antigravity", "enabled": false, "config": config });
    let asked = Asked::of(driver, entry).await;
    let answer = asked.ask(
        "orchestrationSignInChanging",
        json!({ "instanceId": "lab" }),
    );
    assert_eq!(answer.await, Ok(json!({ "refused": refusal(&program) })));
}

#[tokio::test]
async fn an_antigravity_session_shares_the_sign_in_and_the_status_of_its_instance() {
    let asked = Asked::with(antigravity, "antigravity").await;
    let ask = async |request: Value| {
        let mut request = request;
        request["instanceId"] = json!("lab");
        asked.ask("orchestrationAntigravity", request).await
    };
    let launch = ask(json!({ "op": "launch" })).await.unwrap();
    assert_eq!(launch["instanceId"], "lab");
    assert_eq!(launch["authMethod"], "oauth-personal");
    assert_eq!(launch["executablePath"], "/node");
    assert_eq!(launch["environment"]["PATH"], "/usr/bin");
    assert!(serde_json::from_value::<LaunchPayload>(launch).is_ok());
    assert_eq!(
        ask(json!({ "op": "processRefusal" })).await,
        Ok(Value::Null)
    );
    let default_model = ask(json!({ "op": "defaultModel" })).await.unwrap();
    assert!(default_model["defaultChatModel"].is_string());

    let goals = async || ask(json!({ "op": "supportsNativeGoals" })).await;
    assert_eq!(goals().await, Ok(json!(false)));
    let commands = json!({
        "op": "availableCommands",
        "cwd": "/work",
        "commands": [{ "name": "goal", "description": "Set a goal" }],
    });
    assert_eq!(ask(commands).await, Ok(Value::Null));
    assert_eq!(goals().await, Ok(json!(true)));
    // Signing in again starts without what the last account had.
    assert_eq!(ask(json!({ "op": "authRequired" })).await, Ok(Value::Null));
    assert_eq!(goals().await, Ok(json!(false)));
    assert!(ask(json!({ "op": "another" })).await.is_err());
}

#[tokio::test]
async fn leaves_to_others_what_is_theirs() {
    let asked = Asked::new().await;
    let for_git = json!({ "op": "ready", "for": "git" });
    assert!((asked.answer)(node_dispatch::TAG, &for_git).is_none());
    let unknown = json!({ "op": "scheduledTaskLaunch" });
    assert!((asked.answer)(node_dispatch::TAG, &unknown).is_none());
    assert!((asked.answer)("another", &json!({})).is_none());
    let tasks = json!({ "resource": "scheduled-tasks", "threadId": "t" });
    assert_eq!(
        asked.ask("orchestrationCleanup", tasks).await,
        Ok(Value::Null)
    );
    let unknown = json!({ "resource": "another", "threadId": "t" });
    assert!(asked.ask("orchestrationCleanup", unknown).await.is_err());
}
