#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `serve`: what ortresd answers itself and what it leaves to Node.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, StatusCode};
use ortres_fs::metadata::ServerDirs;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Algorithm, Rest, negotiate, serve};
use crate::assets::asset_access::contracts::AssetResource;
use crate::assets::asset_access::issue_asset_url::IssueAssetUrlInput;
use crate::assets::asset_access::resolve_canonical_file::{AssetFileSystem, AssetFiles};
use crate::assets::asset_access::{AssetAccess, GetTurnItem};
use crate::assets::{asset_signer, native_app_icon_resolver, workspace_preview_revisions};
use crate::auth_server_secret_store::SecretStoreError;
use crate::auth_utils::base64_url_encode;
use crate::project::project_favicon_resolver::ProjectFaviconResolver;
use crate::project::t3_project_file_loader;
use crate::source_control::source_control_definitions::source_control_definitions;

const NOW: i64 = 1_800_000_000_000;

struct Fixture {
    root: String,
    now: Arc<AtomicI64>,
    access: AssetAccess,
    _directory: TempDir,
}

fn text(path: impl AsRef<Path>) -> String {
    path.as_ref().to_str().unwrap().to_owned()
}

fn fixture() -> Fixture {
    // Not `tempdir()`, whose name starts with a dot.
    let directory = tempfile::Builder::new()
        .prefix("t3-asset-route-")
        .tempdir()
        .unwrap();
    let root = (AssetFileSystem::node().real_path)(&text(directory.path())).unwrap();
    let base = Path::new(&root);
    let folder = |name: &str| {
        let path = base.join(name);
        std::fs::create_dir_all(&path).unwrap();
        text(path)
    };
    folder("project");
    let state_dir = base.join("userdata");
    let home = folder("home");
    let now = Arc::new(AtomicI64::new(NOW));
    let clock = Arc::clone(&now);
    let get_turn_item: GetTurnItem = Arc::new(|_, item_id| {
        Box::pin(async move {
            if item_id == "unread" {
                return Err(json!({ "name": "Error", "message": "The turn item was not read." }));
            }
            Ok(None)
        })
    });
    let access = AssetAccess {
        attachments_dir: folder("userdata/attachments"),
        environment_themes_dir: folder("userdata/themes"),
        home: home.clone(),
        files: Arc::new(AssetFiles {
            file_system: AssetFileSystem::node(),
            server_dirs: ServerDirs {
                secrets_dir: state_dir.join("secrets"),
                mtls_dir: state_dir.join("mtls"),
                state_dir,
            },
        }),
        signer: asset_signer::layer(|_, length| Ok(vec![7; length])),
        favicon_resolver: Arc::new(ProjectFaviconResolver::make(
            home.clone(),
            t3_project_file_loader::make(),
        )),
        native_app_icon_resolver: Arc::new(native_app_icon_resolver::make(
            "test".to_owned(),
            home,
            base.join("cache"),
            Arc::new(|_, _| Box::pin(async { Err("no commands in tests".to_owned()) })),
        )),
        preview_revisions: Arc::new(workspace_preview_revisions::make()),
        source_control_definitions: Arc::new(source_control_definitions().unwrap()),
        get_turn_item,
        to_host_drive_path: Arc::new(ortres_fs::metadata::to_host_drive_path),
        now_ms: Arc::new(move || clock.load(Ordering::SeqCst)),
    };
    Fixture {
        root,
        now,
        access,
        _directory: directory,
    }
}

impl Fixture {
    fn write(&self, path: &str, contents: &str) -> String {
        let file = Path::new(&self.root).join(path);
        std::fs::write(&file, contents).unwrap();
        text(file)
    }

    async fn issue(&self, resource: Value) -> String {
        let input = IssueAssetUrlInput {
            resource: AssetResource::decode(&resource).unwrap(),
            workspace_root: Some(text(Path::new(&self.root).join("project"))),
            project_favicon_path: None,
            project_checkout: None,
        };
        let issued = self.access.issue_asset_url(input).await.unwrap();
        issued.relative_url
    }

