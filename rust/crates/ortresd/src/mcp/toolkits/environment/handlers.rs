//! Port of `apps/server/src/mcp/toolkits/environment/handlers.ts`. Node owns the settings and
//! writes them.

use std::future::Future;
use std::sync::Arc;

use futures::FutureExt as _;
use ortres_orchestration::thread_command_executor::ThreadCommandExecutor;
use serde_json::{Map, Value, json};

use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::{ThreadAccessReads, read_caller, unavailable};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::toolkits::thread::handlers::detached;
use crate::orchestrator_host_ports::settings::NodeSettings;
use crate::project::project_service::ServerSettingsService;
use crate::server_get_config;

const MAX_INSTRUCTIONS: usize = 4000;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    let handler: ToolHandler = match tool {
        "t3_environment_read" => |call| read(call).boxed(),
        "t3_environment_preferences_update" => |call| update(call).boxed(),
        _ => return None,
    };
    Some(handler)
}

/// Whether the call is for this environment. Node forwards one for another.
fn is_here(call: &ToolCall) -> bool {
    let target = call.arguments.get("environmentId");
    target.is_none_or(|target| target.as_str() == Some(call.scope.environment_id.as_str()))
}

async fn descriptor() -> Option<Value> {
    server_get_config::parts().await?.environment().await
}

async fn read(call: ToolCall) -> ToolOutcome {
    if !call.takes_only(&["environmentId"]) || !is_here(&call) {
        return ToolOutcome::DeferredTool;
    }
    let (Some(running), Some(descriptor)) = (call.host.threads(), descriptor().await) else {
        return ToolOutcome::DeferredTool;
    };
    let settings = NodeSettings(Arc::clone(&call.host.node));
    let threads = running.runtime.threads.as_ref();
    let answer = read_environment(&call.scope, threads, &descriptor, &settings).await;
    answer.map_or_else(Into::into, ToolOutcome::Success)
}

async fn update(call: ToolCall) -> ToolOutcome {
    let Some(patch) = patch(&call.arguments).filter(|_| is_here(&call)) else {
        return ToolOutcome::DeferredTool;
    };
    let (Some(running), Some(descriptor)) = (call.host.threads(), descriptor().await) else {
        return ToolOutcome::DeferredTool;
    };
    detached(async move {
        let settings = NodeSettings(Arc::clone(&call.host.node));
        let threads = running.runtime.threads.as_ref();
        let executor = &running.runtime.stores.thread_commands;
        let write = update_preferences(&call.scope, &descriptor, &settings, patch);
        let written = write_environment(&call.scope, threads, executor, write).await;
        written.map_or_else(Into::into, ToolOutcome::Success)
    })
    .await
}

/// `writesEnvironment` around `write`, which runs under the calling thread's lock.
pub(crate) async fn write_environment<T: ThreadAccessReads + ?Sized, A>(
    scope: &McpInvocationScope,
    threads: &T,
    executor: &ThreadCommandExecutor,
    write: impl Future<Output = Result<A, OrchestratorMcpFailure>>,
) -> Result<A, OrchestratorMcpFailure> {
    let access = Access::WritesEnvironment {
        linked_callers_allowed: false,
    };
    check_here(&access, scope, threads).await?;
    let checked = async {
        // The turn may have ended, or the thread's modes changed, while this waited for the lock.
        check_here(&access, scope, threads).await?;
        write.await
    };
    match &scope.thread {
        Some(thread) => executor.with_lock(thread.thread_id.clone(), checked).await,
        None => checked.await,
    }
}

fn assert_own_environment(
    scope: &McpInvocationScope,
    descriptor: &Value,
) -> Result<(), OrchestratorMcpFailure> {
    let own = descriptor.get("environmentId").and_then(Value::as_str);
    if own == Some(scope.environment_id.as_str()) {
        return Ok(());
    }
    Err(OrchestratorMcpFailure {
        code: "capability_denied",
        message: "This credential belongs to another environment.".to_owned(),
    })
}

