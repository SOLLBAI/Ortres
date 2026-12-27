//! URLs signed by the TypeScript server, with 32 bytes of 7 as its key and `NOW` as its clock.
//! Servers of both kinds read the same key file, so a URL made by one must open in the other.

use pretty_assertions::assert_eq;

use super::super::claims::{AssetClaims, AssetClaimsKind, decode_claims, encode_asset_claims};
use super::*;
use crate::auth_utils::base64_url_encode;

const ATTACHMENT_HTML: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiYXR0YWNobWVudCIsImF0dGFjaG1lbnRJZCI6InRocmVhZC0xLTAwMDAwMDAwLTAwMDAtNDAwMC04MDAwLTAwMDAwMDAwMDAzMS1odG1sIiwibWltZVR5cGUiOiJ0ZXh0L2h0bWwiLCJyZW5kZXJJbnRlbnQiOiJtY3AtYXBwIiwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ.1oICxKzQSeEuMShvcLMLYcEmKXsGnVYhFLr6Bp7z8-0/thread-1-00000000-0000-4000-8000-000000000031-html.html";
const ATTACHMENT_DOWNLOAD: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiYXR0YWNobWVudCIsImF0dGFjaG1lbnRJZCI6InRocmVhZC0xLTAwMDAwMDAwLTAwMDAtNDAwMC04MDAwLTAwMDAwMDAwMDAzMS03eiIsImRvd25sb2FkIjp0cnVlLCJmaWxlTmFtZSI6ImLDoW8gY8OhbyAoMSknKi43eiIsIm1pbWVUeXBlIjoidGV4dC9odG1sIiwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ.nQ3h-fT6dcJbMKExV0Fjnb89D9jtV4TWwA9BF7VbSEc/b%C3%A1o%20c%C3%A1o%20(1)'*.7z";
const ATTACHMENT_VIDEO: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiYXR0YWNobWVudCIsImF0dGFjaG1lbnRJZCI6InRocmVhZC0xLTAwMDAwMDAwLTAwMDAtNDAwMC04MDAwLTAwMDAwMDAwMDAzMS03eiIsIm1pbWVUeXBlIjoidmlkZW8vbXA0IiwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ.UhuSMPAxtAqxjDL77w0Q6cIRDjcE1vHa8lUxqvSW_Bw/thread-1-00000000-0000-4000-8000-000000000031-7z.7z";
const ATTACHMENT_IMAGE: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiYXR0YWNobWVudCIsImF0dGFjaG1lbnRJZCI6InRocmVhZC0xLTAwMDAwMDAwLTAwMDAtNDAwMC04MDAwLTAwMDAwMDAwMDAzMSIsImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.hEarmSiwqbiwEOVYqwhbedgetxO9Lp-zmXe0cWjD81w/thread-1-00000000-0000-4000-8000-000000000031.png";
const TOOL_OUTPUT_IMAGE: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoidG9vbC1vdXRwdXQtaW1hZ2UiLCJ0aHJlYWRJZCI6InRocmVhZC0xIiwiaXRlbUlkIjoiaXRlbS0xIiwiaW5kZXgiOjAsImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.o74FVCPX-1n4NCtDEUjJ37k408Oh69GY7SDK9bV_w-Y/image-1.png";
const THEME: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiZW52aXJvbm1lbnQtdGhlbWUtYmFja2dyb3VuZCIsInRoZW1lSWQiOiJmcmllcmVuIiwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ.wUtsIBlneOTwv3zd3gIdhEYfMe1eLdIK-D2iz_WvSXo/frieren-background";
const NATIVE_APP_PATH: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoibmF0aXZlLWFwcC1pY29uIiwiYXBwIjp7Il90YWciOiJhcHAtcGF0aCIsInBhdGgiOiIvQXBwbGljYXRpb25zL0EuYXBwIn0sImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.C3V3jttaZVza5FWZtT5ytQjhI-KNQ2IGVA6h6erunUU/native-app-icon.png";
const NATIVE_APP_ID: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoibmF0aXZlLWFwcC1pY29uIiwiYXBwIjp7Il90YWciOiJhcHAtaWQiLCJhcHBJZCI6ImNvbS5leGFtcGxlLmEifSwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ.mrNMVvxH5KfdP1AV6v4W8Yw29iEoHxpR0O9ekjZoAmQ/native-app-icon.png";
const GITHUB_MEDIA: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiZ2l0aHViLW1lZGlhIiwidXJsIjoiaHR0cHM6Ly9naXRodWIuY29tL3VzZXItYXR0YWNobWVudHMvYXNzZXRzLzFhMTg0MmZiLTYzODMtNDkyZi04NzNjLTU3YWEwMDMzZmE2YyIsImN3ZCI6Ii9yZXBvIiwicmVwb3NpdG9yeSI6ImVudGVycHJpc2UvcHJpdmF0ZSIsImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.-JMhE4Mzye8JiPsp8zrY6araBJwZ00N9GHu1d1_tbt4/1a1842fb-6383-492f-873c-57aa0033fa6c";
const GITHUB_MEDIA_BLOB: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoiZ2l0aHViLW1lZGlhIiwidXJsIjoiaHR0cHM6Ly9yYXcuZ2l0aHVidXNlcmNvbnRlbnQuY29tL293bmVyL3JlcG8vbWFpbi9kb2NzL3Nob3QucG5nIiwiY3dkIjoiL3JlcG8iLCJleHBpcmVzQXQiOjE4MDAwMDM2MDAwMDB9.Lfu_Uc2gUFhFtFEk8BO_mTtwbELLklAOXG6K27KWEOI/shot.png";
const MEDIA_FILE: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoibWVkaWEtZmlsZS1leGFjdCIsImZpbGVQYXRoIjoiL3ByaXZhdGUvdG1wL2NsYXVkZS01MDEvcy8yNTU1MTc5MDgwNzMvc2NyYXRjaHBhZC9yZWMvcm9vdC9zaG90LnBuZyIsImRvd25sb2FkIjp0cnVlLCJkZXZpY2UiOiIxNjc3NzIzMCIsImlub2RlIjoiMTUyNjUyOTkiLCJleHBpcmVzQXQiOjE4MDAwMDM2MDAwMDB9.kv3c2jO7ZGZLNBzoJCDRxJPBz5yXmRqYcreZy2nvv3w/shot.png";
const WORKSPACE_HTML: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoid29ya3NwYWNlLWZpbGUiLCJ3b3Jrc3BhY2VSb290IjoiL3ByaXZhdGUvdG1wL2NsYXVkZS01MDEvcy8yNTU1MTc5MDgwNzMvc2NyYXRjaHBhZC9yZWMvcm9vdCIsImJhc2VSZWxhdGl2ZVBhdGgiOiIuIiwiZW50cnlGaWxlTmFtZSI6InBhZ2UuaHRtbCIsImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.RwjpCCTg7Dm373s0oFOHhrziFs8v-SLn2Ly9DhZ-llQ/page.html";
const WORKSPACE_EXACT: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoid29ya3NwYWNlLWZpbGUtZXhhY3QiLCJ3b3Jrc3BhY2VSb290IjoiL3ByaXZhdGUvdG1wL2NsYXVkZS01MDEvcy8yNTU1MTc5MDgwNzMvc2NyYXRjaHBhZC9yZWMvcm9vdCIsInJlbGF0aXZlUGF0aCI6InNob3QucG5nIiwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ._l7ESPxc6FWLmGd3v-WuFvDLtBkezS4Wfu8KGi1c7O0/shot.png";
const FAVICON: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoicHJvamVjdC1mYXZpY29uIiwid29ya3NwYWNlUm9vdCI6Ii9wcml2YXRlL3RtcC9jbGF1ZGUtNTAxL3MvMjU1NTE3OTA4MDczL3NjcmF0Y2hwYWQvcmVjL3Jvb3QiLCJyZWxhdGl2ZVBhdGgiOiJmYXZpY29uLnN2ZyIsImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.sgubN64P7QvVQIBNQ7bWB4nhPV02RtLSuaP0_nPS2z4/v0aafb3298f8f5afd708a79e660945ac69ca189c582c653f86de6f88042a3d67c-favicon.svg";
const FAVICON_EXTERNAL: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoicHJvamVjdC1mYXZpY29uLWV4dGVybmFsIiwiZmlsZVBhdGgiOiIvcHJpdmF0ZS90bXAvY2xhdWRlLTUwMS9zLzI1NTUxNzkwODA3My9zY3JhdGNocGFkL3JlYy9yb290L3Nob3QucG5nIiwiZXhwaXJlc0F0IjoxODAwMDAzNjAwMDAwfQ.bnSczX7_pcM5IBgL6WkPa00tIl0ilTZO3excY0zNF5M/v2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881-shot.png";
const FAVICON_PENDING: &str = "/api/assets/eyJ2ZXJzaW9uIjoxLCJraW5kIjoicHJvamVjdC1mYXZpY29uIiwid29ya3NwYWNlUm9vdCI6Ii9wcml2YXRlL3RtcC9jbGF1ZGUtNTAxL3MvMjU1NTE3OTA4MDczL3NjcmF0Y2hwYWQvcmVjL3Jvb3QiLCJyZWxhdGl2ZVBhdGgiOm51bGwsImV4cGlyZXNBdCI6MTgwMDAwMzYwMDAwMH0.j9Dqdm1ZLSxdyvyy5wx_ifFwesKsyfUDL7aX4xCg2pQ/project-favicon-missing";

