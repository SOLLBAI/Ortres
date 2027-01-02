//! Port of `apps/server/src/mcp/toolkits/theme/handlers.ts`. Node writes the themes and the
//! settings, also for `t3_theme_set` (`apps/server/src/ortresd/OrtresdThemes.ts`).

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings as _;
use ortres_shared::theme_css::THEME_GUIDE;
use ortres_shared::theme_palettes::MOBILE_THEME_IDS;
use serde_json::{Map, Value, json};

use crate::environment_theme::{
    EnvironmentTheme, EnvironmentThemeError, ReadThemes, is_environment_theme_id, read_themes,
};
use crate::mcp::mcp_invocation_context::OrchestratorMcpFailure;
use crate::mcp::thread_access::unavailable;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::toolkits::environment::handlers::write_environment;
use crate::mcp::toolkits::thread::handlers::{Arguments, detached};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::orchestrator_runtime::node_settings::NodeServerSettings;

const APPLY_THEME: &str = "environmentThemeApply";
/// Longer than Node gives the handler, so that a theme that was applied is seldom reported as failed.
const APPLY_TIMEOUT: Duration = Duration::from_secs(45);

pub fn handler(tool: &str) -> Option<ToolHandler> {
    let handler: ToolHandler = match tool {
        "t3_theme_read" => |call| read(call).boxed(),
        "t3_theme_set" => |call| set(call).boxed(),
        _ => return None,
    };
    Some(handler)
}

async fn read(call: ToolCall) -> ToolOutcome {
    let theme_id = match call.arguments.get("themeId") {
        None => None,
        Some(Value::String(id)) if is_environment_theme_id(id) => Some(id.clone()),
        Some(_) => return ToolOutcome::DeferredTool,
    };
    if !call.takes_only(&["themeId"]) {
        return ToolOutcome::DeferredTool;
    }
    let settings = NodeServerSettings(call.host.node.clone());
    let Ok(settings) = settings.get_settings().await else {
        return ToolOutcome::DeferredTool;
    };
    let Some(current) = settings.get("defaultTheme").and_then(Value::as_str) else {
        return ToolOutcome::DeferredTool;
    };
    let current = current.to_owned();
    let themes_dir = std::path::Path::new(&call.host.state_dir).join("themes");
    let themes_dir = themes_dir.to_string_lossy().into_owned();
    let themes =
        tokio::task::spawn_blocking(move || read_themes(themes_dir, current, theme_id.as_deref()))
            .await;
    match themes {
        Ok(Ok(themes)) => result(&themes).map_or(ToolOutcome::DeferredTool, ToolOutcome::Success),
        Ok(Err(refused @ EnvironmentThemeError::Refused { .. })) => OrchestratorMcpFailure {
            code: "invalid_request",
            message: refused.message(),
        }
        .into(),
        Ok(Err(_)) | Err(_) => ToolOutcome::DeferredTool,
    }
}

fn result(read: &ReadThemes) -> Option<Value> {
    let published: Vec<Value> = read.themes.iter().map(published).collect();
    let mut result = json!({
        "current": read.current,
        "builtIn": MOBILE_THEME_IDS,
        "published": published,
    });
    if let Some(theme) = &read.theme {
        result["theme"] = serde_json::to_value(&theme.file).ok()?;
    }
    result["themesDir"] = json!(read.themes_dir);
    result["guide"] = json!(*THEME_GUIDE);
    Some(result)
}

fn published(theme: &EnvironmentTheme) -> Value {
    json!({
        "id": theme.id,
        "name": theme.file.name,
        "hasCss": theme.file.css.as_ref().is_some_and(|css| !css.is_empty()),
        "hasBackground": theme.background.is_some(),
    })
}

/// The arguments as they go to Node, which alone reads the theme file. `None` for what it would
/// refuse here. [`missing_theme_id`] finds a theme without an id.
fn choice(arguments: &Map<String, Value>) -> Option<Value> {
    let declared = ["themeId", "theme", "appearance"];
    if !arguments.keys().all(|key| declared.contains(&key.as_str())) {
        return None;
    }
    let read = Arguments(arguments);
    let is_id = |value: &Value| {
        value
            .as_str()
            .filter(|id| is_environment_theme_id(id))
            .map(drop)
    };
    let is_appearance = |value: &Value| {
        let known = matches!(value.as_str()?, "light" | "dark" | "system");
        known.then_some(())
    };
    read.optional("themeId", is_id)?;
    read.optional("appearance", is_appearance)?;
    Some(Value::Object(arguments.clone()))
}

fn missing_theme_id(arguments: &Map<String, Value>) -> bool {
    arguments.get("themeId").is_none()
        && (arguments.contains_key("theme") || arguments.get("appearance").is_none())
}

async fn set(call: ToolCall) -> ToolOutcome {
    let Some(choice) = choice(&call.arguments) else {
        return ToolOutcome::DeferredTool;
    };
    if missing_theme_id(&call.arguments) {
        return invalid_request(
            "Give `themeId`, `appearance`, or both. `theme` needs a `themeId`.",
        );
    }
    let Some(running) = call.host.threads() else {
        return ToolOutcome::DeferredTool;
    };
    detached(async move {
        let has_theme = choice.get("theme").is_some();
        let threads = running.runtime.threads.as_ref();
        let executor = &running.runtime.stores.thread_commands;
        let node = Arc::clone(&call.host.node);
        let write = async move { Ok(apply(&node, choice).await) };
        match write_environment(&call.scope, threads, executor, write).await {
            Ok(outcome) => outcome,
            // Node refuses a theme file it cannot read before it checks the caller.
            Err(_) if has_theme => ToolOutcome::DeferredTool,
            Err(failure) => failure.into(),
        }
    })
    .await
}

fn invalid_request(message: &str) -> ToolOutcome {
    OrchestratorMcpFailure {
        code: "invalid_request",
        message: message.to_owned(),
    }
    .into()
}

/// `EnvironmentThemeService.apply` in Node, and what the tool says of it.
async fn apply(node: &NodeCalls, choice: Value) -> ToolOutcome {
    let theme_id = choice.get("themeId").cloned();
    let appearance = choice.get("appearance").cloned();
    let published = choice.get("theme").is_some();
    if theme_id.is_none() && (published || appearance.is_none()) {
        return invalid_request(
            "Give `themeId`, `appearance`, or both. `theme` needs a `themeId`.",
        );
    }
    let answer = match node.call(APPLY_THEME, choice, APPLY_TIMEOUT).await {
        Ok(answer) => answer,
        // It was not sent.
        Err(NodeCallError::NotConnected) => return ToolOutcome::DeferredTool,
        Err(_) => return unavailable().into(),
    };
    match answer.get("outcome").and_then(Value::as_str) {
        Some("applied") => {
            let mut result = Map::new();
            let chosen = [("themeId", theme_id), ("appearance", appearance)];
            for (key, value) in chosen {
                if let Some(value) = value {
                    result.insert(key.to_owned(), value);
                }
            }
            result.insert("published".to_owned(), Value::Bool(published));
            ToolOutcome::Success(Value::Object(result))
        }
        Some("unreadable") => ToolOutcome::DeferredTool,
        Some("refused") => {
            let message = answer.get("message").and_then(Value::as_str);
            message.map_or_else(|| unavailable().into(), invalid_request)
        }
        _ => unavailable().into(),
    }
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
mod tests;
