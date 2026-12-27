//! `issueAssetUrl`: checks what a client asked to see and signs a URL for exactly that.

use std::sync::Arc;

use ortres_fs::metadata::namespaced_path;
use ortres_paths::is_network_path;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::file_preview::{
    PROJECT_FAVICON_FALLBACK_MARKER, host_preview_mime_type_from_extension,
    is_project_favicon_path, is_workspace_preview_entry_path, is_workspace_video_preview_path,
};
use ortres_shared::image_dimensions::{ImageDimensions, read_image_dimensions};
use ortres_shared::js_text::js_trim;
use ortres_shared::media_preview::is_workspace_audio_preview_path;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::claims::{AssetClaims, AssetClaimsKind, encode_asset_claims};
use super::contracts::{
    AssetAccessError, AssetAccessErrorTag as Tag, AssetCreateUrlResult, AssetDisposition,
    AssetResource,
};
use super::resolve_canonical_file::{
    WorkspaceFileRequest, platform_error, real_path, resolve_canonical_file,
    resolve_canonical_workspace_file,
};
use super::{
    ASSET_ROUTE_PREFIX, ASSET_TOKEN_TTL_MS, AssetAccess, HTML_ATTACHMENT_TOKEN_BUCKET_MS,
    PROJECT_FAVICON_TOKEN_BUCKET_MS, read_image_dimensions_from_header,
    read_image_dimensions_from_open_file,
};
use crate::assets::attachment_upload::{
    parse_attachment_file_extension, resolve_attachment_path_by_id,
};
use crate::assets::media_file::{MediaFileOpenError, media_file_revision, open_media_file};
use crate::assets::workspace_preview_revisions::PreviewDocument;
use crate::auth_server_secret_store::SecretStoreError;
use crate::auth_utils::base64_url_encode;
use crate::known_workspaces::is_within_root;
use crate::list_entries::node_fs_error;
use crate::project::project_favicon_resolver::{FaviconCause, ProjectFaviconResolutionError};
use crate::workspace_paths::{
    self, WorkspacePathsError, expand_home_path, path_basename, path_dirname, path_extname,
    path_is_absolute, path_normalize, path_relative, path_resolve,
    resolve_relative_path_within_root,
};

const PROJECT_FAVICON_VERSION_PREFIX: &str = "v";
const HEADER_IMAGE_EXTENSIONS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// Where a cloned project's checkout stands, while the clone tracker still knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectCheckout {
    Pending,
    Cloned,
}

#[derive(Debug, Clone)]
pub struct IssueAssetUrlInput {
    pub resource: AssetResource,
    pub workspace_root: Option<String>,
    pub project_favicon_path: Option<String>,
    pub project_checkout: Option<ProjectCheckout>,
}

/// What a URL will name, before it is dated and signed.
struct IssuedAsset {
    claims: AssetClaimsKind,
    file_name: String,
    source_path: Option<String>,
    image_dimensions: Option<ImageDimensions>,
    file_revision: Option<String>,
}

impl IssuedAsset {
    fn new(claims: AssetClaimsKind, file_name: impl Into<String>) -> Self {
        Self {
            claims,
            file_name: file_name.into(),
            source_path: None,
            image_dimensions: None,
            file_revision: None,
        }
    }
}

fn workspace_paths_defect(error: &WorkspacePathsError) -> Value {
    let name = match error {
        WorkspacePathsError::NotExists(_) => "WorkspaceRootNotExistsError",
        WorkspacePathsError::CreateFailed(_) => "WorkspaceRootCreateFailedError",
        WorkspacePathsError::StatFailed(_) => "WorkspaceRootStatFailedError",
        WorkspacePathsError::NotDirectory(_) => "WorkspaceRootNotDirectoryError",
        WorkspacePathsError::OutsideRoot(_) => "WorkspacePathOutsideRootError",
    };
    let mut defect = json!({ "name": name, "message": error.message() });
    if let WorkspacePathsError::CreateFailed(workspace_paths::WorkspaceRootCreateFailedError {
        cause,
        ..
    })
    | WorkspacePathsError::StatFailed(workspace_paths::WorkspaceRootStatFailedError {
        cause,
        ..
    }) = error
    {
        defect["cause"] = json!({ "name": "PlatformError", "message": cause });
    }
    defect
}