const HTML_ID: &str = "thread-1-00000000-0000-4000-8000-000000000031-html";
const ARCHIVE_ID: &str = "thread-1-00000000-0000-4000-8000-000000000031-7z";
const IMAGE_ID: &str = "thread-1-00000000-0000-4000-8000-000000000031";

fn with_attachments() -> Fixture {
    let fixture = fixture();
    let write = |name: String, contents: &[u8]| {
        fixture
            .base
            .write(&format!("userdata/attachments/{name}"), contents);
    };
    write(format!("{HTML_ID}.html"), b"<h1>capture</h1>");
    write(format!("{ARCHIVE_ID}.7z"), b"archive");
    write(format!("{IMAGE_ID}.png"), &screenshot_png());
    fixture
}

#[tokio::test]
async fn signs_the_same_url_as_node() {
    let mut fixture = with_attachments();
    fixture.access.get_turn_item =
        Arc::new(|_, _| Box::pin(async { Ok(Some(screenshot_item(SCREENSHOT_BASE64))) }));
    let github = "https://github.com/";
    for (value, url) in [
        (
            json!({ "_tag": "attachment", "attachmentId": HTML_ID, "disposition": "inline",
                "renderIntent": "mcp-app" }),
            ATTACHMENT_HTML,
        ),
        (
            json!({ "_tag": "attachment", "attachmentId": ARCHIVE_ID, "disposition": "inline",
                "fileName": "báo cáo (1)'*.7z", "mimeType": "text/html" }),
            ATTACHMENT_DOWNLOAD,
        ),
        (
            json!({ "_tag": "attachment", "attachmentId": ARCHIVE_ID,
                "mimeType": "video/mp4; codecs=x" }),
            ATTACHMENT_VIDEO,
        ),
        (
            json!({ "_tag": "attachment", "attachmentId": IMAGE_ID }),
            ATTACHMENT_IMAGE,
        ),
        (
            json!({ "_tag": "tool-output-image", "threadId": "thread-1", "itemId": "item-1",
                "index": 0 }),
            TOOL_OUTPUT_IMAGE,
        ),
        (
            json!({ "_tag": "environment-theme-background", "themeId": "frieren" }),
            THEME,
        ),
        (
            json!({ "_tag": "native-app-icon",
                "app": { "_tag": "app-path", "path": "/Applications/A.app" } }),
            NATIVE_APP_PATH,
        ),
        (
            json!({ "_tag": "native-app-icon",
                "app": { "_tag": "app-id", "appId": "com.example.a" } }),
            NATIVE_APP_ID,
        ),
        (
            json!({ "_tag": "github-media", "cwd": "/repo", "repository": "enterprise/private",
                "url": format!("{github}user-attachments/assets/1a1842fb-6383-492f-873c-57aa0033fa6c") }),
            GITHUB_MEDIA,
        ),
        (
            json!({ "_tag": "github-media", "cwd": "/repo",
                "url": format!("{github}owner/repo/blob/main/docs/shot.png") }),
            GITHUB_MEDIA_BLOB,
        ),
    ] {
        let issued = fixture.issue(input(resource(value))).await;
        assert_eq!(issued.relative_url, url);
        assert_eq!(issued.expires_at, NOW + 3_600_000);
    }
}

