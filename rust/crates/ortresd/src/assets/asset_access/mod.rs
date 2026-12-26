#![allow(dead_code)]
//! Port of `apps/server/src/assets/AssetAccess.ts`: signed URLs for the files, images and hosted
//! media a client shows, and what such a URL still opens when it comes back.
//!
//! A URL is all its holder needs, so every check made when it is issued is made again when it is
//! opened: files and links change in between.

pub mod contracts;

mod claims;
mod issue_asset_url;
mod resolve_asset;
mod resolve_canonical_file;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::tool_output::{MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH, tool_output_images};
use ortres_shared::file_preview::WORKSPACE_BROWSER_PREVIEW_EXTENSIONS;
use ortres_shared::image_dimensions::{
    IMAGE_DIMENSIONS_HEADER_BYTES, ImageDimensions, read_image_dimensions,
};
use serde_json::Value;

pub use issue_asset_url::{IssueAssetUrlInput, ProjectCheckout};
pub use resolve_asset::{RenderIntent, ResolvedAsset, ResolvedFile};
pub use resolve_canonical_file::{AssetFileSystem, AssetFiles};

use crate::assets::asset_signer::AssetSigner;
use crate::assets::media_file::{OpenMediaFile, open_media_file, read_media_file_header};
use crate::assets::native_app_icon_resolver::NativeAppIconResolver;
use crate::assets::workspace_preview_revisions::WorkspacePreviewRevisions;
use crate::auth_server_secret_store::SecretStoreError;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::mcp_apps::mcp_app_snapshot::{MCP_APP_MAX_HTML_BYTES, base64_decode};
use crate::project::project_favicon_resolver::ProjectFaviconResolver;
use crate::workspace_paths::path_extname;

pub const ASSET_ROUTE_PREFIX: &str = "/api/assets";

const ASSET_TOKEN_TTL_MS: i64 = 60 * 60 * 1000;
const PROJECT_FAVICON_TOKEN_BUCKET_MS: i64 = 30 * 60 * 1000;
const HTML_ATTACHMENT_TOKEN_BUCKET_MS: i64 = 30 * 60 * 1000;
const HOST_DRIVE_PATH_TIMEOUT: Duration = Duration::from_secs(1);

/// Beside `WORKSPACE_BROWSER_PREVIEW_EXTENSIONS`. Keeps HTML dependency grants independent of
/// newly supported file viewers.
const PREVIEW_DEPENDENCY_EXTENSIONS: [&str; 27] = [
    ".avif", ".gif", ".ico", ".jpeg", ".jpg", ".png", ".svg", ".webp", ".m4v", ".mp4", ".ogv",
    ".webm", ".aac", ".flac", ".m4a", ".mp3", ".oga", ".ogg", ".opus", ".wav", ".css", ".js",
    ".mjs", ".otf", ".ttf", ".woff", ".woff2",
];

fn is_preview_dependency_path(file_path: &str) -> bool {
    let extension = path_extname(file_path).to_lowercase();
    !file_path.is_empty()
        && !file_path.contains('\0')
        && !file_path
            .split(['\\', '/'])
            .any(|segment| segment.starts_with('.'))
        && (WORKSPACE_BROWSER_PREVIEW_EXTENSIONS.contains(&extension.as_str())
            || PREVIEW_DEPENDENCY_EXTENSIONS.contains(&extension.as_str()))
}

/// `orchestrator.getTurnItem({ threadId, itemId })`: the encoded item, or the failure as
/// `Schema.Defect` encodes it.
pub type GetTurnItem =
    Arc<dyn Fn(String, String) -> BoxFuture<'static, Result<Option<Value>, Value>> + Send + Sync>;

/// `issueAssetUrl` and `resolveAsset`, with the services they read.
pub struct AssetAccess {
    pub attachments_dir: String,
    pub environment_themes_dir: String,
    /// What `~` stands for.
    pub home: String,
    pub files: Arc<AssetFiles>,
    pub signer: AssetSigner<SecretStoreError>,
    pub favicon_resolver: Arc<ProjectFaviconResolver>,
    pub native_app_icon_resolver: Arc<NativeAppIconResolver>,
    pub preview_revisions: Arc<WorkspacePreviewRevisions>,
    pub source_control_definitions: Arc<SourceControlDefinitionRegistry>,
    pub get_turn_item: GetTurnItem,
    /// `toHostDrivePath`, which may start `wslpath` and block on it.
    pub to_host_drive_path: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// `Clock.currentTimeMillis`.
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

struct StoredImage {
    mime_type: String,
    bytes: Vec<u8>,
}

impl AssetAccess {
    async fn read_tool_output_image(
        &self,
        thread_id: &str,
        item_id: &str,
        index: u64,
    ) -> Result<Option<StoredImage>, Value> {
        let item = (self.get_turn_item)(thread_id.to_owned(), item_id.to_owned()).await?;
        let Some(item) = item.filter(|item| item["type"] == "dynamic_tool") else {
            return Ok(None);
        };
        let image = usize::try_from(index).ok().and_then(|index| {
            tool_output_images(item.get("output").unwrap_or(&Value::Null))
                .into_iter()
                .nth(index)
        });
        Ok(image.and_then(|image| {
            let data = image
                .data
                .filter(|data| data.len() <= MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH)?;
            Some(StoredImage {
                mime_type: image.mime_type,
                bytes: base64_decode(&data),
            })
        }))
    }
}

/// `readMcpAppHtml`; `None` when the file is over the limit.
pub async fn read_mcp_app_html(file_path: &str) -> std::io::Result<Option<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    // Allow space for stored CSP tags, but bound reads if the attachment grows after minting.
    let limit = MCP_APP_MAX_HTML_BYTES + 128 * 1024;
    let mut bytes = Vec::new();
    tokio::fs::File::open(file_path)
        .await?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    Ok((bytes.len() <= limit).then_some(bytes))
}

async fn read_image_dimensions_from_open_file(
    file_path: &str,
    file: &OpenMediaFile,
) -> Option<ImageDimensions> {
    let header = read_media_file_header(file_path, file, IMAGE_DIMENSIONS_HEADER_BYTES).await;
    read_image_dimensions(&header.ok()?)
}

/// Non-blocking open prevents swapped-in FIFOs from hanging the request.
async fn read_image_dimensions_from_header(file_path: &str) -> Option<ImageDimensions> {
    let file = open_media_file(file_path, None).await.ok()??;
    read_image_dimensions_from_open_file(file_path, &file).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
