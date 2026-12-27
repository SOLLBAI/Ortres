//! Links that lead out, and files replaced between a check and the read.
//! Unix only: making a symbolic link on Windows needs a privilege the CI account lacks.
#![cfg(unix)]

use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;

/// Runs `swap` once, right after the first lookup of `path`.
fn once_after(path: String, swap: impl FnOnce() + Send + 'static) -> impl Fn(&str) + Send + Sync {
    let swap = Mutex::new(Some(swap));
    move |looked_up: &str| {
        if looked_up == path
            && let Some(swap) = swap.lock().unwrap().take()
        {
            swap();
        }
    }
}

fn swapping_after_stat(path: &str, swap: impl FnOnce() + Send + 'static) -> AssetFileSystem {
    let AssetFileSystem { real_path, is_file } = AssetFileSystem::node();
    let swap = once_after(path.to_owned(), swap);
    AssetFileSystem {
        real_path,
        is_file: Box::new(move |path| {
            let info = is_file(path);
            swap(path);
            info
        }),
    }
}

#[tokio::test]
async fn rejects_draft_media_symlinks_escaping_the_workspace_or_targeting_disallowed_types() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.directory("workspace");
    let outside = folder.write("outside.mp4", "outside bytes");
    let secret = folder.write("workspace/secret.txt", "private bytes");
    for (name, target, tag) in [
        ("escape.mp4", outside, "AssetWorkspaceAssetNotFoundError"),
        ("disguised.wav", secret, "AssetPreviewTypeValidationError"),
    ] {
        symlink(target, folder.join("workspace").join(name));
        let request = input_in(draft(&root, name), &root);
        assert_eq!(fixture.refuse_tag(request).await, tag);
    }
}

#[tokio::test]
async fn preserves_absolute_draft_previews_through_stable_symlinks() {
    let fixture = fixture();
    let folder = Folder::new();
    for extension in ["png", "mp4", "wav"] {
        let target = folder.write(&format!("target.{extension}"), "preview bytes");
        let alias = folder.text(&format!("alias.{extension}"));
        symlink(&target, &alias);
        let issued = fixture
            .issue(input_in(draft(&folder.root(), alias), &folder.root()))
            .await;
        assert_eq!(fixture.open_url(&issued.relative_url).await.path, target);
    }
}

#[tokio::test]
async fn rejects_a_draft_media_path_swapped_after_workspace_containment_validation() {
    let mut fixture = fixture();
    let folder = Folder::new();
    let root = folder.directory("workspace");
    let path = folder.write("workspace/video.mp4", "workspace video");
    let outside = folder.write("outside.mp4", "outside video");
    let swapped_path = path.clone();
    fixture.with_file_system(swapping_after_stat(&path, move || {
        std::fs::remove_file(&swapped_path).unwrap();
        symlink(outside, swapped_path);
    }));
    let request = input_in(draft(&root, "video.mp4"), &root);
    assert_eq!(
        fixture.refuse_tag(request).await,
        "AssetWorkspaceAssetNotFoundError"
    );
    assert!(std::fs::symlink_metadata(path).unwrap().is_symlink());
}

#[tokio::test]
async fn rejects_non_previewable_files_disguised_targets_and_directories() {
    let fixture = fixture();
    let folder = Folder::new();
    for name in [
        "report.md",
        "secret.txt",
        "secret.%70ng",
        "secret.png#private.txt",
    ] {
        let path = folder.write(name, "not media");
        assert_eq!(
            fixture.refuse_tag(input(media(path))).await,
            "AssetPreviewTypeValidationError"
        );
    }
    symlink(folder.join("secret.txt"), folder.join("disguised.png"));
    assert_eq!(
        fixture
            .refuse_tag(input(media(folder.text("disguised.png"))))
            .await,
        "AssetPreviewTypeValidationError"
    );
    let directory = folder.directory("directory.png");
    assert_eq!(
        fixture.refuse_tag(input(media(directory))).await,
        "AssetWorkspaceAssetNotFoundError"
    );
}

