//! `AssetResource`, `AssetCreateUrlResult` and `AssetAccessError` of
//! `packages/contracts/src/assets.ts`.

use ortres_shared::image_dimensions::ImageDimensions;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::environment_theme::is_environment_theme_id;

const ASSET_PATH_MAX_LENGTH: usize = 1024;

/// The wire tag of a source control host's credentialed media. It names GitHub because GitHub had
/// it first, and servers and clients of different releases must keep understanding each other.
pub const SOURCE_CONTROL_MEDIA_ASSET: &str = "github-media";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetDisposition {
    Inline,
    Attachment,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "_tag")]
pub enum AssetResource {
    #[serde(rename = "workspace-file", rename_all = "camelCase")]
    WorkspaceFile { thread_id: String, path: String },
    #[serde(rename = "media-file", rename_all = "camelCase")]
    MediaFile {
        thread_id: String,
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        disposition: Option<AssetDisposition>,
        /// Written relative to the thread's workspace, so only that host's file is meant.
        #[serde(skip_serializing_if = "Option::is_none")]
        host_only: Option<bool>,
    },
    #[serde(rename = "draft-workspace-file")]
    DraftWorkspaceFile {
        cwd: String,
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        disposition: Option<AssetDisposition>,
    },
    #[serde(rename = "attachment", rename_all = "camelCase")]
    Attachment {
        attachment_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        /// Defaults to download; viewers may request inline after checking the type is safe.
        #[serde(skip_serializing_if = "Option::is_none")]
        disposition: Option<AssetDisposition>,
        /// Always `"mcp-app"`.
        #[serde(skip_serializing_if = "Option::is_none")]
        render_intent: Option<String>,
    },
    #[serde(rename = "tool-output-image", rename_all = "camelCase")]
    ToolOutputImage {
        thread_id: String,
        item_id: String,
        index: u64,
    },
    #[serde(rename = "project-favicon")]
    ProjectFavicon {
        cwd: String,
        /// Cache-key hint only; the project projection supplies the authoritative path.
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// `app` is an encoded `NativeAppIconReference`.
    #[serde(rename = "native-app-icon")]
    NativeAppIcon { app: Value },
    #[serde(rename = "environment-theme-background", rename_all = "camelCase")]
    EnvironmentThemeBackground { theme_id: String },
    #[serde(rename = "github-media")]
    SourceControlMedia {
        cwd: String,
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        repository: Option<String>,
    },
}

/// `TrimmedNonEmptyString.check(isMaxLength(max))`.
fn trimmed(value: &Value, max_length: usize) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty() && text.encode_utf16().count() <= max_length).then(|| text.to_owned())
}

fn literal(value: &Value, expected: &str) -> Option<String> {
    (value.as_str()? == expected).then(|| expected.to_owned())
}

fn attachment_disposition(value: &Value) -> Option<AssetDisposition> {
    literal(value, "attachment").map(|_| AssetDisposition::Attachment)
}

/// A key that may be absent: `Some(None)` then, and `None` when it holds what the schema refuses.
fn optional<T>(
    object: &Map<String, Value>,
    key: &str,
    decode: impl Fn(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => decode(value).map(Some),
    }
}

/// `ProjectFaviconPath`.
fn project_favicon_path(value: &Value) -> Option<String> {
    let path = trimmed(value, 1024)?;
    let lower = path.to_ascii_lowercase();
    [
        ".avif", ".gif", ".icns", ".ico", ".jpg", ".jpeg", ".png", ".svg", ".webp",
    ]
    .iter()
    .any(|extension| lower.ends_with(extension))
    .then_some(path)
}

/// `NativeAppIconReference`, as it is encoded.
pub(super) fn native_app_icon_reference(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    match object.get("_tag")?.as_str()? {
        "app-id" => {
            let app_id = trimmed(object.get("appId")?, 512)?;
            app_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
                .then(|| json!({ "_tag": "app-id", "appId": app_id }))
        }
        "display-name" => {
            let display_name = trimmed(object.get("displayName")?, 160)?;
            Some(json!({ "_tag": "display-name", "displayName": display_name }))
        }
        "app-path" => {
            let path = trimmed(object.get("path")?, ASSET_PATH_MAX_LENGTH)?;
            Some(json!({ "_tag": "app-path", "path": path }))
        }
        _ => None,
    }
}