fn favicon_defect(error: &ProjectFaviconResolutionError) -> Value {
    json!({
        "name": "ProjectFaviconResolutionError",
        "message": error.message(),
        "cause": match &error.cause {
            FaviconCause::Workspace(cause) => workspace_paths_defect(cause),
            FaviconCause::Io(message) => json!({ "name": "PlatformError", "message": message }),
        },
    })
}

fn media_file_open_defect(error: &MediaFileOpenError) -> Value {
    json!({
        "name": "MediaFileOpenError",
        "message": error.to_string(),
        "cause": node_fs_error(&error.cause, "open", &error.path),
    })
}

fn secret_store_defect(error: &SecretStoreError) -> Value {
    let mut defect = json!({ "name": error.tag(), "message": error.message() });
    if let Some(cause) = error.cause() {
        defect["cause"] = json!({ "name": "PlatformError", "message": cause });
    }
    defect
}

/// `INLINE_VIDEO_MIME_TYPE_PATTERN`.
fn is_inline_video_mime_type(mime_type: &str) -> bool {
    let lower = mime_type.to_ascii_lowercase();
    lower.strip_prefix("video/").is_some_and(|subtype| {
        !subtype.is_empty()
            && subtype
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_!#$&^.+-".contains(&byte))
    })
}

/// Uses server-assigned attachment extensions, never client MIME types.
fn inline_preview_mime_type_for_extension(extension: &str) -> Option<String> {
    match extension {
        "svg" => Some("image/svg+xml".to_owned()),
        "pdf" => Some("application/pdf".to_owned()),
        "html" | "htm" => Some("text/html".to_owned()),
        _ => host_preview_mime_type_from_extension(&format!(".{extension}")),
    }
}

fn is_header_image(path: &str) -> bool {
    HEADER_IMAGE_EXTENSIONS.contains(&path_extname(path).to_lowercase().as_str())
}

fn is_html_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm")
}

impl AssetAccess {
    async fn host_drive_path(&self, requested_path: &str) -> String {
        let (convert, path) = (
            Arc::clone(&self.to_host_drive_path),
            requested_path.to_owned(),
        );
        let converted = tokio::task::spawn_blocking(move || convert(&path));
        converted
            .await
            .unwrap_or_else(|_| requested_path.to_owned())
    }

    async fn normalize_workspace_root(
        &self,
        workspace_root: &str,
        resource: &AssetResource,
    ) -> Result<String, AssetAccessError> {
        let (paths, root) = (
            workspace_paths::make(self.home.clone()),
            workspace_root.to_owned(),
        );
        // It stats the folder, which may be on a share that does not answer.
        let normalized =
            tokio::task::spawn_blocking(move || paths.normalize_workspace_root(&root, false)).await;
        let failed =
            |cause| AssetAccessError::with_cause(Tag::WorkspaceRootNormalization, resource, cause);
        normalized
            .map_err(|error| failed(json!({ "name": "Error", "message": error.to_string() })))?
            .map_err(|error| failed(workspace_paths_defect(&error)))
    }

    async fn finalize_absolute_media_file_asset(
        &self,
        input_path: &str,
        expected_canonical_path: Option<&str>,
        workspace_root: Option<&str>,
        resource: &AssetResource,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let not_found = || AssetAccessError {
            checked_path: Some(input_path.to_owned()),
            ..AssetAccessError::new(Tag::WorkspaceAssetNotFound, resource)
        };
        let inspection =
            |cause| AssetAccessError::with_cause(Tag::WorkspaceAssetInspection, resource, cause);
        // Resolving a network path makes Windows sign in to its host with the user's NTLM
        // credentials, so only the thread's own project may be on a share. Windows reads a `\\?\`
        // path as written, `..` included, so the lookup gets the resolved path this check approved.
        let requested_path = path_resolve(&[input_path]);
        if is_network_path(input_path)
            && !workspace_root
                .is_some_and(|root| is_within_root(&requested_path, &path_resolve(&[root])))
        {
            return Err(not_found());
        }
        let canonical_file = resolve_canonical_file(&self.files, &requested_path)
            .await
            .map_err(inspection)?;
        // The workspace caller pins its containment-checked path; never follow a replacement
        // symlink to a different file during this second resolution.
        let canonical_file = canonical_file
            .filter(|file| expected_canonical_path.is_none_or(|expected| expected == file))
            .ok_or_else(not_found)?;
        let download = matches!(
            resource,
            AssetResource::MediaFile {
                disposition: Some(AssetDisposition::Attachment),
                ..
            } | AssetResource::DraftWorkspaceFile {
                disposition: Some(AssetDisposition::Attachment),
                ..
            }
        );
        if !download
            && host_preview_mime_type_from_extension(path_extname(&canonical_file)).is_none()
        {
            return Err(AssetAccessError::new(Tag::PreviewTypeValidation, resource));
        }
        let opened = open_media_file(&canonical_file, None)
            .await
            .map_err(|error| inspection(media_file_open_defect(&error)))?
            .ok_or_else(not_found)?;
        let image_dimensions = if is_header_image(&canonical_file) {
            read_image_dimensions_from_open_file(&canonical_file, &opened).await
        } else {
            None
        };
        let file_name = path_basename(&canonical_file).to_owned();
        Ok(IssuedAsset {
            image_dimensions,
            file_revision: Some(media_file_revision(&opened.info)),
            ..IssuedAsset::new(
                AssetClaimsKind::MediaFileExact {
                    file_path: canonical_file,
                    download,
                    device: opened.info.dev.to_string(),
                    inode: opened.info.ino.to_string(),
                },
                file_name,
            )
        })
    }

