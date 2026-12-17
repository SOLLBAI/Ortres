use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolActivitySurface {
    Browser,
    Computer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum ToolActivityNativeAppReference {
    #[serde(rename = "app-id", rename_all = "camelCase")]
    AppId { app_id: String },
    #[serde(rename = "display-name", rename_all = "camelCase")]
    DisplayName { display_name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum ToolActivityIcon {
    #[serde(rename = "website", rename_all = "camelCase")]
    Website {
        page_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        favicon_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        favicon_url_dark: Option<String>,
    },
    #[serde(rename = "native-app")]
    NativeApp { app: ToolActivityNativeAppReference },
    #[serde(rename = "themed-logo", rename_all = "camelCase")]
    ThemedLogo {
        logo_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        logo_url_dark: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolActivitySourceKind {
    Browser,
    Computer,
    Integration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolActivitySource {
    pub key: String,
    pub name: String,
    pub kind: ToolActivitySourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<ToolActivityIcon>,
}

/// `McpToolPresentation` (both the Codex one and the return type of the generic one).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolPresentation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_surface: Option<ToolActivitySurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_icon: Option<ToolActivityIcon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_source: Option<ToolActivitySource>,
}
