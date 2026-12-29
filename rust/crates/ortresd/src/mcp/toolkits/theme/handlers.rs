//! Port of `apps/server/src/mcp/toolkits/theme/handlers.ts`. `t3_theme_set` stays with Node, which
//! writes the themes and the settings.

use futures::FutureExt as _;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings as _;
use ortres_shared::theme_css::THEME_GUIDE;
use ortres_shared::theme_palettes::MOBILE_THEME_IDS;
use serde_json::{Value, json};

use crate::environment_theme::{
    EnvironmentTheme, EnvironmentThemeError, ReadThemes, is_environment_theme_id, read_themes,
};
use crate::mcp::mcp_invocation_context::OrchestratorMcpFailure;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::orchestrator_runtime::node_settings::NodeServerSettings;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == "t3_theme_read").then_some(|call| read(call).boxed())
}

async fn read(call: ToolCall) -> ToolOutcome {
    let theme_id = match call.arguments.get("themeId") {
        None => None,
        Some(Value::String(id)) if is_environment_theme_id(id) => Some(id.clone()),
        Some(_) => return ToolOutcome::ToNode,
    };
    if !call.takes_only(&["themeId"]) {
        return ToolOutcome::ToNode;
    }
    let settings = NodeServerSettings(call.host.node.clone());
    let Ok(settings) = settings.get_settings().await else {
        return ToolOutcome::ToNode;
    };
    let Some(current) = settings.get("defaultTheme").and_then(Value::as_str) else {
        return ToolOutcome::ToNode;
    };
    let current = current.to_owned();
    let themes_dir = std::path::Path::new(&call.host.state_dir).join("themes");
    let themes_dir = themes_dir.to_string_lossy().into_owned();
    let themes =
        tokio::task::spawn_blocking(move || read_themes(themes_dir, current, theme_id.as_deref()))
            .await;
    match themes {
        Ok(Ok(themes)) => result(&themes).map_or(ToolOutcome::ToNode, ToolOutcome::Success),
        Ok(Err(refused @ EnvironmentThemeError::Refused { .. })) => OrchestratorMcpFailure {
            code: "invalid_request",
            message: refused.message(),
        }
        .into(),
        Ok(Err(_)) | Err(_) => ToolOutcome::ToNode,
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
