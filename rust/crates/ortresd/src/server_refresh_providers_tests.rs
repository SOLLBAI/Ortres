use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_node::test_node::{self, FakeNode, died};

#[derive(Default)]
struct FakeLimits(AtomicUsize);

impl UsageLimits for FakeLimits {
    fn refresh(&self) -> BoxFuture<'_, ()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        std::future::ready(()).boxed()
    }

    fn current(&self) -> Vec<Value> {
        vec![json!({ "accounts": [{ "driver": "codex" }] })]
    }
}

fn node() -> FakeNode {
    test_node::start(|tag, _| {
        Exit::Success(match tag {
            RUN => json!({
                "providers": [{
                    "instanceId": "codex", "driver": "codex", "models": [{ "slug": "m" }],
                    "slashCommands": [{ "name": "init", "description": "d" }], "skills": [],
                    "workspaceSnapshots": [{ "cwd": "/w", "slashCommands": [], "skills": [] }],
                }],
                "catalogs": {},
            }),
            _ => Value::Null,
        })
    })
}

fn tags(node: &FakeNode) -> Vec<String> {
    node.asked().into_iter().map(|(tag, _)| tag).collect()
}

/// The answer, how often the limits were read, and what Node was asked.
async fn ask(input: Value) -> (Value, usize, Vec<String>) {
    let (node, limits) = (node(), Arc::new(FakeLimits::default()));
    let shared: Limits = limits.clone();
    let answer = refresh(&node.node, &shared, input).await.unwrap();
    (answer, limits.0.load(Ordering::SeqCst), tags(&node))
}

#[tokio::test]
async fn refreshes_what_the_input_names() {
    let none = json!({ "providers": [] });
    let (answer, limits, asked) = ask(json!({ "modelCatalogOnly": true })).await;
    assert_eq!((answer, limits), (none.clone(), 0));
    assert_eq!(asked, [PREPARE]);
    let (answer, limits, asked) =
        ask(json!({ "reloadSecrets": true, "omitProviders": true })).await;
    assert_eq!((answer, limits), (none, 1));
    assert_eq!(asked, [PREPARE, RUN]);
    // Secrets of one instance are read again by the registry itself.
    let one = json!({ "instanceId": "codex", "reloadSecrets": true });
    let (answer, limits, asked) = ask(one).await;
    assert_eq!(answer["providers"][0]["models"], json!([{ "slug": "m" }]));
    assert_eq!(limits, 0);
    assert_eq!(asked, [RUN]);
}

#[tokio::test]
async fn answers_with_what_the_client_asked_for() {
    let input = json!({ "workspaceSnapshotsOnDemand": true, "usageLimitsCommand": true });
    let (all, ..) = ask(input).await;
    let codex = &all["providers"][0];
    assert_eq!(codex.get("workspaceSnapshots"), None);
    assert_eq!(codex["slashCommands"][1]["name"], json!("usage-limits"));
    let (one, ..) = ask(json!({
        "instanceId": "codex", "cwd": "/w", "omitProviders": true,
        "workspaceSnapshotsOnDemand": true, "usageLimitsCommand": true,
    }))
    .await;
    let codex = &one["providers"][0];
    assert_eq!(
        (&codex["models"], &codex["slashCommands"]),
        (&json!([]), &json!([]))
    );
    let commands = &codex["workspaceSnapshots"][0]["slashCommands"];
    assert_eq!(commands[0]["name"], json!("usage-limits"));
}

#[tokio::test]
async fn hands_back_only_what_node_did_not_begin() {
    let limits: Limits = Arc::new(FakeLimits::default());
    let away = refresh(
        &NodeCalls::default(),
        &limits,
        json!({ "instanceId": "codex" }),
    )
    .await;
    assert_eq!(away, Err(hand_back_because(HandBack::NodeCall)));
    let dies = test_node::start(|_, _| died());
    let died = refresh(&dies.node, &limits, json!({ "instanceId": "codex" })).await;
    assert_ne!(died, Err(hand_back_because(HandBack::NodeCall)));
    assert!(died.is_err());

    let error = json!({ "_tag": "ProviderSetupError", "detail": "signed out" });
    let answer = json!({ "failed": error });
    let refuses = test_node::start(move |_, _| Exit::Success(answer.clone()));
    let refused = refresh(&refuses.node, &limits, json!({ "instanceId": "codex" })).await;
    assert_eq!(refused, Err(Failure::Fail(error)));
}

#[test]
fn takes_only_an_input_that_node_keeps_as_it_is() {
    for kept in [
        json!({}),
        json!({ "instanceId": "codex_work", "cwd": "/w", "fresh": false }),
    ] {
        assert!(is_valid_input(&kept), "{kept}");
    }
    for left in [
        json!(null),
        json!({ "instanceId": " codex" }),
        json!({ "instanceId": 1 }),
        json!({ "cwd": "" }),
        json!({ "cwd": null }),
        json!({ "refreshModels": "yes" }),
    ] {
        assert!(!is_valid_input(&left), "{left}");
    }
}