#[tokio::test]
async fn reads_every_url_that_node_signed() {
    let fixture = fixture();
    let root = "/private/tmp/claude-501/s/255517908073/scratchpad/rec/root";
    let shot = format!("{root}/shot.png");
    let attachment = |id: &str, mime_type: Option<&str>| AssetClaimsKind::Attachment {
        attachment_id: id.to_owned(),
        download: false,
        file_name: None,
        mime_type: mime_type.map(str::to_owned),
        mcp_app: mime_type == Some("text/html"),
    };
    let hosted = |url: &str, repository: Option<&str>| AssetClaimsKind::SourceControlMedia {
        url: url.to_owned(),
        cwd: "/repo".to_owned(),
        repository: repository.map(str::to_owned),
    };
    for (url, kind) in [
        (ATTACHMENT_HTML, attachment(HTML_ID, Some("text/html"))),
        (
            ATTACHMENT_DOWNLOAD,
            AssetClaimsKind::Attachment {
                attachment_id: ARCHIVE_ID.to_owned(),
                download: true,
                file_name: Some("báo cáo (1)'*.7z".to_owned()),
                mime_type: Some("text/html".to_owned()),
                mcp_app: false,
            },
        ),
        (ATTACHMENT_VIDEO, attachment(ARCHIVE_ID, Some("video/mp4"))),
        (ATTACHMENT_IMAGE, attachment(IMAGE_ID, None)),
        (
            TOOL_OUTPUT_IMAGE,
            AssetClaimsKind::ToolOutputImage {
                thread_id: "thread-1".to_owned(),
                item_id: "item-1".to_owned(),
                index: 0,
            },
        ),
        (
            THEME,
            AssetClaimsKind::EnvironmentThemeBackground {
                theme_id: "frieren".to_owned(),
            },
        ),
        (
            NATIVE_APP_PATH,
            AssetClaimsKind::NativeAppIcon {
                app: json!({ "_tag": "app-path", "path": "/Applications/A.app" }),
            },
        ),
        (
            NATIVE_APP_ID,
            AssetClaimsKind::NativeAppIcon {
                app: json!({ "_tag": "app-id", "appId": "com.example.a" }),
            },
        ),
        (
            GITHUB_MEDIA,
            hosted(
                "https://github.com/user-attachments/assets/1a1842fb-6383-492f-873c-57aa0033fa6c",
                Some("enterprise/private"),
            ),
        ),
        (
            GITHUB_MEDIA_BLOB,
            hosted(
                "https://raw.githubusercontent.com/owner/repo/main/docs/shot.png",
                None,
            ),
        ),
        (
            MEDIA_FILE,
            AssetClaimsKind::MediaFileExact {
                file_path: shot.clone(),
                download: true,
                device: "16777230".to_owned(),
                inode: "15265299".to_owned(),
            },
        ),
        (
            WORKSPACE_HTML,
            AssetClaimsKind::WorkspaceFile {
                workspace_root: root.to_owned(),
                base_relative_path: ".".to_owned(),
                entry_file_name: Some("page.html".to_owned()),
            },
        ),
        (
            WORKSPACE_EXACT,
            AssetClaimsKind::WorkspaceFileExact {
                workspace_root: root.to_owned(),
                relative_path: "shot.png".to_owned(),
            },
        ),
        (
            FAVICON,
            AssetClaimsKind::ProjectFavicon {
                workspace_root: root.to_owned(),
                relative_path: Some("favicon.svg".to_owned()),
            },
        ),
        (
            FAVICON_EXTERNAL,
            AssetClaimsKind::ProjectFaviconExternal { file_path: shot },
        ),
        (
            FAVICON_PENDING,
            AssetClaimsKind::ProjectFavicon {
                workspace_root: root.to_owned(),
                relative_path: None,
            },
        ),
    ] {
        let (token, _) = parts(url);
        let (payload, signature) = token.split_once('.').unwrap();
        assert!(fixture.access.signer.verify(payload, signature).unwrap());
        let claims = AssetClaims {
            kind,
            expires_at: NOW + 3_600_000,
        };
        assert_eq!(decode_claims(payload).as_ref(), Some(&claims));
        assert_eq!(
            base64_url_encode(encode_asset_claims(&claims).as_bytes()),
            payload
        );
    }
}

