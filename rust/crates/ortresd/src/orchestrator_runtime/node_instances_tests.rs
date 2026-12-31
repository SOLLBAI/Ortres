use crate::node_calls::test_link::FakeLink as _;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt as _;
use ortres_orchestration::provider_adapter_registry::{
    ProviderAdapterRegistryV2, from_provider_instance_registry,
};
use ortres_protocol::message::Exit;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::*;
use pretty_assertions::assert_eq;

use super::*;

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

#[derive(Default)]
struct Agents {
    opened: AtomicUsize,
    closed: AtomicUsize,
}

struct Agent(Arc<Agents>, String);
struct Session(Arc<Agents>);

impl ProviderAdapterV2 for Agent {
    fn instance_id(&self) -> &str {
        &self.1
    }

    fn driver(&self) -> &str {
        "acpRegistry"
    }

    fn get_capabilities(&self) -> Answer<Value> {
        ready(Ok(json!({}))).boxed()
    }

    fn plan_selection_transition(&self, _: Value) -> Answer<Value> {
        ready(Ok(Value::Null)).boxed()
    }

    fn open_session(
        &self,
        _: ProviderAdapterV2OpenSessionInput,
    ) -> Answer<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        self.0.opened.fetch_add(1, Ordering::SeqCst);
        let session: Arc<dyn ProviderAdapterV2SessionRuntime> =
            Arc::new(Session(Arc::clone(&self.0)));
        ready(Ok(session)).boxed()
    }
}

impl ProviderAdapterV2SessionRuntime for Session {
    fn instance_id(&self) -> &str {
        "replay"
    }

    fn driver(&self) -> &str {
        "acpRegistry"
    }

    fn provider_session_id(&self) -> &str {
        "session-1"
    }

    fn provider_session(&self) -> Value {
        Value::Null
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        futures::stream::empty().boxed()
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let agents = Arc::clone(&self.0);
        Some(
            async move {
                agents.closed.fetch_add(1, Ordering::SeqCst);
            }
            .boxed(),
        )
    }

    fn ensure_thread(&self, _: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        panic!("unused")
    }

    fn resume_thread(&self, _: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        panic!("unused")
    }

    fn start_turn(&self, _: ProviderAdapterV2TurnInput) -> Answer<()> {
        panic!("unused")
    }

    fn steer_turn(&self, _: ProviderAdapterV2SteerInput) -> Answer<()> {
        panic!("unused")
    }

    fn interrupt_turn(&self, _: ProviderAdapterV2InterruptInput) -> Answer<()> {
        panic!("unused")
    }

    fn respond_to_runtime_request(
        &self,
        _: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        panic!("unused")
    }

    fn read_thread_snapshot(
        &self,
        _: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        panic!("unused")
    }

    fn rollback_thread(
        &self,
        _: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        panic!("unused")
    }

    fn fork_thread(&self, _: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        panic!("unused")
    }
}

fn instance(id: &str, driver: &str, config: &Value) -> Value {
    json!({
        "instanceId": id,
        "driver": driver,
        "displayName": format!("The {id}"),
        "enabled": true,
        "environment": [],
        "config": config,
        "continuationKey": format!("{driver}:instance:{id}"),
        "credentialBinding": { "owner": "provider", "key": "shared" },
        "snapshot": { "instanceId": id, "supportedRuntimeModes": ["full-access"] },
    })
}

struct Fixture {
    node: Arc<NodeCalls>,
    agents: Arc<Agents>,
    made_with: Arc<Mutex<Vec<Value>>>,
    known: KnownInstances,
    instances: NodeInstances,
    registry: Arc<dyn ProviderAdapterRegistryV2>,
}

