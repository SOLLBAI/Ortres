//! What ortresd hands `AssetAccess` and `assets.createUrl`: the same services for both, since a
//! page's revisions live in the memory of the process that serves its files.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::{BoxFuture, FutureExt};
use ortres_fs::metadata::ServerDirs;
use ortres_protocol::Failure;
use ortres_shared::host_process;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::asset_access::resolve_canonical_file::{AssetFileSystem, AssetFiles};
use super::asset_access::{AssetAccess, GetTurnItem};
use super::asset_url_rpc::{ActiveProject, AssetContext, CloneState, ThreadFolder, create_url};
use super::{asset_signer, native_app_icon_resolver, workspace_preview_revisions};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::methods::{HandBack, hand_back_because};
use crate::project::project_favicon_resolver::ProjectFaviconResolver;

/// Where the server keeps what an asset URL can name.
pub struct AssetDirs {
    pub home: String,
    pub state_dir: String,
    pub secrets_dir: String,
    pub mtls_dir: String,
}

/// Beside Node: a development server answers for another origin, with credentials, and Node knows
/// which.
pub fn served_here() -> bool {
    !std::env::var_os("VITE_DEV_SERVER_URL").is_some_and(|url| !url.is_empty())
        && !std::env::args_os().any(|argument| {
            let argument = argument.to_string_lossy();
            argument == "--dev-url" || argument.starts_with("--dev-url=")
        })
}

/// The stored item, or `Err` where only Node reads it: an unread database, or a thread whose
/// old transcript Node imports first.
fn stored_item(connection: &Connection, thread_id: &str, item_id: &str) -> Option<Option<Value>> {
    let pending = connection
        .prepare(
            "SELECT 1 FROM orchestration_v2_legacy_imports
             WHERE thread_id = ?1 AND transcript_imported_at IS NULL",
        )
        .and_then(|mut statement| statement.exists([thread_id]))
        .ok()?;
    if pending {
        return None;
    }
    let mut statement = connection
        .prepare(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
             WHERE turn_item_id = ?1 AND thread_id = ?2",
        )
        .ok()?;
    let mut rows = statement.query([item_id, thread_id]).ok()?;
    match rows.next().ok()? {
        None => Some(None),
        Some(row) => {
            let payload = row.get::<_, String>(0).ok()?;
            serde_json::from_str(&payload).ok().map(Some)
        }
    }
}

fn get_turn_item(db: Arc<crate::db::Store>) -> GetTurnItem {
    Arc::new(move |thread_id, item_id| {
        let db = Arc::clone(&db);
        async move {
            let read = tokio::task::spawn_blocking(move || {
                db.read(|connection| stored_item(connection, &thread_id, &item_id))
            });
            let unread = || json!({ "name": "Error", "message": "The turn item was not read." });
            read.await.ok().flatten().ok_or_else(unread)
        }
        .boxed()
    })
}

/// What a command printed. As in Node, how it ended does not matter: the caller looks at what it
/// left.
async fn output_of(command: String, arguments: Vec<String>) -> Result<String, String> {
    let output = tokio::process::Command::new(command)
        .args(arguments)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| error.to_string())?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `None` when the source control hosts cannot be listed; assets then stay with Node.
