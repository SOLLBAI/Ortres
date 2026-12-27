//! `media-file` and `draft-workspace-file`: files a thread shows from anywhere on the host.

use pretty_assertions::assert_eq;

use super::*;
use crate::assets::media_file::RealPathError;

#[tokio::test]
async fn issues_exact_urls_for_media_and_browser_documents_outside_the_workspace() {
    let fixture = fixture();
    let (root, outside) = (Folder::new(), Folder::new());
    for (name, mime_type) in [
        ("screenshot.png", "image/png"),
        ("recording.mp4", "video/mp4"),
        ("recording.webm", "video/webm"),
        ("report.html", "text/html"),
        ("report.pdf", "application/pdf"),
        ("notes.odt", "application/vnd.oasis.opendocument.text"),
        (
            "budget.ods",
            "application/vnd.oasis.opendocument.spreadsheet",
        ),
        (
            "slides.odp",
            "application/vnd.oasis.opendocument.presentation",
        ),
        ("notes.rtf", "application/rtf"),
        ("book.epub", "application/epub+zip"),
        ("analysis.ipynb", "application/x-ipynb+json"),
        ("tone.wav", "audio/wav"),
        ("tone.webm-audio", "audio/webm"),
        ("archive.zip", "application/zip"),
        ("archive.jar", "application/java-archive"),
        ("archive.tar", "application/x-tar"),
        ("archive.gz", "application/gzip"),
        ("archive.tgz", "application/gzip"),
        ("data.sqlite", "application/vnd.sqlite3"),
        ("data.sqlite3", "application/vnd.sqlite3"),
        ("data.db", "application/vnd.sqlite3"),
    ] {
        let path = outside.write(name, "media");
        let issued = fixture.issue(input_in(media(&path), &root.root())).await;
        let (token, url_name) = parts(&issued.relative_url);
        let asset = fixture.open_file(token, url_name).await.unwrap();
        assert_eq!(asset.path, path);
        assert_eq!(asset.mime_type.as_deref(), Some(mime_type));
        outside.write("sibling.png", "private sibling");
        assert!(fixture.is_refused(token, "sibling.png").await || name == "sibling.png");
        assert!(fixture.is_refused(token, &format!("../{name}")).await);
        assert!(fixture.is_refused(&format!("{token}tampered"), name).await);
    }
}

#[tokio::test]
async fn downloads_any_linked_file_with_the_same_exact_file_identity_checks_as_media() {
    let fixture = fixture();
    let (root, outside) = (Folder::new(), Folder::new());
    for name in [
        "data.csv",
        "report.docx",
        "sheet.xlsx",
        "slides.pptx",
        "archive.zip",
        "no-extension",
    ] {
        for (folder, is_draft) in [
            (&root, false),
            (&outside, false),
            (&root, true),
            (&outside, true),
        ] {
            let path = folder.write(name, "shared file bytes");
            let requested = if std::ptr::eq(folder, &root) {
                name
            } else {
                path.as_str()
            };
            let resource = if is_draft {
                draft_download(&root.root(), requested)
            } else {
                media_download(requested)
            };
            let issued = fixture.issue(input_in(resource, &root.root())).await;
            let (token, url_name) = parts(&issued.relative_url);
            let asset = fixture.open_file(token, url_name).await.unwrap();
            assert!(asset.download);
            assert_eq!(asset.file_name.as_deref(), Some(name));
            assert_eq!(asset.mime_type.as_deref(), Some("application/octet-stream"));
            assert_eq!(read_whole(&asset).await, "shared file bytes");
            drop(asset);
            assert!(fixture.is_refused(token, "sibling.docx").await);
            assert!(fixture.is_refused(token, &format!("../{name}")).await);
            assert!(fixture.is_refused(&format!("{token}tampered"), name).await);
            std::fs::rename(&path, format!("{path}.original")).unwrap();
            folder.write(name, "replacement bytes");
            assert!(fixture.is_refused(token, name).await);
        }
    }
    assert_eq!(
        fixture.refuse_tag(input(media_download(root.root()))).await,
        "AssetWorkspaceAssetNotFoundError"
    );
}

#[tokio::test]
async fn resolves_relative_media_paths_from_the_thread_workspace_including_outside_it() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.directory("workspace");
    for (relative_path, file) in [
        ("screenshot.png", "workspace/screenshot.png"),
        ("../recording.mp4", "recording.mp4"),
    ] {
        let path = folder.write(file, "media");
        let issued = fixture.issue(input_in(media(relative_path), &root)).await;
        assert_eq!(fixture.open_url(&issued.relative_url).await.path, path);
    }
}

