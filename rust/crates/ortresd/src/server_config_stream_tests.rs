use std::sync::Mutex;

use futures::channel::mpsc::{UnboundedSender, unbounded};
use futures::channel::oneshot;
use ortres_protocol::{FromServer, Session};
use pretty_assertions::assert_eq;

use super::*;

fn provider(id: &str, enabled: bool) -> Value {
    json!({
        "instanceId": id, "driver": id, "enabled": enabled, "installed": true,
        "models": [{ "slug": "m" }], "slashCommands": [], "skills": [],
    })
}

fn ready(providers: &[Value]) -> Value {
    json!({
        "type": "ready", "providers": providers, "catalogs": {},
        "networkInterfaces": { "lo": [] }, "lastEventLoopStall": { "delayMs": 5 },
    })
}

fn changed(providers: &[Value]) -> Value {
    json!({ "type": "providers", "providers": providers, "catalogs": {} })
}

struct Fixture {
    node: UnboundedSender<Value>,
    sources: UnboundedSender<Vec<Value>>,
    servers: UnboundedSender<Vec<Value>>,
    direct: Option<oneshot::Sender<Value>>,
    stream: ChunkStream,
}

impl Fixture {
    fn new(options: Options) -> Self {
        let (node, feed) = unbounded();
        let (sources, source_changes) = unbounded();
        let (servers, server_changes) = unbounded();
        let (direct, late) = oneshot::channel::<Value>();
        let late = Mutex::new(Some(late));
        let begin: Begin = Box::new(move |interfaces| {
            assert_eq!(interfaces, json!({ "lo": [] }));
            let late = late
                .lock()
                .unwrap()
                .take()
                .map(|late| async move { late.await.ok().map(Late::DirectEndpoints) }.boxed());
            async move {
                Ok(Begun {
                    config: json!({
                        "keybindings": [], "settings": 1, "inferenceServers": [],
                        "directEndpoints": [],
                    }),
                    late: late.into_iter().collect(),
                })
            }
            .boxed()
        });
        let stream = subscribe(Updates {
            options,
            begin,
            feed: feed.boxed(),
            sources_now: Box::new(Vec::new),
            sources: source_changes.chain(stream::pending()).boxed(),
            servers: server_changes.chain(stream::pending()).boxed(),
            state: State::default(),
        });
        Self {
            node,
            sources,
            servers,
            direct: Some(direct),
            stream,
        }
    }

    async fn next(&mut self) -> Value {
        let mut chunk = self.stream.next().await.unwrap().unwrap();
        assert_eq!(chunk.len(), 1);
        chunk.remove(0)
    }

