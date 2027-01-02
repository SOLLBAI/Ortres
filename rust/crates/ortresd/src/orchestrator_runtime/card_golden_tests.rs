//! The answers Node's own services gave in the worlds of `rust/fixtures/golden/thread-cards`.

use std::collections::HashMap;
use std::pin::Pin;

use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Error;
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator as coordinator;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpApps, ProviderAdapterV2McpCallToolInput,
    ProviderAdapterV2McpCallToolResult, ProviderAdapterV2McpListToolsInput,
    ProviderAdapterV2McpReadResourceInput, ProviderAdapterV2McpResourceContents,
    ProviderAdapterV2McpSignIn, ProviderAdapterV2McpSignInCompleteInput,
    ProviderAdapterV2McpSignInError, ProviderAdapterV2McpSignInStartInput,
    ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpTool, ProviderMcpSignInError,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use pretty_assertions::assert_eq;
use serde::de::DeserializeOwned;
use tokio::sync::Notify;

use super::*;
use crate::mcp_apps::mcp_app_requests::tests::{Runtime, Sessions};
use crate::secrets::secret_requests::SecretStore;
use crate::server_secret_resolver::{self, SecretProviderDriver, SecretProviderSettings};
use crate::thread_management_input::{LiveProviderSession, ThreadManagement, ThreadTurnItems};

fn unread(thread_id: &str) -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: thread_id.to_owned(),
        cause: None,
    }
}

fn adapter_error(fails: &str) -> ProviderAdapterV2Error {
    let driver = "claudeAgent".to_owned();
    match fails {
        "stopped" => ProviderAdapterV2Error::SessionStopped { driver },
        _ => ProviderAdapterV2Error::Capabilities { driver },
    }
}

fn read<T: DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

fn records(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

/// The world of a case, and what its services were told.
struct World {
    world: Value,
    card: Mutex<Value>,
    seen: Mutex<Vec<Value>>,
    stored: Mutex<Vec<(String, Vec<u8>)>>,
}

impl World {
    fn is(&self, flag: &str) -> bool {
        self.world[flag] == true
    }

    fn session(&self) -> LiveProviderSession {
        if self.is("sessionFails") {
            return Err(ProviderSessionManagerV2Error::Lookup {
                provider_session_id: "provider-session".to_owned(),
                cause: None,
            });
        }
        let session = &self.world["session"];
        if session.is_null() {
            return Ok(None);
        }
        let member = |name: &str| session.get(name).cloned();
        Ok(Some(Arc::new(Runtime {
            mcp_apps: member("mcpApps").map(|apps| Arc::new(Apps(apps)) as _),
            mcp_sign_in: member("mcpSignIn").map(|sign_in| Arc::new(SignIn(sign_in)) as _),
        })))
    }
}

struct Apps(Value);

impl Apps {
    fn give<T: Send + 'static>(
        &self,
        value: T,
    ) -> BoxFuture<'static, Result<T, ProviderAdapterV2Error>> {
        let answer = match self.0["fails"].as_str() {
            Some(fails) => Err(adapter_error(fails)),
            None => Ok(value),
        };
        std::future::ready(answer).boxed()
    }
}

impl ProviderAdapterV2McpApps for Apps {
    fn list_tools(
        &self,
        _: ProviderAdapterV2McpListToolsInput,
    ) -> BoxFuture<'static, Result<Vec<ProviderAdapterV2McpTool>, ProviderAdapterV2Error>> {
        self.give(read(&self.0["tools"]))
    }

    fn call_tool(
        &self,
        _: ProviderAdapterV2McpCallToolInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2McpCallToolResult, ProviderAdapterV2Error>>
    {
        self.give(read(&self.0["result"]))
    }

    fn read_resource(
        &self,
        _: ProviderAdapterV2McpReadResourceInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2McpResourceContents, ProviderAdapterV2Error>>
    {
        self.give(ProviderAdapterV2McpResourceContents {
            contents: records(&self.0["contents"]),
        })
    }
}

struct SignIn(Value);

impl SignIn {
    fn give<T: Send + 'static>(
        &self,
        value: T,
        server: String,
    ) -> BoxFuture<'static, Result<T, ProviderAdapterV2McpSignInError>> {
        let answer = match self.0["fails"].as_str() {
            Some(fails @ ("stopped" | "failed")) => Err(adapter_error(fails).into()),
            Some(detail) => Err(ProviderAdapterV2McpSignInError::SignIn(
                ProviderMcpSignInError {
                    server,
                    detail: detail.to_owned(),
                },
            )),
            None => Ok(value),
        };
        std::future::ready(answer).boxed()
    }
}

