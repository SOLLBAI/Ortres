//! Port of `apps/server/src/cli/project.ts`.

use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_db::WritableDatabase;
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_orchestration::provider_commit_batch;
use ortres_orchestration::provider_session_manager::RuntimeClock;
use ortres_orchestration::runtime_layer::RuntimeStores;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::message::error_defect;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::js_text::{js_trim, js_trim_start};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use reqwest::Method;
use serde_json::{Value, json};

use super::Failure;
use super::home::{Home, Host, refuse_managed_policy};
use super::parse::Invocation;
use super::running_server::{Failed, ServerClient, change_state};
use super::sign_in::SignIn;
use crate::auth::pairing_grant_store::stored_bootstrap_grant::AUTH_STANDARD_CLIENT_SCOPES;
use crate::orchestrator_runtime::project_methods::{self, ProjectMutation};
use crate::owned_tables::now_millis;
use crate::project::project_enrichment_service::{
    self, FaviconResolver, RepositoryIdentity, RepositoryIdentityResolver,
};
use crate::project::project_favicon_resolver::ProjectFaviconResolutionError;
use crate::project::project_service::{
    self, ProjectService, ProjectServiceDeps, ServerSettingsService,
};
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;
use crate::without_node::options::DEFAULT_PORT;
use crate::without_node::settings::SettingsService;
use crate::workspace::workspace_folders::{
    HostFolderFileSystem, PROJECT_TRACKED_FOLDERS_MAX, discover_folders, merge_project_folders,
};
use crate::workspace_paths::{self, WorkspacePathsError};

const MAX_FOLDER_NAME: usize = 128;

/// These commands show neither pull requests nor icons nor repositories.
struct Nothing;

impl ChangeRequestHosts for Nothing {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

impl RepositoryIdentityResolver for Nothing {
    fn resolve<'a>(
        &'a self,
        _workspace_root: &'a str,
        _refresh: bool,
    ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>> {
        Box::pin(std::future::ready(Ok(None)))
    }
}

impl FaviconResolver for Nothing {
    fn resolve_path<'a>(
        &'a self,
        _workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>> {
        Box::pin(std::future::ready(Ok(None)))
    }

    fn invalidate(&self, _workspace_root: &str) {}
}

struct HomeSettings(SettingsService);

impl ServerSettingsService for HomeSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async {
            let settings = self.0.get().await;
            settings
                .map(|settings| (*settings).clone())
                .map_err(|error| error_defect("Error", &error.to_string()))
        })
    }

    fn update_settings(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move {
            let failed = |message: &str| error_defect("Error", message);
            let patch = decode_server_patch(&patch)
                .ok_or_else(|| failed("The patch does not fit the settings"))?;
            let update = Update {
                patch,
                instance_mutation: None,
            };
            let updated = self.0.update(update).await;
            updated
                .map(|settings| (*settings).clone())
                // Not why: it can hold what the settings hold.
                .map_err(|_| failed("The settings were not saved"))
        })
    }
}

/// Call it while this process owns `home`.
fn open_projects(home: &Home, host: &Host) -> Result<ProjectService, Failure> {
    let failure = |error: String| Failure::from(error);
    let database = WritableDatabase::open(&home.database(), LATEST_MIGRATION_ID)
        .map_err(|error| error.to_string())?;
    let sql = SqlClient::new(database.into_connection());
    let clock = Arc::new(RuntimeClock(Arc::new(now_millis)));
    let batches = provider_commit_batch::enabled().map_err(|error| error.to_string())?;
    let stores = RuntimeStores::open(sql.clone(), Arc::new(Nothing), clock, batches);
    let settings = SettingsService::open(&home.state_dir, home.database())
        .map_err(|error| failure(format!("{error:#}")))?;
    let paths = workspace_paths::make(host.home_directory.clone());
    Ok(project_service::make(ProjectServiceDeps {
        sql,
        event_sink: stores.event_sink,
        legacy_importer: stores.legacy_importer,
        thread_commands: stores.thread_commands,
        project_enrichment: Arc::new(project_enrichment_service::layer(
            Arc::new(Nothing),
            Arc::new(Nothing),
        )),
        server_settings: Arc::new(HomeSettings(settings)),
        normalize_workspace_root: Arc::new(move |root, create_if_missing| {
            paths.normalize_workspace_root(root, create_if_missing)
        }),
        now: Arc::new(now_millis),
        worktrees_dir: home
            .base_dir
            .join("worktrees")
            .to_string_lossy()
            .into_owned(),
        home_directory: host.home_directory.clone(),
        is_windows: cfg!(windows),
    }))
}

/// Who has the projects while one command changes them.
enum Projects<'a> {
    Server(&'a ServerClient),
    Here(ProjectService),
}

