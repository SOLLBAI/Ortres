//! Attachments, project icons, theme backgrounds, tool images, and media that a host keeps behind
//! a credential.

use pretty_assertions::assert_eq;

use super::*;
use crate::auth_utils::{base64_url_decode_utf8, base64_url_encode};

const HTML_LIMIT: usize = MCP_APP_MAX_HTML_BYTES + 128 * 1024;

#[tokio::test]
async fn read_mcp_app_html_accepts_snapshots_at_the_stored_html_byte_limit() {
    let folder = Folder::new();
    let file = folder.write("app.html", vec![120; HTML_LIMIT]);
    let bytes = read_mcp_app_html(&file).await.unwrap().unwrap();
    assert_eq!(bytes.len(), HTML_LIMIT);
    assert!(bytes.iter().all(|byte| *byte == 120));
}

#[tokio::test]
async fn read_mcp_app_html_rejects_snapshots_one_byte_past_the_limit_and_much_larger_files() {
    let folder = Folder::new();
    for size in [HTML_LIMIT + 1, HTML_LIMIT * 2] {
        let file = folder.write("app.html", vec![120; size]);
        assert_eq!(read_mcp_app_html(&file).await.unwrap(), None);
    }
}

#[tokio::test]
async fn read_mcp_app_html_preserves_utf_8_bytes_across_stream_chunks_and_accepts_empty_snapshots()
{
    let folder = Folder::new();
    for html in [
        String::new(),
        format!("<body>{}</body>", "☃".repeat(100_000)),
    ] {
        let file = folder.write("app.html", &html);
        let bytes = read_mcp_app_html(&file).await.unwrap().unwrap();
        assert!(bytes == html.as_bytes());
    }
}

