//! `resolveAsset`: what a signed URL opens now. A guest holds nothing but the URL, so every refusal
//! is the same `None`; the reason goes to the log.

use ortres_fs::metadata::namespaced_path;
use ortres_shared::file_preview::{
    host_preview_mime_type_from_extension, is_project_favicon_path, is_workspace_preview_entry_path,
};
use ortres_shared::media_preview::decode_uri_component;

use super::claims::{AssetClaimsKind, decode_claims};
use super::resolve_canonical_file::{
    WorkspaceFileRequest, platform_error, resolve_canonical_file,
    resolve_canonical_workspace_file_for_request,
};
use super::{AssetAccess, is_preview_dependency_path};
use crate::assets::attachment_upload::resolve_attachment_path_by_id;
use crate::assets::icns::extract_icns_png;
use crate::assets::media_file::{FileIdentity, OpenMediaFile, open_media_file};
use crate::assets::workspace_preview_revisions::PreviewDocument;
use crate::environment_theme::find_theme_background;
use crate::workspace_paths::{path_basename, path_extname, path_join};

const PROJECT_FAVICON_ICNS_MIN_SIZE: u32 = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderIntent {
    McpApp,
    FilePreview,
}

#[derive(Default)]
pub struct ResolvedFile {
    pub path: String,
    pub download: bool,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    /// The descriptor the checks were made on; read this, not `path`, when it is there.
    pub file: Option<OpenMediaFile>,
    pub render_intent: Option<RenderIntent>,
}

pub enum ResolvedAsset {
    File(ResolvedFile),
    Bytes {
        bytes: Vec<u8>,
        mime_type: String,
    },
    SourceControlMedia {
        url: String,
        cwd: String,
        repository: Option<String>,
        expires_at: i64,
    },
}

fn file(path: String) -> ResolvedAsset {
    ResolvedAsset::File(ResolvedFile {
        path,
        ..ResolvedFile::default()
    })
}

/// Browsers cannot draw .icns; serve its embedded PNG.
async fn project_favicon_asset(file_path: String) -> Option<ResolvedAsset> {
    // Checked again here: a link can be repointed after its URL was issued.
    if !is_project_favicon_path(&file_path) {
        return None;
    }
    if !file_path.to_lowercase().ends_with(".icns") {
        return Some(file(file_path));
    }
    let bytes = tokio::fs::read(namespaced_path(&file_path))
        .await
        .map_err(|error| {
            let cause = platform_error("readFile", "open", &file_path, &error);
            tracing::error!(%file_path, %cause, "Failed to read project icon image.");
        })
        .ok()?;
    Some(ResolvedAsset::Bytes {
        bytes: extract_icns_png(&bytes, PROJECT_FAVICON_ICNS_MIN_SIZE)?,
        mime_type: "image/png".to_owned(),
    })
}

fn preview_document(
    workspace_root: &str,
    base_relative_path: &str,
    entry_file_name: String,
) -> PreviewDocument {
    let entry_relative_path = match base_relative_path {
        "." => entry_file_name,
        folder => format!("{folder}/{entry_file_name}"),
    };
    PreviewDocument {
        workspace_root: workspace_root.to_owned(),
        entry_relative_path,
    }
}

impl AssetAccess {
    /// Whether Node answers this URL: what it opens needs a service only Node runs, or a state
    /// only Node holds. Asked before `resolve_asset`, which records what a page loaded.
    pub async fn served_by_node(&self, token: &str) -> bool {
        let mut parts = token.split('.');
        let (Some(payload), Some(signature)) = (parts.next(), parts.next()) else {
            return false;
        };
        match self.signer.verify(payload, signature) {
            Ok(true) => {}
            Ok(false) => return false,
            // The key is not readable here; Node holds the one it loaded.
            Err(_) => return true,
        }
        // Signed by this key but not read here: a kind or field only Node knows.
        let Some(claims) = decode_claims(payload) else {
            return true;
        };
        if claims.expires_at <= (self.now_ms)() {
            return false;
        }
        match claims.kind {
            // Fetched with a source control driver, or drawn by the host's icon tools.
            AssetClaimsKind::SourceControlMedia { .. } | AssetClaimsKind::NativeAppIcon { .. } => {
                true
            }
            // A page Node issued: only Node records what it loads.
            AssetClaimsKind::WorkspaceFile {
                workspace_root,
                base_relative_path,
                entry_file_name: Some(entry_file_name),
            } => !self.preview_revisions.tracks(&preview_document(
                &workspace_root,
                &base_relative_path,
                entry_file_name,
            )),
            AssetClaimsKind::ToolOutputImage {
                thread_id,
                item_id,
                index,
            } => !matches!(
                self.read_tool_output_image(&thread_id, &item_id, index)
                    .await,
                Ok(Some(_))
            ),
            _ => false,
        }
    }