    async fn finalize_workspace_file_asset(
        &self,
        workspace_root: &str,
        requested_path: &str,
        resource: &AssetResource,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let relative_path = if path_is_absolute(requested_path) {
            path_relative(workspace_root, requested_path)
        } else {
            requested_path.to_owned()
        };
        let relative_path = resolve_relative_path_within_root(workspace_root, &relative_path)
            .map_err(|error| {
                AssetAccessError::with_cause(
                    Tag::WorkspacePathValidation,
                    resource,
                    workspace_paths_defect(&WorkspacePathsError::OutsideRoot(error)),
                )
            })?
            .relative_path;
        let is_draft_media = match resource {
            AssetResource::DraftWorkspaceFile { disposition, .. } => {
                *disposition == Some(AssetDisposition::Attachment)
                    || is_workspace_audio_preview_path(&relative_path)
                    || is_workspace_video_preview_path(&relative_path)
            }
            _ => false,
        };
        let not_previewable = || AssetAccessError::new(Tag::PreviewTypeValidation, resource);
        if !is_draft_media && !is_workspace_preview_entry_path(&relative_path) {
            return Err(not_previewable());
        }
        let request = WorkspaceFileRequest {
            workspace_root: workspace_root.to_owned(),
            relative_path: relative_path.clone(),
            preview_base_relative_path: None,
        };
        let canonical_file = resolve_canonical_workspace_file(&self.files, request)
            .await
            .map_err(|cause| {
                AssetAccessError::with_cause(Tag::WorkspaceAssetInspection, resource, cause)
            })?
            .ok_or_else(|| AssetAccessError::new(Tag::WorkspaceAssetNotFound, resource))?;
        if is_draft_media {
            return self
                .finalize_absolute_media_file_asset(
                    &canonical_file,
                    Some(&canonical_file),
                    Some(workspace_root),
                    resource,
                )
                .await;
        }
        // The response type follows the file a link points at, so that file must be previewable too.
        if !is_workspace_preview_entry_path(&canonical_file) {
            return Err(not_previewable());
        }
        let canonical_workspace_root = self.canonical_root(workspace_root, resource).await?;
        let image_dimensions = if is_header_image(&relative_path) {
            read_image_dimensions_from_header(&canonical_file).await
        } else {
            None
        };
        let file_name = path_basename(&relative_path).to_owned();
        if !is_html_path(&relative_path) {
            return Ok(IssuedAsset {
                image_dimensions,
                ..IssuedAsset::new(
                    AssetClaimsKind::WorkspaceFileExact {
                        workspace_root: canonical_workspace_root,
                        relative_path,
                    },
                    file_name,
                )
            });
        }
        let base_relative_path = path_dirname(&relative_path).to_owned();
        let document = PreviewDocument {
            workspace_root: canonical_workspace_root,
            entry_relative_path: relative_path,
        };
        Ok(IssuedAsset {
            image_dimensions,
            file_revision: self.preview_revisions.revision(&document).await,
            ..IssuedAsset::new(
                AssetClaimsKind::WorkspaceFile {
                    workspace_root: document.workspace_root,
                    base_relative_path,
                    entry_file_name: Some(file_name.clone()),
                },
                file_name,
            )
        })
    }