#[tokio::test]
async fn serves_a_linked_workspace_file_only_while_its_target_is_previewable() {
    let fixture = fixture();
    let folder = Folder::new();
    let page = folder.write("page.xhtml", "<html/>");
    let real = folder.write("real.pdf", "%PDF-1.4");
    let link = folder.join("report.pdf");
    let request = || input_in(workspace("report.pdf"), &folder.root());

    symlink(&page, &link);
    assert_eq!(
        fixture.refuse_tag(request()).await,
        "AssetPreviewTypeValidationError"
    );

    std::fs::remove_file(&link).unwrap();
    symlink(&real, &link);
    let issued = fixture.issue(request()).await;
    assert_eq!(fixture.open_url(&issued.relative_url).await.path, real);

    std::fs::remove_file(&link).unwrap();
    symlink(&page, &link);
    assert!(fixture.open(&issued.relative_url).await.is_none());
}

#[tokio::test]
async fn does_not_issue_urls_for_server_state_files() {
    let fixture = fixture();
    let base = &fixture.base;
    let state_dir = base.text("userdata");
    let state_file = base.write("userdata/secrets/example.bin", [7; 32]);
    let database = base.write("userdata/statev2.sqlite", "SQLite format 3");
    let folder = Folder::new();
    let alias = folder.text("alias");
    symlink(&state_file, &alias);
    for resource in [
        media_download(&state_file),
        media_download(alias),
        media_download(format!("{state_dir}/secrets/../secrets/example.bin")),
        media(database),
        draft(&state_dir, "statev2.sqlite"),
        draft_download(&state_dir, "statev2.sqlite"),
    ] {
        assert_eq!(
            fixture.refuse_tag(input(resource)).await,
            "AssetWorkspaceAssetNotFoundError"
        );
    }

    let icon = base.text("icon.png");
    symlink(&state_file, &icon);
    base.write("page.html", "<img src=\"icon.png\">");
    let page = fixture.issue(input(draft(&base.root(), "page.html"))).await;
    let page_token = parts(&page.relative_url).0;
    assert!(fixture.is_refused(page_token, "icon.png").await);
    let request = IssueAssetUrlInput {
        project_favicon_path: Some(icon),
        ..input(favicon(&folder.root()))
    };
    assert_eq!(
        fixture.refuse_tag(request).await,
        "AssetProjectFaviconNotFoundError"
    );
}

#[tokio::test]
async fn binds_media_urls_to_the_canonical_target_and_rejects_symlink_substitution() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("actual.svg", "<svg/>");
    let replacement = folder.write("other.svg", "<svg>private</svg>");
    let alias = folder.text("alias.png");
    symlink(&path, &alias);
    let issued = fixture.issue(input(media(&alias))).await;
    let opened = fixture.open_url(&issued.relative_url).await;
    assert_eq!(opened.path, path);
    assert_eq!(opened.mime_type.as_deref(), Some("image/svg+xml"));

    std::fs::remove_file(&alias).unwrap();
    symlink(&replacement, &alias);
    assert_eq!(fixture.open_url(&issued.relative_url).await.path, path);

    std::fs::remove_file(&path).unwrap();
    symlink(&replacement, &path);
    assert!(fixture.open(&issued.relative_url).await.is_none());
}

#[tokio::test]
async fn keeps_full_and_partial_responses_bound_to_the_file_opened_during_resolution() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("recording.mp4", "0123456789");
    let saved = folder.text("saved.mp4");
    let secret = folder.write("secret.txt", "private information");
    let issued = fixture.issue(input(media(&path))).await;
    for (offset, length, expected) in [(0, 10, "0123456789"), (2, 4, "2345")] {
        let asset = fixture.open_url(&issued.relative_url).await;
        std::fs::rename(&path, &saved).unwrap();
        symlink(&secret, &path);
        assert_eq!(asset.file.as_ref().unwrap().info.size, 10);
        assert_eq!(read_opened(&asset, offset, length).await, expected);
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&saved, &path).unwrap();
    }
}

#[tokio::test]
async fn rejects_a_symlink_swapped_in_after_canonical_validation_but_before_open() {
    let mut fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("recording.mp4", "video");
    let secret = folder.write("secret.txt", "secret");
    let issued = fixture.issue(input(media(&path))).await;
    let swapped_path = path.clone();
    fixture.with_file_system(swapping_after_stat(&path, move || {
        std::fs::remove_file(&swapped_path).unwrap();
        symlink(secret, swapped_path);
    }));
    assert!(fixture.open(&issued.relative_url).await.is_none());
    assert!(std::fs::symlink_metadata(path).unwrap().is_symlink());
}