#[tokio::test]
async fn previews_draft_audio_and_video_from_relative_workspace_paths() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.root();
    for (name, mime_type, other) in [
        ("video.mp4", "video/mp4", "audio.wav"),
        ("audio.wav", "audio/wav", "video.mp4"),
    ] {
        let path = folder.write(name, "media bytes");
        let issued = fixture.issue(input_in(draft(&root, name), &root)).await;
        assert!(issued.file_revision.is_some());
        let (token, url_name) = parts(&issued.relative_url);
        let asset = fixture.open_file(token, url_name).await.unwrap();
        assert_eq!(asset.path, path);
        assert_eq!(asset.mime_type.as_deref(), Some(mime_type));
        assert_eq!(read_whole(&asset).await, "media bytes");
        assert_eq!(read_opened(&asset, 2, 4).await, "dia ");
        assert!(fixture.is_refused(token, other).await);
        assert!(fixture.is_refused(token, &format!("../{name}")).await);
        assert!(fixture.is_refused(&format!("{token}tampered"), name).await);
    }
}

#[tokio::test]
async fn rejects_draft_media_escapes_and_disallowed_types_without_enabling_non_draft_media() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.directory("workspace");
    for name in ["video.mp4", "audio.wav", "secret.txt"] {
        folder.write(&format!("workspace/{name}"), "workspace bytes");
        folder.write(name, "outside bytes");
    }
    for (requested_path, tag) in [
        ("../video.mp4", "AssetWorkspacePathValidationError"),
        ("../audio.wav", "AssetWorkspacePathValidationError"),
        ("secret.txt", "AssetPreviewTypeValidationError"),
    ] {
        let request = input_in(draft(&root, requested_path), &root);
        assert_eq!(fixture.refuse_tag(request).await, tag);
    }
    for name in ["video.mp4", "audio.wav"] {
        assert_eq!(
            fixture.refuse_tag(input_in(workspace(name), &root)).await,
            "AssetPreviewTypeValidationError"
        );
    }
}

async fn resolves_home_relative_paths(resource: impl Fn(&str, &str) -> AssetResource) {
    let mut fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("var/home/alice/Downloads/repro.mp4", "recording bytes");
    fixture.access.home = folder.text("var/home/alice");
    for workspace_root in [
        Some(folder.directory("var/home/alice/project")),
        Some(folder.directory("srv/project")),
        None,
    ] {
        let cwd = workspace_root.clone().unwrap_or_else(|| folder.root());
        for requested_path in ["~/Downloads/repro.mp4", "~\\Downloads/repro.mp4"] {
            let issued = fixture
                .issue(IssueAssetUrlInput {
                    workspace_root: workspace_root.clone(),
                    ..input(resource(&cwd, requested_path))
                })
                .await;
            let asset = fixture.open_url(&issued.relative_url).await;
            assert_eq!(asset.path, path);
            assert_eq!(asset.mime_type.as_deref(), Some("video/mp4"));
            assert_eq!(read_whole(&asset).await, "recording bytes");
        }
    }
}

#[tokio::test]
async fn resolves_home_relative_media_file_paths_independently_of_the_workspace() {
    resolves_home_relative_paths(|_, path| media(path)).await;
}

#[tokio::test]
async fn resolves_home_relative_draft_workspace_file_paths_independently_of_the_workspace() {
    resolves_home_relative_paths(|cwd, path| draft(cwd, path)).await;
}

async fn opens_the_same_screenshot(fixture: &Fixture, requested: &str, root: &str, path: &str) {
    for resource in [media(requested), draft(root, requested)] {
        let issued = fixture.issue(input_in(resource, root)).await;
        assert_eq!(issued.image_dimensions, SCREENSHOT_DIMENSIONS);
        let asset = fixture.open_url(&issued.relative_url).await;
        assert_eq!(asset.path, path);
        assert_eq!(asset.mime_type.as_deref(), Some("image/png"));
    }
}

// A Windows host never asks `wslpath`.
#[cfg(unix)]
#[tokio::test]
async fn resolves_a_windows_drive_media_path_under_wsl_to_where_wslpath_mounts_it() {
    let mut fixture = fixture();
    let (mounts, workspace_folder) = (Folder::new(), Folder::new());
    let path = mounts.write("c/Users/me/Pictures/shot.png", screenshot_png());
    let mount_root = mounts.root();
    fixture.access.to_host_drive_path = Arc::new(move |path| match path.strip_prefix("C:\\") {
        Some(rest) => format!("{mount_root}/c/{}", rest.replace('\\', "/")),
        None => path.to_owned(),
    });
    let requested = "C:\\Users\\me\\Pictures\\shot.png";
    opens_the_same_screenshot(&fixture, requested, &workspace_folder.root(), &path).await;
}

