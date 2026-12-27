//! What a guest might try with a URL of their own, and what a refusal tells them.

use pretty_assertions::assert_eq;

use super::*;

async fn page_token(fixture: &Fixture, folder: &Folder) -> String {
    let page = folder.write("site/page.html", "<h1>page</h1>");
    let issued = fixture
        .issue(input_in(workspace(page), &folder.root()))
        .await;
    parts(&issued.relative_url).0.to_owned()
}

#[tokio::test]
async fn a_page_url_opens_no_path_that_leaves_the_folder() {
    let fixture = fixture();
    let folder = Folder::new();
    let outside = Folder::new();
    let secret = outside.write("secret.css", "secret");
    let allowed = folder.write("site/style.css", "allowed");
    let token = page_token(&fixture, &folder).await;
    let encoded = |path: &str| path.replace('/', "%2F").replace('.', "%2E");
    let climbing = format!("..{}{secret}", "/..".repeat(12));
    for name in [
        "../secret.css".to_owned(),
        "..%2F..%2Fsecret.css".to_owned(),
        "%2e%2e/%2e%2e/secret.css".to_owned(),
        "..%5C..%5Csecret.css".to_owned(),
        "%252e%252e%252fsecret.css".to_owned(),
        "a/../../../secret.css".to_owned(),
        climbing.clone(),
        encoded(&climbing),
        secret.clone(),
        encoded(&secret),
        "%00style.css".to_owned(),
        "style.css%00.png".to_owned(),
        "style.css%".to_owned(),
        "%ff.css".to_owned(),
        "\\\\?\\C:\\secret.css".to_owned(),
        "%5C%5C%3F%5CC%3A%5Csecret.css".to_owned(),
        "C:/secret.css".to_owned(),
        "//attacker.test/share/secret.css".to_owned(),
        String::new(),
    ] {
        assert!(fixture.is_refused(&token, &name).await, "{name}");
    }
    let style = fixture.open_file(&token, "%73tyle.css").await.unwrap();
    assert_eq!(style.path, allowed);
}

#[tokio::test]
async fn a_url_for_one_project_opens_nothing_of_another() {
    let fixture = fixture();
    let (mine, theirs) = (Folder::new(), Folder::new());
    let my_token = page_token(&fixture, &mine).await;
    let their_token = page_token(&fixture, &theirs).await;
    theirs.write("site/only-theirs.css", "theirs");
    assert!(fixture.is_refused(&my_token, "only-theirs.css").await);
    let (my_payload, _) = my_token.split_once('.').unwrap();
    let (their_payload, their_signature) = their_token.split_once('.').unwrap();
    assert_ne!(my_payload, their_payload);
    let mixed = format!("{my_payload}.{their_signature}");
    assert!(fixture.is_refused(&mixed, "page.html").await);
}

// A case-insensitive disk opens `Recording.MP4` as `recording.mp4`; the URL still names one file.
#[tokio::test]
async fn a_media_url_answers_only_to_the_name_it_was_signed_for() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("recording.mp4", "video");
    let issued = fixture.issue(input(media(&path))).await;
    let token = parts(&issued.relative_url).0;
    for name in [
        "Recording.mp4",
        "recording.mp4/",
        "./recording.mp4",
        "recording.mp4%20",
    ] {
        assert!(fixture.is_refused(token, name).await, "{name}");
    }
    assert!(!fixture.is_refused(token, "recording%2Emp4").await);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn state_files_stay_hidden_behind_another_letter_case() {
    let fixture = fixture();
    fixture.base.write("userdata/secrets/key.png", "secret");
    for path in ["userdata/SECRETS/key.png", "USERDATA/secrets/KEY.png"] {
        assert_eq!(
            fixture
                .refuse_tag(input(media(fixture.base.text(path))))
                .await,
            "AssetWorkspaceAssetNotFoundError",
            "{path}"
        );
    }
}