    async fn canonical_root(
        &self,
        workspace_root: &str,
        resource: &AssetResource,
    ) -> Result<String, AssetAccessError> {
        real_path(&self.files, workspace_root)
            .await
            .map_err(|cause| {
                AssetAccessError::with_cause(Tag::WorkspaceResolution, resource, cause)
            })
    }

    async fn issue_media_file(
        &self,
        path: &str,
        workspace_root: Option<&str>,
        resource: &AssetResource,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let mut requested_path = expand_home_path(&self.host_drive_path(path).await, &self.home);
        if !path_is_absolute(&requested_path) {
            let root = workspace_root
                .filter(|root| !root.is_empty())
                .ok_or_else(|| AssetAccessError::new(Tag::WorkspaceContextNotFound, resource))?;
            let root = self.normalize_workspace_root(root, resource).await?;
            requested_path = path_resolve(&[&root, &requested_path]);
        }
        self.finalize_absolute_media_file_asset(&requested_path, None, workspace_root, resource)
            .await
    }

    async fn issue_draft_workspace_file(
        &self,
        path: &str,
        draft_workspace_root: &str,
        resource: &AssetResource,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let host_path = if path.starts_with("~/") || path.starts_with("~\\") {
            expand_home_path(path, &self.home)
        } else {
            self.host_drive_path(path).await
        };
        if path_is_absolute(&host_path) {
            return self
                .finalize_absolute_media_file_asset(
                    &host_path,
                    None,
                    Some(draft_workspace_root),
                    resource,
                )
                .await;
        }
        let workspace_root = self
            .normalize_workspace_root(draft_workspace_root, resource)
            .await?;
        self.finalize_workspace_file_asset(&workspace_root, path, resource)
            .await
    }

    async fn issue_attachment(
        &self,
        resource: &AssetResource,
        attachment_id: &str,
        requested_file_name: Option<&String>,
        requested_mime_type: Option<&String>,
        inline: bool,
        mcp_app: bool,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let attachment_path =
            resolve_attachment_path_by_id(&self.attachments_dir, attachment_id)
                .ok_or_else(|| AssetAccessError::new(Tag::AttachmentNotFound, resource))?;
        let extension = parse_attachment_file_extension(attachment_id);
        let video_mime_type = requested_mime_type
            .and_then(|mime_type| mime_type.split(';').next())
            .map_or("", js_trim);
        let is_video = is_inline_video_mime_type(video_mime_type);
        let inline_preview_mime_type = extension
            .as_deref()
            .filter(|_| inline)
            .and_then(inline_preview_mime_type_for_extension);
        let image_dimensions = if extension.is_none() {
            match real_path(&self.files, &attachment_path).await {
                Ok(canonical_path) => read_image_dimensions_from_header(&canonical_path).await,
                Err(_) => None,
            }
        } else {
            None
        };
        let file_name = requested_file_name
            .cloned()
            .unwrap_or_else(|| path_basename(&attachment_path).to_owned());
        Ok(IssuedAsset {
            image_dimensions,
            ..IssuedAsset::new(
                AssetClaimsKind::Attachment {
                    attachment_id: attachment_id.to_owned(),
                    download: extension.is_some()
                        && !is_video
                        && inline_preview_mime_type.is_none(),
                    file_name: requested_file_name.cloned(),
                    mcp_app: mcp_app && inline_preview_mime_type.as_deref() == Some("text/html"),
                    mime_type: inline_preview_mime_type.or_else(|| {
                        requested_mime_type.map(|mime_type| {
                            if is_video {
                                video_mime_type.to_owned()
                            } else {
                                mime_type.clone()
                            }
                        })
                    }),
                },
                file_name,
            )
        })
    }