impl Projects<'_> {
    /// Those that were not deleted.
    async fn active(&self) -> Result<Vec<Value>, Failed> {
        let mut snapshot = match self {
            Self::Server(server) => server.send(Method::GET, "/api/projects", None).await?,
            Self::Here(projects) => {
                let snapshot = projects.snapshot().await;
                let snapshot = snapshot.map_err(|error| Failure::from(error.message()))?;
                serde_json::to_value(snapshot).map_err(|error| Failure::from(error.to_string()))?
            }
        };
        let Some(Value::Array(mut projects)) = snapshot.get_mut("projects").map(Value::take) else {
            return Err(Failed::Unanswered);
        };
        projects.retain(|project| project["deletedAt"].is_null());
        Ok(projects)
    }

    async fn change(&self, mut command: Value) -> Result<(), Failed> {
        command["commandId"] = json!(random_uuid_v4());
        let projects = match self {
            Self::Server(server) => {
                let path = "/api/projects/mutate";
                return server
                    .send(Method::POST, path, Some(&command))
                    .await
                    .map(drop);
            }
            Self::Here(projects) => projects,
        };
        let changed = match project_methods::read(&command) {
            Some(ProjectMutation::Create(input)) => projects.create(input).await,
            Some(ProjectMutation::Update(input)) => projects.update(*input).await,
            Some(ProjectMutation::Delete(input)) => projects.delete(input).await,
            None => {
                let refused = "The project change is not valid.".to_owned();
                return Err(Failed::Refused(Failure::from(refused)));
            }
        };
        changed
            .map(drop)
            .map_err(|error| Failed::Refused(Failure::from(error.message())))
    }
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    refuse_managed_policy().await?;
    let home = Home::find(host, invocation.flag("base-dir"))?;
    home.make_folders().await?;
    let sign_in = SignIn::open(&home, DEFAULT_PORT).await?;
    println!("{}", answer(invocation, host, &home, &sign_in).await?);
    Ok(())
}

pub async fn answer(
    invocation: &Invocation,
    host: &Host,
    home: &Home,
    sign_in: &SignIn<'_>,
) -> Result<String, Failure> {
    change_state(
        home,
        sign_in,
        &AUTH_STANDARD_CLIENT_SCOPES,
        async |server| change(invocation, host, &Projects::Server(server)).await,
        async || {
            let projects = Projects::Here(open_projects(home, host)?);
            let changed = change(invocation, host, &projects).await;
            changed.map_err(|failed| match failed {
                Failed::Refused(failure) => failure,
                Failed::NotConnected | Failed::Unanswered => {
                    Failure::from("The projects of this home cannot be read.".to_owned())
                }
            })
        },
    )
    .await
}

async fn change(
    invocation: &Invocation,
    host: &Host,
    projects: &Projects<'_>,
) -> Result<String, Failed> {
    let active = projects.active().await?;
    match invocation.path[..] {
        ["project", "add"] => add(invocation, host, projects, &active).await,
        ["project", "remove"] => {
            let project = find(&active, invocation.argument(0), host)?;
            let (id, title) = (text(project, "id"), text(project, "title"));
            let force = invocation.is_on("force");
            projects
                .change(json!({ "type": "project.delete", "projectId": id, "force": force }))
                .await?;
            Ok(format!("Removed project {id} ({title})."))
        }
        _ => {
            let project = find(&active, invocation.argument(0), host)?;
            let id = text(project, "id");
            let title = given_title(invocation.argument(1))?;
            if title == text(project, "title") {
                return Ok(format!("Project {id} is already named {title}."));
            }
            projects
                .change(json!({ "type": "project.update", "projectId": id, "title": title }))
                .await?;
            Ok(format!("Renamed project {id} to {title}."))
        }
    }
}

fn text<'a>(project: &'a Value, name: &str) -> &'a str {
    project[name].as_str().unwrap_or_default()
}

fn given_title(title: &str) -> Result<String, Failure> {
    let title = js_trim(title);
    if title.is_empty() {
        return Err(Failure::from("Project title cannot be empty.".to_owned()));
    }
    Ok(title.to_owned())
}

/// `path.basename`.
fn basename(path: &str) -> String {
    let name = Path::new(path).file_name();
    name.map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// `findActiveProjectTarget`.
fn find<'a>(active: &'a [Value], identifier: &str, host: &Host) -> Result<&'a Value, Failure> {
    let identifier = js_trim(identifier);
    if identifier.is_empty() {
        let empty = "Project identifier cannot be empty.".to_owned();
        return Err(Failure::from(empty));
    }
    let by_id = active.iter().find(|project| project["id"] == identifier);
    // The folder still names its project after it is gone.
    let root = match normalize(identifier, host) {
        Ok(root) => Some(root),
        Err(error) => match error {
            WorkspacePathsError::NotExists(error) => Some(error.normalized_workspace_root),
            WorkspacePathsError::CreateFailed(error) => Some(error.normalized_workspace_root),
            WorkspacePathsError::StatFailed(error) => Some(error.normalized_workspace_root),
            WorkspacePathsError::NotDirectory(error) => Some(error.normalized_workspace_root),
            WorkspacePathsError::OutsideRoot(_) => None,
        },
    };
    let by_root = || {
        let root = root.as_deref()?;
        let mut projects = active.iter();
        projects.find(|project| project["workspaceRoot"] == root)
    };
    by_id
        .or_else(by_root)
        .ok_or_else(|| Failure::from(format!("No active project found for '{identifier}'.")))
}

