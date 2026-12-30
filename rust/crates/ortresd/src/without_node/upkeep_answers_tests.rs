//! The usage plans of `rust-turn-answers-golden.ts`, and what is refused before anything runs.

use std::collections::HashMap;
use std::time::Duration;

use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::*;
use crate::node_calls::NodeCalls;
use crate::provider::built_in_drivers::tests::{no_name, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::Fixture;
use crate::provider::provider_instance_registry::ProviderInstanceRegistry;
use crate::provider::provider_instance_registry_hydration::tests::Settings;
use crate::without_node::provider_answers::tests::idle_registry;
use crate::without_node::session_instances::tests::providers;

const GOLDEN: &str = include_str!("../../../../fixtures/golden/turn_answers/node.json");

struct NoHttp;

impl RegistryClient for NoHttp {
    fn get(&self, _: String, _: &'static str) -> BoxFuture<'static, Result<(u16, String), String>> {
        panic!("not asked for")
    }
}

/// Over an idle registry, and without the managed runtimes of this process.
pub(crate) fn idle_upkeep(instances: &Arc<dyn ProviderInstanceRegistry>) -> Upkeep {
    let checks = InstallationChecks {
        instances: Arc::clone(instances),
        providers: idle_registry(),
        settings: Arc::new(Settings::new(json!({}))),
        host_environment: Arc::new(Mutex::new(HashMap::new())),
        platform: "linux".to_owned(),
        home: "/made-up".to_owned(),
    };
    let versions = Arc::new(ProviderLatestVersions::new());
    let upkeep = Upkeep::new(checks, Arc::new(NoHttp), versions, Scope::default());
    let runner = upkeep.make_runner(None).unwrap();
    assert!(upkeep.runner.set(runner).is_ok());
    upkeep
}

#[test]
fn collects_the_local_models_as_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    for case in golden["usages"].as_array().unwrap() {
        let servers = case["servers"].as_array().unwrap();
        let models = local_usage_models(&case["providers"], servers);
        assert_eq!(json!(models), case["localModels"]);
    }
}

#[tokio::test]
async fn answers_about_an_instance_without_upkeep() {
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let entry = json!({ "driver": "noname", "enabled": true });
    let (services, _scope) = registry(driver, entry).await;
    let made = Some(Arc::new(providers(services.registry)));
    let (_registration, registered) = watch::channel(made);
    let node = NodeCalls::default();
    node.answer_here(answer_here(registered));
    let ask = async |tag: &str, payload: Value| {
        let answered = node.call(tag, payload, Duration::from_secs(30)).await;
        answered.unwrap()
    };
    let refused = |detail: &str| json!({ "refused": { "detail": detail } });

    let gone = json!({ "instanceId": "gone" });
    let lab = json!({ "instanceId": "lab" });
    assert_eq!(
        ask("providerResetCreditPlan", gone).await,
        refused("Provider instance not found.")
    );
    assert_eq!(
        ask("providerResetCreditPlan", lab).await,
        refused("This provider does not bank reset credits.")
    );
    let confirmed = json!({ "instanceId": "lab", "outcome": "reset" });
    assert_eq!(
        ask("providerResetCreditConfirm", confirmed).await,
        json!({})
    );

    let planned = json!({ "instanceId": "lab", "operation": "install" });
    let planned = ask("providerInstallPlan", planned).await;
    assert_eq!(planned["refused"]["_tag"], "ProviderSetupError");
    assert_eq!(planned["refused"]["instanceId"], "lab");

    let unread = json!({ "leaseId": "a", "input": { "provider": " " } });
    assert_eq!(
        ask("providerUpdateStart", unread).await,
        json!({ "unsupported": true })
    );
    let input = json!({ "provider": "noname", "instanceId": "lab" });
    let started = json!({ "leaseId": "a", "input": input });
    assert_eq!(
        ask("providerUpdateStart", started).await,
        json!({ "failed": {
            "provider": "noname",
            "reason": "This provider does not support one-click updates.",
        } })
    );
    let renewed = ask("providerUpdateRenew", json!({ "leaseId": "a" })).await;
    assert_eq!(renewed, json!(false));
}