    /// Nothing comes for longer than the provider changes are held back.
    async fn silent(&mut self) {
        let waited = tokio::time::timeout(DEBOUNCE * 5, self.stream.next()).await;
        assert!(waited.is_err(), "{waited:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn sends_the_snapshot_first_and_only_provider_lists_that_differ_from_it() {
    let mut fixture = Fixture::new(Options::default());
    let first = [provider("codex", true), provider("claude", true)];
    // A change that Node told while the config was read.
    fixture.node.unbounded_send(ready(&first)).unwrap();
    let settings = json!({ "version": 1, "type": "settingsUpdated", "payload": { "settings": 2 } });
    fixture.node.unbounded_send(settings.clone()).unwrap();
    let snapshot = fixture.next().await;
    assert_eq!(snapshot["type"], json!("snapshot"));
    assert_eq!(snapshot["config"]["providers"], json!(first));
    assert_eq!(snapshot["config"]["settings"], json!(1));
    assert_eq!(
        snapshot["config"]["lastEventLoopStall"],
        json!({ "delayMs": 5 })
    );
    assert_eq!(fixture.next().await, settings);

    // The first values of what ortresd follows are those of the snapshot.
    fixture.sources.unbounded_send(Vec::new()).unwrap();
    fixture.servers.unbounded_send(Vec::new()).unwrap();
    fixture.silent().await;

    // Two changes in a row are one event.
    let second = [provider("codex", false), provider("claude", true)];
    let third = [provider("codex", false), provider("claude", false)];
    fixture.node.unbounded_send(changed(&second)).unwrap();
    fixture.node.unbounded_send(changed(&third)).unwrap();
    let update = fixture.next().await;
    assert_eq!(
        update,
        json!({
            "version": 1, "type": "providerStatuses",
            "payload": { "providers": third, "inferenceServers": [] },
        })
    );
    fixture.node.unbounded_send(changed(&third)).unwrap();
    fixture.silent().await;
    let server = json!({ "id": "local" });
    fixture
        .servers
        .unbounded_send(vec![server.clone()])
        .unwrap();
    let update = fixture.next().await;
    assert_eq!(update["payload"]["inferenceServers"], json!([server]));

    // A discovery that ends late sends the config as the client has it by now.
    let endpoints = json!([{ "kind": "lan" }]);
    fixture
        .direct
        .take()
        .unwrap()
        .send(endpoints.clone())
        .unwrap();
    let late = fixture.next().await;
    assert_eq!(late["config"]["directEndpoints"], endpoints);
    assert_eq!(late["config"]["providers"], json!(third));
    assert_eq!(late["config"]["inferenceServers"], json!([server]));
    assert_eq!(late["config"]["settings"], json!(2));
}

#[tokio::test(start_paused = true)]
async fn sends_deltas_and_usage_limits_to_a_client_that_asks_for_them() {
    let options = options(&json!({
        "usageLimitSources": true, "usageLimitsCommand": true, "providerStatusDeltas": true,
    }));
    let mut fixture = Fixture::new(options.unwrap());
    let first = [provider("codex", true)];
    fixture.node.unbounded_send(ready(&first)).unwrap();
    assert_eq!(fixture.next().await["type"], json!("snapshot"));
    fixture.servers.unbounded_send(Vec::new()).unwrap();
    let source = json!({ "accounts": [{ "driver": "codex", "used": 1 }] });
    fixture
        .sources
        .unbounded_send(vec![source.clone()])
        .unwrap();
    let told = fixture.next().await;
    assert_eq!(told["type"], json!("usageLimitSourcesUpdated"));
    assert_eq!(told["payload"], json!({ "sources": [source] }));
    let delta = fixture.next().await;
    assert_eq!(delta["type"], json!("providerStatusDeltas"));
    let [codex] = delta["payload"]["providers"].as_array().unwrap().as_slice() else {
        panic!("expected one provider");
    };
    assert_eq!(codex["slashCommands"][0]["name"], json!("usage-limits"));
    assert_eq!((codex.get("models"), codex.get("skills")), (None, None));
    // The same drivers with other numbers change no provider.
    let source = json!({ "accounts": [{ "driver": "codex", "used": 2 }] });
    fixture.sources.unbounded_send(vec![source]).unwrap();
    assert_eq!(
        fixture.next().await["type"],
        json!("usageLimitSourcesUpdated")
    );
    fixture.silent().await;
}

#[tokio::test(start_paused = true)]
async fn sends_a_new_snapshot_when_node_starts_the_feed_again_and_fails_when_it_ends() {
    let mut fixture = Fixture::new(Options::default());
    fixture.node.unbounded_send(ready(&[])).unwrap();
    fixture.next().await;
    let now = [provider("codex", true)];
    fixture.node.unbounded_send(ready(&now)).unwrap();
    let again = fixture.next().await;
    assert_eq!(again["type"], json!("snapshot"));
    assert_eq!(again["config"]["providers"], json!(now));
    fixture.node.close_channel();
    assert_eq!(fixture.stream.next().await, Some(Err(ended())));
    assert!(fixture.stream.next().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn hands_the_request_to_node_when_node_does_not_follow() {
    let mut fixture = Fixture::new(Options::default());
    let Some(Err(Failure::Die(defect))) = fixture.stream.next().await else {
        panic!("expected a hand back");
    };
    assert_eq!(defect["_tag"], json!("OrtresdDefer"));
    assert!(fixture.stream.next().await.is_none());
}

#[test]
fn takes_only_an_input_that_node_accepts() {
    assert_eq!(options(&json!({})), Some(Options::default()));
    // Catalogs are left out only together with the cwd snapshots that replace them.
    let catalogs = options(&json!({ "providerCatalogsOnDemand": true }));
    assert_eq!(catalogs, Some(Options::default()));
    for rejected in [
        json!(null),
        json!([]),
        json!({ "environmentThemes": null }),
        json!({ "providerStatusDeltas": 1 }),
    ] {
        assert!(!is_valid_input(&rejected), "{rejected}");
    }
}

#[tokio::test]
async fn is_counted_and_not_measured_in_its_window() {
    let router = Router::new().windowed_stream("config", WINDOW, |_, _| {
        let large = json!("x".repeat(output_protocol::MAX_PENDING_BYTES));
        stream::repeat_with(move || Ok(vec![large.clone()])).boxed()
    });
    let mut session = Session::new(Arc::new(router), Vec::new());
    session.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": "config", "payload": {}, "headers": [],
    }));
    let wait = std::time::Duration::from_secs(5);
    for _ in 0..output_protocol::MAX_PENDING_CHUNKS {
        let frame = tokio::time::timeout(wait, session.next()).await;
        assert!(matches!(frame, Ok(FromServer::Chunk { .. })));
    }
    let short = std::time::Duration::from_millis(100);
    let full = tokio::time::timeout(short, session.next()).await;
    assert!(full.is_err(), "nothing more goes out before an answer");
}