fn normalize(root: &str, host: &Host) -> Result<String, WorkspacePathsError> {
    let root = host.resolve(js_trim(root));
    workspace_paths::make(host.home_directory.clone()).normalize_workspace_root(&root, false)
}

/// The start of a folder's name that a project can store.
fn folder_name(path: &str) -> String {
    let name = basename(path);
    let name = js_trim_start(if name.is_empty() { path } else { &name });
    let mut length = 0;
    let kept = name.chars().take_while(|character| {
        length += character.len_utf16();
        length <= MAX_FOLDER_NAME
    });
    js_trim(&kept.collect::<String>()).to_owned()
}

/// The folders of `--track`, each once.
fn named_folders(
    invocation: &Invocation,
    host: &Host,
) -> Result<Vec<ProjectTrackedFolder>, Failure> {
    let mut named: Vec<ProjectTrackedFolder> = Vec::new();
    for folder in invocation.all("track") {
        if js_trim(folder).is_empty() {
            return Err(Failure::from("--track folder cannot be empty.".to_owned()));
        }
        let path = host.resolve(folder);
        if named.iter().all(|other| other.path != path) {
            named.push(ProjectTrackedFolder {
                name: folder_name(&path),
                path,
                discovered: None,
            });
        }
    }
    Ok(named)
}

fn check_count(count: usize) -> Result<(), Failure> {
    if count > PROJECT_TRACKED_FOLDERS_MAX {
        return Err(Failure::from(format!(
            "--track names {count} folders, but a project tracks at most {PROJECT_TRACKED_FOLDERS_MAX}."
        )));
    }
    Ok(())
}

fn folders(count: usize) -> &'static str {
    if count == 1 { "folder" } else { "folders" }
}

async fn add(
    invocation: &Invocation,
    host: &Host,
    projects: &Projects<'_>,
    active: &[Value],
) -> Result<String, Failed> {
    let root = normalize(invocation.argument(0), host);
    let root = root.map_err(|error| Failure::from(error.message()))?;
    let named = named_folders(invocation, host)?;
    let title = invocation.flag("title").map(given_title);
    let mut same_root = active.iter();
    if let Some(existing) = same_root.find(|project| project["workspaceRoot"] == root.as_str()) {
        if existing["archivedAt"].is_null() {
            let exists = format!("An active project already exists for '{root}'.");
            return Err(Failed::Refused(Failure::from(exists)));
        }
        return unarchive(projects, existing, &root, title.transpose()?, named).await;
    }

    let title = title.transpose()?.unwrap_or_else(|| {
        let name = basename(&root);
        let name = js_trim(&name);
        if name.is_empty() { "project" } else { name }.to_owned()
    });
    // Found here and not by a running server: this runs on the server's machine.
    let found = discover_folders(&HostFolderFileSystem, &host.home_directory, &root);
    check_count(named.len())?;
    let tracked = merge_project_folders(found, &named);
    let id = random_uuid_v4();
    let mut command = json!({
        "type": "project.create",
        "projectId": id,
        "title": title,
        "workspaceRoot": root,
    });
    if !tracked.is_empty() {
        command["trackedFolders"] = json!(tracked);
    }
    projects.change(command).await?;
    let added = format!("Added project {id} ({title}) at {root}.");
    Ok(match tracked.len() {
        0 => added,
        count => format!("{added} It also covers {count} other {}.", folders(count)),
    })
}

/// Adding the folder of an archived project again restores it, as the clients do.
async fn unarchive(
    projects: &Projects<'_>,
    project: &Value,
    root: &str,
    title: Option<String>,
    named: Vec<ProjectTrackedFolder>,
) -> Result<String, Failed> {
    // An update replaces the whole list of added folders.
    let kept = project["trackedFolders"].as_array().into_iter().flatten();
    let mut tracked: Vec<Value> = kept
        .filter(|folder| folder["discovered"] != true)
        .map(|folder| json!({ "path": folder["path"], "name": folder["name"] }))
        .collect();
    let is_new = |folder: &ProjectTrackedFolder| {
        let mut kept = tracked.iter();
        kept.all(|kept| kept["path"] != folder.path.as_str())
    };
    let added: Vec<_> = named.into_iter().filter(is_new).collect();
    check_count(tracked.len() + added.len())?;
    let id = text(project, "id");
    let mut command = json!({
        "type": "project.update",
        "projectId": id,
        "archived": false,
    });
    if let Some(title) = &title {
        command["title"] = json!(title);
    }
    if !added.is_empty() {
        tracked.extend(added.iter().map(|folder| json!(folder)));
        command["trackedFolders"] = json!(tracked);
    }
    projects.change(command).await?;
    let title = title.as_deref().unwrap_or(text(project, "title"));
    let unarchived = format!("Unarchived project {id} ({title}) at {root}.");
    Ok(match added.len() {
        0 => unarchived,
        count => format!(
            "{unarchived} It now also covers {count} more {}.",
            folders(count)
        ),
    })
}