// Two names for one file are one file: Node cannot tell a hard link apart either.
#[tokio::test]
async fn a_hard_link_is_served_as_the_file_it_is() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("original.png", "image");
    std::fs::hard_link(&path, folder.join("again.png")).unwrap();
    let issued = fixture.issue(input(media(folder.text("again.png")))).await;
    let asset = fixture.open_url(&issued.relative_url).await;
    assert_eq!(asset.path, folder.text("again.png"));
    assert_eq!(read_whole(&asset).await, "image");
}

#[tokio::test]
async fn a_signing_key_that_cannot_be_read_refuses_without_naming_it_to_a_guest() {
    let mut fixture = fixture();
    let folder = Folder::new();
    let token = page_token(&fixture, &folder).await;
    fixture.access.signer = asset_signer::layer(|_, _| {
        Err(SecretStoreError::Read {
            resource: "secret asset-access-signing-key".to_owned(),
            cause: "EACCES".to_owned(),
        })
    });
    assert!(fixture.is_refused(&token, "page.html").await);
    let error = fixture
        .refuse(input_in(workspace("site/page.html"), &folder.root()))
        .await;
    assert_eq!(error.message(), "Failed to load the asset signing key.");
    assert_eq!(
        error.to_value()["cause"]["message"],
        "Failed to read secret asset-access-signing-key."
    );
}

/// Recorded from the TypeScript server.
#[tokio::test]
async fn refusals_are_worded_as_node_words_them() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.root();
    let notes = folder.write("notes.txt", "notes");
    folder.write("page.html", "page");
    let sent = |tag: &str, resource: &AssetResource, rest: Value| {
        let mut error = json!({ "_tag": tag, "resource": resource });
        for (key, value) in rest.as_object().unwrap() {
            error[key] = value.clone();
        }
        error
    };
    let missing_root = text(folder.join("nope"));
    let host_only = resource(json!({
        "_tag": "media-file", "threadId": "thread-1", "path": "notes.txt", "hostOnly": true,
    }));
    let missing = folder.text("none.png");
    for (request, tag, rest, message) in [
        (
            input(workspace("page.html")),
            "AssetWorkspaceContextNotFoundError",
            json!({}),
            "Workspace context was not found.",
        ),
        (
            input_in(workspace("page.html"), &missing_root),
            "AssetWorkspaceRootNormalizationError",
            json!({ "cause": {
                "name": "WorkspaceRootNotExistsError",
                "message": format!("Workspace root does not exist: {missing_root}"),
            } }),
            "Failed to normalize the workspace root.",
        ),
        (
            input_in(workspace("../page.html"), &root),
            "AssetWorkspacePathValidationError",
            json!({ "cause": {
                "name": "WorkspacePathOutsideRootError",
                "message":
                    "Workspace file path must be relative to the project root: ../page.html",
            } }),
            "Workspace file path must be relative to the project root.",
        ),
        (
            input_in(host_only, &root),
            "AssetPreviewTypeValidationError",
            json!({}),
            "Only images, videos, audio, HTML, and PDF files can be previewed.",
        ),
        (
            input(media(&missing)),
            "AssetWorkspaceAssetNotFoundError",
            json!({ "checkedPath": missing }),
            "Media file was not found.",
        ),
        (
            input_in(workspace("none.png"), &root),
            "AssetWorkspaceAssetNotFoundError",
            json!({}),
            "Workspace asset was not found.",
        ),
        (
            input(resource(
                json!({ "_tag": "attachment", "attachmentId": "../../etc/passwd" }),
            )),
            "AssetAttachmentNotFoundError",
            json!({}),
            "Attachment was not found.",
        ),
    ] {
        let expected = sent(tag, &request.resource, rest);
        let error = fixture.refuse(request).await;
        assert_eq!(error.to_value().to_string(), expected.to_string());
        assert_eq!(error.message(), message);
    }

    let nul = fixture.refuse(input(media(folder.text("a\0.png")))).await;
    assert_eq!(
        nul.to_value()["cause"],
        json!({
            "name": "PlatformError",
            "message": format!(
                "FileSystem.realPath: The argument 'path' must be a string, Uint8Array, or URL \
                 without null bytes. Received '{}'",
                folder.text("a\\x00.png")
            ),
        })
    );
    // Windows answers `ENOENT` for a path that goes through a file.
    #[cfg(unix)]
    {
        let through = format!("{notes}/a.png");
        let error = fixture.refuse(input(media(&through))).await;
        assert_eq!(error.message(), "Failed to inspect the media file.");
        assert_eq!(
            error.to_value()["cause"],
            json!({
                "name": "PlatformError",
                "message": format!("BadResource: FileSystem.realPath ({through})"),
                "cause": {
                    "name": "Error",
                    "message": format!("ENOTDIR: not a directory, lstat '{through}'"),
                },
            })
        );
        // The cause names the part of the path that failed, and the call.
        let looping = folder.text("loop.png");
        symlink("loop.png", &looping);
        let long = folder.text(&"a".repeat(300));
        for (requested, tag, cause) in [
            (
                format!("{notes}/a/b.png"),
                "BadResource",
                format!("ENOTDIR: not a directory, lstat '{notes}/a'"),
            ),
            (
                format!("{looping}/x/y.png"),
                "BadResource",
                format!("ELOOP: too many symbolic links encountered, stat '{looping}'"),
            ),
            (
                format!("{long}/b.png"),
                "Unknown",
                format!("ENAMETOOLONG: name too long, lstat '{long}'"),
            ),
        ] {
            let error = fixture.refuse(input(media(&requested))).await;
            assert_eq!(
                error.to_value()["cause"],
                json!({
                    "name": "PlatformError",
                    "message": format!("{tag}: FileSystem.realPath ({requested})"),
                    "cause": { "name": "Error", "message": cause },
                })
            );
        }
        let refused = std::io::Error::from_raw_os_error(13);
        assert_eq!(
            crate::list_entries::node_fs_error(&refused, "open", "/a")["message"],
            "EACCES: permission denied, open '/a'"
        );
    }
    #[cfg(not(unix))]
    drop(notes);
}