pub fn asset_access(dirs: &AssetDirs, db: Arc<crate::db::Store>) -> Option<AssetAccess> {
    let state_dir = Path::new(&dirs.state_dir);
    let definitions =
        crate::source_control::source_control_definitions::source_control_definitions().ok()?;
    let secrets_dir = dirs.secrets_dir.clone();
    Some(AssetAccess {
        attachments_dir: state_dir.join("attachments").to_string_lossy().into_owned(),
        environment_themes_dir: state_dir.join("themes").to_string_lossy().into_owned(),
        home: dirs.home.clone(),
        files: Arc::new(AssetFiles {
            file_system: AssetFileSystem::node(),
            server_dirs: ServerDirs {
                state_dir: state_dir.to_path_buf(),
                secrets_dir: dirs.secrets_dir.clone().into(),
                mtls_dir: dirs.mtls_dir.clone().into(),
            },
        }),
        // Read once, at the first URL; the store creates the key as Node's does, or takes Node's.
        signer: asset_signer::layer::<SecretStoreError>(move |name, length| {
            ServerSecretStore::open(&secrets_dir)?.get_or_create_random(name, length)
        }),
        favicon_resolver: Arc::new(ProjectFaviconResolver::make(
            dirs.home.clone(),
            crate::project::t3_project_file_loader::make(),
        )),
        // Only asked without Node, which otherwise draws the icons (`served_by_node`).
        native_app_icon_resolver: Arc::new(native_app_icon_resolver::make(
            host_process::platform().to_owned(),
            dirs.home.clone(),
            state_dir.parent().unwrap_or(state_dir).join("caches"),
            Arc::new(|command: &str, arguments: Vec<String>| {
                output_of(command.to_owned(), arguments).boxed()
            }),
        )),
        preview_revisions: Arc::new(workspace_preview_revisions::make()),
        source_control_definitions: Arc::new(definitions),
        get_turn_item: get_turn_item(db),
        to_host_drive_path: Arc::new(ortres_fs::metadata::to_host_drive_path),
        now_ms: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
    })
}

/// The handler's reads for one request. A read that fails, or that only Node can make, is noted:
/// the request then goes to Node whole, whose failure carries its own cause.
struct Reads {
    db: Arc<crate::db::Store>,
    unread: AtomicBool,
}

impl Reads {
    fn unread<T>(&self) -> Result<T, Value> {
        self.unread.store(true, Ordering::SeqCst);
        Err(Value::Null)
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Option<T> + Send + 'static,
    ) -> Result<T, Value> {
        let db = Arc::clone(&self.db);
        let read = tokio::task::spawn_blocking(move || db.read(read)).await;
        read.ok().flatten().map_or_else(|| self.unread(), Ok)
    }
}

impl AssetContext for Reads {
    fn find_active_by_workspace_root<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<ActiveProject>, Value>> {
        let cwd = cwd.to_owned();
        self.read(move |connection| {
            let row = ortres_store::project_store::find_active_project_by_workspace_root(
                connection, &cwd,
            );
            Some(row.ok()?.map(|row| ActiveProject {
                project_id: row.project_id,
                workspace_root: row.workspace_root,
                favicon_path: row.favicon_path,
            }))
        })
        .boxed()
    }

    fn clone_state<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<CloneState>, Value>> {
        let state = match crate::project::project_clone_host::PROJECT_CLONES.snapshot(project_id) {
            None => self.unread(),
            Some(snapshot) => Ok(snapshot.map(|snapshot| CloneState {
                done: snapshot.phase
                    == crate::project::project_clone_tracker::ProjectClonePhase::Done,
                destination_path: snapshot.destination_path,
            })),
        };
        futures::future::ready(state).boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadFolder, Value>> {
        let thread_id = thread_id.to_owned();
        self.read(move |connection| {
            let thread =
                ortres_store::control_reads::single_records::get_thread(connection, &thread_id)
                    .ok()?;
            let worktree_path = thread.get("worktreePath")?;
            Some(ThreadFolder {
                project_id: thread.get("projectId")?.as_str()?.to_owned(),
                worktree_path: worktree_path.as_str().map(str::to_owned),
            })
        })
        .boxed()
    }

    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        let project_id = project_id.to_owned();
        self.read(move |connection| {
            let row = ortres_store::project_store::get_project(connection, &project_id, false);
            Some(row.ok()?.map(|row| row.workspace_root))
        })
        .boxed()
    }
}

/// `assets.createUrl` for a resource the schema read.
pub async fn answer(
    access: &AssetAccess,
    db: Arc<crate::db::Store>,
    resource: super::asset_access::contracts::AssetResource,
) -> Result<Value, Failure> {
    let reads = Reads {
        db,
        unread: AtomicBool::new(false),
    };
    let answered = create_url(&reads, access, resource).await;
    if reads.unread.load(Ordering::SeqCst) {
        return Err(hand_back_because(HandBack::Db));
    }
    answered
}