fn fixture() -> Fixture {
    let node = Arc::<NodeCalls>::default();
    let agents = Arc::<Agents>::default();
    let made_with = Arc::<Mutex<Vec<Value>>>::default();
    let make: MakeAdapter = Arc::new({
        let (agents, made_with) = (Arc::clone(&agents), Arc::clone(&made_with));
        move |input| {
            made_with.lock().unwrap().push(input.config);
            let agent: Arc<dyn ProviderAdapterV2> =
                Arc::new(Agent(Arc::clone(&agents), input.instance_id));
            ready(Ok(agent)).boxed()
        }
    });
    let known = KnownInstances::default();
    let makers = HashMap::from([("acpRegistry".to_owned(), make)]);
    let instances = NodeInstances::new(Arc::clone(&node), known.clone(), makers);
    let registry =
        from_provider_instance_registry(Arc::new(instances.clone()), Arc::new(|_, _| None));
    Fixture {
        node,
        agents,
        made_with,
        known,
        instances,
        registry,
    }
}

impl Fixture {
    fn send(&self, revision: u64, instances: &[Value]) {
        let sent = json!({ "revision": revision, "instances": instances, "providers": [] });
        self.known.receive(sent).unwrap();
    }

    async fn open(&self, instance_id: &str) -> Result<(), ProviderAdapterV2Error> {
        let adapter = self.registry.get(instance_id).await.unwrap();
        let input = serde_json::from_value(json!({
            "threadId": "thread-1",
            "providerSessionId": "session-1",
            "modelSelection": { "instanceId": instance_id, "model": "multi-turn" },
            "runtimePolicy": {
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "cwd": "/work",
            },
        }))
        .unwrap();
        adapter.open_session(input).await.map(drop)
    }

    /// Opens a session while Node gives `answers`, the last one again and again.
    async fn open_with(&self, answers: Vec<Value>) -> Result<(), ProviderAdapterV2Error> {
        let mut requests = self.node.subscribe();
        let answering = async {
            let mut answered = 0;
            while let Some(batch) = requests.next().await {
                for request in batch.unwrap() {
                    let answer = answers[answered.min(answers.len() - 1)].clone();
                    self.node
                        .answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
                    answered += 1;
                }
            }
        };
        tokio::select! {
            opened = self.open("replay") => opened,
            () = answering => panic!("the requests ended"),
        }
    }

    fn counts(&self) -> (usize, usize) {
        let count = |of: &AtomicUsize| of.load(Ordering::SeqCst);
        (count(&self.agents.opened), count(&self.agents.closed))
    }
}

fn settled(stops: u64) -> Value {
    json!({ "changing": false, "stops": stops })
}

fn changing() -> Value {
    json!({ "changing": true, "stops": 0 })
}

#[tokio::test]
async fn starts_a_session_only_while_no_sign_in_changes() {
    let fixture = fixture();
    fixture.send(1, &[instance("replay", "acpRegistry", &json!({}))]);
    assert!(fixture.open_with(vec![settled(2)]).await.is_ok());
    assert_eq!(fixture.counts(), (1, 0));
    assert!(fixture.open_with(vec![changing()]).await.is_err());
    let refused = json!({ "changing": false, "stops": 0, "refused": "Not on this server." });
    let refused = fixture.open_with(vec![refused]).await.unwrap_err();
    assert!(format!("{refused:?}").contains("Not on this server."));
    // An answer that says nothing is no permission.
    assert!(fixture.open_with(vec![Value::Null]).await.is_err());
    assert_eq!(fixture.counts(), (1, 0));
}

#[tokio::test]
async fn closes_a_session_that_opened_across_a_change() {
    let fixture = fixture();
    fixture.send(1, &[instance("replay", "acpRegistry", &json!({}))]);
    for (closed, after) in [changing(), settled(1), Value::Null]
        .into_iter()
        .enumerate()
    {
        let opened = fixture.open_with(vec![settled(0), after]).await;
        assert!(opened.is_err());
        assert_eq!(fixture.counts(), (closed + 1, closed + 1));
    }
}

#[tokio::test]
async fn an_adapter_that_refuses_processes_itself_is_only_checked_after_the_start() {
    let fixture = fixture();
    fixture.send(1, &[instance("replay", "acpRegistry", &json!({}))]);
    let refusing = json!({ "changing": false, "refusesProcesses": true, "stops": 0 });
    assert!(
        fixture
            .open_with(vec![refusing.clone(), settled(0)])
            .await
            .is_ok()
    );
    assert_eq!(fixture.counts(), (1, 0));
    assert!(fixture.open_with(vec![settled(0), refusing]).await.is_err());
    assert_eq!(fixture.counts(), (2, 1));
}