#[test]
fn resources_are_decoded_as_strictly_as_the_schema() {
    let long = "a".repeat(1025);
    for refused in [
        json!({ "_tag": "workspace-file", "threadId": "t" }),
        json!({ "_tag": "workspace-file", "threadId": " ", "path": "a.html" }),
        json!({ "_tag": "workspace-file", "threadId": "t", "path": long }),
        json!({ "_tag": "media-file", "threadId": "t", "path": "a", "disposition": "inline" }),
        json!({ "_tag": "media-file", "threadId": "t", "path": "a", "hostOnly": false }),
        json!({ "_tag": "attachment", "attachmentId": "a", "renderIntent": "html" }),
        json!({ "_tag": "attachment", "attachmentId": "a", "fileName": null }),
        json!({ "_tag": "tool-output-image", "threadId": "t", "itemId": "i", "index": -1 }),
        json!({ "_tag": "tool-output-image", "threadId": "t", "itemId": "i", "index": 0.5 }),
        json!({ "_tag": "project-favicon", "cwd": "/r", "path": "icon.txt" }),
        json!({ "_tag": "native-app-icon", "app": { "_tag": "app-id", "appId": "a b" } }),
        json!({ "_tag": "environment-theme-background", "themeId": "../x" }),
        json!({ "_tag": "github-media", "cwd": "/r", "url": "" }),
        json!({ "_tag": "unknown" }),
        json!(null),
    ] {
        assert_eq!(AssetResource::decode(&refused), None, "{refused}");
    }
    let trimmed = json!({ "_tag": "workspace-file", "threadId": " t ", "path": "\ta.html\n" });
    assert_eq!(
        json!(AssetResource::decode(&trimmed)),
        json!({ "_tag": "workspace-file", "threadId": "t", "path": "a.html" })
    );
}
