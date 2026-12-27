//! What a signed asset URL carries: `AssetClaimsSchema`. Node and Rust read each other's URLs, so
//! the keys keep the schema's names and order.

use serde_json::{Map, Value, json};

use super::contracts::{SOURCE_CONTROL_MEDIA_ASSET, native_app_icon_reference};
use crate::auth_utils::base64_url_decode_utf8;
use crate::environment_theme::is_environment_theme_id;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct AssetClaims {
    pub kind: AssetClaimsKind,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum AssetClaimsKind {
    WorkspaceFile {
        workspace_root: String,
        base_relative_path: String,
        /// The opened page, which the files it requests are tracked under; absent on older URLs.
        entry_file_name: Option<String>,
    },
    WorkspaceFileExact {
        workspace_root: String,
        relative_path: String,
    },
    MediaFileExact {
        file_path: String,
        download: bool,
        device: String,
        inode: String,
    },
    Attachment {
        attachment_id: String,
        download: bool,
        file_name: Option<String>,
        mime_type: Option<String>,
        /// `renderIntent: "mcp-app"`.
        mcp_app: bool,
    },
    ProjectFavicon {
        workspace_root: String,
        relative_path: Option<String>,
    },
    ProjectFaviconExternal {
        file_path: String,
    },
    NativeAppIcon {
        app: Value,
    },
    EnvironmentThemeBackground {
        theme_id: String,
    },
    ToolOutputImage {
        thread_id: String,
        item_id: String,
        index: u64,
    },
    SourceControlMedia {
        /// A host's `fetchUrl`, narrowed at mint time; the signature is what keeps it there.
        url: String,
        cwd: String,
        repository: Option<String>,
    },
}

/// `encodeAssetClaims`.
pub(super) fn encode_asset_claims(claims: &AssetClaims) -> String {
    let mut encoded = Map::new();
    let mut put = |key: &str, value: Value| {
        encoded.insert(key.to_owned(), value);
    };
    put("version", json!(1));
    match &claims.kind {
        AssetClaimsKind::WorkspaceFile {
            workspace_root,
            base_relative_path,
            entry_file_name,
        } => {
            put("kind", json!("workspace-file"));
            put("workspaceRoot", json!(workspace_root));
            put("baseRelativePath", json!(base_relative_path));
            if let Some(entry_file_name) = entry_file_name {
                put("entryFileName", json!(entry_file_name));
            }
        }
        AssetClaimsKind::WorkspaceFileExact {
            workspace_root,
            relative_path,
        } => {
            put("kind", json!("workspace-file-exact"));
            put("workspaceRoot", json!(workspace_root));
            put("relativePath", json!(relative_path));
        }
        AssetClaimsKind::MediaFileExact {
            file_path,
            download,
            device,
            inode,
        } => {
            put("kind", json!("media-file-exact"));
            put("filePath", json!(file_path));
            if *download {
                put("download", json!(true));
            }
            put("device", json!(device));
            put("inode", json!(inode));
        }
        AssetClaimsKind::Attachment {
            attachment_id,
            download,
            file_name,
            mime_type,
            mcp_app,
        } => {
            put("kind", json!("attachment"));
            put("attachmentId", json!(attachment_id));
            if *download {
                put("download", json!(true));
            }
            if let Some(file_name) = file_name {
                put("fileName", json!(file_name));
            }
            if let Some(mime_type) = mime_type {
                put("mimeType", json!(mime_type));
            }
            if *mcp_app {
                put("renderIntent", json!("mcp-app"));
            }
        }
        AssetClaimsKind::ProjectFavicon {
            workspace_root,
            relative_path,
        } => {
            put("kind", json!("project-favicon"));
            put("workspaceRoot", json!(workspace_root));
            put("relativePath", json!(relative_path));
        }
        AssetClaimsKind::ProjectFaviconExternal { file_path } => {
            put("kind", json!("project-favicon-external"));
            put("filePath", json!(file_path));
        }
        AssetClaimsKind::NativeAppIcon { app } => {
            put("kind", json!("native-app-icon"));
            put("app", app.clone());
        }
        AssetClaimsKind::EnvironmentThemeBackground { theme_id } => {
            put("kind", json!("environment-theme-background"));
            put("themeId", json!(theme_id));
        }
        AssetClaimsKind::ToolOutputImage {
            thread_id,
            item_id,
            index,
        } => {
            put("kind", json!("tool-output-image"));
            put("threadId", json!(thread_id));
            put("itemId", json!(item_id));
            put("index", json!(index));
        }
        AssetClaimsKind::SourceControlMedia {
            url,
            cwd,
            repository,
        } => {
            put("kind", json!(SOURCE_CONTROL_MEDIA_ASSET));
            put("url", json!(url));
            put("cwd", json!(cwd));
            if let Some(repository) = repository {
                put("repository", json!(repository));
            }
        }
    }
    put("expiresAt", json!(claims.expires_at));
    Value::Object(encoded).to_string()
}

/// `decodeClaims`: `None` for anything the schema refuses, a `null` in an optional key included.
pub(super) fn decode_claims(encoded_payload: &str) -> Option<AssetClaims> {
    let payload: Value = serde_json::from_str(&base64_url_decode_utf8(encoded_payload)?).ok()?;
    let object = payload.as_object()?;
    let text = |key: &str| object.get(key)?.as_str().map(str::to_owned);
    let optional_text = |key: &str| match object.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(|text| Some(text.to_owned())),
    };
    let flag = |key: &str| object.get(key).map_or(Some(false), Value::as_bool);
    if object.get("version")?.as_f64()? != 1.0 {
        return None;
    }
    let kind = match object.get("kind")?.as_str()? {
        "workspace-file" => AssetClaimsKind::WorkspaceFile {
            workspace_root: text("workspaceRoot")?,
            base_relative_path: text("baseRelativePath")?,
            entry_file_name: optional_text("entryFileName")?,
        },
        "workspace-file-exact" => AssetClaimsKind::WorkspaceFileExact {
            workspace_root: text("workspaceRoot")?,
            relative_path: text("relativePath")?,
        },
        "media-file-exact" => AssetClaimsKind::MediaFileExact {
            file_path: text("filePath")?,
            download: flag("download")?,
            device: text("device")?,
            inode: text("inode")?,
        },
        "attachment" => AssetClaimsKind::Attachment {
            attachment_id: text("attachmentId")?,
            download: flag("download")?,
            file_name: optional_text("fileName")?,
            mime_type: optional_text("mimeType")?,
            mcp_app: match optional_text("renderIntent")?.as_deref() {
                None => false,
                Some("mcp-app") => true,
                Some(_) => return None,
            },
        },
        "project-favicon" => AssetClaimsKind::ProjectFavicon {
            workspace_root: text("workspaceRoot")?,
            relative_path: match object.get("relativePath")? {
                Value::Null => None,
                value => Some(value.as_str()?.to_owned()),
            },
        },
        "project-favicon-external" => AssetClaimsKind::ProjectFaviconExternal {
            file_path: text("filePath")?,
        },
        "native-app-icon" => AssetClaimsKind::NativeAppIcon {
            app: native_app_icon_reference(object.get("app")?)?,
        },
        "environment-theme-background" => AssetClaimsKind::EnvironmentThemeBackground {
            theme_id: text("themeId").filter(|id| is_environment_theme_id(id))?,
        },
        "tool-output-image" => AssetClaimsKind::ToolOutputImage {
            thread_id: text("threadId")?,
            item_id: text("itemId")?,
            index: object.get("index")?.as_u64()?,
        },
        SOURCE_CONTROL_MEDIA_ASSET => AssetClaimsKind::SourceControlMedia {
            url: text("url")?,
            cwd: text("cwd")?,
            repository: optional_text("repository")?,
        },
        _ => return None,
    };
    Some(AssetClaims {
        kind,
        expires_at: object.get("expiresAt")?.as_i64()?,
    })
}