    /// The URL of a page in the project, issued by this process.
    async fn page_url(&self) -> String {
        self.write("project/page.html", "<p>page</p>");
        self.issue(json!({ "_tag": "workspace-file", "threadId": "thread-1", "path": "page.html" }))
            .await
    }

    async fn media_url(&self) -> String {
        let path = self.write("project/shot.png", "notes");
        self.issue(json!({ "_tag": "media-file", "threadId": "thread-1", "path": path }))
            .await
    }

    /// A URL with these claims and an hour to live, signed with this fixture's key.
    fn signed(&self, mut claims: Value) -> String {
        claims["version"] = json!(1);
        claims["expiresAt"] = json!(NOW + 60 * 60 * 1000);
        let payload = base64_url_encode(claims.to_string().as_bytes());
        let signature = self.access.signer.sign(&payload).unwrap();
        format!("/api/assets/{payload}.{signature}/file.png")
    }

    async fn request(&self, method: Method, path: &str) -> Option<Response<Body>> {
        serve(&self.access, Rest::Node, &method, path, &HeaderMap::new()).await
    }

    async fn get_without_node(&self, path: &str) -> Response<Body> {
        let rest = Rest::Here(None);
        let answer = serve(&self.access, rest, &Method::GET, path, &HeaderMap::new()).await;
        answer.unwrap()
    }

    async fn get(&self, path: &str) -> Option<Response<Body>> {
        self.request(Method::GET, path).await
    }
}

async fn body(response: Response<Body>) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

async fn assert_not_found(response: Option<Response<Body>>, path: &str) {
    let response = response.unwrap_or_else(|| panic!("left to Node: {path}"));
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    assert_eq!(body(response).await, b"Not Found", "{path}");
}

#[tokio::test]
async fn leaves_other_methods_and_paths_to_node() {
    let fixture = fixture();
    let url = fixture.media_url().await;
    for method in [Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS] {
        assert!(
            fixture.request(method.clone(), &url).await.is_none(),
            "{method}"
        );
    }
    let outside = url.replacen("/api/assets/", "/api/assetsx/", 1);
    for path in ["/", "/api/assets", "/api/asset/a/b", &outside] {
        assert!(fixture.get(path).await.is_none(), "{path}");
    }
}

#[tokio::test]
async fn leaves_a_path_that_new_url_would_rewrite_to_node() {
    let fixture = fixture();
    let url = fixture.media_url().await;
    let (folder, name) = url.rsplit_once('/').unwrap();
    for segment in [".", "..", "%2e", "%2E", ".%2e", "%2e.", "%2E%2e"] {
        let path = format!("{folder}/{segment}/{name}");
        assert!(fixture.get(&path).await.is_none(), "{path}");
    }
    for suffix in ["\\a", "?q=1", "#part", "^", " "] {
        let path = format!("{url}{suffix}");
        assert!(fixture.get(&path).await.is_none(), "{path}");
    }
}

#[tokio::test]
async fn answers_not_found_for_a_url_that_opens_nothing() {
    let fixture = fixture();
    let url = fixture.media_url().await;
    let (token_path, name) = url.rsplit_once('/').unwrap();
    let (payload, _) = token_path.rsplit_once('.').unwrap();
    for path in [
        "/api/assets/".to_owned(),
        token_path.to_owned(),
        format!("/api/assets//{name}"),
        format!("{payload}.c2ln/{name}"),
        format!("{payload}/{name}"),
    ] {
        assert_not_found(fixture.get(&path).await, &path).await;
    }
    fixture.now.fetch_add(2 * 60 * 60 * 1000, Ordering::SeqCst);
    assert_not_found(fixture.get(&url).await, "expired").await;
}

#[tokio::test]
async fn leaves_what_only_node_can_open_to_node() {
    let fixture = fixture();
    let project = text(Path::new(&fixture.root).join("project"));
    fixture.write("project/page.html", "<p>page</p>");
    for claims in [
        json!({ "kind": "github-media", "url": "https://github.com/a.png", "cwd": project }),
        json!({ "kind": "native-app-icon",
            "app": { "_tag": "app-id", "appId": "com.example.a" } }),
        json!({ "kind": "tool-output-image", "threadId": "thread-1", "itemId": "unread",
            "index": 0 }),
        // A page another process issued.
        json!({ "kind": "workspace-file", "workspaceRoot": project, "baseRelativePath": ".",
            "entryFileName": "page.html" }),
    ] {
        let path = fixture.signed(claims.clone());
        assert!(fixture.get(&path).await.is_none(), "{claims}");
    }
}