// Agents on Windows copy paths from Git Bash, which prints `C:\x` as `/c/x`; only Windows reads it so.
#[cfg(windows)]
#[tokio::test]
async fn resolves_a_git_bash_drive_media_path_on_windows() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("shot.png", screenshot_png());
    let requested = format!(
        "/{}{}",
        path[..1].to_lowercase(),
        path[2..].replace('\\', "/")
    );
    opens_the_same_screenshot(&fixture, &requested, &folder.root(), &path).await;
}

/// Windows opens `notes.txt` for `notes.txt.` unless the path is in its `\\?\` form, and any letter
/// case. Node uses that form and signs the name the folder has.
#[cfg(windows)]
#[tokio::test]
async fn signs_the_name_windows_has_for_a_file() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("Shot.png", screenshot_png());
    let issued = fixture.issue(input(media(path.to_uppercase()))).await;
    assert_eq!(parts(&issued.relative_url).1, "Shot.png");
    let dotted = input(media_download(format!("{path}.")));
    assert_eq!(
        fixture.refuse_tag(dotted).await,
        "AssetWorkspaceAssetNotFoundError"
    );
}

// Resolving `file://attacker.test/share/cat.jpg` from an agent's markdown sent the Windows user's
// NTLM credentials to attacker.test.
#[tokio::test]
async fn never_resolves_a_network_media_path_outside_the_thread_s_project() {
    let mut fixture = fixture();
    let resolved = Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls = Arc::clone(&resolved);
    fixture.with_file_system(AssetFileSystem {
        real_path: Box::new(move |path| {
            calls.lock().unwrap().push(path.to_owned());
            Err(RealPathError {
                syscall: "lstat",
                path: path.to_owned(),
                cause: std::io::ErrorKind::NotFound.into(),
            })
        }),
        ..AssetFileSystem::node()
    });
    let share = "//nas.test/share/project";
    let shared_file = format!("{share}/a.png");
    for resource in [
        media("//attacker.test/s/a.png"),
        draft(share, "//attacker.test/s/a.png"),
        media("//nas.test/share/project/../private/a.png"),
        media("//nas.test/share/projects/a.png"),
        media(&shared_file),
    ] {
        assert_eq!(
            fixture.refuse_tag(input_in(resource, share)).await,
            "AssetWorkspaceAssetNotFoundError"
        );
    }
    assert_eq!(
        *resolved.lock().unwrap(),
        [crate::workspace_paths::path_resolve(&[&shared_file])]
    );
}

#[tokio::test]
async fn versions_media_by_file_changes_rather_than_by_re_signing() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("recording.mp4", "original");
    set_modified(&path, 1_000);
    let issue = || fixture.issue(input(media(&path)));
    let original = issue().await;
    assert!(original.file_revision.is_some());

    fixture.later(60_000);
    let renewed = issue().await;
    assert_ne!(renewed.relative_url, original.relative_url);
    assert_eq!(renewed.file_revision, original.file_revision);

    folder.write("recording.mp4", "modified");
    set_modified(&path, 2_000);
    let edited = issue().await;
    assert_ne!(edited.file_revision, original.file_revision);

    let replacement = folder.write("replacement.mp4", "modified");
    set_modified(&replacement, 2_000);
    std::fs::rename(&replacement, &path).unwrap();
    assert_ne!(issue().await.file_revision, edited.file_revision);
}

#[tokio::test]
async fn keeps_in_place_edits_readable_but_requires_a_new_url_after_atomic_replacement() {
    let fixture = fixture();
    let folder = Folder::new();
    let path = folder.write("recording.mp4", "original");
    let original = fixture.issue(input(media(&path))).await;
    folder.write("recording.mp4", "in-place edit");
    let edited = fixture.open_url(&original.relative_url).await;
    assert_eq!(read_whole(&edited).await, "in-place edit");
    drop(edited);

    let replacement = folder.write("replacement.mp4", "replacement");
    std::fs::rename(&replacement, &path).unwrap();
    assert!(fixture.open(&original.relative_url).await.is_none());

    let renewed = fixture.issue(input(media(&path))).await;
    let asset = fixture.open_url(&renewed.relative_url).await;
    assert_eq!(read_whole(&asset).await, "replacement");
    drop(asset);
    std::fs::remove_file(&path).unwrap();
    assert!(fixture.open(&renewed.relative_url).await.is_none());
}