    async fn issue_project_favicon(
        &self,
        cwd: &str,
        input: &IssueAssetUrlInput,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let resource = &input.resource;
        let saved_path = input.project_favicon_path.as_deref();
        let workspace_root = self.normalize_workspace_root(cwd, resource).await?;
        // A lookup in a half-cloned checkout would cache a miss that outlives the clone.
        // Once it lands, a miss cached before (by enrichment) is stale too.
        if input.project_checkout == Some(ProjectCheckout::Cloned) {
            self.favicon_resolver.invalidate(&workspace_root);
        }
        let favicon_path = if input.project_checkout == Some(ProjectCheckout::Pending) {
            None
        } else {
            self.favicon_resolver
                .resolve_path(&workspace_root, saved_path)
                .await
                .map_err(|error| {
                    AssetAccessError::with_cause(
                        Tag::ProjectFaviconResolution,
                        resource,
                        favicon_defect(&error),
                    )
                })?
        };
        let is_external_override = favicon_path.as_deref().is_some_and(|favicon_path| {
            saved_path.is_some_and(|saved_path| {
                path_is_absolute(saved_path)
                    && path_normalize(favicon_path) == path_normalize(saved_path)
            })
        });
        let source_favicon_path = favicon_path
            .map(|favicon_path| {
                if is_external_override {
                    favicon_path
                } else {
                    path_relative(&workspace_root, &favicon_path)
                }
            })
            .filter(|source_path| !source_path.is_empty());
        let Some(source_favicon_path) = source_favicon_path else {
            return Ok(IssuedAsset::new(
                AssetClaimsKind::ProjectFavicon {
                    workspace_root: self.canonical_root(&workspace_root, resource).await?,
                    relative_path: None,
                },
                PROJECT_FAVICON_FALLBACK_MARKER,
            ));
        };
        let not_an_image = || AssetAccessError::new(Tag::PreviewTypeValidation, resource);
        if !is_project_favicon_path(&source_favicon_path) {
            return Err(not_an_image());
        }
        let inspection =
            |cause| AssetAccessError::with_cause(Tag::ProjectFaviconInspection, resource, cause);
        let canonical_favicon_path = if is_external_override {
            resolve_canonical_file(&self.files, &source_favicon_path).await
        } else {
            let request = WorkspaceFileRequest {
                workspace_root: workspace_root.clone(),
                relative_path: source_favicon_path.clone(),
                preview_base_relative_path: None,
            };
            resolve_canonical_workspace_file(&self.files, request).await
        }
        .map_err(inspection)?
        .ok_or_else(|| AssetAccessError::new(Tag::ProjectFaviconNotFound, resource))?;
        // A favicon link must resolve to an image file.
        if !is_project_favicon_path(&canonical_favicon_path) {
            return Err(not_an_image());
        }
        let claims = if is_external_override {
            AssetClaimsKind::ProjectFaviconExternal {
                file_path: canonical_favicon_path.clone(),
            }
        } else {
            AssetClaimsKind::ProjectFavicon {
                workspace_root: self.canonical_root(&workspace_root, resource).await?,
                relative_path: Some(source_favicon_path.clone()),
            }
        };
        let favicon_bytes = tokio::fs::read(namespaced_path(&canonical_favicon_path))
            .await
            .map_err(|error| {
                inspection(platform_error(
                    "readFile",
                    "open",
                    &canonical_favicon_path,
                    &error,
                ))
            })?;
        let digest = tokio::task::spawn_blocking(move || Sha256::digest(&favicon_bytes))
            .await
            .map_err(|error| {
                inspection(json!({ "name": "Error", "message": error.to_string() }))
            })?;
        let file_name = format!(
            "{PROJECT_FAVICON_VERSION_PREFIX}{}-{}",
            hex::encode(digest),
            path_basename(&source_favicon_path)
        );
        Ok(IssuedAsset {
            source_path: Some(source_favicon_path),
            ..IssuedAsset::new(claims, file_name)
        })
    }

    async fn issue_tool_output_image(
        &self,
        resource: &AssetResource,
        thread_id: &str,
        item_id: &str,
        index: u64,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let image = self
            .read_tool_output_image(thread_id, item_id, index)
            .await
            .map_err(|cause| {
                AssetAccessError::with_cause(Tag::WorkspaceAssetInspection, resource, cause)
            })?
            .ok_or_else(|| AssetAccessError::new(Tag::WorkspaceAssetNotFound, resource))?;
        let extension = image.mime_type.get("image/".len()..).unwrap_or_default();
        Ok(IssuedAsset {
            image_dimensions: read_image_dimensions(&image.bytes),
            ..IssuedAsset::new(
                AssetClaimsKind::ToolOutputImage {
                    thread_id: thread_id.to_owned(),
                    item_id: item_id.to_owned(),
                    index,
                },
                format!("image-{}.{extension}", index.saturating_add(1)),
            )
        })
    }

