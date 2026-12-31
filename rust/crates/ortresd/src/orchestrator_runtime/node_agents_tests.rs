use crate::node_calls::test_link::FakeLink as _;
use std::path::Path;

use futures::StreamExt as _;
use ortres_protocol::message::Exit;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::server_mcp_provider_sessions::make as make_mcp_sessions;
use pretty_assertions::assert_eq;

use super::*;
use crate::acp_registry_host::tests::{soon, test_process_host, write_agent};

struct Fixture {
    node: Arc<NodeCalls>,
    agents: Arc<ThreadAgents>,
    folder: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_string_lossy().into_owned();
    let host = json!({
        "paths": {
            "cwd": path(""),
            "baseDir": path(""),
            "stateDir": path("state"),
            "providerStatusCacheDir": path("cache"),
            "attachmentsDir": path("attachments"),
        },
        "selfInvocation": { "command": "/opt/ortres" },
        "legacySubagentThreadIds": [],
        "nativeEvents": true,
    });
    let node = Arc::<NodeCalls>::default();
    let agents = ThreadAgents::new(ThreadAgentsInput {
        node: Arc::clone(&node),
        host: serde_json::from_value(host).unwrap(),
        mcp_sessions: make_mcp_sessions(),
        continuation_requests: server_provider_continuation_requests::layer(),
        process: test_process_host(),
        session_runtimes: None,
    });
    Fixture {
        node,
        agents,
        folder,
    }
}

fn instance(config: Value) -> ProviderDriverCreateInput<Value> {
    ProviderDriverCreateInput {
        instance_id: "instance".to_owned(),
        display_name: None,
        accent_color: None,
        environment: vec![json!({ "name": "FROM_NODE", "value": "yes", "sensitive": false })],
        enabled: true,
        config,
        inference_server_id: None,
    }
}

impl Fixture {
    async fn adapter(&self) -> Arc<dyn ProviderAdapterV2> {
        let config = json!({ "source": "local", "commandPath": "/opt/ortres-test/agent" });
        let made = (self.agents.make_adapter())(instance(config)).await;
        made.unwrap_or_else(|error| panic!("{error}"))
    }

    fn open_input(&self) -> ProviderAdapterV2OpenSessionInput {
        serde_json::from_value(json!({
            "threadId": "thread",
            "providerSessionId": "session",
            "modelSelection": { "instanceId": "instance", "model": "default" },
            "runtimePolicy": {
                "runtimeMode": "approval-required",
                "interactionMode": "default",
                "cwd": self.folder.path(),
            },
        }))
        .unwrap()
    }

    /// Answers Node's requests: `resolved` for a lookup, and everything told goes to the result
    /// until an event of the kind `until` came. It listens from the call on, not from the first
    /// poll: a request sent before that finds no Node.
    fn node_until<'a>(
        &'a self,
        resolved: Value,
        until: &'a str,
    ) -> impl Future<Output = Vec<Value>> + 'a {
        let mut requests = self.node.subscribe();
        async move {
            let mut told = Vec::new();
            loop {
                for request in requests.next().await.unwrap().unwrap() {
                    let id = request["id"].as_u64().unwrap();
                    if request["tag"] == json!(RESOLVE) {
                        let asked = &request["payload"];
                        assert_eq!(asked["settings"]["commandPath"], "/opt/ortres-test/agent");
                        assert_eq!(asked["environment"]["FROM_NODE"], "yes");
                        self.node.answer(id, Exit::Success(resolved.clone()));
                        if until == RESOLVE {
                            return told;
                        }
                    } else {
                        assert_eq!(request["tag"], json!(EVENTS));
                        let events = request["payload"]["events"].as_array().unwrap().clone();
                        self.node.answer(id, Exit::Success(Value::Null));
                        let done = events.iter().any(|event| event["_tag"] == until);
                        told.extend(events);
                        if done {
                            return told;
                        }
                    }
                }
            }
        }
    }
}

fn agent(folder: &Path) -> Value {
    json!({ "agent": { "distribution": "local", "spawn": write_agent(folder) } })
}

#[tokio::test]
async fn opens_the_agent_that_node_found_and_logs_its_messages_there() {
    let fixture = fixture();
    let resolved = agent(fixture.folder.path());
    let adapter = fixture.adapter().await;
    let opening = adapter.open_session(fixture.open_input());
    let (opened, told) =
        soon(async { tokio::join!(opening, fixture.node_until(resolved, "NativeEvent")) }).await;
    let session = opened.unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(session.provider_session_id(), "session");
    let logged = told.iter().find(|event| event["_tag"] == "NativeEvent");
    assert_eq!(logged.unwrap()["threadId"], "thread");
    if let Some(closing) = session.close() {
        soon(closing).await;
    }
}

#[tokio::test]
async fn tells_why_node_has_no_agent() {
    let fixture = fixture();
    let refused = json!({ "error": { "reason": "agent_not_found", "detail": "No such agent." } });
    let adapter = fixture.adapter().await;
    let opening = adapter.open_session(fixture.open_input());
    let (opened, _) =
        soon(async { tokio::join!(opening, fixture.node_until(refused, RESOLVE)) }).await;
    let Err(ProviderAdapterV2Error::OpenSession { cause, .. }) = opened else {
        panic!("the session must not open");
    };
    let cause = serde_json::to_string(&cause).unwrap();
    assert!(cause.contains("No such agent."), "{cause}");
}

#[tokio::test]
async fn keeps_settings_it_cannot_read_out_of_the_error() {
    let fixture = fixture();
    let config = json!({ "source": 7, "commandPath": "a-secret-path" });
    let made = (fixture.agents.make_adapter())(instance(config)).await;
    let error = made.err().unwrap();
    assert_eq!(error, "The settings of this provider cannot be read.");
}

#[tokio::test]
async fn the_native_log_of_another_provider_goes_to_node() {
    let fixture = fixture();
    let log = fixture.agents.native_event_logger().unwrap();
    log.write(json!({ "provider": "codex" }), Some("thread".to_owned()))
        .await;
    let told = soon(fixture.node_until(Value::Null, "NativeEvent")).await;
    let event =
        json!({ "_tag": "NativeEvent", "event": { "provider": "codex" }, "threadId": "thread" });
    assert_eq!(told, [event]);
}