#[tokio::test(start_paused = true)]
async fn starts_no_session_without_nodes_answer() {
    let fixture = fixture();
    fixture.send(1, &[instance("replay", "acpRegistry", &json!({}))]);
    let _silent = fixture.node.subscribe();
    let error = fixture.open("replay").await.unwrap_err();
    assert!(format!("{error:?}").contains("did not say whether"));
    assert_eq!(fixture.counts(), (0, 0));
}

#[tokio::test]
async fn follows_the_settings() {
    let fixture = fixture();
    let replay = |script: &str| instance("replay", "acpRegistry", &json!({ "script": script }));
    fixture.send(2, &[replay("new")]);
    // Overtaken on its way.
    fixture.send(1, &[replay("old")]);
    assert!(fixture.registry.get("replay").await.is_ok());
    let made_with = std::mem::take(&mut *fixture.made_with.lock().unwrap());
    assert_eq!(made_with, [json!({ "script": "new" })]);
    assert_eq!(
        fixture.instances.supported_runtime_modes("replay").unwrap(),
        [RuntimeMode::FullAccess]
    );

    fixture.send(3, &[]);
    assert!(fixture.registry.get("replay").await.is_err());
    assert!(fixture.instances.get_providers().await.is_empty());

    // The models come from what Node shows, not from the instance's own snapshot.
    let shown = json!({ "instanceId": "replay", "models": [{ "slug": "multi-turn" }] });
    let sent = json!({ "revision": 4, "instances": [replay("new")], "providers": [&shown] });
    fixture.known.receive(sent).unwrap();
    assert_eq!(fixture.instances.get_providers().await, [shown]);
}

#[tokio::test]
async fn a_provider_it_cannot_run_asks_for_a_restart() {
    let fixture = fixture();
    fixture.send(1, &[instance("codex", "codex", &Value::Null)]);
    assert_eq!(fixture.registry.list().await, ["codex"]);
    let adapter = fixture.registry.get("codex").await.unwrap();
    let error = adapter.get_capabilities().await.unwrap_err();
    assert!(
        error.to_string().contains("Restart Ortres to use it."),
        "{error}"
    );
}

/// The race after a start: the instance's own first check is done and names only the default
/// model, while Node still shows the models of the last start. The turn start asks this list
/// (`a_queued_run_starts_after_a_restart_if_the_registry_lists_its_model`).
#[tokio::test]
async fn the_models_of_a_run_are_those_node_shows_and_not_the_instances_own() {
    let fixture = fixture();
    let provider = |models: &[&str]| {
        let models = models.iter().map(|model| json!({ "slug": model }));
        let models: Vec<Value> = models.collect();
        json!({ "instanceId": "replay", "status": "ready", "models": models })
    };
    let mut replay = instance("replay", "acpRegistry", &json!({}));
    replay["snapshot"] = provider(&["default"]);
    for (revision, shown) in [
        (1, provider(&["default", "multi-turn"])),
        (2, provider(&["default"])),
    ] {
        let sent = json!({ "revision": revision, "instances": [&replay], "providers": [&shown] });
        fixture.known.receive(sent).unwrap();
        assert_eq!(fixture.instances.get_providers().await, [shown]);
    }
}

#[tokio::test]
async fn tells_when_an_instance_is_made_anew_or_removed() {
    let fixture = fixture();
    let opencode = |script: &str| instance("opencode", "opencode", &json!({ "script": script }));
    let input = |script: &str| {
        let entry: Entry = serde_json::from_value(opencode(script)).unwrap();
        entry.driver_input()
    };
    fixture.send(1, &[opencode("old")]);
    let mut replaced = Box::pin(fixture.known.replaced(input("old")));
    assert!(futures::poll!(&mut replaced).is_pending());
    // A new status is no change of the instance.
    fixture.send(2, &[opencode("old")]);
    assert!(futures::poll!(&mut replaced).is_pending());
    fixture.send(3, &[opencode("new")]);
    replaced.await;

    let removed = fixture.known.replaced(input("new"));
    fixture.send(4, &[]);
    removed.await;
}
