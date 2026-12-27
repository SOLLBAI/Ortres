mod attachments_and_icons;
mod escapes;
mod media_files;
mod node_urls;
mod swapped_files;
mod workspace_files;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime};

use ortres_fs::metadata::ServerDirs;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;

use super::contracts::*;
use super::issue_asset_url::{IssueAssetUrlInput, ProjectCheckout};
use super::resolve_asset::{RenderIntent, ResolvedAsset, ResolvedFile};
use super::resolve_canonical_file::AssetFileSystem;
use super::*;
use crate::assets::media_file::stream_media_file;
use crate::assets::{asset_signer, native_app_icon_resolver, workspace_preview_revisions};
use crate::project::t3_project_file_loader;
use crate::source_control::source_control_definitions::source_control_definitions;

const NOW: i64 = 1_800_000_000_000;

fn screenshot_png() -> Vec<u8> {
    let mut png = vec![
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52,
    ];
    png.extend(390_u32.to_be_bytes());
    png.extend(844_u32.to_be_bytes());
    png
}

const SCREENSHOT_DIMENSIONS: Option<ImageDimensions> = Some(ImageDimensions {
    width: 390,
    height: 844,
});

/// The base64 of `screenshot_png`.
const SCREENSHOT_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAYYAAANM";

fn screenshot_item(data: &str) -> Value {
    json!({
        "type": "dynamic_tool",
        "output": { "content": [{
            "type": "image",
            "source": { "type": "base64", "media_type": "image/png", "data": data },
        }] },
    })
}

fn text(path: impl AsRef<Path>) -> String {
    path.as_ref().to_str().unwrap().to_owned()
}

/// A folder of the test's own, named the way `FileSystem.realPath` names it.
struct Folder {
    path: PathBuf,
    _directory: TempDir,
}

impl Folder {
    fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("t3-asset-access-")
            .tempdir()
            .unwrap();
        Self {
            path: (AssetFileSystem::node().real_path)(&text(directory.path()))
                .unwrap()
                .into(),
            _directory: directory,
        }
    }

    fn join(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.path.clone(), |joined, part| joined.join(part))
    }

    fn text(&self, path: &str) -> String {
        text(self.join(path))
    }

    /// Writes a file, with the folders above it, and returns its path.
    fn write(&self, path: &str, contents: impl AsRef<[u8]>) -> String {
        let file = self.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, contents).unwrap();
        text(file)
    }

    fn directory(&self, path: &str) -> String {
        std::fs::create_dir_all(self.join(path)).unwrap();
        self.text(path)
    }

    fn root(&self) -> String {
        text(&self.path)
    }
}

#[cfg(unix)]
fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn set_modified(path: &str, seconds: u64) {
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(stamp).unwrap();
}

struct Fixture {
    base: Folder,
    now: Arc<AtomicI64>,
    access: AssetAccess,
}

fn fixture() -> Fixture {
    let base = Folder::new();
    let now = Arc::new(AtomicI64::new(NOW));
    let clock = Arc::clone(&now);
    let state_dir = base.join("userdata");
    let access = AssetAccess {
        attachments_dir: base.directory("userdata/attachments"),
        environment_themes_dir: base.directory("userdata/themes"),
        home: base.directory("home"),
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
            base.text("home"),
            t3_project_file_loader::make(),
        )),
        native_app_icon_resolver: Arc::new(native_app_icon_resolver::make(
            "test".to_owned(),
            base.text("home"),
            base.join("cache"),
            Arc::new(|_, _| Box::pin(async { Err("no commands in tests".to_owned()) })),
        )),
        preview_revisions: Arc::new(workspace_preview_revisions::make()),
        source_control_definitions: Arc::new(source_control_definitions().unwrap()),
        get_turn_item: Arc::new(|thread_id, item_id| {
            Box::pin(async move {
                assert_eq!(thread_id, "thread-1");
                match item_id.as_str() {
                    "tool-screenshot" => Ok(Some(screenshot_item(SCREENSHOT_BASE64))),
                    "tool-screenshot-oversized" => {
                        Ok(Some(screenshot_item(&"A".repeat(14 * 1024 * 1024))))
                    }
                    "tool-failing" => Err(json!({ "name": "Error", "message": "store closed" })),
                    _ => Ok(None),
                }
            })
        }),
        to_host_drive_path: Arc::new(ortres_fs::metadata::to_host_drive_path),
        now_ms: Arc::new(move || clock.load(Ordering::SeqCst)),
    };
    Fixture { base, now, access }
}