    async fn resolve_attachment(
        &self,
        attachment_id: String,
        resolved: ResolvedFile,
    ) -> Option<ResolvedAsset> {
        let path = resolve_attachment_path_by_id(&self.attachments_dir, &attachment_id)?;
        let is_file = match tokio::fs::metadata(&path).await {
            Ok(info) => info.is_file(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                let cause = platform_error("stat", "stat", &path, &error);
                tracing::error!(
                    %attachment_id, %path, %cause,
                    "Failed to inspect attachment asset."
                );
                false
            }
        };
        is_file.then_some(ResolvedAsset::File(ResolvedFile { path, ..resolved }))
    }

    async fn resolve_theme_background(&self, theme_id: &str) -> Option<ResolvedAsset> {
        // The themes directory may be a symlink; open_media_file refuses any path that is not
        // canonical.
        let themes_dir =
            super::resolve_canonical_file::real_path(&self.files, &self.environment_themes_dir)
                .await
                .ok()?;
        let path = find_theme_background(&themes_dir, theme_id, None)?.path;
        let opened = open_media_file(&path, None).await.unwrap_or_else(|error| {
            tracing::error!(%path, cause = %error.cause, "Failed to open theme background.");
            None
        })?;
        Some(ResolvedAsset::File(ResolvedFile {
            path,
            file: Some(opened),
            ..ResolvedFile::default()
        }))
    }

    /// `resolveCanonicalFile` for a path the URL was signed for: any other answer is a refusal.
    async fn resolve_signed_file(&self, file_path: &str, failure: &str) -> Option<String> {
        let canonical_file = resolve_canonical_file(&self.files, file_path)
            .await
            .unwrap_or_else(|cause| {
                tracing::error!(%file_path, %cause, "{failure}");
                None
            });
        canonical_file.filter(|canonical_file| canonical_file == file_path)
    }

    async fn resolve_media_file(
        &self,
        file_path: &str,
        download: bool,
        identity: FileIdentity,
    ) -> Option<ResolvedAsset> {
        let path = self
            .resolve_signed_file(file_path, "Failed to resolve canonical media path.")
            .await?;
        let mime_type = if download {
            "application/octet-stream".to_owned()
        } else {
            host_preview_mime_type_from_extension(path_extname(&path))?
        };
        let opened = open_media_file(&path, Some(identity))
            .await
            .unwrap_or_else(|error| {
                tracing::error!(
                    file_path = %path,
                    cause = %error.cause,
                    "Failed to open canonical media file."
                );
                None
            })?;
        Some(ResolvedAsset::File(ResolvedFile {
            mime_type: Some(mime_type),
            file: Some(opened),
            download,
            file_name: download.then(|| path_basename(&path).to_owned()),
            path,
            render_intent: None,
        }))
    }

    /// The opened page, or a file it asked for.
    async fn resolve_workspace_file(
        &self,
        workspace_root: String,
        base_relative_path: String,
        entry_file_name: Option<String>,
        decoded_path: String,
    ) -> Option<ResolvedAsset> {
        if !is_preview_dependency_path(&decoded_path) {
            return None;
        }
        let joined_relative_path = if base_relative_path == "." {
            decoded_path
        } else {
            path_join(&base_relative_path, &decoded_path)
        };
        if let Some(entry_file_name) = entry_file_name {
            // Before the file is resolved and read, so the recorded state is never newer than the
            // response.
            // The name `issue_asset_url` gave the page, with `/` on every host. Node joins the two with
            // the host's separator, so on Windows it does not find a page in a folder.
            let document = preview_document(&workspace_root, &base_relative_path, entry_file_name);
            self.preview_revisions
                .observe(&document, &joined_relative_path)
                .await;
        }
        let request = WorkspaceFileRequest {
            workspace_root,
            relative_path: joined_relative_path,
            preview_base_relative_path: Some(base_relative_path),
        };
        let path = resolve_canonical_workspace_file_for_request(&self.files, request).await?;
        Some(ResolvedAsset::File(ResolvedFile {
            path,
            render_intent: Some(RenderIntent::FilePreview),
            ..ResolvedFile::default()
        }))
    }

