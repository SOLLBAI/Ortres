#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use ortres_provider::provider_cursor::server_driver::CursorSessions;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;
use crate::acp_registry_routes::ConnectPayload;
use crate::provider::built_in_drivers::tests::{no_name, no_name_with, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::Fixture;
use crate::provider::provider_instance_registry_mutator::ProviderInstanceConfigMap;
use crate::without_node::session_instances::tests::providers;

fn entry(name: &str) -> Value {
    json!({
        "driver": "noname",
        "enabled": false,
        "displayName": name,
        "environment": [{ "name": "A", "value": "1", "sensitive": false }],
    })
}

#[tokio::test]
async fn an_instance_goes_to_the_threads_as_node_sends_it() {
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let (services, _scope) = registry(driver, entry("Lab")).await;
    let providers = providers(services.registry);
    let sent = wire_instance(providers.session_instance("lab").unwrap()).await;
    assert_eq!(sent["instanceId"], "lab");
    assert_eq!(sent["driver"], "noname");
    assert_eq!(sent["displayName"], "Lab");
    assert_eq!(sent["environment"], entry("Lab")["environment"]);
    assert_eq!(sent["enabled"], false);
    assert_eq!(sent["continuationKey"], "noname:instance:lab");
    assert_eq!(sent["credentialBinding"], Value::Null);
    assert_eq!(sent["snapshot"]["instanceId"], "lab");
    assert_eq!(sent["cursorCatalog"], Value::Null);

    let known = KnownInstances::default();
    let whole = json!({ "revision": 1, "instances": [sent], "providers": [] });
    assert_eq!(known.receive(whole), Some(()));
}

#[tokio::test]
async fn a_cursor_instance_goes_with_its_catalog() {
    let fixture = Fixture::new();
    let catalog = json!({ "models": [{ "slug": "auto" }], "sdkModels": [{ "id": "auto" }] });
    let known = catalog.clone();
    let sessions = CursorSessions {
        catalog: Arc::new(move || known.clone()),
        api_key: Arc::new(|| std::future::ready(Ok("scenario-key".to_owned())).boxed()),
    };
    let driver = no_name_with(&fixture, sessions);
    let (services, _scope) = registry(driver, entry("Lab")).await;
    let providers = providers(services.registry);
    let sent = wire_instance(providers.session_instance("lab").unwrap()).await;
    assert_eq!(sent["cursorCatalog"], catalog);
    // Never the key: only a session that starts asks for it.
    assert!(!sent.to_string().contains("scenario-key"));
}

#[tokio::test]
async fn a_changed_instance_is_sent_again() {
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let (services, _scope) = registry(driver, entry("Lab")).await;
    let providers = Arc::new(providers(services.registry));
    let known = KnownInstances::default();
    let first = providers.session_instance("lab").unwrap().launch;
    send(&providers, &known, 1).await;
    let (_shown, told) = mpsc::unbounded_channel();
    let told = stream::unfold(told, |mut told| async { Some((told.recv().await?, told)) });
    let changes = providers.instances.subscribe_changes();
    let sending = keep_sending(Arc::clone(&providers), known.clone(), changes, told.boxed());
    let _sending = AbortOnDrop(tokio::spawn(sending));

    assert!(known.replaced(first.clone()).now_or_never().is_none());
    let replaced = known.replaced(first);
    let renamed = ProviderInstanceConfigMap::from_iter([("lab".to_owned(), entry("Other"))]);
    services.mutator.reconcile(renamed).await;
    let replaced = tokio::time::timeout(Duration::from_secs(20), replaced);
    replaced.await.unwrap();
}

#[tokio::test]
async fn describes_the_server_as_the_start_reads_it() {
    let folder = tempfile::tempdir().unwrap();
    let base_dir = folder.path();
    let home = Home {
        base_dir,
        cwd: &base_dir.join("work"),
        migration_head: 1,
    };
    // Without a database there are no older threads either.
    let server = server(&home, &base_dir.join("none.sqlite")).await.unwrap();
    assert_eq!(server["worktreesDir"], json!(base_dir.join("worktrees")));
    assert!(server["homeDirectory"].is_string());
    let agents: ConnectPayload = serde_json::from_value(server["agents"].clone()).unwrap();
    assert!(agents.legacy_subagent_thread_ids.is_empty());
    assert!(!agents.native_events);
    let attachments = base_dir.join("userdata").join("attachments");
    assert_eq!(
        server["agents"]["paths"]["attachmentsDir"],
        json!(attachments)
    );
}