#[tokio::test]
async fn read_mcp_app_html_preserves_filesystem_failures_instead_of_reporting_oversized_html() {
    let folder = Folder::new();
    let error = read_mcp_app_html(&folder.text("missing.html"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn serves_an_image_a_tool_returned_inline_from_the_stored_item() {
    let fixture = fixture();
    let request = |item_id: &str, index: u64| {
        input(resource(json!({
            "_tag": "tool-output-image", "threadId": "thread-1", "itemId": item_id, "index": index,
        })))
    };
    let issued = fixture.issue(request("tool-screenshot", 0)).await;
    assert_eq!(issued.image_dimensions, SCREENSHOT_DIMENSIONS);
    let Some(ResolvedAsset::Bytes { bytes, mime_type }) = fixture.open(&issued.relative_url).await
    else {
        panic!("expected image bytes");
    };
    assert_eq!(mime_type, "image/png");
    assert_eq!(bytes, screenshot_png());
    for (item_id, index) in [
        ("tool-screenshot", 1),
        ("tool-screenshot-oversized", 0),
        ("tool-gone", 0),
    ] {
        assert_eq!(
            fixture.refuse_tag(request(item_id, index)).await,
            "AssetWorkspaceAssetNotFoundError"
        );
    }
    let failure = fixture.refuse(request("tool-failing", 0)).await.to_value();
    assert_eq!(failure["_tag"], "AssetWorkspaceAssetInspectionError");
    assert_eq!(failure["cause"]["message"], "store closed");
}

#[tokio::test]
async fn serves_the_background_image_published_beside_an_environment_theme() {
    let fixture = fixture();
    let image = fixture
        .base
        .write("userdata/themes/frieren.png", screenshot_png());
    let request = json!({ "_tag": "environment-theme-background", "themeId": "frieren" });
    let issued = fixture.issue(input(resource(request))).await;
    let asset = fixture.open_url(&issued.relative_url).await;
    assert_eq!(asset.path, image);
    assert_eq!(asset.mime_type, None);
    assert_eq!(asset.file.as_ref().unwrap().info.size, 24);
    drop(asset);
    std::fs::remove_file(image).unwrap();
    assert!(fixture.open(&issued.relative_url).await.is_none());
}

#[tokio::test]
async fn signs_mcp_render_intent_only_for_inline_html_attachments() {
    let fixture = fixture();
    for extension in ["html", "pdf"] {
        let attachment_id = format!("thread-1-00000000-0000-4000-8000-000000000031-{extension}");
        fixture.base.write(
            &format!("userdata/attachments/{attachment_id}.{extension}"),
            "capture",
        );
        for disposition in ["inline", "attachment"] {
            let issued = fixture
                .issue(input(resource(json!({
                    "_tag": "attachment", "attachmentId": attachment_id,
                    "disposition": disposition, "renderIntent": "mcp-app",
                }))))
                .await;
            let is_app = extension == "html" && disposition == "inline";
            let asset = fixture.open_url(&issued.relative_url).await;
            assert_eq!(asset.render_intent, is_app.then_some(RenderIntent::McpApp));
            let (token, name) = parts(&issued.relative_url);
            let (payload, signature) = token.split_once('.').unwrap();
            let mut claims: Value =
                serde_json::from_str(&base64_url_decode_utf8(payload).unwrap()).unwrap();
            if is_app {
                claims.as_object_mut().unwrap().remove("renderIntent");
            } else {
                claims["renderIntent"] = json!("mcp-app");
            }
            let tampered = base64_url_encode(claims.to_string().as_bytes());
            assert!(
                fixture
                    .is_refused(&format!("{tampered}.{signature}"), name)
                    .await
            );
        }
    }
}

#[tokio::test]
async fn serves_document_attachments_inline_when_a_viewer_requests_it() {
    let fixture = fixture();
    for (extension, mime_type) in [
        ("pdf", "application/pdf"),
        ("svg", "image/svg+xml"),
        ("bmp", "image/bmp"),
        ("ttf", "font/ttf"),
        ("otf", "font/otf"),
        ("woff", "font/woff"),
        ("woff2", "font/woff2"),
        ("weba", "audio/webm"),
        ("zip", "application/zip"),
        ("jar", "application/java-archive"),
        ("tar", "application/x-tar"),
        ("gz", "application/gzip"),
        ("tgz", "application/gzip"),
        ("sqlite", "application/vnd.sqlite3"),
        ("sqlite3", "application/vnd.sqlite3"),
        ("db", "application/vnd.sqlite3"),
    ] {
        let attachment_id = format!("thread-1-00000000-0000-4000-8000-000000000001-{extension}");
        let path = fixture.base.write(
            &format!("userdata/attachments/{attachment_id}.{extension}"),
            [1, 2, 3],
        );
        let file_name = format!("report.{extension}");
        let issued = fixture
            .issue(input(resource(json!({
                "_tag": "attachment", "attachmentId": attachment_id, "fileName": file_name,
                "mimeType": "text/html", "disposition": "inline",
            }))))
            .await;
        let asset = fixture.open_url(&issued.relative_url).await;
        assert_eq!(asset.path, path);
        assert_eq!(asset.file_name, Some(file_name));
        assert_eq!(asset.mime_type.as_deref(), Some(mime_type));
        assert!(!asset.download);
        assert_eq!(asset.render_intent, None);
    }
}

#[tokio::test]
async fn keeps_inline_requests_for_other_attachment_types_as_downloads() {
    let fixture = fixture();
    let attachment_id = "thread-1-00000000-0000-4000-8000-000000000002-7z";
    let path = fixture.base.write(
        &format!("userdata/attachments/{attachment_id}.7z"),
        [1, 2, 3],
    );
    let issued = fixture
        .issue(input(resource(json!({
            "_tag": "attachment", "attachmentId": attachment_id, "fileName": "archive.7z",
            "mimeType": "text/html", "disposition": "inline",
        }))))
        .await;
    let asset = fixture.open_url(&issued.relative_url).await;
    assert_eq!(asset.path, path);
    assert!(asset.download);
}

fn is_versioned(relative_url: &str, name: &str) -> bool {
    let digest = parts(relative_url)
        .1
        .strip_suffix(&format!("-{name}"))
        .and_then(|version| version.strip_prefix('v'));
    digest.is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

#[tokio::test]
async fn issues_project_favicon_capabilities_with_a_signed_fallback() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("favicon.svg", "<svg>a</svg>");
    let issue = || fixture.issue(input(favicon(&folder.root())));
    let issued = issue().await;
    assert_eq!(issued.source_path.as_deref(), Some("favicon.svg"));
    assert!(is_versioned(&issued.relative_url, "favicon.svg"));
    fixture.later(60_000);
    assert_eq!(issue().await, issued);
    assert_eq!(fixture.open_url(&issued.relative_url).await.path, path);

    folder.write("favicon.svg", "<svg>b</svg>");
    let updated = issue().await;
    assert_ne!(
        parts(&updated.relative_url).1,
        parts(&issued.relative_url).1
    );

    std::fs::remove_file(path).unwrap();
    let fallback = issue().await;
    assert_eq!(parts(&fallback.relative_url).1, "project-favicon-missing");
    assert_eq!(fallback.source_path, None);
    assert!(fixture.open(&fallback.relative_url).await.is_none());
}

#[tokio::test]
async fn looks_for_a_favicon_again_once_the_clone_has_landed() {
    let fixture = fixture();
    let folder = Folder::new();
    let name_of = async |project_checkout| {
        let issued = fixture
            .issue(IssueAssetUrlInput {
                project_checkout,
                ..input(favicon(&folder.root()))
            })
            .await;
        issued.source_path
    };
    assert_eq!(name_of(None).await, None);
    folder.write("favicon.svg", "<svg/>");
    assert_eq!(name_of(Some(ProjectCheckout::Pending)).await, None);
    assert_eq!(name_of(None).await, None);
    assert_eq!(
        name_of(Some(ProjectCheckout::Cloned)).await.as_deref(),
        Some("favicon.svg")
    );
}

#[tokio::test]
async fn issues_an_exact_capability_for_a_saved_favicon_outside_the_workspace() {
    let fixture = fixture();
    let (folder, pictures) = (Folder::new(), Folder::new());
    let external = pictures.write("custom.png", [1, 2, 3]);
    pictures.write("sibling.png", [4, 5, 6]);
    let issued = fixture
        .issue(IssueAssetUrlInput {
            project_favicon_path: Some(external.clone()),
            ..input(favicon(&folder.root()))
        })
        .await;
    assert_eq!(issued.source_path.as_deref(), Some(external.as_str()));
    assert!(is_versioned(&issued.relative_url, "custom.png"));
    let (token, name) = parts(&issued.relative_url);
    for name in [name, "sibling.png"] {
        assert_eq!(fixture.open_file(token, name).await.unwrap().path, external);
    }
}

#[tokio::test]
async fn ignores_a_client_favicon_path_hint() {
    let fixture = fixture();
    let folder = Folder::new();
    folder.write("brand/hint.svg", "<svg>hint</svg>");
    folder.write("brand/saved.svg", "<svg>saved</svg>");
    let hinted =
        json!({ "_tag": "project-favicon", "cwd": folder.root(), "path": "brand/hint.svg" });
    let issued = fixture
        .issue(IssueAssetUrlInput {
            project_favicon_path: Some("brand/saved.svg".to_owned()),
            ..input(resource(hinted))
        })
        .await;
    assert_eq!(
        issued.source_path,
        Some(text(Path::new("brand").join("saved.svg")))
    );
    assert!(is_versioned(&issued.relative_url, "saved.svg"));
}

#[tokio::test]
async fn preserves_the_change_request_repository_through_rpc_decoding_and_signed_media() {
    let fixture = fixture();
    let media_url =
        "https://github.com/user-attachments/assets/1a1842fb-6383-492f-873c-57aa0033fa6c";
    let issued = fixture
        .issue(input(resource(json!({
            "_tag": SOURCE_CONTROL_MEDIA_ASSET, "cwd": "/personal-fork", "url": media_url,
            "repository": "enterprise/private",
        }))))
        .await;
    let Some(ResolvedAsset::SourceControlMedia {
        url,
        cwd,
        repository,
        expires_at,
    }) = fixture.open(&issued.relative_url).await
    else {
        panic!("expected hosted media");
    };
    assert_eq!(url, media_url);
    assert_eq!(cwd, "/personal-fork");
    assert_eq!(repository.as_deref(), Some("enterprise/private"));
    assert_eq!(expires_at, issued.expires_at);
}

/// The driver's `fetchMedia` belongs to `sourceControlMediaResponse`, which is not ported yet: this
/// covers what that function is handed.
#[tokio::test]
async fn serves_a_host_s_credentialed_media_through_that_host_s_driver() {
    let fixture = fixture();
    let page = "https://github.com/owner/repo/blob/main/docs/shot.png";
    let definitions = source_control_definitions().unwrap();
    let hosted = definitions.media_url(page).unwrap();
    let issued = fixture
        .issue(input(resource(
            json!({ "_tag": "github-media", "cwd": "/repo", "url": page }),
        )))
        .await;
    let Some(ResolvedAsset::SourceControlMedia {
        url,
        cwd,
        repository,
        ..
    }) = fixture.open(&issued.relative_url).await
    else {
        panic!("expected hosted media");
    };
    assert_eq!(hosted.definition.definition().kind, "github");
    assert_eq!(url, hosted.media.fetch_url);
    assert_eq!(cwd, "/repo");
    assert_eq!(repository, None);
}

#[tokio::test]
async fn refuses_media_no_host_keeps_behind_a_credential_without_echoing_the_url() {
    let fixture = fixture();
    for url in [
        "https://example.com/shot.png",
        "https://example.com/shot.png?token=private-media-token",
    ] {
        let error = fixture
            .refuse(input(resource(
                json!({ "_tag": "github-media", "cwd": "/repo", "url": url }),
            )))
            .await;
        assert_eq!(
            error.to_value(),
            json!({ "_tag": "AssetGitHubMediaUrlValidationError" })
        );
        assert!(!format!("{error:?}").contains(url));
    }
}
