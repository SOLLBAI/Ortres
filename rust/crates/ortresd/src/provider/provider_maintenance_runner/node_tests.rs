#![allow(clippy::unwrap_used)]

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::super::UpdateProviderTarget;
use super::super::runner_tests::{MockSpawner, linux_spawn_command, mock_spawner, output};
use super::*;
use crate::project::project_clone_node::test_node::{self, FakeNode};

fn provider(version: &str, checked_at: &str) -> Value {
    json!({
        "instanceId": "codex_work",
        "driver": "codex",
        "enabled": true,
        "installed": true,
        "version": version,
        "status": "ready",
        "auth": { "status": "authenticated" },
        "checkedAt": checked_at,
        "models": [],
        "slashCommands": [],
        "skills": [],
    })
}

/// Node with one Codex 1.0.0 whose installer brings 2.0.0. `lost` is not answered.
fn node(lock_key: &str, lost: &'static str) -> FakeNode {
    let lock_key = lock_key.to_owned();
    test_node::start(move |tag, payload| {
        if tag == lost {
            return test_node::died();
        }
        Exit::Success(match tag {
            "providerUpdateProviders" => json!([provider("1.0.0", "2026-01-01T00:00:00.000Z")]),
            "providerUpdateRefresh" => json!([provider("1.0.0", "2026-01-01T00:00:01.000Z")]),
            "providerUpdateRefreshAfter" => json!([provider("2.0.0", "2026-01-01T00:00:02.000Z")]),
            "providerUpdateCapabilities" => json!({
                "packageName": "@openai/codex",
                "ownComparison": false,
                "update": {
                    "command": "npm install -g @openai/codex@latest",
                    "executable": "npm",
                    "args": ["install", "-g", "@openai/codex@latest"],
                    "lockKey": lock_key,
                    "env": { "CODEX_HOME": "/codex" },
                    "unsetEnv": [],
                },
            }),
            "providerUpdateLatestVersion" => json!("2.0.0"),
            "providerUpdateInvalidateLatest" | "providerUpdateCompatibility" => Value::Null,
            "providerUpdateState" => match payload["state"]["status"].as_str() {
                Some("queued" | "running") => json!([]),
                _ => {
                    let mut updated = provider("2.0.0", "2026-01-01T00:00:02.000Z");
                    updated["updateState"] = payload["state"].clone();
                    json!([updated])
                }
            },
            _ => json!(true),
        })
    })
}

fn runner_with(node: &FakeNode, spawner: &Arc<MockSpawner>) -> Arc<ProviderMaintenanceRunner> {
    ok::layer(ProviderMaintenanceRunnerServices {
        provider_registry: Arc::new(NodeRegistry(Arc::clone(&node.node))),
        spawner: spawner.clone(),
        resolve_spawn_command: linux_spawn_command(),
        http_client: Arc::new(NoRequests),
        latest_versions: Arc::new(ProviderLatestVersions::new()),
        installation_gate: Arc::new(NodeInstallationGate(Arc::clone(&node.node))),
        antigravity_installation: None,
        scope: Scope::default(),
    })
}

fn target() -> UpdateProviderTarget {
    UpdateProviderTarget {
        provider: "codex".to_owned(),
        instance_id: Some("codex_work".to_owned()),
        target_version: None,
    }
}

/// The lock is also one between the processes of this machine.
fn lock_key() -> String {
    format!("npm-global:{}", uuid::Uuid::new_v4())
}

#[tokio::test]
async fn updates_a_provider_over_the_registry_of_node() {
    let node = node(&lock_key(), "");
    let spawner = mock_spawner(|| output("changed 1 package", "", 0));
    let updated = runner_with(&node, &spawner)
        .update_provider(target())
        .await
        .unwrap();

    let state = serde_json::to_value(&updated.providers[0]).unwrap()["updateState"].clone();
    assert_eq!(state["status"], "succeeded");
    assert_eq!(state["message"], "Provider updated.");
    assert_eq!(state["output"], "changed 1 package");
    assert_eq!(spawner.commands(), ["npm install -g @openai/codex@latest"]);
    let asked: Vec<String> = node
        .asked()
        .into_iter()
        .filter(|(tag, _)| tag != "providerUpdateHoldRenew" && tag != "providerUpdateHoldRelease")
        .map(
            |(tag, payload)| match payload["state"]["message"].as_str() {
                Some(message) => format!("{tag}: {message}"),
                None => tag,
            },
        )
        .collect();
    assert_eq!(
        asked,
        [
            "providerUpdateCapabilities",
            "providerUpdateState: Waiting for another provider update to finish.",
            "providerUpdateState: Checking for the latest version",
            "providerUpdateCapabilities",
            "providerUpdateInvalidateLatest",
            "providerUpdateLatestVersion",
            "providerUpdateCompatibility",
            "providerUpdateProviders",
            "providerUpdateRefresh",
            "providerUpdateProviders",
            "providerUpdateState: Waiting for running provider work to finish.",
            "providerUpdateHold",
            "providerUpdateState: Running npm install -g @openai/codex@latest",
            "providerUpdateState: Verifying the installed version",
            "providerUpdateCapabilities",
            "providerUpdateInvalidateLatest",
            "providerUpdateRefreshAfter",
            "providerUpdateLatestVersion",
            "providerUpdateState: Provider updated.",
        ]
    );
    let hold = node
        .asked()
        .into_iter()
        .find(|(tag, _)| tag == "providerUpdateHold");
    assert_eq!(
        hold.unwrap().1["providerInstanceIds"],
        json!(["codex_work"])
    );
}

#[tokio::test]
async fn installs_nothing_without_the_hold_of_node() {
    let node = node(&lock_key(), "providerUpdateHold");
    let spawner = mock_spawner(|| output("", "", 0));
    let updated = runner_with(&node, &spawner)
        .update_provider(target())
        .await
        .unwrap();
    let state = serde_json::to_value(&updated.providers[0]).unwrap()["updateState"].clone();
    assert_eq!(state["status"], "failed");
    assert_eq!(
        state["message"],
        "Could not wait for running provider work. Try again."
    );
    assert!(spawner.commands().is_empty());
}

#[tokio::test]
async fn starts_nothing_when_node_cannot_say_how() {
    let node = node(&lock_key(), "providerUpdateCapabilities");
    let spawner = mock_spawner(|| output("", "", 0));
    let runner = runner_with(&node, &spawner);
    assert_eq!(runner.check(&target()).await, Err(RegistryLost));
    assert_eq!(node.asked().len(), 1);
}

#[tokio::test]
async fn fails_an_update_whose_registry_is_lost() {
    let node = node(&lock_key(), "providerUpdateState");
    let spawner = mock_spawner(|| output("", "", 0));
    let refused = runner_with(&node, &spawner).update_provider(target()).await;
    let refused = refused.unwrap_err();
    assert_eq!(refused.provider, "codex");
    assert_eq!(refused.reason, super::super::REGISTRY_LOST);
    assert!(spawner.commands().is_empty());
}