#[tokio::test]
async fn opens_a_url_that_node_signed_until_it_expires() {
    let fixture = with_attachments();
    let html = fixture.open_url(ATTACHMENT_HTML).await;
    let stored = |name: String| fixture.base.text(&format!("userdata/attachments/{name}"));
    assert_eq!(html.path, stored(format!("{HTML_ID}.html")));
    assert_eq!(html.render_intent, Some(RenderIntent::McpApp));
    let archive = fixture.open_url(ATTACHMENT_DOWNLOAD).await;
    assert_eq!(archive.path, stored(format!("{ARCHIVE_ID}.7z")));
    assert!(archive.download);
    assert_eq!(archive.file_name.as_deref(), Some("báo cáo (1)'*.7z"));
    let Some(ResolvedAsset::SourceControlMedia { repository, .. }) =
        fixture.open(GITHUB_MEDIA).await
    else {
        panic!("expected hosted media");
    };
    assert_eq!(repository.as_deref(), Some("enterprise/private"));

    fixture.later(3_600_000 - 1);
    assert!(fixture.open(ATTACHMENT_HTML).await.is_some());
    fixture.later(1);
    assert!(fixture.open(ATTACHMENT_HTML).await.is_none());
    assert!(fixture.open(GITHUB_MEDIA).await.is_none());
}