impl ProviderAdapterV2McpSignIn for SignIn {
    fn start(
        &self,
        input: ProviderAdapterV2McpSignInStartInput,
    ) -> BoxFuture<
        'static,
        Result<ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpSignInError>,
    > {
        let authorization_url = self.0["authorizationUrl"].as_str().map(str::to_owned);
        self.give(
            ProviderAdapterV2McpSignInStartResult { authorization_url },
            input.server,
        )
    }

    fn complete(
        &self,
        input: ProviderAdapterV2McpSignInCompleteInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2McpSignInError>> {
        self.give((), input.server)
    }
}

impl ThreadTurnItems for World {
    fn get_turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        let item = self.world["item"].clone();
        let answer = if self.is("itemFails") {
            Err(unread(thread_id))
        } else {
            Ok((!item.is_null()).then_some(item))
        };
        std::future::ready(answer).boxed()
    }
}

impl ThreadManagement for World {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _: &'a [ProjectionRecordField],
        _: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        let lineage = self
            .world
            .get("threads")
            .map(|threads| threads.get(thread_id));
        let card = self.card.lock().unwrap().clone();
        let answer = if self.is("readFails") || lineage == Some(None) {
            Err(unread(thread_id))
        } else {
            Ok(ThreadRecords {
                thread: json!({
                    "projectId": self.world["projectId"],
                    "lineage": lineage.flatten(),
                }),
                provider_threads: records(&self.world["providerThreads"]),
                runs: records(&self.world["runs"]),
                turn_items: (!card.is_null()).then_some(card).into_iter().collect(),
                ..ThreadRecords::default()
            })
        };
        std::future::ready(answer).boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        if self.is("recordFails") {
            let thread_id = command["threadId"].as_str().unwrap();
            return std::future::ready(Err(unread(thread_id).into())).boxed();
        }
        self.seen.lock().unwrap().push(command.clone());
        self.card.lock().unwrap()["secretStatus"] = if self.is("closedFirst") {
            json!("cancelled")
        } else {
            command["secretStatus"].clone()
        };
        std::future::ready(Ok(OrchestratorV2DispatchResult::default())).boxed()
    }
}

impl mcp_app_requests::AppModelContext for World {
    fn set<'a>(
        &'a self,
        entry: McpAppModelContextInput<'a>,
    ) -> BoxFuture<'a, Result<(), McpAppModelContextError>> {
        self.seen.lock().unwrap().push(json!({
            "threadId": entry.thread_id,
            "itemId": entry.item_id,
            "server": entry.server,
            "tool": entry.tool,
            "text": entry.text,
        }));
        std::future::ready(Ok(())).boxed()
    }
}

impl SecretStore for World {
    fn directory(&self) -> Option<&Path> {
        None
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let stored = self.stored.lock().unwrap();
        let found = stored.iter().find(|(stored, _)| stored == name);
        Ok(found.map(|(_, value)| value.clone()))
    }

    fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        if self.is("storeFails") {
            return Err(SecretStoreError::Persist {
                resource: "secret".to_owned(),
                cause: "disk full".to_owned(),
                already_exists: false,
            });
        }
        let mut stored = self.stored.lock().unwrap();
        stored.push((name.to_owned(), value.to_owned()));
        Ok(())
    }

    fn get_or_create_random(&self, _: &str, bytes: usize) -> Result<Vec<u8>, SecretStoreError> {
        Ok(vec![7; bytes])
    }

    fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        let mut stored = self.stored.lock().unwrap();
        stored.retain(|(stored, _)| stored != name);
        Ok(())
    }
}

struct Vault(Value);

impl SecretProviderDriver for Vault {
    fn kind(&self) -> &str {
        "fake"
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        Some(config.clone())
    }

    fn is_reference(&self, reference: &str) -> bool {
        reference.starts_with("fake://")
    }

    fn read<'a>(
        &'a self,
        _: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        let value = |reference: &String| self.0[reference.as_str()].as_str().map(str::to_owned);
        std::future::ready(references.iter().map(value).collect()).boxed()
    }
}

