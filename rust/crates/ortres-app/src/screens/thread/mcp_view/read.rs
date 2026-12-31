//! What a tool call left behind that the timeline shows as a view.

use ortres_client::store::Row;
use ortres_shared::tool_output::read_tool_result;
use serde_json::Value;

/// A page the agent rendered with `html_render`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub attachment: String,
    pub title: String,
}

/// `htmlRenderFromToolItem`
pub fn page(item: &Row) -> Option<Page> {
    let data = read_tool_result(item.get("output")?).data?;
    let reference = data.get("htmlRender")?;
    let attachment = reference["attachmentId"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    let title = reference["title"].as_str().unwrap_or_default().trim();
    Some(Page {
        attachment: attachment.to_owned(),
        title: if title.is_empty() { "HTML" } else { title }.to_owned(),
    })
}

/// `claudeMcpToolNamePart`
fn name_part(name: &str) -> String {
    name.chars()
        .map(|letter| {
            let is_kept = letter.is_ascii_alphanumeric() || letter == '_' || letter == '-';
            if is_kept { letter } else { '_' }
        })
        .collect()
}

/// `claudeMcpToolName`
fn claude_name(server: &str, tool: &str) -> String {
    let mut part = name_part(server);
    if server.starts_with("claude.ai ") {
        let words: Vec<&str> = part.split('_').filter(|word| !word.is_empty()).collect();
        part = words.join("_");
    }
    format!("mcp__{part}__{}", name_part(tool))
}

/// The server whose app belongs to this tool call (`mcpAppFromToolItem`).
pub fn app_server(item: &Row) -> Option<&str> {
    if item.str("type") != Some("dynamic_tool") {
        return None;
    }
    let app: &Value = item.get("output")?.get("t3McpApp")?;
    let (server, tool) = (app["server"].as_str()?, app["tool"].as_str()?);
    let name = item.str("toolName")?;
    let is_own = name == format!("{server}.{tool}") || name == claude_name(server, tool);
    is_own.then_some(server)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    #[test]
    fn an_app_belongs_only_to_the_tool_that_made_it() {
        let item = |name: &str| {
            Row::from(json!({"type": "dynamic_tool", "toolName": name,
                "output": {"t3McpApp": {"server": "claude.ai Maps ", "tool": "find.it"}}}))
        };
        let named = item("mcp__claude_ai_Maps__find_it");
        assert_eq!(app_server(&named), Some("claude.ai Maps "));
        assert_eq!(app_server(&item("mcp__other__find_it")), None);
    }
}