#[tokio::test]
async fn rejects_an_ancestor_symlink_race_even_when_canonical_path_rechecks_would_pass() {
    let mut fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("public/recording.mp4", "public video");
    folder.write("private/recording.mp4", "private video");
    let issued = fixture.issue(input(media(&path))).await;
    let [public, private, saved] = ["public", "private", "saved"].map(|name| folder.join(name));
    let swap = once_after(path.clone(), move || {
        std::fs::rename(&public, saved).unwrap();
        symlink(private, public);
    });
    let AssetFileSystem { real_path, is_file } = AssetFileSystem::node();
    fixture.with_file_system(AssetFileSystem {
        real_path: Box::new(move |path| {
            let canonical = real_path(path);
            swap(path);
            canonical
        }),
        is_file,
    });
    assert!(fixture.open(&issued.relative_url).await.is_none());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "private video");
}

#[tokio::test]
async fn validates_canonical_preview_dependency_paths() {
    let fixture = fixture();
    let folder = Folder::new();
    let page = folder.write("report.html", "<!doctype html>");
    let css = folder.write("report.css", "fixture");
    folder.write(".internal.css", "fixture");
    folder.write("notes.txt", "fixture");
    symlink(&css, folder.join("theme.css"));
    symlink(folder.join(".internal.css"), folder.join("internal.css"));
    symlink(folder.join("notes.txt"), folder.join("notes.css"));

    let issued = fixture
        .issue(input_in(workspace(page), &folder.root()))
        .await;
    let token = parts(&issued.relative_url).0;
    let theme = fixture.open_file(token, "theme.css").await.unwrap();
    assert_eq!(theme.path, css);
    assert!(fixture.is_refused(token, "internal.css").await);
    assert!(fixture.is_refused(token, "notes.css").await);
}

#[tokio::test]
async fn validates_canonical_sibling_assets_for_previews_in_dot_prefixed_folders() {
    let fixture = fixture();
    let folder = Folder::new();
    let page = folder.write(".reports/report.html", "<!doctype html>");
    let issued = fixture
        .issue(input_in(workspace(page), &folder.root()))
        .await;
    let token = parts(&issued.relative_url).0;
    for (name, target, allowed) in [
        ("linked.css", ".secret/key.css", false),
        ("inner.css", ".reports/.cache/hidden.css", false),
        ("shared.css", "shared.css", true),
    ] {
        let target = folder.write(target, "fixture");
        symlink(&target, folder.join(".reports").join(name));
        let opened = fixture.open_file(token, name).await;
        assert_eq!(
            opened.map(|file| (file.path, file.render_intent)),
            allowed.then_some((target, Some(RenderIntent::FilePreview))),
            "{name}"
        );
    }
}

#[tokio::test]
async fn reports_image_attachment_dimensions_when_the_attachments_directory_is_a_symlink() {
    let mut fixture = fixture();
    let folder = Folder::new();
    let attachment_id = "thread-1-00000000-0000-4000-8000-000000000041";
    folder.write(&format!("real/{attachment_id}.png"), screenshot_png());
    symlink(folder.join("real"), folder.join("linked"));
    fixture.access.attachments_dir = folder.text("linked");
    let request = input(resource(
        json!({ "_tag": "attachment", "attachmentId": attachment_id }),
    ));
    assert_eq!(
        fixture.issue(request).await.image_dimensions,
        SCREENSHOT_DIMENSIONS
    );
}

#[tokio::test]
async fn refuses_a_favicon_link_whose_target_is_not_an_image() {
    let fixture = fixture();
    let (folder, pictures) = (Folder::new(), Folder::new());
    let page = folder.write("page.xhtml", "<html/>");
    let real = folder.write("real.svg", "<svg/>");
    for (link, is_outside) in [
        (folder.text("favicon.svg"), false),
        (pictures.text("custom.svg"), true),
    ] {
        let request = || IssueAssetUrlInput {
            project_favicon_path: is_outside.then(|| link.clone()),
            ..input(favicon(&folder.root()))
        };
        symlink(&page, &link);
        assert_eq!(
            fixture.refuse_tag(request()).await,
            "AssetPreviewTypeValidationError"
        );

        std::fs::remove_file(&link).unwrap();
        symlink(&real, &link);
        let issued = fixture.issue(request()).await;
        assert_eq!(fixture.open_url(&issued.relative_url).await.path, real);

        std::fs::remove_file(&link).unwrap();
        symlink(&page, &link);
        // An outside icon's URL names its target, so repointing the link cannot change it.
        assert_eq!(
            fixture.open(&issued.relative_url).await.is_some(),
            is_outside
        );
        std::fs::remove_file(&link).unwrap();
    }
}