    async fn issue_claims(
        &self,
        input: &IssueAssetUrlInput,
    ) -> Result<IssuedAsset, AssetAccessError> {
        let resource = &input.resource;
        let workspace_root = input.workspace_root.as_deref();
        match resource {
            AssetResource::MediaFile { path, .. } => {
                self.issue_media_file(path, workspace_root, resource).await
            }
            AssetResource::WorkspaceFile { path, .. } => {
                let root = workspace_root
                    .filter(|root| !root.is_empty())
                    .ok_or_else(|| {
                        AssetAccessError::new(Tag::WorkspaceContextNotFound, resource)
                    })?;
                let root = self.normalize_workspace_root(root, resource).await?;
                self.finalize_workspace_file_asset(&root, path, resource)
                    .await
            }
            AssetResource::DraftWorkspaceFile { cwd, path, .. } => {
                self.issue_draft_workspace_file(path, workspace_root.unwrap_or(cwd), resource)
                    .await
            }
            AssetResource::Attachment {
                attachment_id,
                file_name,
                mime_type,
                disposition,
                render_intent,
            } => {
                self.issue_attachment(
                    resource,
                    attachment_id,
                    file_name.as_ref(),
                    mime_type.as_ref(),
                    *disposition == Some(AssetDisposition::Inline),
                    render_intent.as_deref() == Some("mcp-app"),
                )
                .await
            }
            AssetResource::ProjectFavicon { cwd, .. } => {
                self.issue_project_favicon(cwd, input).await
            }
            AssetResource::ToolOutputImage {
                thread_id,
                item_id,
                index,
            } => {
                self.issue_tool_output_image(resource, thread_id, item_id, *index)
                    .await
            }
            // Published themes go to every client, so any client may read their backgrounds.
            AssetResource::EnvironmentThemeBackground { theme_id } => Ok(IssuedAsset::new(
                AssetClaimsKind::EnvironmentThemeBackground {
                    theme_id: theme_id.clone(),
                },
                format!("{theme_id}-background"),
            )),
            AssetResource::NativeAppIcon { app } => Ok(IssuedAsset::new(
                AssetClaimsKind::NativeAppIcon { app: app.clone() },
                "native-app-icon.png",
            )),
            AssetResource::SourceControlMedia {
                cwd,
                url,
                repository,
            } => {
                let media = self
                    .source_control_definitions
                    .media_url(url)
                    .ok_or_else(AssetAccessError::source_control_media_url_validation)?
                    .media;
                Ok(IssuedAsset::new(
                    AssetClaimsKind::SourceControlMedia {
                        url: media.fetch_url,
                        cwd: cwd.clone(),
                        repository: repository.clone(),
                    },
                    media.file_name,
                ))
            }
        }
    }

    /// `issueAssetUrl`.
    pub async fn issue_asset_url(
        &self,
        input: IssueAssetUrlInput,
    ) -> Result<AssetCreateUrlResult, AssetAccessError> {
        let mut expires_at = (self.now_ms)() + ASSET_TOKEN_TTL_MS;
        let asset = self.issue_claims(&input).await?;
        match &asset.claims {
            AssetClaimsKind::ProjectFavicon { .. }
            | AssetClaimsKind::ProjectFaviconExternal { .. } => {
                let bucket = (self.now_ms)().div_euclid(PROJECT_FAVICON_TOKEN_BUCKET_MS);
                expires_at = (bucket + 2) * PROJECT_FAVICON_TOKEN_BUCKET_MS;
            }
            // Stable URLs let immutable HTML reloads hit the cache; image retries need fresh URLs.
            AssetClaimsKind::Attachment {
                mime_type: Some(mime_type),
                ..
            } if mime_type == "text/html" => {
                let rounded_up = expires_at + HTML_ATTACHMENT_TOKEN_BUCKET_MS - 1;
                expires_at = rounded_up.div_euclid(HTML_ATTACHMENT_TOKEN_BUCKET_MS)
                    * HTML_ATTACHMENT_TOKEN_BUCKET_MS;
            }
            _ => {}
        }
        let claims = AssetClaims {
            kind: asset.claims,
            expires_at,
        };
        let encoded_payload = base64_url_encode(encode_asset_claims(&claims).as_bytes());
        let signature = self.signer.sign(&encoded_payload).map_err(|error| {
            AssetAccessError::with_cause(
                Tag::SigningKeyLoad,
                &input.resource,
                secret_store_defect(&error),
            )
        })?;
        Ok(AssetCreateUrlResult {
            relative_url: format!(
                "{ASSET_ROUTE_PREFIX}/{encoded_payload}.{signature}/{}",
                encode_uri_component(&asset.file_name)
            ),
            expires_at,
            source_path: asset.source_path,
            image_dimensions: asset.image_dimensions,
            file_revision: asset.file_revision,
        })
    }
}
