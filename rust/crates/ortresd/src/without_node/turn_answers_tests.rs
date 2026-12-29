//! The model servers of `rust-turn-answers-golden.ts`, and the leases of a turn.

use std::pin::pin;

use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::watch;

use super::*;
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::provider::built_in_drivers::tests::{no_name, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::Fixture;
use crate::provider::provider_instance_registry::Scope;
use crate::without_node::new_database;
use crate::without_node::session_instances::tests::providers;

const GOLDEN: &str = include_str!("../../../../fixtures/golden/turn_answers/node.json");

#[test]
fn resolves_a_linked_server_as_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    for case in golden["gateways"].as_array().unwrap() {
        let resolution = resolve_managed_server(
            &case["settings"],
            case["snapshots"].as_array().unwrap(),
            case["instanceId"].as_str().unwrap(),
            case["protocol"].as_str().unwrap(),
        );
        assert_eq!(json!(resolution), case["resolution"], "{case}");
    }
}

/// Answers for one NoName instance called `lab`.
struct Lab {
    node: NodeCalls,
    providers: Arc<Providers>,
    _registration: watch::Sender<Option<Arc<Providers>>>,
    _scope: Scope,
    _fixture: Fixture,
    _home: TempDir,
}

impl Lab {
    async fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let database = home.path().join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let settings = SettingsService::open(home.path(), database).unwrap();
        let fixture = Fixture::new();
        let (driver, _up) = no_name(&fixture);
        let entry = json!({ "driver": "noname", "enabled": true });
        let (services, scope) = registry(driver, entry).await;
        let providers = Arc::new(providers(services.registry));
        let (registration, registered) = watch::channel(Some(Arc::clone(&providers)));
        let node = NodeCalls::default();
        node.answer_here(answer_here(registered, settings));
        Self {
            node,
            providers,
            _registration: registration,
            _scope: scope,
            _fixture: fixture,
            _home: home,
        }
    }

    async fn ask(&self, tag: &str, payload: Value) -> Result<Value, NodeCallError> {
        self.node.call(tag, payload, ACQUIRE_WAIT).await
    }
}

#[tokio::test]
async fn a_session_holds_an_update_off() {
    let lab = Lab::new().await;
    let lease = json!({ "leaseId": "a", "providerInstanceId": "lab" });
    assert_eq!(lab.ask(EXECUTION, lease.clone()).await, Ok(Value::Null));
    assert_eq!(
        lab.ask(EXECUTION_RENEW, lease.clone()).await,
        Ok(json!(true))
    );
    let gate = Arc::clone(&lab.providers.upkeep.installation_gate);
    let mut update = pin!(gate.update(&["lab"], async { Ok::<_, ()>(()) }));
    assert!(update.as_mut().now_or_never().is_none());
    assert_eq!(
        lab.ask(EXECUTION_RELEASE, lease.clone()).await,
        Ok(Value::Null)
    );
    update.await.unwrap();
    assert_eq!(lab.ask(EXECUTION_RENEW, lease).await, Ok(json!(false)));
}

#[tokio::test]
async fn holds_the_install_of_one_driver_once() {
    let lab = Lab::new().await;
    let hold = |id: &str, driver: &str| json!({ "leaseId": id, "driver": driver });
    let held = Ok(json!({ "leased": [] }));
    assert_eq!(lab.ask(HOLD, hold("a", "codex")).await, held);
    assert_eq!(lab.ask(HOLD, hold("b", "antigravity")).await, held);
    let mut second = pin!(lab.ask(HOLD, hold("c", "codex")));
    let early = tokio::time::timeout(Duration::from_millis(50), &mut second);
    assert!(early.await.is_err());
    let released = lab.ask(HOLD_RELEASE, json!({ "leaseId": "a" }));
    assert_eq!(released.await, Ok(Value::Null));
    assert_eq!(second.await, held);
    assert!(lab.ask(HOLD, hold("d", "grok")).await.is_err());
}

#[tokio::test]
async fn answers_about_an_instance_that_is_neither() {
    let lab = Lab::new().await;
    let codex = |payload| lab.ask(ORCHESTRATION_CODEX, payload);
    let runtime = json!({ "op": "runtime", "leaseId": "a", "providerInstanceId": "lab" });
    assert_eq!(
        codex(runtime).await,
        Ok(json!({ "refused": {
            "instanceId": "lab",
            "operation": "runtime",
            "detail": "Ortres does not manage the sign-in of this Codex instance.",
        } }))
    );
    let renewed = codex(json!({ "op": "runtimeRenew", "leaseId": "a" }));
    assert_eq!(renewed.await, Ok(json!(false)));
    let gateway = json!({
        "op": "gateway",
        "providerInstanceId": "lab",
        "protocol": "responses",
    });
    assert_eq!(codex(gateway).await, Ok(json!({ "resolution": null })));
    let window = json!({ "id": "five", "kind": "session", "label": "5 hours", "usedPercent": 1 });
    let report = json!({
        "op": "usageLimits",
        "providerInstanceId": "gone",
        "report": { "windows": [window], "checkedAt": "2026-01-01T00:00:00.000Z" },
    });
    assert_eq!(codex(report).await, Ok(Value::Null));
    assert_eq!(
        codex(json!({ "op": "gatewayRelease", "leaseId": "a" })).await,
        Err(NodeCallError::NotConnected)
    );

    let catalog = json!({ "op": "catalog", "providerInstanceId": "lab" });
    assert!(matches!(
        lab.ask(CLAUDE, catalog).await,
        Err(NodeCallError::Failed(_))
    ));
}