async fn read_environment<T: ThreadAccessReads + ?Sized>(
    scope: &McpInvocationScope,
    threads: &T,
    descriptor: &Value,
    settings: &dyn ServerSettingsService,
) -> Result<Value, OrchestratorMcpFailure> {
    read_caller(scope, threads).await?;
    assert_own_environment(scope, descriptor)?;
    let current = settings.get_settings().await.map_err(|_| unavailable())?;
    Ok(json!({
        "environmentId": descriptor.get("environmentId"),
        "label": descriptor.get("label"),
        "serverVersion": descriptor.get("serverVersion"),
        "platform": descriptor.get("platform"),
        "preferences": preferences(&current).ok_or_else(unavailable)?,
    }))
}

async fn update_preferences(
    scope: &McpInvocationScope,
    descriptor: &Value,
    settings: &dyn ServerSettingsService,
    patch: Value,
) -> Result<Value, OrchestratorMcpFailure> {
    assert_own_environment(scope, descriptor)?;
    let updated = settings.update_settings(patch).await;
    let updated = updated.map_err(|_| unavailable())?;
    preferences(&updated).ok_or_else(unavailable)
}

/// `preferences` of the encoded settings, which leave a `defaultThreadEnvMode` of `null` out.
fn preferences(settings: &Value) -> Option<Value> {
    let mut preferences = Map::new();
    let mode = settings.get("defaultThreadEnvMode");
    if let Some(mode) = mode.filter(|mode| !mode.is_null()) {
        preferences.insert("defaultThreadEnvMode".to_owned(), mode.clone());
    }
    for key in ["newWorktreesStartFromOrigin", "enableProviderUpdateChecks"] {
        preferences.insert(key.to_owned(), settings.get(key)?.clone());
    }
    let profile = settings.get("backgroundActivity")?.get("profile")?;
    preferences.insert(
        "backgroundActivity".to_owned(),
        json!({ "profile": profile }),
    );
    let style = settings.get("sourceControlWritingStyle")?;
    let instructions = style.get("customInstructions")?.as_str()?;
    let mut characters = instructions.chars();
    let shown: String = characters.by_ref().take(MAX_INSTRUCTIONS).collect();
    preferences.insert(
        "sourceControlWritingStyle".to_owned(),
        json!({
            "mode": style.get("mode")?,
            "followChangeRequestTemplates": style.get("followChangeRequestTemplates")?,
            "customInstructions": shown,
            "truncated": characters.next().is_some(),
        }),
    );
    Some(Value::Object(preferences))
}

fn is_one_of(value: &Value, known: &[&str]) -> bool {
    value.as_str().is_some_and(|value| known.contains(&value))
}

fn is_profile(value: &Value) -> bool {
    let known = ["balanced", "performance", "battery-saver"];
    value.as_object().is_some_and(|activity| {
        activity.len() == 1
            && activity
                .get("profile")
                .is_some_and(|profile| is_one_of(profile, &known))
    })
}

fn is_writing_style(value: &Value) -> bool {
    let modes = ["repo_conventions", "conventional_commits", "custom"];
    value.as_object().is_some_and(|style| {
        style.iter().all(|(key, value)| match key.as_str() {
            "mode" => is_one_of(value, &modes),
            "customInstructions" => value.is_string(),
            "followChangeRequestTemplates" => value.is_boolean(),
            _ => false,
        })
    })
}

/// The `ServerSettingsPatch` the arguments ask for. `None` for what Node would refuse or rewrite.
fn patch(arguments: &Map<String, Value>) -> Option<Value> {
    let mut patch = Map::new();
    for (key, value) in arguments {
        let is_valid = match key.as_str() {
            "environmentId" => continue,
            "defaultThreadEnvMode" => value.is_null() || is_one_of(value, &["local", "worktree"]),
            "newWorktreesStartFromOrigin" | "enableProviderUpdateChecks" => value.is_boolean(),
            "backgroundActivity" => is_profile(value),
            "sourceControlWritingStyle" => is_writing_style(value),
            _ => false,
        };
        if !is_valid {
            return None;
        }
        patch.insert(key.clone(), value.clone());
    }
    Some(Value::Object(patch))
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
mod tests;
