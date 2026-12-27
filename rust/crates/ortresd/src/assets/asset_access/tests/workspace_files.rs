//! `workspace-file`: pages with the files they ask for, and single documents.

use std::collections::HashSet;

use pretty_assertions::assert_eq;

use super::*;
use crate::assets::workspace_preview_revisions::MAX_TRACKED_FILES_PER_DOCUMENT;

#[tokio::test]
async fn issues_workspace_urls_that_resolve_the_entry_file_and_sibling_assets() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.root();
    let page = folder.write(
        "report.html",
        "<link rel=\"stylesheet\" href=\"report.css\">",
    );
    folder.write("report.css", "body { color: red; }");
    folder.write(".env", "SECRET=value");

    let issued = fixture.issue(input_in(workspace(&page), &root)).await;
    let token = parts(&issued.relative_url).0;
    let preview = |path: String| Some((path, Some(RenderIntent::FilePreview)));
    let open = async |token: &str, name: &str| {
        let opened = fixture.open_file(token, name).await;
        opened.map(|file| (file.path, file.render_intent))
    };
    assert_eq!(open(token, "report.html").await, preview(page.clone()));
    assert_eq!(
        open(token, "report.css").await,
        preview(folder.text("report.css"))
    );
    for name in ["clips/clip.mp4", "clips/clip.webm", "clips/clip.mp3"] {
        let path = folder.write(name, "media bytes");
        assert_eq!(open(token, name).await, preview(path));
    }
    let page_urls = async || {
        let mut tokens = Vec::new();
        for resource in [workspace(&page), draft(&root, "report.html")] {
            let issued = fixture.issue(input_in(resource, &root)).await;
            tokens.push(parts(&issued.relative_url).0.to_owned());
        }
        tokens
    };
    for extension in ["otf", "ttf", "woff", "woff2"] {
        let name = format!("preview.{extension}");
        let path = folder.write(&name, "font bytes");
        for token in page_urls().await {
            assert_eq!(open(&token, &name).await, preview(path.clone()));
        }
    }
    assert!(fixture.is_refused(token, "../secret.txt").await);
    assert!(fixture.is_refused(token, ".env").await);
    assert!(
        fixture
            .is_refused(&format!("{token}tampered"), "report.html")
            .await
    );

    let dot_page = folder.write(".reports/report.html", "<h1>Quarterly report</h1>");
    let dot_css = folder.write(".reports/report.css", "body { color: red; }");
    folder.write(".reports/.cache/hidden.css", "");
    let dot_url = fixture.issue(input_in(workspace(&dot_page), &root)).await;
    let dot_token = parts(&dot_url.relative_url).0;
    assert_eq!(open(dot_token, "report.html").await, preview(dot_page));
    assert_eq!(open(dot_token, "report.css").await, preview(dot_css));
    assert!(fixture.is_refused(dot_token, ".cache/hidden.css").await);

    for extension in [
        "odt", "ods", "odp", "rtf", "epub", "ipynb", "zip", "jar", "tar", "gz", "tgz", "sqlite",
        "sqlite3", "db", "docx", "xlsx", "pptx", "bmp", "heic", "tif", "tiff", "weba", "mmd",
        "mermaid",
    ] {
        let name = format!("private.{extension}");
        folder.write(&name, "private sibling");
        for token in page_urls().await {
            assert!(fixture.is_refused(&token, &name).await, "{name}");
        }
    }
}