impl AssetResource {
    /// Decodes the `resource` of an `AssetCreateUrlInput`; `None` when the schema refuses it.
    pub fn decode(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let id = |key: &str| trimmed(object.get(key)?, usize::MAX);
        let path = |key: &str| trimmed(object.get(key)?, ASSET_PATH_MAX_LENGTH);
        Some(match object.get("_tag")?.as_str()? {
            "workspace-file" => Self::WorkspaceFile {
                thread_id: id("threadId")?,
                path: path("path")?,
            },
            "media-file" => Self::MediaFile {
                thread_id: id("threadId")?,
                path: path("path")?,
                disposition: optional(object, "disposition", attachment_disposition)?,
                host_only: optional(object, "hostOnly", |value| {
                    value.as_bool().filter(|host_only| *host_only)
                })?,
            },
            "draft-workspace-file" => Self::DraftWorkspaceFile {
                cwd: path("cwd")?,
                path: path("path")?,
                disposition: optional(object, "disposition", attachment_disposition)?,
            },
            "attachment" => Self::Attachment {
                attachment_id: trimmed(object.get("attachmentId")?, 256)?,
                file_name: optional(object, "fileName", |value| trimmed(value, 255))?,
                mime_type: optional(object, "mimeType", |value| trimmed(value, 100))?,
                disposition: optional(object, "disposition", |value| {
                    literal(value, "inline")
                        .map(|_| AssetDisposition::Inline)
                        .or_else(|| attachment_disposition(value))
                })?,
                render_intent: optional(object, "renderIntent", |value| literal(value, "mcp-app"))?,
            },
            "tool-output-image" => Self::ToolOutputImage {
                thread_id: id("threadId")?,
                item_id: id("itemId")?,
                index: object.get("index")?.as_u64()?,
            },
            "project-favicon" => Self::ProjectFavicon {
                cwd: path("cwd")?,
                path: optional(object, "path", project_favicon_path)?,
            },
            "native-app-icon" => Self::NativeAppIcon {
                app: native_app_icon_reference(object.get("app")?)?,
            },
            "environment-theme-background" => Self::EnvironmentThemeBackground {
                theme_id: object
                    .get("themeId")?
                    .as_str()
                    .filter(|id| is_environment_theme_id(id))?
                    .to_owned(),
            },
            SOURCE_CONTROL_MEDIA_ASSET => Self::SourceControlMedia {
                cwd: path("cwd")?,
                url: trimmed(object.get("url")?, 2048)?,
                repository: optional(object, "repository", |value| trimmed(value, 512))?,
            },
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetCreateUrlResult {
    pub relative_url: String,
    pub expires_at: i64,
    pub source_path: Option<String>,
    pub image_dimensions: Option<ImageDimensions>,
    /// Changes only when the file's contents or identity change, unlike `relative_url`, which is
    /// re-signed on every mint.
    pub file_revision: Option<String>,
}

impl AssetCreateUrlResult {
    pub fn to_value(&self) -> Value {
        let mut result = json!({
            "relativeUrl": self.relative_url,
            "expiresAt": self.expires_at,
        });
        if let Some(source_path) = &self.source_path {
            result["sourcePath"] = json!(source_path);
        }
        if let Some(ImageDimensions { width, height }) = self.image_dimensions {
            result["imageDimensions"] = json!({ "width": width, "height": height });
        }
        if let Some(file_revision) = &self.file_revision {
            result["fileRevision"] = json!(file_revision);
        }
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetAccessErrorTag {
    WorkspaceContextNotFound,
    WorkspaceContextResolution,
    WorkspaceRootNormalization,
    WorkspacePathValidation,
    PreviewTypeValidation,
    WorkspaceAssetInspection,
    WorkspaceAssetNotFound,
    WorkspaceResolution,
    AttachmentNotFound,
    ProjectFaviconResolution,
    ProjectFaviconInspection,
    ProjectFaviconNotFound,
    SourceControlMediaUrlValidation,
    SigningKeyLoad,
}

impl AssetAccessErrorTag {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceContextNotFound => "AssetWorkspaceContextNotFoundError",
            Self::WorkspaceContextResolution => "AssetWorkspaceContextResolutionError",
            Self::WorkspaceRootNormalization => "AssetWorkspaceRootNormalizationError",
            Self::WorkspacePathValidation => "AssetWorkspacePathValidationError",
            Self::PreviewTypeValidation => "AssetPreviewTypeValidationError",
            Self::WorkspaceAssetInspection => "AssetWorkspaceAssetInspectionError",
            Self::WorkspaceAssetNotFound => "AssetWorkspaceAssetNotFoundError",
            Self::WorkspaceResolution => "AssetWorkspaceResolutionError",
            Self::AttachmentNotFound => "AssetAttachmentNotFoundError",
            Self::ProjectFaviconResolution => "AssetProjectFaviconResolutionError",
            Self::ProjectFaviconInspection => "AssetProjectFaviconInspectionError",
            Self::ProjectFaviconNotFound => "AssetProjectFaviconNotFoundError",
            // The tag predates the rename and stays: clients on either side of an update decode it.
            Self::SourceControlMediaUrlValidation => "AssetGitHubMediaUrlValidationError",
            Self::SigningKeyLoad => "AssetSigningKeyLoadError",
        }
    }
}

/// Any member of `AssetAccessError`. `cause` is already in its `Schema.Defect` encoding.
#[derive(Debug, Clone, PartialEq)]
pub struct AssetAccessError {
    pub tag: AssetAccessErrorTag,
    pub resource: Option<Box<AssetResource>>,
    pub cause: Option<Box<Value>>,
    /// Absolute path after home/workspace resolution; absent on older servers.
    pub checked_path: Option<String>,
}

impl AssetAccessError {
    pub fn new(tag: AssetAccessErrorTag, resource: &AssetResource) -> Self {
        Self {
            tag,
            resource: Some(Box::new(resource.clone())),
            cause: None,
            checked_path: None,
        }
    }

    pub fn with_cause(tag: AssetAccessErrorTag, resource: &AssetResource, cause: Value) -> Self {
        Self {
            cause: Some(Box::new(cause)),
            ..Self::new(tag, resource)
        }
    }

    /// Leaves the resource out: its URL may carry a token.
    pub(super) fn source_control_media_url_validation() -> Self {
        Self {
            tag: AssetAccessErrorTag::SourceControlMediaUrlValidation,
            resource: None,
            cause: None,
            checked_path: None,
        }
    }

    pub fn message(&self) -> &'static str {
        use AssetAccessErrorTag as Tag;
        let resource = self.resource.as_deref();
        let is_media_file = matches!(resource, Some(AssetResource::MediaFile { .. }));
        match self.tag {
            Tag::WorkspaceContextNotFound => "Workspace context was not found.",
            Tag::WorkspaceContextResolution => "Failed to resolve workspace context.",
            Tag::WorkspaceRootNormalization => "Failed to normalize the workspace root.",
            Tag::WorkspacePathValidation => {
                "Workspace file path must be relative to the project root."
            }
            Tag::PreviewTypeValidation => match resource {
                Some(
                    AssetResource::MediaFile { .. } | AssetResource::DraftWorkspaceFile { .. },
                ) => "Only images, videos, audio, HTML, and PDF files can be previewed.",
                _ => "Only browser documents and images can be previewed.",
            },
            Tag::WorkspaceAssetInspection if is_media_file => "Failed to inspect the media file.",
            Tag::WorkspaceAssetInspection => "Failed to inspect the workspace asset.",
            Tag::WorkspaceAssetNotFound if is_media_file => "Media file was not found.",
            Tag::WorkspaceAssetNotFound => match resource {
                Some(AssetResource::ToolOutputImage { .. }) => "Tool output image was not found.",
                _ => "Workspace asset was not found.",
            },
            Tag::WorkspaceResolution => "Failed to resolve workspace.",
            Tag::AttachmentNotFound => "Attachment was not found.",
            Tag::ProjectFaviconResolution => "Failed to resolve project favicon.",
            Tag::ProjectFaviconInspection => "Failed to inspect the project favicon.",
            Tag::ProjectFaviconNotFound => "Project favicon was not found.",
            Tag::SourceControlMediaUrlValidation => {
                "Only media a source control host keeps behind a credential can be fetched with one."
            }
            Tag::SigningKeyLoad => "Failed to load the asset signing key.",
        }
    }

    pub fn to_value(&self) -> Value {
        let mut error = json!({ "_tag": self.tag.as_str() });
        if let Some(resource) = &self.resource {
            error["resource"] = json!(resource);
        }
        if let Some(cause) = &self.cause {
            error["cause"] = (**cause).clone();
        }
        if let Some(checked_path) = &self.checked_path {
            error["checkedPath"] = json!(checked_path);
        }
        error
    }
}

impl std::fmt::Display for AssetAccessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for AssetAccessError {}
