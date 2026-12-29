//! Antigravity for the threads ortresd runs. Node keeps the instance: its status, its model
//! catalog and who may start a process while a sign-in changes. A thread starts the agent with
//! what a sign-in starts it with, so both use one profile and one account.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use serde_json::{Map, Value, json};

use super::node_drivers::NodeDriversInput;
use crate::node_calls::NodeCalls;
use crate::provider::antigravity_adapter_v2::{
    AntigravityAdapterV2Options, AntigravityRuntimeError, make_antigravity_adapter_v2,
};
use crate::provider::drivers::antigravity_driver::code::session_runtimes;
use crate::provider::drivers::antigravity_driver::{DRIVER_KIND, RuntimeFactory, refused_by_setup};
use crate::provider_sign_in::antigravity::{LaunchPayload, Services, launch_of};

const ANTIGRAVITY: &str = "orchestrationAntigravity";
const TIMEOUT: Duration = Duration::from_secs(10);

/// `antigravitySessions` of the instance in Node (`packages/provider-core/src/server/driver.ts`).
#[derive(Clone)]
struct NodeSessions {
    node: Arc<NodeCalls>,
    instance_id: String,
}

impl NodeSessions {
    /// `None` without an answer. Nothing is logged of one: it can hold secrets.
    async fn ask(&self, op: &'static str, fields: Value) -> Option<Value> {
        let mut request = match fields {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        request.insert("op".to_owned(), json!(op));
        request.insert("instanceId".to_owned(), json!(self.instance_id));
        let answer = self.node.call(ANTIGRAVITY, Value::Object(request), TIMEOUT);
        let answer = answer.await.ok();
        if answer.is_none() {
            tracing::warn!(op, "Node did not answer for an Antigravity session.");
        }
        answer
    }

    fn tell(&self, op: &'static str, fields: Value) -> BoxFuture<'static, ()> {
        let node = self.clone();
        async move {
            node.ask(op, fields).await;
        }
        .boxed()
    }

    /// Why no process may start now, as `(operation, detail)`.
    async fn refusal(&self) -> Option<(String, String)> {
        let unknown = || {
            let detail =
                "The server did not say whether this provider's sign-in is changing. Try again.";
            Some(("startProcess".to_owned(), detail.to_owned()))
        };
        let Some(answer) = self.ask("processRefusal", Value::Null).await else {
            return unknown();
        };
        if answer.is_null() {
            return None;
        }
        match (answer["operation"].as_str(), answer["detail"].as_str()) {
            (Some(operation), Some(detail)) => Some((operation.to_owned(), detail.to_owned())),
            _ => unknown(),
        }
    }

    fn session_event(&self, event: &mut Value, cwd: String) -> BoxFuture<'static, ()> {
        match event["_tag"].as_str() {
            Some("ConfigOptionsUpdated") => {
                let options = event["configOptions"].take();
                self.tell("configOptions", json!({ "configOptions": options }))
            }
            Some("AvailableCommandsUpdated") => {
                let commands = event["availableCommands"].take();
                self.tell(
                    "availableCommands",
                    json!({ "commands": commands, "cwd": cwd }),
                )
            }
            _ => ready(()).boxed(),
        }
    }
}

/// `AcpSessionRuntimeStartResult`, as far as `AntigravityProvider.onSessionStarted` reads it.
fn started_json(started: AcpSessionRuntimeStartResult) -> Value {
    json!({
        "sessionId": started.session_id,
        "initializeResult": started.initialize_result,
        "sessionSetupResult": started.session_setup_result,
    })
}

pub async fn make_antigravity(
    input: &NodeDriversInput,
    instance_id: String,
) -> Result<Arc<dyn ProviderAdapterV2>, String> {
    let acp = &input.acp;
    let sessions = NodeSessions {
        node: Arc::clone(&input.node),
        instance_id: instance_id.clone(),
    };
    let launch = sessions.ask("launch", Value::Null).await;
    // Of a server that has no Node to run it with.
    if let Some(detail) = launch.as_ref().and_then(|it| it["refused"].as_str()) {
        return Err(detail.to_owned());
    }
    let launch = launch
        .and_then(|launch| serde_json::from_value::<LaunchPayload>(launch).ok())
        .ok_or("The server did not say how to start Antigravity. Try again.")?;
    let services = Services::host(acp.session_runtime.clone())
        .ok_or("Could not read provider installation settings.")?;
    let launch = Arc::new(launch_of(launch, services));
    let profile_directory = launch.directories.profile.clone();
    let factory = RuntimeFactory {
        launch,
        on_auth_required: {
            let sessions = sessions.clone();
            Arc::new(move || sessions.tell("authRequired", Value::Null))
        },
    };
    let continuation_requests = input.continuation_requests.clone();
    let options = AntigravityAdapterV2Options {
        instance_id,
        self_invocation: acp.self_invocation.clone(),
        make_runtime: session_runtimes(&factory),
        // Node stops the running sessions itself before a sign-in changes, and `NodeSignIn` closes
        // the one that was starting.
        with_process: {
            let sessions = sessions.clone();
            Arc::new(move |_stop, task| {
                let sessions = sessions.clone();
                async move {
                    Ok(match sessions.refusal().await {
                        Some((operation, detail)) => Err(AntigravityRuntimeError::Acp(
                            refused_by_setup(&operation, &detail),
                        )),
                        None => task.await,
                    })
                }
                .boxed()
            })
        },
        default_model: {
            let sessions = sessions.clone();
            Arc::new(move || {
                let sessions = sessions.clone();
                async move {
                    let answer = sessions.ask("defaultModel", Value::Null).await?;
                    answer["defaultChatModel"].as_str().map(str::to_owned)
                }
                .boxed()
            })
        },
        supports_native_goals: Some({
            let sessions = sessions.clone();
            Arc::new(move || {
                let sessions = sessions.clone();
                async move {
                    sessions.ask("supportsNativeGoals", Value::Null).await == Some(json!(true))
                }
                .boxed()
            })
        }),
        on_session_started: Some({
            let sessions = sessions.clone();
            Arc::new(move |started: AcpSessionRuntimeStartResult, cwd: String| {
                let started = started_json(started);
                sessions.tell("started", json!({ "started": started, "cwd": cwd }))
            })
        }),
        on_session_event: Some(Arc::new(move |mut event: Value, cwd: String| {
            sessions.session_event(&mut event, cwd)
        })),
        native_logging: Some(acp.native_logging(DRIVER_KIND)),
        continuation_requests: Some(Arc::new(move |request| {
            continuation_requests.offer(request);
            ready(()).boxed()
        })),
        profile_directory: Some(profile_directory),
        attachments_dir: acp.adapter.paths.attachments_dir.clone(),
    };
    Ok(Arc::new(
        make_antigravity_adapter_v2(options, acp.adapter.clone()).await,
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "node_antigravity_tests.rs"]
mod tests;