#[tokio::test]
async fn moves_an_html_preview_s_revision_only_for_the_page_and_the_files_it_requested() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.root();
    // Coarse kernel clocks can stamp two quick same-size writes alike, so each edit gets its own
    // mtime.
    let edited_at = std::cell::Cell::new(1_000);
    let write = |name: &str, contents: &str| {
        let path = folder.write(&format!("pages/{name}"), contents);
        edited_at.set(edited_at.get() + 1);
        set_modified(&path, edited_at.get());
    };
    write(
        "a.html",
        "<link rel=\"stylesheet\" href=\"a.css\"><script src=\"late.js\"></script>",
    );
    write("a.css", "body { color: red; }");
    write("b.html", "<h1>b</h1>");
    let mint = |name: &str| {
        let page = folder.text(&format!("pages/{name}"));
        fixture.issue(input_in(workspace(page), &root))
    };
    let load = async |name: &str, requests: &[String]| {
        let issued = mint(name).await;
        for request in requests {
            let token = parts(&issued.relative_url).0;
            let _ = fixture.access.resolve_asset(token, request).await;
        }
    };
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    let revisions = async || {
        [
            mint("a.html").await.file_revision,
            mint("b.html").await.file_revision,
        ]
    };

    // Two tabs each load a page; a.html also asks for a script that does not exist yet.
    let opened = revisions().await;
    assert!(opened[0].is_some());
    assert_ne!(opened[1], opened[0]);
    load("a.html", &names(&["a.html", "a.css", "late.js"])).await;
    load("b.html", &names(&["b.html"])).await;
    assert_eq!(revisions().await, opened);

    // Files no page asked for leave both previews alone.
    write("unrelated.css", "p {}");
    folder.write("notes.md", "notes");
    assert_eq!(revisions().await, opened);

    // An edit to one page leaves the page beside it alone.
    write("b.html", "<h1>B</h1>");
    let after_page_edit = revisions().await;
    assert_eq!(after_page_edit[0], opened[0]);
    assert_ne!(after_page_edit[1], opened[1]);

    // A same-size edit to a requested stylesheet reloads only the page that uses it.
    write("a.css", "body { color: blue }");
    let after_style_edit = revisions().await;
    assert_ne!(after_style_edit[0], after_page_edit[0]);
    assert_eq!(after_style_edit[1], after_page_edit[1]);

    // So does a requested file that appears, and one that goes away.
    write("late.js", "document.title = 'late';");
    let after_create = revisions().await;
    assert_ne!(after_create[0], after_style_edit[0]);
    std::fs::remove_file(folder.join("pages/a.css")).unwrap();
    let after_remove = revisions().await;
    assert_ne!(after_remove[0], after_create[0]);
    assert_eq!(after_remove[1], after_page_edit[1]);

    // Overlapping mints after one edit agree, so the edit reloads the page once.
    write("late.js", "document.title = 'later';");
    let overlapping: Vec<_> = futures::future::join_all((0..8).map(|_| mint("a.html")))
        .await
        .into_iter()
        .map(|minted| minted.file_revision)
        .collect();
    assert_eq!(overlapping.iter().collect::<HashSet<_>>().len(), 1);
    assert_ne!(overlapping[0], after_remove[0]);

    // A page that loads more files than are tracked falls back to the client's own reloads.
    let chunks: Vec<_> = (0..MAX_TRACKED_FILES_PER_DOCUMENT)
        .map(|index| format!("chunk-{index}.js"))
        .collect();
    load("b.html", &chunks).await;
    assert_eq!(mint("b.html").await.file_revision, None);
    assert_eq!(mint("a.html").await.file_revision, overlapping[0]);
}

#[cfg(windows)]
#[tokio::test]
async fn a_short_name_opens_no_hidden_folder() {
    let fixture = fixture();
    let folder = Folder::new();
    let page = folder.write("index.html", "<h1>Page</h1>");
    folder.write(".ssh/key.css", "secret");
    // Not every drive makes short names; GitHub's does.
    if !folder.join("SSH~1").exists() && std::env::var_os("CI").is_none() {
        return;
    }
    assert!(folder.join("SSH~1/key.css").exists());
    let issued = fixture
        .issue(input_in(workspace(page), &folder.root()))
        .await;
    let token = parts(&issued.relative_url).0;
    assert!(fixture.is_refused(token, "SSH~1/key.css").await);
}

