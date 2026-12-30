//! What the orchestrator still asks of Node, answered from the parts of this process
//! (OrtresdOrchestrationHost.ts, OrtresdProviderInstances.ts and OrtresdThreadCleanup.ts).

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use serde::Deserialize;
use serde_json::{Value, json};

use super::js_helper::Sdk;
use super::provider_answers::{Providers, Registered, registered};
use super::session_instances::SessionInstance;
use super::thread_dispatch;
use super::thread_texts::ThreadTexts;
use crate::device::device_service::DeviceService as _;
use crate::device::device_service::live::DEVICES;
use crate::git_without_node::ReadSettings;
use crate::node_calls::AnswerHere;
use crate::node_dispatch::{self, is_ready_for_git};
use crate::orchestrator_runtime::run;
use crate::owned_tables::now_millis;
use crate::preview::manager::PreviewCloseInput;
use crate::preview::sessions_rpc;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::provider_auth_service::PromptCommandInput;
use crate::provider::session_members::AntigravitySessionRequest;
use crate::terminal_rpc::TERMINALS;
use crate::usage::usage_limit_sources::layer_reset_fallback;
use crate::usage::usage_limit_sources_host::USAGE_LIMIT_SOURCES;

type Answer = Result<Value, Vec<CauseReason>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CleanupRequest {
    resource: Resource,
    thread_id: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Resource {
    ScheduledTasks,
    Terminal,
    Preview,
    Device,
}

#[derive(Deserialize)]
struct LimitRequest {
    driver: String,
    endpoint: String,
    model: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommandRequest {
    instance_id: String,
    text: String,
    has_attachments: bool,
    sent_by_person: bool,
}

fn defect(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

/// Without the payload: it can hold what a user wrote.
fn read<'de, Request: Deserialize<'de>>(payload: &'de Value) -> Result<Request, Vec<CauseReason>> {
    Request::deserialize(payload).map_err(|_| defect("Invalid request about a thread"))
}

struct Threads {
    providers: Registered,
    texts: ThreadTexts,
}

/// For [`crate::node_calls::NodeCalls::answer_here`]. The question of
/// [`node_dispatch::ready_for_git`] is left to who owns Git.
pub fn answer_here(providers: Registered, settings: ReadSettings) -> AnswerHere {
    let threads = Arc::new(Threads {
        providers,
        texts: ThreadTexts::new(settings),
    });
    Box::new(move |tag, payload| {
        type Answering = fn(Arc<Threads>, Value) -> BoxFuture<'static, Answer>;
        let answering: Answering = match tag {
            node_dispatch::TAG
                if is_ready_for_git(payload) || !thread_dispatch::is_dispatched(payload) =>
            {
                return None;
            }
            node_dispatch::TAG => |_, payload| async move { dispatch(&payload).await }.boxed(),
            "orchestrationCleanup" => |_, payload| async move { clean_up(&payload).await }.boxed(),
            "orchestrationUsageLimitResetAt" => {
                |_, payload| async move { limit_reset_at(&payload).await }.boxed()
            }
            "orchestrationTitle" => {
                |threads, payload| async move { threads.title(&payload).await }.boxed()
            }
            "orchestrationBranchName" => {
                |threads, payload| async move { threads.branch(&payload).await }.boxed()
            }
            "orchestrationSignInChanging" => {
                |threads, payload| async move { threads.sign_in_changing(&payload).await }.boxed()
            }
            "orchestrationPromptCommand" => {
                |threads, payload| async move { threads.prompt_command(&payload).await }.boxed()
            }
            "orchestrationProviderRefresh" => {
                |threads, payload| async move { threads.refresh(&payload).await }.boxed()
            }
            "orchestrationAntigravity" => {
                |threads, payload| async move { threads.antigravity(&payload).await }.boxed()
            }
            "orchestrationCursorKey" => {
                |threads, payload| async move { threads.cursor_key(&payload).await }.boxed()
            }
            "orchestrationSdkWorker" => {
                |threads, payload| async move { threads.sdk_worker(&payload).await }.boxed()
            }
            _ => return None,
        };
        Some(answering(Arc::clone(&threads), payload.clone()))
    })
}

/// Asked before each session, whatever its driver.
async fn missing_node(instance: &SessionInstance) -> Option<String> {
    let members = &instance.instance.driver_members;
    let members = members.downcast_ref::<BuiltInDriverMembers>()?;
    let missing = members.sessions.missing_node.as_ref()?;
    missing().await
}

async fn dispatch(payload: &Value) -> Answer {
    let threads = run::running().map_err(|_| defect("No dispatcher is registered yet"))?;
    let dispatched = thread_dispatch::dispatch(&threads, payload).await;
    dispatched.map_err(|message| defect(&message))
}

/// Null once done, else what failed.
async fn clean_up(payload: &Value) -> Answer {
    let CleanupRequest {
        resource,
        thread_id,
    } = read(payload)?;
    let closed = match resource {
        // Deleted by the service that has them, which only asks here when there is none.
        Resource::ScheduledTasks => Ok(()),
        Resource::Terminal => close_terminals(&thread_id).await,
        Resource::Preview => {
            if let Some(manager) = sessions_rpc::manager() {
                let every_tab = PreviewCloseInput {
                    thread_id,
                    tab_id: None,
                };
                manager.close(every_tab).await;
            }
            Ok(())
        }
        Resource::Device => close_devices(&thread_id).await,
    };
    Ok(closed.map_or_else(Value::String, |()| Value::Null))
}

async fn close_terminals(thread_id: &str) -> Result<(), String> {
    let host = TERMINALS.host();
    let host = host.map_err(|_| "The terminals have not started.".to_owned())?;
    let closed = host.close(thread_id, None, true).await;
    closed.map_err(|error| {
        let error = error.to_wire();
        let reason = error["message"].as_str().or(error["_tag"].as_str());
        reason.unwrap_or("The terminals did not close.").to_owned()
    })
}

/// One close per session, so that a reconnecting host does not keep the claims of the others.
async fn close_devices(thread_id: &str) -> Result<(), String> {
    let Some(devices) = DEVICES.get().and_then(|devices| devices.current()) else {
        return Ok(());
    };
    let mut outcome = Ok(());
    for session in devices.sessions_for_thread(thread_id) {
        let closing = json!({
            "threadId": thread_id,
            "hostId": session["hostId"],
            "deviceId": session["deviceId"],
        });
        let closed = devices.close(closing).await;
        outcome = outcome.and(closed.map_err(|error| error.to_string()));
    }
    outcome
}

async fn limit_reset_at(payload: &Value) -> Answer {
    let LimitRequest {
        driver,
        endpoint,
        model,
    } = read(payload)?;
    let sources = match USAGE_LIMIT_SOURCES.get() {
        Some(host) => host.when_started().await,
        None => None,
    };
    let Some(sources) = sources else {
        return Ok(Value::Null);
    };
    let fallback = layer_reset_fallback(sources, Arc::new(now_millis));
    let reset_at = fallback.reset_at(&driver, &endpoint, model.as_deref());
    Ok(json!(reset_at.await))
}

impl Threads {
    async fn providers(&self) -> Result<Arc<Providers>, Vec<CauseReason>> {
        let providers = registered(self.providers.clone()).await;
        providers.ok_or_else(|| defect("The server stops"))
    }

    async fn instance(
        &self,
        payload: &Value,
    ) -> Result<(Arc<Providers>, SessionInstance), Vec<CauseReason>> {
        let providers = self.providers().await?;
        let instance = payload["instanceId"].as_str();
        let instance = instance.and_then(|id| providers.session_instance(id));
        let instance =
            instance.ok_or_else(|| defect("This provider instance is no longer available"))?;
        Ok((providers, instance))
    }

    async fn title(&self, payload: &Value) -> Answer {
        let providers = self.providers().await?;
        let written = self.texts.title(&providers, payload).await;
        written.map_err(|message| defect(&message))
    }

    async fn branch(&self, payload: &Value) -> Answer {
        let providers = self.providers().await?;
        let written = self.texts.branch(&providers, payload).await;
        written.map_err(|message| defect(&message))
    }

    async fn sign_in_changing(&self, payload: &Value) -> Answer {
        let (providers, instance) = self.instance(payload).await?;
        if let Some(refused) = missing_node(&instance).await {
            return Ok(json!({ "refused": refused }));
        }
        let change = providers.sign_in_change(&instance).await;
        Ok(json!({
            "changing": change.changing,
            "refusesProcesses": change.refuses_processes,
            "stops": change.stops,
        }))
    }

    async fn refresh(&self, payload: &Value) -> Answer {
        let (_, instance) = self.instance(payload).await?;
        Ok(json!((instance.instance.snapshot.refresh)().await))
    }

    async fn antigravity(&self, payload: &Value) -> Answer {
        let request: AntigravitySessionRequest = read(payload)?;
        let (_, instance) = self.instance(payload).await?;
        let members = instance.instance.driver_members;
        let answer = members
            .downcast_ref::<BuiltInDriverMembers>()
            .and_then(|members| members.sessions.antigravity.clone())
            .ok_or_else(|| defect("Not an Antigravity instance"))?;
        Ok(answer(request).await)
    }

    async fn cursor_key(&self, payload: &Value) -> Answer {
        let (_, instance) = self.instance(payload).await?;
        let members = instance.instance.driver_members;
        let cursor = members
            .downcast_ref::<BuiltInDriverMembers>()
            .and_then(|members| members.sessions.cursor.clone())
            .ok_or_else(|| defect("Not a Cursor instance"))?;
        Ok(match (cursor.api_key)().await {
            Ok(api_key) => json!({ "apiKey": api_key }),
            Err(failure) => json!({ "refused": failure.detail }),
        })
    }

    async fn sdk_worker(&self, payload: &Value) -> Answer {
        let sdk = payload["worker"].as_str().and_then(Sdk::named);
        let sdk = sdk.ok_or_else(|| defect("Unknown SDK worker"))?;
        let providers = self.providers().await?;
        Ok(match providers.js_helper.worker(sdk).await {
            Ok(worker) => json!(worker),
            Err(refused) => json!({ "refused": refused }),
        })
    }

    async fn prompt_command(&self, payload: &Value) -> Answer {
        let command: CommandRequest = read(payload)?;
        let command = PromptCommandInput {
            instance_id: command.instance_id,
            text: command.text,
            has_attachments: command.has_attachments,
            sent_by_person: command.sent_by_person,
        };
        let auth = self.providers().await?.auth.clone();
        Ok(match auth.try_handle_prompt_command(command).await {
            Ok(handled) => json!({ "handled": handled }),
            Err(failure) => json!({ "error": failure.detail }),
        })
    }
}

#[cfg(test)]
#[path = "thread_answers_tests.rs"]
mod tests;
