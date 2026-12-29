#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::*;
use crate::provider::built_in_drivers::tests::{no_name, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::without_node::session_instances::tests::providers;

/// With one instance, `lab`, of a provider without a sign-in.
struct Asked {
    answer: AnswerHere,
    _fixture: Fixture,
    _scope: crate::provider::provider_instance_registry::Scope,
}

impl Asked {
    async fn new() -> Self {
        let fixture = Fixture::new();
        let (driver, _up) = no_name(&fixture);
        let entry = json!({ "driver": "noname", "enabled": true, "displayName": "Lab" });
        let (services, scope) = registry(driver, entry).await;
        let (_, registered) = watch::channel(Some(Arc::new(providers(services.registry))));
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

#[tokio::test]
async fn refuses_in_words_what_needs_node() {
    let asked = Asked::new().await;
    let refused = |detail: &str| Ok(json!({ "refused": detail }));
    let ask = |tag: &'static str, payload: Value| asked.ask(tag, payload);
    let worker = json!({ "worker": "muse" });
    assert_eq!(
        ask("orchestrationSdkWorker", worker).await,
        refused(NO_MUSE)
    );
    let worker = json!({ "worker": "cursor" });
    assert_eq!(
        ask("orchestrationSdkWorker", worker).await,
        refused(NO_CURSOR)
    );
    let lab = json!({ "instanceId": "lab" });
    assert_eq!(ask("orchestrationCursorKey", lab).await, refused(NO_CURSOR));
    let launch = json!({ "instanceId": "lab", "op": "launch" });
    assert_eq!(
        ask("orchestrationAntigravity", launch).await,
        refused(NO_ANTIGRAVITY)
    );
    let error = json!({ "reason": "runner_unavailable", "detail": NO_ACP_AGENTS });
    assert_eq!(
        ask("orchestrationAgentResolve", json!({})).await,
        Ok(json!({ "error": error }))
    );
}

#[tokio::test]
async fn leaves_to_others_what_is_theirs() {
    let asked = Asked::new().await;
    let for_git = json!({ "op": "ready", "for": "git" });
    assert!((asked.answer)(node_dispatch::TAG, &for_git).is_none());
    assert!((asked.answer)("another", &json!({})).is_none());
    let tasks = json!({ "resource": "scheduled-tasks", "threadId": "t" });
    assert_eq!(
        asked.ask("orchestrationCleanup", tasks).await,
        Ok(Value::Null)
    );
    let unknown = json!({ "resource": "another", "threadId": "t" });
    assert!(asked.ask("orchestrationCleanup", unknown).await.is_err());
}