/// The resource a client would send, through the schema it is decoded with.
fn resource(value: Value) -> AssetResource {
    AssetResource::decode(&value).unwrap()
}

fn media(path: impl AsRef<str>) -> AssetResource {
    resource(json!({ "_tag": "media-file", "threadId": "thread-1", "path": path.as_ref() }))
}

fn media_download(path: impl AsRef<str>) -> AssetResource {
    resource(json!({
        "_tag": "media-file", "threadId": "thread-1", "path": path.as_ref(),
        "disposition": "attachment",
    }))
}

fn workspace(path: impl AsRef<str>) -> AssetResource {
    resource(json!({ "_tag": "workspace-file", "threadId": "thread-1", "path": path.as_ref() }))
}

fn draft(cwd: &str, path: impl AsRef<str>) -> AssetResource {
    resource(json!({ "_tag": "draft-workspace-file", "cwd": cwd, "path": path.as_ref() }))
}

fn draft_download(cwd: &str, path: impl AsRef<str>) -> AssetResource {
    resource(json!({
        "_tag": "draft-workspace-file", "cwd": cwd, "path": path.as_ref(),
        "disposition": "attachment",
    }))
}

fn favicon(cwd: &str) -> AssetResource {
    resource(json!({ "_tag": "project-favicon", "cwd": cwd }))
}

fn input(resource: AssetResource) -> IssueAssetUrlInput {
    IssueAssetUrlInput {
        resource,
        workspace_root: None,
        project_favicon_path: None,
        project_checkout: None,
    }
}

fn input_in(resource: AssetResource, workspace_root: &str) -> IssueAssetUrlInput {
    IssueAssetUrlInput {
        workspace_root: Some(workspace_root.to_owned()),
        ..input(resource)
    }
}

/// The token and the file name of a signed URL.
fn parts(relative_url: &str) -> (&str, &str) {
    let suffix = relative_url
        .strip_prefix(ASSET_ROUTE_PREFIX)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .unwrap();
    suffix.split_once('/').unwrap()
}

impl Fixture {
    async fn issue(&self, input: IssueAssetUrlInput) -> AssetCreateUrlResult {
        self.access.issue_asset_url(input).await.unwrap()
    }

    async fn refuse(&self, input: IssueAssetUrlInput) -> AssetAccessError {
        self.access.issue_asset_url(input).await.unwrap_err()
    }

    async fn refuse_tag(&self, input: IssueAssetUrlInput) -> &'static str {
        self.refuse(input).await.tag.as_str()
    }

    async fn open(&self, relative_url: &str) -> Option<ResolvedAsset> {
        let (token, name) = parts(relative_url);
        self.access.resolve_asset(token, name).await
    }

    async fn open_file(&self, token: &str, name: &str) -> Option<ResolvedFile> {
        match self.access.resolve_asset(token, name).await? {
            ResolvedAsset::File(file) => Some(file),
            _ => panic!("expected a file"),
        }
    }

    async fn open_url(&self, relative_url: &str) -> ResolvedFile {
        let (token, name) = parts(relative_url);
        self.open_file(token, name).await.unwrap()
    }

    async fn is_refused(&self, token: &str, name: &str) -> bool {
        self.access.resolve_asset(token, name).await.is_none()
    }

    fn later(&self, milliseconds: i64) {
        self.now.fetch_add(milliseconds, Ordering::SeqCst);
    }

    /// Replaces the file lookups, for a file that changes between two of them.
    fn with_file_system(&mut self, file_system: AssetFileSystem) {
        self.access.files = Arc::new(AssetFiles {
            file_system,
            server_dirs: self.access.files.server_dirs.clone(),
        });
    }
}

/// The bytes the response would hold, read through the descriptor that resolution opened.
async fn read_opened(file: &ResolvedFile, offset: i128, length: i128) -> String {
    let opened = file.file.as_ref().unwrap();
    let mut stream = stream_media_file(opened, offset, length).await.unwrap();
    let mut contents = String::new();
    stream.read_to_string(&mut contents).await.unwrap();
    contents
}

async fn read_whole(file: &ResolvedFile) -> String {
    let size = file.file.as_ref().unwrap().info.size;
    read_opened(file, 0, i128::from(size)).await
}