#[tokio::test]
async fn opens_what_node_would_when_there_is_none() {
    let fixture = fixture();
    let project = text(Path::new(&fixture.root).join("project"));
    fixture.write("project/page.html", "<p>page</p>");
    let page = json!({ "kind": "workspace-file", "workspaceRoot": project,
        "baseRelativePath": ".", "entryFileName": "page.html" });
    // Its name has to be the page's.
    let page = fixture.signed(page).replace("/file.png", "/page.html");
    let answer = fixture.get_without_node(&page).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(body(answer).await.starts_with(b"<p>page</p>"));
    for claims in [
        json!({ "kind": "github-media", "url": "https://github.com/a.png", "cwd": project }),
        json!({ "kind": "native-app-icon",
            "app": { "_tag": "app-id", "appId": "com.example.a" } }),
        json!({ "kind": "tool-output-image", "threadId": "thread-1", "itemId": "unread",
            "index": 0 }),
    ] {
        let answer = fixture
            .get_without_node(&fixture.signed(claims.clone()))
            .await;
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{claims}");
    }
}

#[tokio::test]
async fn leaves_every_url_to_node_when_the_signing_key_is_unreadable() {
    let mut fixture = fixture();
    let url = fixture.media_url().await;
    fixture.access.signer = asset_signer::layer(|_, _| {
        Err(SecretStoreError::Name {
            resource: "secret asset-access-signing-key".to_owned(),
        })
    });
    assert!(fixture.get(&url).await.is_none());
}

#[tokio::test]
async fn serves_a_url_issued_here() {
    let fixture = fixture();
    let media = fixture.media_url().await;
    let response = fixture.get(&media).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"notes");

    let response = fixture.request(Method::HEAD, &media).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"");

    let page = fixture.page_url().await;
    let response = fixture.get(&page).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body(response).await.starts_with(b"<p>page</p>"));
}

#[tokio::test]
async fn refuses_an_encoded_traversal_out_of_the_page_folder() {
    let fixture = fixture();
    fixture.write("secret.html", "secret");
    let page = fixture.page_url().await;
    let (folder, _) = page.rsplit_once('/').unwrap();
    for name in ["%2e%2e%2fsecret.html", "..%2Fsecret.html"] {
        let path = format!("{folder}/{name}");
        assert_not_found(fixture.get(&path).await, &path).await;
    }
}

/// The cases follow `parseAcceptEncoding` and `negotiate` of effect's compression, without `br`.
#[test]
fn negotiates_an_encoding_as_node_does() {
    let gzip = Some(Algorithm::Gzip);
    let deflate = Some(Algorithm::Deflate);
    for (header, expected) in [
        ("", None),
        ("identity", None),
        ("br", None),
        ("zstd", None),
        ("gzip", gzip),
        ("deflate", deflate),
        ("deflate, gzip", gzip),
        ("*", gzip),
        (",, gzip ,", gzip),
        ("GZIP; Q=1.000", gzip),
        ("gzip ;\tq=0.5", gzip),
        ("gzip;q=1.", gzip),
        ("gzip;q=0", None),
        ("gzip;q=0.", None),
        ("gzip;q=0, *", deflate),
        ("*;q=0, deflate", deflate),
        ("gzip;q=0, gzip", gzip),
        // One member the pattern refuses refuses the header.
        ("gzip, b@d", None),
        ("gzip, deflate;q=1.5", None),
        ("gzip, deflate;q=0.1234", None),
        ("gzip;level=1", None),
        ("gzip;q=1;x", None),
        ("gzip deflate", None),
        ("gzip;", None),
    ] {
        assert_eq!(negotiate(header), expected, "{header:?}");
    }
}