async fn answer_in(world: &Arc<World>, payload: &Value) -> Result<Value, Failure> {
    let vault: Arc<dyn SecretProviderDriver> = Arc::new(Vault(world.world["vault"].clone()));
    let requests = secret_requests::make(SecretRequestsDependencies {
        store: world.clone(),
        thread_management: world.clone(),
        resolver: server_secret_resolver::make(vec![vault], || {
            let vault = SecretProviderSettings {
                kind: "fake".to_owned(),
                label: "Vault".to_owned(),
                config: json!({}),
            };
            HashMap::from([("vault".to_owned(), vault)])
        }),
        now: Arc::new(|| 0),
        sleep: Arc::new(|_| std::future::pending().boxed()),
    })
    .unwrap();
    let input = secret_rpc::read_answer(payload).unwrap();
    secret_rpc::answer_request(&requests, input).await
}

async fn accept_in(world: &World, payload: &Value) -> Result<Value, Failure> {
    let coordinator = coordinator::make();
    let mut tasks = tokio::task::JoinSet::new();
    if let Some(waiting) = world.world.get("waiting") {
        let instance_id = waiting["instanceId"].as_str().unwrap().to_owned();
        let shown = Arc::new(Notify::new());
        let (watched, instance, seen) = (coordinator.clone(), instance_id.clone(), shown.clone());
        tasks.spawn(async move {
            let show = move |action: Option<Value>| {
                if action.is_some() {
                    seen.notify_one();
                }
                std::future::ready(())
            };
            watched.watch_url_auth_action(&instance, show).await;
        });
        let asking = coordinator.clone();
        let action = json!({
            "elicitationId": waiting["elicitationId"],
            "url": "https://auth.example/",
            "message": "Sign in",
        });
        tasks.spawn(async move {
            asking
                .request_url_authentication(&instance_id, action)
                .await;
        });
        shown.notified().await;
    }
    let input = read_url_auth(payload).unwrap();
    Ok(json!({ "accepted": coordinator.accept_url_authentication(&input).await }))
}

async fn answer_of(world: &Arc<World>, tag: &str, payload: &Value) -> Result<Value, Failure> {
    match tag {
        ANSWER_SECRET => answer_in(world, payload).await,
        ACCEPT_URL_AUTH => accept_in(world, payload).await,
        SIGN_IN_START | SIGN_IN_COMPLETE => {
            let sign_in = McpSignIn {
                thread_management: world.clone(),
                provider_sessions: Arc::new(Sessions(world.session())),
                now: Arc::new(|| 0),
            };
            ask_sign_in(&sign_in, tag, payload).await
        }
        _ => {
            let requests = McpAppRequests {
                orchestrator: world.clone(),
                thread_management: world.clone(),
                provider_sessions: Arc::new(Sessions(world.session())),
                model_context: world.clone(),
            };
            ask_app(&requests, tag, payload).await
        }
    }
}

fn exit_of(answer: Result<Value, Failure>) -> Value {
    let cause = match answer {
        Ok(value) => return json!({ "_tag": "Success", "value": value }),
        Err(Failure::Fail(error)) => json!({ "_tag": "Fail", "error": error }),
        Err(Failure::Die(defect)) => json!({ "_tag": "Die", "defect": defect }),
    };
    json!({ "_tag": "Failure", "cause": [cause] })
}

#[tokio::test]
async fn answers_like_node_in_every_recorded_world() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/thread-cards/cases.json"
    ))
    .unwrap();
    let node = include_str!("../../../../fixtures/golden/thread-cards/node.ndjson");
    let node: Vec<Value> = node
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), node.len());
    // Node never had the pasted keys, so nothing of it is recorded for them.
    for tag in METHODS.into_iter().filter(|tag| *tag != STORE_PASTED) {
        assert!(cases.iter().any(|case| case["method"] == tag), "{tag}");
    }
    let mut ours = Vec::new();
    for case in &cases {
        let world = Arc::new(World {
            world: case["world"].clone(),
            card: Mutex::new(case["world"]["card"].clone()),
            seen: Mutex::default(),
            stored: Mutex::default(),
        });
        let tag = case["method"].as_str().unwrap();
        let exit = exit_of(answer_of(&world, tag, &case["payload"]).await);
        let stored = world.stored.lock().unwrap();
        let without_time = |(_, bytes): &(String, Vec<u8>)| {
            let mut value: Value = serde_json::from_slice(bytes).unwrap();
            assert_eq!(
                value.as_object_mut().unwrap().remove("savedAt"),
                Some(json!(0))
            );
            value
        };
        ours.push(json!({
            "name": case["name"],
            "method": tag,
            "exit": exit,
            "seen": *world.seen.lock().unwrap(),
            "stored": stored.iter().map(without_time).collect::<Vec<_>>(),
        }));
    }
    assert_eq!(ours, node);
}