    /// `resolveAsset`. `token` and `relative_path` are the two parts of the URL after the prefix.
    pub async fn resolve_asset(&self, token: &str, relative_path: &str) -> Option<ResolvedAsset> {
        let mut parts = token.split('.');
        let encoded_payload = parts.next().filter(|part| !part.is_empty())?;
        let signature = parts.next().filter(|part| !part.is_empty())?;
        let verified = self
            .signer
            .verify(encoded_payload, signature)
            .unwrap_or_else(|cause| {
                tracing::error!(%cause, "Failed to load the asset signing key.");
                false
            });
        if !verified {
            return None;
        }
        let claims = decode_claims(encoded_payload)?;
        if claims.expires_at <= (self.now_ms)() {
            return None;
        }

        match claims.kind {
            AssetClaimsKind::Attachment {
                attachment_id,
                download,
                file_name,
                mime_type,
                mcp_app,
            } => {
                let resolved = ResolvedFile {
                    download,
                    file_name,
                    mime_type,
                    render_intent: mcp_app.then_some(RenderIntent::McpApp),
                    ..ResolvedFile::default()
                };
                self.resolve_attachment(attachment_id, resolved).await
            }
            AssetClaimsKind::ProjectFavicon {
                workspace_root,
                relative_path,
            } => {
                let request = WorkspaceFileRequest {
                    workspace_root,
                    relative_path: relative_path?,
                    preview_base_relative_path: None,
                };
                project_favicon_asset(
                    resolve_canonical_workspace_file_for_request(&self.files, request).await?,
                )
                .await
            }
            AssetClaimsKind::ProjectFaviconExternal { file_path } => {
                project_favicon_asset(
                    self.resolve_signed_file(&file_path, "Failed to resolve canonical asset path.")
                        .await?,
                )
                .await
            }
            AssetClaimsKind::SourceControlMedia {
                url,
                cwd,
                repository,
            } => Some(ResolvedAsset::SourceControlMedia {
                url,
                cwd,
                repository,
                expires_at: claims.expires_at,
            }),
            AssetClaimsKind::ToolOutputImage {
                thread_id,
                item_id,
                index,
            } => {
                let image = self
                    .read_tool_output_image(&thread_id, &item_id, index)
                    .await
                    .unwrap_or_else(|cause| {
                        tracing::error!(
                            %thread_id, %item_id, %cause,
                            "Failed to read tool output image."
                        );
                        None
                    })?;
                Some(ResolvedAsset::Bytes {
                    bytes: image.bytes,
                    mime_type: image.mime_type,
                })
            }
            AssetClaimsKind::EnvironmentThemeBackground { theme_id } => {
                self.resolve_theme_background(&theme_id).await
            }
            AssetClaimsKind::NativeAppIcon { app } => {
                self.native_app_icon_resolver.resolve(&app).await.map(file)
            }
            AssetClaimsKind::MediaFileExact {
                file_path,
                download,
                device,
                inode,
            } => {
                if decode_uri_component(relative_path)? != path_basename(&file_path) {
                    return None;
                }
                self.resolve_media_file(&file_path, download, FileIdentity { device, inode })
                    .await
            }
            AssetClaimsKind::WorkspaceFileExact {
                workspace_root,
                relative_path: signed_path,
            } => {
                if decode_uri_component(relative_path)? != path_basename(&signed_path) {
                    return None;
                }
                let request = WorkspaceFileRequest {
                    workspace_root,
                    relative_path: signed_path,
                    preview_base_relative_path: None,
                };
                // Checked again here: a link can be repointed after its URL was issued.
                resolve_canonical_workspace_file_for_request(&self.files, request)
                    .await
                    .filter(|path| is_workspace_preview_entry_path(path))
                    .map(file)
            }
            AssetClaimsKind::WorkspaceFile {
                workspace_root,
                base_relative_path,
                entry_file_name,
            } => {
                self.resolve_workspace_file(
                    workspace_root,
                    base_relative_path,
                    entry_file_name,
                    decode_uri_component(relative_path)?,
                )
                .await
            }
        }
    }
}