#[tokio::test]
async fn refuses_an_altered_token() {
    let mut fixture = with_attachments();
    let (token, name) = parts(ATTACHMENT_HTML);
    let (payload, signature) = token.split_once('.').unwrap();
    let forged = |claims: &str| base64_url_encode(claims.as_bytes());
    let other_payload = parts(ATTACHMENT_IMAGE).0.split_once('.').unwrap().0;
    let no_expiry = forged(&format!(
        r#"{{"version":1,"kind":"attachment","attachmentId":"{HTML_ID}","expiresAt":9999999999999}}"#
    ));
    for altered in [
        String::new(),
        ".".to_owned(),
        payload.to_owned(),
        format!("{payload}."),
        format!(".{signature}"),
        format!("{payload}.{}", &signature[..signature.len() - 1]),
        format!("{payload}.{signature}A"),
        format!("{payload}=.{signature}"),
        format!("{payload}.{}", signature.to_lowercase()),
        format!("{other_payload}.{signature}"),
        format!("{no_expiry}.{signature}"),
    ] {
        assert!(fixture.is_refused(&altered, name).await, "{altered}");
    }
    // As in Node, only the first two parts are read, and a signature may be padded.
    for same in [format!("{token}.more"), format!("{token}=")] {
        assert!(!fixture.is_refused(&same, name).await, "{same}");
    }

    fixture.access.signer = asset_signer::layer(|_, length| Ok(vec![8; length]));
    assert!(fixture.is_refused(token, name).await);
}

#[test]
fn refuses_claims_the_schema_does_not_know() {
    let decode = |claims: Value| decode_claims(&base64_url_encode(claims.to_string().as_bytes()));
    let valid = json!({
        "version": 1, "kind": "attachment", "attachmentId": "a", "expiresAt": NOW,
    });
    assert!(decode(valid.clone()).is_some());
    for (key, value) in [
        ("version", json!(2)),
        ("version", json!("1")),
        ("kind", json!("workspace")),
        ("attachmentId", json!(null)),
        ("download", json!(null)),
        ("fileName", json!(null)),
        ("mimeType", json!(7)),
        ("renderIntent", json!("html")),
        ("expiresAt", json!("1800000000000")),
    ] {
        let mut claims = valid.clone();
        claims[key] = value.clone();
        assert!(decode(claims).is_none(), "{key}: {value}");
    }
    let theme = |id: &str| {
        decode(json!({
            "version": 1, "kind": "environment-theme-background", "themeId": id, "expiresAt": NOW,
        }))
    };
    assert!(theme("frieren").is_some());
    assert!(theme("../frieren").is_none());
    assert!(decode_claims("not base64!").is_none());
    assert!(decode_claims(&base64_url_encode(b"[]")).is_none());
}