/// On Windows, only looking at `\\host\share` signs in to that host.
#[tokio::test]
async fn a_page_cannot_have_a_file_outside_its_project_watched() {
    let fixture = fixture();
    let (folder, outside) = (Folder::new(), Folder::new());
    let page = folder.write("index.html", "<h1>Page</h1>");
    let style = outside.write("x.css", "body { color: red; }");
    set_modified(&style, 1_000);
    let mint = || fixture.issue(input_in(workspace(&page), &folder.root()));
    let opened = mint().await;
    let encoded = style.replace('\\', "%5C").replace('/', "%2F");
    let token = parts(&opened.relative_url).0;
    assert!(fixture.is_refused(token, &encoded).await);
    assert_eq!(mint().await.file_revision, opened.file_revision);
    outside.write("x.css", "body { color: blue }");
    set_modified(&style, 2_000);
    assert_eq!(mint().await.file_revision, opened.file_revision);
}

#[tokio::test]
async fn rejects_workspace_files_outside_the_authorized_root() {
    let fixture = fixture();
    let (folder, outside) = (Folder::new(), Folder::new());
    let page = outside.write("report.html", "<p>outside</p>");
    let error = fixture
        .refuse(input_in(workspace(&page), &folder.root()))
        .await;
    assert_eq!(
        error.message(),
        "Workspace file path must be relative to the project root."
    );
    let encoded = error.to_value();
    assert_eq!(encoded["_tag"], "AssetWorkspacePathValidationError");
    assert_eq!(
        encoded["resource"],
        json!({ "_tag": "workspace-file", "threadId": "thread-1", "path": page })
    );
    assert_eq!(encoded["cause"]["name"], "WorkspacePathOutsideRootError");
}

#[tokio::test]
async fn issues_exact_workspace_urls_for_every_non_html_preview() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.root();
    folder.write("assets/private.docx", "private document");
    for extension in [
        "pdf", "odt", "ods", "odp", "rtf", "epub", "ipynb", "png", "bmp", "heic", "tif", "tiff",
        "docx", "xlsx", "pptx", "ttf", "otf", "woff", "woff2", "zip", "jar", "tar", "gz", "tgz",
        "sqlite", "sqlite3", "db",
    ] {
        let name = format!("preview.{extension}");
        let path = folder.write(&format!("assets/{name}"), "preview");
        let sibling = format!("other.{extension}");
        folder.write(&format!("assets/{sibling}"), "private sibling");
        for resource in [workspace(&path), draft(&root, format!("assets/{name}"))] {
            let issued = fixture.issue(input_in(resource, &root)).await;
            let token = parts(&issued.relative_url).0;
            let opened = fixture.open_file(token, &name).await.unwrap();
            assert_eq!(opened.path, path);
            assert_eq!(opened.render_intent, None);
            assert_eq!(opened.mime_type, None);
            assert!(fixture.is_refused(token, &sibling).await);
            assert!(fixture.is_refused(token, "private.docx").await);
            assert!(fixture.is_refused(token, &format!("../{name}")).await);
        }
    }
}

#[tokio::test]
async fn previews_workspace_files_with_literal_fragment_characters_in_their_paths() {
    let fixture = fixture();
    let folder = Folder::new();
    let root = folder.root();
    for name in [
        "icon#v2.png",
        "report#draft.pdf",
        "report.docx",
        "workbook.xlsx",
        "slides.pptx",
        "notes.odt",
        "budget.ods",
        "slides.odp",
        "notes.rtf",
        "book.epub",
        "analysis.ipynb",
        "specimen.ttf",
        "specimen.otf",
        "specimen.woff",
        "specimen.woff2",
        "image.bmp",
        "image.heic",
        "image.tif",
        "image.tiff",
    ] {
        let path = folder.write(&format!("assets#archive/{name}"), "preview fixture");
        let issued = fixture.issue(input_in(workspace(&path), &root)).await;
        let token = parts(&issued.relative_url).0;
        assert_eq!(fixture.open_file(token, name).await.unwrap().path, path);
        assert_eq!(fixture.open_url(&issued.relative_url).await.path, path);
        if name.ends_with(".png") {
            assert!(fixture.is_refused(token, "other.png").await);
        }
    }
    let disguised = folder.write("image.png#notes.txt", "not an image");
    assert_eq!(
        fixture
            .refuse_tag(input_in(workspace(disguised), &root))
            .await,
        "AssetPreviewTypeValidationError"
    );
}
