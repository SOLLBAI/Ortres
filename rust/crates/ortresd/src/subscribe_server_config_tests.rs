use futures::FutureExt as _;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;

fn config() -> Value {
    json!({
        "providers": [{ "instanceId": "codex", "status": "ready", "models": [1], "skills": [] }],
        "inferenceServers": [],
        "settings": { "theme": "a" },
        "keybindings": [],
        "issues": [],
        "remoteOpenTargets": [],
        "directEndpoints": [],
        "availableEditors": [],
    })
}

fn provider(status: &str) -> Value {
    json!([{ "instanceId": "codex", "status": status, "models": [1], "skills": [] }])
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect()
}

fn changes() -> (mpsc::UnboundedSender<Change>, BoxStream<'static, Change>) {
    let (tell, told) = mpsc::unbounded_channel();
    let told = stream::unfold(
        told,
        |mut told| async move { Some((told.recv().await?, told)) },
    );
    (tell, told.boxed())
}

#[tokio::test(start_paused = true)]
async fn sends_the_snapshot_first_and_then_every_change_made_since() {
    let (tell, told) = changes();
    // Told before the client reads anything, as a change between the read and the first event is.
    tell.send(Change::Settings(json!({ "theme": "b" })))
        .unwrap();
    let mut stream = events(config(), false, told);
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(kinds(&first), ["snapshot"]);
    assert_eq!(first[0]["config"]["settings"], json!({ "theme": "a" }));
    let next = stream.next().await.unwrap().unwrap();
    assert_eq!(kinds(&next), ["settingsUpdated"]);
    assert_eq!(next[0]["payload"]["settings"], json!({ "theme": "b" }));

    tell.send(Change::Lost).unwrap();
    assert!(stream.next().await.unwrap().is_err());
    assert!(stream.next().await.is_none());
}

#[test]
fn reads_the_options_and_sends_what_they_ask_for() {
    assert_eq!(Options::read(&json!({})), Some(Options::default()));
    assert_eq!(Options::read(&json!({ "usageLimitsCommand": 1 })), None);
    assert_eq!(Options::read(&json!(null)), None);
    let options = Options::read(&json!({
        "usageLimitsCommand": true,
        "providerCatalogDigests": true,
    }))
    .unwrap();
    assert_eq!(
        options.feed()["options"],
        json!({
            "usageLimitsCommand": true,
            "workspaceSnapshotsOnDemand": false,
            "providerCatalogsOnDemand": false,
            "providerCatalogDigests": true,
        })
    );

    let mut outbox = Outbox::new(config(), true);
    assert!(outbox.apply(Change::Providers(provider("error"))));
    outbox.settle_statuses();
    let events = outbox.take();
    assert_eq!(kinds(&events), ["providerStatusDeltas"]);
    // Lists the client already holds are left out.
    assert_eq!(
        events[0]["payload"],
        json!({ "providers": [{ "instanceId": "codex", "status": "error" }] })
    );
    // What was left for later is sent as a whole config.
    outbox.apply(Change::DirectEndpoints(json!([{ "kind": "lan" }])));
    let events = outbox.take();
    assert_eq!(kinds(&events), ["snapshot"]);
    assert_eq!(events[0]["config"]["providers"], provider("error"));
}

#[tokio::test(start_paused = true)]
async fn keeps_only_the_newest_of_each_kind_for_a_client_that_does_not_read() {
    let (tell, told) = changes();
    let mut stream = events(config(), false, told);
    stream.next().await;
    for count in 0..1000 {
        tell.send(Change::Settings(json!({ "count": count })))
            .unwrap();
        tell.send(Change::Providers(provider(&count.to_string())))
            .unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let waiting = stream.next().await.unwrap().unwrap();
    assert_eq!(kinds(&waiting), ["providerStatuses", "settingsUpdated"]);
    assert_eq!(waiting[0]["payload"]["providers"], provider("999"));
    assert_eq!(waiting[1]["payload"]["settings"], json!({ "count": 999 }));
    assert!(stream.next().now_or_never().is_none());
}
