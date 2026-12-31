//! What the tools of Node's `/mcp` server did, for the agent sessions that run here.
//!
//! An adapter shows a page or a tool's result from these when its agent reported the call without
//! them. The payloads hold the agent's own text: never log one.

use ortres_provider::server_mcp_provider_sessions::HtmlRenderReference;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlReference {
    attachment_id: String,
    title: String,
    height: f64,
    #[serde(default)]
    heights: Option<Vec<(f64, f64)>>,
}

impl From<HtmlReference> for HtmlRenderReference {
    fn from(reference: HtmlReference) -> Self {
        Self {
            attachment_id: reference.attachment_id,
            title: reference.title,
            height: reference.height,
            heights: reference.heights,
        }
    }
}
